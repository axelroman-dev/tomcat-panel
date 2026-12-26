//! Formulario de puertos y memoria de una instancia. Los puertos se cambian en server.xml
//! tocando solo el número; la memoria va en las opciones de Java que el panel pasa al iniciar.

use crate::provision::replace_ranges;
use std::collections::HashMap;

#[derive(serde::Serialize, Clone)]
pub struct PortRow {
    /// Posición del <Connector> en el archivo; "shutdown" para el puerto de apagado.
    pub key: String,
    pub kind: String,
    pub port: Option<u16>,
    /// Usa una variable como ${port.http}: no se edita aquí.
    pub fixed: bool,
}

fn parse(text: &str) -> Result<roxmltree::Document<'_>, String> {
    let opts = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    roxmltree::Document::parse_with_options(text, opts).map_err(|e| format!("server.xml no es válido: {e}. Corrígelo en la pestaña Archivos."))
}

fn connectors<'a, 'b>(doc: &'b roxmltree::Document<'a>) -> Vec<roxmltree::Node<'a, 'b>> {
    doc.descendants().filter(|n| n.has_tag_name("Connector")).collect()
}

fn kind(n: &roxmltree::Node) -> &'static str {
    let protocol = n.attribute("protocol").unwrap_or("HTTP/1.1").to_ascii_lowercase();
    if protocol.contains("ajp") {
        "AJP"
    } else if n.attribute("SSLEnabled").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        "HTTPS"
    } else {
        "HTTP"
    }
}

pub fn ports(text: &str) -> Result<Vec<PortRow>, String> {
    let doc = parse(text)?;
    let raw = doc.root_element().attribute("port").unwrap_or("");
    let mut rows = vec![PortRow {
        key: "shutdown".into(),
        kind: "Apagado".into(),
        port: raw.trim().parse().ok().filter(|p| *p > 0),
        fixed: raw.contains("${"),
    }];
    for (i, c) in connectors(&doc).iter().enumerate() {
        let raw = c.attribute("port").unwrap_or("");
        rows.push(PortRow { key: i.to_string(), kind: kind(c).into(), port: raw.trim().parse().ok(), fixed: raw.contains("${") });
    }
    Ok(rows)
}

/// Cambia los puertos pedidos. `-1` en el de apagado lo deja desactivado.
/// Si un conector HTTP redirige al puerto HTTPS viejo, también se actualiza su redirectPort.
pub fn apply_ports(text: &str, wanted: &HashMap<String, i32>) -> Result<String, String> {
    let doc = parse(text)?;
    let mut edits = Vec::new();
    let mut moved: HashMap<String, String> = HashMap::new(); // puerto viejo -> nuevo
    let root = doc.root_element();
    if let Some(&p) = wanted.get("shutdown") {
        if p != -1 && !(1..=65535).contains(&p) {
            return Err("El puerto de apagado debe estar entre 1 y 65535.".into());
        }
        let a = root.attributes().find(|a| a.name() == "port").ok_or("<Server> no tiene el atributo port.")?;
        if a.value().contains("${") {
            return Err("El puerto de apagado usa una variable: cámbialo en la pestaña Archivos.".into());
        }
        if a.value().trim() != p.to_string() {
            edits.push((a.range_value(), p.to_string()));
        }
    }
    let list = connectors(&doc);
    for (key, &p) in wanted.iter().filter(|(k, _)| k.as_str() != "shutdown") {
        let i: usize = key.parse().map_err(|_| "Conector no válido.")?;
        let c = list.get(i).ok_or("Ese conector ya no existe. Recarga los ajustes.")?;
        if !(1..=65535).contains(&p) {
            return Err(format!("El puerto {} debe estar entre 1 y 65535.", kind(c)));
        }
        let a = c.attributes().find(|a| a.name() == "port").ok_or("Un <Connector> no tiene puerto.")?;
        if a.value().contains("${") {
            return Err("Ese conector usa una variable: cámbialo en la pestaña Archivos.".into());
        }
        if a.value().trim() != p.to_string() {
            moved.insert(a.value().trim().to_string(), p.to_string());
            edits.push((a.range_value(), p.to_string()));
        }
    }
    for c in &list {
        if let Some(a) = c.attributes().find(|a| a.name() == "redirectPort") {
            let changes_own_port = edits.iter().any(|(r, _)| *r == a.range_value());
            if let (Some(new), false) = (moved.get(a.value().trim()), changes_own_port) {
                edits.push((a.range_value(), new.clone()));
            }
        }
    }
    Ok(replace_ranges(text, edits))
}

// ---------- Memoria ----------

/// "-Xmx2g" -> megas.
fn to_mb(value: &str) -> Option<u64> {
    let v = value.trim();
    let (num, unit) = v.split_at(v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len()));
    let n: u64 = num.parse().ok()?;
    match unit.to_ascii_lowercase().as_str() {
        "g" => Some(n * 1024),
        "m" => Some(n),
        "k" => Some(n / 1024),
        "" => Some(n / 1024 / 1024),
        _ => None,
    }
}

