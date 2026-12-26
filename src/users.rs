//! Usuarios y roles de Tomcat (`conf/tomcat-users.xml`) sin editar el XML a mano.
//! Cada cambio toca solo la línea de ese usuario y se guarda con el editor de configuración:
//! misma validación, respaldo e historial.

use crate::confedit;
use crate::credentials::{self, Realm};
use crate::provision::{insert_before_close, replace_ranges, xml_escape};
use crate::tomcat::Instance;
use std::collections::BTreeSet;
use std::ops::Range;

pub const FILE: &str = "conf/tomcat-users.xml";

/// Roles que trae Tomcat, con lo que permiten.
pub const KNOWN_ROLES: &[(&str, &str)] = &[
    ("manager-gui", "Página web del Manager; por defecto solo se abre desde el propio servidor"),
    ("manager-script", "API de texto del Manager, para scripts y CI"),
    ("manager-jmx", "Proxy JMX y páginas de estado"),
    ("manager-status", "Solo las páginas de estado"),
    ("admin-gui", "Página web del Host Manager"),
    ("admin-script", "API de texto del Host Manager"),
];

#[derive(serde::Serialize)]
pub struct User {
    pub username: String,
    pub roles: Vec<String>,
    /// Lo usa el panel para leer sesiones: no se edita aquí.
    pub protected: bool,
}

#[derive(serde::Serialize)]
pub struct Listing {
    pub users: Vec<User>,
    /// Roles conocidos más los que aparecen en el archivo.
    pub roles: Vec<String>,
    pub version: String,
    pub writable: bool,
    /// Las claves van con hash (CredentialHandler en server.xml).
    pub hashed: bool,
    /// Con hash de un tipo que el panel no sabe generar: las claves se cambian a mano.
    pub unsupported: Option<String>,
    /// server.xml tiene un UserDatabaseRealm sin hash: se puede activar desde el panel.
    pub can_enable: bool,
}

fn user_name<'a>(n: &roxmltree::Node<'a, '_>) -> Option<&'a str> {
    n.attribute("username").or(n.attribute("name"))
}

fn split_roles(s: &str) -> Vec<String> {
    s.split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect()
}

fn parse(text: &str) -> Result<roxmltree::Document<'_>, String> {
    let doc = roxmltree::Document::parse(text).map_err(|e| format!("tomcat-users.xml no es válido: {e}. Corrígelo en la pestaña Archivos."))?;
    if !doc.root_element().has_tag_name("tomcat-users") {
        return Err("tomcat-users.xml no tiene el formato esperado.".into());
    }
    Ok(doc)
}

/// Cómo compara las claves el Realm de server.xml de la instancia.
pub fn realm(inst: &Instance) -> Realm {
    std::fs::read_to_string(inst.base_dir().join("conf").join("server.xml")).map_or(Realm::Missing, |t| credentials::realm_of(&t))
}

fn protected_users(inst: &Instance) -> Vec<String> {
    let mut out = vec![crate::provision::PANEL_USER.to_string()];
    if !inst.manager_user.is_empty() {
        out.push(inst.manager_user.clone());
    }
    out
}

pub fn list(inst: &Instance) -> Result<Listing, String> {
    let opened = confedit::open(inst, FILE)?;
    if !opened.exists {
        return Err("Esta instancia no tiene conf/tomcat-users.xml.".into());
    }
    let doc = parse(&opened.text)?;
    let protected = protected_users(inst);
    let mut roles: BTreeSet<String> = BTreeSet::new();
    let mut users = Vec::new();
    for n in doc.root_element().children() {
        if n.has_tag_name("role") {
            roles.extend(n.attribute("rolename").map(String::from));
        }
        if n.has_tag_name("user") {
            let Some(name) = user_name(&n) else { continue };
            let list = split_roles(n.attribute("roles").unwrap_or(""));
            roles.extend(list.iter().cloned());
            users.push(User { protected: protected.iter().any(|p| p == name), username: name.into(), roles: list });
        }
    }
    let known: Vec<String> = KNOWN_ROLES.iter().map(|(r, _)| r.to_string()).collect();
    let extra = roles.into_iter().filter(|r| !known.contains(r));
    Ok(Listing {
        users,
        roles: known.iter().cloned().chain(extra).collect(),
        version: opened.version,
        writable: opened.writable,
        hashed: !matches!(realm(inst), Realm::Plain | Realm::Missing),
        unsupported: match realm(inst) {
            Realm::Unsupported(why) => Some(why),
            _ => None,
        },
        can_enable: realm(inst) == Realm::Plain,
    })
}

pub struct Change {
    /// Usuario que se edita; vacío = uno nuevo.
    pub original: String,
    pub username: String,
    /// Vacío al editar = no cambia.
    pub password: String,
    pub roles: Vec<String>,
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && !s.chars().any(|c| c.is_control() || c == ',')
}

