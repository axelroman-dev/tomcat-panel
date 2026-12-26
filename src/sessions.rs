//! Sesiones de las apps, leídas con el proxy JMX del Manager de Tomcat (rol manager-jmx).

use crate::tomcat::{self, Instance};
use serde::Serialize;
use std::{collections::HashMap, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

/// Sesiones que se detallan como máximo: cada una cuesta varias consultas al Manager.
pub const MAX_DETAIL: usize = 100;

/// Atributos donde las apps suelen guardar el usuario, en el orden en que se prueban.
/// Son los mismos que usa el Manager de Tomcat para adivinarlo, más "usuario".
const USER_KEYS: &[&str] = &[
    "usuario", "Login", "User", "userName", "UserName", "Utilisateur", "SPRING_SECURITY_LAST_USERNAME",
    "login", "user", "username", "LOGIN", "USER", "USERNAME",
];

/// Atributos donde las apps guardan el idioma: los mismos que revisa el Manager.
const LOCALE_KEYS: &[&str] = &[
    "org.apache.struts.action.LOCALE",
    "org.springframework.web.servlet.i18n.SessionLocaleResolver.LOCALE",
    "javax.servlet.jsp.jstl.fmt.locale.session",
    "jakarta.servlet.jsp.jstl.fmt.locale.session",
    "Locale",
    "java.util.Locale",
    "locale",
];

#[derive(Serialize)]
pub struct Session {
    /// Solo el comienzo del id: el id completo permitiría robar la sesión.
    pub id: String,
    pub user: Option<String>,
    /// Atributo del que salió el usuario.
    pub source: Option<String>,
    pub created: Option<u64>,
    pub last: Option<u64>,
    pub locale: Option<String>,
}

#[derive(Serialize)]
pub struct Detail {
    pub total: usize,
    pub sessions: Vec<Session>,
    /// Hora del servidor (ms), para calcular el tiempo inactivo y lo que le queda.
    pub now: u64,
    /// Minutos sin uso tras los que Tomcat cierra la sesión (session-timeout de la app).
    pub timeout: Option<u64>,
    /// "Primaria" con un Manager normal; en un clúster no se puede saber por JMX.
    pub kind: Option<&'static str>,
}

pub fn configured(inst: &Instance) -> bool {
    !inst.manager_user.is_empty()
}

/// /tienda/ -> /tienda, / -> / (así nombra JMX el contexto).
fn context_of(app: &str) -> String {
    let url = tomcat::context_url(app);
    let trimmed = url.trim_end_matches('/');
    if trimmed.is_empty() { "/".into() } else { trimmed.into() }
}

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn base64(input: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ABC[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Hace una consulta al proxy JMX y devuelve el texto de la respuesta.
async fn jmx(inst: &Instance, params: &[(&str, &str)]) -> Result<String, String> {
    let query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect();
    manager(inst, &format!("/manager/jmxproxy?{}", query.join("&")), "manager-jmx").await
}

/// Recarga, detiene o inicia una app con el Manager (rol manager-script), sin reiniciar
/// Tomcat ni tocar las demás apps.
pub async fn app_command(inst: &Instance, command: &str, app: &str) -> Result<(), String> {
    let mut query = format!("path={}", encode(&context_of(app)));
    if let Some((_, version)) = app.split_once("##") {
        query.push_str(&format!("&version={}", encode(version)));
    }
    manager(inst, &format!("/manager/text/{command}?{query}"), "manager-script").await.map(|_| ())
}

/// Estado de cada app según el Manager: "tienda" -> "running" o "stopped".
pub async fn states(inst: &Instance) -> Result<HashMap<String, String>, String> {
    let body = manager(inst, "/manager/text/list", "manager-script").await?;
    Ok(parse_states(&body))
}

fn parse_states(body: &str) -> HashMap<String, String> {
    // Cada línea: ruta:estado:sesiones:carpeta. La ruta puede llevar "/" pero no ":".
    body.lines()
        .skip(1)
        .filter_map(|l| {
            let mut parts = l.splitn(4, ':');
            let (_, state, _, dir) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
            let name = std::path::Path::new(dir.trim()).file_name()?.to_string_lossy().trim_end_matches(".war").to_string();
            Some((name, state.to_string()))
        })
        .collect()
}

/// Cierra sesiones de una app: la que empieza con `prefix`, o todas. Devuelve cuántas cerró.
pub async fn expire(inst: &Instance, app: &str, prefix: Option<&str>) -> Result<usize, String> {
    let bean = jmx(inst, &[("qry", "*:type=Manager,*")]).await?;
    let ctx = context_of(app);
    let name = bean
        .lines()
        .filter_map(|l| l.strip_prefix("Name: "))
        .find(|n| n.split(',').any(|p| p.strip_prefix("context=") == Some(ctx.as_str())))
        .ok_or("Tomcat no tiene cargada esa app.")?
        .to_string();
    let ids_body = jmx(inst, &[("invoke", &name), ("op", "listSessionIds")]).await?;
    let ids: Vec<String> = returned(&ids_body).unwrap_or_default().split_whitespace().map(String::from).collect();
    let chosen: Vec<&String> = match prefix {
        Some(p) => {
            let found: Vec<&String> = ids.iter().filter(|id| id.starts_with(p)).collect();
            if found.len() != 1 {
                return Err("Esa sesión ya no existe. Actualiza la lista.".into());
            }
            found
        }
        None => ids.iter().collect(),
    };
    let mut closed = 0;
    for chunk in chosen.chunks(20) {
        let calls = chunk.iter().map(|id| {
            let name = name.clone();
            async move { jmx(inst, &[("invoke", &name), ("op", "expireSession"), ("ps", id.as_str())]).await }
        });
        closed += futures_util::future::join_all(calls).await.into_iter().filter(|r| r.is_ok()).count();
    }
    Ok(closed)
}

/// Consulta al Manager desde el mismo equipo y traduce sus errores.
async fn manager(inst: &Instance, path: &str, role: &str) -> Result<String, String> {
    let xml = inst.server_xml()?;
    let http = xml
        .connectors
        .iter()
        .find(|c| c.kind == "http")
        .ok_or("La instancia no tiene un conector HTTP para llegar al Manager.")?;
    let auth = base64(format!("{}:{}", inst.manager_user, inst.manager_password).as_bytes());
    let req = format!(
        "GET {path} HTTP/1.0\r\nHost: localhost:{}\r\nAuthorization: Basic {auth}\r\nUser-Agent: tomcat-panel\r\n\r\n",
        http.port
    );
    let read = async {
        let mut s = TcpStream::connect((http.address.as_str(), http.port)).await?;
        s.write_all(req.as_bytes()).await?;
        let mut buf = Vec::new();
        s.take(4 << 20).read_to_end(&mut buf).await?;
        Ok::<_, std::io::Error>(buf)
    };
    let buf = timeout(Duration::from_secs(15), read)
        .await
        .map_err(|_| "El Manager tardó demasiado en responder.".to_string())?
        .map_err(|e| format!("No pude conectar con Tomcat: {e}"))?;
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status: u16 = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    match status {
        200 if body.starts_with("OK") => Ok(body.to_string()),
        200 => Err(format!("El Manager respondió: {}", body.lines().next().unwrap_or("").trim().trim_start_matches("FAIL - "))),
        401 => Err("Usuario o clave del Manager incorrectos. Revísalos en Ajustes → Acceso al Manager.".into()),
        403 => Err(format!("Al usuario del Manager le falta el rol {role}, o el RemoteAddrValve de la app manager no deja entrar al panel. Agrégale el rol en la pestaña Usuarios.")),
        404 => Err("Este Tomcat no tiene instalada la app manager.".into()),
        s => Err(format!("El Manager respondió HTTP {s}.")),
    }
}

/// Valor de "OK - Operation x returned:\n valor". Sin valor (null) devuelve None.
fn returned(body: &str) -> Option<String> {
    let (_, value) = body.split_once("returned:")?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// Estado de una app según Tomcat: cuándo inició su contexto (ms) y su estado
/// (STARTED, FAILED...). None si Tomcat no la tiene cargada.
pub async fn web_module(inst: &Instance, engine: &str, host: &str, app: &str) -> Result<Option<(u64, String)>, String> {
    let mut name = format!("//{host}{}", context_of(app));
    if let Some((_, version)) = app.split_once("##") {
        name.push_str(&format!("##{version}"));
    }
    let body = jmx(inst, &[("qry", &format!("{engine}:j2eeType=WebModule,name={name},*"))]).await?;
    Ok(parse_module(&body))
}

fn parse_module(body: &str) -> Option<(u64, String)> {
    let value = |key: &str| body.lines().find_map(|l| l.strip_prefix(key)).map(|v| v.trim().to_string());
    let start = value("startTime: ")?.parse().ok()?;
    Some((start, value("stateName: ").unwrap_or_default()))
}

/// Sesiones activas por contexto ("/tienda" -> 12), en una sola consulta.
pub async fn counts(inst: &Instance) -> Result<HashMap<String, u64>, String> {
    let body = jmx(inst, &[("qry", "*:type=Manager,*")]).await?;
    Ok(parse_counts(&body))
}

fn parse_counts(body: &str) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    let mut context = None;
    for line in body.lines() {
        if let Some(name) = line.strip_prefix("Name: ") {
            context = name.split(',').find_map(|p| p.strip_prefix("context=")).map(String::from);
        } else if let (Some(ctx), Some(n)) = (&context, line.strip_prefix("activeSessions: ")) {
            if let Ok(n) = n.trim().parse() {
                out.insert(ctx.clone(), n);
            }
        }
    }
    out
}

/// Detalle de las sesiones de una app: usuario, inicio y última actividad.
pub async fn detail(inst: &Instance, app: &str) -> Result<Detail, String> {
    let bean = jmx(inst, &[("qry", "*:type=Manager,*")]).await?;
    let ctx = context_of(app);
    let name = bean
        .lines()
        .filter_map(|l| l.strip_prefix("Name: "))
        .find(|n| n.split(',').any(|p| p.strip_prefix("context=") == Some(ctx.as_str())))
        .ok_or("Tomcat no tiene cargada esa app. Puede que no haya iniciado.")?
        .to_string();
    let ids_body = jmx(inst, &[("invoke", &name), ("op", "listSessionIds")]).await?;
    let ids: Vec<String> = returned(&ids_body).unwrap_or_default().split_whitespace().map(String::from).collect();
    let total = ids.len();
    let kind = manager_kind(&bean, &name);
    let timeout = session_timeout(inst, &name, &ctx).await;

    let one = |id: String| {
        let name = name.clone();
        async move {
            let op = |op: &'static str, ps: String| {
                let name = name.clone();
                async move { jmx(inst, &[("invoke", &name), ("op", op), ("ps", &ps)]).await.ok().and_then(|b| returned(&b)) }
            };
            let created = op("getCreationTimestamp", id.clone()).await.and_then(|v| v.parse().ok());
            let last = op("getLastAccessedTimestamp", id.clone()).await.and_then(|v| v.parse().ok());
            let mut found = None;
            for key in USER_KEYS {
                if let Some(v) = op("getSessionAttribute", format!("{id},{key}")).await {
                    found = Some((v, key.to_string()));
                    break;
                }
            }
            let (user, source) = found.map_or((None, None), |(u, k)| (Some(u), Some(k)));
            let mut locale = None;
            for key in LOCALE_KEYS {
                if let Some(v) = op("getSessionAttribute", format!("{id},{key}")).await {
                    locale = Some(v);
                    break;
                }
            }
            Session { id: id.chars().take(8).collect(), user, source, created, last, locale }
        }
    };
    let mut sessions = Vec::new();
    for chunk in ids.chunks(10).take(MAX_DETAIL / 10) {
        sessions.extend(futures_util::future::join_all(chunk.iter().cloned().map(one)).await);
    }
    sessions.sort_by(|a, b| b.last.cmp(&a.last));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    Ok(Detail { total, sessions, now, timeout, kind })
}

/// Con StandardManager o PersistentManager todas las sesiones son primarias, como dice el
/// Manager. Los de clúster guardan copias de otros nodos, y JMX no dice cuál es cuál.
fn manager_kind(bean: &str, name: &str) -> Option<&'static str> {
    let block = bean.split("Name: ").find(|b| b.starts_with(name))?;
    let model = block.lines().find_map(|l| l.strip_prefix("modelerType: "))?.trim();
    matches!(model.rsplit('.').next(), Some("StandardManager" | "PersistentManager")).then_some("Primaria")
}

/// El session-timeout de la app, en minutos, leído de su contexto.
async fn session_timeout(inst: &Instance, manager_name: &str, ctx: &str) -> Option<u64> {
    // Catalina:type=Manager,host=localhost,context=/demo -> Catalina:j2eeType=WebModule,name=//localhost/demo,*
    let (domain, rest) = manager_name.split_once(':')?;
    let host = rest.split(',').find_map(|p| p.strip_prefix("host="))?;
    let body = jmx(inst, &[("qry", &format!("{domain}:j2eeType=WebModule,name=//{host}{},*", if ctx == "/" { "" } else { ctx }))]).await.ok()?;
    body.lines().find_map(|l| l.strip_prefix("sessionTimeout: ")).and_then(|v| v.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estados_del_manager() {
        let body = "OK - Listed applications for virtual host [localhost]\n/:running:0:ROOT\n/tienda:stopped:0:tienda\n/api/v1:running:2:api#v1\n/x:running:0:/srv/apps/x.war\n";
        let s = parse_states(body);
        assert_eq!(s["ROOT"], "running");
        assert_eq!(s["tienda"], "stopped");
        assert_eq!(s["api#v1"], "running");
        assert_eq!(s["x"], "running");
    }

    #[test]
    fn estado_de_la_app() {
        let body = "OK - Number of results: 1\n\nName: Catalina:j2eeType=WebModule,name=//localhost/tienda,J2EEApplication=none,J2EEServer=none\nmodelerType: org.apache.catalina.core.StandardContext\nstartTime: 1766721000123\nstateName: STARTED\n";
        assert_eq!(parse_module(body), Some((1766721000123, "STARTED".into())));
        assert_eq!(parse_module("OK - Number of results: 0\n"), None);
    }

    #[test]
    fn base64_basico() {
        assert_eq!(base64(b"panel:clave"), "cGFuZWw6Y2xhdmU=");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
    }

    #[test]
    fn lee_conteos_y_valores() {
        let body = "OK - Number of results: 2\n\nName: Catalina:type=Manager,host=localhost,context=/demo\nactiveSessions: 4\n\nName: Catalina:type=Manager,host=localhost,context=/\nactiveSessions: 0\n";
        let c = parse_counts(body);
        assert_eq!(c.get("/demo"), Some(&4));
        assert_eq!(c.get("/"), Some(&0));
        assert_eq!(returned("OK - Operation getSessionAttribute returned:\n  juan\n"), Some("juan".into()));
        assert_eq!(returned("OK - Operation getSessionAttribute without return value\n"), None);
        assert_eq!(context_of("ROOT"), "/");
        assert_eq!(context_of("api#v1"), "/api/v1");
    }

    #[test]
    fn tipo_de_manager() {
        let bean = "OK - Number of results: 2\n\nName: Catalina:type=Manager,host=localhost,context=/demo\nmodelerType: org.apache.catalina.session.StandardManager\nactiveSessions: 4\n\nName: Catalina:type=Manager,host=localhost,context=/c\nmodelerType: org.apache.catalina.ha.session.DeltaManager\n";
        assert_eq!(manager_kind(bean, "Catalina:type=Manager,host=localhost,context=/demo"), Some("Primaria"));
        assert_eq!(manager_kind(bean, "Catalina:type=Manager,host=localhost,context=/c"), None);
    }
}
