//! Parches: archivos sueltos subidos a la carpeta expandida de una app (una clase, una JSP,
//! un .properties), sin desplegar un WAR entero. Antes de reemplazar un archivo se guarda una
//! copia en panel-backups/.patches/<app>/<marca>/, con la misma ruta relativa.

use crate::tomcat::Instance;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(serde::Serialize)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub modified: Option<u64>,
}

/// Una ruta relativa dentro de la app: partes separadas por "/", sin "..", sin unidades ni
/// caracteres que Windows no acepta. "" es la raíz de la app.
pub fn clean(rel: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    for p in rel.split('/').filter(|p| !p.is_empty()) {
        let bad = p == "." || p == ".." || p.len() > 255 || p.ends_with('.') || p.ends_with(' ')
            || p.chars().any(|c| c.is_control() || "\\:*?\"<>|".contains(c));
        if bad {
            return Err(format!("La ruta {rel} no es válida."));
        }
        parts.push(p.to_string());
    }
    Ok(parts)
}

/// La carpeta expandida de la app. Sin ella no hay dónde poner un parche.
pub fn app_dir(inst: &Instance, app: &str) -> Result<PathBuf, String> {
    let dir = inst.server_xml()?.app_base.join(app);
    if !dir.is_dir() {
        return Err(format!("{app} no tiene carpeta expandida en webapps: los parches van dentro de esa carpeta. Si Tomcat no descomprime los WAR (unpackWARs=\"false\"), despliega un WAR nuevo."));
    }
    Ok(dir)
}

fn join(base: &Path, parts: &[String]) -> PathBuf {
    parts.iter().fold(base.to_path_buf(), |p, s| p.join(s))
}

/// Comprueba que la ruta, ya resuelta (con enlaces simbólicos), siga dentro de la app.
fn inside(root: &Path, path: &Path) -> Result<(), String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let mut probe = path.to_path_buf();
    // La parte que todavía no existe no puede salir de la app: se mira la que existe.
    while !probe.exists() {
        if !probe.pop() {
            break;
        }
    }
    let real = probe.canonicalize().map_err(|e| e.to_string())?;
    if real.starts_with(&root) { Ok(()) } else { Err("Esa ruta sale de la carpeta de la app.".into()) }
}

pub fn list(inst: &Instance, app: &str, rel: &str) -> Result<Vec<Entry>, String> {
    let root = app_dir(inst, app)?;
    let dir = join(&root, &clean(rel)?);
    inside(&root, &dir)?;
    let read = fs::read_dir(&dir).map_err(|e| format!("No pude leer la carpeta: {e}"))?;
    let mut out: Vec<Entry> = read
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some(Entry {
                name: e.file_name().into_string().ok()?,
                dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified: meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()),
            })
        })
        .collect();
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

#[derive(serde::Serialize)]
pub struct Hit {
    /// Ruta relativa a la app, con "/".
    pub path: String,
    pub dir: bool,
    pub size: u64,
    pub modified: Option<u64>,
    /// Al buscar en el contenido: (número de línea, texto de la línea) de las primeras coincidencias.
    pub lines: Vec<(usize, String)>,
}

pub struct Found {
    pub hits: Vec<Hit>,
    /// Se cortó la búsqueda: hay más resultados o la app es muy grande.
    pub truncated: bool,
}

const MAX_HITS: usize = 300;
const MAX_ENTRIES: usize = 100_000;
const LINES_PER_FILE: usize = 3;

/// Extensiones que no son texto: no se busca dentro de ellas.
fn binary_name(name: &str) -> bool {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(ext.as_str(), "class" | "jar" | "war" | "zip" | "gz" | "png" | "jpg" | "jpeg" | "gif" | "ico" | "webp" | "pdf"
        | "woff" | "woff2" | "ttf" | "eot" | "otf" | "mp3" | "mp4" | "exe" | "dll" | "so" | "jasper")
}

