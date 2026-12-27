//! Alertas: la configuración de los canales (correo, webhook y Telegram), el envío por correo
//! y el estado del monitoreo (qué instancias estaban encendidas, qué ya se avisó) para no
//! repetir avisos. El envío por webhook y Telegram está en channels.rs.

use lettre::{
    message::{header::ContentType, Mailbox},
    transport::smtp::{
        authentication::Credentials,
        client::{Tls, TlsParameters},
    },
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    /// STARTTLS en el puerto 587: lo normal.
    #[default]
    Starttls,
    /// TLS desde el principio, en el puerto 465.
    Tls,
    /// Sin cifrar: solo para un relay en el mismo equipo o la red interna.
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Smtp {
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub security: Security,
    #[serde(default)]
    pub username: String,
    /// Se guarda cifrada en config.json y nunca vuelve al navegador.
    #[serde(default)]
    pub password: String,
    /// Remitente, por ejemplo tomcat-panel@empresa.com.
    #[serde(default)]
    pub from: String,
}

fn default_port() -> u16 {
    587
}

impl Default for Smtp {
    fn default() -> Self {
        Smtp { host: String::new(), port: 587, security: Security::Starttls, username: String::new(), password: String::new(), from: String::new() }
    }
}

/// Qué eventos avisan.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Events {
    /// Un Tomcat encendido se detuvo sin que el panel lo pidiera (y cuando vuelve).
    #[serde(default = "yes")]
    pub down: bool,
    /// Iniciar o reiniciar desde el panel falló.
    #[serde(default = "yes")]
    pub start: bool,
    /// Un despliegue o una restauración falló.
    #[serde(default = "yes")]
    pub deploy: bool,
    /// Un disco de las instancias o del panel pasó del límite.
    #[serde(default = "yes")]
    pub disk: bool,
    /// El certificado HTTPS de un Tomcat vence pronto.
    #[serde(default = "yes")]
    pub cert: bool,
}

fn yes() -> bool {
    true
}

impl Default for Events {
    fn default() -> Self {
        Events { down: true, start: true, deploy: true, disk: true, cert: true }
    }
}

/// A qué servicio va el webhook: cambia la forma del mensaje.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum WebhookKind {
    #[default]
    Slack,
    /// Un flujo de Workflows («Al recibir una solicitud de webhook de Teams»): una Adaptive Card.
    Teams,
    /// JSON con el evento, la instancia, el título y el texto, para otro sistema.
    Json,
}