/// Lee -Xms y -Xmx (el último gana, como en Java).
pub fn heap(opts: &str) -> (Option<u64>, Option<u64>) {
    let mut xms = None;
    let mut xmx = None;
    for t in opts.split_whitespace() {
        if let Some(v) = t.strip_prefix("-Xms") {
            xms = to_mb(v);
        } else if let Some(v) = t.strip_prefix("-Xmx") {
            xmx = to_mb(v);
        }
    }
    (xms, xmx)
}

fn format_mb(mb: u64) -> String {
    if mb % 1024 == 0 { format!("{}g", mb / 1024) } else { format!("{mb}m") }
}

/// Reemplaza -Xms y -Xmx en las opciones de Java y deja intacto lo demás.
pub fn with_heap(opts: &str, xms: Option<u64>, xmx: Option<u64>, total_mb: u64) -> Result<String, String> {
    if let (Some(a), Some(b)) = (xms, xmx) {
        if a > b {
            return Err("La memoria inicial no puede ser mayor que la máxima.".into());
        }
    }
    for v in [xms, xmx].into_iter().flatten() {
        if v < 64 {
            return Err("Usa al menos 64 MB.".into());
        }
        if total_mb > 0 && v > total_mb {
            return Err(format!("Este servidor tiene {} de memoria.", human(total_mb)));
        }
    }
    let mut out: Vec<String> = Vec::new();
    if let Some(v) = xms {
        out.push(format!("-Xms{}", format_mb(v)));
    }
    if let Some(v) = xmx {
        out.push(format!("-Xmx{}", format_mb(v)));
    }
    out.extend(opts.split_whitespace().filter(|t| !t.starts_with("-Xms") && !t.starts_with("-Xmx")).map(String::from));
    Ok(out.join(" "))
}

/// Las opciones de Java sin -Xms ni -Xmx.
pub fn other_opts(opts: &str) -> String {
    opts.split_whitespace().filter(|t| !t.starts_with("-Xms") && !t.starts_with("-Xmx")).collect::<Vec<_>>().join(" ")
}

pub fn human(mb: u64) -> String {
    if mb >= 1024 { format!("{:.1} GB", mb as f64 / 1024.0).replace(".0 GB", " GB") } else { format!("{mb} MB") }
}

/// Si setenv define -Xmx, pisa lo que el panel pase: hay que avisarlo.
pub fn setenv_heap(text: &str) -> bool {
    text.lines().filter(|l| {
        let l = l.trim_start();
        !l.starts_with('#') && !l.to_ascii_lowercase().starts_with("rem ")
    }).any(|l| l.contains("-Xmx") || l.contains("-Xms"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<Server port="8005" shutdown="SHUTDOWN">
  <Service name="Catalina">
    <Connector port="8080" protocol="HTTP/1.1" redirectPort="8443"/>
    <!-- <Connector port="9999"/> -->
    <Connector port="8443" SSLEnabled="true"/>
    <Connector port="${ajp.port}" protocol="AJP/1.3"/>
    <Engine name="Catalina" defaultHost="localhost"><Host name="localhost"/></Engine>
  </Service>
</Server>"#;

    #[test]
    fn lee_y_cambia_puertos() {
        let rows = ports(XML).unwrap();
        let summary: Vec<_> = rows.iter().map(|r| (r.key.as_str(), r.kind.as_str(), r.port, r.fixed)).collect();
        assert_eq!(summary, [("shutdown", "Apagado", Some(8005), false), ("0", "HTTP", Some(8080), false), ("1", "HTTPS", Some(8443), false), ("2", "AJP", None, true)]);

        let wanted = HashMap::from([("shutdown".to_string(), 9005), ("0".to_string(), 9080), ("1".to_string(), 9443)]);
        let out = apply_ports(XML, &wanted).unwrap();
        assert!(out.contains(r#"<Server port="9005""#));
        assert!(out.contains(r#"<Connector port="9080" protocol="HTTP/1.1" redirectPort="9443"/>"#), "{out}");
        assert!(out.contains(r#"<Connector port="9443" SSLEnabled="true"/>"#));
        assert!(out.contains("<!-- <Connector port=\"9999\"/> -->"));

        assert!(apply_ports(XML, &HashMap::from([("2".to_string(), 8009)])).is_err());
        assert!(apply_ports(XML, &HashMap::from([("0".to_string(), 70000)])).is_err());
        assert!(apply_ports(XML, &HashMap::from([("shutdown".to_string(), -1)])).unwrap().contains(r#"<Server port="-1""#));
    }

    #[test]
    fn memoria_en_las_opciones() {
        assert_eq!(heap("-Xms512m -Dx=1 -Xmx2g"), (Some(512), Some(2048)));
        assert_eq!(heap("-Xmx1G -Xmx3g"), (None, Some(3072)));
        assert_eq!(with_heap("-Xmx1g -Dfile.encoding=UTF-8", Some(512), Some(1536), 8192).unwrap(), "-Xms512m -Xmx1536m -Dfile.encoding=UTF-8");
        assert_eq!(with_heap("-Xms1g -Xmx2g -Da=b", None, None, 8192).unwrap(), "-Da=b");
        assert!(with_heap("", Some(2048), Some(1024), 8192).is_err());
        assert!(with_heap("", None, Some(16384), 8192).is_err());
        assert!(setenv_heap("export CATALINA_OPTS=\"-Xmx4g\"\n"));
        assert!(!setenv_heap("# CATALINA_OPTS=-Xmx4g\n"));
    }
}
