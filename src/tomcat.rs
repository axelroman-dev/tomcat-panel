//! Todo lo que el panel sabe de un Tomcat: su configuración, su proceso y cómo controlarlo.

use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime},
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    time::{sleep, timeout},
};

pub const CONSOLE_LOG: &str = "panel-console.log";
const CONSOLE_MAX: u64 = 20 * 1024 * 1024;
const STOP_WAIT: Duration = Duration::from_secs(30);
const START_WAIT: Duration = Duration::from_secs(120);

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Instance {
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// CATALINA_HOME: binarios
    pub home: String,
    /// CATALINA_BASE: conf, logs y webapps. Vacío = igual que home.
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub java_home: String,
    #[serde(default)]
    pub java_opts: String,
    /// Nombre del servicio de systemd o de Windows. Vacío = usar los scripts catalina.
    #[serde(default)]
    pub service: String,
    /// Usuario del Manager con el rol manager-jmx, para leer las sesiones. Vacío = sin sesiones.
    #[serde(default)]
    pub manager_user: String,
    #[serde(default)]
    pub manager_password: String,
    /// Variables de entorno y secretos que el panel pasa a Tomcat al iniciarlo.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<crate::envvars::EnvVar>,
    /// Tomcat reemplaza ${NOMBRE} en server.xml y los context.xml por estas variables.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub env_in_conf: bool,
    /// Apps protegidas a pedido en esta instancia (además de manager y host-manager).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_apps: Vec<String>,
    /// Si se cae sin que nadie lo pida, el panel lo vuelve a iniciar.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_restart: bool,
    /// Al arrancar el panel, lo enciende si está apagado.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub start_with_panel: bool,
    /// Respaldos que se guardan por app. Sin valor: 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_backups: Option<u16>,
    /// Días que se guardan los logs rotados; los más viejos se borran solos. Sin valor: nunca.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_keep_days: Option<u16>,
}

#[derive(Clone, Serialize)]
pub struct Connector {
    pub port: u16,
    pub kind: &'static str,
    #[serde(skip)]
    pub address: String,
}

#[derive(Clone, Serialize)]
pub struct ServerXml {
    pub shutdown: Option<u16>,
    /// `<Server port="-1">`: "catalina stop" no puede apagar este Tomcat.
    pub shutdown_disabled: bool,
    pub connectors: Vec<Connector>,
    pub app_base: PathBuf,
    /// Host autoDeploy: Tomcat vuelve a cargar una app cuando cambia su WAR.
    pub auto_deploy: bool,
    /// Nombres del Engine y del Host, para las rutas de JMX y de conf/Engine/Host.
    pub engine: String,
    pub host: String,
}

#[derive(Clone, Serialize)]
pub struct Proc {
    pub pid: u32,
    pub memory: u64,
    pub uptime: u64,
    /// -Xmx con el que corre ahora, si lo tiene.
    pub heap: Option<String>,
}

impl Instance {
    pub fn base_dir(&self) -> PathBuf {
        PathBuf::from(if self.base.is_empty() { &self.home } else { &self.base })
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.base_dir().join("logs")
    }

