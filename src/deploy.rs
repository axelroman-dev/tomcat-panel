//! Revisión de WAR, despliegue con respaldo y restauración.

use crate::{
    sessions,
    tomcat::{self, Health, Instance, ServerXml},
    Reporter,
};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

/// Respaldos por app si la instancia no dice otra cosa.
pub const KEEP_BACKUPS: usize = 5;
const MANUAL: &str = "Respaldo manual";
const KEEP_HISTORY: usize = 200;

/// Qué se despliega: lo que se sabe del WAR.
#[derive(Clone, Default, Serialize, serde::Deserialize)]
pub struct WarInfo {
    pub file: String,
    /// Versión que declara el WAR (pom.properties o MANIFEST.MF), si declara alguna.
    pub version: Option<String>,
    /// Comienzo del SHA-256: distingue dos WAR con el mismo nombre.
    pub sha: String,
    pub size: u64,
}

/// Una línea del historial de despliegues de una app.
#[derive(Clone, Serialize, serde::Deserialize)]
pub struct Entry {
    /// Marca de tiempo; también identifica la versión en los respaldos.
    pub id: String,
    pub action: String,
    #[serde(flatten)]
    pub war: WarInfo,
    /// "sin reiniciar", "reiniciando Tomcat" o "con Tomcat detenido".
    pub mode: String,
    pub result: String,
    pub detail: String,
    /// Quién lo hizo (usuario del panel).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
}

fn history_path(inst: &Instance, app: &str) -> PathBuf {
    inst.base_dir().join("panel-backups").join(".deploys").join(format!("{app}.jsonl"))
}

/// Historial de una app, del más nuevo al más viejo.
pub fn history(inst: &Instance, app: &str) -> Vec<Entry> {
    let text = fs::read_to_string(history_path(inst, app)).unwrap_or_default();
    let mut all: Vec<Entry> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    all.reverse();
    all
}

pub fn record(inst: &Instance, app: &str, entry: &Entry) {
    let path = history_path(inst, app);
    let mut all: Vec<Entry> = history(inst, app);
    all.reverse();
    all.push(entry.clone());
    let start = all.len().saturating_sub(KEEP_HISTORY);
    let text: String = all[start..].iter().filter_map(|e| serde_json::to_string(e).ok()).map(|l| l + "\n").collect();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(&path, text);
}

/// La versión que está instalada: el último despliegue o restauración que salió bien.
pub fn current(inst: &Instance, app: &str) -> Option<Entry> {
    for e in history(inst, app) {
        if e.action == "Quitar" {
            return None;
        }
        // Un respaldo manual no cambia lo instalado.
        if e.result != "error" && e.action != MANUAL {
            return Some(e);
        }
    }
    None
}

/// Cada respaldo guarda qué versión contiene, para mostrarla y para el historial.
fn write_version(inst: &Instance, app: &str, backup: &Path) {
    if let Some(e) = current(inst, app) {
        if let Ok(text) = serde_json::to_string(&e) {
            let _ = fs::write(backup.join("version.json"), text);
        }
    }
}

fn read_version(inst: &Instance, app: &str, stamp: &str) -> Option<Entry> {
    let text = fs::read_to_string(backups_dir(inst, app).join(stamp).join("version.json")).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn backup_info(inst: &Instance, app: &str, stamp: &str) -> Option<WarInfo> {
    read_version(inst, app, stamp).map(|e| e.war)
}

#[derive(Serialize)]
pub struct App {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
    pub modified: Option<u64>,
    pub backups: Vec<String>,
    /// No se reemplaza, restaura, reinicia, detiene ni quita: es de Tomcat o la protegieron.
    pub protected: bool,
    /// Protegida a pedido (no es de Tomcat): un admin le puede quitar la protección.
    pub user_protected: bool,
    /// Quitada desde el panel: solo quedan sus respaldos.
    pub removed: bool,
    /// Por qué cambiarla obliga a reiniciar Tomcat. None: se recarga sola.
    pub restart: Option<String>,
    /// Lo que se sabe de la versión instalada, según el historial.
    pub current: Option<WarInfo>,
    /// Qué versión guarda cada respaldo.
    pub versions: std::collections::HashMap<String, WarInfo>,
    /// Lo que ocupa cada respaldo, por marca.
    pub sizes: std::collections::HashMap<String, u64>,
    /// Estado según el Manager ("running", "stopped"); lo completa quien tenga acceso.
    pub state: Option<String>,
}

/// El Manager lo usa el panel para leer sesiones; reemplazarlo lo dejaría sin acceso.
const BUILTIN: &[&str] = &["manager", "host-manager"];

pub fn builtin(app: &str) -> bool {
    BUILTIN.contains(&app)
}

/// Las apps de Tomcat que usa el panel: no se tocan en ninguna instancia.
pub fn check_builtin(app: &str) -> Result<(), String> {
    if builtin(app) {
        return Err(format!("{app} es una app de Tomcat que usa el panel: no se puede reemplazar desde aquí."));
    }
    Ok(())
}

/// Protegida a pedido en esta instancia: nadie la reemplaza, restaura, reinicia, detiene ni
/// quita hasta que un admin le quite la protección. Tampoco un token de CI/CD.
pub fn user_protected(inst: &Instance, app: &str) -> bool {
    inst.protected_apps.iter().any(|a| a == app)
}

pub fn check_not_protected(inst: &Instance, app: &str) -> Result<(), String> {
    check_builtin(app)?;
    if user_protected(inst, app) {
        return Err(format!("{app} está protegida en {}: un admin tiene que quitarle la protección (menú Más de la app) para cambiarla.", inst.name));
    }
    Ok(())
}

pub fn valid_app(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-#".contains(c))
}

fn valid_stamp(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '-')
}