/// Busca en toda la app: por nombre (sin distinguir mayúsculas) y, con `content`, también
/// dentro de los archivos de texto de hasta 2 MB.
pub fn search(inst: &Instance, app: &str, query: &str, content: bool) -> Result<Found, String> {
    let q = query.trim().to_lowercase();
    if q.chars().count() < 2 {
        return Err("Escribe al menos 2 letras para buscar.".into());
    }
    let root = app_dir(inst, app)?;
    let mut hits = Vec::new();
    let (mut seen, mut truncated) = (0usize, false);
    let mut stack = vec![(root.clone(), String::new())];
    'walk: while let Some((dir, prefix)) = stack.pop() {
        let mut entries: Vec<_> = fs::read_dir(&dir).into_iter().flatten().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            seen += 1;
            if seen > MAX_ENTRIES || hits.len() >= MAX_HITS {
                truncated = true;
                break 'walk;
            }
            let Ok(name) = e.file_name().into_string() else { continue };
            // Un enlace simbólico podría salir de la app o dar vueltas: no se sigue.
            let Ok(meta) = fs::symlink_metadata(e.path()) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            let by_name = name.to_lowercase().contains(&q);
            let mut lines = Vec::new();
            if content && meta.is_file() && meta.len() <= MAX_EDIT && !binary_name(&name) {
                if let Ok(text) = fs::read_to_string(e.path()) {
                    for (n, line) in text.lines().enumerate() {
                        if line.to_lowercase().contains(&q) {
                            lines.push((n + 1, line.trim().chars().take(200).collect()));
                            if lines.len() >= LINES_PER_FILE {
                                break;
                            }
                        }
                    }
                }
            }
            if by_name || !lines.is_empty() {
                hits.push(Hit {
                    path: rel.clone(),
                    dir: meta.is_dir(),
                    size: if meta.is_dir() { 0 } else { meta.len() },
                    modified: meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()),
                    lines,
                });
            }
            if meta.is_dir() {
                stack.push((e.path(), rel));
            }
        }
    }
    hits.sort_by_key(|h| h.path.to_lowercase());
    Ok(Found { hits, truncated })
}

/// Lo más grande que se abre en el editor.
const MAX_EDIT: u64 = 2 * 1024 * 1024;

pub fn version(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Un archivo de texto de la app, para el editor, con su versión (el hash de su contenido).
pub fn read(inst: &Instance, app: &str, rel: &str) -> Result<(String, String), String> {
    let root = app_dir(inst, app)?;
    let parts = clean(rel)?;
    let file = join(&root, &parts);
    inside(&root, &file)?;
    let meta = fs::metadata(&file).map_err(|e| format!("No pude abrir {rel}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{rel} no es un archivo."));
    }
    if meta.len() > MAX_EDIT {
        return Err(format!("{rel} pesa más de 2 MB: edítalo en tu equipo y súbelo."));
    }
    let bytes = fs::read(&file).map_err(|e| format!("No pude leer {rel}: {e}"))?;
    let v = version(&bytes);
    let text = String::from_utf8(bytes).map_err(|_| format!("{rel} no es texto UTF-8: edítalo en tu equipo y súbelo."))?;
    Ok((text, v))
}

/// Cuántas subidas, ediciones o borrados con respaldo se guardan por app.
const KEEP: usize = 50;

/// Donde van los respaldos de los archivos de una app.
pub fn backups_root(inst: &Instance, app: &str) -> PathBuf {
    inst.base_dir().join("panel-backups").join(".patches").join(app)
}

fn valid_stamp(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '-')
}

fn stamps(inst: &Instance, app: &str) -> Vec<String> {
    let mut all: Vec<String> = fs::read_dir(backups_root(inst, app)).into_iter().flatten().flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| valid_stamp(n))
        .collect();
    all.sort_by(|a, b| b.cmp(a));
    all
}

/// Borra los respaldos más viejos, dejando los últimos KEEP.
fn prune(inst: &Instance, app: &str) {
    for old in stamps(inst, app).into_iter().skip(KEEP) {
        let _ = fs::remove_dir_all(backups_root(inst, app).join(old));
    }
}

#[derive(serde::Serialize)]
pub struct BackupFile {
    pub path: String,
    pub size: u64,
    /// Si el archivo sigue en la app (si no, se borró o se movió).
    pub exists: bool,
}

#[derive(serde::Serialize)]
pub struct Backup {
    pub stamp: String,
    pub files: Vec<BackupFile>,
}

fn files_under(dir: &Path, prefix: &str, out: &mut Vec<(String, u64)>) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        match e.metadata() {
            Ok(m) if m.is_dir() => files_under(&e.path(), &rel, out),
            Ok(m) => out.push((rel, m.len())),
            Err(_) => {}
        }
    }
}

