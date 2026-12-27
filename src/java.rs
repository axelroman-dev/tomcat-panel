//! Java que el panel descarga de Adoptium (Eclipse Temurin) y guarda en `<datos>/java/<carpeta>`,
//! para no depender de la que tenga el servidor. Se baja el JRE: Tomcat no necesita más.

use crate::versions::{self, Download, Progress};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

const API: &str = "https://api.adoptium.net/v3";

/// Descargas en curso o fallidas, por versión mayor ("17").
static DOWNLOADS: Mutex<Option<HashMap<String, Download>>> = Mutex::new(None);

fn set(feature: u32, f: impl FnOnce(&mut Download)) {
    let mut guard = DOWNLOADS.lock().unwrap();
    f(guard.get_or_insert_with(HashMap::new).entry(feature.to_string()).or_default());
}

pub fn mark_started(feature: u32) {
    set(feature, |d| *d = Download { state: "preparando".into(), ..Default::default() });
}

pub fn downloads() -> HashMap<String, Download> {
    DOWNLOADS.lock().unwrap().clone().unwrap_or_default()
}

pub fn root(data: &Path) -> PathBuf {
    data.join("java")
}

/// Sistema y procesador con los nombres de Adoptium.
fn platform() -> Result<(&'static str, &'static str), String> {
    let os = if cfg!(windows) { "windows" } else if cfg!(target_os = "linux") { "linux" } else { return Err("El panel solo descarga Java para Linux y Windows.".into()) };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "aarch64",
        other => return Err(format!("Adoptium no publica Java para este procesador ({other}) desde el panel.")),
    };
    Ok((os, arch))
}

#[derive(Deserialize)]
struct Asset {
    binary: Binary,
    version: AssetVersion,
}

#[derive(Deserialize)]
struct Binary {
    package: Package,
}

#[derive(Deserialize)]
struct Package {
    checksum: String,
    link: String,
    name: String,
    size: u64,
}

#[derive(Deserialize)]
struct AssetVersion {
    openjdk_version: String,
}

#[derive(Serialize)]
pub struct Available {
    pub major: u32,
    pub version: String,
    pub size: u64,
}

async fn latest_asset(client: &reqwest::Client, major: u32) -> Result<Option<Asset>, String> {
    let (os, arch) = platform()?;
    let url = format!("{API}/assets/latest/{major}/hotspot?architecture={arch}&image_type=jre&os={os}&vendor=eclipse");
    let list: Vec<Asset> = client
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("No pude consultar Adoptium: {e}"))?
        .text()
        .await
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or("Adoptium respondió algo inesperado.")?;
    Ok(list.into_iter().next())
}

/// La última de cada versión con soporte largo (LTS) desde la 8.
pub async fn available() -> Result<Vec<Available>, String> {
    #[derive(Deserialize)]
    struct Releases {
        available_lts_releases: Vec<u32>,
    }
    let client = versions::client()?;
    let releases: Releases = client
        .get(format!("{API}/info/available_releases"))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("No pude consultar Adoptium: {e}"))?
        .text()
        .await
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or("Adoptium respondió algo inesperado.")?;
    let mut out = Vec::new();
    for major in releases.available_lts_releases.into_iter().filter(|m| *m >= 8).rev() {
        if let Some(a) = latest_asset(&client, major).await? {
            out.push(Available { major, version: a.version.openjdk_version, size: a.binary.package.size });
        }
    }
    Ok(out)
}

#[derive(Serialize, Clone)]
pub struct Installed {
    pub folder: String,
    pub path: PathBuf,
    /// "17.0.21", del archivo `release`.
    pub version: String,
    pub major: u32,
}

/// Nombre de carpeta seguro: letras, números, punto, guion, guion bajo y +.
pub fn valid_folder(name: &str) -> bool {
    !name.is_empty() && name.len() <= 60 && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c))
}

fn java_exe(home: &Path) -> PathBuf {
    home.join("bin").join(if cfg!(windows) { "java.exe" } else { "java" })
}

/// `JAVA_VERSION="17.0.21"` del archivo `release` -> ("17.0.21", 17). Java 8 dice "1.8.0_432".
fn parse_release(text: &str) -> Option<(String, u32)> {
    let line = text.lines().find_map(|l| l.strip_prefix("JAVA_VERSION="))?;
    let version = line.trim().trim_matches('"').to_string();
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    let first: u32 = parts.next()?.parse().ok()?;
    let major = if first == 1 { parts.next()?.parse().ok()? } else { first };
    Some((version, major))
}

pub fn installed(data: &Path) -> Vec<Installed> {
    let mut list: Vec<Installed> = fs::read_dir(root(data))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let folder = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            if !valid_folder(&folder) || !java_exe(&path).is_file() {
                return None;
            }
            let (version, major) = parse_release(&fs::read_to_string(path.join("release")).ok()?)?;
            Some(Installed { folder, path, version, major })
        })
        .collect();
    list.sort_by_key(|j| std::cmp::Reverse(versions::numbers(&j.version.replace('_', "."))));
    list
}

