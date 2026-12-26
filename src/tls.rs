//! HTTPS propio del panel: con un certificado tuyo (--tls-cert y --tls-key) o con uno
//! autofirmado que el panel genera y guarda en panel-data/tls (--tls-auto).

use chrono::Datelike;
use sha2::{Digest, Sha256};
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_rustls::rustls::{
    self,
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
};

/// De dónde sale el certificado.
pub enum Source {
    Files { cert: PathBuf, key: PathBuf },
    Auto { names: Vec<String> },
}

pub struct Loaded {
    pub config: Arc<rustls::ServerConfig>,
    /// Huella SHA-256 del certificado, para compararla con la que muestra el navegador.
    pub fingerprint: String,
    /// Nombres e IPs que cubre (solo con el autofirmado) y dónde quedó guardado.
    pub generated: Option<(Vec<String>, PathBuf)>,
}

/// Días de validez del autofirmado. Se renueva solo cuando faltan menos de 30.
const AUTO_DAYS: i64 = 825;

pub fn load(source: &Source, data_dir: &Path, bind: SocketAddr) -> Result<Loaded, String> {
    let (certs, key, generated) = match source {
        Source::Files { cert, key } => {
            let certs = read_certs(&fs::read(cert).map_err(|e| format!("No pude leer {}: {e}", cert.display()))?, cert)?;
            let key = read_key(&fs::read(key).map_err(|e| format!("No pude leer {}: {e}", key.display()))?, key)?;
            (certs, key, None)
        }
        Source::Auto { names } => {
            let names = auto_names(names, bind);
            let dir = data_dir.join("tls");
            let (cert_pem, key_pem) = auto_cert(&dir, &names)?;
            let certs = read_certs(cert_pem.as_bytes(), &dir.join("cert.pem"))?;
            let key = read_key(key_pem.as_bytes(), &dir.join("key.pem"))?;
            (certs, key, Some((names, dir)))
        }
    };
    let fingerprint = fingerprint(&certs[0]);
    // ring: el mismo motor de las descargas y fácil de compilar en Windows. rustls lo marca
    // obsoleto solo porque no trae el intercambio de claves poscuántico; TLS 1.3 con ring
    // sigue siendo seguro.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("No pude preparar TLS: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("El certificado y la clave no sirven juntos: {e}"))?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Loaded { config: Arc::new(config), fingerprint, generated })
}

fn read_certs(pem: &[u8], path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let certs: Vec<_> = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{} no es un certificado PEM válido: {e}", path.display()))?;
    if certs.is_empty() {
        return Err(format!("{} no tiene ningún certificado (-----BEGIN CERTIFICATE-----).", path.display()));
    }
    Ok(certs)
}

fn read_key(pem: &[u8], path: &Path) -> Result<PrivateKeyDer<'static>, String> {
    PrivateKeyDer::from_pem_slice(pem).map_err(|_| format!("{} no tiene una clave privada PEM (PKCS#8, PKCS#1 o EC) sin contraseña.", path.display()))
}

fn fingerprint(cert: &CertificateDer) -> String {
    Sha256::digest(cert.as_ref()).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// Nombres del autofirmado: localhost, el nombre del equipo, la IP donde escucha (o, con
/// 0.0.0.0, todas las del equipo) y los que se pidan con --tls-name.
fn auto_names(extra: &[String], bind: SocketAddr) -> Vec<String> {
    let mut names = vec!["localhost".to_string(), Ipv4Addr::LOCALHOST.to_string(), Ipv6Addr::LOCALHOST.to_string()];
    if let Some(host) = sysinfo::System::host_name().filter(|h| !h.is_empty()) {
        names.push(host);
    }
    if bind.ip().is_unspecified() {
        let networks = sysinfo::Networks::new_with_refreshed_list();
        for data in networks.values() {
            for net in data.ip_networks() {
                let usable = match net.addr {
                    IpAddr::V4(a) => !a.is_link_local(),
                    IpAddr::V6(a) => (a.segments()[0] & 0xffc0) != 0xfe80,
                };
                if usable {
                    names.push(net.addr.to_string());
                }
            }
        }
    } else {
        names.push(bind.ip().to_string());
    }
    names.extend(extra.iter().map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty()));
    let mut seen = std::collections::HashSet::new();
    names.retain(|n| seen.insert(n.to_lowercase()));
    names
}

