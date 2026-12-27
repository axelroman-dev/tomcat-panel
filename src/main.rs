mod accounts;
mod alerts;
mod certs;
mod channels;
mod logs;
mod metrics;
mod audit;
mod confedit;
mod credentials;
mod deploy;
mod envvars;
mod java;
mod provision;
mod secrets;
mod sessions;
mod tls;
mod tokens;
mod transfer;
mod settings;
mod templates;
mod tomcat;
mod upgrade;
mod users;
mod versions;

use accounts::{Account, Role};
use axum::{
    body::Body,
    extract::{ConnectInfo, Path, Query, Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{delete, get, post, put},
    Json, Router,
};
use futures_util::StreamExt;
use rand::{distributions::Alphanumeric, Rng};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;
use tomcat::{Health, Instance};

const SESSION: Duration = Duration::from_secs(12 * 3600);
const STAGED_FOR: Duration = Duration::from_secs(3600);
const MAX_WAR: u64 = 2 * 1024 * 1024 * 1024;
const LOG_TAIL: u64 = 128 * 1024;

// ---------- Estado ----------

#[derive(Default, Serialize, Deserialize)]
struct Config {
    /// La contraseña única de antes de los usuarios: al arrancar pasa al usuario «admin».
    #[serde(default, skip_serializing_if = "String::is_empty")]
    password_hash: String,
    #[serde(default)]
    users: Vec<Account>,
    #[serde(default)]
    instances: Vec<Instance>,
    /// Meses de historial que se guardan; 0 = todos.
    #[serde(default)]
    audit_months: u32,
    /// Correo para las alertas y qué eventos avisan.
    #[serde(default)]
    alerts: alerts::Alerts,
    /// Tokens para desplegar desde CI/CD.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tokens: Vec<tokens::ApiToken>,
    /// Plantillas para crear instancias.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    templates: Vec<templates::Template>,
}

/// Quién hace la petición en curso y desde dónde, para anotarlo en los historiales.
#[derive(Clone, Default)]
struct Who {
    user: String,
    ip: String,
}

tokio::task_local! {
    static WHO: Who;
}

pub fn current_user() -> String {
    WHO.try_with(|w| w.user.clone()).unwrap_or_default()
}

fn current_ip() -> String {
    WHO.try_with(|w| w.ip.clone()).unwrap_or_default()
}

/// Sin actividad de la persona durante este tiempo, la sesión se cierra. En las compilaciones
/// de desarrollo, TP_IDLE_SECS lo acorta para probarlo.
fn idle() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(secs) = std::env::var("TP_IDLE_SECS").ok().and_then(|v| v.parse().ok()) {
        return Duration::from_secs(secs);
    }
    Duration::from_secs(30 * 60)
}
const MAX_FAILS_USER: u32 = 5;
const MAX_FAILS_IP: u32 = 20;

struct Session {
    user: String,
    started: Instant,
    /// Última acción de la persona; las consultas automáticas de la interfaz no cuentan.
    active: Instant,
    /// Cuándo escribió otra vez su contraseña para una acción delicada.
    confirmed: Option<Instant>,
}

#[derive(Clone, Default, Serialize)]
struct Op {
    kind: String,
    steps: Vec<String>,
    running: bool,
    /// ok, warn o error cuando termina
    outcome: String,
    message: String,
    /// App y respaldo a los que se puede volver
    rollback: Option<(String, String)>,
    /// Errores de configuración que detuvieron un reinicio antes de apagar Tomcat
    #[serde(skip_serializing_if = "Vec::is_empty")]
    config_errors: Vec<String>,
    /// Cuándo terminó, para que el monitoreo no confunda un Detener con una caída.
    #[serde(skip)]
    finished: Option<Instant>,
}

struct Staged {
    instance: String,
    app: String,
    path: PathBuf,
    at: Instant,
    war: deploy::WarInfo,
}

struct App {
    dir: PathBuf,
    /// Lo que recuerda el monitoreo de alertas entre vueltas.
    watch: Mutex<alerts::Watch>,
    /// Historial de CPU y memoria de cada Tomcat, para las gráficas.
    sampler: Mutex<metrics::Sampler>,
    /// Cifra los secretos de config.json al guardarlo.
    vault: secrets::Vault,
    /// Puerto del propio panel, para no dárselo a una instancia nueva.
    port: u16,
    config: Mutex<Config>,
    /// Token de la cookie → usuario y cuándo entró.
    sessions: Mutex<HashMap<String, Session>>,
    failures: Mutex<accounts::Failures>,
    /// Detrás de un proxy: la IP del cliente sale de X-Forwarded-For.
    trust_proxy: bool,
    /// Sirve HTTPS: la cookie de sesión va marcada Secure.
    tls: bool,
    ops: Mutex<HashMap<String, Op>>,
    staged: Mutex<HashMap<String, Staged>>,
    /// Despliegues en varias instancias: su avance, para la interfaz y el CI.
    batches: Mutex<HashMap<String, Batch>>,
    audit: Mutex<()>,
    login: tokio::sync::Mutex<()>,
}

type Shared = Arc<App>;

struct Fail(StatusCode, String);

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<String> for Fail {
    fn from(e: String) -> Self {
        Fail(StatusCode::BAD_REQUEST, e)
    }
}

type Res<T> = Result<T, Fail>;

fn random(len: usize) -> String {
    rand::thread_rng().sample_iter(&Alphanumeric).take(len).map(char::from).collect()
}

impl App {
    fn instance(&self, id: &str) -> Res<Instance> {
        let config = self.config.lock().unwrap();
        config
            .instances
            .iter()
            .find(|i| i.id == id)
            .cloned()
            .ok_or(Fail(StatusCode::NOT_FOUND, "Esa instancia ya no está registrada.".into()))
    }

    fn save(&self, config: &Config) -> Result<(), String> {
        let mut value = serde_json::to_value(config).unwrap();
        self.vault.seal_config(&mut value);
        let text = serde_json::to_string_pretty(&value).unwrap();
        let temp = self.dir.join("config.json.tmp");
        write_private(&temp, &text)
            .and_then(|_| fs::rename(&temp, self.dir.join("config.json")))
            .map_err(|e| format!("No pude guardar la configuración: {e}"))
    }

    fn log_action(&self, instance: &str, action: &str, result: &str, detail: &str) {
        self.log_as(&current_user(), instance, action, result, detail);
    }

    fn log_as(&self, user: &str, instance: &str, action: &str, result: &str, detail: &str) {
        let line = json!({
            "time": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            "user": user, "ip": current_ip(), "instance": instance, "action": action, "result": result, "detail": detail,
        });
        let _guard = self.audit.lock().unwrap();
        let path = audit::file_for(&self.dir, &chrono::Local::now().format("%Y-%m").to_string());
        let new_month = !path.exists();
        let file = fs::create_dir_all(audit::folder(&self.dir))
            .and_then(|_| fs::OpenOptions::new().create(true).append(true).open(&path));
        if let Err(e) = file.and_then(|mut f| writeln!(f, "{line}")) {
            eprintln!("No pude escribir el registro de acciones: {e}");
        }
        // Al empezar un mes se borran los que ya no se guardan.
        if new_month {
            let keep = self.config.lock().unwrap().audit_months;
            audit::prune(&self.dir, keep, chrono::Local::now().date_naive());
        }
    }

    /// Cierra las sesiones de un usuario, menos la indicada.
    fn end_sessions(&self, user: &str, except: Option<&str>) {
        self.sessions.lock().unwrap().retain(|token, s| s.user != user || Some(token.as_str()) == except);
    }

    fn account(&self, user: &str) -> Option<Account> {
        self.config.lock().unwrap().users.iter().find(|a| a.username == user).cloned()
    }

    fn clean_staged(&self) {
        self.staged.lock().unwrap().retain(|_, s| {
            let keep = s.at.elapsed() < STAGED_FOR;
            if !keep {
                let _ = fs::remove_file(&s.path);
            }
            keep
        });
    }
}

fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

/// Publica el avance de una operación para que la interfaz lo muestre.
pub struct Reporter {
    app: Shared,
    id: String,
}

impl Reporter {
    fn edit(&self, f: impl FnOnce(&mut Op)) {
        if let Some(op) = self.app.ops.lock().unwrap().get_mut(&self.id) {
            f(op);
        }
    }
    pub fn step(&self, text: &str) {
        self.edit(|op| op.steps.push(text.into()));
    }
    pub fn config_errors(&self, lines: Vec<String>) {
        self.edit(|op| op.config_errors = lines);
    }
    pub fn rollback(&self, app: &str, stamp: &str) {
        self.edit(|op| op.rollback = Some((app.into(), stamp.into())));
    }
}

/// Lanza una operación en segundo plano. Solo se permite una a la vez por instancia.
fn run_op<F, Fut>(app: &Shared, inst: Instance, kind: String, work: F) -> Res<Json<Value>>
where
    F: FnOnce(Instance, Arc<Reporter>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<Health, String>> + Send + 'static,
{
    {
        let mut ops = app.ops.lock().unwrap();
        if ops.get(&inst.id).is_some_and(|o| o.running) {
            return Err(Fail(StatusCode::CONFLICT, "Hay otra operación en curso en esta instancia.".into()));
        }
        ops.insert(inst.id.clone(), Op { kind: kind.clone(), running: true, ..Default::default() });
    }
    let rep = Arc::new(Reporter { app: app.clone(), id: inst.id.clone() });
    let name = inst.name.clone();
    let who = WHO.try_with(|w| w.clone()).unwrap_or_default();
    // Tarea anidada: si algo entra en pánico, la instancia no se queda bloqueada.
    let task = tokio::spawn(WHO.scope(who.clone(), work(inst, rep.clone())));
    tokio::spawn(WHO.scope(who, async move {
        let result = task.await.unwrap_or_else(|_| Err("Error interno del panel.".into()));
        let (outcome, message) = match result {
            Ok(Health::Ok(m)) => ("ok", m),
            Ok(Health::Warn(m)) => ("warn", m),
            Err(m) => ("error", m),
        };
        rep.app.log_action(&name, &kind, outcome, &message);
        if outcome == "error" {
            let event = if kind.starts_with("Desplegar ") || kind.starts_with("Restaurar ") {
                Some((alerts::Event::Deploy, "falló un despliegue"))
            } else if matches!(kind.as_str(), "Iniciar" | AUTO_RESTART | START_WITH_PANEL) || kind.starts_with("Reiniciar") {
                Some((alerts::Event::Start, "Tomcat no arrancó"))
            } else {
                None
            };
            if let Some((event, what)) = event {
                let body = format!("{kind} en la instancia {name} terminó con error:\n\n{message}\n\nRevisa la consola de la instancia en el panel.");
                notify(&rep.app, event, &format!("{}:{kind}", rep.id), &name, &format!("{name}: {what}"), &body);
            }
        }
        // Detenerlo a propósito corta los reintentos de una caída anterior.
        if matches!(kind.as_str(), "Detener" | "Forzar cierre") {
            let mut watch = rep.app.watch.lock().unwrap();
            watch.down.remove(&rep.id);
            watch.restarts.remove(&rep.id);
            watch.gave_up.remove(&rep.id);
        }
        rep.edit(|op| {
            op.running = false;
            op.outcome = outcome.into();
            op.message = message;
            op.finished = Some(Instant::now());
        });
    }));
    Ok(Json(json!({ "ok": true })))
}

// ---------- Alertas ----------

/// Manda una alerta si ese evento está activado, sin repetir la misma en 10 minutos.
/// El envío va aparte: quien avisa no espera al servidor de correo ni al webhook. Sale por cada
/// canal activo, y cada envío queda en el historial con su resultado.
fn notify(app: &Shared, event: alerts::Event, key: &str, instance: &str, subject: &str, body: &str) {
    let cfg = app.config.lock().unwrap().alerts.clone();
    if !cfg.wants(event) || !app.watch.lock().unwrap().allow(key) {
        return;
    }
    let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let body = format!("{body}\n\n—\nServidor: {}\nFecha: {time}\nEnviado por Tomcat Panel. Las alertas se configuran en Configuración → Alertas.", alerts::host_name());
    for channel in cfg.channels() {
        let (app, cfg, instance, subject, body, time) = (app.clone(), cfg.clone(), instance.to_string(), subject.to_string(), body.clone(), time.clone());
        tokio::spawn(async move {
            let message = channels::Message { event: event.name(), instance: &instance, title: &subject, body: &body };
            let (outcome, detail) = match deliver(&cfg, channel, &message, &time).await {
                Ok(to) => ("ok", format!("{subject} → {to}")),
                Err(e) => ("error", format!("{subject} ({}): {e}", channel.name())),
            };
            app.log_as("sistema", &instance, "Enviar alerta", outcome, &detail);
        });
    }
}

/// Manda una alerta por un canal. Devuelve a dónde fue, sin secretos, para el historial.
async fn deliver(cfg: &alerts::Alerts, channel: alerts::Channel, m: &channels::Message<'_>, time: &str) -> Result<String, String> {
    match channel {
        alerts::Channel::Email => alerts::send(cfg, &format!("[Tomcat Panel] {}", m.title), m.body).await.map(|()| format!("correo a {}", cfg.recipients.join(", "))),
        alerts::Channel::Webhook => channels::send_webhook(&cfg.webhook, m, &alerts::host_name(), time).await,
        alerts::Channel::Telegram => channels::send_telegram(&cfg.telegram, m).await,
    }
}

/// Cada 20 segundos: instancias que se cayeron o volvieron, y discos llenos.
async fn monitor(app: Shared) {
    let mut tick = tokio::time::interval(Duration::from_secs(20));
    let mut disk_check = Instant::now() - Duration::from_secs(3600);
    loop {
        tick.tick().await;
        let instances = app.config.lock().unwrap().instances.clone();
        for inst in &instances {
            let running = tomcat::is_running(inst).await;
            let before = app.watch.lock().unwrap().running.insert(inst.id.clone(), running);
            if before == Some(false) && running {
                // Recién encendido: puede tener otro certificado.
                app.watch.lock().unwrap().cert_due.remove(&inst.id);
            }
            match (before, running) {
                (Some(true), false) => {
                    // No es una caída si el panel lo está deteniendo o reiniciando, si lo acaba de
                    // detener a propósito, o si la operación falló (de eso ya avisó la alerta de
                    // arranque o de despliegue).
                    let expected = app.ops.lock().unwrap().get(&inst.id).is_some_and(|o| {
                        let recent = o.finished.is_some_and(|t| t.elapsed() < Duration::from_secs(120));
                        o.running || (recent && (matches!(o.kind.as_str(), "Detener" | "Forzar cierre") || o.outcome == "error"))
                    });
                    if expected {
                        continue;
                    }
                    app.watch.lock().unwrap().down.insert(inst.id.clone());
                    let next = if inst.auto_restart {
                        format!("El panel la va a volver a iniciar: hasta {} intentos en 15 minutos.", alerts::RESTART_TRIES)
                    } else {
                        "El reinicio automático está apagado: iníciala desde el panel.".to_string()
                    };
                    let body = format!(
                        "La instancia {} estaba encendida y se detuvo sin que nadie lo pidiera desde el panel.\n\nPuede haberse caído (falta de memoria, un error de Java) o haberse detenido fuera del panel. Revisa la consola de la instancia y catalina.out.\n\n{next}",
                        inst.name
                    );
                    notify(&app, alerts::Event::Down, &format!("{}:down", inst.id), &inst.name, &format!("{}: Tomcat se detuvo", inst.name), &body);
                }
                (Some(false), true) if app.watch.lock().unwrap().down.remove(&inst.id) => {
                    let tries = {
                        let mut watch = app.watch.lock().unwrap();
                        watch.gave_up.remove(&inst.id);
                        watch.restarts.remove(&inst.id).map_or(0, |t| t.len())
                    };
                    let how = match tries {
                        0 => String::new(),
                        1 => " El reinicio automático la levantó.".to_string(),
                        n => format!(" El reinicio automático la levantó al intento {n}."),
                    };
                    let body = format!("La instancia {} volvió a estar encendida.{how}", inst.name);
                    notify(&app, alerts::Event::Down, &format!("{}:up", inst.id), &inst.name, &format!("{}: Tomcat volvió", inst.name), &body);
                }
                _ => {}
            }
        }
        {
            let ids: std::collections::HashSet<&str> = instances.iter().map(|i| i.id.as_str()).collect();
            let mut watch = app.watch.lock().unwrap();
            watch.running.retain(|id, _| ids.contains(id.as_str()));
            watch.down.retain(|id| ids.contains(id.as_str()));
            watch.restarts.retain(|id, _| ids.contains(id.as_str()));
            watch.gave_up.retain(|id| ids.contains(id.as_str()));
            watch.certs.retain(|id, _| ids.contains(id.as_str()));
            watch.cert_due.retain(|id, _| ids.contains(id.as_str()));
            watch.log_cleanup.retain(|id, _| ids.contains(id.as_str()));
        }
        restart_fallen(&app, &instances);
        check_certs(&app, &instances).await;
        clean_old_logs(&app, &instances).await;
        // El disco cambia despacio: basta con mirarlo cada 5 minutos.
        if disk_check.elapsed() >= Duration::from_secs(300) {
            disk_check = Instant::now();
            check_disks(&app, &instances);
        }
    }
}

/// Los certificados HTTPS de los Tomcat encendidos: cada 6 horas, o a los 10 minutos si no
/// se pudo leer. Avisa una vez al día cuando falta poco para que venzan.
async fn check_certs(app: &Shared, instances: &[Instance]) {
    for inst in instances {
        let due = {
            let watch = app.watch.lock().unwrap();
            watch.running.get(&inst.id) == Some(&true) && watch.cert_due.get(&inst.id).is_none_or(|t| Instant::now() >= *t)
        };
        if !due {
            continue;
        }
        let Ok(server) = inst.server_xml() else { continue };
        let mut found = Vec::new();
        let mut failed = false;
        for c in server.connectors.iter().filter(|c| c.kind == "https") {
            match certs::fetch(&c.address, c.port).await {
                Ok(cert) => found.push(cert),
                Err(_) => failed = true,
            }
        }
        let wait = if failed { Duration::from_secs(600) } else { Duration::from_secs(6 * 3600) };
        {
            let mut watch = app.watch.lock().unwrap();
            watch.cert_due.insert(inst.id.clone(), Instant::now() + wait);
            // Si no se pudo leer, queda lo de la revisión anterior.
            if !(failed && found.is_empty()) {
                watch.certs.insert(inst.id.clone(), found.clone());
            }
        }
        let limit = app.config.lock().unwrap().alerts.cert_days as i64;
        for cert in found.iter().filter(|c| c.days_left <= limit) {
            let key = format!("{}:cert:{}", inst.id, cert.port);
            if app.watch.lock().unwrap().sent.get(&key).is_some_and(|t| t.elapsed() < alerts::DISK_REMIND) {
                continue;
            }
            let when = cert_when(cert);
            let body = format!(
                "El certificado HTTPS de la instancia {} (puerto {}{}) {when}: el {}.\n\nCuando vence, los navegadores muestran un aviso de seguridad y otros sistemas dejan de conectarse. Renuévalo y cambia el archivo que indica el conector en conf/server.xml; después reinicia Tomcat.",
                inst.name,
                cert.port,
                if cert.subject.is_empty() { String::new() } else { format!(", {}", cert.subject) },
                cert.expires
            );
            notify(app, alerts::Event::Cert, &key, &inst.name, &format!("{}: el certificado HTTPS {when}", inst.name), &body);
        }
    }
}

/// "vence en 12 días", "vence mañana", "vence hoy" o "venció hace 3 días".
fn cert_when(c: &certs::Cert) -> String {
    match c.days_left {
        d if d < -1 => format!("venció hace {} días", -d),
        -1 => "ya venció".into(),
        0 => "vence hoy".into(),
        1 => "vence mañana".into(),
        d => format!("vence en {d} días"),
    }
}

/// Cada 15 segundos, una muestra de CPU y memoria de cada Tomcat encendido.
async fn sample_loop(app: Shared) {
    let mut tick = tokio::time::interval(Duration::from_secs(metrics::INTERVAL));
    let mut n: u64 = 0;
    loop {
        tick.tick().await;
        let instances = app.config.lock().unwrap().instances.clone();
        let shared = app.clone();
        let list = instances.clone();
        let _ = tokio::task::spawn_blocking(move || shared.sampler.lock().unwrap().sample(&list)).await;
        // Las sesiones, cada minuto y solo de los Tomcat encendidos con acceso al Manager.
        if n.is_multiple_of(metrics::SESSIONS_EVERY / metrics::INTERVAL) {
            // El historial al archivo, cada minuto: así un reinicio del panel no lo borra.
            if n > 0 {
                let shared = app.clone();
                let _ = tokio::task::spawn_blocking(move || save_metrics(&shared)).await;
            }
            for inst in &instances {
                if !tomcat::is_running(inst).await {
                    continue;
                }
                if !sessions::configured(inst) {
                    app.sampler.lock().unwrap().session_note.insert(inst.id.clone(), "Configura el acceso al Manager en Ajustes para ver las sesiones.".into());
                    continue;
                }
                match sessions::counts(inst).await {
                    Ok(counts) => app.sampler.lock().unwrap().record_sessions(&inst.id, counts),
                    Err(e) => {
                        app.sampler.lock().unwrap().session_note.insert(inst.id.clone(), format!("No pude leer las sesiones del Manager: {e}"));
                    }
                }
            }
        }
        n += 1;
    }
}

/// Escribe el historial de métricas en panel-data/metrics.json, sin dejarlo a medias.
fn save_metrics(app: &App) {
    let text = app.sampler.lock().unwrap().snapshot();
    let (path, tmp) = (app.dir.join("metrics.json"), app.dir.join("metrics.json.tmp"));
    if fs::write(&tmp, text).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

/// Al cerrar el panel con Ctrl+C o al detenerlo el sistema, guarda el historial antes de salir.
async fn save_on_exit(app: Shared) {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("señal TERM");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    save_metrics(&app);
    std::process::exit(0);
}

#[derive(Deserialize)]
struct MetricsQuery {
    #[serde(default = "one_hour")]
    hours: i64,
}

fn one_hour() -> i64 {
    1
}

async fn instance_metrics(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<MetricsQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if ![1, 6, 24].contains(&q.hours) {
        return Err("El rango va de 1, 6 o 24 horas.".to_string().into());
    }
    let sampler = app.sampler.lock().unwrap();
    let points: Vec<Value> = sampler.series(&inst.id, q.hours).iter().map(|s| json!([s.t, (s.cpu as f64 * 10.0).round() / 10.0, s.mem])).collect();
    // Sesiones: la lista de apps y, por punto, cuántas tiene cada una en ese orden.
    let session_list = sampler.session_series(&inst.id, q.hours);
    let mut apps: Vec<String> = session_list.iter().flat_map(|s| s.apps.iter().map(|a| a.0.clone())).collect();
    apps.sort();
    apps.dedup();
    let session_points: Vec<Value> = session_list
        .iter()
        .map(|s| json!([s.t, apps.iter().map(|a| s.apps.iter().find(|x| &x.0 == a).map_or(0, |x| x.1)).collect::<Vec<_>>()]))
        .collect();
    Ok(Json(json!({
        "interval": metrics::INTERVAL,
        "hours": q.hours,
        "since": sampler.started,
        "now": chrono::Utc::now().timestamp(),
        "cpus": sampler.cpus(),
        "total_mem": total_memory_mb() * 1024 * 1024,
        "heap": sampler.heap(&inst.id),
        "points": points,
        "sessions": {
            "every": metrics::SESSIONS_EVERY,
            "apps": apps,
            "points": session_points,
            "note": if sessions::configured(&inst) { sampler.session_note.get(&inst.id).cloned() } else { Some("Configura el acceso al Manager en Ajustes para ver las sesiones.".into()) },
        },
    })))
}

/// CPU y memoria de todas las instancias que ve la persona, para compararlas en Inicio.
/// Los tiempos van redondeados al tramo, así las capas de memoria se pueden apilar.
async fn metrics_overview(State(app): State<Shared>, Query(q): Query<MetricsQuery>) -> Res<Json<Value>> {
    if ![1, 6, 24].contains(&q.hours) {
        return Err("El rango va de 1, 6 o 24 horas.".to_string().into());
    }
    let account = app.account(&current_user());
    let instances: Vec<Instance> = app.config.lock().unwrap().instances.iter().filter(|i| account.as_ref().is_some_and(|a| a.sees(&i.id))).cloned().collect();
    let sampler = app.sampler.lock().unwrap();
    let step = ((q.hours * 3600) / 360).max(metrics::INTERVAL as i64);
    let list: Vec<Value> = instances
        .iter()
        .map(|i| {
            let points: Vec<Value> = sampler
                .series(&i.id, q.hours)
                .iter()
                .map(|s| json!([s.t.div_euclid(step) * step, (s.cpu as f64 * 10.0).round() / 10.0, s.mem]))
                .collect();
            json!({ "id": i.id, "name": i.name, "points": points })
        })
        .collect();
    Ok(Json(json!({
        "hours": q.hours,
        "step": step,
        "since": sampler.started,
        "now": chrono::Utc::now().timestamp(),
        "cpus": sampler.cpus(),
        "total_mem": total_memory_mb() * 1024 * 1024,
        "instances": list,
    })))
}

const AUTO_RESTART: &str = "Reinicio automático";
const START_WITH_PANEL: &str = "Encender al iniciar el panel";

/// Las instancias caídas con reinicio automático: un intento por minuto, hasta 3 en 15 minutos.
fn restart_fallen(app: &Shared, instances: &[Instance]) {
    for inst in instances.iter().filter(|i| i.auto_restart) {
        let busy = app.ops.lock().unwrap().get(&inst.id).is_some_and(|o| o.running);
        let turn = {
            let mut watch = app.watch.lock().unwrap();
            let fallen = watch.down.contains(&inst.id) && watch.running.get(&inst.id) == Some(&false);
            if !fallen || busy || watch.gave_up.contains(&inst.id) {
                continue;
            }
            let turn = watch.restart_turn(&inst.id);
            if turn == alerts::Turn::GiveUp {
                watch.gave_up.insert(inst.id.clone());
            }
            turn
        };
        match turn {
            alerts::Turn::Now => {
                let _ = start_as_system(app, inst.clone(), AUTO_RESTART);
            }
            alerts::Turn::Wait => {}
            alerts::Turn::GiveUp => {
                let detail = format!("Se intentó {} veces en 15 minutos y no quedó encendida. Ya no lo intenta hasta que alguien la inicie.", alerts::RESTART_TRIES);
                app.log_as("sistema", &inst.name, AUTO_RESTART, "error", &detail);
                let body = format!("{}\n\nRevisa la consola de la instancia {} en el panel: puede faltar memoria, haber un puerto ocupado o un error en una app.", detail, inst.name);
                notify(app, alerts::Event::Down, &format!("{}:giveup", inst.id), &inst.name, &format!("{}: el reinicio automático no la levantó", inst.name), &body);
            }
        }
    }
}

/// Inicia Tomcat como usuario «sistema», comprobando antes la configuración.
fn start_as_system(app: &Shared, inst: Instance, kind: &str) -> Res<Json<Value>> {
    WHO.sync_scope(Who { user: "sistema".into(), ip: String::new() }, || {
        run_op(app, inst, kind.into(), |inst, rep| async move {
            rep.step("Comprobando la configuración");
            match tomcat::configtest(&inst).await {
                tomcat::Check::Ok => {}
                tomcat::Check::Skipped(why) => rep.step(&format!("No se pudo comprobar la configuración: {why}")),
                tomcat::Check::Failed(lines) => {
                    let first = lines.first().cloned().unwrap_or_default();
                    rep.config_errors(lines);
                    return Err(format!("La configuración tiene errores y Tomcat no arrancaría: no se intentó iniciarlo. {first}"));
                }
            }
            rep.step("Iniciando Tomcat");
            let started = tomcat::start(&inst).await?;
            tomcat::wait_ready(&inst, &started, None).await
        })
    })
}

/// Al arrancar el panel: enciende, de a una, las instancias marcadas que estén apagadas.
async fn start_marked(app: Shared) {
    let marked: Vec<Instance> = app.config.lock().unwrap().instances.iter().filter(|i| i.start_with_panel).cloned().collect();
    for inst in marked {
        if tomcat::is_running(&inst).await {
            continue;
        }
        println!("Encendiendo {}…", inst.name);
        if start_as_system(&app, inst.clone(), START_WITH_PANEL).is_err() {
            continue;
        }
        // Espera a que termine antes de seguir con la otra, para no arrancar todas juntas.
        for _ in 0..300 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if !app.ops.lock().unwrap().get(&inst.id).is_some_and(|o| o.running) {
                break;
            }
        }
    }
}

fn check_disks(app: &Shared, instances: &[Instance]) {
    let limit = app.config.lock().unwrap().alerts.disk_percent;
    let mut folders: Vec<PathBuf> = instances.iter().map(|i| i.base_dir()).collect();
    folders.push(app.dir.clone());
    for (disk, used_by) in alerts::disks_for(&folders) {
        let mut watch = app.watch.lock().unwrap();
        if disk.percent < limit.saturating_sub(2) {
            watch.disks.remove(&disk.mount);
            continue;
        }
        if disk.percent < limit || watch.disks.get(&disk.mount).is_some_and(|t| t.elapsed() < alerts::DISK_REMIND) {
            continue;
        }
        watch.disks.insert(disk.mount.clone(), Instant::now());
        drop(watch);
        let mut names: Vec<String> = instances.iter().filter(|i| used_by.iter().any(|f| fs::canonicalize(i.base_dir()).is_ok_and(|b| &b == f))).map(|i| i.name.clone()).collect();
        if used_by.iter().any(|f| fs::canonicalize(&app.dir).is_ok_and(|d| &d == f)) {
            names.push(format!("los datos del panel ({})", app.dir.display()));
        }
        let body = format!(
            "El disco {} está al {} % (quedan {} de {}).\n\nLo usan: {}.\n\nCuando se llena, Tomcat no puede escribir logs ni desplegar WAR. Libera espacio: logs viejos, respaldos de apps (panel-backups) o versiones de Tomcat que no uses.",
            alerts::shown_path(&disk.mount),
            disk.percent,
            alerts::gib(disk.available),
            alerts::gib(disk.total),
            names.join(", ")
        );
        notify(app, alerts::Event::Disk, &format!("disk:{}", disk.mount.display()), "", &format!("disco al {} % en {}", disk.percent, alerts::host_name()), &body);
    }
}

#[derive(Deserialize)]
struct AlertsBody {
    #[serde(flatten)]
    alerts: alerts::Alerts,
}

/// Lo que ve el navegador: todo menos la contraseña, la URL del webhook y el token del bot.
fn alerts_json(a: &alerts::Alerts) -> Value {
    let mut v = json!(a);
    v["smtp"]["password"] = json!("");
    v["smtp"]["password_set"] = json!(!a.smtp.password.is_empty());
    v["webhook"]["url"] = json!("");
    v["webhook"]["url_set"] = json!(!a.webhook.url.is_empty());
    v["webhook"]["url_host"] = json!(channels::shown_host(&a.webhook.url));
    v["telegram"]["token"] = json!("");
    v["telegram"]["token_set"] = json!(!a.telegram.token.is_empty());
    v
}

async fn get_alerts(State(app): State<Shared>) -> Res<Json<Value>> {
    let cfg = app.config.lock().unwrap().alerts.clone();
    Ok(Json(alerts_json(&cfg)))
}

/// Lo del formulario, con la contraseña, la URL y el token guardados si se dejaron vacíos.
fn alerts_from(app: &App, b: AlertsBody) -> Result<alerts::Alerts, String> {
    let mut a = b.alerts;
    let saved = app.config.lock().unwrap().alerts.clone();
    if a.smtp.password.is_empty() {
        a.smtp.password = saved.smtp.password;
    }
    if a.smtp.username.trim().is_empty() {
        a.smtp.password.clear();
    }
    if a.webhook.url.trim().is_empty() {
        a.webhook.url = saved.webhook.url;
    }
    if a.telegram.token.trim().is_empty() {
        a.telegram.token = saved.telegram.token;
    }
    a.validate()?;
    Ok(a)
}

/// Para el historial: por dónde salen, sin secretos.
fn channels_text(a: &alerts::Alerts) -> String {
    let mut parts = Vec::new();
    if a.email {
        parts.push(format!("correo por {}:{} a {} {}", a.smtp.host, a.smtp.port, a.recipients.len(), if a.recipients.len() == 1 { "destinatario" } else { "destinatarios" }));
    }
    if a.webhook.enabled {
        parts.push(format!("{} ({})", a.webhook.kind.label(), channels::shown_host(&a.webhook.url)));
    }
    if a.telegram.enabled {
        parts.push(format!("Telegram (chat {})", a.telegram.chat_id));
    }
    if parts.is_empty() { "sin canales".into() } else { parts.join(" · ") }
}

async fn save_alerts(State(app): State<Shared>, Json(b): Json<AlertsBody>) -> Res<Json<Value>> {
    let a = alerts_from(&app, b)?;
    let detail = format!("{} · {}", if a.enabled { "activadas" } else { "desactivadas" }, channels_text(&a));
    {
        let mut config = app.config.lock().unwrap();
        config.alerts = a.clone();
        app.save(&config)?;
    }
    app.log_action("", "Cambiar alertas", "ok", &detail);
    Ok(Json(alerts_json(&a)))
}

#[derive(Deserialize)]
struct TestQuery {
    channel: Option<alerts::Channel>,
}

/// Mensaje de prueba por un canal, con lo que está en el formulario y sin guardarlo.
async fn test_alerts(State(app): State<Shared>, Query(q): Query<TestQuery>, Json(b): Json<AlertsBody>) -> Res<Json<Value>> {
    let channel = q.channel.unwrap_or(alerts::Channel::Email);
    let a = alerts_from(&app, b)?;
    if let Some(what) = a.missing(channel) {
        return Err(format!("Para probar por {} falta {what}.", channel.name()).into());
    }
    let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let body = format!(
        "Es una prueba de Tomcat Panel, enviada por {}. Si la recibes, las alertas van a llegar aquí.\n\nServidor: {}\nFecha: {time}",
        current_user(),
        alerts::host_name(),
    );
    let message = channels::Message { event: "test", instance: "", title: "Mensaje de prueba", body: &body };
    let action = format!("Probar alertas por {}", channel.name());
    match deliver(&a, channel, &message, &time).await {
        Ok(to) => {
            app.log_action("", &action, "ok", &to);
            Ok(Json(json!({ "ok": true, "to": to })))
        }
        Err(e) => {
            app.log_action("", &action, "error", &e);
            Err(e.into())
        }
    }
}

// ---------- Sesión ----------

fn session_of(headers: &HeaderMap) -> Option<String> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|c| c.trim().strip_prefix("panel=").map(String::from))
}

