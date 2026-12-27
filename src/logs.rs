//! Los archivos de logs/ de una instancia: listarlos, saber cuáles está escribiendo Tomcat y
//! borrar los viejos. También vacía work/ y temp/.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

pub struct LogEntry {
    pub name: String,
    pub size: u64,
    pub modified: SystemTime,
}

/// Lo que se borró y lo que no se pudo.
#[derive(Default, Debug)]
pub struct Removed {
    pub files: usize,
    pub bytes: u64,
    pub failed: Vec<String>,
}

pub fn compressed(name: &str) -> bool {
    name.ends_with(".gz") || name.ends_with(".zip")
}

/// Los archivos sueltos de la carpeta, el más reciente primero. Sin subcarpetas: solo se puede
/// pedir o borrar un archivo que salga de aquí.
pub fn entries(dir: &Path) -> Vec<LogEntry> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let meta = fs::metadata(e.path()).ok().filter(|m| m.is_file())?;
            Some(LogEntry { name: e.file_name().into_string().ok()?, size: meta.len(), modified: meta.modified().ok()? })
        })
        .collect();
    files.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.name.cmp(&a.name)));
    files
}

/// Si el nombre lleva una fecha AAAA-MM-DD, como los que Tomcat rota cada día.
fn dated(name: &str) -> bool {
    let b = name.as_bytes();
    let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    b.windows(10).any(|w| digits(&w[..4]) && w[4] == b'-' && digits(&w[5..7]) && w[7] == b'-' && digits(&w[8..]))
}

/// Un log que Tomcat puede estar escribiendo: no se borra. Son los que no rotan por fecha
/// (catalina.out, la consola del panel) y los que cambiaron en las últimas 24 horas.
pub fn in_use(entry: &LogEntry, now: SystemTime) -> bool {
    !dated(&entry.name) || now.duration_since(entry.modified).map_or(true, |age| age < Duration::from_secs(24 * 3600))
}

/// Los que llevan más de `days` días sin cambios y no están en uso.
pub fn older_than<'a>(entries: &'a [LogEntry], days: u32, now: SystemTime) -> Vec<&'a LogEntry> {
    let limit = Duration::from_secs(u64::from(days) * 24 * 3600);
    entries
        .iter()
        .filter(|e| !in_use(e, now) && now.duration_since(e.modified).is_ok_and(|age| age >= limit))
        .collect()
}

/// Borra esos archivos de la carpeta. Cada nombre tiene que salir del listado y no estar en uso:
/// si no, no se borra nada.
pub fn delete(dir: &Path, names: &[String], now: SystemTime) -> Result<Removed, String> {
    let list = entries(dir);
    let mut chosen = Vec::new();
    for name in names {
        let entry = list.iter().find(|e| &e.name == name).ok_or_else(|| format!("{name} no está en logs/."))?;
        if in_use(entry, now) {
            return Err(format!("{name} está en uso: Tomcat lo puede estar escribiendo."));
        }
        chosen.push(entry);
    }
    let mut out = Removed::default();
    for entry in chosen {
        match fs::remove_file(dir.join(&entry.name)) {
            Ok(()) => {
                out.files += 1;
                out.bytes += entry.size;
            }
            Err(e) => out.failed.push(format!("{}: {e}", entry.name)),
        }
    }
    Ok(out)
}

/// Un tamaño para leer, redondeado igual que en la interfaz: 512 B, 12 KB, 3.4 MB, 1.25 GB.
pub fn human(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1 << 20 => format!("{:.0} KB", b as f64 / 1024.0),
        b if b < 1 << 30 => format!("{:.1} MB", b as f64 / f64::from(1u32 << 20)),
        b => format!("{:.2} GB", b as f64 / f64::from(1u32 << 30)),
    }
}