fn backups_dir(inst: &Instance, app: &str) -> PathBuf {
    // Dentro de CATALINA_BASE: al estar en el mismo disco, mover es inmediato.
    inst.base_dir().join("panel-backups").join(app)
}

/// Cuántos respaldos se guardan por app en esta instancia.
pub fn keep(inst: &Instance) -> usize {
    inst.keep_backups.map_or(KEEP_BACKUPS, |n| n.max(1) as usize)
}

/// Lo que ocupa una carpeta, con todo lo que tiene adentro.
fn dir_size(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::read_dir(path).into_iter().flatten().flatten().map(|e| dir_size(&e.path())).sum(),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

/// Cada respaldo de una app con lo que ocupa, del más nuevo al más viejo.
pub fn backup_sizes(inst: &Instance, app: &str) -> Vec<(String, u64)> {
    list_backups(inst, app).into_iter().map(|s| (s.clone(), dir_size(&backups_dir(inst, app).join(&s)))).collect()
}

/// Respaldos por app de la instancia: (app, cantidad, bytes).
pub fn backup_usage(inst: &Instance) -> Vec<(String, usize, u64)> {
    let root = inst.base_dir().join("panel-backups");
    let mut out: Vec<(String, usize, u64)> = fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| valid_app(n))
        .map(|n| {
            let sizes = backup_sizes(inst, &n);
            (n, sizes.len(), sizes.iter().map(|s| s.1).sum())
        })
        .filter(|r| r.1 > 0)
        .collect();
    out.sort_by_key(|r| std::cmp::Reverse(r.2));
    out
}

/// Borra los respaldos que pasan del límite. Devuelve cuántos borró y cuánto liberó.
pub fn prune(inst: &Instance, app: &str) -> (usize, u64) {
    let (mut count, mut bytes) = (0, 0);
    for old in list_backups(inst, app).into_iter().skip(keep(inst)) {
        let dir = backups_dir(inst, app).join(&old);
        let size = dir_size(&dir);
        if fs::remove_dir_all(&dir).is_ok() {
            count += 1;
            bytes += size;
        }
    }
    (count, bytes)
}

/// Borra un respaldo. Si era el último de una app quitada, la app sale de la lista.
pub fn delete_backup(inst: &Instance, app: &str, stamp: &str) -> Result<u64, String> {
    if !valid_stamp(stamp) {
        return Err("Respaldo no válido.".into());
    }
    let dir = backups_dir(inst, app).join(stamp);
    if !dir.is_dir() {
        return Err("Ese respaldo ya no existe.".into());
    }
    let size = dir_size(&dir);
    fs::remove_dir_all(&dir).map_err(|e| format!("No pude borrar el respaldo: {e}"))?;
    Ok(size)
}