impl WebhookKind {
    pub fn label(self) -> &'static str {
        match self {
            WebhookKind::Slack => "Slack",
            WebhookKind::Teams => "Teams",
            WebhookKind::Json => "webhook",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Webhook {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub kind: WebhookKind,
    /// Lleva el token del canal: se guarda cifrada y nunca vuelve al navegador.
    #[serde(default)]
    pub url: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Telegram {
    #[serde(default)]
    pub enabled: bool,
    /// El token del bot, de @BotFather: se guarda cifrado y nunca vuelve al navegador.
    #[serde(default)]
    pub token: String,
    /// El chat, grupo o canal: un número (los grupos son negativos) o @nombre_del_canal.
    #[serde(default)]
    pub chat_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Alerts {
    /// El interruptor general: sin él no sale nada por ningún canal.
    #[serde(default)]
    pub enabled: bool,
    /// Si las alertas van por correo. Falta en las configuraciones de antes de los otros
    /// canales, cuando el correo era el único: ahí vale sí.
    #[serde(default = "yes")]
    pub email: bool,
    #[serde(default)]
    pub smtp: Smtp,
    #[serde(default)]
    pub recipients: Vec<String>,
    #[serde(default)]
    pub webhook: Webhook,
    #[serde(default)]
    pub telegram: Telegram,
    #[serde(default)]
    pub events: Events,
    /// Porcentaje de uso del disco desde el que se avisa.
    #[serde(default = "default_disk")]
    pub disk_percent: u8,
    /// Días antes del vencimiento de un certificado desde los que se avisa.
    #[serde(default = "default_cert_days")]
    pub cert_days: u16,
}

fn default_cert_days() -> u16 {
    21
}

fn default_disk() -> u8 {
    90
}

impl Default for Alerts {
    fn default() -> Self {
        Alerts {
            enabled: false,
            email: false,
            smtp: Smtp::default(),
            recipients: Vec::new(),
            webhook: Webhook::default(),
            telegram: Telegram::default(),
            events: Events::default(),
            disk_percent: 90,
            cert_days: 21,
        }
    }
}

/// Por dónde sale una alerta.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Email,
    Webhook,
    Telegram,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Channel::Email => "correo",
            Channel::Webhook => "webhook",
            Channel::Telegram => "Telegram",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Down,
    Start,
    Deploy,
    Disk,
    Cert,
}

impl Event {
    /// Para el JSON del webhook genérico.
    pub fn name(self) -> &'static str {
        match self {
            Event::Down => "down",
            Event::Start => "start",
            Event::Deploy => "deploy",
            Event::Disk => "disk",
            Event::Cert => "cert",
        }
    }
}

impl Alerts {
    /// Lo que le falta a un canal para poder enviar, o nada si está completo.
    pub fn missing(&self, channel: Channel) -> Option<&'static str> {
        match channel {
            Channel::Email if self.smtp.host.is_empty() || self.smtp.from.is_empty() || self.recipients.is_empty() => {
                Some("el servidor SMTP, el remitente o algún destinatario")
            }
            Channel::Webhook if self.webhook.url.is_empty() => Some("la URL del webhook"),
            Channel::Telegram if self.telegram.token.is_empty() || self.telegram.chat_id.is_empty() => Some("el token del bot o el chat de Telegram"),
            _ => None,
        }
    }

    /// Los canales encendidos y completos.
    pub fn channels(&self) -> Vec<Channel> {
        [(self.email, Channel::Email), (self.webhook.enabled, Channel::Webhook), (self.telegram.enabled, Channel::Telegram)]
            .into_iter()
            .filter(|(on, c)| *on && self.missing(*c).is_none())
            .map(|(_, c)| c)
            .collect()
    }

    pub fn wants(&self, event: Event) -> bool {
        self.enabled
            && !self.channels().is_empty()
            && match event {
                Event::Down => self.events.down,
                Event::Start => self.events.start,
                Event::Deploy => self.events.deploy,
                Event::Disk => self.events.disk,
                Event::Cert => self.events.cert,
            }
    }

    /// Revisa lo que llega del formulario y lo deja limpio.
    pub fn validate(&mut self) -> Result<(), String> {
        let s = &mut self.smtp;
        s.host = s.host.trim().to_string();
        s.username = s.username.trim().to_string();
        s.from = s.from.trim().to_string();
        if s.host.chars().any(|c| c.is_whitespace() || c == '/' || c == '@') {
            return Err("El servidor SMTP va sin espacios, como smtp.empresa.com.".into());
        }
        if s.port == 0 {
            return Err("Escribe el puerto del servidor SMTP.".into());
        }
        if !s.from.is_empty() && s.from.parse::<lettre::Address>().is_err() {
            return Err(format!("El remitente «{}» no es una dirección de correo válida.", s.from));
        }
        let mut seen = HashSet::new();
        let mut clean = Vec::new();
        for r in self.recipients.iter().flat_map(|r| r.split([',', ';', '\n'])).map(str::trim).filter(|r| !r.is_empty()) {
            if r.parse::<Mailbox>().is_err() {
                return Err(format!("«{r}» no es una dirección de correo válida."));
            }
            if seen.insert(r.to_lowercase()) {
                clean.push(r.to_string());
            }
        }
        if clean.len() > 50 {
            return Err("Son demasiados destinatarios: usa una lista de distribución.".into());
        }
        self.recipients = clean;
        if !(50..=99).contains(&self.disk_percent) {
            return Err("El límite del disco va entre 50 % y 99 %.".into());
        }
        if !(1..=90).contains(&self.cert_days) {
            return Err("El aviso del certificado va entre 1 y 90 días antes.".into());
        }
        let w = &mut self.webhook;
        w.url = w.url.trim().to_string();
        if !w.url.is_empty() {
            let rest = w.url.strip_prefix("https://").or_else(|| w.url.strip_prefix("http://"));
            if rest.is_none_or(|r| r.is_empty() || r.starts_with('/') || r.contains(char::is_whitespace)) {
                return Err("La URL del webhook empieza con https:// y va sin espacios.".into());
            }
        }
        let t = &mut self.telegram;
        t.token = t.token.trim().to_string();
        t.chat_id = t.chat_id.trim().to_string();
        if !t.token.is_empty() && !valid_bot_token(&t.token) {
            return Err("El token del bot tiene la forma 123456789:AAH…, como lo da @BotFather.".into());
        }
        if !t.chat_id.is_empty() && !valid_chat(&t.chat_id) {
            return Err("El chat de Telegram es un número, como 123456789 o -1001234567890, o @nombre_del_canal.".into());
        }
        if self.enabled {
            let on = [(self.email, Channel::Email), (self.webhook.enabled, Channel::Webhook), (self.telegram.enabled, Channel::Telegram)];
            if !on.iter().any(|(enabled, _)| *enabled) {
                return Err("Para enviar alertas, activa al menos un canal: correo, webhook o Telegram.".into());
            }
            for (enabled, channel) in on {
                if let Some(what) = self.missing(channel).filter(|_| enabled) {
                    return Err(format!("Para enviar por {} falta {what}.", channel.name()));
                }
            }
        }
        Ok(())
    }
}

/// 123456789:AAH… : el número del bot, dos puntos y el secreto.
fn valid_bot_token(token: &str) -> bool {
    token.split_once(':').is_some_and(|(id, secret)| {
        !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) && secret.len() >= 20 && secret.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    })
}

