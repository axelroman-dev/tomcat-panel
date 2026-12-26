//! Crear instancias desde una versión descargada y dar al panel acceso al Manager de Tomcat.

use crate::tomcat::{self, Instance};
use std::{
    collections::HashSet,
    fs,
    ops::Range,
    path::{Path, PathBuf},
    process::Stdio,
};

/// Usuario que el panel crea en tomcat-users.xml para hablar con el Manager.
pub const PANEL_USER: &str = "tomcat-panel";
const PANEL_ROLES: &str = "manager-script,manager-jmx";

/// Versión mayor de la Java que usaría Tomcat: la de java_home o la del PATH.
pub async fn java_major(java_home: &str) -> Option<u32> {
    let exe = if cfg!(windows) { "java.exe" } else { "java" };
    let java = if java_home.is_empty() { PathBuf::from(exe) } else { Path::new(java_home).join("bin").join(exe) };
    let out = tokio::process::Command::new(java).arg("-version").stdin(Stdio::null()).output().await.ok()?;
    parse_java_version(&String::from_utf8_lossy(&out.stderr))
}

/// `openjdk version "17.0.2"` -> 17, `java version "1.8.0_392"` -> 8.
fn parse_java_version(text: &str) -> Option<u32> {
    let quoted = text.split('"').nth(1)?;
    let mut parts = quoted.split(|c: char| !c.is_ascii_digit());
    let first: u32 = parts.next()?.parse().ok()?;
    if first == 1 { parts.next()?.parse().ok() } else { Some(first) }
}

/// Primer puerto libre desde `start`, que no use otra instancia registrada ni otro programa.
async fn free_port(start: u16, taken: &HashSet<u16>) -> Option<u16> {
    for port in start..start.saturating_add(500) {
        if !taken.contains(&port) && !tomcat::port_in_use("127.0.0.1", port).await {
            return Some(port);
        }
    }
    None
}

