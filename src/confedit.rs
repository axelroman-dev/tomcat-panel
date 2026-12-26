//! Editor de los archivos de configuración de una instancia: `conf/`, los contextos de cada
//! app y `bin/setenv`. Cada guardado valida, respalda la versión anterior y conserva
//! codificación, fines de línea, dueño y permisos.

use crate::tomcat::{self, Instance};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Más grande que esto no es un archivo de configuración.
const MAX_SIZE: u64 = 2 * 1024 * 1024;
const KEEP_BACKUPS: usize = 30;
const EXTENSIONS: &[&str] = &["xml", "properties", "policy"];

#[cfg(unix)]
const SETENV: &str = "bin/setenv.sh";
#[cfg(windows)]
const SETENV: &str = "bin/setenv.bat";

#[derive(serde::Serialize)]
pub struct Entry {
    pub path: String,
    pub exists: bool,
    pub size: u64,
}

#[derive(serde::Serialize)]
pub struct Opened {
    pub path: String,
    pub text: String,
    pub exists: bool,
    /// Huella del contenido: si cambia en disco, no se guarda encima.
    pub version: String,
    pub encoding: &'static str,
    pub crlf: bool,
    pub writable: bool,
}

#[derive(Debug)]
pub struct Saved {
    pub version: String,
    pub backup: Option<String>,
    pub warnings: Vec<String>,
}

fn editable_name(name: &str) -> bool {
    !name.starts_with('.')
        && Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e))
}

fn files_in(dir: &Path) -> Vec<(String, u64)> {
    let mut out: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let meta = fs::metadata(e.path()).ok().filter(|m| m.is_file())?;
            let name = e.file_name().into_string().ok().filter(|n| editable_name(n))?;
            Some((name, meta.len()))
        })
        .collect();
    out.sort();
    out
}

fn subdirs(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    out.sort();
    out
}

/// Los archivos que se pueden abrir. Solo se abre una ruta que sale de aquí.
pub fn list(inst: &Instance) -> Vec<Entry> {
    let base = inst.base_dir();
    let conf = base.join("conf");
    let mut out: Vec<Entry> = files_in(&conf)
        .into_iter()
        .map(|(n, size)| Entry { path: format!("conf/{n}"), exists: true, size })
        .collect();
    // conf/Catalina/localhost/app.xml: el contexto de cada app.
    for engine in subdirs(&conf) {
        for host in subdirs(&conf.join(&engine)) {
            for (n, size) in files_in(&conf.join(&engine).join(&host)) {
                out.push(Entry { path: format!("conf/{engine}/{host}/{n}"), exists: true, size });
            }
        }
    }
    let setenv = fs::metadata(base.join(SETENV)).ok().filter(|m| m.is_file());
    out.push(Entry { path: SETENV.into(), exists: setenv.is_some(), size: setenv.map_or(0, |m| m.len()) });
    out
}

fn resolve(inst: &Instance, path: &str) -> Result<PathBuf, String> {
    if !list(inst).iter().any(|e| e.path == path) {
        return Err("Ese archivo no se puede editar desde el panel.".into());
    }
    Ok(inst.base_dir().join(path))
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn read_bytes(file: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("No pude leer {}: {e}", file.display())),
        Ok(m) if m.len() > MAX_SIZE => return Err("El archivo es demasiado grande para editarlo aquí.".into()),
        Ok(_) => {}
    }
    fs::read(file).map(Some).map_err(|e| format!("No pude leer {}: {e}", file.display()))
}

struct Decoded {
    text: String,
    encoding: &'static str,
    bom: bool,
    crlf: bool,
}