/// La línea completa del usuario, con su sangría y su salto, para borrarla sin dejar un hueco.
fn whole_line(text: &str, r: Range<usize>) -> Range<usize> {
    let line_start = text[..r.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[r.end..].find('\n').map_or(text.len(), |i| r.end + i + 1);
    let only_spaces = |s: &str| s.chars().all(|c| c == ' ' || c == '\t' || c == '\r' || c == '\n');
    if only_spaces(&text[line_start..r.start]) && only_spaces(&text[r.end..line_end]) {
        line_start..line_end
    } else {
        r
    }
}

/// Aplica un cambio al texto. Devuelve el texto nuevo.
pub fn apply(inst: &Instance, text: &str, c: &Change) -> Result<String, String> {
    let username = c.username.trim();
    if !valid_name(username) {
        return Err("Escribe un nombre de usuario sin comas.".into());
    }
    let mut roles: Vec<String> = Vec::new();
    for r in &c.roles {
        let r = r.trim();
        if r.is_empty() || r.contains(',') || r.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
            return Err(format!("El rol «{r}» no es válido: sin espacios ni comas."));
        }
        if !roles.iter().any(|x| x == r) {
            roles.push(r.to_string());
        }
    }
    let protected = protected_users(inst);
    if protected.iter().any(|p| p == username || (!c.original.is_empty() && p == &c.original)) {
        return Err(format!("{} lo usa el panel para leer las sesiones: no se cambia desde aquí.", if c.original.is_empty() { username } else { &c.original }));
    }
    let doc = parse(text)?;
    let root = doc.root_element();
    let users: Vec<_> = root.children().filter(|n| n.has_tag_name("user")).collect();
    if users.iter().any(|n| user_name(n) == Some(username) && username != c.original) {
        return Err(format!("Ya existe el usuario {username}."));
    }
    let declared: Vec<&str> = root.children().filter(|n| n.has_tag_name("role")).filter_map(|n| n.attribute("rolename")).collect();

    // La clave como la guarda este Tomcat: en texto plano o con hash.
    let stored = match (c.password.is_empty(), realm(inst)) {
        (true, _) => String::new(),
        (false, Realm::Hashed(h)) => h.hash(&c.password),
        (false, Realm::Unsupported(why)) => {
            return Err(format!("Este Tomcat guarda las claves con hash ({why}) y el panel no sabe generarlas. Cambia la clave en la pestaña Archivos."))
        }
        (false, _) => c.password.clone(),
    };
    let mut out = if c.original.is_empty() {
        if c.password.is_empty() {
            return Err("Escribe una clave para el usuario nuevo.".into());
        }
        let line = format!("  {}\n", element(username, &stored, &roles, &[]));
        insert_before_close(text, &line)?
    } else {
        let node = users.iter().find(|n| user_name(n) == Some(c.original.as_str())).ok_or("Ese usuario ya no existe. Recarga la lista.")?;
        let password = if c.password.is_empty() { node.attribute("password").unwrap_or("").to_string() } else { stored };
        // Se conservan los demás atributos, como fullName.
        let others: Vec<(String, String)> = node
            .attributes()
            .filter(|a| !["username", "name", "password", "roles"].contains(&a.name()))
            .map(|a| (a.name().to_string(), a.value().to_string()))
            .collect();
        let line = element(username, &password, &roles, &others);
        replace_ranges(text, vec![(node.range(), line)])
    };
    // Declarar los roles nuevos, como hace el archivo de ejemplo de Tomcat.
    for r in roles.iter().filter(|r| !declared.contains(&r.as_str())) {
        out = add_role(&out, r)?;
    }
    Ok(out)
}

/// Declara un rol junto a los demás <role>; si no hay ninguno, antes de </tomcat-users>.
fn add_role(text: &str, role: &str) -> Result<String, String> {
    let line = format!("<role rolename=\"{}\"/>", xml_escape(role));
    let doc = parse(text)?;
    let last = doc.root_element().children().filter(|n| n.has_tag_name("role")).last();
    match last {
        Some(n) => {
            let end = n.range().end;
            let start = text[..n.range().start].rfind('\n').map_or(0, |i| i + 1);
            let indent: String = text[start..n.range().start].chars().take_while(|c| c.is_whitespace()).collect();
            Ok(format!("{}\n{indent}{line}{}", &text[..end], &text[end..]))
        }
        None => insert_before_close(text, &format!("  {line}\n")),
    }
}

fn element(username: &str, password: &str, roles: &[String], others: &[(String, String)]) -> String {
    let mut s = format!(
        "<user username=\"{}\" password=\"{}\" roles=\"{}\"",
        xml_escape(username),
        xml_escape(password),
        xml_escape(&roles.join(","))
    );
    for (k, v) in others {
        s.push_str(&format!(" {k}=\"{}\"", xml_escape(v)));
    }
    s.push_str("/>");
    s
}