/// Reutiliza el autofirmado guardado si cubre esos nombres y no está por vencer; si no,
/// genera otro.
fn auto_cert(dir: &Path, names: &[String]) -> Result<(String, String), String> {
    let (cert_path, key_path, names_path) = (dir.join("cert.pem"), dir.join("key.pem"), dir.join("names.txt"));
    if let (Ok(cert), Ok(key), Ok(saved)) = (fs::read_to_string(&cert_path), fs::read_to_string(&key_path), fs::read_to_string(&names_path)) {
        let mut lines = saved.lines();
        let expires: i64 = lines.next().and_then(|l| l.parse().ok()).unwrap_or(0);
        let covered: Vec<&str> = lines.collect();
        let fresh = expires - chrono::Utc::now().timestamp() > 30 * 86400;
        if fresh && names.iter().all(|n| covered.contains(&n.as_str())) {
            return Ok((cert, key));
        }
    }
    let mut params = rcgen::CertificateParams::new(names.to_vec()).map_err(|e| format!("Nombre no válido para el certificado: {e}"))?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "Tomcat Panel");
    params.distinguished_name.push(rcgen::DnType::OrganizationName, "Tomcat Panel (autofirmado)");
    let now = chrono::Utc::now();
    let not_after = now + chrono::Duration::days(AUTO_DAYS);
    let ymd = |d: chrono::DateTime<chrono::Utc>| rcgen::date_time_ymd(d.year(), d.month() as u8, d.day() as u8);
    params.not_before = ymd(now);
    params.not_after = ymd(not_after);
    let key = rcgen::KeyPair::generate().map_err(|e| format!("No pude generar la clave: {e}"))?;
    let cert = params.self_signed(&key).map_err(|e| format!("No pude generar el certificado: {e}"))?;
    let (cert_pem, key_pem) = (cert.pem(), key.serialize_pem());
    fs::create_dir_all(dir).map_err(|e| format!("No pude crear {}: {e}", dir.display()))?;
    write_private(&key_path, &key_pem)?;
    fs::write(&cert_path, &cert_pem).map_err(|e| format!("No pude guardar {}: {e}", cert_path.display()))?;
    fs::write(&names_path, format!("{}\n{}\n", not_after.timestamp(), names.join("\n"))).map_err(|e| format!("No pude guardar {}: {e}", names_path.display()))?;
    Ok((cert_pem, key_pem))
}

/// La clave queda legible solo por el usuario del panel.
fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    use std::io::Write;
    options
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("No pude guardar {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autofirmado_se_reutiliza_y_sirve() {
        let dir = std::env::temp_dir().join(format!("tp-tls-{}", rand::random::<u64>()));
        let bind: SocketAddr = "127.0.0.1:9443".parse().unwrap();
        let source = Source::Auto { names: vec!["panel.empresa.local".into()] };
        let first = load(&source, &dir, bind).unwrap();
        let (names, saved) = first.generated.clone().unwrap();
        assert!(names.contains(&"localhost".to_string()) && names.contains(&"panel.empresa.local".to_string()));
        assert_eq!(first.fingerprint.len(), 32 * 3 - 1);
        // Mismo pedido: el mismo certificado.
        assert_eq!(load(&source, &dir, bind).unwrap().fingerprint, first.fingerprint);
        // Un nombre nuevo: otro certificado.
        let other = Source::Auto { names: vec!["otro.local".into()] };
        assert_ne!(load(&other, &dir, bind).unwrap().fingerprint, first.fingerprint);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(saved.join("key.pem")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Los mismos archivos sirven como certificado propio.
        let files = Source::Files { cert: saved.join("cert.pem"), key: saved.join("key.pem") };
        assert!(load(&files, &dir, bind).is_ok());
        let wrong = Source::Files { cert: saved.join("key.pem"), key: saved.join("cert.pem") };
        assert!(load(&wrong, &dir, bind).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