    fn script(&self) -> PathBuf {
        let name = if cfg!(windows) { "catalina.bat" } else { "catalina.sh" };
        Path::new(&self.home).join("bin").join(name)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("Escribe un nombre para la instancia.".into());
        }
        if !Path::new(&self.home).is_absolute() || !self.base_dir().is_absolute() {
            return Err("Usa rutas completas, por ejemplo /opt/tomcat o C:\\tomcat.".into());
        }
        if !self.script().is_file() {
            return Err(format!("No existe {}. Revisa la carpeta de Tomcat.", self.script().display()));
        }
        let xml = self.base_dir().join("conf").join("server.xml");
        if !xml.is_file() {
            return Err(format!("No existe {}.", xml.display()));
        }
        if !self.java_home.is_empty() && !Path::new(&self.java_home).join("bin").is_dir() {
            return Err("JAVA_HOME no contiene una carpeta bin.".into());
        }
        let (user, name) = split_service(&self.service);
        if user && cfg!(windows) {
            return Err("El prefijo user: es solo para unidades de usuario de systemd, en Linux.".into());
        }
        let valid = |c: char| c.is_ascii_alphanumeric() || "._-@".contains(c);
        if name.starts_with('-') || !name.chars().all(valid) || (user && name.is_empty()) {
            return Err("El nombre del servicio tiene caracteres no válidos.".into());
        }
        self.server_xml().map(|_| ())
    }

    pub fn server_xml(&self) -> Result<ServerXml, String> {
        let path = self.base_dir().join("conf").join("server.xml");
        let text = fs::read_to_string(&path).map_err(|e| format!("No pude leer {}: {e}", path.display()))?;
        // Con las variables en conf/, Tomcat lee ${NOMBRE}: el panel también, para saber sus puertos.
        let text = if self.env_in_conf { crate::envvars::expand(&text, &self.env) } else { text };
        parse_server_xml(&text, &self.base_dir()).map_err(|e| format!("{} no es válido: {e}", path.display()))
    }

    /// Versión tomada de lib/catalina.jar, sin arrancar Java.
    pub fn version(&self) -> Option<String> {
        static CACHE: Mutex<Option<HashMap<PathBuf, (SystemTime, String)>>> = Mutex::new(None);
        let jar = Path::new(&self.home).join("lib").join("catalina.jar");
        let modified = fs::metadata(&jar).ok()?.modified().ok()?;
        let mut guard = CACHE.lock().unwrap();
        let cache = guard.get_or_insert_with(HashMap::new);
        if let Some((when, version)) = cache.get(&jar) {
            if *when == modified {
                return Some(version.clone());
            }
        }
        let mut zip = zip::ZipArchive::new(File::open(&jar).ok()?).ok()?;
        let mut text = String::new();
        zip.by_name("org/apache/catalina/util/ServerInfo.properties").ok()?.read_to_string(&mut text).ok()?;
        let version = text.lines().find_map(|l| l.strip_prefix("server.number="))?.trim().to_string();
        // 10.1.63.0 -> 10.1.63
        let version = version.splitn(4, '.').take(3).collect::<Vec<_>>().join(".");
        cache.insert(jar, (modified, version.clone()));
        Some(version)
    }

    fn command(&self, action: &str) -> Command {
        let mut cmd = Command::new(self.script());
        cmd.arg(action)
            .current_dir(self.base_dir())
            .env("CATALINA_HOME", &self.home)
            .env("CATALINA_BASE", self.base_dir())
            .env_remove("CATALINA_PID")
            .stdin(Stdio::null());
        if !self.java_home.is_empty() {
            cmd.env("JAVA_HOME", &self.java_home).env_remove("JRE_HOME");
        }
        let mut opts = self.java_opts.clone();
        if self.env_in_conf {
            opts = format!("{opts} -D{}", crate::envvars::PROPERTY_SOURCE).trim().to_string();
        }
        if !opts.is_empty() {
            cmd.env("CATALINA_OPTS", opts);
        }
        for v in &self.env {
            cmd.env(&v.name, &v.value);
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000 | 0x0000_0200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
        cmd
    }
}

pub fn parse_server_xml(text: &str, base: &Path) -> Result<ServerXml, String> {
    let options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    let doc = roxmltree::Document::parse_with_options(text, options).map_err(|e| e.to_string())?;
    let port = |v: Option<&str>| v.and_then(|p| p.trim().parse::<u16>().ok()).filter(|p| *p > 0);
    let connectors = doc
        .descendants()
        .filter(|n| n.has_tag_name("Connector"))
        .filter_map(|n| {
            let protocol = n.attribute("protocol").unwrap_or("HTTP/1.1").to_ascii_lowercase();
            let secure = n.attribute("SSLEnabled").is_some_and(|v| v.eq_ignore_ascii_case("true"));
            Some(Connector {
                port: port(n.attribute("port"))?,
                kind: if protocol.contains("ajp") { "ajp" } else if secure { "https" } else { "http" },
                address: match n.attribute("address").unwrap_or("") {
                    "" | "0.0.0.0" | "::" => "127.0.0.1".into(),
                    a => a.to_string(),
                },
            })
        })
        .collect();
    let engine = doc.descendants().find(|n| n.has_tag_name("Engine"));
    let default_host = engine.and_then(|e| e.attribute("defaultHost")).unwrap_or("localhost");
    let host = doc
        .descendants()
        .filter(|n| n.has_tag_name("Host"))
        .find(|n| n.attribute("name") == Some(default_host))
        .or_else(|| doc.descendants().find(|n| n.has_tag_name("Host")));
    let app_base = host.and_then(|n| n.attribute("appBase")).filter(|a| !a.contains("${")).unwrap_or("webapps");
    let auto_deploy = host.and_then(|n| n.attribute("autoDeploy")).map_or(true, |v| v.trim().eq_ignore_ascii_case("true"));
    Ok(ServerXml {
        shutdown: port(doc.root_element().attribute("port")),
        shutdown_disabled: doc.root_element().attribute("port").is_some_and(|p| p.trim() == "-1"),
        connectors,
        app_base: base.join(app_base),
        auto_deploy,
        engine: engine.and_then(|e| e.attribute("name")).unwrap_or("Catalina").to_string(),
        host: host.and_then(|h| h.attribute("name")).unwrap_or("localhost").to_string(),
    })
}

