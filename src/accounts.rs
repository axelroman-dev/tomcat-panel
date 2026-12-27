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
    /// Instancias que puede ver; sin lista, todas. Un admin siempre las ve todas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instances: Option<Vec<String>>,
    /// Desactivada: no puede entrar, pero se conserva con su rol y sus instancias.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// Ya vio (o saltó) el tour de bienvenida.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub toured: bool,
}

impl Account {
    pub fn sees(&self, instance_id: &str) -> bool {
        self.role == Role::Admin || self.instances.as_ref().is_none_or(|l| l.iter().any(|i| i == instance_id))
    }
}

/// La instancia a la que apunta una ruta /instances/{id}/..., si apunta a una.
pub fn instance_in_path(path: &str) -> Option<&str> {
    let mut parts = path.trim_matches('/').split('/');
    if parts.next() != Some("instances") {
        return None;
    }
    parts.next().filter(|id| !matches!(*id, "create" | "unregistered" | "recover" | ""))
}

/// Intentos fallidos de inicio de sesión, por clave (usuario e IP, o solo IP).
#[derive(Default)]
pub struct Failures {
    map: std::collections::HashMap<String, (u32, std::time::Instant, Option<std::time::Instant>)>,
}

pub const FAIL_WINDOW: std::time::Duration = std::time::Duration::from_secs(15 * 60);
pub const LOCK_FOR: std::time::Duration = std::time::Duration::from_secs(15 * 60);

impl Failures {
    /// Cuánto falta para que se desbloquee la primera clave bloqueada.
    pub fn locked(&mut self, keys: &[(String, u32)]) -> Option<std::time::Duration> {
        let now = std::time::Instant::now();
        self.map.retain(|_, (_, since, until)| until.map_or(since.elapsed() < FAIL_WINDOW, |u| u > now));
        keys.iter().filter_map(|(k, _)| self.map.get(k)?.2).map(|u| u - now).max()
    }

    /// Anota un fallo. Devuelve los fallos de la primera clave y si quedó bloqueada.
    pub fn fail(&mut self, keys: &[(String, u32)]) -> (u32, bool) {
        let now = std::time::Instant::now();
        let mut first = None;
        let mut locked = false;
        for (key, max) in keys {
            let entry = self.map.entry(key.clone()).or_insert((0, now, None));
            if entry.1.elapsed() >= FAIL_WINDOW {
                *entry = (0, now, None);
            }
            entry.0 += 1;
            if entry.0 >= *max {
                entry.2 = Some(now + LOCK_FOR);
                locked = true;
            }
            first.get_or_insert(entry.0);
        }
        (first.unwrap_or(0), locked)
    }