/// Copia la versión instalada a un respaldo nuevo, sin tocar la app. Devuelve su marca.
pub fn backup_now(inst: &Instance, app: &str) -> Result<String, String> {
    let app_base = inst.server_xml()?.app_base;
    let (war, dir) = (app_base.join(format!("{app}.war")), app_base.join(app));
    if !war.is_file() && !dir.is_dir() {
        return Err(format!("La app {app} no está instalada: no hay nada que respaldar."));
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    let backup = backups_dir(inst, app).join(&stamp);
    fs::create_dir_all(&backup).map_err(|e| format!("No pude crear el respaldo: {e}"))?;
    // Lo que el panel sabe de la versión instalada; si no la desplegó él, se lee del WAR.
    let known = current(inst, app).or_else(|| {
        let (_, info) = describe_war(&war, &format!("{app}.war"), None).ok()?;
        Some(Entry { id: stamp.clone(), action: "Encontrada".into(), war: info, mode: String::new(), result: "ok".into(), detail: String::new(), user: String::new() })
    });
    if let Some(text) = known.as_ref().and_then(|e| serde_json::to_string(e).ok()) {
        let _ = fs::write(backup.join("version.json"), text);
    }
    // Con el WAR alcanza: Tomcat vuelve a armar la carpeta al restaurarlo.
    let copied = if war.is_file() {
        fs::copy(&war, backup.join(format!("{app}.war"))).map(|_| ())
    } else {
        copy_dir(&dir, &backup.join(app))
    };
    if let Err(e) = copied {
        let _ = fs::remove_dir_all(&backup);
        return Err(format!("No pude copiar la app al respaldo: {e}"));
    }
    prune(inst, app);
    let war_info = known.map(|e| e.war).unwrap_or_default();
    record(inst, app, &Entry { id: stamp.clone(), action: MANUAL.into(), war: war_info, mode: String::new(), result: "ok".into(), detail: format!("Respaldo {stamp}"), user: crate::current_user() });
    Ok(stamp)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &target)?;
        } else if e.file_type()?.is_file() {
            fs::copy(e.path(), target)?;
        }
    }
    Ok(())
}

/// El WAR de un respaldo para descargarlo. Si el respaldo solo tiene la carpeta, la
/// empaqueta en un WAR temporal: (ruta, es temporal).
pub fn backup_war(inst: &Instance, app: &str, stamp: &str, temp_dir: &Path) -> Result<(PathBuf, bool), String> {
    if !valid_stamp(stamp) {
        return Err("Respaldo no válido.".into());
    }
    let dir = backups_dir(inst, app).join(stamp);
    let war = dir.join(format!("{app}.war"));
    if war.is_file() {
        return Ok((war, false));
    }
    let folder = dir.join(app);
    if !folder.is_dir() {
        return Err("Ese respaldo ya no existe.".into());
    }
    fs::create_dir_all(temp_dir).map_err(|e| e.to_string())?;
    let out = temp_dir.join(format!("{}.war", crate::random(16)));
    let file = fs::File::create(&out).map_err(|e| format!("No pude armar el WAR: {e}"))?;
    let mut zip = zip::ZipWriter::new(file);
    let result = (|| -> Result<(), String> {
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut stack = vec![folder.clone()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).map_err(|e| e.to_string())?.flatten() {
                let path = e.path();
                let name = path.strip_prefix(&folder).map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
                if path.is_dir() {
                    zip.add_directory(format!("{name}/"), options).map_err(|e| e.to_string())?;
                    stack.push(path);
                } else {
                    zip.start_file(name, options).map_err(|e| e.to_string())?;
                    let mut f = fs::File::open(&path).map_err(|e| e.to_string())?;
                    std::io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
                }
            }
        }
        zip.finish().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&out);
        return Err(format!("No pude armar el WAR: {e}"));
    }
    Ok((out, true))
}

fn list_backups(inst: &Instance, app: &str) -> Vec<String> {
    let mut all: Vec<String> = fs::read_dir(backups_dir(inst, app))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| valid_stamp(n))
        .collect();
    all.sort_by(|a, b| b.cmp(a));
    all
}

pub fn list_apps(inst: &Instance) -> Result<Vec<App>, String> {
    let xml = inst.server_xml()?;
    let app_base = xml.app_base.clone();
    let entries = fs::read_dir(&app_base).map_err(|e| format!("No pude leer {}: {e}", app_base.display()))?;
    let mut names = std::collections::BTreeSet::new();
    for e in entries.flatten() {
        let Ok(file) = e.file_name().into_string() else { continue };
        let name = if e.path().is_dir() { Some(file.as_str()) } else { file.strip_suffix(".war") };
        if let Some(n) = name.filter(|n| valid_app(n)) {
            names.insert(n.to_string());
        }
    }
    // Las apps quitadas siguen en la lista mientras tengan respaldos, para poder restaurarlas.
    let present = names.clone();
    let backups_root = inst.base_dir().join("panel-backups");
    for e in fs::read_dir(&backups_root).into_iter().flatten().flatten() {
        let Ok(n) = e.file_name().into_string() else { continue };
        if valid_app(&n) && e.path().is_dir() && !list_backups(inst, &n).is_empty() {
            names.insert(n);
        }
    }
    Ok(names
        .into_iter()
        .map(|name| {
            let war = fs::metadata(app_base.join(format!("{name}.war"))).ok();
            let any = war.clone().or_else(|| fs::metadata(app_base.join(&name)).ok());
            App {
                url: tomcat::context_url(&name),
                size: war.map(|m| m.len()),
                modified: any
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs()),
                backups: list_backups(inst, &name),
                protected: builtin(&name) || user_protected(inst, &name),
                user_protected: user_protected(inst, &name),
                removed: !present.contains(&name),
                restart: hot_blocker(inst, &xml, &name, &Source::War(PathBuf::new())),
                current: present.contains(&name).then(|| current(inst, &name).map(|e| e.war)).flatten(),
                versions: list_backups(inst, &name).into_iter().filter_map(|s| Some((s.clone(), backup_info(inst, &name, &s)?))).collect(),
                sizes: backup_sizes(inst, &name).into_iter().collect(),
                state: None,
                name,
            }
        })
        .collect())
}