/// Quita el prefijo \\?\ que fs::canonicalize pone en Windows: cmd.exe, y con él catalina.bat,
/// no entiende esas rutas y responde «The system cannot find the path specified».
pub fn plain_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\").filter(|r| r.as_bytes().get(1) == Some(&b':')) {
        rest.to_string()
    } else {
        path.to_string()
    }
}

// ---------- Proceso ----------

fn normalize(path: &str) -> PathBuf {
    let path = Path::new(path.trim_matches('"'));
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Busca los Tomcat encendidos por su -Dcatalina.base. Así también se detectan los que
/// alguien inició a mano o antes de abrir el panel.
pub fn scan() -> HashMap<PathBuf, Proc> {
    let mut sys = System::new();
    let what = ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always).with_memory().without_tasks();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, what);
    tomcats_in(&sys).into_iter().map(|(base, p)| (base, p.proc)).collect()
}

/// Un Tomcat encontrado en la lista de procesos, con su uso de CPU desde la lectura anterior.
pub struct Found {
    pub proc: Proc,
    /// Por ciento de un núcleo (puede pasar de 100 con varios núcleos).
    pub cpu: f32,
}

/// Los Tomcat de una lista de procesos ya leída, por su carpeta base.
pub fn tomcats_in(sys: &System) -> HashMap<PathBuf, Found> {
    let mut found = HashMap::new();
    for (pid, p) in sys.processes() {
        let cmd: Vec<_> = p.cmd().iter().map(|a| a.to_string_lossy()).collect();
        // "catalina stop" también lanza un Java con catalina.base: solo cuenta "start".
        if cmd.last().map(|a| a.as_ref()) != Some("start")
            || !cmd.iter().any(|a| a == "org.apache.catalina.startup.Bootstrap")
        {
            continue;
        }
        if let Some(base) = cmd.iter().find_map(|a| a.strip_prefix("-Dcatalina.base=")) {
            let heap = cmd.iter().rev().find_map(|a| a.strip_prefix("-Xmx").map(String::from));
            let proc = Proc { pid: pid.as_u32(), memory: p.memory(), uptime: p.run_time(), heap };
            found.insert(normalize(base), Found { proc, cpu: p.cpu_usage() });
        }
    }
    found
}

/// La carpeta base de una instancia tal como la guarda `tomcats_in`.
pub fn base_key(inst: &Instance) -> PathBuf {
    normalize(&inst.base_dir().to_string_lossy())
}

/// "512m", "2g", "1024k" o bytes, como en -Xmx. Devuelve bytes.
pub fn heap_bytes(v: &str) -> Option<u64> {
    let v = v.trim();
    let (num, mult) = match v.chars().last()?.to_ascii_lowercase() {
        'k' => (&v[..v.len() - 1], 1u64 << 10),
        'm' => (&v[..v.len() - 1], 1 << 20),
        'g' => (&v[..v.len() - 1], 1 << 30),
        't' => (&v[..v.len() - 1], 1 << 40),
        _ => (v, 1),
    };
    num.parse::<u64>().ok()?.checked_mul(mult)
}

pub fn find_in(procs: &HashMap<PathBuf, Proc>, inst: &Instance) -> Option<Proc> {
    procs.get(&base_key(inst)).cloned()
}

