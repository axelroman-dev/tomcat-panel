//! Cambiar una instancia a otra versión de Tomcat descargada por el panel.
//!
//! La instancia tiene su propio CATALINA_BASE, así que cambiar de versión es apuntar a otro
//! CATALINA_HOME. Lo que hay que cuidar es lo que el CATALINA_BASE copió de la versión anterior:
//! los archivos de `conf/` que nadie tocó pasan a los de la versión nueva, los que se cambiaron
//! se quedan, y el Manager se reemplaza porque el de una versión no corre en otra.

use serde::Serialize;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// Apps que vienen con Tomcat y se cambian junto con la versión.
const BUNDLED: &[&str] = &["manager", "host-manager"];

/// Archivos de conf/ en los que un cambio de rama suele importar.
const IMPORTANT: &[&str] = &["web.xml", "context.xml", "catalina.properties", "catalina.policy", "logging.properties"];

#[derive(Serialize, Default, Debug, PartialEq)]
pub struct ConfPlan {
    /// Iguales a los de la versión anterior: pasan a los de la nueva.
    pub replace: Vec<String>,
    /// Nuevos en esta versión: se copian.
    pub add: Vec<String>,
    /// Cambiados en la instancia: se quedan como están.
    pub keep: Vec<String>,
}

fn files(dir: &Path) -> Vec<String> {
    let mut list: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    list.sort();
    list
}

/// Qué pasa con cada archivo de `conf/` de la instancia (`base`) al pasar de `old` a `new`.
/// Solo los archivos sueltos de conf/: las carpetas (Catalina/localhost) son de la instancia.
pub fn conf_plan(old: &Path, new: &Path, base: &Path) -> ConfPlan {
    let mut plan = ConfPlan::default();
    for name in files(new) {
        let (theirs, before, after) = (fs::read(base.join(&name)).ok(), fs::read(old.join(&name)).ok(), fs::read(new.join(&name)).ok());
        match (theirs, before) {
            (Some(t), _) if Some(&t) == after.as_ref() => {}
            (Some(t), Some(b)) if t == b => plan.replace.push(name),
            (Some(_), _) => plan.keep.push(name),
            // Lo borraron a propósito: no se vuelve a poner.
            (None, Some(_)) => {}
            (None, None) => plan.add.push(name),
        }
    }
    plan
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// ¿El Manager de la instancia es el que traía la versión anterior? Se compara su web.xml.
fn bundled_untouched(base_app: &Path, old_app: &Path) -> bool {
    let web = |p: &Path| fs::read(p.join("WEB-INF").join("web.xml")).ok();
    web(base_app).is_some() && web(base_app) == web(old_app)
}

#[derive(Serialize, Default)]
pub struct Bundled {
    pub name: String,
    /// "replace": se cambia por el de la versión nueva; "custom": no es el de Tomcat, se queda.
    pub action: String,
    /// Su META-INF/context.xml (quién puede entrar) está cambiado y se conserva.
    pub keeps_context: bool,
}

pub fn bundled_plan(old_home: &Path, new_home: &Path, base: &Path) -> Vec<Bundled> {
    BUNDLED
        .iter()
        .filter(|a| base.join("webapps").join(a).is_dir())
        .map(|a| {
            let (mine, old, new) = (base.join("webapps").join(a), old_home.join("webapps").join(a), new_home.join("webapps").join(a));
            let ctx = |p: &Path| fs::read(p.join("META-INF").join("context.xml")).ok();
            let action = if new.is_dir() && bundled_untouched(&mine, &old) { "replace" } else { "custom" };
            Bundled { name: a.to_string(), action: action.into(), keeps_context: action == "replace" && ctx(&mine) != ctx(&old) }
        })
        .collect()
}

/// Busca clases de servlet en los bytes: javax (Tomcat 9) o jakarta (10 en adelante).
fn namespaces(buf: &[u8], javax: &mut bool, jakarta: &mut bool) {
    let has = |needle: &[u8]| buf.windows(needle.len()).any(|w| w == needle);
    *javax |= has(b"javax/servlet/");
    *jakarta |= has(b"jakarta/servlet/");
}

/// Lo mismo para una app ya descomprimida: sus clases en WEB-INF/classes.
fn dir_namespaces(dir: &Path) -> (bool, bool) {
    let (mut javax, mut jakarta) = (false, false);
    let mut stack = vec![dir.join("WEB-INF").join("classes")];
    let mut seen = 0;
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(path);
            } else if path.extension().is_some_and(|x| x == "class") && seen < 5000 {
                seen += 1;
                let mut buf = Vec::new();
                if fs::File::open(&path).and_then(|f| f.take(4 << 20).read_to_end(&mut buf)).is_ok() {
                    namespaces(&buf, &mut javax, &mut jakarta);
                }
                if javax && jakarta {
                    return (javax, jakarta);
                }
            }
        }
    }
    (javax, jakarta)
}

