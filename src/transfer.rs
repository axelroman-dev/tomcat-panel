//! Exportar e importar la configuración del panel, para moverlo a otro servidor o
//! recuperarlo. El archivo lleva instancias, usuarios del panel y alertas; los secretos van
//! cifrados con una clave derivada de una frase que elige la persona, así la clave de
//! cifrado del servidor (secret.key) nunca sale de él.

use crate::secrets::{self, Vault};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};

const FORMAT: &str = "tomcat-panel-export";
const ITERATIONS: u32 = 200_000;
/// Texto conocido cifrado con la frase: si no se descifra, la frase está mal.
const CHECK: &str = "tomcat-panel";
pub const MIN_PASSPHRASE: usize = 10;

/// Arma el archivo de exportación con la configuración en claro que tiene el panel en memoria.
pub fn export(mut config: Value, passphrase: &str, host: &str) -> Result<String, String> {
    if passphrase.chars().count() < MIN_PASSPHRASE {
        return Err(format!("La frase debe tener al menos {MIN_PASSPHRASE} caracteres."));
    }
    let mut salt = [0u8; 16];
    SystemRandom::new().fill(&mut salt).map_err(|_| "No pude generar la sal.".to_string())?;
    let vault = Vault::from_passphrase(passphrase, &salt, ITERATIONS)?;
    vault.seal_config(&mut config);
    let doc = json!({
        "format": FORMAT,
        "version": 1,
        "panel_version": env!("CARGO_PKG_VERSION"),
        "created": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        "host": host,
        "kdf": { "name": "pbkdf2-sha256", "iterations": ITERATIONS, "salt": secrets::hex(&salt) },
        "check": vault.seal(CHECK, "export:check"),
        "config": config,
    });
    serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())
}

/// Lo que dice un archivo exportado, ya descifrado.
#[derive(Debug)]
pub struct Opened {
    pub config: Value,
    pub created: String,
    pub host: String,
    pub panel_version: String,
}

/// Lee un archivo exportado y descifra sus secretos con la frase.
pub fn open(text: &str, passphrase: &str) -> Result<Opened, String> {
    let doc: Value = serde_json::from_str(text).map_err(|_| "El archivo no es una exportación de Tomcat Panel.".to_string())?;
    if doc["format"] != FORMAT {
        return Err("El archivo no es una exportación de Tomcat Panel.".into());
    }
    if doc["version"].as_u64() != Some(1) {
        return Err("El archivo viene de una versión más nueva del panel: actualiza este panel antes de importarlo.".into());
    }
    let kdf = &doc["kdf"];
    let salt = kdf["salt"].as_str().and_then(secrets::unhex).ok_or("El archivo está dañado (sal).")?;
    let iterations = kdf["iterations"].as_u64().filter(|n| (10_000..=10_000_000).contains(n)).ok_or("El archivo está dañado (iteraciones).")? as u32;
    let vault = Vault::from_passphrase(passphrase, &salt, iterations)?;
    let check = doc["check"].as_str().ok_or("El archivo está dañado.")?;
    if vault.unseal(check, "export:check").ok().as_deref() != Some(CHECK) {
        return Err("La frase no es la que se usó al exportar.".into());
    }
    let mut config = doc["config"].clone();
    if !config.is_object() {
        return Err("El archivo está dañado (configuración).".into());
    }
    vault.unseal_config(&mut config)?;
    let s = |k: &str| doc[k].as_str().unwrap_or("").to_string();
    Ok(Opened { config, created: s("created"), host: s("host"), panel_version: s("panel_version") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exporta_e_importa_con_la_frase() {
        let config = json!({"users": [{"username": "admin"}], "alerts": {"smtp": {"host": "smtp.x", "password": "clave-smtp"}},
            "instances": [{"id": "a", "name": "Prod", "manager_password": "m1", "env": [{"name": "DB", "value": "s3", "secret": true}]}]});
        assert!(export(config.clone(), "corta", "h").is_err());
        let text = export(config.clone(), "una frase bastante larga", "servidor-1").unwrap();
        // Los secretos no quedan legibles en el archivo.
        assert!(!text.contains("clave-smtp") && !text.contains("\"m1\"") && !text.contains("\"s3\""), "{text}");
        assert!(open(&text, "otra frase cualquiera").unwrap_err().contains("frase"));
        let back = open(&text, "una frase bastante larga").unwrap();
        assert_eq!(back.config, config);
        assert_eq!(back.host, "servidor-1");
        assert!(open("{}", "x").is_err());
    }
}
