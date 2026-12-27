//! Variables de entorno y secretos de una instancia: el panel las pasa al proceso de Tomcat
//! al iniciarlo, y las apps las leen con System.getenv.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const MAX_VARS: usize = 200;
const MAX_VALUE: usize = 32 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct EnvVar {
    pub name: String,
    pub value: String,
    /// Un secreto no vuelve a salir del servidor: ni al navegador ni al historial.
    #[serde(default)]
    pub secret: bool,
}

/// Lo que ve el navegador: el valor de un secreto nunca viaja.
#[derive(Serialize)]
pub struct Shown {
    pub name: String,
    pub value: Option<String>,
    pub secret: bool,
}

pub fn shown(vars: &[EnvVar]) -> Vec<Shown> {
    vars.iter()
        .map(|v| Shown { name: v.name.clone(), value: (!v.secret).then(|| v.value.clone()), secret: v.secret })
        .collect()
}

/// Una fila del formulario. `value` vacío (None) en un secreto significa "sin cambios";
/// `original` es el nombre que tenía, para poder renombrar un secreto sin volver a escribirlo.
#[derive(Deserialize)]
pub struct Row {
    pub name: String,
    #[serde(default)]
    pub original: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub secret: bool,
}

/// Las que el panel o los scripts de Tomcat ya definen: cambiarlas rompería el arranque.
fn reserved(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n.starts_with("CATALINA_")
        || n.starts_with("LD_")
        || n.starts_with("DYLD_")
        || ["JAVA_HOME", "JRE_HOME", "JAVA_OPTS", "JDK_JAVA_OPTIONS", "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "CLASSPATH", "PATH", "LOGGING_CONFIG", "LOGGING_MANAGER", "USE_NOHUP", "UMASK"]
            .contains(&n.as_str())
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name.len() <= 100
}

/// Arma la lista nueva a partir del formulario y la anterior. Devuelve también un resumen
/// para el historial, sin valores.
pub fn merge(old: &[EnvVar], rows: Vec<Row>) -> Result<(Vec<EnvVar>, String), String> {
    if rows.len() > MAX_VARS {
        return Err(format!("Son demasiadas variables: el máximo es {MAX_VARS}."));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        let name = row.name.trim().to_string();
        if name.is_empty() {
            if row.value.as_deref().unwrap_or("").is_empty() {
                continue; // fila vacía
            }
            return Err("Falta el nombre de una variable.".into());
        }
        if !valid_name(&name) {
            return Err(format!("{name}: el nombre solo puede llevar letras sin tildes, números y guion bajo, y no puede empezar con un número."));
        }
        if reserved(&name) {
            return Err(format!("{name} la definen el panel o los scripts de Tomcat: cámbiala en Ajustes o en bin/setenv."));
        }
        // Windows no distingue mayúsculas en las variables: se evita el problema en todos lados.
        if !seen.insert(name.to_ascii_uppercase()) {
            return Err(format!("{name} está repetida."));
        }
        let previous = old.iter().find(|v| v.name == row.original.as_deref().unwrap_or(&name));
        // Un secreto con el campo vacío conserva el valor que tenía.
        let typed = row.value.filter(|v| !(row.secret && v.is_empty()));
        let value = match (typed, previous) {
            (Some(v), _) => v,
            (None, Some(p)) if p.secret && !row.secret => {
                return Err(format!("{name}: para que deje de ser secreta, escribe su valor otra vez."));
            }
            (None, Some(p)) => p.value.clone(),
            (None, None) if row.secret => return Err(format!("{name}: escribe el valor del secreto.")),
            (None, None) => String::new(),
        };
        if value.len() > MAX_VALUE {
            return Err(format!("{name}: el valor supera los 32 KB."));
        }
        if value.contains('\0') {
            return Err(format!("{name}: el valor tiene un carácter no válido."));
        }
        out.push(EnvVar { name, value, secret: row.secret });
    }
    let sum = summary(old, &out);
    Ok((out, sum))
}

fn summary(old: &[EnvVar], new: &[EnvVar]) -> String {
    let find = |list: &[EnvVar], n: &str| list.iter().find(|v| v.name == n).cloned();
    let added: Vec<_> = new.iter().filter(|v| find(old, &v.name).is_none()).map(|v| v.name.as_str()).collect();
    let removed: Vec<_> = old.iter().filter(|v| find(new, &v.name).is_none()).map(|v| v.name.as_str()).collect();
    let changed: Vec<_> = new.iter().filter(|v| find(old, &v.name).is_some_and(|o| o != **v)).map(|v| v.name.as_str()).collect();
    let mut parts = Vec::new();
    for (label, list) in [("agregadas", added), ("cambiadas", changed), ("quitadas", removed)] {
        if !list.is_empty() {
            parts.push(format!("{label}: {}", list.join(", ")));
        }
    }
    if parts.is_empty() { "Sin cambios".into() } else { parts.join("; ") }
}

/// Variables que bin/setenv también define: al iniciar, el valor de setenv gana.
pub fn overridden_by_setenv(setenv: &str, vars: &[EnvVar]) -> Vec<String> {
    vars.iter()
        .filter(|v| {
            setenv.lines().map(str::trim).filter(|l| !l.starts_with('#') && !l.to_ascii_lowercase().starts_with("rem")).any(|l| {
                let l = l.strip_prefix("export ").or_else(|| l.strip_prefix("set ")).unwrap_or(l).trim_start_matches('"');
                l.split_once('=').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(&v.name))
            })
        })
        .map(|v| v.name.clone())
        .collect()
}