/// UTF-8 si lo es; si no, ISO-8859-1, que es lo que usan muchos `.properties` viejos.
fn decode(bytes: &[u8]) -> Decoded {
    let (bom, body) = match bytes.strip_prefix(b"\xEF\xBB\xBF") {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    let (text, encoding) = match std::str::from_utf8(body) {
        Ok(t) => (t.to_string(), "UTF-8"),
        Err(_) => (body.iter().map(|&b| b as char).collect(), "ISO-8859-1"),
    };
    let crlf = text.contains("\r\n");
    Decoded { text: text.replace("\r\n", "\n"), encoding, bom, crlf }
}

fn encode(text: &str, like: &Decoded) -> Result<Vec<u8>, String> {
    let text = text.replace("\r\n", "\n");
    let text = if like.crlf { text.replace('\n', "\r\n") } else { text };
    let mut out = if like.bom { b"\xEF\xBB\xBF".to_vec() } else { Vec::new() };
    if like.encoding == "UTF-8" {
        out.extend_from_slice(text.as_bytes());
    } else {
        for c in text.chars() {
            let n = c as u32;
            if n > 0xFF {
                return Err(format!("El archivo está en ISO-8859-1 y no admite el carácter «{c}». Escríbelo como \\u{n:04X}."));
            }
            out.push(n as u8);
        }
    }
    Ok(out)
}

fn writable(file: &Path) -> bool {
    match fs::metadata(file) {
        Ok(_) => fs::OpenOptions::new().write(true).open(file).is_ok(),
        // Un setenv que no existe: basta con poder escribir en bin/ (o crearla).
        Err(_) => {
            let dir = file.parent().unwrap();
            let target = if dir.exists() { dir } else { dir.parent().unwrap() };
            fs::metadata(target).is_ok_and(|m| !m.permissions().readonly())
        }
    }
}

pub fn open(inst: &Instance, path: &str) -> Result<Opened, String> {
    let file = resolve(inst, path)?;
    let bytes = read_bytes(&file)?;
    let exists = bytes.is_some();
    let bytes = bytes.unwrap_or_default();
    let d = decode(&bytes);
    Ok(Opened {
        path: path.into(),
        version: if exists { hash(&bytes) } else { String::new() },
        text: d.text,
        exists,
        encoding: d.encoding,
        crlf: d.crlf,
        writable: writable(&file),
    })
}

/// Comprueba el contenido. Devuelve avisos que no impiden guardar.
pub fn check(inst: &Instance, path: &str, text: &str) -> Result<Vec<String>, String> {
    let mut warnings = Vec::new();
    if path.ends_with(".xml") {
        let opts = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
        let doc = roxmltree::Document::parse_with_options(text, opts).map_err(xml_error)?;
        let root = doc.root_element().tag_name().name();
        if let Some(want) = expected_root(path) {
            if root != want {
                return Err(format!("El elemento principal de este archivo debe ser <{want}>, no <{root}>."));
            }
        }
        if path == "conf/server.xml" {
            warnings.extend(check_server(&doc)?);
            tomcat::parse_server_xml(text, &inst.base_dir())
                .map_err(|e| format!("El panel no podría leer este server.xml: {e}"))?;
        }
        if path == "conf/tomcat-users.xml" && !inst.manager_user.is_empty() {
            let still = doc.descendants().any(|n| {
                n.has_tag_name("user")
                    && n.attribute("username").or(n.attribute("name")) == Some(inst.manager_user.as_str())
            });
            if !still {
                return Err(format!(
                    "No quites el usuario {}: el panel lo usa para leer las sesiones. Si ya no quieres que el panel entre al Manager, borra su usuario en Ajustes → Acceso al Manager.",
                    inst.manager_user
                ));
            }
        }
    }
    Ok(warnings)
}

/// El error del XML en español y con la línea, para que el editor la señale.
fn xml_error(e: roxmltree::Error) -> String {
    use roxmltree::Error as E;
    let detail = match &e {
        E::UnclosedRootNode | E::UnexpectedEndOfStream => {
            return "El XML no es válido: falta cerrar alguna etiqueta antes del final del archivo.".into()
        }
        E::NoRootNode => return "El XML no es válido: el archivo no tiene ningún elemento.".into(),
        E::UnexpectedCloseTag(expected, actual, _) => format!("se esperaba </{expected}> y aparece </{actual}>"),
        E::UnknownToken(_) => "hay algo que no es una etiqueta válida, por ejemplo texto después del elemento principal".into(),
        E::InvalidAttributeValue(_) => "hay un < dentro del valor de un atributo; escríbelo como &lt;".into(),
        E::DuplicatedAttribute(name, _) => format!("el atributo {name} está repetido"),
        E::UnknownEntityReference(name, _) => format!("&{name}; no existe; para escribir & usa &amp;"),
        E::MalformedEntityReference(_) => "hay un & suelto; escríbelo como &amp;".into(),
        E::InvalidComment(_) => "un comentario no puede contener --".into(),
        E::UnexpectedDeclaration(_) => "la línea <?xml ...?> solo puede ir al principio del archivo".into(),
        E::InvalidChar(..) | E::InvalidChar2(..) | E::InvalidString(..) => {
            "falta una comilla, un = o un >, o sobra algún carácter".into()
        }
        _ => strip_pos(&e),
    };
    let pos = e.pos();
    format!("El XML no es válido (línea {}, columna {}): {detail}.", pos.row, pos.col)
}

fn strip_pos(e: &roxmltree::Error) -> String {
    let pos = e.pos();
    let text = e.to_string();
    text.strip_suffix(&format!(" at {}:{}", pos.row, pos.col)).unwrap_or(&text).to_string()
}

fn expected_root(path: &str) -> Option<&'static str> {
    Some(match path {
        "conf/server.xml" => "Server",
        "conf/tomcat-users.xml" => "tomcat-users",
        "conf/web.xml" => "web-app",
        "conf/context.xml" => "Context",
        p if p.matches('/').count() == 3 => "Context",
        _ => return None,
    })
}