/// Comprueba que sea un WAR y avisa si usa la API de servlets de otra versión de Tomcat.
/// Versión que declara el WAR: la de Maven (pom.properties) o la de MANIFEST.MF.
fn war_version<R: Read + std::io::Seek>(zip: &mut zip::ZipArchive<R>) -> Option<String> {
    let names: Vec<String> = zip.file_names().map(String::from).collect();
    let read = |zip: &mut zip::ZipArchive<R>, name: &str| -> Option<String> {
        let mut text = String::new();
        zip.by_name(name).ok()?.take(64 << 10).read_to_string(&mut text).ok()?;
        Some(text)
    };
    let pom: Vec<&String> = names.iter().filter(|n| n.starts_with("META-INF/maven/") && n.ends_with("/pom.properties")).collect();
    if pom.len() == 1 {
        if let Some(v) = read(zip, pom[0]).and_then(|t| t.lines().find_map(|l| l.strip_prefix("version=")).map(|v| v.trim().to_string())) {
            return Some(v).filter(|v| !v.is_empty());
        }
    }
    let manifest = read(zip, "META-INF/MANIFEST.MF")?;
    ["Implementation-Version:", "Bundle-Version:"].iter().find_map(|key| {
        manifest.lines().find_map(|l| l.strip_prefix(key)).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    })
}

/// Revisa el WAR y arma lo que el historial guarda de él.
pub fn describe_war(path: &Path, file: &str, tomcat_version: Option<&str>) -> Result<(Vec<String>, WarInfo), String> {
    use sha2::{Digest, Sha256};
    let warnings = inspect_war(path, tomcat_version)?;
    let mut zip = zip::ZipArchive::new(File::open(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let version = war_version(&mut zip);
    let mut hasher = Sha256::new();
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let size = std::io::copy(&mut f, &mut hasher).map_err(|e| e.to_string())?;
    let sha: String = hasher.finalize().iter().take(6).map(|b| format!("{b:02x}")).collect();
    Ok((warnings, WarInfo { file: file.to_string(), version, sha, size }))
}

pub fn inspect_war(path: &Path, tomcat_version: Option<&str>) -> Result<Vec<String>, String> {
    let bad = |_| "El archivo no es un WAR válido o llegó incompleto.".to_string();
    let mut zip = zip::ZipArchive::new(File::open(path).map_err(|e| e.to_string())?).map_err(bad)?;
    let mut warnings = Vec::new();
    if !zip.file_names().any(|n| n.starts_with("WEB-INF/")) {
        warnings.push("No contiene la carpeta WEB-INF. Confirma que sea el archivo correcto.".to_string());
    }
    let (mut javax, mut jakarta) = (false, false);
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|_| "El WAR está dañado.".to_string())?;
        if !entry.name().starts_with("WEB-INF/classes/") || !entry.name().ends_with(".class") {
            continue;
        }
        let mut buf = Vec::new();
        entry.take(4 << 20).read_to_end(&mut buf).map_err(|_| "El WAR está dañado.".to_string())?;
        let has = |needle: &[u8]| buf.windows(needle.len()).any(|w| w == needle);
        javax |= has(b"javax/servlet/");
        jakarta |= has(b"jakarta/servlet/");
        if javax && jakarta {
            break;
        }
    }
    let major = tomcat_version.and_then(|v| v.split('.').next()?.parse::<u32>().ok());
    match major {
        Some(m) if m >= 10 && javax && !jakarta => warnings.push(format!(
            "Usa javax.servlet, de Tomcat 9 o anterior, y esta instancia es Tomcat {m}. Lo más probable es que no funcione sin migrarlo."
        )),
        Some(m) if m <= 9 && jakarta && !javax => warnings.push(format!(
            "Usa jakarta.servlet, de Tomcat 10 o superior, y esta instancia es Tomcat {m}. Lo más probable es que no funcione."
        )),
        _ => {}
    }
    Ok(warnings)
}

pub enum Source {
    /// WAR recién subido
    War(PathBuf),
    /// Marca de tiempo de un respaldo
    Backup(String),
}