/// La propiedad de Java que hace que Tomcat lea `${NOMBRE}` de las variables de entorno al
/// cargar server.xml y los context.xml. Existe en Tomcat 9, 10.1 y 11.
pub const PROPERTY_SOURCE: &str = "org.apache.tomcat.util.digester.PROPERTY_SOURCE=org.apache.tomcat.util.digester.EnvironmentPropertySource";

/// El texto con cada `${NOMBRE}` cambiado por su variable, o por su valor por defecto, como lo
/// hará Tomcat. Para que el panel lea los puertos de un server.xml que usa variables. Los
/// valores van escapados para XML; lo que no es una variable conocida queda igual.
pub fn expand(text: &str, vars: &[EnvVar]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        let Some(end) = after.find('}') else {
            rest = &rest[at..];
            break;
        };
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((n, d)) => (n, Some(d)),
            None => (inner, None),
        };
        let value = vars.iter().find(|v| v.name == name).map(|v| v.value.as_str()).or(default.filter(|_| valid_name(name)));
        match value {
            Some(v) => out.push_str(&crate::provision::xml_escape(v)),
            None => out.push_str(&rest[at..at + 2 + end + 1]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Los `${NOMBRE}` y `${NOMBRE:-por defecto}` de un archivo que pueden ser variables de entorno.
/// Los que llevan punto (`${catalina.base}`) son propiedades de Java y se ignoran.
/// Devuelve el nombre y si trae un valor por defecto.
pub fn references(text: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        rest = &rest[at + 2..];
        let Some(end) = rest.find('}') else { break };
        let inner = &rest[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((n, _)) => (n, true),
            None => (inner, false),
        };
        if valid_name(name) && !out.iter().any(|(n, _)| n == name) {
            out.push((name.to_string(), default));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, value: Option<&str>, secret: bool) -> Row {
        Row { name: name.into(), original: None, value: value.map(Into::into), secret }
    }

    #[test]
    fn variables_y_secretos() {
        let old = vec![
            EnvVar { name: "DB_URL".into(), value: "jdbc:x".into(), secret: false },
            EnvVar { name: "DB_PASS".into(), value: "s3creto".into(), secret: true },
        ];
        // El secreto sin valor se conserva; el navegador nunca lo recibe.
        assert!(shown(&old)[1].value.is_none());
        let (new, sum) = merge(&old, vec![row("DB_URL", Some("jdbc:y"), false), row("DB_PASS", None, true), row("MODO", Some("prod"), false)]).unwrap();
        assert_eq!(new[1].value, "s3creto");
        assert_eq!(sum, "agregadas: MODO; cambiadas: DB_URL");
        assert!(!sum.contains("jdbc"));
        // Renombrar un secreto sin escribirlo otra vez.
        let renamed = Row { name: "DB_CLAVE".into(), original: Some("DB_PASS".into()), value: None, secret: true };
        assert_eq!(merge(&old, vec![renamed]).unwrap().0[0].value, "s3creto");
        // Dejar de ser secreto exige escribir el valor: si no, se revelaría.
        assert!(merge(&old, vec![row("DB_PASS", None, false)]).is_err());
        assert!(merge(&old, vec![row("NUEVO", None, true)]).is_err());
        for bad in ["1X", "A-B", "CATALINA_OPTS", "java_home", "PATH", "Á"] {
            assert!(merge(&[], vec![row(bad, Some("v"), false)]).is_err(), "{bad}");
        }
        assert!(merge(&[], vec![row("A", Some("1"), false), row("a", Some("2"), false)]).is_err());
        assert!(merge(&[], vec![row("", None, false)]).unwrap().0.is_empty());
    }

    #[test]
    fn setenv_las_pisa() {
        let vars = vec![EnvVar { name: "MODO".into(), ..Default::default() }, EnvVar { name: "OTRA".into(), ..Default::default() }];
        assert_eq!(overridden_by_setenv("# MODO=x\nexport MODO=\"prod\"\n", &vars), vec!["MODO"]);
        assert_eq!(overridden_by_setenv("set \"OTRA=1\"\r\nrem MODO=2\r\n", &vars), vec!["OTRA"]);
    }

    #[test]
    fn variables_en_conf() {
        let xml = r#"<Resource url="${DB_URL}" password="${DB_CLAVE}" user="${DB_USER:-tienda}" dir="${catalina.base}/x" again="${DB_URL}"/>"#;
        assert_eq!(references(xml), vec![("DB_URL".to_string(), false), ("DB_CLAVE".into(), false), ("DB_USER".into(), true)]);
        assert!(references("sin variables ${").is_empty());
        let vars = vec![EnvVar { name: "PUERTO".into(), value: "9381".into(), ..Default::default() }, EnvVar { name: "CLAVE".into(), value: "a\"<b".into(), secret: true }];
        assert_eq!(expand(r#"port="${PUERTO}" p="${CLAVE}" u="${USR:-x}" d="${catalina.base}" n="${NADA}" r="${"#, &vars),
            r#"port="9381" p="a&quot;&lt;b" u="x" d="${catalina.base}" n="${NADA}" r="${"#);
    }
}
