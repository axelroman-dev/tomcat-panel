//! Versiones de Tomcat que el panel descarga de Apache y guarda en `<datos>/tomcat/<versión>`.

use futures_util::StreamExt;
use serde::Serialize;
use sha2::{Digest, Sha512};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

const MIRROR: &str = "https://dlcdn.apache.org/tomcat";
/// Todas las versiones publicadas; el espejo solo tiene la última de cada rama.
const ARCHIVE: &str = "https://archive.apache.org/dist/tomcat";
/// Ramas que se ofrecen: (carpeta en Apache, prefijo de versión, Java mínima).
pub const BRANCHES: &[(&str, &str, u32)] = &[("tomcat-11", "11.0.", 17), ("tomcat-10", "10.1.", 11), ("tomcat-9", "9.0.", 8)];

#[derive(Clone, Serialize, Default)]
pub struct Download {
    pub done: u64,
    pub total: u64,
    /// "descargando", "verificando", "descomprimiendo", "error"
    pub state: String,
    pub error: String,
}

/// Descargas en curso o fallidas, por versión.
pub static DOWNLOADS: Mutex<Option<HashMap<String, Download>>> = Mutex::new(None);

fn set(version: &str, f: impl FnOnce(&mut Download)) {
    let mut guard = DOWNLOADS.lock().unwrap();
    f(guard.get_or_insert_with(HashMap::new).entry(version.to_string()).or_default());
}

/// Marca la descarga como iniciada antes de lanzarla, para que la interfaz no la ofrezca otra vez.
pub fn mark_started(version: &str) {
    set(version, |d| {
        *d = Download { state: "preparando".into(), ..Default::default() };
    });
}

pub fn downloads() -> HashMap<String, Download> {
    DOWNLOADS.lock().unwrap().clone().unwrap_or_default()
}

pub fn root(data: &Path) -> PathBuf {
    data.join("tomcat")
}

/// Solo números y puntos, con tres partes: 10.1.63.
pub fn valid(version: &str) -> bool {
    let parts: Vec<_> = version.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.len() <= 4 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Java mínima para una versión de Tomcat.
pub fn java_needed(version: &str) -> Option<u32> {
    BRANCHES.iter().find(|(_, prefix, _)| version.starts_with(prefix)).map(|b| b.2)
}

pub fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent("tomcat-panel")
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())
}

pub fn numbers(v: &str) -> Vec<u32> {
    v.split('.').map(|n| n.parse::<u32>().unwrap_or(0)).collect()
}

/// Las versiones de una rama en un listado de Apache (`href="v11.0.30/"`), de la más nueva a la más vieja.
fn parse_listing(html: &str, prefix: &str) -> Vec<String> {
    let mut list: Vec<String> = html
        .split("href=\"v")
        .skip(1)
        .filter_map(|s| s.split('/').next())
        .filter(|v| v.starts_with(prefix) && valid(v))
        .map(String::from)
        .collect();
    list.sort_by_key(|v| std::cmp::Reverse(numbers(v)));
    list.dedup();
    list
}

async fn listing(client: &reqwest::Client, url: &str) -> Result<String, String> {
    client
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("No pude consultar las versiones en Apache: {e}"))?
        .text()
        .await
        .map_err(|e| e.to_string())
}

/// Última versión publicada de cada rama.
pub async fn latest() -> Result<Vec<(String, u32)>, String> {
    let client = client()?;
    let mut out = Vec::new();
    for (folder, prefix, java) in BRANCHES {
        let html = listing(&client, &format!("{MIRROR}/{folder}/")).await?;
        if let Some(v) = parse_listing(&html, prefix).into_iter().next() {
            out.push((v, *java));
        }
    }
    Ok(out)
}

/// Todas las versiones de una rama ("11.0.", "10.1." o "9.0.") en el archivo de Apache.
pub async fn archived(prefix: &str) -> Result<Vec<String>, String> {
    let (folder, prefix, _) = BRANCHES.iter().find(|b| b.1 == prefix).ok_or("Esa rama no se ofrece.")?;
    let html = listing(&client()?, &format!("{ARCHIVE}/{folder}/")).await?;
    Ok(parse_listing(&html, prefix))
}