pub fn remove(inst: &Instance, text: &str, username: &str) -> Result<String, String> {
    if protected_users(inst).iter().any(|p| p == username) {
        return Err(format!("{username} lo usa el panel para leer las sesiones: no se quita desde aquí."));
    }
    let doc = parse(text)?;
    let node = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("user") && user_name(n) == Some(username))
        .ok_or("Ese usuario ya no existe. Recarga la lista.")?;
    Ok(replace_ranges(text, vec![(whole_line(text, node.range()), String::new())]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "<?xml version=\"1.0\"?>\n<tomcat-users>\n  <!-- comentario -->\n  <role rolename=\"manager-gui\"/>\n  <user username=\"ana\" password=\"a&amp;1\" roles=\"manager-gui\" fullName=\"Ana P\"/>\n  <user username=\"tomcat-panel\" password=\"x\" roles=\"manager-jmx\"/>\n</tomcat-users>\n";

    fn inst() -> Instance {
        Instance { manager_user: "tomcat-panel".into(), ..Default::default() }
    }

    fn change(original: &str, username: &str, password: &str, roles: &[&str]) -> Change {
        Change { original: original.into(), username: username.into(), password: password.into(), roles: roles.iter().map(|r| r.to_string()).collect() }
    }

    #[test]
    fn agrega_edita_y_quita_sin_tocar_lo_demas() {
        let i = inst();
        let out = apply(&i, T, &change("", "luis", "cl\"ave", &["manager-script", "app-ventas"])).unwrap();
        assert!(out.contains("<!-- comentario -->"));
        assert!(out.contains("  <user username=\"luis\" password=\"cl&quot;ave\" roles=\"manager-script,app-ventas\"/>\n"), "{out}");
        assert!(out.contains("  <role rolename=\"manager-gui\"/>\n  <role rolename=\"manager-script\"/>\n  <role rolename=\"app-ventas\"/>\n  <user username=\"ana\""), "{out}");
        roxmltree::Document::parse(&out).unwrap();

        // Editar sin clave: conserva la clave y fullName.
        let out = apply(&i, &out, &change("ana", "ana", "", &["manager-status"])).unwrap();
        assert!(out.contains("<user username=\"ana\" password=\"a&amp;1\" roles=\"manager-status\" fullName=\"Ana P\"/>"), "{out}");

        let out = remove(&i, &out, "ana").unwrap();
        assert!(!out.contains("username=\"ana\""));
        assert!(out.contains("<!-- comentario -->\n  <role rolename=\"manager-gui\"/>"), "{out}");
        assert!(out.contains("  <role rolename=\"manager-status\"/>\n  <user username=\"tomcat-panel\""), "{out}");
    }

    #[test]
    fn claves_con_hash_al_agregar() {
        let dir = std::env::temp_dir().join(format!("tp-hash-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("conf")).unwrap();
        let i = Instance { home: dir.display().to_string(), ..Default::default() };
        let plain = r#"<Server><Service><Engine><Realm className="org.apache.catalina.realm.LockOutRealm"><Realm className="org.apache.catalina.realm.UserDatabaseRealm" resourceName="UserDatabase"/></Realm></Engine></Service></Server>"#;
        std::fs::write(dir.join("conf/server.xml"), plain).unwrap();
        assert_eq!(realm(&i), Realm::Plain);
        assert!(apply(&i, T, &change("", "luis", "clave", &[])).unwrap().contains("password=\"clave\""));
        std::fs::write(dir.join("conf/server.xml"), credentials::enable(plain).unwrap()).unwrap();
        let Realm::Hashed(h) = realm(&i) else { panic!() };
        let out = apply(&i, T, &change("", "luis", "clave", &[])).unwrap();
        let doc = roxmltree::Document::parse(&out).unwrap();
        let stored = doc.descendants().find(|n| n.attribute("username") == Some("luis")).unwrap().attribute("password").unwrap();
        assert!(stored.contains("$100000$") && h.verify("clave", stored));
        // Editar sin clave conserva la guardada.
        assert!(apply(&i, T, &change("ana", "ana", "", &["x"])).unwrap().contains("password=\"a&amp;1\""));
        let md5 = plain.replace(r#"resourceName="UserDatabase"/>"#, r#"resourceName="UserDatabase"><CredentialHandler className="org.apache.catalina.realm.MessageDigestCredentialHandler" algorithm="MD5"/></Realm>"#);
        std::fs::write(dir.join("conf/server.xml"), md5).unwrap();
        assert!(apply(&i, T, &change("", "luis", "clave", &[])).unwrap_err().contains("no sabe generarlas"));
        assert!(apply(&i, T, &change("ana", "ana", "", &["x"])).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rechaza_lo_que_no_debe() {
        let i = inst();
        assert!(apply(&i, T, &change("", "ana", "x", &[])).unwrap_err().contains("Ya existe"));
        assert!(apply(&i, T, &change("", "nuevo", "", &[])).unwrap_err().contains("clave"));
        assert!(apply(&i, T, &change("tomcat-panel", "tomcat-panel", "", &["manager-gui"])).is_err());
        assert!(apply(&i, T, &change("ana", "tomcat-panel", "", &[])).is_err());
        assert!(apply(&i, T, &change("", "x", "y", &["con espacio"])).is_err());
        assert!(remove(&i, T, "tomcat-panel").is_err());
        assert!(apply(&i, T, &change("", "a,b", "y", &[])).is_err());
    }
}