fn valid_chat(chat: &str) -> bool {
    if let Some(name) = chat.strip_prefix('@') {
        return name.len() >= 4 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    }
    let digits = chat.strip_prefix('-').unwrap_or(chat);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// Envía un correo de texto a los destinatarios configurados.
pub async fn send(cfg: &Alerts, subject: &str, body: &str) -> Result<(), String> {
    let s = &cfg.smtp;
    if s.host.is_empty() || s.from.is_empty() {
        return Err("Falta configurar el servidor SMTP o el remitente.".into());
    }
    if cfg.recipients.is_empty() {
        return Err("No hay destinatarios.".into());
    }
    let from = Mailbox::new(Some("Tomcat Panel".into()), s.from.parse().map_err(|e| format!("Remitente no válido: {e}"))?);
    let mut message = Message::builder().from(from).subject(subject).header(ContentType::TEXT_PLAIN);
    for r in &cfg.recipients {
        message = message.to(r.parse().map_err(|e| format!("Destinatario «{r}» no válido: {e}"))?);
    }
    let message = message.body(body.to_string()).map_err(|e| format!("No pude armar el correo: {e}"))?;

    let tls = || TlsParameters::new(s.host.clone()).map_err(|e| format!("No pude preparar TLS: {e}"));
    let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&s.host).port(s.port).timeout(Some(Duration::from_secs(20)));
    builder = match s.security {
        Security::Starttls => builder.tls(Tls::Required(tls()?)),
        Security::Tls => builder.tls(Tls::Wrapper(tls()?)),
        Security::None => builder.tls(Tls::None),
    };
    if !s.username.is_empty() {
        builder = builder.credentials(Credentials::new(s.username.clone(), s.password.clone()));
    }
    builder.build().send(message).await.map(|_| ()).map_err(|e| explain(&e.to_string(), s))
}

/// El error de lettre, con una pista de qué revisar.
fn explain(error: &str, s: &Smtp) -> String {
    let lower = error.to_lowercase();
    let hint = if lower.contains("connection refused") || lower.contains("timed out") || lower.contains("dns") || lower.contains("resolve") {
        format!(" Revisa que {}:{} sea correcto y se pueda alcanzar desde este equipo.", s.host, s.port)
    } else if lower.contains("certificate") || lower.contains("tls") || lower.contains("handshake") {
        " Revisa el tipo de cifrado: STARTTLS suele ir en el puerto 587 y TLS en el 465.".to_string()
    } else if lower.contains("auth") || lower.contains("535") || lower.contains("credentials") {
        " Revisa el usuario y la contraseña.".to_string()
    } else {
        String::new()
    };
    format!("El servidor de correo respondió: {error}.{hint}")
}

// ---------- Estado del monitoreo ----------