pub async fn find(inst: &Instance) -> Option<Proc> {
    let inst = inst.clone();
    tokio::task::spawn_blocking(move || find_in(&scan(), &inst)).await.ok().flatten()
}

pub async fn is_running(inst: &Instance) -> bool {
    if inst.service.is_empty() {
        find(inst).await.is_some()
    } else {
        service_running(&inst.service).await
    }
}

fn signal(pid: u32, sig: Signal) -> bool {
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid).is_some_and(|p| p.kill_with(sig).unwrap_or_else(|| p.kill()))
}

// ---------- Servicios del sistema ----------

/// "user:tomcat" es la unidad de usuario "tomcat" (systemctl --user). Devuelve (es de usuario, nombre).
pub fn split_service(service: &str) -> (bool, &str) {
    match service.strip_prefix("user:") {
        Some(name) => (true, name),
        None => (false, service),
    }
}

async fn service_cmd(action: &str, service: &str) -> Result<std::process::Output, String> {
    let (user, name) = split_service(service);
    let mut cmd = Command::new(if cfg!(windows) { "sc.exe" } else { "systemctl" });
    if user {
        cmd.arg("--user");
    }
    cmd.arg(action).arg(name).stdin(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    timeout(Duration::from_secs(100), cmd.output())
        .await
        .map_err(|_| "El sistema tardó demasiado en responder.".to_string())?
        .map_err(|e| format!("No pude llamar al gestor de servicios: {e}"))
}

pub async fn service_running(name: &str) -> bool {
    let action = if cfg!(windows) { "query" } else { "is-active" };
    match service_cmd(action, name).await {
        // sc sale con 0 aunque el servicio esté detenido, por eso se lee el texto.
        Ok(o) if cfg!(windows) => {
            let text = String::from_utf8_lossy(&o.stdout).into_owned();
            o.status.success() && !text.contains("STOPPED")
        }
        Ok(o) => o.status.success(),
        Err(_) => false,
    }
}

async fn service_do(action: &str, name: &str) -> Result<(), String> {
    let out = service_cmd(action, name).await?;
    if out.status.success() {
        return Ok(());
    }
    let mut text = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if text.is_empty() {
        text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    }
    Err(format!("El servicio {name} rechazó la orden: {text}"))
}

// ---------- Comprobar la configuración ----------

pub enum Check {
    Ok,
    /// La configuración tiene errores: Tomcat no arrancaría. Trae las líneas que lo explican.
    Failed(Vec<String>),
    /// No se pudo comprobar (por ejemplo, falta Java para el servicio). Se sigue sin comprobar.
    Skipped(String),
}

const CHECK_WAIT: Duration = Duration::from_secs(90);

/// `catalina configtest`: Tomcat lee server.xml y setenv sin arrancar, en una JVM aparte.
/// Con Tomcat encendido los puertos ya están ocupados; eso lo anota en el log pero no cuenta
/// como error, así que se puede comprobar antes de detenerlo.
pub async fn configtest(inst: &Instance) -> Check {
    let mut cmd = inst.command("configtest");
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let out = match timeout(CHECK_WAIT, cmd.output()).await {
        Err(_) => return Check::Skipped("la comprobación tardó más de 90 segundos".into()),
        Ok(Err(e)) => return Check::Skipped(format!("no pude ejecutar {}: {e}", inst.script().display())),
        Ok(Ok(o)) => o,
    };
    if out.status.success() {
        return Check::Ok;
    }
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let no_java = ["JAVA_HOME nor the JRE_HOME", "JAVA_HOME environment variable is not defined correctly", "JRE_HOME environment variable is not defined correctly"];
    // Un servicio arranca con su propio entorno: que aquí falte Java no dice nada de su configuración.
    if !inst.service.is_empty() && no_java.iter().any(|m| text.contains(m)) {
        return Check::Skipped("el panel no encuentra Java con el que comprobarla; configura JAVA_HOME en Ajustes".into());
    }
    Check::Failed(check_lines(&text))
}

/// Las líneas que explican el error, sin la hora ni el hilo que Tomcat pone delante.
pub fn check_lines(text: &str) -> Vec<String> {
    let important = |l: &str| {
        ["SEVERE", "GRAVE", "Exception", "Caused by", "Error", "error", "Invalid", "Unrecognized", "JAVA_HOME", "JRE_HOME", "lineNumber", "line "]
            .iter()
            .any(|k| l.contains(k))
    };
    let noise = |l: &str| l.trim_start().starts_with("at ") || l.contains("Configuration error detected!") || l.contains("Address already in use")
        || l.contains("bind") || l.contains("Failed to initialize connector") || l.contains("Protocol handler initialization failed")
        || l.contains("Fallo al iniciar el conector");
    let clean = |l: &str| {
        // "26-Dec-2026 15:22:54.123 GRAVE [main] org.apache...Catalina.parseServerXml Mensaje" -> "GRAVE ... Mensaje"
        let l = l.trim();
        let l = match l.find(" [main] ") {
            Some(i) => {
                let level = l[..i].rsplit(' ').next().unwrap_or("");
                let rest = &l[i + 8..];
                let rest = rest.split_once(' ').map_or(rest, |(_, m)| m);
                format!("{level} {rest}")
            }
            None => l.to_string(),
        };
        l.chars().take(400).collect::<String>()
    };
    let mut lines: Vec<String> = text.lines().filter(|l| !l.trim().is_empty() && important(l) && !noise(l)).map(clean).collect();
    if lines.is_empty() {
        lines = text.lines().filter(|l| !l.trim().is_empty() && !noise(l)).map(clean).collect();
        let skip = lines.len().saturating_sub(8);
        lines.drain(..skip);
    }
    // Sin la ruta completa del archivo, que ya se sabe cuál es.
    for l in lines.iter_mut() {
        if let (Some(a), Some(b)) = (l.find("systemId: "), l.find("; lineNumber")) {
            if a < b {
                l.replace_range(a..b + 2, "");
            }
        }
    }
    // .../bin/setenv.sh: line 2 -> bin/setenv.sh: line 2
    for l in lines.iter_mut() {
        if let Some(i) = l.find("/bin/setenv.").or_else(|| l.find("\\bin\\setenv.")) {
            let start = l[..i].rfind(' ').map_or(0, |s| s + 1);
            l.replace_range(start..i + 1, "");
        }
    }
    lines.dedup();
    // Primero la que dice en qué línea está el error.
    if let Some(i) = lines.iter().position(|l| l.contains("lineNumber") || l.contains("line [")) {
        let found = lines.remove(i);
        lines.insert(0, found);
    }
    lines.truncate(10);
    if lines.is_empty() {
        lines.push("Tomcat terminó con error y no explicó por qué.".into());
    }
    lines
}

// ---------- Iniciar ----------

pub struct Started {
    exited: Arc<AtomicBool>,
    log: PathBuf,
    offset: u64,
}

pub async fn port_in_use(address: &str, port: u16) -> bool {
    matches!(timeout(Duration::from_millis(500), TcpStream::connect((address, port))).await, Ok(Ok(_)))
}

/// Tomcat que el panel no puede identificar (por ejemplo, iniciado por otro usuario).
/// Sin este aviso parecería detenido y se podrían cambiar sus archivos mientras corre.
pub async fn unknown_owner(inst: &Instance) -> Option<String> {
    let xml = inst.server_xml().ok()?;
    let busy = xml.connectors.iter().map(|c| async move { port_in_use(&c.address, c.port).await.then_some(c.port) });
    let port = futures_util::future::join_all(busy).await.into_iter().flatten().next()?;
    Some(format!(
        "El puerto {port} está en uso por un programa que el panel no reconoce como esta instancia. Puede ser otra instancia, o este Tomcat iniciado por otro usuario o como servicio."
    ))
}

pub async fn start(inst: &Instance) -> Result<Started, String> {
    if is_running(inst).await {
        return Err("Ya está encendido.".into());
    }
    let xml = inst.server_xml()?;
    let mut ports: Vec<(String, u16)> = xml.connectors.iter().map(|c| (c.address.clone(), c.port)).collect();
    ports.extend(xml.shutdown.map(|p| ("127.0.0.1".to_string(), p)));
    for (address, port) in ports {
        if port_in_use(&address, port).await {
            return Err(format!("El puerto {port} ya lo usa otro programa. Libéralo o cámbialo en conf/server.xml."));
        }
    }

    let exited = Arc::new(AtomicBool::new(false));
    let log = inst.logs_dir().join(CONSOLE_LOG);
    if !inst.service.is_empty() {
        service_do("start", &inst.service).await?;
        return Ok(Started { exited, log, offset: u64::MAX });
    }

    fs::create_dir_all(inst.logs_dir()).map_err(|e| format!("No pude crear la carpeta logs: {e}"))?;
    if fs::metadata(&log).is_ok_and(|m| m.len() > CONSOLE_MAX) {
        let _ = fs::rename(&log, inst.logs_dir().join("panel-console.old.log"));
    }
    let out = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map_err(|e| format!("No pude escribir en {}: {e}", log.display()))?;
    let offset = out.metadata().map(|m| m.len()).unwrap_or(0);
    let err = out.try_clone().map_err(|e| e.to_string())?;

    let mut cmd = inst.command("run");
    cmd.stdout(out).stderr(err);
    // Sesión propia: Tomcat sigue encendido aunque se cierre el panel o la terminal.
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("No pude ejecutar {}: {e}", inst.script().display()))?;
    let flag = exited.clone();
    tokio::spawn(async move {
        let _ = child.wait().await;
        flag.store(true, Ordering::SeqCst);
    });
    Ok(Started { exited, log, offset })
}