fn random(len: usize) -> String {
    use rand::{distributions::Alphanumeric, Rng};
    rand::thread_rng().sample_iter(&Alphanumeric).take(len).map(char::from).collect()
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Cambia valores de atributos por posición, de atrás hacia adelante, sin tocar el resto del archivo.
fn replace_ranges(text: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
    let mut out = text.to_string();
    for (range, value) in edits {
        out.replace_range(range, &value);
    }
    out
}

/// Ajusta el server.xml de una instancia nueva: puertos propios, apagado solo en 127.0.0.1
/// con una palabra aleatoria y sin conectores AJP.
fn adapt_server_xml(text: &str, http: u16, shutdown: u16) -> Result<String, String> {
    let options = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    let doc = roxmltree::Document::parse_with_options(text, options).map_err(|e| e.to_string())?;
    let server = doc.root_element();
    let mut edits = Vec::new();
    let mut attr = |node: roxmltree::Node, name: &str, value: String| -> Result<(), String> {
        let a = node.attribute_node(name).ok_or(format!("server.xml no tiene el atributo {name}"))?;
        edits.push((a.range_value(), value));
        Ok(())
    };
    attr(server, "port", shutdown.to_string())?;
    attr(server, "shutdown", random(24))?;
    let mut http_done = false;
    for c in doc.descendants().filter(|n| n.has_tag_name("Connector")) {
        let protocol = c.attribute("protocol").unwrap_or("HTTP/1.1").to_ascii_lowercase();
        if protocol.contains("ajp") {
            return Err("La plantilla trae un conector AJP activo; no se esperaba.".into());
        }
        let secure = c.attribute("SSLEnabled").is_some_and(|v| v.eq_ignore_ascii_case("true"));
        if !secure && !http_done {
            attr(c, "port", http.to_string())?;
            http_done = true;
        }
    }
    if !http_done {
        return Err("server.xml no tiene un conector HTTP.".into());
    }
    // El atributo address del Server limita el puerto de apagado a este equipo.
    match server.attribute_node("address") {
        Some(a) => edits.push((a.range_value(), "127.0.0.1".into())),
        None => {
            let at = server.range().start + "<Server".len();
            edits.push((at..at, " address=\"127.0.0.1\"".into()));
        }
    }
    Ok(replace_ranges(text, edits))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

/// tomcat-users.xml con solo el usuario del panel.
fn users_xml(password: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- Creado por tomcat-panel. -->\n<tomcat-users xmlns=\"http://tomcat.apache.org/xml\"\n              xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"\n              xsi:schemaLocation=\"http://tomcat.apache.org/xml tomcat-users.xsd\"\n              version=\"1.0\">\n  <role rolename=\"manager-script\"/>\n  <role rolename=\"manager-jmx\"/>\n  <user username=\"{PANEL_USER}\" password=\"{}\" roles=\"{PANEL_ROLES}\"/>\n</tomcat-users>\n",
        xml_escape(password)
    )
}

pub struct Created {
    pub base: PathBuf,
    pub http: u16,
    pub password: String,
}

/// Arma un CATALINA_BASE nuevo en `base` a partir de una versión descargada en `home`.
/// `taken` son los puertos que ya usan otras instancias registradas.
pub async fn create_base(home: &Path, base: &Path, taken: &HashSet<u16>) -> Result<Created, String> {
    if base.exists() {
        return Err(format!("Ya existe {}.", base.display()));
    }
    let http = free_port(8080, taken).await.ok_or("No encontré un puerto HTTP libre desde el 8080.")?;
    let mut taken = taken.clone();
    taken.insert(http);
    let shutdown = free_port(8005, &taken).await.ok_or("No encontré un puerto de apagado libre desde el 8005.")?;

    let template = fs::read_to_string(home.join("conf").join("server.xml")).map_err(|e| format!("No pude leer server.xml: {e}"))?;
    let server_xml = adapt_server_xml(&template, http, shutdown)?;
    let password = random(32);

    let build = || -> std::io::Result<()> {
        copy_dir(&home.join("conf"), &base.join("conf"))?;
        for dir in ["logs", "temp", "work", "webapps"] {
            fs::create_dir_all(base.join(dir))?;
        }
        // El Manager hace falta para las sesiones; ROOT, para que la raíz responda algo.
        for app in ["manager", "ROOT"] {
            let from = home.join("webapps").join(app);
            if from.is_dir() {
                copy_dir(&from, &base.join("webapps").join(app))?;
            }
        }
        fs::write(base.join("conf").join("server.xml"), &server_xml)?;
        write_private(&base.join("conf").join("tomcat-users.xml"), &users_xml(&password))
    };
    if let Err(e) = build() {
        let _ = fs::remove_dir_all(base);
        return Err(format!("No pude crear la instancia: {e}"));
    }
    Ok(Created { base: base.to_path_buf(), http, password })
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())?;
    // mode() solo aplica al crear: si el archivo ya existía (copiado de conf/), se ajusta aparte.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Agrega (o renueva) el usuario del panel en el tomcat-users.xml de una instancia existente.
/// Respalda el archivo antes y escribe sobre el mismo, para conservar dueño y permisos.
/// Devuelve la clave nueva y dónde quedó el respaldo.
pub fn add_panel_user(inst: &Instance) -> Result<(String, PathBuf), String> {
    let path = inst.base_dir().join("conf").join("tomcat-users.xml");
    let text = fs::read_to_string(&path).map_err(|e| format!("No pude leer {}: {e}", path.display()))?;
    let password = random(32);
    let updated = with_panel_user(&text, &password)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let backup = path.with_file_name(format!("tomcat-users.xml.panel-{stamp}.bak"));
    fs::copy(&path, &backup).map_err(|e| format!("No pude respaldar tomcat-users.xml: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&backup, fs::Permissions::from_mode(0o600));
    }
    fs::write(&path, updated).map_err(|e| format!("No pude escribir {}: {e}. Revisa los permisos del usuario del panel.", path.display()))?;
    Ok((password, backup))
}

fn with_panel_user(text: &str, password: &str) -> Result<String, String> {
    let doc = roxmltree::Document::parse(text).map_err(|e| format!("tomcat-users.xml no es válido: {e}"))?;
    let root = doc.root_element();
    if !root.has_tag_name("tomcat-users") {
        return Err("tomcat-users.xml no tiene el formato esperado.".into());
    }
    let roles: HashSet<&str> = root.children().filter(|n| n.has_tag_name("role")).filter_map(|n| n.attribute("rolename")).collect();
    let line = format!("<user username=\"{PANEL_USER}\" password=\"{}\" roles=\"{PANEL_ROLES}\"/>", xml_escape(password));
    // Si ya existe el usuario del panel, se reemplaza su elemento completo.
    if let Some(user) = root.children().find(|n| n.has_tag_name("user") && n.attribute("username") == Some(PANEL_USER)) {
        let mut out = replace_ranges(text, vec![(user.range(), line)]);
        for role in ["manager-script", "manager-jmx"].into_iter().filter(|r| !roles.contains(r)) {
            out = insert_before_close(&out, &format!("<role rolename=\"{role}\"/>"))?;
        }
        return Ok(out);
    }
    let mut add = String::new();
    for role in ["manager-script", "manager-jmx"].into_iter().filter(|r| !roles.contains(r)) {
        add.push_str(&format!("  <role rolename=\"{role}\"/>\n"));
    }
    add.push_str(&format!("  <!-- Usuario del panel (tomcat-panel) para leer sesiones con el Manager. -->\n  {line}\n"));
    insert_before_close(text, &add)
}

fn insert_before_close(text: &str, add: &str) -> Result<String, String> {
    let at = text.rfind("</tomcat-users>").ok_or("tomcat-users.xml no tiene </tomcat-users>.")?;
    Ok(format!("{}{}\n{}", &text[..at], add.trim_end(), &text[at..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_de_java() {
        assert_eq!(parse_java_version("openjdk version \"17.0.2\" 2022-01-18"), Some(17));
        assert_eq!(parse_java_version("java version \"1.8.0_392\""), Some(8));
        assert_eq!(parse_java_version("openjdk version \"25\" 2025-09-16"), Some(25));
    }

    #[test]
    fn adapta_server_xml() {
        let t = r#"<?xml version="1.0"?>
<Server port="8005" shutdown="SHUTDOWN">
  <!-- <Connector port="8009" protocol="AJP/1.3"/> -->
  <Service name="Catalina"><Connector port="8080" protocol="HTTP/1.1" redirectPort="8443"/>
  <Engine name="Catalina"><Host name="localhost" appBase="webapps"/></Engine></Service></Server>"#;
        let out = adapt_server_xml(t, 8180, 8105).unwrap();
        let x = tomcat::parse_server_xml(&out, Path::new("/b")).unwrap();
        assert_eq!(x.shutdown, Some(8105));
        assert_eq!(x.connectors.iter().map(|c| c.port).collect::<Vec<_>>(), [8180]);
        assert!(out.contains("address=\"127.0.0.1\""));
        assert!(!out.contains("shutdown=\"SHUTDOWN\""));
        assert!(out.contains("<!-- <Connector port=\"8009\""));
    }

    #[test]
    fn agrega_usuario_del_panel() {
        let t = "<?xml version=\"1.0\"?>\n<tomcat-users>\n  <role rolename=\"manager-jmx\"/>\n  <user username=\"juan\" password=\"x\" roles=\"manager-gui\"/>\n</tomcat-users>\n";
        let out = with_panel_user(t, "abc").unwrap();
        let doc = roxmltree::Document::parse(&out).unwrap();
        let users: Vec<_> = doc.descendants().filter(|n| n.has_tag_name("user")).filter_map(|n| n.attribute("username")).collect();
        assert_eq!(users, ["juan", PANEL_USER]);
        assert_eq!(doc.descendants().filter(|n| n.attribute("rolename") == Some("manager-jmx")).count(), 1);
        assert!(out.contains("rolename=\"manager-script\""));
        // Repetirlo renueva la clave sin duplicar el usuario.
        let again = with_panel_user(&out, "nueva").unwrap();
        let doc = roxmltree::Document::parse(&again).unwrap();
        let panel: Vec<_> = doc.descendants().filter(|n| n.attribute("username") == Some(PANEL_USER)).collect();
        assert_eq!(panel.len(), 1);
        assert_eq!(panel[0].attribute("password"), Some("nueva"));
    }
}
