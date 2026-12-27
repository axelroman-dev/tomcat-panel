//! Tokens para desplegar desde CI/CD (Jenkins, GitHub Actions) sin usuario ni contraseña.
//! Cada token tiene un nombre y las instancias en las que puede desplegar, y solo sirve para
//! eso. El panel guarda su SHA-256: el token se muestra una sola vez, al crearlo.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Prefijo de los tokens: se reconocen a simple vista en un log o un secreto de CI.
pub const PREFIX: &str = "tp_";

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct ApiToken {
    pub id: String,
    pub name: String,
    /// SHA-256 del token, en hexadecimal.
    pub hash: String,
    /// Los últimos 4 caracteres, para reconocerlo.
    pub hint: String,
    /// Instancias en las que puede desplegar. Vacío con `all`: todas.
    #[serde(default)]
    pub instances: Vec<String>,
    #[serde(default)]
    pub all: bool,
    pub created: String,
    pub created_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<String>,
}

impl ApiToken {
    pub fn allows(&self, instance: &str) -> bool {
        self.all || self.instances.iter().any(|i| i == instance)
    }
}

pub fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// Crea un token nuevo: devuelve el registro que se guarda y el token, que solo se muestra ahora.
pub fn create(name: &str, instances: Vec<String>, all: bool, by: &str, random: &str) -> (ApiToken, String) {
    let token = format!("{PREFIX}{random}");
    let record = ApiToken {
        id: random.chars().take(10).collect::<String>().to_lowercase(),
        name: name.to_string(),
        hash: hash(&token),
        hint: token.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect(),
        instances,
        all,
        created: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
        created_by: by.to_string(),
        last_used: None,
    };
    (record, token)
}

/// El nombre de un token: corto, para el historial («token:NOMBRE»).
pub fn check_name(name: &str) -> Result<(), String> {
    let ok = (1..=40).contains(&name.chars().count()) && name.chars().all(|c| c.is_alphanumeric() || " ._-".contains(c));
    if ok { Ok(()) } else { Err("El nombre lleva de 1 a 40 letras, números, espacios, punto, guion o guion bajo.".into()) }
}

/// Busca el token que corresponde al encabezado `Authorization: Bearer ...`.
pub fn find<'a>(tokens: &'a [ApiToken], header: Option<&str>) -> Option<&'a ApiToken> {
    let given = header?.strip_prefix("Bearer ")?.trim();
    if !given.starts_with(PREFIX) {
        return None;
    }
    let h = hash(given);
    // Se comparan hashes de largo fijo, así que no hace falta comparación en tiempo constante.
    tokens.iter().find(|t| t.hash == h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crea_y_reconoce_un_token() {
        let (rec, token) = create("jenkins", vec!["a".into()], false, "admin", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcd");
        assert!(token.starts_with("tp_") && token.ends_with("abcd"));
        assert_eq!(rec.hint, "abcd");
        assert!(!rec.hash.contains("AbCd"));
        let list = vec![rec];
        assert!(find(&list, Some(&format!("Bearer {token}"))).is_some());
        assert!(find(&list, Some("Bearer tp_otro")).is_none());
        assert!(find(&list, Some(&token)).is_none());
        assert!(find(&list, None).is_none());
        assert!(list[0].allows("a") && !list[0].allows("b"));
        assert!(check_name("GitHub Actions").is_ok() && check_name("").is_err() && check_name("a/b").is_err());
    }
}