fn client_ip(app: &App, addr: SocketAddr, headers: &HeaderMap) -> String {
    if app.trust_proxy {
        // El proxy agrega la IP del cliente al final; lo anterior lo puede escribir cualquiera.
        let forwarded = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()).and_then(|v| v.rsplit(',').next());
        if let Some(ip) = forwarded.map(str::trim).filter(|ip| ip.parse::<std::net::IpAddr>().is_ok()) {
            return ip.to_string();
        }
    }
    addr.ip().to_string()
}

async fn guard(State(app): State<Shared>, ConnectInfo(addr): ConnectInfo<SocketAddr>, req: Request, next: Next) -> Response {
    let ip = client_ip(&app, addr, req.headers());
    let path = req.uri().path().to_string(); // ya sin el prefijo /api
    // Despliegue desde CI/CD: con token, sin sesión ni cookie, así que no hay CSRF posible.
    if path == "/deploy" || path.starts_with("/deploy/") {
        return token_guard(app, ip, path, req, next).await;
    }
    // Un formulario de otro sitio no puede mandar este encabezado (CSRF).
    if req.method() != Method::GET && !req.headers().contains_key("x-panel") {
        return Fail(StatusCode::FORBIDDEN, "Petición rechazada.".into()).into_response();
    }
    if path == "/login" {
        return WHO.scope(Who { user: String::new(), ip }, next.run(req)).await;
    }
    // Las consultas automáticas (GET sin x-active) no cuentan como actividad.
    let active = req.method() != Method::GET || req.headers().contains_key("x-active");
    let sensitive = accounts::sensitive(req.method(), &path, req.uri().query().unwrap_or(""));
    let mut confirmed = false;
    let user = match session_of(req.headers()) {
        None => None,
        Some(token) => {
            let mut sessions = app.sessions.lock().unwrap();
            sessions.retain(|_, s| s.started.elapsed() < SESSION && s.active.elapsed() < idle() + Duration::from_secs(3600));
            match sessions.get_mut(&token) {
                Some(s) if s.active.elapsed() >= idle() => {
                    sessions.remove(&token);
                    return Fail(StatusCode::UNAUTHORIZED, "Tu sesión se cerró tras 30 minutos sin actividad.".into()).into_response();
                }
                Some(s) if s.started.elapsed() >= SESSION => None,
                Some(s) => {
                    if active {
                        s.active = Instant::now();
                    }
                    confirmed = s.confirmed.is_some_and(|t| t.elapsed() < accounts::CONFIRM_FOR);
                    Some(s.user.clone())
                }
                None => None,
            }
        }
    };
    // El rol se lee en cada petición: un cambio de rol vale al momento.
    let Some(account) = user.and_then(|u| app.account(&u)) else {
        return Fail(StatusCode::UNAUTHORIZED, "Inicia sesión.".into()).into_response();
    };
    if account.disabled {
        return Fail(StatusCode::UNAUTHORIZED, "Tu cuenta fue desactivada.".into()).into_response();
    }
    if account.must_change && !accounts::allowed_while_temporary(&path) {
        return Fail(StatusCode::FORBIDDEN, "Cambia tu contraseña temporal para seguir.".into()).into_response();
    }
    if accounts::instance_in_path(&path).is_some_and(|id| !account.sees(id)) {
        return Fail(StatusCode::FORBIDDEN, "No tienes acceso a esa instancia.".into()).into_response();
    }
    let need = accounts::required(req.method(), &path, req.uri().query().unwrap_or(""));
    if account.role < need {
        let msg = format!("Tu rol ({}) no permite esta acción: hace falta {}.", account.role.name(), need.name());
        return Fail(StatusCode::FORBIDDEN, msg).into_response();
    }
    // El rol alcanza, pero una acción delicada pide además la contraseña reciente.
    if sensitive && !confirmed {
        let body = json!({ "error": "Confirma tu contraseña para seguir.", "reauth": true });
        return (StatusCode::FORBIDDEN, Json(body)).into_response();
    }
    WHO.scope(Who { user: account.username, ip }, next.run(req)).await
}

/// Comprueba el token de `Authorization: Bearer` y que pueda desplegar en esa instancia.
async fn token_guard(app: Shared, ip: String, path: String, req: Request, next: Next) -> Response {
    let keys = [(format!("tok:{ip}"), MAX_FAILS_IP)];
    if let Some(left) = app.failures.lock().unwrap().locked(&keys) {
        let msg = format!("Demasiados tokens no válidos desde esta IP. Vuelve a intentarlo en {} min.", minutes(left));
        return Fail(StatusCode::TOO_MANY_REQUESTS, msg).into_response();
    }
    let header = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    let found = tokens::find(&app.config.lock().unwrap().tokens, header).cloned();
    let who = Who { user: found.as_ref().map(|t| format!("token:{}", t.name)).unwrap_or_default(), ip };
    let Some(token) = found else {
        tokio::time::sleep(Duration::from_secs(1)).await;
        app.failures.lock().unwrap().fail(&keys);
        WHO.scope(who, async { app.log_action("", "Desplegar con token", "error", "Token no válido") }).await;
        return Fail(StatusCode::UNAUTHORIZED, "Token no válido. Mándalo en el encabezado «Authorization: Bearer tp_…».".into()).into_response();
    };
    app.failures.lock().unwrap().clear(&keys[0].0);
    // En /deploy (varias instancias) cada una se revisa al armar el despliegue.
    let id = path.trim_start_matches("/deploy").trim_start_matches('/').split('/').next().unwrap_or("").to_string();
    if !id.is_empty() && !token.allows(&id) {
        return Fail(StatusCode::FORBIDDEN, "Este token no puede desplegar en esa instancia.".into()).into_response();
    }
    {
        let mut config = app.config.lock().unwrap();
        if let Some(t) = config.tokens.iter_mut().find(|t| t.id == token.id) {
            t.last_used = Some(chrono::Local::now().format("%Y-%m-%d %H:%M").to_string());
        }
        let _ = app.save(&config);
    }
    WHO.scope(who, next.run(req)).await
}

#[derive(Deserialize)]
struct Login {
    #[serde(default)]
    username: String,
    password: String,
}

fn minutes(d: Duration) -> u64 {
    d.as_secs().div_ceil(60).max(1)
}

async fn login(State(app): State<Shared>, Json(body): Json<Login>) -> Res<Response> {
    // De uno en uno y con pausa al fallar, para frenar intentos por fuerza bruta.
    let _turn = app.login.lock().await;
    let username = body.username.trim().to_string();
    // Solo se anota un nombre con forma de usuario: el campo lo escribe cualquiera.
    let shown = if accounts::check_username(&username).is_ok() { username.clone() } else { String::new() };
    let ip = current_ip();
    // Usuario e IP juntos: así nadie bloquea tu cuenta desde otra máquina.
    let keys = [(format!("u:{}|{ip}", username.to_lowercase()), MAX_FAILS_USER), (format!("ip:{ip}"), MAX_FAILS_IP)];
    if let Some(left) = app.failures.lock().unwrap().locked(&keys) {
        app.log_as(&shown, "", "Inicio de sesión", "error", "Bloqueado por intentos fallidos");
        let msg = format!("Demasiados intentos fallidos. Vuelve a intentarlo en {} min.", minutes(left));
        return Err(Fail(StatusCode::TOO_MANY_REQUESTS, msg));
    }
    let account = app.account(&username);
    let hash = account.as_ref().map_or_else(|| accounts::dummy_hash().to_string(), |a| a.hash.clone());
    let ok = tokio::task::spawn_blocking(move || accounts::verify(&hash, &body.password)).await.unwrap_or(false);
    let Some(account) = account.filter(|_| ok) else {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (count, locked) = app.failures.lock().unwrap().fail(&keys);
        if locked {
            app.log_as(&shown, "", "Inicio de sesión", "error", &format!("Usuario o contraseña incorrectos. Bloqueado {} min", minutes(accounts::LOCK_FOR)));
            let msg = format!("Demasiados intentos fallidos. Vuelve a intentarlo en {} min.", minutes(accounts::LOCK_FOR));
            return Err(Fail(StatusCode::TOO_MANY_REQUESTS, msg));
        }
        app.log_as(&shown, "", "Inicio de sesión", "error", &format!("Usuario o contraseña incorrectos ({count} de {MAX_FAILS_USER})"));
        return Err(Fail(StatusCode::UNAUTHORIZED, "Usuario o contraseña incorrectos.".into()));
    };
    app.failures.lock().unwrap().clear(&keys[0].0);
    // Solo se dice después de comprobar la contraseña: así no delata qué cuentas existen.
    if account.disabled {
        app.log_as(&account.username, "", "Inicio de sesión", "error", "Cuenta desactivada");
        return Err(Fail(StatusCode::FORBIDDEN, "Esta cuenta está desactivada. Pide a un admin que la active.".into()));
    }
    let token = random(48);
    let now = Instant::now();
    app.sessions.lock().unwrap().insert(token.clone(), Session { user: account.username.clone(), started: now, active: now, confirmed: None });
    app.log_as(&account.username, "", "Inicio de sesión", "ok", if account.must_change { "Con contraseña temporal" } else { "" });
    let secure = if app.tls { "; Secure" } else { "" };
    let cookie = format!("panel={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}{secure}", SESSION.as_secs());
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true, "must_change": account.must_change }))).into_response())
}

async fn logout(State(app): State<Shared>, headers: HeaderMap) -> Json<Value> {
    if let Some(token) = session_of(&headers) {
        app.sessions.lock().unwrap().remove(&token);
    }
    Json(json!({ "ok": true }))
}

// ---------- Usuarios del panel ----------

fn account_json(a: &Account) -> Value {
    json!({ "username": a.username, "role": a.role, "role_name": a.role.name(), "must_change": a.must_change, "instances": a.instances, "disabled": a.disabled, "toured": a.toured })
}

async fn me(State(app): State<Shared>) -> Res<Json<Value>> {
    let user = current_user();
    let config = app.config.lock().unwrap();
    let account = config.users.iter().find(|a| a.username == user).ok_or(Fail(StatusCode::UNAUTHORIZED, "Inicia sesión.".into()))?;
    let mut v = account_json(account);
    v["version"] = json!(env!("CARGO_PKG_VERSION"));
    Ok(Json(v))
}

