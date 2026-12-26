//! Claves de tomcat-users.xml guardadas con hash, en el mismo formato que Tomcat
//! (`sal$iteraciones$hash`, en hexadecimal). Tomcat las compara con el CredentialHandler
//! del UserDatabaseRealm en server.xml.

use crate::provision::{replace_ranges, xml_escape};
use std::num::NonZeroU32;

/// Lo que agrega el panel al activar las claves con hash. PBKDF2 con SHA-512, lento a propósito
/// para que una clave robada no se pueda adivinar por fuerza bruta.
pub const HANDLER: &str = r#"<CredentialHandler className="org.apache.catalina.realm.SecretKeyCredentialHandler" algorithm="PBKDF2WithHmacSHA512" iterations="100000" keyLength="256" saltLength="16"/>"#;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pbkdf2 {
    Sha1,
    Sha256,
    Sha512,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Digest {
    Sha256,
    Sha512,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Handler {
    SecretKey { algorithm: Pbkdf2, iterations: u32, key_bits: u32, salt_len: usize },
    Digest { algorithm: Digest, iterations: u32, salt_len: usize },
}

/// Cómo compara las claves el Realm de server.xml.
#[derive(Debug, PartialEq)]
pub enum Realm {
    /// Texto plano: lo que trae Tomcat.
    Plain,
    Hashed(Handler),
    /// Con hash, pero de un tipo que el panel no sabe generar.
    Unsupported(String),
    /// No hay UserDatabaseRealm (por ejemplo, usuarios en una base de datos o LDAP).
    Missing,
}

fn realm_node<'a, 'i>(doc: &'a roxmltree::Document<'i>) -> Option<roxmltree::Node<'a, 'i>> {
    doc.descendants().find(|n| n.has_tag_name("Realm") && n.attribute("className").is_some_and(|c| c.ends_with(".UserDatabaseRealm")))
}

fn parse_xml(text: &str) -> Result<roxmltree::Document<'_>, String> {
    roxmltree::Document::parse_with_options(text, roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() })
        .map_err(|e| format!("server.xml no es válido: {e}"))
}

pub fn realm_of(server_xml: &str) -> Realm {
    let Ok(doc) = parse_xml(server_xml) else { return Realm::Missing };
    let Some(realm) = realm_node(&doc) else { return Realm::Missing };
    if let Some(d) = realm.attribute("digest").filter(|d| !d.is_empty()) {
        return Realm::Unsupported(format!("digest=\"{d}\" en el Realm (forma antigua)"));
    }
    let Some(handler) = realm.children().find(|c| c.has_tag_name("CredentialHandler")) else { return Realm::Plain };
    // NestedCredentialHandler acepta varios: alcanza con generar claves para uno de ellos.
    let candidates: Vec<_> = if handler.attribute("className").is_some_and(|c| c.ends_with(".NestedCredentialHandler")) {
        handler.children().filter(|c| c.has_tag_name("CredentialHandler")).collect()
    } else {
        vec![handler]
    };
    let mut why = String::new();
    let mut plain = false;
    for c in candidates {
        match one_handler(&c) {
            Ok(Some(h)) => return Realm::Hashed(h),
            Ok(None) => plain = true,
            Err(e) => why = e,
        }
    }
    if plain { Realm::Plain } else { Realm::Unsupported(why) }
}

