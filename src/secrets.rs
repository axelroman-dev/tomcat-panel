//! Secretos cifrados en config.json: la contraseña del Manager, las variables marcadas como
//! secreto y las credenciales de las alertas (SMTP, webhook y Telegram). AES-256-GCM con una clave
//! aparte (por defecto panel-data/secret.key, o la que se indique con --key-file). En memoria
//! están en claro; solo se cifran al escribir el archivo.
//!
//! Protege config.json cuando se copia sin la clave: un respaldo, un adjunto, una captura.
//! Quien tenga la carpeta completa, con la clave, los puede descifrar: para eso, la clave
//! se guarda en otro lado con --key-file.

use ring::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN},
    rand::{SecureRandom, SystemRandom},
};
use std::{fs, path::Path};

/// Prefijo de un valor cifrado; lo demás se lee como texto plano (configuraciones anteriores).
const PREFIX: &str = "enc:v1:";

pub struct Vault {
    key: LessSafeKey,
}

pub fn is_sealed(value: &str) -> bool {
    value.starts_with(PREFIX)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

impl Vault {
    fn from_bytes(bytes: &[u8]) -> Result<Vault, String> {
        let key = UnboundKey::new(&AES_256_GCM, bytes).map_err(|_| "La clave de cifrado no tiene 32 bytes.".to_string())?;
        Ok(Vault { key: LessSafeKey::new(key) })
    }

    /// Una clave derivada de una frase (PBKDF2-HMAC-SHA256), para los archivos exportados.
    pub fn from_passphrase(passphrase: &str, salt: &[u8], iterations: u32) -> Result<Vault, String> {
        let rounds = std::num::NonZeroU32::new(iterations).ok_or("Iteraciones no válidas.")?;
        let mut bytes = [0u8; 32];
        ring::pbkdf2::derive(ring::pbkdf2::PBKDF2_HMAC_SHA256, rounds, salt, passphrase.as_bytes(), &mut bytes);
        Vault::from_bytes(&bytes)
    }

    /// Lee la clave, o la crea si no existe. `needed` = config.json ya tiene valores cifrados:
    /// sin la clave no se podrían leer, así que no se genera otra encima.
    pub fn open(path: &Path, needed: bool) -> Result<Vault, String> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let bytes = unhex(text.trim()).filter(|b| b.len() == 32).ok_or(format!("{} no es una clave válida (64 caracteres hexadecimales).", path.display()))?;
                Vault::from_bytes(&bytes)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !needed => {
                let mut bytes = [0u8; 32];
                SystemRandom::new().fill(&mut bytes).map_err(|_| "No pude generar la clave de cifrado.".to_string())?;
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir).map_err(|e| format!("No pude crear {}: {e}", dir.display()))?;
                }
                write_new_private(path, &format!("{}\n", hex(&bytes))).map_err(|e| format!("No pude guardar la clave en {}: {e}", path.display()))?;
                Vault::from_bytes(&bytes)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
                "Falta la clave de cifrado {}: config.json tiene secretos cifrados con ella. Restáurala desde tu respaldo, o indica dónde está con --key-file.",
                path.display()
            )),
            Err(e) => Err(format!("No pude leer la clave {}: {e}", path.display())),
        }
    }

    /// `aad` ata el valor a su lugar (instancia y campo): copiado a otro campo, no se descifra.
    pub fn seal(&self, plain: &str, aad: &str) -> String {
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).expect("generador de números aleatorios del sistema");
        let mut data = plain.as_bytes().to_vec();
        self.key
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(aad.as_bytes()), &mut data)
            .expect("AES-GCM no falla al cifrar");
        format!("{PREFIX}{}{}", hex(&nonce), hex(&data))
    }

    /// Un valor sin el prefijo se devuelve tal cual: viene de antes del cifrado.
    pub fn unseal(&self, value: &str, aad: &str) -> Result<String, String> {
        let Some(rest) = value.strip_prefix(PREFIX) else { return Ok(value.to_string()) };
        let bytes = unhex(rest).filter(|b| b.len() >= NONCE_LEN + aead::AES_256_GCM.tag_len()).ok_or("valor cifrado dañado")?;
        let (nonce, sealed) = bytes.split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| "valor cifrado dañado")?;
        let mut data = sealed.to_vec();
        let plain = self.key.open_in_place(nonce, Aad::from(aad.as_bytes()), &mut data).map_err(|_| "no se descifra con esta clave")?;
        String::from_utf8(plain.to_vec()).map_err(|_| "valor cifrado dañado".to_string())
    }
}

/// Los secretos de config.json: (lugar, para el aad; descripción, para los mensajes; valor).
fn secrets_in(config: &mut serde_json::Value) -> Vec<(String, String, &mut serde_json::Value)> {
    let mut out = Vec::new();
    let Some(root) = config.as_object_mut() else { return out };
    for (key, section) in root.iter_mut() {
        match key.as_str() {
            "alerts" => {
                // Uno por uno: cada get_mut toma prestada la sección entera.
                let Some(alerts) = section.as_object_mut() else { continue };
                for (key, value) in alerts.iter_mut() {
                    let (field, aad, what) = match key.as_str() {
                        "smtp" => ("password", "alertas:smtp", "contraseña de SMTP"),
                        // La URL de Slack o Teams lleva el token del canal.
                        "webhook" => ("url", "alertas:webhook", "URL del webhook"),
                        "telegram" => ("token", "alertas:telegram", "token del bot de Telegram"),
                        _ => continue,
                    };
                    if let Some(v) = value.get_mut(field).filter(|v| v.as_str().is_some_and(|s| !s.is_empty())) {
                        out.push((aad.to_string(), what.to_string(), v));
                    }
                }
            }
            "instances" => {
                for inst in section.as_array_mut().into_iter().flatten() {
                    instance_secrets(inst, &mut out);
                }
            }
            _ => {}
        }
    }
    out
}

