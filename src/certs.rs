//! Vencimiento de los certificados HTTPS de Tomcat. Se leen conectándose al puerto, como
//! un navegador: así sirve para PEM, JKS o PKCS12 sin conocer la clave del almacén.

use serde::Serialize;
use std::{sync::Arc, time::Duration};
use tokio::net::TcpStream;
use tokio_rustls::rustls::{
    self,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
    DigitallySignedStruct, SignatureScheme,
};

#[derive(Clone, Serialize)]
pub struct Cert {
    pub port: u16,
    /// Vence, en segundos Unix.
    pub not_after: i64,
    /// Fecha local de vencimiento, para mostrar.
    pub expires: String,
    /// Días que faltan; negativo si ya venció.
    pub days_left: i64,
    /// CN del certificado, si tiene.
    pub subject: String,
    /// Lo emitió el mismo (autofirmado).
    pub self_signed: bool,
}

/// Se conecta al puerto y lee el certificado que presenta Tomcat.
pub async fn fetch(address: &str, port: u16) -> Result<Cert, String> {
    // ring, igual que el HTTPS del panel (ver tls.rs).
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAny(provider)))
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let host = if address.contains(':') { format!("[{address}]") } else { address.to_string() };
    let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(format!("{host}:{port}")))
        .await
        .map_err(|_| "no respondió".to_string())?
        .map_err(|e| format!("no se pudo conectar: {e}"))?;
    let name = ServerName::try_from("localhost").map_err(|e| e.to_string())?;
    let tls = tokio::time::timeout(Duration::from_secs(5), connector.connect(name, tcp))
        .await
        .map_err(|_| "no respondió el saludo TLS".to_string())?
        .map_err(|e| format!("no respondió con TLS: {e}"))?;
    let der = tls.get_ref().1.peer_certificates().and_then(|c| c.first()).ok_or("no presentó certificado")?;
    let info = parse(der.as_ref()).ok_or("no pude leer el certificado")?;
    let expires = chrono::DateTime::from_timestamp(info.not_after, 0).ok_or("fecha de vencimiento no válida")?.with_timezone(&chrono::Local);
    Ok(Cert {
        port,
        not_after: info.not_after,
        expires: expires.format("%Y-%m-%d").to_string(),
        days_left: days_until(expires, chrono::Local::now()),
        subject: info.subject,
        self_signed: info.self_signed,
    })
}

/// Días de calendario hasta el vencimiento: 0 = vence hoy, negativo = ya venció. Si vence
/// hoy a una hora que ya pasó, cuenta como vencido (-1).
pub fn days_until(expires: chrono::DateTime<chrono::Local>, now: chrono::DateTime<chrono::Local>) -> i64 {
    let days = (expires.date_naive() - now.date_naive()).num_days();
    if days == 0 && expires < now { -1 } else { days }
}

/// Solo se lee el certificado: no se manda nada, así que no hace falta confiar en él.
#[derive(Debug)]
struct AcceptAny(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(&self, _: &CertificateDer, _: &[CertificateDer], _: &ServerName, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

pub struct Info {
    pub not_after: i64,
    pub subject: String,
    pub self_signed: bool,
}

/// Lee un elemento DER: (etiqueta, contenido, resto).
fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = b.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (first as usize, rest)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        (rest[..n].iter().fold(0usize, |a, &x| (a << 8) | x as usize), &rest[n..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

/// Lo que importa de un certificado X.509: vencimiento, CN y si es autofirmado.
pub fn parse(der: &[u8]) -> Option<Info> {
    let (_, cert, _) = tlv(der)?;
    let (_, tbs, _) = tlv(cert)?;
    let mut rest = tbs;
    // [0] versión, opcional.
    if rest.first() == Some(&0xa0) {
        rest = tlv(rest)?.2;
    }
    let (_, _serial, r) = tlv(rest)?;
    let (_, _sig, r) = tlv(r)?;
    let (_, issuer, r) = tlv(r)?;
    let (_, validity, r) = tlv(r)?;
    let (_, subject, _) = tlv(r)?;
    let (_, _not_before, v) = tlv(validity)?;
    let (tag, not_after, _) = tlv(v)?;
    Some(Info { not_after: time(tag, not_after)?, subject: common_name(subject).unwrap_or_default(), self_signed: issuer == subject })
}

/// UTCTime (AAMMDDhhmmssZ) o GeneralizedTime (AAAAMMDDhhmmssZ).
fn time(tag: u8, v: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(v).ok()?.trim_end_matches('Z');
    let full = match tag {
        0x17 => {
            let yy: i32 = s.get(..2)?.parse().ok()?;
            format!("{}{s}", if yy >= 50 { "19" } else { "20" })
        }
        0x18 => s.to_string(),
        _ => return None,
    };
    let t = chrono::NaiveDateTime::parse_from_str(full.get(..14)?, "%Y%m%d%H%M%S").ok()?;
    Some(t.and_utc().timestamp())
}

/// El CN (2.5.4.3) de un nombre X.500.
fn common_name(name: &[u8]) -> Option<String> {
    let mut sets = name;
    while let Some((_, set, rest)) = tlv(sets) {
        let mut items = set;
        while let Some((_, attr, more)) = tlv(items) {
            let (_, oid, value) = tlv(attr)?;
            if oid == [0x55, 0x04, 0x03] {
                let (_, v, _) = tlv(value)?;
                return Some(String::from_utf8_lossy(v).into_owned());
            }
            items = more;
        }
        sets = rest;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lee_vencimiento_y_nombre() {
        let mut params = rcgen::CertificateParams::new(vec!["tomcat.local".into()]).unwrap();
        params.distinguished_name.push(rcgen::DnType::CommonName, "tomcat.local");
        params.not_after = rcgen::date_time_ymd(2031, 3, 9);
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.clone().self_signed(&key).unwrap();
        let info = parse(cert.der()).unwrap();
        assert_eq!(info.not_after, chrono::NaiveDate::from_ymd_opt(2031, 3, 9).unwrap().and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp());
        assert_eq!(info.subject, "tomcat.local");
        assert!(info.self_signed);
        // GeneralizedTime, para fechas desde 2050.
        params.not_after = rcgen::date_time_ymd(2051, 1, 2);
        let info = parse(params.self_signed(&key).unwrap().der()).unwrap();
        assert_eq!(chrono::DateTime::from_timestamp(info.not_after, 0).unwrap().format("%Y-%m-%d").to_string(), "2051-01-02");
        assert!(parse(b"basura").is_none());
    }

    #[test]
    fn dias_de_calendario() {
        use chrono::TimeZone;
        let at = |d, h| chrono::Local.with_ymd_and_hms(2027, 1, d, h, 0, 0).unwrap();
        assert_eq!(days_until(at(15, 9), at(5, 23)), 10);
        assert_eq!(days_until(at(6, 1), at(5, 23)), 1);
        assert_eq!(days_until(at(5, 23), at(5, 8)), 0);
        assert_eq!(days_until(at(5, 7), at(5, 8)), -1);
        assert_eq!(days_until(at(2, 7), at(5, 8)), -3);
    }
}