#[derive(Serialize)]
pub struct Installed {
    pub version: String,
    pub path: String,
}

pub fn installed(data: &Path) -> Vec<Installed> {
    let mut list: Vec<_> = fs::read_dir(root(data))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (valid(&name) && e.path().join("lib").join("catalina.jar").is_file())
                .then(|| Installed { version: name, path: e.path().to_string_lossy().into_owned() })
        })
        .collect();
    list.sort_by_key(|i| std::cmp::Reverse(numbers(&i.version)));
    list
}

fn branch_folder(version: &str) -> Option<&'static str> {
    BRANCHES.iter().find(|(_, prefix, _)| version.starts_with(prefix)).map(|b| b.0)
}

/// Descarga, verifica y descomprime una versión. Se llama en segundo plano; el avance queda en DOWNLOADS.
pub async fn install(data: PathBuf, version: String) {
    if let Err(e) = try_install(&data, &version).await {
        set(&version, |d| {
            d.state = "error".into();
            d.error = e;
        });
    } else {
        DOWNLOADS.lock().unwrap().get_or_insert_with(HashMap::new).remove(&version);
    }
}

async fn try_install(data: &Path, version: &str) -> Result<(), String> {
    let folder = branch_folder(version).ok_or("Esa versión no se ofrece.")?;
    let dest = root(data).join(version);
    if dest.exists() {
        return Err("Esa versión ya está instalada.".into());
    }
    fs::create_dir_all(root(data)).map_err(|e| e.to_string())?;
    let client = client()?;
    // El espejo solo tiene la última de cada rama; las anteriores están en el archivo.
    let mut found = None;
    for site in [MIRROR, ARCHIVE] {
        let url = format!("{site}/{folder}/v{version}/bin/apache-tomcat-{version}.zip");
        let res = client.get(format!("{url}.sha512")).timeout(Duration::from_secs(30)).send().await
            .map_err(|e| format!("No pude bajar el SHA-512: {e}"))?;
        if res.status() == reqwest::StatusCode::NOT_FOUND {
            continue;
        }
        let text = res.error_for_status().map_err(|e| format!("No pude bajar el SHA-512: {e}"))?.text().await.map_err(|e| e.to_string())?;
        found = Some((url, text));
        break;
    }
    let (url, sha) = found.ok_or("Apache no tiene esa versión.")?;
    let expected = sha.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    if expected.len() != 128 {
        return Err("Apache no publicó un SHA-512 válido para esa versión.".into());
    }

    let zip_path = root(data).join(format!(".descarga-{version}.zip"));
    fetch_verified::<Sha512>(&client, &url, &zip_path, &expected, |p| set(version, |d| p.apply(d))).await?;

    set(version, |d| d.state = "descomprimiendo".into());
    let temp = root(data).join(format!(".tmp-{version}"));
    let (zip_c, temp_c) = (zip_path.clone(), temp.clone());
    let unpacked = tokio::task::spawn_blocking(move || {
        unpack(&zip_c, &temp_c)?;
        if !temp_c.join("lib").join("catalina.jar").is_file() {
            return Err("El zip no tiene la estructura de Tomcat esperada.".to_string());
        }
        Ok(())
    })
    .await
    .unwrap_or_else(|_| Err("Falló la descompresión.".into()));
    let _ = fs::remove_file(&zip_path);
    if let Err(e) = unpacked {
        let _ = fs::remove_dir_all(&temp);
        return Err(e);
    }
    fs::rename(&temp, &dest).map_err(|e| {
        let _ = fs::remove_dir_all(&temp);
        format!("No pude mover la versión a su carpeta: {e}")
    })
}

/// Avance de una descarga, para copiarlo a su `Download`.
pub enum Progress {
    Started(u64),
    Done(u64),
    Verifying,
}