/// Windows puede tardar un momento en soltar los archivos después de cerrar Java.
async fn rename(from: &Path, to: &Path) -> Result<(), String> {
    let mut tries = 0;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(_) if tries < 10 && cfg!(windows) => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(e) => return Err(format!("No pude mover {}: {e}", from.display())),
        }
    }
}

/// Borra un respaldo que quedó sin la app: solo su version.json. Si todavía tiene
/// archivos de la app, no lo toca.
fn drop_empty_backup(dir: &Path) {
    let _ = fs::remove_file(dir.join("version.json"));
    let _ = fs::remove_dir(dir);
}

/// Mueve app.war y la carpeta app de un lugar a otro. Si falla a medias, deshace.
async fn move_app(app: &str, from: &Path, to: &Path) -> Result<bool, String> {
    let mut moved: Vec<String> = Vec::new();
    for item in [format!("{app}.war"), app.to_string()] {
        if !from.join(&item).exists() {
            continue;
        }
        if let Err(e) = rename(&from.join(&item), &to.join(&item)).await {
            for m in &moved {
                let _ = rename(&to.join(m), &from.join(m)).await;
            }
            return Err(e);
        }
        moved.push(item);
    }
    Ok(!moved.is_empty())
}

/// Quita una app moviendo su WAR y su carpeta a un respaldo, que se puede restaurar.
/// Con `forever`, borra la app y todos sus respaldos. Con Tomcat encendido, Tomcat la
/// descarga solo al ver que ya no está.
pub async fn remove(inst: &Instance, app: &str, forever: bool) -> Result<Option<String>, String> {
    check_not_protected(inst, app)?;
    let app_base = inst.server_xml()?.app_base;
    if forever {
        let (war, dir) = (app_base.join(format!("{app}.war")), app_base.join(app));
        if !war.exists() && !dir.exists() {
            return Err(format!("La app {app} ya no está en la instancia."));
        }
        // Primero el WAR: sin él, Tomcat no la vuelve a desplegar aunque la carpeta falle.
        if war.exists() {
            fs::remove_file(&war).map_err(|e| format!("No pude borrar {}: {e}. La app no se quitó.", war.display()))?;
        }
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| format!("Borré el WAR, pero no la carpeta {}: {e}", dir.display()))?;
        }
        let _ = fs::remove_dir_all(backups_dir(inst, app));
        let _ = fs::remove_file(history_path(inst, app));
        return Ok(None);
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    let backup = backups_dir(inst, app).join(&stamp);
    fs::create_dir_all(&backup).map_err(|e| format!("No pude crear el respaldo: {e}"))?;
    write_version(inst, app, &backup);
    match move_app(app, &app_base, &backup).await {
        Ok(true) => {}
        Ok(false) => {
            drop_empty_backup(&backup);
            return Err(format!("La app {app} ya no está en la instancia."));
        }
        Err(e) => {
            drop_empty_backup(&backup);
            return Err(format!("{e}. La app no se quitó."));
        }
    }
    for old in list_backups(inst, app).into_iter().skip(keep(inst)) {
        let _ = fs::remove_dir_all(backups_dir(inst, app).join(old));
    }
    let war = current(inst, app).map(|e| e.war).unwrap_or_default();
    record(inst, app, &Entry { id: stamp.clone(), action: "Quitar".into(), war, mode: String::new(), result: "ok".into(), detail: format!("Respaldo {stamp}"), user: crate::current_user() });
    Ok(Some(stamp))
}

/// Borra los respaldos de una app quitada. Una app que sigue instalada no se toca.
pub fn purge(inst: &Instance, app: &str) -> Result<(), String> {
    let app_base = inst.server_xml()?.app_base;
    if app_base.join(format!("{app}.war")).exists() || app_base.join(app).exists() {
        return Err(format!("{app} sigue instalada: quítala primero."));
    }
    let dir = backups_dir(inst, app);
    if !dir.is_dir() {
        return Err("Esa app ya no tiene respaldos.".into());
    }
    fs::remove_dir_all(&dir).map_err(|e| format!("No pude borrar los respaldos: {e}"))?;
    let _ = fs::remove_file(history_path(inst, app));
    Ok(())
}

/// Por qué una app no se puede cambiar sin reiniciar Tomcat. None: sí se puede.
/// Lo que solo se sabe al intentarlo (Tomcat no responde por JMX, archivos en uso)
/// cae igual al reinicio completo.
pub fn hot_blocker(inst: &Instance, xml: &ServerXml, app: &str, source: &Source) -> Option<String> {
    if !sessions::configured(inst) {
        return Some("el panel no tiene acceso al Manager para seguir la carga de la app".into());
    }
    if !xml.auto_deploy {
        return Some("el Host de server.xml tiene autoDeploy=\"false\"".into());
    }
    if !xml.app_base.join(format!("{app}.war")).exists() && xml.app_base.join(app).exists() {
        return Some("la app está desplegada como carpeta, sin WAR".into());
    }
    if let Source::Backup(stamp) = source {
        if !backups_dir(inst, app).join(stamp).join(format!("{app}.war")).exists() {
            return Some("ese respaldo no tiene WAR".into());
        }
    }
    None
}