/// Avisos por app al cambiar de versión: javax en Tomcat 10 o superior, jakarta en Tomcat 9.
pub fn app_warnings(app_base: &Path, new_version: &str) -> Vec<String> {
    let major: u32 = new_version.split('.').next().and_then(|m| m.parse().ok()).unwrap_or(0);
    let mut out = Vec::new();
    let mut names: Vec<(String, PathBuf)> = fs::read_dir(app_base)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let app = if path.is_dir() { name.clone() } else { name.strip_suffix(".war")?.to_string() };
            (!BUNDLED.contains(&app.as_str())).then_some((app, path))
        })
        .collect();
    let mut done = std::collections::HashSet::new();
    // El WAR primero: es lo que Tomcat vuelve a desplegar.
    names.sort_by_key(|(app, p)| (app.clone(), p.is_dir()));
    for (app, path) in names {
        if !done.insert(app.clone()) {
            continue;
        }
        let (javax, jakarta) = if path.is_dir() {
            dir_namespaces(&path)
        } else {
            let msgs = crate::deploy::inspect_war(&path, Some(new_version)).unwrap_or_default();
            if let Some(m) = msgs.into_iter().find(|m| m.contains("servlet")) {
                out.push(format!("{app}: {m}"));
            }
            continue;
        };
        if major >= 10 && javax && !jakarta {
            out.push(format!("{app}: usa javax.servlet, de Tomcat 9 o anterior. En Tomcat {major} lo más probable es que no funcione sin migrarla."));
        } else if major > 0 && major <= 9 && jakarta && !javax {
            out.push(format!("{app}: usa jakarta.servlet, de Tomcat 10 o superior. En Tomcat {major} lo más probable es que no funcione."));
        }
    }
    out
}

#[derive(Serialize, Default)]
pub struct Plan {
    pub from: String,
    pub to: String,
    pub conf: ConfPlan,
    pub bundled: Vec<Bundled>,
    /// Archivos cambiados en los que el cambio de rama puede importar.
    pub important_kept: Vec<String>,
    /// Cambia de rama (9 → 10.1, 10.1 → 11…), no solo de versión dentro de la rama.
    pub branch_change: bool,
    /// De javax a jakarta o al revés.
    pub namespace_change: bool,
    pub apps: Vec<String>,
}

fn branch(v: &str) -> String {
    v.split('.').take(2).collect::<Vec<_>>().join(".")
}

pub fn plan(old_home: &Path, new_home: &Path, base: &Path, app_base: &Path, from: &str, to: &str) -> Plan {
    let conf = conf_plan(&old_home.join("conf"), &new_home.join("conf"), &base.join("conf"));
    let branch_change = branch(from) != branch(to);
    let major = |v: &str| v.split('.').next().and_then(|m| m.parse::<u32>().ok()).unwrap_or(0);
    let namespace_change = (major(from) >= 10) != (major(to) >= 10);
    let important_kept = if branch_change { conf.keep.iter().filter(|f| IMPORTANT.contains(&f.as_str())).cloned().collect() } else { Vec::new() };
    Plan {
        from: from.into(),
        to: to.into(),
        bundled: bundled_plan(old_home, new_home, base),
        important_kept,
        branch_change,
        namespace_change,
        apps: if namespace_change { app_warnings(app_base, to) } else { Vec::new() },
        conf,
    }
}

/// Dónde queda el respaldo de un cambio de versión, dentro de la instancia.
pub fn backup_dir(base: &Path, from: &str, to: &str) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    base.join(".panel-upgrade").join(format!("{stamp}-{from}-a-{to}"))
}

/// Aplica el plan: guarda primero conf/ y las apps de Tomcat en `backup`, y si algo falla
/// deja todo como estaba.
pub fn apply(plan: &Plan, new_home: &Path, base: &Path, backup: &Path) -> Result<(), String> {
    let conf = base.join("conf");
    copy_dir(&conf, &backup.join("conf")).map_err(|e| format!("No pude respaldar conf/: {e}"))?;
    let result = (|| -> Result<(), String> {
        for name in plan.conf.replace.iter().chain(&plan.conf.add) {
            fs::copy(new_home.join("conf").join(name), conf.join(name)).map_err(|e| format!("No pude copiar conf/{name}: {e}"))?;
        }
        for b in plan.bundled.iter().filter(|b| b.action == "replace") {
            let mine = base.join("webapps").join(&b.name);
            let saved = backup.join("webapps").join(&b.name);
            fs::create_dir_all(backup.join("webapps")).map_err(|e| e.to_string())?;
            fs::rename(&mine, &saved).map_err(|e| format!("No pude apartar webapps/{}: {e}", b.name))?;
            copy_dir(&new_home.join("webapps").join(&b.name), &mine).map_err(|e| format!("No pude copiar el {} nuevo: {e}", b.name))?;
            if b.keeps_context {
                let ctx = Path::new("META-INF").join("context.xml");
                fs::copy(saved.join(&ctx), mine.join(&ctx)).map_err(|e| format!("No pude conservar el context.xml de {}: {e}", b.name))?;
            }
        }
        Ok(())
    })();
    if result.is_err() {
        undo(plan, base, backup);
    }
    result
}