/// Lo mínimo para que Tomcat arranque: un Service con su Engine, un Host y algún Connector.
fn check_server(doc: &roxmltree::Document) -> Result<Vec<String>, String> {
    let line = |n: roxmltree::Node| doc.text_pos_at(n.range().start).row;
    let services: Vec<_> = doc.root_element().children().filter(|n| n.has_tag_name("Service")).collect();
    if services.is_empty() {
        return Err("Falta <Service> dentro de <Server>: Tomcat no arrancaría.".into());
    }
    let mut ports = std::collections::HashMap::new();
    let mut http = false;
    for service in services {
        let engine = service.children().find(|n| n.has_tag_name("Engine")).ok_or(format!(
            "Al <Service> de la línea {} le falta su <Engine>: Tomcat no arrancaría.",
            line(service)
        ))?;
        let hosts: Vec<_> = engine.children().filter(|n| n.has_tag_name("Host")).collect();
        let default = engine.attribute("defaultHost").unwrap_or("");
        if !hosts.iter().any(|h| h.attribute("name") == Some(default)) {
            return Err(format!(
                "El <Engine> de la línea {} pide defaultHost=\"{default}\", pero no hay un <Host> con ese nombre.",
                line(engine)
            ));
        }
        let connectors: Vec<_> = service.children().filter(|n| n.has_tag_name("Connector")).collect();
        if connectors.is_empty() {
            return Err(format!("El <Service> de la línea {} no tiene ningún <Connector>.", line(service)));
        }
        for c in connectors {
            let raw = c.attribute("port").unwrap_or("");
            if raw.contains("${") {
                continue;
            }
            let port: u16 = raw.trim().parse().map_err(|_| {
                format!("El <Connector> de la línea {} tiene un puerto no válido: \"{raw}\".", line(c))
            })?;
            if let Some(other) = ports.insert(port, line(c)) {
                return Err(format!("El puerto {port} está repetido en las líneas {other} y {}.", line(c)));
            }
            http |= !c.attribute("protocol").unwrap_or("HTTP/1.1").to_ascii_lowercase().contains("ajp");
        }
    }
    let mut warnings = Vec::new();
    if !http {
        warnings.push("No queda ningún conector HTTP: el panel no podrá comprobar que Tomcat responda.".into());
    }
    Ok(warnings)
}