    pub fn clear(&mut self, key: &str) {
        self.map.remove(key);
    }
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

/// Cuánto vale haber confirmado la contraseña antes de otra acción delicada.
pub const CONFIRM_FOR: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// Acciones delicadas: piden escribir otra vez la contraseña, aunque la sesión esté abierta.
pub fn sensitive(method: &Method, path: &str, query: &str) -> bool {
    if method == Method::GET || method == Method::HEAD {
        return false;
    }
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    match parts.as_slice() {
        ["panel-users", ..] => true,
        ["instances", id] if *method == Method::DELETE => !matches!(*id, "create" | "unregistered" | "recover"),
        ["instances", _, "apps"] if *method == Method::DELETE => query.split('&').any(|p| p == "forever=true" || p == "forever"),
        ["instances", _, "conf", "file"] if *method == Method::DELETE => true,
        // La configuración entera: usuarios, instancias y secretos.
        ["panel", "export" | "import"] => true,
        // Un token despliega sin contraseña.
        ["tokens", ..] => true,
        // Borrar logs o vaciar work/ y temp/ no se deshace.
        ["instances", _, "logs", "delete"] | ["instances", _, "clean"] => true,
        // Borrar respaldos no se deshace.
        ["instances", _, "apps", "backups"] if *method == Method::DELETE => true,
        ["instances", _, "env"] => true,
        // Acortar la retención borra historial.
        ["audit", "retention"] => true,
        // Detener o reiniciar Tomcat deja sin servicio a todas sus apps.
        ["instances", _, "action", "stop" | "restart" | "kill"] => true,
        // Cambia server.xml y tomcat-users.xml, y puede reiniciar Tomcat.
        ["instances", _, "users", "hash"] => true,
        // Cambia conf/ y el Manager de la instancia.
        ["instances", _, "upgrade"] => true,
        // A dónde van las alertas y con qué contraseña: el correo de prueba podría mandarla a otro servidor.
        ["alerts"] | ["alerts", "test"] => true,
        _ => false,
    }
}

/// El rol mínimo para una petición (la ruta va sin el prefijo /api).
pub fn required(method: &Method, path: &str, query: &str) -> Role {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    if matches!(parts.first(), Some(&"panel-users") | Some(&"tokens")) {
        return Role::Admin;
    }
    if matches!(path, "/me" | "/me/password" | "/me/confirm" | "/me/tour" | "/logout") {
        return Role::Viewer;
    }
    // Lo que hay bajo /instances/{id}/...
    let rest: &[&str] = if parts.first() == Some(&"instances") && parts.len() > 2 { &parts[2..] } else { &[] };
    if method == Method::GET || method == Method::HEAD {
        // Los archivos de conf/ pueden tener contraseñas (tomcat-users.xml, almacenes de claves).
        // Un respaldo descargado lleva el código de la app y lo que tenga adentro.
        return if rest.first() == Some(&"conf") || rest == ["apps", "backups", "download"] { Role::Operator } else { Role::Viewer };
    }
    let operator = match rest {
        ["action", _] | ["apps", "reload"] | ["apps", "power", _] | ["sessions", "expire"] | ["configtest"] => true,
        ["upload"] | ["upload", _] | ["restore"] | ["apps", "backups", "now"] => true,
        _ if matches!(parts.as_slice(), ["batch", "upload"] | ["batch", _]) => true,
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
        assert_eq!(required(&get, "/instances/a/logs/files", ""), Role::Viewer);
        assert_eq!(required(&get, "/instances/a/logs/download", "file=x"), Role::Viewer);
        // Borrar logs, vaciar work/ y temp/ y la limpieza automática: solo admin.
        assert_eq!(required(&post, "/instances/a/logs/delete", ""), Role::Admin);
        assert_eq!(required(&post, "/instances/a/clean", ""), Role::Admin);
        assert_eq!(required(&Method::PUT, "/instances/a/settings/logs", ""), Role::Admin);
        assert_eq!(required(&get, "/instances/a/conf/file", "path=conf/tomcat-users.xml"), Role::Operator);
        assert_eq!(required(&get, "/panel-users", ""), Role::Admin);
        assert_eq!(required(&post, "/me/password", ""), Role::Viewer);
        assert_eq!(required(&post, "/logout", ""), Role::Viewer);
        assert_eq!(required(&post, "/instances/a/action/restart", ""), Role::Operator);
        assert_eq!(required(&post, "/instances/a/configtest", ""), Role::Operator);
        assert_eq!(required(&Method::PUT, "/instances/a/upload", "app=x"), Role::Operator);
        assert_eq!(required(&post, "/instances/a/upload/tok", ""), Role::Operator);
        assert_eq!(required(&Method::DELETE, "/instances/a/apps", "app=x"), Role::Operator);
        assert_eq!(required(&post, "/instances/a/apps/protect", ""), Role::Admin);
        assert_eq!(required(&Method::DELETE, "/instances/a/apps", "app=x&forever=true"), Role::Admin);
        assert_eq!(required(&Method::PUT, "/instances/a/conf/file", ""), Role::Admin);
        assert_eq!(required(&Method::PUT, "/instances/a/env", ""), Role::Admin);
        assert_eq!(required(&post, "/instances", ""), Role::Admin);
        assert_eq!(required(&post, "/versions/11.0.30", ""), Role::Admin);
        assert_eq!(required(&post, "/me/confirm", ""), Role::Viewer);
        assert_eq!(required(&Method::GET, "/audit.csv", "from=2026-01-01"), Role::Viewer);
        assert_eq!(required(&Method::PUT, "/audit/retention", ""), Role::Admin);
        assert!(Role::Admin > Role::Operator && Role::Operator > Role::Viewer);
    }

    #[test]
    fn acciones_delicadas() {
        let del = Method::DELETE;
        assert!(sensitive(&del, "/instances/a", ""));
        assert!(sensitive(&Method::POST, "/instances/a/logs/delete", ""));
        assert!(sensitive(&Method::POST, "/instances/a/clean", ""));
        assert!(!sensitive(&Method::GET, "/instances/a/logs/files", ""));
        assert!(sensitive(&del, "/instances/a", "files=true"));
        assert!(sensitive(&del, "/instances/a/apps", "app=x&forever=true"));
        assert!(!sensitive(&del, "/instances/a/apps", "app=x"));
        assert!(sensitive(&del, "/instances/a/conf/file", "path=conf/x.properties"));
        assert!(sensitive(&Method::POST, "/instances/a/users/hash", ""));
        assert_eq!(required(&Method::POST, "/instances/a/users/hash", ""), Role::Admin);
        assert!(sensitive(&Method::PUT, "/instances/a/env", ""));
        assert!(sensitive(&Method::POST, "/panel-users", ""));
        assert!(sensitive(&Method::PUT, "/panel-users/ana/active", ""));
        assert!(!sensitive(&Method::GET, "/panel-users", ""));
        assert!(sensitive(&Method::POST, "/instances/a/action/stop", ""));
        assert!(sensitive(&Method::PUT, "/audit/retention", ""));
        assert!(!sensitive(&Method::GET, "/audit.csv", ""));
        assert!(sensitive(&Method::POST, "/instances/a/action/restart", ""));
        assert!(sensitive(&Method::POST, "/instances/a/action/kill", ""));
        assert!(!sensitive(&Method::POST, "/instances/a/action/start", ""));
        assert!(!sensitive(&Method::PUT, "/instances/a/conf/file", ""));
    }

    #[test]
    fn bloqueo_tras_intentos_fallidos() {
        let mut f = Failures::default();
        let keys = [("u:ana|1.2.3.4".to_string(), 5), ("ip:1.2.3.4".to_string(), 20)];
        for n in 1..5 {
            assert_eq!(f.fail(&keys), (n, false));
            assert!(f.locked(&keys).is_none());
        }
        assert_eq!(f.fail(&keys), (5, true));
        assert!(f.locked(&keys).is_some());
        // Desde otra IP, la misma cuenta sigue disponible.
        let other = [("u:ana|5.6.7.8".to_string(), 5), ("ip:5.6.7.8".to_string(), 20)];
        assert!(f.locked(&other).is_none());
        f.clear("u:ana|1.2.3.4");
        assert!(f.locked(&keys).is_none());
    }

    #[test]
    fn instancias_por_usuario() {
        let mut a = Account { username: "ana".into(), hash: String::new(), role: Role::Operator, must_change: false, instances: Some(vec!["A".into()]), disabled: false, toured: false };
        assert!(a.sees("A") && !a.sees("B"));
        a.role = Role::Admin;
        assert!(a.sees("B"));
        assert_eq!(instance_in_path("/instances/A/apps"), Some("A"));
        assert_eq!(instance_in_path("/instances/create"), None);
        assert_eq!(instance_in_path("/instances"), None);
        assert_eq!(instance_in_path("/audit"), None);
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
