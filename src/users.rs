//! Usuarios y roles de Tomcat (`conf/tomcat-users.xml`) sin editar el XML a mano.
//! Cada cambio toca solo la línea de ese usuario y se guarda con el editor de configuración:
//! misma validación, respaldo e historial.

use crate::confedit;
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
    /// Las claves van con hash (CredentialHandler en server.xml): el panel aún no sabe generarlas.
    pub hashed: bool,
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

/// ¿El Realm de server.xml usa claves con hash?
fn hashed(inst: &Instance) -> bool {
    let Ok(text) = std::fs::read_to_string(inst.base_dir().join("conf").join("server.xml")) else { return false };
    let Ok(doc) = roxmltree::Document::parse_with_options(&text, roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() }) else {
        return false;
    };
    doc.descendants()
        .filter(|n| n.has_tag_name("Realm") && n.attribute("className").is_some_and(|c| c.ends_with("UserDatabaseRealm")))
        .any(|realm| {
            realm.children().any(|c| {
                c.has_tag_name("CredentialHandler")
                    && !c.attribute("algorithm").is_none_or(|a| a.is_empty())
            }) || realm.attribute("digest").is_some_and(|d| !d.is_empty())
        })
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
        hashed: hashed(inst),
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

    let mut out = if c.original.is_empty() {
        if c.password.is_empty() {
            return Err("Escribe una clave para el usuario nuevo.".into());
        }
        let line = format!("  {}\n", element(username, &c.password, &roles, &[]));
        insert_before_close(text, &line)?
    } else {
        let node = users.iter().find(|n| user_name(n) == Some(c.original.as_str())).ok_or("Ese usuario ya no existe. Recarga la lista.")?;
        let password = if c.password.is_empty() { node.attribute("password").unwrap_or("").to_string() } else { c.password.clone() };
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
    fn detecta_claves_con_hash() {
        let dir = std::env::temp_dir().join(format!("tp-hash-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("conf")).unwrap();
        let i = Instance { home: dir.display().to_string(), ..Default::default() };
        let plain = r#"<Server><Service><Engine><Realm className="org.apache.catalina.realm.LockOutRealm"><Realm className="org.apache.catalina.realm.UserDatabaseRealm" resourceName="UserDatabase"/></Realm></Engine></Service></Server>"#;
        std::fs::write(dir.join("conf/server.xml"), plain).unwrap();
        assert!(!hashed(&i));
        let digest = plain.replace(r#"resourceName="UserDatabase"/>"#, r#"resourceName="UserDatabase"><CredentialHandler className="org.apache.catalina.realm.MessageDigestCredentialHandler" algorithm="sha-256"/></Realm>"#);
        std::fs::write(dir.join("conf/server.xml"), digest).unwrap();
        assert!(hashed(&i));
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