enum Hot {
    /// No se cambió nada: se puede reiniciar Tomcat como siempre.
    Skip(String),
    /// Se intentó y falló; el mensaje dice si se volvió a la versión anterior.
    Failed(String),
}

/// Espera a que Tomcat cargue la app de nuevo: otro startTime y estado STARTED.
async fn wait_module(inst: &Instance, xml: &ServerXml, app: &str, before: Option<u64>) -> Result<(), String> {
    // Tomcat revisa los WAR cada 10 s; cargar una app grande puede tardar más.
    let begin = std::time::Instant::now();
    while begin.elapsed() < Duration::from_secs(150) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        match sessions::web_module(inst, &xml.engine, &xml.host, app).await {
            Ok(Some((start, state))) if Some(start) != before => {
                if state == "STARTED" {
                    return Ok(());
                }
                if state == "FAILED" || state == "STOPPED" {
                    return Err(format!("Tomcat no pudo iniciar la app {app}. Revisa la consola."));
                }
            }
            Ok(_) => {}
            Err(e) => return Err(format!("No pude seguir la carga por JMX: {e}")),
        }
    }
    Err(format!("Tomcat no cargó la app {app} en 2 minutos y medio. Revisa la consola."))
}

/// Comprueba la app por HTTP, como después de iniciar Tomcat.
async fn check_http(xml: &ServerXml, app: &str) -> Result<Health, String> {
    let path = tomcat::context_url(app);
    let Some(http) = xml.connectors.iter().find(|c| c.kind == "http") else {
        return Ok(Health::Ok(format!("Tomcat cargó la app {app} sin reiniciar.")));
    };
    match tomcat::http_status(&http.address, http.port, &path).await {
        Some(404) => Ok(Health::Warn(format!(
            "Cargada sin reiniciar Tomcat, pero {path} devolvió 404. Es normal si la app no tiene página de inicio; compruébala."
        ))),
        Some(code @ 500..) => Err(format!("La app respondió con error {code} en {path}.")),
        Some(code) => Ok(Health::Ok(format!("Cargada sin reiniciar Tomcat. La app responde en {path} (HTTP {code})."))),
        None => Err(format!("La app no responde en {path}.")),
    }
}

/// Cambia el WAR con Tomcat encendido. El WAR se reemplaza de una vez, sin borrarlo antes:
/// si por un momento no estuviera, Tomcat lo tomaría como quitado y borraría también
/// el contexto de la app en conf/.
async fn hot(inst: &Instance, rep: &Reporter, app: &str, source: &Source, xml: &ServerXml, temp: &Path, mode: &mut &'static str) -> Result<Health, Hot> {
    let war = xml.app_base.join(format!("{app}.war"));
    let root = backups_dir(inst, app);
    let before = match sessions::web_module(inst, &xml.engine, &xml.host, app).await {
        Ok(state) => state.map(|(start, _)| start),
        Err(e) => return Err(Hot::Skip(format!("el Manager no respondió: {e}"))),
    };
    if let Source::Backup(stamp) = source {
        if let Err(e) = tokio::fs::copy(root.join(stamp).join(format!("{app}.war")), temp).await {
            return Err(Hot::Skip(format!("no pude leer el respaldo: {e}")));
        }
    }

    rep.step("Respaldando la versión actual");
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    let backup = root.join(&stamp);
    let had_previous = war.exists();
    let context_xml = inst.base_dir().join("conf").join(&xml.engine).join(&xml.host).join(format!("{app}.xml"));
    if had_previous {
        let copied = async {
            fs::create_dir_all(&backup)?;
            write_version(inst, app, &backup);
            tokio::fs::copy(&war, backup.join(format!("{app}.war"))).await?;
            if context_xml.exists() {
                tokio::fs::copy(&context_xml, backup.join(format!("{app}.xml"))).await?;
            }
            Ok::<_, std::io::Error>(())
        };
        if let Err(e) = copied.await {
            let _ = fs::remove_dir_all(&backup);
            return Err(Hot::Skip(format!("no pude respaldar la versión actual: {e}")));
        }
    }

    *mode = "sin reiniciar";
    rep.step("Colocando el WAR nuevo: Tomcat carga solo esta app");
    if let Err(e) = rename(temp, &war).await {
        let _ = fs::remove_dir_all(&backup);
        return Err(Hot::Skip(e));
    }
    rep.step("Esperando que Tomcat cargue la app");
    let loaded = match wait_module(inst, xml, app, before).await {
        Ok(()) => {
            rep.step("Comprobando que la app responda");
            check_http(xml, app).await
        }
        Err(e) => Err(e),
    };
    let restore_context = || {
        if had_previous && !context_xml.exists() && backup.join(format!("{app}.xml")).exists() {
            let _ = fs::copy(backup.join(format!("{app}.xml")), &context_xml);
        }
    };
    restore_context();
    match loaded {
        Ok(health) => {
            if had_previous {
                rep.rollback(app, &stamp);
            }
            if let Source::Backup(old) = source {
                let _ = fs::remove_dir_all(root.join(old));
            }
            for old in list_backups(inst, app).into_iter().skip(keep(inst)) {
                let _ = fs::remove_dir_all(root.join(old));
            }
            Ok(health)
        }
        Err(e) if !had_previous => {
            // App nueva que no arrancó: se quita, como si no se hubiera desplegado.
            let _ = fs::remove_file(&war);
            Err(Hot::Failed(format!("{e} La app nueva se quitó.")))
        }
        Err(e) => {
            rep.step("Volviendo a la versión anterior, sin reiniciar Tomcat");
            let now = sessions::web_module(inst, &xml.engine, &xml.host, app).await.ok().flatten().map(|(s, _)| s);
            let back = async {
                tokio::fs::copy(backup.join(format!("{app}.war")), temp).await.map_err(|e| e.to_string())?;
                rename(temp, &war).await?;
                wait_module(inst, xml, app, now).await
            };
            let result = back.await;
            restore_context();
            match result {
                Ok(()) => {
                    // Es la misma versión que vuelve a correr: no hace falta guardarla dos veces.
                    let _ = fs::remove_dir_all(&backup);
                    Err(Hot::Failed(format!("{e} Se volvió a la versión anterior sin reiniciar Tomcat.")))
                }
                Err(e2) => {
                    rep.rollback(app, &stamp);
                    Err(Hot::Failed(format!("{e} Al volver a la versión anterior también falló: {e2} La versión anterior quedó en los respaldos.")))
                }
            }
        }
    }
}