impl Progress {
    pub fn apply(&self, d: &mut Download) {
        match *self {
            Progress::Started(total) => {
                d.state = "descargando".into();
                d.total = total;
                d.done = 0;
                d.error.clear();
            }
            Progress::Done(done) => d.done = done,
            Progress::Verifying => d.state = "verificando".into(),
        }
    }
}

/// Descarga `url` a `path` y comprueba su hash (SHA-512 o SHA-256, en hexadecimal). Si no
/// coincide o se corta, borra el archivo.
pub async fn fetch_verified<D: Digest>(client: &reqwest::Client, url: &str, path: &Path, expected: &str, mut progress: impl FnMut(Progress)) -> Result<(), String> {
    let res = client.get(url).send().await.and_then(|r| r.error_for_status()).map_err(|e| format!("No pude descargar: {e}"))?;
    progress(Progress::Started(res.content_length().unwrap_or(0)));
    let mut file = fs::File::create(path).map_err(|e| e.to_string())?;
    let mut hasher = D::new();
    let mut stream = res.bytes_stream();
    let mut done = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| {
            let _ = fs::remove_file(path);
            format!("La descarga se interrumpió: {e}")
        })?;
        hasher.update(&chunk);
        file.write_all(&chunk).map_err(|e| e.to_string())?;
        done += chunk.len() as u64;
        progress(Progress::Done(done));
    }
    drop(file);
    progress(Progress::Verifying);
    let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if !got.eq_ignore_ascii_case(expected) {
        let _ = fs::remove_file(path);
        return Err("El hash no coincide: el archivo llegó dañado o alterado. No se instaló.".into());
    }
    Ok(())
}

/// Descomprime quitando la carpeta raíz del zip (`apache-tomcat-X/`, `jdk-17…/`), y deja
/// ejecutables los scripts de bin/.
pub fn unpack(zip_path: &Path, dest: &Path) -> Result<(), String> {
    let _ = fs::remove_dir_all(dest);
    let mut zip = zip::ZipArchive::new(fs::File::open(zip_path).map_err(|e| e.to_string())?)
        .map_err(|_| "El zip está dañado.".to_string())?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|_| "El zip está dañado.".to_string())?;
        // enclosed_name descarta rutas con .. o absolutas.
        let Some(name) = entry.enclosed_name() else { continue };
        let rel: PathBuf = name.components().skip(1).collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let out = dest.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut file = fs::File::create(&out).map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut file).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if out.extension().is_some_and(|x| x == "sh") || entry.unix_mode().is_some_and(|m| m & 0o111 != 0) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&out, fs::Permissions::from_mode(0o755));
        }
    }
    Ok(())
}

/// Borra lo que dejó una descarga interrumpida (el panel se cerró a mitad).
pub fn clean_partial(data: &Path) {
    for entry in fs::read_dir(root(data)).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".descarga-") || name.starts_with(".tmp-") {
            let _ = fs::remove_dir_all(entry.path()).or_else(|_| fs::remove_file(entry.path()));
        }
    }
}

pub fn remove(data: &Path, version: &str) -> Result<(), String> {
    if !valid(version) {
        return Err("Versión no válida.".into());
    }
    fs::remove_dir_all(root(data).join(version)).map_err(|e| format!("No pude borrarla: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versiones() {
        assert!(valid("10.1.63"));
        assert!(!valid("10.1"));
        assert!(!valid("../x.1.2"));
        assert!(!valid("10.1.63-M1"));
        assert_eq!(java_needed("9.0.100"), Some(8));
        assert_eq!(java_needed("10.1.2"), Some(11));
        assert_eq!(java_needed("11.0.30"), Some(17));
        assert_eq!(java_needed("10.0.1"), None);
    }

    #[test]
    fn listado_de_apache() {
        let html = r#"<a href="v11.0.9/">v11.0.9/</a> <a href="v11.0.10/">v11.0.10/</a> <a href="v11.0.0-M1/">x</a> <a href="v10.1.2/">y</a>"#;
        assert_eq!(parse_listing(html, "11.0."), ["11.0.10", "11.0.9"]);
        assert_eq!(parse_listing(html, "10.1."), ["10.1.2"]);
    }
}