/// Los respaldos de los archivos de una app, del más nuevo al más viejo.
pub fn backups(inst: &Instance, app: &str) -> Result<Vec<Backup>, String> {
    let root = app_dir(inst, app).ok();
    Ok(stamps(inst, app)
        .into_iter()
        .map(|stamp| {
            let mut found = Vec::new();
            files_under(&backups_root(inst, app).join(&stamp), "", &mut found);
            found.sort();
            let files = found.into_iter().map(|(path, size)| BackupFile {
                exists: root.as_ref().is_some_and(|r| r.join(&path).is_file()),
                path,
                size,
            }).collect();
            Backup { stamp, files }
        })
        .collect())
}

/// Devuelve a la app los archivos del respaldo `from` (todos, o solo `only`). Lo que hay
/// ahora en la app se respalda antes en `stamp`, así restaurar también se puede deshacer.
pub fn restore(inst: &Instance, app: &str, from: &str, only: Option<&str>, stamp: &str) -> Result<Vec<String>, String> {
    if !valid_stamp(from) || from == stamp {
        return Err("Respaldo no válido.".into());
    }
    check_stamp(stamp)?;
    app_dir(inst, app)?;
    let source = backups_root(inst, app).join(from);
    if !source.is_dir() {
        return Err("Ese respaldo ya no existe.".into());
    }
    let mut files = Vec::new();
    files_under(&source, "", &mut files);
    if let Some(p) = only {
        let want = clean(p)?.join("/");
        files.retain(|(f, _)| *f == want);
        if files.is_empty() {
            return Err(format!("{want} no está en ese respaldo."));
        }
    }
    // Todo se lee antes de escribir: el respaldo nuevo puede hacer que se limpie este, si es el más viejo.
    let mut loaded = Vec::new();
    for (rel, _) in files {
        let bytes = fs::read(join(&source, &clean(&rel)?)).map_err(|e| format!("No pude leer {rel} del respaldo: {e}"))?;
        loaded.push((rel, bytes));
    }
    let mut done = Vec::new();
    for (rel, bytes) in loaded {
        write(inst, app, &rel, &bytes, stamp, None).map_err(|e| if done.is_empty() { e } else { format!("{e} Ya se restauraron: {}.", done.join(", ")) })?;
        done.push(rel);
    }
    Ok(done)
}

/// Copia el archivo al respaldo de la subida o edición `stamp`.
fn backup(inst: &Instance, app: &str, parts: &[String], file: &Path, stamp: &str) -> Result<(), String> {
    let copy = join(&backups_root(inst, app).join(stamp), parts);
    if let Some(parent) = copy.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("No pude crear el respaldo: {e}"))?;
    }
    fs::copy(file, &copy).map_err(|e| format!("No pude respaldar {}: {e}", parts.join("/")))?;
    prune(inst, app);
    Ok(())
}

fn check_stamp(stamp: &str) -> Result<(), String> {
    if !valid_stamp(stamp) {
        return Err("Marca de respaldo no válida.".into());
    }
    Ok(())
}

/// Borra un archivo de la app, con una copia en el respaldo `stamp`.
pub fn delete(inst: &Instance, app: &str, rel: &str, stamp: &str) -> Result<String, String> {
    check_stamp(stamp)?;
    let root = app_dir(inst, app)?;
    let parts = clean(rel)?;
    let file = join(&root, &parts);
    inside(&root, &file)?;
    if parts.is_empty() || !file.is_file() {
        return Err(format!("{rel} no es un archivo de la app."));
    }
    backup(inst, app, &parts, &file, stamp)?;
    fs::remove_file(&file).map_err(|e| format!("No pude borrar {rel}: {e}. Si Tomcat lo tiene abierto (un .jar en Windows), detén la app y vuelve a intentarlo."))?;
    Ok(parts.join("/"))
}

pub struct Written {
    /// Ruta relativa a la app, con "/".
    pub path: String,
    /// Marca del respaldo, si había un archivo que se reemplazó.
    pub backup: Option<String>,
}