fn backups_dir(inst: &Instance, path: &str) -> PathBuf {
    // Junto a los respaldos de las apps. Ninguna app puede llamarse ".conf".
    inst.base_dir().join("panel-backups").join(".conf").join(path)
}

fn valid_stamp(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '-')
}

pub fn backups(inst: &Instance, path: &str) -> Result<Vec<(String, u64)>, String> {
    resolve(inst, path)?;
    let mut all: Vec<(String, u64)> = fs::read_dir(backups_dir(inst, path))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok().filter(|n| valid_stamp(n))?;
            Some((name, e.metadata().ok()?.len()))
        })
        .collect();
    all.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(all)
}

pub fn read_backup(inst: &Instance, path: &str, stamp: &str) -> Result<String, String> {
    resolve(inst, path)?;
    if !valid_stamp(stamp) {
        return Err("Respaldo no válido.".into());
    }
    let bytes = read_bytes(&backups_dir(inst, path).join(stamp))?.ok_or("Ese respaldo ya no existe.")?;
    Ok(decode(&bytes).text)
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}

fn write_backup(inst: &Instance, path: &str, bytes: &[u8]) -> Result<String, String> {
    let dir = backups_dir(inst, path);
    private_dir(&dir).map_err(|e| format!("No pude crear la carpeta de respaldos {}: {e}", dir.display()))?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(dir.join(&stamp))
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|e| format!("No pude guardar el respaldo: {e}"))?;
    if let Ok(list) = backups(inst, path) {
        for (old, _) in list.into_iter().skip(KEEP_BACKUPS) {
            let _ = fs::remove_file(dir.join(old));
        }
    }
    Ok(stamp)
}

/// Guarda si el archivo no cambió desde que se abrió (`version`).
pub fn save(inst: &Instance, path: &str, text: &str, version: &str) -> Result<Saved, String> {
    let file = resolve(inst, path)?;
    let before = read_bytes(&file)?;
    let now = before.as_deref().map(hash).unwrap_or_default();
    if now != version {
        return Err("CONFLICT".into());
    }
    let warnings = check(inst, path, text)?;
    let like = match &before {
        Some(b) => decode(b),
        None => Decoded { text: String::new(), encoding: "UTF-8", bom: false, crlf: cfg!(windows) },
    };
    let bytes = encode(text, &like)?;
    if before.as_deref() == Some(&bytes[..]) {
        return Ok(Saved { version: now, backup: None, warnings });
    }
    let backup = match &before {
        Some(b) => Some(write_backup(inst, path, b)?),
        None => None,
    };
    // Se escribe sobre el mismo archivo para que conserve dueño y permisos.
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("No pude crear {}: {e}", dir.display()))?;
    }
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&file)
        .and_then(|mut f| f.write_all(&bytes))
        .map_err(|e| format!("No pude escribir {}: {e}. Revisa los permisos del usuario del panel.", file.display()))?;
    Ok(Saved { version: hash(&bytes), backup, warnings })
}