/// Lo que el monitoreo recuerda entre una vuelta y la siguiente.
#[derive(Default)]
pub struct Watch {
    /// Si cada instancia estaba encendida en la vuelta anterior. Sin dato = recién empieza.
    pub running: HashMap<String, bool>,
    /// Instancias de las que ya se avisó que se cayeron, para avisar cuando vuelvan.
    pub down: HashSet<String>,
    /// Discos ya avisados (por punto de montaje) y cuándo.
    pub disks: HashMap<PathBuf, Instant>,
    /// Último aviso de cada clave, para no mandar el mismo muchas veces seguidas.
    pub sent: HashMap<String, Instant>,
    /// Intentos de reinicio automático de cada instancia caída.
    pub restarts: HashMap<String, Vec<Instant>>,
    /// Instancias en las que el reinicio automático ya se rindió, hasta que vuelvan.
    pub gave_up: HashSet<String>,
    /// Certificados HTTPS de cada instancia, de la última revisión.
    pub certs: HashMap<String, Vec<crate::certs::Cert>>,
    /// Cuándo toca revisar otra vez los certificados de cada instancia.
    pub cert_due: HashMap<String, Instant>,
    /// Cuándo se borraron por última vez los logs viejos de cada instancia.
    pub log_cleanup: HashMap<String, Instant>,
}

/// Reinicio automático: cuántos intentos en cuánto tiempo, y cuánto esperar entre uno y otro.
pub const RESTART_TRIES: usize = 3;
pub const RESTART_WINDOW: Duration = Duration::from_secs(15 * 60);
pub const RESTART_GAP: Duration = Duration::from_secs(60);

/// Qué hacer con una instancia caída que tiene el reinicio automático.
#[derive(Debug, PartialEq)]
pub enum Turn {
    /// Intentarlo ahora (ya quedó anotado).
    Now,
    /// Esperar: el intento anterior fue hace poco.
    Wait,
    /// Ya se intentó las veces permitidas.
    GiveUp,
}

impl Watch {
    /// Si toca otro intento de reinicio automático ahora.
    pub fn restart_turn(&mut self, id: &str) -> Turn {
        let tries = self.restarts.entry(id.to_string()).or_default();
        tries.retain(|t| t.elapsed() < RESTART_WINDOW);
        if tries.last().is_some_and(|t| t.elapsed() < RESTART_GAP) {
            return Turn::Wait;
        }
        if tries.len() >= RESTART_TRIES {
            return Turn::GiveUp;
        }
        tries.push(Instant::now());
        Turn::Now
    }
}

/// Cada cuánto se puede repetir el mismo aviso.
pub const QUIET: Duration = Duration::from_secs(10 * 60);
/// Un disco que sigue lleno se recuerda una vez al día.
pub const DISK_REMIND: Duration = Duration::from_secs(24 * 3600);

impl Watch {
    /// ¿Se puede mandar este aviso ahora? Si sí, lo anota.
    pub fn allow(&mut self, key: &str) -> bool {
        let now = Instant::now();
        if self.sent.get(key).is_some_and(|t| now.duration_since(*t) < QUIET) {
            return false;
        }
        self.sent.insert(key.to_string(), now);
        true
    }
}

pub struct DiskUse {
    pub mount: PathBuf,
    pub percent: u8,
    pub available: u64,
    pub total: u64,
}

/// El disco de cada carpeta: el de punto de montaje más largo que la contiene.
pub fn disks_for(folders: &[PathBuf]) -> Vec<(DiskUse, Vec<PathBuf>)> {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let mut out: Vec<(DiskUse, Vec<PathBuf>)> = Vec::new();
    for folder in folders {
        let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.clone());
        let Some(d) = disks
            .iter()
            .filter(|d| folder.starts_with(d.mount_point()) && d.total_space() > 0)
            .max_by_key(|d| d.mount_point().as_os_str().len())
        else {
            continue;
        };
        let mount = d.mount_point().to_path_buf();
        if let Some((_, list)) = out.iter_mut().find(|(u, _)| u.mount == mount) {
            list.push(folder);
            continue;
        }
        let (total, available) = (d.total_space(), d.available_space());
        let percent = (((total - available.min(total)) as f64 / total as f64) * 100.0).round() as u8;
        out.push((DiskUse { mount, percent, available, total }, vec![folder]));
    }
    out
}

pub fn gib(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
}

pub fn host_name() -> String {
    sysinfo::System::host_name().unwrap_or_else(|| "este servidor".into())
}