/// Lo que ocupa una carpeta, con todo lo que tiene adentro.
pub fn size(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match fs::symlink_metadata(e.path()) {
            Ok(m) if m.is_dir() => size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Borra lo que hay dentro de la carpeta, pero no la carpeta: Tomcat la necesita para arrancar.
/// Los enlaces se quitan sin seguirlos.
pub fn empty(dir: &Path) -> Removed {
    let mut out = Removed::default();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = e.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        let (files, bytes) = if meta.is_dir() { (count(&path), size(&path)) } else { (1, meta.len()) };
        let done = if meta.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
        match done {
            Ok(()) => {
                out.files += files;
                out.bytes += bytes;
            }
            Err(err) => out.failed.push(format!("{}: {err}", e.file_name().to_string_lossy())),
        }
    }
    out
}

fn count(dir: &Path) -> usize {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match fs::symlink_metadata(e.path()) {
            Ok(m) if m.is_dir() => count(&e.path()),
            _ => 1,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tp-logs-{}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(name: &str, hours: u64, now: SystemTime) -> LogEntry {
        LogEntry { name: name.into(), size: 1, modified: now - Duration::from_secs(hours * 3600) }
    }

    #[test]
    fn listado_sin_subcarpetas() {
        let dir = temp();
        fs::create_dir_all(dir.join("viejos")).unwrap();
        for (name, text) in [("catalina.2026-12-26.log", "a"), ("catalina.2026-12-20.log.gz", "bb"), ("viejos.zip", "ccc")] {
            fs::write(dir.join(name), text).unwrap();
        }
        let mut all: Vec<(String, u64)> = entries(&dir).into_iter().map(|f| (f.name, f.size)).collect();
        all.sort();
        assert_eq!(all, [("catalina.2026-12-20.log.gz".to_string(), 2), ("catalina.2026-12-26.log".to_string(), 1), ("viejos.zip".to_string(), 3)]);
        assert!(compressed("viejos.zip") && !compressed("catalina.log"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn en_uso_y_viejos() {
        let now = SystemTime::now();
        // Sin fecha en el nombre: siempre en uso, aunque sea viejo.
        assert!(in_use(&entry("catalina.out", 24 * 90, now), now));
        assert!(in_use(&entry("panel-console.log", 24 * 90, now), now));
        // Con fecha: en uso solo si cambió en las últimas 24 horas.
        assert!(in_use(&entry("catalina.2026-12-27.log", 2, now), now));
        assert!(!in_use(&entry("catalina.2026-12-25.log", 30, now), now));
        assert!(!in_use(&entry("localhost_access_log.2026-11-01.txt.gz", 24 * 50, now), now));
        let list = [
            entry("catalina.2026-12-27.log", 1, now),
            entry("catalina.2026-12-20.log", 24 * 7, now),
            entry("catalina.2026-11-01.log.gz", 24 * 56, now),
            entry("catalina.out", 24 * 200, now),
        ];
        let names = |v: Vec<&LogEntry>| v.into_iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(older_than(&list, 30, now)), ["catalina.2026-11-01.log.gz"]);
        assert_eq!(names(older_than(&list, 7, now)), ["catalina.2026-12-20.log", "catalina.2026-11-01.log.gz"]);
    }

    #[test]
    fn borra_solo_lo_permitido() {
        let dir = temp();
        fs::write(dir.join("catalina.2026-12-27.log"), "hoy").unwrap();
        fs::write(dir.join("catalina.out"), "consola").unwrap();
        fs::write(dir.join("catalina.2026-12-01.log"), "viejo").unwrap();
        // Se mira como si fuera dentro de dos días: el de hoy ya no estaría en uso.
        let later = SystemTime::now() + Duration::from_secs(48 * 3600);
        assert!(delete(&dir, &["catalina.out".into()], later).unwrap_err().contains("en uso"));
        assert!(delete(&dir, &["../x.log".into()], later).is_err());
        // Uno en uso hace que no se borre ninguno.
        assert!(delete(&dir, &["catalina.2026-12-01.log".into()], SystemTime::now()).is_err());
        assert!(dir.join("catalina.2026-12-01.log").exists());
        let r = delete(&dir, &["catalina.2026-12-01.log".into(), "catalina.2026-12-27.log".into()], later).unwrap();
        assert_eq!((r.files, r.bytes, r.failed.len()), (2, 8, 0));
        assert!(dir.join("catalina.out").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn vacia_la_carpeta_sin_borrarla() {
        let dir = temp();
        fs::create_dir_all(dir.join("Catalina/localhost/app/org/apache/jsp")).unwrap();
        fs::write(dir.join("Catalina/localhost/app/org/apache/jsp/index_jsp.class"), "1234").unwrap();
        fs::write(dir.join("suelto.tmp"), "12").unwrap();
        assert_eq!(size(&dir), 6);
        assert_eq!((human(6), human(5002), human(3 << 20)), ("6 B".into(), "5 KB".into(), "3.0 MB".into()));
        let r = empty(&dir);
        assert_eq!((r.files, r.bytes, r.failed.len()), (2, 6, 0));
        assert!(dir.is_dir() && fs::read_dir(&dir).unwrap().next().is_none());
        fs::remove_dir_all(&dir).unwrap();
    }
}