/// Deja conf/ y las apps de Tomcat como estaban antes de `apply`.
pub fn undo(plan: &Plan, base: &Path, backup: &Path) {
    for name in plan.conf.replace.iter() {
        let _ = fs::copy(backup.join("conf").join(name), base.join("conf").join(name));
    }
    for name in plan.conf.add.iter() {
        let _ = fs::remove_file(base.join("conf").join(name));
    }
    for b in plan.bundled.iter().filter(|b| b.action == "replace") {
        let saved = backup.join("webapps").join(&b.name);
        if saved.is_dir() {
            let mine = base.join("webapps").join(&b.name);
            let _ = fs::remove_dir_all(&mine);
            let _ = fs::rename(&saved, &mine);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tp-upgrade-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn write(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn plan_de_conf() {
        let root = dir("conf");
        let (old, new, base) = (root.join("old"), root.join("new"), root.join("base"));
        write(&old.join("web.xml"), "web 9");
        write(&new.join("web.xml"), "web 10");
        write(&base.join("web.xml"), "web 9");
        write(&old.join("server.xml"), "server 9");
        write(&new.join("server.xml"), "server 10");
        write(&base.join("server.xml"), "server con puertos");
        write(&new.join("jaspic-providers.xml"), "nuevo");
        write(&old.join("logging.properties"), "igual");
        write(&new.join("logging.properties"), "igual");
        write(&base.join("logging.properties"), "igual");
        write(&old.join("borrado.xml"), "x");
        write(&new.join("borrado.xml"), "y");
        let conf = conf_plan(&old, &new, &base);
        assert_eq!(conf, ConfPlan { replace: vec!["web.xml".into()], add: vec!["jaspic-providers.xml".into()], keep: vec!["server.xml".into()] });

        // Aplicarlo y deshacerlo deja todo como estaba.
        let (old_home, new_home, inst) = (root.join("h9"), root.join("h10"), root.join("inst"));
        for (h, v) in [(&old_home, "9"), (&new_home, "10")] {
            write(&h.join("conf/web.xml"), &format!("web {v}"));
            write(&h.join("webapps/manager/WEB-INF/web.xml"), &format!("manager {v}"));
            write(&h.join("webapps/manager/META-INF/context.xml"), "abierto");
        }
        write(&inst.join("conf/web.xml"), "web 9");
        write(&inst.join("webapps/manager/WEB-INF/web.xml"), "manager 9");
        write(&inst.join("webapps/manager/META-INF/context.xml"), "solo mi red");
        let p = plan(&old_home, &new_home, &inst, &inst.join("webapps"), "9.0.1", "10.1.2");
        assert!(p.branch_change && p.namespace_change);
        assert_eq!(p.bundled.len(), 1);
        assert!(p.bundled[0].action == "replace" && p.bundled[0].keeps_context);
        let backup = root.join("respaldo");
        apply(&p, &new_home, &inst, &backup).unwrap();
        assert_eq!(fs::read_to_string(inst.join("conf/web.xml")).unwrap(), "web 10");
        assert_eq!(fs::read_to_string(inst.join("webapps/manager/WEB-INF/web.xml")).unwrap(), "manager 10");
        assert_eq!(fs::read_to_string(inst.join("webapps/manager/META-INF/context.xml")).unwrap(), "solo mi red");
        undo(&p, &inst, &backup);
        assert_eq!(fs::read_to_string(inst.join("conf/web.xml")).unwrap(), "web 9");
        assert_eq!(fs::read_to_string(inst.join("webapps/manager/WEB-INF/web.xml")).unwrap(), "manager 9");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn avisa_de_apps_javax() {
        let root = dir("apps");
        write(&root.join("vieja/WEB-INF/classes/a/Servlet.class"), "....javax/servlet/http/HttpServlet....");
        write(&root.join("nueva/WEB-INF/classes/a/Servlet.class"), "....jakarta/servlet/http/HttpServlet....");
        write(&root.join("manager/WEB-INF/classes/x.class"), "javax/servlet/");
        let w = app_warnings(&root, "10.1.2");
        assert_eq!(w.len(), 1);
        assert!(w[0].starts_with("vieja:"));
        let w = app_warnings(&root, "9.0.1");
        assert!(w.len() == 1 && w[0].starts_with("nueva:"));
        let _ = fs::remove_dir_all(&root);
    }
}