/// Ok(None) = un MessageDigestCredentialHandler sin algoritmo, que compara en texto plano.
fn one_handler(n: &roxmltree::Node) -> Result<Option<Handler>, String> {
    let class = n.attribute("className").unwrap_or("");
    let number = |name: &str, default: u32| -> Result<u32, String> {
        match n.attribute(name) {
            None => Ok(default),
            Some(v) => v.trim().parse::<u32>().ok().filter(|v| *v > 0).ok_or(format!("{name}=\"{v}\" no es un número válido")),
        }
    };
    let algorithm = n.attribute("algorithm").unwrap_or("").trim();
    if class.ends_with(".SecretKeyCredentialHandler") {
        // Valores por defecto de Tomcat.
        let algorithm = match if algorithm.is_empty() { "PBKDF2WithHmacSHA1" } else { algorithm } {
            "PBKDF2WithHmacSHA1" => Pbkdf2::Sha1,
            "PBKDF2WithHmacSHA256" => Pbkdf2::Sha256,
            "PBKDF2WithHmacSHA512" => Pbkdf2::Sha512,
            other => return Err(format!("el algoritmo {other}")),
        };
        let key_bits = number("keyLength", 160)?;
        if !key_bits.is_multiple_of(8) {
            return Err("keyLength que no es múltiplo de 8".into());
        }
        return Ok(Some(Handler::SecretKey { algorithm, iterations: number("iterations", 20000)?, key_bits, salt_len: number("saltLength", 32)? as usize }));
    }
    if class.ends_with(".MessageDigestCredentialHandler") {
        if algorithm.is_empty() {
            return Ok(None);
        }
        let algorithm = match algorithm.to_ascii_uppercase().as_str() {
            "SHA-256" => Digest::Sha256,
            "SHA-512" => Digest::Sha512,
            other => return Err(format!("el algoritmo {other}")),
        };
        return Ok(Some(Handler::Digest { algorithm, iterations: number("iterations", 1)?, salt_len: number("saltLength", 32)? as usize }));
    }
    Err(format!("el CredentialHandler {class}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

impl Handler {
    /// La clave como la guarda Tomcat, con una sal nueva.
    pub fn hash(&self, password: &str) -> String {
        let iterations = match self {
            Handler::SecretKey { iterations, .. } | Handler::Digest { iterations, .. } => *iterations,
        };
        self.hash_with(password, iterations)
    }

    /// Con otra cantidad de iteraciones: Tomcat lee las de cada clave, no las del handler.
    /// Sirve para el usuario del panel, que tiene una clave aleatoria larga y entra al Manager
    /// a cada rato: cada iteración de más es CPU de Tomcat en cada petición.
    pub fn hash_with(&self, password: &str, iterations: u32) -> String {
        let salt_len = match self {
            Handler::SecretKey { salt_len, .. } | Handler::Digest { salt_len, .. } => *salt_len,
        };
        let salt: Vec<u8> = (0..salt_len).map(|_| rand::random::<u8>()).collect();
        format!("{}${iterations}${}", hex(&salt), hex(&self.derive(password, &salt, iterations, None)))
    }

    fn derive(&self, password: &str, salt: &[u8], iterations: u32, out_len: Option<usize>) -> Vec<u8> {
        let iterations = iterations.max(1);
        match self {
            Handler::SecretKey { algorithm, key_bits, .. } => {
                let algorithm = match algorithm {
                    Pbkdf2::Sha1 => ring::pbkdf2::PBKDF2_HMAC_SHA1,
                    Pbkdf2::Sha256 => ring::pbkdf2::PBKDF2_HMAC_SHA256,
                    Pbkdf2::Sha512 => ring::pbkdf2::PBKDF2_HMAC_SHA512,
                };
                let mut out = vec![0u8; out_len.unwrap_or(*key_bits as usize / 8)];
                ring::pbkdf2::derive(algorithm, NonZeroU32::new(iterations).unwrap(), salt, password.as_bytes(), &mut out);
                out
            }
            // Como ConcurrentMessageDigest de Tomcat: hash(sal + clave), y luego hash del
            // resultado tantas veces como iteraciones haya.
            Handler::Digest { algorithm, .. } => {
                fn run<D: sha2::Digest>(salt: &[u8], password: &[u8], iterations: u32) -> Vec<u8> {
                    let mut d = D::new();
                    d.update(salt);
                    d.update(password);
                    let mut out = d.finalize().to_vec();
                    for _ in 1..iterations {
                        out = D::digest(&out).to_vec();
                    }
                    out
                }
                match algorithm {
                    Digest::Sha256 => run::<sha2::Sha256>(salt, password.as_bytes(), iterations),
                    Digest::Sha512 => run::<sha2::Sha512>(salt, password.as_bytes(), iterations),
                }
            }
        }
    }

    #[cfg(test)]
    /// ¿La clave coincide con lo guardado? Igual que Tomcat: sal, iteraciones y largo salen de lo guardado.
    pub fn verify(&self, password: &str, stored: &str) -> bool {
        let mut parts = stored.splitn(3, '$');
        let (Some(salt), Some(iterations), Some(expected)) = (parts.next(), parts.next(), parts.next()) else { return false };
        let (Some(salt), Ok(iterations), Some(expected)) = (unhex(salt), iterations.parse::<u32>(), unhex(expected)) else { return false };
        let got = self.derive(password, &salt, iterations, Some(expected.len()));
        got == expected
    }
}

/// server.xml con el CredentialHandler del panel dentro del UserDatabaseRealm.
pub fn enable(server_xml: &str) -> Result<String, String> {
    let doc = parse_xml(server_xml)?;
    let realm = realm_node(&doc).ok_or("server.xml no tiene un UserDatabaseRealm: los usuarios no salen de tomcat-users.xml.")?;
    if realm.children().any(|c| c.has_tag_name("CredentialHandler")) {
        return Err("El Realm ya tiene un CredentialHandler.".into());
    }
    let range = realm.range();
    let tag = &server_xml[range.clone()];
    // Sangría de la línea del Realm, para que el handler quede un nivel más adentro.
    let line_start = server_xml[..range.start].rfind('\n').map_or(0, |i| i + 1);
    let indent: String = server_xml[line_start..range.start].chars().take_while(|c| c.is_whitespace()).collect();
    let inner = format!("\n{indent}  <!-- Claves con hash, activado por tomcat-panel. -->\n{indent}  {HANDLER}\n{indent}");
    let new = if let Some(open) = tag.strip_suffix("/>") {
        format!("{}>{inner}</Realm>", open.trim_end())
    } else {
        let close = tag.rfind("</").ok_or("No encontré el cierre del Realm.")?;
        let body = tag[..close].trim_end();
        format!("{body}{inner}{}", &tag[close..])
    };
    Ok(replace_ranges(server_xml, vec![(range, new)]))
}

/// ¿Tiene la forma sal$iteraciones$hash, en hexadecimal?
pub fn looks_hashed(value: &str) -> bool {
    let parts: Vec<&str> = value.split('$').collect();
    let is_hex = |s: &str| s.len().is_multiple_of(2) && s.chars().all(|c| c.is_ascii_hexdigit());
    parts.len() == 3 && is_hex(parts[0]) && !parts[1].is_empty() && parts[1].chars().all(|c| c.is_ascii_digit()) && parts[2].len() >= 32 && is_hex(parts[2])
}

pub struct HashedUsers {
    pub text: String,
    pub hashed: usize,
    /// Ya tenían forma de hash: se dejan como estaban.
    pub kept: Vec<String>,
}

/// tomcat-users.xml con las claves en texto plano pasadas a hash. `known` trae las claves que
/// el panel ya conoce (la de su usuario): se usan esas, con una sola iteración (ver `hash_with`).
pub fn hash_all(users_xml: &str, handler: &Handler, known: &[(String, String)]) -> Result<HashedUsers, String> {
    let doc = roxmltree::Document::parse(users_xml).map_err(|e| format!("tomcat-users.xml no es válido: {e}"))?;
    let mut edits = Vec::new();
    let mut kept = Vec::new();
    for user in doc.root_element().children().filter(|n| n.has_tag_name("user")) {
        let Some(attr) = user.attribute_node("password") else { continue };
        let name = user.attribute("username").or(user.attribute("name")).unwrap_or("");
        let hashed = match known.iter().find(|(u, _)| u == name) {
            Some((_, password)) => handler.hash_with(password, 1),
            None if looks_hashed(attr.value()) => {
                kept.push(name.to_string());
                continue;
            }
            None => handler.hash(attr.value()),
        };
        edits.push((attr.range_value(), xml_escape(&hashed)));
    }
    Ok(HashedUsers { hashed: edits.len(), text: replace_ranges(users_xml, edits), kept })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = r#"<Server port="8005">
  <Service name="Catalina">
    <Engine name="Catalina" defaultHost="localhost">
      <Realm className="org.apache.catalina.realm.LockOutRealm">
        <Realm className="org.apache.catalina.realm.UserDatabaseRealm"
               resourceName="UserDatabase"/>
      </Realm>
    </Engine>
  </Service>
</Server>"#;

    #[test]
    fn activa_y_reconoce_el_handler() {
        assert_eq!(realm_of(SERVER), Realm::Plain);
        let on = enable(SERVER).unwrap();
        assert!(on.contains("resourceName=\"UserDatabase\">\n          <!-- Claves con hash"), "{on}");
        assert!(on.contains(&format!("          {HANDLER}\n        </Realm>\n      </Realm>")), "{on}");
        let Realm::Hashed(h) = realm_of(&on) else { panic!("{:?}", realm_of(&on)) };
        assert_eq!(h, Handler::SecretKey { algorithm: Pbkdf2::Sha512, iterations: 100000, key_bits: 256, salt_len: 16 });
        assert!(enable(&on).is_err());
        let md5 = SERVER.replace("resourceName=\"UserDatabase\"/>", "resourceName=\"UserDatabase\"><CredentialHandler className=\"org.apache.catalina.realm.MessageDigestCredentialHandler\" algorithm=\"MD5\"/></Realm>");
        assert!(matches!(realm_of(&md5), Realm::Unsupported(_)));
        assert_eq!(realm_of("<Server/>"), Realm::Missing);
    }

    #[test]
    fn genera_y_verifica_claves() {
        let pbkdf2 = Handler::SecretKey { algorithm: Pbkdf2::Sha512, iterations: 1000, key_bits: 256, salt_len: 16 };
        // Generadas con bin/digest.sh de Tomcat 10.1.63: el panel tiene que aceptarlas tal cual.
        assert!(pbkdf2.verify("clave ñ", "4eee3c46ad045018f417bcbba54a5ae8$1000$1a08c1fe3595bdeeb8735bf220415f7ef69490fa0be66b1236b99312b7bdd3b9"));
        let sha1 = Handler::SecretKey { algorithm: Pbkdf2::Sha1, iterations: 20000, key_bits: 160, salt_len: 32 };
        assert!(sha1.verify("x", "d44fd869714afc929bd93dc46646e40aef2b63e23143ef7cb41e203f55a17f07$10$7bf16dc9891d0e2f768e67fbcc97a866b488f7f7"));
        let sha256 = Handler::Digest { algorithm: Digest::Sha256, iterations: 1, salt_len: 32 };
        assert!(sha256.verify("clave ñ", "425d610305412a7d$3$558b2e28ce355a4c603d8e47e8ef06635f4500de49058156a487a54fb874cca6"));
        let sha512 = Handler::Digest { algorithm: Digest::Sha512, iterations: 1, salt_len: 32 };
        assert!(sha512.verify("x", "8dabaf96$1$dde14a19a85e93add4c8ea0f46b9dfca1bfcd556463ffe118a2c35fdbcc1ce47d7b342174e6bb37fb45536f89d21a3f6c928994f73e440f228aaff953d8f9b6b"));
        for h in [
            pbkdf2.clone(),
            Handler::SecretKey { algorithm: Pbkdf2::Sha1, iterations: 10, key_bits: 160, salt_len: 32 },
            Handler::Digest { algorithm: Digest::Sha256, iterations: 1, salt_len: 32 },
            Handler::Digest { algorithm: Digest::Sha512, iterations: 3, salt_len: 8 },
        ] {
            let stored = h.hash("clave ñ");
            assert!(h.verify("clave ñ", &stored), "{h:?} {stored}");
            assert!(!h.verify("otra", &stored));
            assert_ne!(h.hash("clave ñ"), stored, "la sal cambia");
            assert!(h.verify("x", &h.hash_with("x", 1)));
        }
        let old = pbkdf2.hash("vieja");
        let file = format!("<tomcat-users>\n  <user username=\"ana\" password=\"a&amp;1\" roles=\"r\"/>\n  <user username=\"tomcat-panel\" password=\"{old}\" roles=\"r\"/>\n  <user username=\"luis\" password=\"{old}\"/>\n</tomcat-users>");
        let r = hash_all(&file, &pbkdf2, &[("tomcat-panel".into(), "p".into())]).unwrap();
        assert_eq!((r.hashed, r.kept.clone()), (2, vec!["luis".to_string()]));
        let out = r.text;
        assert!(out.contains(&format!("username=\"luis\" password=\"{old}\"")));
        assert!(looks_hashed(&old) && !looks_hashed("a$1$b") && !looks_hashed("clave"));
        let doc = roxmltree::Document::parse(&out).unwrap();
        let pw = |u: &str| doc.descendants().find(|n| n.attribute("username") == Some(u)).unwrap().attribute("password").unwrap().to_string();
        assert!(pbkdf2.verify("a&1", &pw("ana")) && pw("ana").contains("$1000$"));
        assert!(pbkdf2.verify("p", &pw("tomcat-panel")) && pw("tomcat-panel").contains("$1$"));
    }
}
