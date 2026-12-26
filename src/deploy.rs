//! Revisión de WAR, despliegue con respaldo y restauración.

use crate::{
    tomcat::{self, Health, Instance},
    Reporter,
};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

const KEEP_BACKUPS: usize = 5;

#[derive(Serialize)]
pub struct App {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
    pub modified: Option<u64>,
    pub backups: Vec<String>,
    /// Apps de Tomcat que el panel no reemplaza ni restaura.
    pub protected: bool,
    /// Quitada desde el panel: solo quedan sus respaldos.
    pub removed: bool,
}

/// El Manager lo usa el panel para leer sesiones; reemplazarlo lo dejaría sin acceso.
const PROTECTED: &[&str] = &["manager", "host-manager"];

pub fn check_not_protected(app: &str) -> Result<(), String> {
    if PROTECTED.contains(&app) {
        Err(format!("{app} es una app de Tomcat que usa el panel: no se puede reemplazar desde aquí."))
    } else {
        Ok(())
    }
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
    let app_base = inst.server_xml()?.app_base;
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
                protected: PROTECTED.contains(&name.as_str()),
                removed: !present.contains(&name),
                name,
            }
        })
        .collect())
}

/// Comprueba que sea un WAR y avisa si usa la API de servlets de otra versión de Tomcat.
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
    check_not_protected(app)?;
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
        return Ok(None);
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    let backup = backups_dir(inst, app).join(&stamp);
    fs::create_dir_all(&backup).map_err(|e| format!("No pude crear el respaldo: {e}"))?;
    match move_app(app, &app_base, &backup).await {
        Ok(true) => {}
        Ok(false) => {
            let _ = fs::remove_dir(&backup);
            return Err(format!("La app {app} ya no está en la instancia."));
        }
        Err(e) => {
            let _ = fs::remove_dir(&backup);
            return Err(format!("{e}. La app no se quitó."));
        }
    }
    for old in list_backups(inst, app).into_iter().skip(KEEP_BACKUPS) {
        let _ = fs::remove_dir_all(backups_dir(inst, app).join(old));
    }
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
    fs::remove_dir_all(&dir).map_err(|e| format!("No pude borrar los respaldos: {e}"))
}

pub async fn install(inst: &Instance, rep: &Reporter, app: &str, source: Source) -> Result<Health, String> {
    let app_base = inst.server_xml()?.app_base;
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
        rep.step("Deteniendo Tomcat");
        if let Err(e) = tomcat::stop(inst).await {
            let _ = fs::remove_file(&temp);
            return Err(format!("{e} La app no se cambió."));
        }
    }

    let swapped = swap(rep, app, &source, &app_base, &root, &temp).await;
    let _ = fs::remove_file(&temp);
    if let Err(e) = swapped {
        if was_running {
            rep.step("Volviendo a encender Tomcat con la versión anterior");
            let _ = tomcat::start(inst).await;
        }
        return Err(format!("{e}. Se conservó la versión anterior."));
    }
    for old in list_backups(inst, app).into_iter().skip(KEEP_BACKUPS) {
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

async fn swap(rep: &Reporter, app: &str, source: &Source, app_base: &Path, root: &Path, temp: &Path) -> Result<(), String> {
    rep.step("Respaldando la versión actual");
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    let backup = root.join(&stamp);
    fs::create_dir_all(&backup).map_err(|e| format!("No pude crear el respaldo: {e}"))?;
    let had_previous = match move_app(app, app_base, &backup).await {
        Ok(had) => had,
        Err(e) => {
            let _ = fs::remove_dir(&backup);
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
            let _ = fs::remove_dir(&from);
            result
        }
    };
    if let Err(e) = placed {
        let _ = move_app(app, &backup, app_base).await;
        let _ = fs::remove_dir(&backup);
        return Err(e);
    }
    if had_previous {
        rep.rollback(app, &stamp);
    } else {
        let _ = fs::remove_dir(&backup);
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