pub enum Health {
    Ok(String),
    Warn(String),
}

/// Espera a que Tomcat responda en la ruta de la app (o en / si no hay app).
pub async fn wait_ready(inst: &Instance, started: &Started, app: Option<&str>) -> Result<Health, String> {
    let xml = inst.server_xml()?;
    let path = app.map_or("/".to_string(), context_url);
    let Some(http) = xml.connectors.iter().find(|c| c.kind == "http") else {
        sleep(Duration::from_secs(5)).await;
        return if is_running(inst).await && !started.exited.load(Ordering::SeqCst) {
            Ok(Health::Warn("Está encendido, pero no tiene un puerto HTTP para comprobar que responde.".into()))
        } else {
            Err("Tomcat se cerró al iniciar. Revisa la consola.".into())
        };
    };
    let begin = Instant::now();
    loop {
        if started.exited.load(Ordering::SeqCst) {
            return Err("Tomcat se cerró al iniciar. Revisa la consola.".into());
        }
        if let Some(code) = http_status(&http.address, http.port, &path).await {
            let Some(app) = app else {
                return Ok(Health::Ok(format!("Tomcat responde en el puerto {}.", http.port)));
            };
            if context_failed(started, app) {
                return Err(format!("Tomcat encendió, pero la app {app} no pudo iniciar. Revisa la consola."));
            }
            return match code {
                404 => Ok(Health::Warn(format!(
                    "{path} devolvió 404. Es normal si la app no tiene página de inicio; compruébala antes de darla por buena."
                ))),
                500.. => Err(format!("La app respondió con error {code} en {path}. Revisa la consola.")),
                _ => Ok(Health::Ok(format!("La app responde en {path} (HTTP {code})."))),
            };
        }
        if begin.elapsed() > START_WAIT {
            return Ok(Health::Warn("Sigue iniciando después de 2 minutos. Revisa la consola.".into()));
        }
        sleep(Duration::from_millis(700)).await;
    }
}