/// Qué pasa después de guardar, para decírselo a quien edita.
pub fn effect(path: &str) -> &'static str {
    match path {
        "conf/web.xml" => "Tomcat vigila este archivo: si está encendido, recargará todas las apps en unos segundos.",
        "conf/tomcat-users.xml" => "Tomcat vuelve a leer los usuarios en unos segundos, sin reiniciar.",
        p if p.starts_with("conf/") && p.matches('/').count() == 3 => {
            "Tomcat vigila este archivo: si está encendido, recargará esa app en unos segundos."
        }
        _ => "Reinicia Tomcat para aplicar el cambio.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conserva_codificacion_y_fines_de_linea() {
        let original = b"a=\xe9\r\nb=2\r\n";
        let d = decode(original);
        assert_eq!(d.encoding, "ISO-8859-1");
        assert!(d.crlf);
        assert_eq!(d.text, "a=é\nb=2\n");
        assert_eq!(encode(&d.text, &d).unwrap(), original);
        assert!(encode("a=€\n", &d).unwrap_err().contains("\\u20AC"));

        let utf = "\u{feff}<a>ñ</a>\n".as_bytes();
        let d = decode(utf);
        assert_eq!((d.encoding, d.bom, d.crlf), ("UTF-8", true, false));
        assert_eq!(encode(&d.text, &d).unwrap(), utf);
    }

    fn instance(dir: &Path) -> Instance {
        Instance { home: dir.display().to_string(), manager_user: "tomcat-panel".into(), ..Default::default() }
    }

    #[test]
    fn guarda_valida_y_respalda() {
        let dir = std::env::temp_dir().join(format!("tp-conf-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("conf/Catalina/localhost")).unwrap();
        let users = "<tomcat-users>\n  <user username=\"tomcat-panel\" password=\"x\" roles=\"manager-jmx\"/>\n</tomcat-users>\n";
        fs::write(dir.join("conf/tomcat-users.xml"), users).unwrap();
        fs::write(dir.join("conf/tomcat-users.xml.panel-1.bak"), users).unwrap();
        fs::write(dir.join("conf/Catalina/localhost/demo.xml"), "<Context/>").unwrap();
        fs::write(dir.join("conf/keystore.jks"), "x").unwrap();
        let inst = instance(&dir);

        let paths: Vec<_> = list(&inst).into_iter().map(|e| e.path).collect();
        assert_eq!(paths, ["conf/tomcat-users.xml", "conf/Catalina/localhost/demo.xml", SETENV]);
        assert!(open(&inst, "conf/keystore.jks").is_err());
        assert!(open(&inst, "conf/../../etc/passwd").is_err());

        let o = open(&inst, "conf/tomcat-users.xml").unwrap();
        assert!(o.writable);
        let err = save(&inst, &o.path, "<tomcat-users>\n<user a=1/>\n</tomcat-users>", &o.version).unwrap_err();
        assert!(err.contains("línea 2"), "{err}");

        assert!(save(&inst, &o.path, "<tomcat-users/>\n", &o.version).unwrap_err().contains("tomcat-panel"));
        let s = save(&inst, &o.path, "<tomcat-users>\n  <user username=\"tomcat-panel\" password=\"y\" roles=\"manager-jmx\"/>\n</tomcat-users>\n", &o.version).unwrap();
        assert!(s.warnings.is_empty());
        assert_eq!(read_backup(&inst, &o.path, s.backup.as_deref().unwrap()).unwrap(), users);
        // Con la versión vieja ya no se puede guardar encima.
        assert_eq!(save(&inst, &o.path, users, &o.version).unwrap_err(), "CONFLICT");

        let ok = r#"<Server port="8005"><Service name="C"><Connector port="8080"/><Engine name="C" defaultHost="localhost"><Host name="localhost"/></Engine></Service></Server>"#;
        assert!(check(&inst, "conf/server.xml", ok).unwrap().is_empty());
        let no_service = r#"<Server port="8005"><Servicio/></Server>"#;
        assert!(check(&inst, "conf/server.xml", no_service).unwrap_err().contains("<Service>"));
        let twice = ok.replace(r#"<Connector port="8080"/>"#, "<Connector port=\"8080\"/>\n<Connector port=\"8080\"/>");
        assert!(check(&inst, "conf/server.xml", &twice).unwrap_err().contains("repetido"));
        assert!(check(&inst, "conf/server.xml", &ok.replace("defaultHost=\"localhost\"", "defaultHost=\"otro\"")).is_err());
        assert!(check(&inst, "conf/context.xml", "<Server/>").unwrap_err().contains("<Context>"));

        // setenv no existe: se crea.
        let e = open(&inst, SETENV).unwrap();
        assert!(!e.exists && e.version.is_empty());
        let s = save(&inst, SETENV, "JAVA_OPTS=-Xmx1g\n", "").unwrap();
        assert!(s.backup.is_none());
        assert!(dir.join(SETENV).is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let b = backups_dir(&inst, "conf/tomcat-users.xml");
            assert_eq!(fs::metadata(&b).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