/// El tour de bienvenida terminó o se saltó: no se vuelve a abrir solo.
async fn tour_done(State(app): State<Shared>) -> Res<Json<Value>> {
    let user = current_user();
    let mut config = app.config.lock().unwrap();
    if let Some(a) = config.users.iter_mut().find(|a| a.username == user) {
        if !a.toured {
            a.toured = true;
            app.save(&config)?;
        }
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct OwnPassword {
    current: String,
    new: String,
}

async fn change_own_password(State(app): State<Shared>, headers: HeaderMap, Json(b): Json<OwnPassword>) -> Res<Json<Value>> {
    let user = current_user();
    accounts::check_password(&b.new)?;
    if b.new == b.current {
        return Err("La contraseña nueva tiene que ser distinta de la actual.".to_string().into());
    }
    let hash = app.config.lock().unwrap().users.iter().find(|a| a.username == user).map(|a| a.hash.clone()).unwrap_or_default();
    let (current, new) = (b.current.clone(), b.new.clone());
    let (ok, new_hash) = tokio::task::spawn_blocking(move || (accounts::verify(&hash, &current), accounts::hash(&new)))
        .await
        .map_err(|_| "Error interno del panel.".to_string())?;
    if !ok {
        tokio::time::sleep(Duration::from_secs(1)).await;
        app.log_action("", "Cambiar mi contraseña", "error", "La contraseña actual no coincide");
        return Err("La contraseña actual no es correcta.".to_string().into());
    }
    {
        let mut config = app.config.lock().unwrap();
        let account = config.users.iter_mut().find(|a| a.username == user).ok_or("Ese usuario ya no existe.".to_string())?;
        account.hash = new_hash;
        account.must_change = false;
        app.save(&config)?;
    }
    // Las demás sesiones de este usuario se cierran: si alguien conocía la anterior, deja de servir.
    app.end_sessions(&user, session_of(&headers).as_deref());
    app.log_action("", "Cambiar mi contraseña", "ok", "");
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct Confirm {
    password: String,
}

/// Vuelve a pedir la contraseña antes de una acción delicada. Los fallos cuentan para el
/// mismo bloqueo que el inicio de sesión.
async fn confirm_password(State(app): State<Shared>, headers: HeaderMap, Json(b): Json<Confirm>) -> Res<Json<Value>> {
    let _turn = app.login.lock().await;
    let user = current_user();
    let ip = current_ip();
    let keys = [(format!("u:{}|{ip}", user.to_lowercase()), MAX_FAILS_USER), (format!("ip:{ip}"), MAX_FAILS_IP)];
    if let Some(left) = app.failures.lock().unwrap().locked(&keys) {
        let msg = format!("Demasiados intentos fallidos. Vuelve a intentarlo en {} min.", minutes(left));
        return Err(Fail(StatusCode::TOO_MANY_REQUESTS, msg));
    }
    let hash = app.account(&user).map(|a| a.hash).unwrap_or_default();
    let ok = tokio::task::spawn_blocking(move || accounts::verify(&hash, &b.password)).await.unwrap_or(false);
    if !ok {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (count, locked) = app.failures.lock().unwrap().fail(&keys);
        if locked {
            app.log_action("", "Confirmar contraseña", "error", &format!("Contraseña incorrecta. Bloqueado {} min", minutes(accounts::LOCK_FOR)));
            let msg = format!("Demasiados intentos fallidos. Vuelve a intentarlo en {} min.", minutes(accounts::LOCK_FOR));
            return Err(Fail(StatusCode::TOO_MANY_REQUESTS, msg));
        }
        app.log_action("", "Confirmar contraseña", "error", &format!("Contraseña incorrecta ({count} de {MAX_FAILS_USER})"));
        return Err("La contraseña no es correcta.".to_string().into());
    }
    app.failures.lock().unwrap().clear(&keys[0].0);
    if let Some(token) = session_of(&headers) {
        if let Some(s) = app.sessions.lock().unwrap().get_mut(&token) {
            s.confirmed = Some(Instant::now());
        }
    }
    Ok(Json(json!({ "ok": true, "minutes": minutes(accounts::CONFIRM_FOR) })))
}

async fn list_accounts(State(app): State<Shared>) -> Json<Value> {
    let me = current_user();
    let mut active: HashMap<String, usize> = HashMap::new();
    for s in app.sessions.lock().unwrap().values() {
        if s.started.elapsed() < SESSION && s.active.elapsed() < idle() {
            *active.entry(s.user.clone()).or_default() += 1;
        }
    }
    let config = app.config.lock().unwrap();
    let rows: Vec<Value> = config
        .users
        .iter()
        .map(|a| {
            let mut v = account_json(a);
            v["sessions"] = json!(active.get(&a.username).copied().unwrap_or(0));
            v["me"] = json!(a.username == me);
            v
        })
        .collect();
    Json(json!(rows))
}

#[derive(Deserialize)]
struct NewAccount {
    username: String,
    role: Role,
}

async fn add_account(State(app): State<Shared>, Json(b): Json<NewAccount>) -> Res<Json<Value>> {
    let username = b.username.trim().to_string();
    accounts::check_username(&username)?;
    let password = random(16);
    let pw = password.clone();
    let hash = tokio::task::spawn_blocking(move || accounts::hash(&pw)).await.map_err(|_| "Error interno del panel.".to_string())?;
    {
        let mut config = app.config.lock().unwrap();
        if config.users.iter().any(|a| a.username.eq_ignore_ascii_case(&username)) {
            return Err(format!("Ya existe el usuario {username}.").into());
        }
        config.users.push(Account { username: username.clone(), hash, role: b.role, must_change: true, instances: None, disabled: false, toured: false });
        app.save(&config)?;
    }
    app.log_action("", &format!("Crear usuario del panel {username}"), "ok", b.role.name());
    Ok(Json(json!({ "password": password })))
}

/// Admins que pueden entrar: siempre tiene que quedar al menos uno.
fn admins(config: &Config) -> usize {
    config.users.iter().filter(|a| a.role == Role::Admin && !a.disabled).count()
}

#[derive(Deserialize)]
struct RoleBody {
    role: Role,
}

async fn set_role(State(app): State<Shared>, Path(name): Path<String>, Json(b): Json<RoleBody>) -> Res<Json<Value>> {
    let old = {
        let mut config = app.config.lock().unwrap();
        let last_admin = admins(&config) == 1;
        let account = config.users.iter_mut().find(|a| a.username == name).ok_or(Fail(StatusCode::NOT_FOUND, "Ese usuario ya no existe.".into()))?;
        if account.role == Role::Admin && !account.disabled && b.role != Role::Admin && last_admin {
            return Err("Es el único admin: dale el rol de admin a otro usuario antes.".to_string().into());
        }
        let old = std::mem::replace(&mut account.role, b.role);
        app.save(&config)?;
        old
    };
    app.log_action("", &format!("Cambiar rol de {name}"), "ok", &format!("{} → {}", old.name(), b.role.name()));
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct InstancesBody {
    /// Sin lista: todas las instancias.
    instances: Option<Vec<String>>,
}

async fn set_account_instances(State(app): State<Shared>, Path(name): Path<String>, Json(b): Json<InstancesBody>) -> Res<Json<Value>> {
    let detail = {
        let mut config = app.config.lock().unwrap();
        let names: HashMap<String, String> = config.instances.iter().map(|i| (i.id.clone(), i.name.clone())).collect();
        if let Some(list) = &b.instances {
            if let Some(bad) = list.iter().find(|id| !names.contains_key(*id)) {
                return Err(format!("La instancia {bad} ya no está registrada.").into());
            }
        }
        let account = config.users.iter_mut().find(|a| a.username == name).ok_or(Fail(StatusCode::NOT_FOUND, "Ese usuario ya no existe.".into()))?;
        if account.role == Role::Admin {
            return Err("Un admin ve todas las instancias: cambia antes su rol.".to_string().into());
        }
        account.instances = b.instances.clone();
        let detail = match &b.instances {
            None => "Todas".to_string(),
            Some(l) if l.is_empty() => "Ninguna".to_string(),
            Some(l) => l.iter().map(|id| names[id].clone()).collect::<Vec<_>>().join(", "),
        };
        app.save(&config)?;
        detail
    };
    app.log_action("", &format!("Cambiar instancias de {name}"), "ok", &detail);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ActiveBody {
    active: bool,
}

async fn set_account_active(State(app): State<Shared>, Path(name): Path<String>, Json(b): Json<ActiveBody>) -> Res<Json<Value>> {
    if name == current_user() && !b.active {
        return Err("No puedes desactivar tu propia cuenta: pídeselo a otro admin.".to_string().into());
    }
    {
        let mut config = app.config.lock().unwrap();
        let last_admin = admins(&config) == 1;
        let account = config.users.iter_mut().find(|a| a.username == name).ok_or(Fail(StatusCode::NOT_FOUND, "Ese usuario ya no existe.".into()))?;
        if account.disabled == !b.active {
            return Ok(Json(json!({ "ok": true })));
        }
        if !b.active && account.role == Role::Admin && last_admin {
            return Err("Es el único admin activo: no se puede desactivar.".to_string().into());
        }
        account.disabled = !b.active;
        app.save(&config)?;
    }
    if b.active {
        app.log_action("", &format!("Activar usuario del panel {name}"), "ok", "");
    } else {
        app.end_sessions(&name, None);
        app.log_action("", &format!("Desactivar usuario del panel {name}"), "ok", "Sesiones cerradas");
    }
    Ok(Json(json!({ "ok": true })))
}

async fn reset_account(State(app): State<Shared>, Path(name): Path<String>) -> Res<Json<Value>> {
    if name == current_user() {
        return Err("Para tu propia contraseña usa «Cambiar mi contraseña».".to_string().into());
    }
    let password = random(16);
    let pw = password.clone();
    let hash = tokio::task::spawn_blocking(move || accounts::hash(&pw)).await.map_err(|_| "Error interno del panel.".to_string())?;
    {
        let mut config = app.config.lock().unwrap();
        let account = config.users.iter_mut().find(|a| a.username == name).ok_or(Fail(StatusCode::NOT_FOUND, "Ese usuario ya no existe.".into()))?;
        account.hash = hash;
        account.must_change = true;
        app.save(&config)?;
    }
    app.end_sessions(&name, None);
    app.log_action("", &format!("Restablecer contraseña de {name}"), "ok", "Sesiones cerradas");
    Ok(Json(json!({ "password": password })))
}

async fn delete_account(State(app): State<Shared>, Path(name): Path<String>) -> Res<Json<Value>> {
    if name == current_user() {
        return Err("No puedes borrar tu propio usuario: pídeselo a otro admin.".to_string().into());
    }
    {
        let mut config = app.config.lock().unwrap();
        let Some(pos) = config.users.iter().position(|a| a.username == name) else {
            return Err(Fail(StatusCode::NOT_FOUND, "Ese usuario ya no existe.".into()));
        };
        if config.users[pos].role == Role::Admin && !config.users[pos].disabled && admins(&config) == 1 {
            return Err("Es el único admin: no se puede borrar.".to_string().into());
        }
        config.users.remove(pos);
        app.save(&config)?;
    }
    app.end_sessions(&name, None);
    app.log_action("", &format!("Borrar usuario del panel {name}"), "ok", "Sesiones cerradas");
    Ok(Json(json!({ "ok": true })))
}

// ---------- Instancias ----------

async fn list_instances(State(app): State<Shared>) -> Json<Value> {
    let account = app.account(&current_user());
    let mut instances = app.config.lock().unwrap().instances.clone();
    instances.retain(|i| account.as_ref().is_some_and(|a| a.sees(&i.id)));
    let mut services = HashMap::new();
    for i in instances.iter().filter(|i| !i.service.is_empty()) {
        services.insert(i.id.clone(), tomcat::service_running(&i.service).await);
    }
    let ops = app.ops.lock().unwrap().clone();
    let owned: Vec<bool> = instances.iter().map(|i| owned_base(&app, i).is_some()).collect();
    let cert_days = app.config.lock().unwrap().alerts.cert_days as i64;
    let certs = app.watch.lock().unwrap().certs.clone();
    let rows = tokio::task::spawn_blocking(move || {
        let procs = tomcat::scan();
        let xmls: Vec<_> = instances.iter().map(|i| i.server_xml()).collect();
        let ports = |x: &tomcat::ServerXml| -> Vec<u16> {
            x.connectors.iter().map(|c| c.port).chain(x.shutdown).collect()
        };
        let running: Vec<bool> = instances
            .iter()
            .map(|i| services.get(&i.id).copied().unwrap_or_else(|| tomcat::find_in(&procs, i).is_some()))
            .collect();
        instances
            .iter()
            .zip(owned)
            .enumerate()
            .map(|(n, (i, owned))| {
                let proc = tomcat::find_in(&procs, i);
                let mut warnings = Vec::new();
                // Si otra instancia registrada y encendida tiene el puerto, ya se sabe quién lo ocupa.
                let mut held_by_known = false;
                match &xmls[n] {
                    Err(e) => warnings.push(e.clone()),
                    Ok(mine) => {
                        if cfg!(windows) && mine.shutdown_disabled && i.service.is_empty() {
                            warnings.push(
                                "El puerto de apagado está desactivado en conf/server.xml: para detener este Tomcat habrá que forzar el cierre. Actívalo en 127.0.0.1 o instálalo como servicio."
                                    .to_string(),
                            );
                        }
                        for (m, other) in xmls.iter().enumerate().filter(|(m, _)| *m != n) {
                            let Ok(other) = other else { continue };
                            for p in ports(mine).iter().filter(|p| ports(other).contains(p)) {
                                let name = &instances[m].name;
                                if running[m] && !running[n] {
                                    held_by_known = true;
                                    warnings.push(format!(
                                        "Comparte el puerto {p} con {name}, que está encendida: no podrás iniciar esta hasta detenerla."
                                    ));
                                } else {
                                    warnings.push(format!(
                                        "Comparte el puerto {p} con {name}: no pueden estar encendidas a la vez."
                                    ));
                                }
                            }
                        }
                    }
                }
                for c in certs.get(&i.id).into_iter().flatten().filter(|c| c.days_left <= cert_days) {
                    warnings.push(format!("El certificado HTTPS del puerto {} {} ({}). Renuévalo antes de que los navegadores lo rechacen.", c.port, cert_when(c), c.expires));
                }
                let mut shown = i.clone();
                let has_password = !shown.manager_password.is_empty();
                shown.manager_password.clear();
                // Las variables tienen su propia pantalla, y los secretos no salen del servidor.
                shown.env.clear();
                let mut row = json!({
                    "id": i.id, "config": shown, "manager_password_set": has_password, "version": i.version(),
                    "server": xmls[n].as_ref().ok(), "warnings": warnings,
                    "running": running[n], "owned": owned,
                    "proc": proc, "op": ops.get(&i.id),
                });
                // Hace cuántos segundos terminó, para que el navegador cierre solos los avisos viejos.
                if let Some(t) = ops.get(&i.id).and_then(|o| o.finished) {
                    row["op"]["age"] = json!(t.elapsed().as_secs());
                }
                (i.clone(), row, held_by_known)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let rows = futures_util::future::join_all(rows.into_iter().map(|(inst, mut row, held_by_known)| async move {
        let busy = row["op"]["running"].as_bool().unwrap_or(false);
        if row["running"] == json!(false) && !busy && !held_by_known {
            if let (Some(w), Some(list)) = (tomcat::unknown_owner(&inst).await, row["warnings"].as_array_mut()) {
                list.push(json!(w));
            }
        }
        row
    }))
    .await;
    Json(json!(rows))
}

fn tidy(mut i: Instance) -> Instance {
    for f in [&mut i.name, &mut i.home, &mut i.base, &mut i.java_home, &mut i.java_opts, &mut i.service, &mut i.manager_user] {
        *f = f.trim().to_string();
    }
    i
}

async fn save_instance(app: Shared, id: Option<String>, body: Instance) -> Res<Json<Value>> {
    let mut inst = tidy(body);
    inst.validate()?;
    if inst.manager_user.is_empty() {
        inst.manager_password.clear();
    }
    if let Some(id) = &id {
        let old = app.instance(id)?;
        // La interfaz nunca recibe la clave: vacía significa "sin cambios" si el usuario es el mismo.
        if inst.manager_password.is_empty() && inst.manager_user == old.manager_user {
            inst.manager_password = old.manager_password.clone();
        }
        // Las variables solo se cambian desde su pantalla: el navegador nunca las tiene completas.
        inst.env = old.env.clone();
        // La limpieza de logs tiene su propia tarjeta en Ajustes.
        inst.log_keep_days = old.log_keep_days;
        if app.ops.lock().unwrap().get(id).is_some_and(|o| o.running) {
            return Err(Fail(StatusCode::CONFLICT, "Espera a que termine la operación en curso.".into()));
        }
        // Encendido, cambiar las carpetas o el servicio dejaría al panel sin ver ni poder detener ese Tomcat.
        let moved = inst.home != old.home || inst.base != old.base || inst.service != old.service;
        if moved && tomcat::is_running(&old).await {
            return Err(Fail(StatusCode::CONFLICT, "Detén Tomcat para cambiar sus carpetas o su servicio: si no, el panel dejaría de verlo.".into()));
        }
    }
    inst.id = id.clone().unwrap_or_else(|| random(10));
    let real = |i: &Instance| fs::canonicalize(i.base_dir()).unwrap_or(i.base_dir());
    let mut config = app.config.lock().unwrap();
    if let Some(other) = config.instances.iter().find(|o| o.id != inst.id && real(o) == real(&inst)) {
        return Err(format!("Esa carpeta ya está registrada como {}.", other.name).into());
    }
    match config.instances.iter_mut().find(|o| o.id == inst.id) {
        Some(slot) => *slot = inst.clone(),
        None => config.instances.push(inst.clone()),
    }
    app.save(&config)?;
    drop(config);
    if let (Some(base), Some(version)) = (owned_base(&app, &inst), inst.version()) {
        provision::write_meta(&base, &provision::Meta { name: inst.name.clone(), version, java_home: inst.java_home.clone(), java_opts: inst.java_opts.clone() });
    }
    app.log_action(&inst.name, if id.is_some() { "Editar instancia" } else { "Registrar instancia" }, "ok", "");
    Ok(Json(json!({ "id": inst.id })))
}

async fn add_instance(State(app): State<Shared>, Json(body): Json<Instance>) -> Res<Json<Value>> {
    save_instance(app, None, body).await
}

async fn edit_instance(State(app): State<Shared>, Path(id): Path<String>, Json(body): Json<Instance>) -> Res<Json<Value>> {
    save_instance(app, Some(id), body).await
}

/// Solo la quita del panel: no toca los archivos ni el proceso.
/// La carpeta de una instancia que creó el panel, si ninguna otra la usa. Solo esa se puede borrar.
fn owned_base(app: &App, inst: &Instance) -> Option<PathBuf> {
    if inst.base.is_empty() {
        return None;
    }
    // Sin el prefijo \\?\ de Windows, como app.dir: si no, nunca coinciden.
    let real = |p: &std::path::Path| fs::canonicalize(p).ok().map(|r| PathBuf::from(tomcat::plain_path(&r.to_string_lossy())));
    let base = real(std::path::Path::new(&inst.base))?;
    if base.parent()? != app.dir.join("instances") {
        return None;
    }
    let shared = app.config.lock().unwrap().instances.iter().any(|i| {
        i.id != inst.id && real(&i.base_dir()).is_some_and(|b| b == base)
    });
    (!shared).then_some(base)
}

#[derive(Deserialize)]
struct RemoveQuery {
    #[serde(default)]
    files: bool,
}

async fn remove_instance(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<RemoveQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if app.ops.lock().unwrap().get(&id).is_some_and(|o| o.running) {
        return Err(Fail(StatusCode::CONFLICT, "Espera a que termine la operación en curso.".into()));
    }
    // Encendida, seguiría corriendo sin que el panel la vea ni la pueda detener.
    if tomcat::is_running(&inst).await {
        return Err(Fail(StatusCode::CONFLICT, "Detén Tomcat antes de quitar la instancia: si no, seguiría encendido sin que el panel lo vea.".into()));
    }
    let delete = if q.files {
        Some(owned_base(&app, &inst).ok_or("Solo se pueden borrar los archivos de una instancia creada por el panel.".to_string())?)
    } else {
        None
    };
    {
        let mut config = app.config.lock().unwrap();
        config.instances.retain(|i| i.id != id);
        app.save(&config)?;
    }
    app.ops.lock().unwrap().remove(&id);
    let mut detail = String::new();
    if let Some(base) = delete {
        detail = match fs::remove_dir_all(&base) {
            Ok(()) => format!("Se borró {}", base.display()),
            Err(e) => format!("No pude borrar {}: {e}", base.display()),
        };
    }
    app.log_action(&inst.name, "Quitar instancia", "ok", &detail);
    Ok(Json(json!({ "ok": true, "detail": detail })))
}

#[derive(Deserialize, Default)]
struct ActionQuery {
    /// Reiniciar aunque la comprobación de la configuración haya fallado.
    #[serde(default)]
    unchecked: bool,
}

/// Antes de apagar Tomcat para reiniciarlo: si no arrancaría, mejor que siga encendido.
pub async fn check_before_restart(inst: &Instance, rep: &Reporter) -> Result<(), String> {
    rep.step("Comprobando la configuración");
    match tomcat::configtest(inst).await {
        tomcat::Check::Ok => Ok(()),
        tomcat::Check::Skipped(why) => {
            rep.step(&format!("No se pudo comprobar la configuración: {why}"));
            Ok(())
        }
        tomcat::Check::Failed(lines) => {
            let first = lines.first().cloned().unwrap_or_default();
            rep.config_errors(lines);
            Err(format!("La configuración tiene errores y Tomcat no arrancaría, así que no se detuvo: sigue como estaba. {first}"))
        }
    }
}

async fn action(State(app): State<Shared>, Path((id, what)): Path<(String, String)>, Query(q): Query<ActionQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let kind = match what.as_str() {
        "start" => "Iniciar",
        "stop" => "Detener",
        "restart" => "Reiniciar",
        "kill" => "Forzar cierre",
        _ => return Err(Fail(StatusCode::NOT_FOUND, "Acción desconocida.".into())),
    };
    let kind = if what == "restart" && q.unchecked { "Reiniciar sin comprobar" } else { kind };
    run_op(&app, inst, kind.into(), move |inst, rep| async move {
        if what == "restart" && !q.unchecked && tomcat::is_running(&inst).await {
            check_before_restart(&inst, &rep).await?;
        }
        if what == "kill" {
            rep.step("Cerrando el proceso");
            tomcat::kill(&inst).await?;
            return Ok(Health::Ok("Proceso cerrado.".into()));
        }
        if what != "start" {
            rep.step("Deteniendo Tomcat");
            tomcat::stop(&inst).await?;
            if what == "stop" {
                return Ok(Health::Ok("Tomcat detenido.".into()));
            }
        }
        rep.step("Iniciando Tomcat");
        let started = tomcat::start(&inst).await?;
        tomcat::wait_ready(&inst, &started, None).await
    })
}

/// Comprobar la configuración a pedido, por ejemplo después de editar server.xml.
async fn configtest(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let (result, lines, note) = match tomcat::configtest(&inst).await {
        tomcat::Check::Ok => ("ok", vec![], String::new()),
        tomcat::Check::Failed(lines) => ("error", lines, String::new()),
        tomcat::Check::Skipped(why) => ("skipped", vec![], why),
    };
    app.log_action(&inst.name, "Comprobar configuración", if result == "skipped" { "warn" } else { result }, lines.first().unwrap_or(&note));
    Ok(Json(json!({ "result": result, "lines": lines, "note": note })))
}

// ---------- Aplicaciones ----------

async fn apps(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let mut list = deploy::list_apps(&inst)?;
    // El estado de cada app solo lo sabe el Manager; sin acceso, la lista sale igual.
    if sessions::configured(&inst) && tomcat::is_running(&inst).await {
        if let Ok(states) = sessions::states(&inst).await {
            for a in list.iter_mut().filter(|a| !a.removed) {
                a.state = Some(states.get(&a.name).cloned().unwrap_or_else(|| "missing".into()));
            }
        }
    }
    Ok(Json(json!(list)))
}

async fn app_history(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<AppQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !deploy::valid_app(&q.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    Ok(Json(json!(deploy::history(&inst, &q.app))))
}

#[derive(Deserialize)]
struct Upload {
    app: String,
    /// Nombre del archivo que eligió la persona, para el historial.
    #[serde(default)]
    file: String,
}

/// Paso 1: recibe y revisa el WAR, sin tocar Tomcat. Devuelve lo que hay que confirmar.
async fn upload(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<Upload>,
    body: Body,
) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    require_running(&inst).await?;
    if !deploy::valid_app(&q.app) {
        return Err("El nombre de la app solo puede llevar letras, números, punto, guion, guion bajo y #.".to_string().into());
    }
    deploy::check_not_protected(&inst, &q.app)?;
    app.clean_staged();
    let token = random(32);
    let path = app.dir.join("staging").join(format!("{token}.war"));
    let received = receive(body, &path).await;
    let checked = match received {
        Ok(size) => {
            let (path, version) = (path.clone(), inst.version());
            let file: String = q.file.chars().filter(|c| !c.is_control()).take(200).collect();
            let file = if file.is_empty() { format!("{}.war", q.app) } else { file };
            tokio::task::spawn_blocking(move || deploy::describe_war(&path, &file, version.as_deref()))
                .await
                .unwrap_or_else(|_| Err("No pude revisar el WAR.".into()))
                .map(|(warnings, war)| (size, warnings, war))
        }
        Err(e) => Err(e),
    };
    let (size, warnings, war) = match checked {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&path);
            return Err(e.into());
        }
    };
    let current = deploy::list_apps(&inst)?.into_iter().find(|a| a.name == q.app);
    let restart = inst.server_xml().ok().and_then(|x| deploy::hot_blocker(&inst, &x, &q.app, &deploy::Source::War(path.clone())));
    let staged = Staged { instance: id, app: q.app.clone(), path, at: Instant::now(), war: war.clone() };
    app.staged.lock().unwrap().insert(token.clone(), staged);
    Ok(Json(json!({ "token": token, "app": q.app, "size": size, "warnings": warnings, "current": current, "restart": restart, "war": war })))
}

#[derive(Deserialize)]
struct TokenDeploy {
    #[serde(default)]
    app: String,
    #[serde(default)]
    file: String,
    /// Esperar a que termine (por defecto) o responder enseguida.
    #[serde(default = "yes")]
    wait: bool,
    /// Si falla, volver solo a la versión anterior (por defecto): en un CI nadie lo pide a mano.
    #[serde(default = "yes")]
    rollback: bool,
}

fn yes() -> bool {
    true
}

/// Cuánto espera una petición de CI a que termine el despliegue.
const DEPLOY_WAIT: Duration = Duration::from_secs(30 * 60);

/// Despliega un WAR desde CI/CD en un solo paso: recibe, revisa y despliega como el botón
/// del panel, con respaldo y vuelta atrás. Espera a que termine y responde con el resultado.
async fn deploy_with_token(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<TokenDeploy>, body: Body) -> Res<Response> {
    let inst = app.instance(&id)?;
    if !deploy::valid_app(&q.app) {
        return Err("Falta ?app=NOMBRE, o lleva caracteres no válidos: solo letras, números, punto, guion, guion bajo y #.".to_string().into());
    }
    deploy::check_not_protected(&inst, &q.app)?;
    require_running(&inst).await?;
    if app.ops.lock().unwrap().get(&id).is_some_and(|o| o.running) {
        return Err(Fail(StatusCode::CONFLICT, "Hay otra operación en curso en esta instancia: vuelve a intentarlo en un momento.".into()));
    }
    app.clean_staged();
    let path = app.dir.join("staging").join(format!("{}.war", random(32)));
    let _ = fs::create_dir_all(app.dir.join("staging"));
    let checked = match receive(body, &path).await {
        Ok(0) => Err("No llegó ningún archivo: mándalo con --data-binary @app.war.".to_string()),
        Ok(_) => {
            let (p, version) = (path.clone(), inst.version());
            let file: String = q.file.chars().filter(|c| !c.is_control()).take(200).collect();
            let file = if file.is_empty() { format!("{}.war", q.app) } else { file };
            tokio::task::spawn_blocking(move || deploy::describe_war(&p, &file, version.as_deref())).await.unwrap_or_else(|_| Err("No pude revisar el WAR.".into()))
        }
        Err(e) => Err(e),
    };
    let (warnings, war) = match checked {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&path);
            app.log_action(&inst.name, &format!("Desplegar {}", q.app), "error", &e);
            return Err(e.into());
        }
    };
    if let Err(e) = start_war_deploy(&app, inst, &q.app, path.clone(), war, q.rollback, "WAR recibido desde CI/CD") {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    if !q.wait {
        return Ok((StatusCode::ACCEPTED, Json(json!({ "ok": true, "running": true, "warnings": warnings }))).into_response());
    }
    let Some(op) = wait_op(&app, &id, DEPLOY_WAIT).await else {
        let body = json!({ "ok": false, "running": true, "message": "El despliegue sigue en curso después de 30 minutos: revisa el panel." });
        return Ok((StatusCode::GATEWAY_TIMEOUT, Json(body)).into_response());
    };
    let ok = op.outcome != "error";
    let body = json!({ "ok": ok, "outcome": op.outcome, "message": op.message, "steps": op.steps, "warnings": warnings });
    let status = if ok { StatusCode::OK } else { StatusCode::INTERNAL_SERVER_ERROR };
    Ok((status, Json(body)).into_response())
}

/// Lanza el despliegue de un WAR ya recibido. Con `auto_back`, si falla vuelve solo a la
/// versión anterior: en un CI o en varias instancias nadie lo pide a mano. Borra el WAR al terminar.
fn start_war_deploy(app: &Shared, inst: Instance, name: &str, staged: PathBuf, war: deploy::WarInfo, auto_back: bool, note: &str) -> Res<Json<Value>> {
    let (name, note) = (name.to_string(), note.to_string());
    run_op(app, inst, format!("Desplegar {name}"), move |inst, rep| async move {
        rep.step(&note);
        let result = deploy::install(&inst, &rep, &name, deploy::Source::War(staged.clone()), Some(war)).await;
        let _ = fs::remove_file(&staged);
        let Err(e) = result else { return result };
        // Dentro de la misma operación: nadie más toca la instancia entre medio.
        let offer = rep.app.ops.lock().unwrap().get(&rep.id).and_then(|o| o.rollback.clone());
        let Some((app_name, stamp)) = offer.filter(|_| auto_back) else { return Err(e) };
        rep.step("El despliegue falló: volviendo a la versión anterior");
        rep.edit(|op| op.rollback = None);
        match deploy::install(&inst, &rep, &app_name, deploy::Source::Backup(stamp), None).await {
            Ok(_) => Err(format!("{e} Se volvió a la versión anterior, que responde.")),
            Err(e2) => Err(format!("{e} Al volver a la versión anterior también falló: {e2}")),
        }
    })
}

/// Espera a que termine la operación de una instancia. None: no terminó a tiempo.
async fn wait_op(app: &Shared, id: &str, limit: Duration) -> Option<Op> {
    let until = Instant::now() + limit;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let op = app.ops.lock().unwrap().get(id).cloned().unwrap_or_default();
        if !op.running {
            return Some(op);
        }
        if Instant::now() > until {
            return None;
        }
    }
}

// ---------- Desplegar en varias instancias ----------

#[derive(Clone, Serialize)]
struct BatchItem {
    instance: String,
    name: String,
    /// pending, running, ok, warn, error o skipped
    status: String,
    message: String,
}

#[derive(Clone, Serialize)]
struct Batch {
    id: String,
    app: String,
    file: String,
    user: String,
    items: Vec<BatchItem>,
    running: bool,
    stop_on_error: bool,
    #[serde(skip)]
    finished: Option<Instant>,
}

/// Cuánto se recuerda un despliegue en varias instancias después de terminar.
const BATCH_KEEP: Duration = Duration::from_secs(60 * 60);

/// Recibe un WAR para desplegarlo en varias instancias, y dice en cuáles se puede.
async fn batch_upload(State(app): State<Shared>, Query(q): Query<Upload>, body: Body) -> Res<Json<Value>> {
    if !deploy::valid_app(&q.app) {
        return Err("El nombre de la app solo puede llevar letras, números, punto, guion, guion bajo y #.".to_string().into());
    }
    deploy::check_builtin(&q.app)?;
    app.clean_staged();
    let token = random(32);
    let path = app.dir.join("staging").join(format!("{token}.war"));
    let _ = fs::create_dir_all(app.dir.join("staging"));
    let file: String = q.file.chars().filter(|c| !c.is_control()).take(200).collect();
    let file = if file.is_empty() { format!("{}.war", q.app) } else { file };
    let described = match receive(body, &path).await {
        Ok(_) => {
            let (p, f) = (path.clone(), file.clone());
            tokio::task::spawn_blocking(move || deploy::describe_war(&p, &f, None)).await.unwrap_or_else(|_| Err("No pude revisar el WAR.".into()))
        }
        Err(e) => Err(e),
    };
    let war = match described {
        Ok((_, war)) => war,
        Err(e) => {
            let _ = fs::remove_file(&path);
            return Err(e.into());
        }
    };
    let me = app.account(&current_user());
    let list: Vec<Instance> = app.config.lock().unwrap().instances.iter().filter(|i| me.as_ref().is_some_and(|a| a.sees(&i.id))).cloned().collect();
    let mut targets = Vec::new();
    for inst in list {
        let (p, version) = (path.clone(), inst.version());
        // Los avisos dependen de la versión de Tomcat de cada instancia (javax o jakarta).
        let warnings = tokio::task::spawn_blocking(move || deploy::inspect_war(&p, version.as_deref())).await.ok().and_then(Result::ok).unwrap_or_default();
        let current = deploy::list_apps(&inst).ok().and_then(|apps| apps.into_iter().find(|a| a.name == q.app && !a.removed));
        targets.push(json!({
            "id": inst.id, "name": inst.name, "running": tomcat::is_running(&inst).await,
            "installed": current.is_some(), "current": current.and_then(|a| a.current), "warnings": warnings, "protected": deploy::user_protected(&inst, &q.app),
        }));
    }
    app.staged.lock().unwrap().insert(token.clone(), Staged { instance: "*".into(), app: q.app.clone(), path, at: Instant::now(), war: war.clone() });
    Ok(Json(json!({ "token": token, "app": q.app, "war": war, "instances": targets })))
}

#[derive(Deserialize)]
struct BatchStart {
    instances: Vec<String>,
    #[serde(default = "yes")]
    stop_on_error: bool,
    #[serde(default = "yes")]
    rollback: bool,
}

/// Despliega lo recibido en las instancias elegidas, una tras otra y en ese orden.
async fn batch_start(State(app): State<Shared>, Path(token): Path<String>, Json(b): Json<BatchStart>) -> Res<Json<Value>> {
    let staged = take_staged(&app, &token, "*")?;
    let me = app.account(&current_user());
    let id = start_batch(&app, staged, &b.instances, b.stop_on_error, b.rollback, me.as_ref(), None)?;
    Ok(Json(json!({ "id": id })))
}

async fn batch_discard(State(app): State<Shared>, Path(token): Path<String>) -> Res<Json<Value>> {
    let staged = take_staged(&app, &token, "*")?;
    let _ = fs::remove_file(staged.path);
    Ok(Json(json!({ "ok": true })))
}

/// Arma el despliegue en varias instancias y lo lanza en segundo plano. Devuelve su id.
fn start_batch(app: &Shared, staged: Staged, ids: &[String], stop_on_error: bool, rollback: bool, who: Option<&Account>, token: Option<&tokens::ApiToken>) -> Res<String> {
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<String> = ids.iter().filter(|i| seen.insert(i.to_string())).cloned().collect();
    let drop = |msg: String| {
        let _ = fs::remove_file(&staged.path);
        Err(Fail(StatusCode::BAD_REQUEST, msg))
    };
    if ids.len() < 2 {
        let one = if token.is_some() { "Para una sola, usa /api/deploy/ID_DE_LA_INSTANCIA." } else { "Para una sola, usa Actualizar en la instancia." };
        return drop(format!("Elige al menos dos instancias, separadas por comas. {one}"));
    }
    let mut items = Vec::new();
    {
        let config = app.config.lock().unwrap();
        for id in &ids {
            let Some(inst) = config.instances.iter().find(|i| &i.id == id) else { return drop(format!("La instancia {id} ya no está registrada.")) };
            let allowed = who.is_none_or(|a| a.sees(id)) && token.is_none_or(|t| t.allows(id));
            if !allowed {
                return drop(format!("No puedes desplegar en {}.", inst.name));
            }
            if let Err(e) = deploy::check_not_protected(inst, &staged.app) {
                return drop(e);
            }
            items.push(BatchItem { instance: id.clone(), name: inst.name.clone(), status: "pending".into(), message: String::new() });
        }
    }
    let batch_id = random(12);
    let batch = Batch { id: batch_id.clone(), app: staged.app.clone(), file: staged.war.file.clone(), user: current_user(), items, running: true, stop_on_error, finished: None };
    {
        let mut batches = app.batches.lock().unwrap();
        batches.retain(|_, b| b.finished.is_none_or(|t| t.elapsed() < BATCH_KEEP));
        batches.insert(batch_id.clone(), batch);
    }
    let (app2, bid) = (app.clone(), batch_id.clone());
    let who = WHO.try_with(|w| w.clone()).unwrap_or_default();
    tokio::spawn(WHO.scope(who, async move { run_batch(app2, bid, staged, rollback).await }));
    Ok(batch_id)
}

async fn run_batch(app: Shared, bid: String, staged: Staged, rollback: bool) {
    let set = |i: usize, status: &str, message: &str| {
        if let Some(b) = app.batches.lock().unwrap().get_mut(&bid) {
            b.items[i].status = status.into();
            b.items[i].message = message.into();
        }
    };
    let (items, stop_on_error) = {
        let batches = app.batches.lock().unwrap();
        let b = &batches[&bid];
        (b.items.clone(), b.stop_on_error)
    };
    let total = items.len();
    let mut failed = false;
    for (i, item) in items.iter().enumerate() {
        if failed && stop_on_error {
            set(i, "skipped", "No se desplegó: falló una instancia anterior.");
            continue;
        }
        set(i, "running", "");
        let inst = match app.instance(&item.instance) {
            Ok(inst) => inst,
            Err(e) => {
                set(i, "error", &e.1);
                failed = true;
                continue;
            }
        };
        if !tomcat::is_running(&inst).await {
            set(i, "error", "Tomcat está detenido: inícialo para desplegar.");
            failed = true;
            continue;
        }
        // Cada instancia recibe su propia copia: el despliegue la borra al terminar.
        let copy = app.dir.join("staging").join(format!("{}.war", random(32)));
        if let Err(e) = fs::hard_link(&staged.path, &copy).or_else(|_| fs::copy(&staged.path, &copy).map(|_| ())) {
            set(i, "error", &format!("No pude preparar el WAR: {e}"));
            failed = true;
            continue;
        }
        let note = format!("Despliegue en varias instancias ({} de {total})", i + 1);
        if let Err(e) = start_war_deploy(&app, inst, &staged.app, copy.clone(), staged.war.clone(), rollback, &note) {
            let _ = fs::remove_file(&copy);
            set(i, "error", &e.1);
            failed = true;
            continue;
        }
        match wait_op(&app, &item.instance, DEPLOY_WAIT).await {
            Some(op) => {
                let status = if op.outcome.is_empty() { "ok" } else { op.outcome.as_str() };
                set(i, status, &op.message);
                failed |= status == "error";
            }
            None => {
                set(i, "error", "Sigue en curso después de 30 minutos: revisa la instancia.");
                failed = true;
            }
        }
    }
    let _ = fs::remove_file(&staged.path);
    let summary = {
        let mut batches = app.batches.lock().unwrap();
        let b = batches.get_mut(&bid).expect("el despliegue sigue registrado");
        b.running = false;
        b.finished = Some(Instant::now());
        let count = |s: &str| b.items.iter().filter(|x| x.status == s).count();
        let mut parts = vec![format!("{} bien", count("ok") + count("warn"))];
        if count("error") > 0 {
            parts.push(format!("{} con error", count("error")));
        }
        if count("skipped") > 0 {
            parts.push(format!("{} sin desplegar", count("skipped")));
        }
        (parts.join(", "), count("error") == 0)
    };
    app.log_action("", &format!("Desplegar {} en varias instancias", staged.app), if summary.1 { "ok" } else { "error" }, &format!("{} instancias: {}", total, summary.0));
}

async fn batch_status(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let batch = app.batches.lock().unwrap().get(&id).cloned().ok_or(Fail(StatusCode::NOT_FOUND, "Ese despliegue ya no está registrado.".into()))?;
    // Lo ve quien lo lanzó, o un admin.
    let me = current_user();
    if batch.user != me && !app.account(&me).is_some_and(|a| a.role == Role::Admin) {
        return Err(Fail(StatusCode::NOT_FOUND, "Ese despliegue ya no está registrado.".into()));
    }
    Ok(Json(json!(batch)))
}

#[derive(Deserialize)]
struct TokenBatch {
    #[serde(default)]
    app: String,
    #[serde(default)]
    file: String,
    /// IDs separados por comas, en el orden en que se despliegan.
    #[serde(default)]
    instances: String,
    #[serde(default = "yes")]
    wait: bool,
    #[serde(default = "yes")]
    rollback: bool,
    #[serde(default = "yes")]
    stop_on_error: bool,
}

/// Desde CI/CD: el mismo WAR en varias instancias, con un solo envío.
async fn deploy_many_with_token(State(app): State<Shared>, Query(q): Query<TokenBatch>, body: Body) -> Res<Response> {
    if !deploy::valid_app(&q.app) {
        return Err("Falta ?app=NOMBRE, o lleva caracteres no válidos: solo letras, números, punto, guion, guion bajo y #.".to_string().into());
    }
    deploy::check_builtin(&q.app)?;
    let ids: Vec<String> = q.instances.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
    let me = current_user();
    let token = app.config.lock().unwrap().tokens.iter().find(|t| me == format!("token:{}", t.name)).cloned().ok_or(Fail(StatusCode::UNAUTHORIZED, "Token no válido.".into()))?;
    app.clean_staged();
    let path = app.dir.join("staging").join(format!("{}.war", random(32)));
    let _ = fs::create_dir_all(app.dir.join("staging"));
    let file: String = q.file.chars().filter(|c| !c.is_control()).take(200).collect();
    let file = if file.is_empty() { format!("{}.war", q.app) } else { file };
    let described = match receive(body, &path).await {
        Ok(0) => Err("No llegó ningún archivo: mándalo con --data-binary @app.war.".to_string()),
        Ok(_) => {
            let (p, f) = (path.clone(), file.clone());
            tokio::task::spawn_blocking(move || deploy::describe_war(&p, &f, None)).await.unwrap_or_else(|_| Err("No pude revisar el WAR.".into()))
        }
        Err(e) => Err(e),
    };
    let war = match described {
        Ok((_, war)) => war,
        Err(e) => {
            let _ = fs::remove_file(&path);
            return Err(e.into());
        }
    };
    let staged = Staged { instance: "*".into(), app: q.app.clone(), path, at: Instant::now(), war };
    let id = start_batch(&app, staged, &ids, q.stop_on_error, q.rollback, None, Some(&token))?;
    if !q.wait {
        return Ok((StatusCode::ACCEPTED, Json(json!({ "ok": true, "running": true, "id": id }))).into_response());
    }
    // Cada instancia tiene su propio límite de 30 minutos; aquí solo se espera el final.
    let batch = loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let b = app.batches.lock().unwrap().get(&id).cloned();
        match b {
            Some(b) if b.running => continue,
            Some(b) => break b,
            None => return Err(Fail(StatusCode::INTERNAL_SERVER_ERROR, "Se perdió el seguimiento del despliegue: revisa el panel.".into())),
        }
    };
    let ok = batch.items.iter().all(|i| matches!(i.status.as_str(), "ok" | "warn"));
    let status = if ok { StatusCode::OK } else { StatusCode::INTERNAL_SERVER_ERROR };
    Ok((status, Json(json!({ "ok": ok, "id": batch.id, "app": batch.app, "instances": batch.items }))).into_response())
}

// ---------- Tokens de despliegue ----------

fn token_json(t: &tokens::ApiToken) -> Value {
    json!({ "id": t.id, "name": t.name, "hint": t.hint, "instances": t.instances, "all": t.all, "created": t.created, "created_by": t.created_by, "last_used": t.last_used })
}

async fn list_tokens(State(app): State<Shared>) -> Json<Value> {
    let config = app.config.lock().unwrap();
    Json(json!(config.tokens.iter().map(token_json).collect::<Vec<_>>()))
}

#[derive(Deserialize)]
struct NewToken {
    name: String,
    #[serde(default)]
    instances: Vec<String>,
    #[serde(default)]
    all: bool,
}

async fn create_token(State(app): State<Shared>, Json(b): Json<NewToken>) -> Res<Json<Value>> {
    let name = b.name.trim().to_string();
    tokens::check_name(&name)?;
    let (record, token) = {
        let mut config = app.config.lock().unwrap();
        if config.tokens.iter().any(|t| t.name.eq_ignore_ascii_case(&name)) {
            return Err("Ya hay un token con ese nombre.".to_string().into());
        }
        let mut instances: Vec<String> = b.instances.into_iter().filter(|id| config.instances.iter().any(|i| &i.id == id)).collect();
        instances.dedup();
        if !b.all && instances.is_empty() {
            return Err("Elige al menos una instancia, o todas.".to_string().into());
        }
        if b.all {
            instances.clear();
        }
        let (record, token) = tokens::create(&name, instances, b.all, &current_user(), &random(40));
        config.tokens.push(record.clone());
        app.save(&config)?;
        (record, token)
    };
    let scope = if record.all { "todas las instancias".to_string() } else { format!("{} instancias", record.instances.len()) };
    app.log_action("", "Crear token", "ok", &format!("{name} · {scope}"));
    Ok(Json(json!({ "token": token, "record": token_json(&record) })))
}

async fn revoke_token(State(app): State<Shared>, Path(tid): Path<String>) -> Res<Json<Value>> {
    let name = {
        let mut config = app.config.lock().unwrap();
        let pos = config.tokens.iter().position(|t| t.id == tid).ok_or(Fail(StatusCode::NOT_FOUND, "Ese token ya no existe.".into()))?;
        let removed = config.tokens.remove(pos);
        app.save(&config)?;
        removed.name
    };
    app.log_action("", "Revocar token", "ok", &name);
    Ok(Json(json!({ "ok": true })))
}

/// Con Tomcat detenido no se despliega ni se restaura: no se podría comprobar que la app responda.
async fn require_running(inst: &Instance) -> Res<()> {
    if tomcat::is_running(inst).await {
        Ok(())
    } else {
        Err(Fail(StatusCode::CONFLICT, "Inicia Tomcat para desplegar o restaurar.".into()))
    }
}

async fn receive(body: Body, path: &std::path::Path) -> Result<u64, String> {
    let disk = |e: std::io::Error| format!("No pude guardar el archivo: {e}");
    let mut file = tokio::fs::File::create(path).await.map_err(disk)?;
    let mut stream = body.into_data_stream();
    let mut size = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "La subida se interrumpió.".to_string())?;
        size += chunk.len() as u64;
        if size > MAX_WAR {
            return Err("El archivo supera el límite de 2 GB.".into());
        }
        file.write_all(&chunk).await.map_err(disk)?;
    }
    file.flush().await.map_err(disk)?;
    Ok(size)
}

fn take_staged(app: &Shared, token: &str, id: &str) -> Res<Staged> {
    let mut staged = app.staged.lock().unwrap();
    if staged.get(token).is_some_and(|s| s.instance == id) {
        return Ok(staged.remove(token).unwrap());
    }
    Err("La subida caducó. Vuelve a subir el WAR.".to_string().into())
}

async fn discard(State(app): State<Shared>, Path((id, token)): Path<(String, String)>) -> Res<Json<Value>> {
    let staged = take_staged(&app, &token, &id)?;
    let _ = fs::remove_file(staged.path);
    Ok(Json(json!({ "ok": true })))
}

/// Paso 2: despliega lo que la persona ya confirmó.
async fn confirm(State(app): State<Shared>, Path((id, token)): Path<(String, String)>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    require_running(&inst).await?;
    let staged = take_staged(&app, &token, &id)?;
    let war = staged.path.clone();
    let result = run_op(&app, inst, format!("Desplegar {}", staged.app), move |inst, rep| async move {
        let source = deploy::Source::War(staged.path.clone());
        let result = deploy::install(&inst, &rep, &staged.app, source, Some(staged.war.clone())).await;
        let _ = fs::remove_file(&staged.path);
        result
    });
    if result.is_err() {
        let _ = fs::remove_file(war);
    }
    result
}

#[derive(Deserialize)]
struct AppQuery {
    app: String,
    #[serde(default)]
    forever: bool,
    /// Un respaldo en particular (marca de tiempo).
    #[serde(default)]
    stamp: String,
}

/// Quita una app: va a un respaldo y se puede restaurar desde la lista.
async fn remove_app(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<AppQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !deploy::valid_app(&q.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    if app.ops.lock().unwrap().get(&id).is_some_and(|o| o.running) {
        return Err(Fail(StatusCode::CONFLICT, "Espera a que termine la operación en curso.".into()));
    }
    let action = format!("{} {}", if q.forever { "Borrar para siempre" } else { "Quitar" }, q.app);
    match deploy::remove(&inst, &q.app, q.forever).await {
        Ok(stamp) => {
            let detail = stamp.as_ref().map(|s| format!("Respaldo {s}")).unwrap_or_else(|| "Sin respaldo".into());
            app.log_action(&inst.name, &action, "ok", &detail);
            Ok(Json(json!({ "backup": stamp, "running": tomcat::is_running(&inst).await })))
        }
        Err(e) => {
            app.log_action(&inst.name, &action, "error", &e);
            Err(e.into())
        }
    }
}

/// Borra los respaldos de una app quitada: ya no se podrá restaurar.
async fn purge_app(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<AppQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !deploy::valid_app(&q.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    // Con una marca, solo ese respaldo.
    if !q.stamp.is_empty() {
        let action = format!("Borrar un respaldo de {}", q.app);
        return match deploy::delete_backup(&inst, &q.app, &q.stamp) {
            Ok(bytes) => {
                app.log_action(&inst.name, &action, "ok", &format!("{} · liberó {}", q.stamp, human_bytes(bytes)));
                Ok(Json(json!({ "ok": true, "freed": bytes })))
            }
            Err(e) => {
                app.log_action(&inst.name, &action, "error", &e);
                Err(e.into())
            }
        };
    }
    let action = format!("Borrar respaldos de {}", q.app);
    match deploy::purge(&inst, &q.app) {
        Ok(()) => {
            app.log_action(&inst.name, &action, "ok", "");
            Ok(Json(json!({ "ok": true })))
        }
        Err(e) => {
            app.log_action(&inst.name, &action, "error", &e);
            Err(e.into())
        }
    }
}

fn human_bytes(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.2} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b => format!("{} KB", b.div_ceil(1024)),
    }
}

/// Guarda una copia de la versión instalada, sin desplegar nada.
async fn backup_app_now(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<AppQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !deploy::valid_app(&q.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    let busy = app.ops.lock().unwrap().get(&inst.id).is_some_and(|o| o.running);
    if busy {
        return Err(Fail(StatusCode::CONFLICT, "Hay otra operación en curso en esta instancia: espera a que termine.".into()));
    }
    let (i, name, who) = (inst.clone(), q.app.clone(), WHO.try_with(|w| w.clone()).unwrap_or_default());
    let result = tokio::task::spawn_blocking(move || WHO.sync_scope(who, || deploy::backup_now(&i, &name))).await.map_err(|_| "Error interno del panel.".to_string())?;
    let action = format!("Respaldar {}", q.app);
    match result {
        Ok(stamp) => {
            app.log_action(&inst.name, &action, "ok", &format!("Respaldo {stamp}"));
            Ok(Json(json!({ "stamp": stamp, "keep": deploy::keep(&inst) })))
        }
        Err(e) => {
            app.log_action(&inst.name, &action, "error", &e);
            Err(e.into())
        }
    }
}

/// Descarga el WAR de un respaldo.
async fn download_backup(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<AppQuery>) -> Res<Response> {
    let inst = app.instance(&id)?;
    if !deploy::valid_app(&q.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    let (i, name, stamp, staging) = (inst.clone(), q.app.clone(), q.stamp.clone(), app.dir.join("staging"));
    let (path, temp) = tokio::task::spawn_blocking(move || deploy::backup_war(&i, &name, &stamp, &staging)).await.map_err(|_| "Error interno del panel.".to_string())??;
    let file = tokio::fs::File::open(&path).await.map_err(|e| format!("No pude abrir el respaldo: {e}"))?;
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    if temp {
        // Abierto ya se puede borrar en Linux; en Windows se borra al limpiar staging.
        let _ = tokio::fs::remove_file(&path).await;
    }
    app.log_action(&inst.name, &format!("Descargar respaldo de {}", q.app), "ok", &q.stamp);
    let name = format!("{}-{}.war", q.app.replace('#', "_"), q.stamp);
    Ok((
        [
            (header::CONTENT_TYPE, "application/java-archive".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
            (header::CONTENT_LENGTH, len.to_string()),
        ],
        file_body(file, len),
    )
        .into_response())
}

/// Manda un archivo en trozos, sin cargarlo entero, y nunca más de `len` bytes: así coincide
/// con el Content-Length aunque el archivo crezca mientras tanto (un log en uso).
fn file_body(file: tokio::fs::File, len: u64) -> Body {
    use tokio::io::AsyncReadExt;
    let stream = futures_util::stream::unfold(file.take(len), |mut f| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    Body::from_stream(stream)
}

/// Respaldos de la instancia: cuántos se guardan y cuánto ocupa cada app.
async fn backups_summary(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let i = inst.clone();
    let usage = tokio::task::spawn_blocking(move || deploy::backup_usage(&i)).await.map_err(|_| "Error interno del panel.".to_string())?;
    let rows: Vec<Value> = usage.iter().map(|(a, n, b)| json!({ "app": a, "count": n, "bytes": b })).collect();
    Ok(Json(json!({ "keep": deploy::keep(&inst), "default": deploy::KEEP_BACKUPS, "apps": rows, "total": usage.iter().map(|r| r.2).sum::<u64>() })))
}

#[derive(Deserialize)]
struct KeepBody {
    keep: u16,
}

/// Cambia cuántos respaldos se guardan por app y borra los que sobran.
async fn save_backups_keep(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<KeepBody>) -> Res<Json<Value>> {
    if !(1..=50).contains(&b.keep) {
        return Err("Se pueden guardar entre 1 y 50 respaldos por app.".to_string().into());
    }
    let inst = {
        let mut config = app.config.lock().unwrap();
        let slot = config.instances.iter_mut().find(|i| i.id == id).ok_or(Fail(StatusCode::NOT_FOUND, "Esa instancia ya no está registrada.".into()))?;
        slot.keep_backups = (b.keep as usize != deploy::KEEP_BACKUPS).then_some(b.keep);
        let inst = slot.clone();
        app.save(&config)?;
        inst
    };
    let i = inst.clone();
    let (count, bytes) = tokio::task::spawn_blocking(move || {
        deploy::backup_usage(&i).iter().map(|(a, _, _)| deploy::prune(&i, a)).fold((0, 0), |acc, x| (acc.0 + x.0, acc.1 + x.1))
    })
    .await
    .map_err(|_| "Error interno del panel.".to_string())?;
    let detail = if count > 0 { format!("{} por app · borró {count} y liberó {}", b.keep, human_bytes(bytes)) } else { format!("{} por app", b.keep) };
    app.log_action(&inst.name, "Cambiar respaldos", "ok", &detail);
    Ok(Json(json!({ "keep": b.keep, "deleted": count, "freed": bytes })))
}

// ---------- Exportar e importar la configuración ----------

#[derive(Deserialize)]
struct ExportBody {
    passphrase: String,
}

/// Descarga la configuración del panel con los secretos cifrados con la frase.
async fn export_config(State(app): State<Shared>, Json(b): Json<ExportBody>) -> Res<Response> {
    let config = serde_json::to_value(&*app.config.lock().unwrap()).map_err(|e| e.to_string())?;
    let counts = (config["instances"].as_array().map_or(0, |a| a.len()), config["users"].as_array().map_or(0, |a| a.len()));
    let host = alerts::host_name();
    let text = tokio::task::spawn_blocking(move || transfer::export(config, &b.passphrase, &host)).await.map_err(|_| "Error interno del panel.".to_string())??;
    app.log_action("", "Exportar configuración", "ok", &format!("{} instancias · {} usuarios", counts.0, counts.1));
    let name = format!("tomcat-panel-{}-{}.json", alerts::host_name(), chrono::Local::now().format("%Y-%m-%d"));
    Ok(([(header::CONTENT_TYPE, "application/json".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))], text).into_response())
}

#[derive(Deserialize)]
struct ImportBody {
    text: String,
    passphrase: String,
    /// Sin esto, solo muestra lo que se importaría.
    #[serde(default)]
    apply: bool,
}

/// Lee un archivo exportado: primero muestra qué trae, y con `apply` reemplaza la
/// configuración. Las carpetas de las instancias no viajan: hay que copiarlas aparte.
async fn import_config(State(app): State<Shared>, headers: HeaderMap, Json(b): Json<ImportBody>) -> Res<Json<Value>> {
    let (text, pass) = (b.text, b.passphrase);
    let opened = tokio::task::spawn_blocking(move || transfer::open(&text, &pass)).await.map_err(|_| "Error interno del panel.".to_string())??;
    let imported: Config = serde_json::from_value(opened.config).map_err(|e| format!("El archivo tiene una configuración que este panel no entiende: {e}"))?;
    let me = current_user();
    if !imported.users.iter().any(|a| a.username == me && a.role == Role::Admin && !a.disabled) {
        return Err(format!("El archivo no tiene a «{me}» como admin activo: después de importarlo no podrías volver a entrar. Impórtalo con un usuario que sea admin en el archivo.").into());
    }
    let instances: Vec<Value> = imported
        .instances
        .iter()
        .map(|i| json!({ "name": i.name, "folder": i.base_dir().display().to_string(), "exists": i.base_dir().join("conf").is_dir() }))
        .collect();
    let summary = json!({
        "created": opened.created, "host": opened.host, "panel_version": opened.panel_version,
        "instances": instances,
        "users": imported.users.iter().map(|a| json!({ "username": a.username, "role": a.role.name() })).collect::<Vec<_>>(),
        "alerts": imported.alerts.enabled,
    });
    if !b.apply {
        return Ok(Json(summary));
    }
    let detail = format!("{} instancias · {} usuarios · exportada el {} en {}", imported.instances.len(), imported.users.len(), opened.created, opened.host);
    {
        let mut config = app.config.lock().unwrap();
        *config = imported;
        app.save(&config)?;
    }
    // Las contraseñas y los roles ahora son los del archivo: solo queda abierta esta sesión.
    let mine = session_of(&headers);
    app.sessions.lock().unwrap().retain(|token, _| Some(token) == mine.as_ref());
    app.log_action("", "Importar configuración", "ok", &detail);
    Ok(Json(summary))
}

#[derive(Deserialize)]
struct ProtectBody {
    app: String,
    protected: bool,
}

/// Protege una app de esta instancia: nadie la reemplaza, restaura, reinicia, detiene ni
/// quita, ni desde el panel ni con un token, hasta que un admin le quite la protección.
async fn protect_app(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<ProtectBody>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !deploy::valid_app(&b.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    deploy::check_builtin(&b.app)?;
    let changed = {
        let mut config = app.config.lock().unwrap();
        let slot = config.instances.iter_mut().find(|i| i.id == id).ok_or_else(|| "La instancia ya no existe.".to_string())?;
        let had = slot.protected_apps.iter().any(|a| a == &b.app);
        if b.protected && !had {
            slot.protected_apps.push(b.app.clone());
            slot.protected_apps.sort();
        } else if !b.protected && had {
            slot.protected_apps.retain(|a| a != &b.app);
        }
        app.save(&config)?;
        had != b.protected
    };
    if changed {
        let action = if b.protected { "Proteger app" } else { "Quitar protección de app" };
        app.log_action(&inst.name, action, "ok", &b.app);
    }
    Ok(Json(json!({ "changed": changed })))
}

/// Detiene o inicia una sola app con el Manager, sin tocar Tomcat ni las demás apps.
async fn app_power(State(app): State<Shared>, Path((id, command)): Path<(String, String)>, Query(q): Query<AppQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let (verb, done) = match command.as_str() {
        "stop" => ("Detener", "detenida"),
        "start" => ("Iniciar", "iniciada"),
        _ => return Err(Fail(StatusCode::NOT_FOUND, "No existe esa acción.".into())),
    };
    if !deploy::valid_app(&q.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    deploy::check_not_protected(&inst, &q.app)?;
    require_running(&inst).await?;
    if !sessions::configured(&inst) {
        return Err("Para detener o iniciar una app, el panel necesita el acceso al Manager: configúralo en Ajustes.".to_string().into());
    }
    let action = format!("{verb} {}", q.app);
    match sessions::app_command(&inst, &command, &q.app).await {
        Ok(()) => {
            app.log_action(&inst.name, &action, "ok", "");
            Ok(Json(json!({ "ok": true, "message": format!("{} {done}.", q.app) })))
        }
        Err(e) => {
            app.log_action(&inst.name, &action, "error", &e);
            Err(e.into())
        }
    }
}

#[derive(Deserialize)]
struct ExpireBody {
    app: String,
    /// Comienzo del id que muestra la ventana; sin él se cierran todas.
    session: Option<String>,
}

/// Cierra una sesión de una app, o todas: el usuario tendrá que volver a entrar.
async fn expire_sessions(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<ExpireBody>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !deploy::valid_app(&b.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    if !sessions::configured(&inst) {
        return Err("Configura el acceso al Manager en Ajustes para cerrar sesiones.".to_string().into());
    }
    let prefix = b.session.as_deref().filter(|s| s.len() >= 8 && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
    if b.session.is_some() && prefix.is_none() {
        return Err("Sesión no válida.".to_string().into());
    }
    let action = if prefix.is_some() { format!("Cerrar una sesión de {}", b.app) } else { format!("Cerrar las sesiones de {}", b.app) };
    match sessions::expire(&inst, &b.app, prefix).await {
        Ok(n) => {
            app.log_action(&inst.name, &action, "ok", &if n == 1 { "1 cerrada".to_string() } else { format!("{n} cerradas") });
            Ok(Json(json!({ "closed": n })))
        }
        Err(e) => {
            app.log_action(&inst.name, &action, "error", &e);
            Err(e.into())
        }
    }
}

/// Reinicia una sola app con el Manager, sin reiniciar Tomcat.
async fn reload_app(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<AppQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !deploy::valid_app(&q.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    deploy::check_not_protected(&inst, &q.app)?;
    require_running(&inst).await?;
    if !sessions::configured(&inst) {
        return Err("Para reiniciar una app, el panel necesita el acceso al Manager: configúralo en Ajustes.".to_string().into());
    }
    let action = format!("Reiniciar {}", q.app);
    match sessions::app_command(&inst, "reload", &q.app).await {
        Ok(()) => {
            app.log_action(&inst.name, &action, "ok", "");
            Ok(Json(json!({ "ok": true })))
        }
        Err(e) => {
            app.log_action(&inst.name, &action, "error", &e);
            Err(e.into())
        }
    }
}

#[derive(Deserialize)]
struct Restore {
    app: String,
    backup: String,
}

async fn restore(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<Restore>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    require_running(&inst).await?;
    if !deploy::valid_app(&b.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    deploy::check_not_protected(&inst, &b.app)?;
    run_op(&app, inst, format!("Restaurar {}", b.app), move |inst, rep| async move {
        deploy::install(&inst, &rep, &b.app, deploy::Source::Backup(b.backup), None).await
    })
}

// ---------- Versiones de Tomcat ----------

fn users_of(app: &App, home: &std::path::Path) -> Vec<String> {
    let real = |p: &std::path::Path| fs::canonicalize(p).unwrap_or(p.to_path_buf());
    let home = real(home);
    app.config.lock().unwrap().instances.iter().filter(|i| real(std::path::Path::new(&i.home)) == home).map(|i| i.name.clone()).collect()
}

async fn list_versions(State(app): State<Shared>) -> Json<Value> {
    let installed: Vec<Value> = versions::installed(&app.dir)
        .into_iter()
        .map(|v| {
            let used = users_of(&app, std::path::Path::new(&v.path));
            json!({ "version": v.version, "java": versions::java_needed(&v.version), "used_by": used })
        })
        .collect();
    Json(json!({ "installed": installed, "downloads": versions::downloads() }))
}

async fn available_versions() -> Res<Json<Value>> {
    let list = versions::latest().await?;
    Ok(Json(json!(list.into_iter().map(|(v, java)| json!({ "version": v, "java": java })).collect::<Vec<_>>())))
}

#[derive(Deserialize)]
struct ArchiveQuery {
    branch: String,
}

/// Todas las versiones de una rama, también las anteriores a la última.
async fn archived_versions(Query(q): Query<ArchiveQuery>) -> Res<Json<Value>> {
    Ok(Json(json!(versions::archived(&q.branch).await?)))
}

async fn download_version(State(app): State<Shared>, Path(version): Path<String>) -> Res<Json<Value>> {
    if !versions::valid(&version) || versions::java_needed(&version).is_none() {
        return Err("Esa versión no se ofrece.".to_string().into());
    }
    if versions::downloads().get(&version).is_some_and(|d| d.state != "error") {
        return Err(Fail(StatusCode::CONFLICT, "Esa versión ya se está descargando.".into()));
    }
    if versions::installed(&app.dir).iter().any(|i| i.version == version) {
        return Err(Fail(StatusCode::CONFLICT, "Esa versión ya está instalada.".into()));
    }
    app.log_action("", &format!("Descargar Tomcat {version}"), "ok", "");
    versions::mark_started(&version);
    tokio::spawn(versions::install(app.dir.clone(), version));
    Ok(Json(json!({ "ok": true })))
}

async fn remove_version(State(app): State<Shared>, Path(version): Path<String>) -> Res<Json<Value>> {
    if !versions::valid(&version) {
        return Err("Versión no válida.".to_string().into());
    }
    let used = users_of(&app, &versions::root(&app.dir).join(&version));
    if !used.is_empty() {
        return Err(Fail(StatusCode::CONFLICT, format!("La usan estas instancias: {}. Quítalas primero.", used.join(", "))));
    }
    versions::remove(&app.dir, &version)?;
    app.log_action("", &format!("Borrar Tomcat {version}"), "ok", "");
    Ok(Json(json!({ "ok": true })))
}

// ---------- Versiones de Java ----------

fn java_users(app: &App, home: &std::path::Path) -> Vec<String> {
    let real = |p: &std::path::Path| fs::canonicalize(p).unwrap_or(p.to_path_buf());
    let home = real(home);
    app.config.lock().unwrap().instances.iter()
        .filter(|i| !i.java_home.is_empty() && real(std::path::Path::new(&i.java_home)) == home)
        .map(|i| i.name.clone())
        .collect()
}

async fn list_java(State(app): State<Shared>) -> Json<Value> {
    let installed: Vec<Value> = java::installed(&app.dir)
        .into_iter()
        .map(|j| json!({
            "folder": j.folder,
            "path": tomcat::plain_path(&j.path.to_string_lossy()),
            "version": j.version,
            "major": j.major,
            "used_by": java_users(&app, &j.path),
        }))
        .collect();
    Json(json!({ "installed": installed, "downloads": java::downloads() }))
}

async fn available_java() -> Res<Json<Value>> {
    Ok(Json(json!(java::available().await?)))
}

/// POST con la versión mayor (17) descarga; DELETE con la carpeta borra.
async fn download_java(State(app): State<Shared>, Path(major): Path<String>) -> Res<Json<Value>> {
    let major: u32 = major.parse().ok().filter(|m| (8..100).contains(m)).ok_or("Versión de Java no válida.".to_string())?;
    if java::downloads().get(&major.to_string()).is_some_and(|d| d.state != "error") {
        return Err(Fail(StatusCode::CONFLICT, "Esa versión ya se está descargando.".into()));
    }
    app.log_action("", &format!("Descargar Java {major}"), "ok", "Eclipse Temurin, de Adoptium");
    java::mark_started(major);
    tokio::spawn(java::install(app.dir.clone(), major));
    Ok(Json(json!({ "ok": true })))
}

async fn remove_java(State(app): State<Shared>, Path(folder): Path<String>) -> Res<Json<Value>> {
    if !java::valid_folder(&folder) {
        return Err("Carpeta no válida.".to_string().into());
    }
    let used = java_users(&app, &java::root(&app.dir).join(&folder));
    if !used.is_empty() {
        return Err(Fail(StatusCode::CONFLICT, format!("La usan estas instancias: {}. Cámbiales JAVA_HOME primero.", used.join(", "))));
    }
    java::remove(&app.dir, &folder)?;
    app.log_action("", &format!("Borrar Java {folder}"), "ok", "");
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct NewInstance {
    name: String,
    version: String,
    #[serde(default)]
    java_home: String,
    /// Plantilla de la que salen las opciones de Java y los puertos. La versión y JAVA_HOME
    /// los rellena la interfaz con los de la plantilla, y se pueden cambiar.
    #[serde(default)]
    template: String,
}

/// Crea una instancia completa desde una versión descargada, con puertos libres y acceso al Manager.
async fn create_instance(State(app): State<Shared>, Json(body): Json<NewInstance>) -> Res<Json<Value>> {
    let name = body.name.trim().to_string();
    let java_home = body.java_home.trim().to_string();
    if name.is_empty() {
        return Err("Escribe un nombre para la instancia.".to_string().into());
    }
    if !versions::valid(&body.version) {
        return Err("Elige una versión instalada.".to_string().into());
    }
    let home = versions::root(&app.dir).join(&body.version);
    if !home.join("lib").join("catalina.jar").is_file() {
        return Err("Esa versión no está instalada.".to_string().into());
    }
    if !java_home.is_empty() && !std::path::Path::new(&java_home).join("bin").is_dir() {
        return Err("JAVA_HOME no contiene una carpeta bin.".to_string().into());
    }
    let needed = versions::java_needed(&body.version).unwrap_or(8);
    match provision::java_major(&java_home).await {
        None => return Err(format!("No encontré Java{}. Instálala o indica su JAVA_HOME.", if java_home.is_empty() { " en el PATH" } else { " en ese JAVA_HOME" }).into()),
        Some(found) if found < needed => {
            return Err(format!("Tomcat {} necesita Java {needed} o superior, y la Java encontrada es la {found}. Indica otro JAVA_HOME.", body.version).into())
        }
        Some(_) => {}
    }
    let mut taken: std::collections::HashSet<u16> = [app.port].into();
    for i in app.config.lock().unwrap().instances.iter() {
        if let Ok(x) = i.server_xml() {
            taken.extend(x.connectors.iter().map(|c| c.port).chain(x.shutdown));
        }
    }
    let template = if body.template.is_empty() {
        None
    } else {
        Some(app.config.lock().unwrap().templates.iter().find(|t| t.id == body.template).cloned().ok_or("Esa plantilla ya no existe.".to_string())?)
    };
    let java_opts = match &template {
        Some(t) => t.java_options(total_memory_mb())?,
        None => String::new(),
    };
    let start = (
        template.as_ref().and_then(|t| t.http_port).unwrap_or(templates::DEFAULT_HTTP),
        template.as_ref().and_then(|t| t.shutdown_port).unwrap_or(templates::DEFAULT_SHUTDOWN),
    );
    let id = random(10);
    let base = app.dir.join("instances").join(&id);
    let created = provision::create_base(&home, &base, &taken, start).await?;
    let inst = Instance {
        id: id.clone(),
        name: name.clone(),
        home: home.to_string_lossy().into_owned(),
        base: created.base.to_string_lossy().into_owned(),
        java_home,
        java_opts: java_opts.clone(),
        service: String::new(),
        manager_user: provision::PANEL_USER.into(),
        manager_password: created.password,
        env: Vec::new(),
        ..Default::default()
    };
    if let Err(e) = inst.validate() {
        let _ = fs::remove_dir_all(&base);
        return Err(e.into());
    }
    {
        let mut config = app.config.lock().unwrap();
        config.instances.push(inst);
        if let Err(e) = app.save(&config) {
            config.instances.retain(|i| i.id != id);
            drop(config);
            let _ = fs::remove_dir_all(&base);
            return Err(e.into());
        }
    }
    provision::write_meta(&base, &provision::Meta { name: name.clone(), version: body.version.clone(), java_home: body.java_home.trim().into(), java_opts });
    let from = template.map(|t| format!(", plantilla {}", t.name)).unwrap_or_default();
    app.log_action(&name, "Crear instancia", "ok", &format!("Tomcat {}, puerto {}{from}", body.version, created.http));
    Ok(Json(json!({ "id": id, "port": created.http })))
}

// ---------- Plantillas de instancia ----------

async fn list_templates(State(app): State<Shared>) -> Json<Value> {
    Json(json!(app.config.lock().unwrap().templates))
}

/// Crea una plantilla, o la reemplaza si trae el id de una que existe.
async fn save_template(State(app): State<Shared>, Json(t): Json<templates::Template>) -> Res<Json<Value>> {
    let mut t = t.clean()?;
    t.java_options(total_memory_mb())?;
    let mut config = app.config.lock().unwrap();
    if config.templates.iter().any(|o| o.id != t.id && o.name.eq_ignore_ascii_case(&t.name)) {
        return Err(Fail(StatusCode::CONFLICT, format!("Ya hay una plantilla llamada {}.", t.name)));
    }
    let action = match config.templates.iter_mut().find(|o| !t.id.is_empty() && o.id == t.id) {
        Some(slot) => {
            *slot = t.clone();
            "Cambiar plantilla"
        }
        None => {
            t.id = random(10);
            config.templates.push(t.clone());
            "Crear plantilla"
        }
    };
    app.save(&config)?;
    drop(config);
    app.log_action("", action, "ok", &t.name);
    Ok(Json(json!(t)))
}

async fn remove_template(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let mut config = app.config.lock().unwrap();
    let at = config.templates.iter().position(|t| t.id == id).ok_or(Fail(StatusCode::NOT_FOUND, "Esa plantilla ya no existe.".into()))?;
    let removed = config.templates.remove(at);
    app.save(&config)?;
    drop(config);
    app.log_action("", "Borrar plantilla", "ok", &removed.name);
    Ok(Json(json!({ "ok": true })))
}

// ---------- Instancias del panel sin registrar ----------

fn valid_folder(name: &str) -> bool {
    !name.is_empty() && name.len() <= 40 && name.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Carpetas de panel-data/instances que ninguna instancia registrada usa: quedaron al quitar
/// una instancia sin borrar sus archivos.
fn unregistered_folders(app: &App) -> Vec<PathBuf> {
    let used: Vec<PathBuf> = app.config.lock().unwrap().instances.iter()
        .filter_map(|i| fs::canonicalize(i.base_dir()).ok())
        .collect();
    let mut out: Vec<PathBuf> = fs::read_dir(app.dir.join("instances"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("conf").join("server.xml").is_file())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(valid_folder))
        .filter(|p| fs::canonicalize(p).is_ok_and(|p| !used.contains(&p)))
        .collect();
    out.sort();
    out
}

async fn unregistered(State(app): State<Shared>) -> Json<Value> {
    let folders = unregistered_folders(&app);
    let procs = tokio::task::spawn_blocking(tomcat::scan).await.unwrap_or_default();
    let rows: Vec<Value> = folders.iter().map(|base| {
        let folder = base.file_name().unwrap().to_string_lossy().into_owned();
        let meta = provision::read_meta(base);
        let probe = Instance { base: base.to_string_lossy().into_owned(), home: base.to_string_lossy().into_owned(), ..Default::default() };
        let modified = fs::metadata(base).and_then(|m| m.modified()).ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
        json!({
            "folder": folder,
            "name": meta.as_ref().map(|m| m.name.clone()),
            "version": provision::identify_version(base, &app.dir).map(|(v, from)| {
                let home = versions::root(&app.dir).join(&v);
                json!({ "number": v, "from": from, "installed": home.join("lib").join("catalina.jar").is_file() })
            }),
            "ports": probe.server_xml().ok().map(|x| x.connectors.iter().map(|c| c.port).collect::<Vec<_>>()),
            "running": tomcat::find_in(&procs, &probe).is_some(),
            "modified": modified,
        })
    }).collect();
    Json(json!(rows))
}

#[derive(Deserialize)]
struct Recover {
    folder: String,
    name: String,
}

/// Vuelve a agregar una instancia creada por el panel a partir de su carpeta.
async fn recover_instance(State(app): State<Shared>, Json(b): Json<Recover>) -> Res<Json<Value>> {
    let name = b.name.trim().to_string();
    if name.is_empty() {
        return Err("Escribe un nombre para la instancia.".to_string().into());
    }
    let base = unregistered_folders(&app)
        .into_iter()
        .find(|p| valid_folder(&b.folder) && p.file_name().is_some_and(|n| n == b.folder.as_str()))
        .ok_or("Esa carpeta ya no está o ya está registrada.".to_string())?;
    // La versión sale de la carpeta, nunca de quien la recupera: con otra, Tomcat podría no arrancar.
    let (version, _) = provision::identify_version(&base, &app.dir)
        .ok_or("No pude identificar la versión de Tomcat de esa carpeta.".to_string())?;
    let home = versions::root(&app.dir).join(&version);
    if !home.join("lib").join("catalina.jar").is_file() {
        return Err(format!("Esa instancia usa Tomcat {version}, que no está descargada. Descárgala en Configuración → Versiones de Tomcat.").into());
    }
    let meta = provision::read_meta(&base).unwrap_or_default();
    let password = provision::panel_password(&base);
    let mut id = b.folder.clone();
    if app.config.lock().unwrap().instances.iter().any(|i| i.id == id) {
        id = random(10);
    }
    let inst = Instance {
        id: id.clone(),
        name: name.clone(),
        home: home.to_string_lossy().into_owned(),
        base: base.to_string_lossy().into_owned(),
        java_home: meta.java_home,
        java_opts: meta.java_opts.clone(),
        service: String::new(),
        manager_user: if password.is_some() { provision::PANEL_USER.into() } else { String::new() },
        manager_password: password.unwrap_or_default(),
        env: Vec::new(),
        ..Default::default()
    };
    inst.validate()?;
    let mut inst = inst;
    // Con claves con hash la del panel no se puede leer: se le genera otra.
    if inst.manager_user.is_empty() && !matches!(users::realm(&inst), credentials::Realm::Plain | credentials::Realm::Missing) {
        if let Ok((password, _)) = provision::add_panel_user(&inst) {
            inst.manager_user = provision::PANEL_USER.into();
            inst.manager_password = password;
        }
    }
    {
        let mut config = app.config.lock().unwrap();
        config.instances.push(inst.clone());
        app.save(&config)?;
    }
    provision::write_meta(&base, &provision::Meta { name: name.clone(), version: version.clone(), java_home: inst.java_home.clone(), java_opts: meta.java_opts });
    app.log_action(&name, "Recuperar instancia", "ok", &format!("Carpeta {}, Tomcat {version}", base.display()));
    Ok(Json(json!({ "id": id, "running": tomcat::is_running(&inst).await })))
}

/// Agrega el usuario del panel al tomcat-users.xml de una instancia existente.
async fn setup_manager_user(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let (password, backup) = match provision::add_panel_user(&inst) {
        Ok(v) => v,
        Err(e) => {
            app.log_action(&inst.name, "Configurar usuario del Manager", "error", &e);
            return Err(e.into());
        }
    };
    {
        let mut config = app.config.lock().unwrap();
        if let Some(slot) = config.instances.iter_mut().find(|i| i.id == id) {
            slot.manager_user = provision::PANEL_USER.into();
            slot.manager_password = password;
        }
        app.save(&config)?;
    }
    let manager = inst.server_xml().map(|x| x.app_base.join("manager").is_dir()).unwrap_or(false);
    let detail = format!("Respaldo en {}", backup.display());
    app.log_action(&inst.name, "Configurar usuario del Manager", "ok", &detail);
    Ok(Json(json!({ "backup": backup, "manager_installed": manager, "running": tomcat::is_running(&inst).await })))
}

// ---------- Cambiar de versión de Tomcat ----------

/// Por qué una instancia no puede cambiar de versión desde el panel, si es el caso.
fn upgrade_blocker(inst: &Instance) -> Option<String> {
    if !inst.service.is_empty() {
        return Some("Este Tomcat corre como servicio: su CATALINA_HOME está en la configuración del servicio, no en el panel.".into());
    }
    let same = inst.base.is_empty() || fs::canonicalize(&inst.base).ok() == fs::canonicalize(&inst.home).ok();
    if same {
        return Some("Esta instancia tiene Tomcat y su configuración en la misma carpeta (sin un CATALINA_BASE aparte), así que no se puede cambiar de versión desde el panel.".into());
    }
    if inst.version().is_none() {
        return Some("No pude leer la versión actual de Tomcat de esta instancia.".into());
    }
    None
}

#[derive(Deserialize)]
struct UpgradeQuery {
    #[serde(default)]
    version: String,
}

/// Lo que pasaría al cambiar a otra versión, sin tocar nada.
async fn upgrade_preview(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<UpgradeQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let current = inst.version().unwrap_or_default();
    let candidates: Vec<Value> = versions::installed(&app.dir)
        .into_iter()
        .filter(|v| v.version != current)
        .map(|v| json!({ "version": v.version, "java": versions::java_needed(&v.version) }))
        .collect();
    let mut out = json!({
        "current": current,
        "candidates": candidates,
        "blocker": upgrade_blocker(&inst),
        "running": tomcat::is_running(&inst).await,
    });
    if !q.version.is_empty() && out["blocker"].is_null() {
        let (new_home, plan) = upgrade_plan(&app, &inst, &q.version)?;
        let needed = versions::java_needed(&q.version).unwrap_or(8);
        let found = provision::java_major(&inst.java_home).await;
        out["plan"] = json!(plan);
        out["java"] = json!({ "needed": needed, "found": found, "ok": found.is_some_and(|f| f >= needed) });
        out["home"] = json!(tomcat::plain_path(&new_home.to_string_lossy()));
    }
    Ok(Json(out))
}

fn upgrade_plan(app: &App, inst: &Instance, version: &str) -> Result<(PathBuf, upgrade::Plan), String> {
    if !versions::valid(version) {
        return Err("Versión no válida.".into());
    }
    let new_home = versions::root(&app.dir).join(version);
    if !new_home.join("lib").join("catalina.jar").is_file() {
        return Err(format!("Tomcat {version} no está descargado. Descárgalo en Configuración → Versiones de Tomcat."));
    }
    let current = inst.version().ok_or("No pude leer la versión actual de Tomcat de esta instancia.")?;
    if current == version {
        return Err(format!("La instancia ya usa Tomcat {version}."));
    }
    let app_base = inst.server_xml().map(|x| x.app_base).unwrap_or_else(|_| inst.base_dir().join("webapps"));
    let plan = upgrade::plan(std::path::Path::new(&inst.home), &new_home, &inst.base_dir(), &app_base, &current, version);
    Ok((new_home, plan))
}

#[derive(Deserialize)]
struct UpgradeBody {
    version: String,
}

/// Cambia la instancia a otra versión descargada. Tomcat tiene que estar detenido.
async fn upgrade_instance(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<UpgradeBody>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if let Some(why) = upgrade_blocker(&inst) {
        return Err(why.into());
    }
    upgrade_plan(&app, &inst, &b.version)?;
    let shared = app.clone();
    run_op(&app, inst, format!("Cambiar a Tomcat {}", b.version), move |inst, rep| async move {
        let app = shared;
        if tomcat::is_running(&inst).await {
            return Err("Detén Tomcat antes de cambiar de versión.".into());
        }
        let needed = versions::java_needed(&b.version).unwrap_or(8);
        match provision::java_major(&inst.java_home).await {
            None => return Err("No encontré la Java de esta instancia. Revisa JAVA_HOME en Ajustes.".into()),
            Some(found) if found < needed => {
                return Err(format!("Tomcat {} necesita Java {needed} o superior, y esta instancia usa la {found}. Cambia JAVA_HOME en Ajustes primero.", b.version))
            }
            Some(_) => {}
        }
        let (new_home, plan) = upgrade_plan(&app, &inst, &b.version)?;
        let base = inst.base_dir();
        let backup = upgrade::backup_dir(&base, &plan.from, &plan.to);
        rep.step(&format!("Respaldando conf/ en {}", tomcat::plain_path(&backup.to_string_lossy())));
        rep.step("Actualizando conf/ y el Manager");
        upgrade::apply(&plan, &new_home, &base, &backup)?;
        // Las JSP compiladas con la versión anterior no sirven.
        logs::empty(&base.join("work"));
        let home_text = new_home.to_string_lossy().into_owned();
        let saved = {
            let mut config = app.config.lock().unwrap();
            match config.instances.iter_mut().find(|i| i.id == inst.id) {
                Some(slot) => {
                    slot.home = home_text.clone();
                    let updated = slot.clone();
                    app.save(&config).map(|_| updated)
                }
                None => Err("La instancia ya no está registrada.".to_string()),
            }
        };
        let updated = match saved {
            Ok(u) => u,
            Err(e) => {
                upgrade::undo(&plan, &base, &backup);
                return Err(e);
            }
        };
        if let Some(owned) = owned_base(&app, &updated) {
            provision::write_meta(&owned, &provision::Meta { name: updated.name.clone(), version: b.version.clone(), java_home: updated.java_home.clone(), java_opts: updated.java_opts.clone() });
        }
        let mut summary = format!("De Tomcat {} a {}.", plan.from, plan.to);
        if !plan.conf.keep.is_empty() {
            summary.push_str(&format!(" Se conservaron tus cambios en {}.", plan.conf.keep.join(", ")));
        }
        rep.step("Comprobando la configuración con la versión nueva");
        match tomcat::configtest(&updated).await {
            tomcat::Check::Failed(lines) => {
                let first = lines.first().cloned().unwrap_or_default();
                rep.config_errors(lines);
                Ok(Health::Warn(format!("{summary} La configuración tiene errores con la versión nueva y Tomcat no arrancaría: {first}. Corrígelos o vuelve a Tomcat {}.", plan.from)))
            }
            _ if !plan.apps.is_empty() => Ok(Health::Warn(format!("{summary} Revisa las apps: {}", plan.apps.join(" ")))),
            _ => Ok(Health::Ok(format!("{summary} Ya puedes iniciarla."))),
        }
    })
}

// ---------- Sesiones ----------

async fn session_counts(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !sessions::configured(&inst) {
        return Ok(Json(json!({ "configured": false })));
    }
    Ok(Json(match sessions::counts(&inst).await {
        Ok(counts) => json!({ "configured": true, "counts": counts }),
        Err(e) => json!({ "configured": true, "error": e }),
    }))
}

async fn session_detail(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<Upload>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !sessions::configured(&inst) {
        return Err("Configura el acceso al Manager en Ajustes para ver las sesiones.".to_string().into());
    }
    if !deploy::valid_app(&q.app) {
        return Err("Nombre de app no válido.".to_string().into());
    }
    match sessions::detail(&inst, &q.app).await {
        Ok(d) => {
            app.log_action(&inst.name, &format!("Ver sesiones de {}", q.app), "ok", &format!("{} sesiones", d.total));
            Ok(Json(json!({ "total": d.total, "sessions": d.sessions, "limit": sessions::MAX_DETAIL, "now": d.now, "timeout": d.timeout, "kind": d.kind })))
        }
        Err(e) => {
            app.log_action(&inst.name, &format!("Ver sesiones de {}", q.app), "error", &e);
            Err(e.into())
        }
    }
}

// ---------- Archivos de configuración ----------

#[derive(Deserialize)]
struct ConfQuery {
    path: String,
    #[serde(default)]
    backup: String,
}

async fn conf_files(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    Ok(Json(json!({ "files": confedit::list(&inst), "service": !inst.service.is_empty() })))
}

async fn conf_open(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<ConfQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let opened = confedit::open(&inst, &q.path)?;
    let backups: Vec<Value> = confedit::backups(&inst, &q.path)?
        .into_iter()
        .map(|(stamp, size)| json!({ "stamp": stamp, "size": size }))
        .collect();
    Ok(Json(json!({ "file": opened, "backups": backups, "effect": confedit::effect(&q.path) })))
}

async fn conf_backup(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<ConfQuery>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    Ok(Json(json!({ "text": confedit::read_backup(&inst, &q.path, &q.backup)? })))
}

#[derive(Deserialize)]
struct ConfSave {
    path: String,
    text: String,
    version: String,
}

async fn conf_save(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<ConfSave>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let action = format!("Editar {}", b.path);
    // La misma regla que en Ajustes: encendido, Tomcat escucha en el puerto de apagado anterior.
    if b.path == "conf/server.xml" && tomcat::is_running(&inst).await {
        let old = confedit::open(&inst, &b.path)?.text;
        let shutdown = |t: &str| settings::ports(t).ok().and_then(|r| r.into_iter().find(|r| r.key == "shutdown")).map(|r| r.port);
        if shutdown(&old).is_some() && shutdown(&old) != shutdown(&b.text) {
            return Err("Detén Tomcat para cambiar el puerto de apagado: encendido escucha en el anterior, y el panel ya no podría detenerlo.".to_string().into());
        }
    }
    match confedit::save(&inst, &b.path, &b.text, &b.version) {
        Ok(saved) => {
            let changed = saved.backup.is_some() || b.version.is_empty();
            if changed {
                let detail = saved.backup.as_ref().map_or("Archivo nuevo".into(), |s| format!("Respaldo {s}"));
                app.log_action(&inst.name, &action, "ok", &detail);
            }
            Ok(Json(json!({
                "version": saved.version,
                "changed": changed,
                "warnings": saved.warnings,
                "effect": confedit::effect(&b.path),
                "running": tomcat::is_running(&inst).await,
            })))
        }
        Err(e) if e == "CONFLICT" => Err(Fail(
            StatusCode::CONFLICT,
            "El archivo cambió en disco desde que lo abriste. Vuelve a abrirlo para ver la versión actual.".into(),
        )),
        Err(e) => {
            app.log_action(&inst.name, &action, "error", &e);
            Err(e.into())
        }
    }
}

#[derive(Deserialize)]
struct NewConf {
    name: String,
}

/// Crea un archivo en conf/: vacío, o con lo que se subió, byte por byte.
async fn conf_new(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<NewConf>, body: axum::body::Bytes) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let path = confedit::new_path(&inst, &q.name)?;
    let action = format!("Crear {path}");
    match confedit::create(&inst, &path, &body) {
        Ok(warnings) => {
            app.log_action(&inst.name, &action, "ok", if body.is_empty() { "Vacío" } else { "Subido" });
            Ok(Json(json!({ "path": path, "warnings": warnings, "effect": confedit::effect(&path) })))
        }
        Err(e) => {
            app.log_action(&inst.name, &action, "error", &e);
            Err(e.into())
        }
    }
}

#[derive(Deserialize)]
struct ConfDelete {
    path: String,
    version: String,
}

async fn conf_delete(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<ConfDelete>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let action = format!("Borrar {}", q.path);
    match confedit::delete(&inst, &q.path, &q.version) {
        Ok(backup) => {
            app.log_action(&inst.name, &action, "ok", &format!("Respaldo {backup}"));
            Ok(Json(json!({ "backup": backup })))
        }
        Err(e) if e == "CONFLICT" => Err(Fail(StatusCode::CONFLICT, "El archivo cambió en disco desde que lo abriste. Vuelve a abrirlo.".into())),
        Err(e) => {
            app.log_action(&inst.name, &action, "error", &e);
            Err(e.into())
        }
    }
}

// ---------- Usuarios de Tomcat ----------

async fn list_users(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let listing = users::list(&inst)?;
    let roles: HashMap<&str, &str> = users::KNOWN_ROLES.iter().copied().collect();
    Ok(Json(json!({ "list": listing, "role_help": roles, "running": tomcat::is_running(&inst).await })))
}

#[derive(Deserialize)]
struct UserChange {
    #[serde(default)]
    original: String,
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    roles: Vec<String>,
    version: String,
    #[serde(default)]
    remove: bool,
}

/// Agrega, edita o quita un usuario. Se guarda con el editor: valida, respalda y no pisa cambios.
async fn change_user(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<UserChange>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let text = confedit::open(&inst, users::FILE)?.text;
    let (action, new_text) = if b.remove {
        (format!("Quitar usuario de Tomcat {}", b.original), users::remove(&inst, &text, &b.original)?)
    } else {
        let change = users::Change { original: b.original.clone(), username: b.username.clone(), password: b.password.clone(), roles: b.roles.clone() };
        let verb = if b.original.is_empty() { "Agregar" } else { "Editar" };
        (format!("{verb} usuario de Tomcat {}", b.username.trim()), users::apply(&inst, &text, &change)?)
    };
    match confedit::save(&inst, users::FILE, &new_text, &b.version) {
        Ok(saved) => {
            let detail = saved.backup.map(|s| format!("Respaldo {s}")).unwrap_or_default();
            app.log_action(&inst.name, &action, "ok", &detail);
            Ok(Json(json!({ "warnings": saved.warnings, "running": tomcat::is_running(&inst).await })))
        }
        Err(e) if e == "CONFLICT" => Err(Fail(
            StatusCode::CONFLICT,
            "tomcat-users.xml cambió en disco desde que abriste la lista. Recárgala y vuelve a intentarlo.".into(),
        )),
        Err(e) => {
            app.log_action(&inst.name, &action, "error", &e);
            Err(e.into())
        }
    }
}

/// Pasa las claves de tomcat-users.xml a hash y agrega el CredentialHandler en server.xml.
/// Los dos archivos se guardan con respaldo; si Tomcat no acepta la configuración, se vuelven
/// atrás. Con Tomcat encendido, lo reinicia para que lea el Realm nuevo.
async fn enable_hashing(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if users::realm(&inst) != credentials::Realm::Plain {
        return Err("Solo se puede activar en un Tomcat que guarda las claves en texto plano, con el UserDatabaseRealm de siempre.".to_string().into());
    }
    let server = confedit::open(&inst, "conf/server.xml")?;
    let people = confedit::open(&inst, users::FILE)?;
    if !server.writable || !people.writable {
        return Err("El usuario del panel no puede escribir server.xml o tomcat-users.xml.".to_string().into());
    }
    let server_new = credentials::enable(&server.text)?;
    let credentials::Realm::Hashed(handler) = credentials::realm_of(&server_new) else {
        return Err("No pude preparar el CredentialHandler.".to_string().into());
    };
    // La clave del usuario del panel sale de su configuración: es la que sabe que funciona.
    let known: Vec<(String, String)> = if inst.manager_user.is_empty() { vec![] } else { vec![(inst.manager_user.clone(), inst.manager_password.clone())] };
    let result = credentials::hash_all(&people.text, &handler, &known)?;
    let (people_new, count) = (result.text, result.hashed);
    run_op(&app, inst, "Guardar claves con hash".into(), move |inst, rep| async move {
        rep.step(&format!("Pasando a hash {count} {}", if count == 1 { "clave" } else { "claves" }));
        if !result.kept.is_empty() {
            rep.step(&format!("Ya tenían forma de hash y se dejaron como estaban: {}", result.kept.join(", ")));
        }
        let conflict = |e: String| if e == "CONFLICT" { "El archivo cambió en disco mientras tanto. Vuelve a intentarlo.".to_string() } else { e };
        let saved_server = confedit::save(&inst, "conf/server.xml", &server_new, &server.version).map_err(conflict)?;
        let saved_people = match confedit::save(&inst, users::FILE, &people_new, &people.version) {
            Ok(s) => s,
            Err(e) => {
                let _ = confedit::save(&inst, "conf/server.xml", &server.text, &saved_server.version);
                return Err(conflict(e));
            }
        };
        let undo = || {
            let _ = confedit::save(&inst, users::FILE, &people.text, &saved_people.version);
            let _ = confedit::save(&inst, "conf/server.xml", &server.text, &saved_server.version);
        };
        rep.step("Comprobando la configuración");
        if let tomcat::Check::Failed(lines) = tomcat::configtest(&inst).await {
            undo();
            rep.config_errors(lines);
            return Err("Tomcat no aceptó la configuración nueva. Se volvieron atrás los dos archivos.".into());
        }
        if !tomcat::is_running(&inst).await {
            return Ok(Health::Ok(format!("Listo: {count} {} con hash. Tomcat las usará al iniciar.", if count == 1 { "clave quedó" } else { "claves quedaron" })));
        }
        rep.step("Deteniendo Tomcat");
        tomcat::stop(&inst).await?;
        rep.step("Iniciando Tomcat");
        let started = tomcat::start(&inst).await?;
        let health = tomcat::wait_ready(&inst, &started, None).await?;
        if sessions::configured(&inst) {
            rep.step("Comprobando el acceso al Manager");
            if let Err(e) = sessions::states(&inst).await {
                return Ok(Health::Warn(format!("Las claves quedaron con hash, pero el panel no pudo entrar al Manager: {e}. Los archivos anteriores están en el historial de la pestaña Archivos.")));
            }
        }
        Ok(match health {
            Health::Ok(_) => Health::Ok(format!("Listo: {count} {} con hash y Tomcat reiniciado.", if count == 1 { "clave quedó" } else { "claves quedaron" })),
            warn => warn,
        })
    })
}

// ---------- Puertos y memoria ----------

fn total_memory_mb() -> u64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.total_memory() / 1024 / 1024
}

async fn get_settings(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let server = confedit::open(&inst, "conf/server.xml")?;
    let ports = settings::ports(&server.text)?;
    let (xms, xmx) = settings::heap(&inst.java_opts);
    let setenv = confedit::list(&inst).into_iter().find(|f| f.path.starts_with("bin/setenv")).filter(|f| f.exists);
    let setenv_heap = setenv.is_some_and(|f| confedit::open(&inst, &f.path).is_ok_and(|o| settings::setenv_heap(&o.text)));
    let proc = tomcat::find(&inst).await;
    Ok(Json(json!({
        "ports": ports,
        "version": server.version,
        "writable": server.writable,
        "memory": {
            "xms": xms, "xmx": xmx, "total_mb": total_memory_mb(),
            "other": settings::other_opts(&inst.java_opts),
            "running_xmx": proc.as_ref().and_then(|p| p.heap.clone()),
            "setenv": setenv_heap,
            "service": !inst.service.is_empty(),
        },
        "running": proc.is_some() || tomcat::is_running(&inst).await,
        "recovery": { "auto_restart": inst.auto_restart, "start_with_panel": inst.start_with_panel },
        "cleanup": {
            "keep_days": inst.log_keep_days,
            "logs": logs::size(&inst.logs_dir()),
            "work": logs::size(&inst.base_dir().join("work")),
            "temp": logs::size(&inst.base_dir().join("temp")),
        },
        "certs": app.watch.lock().unwrap().certs.get(&inst.id).cloned().unwrap_or_default(),
    })))
}

#[derive(Deserialize)]
struct RecoveryBody {
    auto_restart: bool,
    start_with_panel: bool,
}

async fn save_recovery(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<RecoveryBody>) -> Res<Json<Value>> {
    let name = {
        let mut config = app.config.lock().unwrap();
        let slot = config.instances.iter_mut().find(|i| i.id == id).ok_or(Fail(StatusCode::NOT_FOUND, "Esa instancia ya no está registrada.".into()))?;
        slot.auto_restart = b.auto_restart;
        slot.start_with_panel = b.start_with_panel;
        let name = slot.name.clone();
        app.save(&config)?;
        name
    };
    if !b.auto_restart {
        let mut watch = app.watch.lock().unwrap();
        watch.restarts.remove(&id);
        watch.gave_up.remove(&id);
    }
    let yes_no = |v: bool| if v { "sí" } else { "no" };
    app.log_action(&name, "Cambiar recuperación", "ok", &format!("Reinicio automático: {} · Encender al iniciar el panel: {}", yes_no(b.auto_restart), yes_no(b.start_with_panel)));
    Ok(Json(json!({ "ok": true })))
}

// ---------- Variables de entorno ----------

/// Los archivos de conf/ que Tomcat lee con su Digester: ahí puede reemplazar ${NOMBRE}.
fn conf_with_properties(inst: &Instance) -> Vec<(String, PathBuf)> {
    let conf = inst.base_dir().join("conf");
    let mut out: Vec<(String, PathBuf)> = ["server.xml", "context.xml"].iter().map(|f| (format!("conf/{f}"), conf.join(f))).collect();
    // conf/Catalina/localhost/app.xml: los contextos de cada app.
    for engine in fs::read_dir(&conf).into_iter().flatten().flatten().filter(|e| e.path().is_dir()) {
        for host in fs::read_dir(engine.path()).into_iter().flatten().flatten().filter(|e| e.path().is_dir()) {
            let mut files: Vec<_> = fs::read_dir(host.path()).into_iter().flatten().flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "xml"))
                .map(|e| e.path())
                .collect();
            files.sort();
            for path in files {
                let rel = format!("conf/{}/{}/{}", engine.file_name().to_string_lossy(), host.file_name().to_string_lossy(), path.file_name().unwrap().to_string_lossy());
                out.push((rel, path));
            }
        }
    }
    out
}

/// Cada ${NOMBRE} usado en conf/, en qué archivos y si hay una variable con ese nombre.
fn env_references(inst: &Instance) -> Vec<Value> {
    let mut refs: Vec<(String, bool, Vec<String>)> = Vec::new();
    for (rel, path) in conf_with_properties(inst) {
        let Ok(text) = fs::read_to_string(&path) else { continue };
        for (name, default) in envvars::references(&text) {
            match refs.iter_mut().find(|r| r.0 == name) {
                Some(r) => {
                    r.1 &= default;
                    r.2.push(rel.clone());
                }
                None => refs.push((name, default, vec![rel.clone()])),
            }
        }
    }
    refs.into_iter()
        .map(|(name, default, files)| json!({ "defined": inst.env.iter().any(|v| v.name == name), "name": name, "default": default, "files": files }))
        .collect()
}

async fn get_env(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let setenv = confedit::list(&inst).into_iter().find(|f| f.path.starts_with("bin/setenv")).filter(|f| f.exists);
    let overridden = setenv
        .and_then(|f| confedit::open(&inst, &f.path).ok())
        .map(|o| envvars::overridden_by_setenv(&o.text, &inst.env))
        .unwrap_or_default();
    Ok(Json(json!({
        "vars": envvars::shown(&inst.env),
        "overridden": overridden,
        "in_conf": inst.env_in_conf,
        "references": env_references(&inst),
        "service": !inst.service.is_empty(),
        "running": tomcat::is_running(&inst).await,
    })))
}

#[derive(Deserialize)]
struct EnvBody {
    vars: Vec<envvars::Row>,
    /// Usar las variables en los archivos de conf/. Sin este campo queda como estaba.
    #[serde(default)]
    in_conf: Option<bool>,
}

async fn save_env(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<EnvBody>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !inst.service.is_empty() {
        return Err("Este Tomcat corre como servicio: sus variables de entorno se configuran en el servicio, no en el panel.".to_string().into());
    }
    let (vars, summary) = envvars::merge(&inst.env, b.vars)?;
    let in_conf = b.in_conf.unwrap_or(inst.env_in_conf);
    let vars_changed = vars != inst.env;
    let conf_changed = in_conf != inst.env_in_conf;
    {
        let mut config = app.config.lock().unwrap();
        let slot = config.instances.iter_mut().find(|i| i.id == id).ok_or_else(|| "La instancia ya no existe.".to_string())?;
        slot.env = vars;
        slot.env_in_conf = in_conf;
        app.save(&config)?;
    }
    if vars_changed {
        // Solo los nombres: los valores no quedan en el historial.
        app.log_action(&inst.name, "Cambiar variables de entorno", "ok", &summary);
    }
    if conf_changed {
        let detail = if in_conf { "Tomcat reemplaza ${NOMBRE} en server.xml y los context.xml" } else { "Tomcat ya no reemplaza ${NOMBRE} en conf/" };
        app.log_action(&inst.name, "Variables en conf/", "ok", detail);
    }
    let changed = vars_changed || conf_changed;
    Ok(Json(json!({ "changed": changed, "running": tomcat::is_running(&inst).await })))
}

#[derive(Deserialize)]
struct PortsBody {
    ports: HashMap<String, i32>,
    version: String,
}

async fn save_ports(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<PortsBody>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let text = confedit::open(&inst, "conf/server.xml")?.text;
    let before = settings::ports(&text)?;
    let new_text = settings::apply_ports(&text, &b.ports)?;
    let after = settings::ports(&new_text)?;
    // Encendido, Tomcat escucha en el puerto de apagado viejo: con el nuevo en server.xml,
    // "catalina stop" ya no lo alcanzaría.
    let shutdown = |rows: &[settings::PortRow]| rows.iter().find(|r| r.key == "shutdown").and_then(|r| r.port);
    if shutdown(&before) != shutdown(&after) && tomcat::is_running(&inst).await {
        return Err("Detén Tomcat para cambiar el puerto de apagado: encendido escucha en el anterior, y el panel ya no podría detenerlo.".to_string().into());
    }
    // Sin repetidos dentro de la instancia, ni con el panel, ni con otras instancias.
    let mut seen = HashMap::new();
    for r in after.iter().filter(|r| !r.fixed) {
        let Some(p) = r.port else { continue };
        if let Some(other) = seen.insert(p, r.kind.clone()) {
            return Err(format!("El puerto {p} está repetido ({other} y {}).", r.kind).into());
        }
        if p == app.port {
            return Err(format!("El puerto {p} lo usa el panel.").into());
        }
    }
    let others: Vec<(String, Vec<u16>)> = app.config.lock().unwrap().instances.iter()
        .filter(|o| o.id != inst.id)
        .filter_map(|o| o.server_xml().ok().map(|x| (o.name.clone(), x.connectors.iter().map(|c| c.port).chain(x.shutdown).collect())))
        .collect();
    for (name, used) in &others {
        if let Some(p) = seen.keys().find(|p| used.contains(p)) {
            return Err(format!("El puerto {p} ya lo usa la instancia {name}.").into());
        }
    }
    let changed: Vec<u16> = after.iter().filter_map(|r| r.port).filter(|p| !before.iter().any(|b| b.port == Some(*p))).collect();
    let mut warnings = Vec::new();
    for p in &changed {
        if tomcat::port_in_use("127.0.0.1", *p).await {
            warnings.push(format!("El puerto {p} ya está en uso por otro programa: Tomcat no podrá iniciar hasta que se libere."));
        }
    }
    match confedit::save(&inst, "conf/server.xml", &new_text, &b.version) {
        Ok(saved) => {
            let detail = changed.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", ");
            app.log_action(&inst.name, "Cambiar puertos", "ok", &if detail.is_empty() { "Sin cambios".into() } else { format!("Nuevos: {detail}") });
            warnings.extend(saved.warnings);
            Ok(Json(json!({ "warnings": warnings, "running": tomcat::is_running(&inst).await, "changed": !changed.is_empty() || saved.backup.is_some() })))
        }
        Err(e) if e == "CONFLICT" => Err(Fail(StatusCode::CONFLICT, "server.xml cambió en disco desde que abriste los ajustes. Recárgalos y vuelve a intentarlo.".into())),
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct MemoryBody {
    xms: Option<u64>,
    xmx: Option<u64>,
    /// Las demás opciones de Java. Sin este campo se conservan las que había.
    other: Option<String>,
}

async fn save_memory(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<MemoryBody>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !inst.service.is_empty() {
        return Err("Este Tomcat corre como servicio: sus opciones de Java se configuran en el servicio, no en el panel.".to_string().into());
    }
    let base_opts = b.other.as_deref().map(str::trim).unwrap_or(&inst.java_opts);
    let opts = settings::with_heap(base_opts, b.xms, b.xmx, total_memory_mb())?;
    let updated = {
        let mut config = app.config.lock().unwrap();
        let slot = config.instances.iter_mut().find(|i| i.id == id).ok_or("Esa instancia ya no está registrada.".to_string())?;
        slot.java_opts = opts.clone();
        let updated = slot.clone();
        app.save(&config)?;
        updated
    };
    if let (Some(base), Some(version)) = (owned_base(&app, &updated), updated.version()) {
        provision::write_meta(&base, &provision::Meta { name: updated.name.clone(), version, java_home: updated.java_home.clone(), java_opts: opts.clone() });
    }
    let show = |v: Option<u64>| v.map_or("por defecto".to_string(), settings::human);
    app.log_action(&inst.name, "Cambiar memoria", "ok", &format!("Inicial {}, máxima {}", show(b.xms), show(b.xmx)));
    Ok(Json(json!({ "java_opts": opts, "running": tomcat::is_running(&inst).await })))
}

// ---------- Logs ----------

fn log_entries(inst: &Instance) -> Vec<logs::LogEntry> {
    logs::entries(&inst.logs_dir())
}

/// Los que se pueden ver en la consola: los comprimidos no.
fn log_files(inst: &Instance) -> Vec<String> {
    log_entries(inst).into_iter().filter(|f| !logs::compressed(&f.name)).map(|f| f.name).collect()
}

async fn log_list(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let now = std::time::SystemTime::now();
    let files: Vec<Value> = log_entries(&inst)
        .into_iter()
        .map(|f| {
            let modified = f.modified.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            json!({ "name": f.name, "size": f.size, "modified": modified, "compressed": logs::compressed(&f.name), "in_use": logs::in_use(&f, now) })
        })
        .collect();
    Ok(Json(json!({
        "files": files,
        "folder": tomcat::plain_path(&inst.logs_dir().to_string_lossy()),
        "keep_days": inst.log_keep_days,
    })))
}

#[derive(Deserialize)]
struct DeleteLogs {
    /// Estos archivos, o los que lleven más de `older_than` días sin cambios.
    #[serde(default)]
    files: Vec<String>,
    older_than: Option<u32>,
}

/// En el historial: «3 archivos, 12.4 MB».
fn removed_text(r: &logs::Removed) -> String {
    let mut text = format!("{} {}, {}", r.files, if r.files == 1 { "archivo" } else { "archivos" }, logs::human(r.bytes));
    if !r.failed.is_empty() {
        text.push_str(&format!(". No se pudieron borrar: {}", r.failed.join("; ")));
    }
    text
}

async fn delete_logs(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<DeleteLogs>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let dir = inst.logs_dir();
    let now = std::time::SystemTime::now();
    let names: Vec<String> = match b.older_than {
        Some(days) if days >= 1 => logs::older_than(&logs::entries(&dir), days, now).into_iter().map(|e| e.name.clone()).collect(),
        Some(_) => return Err("Los días van desde 1.".to_string().into()),
        None if b.files.is_empty() => return Err("Elige qué logs borrar.".to_string().into()),
        None => b.files,
    };
    let removed = tokio::task::spawn_blocking(move || logs::delete(&dir, &names, now)).await.map_err(|_| "Error interno del panel.".to_string())??;
    let what = match b.older_than {
        Some(days) => format!("de más de {days} días"),
        None => "elegidos".to_string(),
    };
    let result = if removed.failed.is_empty() { "ok" } else { "warn" };
    app.log_action(&inst.name, &format!("Borrar logs {what}"), result, &removed_text(&removed));
    Ok(Json(json!({ "files": removed.files, "bytes": removed.bytes, "failed": removed.failed })))
}

#[derive(Deserialize)]
struct CleanBody {
    #[serde(default)]
    work: bool,
    #[serde(default)]
    temp: bool,
}

/// Vacía work/ (las JSP compiladas y las sesiones guardadas) y temp/. Solo con Tomcat detenido,
/// también el de cualquier otra instancia que use la misma carpeta.
async fn clean_dirs(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<CleanBody>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    if !b.work && !b.temp {
        return Err("Elige qué carpetas vaciar.".to_string().into());
    }
    let base = fs::canonicalize(inst.base_dir()).unwrap_or(inst.base_dir());
    let sharing: Vec<Instance> = app.config.lock().unwrap().instances.iter().filter(|i| fs::canonicalize(i.base_dir()).unwrap_or(i.base_dir()) == base).cloned().collect();
    for other in &sharing {
        if tomcat::is_running(other).await {
            return Err(if other.id == inst.id {
                "Detén Tomcat antes de vaciar work/ y temp/: los está usando.".to_string()
            } else {
                format!("La instancia {} usa la misma carpeta y está encendida: detenla antes.", other.name)
            }
            .into());
        }
    }
    let dirs: Vec<&str> = [(b.work, "work"), (b.temp, "temp")].into_iter().filter(|(on, _)| *on).map(|(_, d)| d).collect();
    let root = inst.base_dir();
    let names: Vec<String> = dirs.iter().map(|d| d.to_string()).collect();
    let removed = tokio::task::spawn_blocking(move || {
        let mut total = logs::Removed::default();
        for d in &names {
            let r = logs::empty(&root.join(d));
            total.files += r.files;
            total.bytes += r.bytes;
            total.failed.extend(r.failed);
        }
        total
    })
    .await
    .map_err(|_| "Error interno del panel.".to_string())?;
    let result = if removed.failed.is_empty() { "ok" } else { "warn" };
    let action = format!("Vaciar {}", dirs.iter().map(|d| format!("{d}/")).collect::<Vec<_>>().join(" y "));
    app.log_action(&inst.name, &action, result, &removed_text(&removed));
    Ok(Json(json!({ "files": removed.files, "bytes": removed.bytes, "failed": removed.failed })))
}

#[derive(Deserialize)]
struct LogKeepBody {
    /// Sin valor: no se borran solos.
    keep_days: Option<u16>,
}

async fn save_log_keep(State(app): State<Shared>, Path(id): Path<String>, Json(b): Json<LogKeepBody>) -> Res<Json<Value>> {
    if b.keep_days.is_some_and(|d| !(1..=3650).contains(&d)) {
        return Err("Los días van entre 1 y 3650.".to_string().into());
    }
    let name = {
        let mut config = app.config.lock().unwrap();
        let slot = config.instances.iter_mut().find(|i| i.id == id).ok_or(Fail(StatusCode::NOT_FOUND, "Esa instancia ya no está registrada.".into()))?;
        slot.log_keep_days = b.keep_days;
        let name = slot.name.clone();
        app.save(&config)?;
        name
    };
    let detail = b.keep_days.map_or("No se borran solos".to_string(), |d| format!("Se guardan {d} días"));
    app.log_action(&name, "Cambiar limpieza de logs", "ok", &detail);
    // Que se aplique en la próxima vuelta del monitor, no dentro de una hora.
    app.watch.lock().unwrap().log_cleanup.remove(&id);
    Ok(Json(json!({ "ok": true })))
}

/// Borra los logs viejos de las instancias que lo tienen configurado, una vez por hora.
async fn clean_old_logs(app: &Shared, instances: &[Instance]) {
    for inst in instances {
        let Some(days) = inst.log_keep_days else { continue };
        let due = app.watch.lock().unwrap().log_cleanup.get(&inst.id).is_none_or(|t| t.elapsed() >= Duration::from_secs(3600));
        if !due {
            continue;
        }
        app.watch.lock().unwrap().log_cleanup.insert(inst.id.clone(), Instant::now());
        let dir = inst.logs_dir();
        let done = tokio::task::spawn_blocking(move || {
            let now = std::time::SystemTime::now();
            let names: Vec<String> = logs::older_than(&logs::entries(&dir), u32::from(days), now).into_iter().map(|e| e.name.clone()).collect();
            if names.is_empty() { Ok(logs::Removed::default()) } else { logs::delete(&dir, &names, now) }
        })
        .await;
        match done {
            Ok(Ok(r)) if r.files > 0 || !r.failed.is_empty() => {
                let result = if r.failed.is_empty() { "ok" } else { "warn" };
                app.log_as("sistema", &inst.name, &format!("Borrar logs de más de {days} días"), result, &removed_text(&r));
            }
            Ok(Err(e)) => app.log_as("sistema", &inst.name, &format!("Borrar logs de más de {days} días"), "error", &e),
            _ => {}
        }
    }
}

async fn log_download(State(app): State<Shared>, Path(id): Path<String>, Query(q): Query<LogQuery>) -> Res<Response> {
    let inst = app.instance(&id)?;
    // Solo nombres que salen del listado: no se puede pedir otra ruta.
    if !log_entries(&inst).iter().any(|f| f.name == q.file) {
        return Err(Fail(StatusCode::NOT_FOUND, "Ese log no existe.".into()));
    }
    let file = tokio::fs::File::open(inst.logs_dir().join(&q.file)).await.map_err(|e| format!("No pude abrir el log: {e}"))?;
    // El tamaño de ahora: lo que Tomcat escriba mientras se descarga queda para la próxima.
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    app.log_action(&inst.name, "Descargar log", "ok", &q.file);
    let kind = if q.file.ends_with(".gz") { "application/gzip" } else if q.file.ends_with(".zip") { "application/zip" } else { "text/plain; charset=utf-8" };
    let name: String = q.file.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
    Ok((
        [
            (header::CONTENT_TYPE, kind.to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
            (header::CONTENT_LENGTH, len.to_string()),
        ],
        file_body(file, len),
    )
        .into_response())
}

async fn logs(State(app): State<Shared>, Path(id): Path<String>) -> Res<Json<Value>> {
    let inst = app.instance(&id)?;
    let files = log_files(&inst);
    // Con servicio, la consola del panel puede existir de antes pero ya no se escribe.
    let main = if inst.service.is_empty() { &[tomcat::CONSOLE_LOG, "catalina.out"][..] } else { &["catalina.out"][..] };
    let default = main.iter().find_map(|m| files.iter().find(|f| f == m)).or(files.first());
    Ok(Json(json!({ "files": files, "default": default })))
}

#[derive(Deserialize)]
struct LogQuery {
    file: String,
}

async fn log_stream(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<LogQuery>,
) -> Res<impl IntoResponse> {
    let inst = app.instance(&id)?;
    // Solo nombres que salen del listado: no se puede pedir otra ruta.
    if !log_files(&inst).contains(&q.file) {
        return Err(Fail(StatusCode::NOT_FOUND, "Ese log no existe.".into()));
    }
    let path = inst.logs_dir().join(&q.file);
    let stream = async_stream::stream! {
        let mut pos = fs::metadata(&path).map(|m| m.len()).unwrap_or(0).saturating_sub(LOG_TAIL);
        let mut skip_partial = pos > 0;
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if len < pos { // se vació o se rotó
                pos = 0;
                pending.clear();
            }
            if len > pos {
                let mut chunk = Vec::new();
                let read = fs::File::open(&path).and_then(|mut f| {
                    f.seek(SeekFrom::Start(pos))?;
                    f.take(LOG_TAIL).read_to_end(&mut chunk)
                });
                if let Ok(n) = read {
                    pos += n as u64;
                    pending.extend(chunk);
                    // Una línea a medias espera al resto, salvo que sea enorme.
                    let cut = match pending.iter().rposition(|b| *b == b'\n') {
                        Some(i) => i + 1,
                        None if pending.len() > LOG_TAIL as usize => pending.len(),
                        None => 0,
                    };
                    let done: Vec<u8> = pending.drain(..cut).collect();
                    let text = String::from_utf8_lossy(&done);
                    let mut lines: Vec<&str> = text.lines().collect();
                    if skip_partial && !lines.is_empty() {
                        lines.remove(0);
                        skip_partial = false;
                    }
                    if !lines.is_empty() {
                        yield Ok::<_, Infallible>(Event::default().data(json!(lines).to_string()));
                    }
                    if pos < len {
                        continue;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize, Default)]
struct AuditQuery {
    #[serde(default)]
    from: String,
    #[serde(default)]
    to: String,
    #[serde(default)]
    user: String,
    #[serde(default)]
    instance: String,
    #[serde(default)]
    result: String,
    #[serde(default)]
    q: String,
    limit: Option<usize>,
}

impl AuditQuery {
    fn filter(&self) -> Result<audit::Filter, Fail> {
        let date = |v: &str| -> Result<Option<chrono::NaiveDate>, Fail> {
            if v.is_empty() {
                return Ok(None);
            }
            chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").map(Some).map_err(|_| "Fecha no válida: usa AAAA-MM-DD.".to_string().into())
        };
        Ok(audit::Filter {
            from: date(&self.from)?,
            to: date(&self.to)?,
            user: self.user.clone(),
            instance: self.instance.clone(),
            result: self.result.clone(),
            text: self.q.trim().to_string(),
        })
    }
}

/// Qué eventos puede ver quien pregunta: un admin, todos; los demás, solo los suyos.
fn audit_visibility(app: &App) -> impl Fn(&Value) -> bool {
    let me = current_user();
    let everything = app.account(&me).is_some_and(|a| a.role == Role::Admin);
    move |r: &Value| everything || r["user"] == me.as_str()
}

const AUDIT_PAGE: usize = 500;

async fn audit_list(State(app): State<Shared>, Query(q): Query<AuditQuery>) -> Res<Json<Value>> {
    let filter = q.filter()?;
    let visible = audit_visibility(&app);
    let limit = q.limit.unwrap_or(AUDIT_PAGE).min(AUDIT_PAGE);
    let dir = app.dir.clone();
    let found = tokio::task::spawn_blocking(move || audit::search(&dir, &filter, visible, Some(limit)))
        .await
        .map_err(|_| "Error interno del panel.".to_string())?;
    let months = audit::months(&app.dir);
    let retention = app.config.lock().unwrap().audit_months;
    Ok(Json(json!({
        "rows": found.rows, "total": found.total, "users": found.users, "instances": found.instances,
        "oldest": months.last(), "retention": retention, "limit": limit,
    })))
}

async fn audit_csv(State(app): State<Shared>, Query(q): Query<AuditQuery>) -> Res<Response> {
    let filter = q.filter()?;
    let visible = audit_visibility(&app);
    let dir = app.dir.clone();
    let found = tokio::task::spawn_blocking(move || audit::search(&dir, &filter, visible, None))
        .await
        .map_err(|_| "Error interno del panel.".to_string())?;
    let range = match (q.from.as_str(), q.to.as_str()) {
        ("", "") => String::new(),
        (f, t) => format!(" del {} al {}", if f.is_empty() { "inicio" } else { f }, if t.is_empty() { "hoy" } else { t }),
    };
    app.log_action("", "Exportar historial", "ok", &format!("{} eventos{range}", found.total));
    let name = format!("historial-{}.csv", chrono::Local::now().format("%Y-%m-%d"));
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
        ],
        audit::to_csv(&found.rows),
    )
        .into_response())
}

#[derive(Deserialize)]
struct Retention {
    months: u32,
}

async fn set_audit_retention(State(app): State<Shared>, Json(b): Json<Retention>) -> Res<Json<Value>> {
    if ![0, 3, 6, 12, 24, 36].contains(&b.months) {
        return Err("Elige 3, 6, 12, 24 o 36 meses, o guardarlo siempre.".to_string().into());
    }
    {
        let mut config = app.config.lock().unwrap();
        config.audit_months = b.months;
        app.save(&config)?;
    }
    let removed = {
        let _guard = app.audit.lock().unwrap();
        audit::prune(&app.dir, b.months, chrono::Local::now().date_naive())
    };
    let detail = match (b.months, removed.len()) {
        (0, _) => "Se guarda siempre".to_string(),
        (m, 0) => format!("{m} meses"),
        (m, _) => format!("{m} meses. Borrados: {}", removed.join(", ")),
    };
    app.log_action("", "Cambiar la retención del historial", "ok", &detail);
    Ok(Json(json!({ "ok": true, "removed": removed })))
}

// ---------- Arranque ----------

async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    let csp = "default-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";
    h.insert(header::CONTENT_SECURITY_POLICY, csp.parse().unwrap());
    h.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    h.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    res
}

/// En release la interfaz va dentro del ejecutable. En debug (`cargo run`) se lee de `web/`
/// en cada petición, para ver los cambios con solo recargar el navegador.
fn asset(mime: &'static str, file: &'static str, text: &'static str) -> axum::routing::MethodRouter<Shared> {
    get(move || async move {
        #[cfg(debug_assertions)]
        let text = {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(file);
            tokio::fs::read_to_string(path).await.unwrap_or_else(|_| text.to_string())
        };
        #[cfg(not(debug_assertions))]
        let _ = file;
        ([(header::CONTENT_TYPE, mime)], text)
    })
}

/// Prepara los usuarios al arrancar. Devuelve usuario y contraseña si hay que mostrarlos.
fn prepare_accounts(config: &mut Config, reset: Option<Option<String>>) -> Result<(bool, Option<(String, String)>), String> {
    let mut changed = false;
    // Paneles de antes de los usuarios: la contraseña única pasa al usuario «admin».
    if config.users.is_empty() && !config.password_hash.is_empty() {
        let hash = std::mem::take(&mut config.password_hash);
        config.users.push(Account { username: "admin".into(), hash, role: Role::Admin, must_change: false, instances: None, disabled: false, toured: false });
        println!("\n  Ahora el panel tiene usuarios. Tu contraseña de siempre es la del usuario «admin».\n");
        changed = true;
    }
    let resetting = reset.is_some();
    let target = match reset {
        Some(Some(name)) => Some(config.users.iter().position(|a| a.username == name).ok_or(format!("No existe el usuario {name}."))?),
        Some(None) => config.users.iter().position(|a| a.role == Role::Admin && !a.disabled).or_else(|| config.users.iter().position(|a| a.role == Role::Admin)),
        None => None,
    };
    let password = random(16);
    let shown = if let Some(n) = target {
        let a = &mut config.users[n];
        a.hash = accounts::hash(&password);
        a.must_change = false;
        // Es la forma de recuperar el acceso: si estaba desactivada, vuelve a quedar activa.
        a.disabled = false;
        Some((a.username.clone(), password))
    } else if config.users.is_empty() || (resetting && !config.users.iter().any(|a| a.role == Role::Admin)) {
        config.users.retain(|a| a.username != "admin");
        config.users.push(Account { username: "admin".into(), hash: accounts::hash(&password), role: Role::Admin, must_change: false, instances: None, disabled: false, toured: false });
        Some(("admin".into(), password))
    } else {
        None
    };
    Ok((changed || shown.is_some(), shown))
}

const HELP: &str = "tomcat-panel [opciones]

  --bind IP:PUERTO    dónde escucha (por defecto 127.0.0.1:9090)
  --data CARPETA      dónde guarda su configuración (por defecto ./panel-data)
  --trust-proxy       detrás de un proxy: toma la IP del cliente de X-Forwarded-For
  --key-file ARCHIVO  clave con la que se cifran los secretos de config.json
                      (por defecto panel-data/secret.key; se crea si no existe)
  --tls-cert ARCHIVO --tls-key ARCHIVO
                      sirve HTTPS con tu certificado y su clave privada (PEM)
  --tls-auto          sirve HTTPS con un certificado autofirmado que el panel
                      genera y guarda en panel-data/tls
  --tls-name NOMBRE   con --tls-auto, otro nombre o IP que cubra el certificado
                      (se puede repetir)
  --reset-password [USUARIO]
                      genera una contraseña nueva para ese usuario (o el primer
                      admin) y termina
  --help              muestra esta ayuda";

fn die(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1)
}

#[tokio::main]
async fn main() {
    let mut bind: SocketAddr = "127.0.0.1:9090".parse().unwrap();
    let mut dir = PathBuf::from("panel-data");
    let mut reset: Option<Option<String>> = None;
    let mut trust_proxy = false;
    let mut key_file: Option<PathBuf> = None;
    let (mut tls_cert, mut tls_key, mut tls_auto, mut tls_names) = (None::<PathBuf>, None::<PathBuf>, false, Vec::new());
    let mut args = std::env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bind" => match args.next().and_then(|v| v.parse().ok()) {
                Some(v) => bind = v,
                None => die("--bind necesita una dirección como 127.0.0.1:9090"),
            },
            "--data" => dir = args.next().map(PathBuf::from).unwrap_or_else(|| die("--data necesita una carpeta")),
            "--trust-proxy" => trust_proxy = true,
            "--key-file" => key_file = Some(args.next().map(PathBuf::from).unwrap_or_else(|| die("--key-file necesita la ruta del archivo de la clave"))),
            "--tls-cert" => tls_cert = Some(args.next().map(PathBuf::from).unwrap_or_else(|| die("--tls-cert necesita el archivo del certificado"))),
            "--tls-key" => tls_key = Some(args.next().map(PathBuf::from).unwrap_or_else(|| die("--tls-key necesita el archivo de la clave privada"))),
            "--tls-auto" => tls_auto = true,
            "--tls-name" => tls_names.push(args.next().unwrap_or_else(|| die("--tls-name necesita un nombre o una IP"))),
            "--reset-password" => reset = Some(args.next_if(|a| !a.starts_with("--"))),
            "--help" | "-h" => return println!("{HELP}"),
            other => die(&format!("Opción desconocida: {other}\n\n{HELP}")),
        }
    }

    let tls_source = match (tls_cert, tls_key, tls_auto) {
        (None, None, false) if tls_names.is_empty() => None,
        (None, None, false) => die("--tls-name va junto con --tls-auto."),
        (Some(cert), Some(key), false) if tls_names.is_empty() => Some(tls::Source::Files { cert, key }),
        (Some(_), Some(_), false) => die("--tls-name solo sirve con --tls-auto: los nombres de tu certificado vienen en él."),
        (None, None, true) => Some(tls::Source::Auto { names: tls_names }),
        (Some(_), None, _) | (None, Some(_), _) => die("--tls-cert y --tls-key van juntos: el certificado y su clave privada."),
        (Some(_), Some(_), true) => die("Usa --tls-auto o --tls-cert y --tls-key, no los dos."),
    };

    let staging = dir.join("staging");
    let _ = fs::remove_dir_all(&staging); // subidas sin confirmar de la vez anterior
    if let Err(e) = fs::create_dir_all(&staging) {
        die(&format!("No pude crear {}: {e}", staging.display()));
    }
    let file = dir.join("config.json");
    let mut raw: Value = match fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| die(&format!("{} está dañado: {e}", file.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => die(&format!("No pude leer {}: {e}", file.display())),
    };
    let key_file = key_file.unwrap_or_else(|| dir.join("secret.key"));
    let vault = secrets::Vault::open(&key_file, secrets::has_sealed(&mut raw)).unwrap_or_else(|e| die(&e));
    let plain_secrets = vault.unseal_config(&mut raw).unwrap_or_else(|e| die(&e));
    let mut config: Config = serde_json::from_value(raw).unwrap_or_else(|e| die(&format!("{} está dañado: {e}", file.display())));
    let resetting = reset.is_some();
    let (mut changed, shown) = prepare_accounts(&mut config, reset).unwrap_or_else(|e| die(&e));
    if plain_secrets > 0 {
        // Secretos de antes del cifrado: se guardan cifrados ahora mismo.
        changed = true;
        println!("Cifré {plain_secrets} {} de config.json con la clave {}.", if plain_secrets == 1 { "secreto" } else { "secretos" }, key_file.display());
    }
    let dir = fs::canonicalize(&dir).map(|d| PathBuf::from(tomcat::plain_path(&d.to_string_lossy()))).unwrap_or(dir);
    // Instancias guardadas con \\?\ por versiones anteriores: catalina.bat no arranca con ellas.
    for inst in &mut config.instances {
        for path in [&mut inst.home, &mut inst.base] {
            let plain = tomcat::plain_path(path);
            if plain != *path {
                *path = plain;
                changed = true;
            }
        }
    }
    let data_dir = dir.clone();
    versions::clean_partial(&dir);
    java::clean_partial(&dir);
    if let Err(e) = audit::migrate(&dir) {
        eprintln!("No pude separar el historial por mes: {e}");
    }
    audit::prune(&dir, config.audit_months, chrono::Local::now().date_naive());
    let app = Arc::new(App {
        dir,
        watch: Default::default(),
        sampler: Default::default(),
        vault,
        port: bind.port(),
        config: Mutex::new(config),
        sessions: Default::default(),
        failures: Default::default(),
        trust_proxy,
        tls: tls_source.is_some(),
        ops: Default::default(),
        staged: Default::default(),
        batches: Default::default(),
        audit: Default::default(),
        login: Default::default(),
    });
    if changed {
        let saved = app.save(&app.config.lock().unwrap());
        if let Err(e) = saved {
            die(&e);
        }
    }
    if let Some((user, password)) = shown {
        println!("\n  Usuario: {user}\n  Contraseña del panel: {password}\n  Guárdala: no se volverá a mostrar.\n");
    }
    if resetting {
        return println!("Si el panel está abierto, reinícialo para usarla.");
    }
    tokio::spawn(monitor(app.clone()));
    if let Ok(text) = fs::read_to_string(app.dir.join("metrics.json")) {
        app.sampler.lock().unwrap().restore(&text);
    }
    tokio::spawn(sample_loop(app.clone()));
    tokio::spawn(save_on_exit(app.clone()));
    tokio::spawn(start_marked(app.clone()));

    let api = Router::new()
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/me", get(me))
        .route("/me/password", post(change_own_password))
        .route("/me/confirm", post(confirm_password))
        .route("/me/tour", post(tour_done))
        .route("/panel-users", get(list_accounts).post(add_account))
        .route("/panel-users/{name}", put(set_role).delete(delete_account))
        .route("/panel-users/{name}/reset", post(reset_account))
        .route("/panel-users/{name}/instances", put(set_account_instances))
        .route("/panel-users/{name}/active", put(set_account_active))
        .route("/audit", get(audit_list))
        .route("/audit.csv", get(audit_csv))
        .route("/audit/retention", put(set_audit_retention))
        .route("/alerts", get(get_alerts).put(save_alerts))
        .route("/alerts/test", post(test_alerts))
        .route("/instances", get(list_instances).post(add_instance))
        .route("/instances/{id}", put(edit_instance).delete(remove_instance))
        .route("/instances/{id}/action/{what}", post(action))
        .route("/instances/{id}/apps", get(apps).delete(remove_app))
        .route("/instances/{id}/apps/reload", post(reload_app))
        .route("/instances/{id}/configtest", post(configtest))
        .route("/instances/{id}/users/hash", post(enable_hashing))
        .route("/instances/{id}/apps/power/{command}", post(app_power))
        .route("/instances/{id}/apps/protect", post(protect_app))
        .route("/instances/{id}/apps/history", get(app_history))
        .route("/instances/{id}/sessions/expire", post(expire_sessions))
        .route("/instances/{id}/apps/backups", delete(purge_app))
        .route("/instances/{id}/apps/backups/now", post(backup_app_now))
        .route("/instances/{id}/apps/backups/download", get(download_backup))
        .route("/instances/{id}/backups", get(backups_summary))
        .route("/panel/export", post(export_config))
        .route("/deploy/{id}", put(deploy_with_token).post(deploy_with_token))
        .route("/deploy", put(deploy_many_with_token).post(deploy_many_with_token))
        .route("/batch/upload", put(batch_upload))
        .route("/batch/{token}", post(batch_start).delete(batch_discard))
        .route("/batches/{id}", get(batch_status))
        .route("/tokens", get(list_tokens).post(create_token))
        .route("/tokens/{tid}", delete(revoke_token))
        .route("/panel/import", post(import_config))
        .route("/instances/{id}/settings/backups", put(save_backups_keep))
        .route("/instances/{id}/env", get(get_env).put(save_env))
        .route("/instances/{id}/upload", put(upload))
        .route("/instances/{id}/upload/{token}", post(confirm).delete(discard))
        .route("/instances/{id}/restore", post(restore))
        .route("/versions", get(list_versions))
        .route("/versions/available", get(available_versions))
        .route("/versions/archive", get(archived_versions))
        .route("/versions/{version}", post(download_version).delete(remove_version))
        .route("/java", get(list_java))
        .route("/java/available", get(available_java))
        .route("/java/{x}", post(download_java).delete(remove_java))
        .route("/templates", get(list_templates).post(save_template))
        .route("/templates/{id}", delete(remove_template))
        .route("/instances/create", post(create_instance))
        .route("/instances/{id}/upgrade", get(upgrade_preview).post(upgrade_instance))
        .route("/instances/unregistered", get(unregistered))
        .route("/instances/recover", post(recover_instance))
        .route("/instances/{id}/manager-user", post(setup_manager_user))
        .route("/instances/{id}/sessions", get(session_counts))
        .route("/instances/{id}/sessions/detail", get(session_detail))
        .route("/instances/{id}/logs", get(logs))
        .route("/instances/{id}/conf", get(conf_files))
        .route("/instances/{id}/conf/file", get(conf_open).put(conf_save).delete(conf_delete))
        .route("/instances/{id}/conf/new", put(conf_new))
        .route("/instances/{id}/conf/backup", get(conf_backup))
        .route("/instances/{id}/users", get(list_users).put(change_user))
        .route("/instances/{id}/settings", get(get_settings))
        .route("/instances/{id}/settings/ports", put(save_ports))
        .route("/instances/{id}/settings/memory", put(save_memory))
        .route("/instances/{id}/settings/recovery", put(save_recovery))
        .route("/instances/{id}/metrics", get(instance_metrics))
        .route("/metrics/overview", get(metrics_overview))
        .route("/instances/{id}/logs/stream", get(log_stream))
        .route("/instances/{id}/logs/files", get(log_list))
        .route("/instances/{id}/logs/download", get(log_download))
        .route("/instances/{id}/logs/delete", post(delete_logs))
        .route("/instances/{id}/clean", post(clean_dirs))
        .route("/instances/{id}/settings/logs", put(save_log_keep))
        .route_layer(middleware::from_fn_with_state(app.clone(), guard));
    let router = Router::new()
        .route("/", asset("text/html; charset=utf-8", "index.html", include_str!("../web/index.html")))
        .route("/app.js", asset("text/javascript; charset=utf-8", "app.js", include_str!("../web/app.js")))
        .route("/theme.js", asset("text/javascript; charset=utf-8", "theme.js", include_str!("../web/theme.js")))
        .route("/style.css", asset("text/css; charset=utf-8", "style.css", include_str!("../web/style.css")))
        .route("/favicon.svg", asset("image/svg+xml", "favicon.svg", include_str!("../web/favicon.svg")))
        .nest("/api", api)
        .layer(middleware::from_fn(security_headers))
        .with_state(app);

    let tls = tls_source.map(|source| tls::load(&source, &data_dir, bind).unwrap_or_else(|e| die(&e)));
    let listener = match tokio::net::TcpListener::bind(bind).await {
        Ok(l) => l,
        Err(e) => die(&format!("No pude escuchar en {bind}: {e}")),
    };
    let Some(tls) = tls else {
        println!("Panel listo en http://{bind}");
        if !bind.ip().is_loopback() {
            println!("AVISO: el panel es visible en la red sin cifrar. Usa --tls-auto o --tls-cert, un proxy con HTTPS o un túnel SSH.");
        }
        if let Err(e) = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await {
            die(&format!("El servidor web se detuvo: {e}"));
        }
        return;
    };
    let shown = if bind.ip().is_unspecified() { format!("localhost:{}", bind.port()) } else { bind.to_string() };
    println!("Panel listo en https://{shown}");
    if let Some((names, saved)) = &tls.generated {
        println!("  Certificado autofirmado, guardado en {}.", saved.display());
        println!("  Cubre: {}", names.join(", "));
        println!("  El navegador avisará la primera vez. Antes de aceptarlo, comprueba que la huella coincida:");
    } else {
        println!("  Huella del certificado:");
    }
    println!("  SHA-256 {}", tls.fingerprint);
    serve_tls(listener, router, tls.config).await;
}

/// Responde a una petición HTTP sin cifrar con un 301 a la misma dirección en https://.
async fn redirect_to_https(mut tcp: tokio::net::TcpStream) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = vec![0u8; 8192];
    let mut len = 0;
    while len < buf.len() {
        match tokio::time::timeout(Duration::from_secs(5), tcp.read(&mut buf[len..])).await {
            Ok(Ok(n)) if n > 0 => len += n,
            _ => break,
        }
        if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..len]);
    let path = head.split_whitespace().nth(1).filter(|p| p.starts_with('/')).unwrap_or("/");
    let host = head.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("host")).map(|(_, v)| v.trim()));
    // El Host lo escribe el cliente: solo se acepta con forma de nombre o IP y puerto.
    let host = host.filter(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c)));
    let path: String = path.chars().filter(|c| !c.is_control()).collect();
    let response = match host {
        Some(h) => format!("HTTP/1.1 301 Moved Permanently\r\nLocation: https://{h}{path}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
        None => "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\nEste panel usa HTTPS: abre la dirección con https://\n".to_string(),
    };
    let _ = tcp.write_all(response.as_bytes()).await;
    let _ = tcp.shutdown().await;
}

/// Acepta conexiones HTTPS y las sirve con el mismo router. Un cliente que no completa el
/// saludo TLS en 10 s se descarta, así no deja conexiones colgadas.
async fn serve_tls(listener: tokio::net::TcpListener, router: Router, config: Arc<tokio_rustls::rustls::ServerConfig>) {
    use hyper_util::{rt::{TokioExecutor, TokioIo}, server::conn::auto, service::TowerToHyperService};
    let acceptor = tokio_rustls::TlsAcceptor::from(config);
    loop {
        let (tcp, addr) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                // Sin descriptores libres u otro error pasajero: se espera y se sigue.
                eprintln!("No pude aceptar una conexión: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let (acceptor, router) = (acceptor.clone(), router.clone());
        tokio::spawn(async move {
            // Quien escribe http:// por costumbre recibe una redirección a https:// en lugar
            // de una conexión cortada. Un saludo TLS empieza siempre con el byte 0x16.
            let mut first = [0u8; 1];
            match tokio::time::timeout(Duration::from_secs(10), tcp.peek(&mut first)).await {
                Ok(Ok(1)) if first[0] != 0x16 => return redirect_to_https(tcp).await,
                Ok(Ok(1)) => {}
                _ => return,
            }
            let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await else { return };
            let service = TowerToHyperService::new(router.layer(axum::Extension(ConnectInfo(addr))));
            let _ = auto::Builder::new(TokioExecutor::new()).serve_connection_with_upgrades(TokioIo::new(stream), service).await;
        });
    }
}