/// Tomcat deja las apps que fallan en 404, así que la falla solo se distingue en el log.
fn context_failed(started: &Started, app: &str) -> bool {
    let read = || -> std::io::Result<String> {
        let mut f = File::open(&started.log)?;
        if started.offset > f.metadata()?.len() {
            return Ok(String::new());
        }
        f.seek(SeekFrom::Start(started.offset))?;
        let mut buf = Vec::new();
        f.take(CONSOLE_MAX).read_to_end(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    };
    log_says_failed(&read().unwrap_or_default(), app)
}

fn log_says_failed(log: &str, app: &str) -> bool {
    let url = context_url(app);
    let context = format!("[{}]", url.trim_end_matches('/'));
    log.lines().any(|l| {
        l.contains(&context)
            && (l.contains("startup failed due to previous errors")
                || (l.contains("en arranque del Contexto") && l.contains("errores previos")))
    })
}

/// ROOT -> /, tienda -> /tienda/, api#v1 -> /api/v1/, tienda##002 -> /tienda/
pub fn context_url(app: &str) -> String {
    let name = app.split("##").next().unwrap_or(app);
    if name == "ROOT" {
        "/".into()
    } else {
        format!("/{}/", name.replace('#', "/"))
    }
}

pub async fn http_status(address: &str, port: u16, path: &str) -> Option<u16> {
    timeout(Duration::from_secs(10), async {
        let mut s = TcpStream::connect((address, port)).await.ok()?;
        let req = format!("GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nUser-Agent: tomcat-panel\r\nConnection: close\r\n\r\n");
        s.write_all(req.as_bytes()).await.ok()?;
        let mut head = [0u8; 12]; // "HTTP/1.1 200"
        s.read_exact(&mut head).await.ok()?;
        std::str::from_utf8(&head[9..]).ok()?.parse().ok()
    })
    .await
    .ok()
    .flatten()
}

// ---------- Detener ----------

async fn wait_stopped(inst: &Instance, limit: Duration) -> bool {
    let begin = Instant::now();
    while begin.elapsed() < limit {
        if !is_running(inst).await {
            return true;
        }
        sleep(Duration::from_millis(500)).await;
    }
    false
}

/// Explica por qué "catalina stop" no puede apagar un Tomcat con el puerto de apagado desactivado.
pub const SHUTDOWN_DISABLED: &str = "El puerto de apagado está desactivado en conf/server.xml (<Server port=\"-1\">), así que Tomcat no se puede detener con orden. Puedes forzar el cierre, pero corta las aplicaciones de golpe. Para evitarlo, activa el puerto solo en este equipo (<Server port=\"8005\" address=\"127.0.0.1\" ...>) o instala Tomcat como servicio.";

pub async fn stop(inst: &Instance) -> Result<(), String> {
    const STUCK: &str = "No se detuvo en 30 segundos. Puedes forzar el cierre.";
    if !inst.service.is_empty() {
        service_do("stop", &inst.service).await?;
        return if wait_stopped(inst, STOP_WAIT).await { Ok(()) } else { Err(STUCK.into()) };
    }
    // Sin proceso no se llama a "catalina stop": si dos instancias comparten puerto de
    // apagado, esa orden apagaría a la otra.
    let Some(proc) = find(inst).await else {
        return unknown_owner(inst).await.map_or(Ok(()), Err);
    };
    let disabled = inst.server_xml().is_ok_and(|x| x.shutdown_disabled);
    // En Windows no hay señal para apagar con orden: con el puerto desactivado solo queda
    // forzar el cierre, y eso lo decide la persona.
    if disabled && cfg!(windows) {
        return Err(SHUTDOWN_DISABLED.into());
    }
    // En Linux SIGTERM también apaga con orden, así que con el puerto desactivado se usa directo.
    let asked = !disabled && {
        let mut cmd = inst.command("stop");
        cmd.stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
        matches!(timeout(STOP_WAIT, cmd.status()).await, Ok(Ok(s)) if s.success())
    };
    if !asked && cfg!(unix) {
        signal(proc.pid, Signal::Term);
    }
    if wait_stopped(inst, STOP_WAIT).await {
        Ok(())
    } else {
        Err(STUCK.into())
    }
}

pub async fn kill(inst: &Instance) -> Result<(), String> {
    let Some(proc) = find(inst).await else {
        return Err("No encontré el proceso de Tomcat. Si es un servicio, ciérralo desde el sistema.".into());
    };
    if !signal(proc.pid, Signal::Kill) {
        return Err("El sistema no permitió cerrar el proceso. Revisa los permisos del usuario del panel.".into());
    }
    if wait_stopped(inst, Duration::from_secs(10)).await {
        Ok(())
    } else {
        Err("El proceso sigue activo después de forzar el cierre.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rutas_sin_prefijo_de_windows() {
        assert_eq!(plain_path(r"\\?\C:\tomcat\9.0.125"), r"C:\tomcat\9.0.125");
        assert_eq!(plain_path(r"\\?\UNC\servidor\tomcat"), r"\\servidor\tomcat");
        assert_eq!(plain_path(r"C:\tomcat"), r"C:\tomcat");
        assert_eq!(plain_path("/opt/tomcat"), "/opt/tomcat");
        // Un \\?\ que no lleva a una unidad (un volumen GUID) no se puede acortar.
        assert_eq!(plain_path(r"\\?\Volume{1234}\tomcat"), r"\\?\Volume{1234}\tomcat");
    }

    #[test]
    fn lineas_del_configtest() {
        let out = "Using CATALINA_BASE:   /opt/t\n26-Dec-2026 15:22:54.123 GRAVE [main] org.apache.tomcat.util.digester.Digester.fatalError Parse fatal error at line [12] column [5]\n\torg.xml.sax.SAXParseException; lineNumber: 12; columnNumber: 5; El tipo de elemento \"Host\" debe terminar\n\t\tat java.base/Foo.bar(Foo.java:1)\n26-Dec-2026 15:22:54.200 GRAVE [main] org.apache.catalina.core.StandardService.initInternal Failed to initialize connector [Connector[HTTP/1.1-8080]]\njava.net.BindException: Address already in use\nConfiguration error detected!\n";
        let lines = check_lines(out);
        assert_eq!(lines[0], "GRAVE Parse fatal error at line [12] column [5]");
        assert!(lines[1].contains("lineNumber: 12"));
        let class = "SEVERE: Begin event threw exception\njava.lang.ClassNotFoundException: org.x.No\norg.xml.sax.SAXParseException; systemId: file:/opt/t/conf/server.xml; lineNumber: 124; columnNumber: 48; Error at line [124]\n";
        assert_eq!(check_lines(class)[0], "org.xml.sax.SAXParseException; lineNumber: 124; columnNumber: 48; Error at line [124]");
        assert!(lines.iter().all(|l| !l.contains("Address already in use") && !l.contains("at java.base")));
        assert_eq!(check_lines("algo raro\n"), vec!["algo raro".to_string()]);
        let jvm = "Invalid maximum heap size: -Xmx512q\nError: Could not create the Java Virtual Machine.\n";
        assert_eq!(check_lines(jvm)[0], "Invalid maximum heap size: -Xmx512q");
        assert_eq!(check_lines("/opt/t/bin/setenv.sh: line 2: syntax error\n")[0], "bin/setenv.sh: line 2: syntax error");
    }

    #[test]
    fn lee_puertos_y_app_base() {
        let xml = r#"<?xml version="1.0"?><Server port="8005" shutdown="SHUTDOWN"><Service name="Catalina">
            <!-- <Connector port="9999"/> -->
            <Connector port="8080" protocol="HTTP/1.1"/><Connector port="8443" SSLEnabled="true"/>
            <Connector port="8009" protocol="AJP/1.3"/><Connector port="${http.port}"/>
            <Engine><Host name="localhost" appBase="apps"/></Engine></Service></Server>"#;
        let s = parse_server_xml(xml, Path::new("/srv/t")).unwrap();
        assert_eq!(s.shutdown, Some(8005));
        let got: Vec<_> = s.connectors.iter().map(|c| (c.port, c.kind)).collect();
        assert_eq!(got, [(8080, "http"), (8443, "https"), (8009, "ajp")]);
        assert_eq!(s.app_base, Path::new("/srv/t/apps"));
        assert!(!s.shutdown_disabled);
        let off = parse_server_xml(r#"<Server port="-1"/>"#, Path::new("/")).unwrap();
        assert_eq!(off.shutdown, None);
        assert!(off.shutdown_disabled);
    }

    #[test]
    fn servicio_de_usuario() {
        assert_eq!(split_service("user:tomcat"), (true, "tomcat"));
        assert_eq!(split_service("tomcat@ventas"), (false, "tomcat@ventas"));
        assert_eq!(split_service("Tomcat9"), (false, "Tomcat9"));
    }

    #[test]
    fn rutas_de_contexto() {
        for (app, url) in [("ROOT", "/"), ("tienda", "/tienda/"), ("api#v1", "/api/v1/"), ("tienda##002", "/tienda/")] {
            assert_eq!(context_url(app), url);
        }
    }

    #[test]
    fn detecta_app_fallida() {
        let log = "SEVERE [main] Context [/tienda] startup failed due to previous errors";
        assert!(log_says_failed(log, "tienda"));
        assert!(!log_says_failed(log, "otra"));
    }
}