/// Despliega o restaura y lo anota en el historial de la app.
pub async fn install(inst: &Instance, rep: &Reporter, app: &str, source: Source, war: Option<WarInfo>) -> Result<Health, String> {
    let (action, war) = match &source {
        Source::War(_) => ("Desplegar", war.unwrap_or_default()),
        Source::Backup(stamp) => ("Restaurar", backup_info(inst, app, stamp).unwrap_or_else(|| WarInfo { file: format!("respaldo {stamp}"), ..Default::default() })),
    };
    let mut mode = "reiniciando Tomcat";
    let result = install_inner(inst, rep, app, source, &mut mode).await;
    let (outcome, detail) = match &result {
        Ok(Health::Ok(m)) => ("ok", m.clone()),
        Ok(Health::Warn(m)) => ("warn", m.clone()),
        Err(e) => ("error", e.clone()),
    };
    let id = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    record(inst, app, &Entry { id, action: action.into(), war, mode: mode.into(), result: outcome.into(), detail, user: crate::current_user() });
    result
}

async fn install_inner(inst: &Instance, rep: &Reporter, app: &str, source: Source, mode: &mut &'static str) -> Result<Health, String> {
    // Aquí pasan todos los despliegues y restauraciones: el panel, un token y varias instancias.
    check_not_protected(inst, app)?;
    let xml = inst.server_xml()?;
    let app_base = xml.app_base.clone();
    if !tomcat::is_running(inst).await {
        if let Some(problem) = tomcat::unknown_owner(inst).await {
            return Err(format!("{problem} No se cambió nada."));
        }
    }
    let root = backups_dir(inst, app);
    let temp = app_base.join(format!(".panel-{app}.tmp"));

    // Lo lento y lo que puede fallar por espacio va antes de detener Tomcat.
    match &source {
        Source::War(war) => {
            rep.step("Copiando el WAR al servidor");
            if let Err(e) = tokio::fs::copy(war, &temp).await {
                let _ = fs::remove_file(&temp);
                return Err(format!("No pude copiar el WAR: {e}. No se cambió nada."));
            }
        }
        Source::Backup(stamp) => {
            if !valid_stamp(stamp) || !root.join(stamp).is_dir() {
                return Err("Ese respaldo ya no existe.".into());
            }
        }
    }

    let was_running = tomcat::is_running(inst).await;
    if was_running {
        match hot_blocker(inst, &xml, app, &source) {
            None => match hot(inst, rep, app, &source, &xml, &temp, mode).await {
                Ok(health) => {
                    let _ = fs::remove_file(&temp);
                    return Ok(health);
                }
                Err(Hot::Failed(e)) => {
                    let _ = fs::remove_file(&temp);
                    return Err(e);
                }
                Err(Hot::Skip(why)) => rep.step(&format!("No se pudo sin reiniciar: {why}. Se reiniciará Tomcat")),
            },
            Some(why) => rep.step(&format!("Sin reiniciar no se puede: {why}. Se reiniciará Tomcat")),
        }
        if matches!(source, Source::Backup(_)) {
            let _ = fs::remove_file(&temp);
        }
        if let Err(e) = crate::check_before_restart(inst, rep).await {
            let _ = fs::remove_file(&temp);
            return Err(format!("{e} La app no se cambió."));
        }
        rep.step("Deteniendo Tomcat");
        if let Err(e) = tomcat::stop(inst).await {
            let _ = fs::remove_file(&temp);
            return Err(format!("{e} La app no se cambió."));
        }
    }

    if !was_running {
        *mode = "con Tomcat detenido";
    }
    let swapped = swap(inst, rep, app, &source, &app_base, &root, &temp).await;
    let _ = fs::remove_file(&temp);
    if let Err(e) = swapped {
        if was_running {
            rep.step("Volviendo a encender Tomcat con la versión anterior");
            let _ = tomcat::start(inst).await;
        }
        return Err(format!("{e}. Se conservó la versión anterior."));
    }
    for old in list_backups(inst, app).into_iter().skip(keep(inst)) {
        let _ = fs::remove_dir_all(root.join(old));
    }

    if !was_running {
        return Ok(Health::Ok("Listo. Tomcat estaba detenido y así se quedó; la app se cargará cuando lo inicies.".into()));
    }
    rep.step("Iniciando Tomcat");
    let started = tomcat::start(inst).await?;
    rep.step("Comprobando que la app responda");
    tomcat::wait_ready(inst, &started, Some(app)).await
}

