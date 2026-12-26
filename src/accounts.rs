//! Usuarios del panel y sus roles. Cada petición se revisa contra el rol de quien la hace:
//! la interfaz solo oculta botones, pero quien decide es el servidor.

use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::http::Method;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// En orden de menos a más permisos: un rol puede todo lo de los anteriores.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Operator,
    Admin,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Viewer => "Solo lectura",
            Role::Operator => "Operador",
            Role::Admin => "Admin",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub username: String,
    pub hash: String,
    pub role: Role,
    /// Tiene una contraseña temporal: debe cambiarla antes de usar el panel.
    #[serde(default)]
    pub must_change: bool,
}

pub const MIN_PASSWORD: usize = 10;

pub fn hash(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default().hash_password(password.as_bytes(), &salt).unwrap().to_string()
}

pub fn verify(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

/// Para un usuario que no existe se revisa igual contra este hash: así la respuesta tarda lo
/// mismo y no delata qué nombres existen.
pub fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| hash("no-es-una-contraseña"))
}

pub fn check_username(name: &str) -> Result<(), String> {
    let ok = name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if name.is_empty() || name.len() > 40 || !ok {
        return Err("El usuario solo puede llevar letras sin tildes, números, punto, guion y guion bajo (hasta 40).".into());
    }
    Ok(())
}

pub fn check_password(password: &str) -> Result<(), String> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(format!("La contraseña necesita al menos {MIN_PASSWORD} caracteres."));
    }
    Ok(())
}

/// Lo que se puede hacer aunque la contraseña sea temporal: ver quién soy, cambiarla y salir.
pub fn allowed_while_temporary(path: &str) -> bool {
    matches!(path, "/me" | "/me/password" | "/logout")
}

/// El rol mínimo para una petición (la ruta va sin el prefijo /api).
pub fn required(method: &Method, path: &str, query: &str) -> Role {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    if parts.first() == Some(&"panel-users") {
        return Role::Admin;
    }
    if matches!(path, "/me" | "/me/password" | "/logout") {
        return Role::Viewer;
    }
    // Lo que hay bajo /instances/{id}/...
    let rest: &[&str] = if parts.first() == Some(&"instances") && parts.len() > 2 { &parts[2..] } else { &[] };
    if method == Method::GET || method == Method::HEAD {
        // Los archivos de conf/ pueden tener contraseñas (tomcat-users.xml, almacenes de claves).
        return if rest.first() == Some(&"conf") { Role::Operator } else { Role::Viewer };
    }
    let operator = match rest {
        ["action", _] | ["apps", "reload"] | ["apps", "power", _] | ["sessions", "expire"] => true,
        ["upload"] | ["upload", _] | ["restore"] => true,
        // Quitar una app guarda un respaldo; borrarla para siempre es de admin.
        ["apps"] if *method == Method::DELETE => !query.split('&').any(|p| p == "forever=true" || p == "forever"),
        _ => false,
    };
    if operator { Role::Operator } else { Role::Admin }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permisos_por_rol() {
        let get = Method::GET;
        let post = Method::POST;
        assert_eq!(required(&get, "/instances", ""), Role::Viewer);
        assert_eq!(required(&get, "/instances/a/logs/stream", "file=x"), Role::Viewer);
        assert_eq!(required(&get, "/instances/a/conf/file", "path=conf/tomcat-users.xml"), Role::Operator);
        assert_eq!(required(&get, "/panel-users", ""), Role::Admin);
        assert_eq!(required(&post, "/me/password", ""), Role::Viewer);
        assert_eq!(required(&post, "/logout", ""), Role::Viewer);
        assert_eq!(required(&post, "/instances/a/action/restart", ""), Role::Operator);
        assert_eq!(required(&Method::PUT, "/instances/a/upload", "app=x"), Role::Operator);
        assert_eq!(required(&post, "/instances/a/upload/tok", ""), Role::Operator);
        assert_eq!(required(&Method::DELETE, "/instances/a/apps", "app=x"), Role::Operator);
        assert_eq!(required(&Method::DELETE, "/instances/a/apps", "app=x&forever=true"), Role::Admin);
        assert_eq!(required(&Method::PUT, "/instances/a/conf/file", ""), Role::Admin);
        assert_eq!(required(&Method::PUT, "/instances/a/env", ""), Role::Admin);
        assert_eq!(required(&post, "/instances", ""), Role::Admin);
        assert_eq!(required(&post, "/versions/11.0.30", ""), Role::Admin);
        assert!(Role::Admin > Role::Operator && Role::Operator > Role::Viewer);
    }

    #[test]
    fn nombres_y_contrasenas() {
        assert!(check_username("ana.perez").is_ok());
        assert!(check_username("ana pérez").is_err());
        assert!(check_username("").is_err());
        assert!(check_password("corta").is_err());
        let h = hash("una-clave-larga");
        assert!(verify(&h, "una-clave-larga"));
        assert!(!verify(&h, "otra-clave-larga"));
        assert!(!verify(dummy_hash(), ""));
    }
}