/// Escribe el archivo en la app. Si ya existía, primero lo copia al respaldo `stamp`, que
/// comparten todos los archivos de una misma subida. Con `expected` (al guardar desde el
/// editor), solo escribe si el archivo sigue igual que cuando se abrió: si no, "CONFLICT".
pub fn write(inst: &Instance, app: &str, rel: &str, bytes: &[u8], stamp: &str, expected: Option<&str>) -> Result<Written, String> {
    check_stamp(stamp)?;
    let root = app_dir(inst, app)?;
    let parts = clean(rel)?;
    if parts.is_empty() {
        return Err("Falta el nombre del archivo.".into());
    }
    let target = join(&root, &parts);
    inside(&root, &target)?;
    if target.is_dir() {
        return Err(format!("{} es una carpeta.", parts.join("/")));
    }
    if let Some(v) = expected {
        let now = fs::read(&target).map(|b| version(&b)).unwrap_or_default();
        if now != v {
            return Err("CONFLICT".into());
        }
    }
    let mut saved = None;
    if target.is_file() {
        backup(inst, app, &parts, &target, stamp)?;
        saved = Some(stamp.to_string());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("No pude crear la carpeta: {e}"))?;
    }
    // Primero a un temporal en la misma carpeta y luego se renombra: Tomcat nunca lee medio archivo.
    let temp = target.with_file_name(format!(".{}.panel-tmp", parts.last().unwrap()));
    fs::write(&temp, bytes).map_err(|e| format!("No pude escribir {}: {e}", parts.join("/")))?;
    if let Err(e) = replace(&temp, &target) {
        let _ = fs::remove_file(&temp);
        return Err(format!("No pude reemplazar {}: {e}. Si Tomcat lo tiene abierto (un .jar en Windows), detén la app y vuelve a subirlo.", parts.join("/")));
    }
    Ok(Written { path: parts.join("/"), backup: saved })
}

fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    match fs::rename(from, to) {
        // En Windows, rename no pisa un archivo que existe en todas las versiones.
        Err(_) if to.is_file() => {
            fs::remove_file(to)?;
            fs::rename(from, to)
        }
        r => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buscar_en_la_app() {
        let base = std::env::temp_dir().join(format!("patch-search-{}", std::process::id()));
        let app = base.join("webapps").join("demo");
        fs::create_dir_all(app.join("WEB-INF/classes")).unwrap();
        fs::create_dir_all(base.join("conf")).unwrap();
        fs::write(base.join("conf/server.xml"), r#"<Server port="8005"><Service name="C"><Connector port="8080"/><Engine name="C" defaultHost="localhost"><Host name="localhost" appBase="webapps"/></Engine></Service></Server>"#).unwrap();
        fs::write(app.join("index.jsp"), "<h1>Hola</h1>\n<p>${usuario.nombre}</p>\n").unwrap();
        fs::write(app.join("WEB-INF/classes/Usuario.class"), "usuario binario").unwrap();
        fs::write(app.join("WEB-INF/web.xml"), "<web-app/>").unwrap();
        let inst = Instance { home: base.display().to_string(), ..serde_json::from_str(r#"{"name":"t","home":""}"#).unwrap() };
        let by_name: Vec<String> = search(&inst, "demo", "usuario", false).unwrap().hits.into_iter().map(|h| h.path).collect();
        assert_eq!(by_name, ["WEB-INF/classes/Usuario.class"]);
        let found = search(&inst, "demo", "USUARIO", true).unwrap().hits;
        let paths: Vec<&str> = found.iter().map(|h| h.path.as_str()).collect();
        // Dentro del .class no se busca; en la JSP sí, con el número de línea.
        assert_eq!(paths, ["index.jsp", "WEB-INF/classes/Usuario.class"]);
        assert_eq!(found[0].lines, [(2, "<p>${usuario.nombre}</p>".to_string())]);
        assert!(search(&inst, "demo", "a", false).is_err());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn rutas_de_parches() {
        assert_eq!(clean("WEB-INF/classes/App.class").unwrap(), ["WEB-INF", "classes", "App.class"]);
        assert_eq!(clean("").unwrap(), Vec::<String>::new());
        assert_eq!(clean("/css//site.css").unwrap(), ["css", "site.css"]);
        for bad in ["../x", "a/../b", "C:/x", "a\\b", "a/.", "nul.", "a/b?"] {
            assert!(clean(bad).is_err(), "{bad}");
        }
    }
}