async fn swap(inst: &Instance, rep: &Reporter, app: &str, source: &Source, app_base: &Path, root: &Path, temp: &Path) -> Result<(), String> {
    rep.step("Respaldando la versión actual");
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    let backup = root.join(&stamp);
    fs::create_dir_all(&backup).map_err(|e| format!("No pude crear el respaldo: {e}"))?;
    write_version(inst, app, &backup);
    let had_previous = match move_app(app, app_base, &backup).await {
        Ok(had) => had,
        Err(e) => {
            drop_empty_backup(&backup);
            return Err(e);
        }
    };
    let placed = match source {
        Source::War(_) => {
            rep.step("Colocando el WAR nuevo");
            rename(temp, &app_base.join(format!("{app}.war"))).await
        }
        Source::Backup(old) => {
            rep.step("Restaurando el respaldo");
            let from = root.join(old);
            let result = move_app(app, &from, app_base).await.map(|_| ());
            drop_empty_backup(&from);
            result
        }
    };
    if let Err(e) = placed {
        let _ = move_app(app, &backup, app_base).await;
        drop_empty_backup(&backup);
        return Err(e);
    }
    if had_previous {
        rep.rollback(app, &stamp);
    } else {
        drop_empty_backup(&backup);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nombres_de_app() {
        for ok in ["ROOT", "tienda", "api#v1", "tienda##002", "app-1.2.3"] {
            assert!(valid_app(ok), "{ok}");
        }
        for bad in ["", "..", "../x", "a/b", "a\\b", ".oculta", "a..b", "a b", "C:x"] {
            assert!(!valid_app(bad), "{bad}");
        }
        assert!(!valid_stamp("../20260101"));
    }

    #[test]
    fn apps_protegidas() {
        let inst = Instance { name: "prod".into(), protected_apps: vec!["tienda".into()], ..Default::default() };
        assert!(check_not_protected(&inst, "manager").is_err() && check_builtin("host-manager").is_err());
        assert!(check_not_protected(&inst, "tienda").is_err() && check_builtin("tienda").is_ok());
        assert!(check_not_protected(&inst, "otra").is_ok());
        assert!(check_not_protected(&Instance::default(), "tienda").is_ok());
    }

    #[tokio::test]
    async fn mover_app_deshace_si_falla() {
        let dir = std::env::temp_dir().join(format!("tp-{}", rand::random::<u64>()));
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::create_dir_all(a.join("x")).unwrap();
        fs::write(a.join("x").join("f"), "1").unwrap();
        fs::write(a.join("x.war"), "1").unwrap();
        fs::create_dir_all(b.join("x")).unwrap();
        fs::write(b.join("x").join("ocupado"), "1").unwrap(); // impide mover la carpeta
        assert!(move_app("x", &a, &b).await.is_err());
        assert!(a.join("x.war").exists() && a.join("x").join("f").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