fn instance_secrets<'a>(inst: &'a mut serde_json::Value, out: &mut Vec<(String, String, &'a mut serde_json::Value)>) {
    let id = inst.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let name = inst.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let Some(obj) = inst.as_object_mut() else { return };
    for (key, value) in obj.iter_mut() {
        if key == "manager_password" && value.as_str().is_some_and(|v| !v.is_empty()) {
            out.push((format!("instancia:{id}:manager"), format!("{name}: contraseña del Manager"), value));
        } else if key == "env" {
            for var in value.as_array_mut().into_iter().flatten() {
                if var.get("secret").and_then(|v| v.as_bool()) != Some(true) {
                    continue;
                }
                let var_name = var.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if let Some(v) = var.get_mut("value") {
                    out.push((format!("instancia:{id}:env:{var_name}"), format!("{name}: secreto {var_name}"), v));
                }
            }
        }
    }
}

impl Vault {
    /// Cifra los secretos del config.json que se va a escribir.
    pub fn seal_config(&self, config: &mut serde_json::Value) {
        for (aad, _, value) in secrets_in(config) {
            if let Some(plain) = value.as_str().filter(|v| !is_sealed(v)) {
                *value = serde_json::Value::String(self.seal(plain, &aad));
            }
        }
    }

    /// Descifra los secretos del config.json leído. Devuelve cuántos estaban en texto plano
    /// (de antes del cifrado), para guardarlos cifrados enseguida.
    pub fn unseal_config(&self, config: &mut serde_json::Value) -> Result<usize, String> {
        let mut plain = 0;
        for (aad, what, value) in secrets_in(config) {
            let Some(text) = value.as_str() else { continue };
            if !is_sealed(text) {
                plain += 1;
                continue;
            }
            let open = self.unseal(text, &aad).map_err(|e| format!("No pude descifrar «{what}»: {e}. ¿Es la clave correcta?"))?;
            *value = serde_json::Value::String(open);
        }
        Ok(plain)
    }
}

/// ¿config.json ya tiene secretos cifrados? Entonces la clave tiene que existir.
pub fn has_sealed(config: &mut serde_json::Value) -> bool {
    secrets_in(config).iter().any(|(_, _, v)| v.as_str().is_some_and(is_sealed))
}

/// Crea el archivo solo si no existe, legible solo por el usuario del panel.
fn write_new_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cifra_y_descifra() {
        let dir = std::env::temp_dir().join(format!("tp-vault-{}", rand::random::<u64>()));
        let path = dir.join("secret.key");
        assert!(Vault::open(&path, true).err().unwrap().contains("Falta la clave"));
        let vault = Vault::open(&path, false).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let sealed = vault.seal("clave ñ", "instancia:a:manager");
        assert!(is_sealed(&sealed) && !sealed.contains("clave"));
        assert_ne!(vault.seal("clave ñ", "instancia:a:manager"), sealed, "cada cifrado usa otro nonce");
        // Abrir otra vez lee la misma clave.
        let again = Vault::open(&path, true).unwrap();
        assert_eq!(again.unseal(&sealed, "instancia:a:manager").unwrap(), "clave ñ");
        // En otro lugar, o con otra clave, no se descifra.
        assert!(again.unseal(&sealed, "instancia:b:manager").is_err());
        assert!(Vault::from_bytes(&[7u8; 32]).unwrap().unseal(&sealed, "instancia:a:manager").is_err());
        // Un valor de antes del cifrado se lee tal cual.
        assert_eq!(again.unseal("plano", "x").unwrap(), "plano");
        // config.json completo: solo los secretos se cifran, y vuelven igual.
        let original = serde_json::json!({"users": [], "alerts": {"smtp": {"host": "smtp.x", "password": "smtp-clave"}, "webhook": {"kind": "slack", "url": "https://hooks.slack.com/services/T/B/hook-secreto"}, "telegram": {"token": "123:bot-secreto", "chat_id": "-100"}}, "instances": [{"id": "a", "name": "Prod", "manager_user": "tomcat-panel", "manager_password": "m1",
            "env": [{"name": "DB_URL", "value": "jdbc:x", "secret": false}, {"name": "DB_PASS", "value": "s3", "secret": true}]}]});
        let mut config = original.clone();
        assert!(!has_sealed(&mut config));
        again.seal_config(&mut config);
        let text = config.to_string();
        assert!(!text.contains("\"m1\"") && !text.contains("\"s3\"") && !text.contains("smtp-clave") && text.contains("jdbc:x"), "{text}");
        assert!(!text.contains("hook-secreto") && !text.contains("bot-secreto") && text.contains("\"-100\""), "{text}");
        assert!(has_sealed(&mut config));
        assert_eq!(again.unseal_config(&mut config).unwrap(), 0);
        assert_eq!(config, original);
        let mut plain = original.clone();
        assert_eq!(again.unseal_config(&mut plain).unwrap(), 5);
        // Un secreto copiado a otro lugar no se descifra.
        let mut moved = original.clone();
        again.seal_config(&mut moved);
        let pass = moved["instances"][0]["manager_password"].clone();
        moved["instances"][0]["env"][1]["value"] = pass;
        assert!(again.unseal_config(&mut moved).unwrap_err().contains("Prod: secreto DB_PASS"));
        fs::write(&path, "no es una clave").unwrap();
        assert!(Vault::open(&path, false).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