pub fn shown_path(p: &Path) -> String {
    p.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reinicio_automatico_con_limite() {
        let mut w = Watch::default();
        assert_eq!(w.restart_turn("a"), Turn::Now);
        assert_eq!(w.restart_turn("a"), Turn::Wait);
        // Simula intentos viejos: el tercero toca, el cuarto ya no.
        let past = Instant::now() - RESTART_GAP - Duration::from_secs(1);
        w.restarts.insert("a".into(), vec![past, past]);
        assert_eq!(w.restart_turn("a"), Turn::Now);
        w.restarts.insert("a".into(), vec![past, past, past]);
        assert_eq!(w.restart_turn("a"), Turn::GiveUp);
        // Los intentos de hace más de 15 minutos ya no cuentan.
        let old = Instant::now() - RESTART_WINDOW - Duration::from_secs(1);
        w.restarts.insert("a".into(), vec![old, old, old]);
        assert_eq!(w.restart_turn("a"), Turn::Now);
        assert_eq!(w.restart_turn("b"), Turn::Now);
    }

    #[test]
    fn valida_la_configuracion() {
        let mut a = Alerts { recipients: vec!["ops@empresa.com, Ana@empresa.com; ops@EMPRESA.com".into(), "luis@empresa.com".into()], ..Default::default() };
        a.smtp.host = " smtp.empresa.com ".into();
        a.smtp.from = "panel@empresa.com".into();
        a.validate().unwrap();
        assert_eq!(a.smtp.host, "smtp.empresa.com");
        assert_eq!(a.recipients, ["ops@empresa.com", "Ana@empresa.com", "luis@empresa.com"]);
        a.recipients.push("no es correo".into());
        assert!(a.validate().unwrap_err().contains("no es correo"));
        let mut b = Alerts { enabled: true, ..Default::default() };
        assert!(b.validate().unwrap_err().contains("al menos un canal"));
        b.email = true;
        assert!(b.validate().unwrap_err().contains("Para enviar por correo falta"));
        b.disk_percent = 100;
        b.enabled = false;
        assert!(b.validate().is_err());
        let mut w = Watch::default();
        assert!(w.allow("x") && !w.allow("x") && w.allow("y"));
        assert!(!Alerts::default().wants(Event::Down));
    }

    #[test]
    fn canales() {
        // Una configuración de antes de los otros canales: el correo sigue activo.
        let old: Alerts = serde_json::from_str(r#"{"enabled": true, "smtp": {"host": "smtp.x", "from": "p@x.com"}, "recipients": ["a@x.com"]}"#).unwrap();
        assert!(old.email && old.channels() == [Channel::Email] && old.wants(Event::Down));
        // Una nueva empieza sin canales.
        assert!(!Alerts::default().email);

        let mut a = Alerts { enabled: true, ..Default::default() };
        a.telegram = Telegram { enabled: true, token: " 123456789:AAHabcdefghijklmnopqrstuvwxyz_-12 ".into(), chat_id: "-1001234567890".into() };
        a.validate().unwrap();
        assert_eq!(a.telegram.token, "123456789:AAHabcdefghijklmnopqrstuvwxyz_-12");
        assert_eq!(a.channels(), [Channel::Telegram]);
        for bad in ["123", "abc:AAHabcdefghijklmnopqrstuvwxyz", "123:corto"] {
            a.telegram.token = bad.into();
            assert!(a.validate().unwrap_err().contains("token"), "{bad}");
        }
        a.telegram.token = "123456789:AAHabcdefghijklmnopqrstuvwxyz".into();
        for (chat, ok) in [("123456789", true), ("@mi_canal", true), ("-100", true), ("mi canal", false), ("@ab", false), ("--1", false)] {
            a.telegram.chat_id = chat.into();
            assert_eq!(a.validate().is_ok(), ok, "{chat}");
        }
        a.telegram.chat_id = "123".into();

        a.webhook = Webhook { enabled: true, kind: WebhookKind::Teams, url: String::new() };
        assert!(a.validate().unwrap_err().contains("Para enviar por webhook falta la URL"));
        for bad in ["hooks.slack.com/x", "ftp://x", "https://", "https:// x"] {
            a.webhook.url = bad.into();
            assert!(a.validate().unwrap_err().contains("https://"), "{bad}");
        }
        a.webhook.url = " https://prod-12.westus.logic.azure.com/workflows/abc ".into();
        a.validate().unwrap();
        assert_eq!(a.channels(), [Channel::Webhook, Channel::Telegram]);
        // Apagadas, un canal incompleto no impide guardar.
        a.enabled = false;
        a.email = true;
        a.validate().unwrap();
        assert_eq!(a.missing(Channel::Email), Some("el servidor SMTP, el remitente o algún destinatario"));
    }
}