/// Descarga, verifica y descomprime la última Java de una versión mayor. En segundo plano.
pub async fn install(data: PathBuf, major: u32) {
    match try_install(&data, major).await {
        Ok(()) => {
            DOWNLOADS.lock().unwrap().get_or_insert_with(HashMap::new).remove(&major.to_string());
        }
        Err(e) => set(major, |d| {
            d.state = "error".into();
            d.error = e;
        }),
    }
}

async fn try_install(data: &Path, major: u32) -> Result<(), String> {
    let client = versions::client()?;
    let asset = latest_asset(&client, major).await?.ok_or(format!("Adoptium no tiene Java {major} para este sistema."))?;
    let folder = format!("temurin-{}-jre", asset.version.openjdk_version);
    if !valid_folder(&folder) {
        return Err("Adoptium devolvió un nombre de versión inesperado.".into());
    }
    let dest = root(data).join(&folder);
    if dest.exists() {
        return Err(format!("Java {} ya está descargada.", asset.version.openjdk_version));
    }
    let pkg = asset.binary.package;
    if pkg.checksum.len() != 64 {
        return Err("Adoptium no publicó un SHA-256 válido para esa versión.".into());
    }
    fs::create_dir_all(root(data)).map_err(|e| e.to_string())?;
    let tar = pkg.name.ends_with(".tar.gz");
    if !tar && !pkg.name.ends_with(".zip") {
        return Err(format!("Formato de archivo inesperado: {}", pkg.name));
    }
    let archive = root(data).join(format!(".descarga-{major}{}", if tar { ".tar.gz" } else { ".zip" }));
    versions::fetch_verified::<Sha256>(&client, &pkg.link, &archive, &pkg.checksum, |p: Progress| set(major, |d| p.apply(d))).await?;

    set(major, |d| d.state = "descomprimiendo".into());
    let temp = root(data).join(format!(".tmp-{major}"));
    let (archive_c, temp_c) = (archive.clone(), temp.clone());
    let unpacked = tokio::task::spawn_blocking(move || {
        if tar { untar(&archive_c, &temp_c)? } else { versions::unpack(&archive_c, &temp_c)? }
        if !java_exe(&temp_c).is_file() {
            return Err("El archivo no tiene la estructura de Java esperada.".to_string());
        }
        Ok(())
    })
    .await
    .unwrap_or_else(|_| Err("Falló la descompresión.".into()));
    let _ = fs::remove_file(&archive);
    if let Err(e) = unpacked {
        let _ = fs::remove_dir_all(&temp);
        return Err(e);
    }
    fs::rename(&temp, &dest).map_err(|e| {
        let _ = fs::remove_dir_all(&temp);
        format!("No pude mover Java a su carpeta: {e}")
    })
}

/// Descomprime un .tar.gz quitando su carpeta raíz. Primero en una carpeta aparte con
/// `unpack_in`, que no deja escribir fuera de ella; después sube el contenido.
#[cfg(not(windows))]
fn untar(archive: &Path, dest: &Path) -> Result<(), String> {
    let _ = fs::remove_dir_all(dest);
    let staging = dest.with_extension("tar");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let file = fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let result = (|| -> Result<(), String> {
        for entry in tar.entries().map_err(|_| "El archivo está dañado.".to_string())? {
            let mut entry = entry.map_err(|_| "El archivo está dañado.".to_string())?;
            entry.unpack_in(&staging).map_err(|e| format!("No pude descomprimir: {e}"))?;
        }
        let top: Vec<_> = fs::read_dir(&staging).map_err(|e| e.to_string())?.flatten().collect();
        let [only] = top.as_slice() else { return Err("El archivo no tiene una sola carpeta raíz.".into()) };
        fs::rename(only.path(), dest).map_err(|e| e.to_string())
    })();
    let _ = fs::remove_dir_all(&staging);
    result
}

#[cfg(windows)]
fn untar(_: &Path, _: &Path) -> Result<(), String> {
    Err("En Windows, Adoptium publica Java en .zip.".into())
}

pub fn remove(data: &Path, folder: &str) -> Result<(), String> {
    if !valid_folder(folder) {
        return Err("Carpeta no válida.".into());
    }
    fs::remove_dir_all(root(data).join(folder)).map_err(|e| format!("No pude borrarla: {e}"))
}

/// Borra lo que dejó una descarga interrumpida.
pub fn clean_partial(data: &Path) {
    for entry in fs::read_dir(root(data)).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".descarga-") || name.starts_with(".tmp-") {
            let _ = fs::remove_dir_all(entry.path()).or_else(|_| fs::remove_file(entry.path()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archivo_release() {
        assert_eq!(parse_release("IMPLEMENTOR=\"Eclipse Adoptium\"\nJAVA_VERSION=\"17.0.21\"\n"), Some(("17.0.21".into(), 17)));
        assert_eq!(parse_release("JAVA_VERSION=\"1.8.0_432\""), Some(("1.8.0_432".into(), 8)));
        assert_eq!(parse_release("OTRA=1"), None);
        assert!(valid_folder("temurin-17.0.21.1+2-jre"));
        assert!(!valid_folder("../x") && !valid_folder(".tmp-17") && !valid_folder("a/b"));
    }
}
