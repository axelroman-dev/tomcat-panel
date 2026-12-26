//! Historial de acciones del panel: un archivo JSON por línea y por mes, en
//! panel-data/audit/AAAA-MM.log, con retención configurable.

use chrono::{Datelike, NaiveDate};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub fn folder(dir: &Path) -> PathBuf {
    dir.join("audit")
}

/// El archivo de un mes, "2026-12" -> audit/2026-12.log.
pub fn file_for(dir: &Path, month: &str) -> PathBuf {
    folder(dir).join(format!("{month}.log"))
}

fn is_month(name: &str) -> bool {
    let b = name.as_bytes();
    name.len() == 7 && b[4] == b'-' && name.bytes().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit())
}

/// Meses con historial, del más reciente al más viejo.
pub fn months(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(folder(dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".log").filter(|m| is_month(m)).map(String::from))
        .collect();
    out.sort_unstable_by(|a, b| b.cmp(a));
    out
}

/// Paneles de antes: el audit.log único se reparte en un archivo por mes.
pub fn migrate(dir: &Path) -> std::io::Result<()> {
    let old = dir.join("audit.log");
    let Ok(text) = fs::read_to_string(&old) else { return Ok(()) };
    fs::create_dir_all(folder(dir))?;
    let mut by_month: std::collections::BTreeMap<String, String> = Default::default();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let month = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| v["time"].as_str().map(|t| t.chars().take(7).collect::<String>()))
            .filter(|m| is_month(m))
            .unwrap_or_else(|| chrono::Local::now().format("%Y-%m").to_string());
        let chunk = by_month.entry(month).or_default();
        chunk.push_str(line);
        chunk.push('\n');
    }
    for (month, chunk) in by_month {
        fs::OpenOptions::new().create(true).append(true).open(file_for(dir, &month))?.write_all(chunk.as_bytes())?;
    }
    fs::remove_file(old)
}

/// Borra los meses que ya no se guardan. Con 0, se guarda todo. Devuelve los borrados.
pub fn prune(dir: &Path, keep_months: u32, today: NaiveDate) -> Vec<String> {
    if keep_months == 0 {
        return Vec::new();
    }
    // El mes actual cuenta: con 3, quedan este mes y los dos anteriores.
    let now = today.year() * 12 + today.month0() as i32;
    let oldest = now - keep_months as i32 + 1;
    let mut removed = Vec::new();
    for m in months(dir) {
        let (y, mo) = (m[..4].parse::<i32>().unwrap_or(0), m[5..].parse::<i32>().unwrap_or(1));
        if y * 12 + mo - 1 < oldest && fs::remove_file(file_for(dir, &m)).is_ok() {
            removed.push(m);
        }
    }
    removed
}

#[derive(Default)]
pub struct Filter {
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    pub user: String,
    pub instance: String,
    pub result: String,
    pub text: String,
}

impl Filter {
    fn in_range(&self, time: &str) -> bool {
        let day = time.get(..10).unwrap_or("");
        self.from.is_none_or(|f| day >= f.format("%Y-%m-%d").to_string().as_str())
            && self.to.is_none_or(|t| day <= t.format("%Y-%m-%d").to_string().as_str())
    }

    fn month_in_range(&self, month: &str) -> bool {
        self.from.is_none_or(|f| month >= f.format("%Y-%m").to_string().as_str())
            && self.to.is_none_or(|t| month <= t.format("%Y-%m").to_string().as_str())
    }

    fn matches(&self, r: &Value) -> bool {
        let s = |k: &str| r[k].as_str().unwrap_or("");
        (self.user.is_empty() || s("user") == self.user)
            && (self.instance.is_empty() || s("instance") == self.instance)
            && (self.result.is_empty() || s("result") == self.result)
            && (self.text.is_empty() || {
                let needle = self.text.to_lowercase();
                ["time", "user", "ip", "instance", "action", "detail"].iter().any(|k| s(k).to_lowercase().contains(&needle))
            })
    }
}

pub struct Found {
    /// Del más reciente al más viejo, hasta el límite pedido.
    pub rows: Vec<Value>,
    /// Cuántos coinciden en total, aunque no todos se devuelvan.
    pub total: usize,
    /// Usuarios e instancias que aparecen en esas fechas, para los filtros.
    pub users: Vec<String>,
    pub instances: Vec<String>,
}

/// Lee el historial con un filtro. `visible` decide qué puede ver quien pregunta.
pub fn search(dir: &Path, filter: &Filter, visible: impl Fn(&Value) -> bool, limit: Option<usize>) -> Found {
    let mut found = Found { rows: Vec::new(), total: 0, users: Vec::new(), instances: Vec::new() };
    let (mut users, mut instances) = (std::collections::BTreeSet::new(), std::collections::BTreeSet::new());
    for month in months(dir).into_iter().filter(|m| filter.month_in_range(m)) {
        let text = fs::read_to_string(file_for(dir, &month)).unwrap_or_default();
        for r in text.lines().rev().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
            if !filter.in_range(r["time"].as_str().unwrap_or("")) || !visible(&r) {
                continue;
            }
            for (set, key) in [(&mut users, "user"), (&mut instances, "instance")] {
                if let Some(v) = r[key].as_str().filter(|v| !v.is_empty()) {
                    set.insert(v.to_string());
                }
            }
            if !filter.matches(&r) {
                continue;
            }
            found.total += 1;
            if limit.is_none_or(|l| found.rows.len() < l) {
                found.rows.push(r);
            }
        }
    }
    found.users = users.into_iter().collect();
    found.instances = instances.into_iter().collect();
    found
}

/// Un campo de CSV. Lo que empieza como fórmula se antepone con ' para que una hoja de
/// cálculo no lo ejecute al abrir el archivo.
fn field(value: &str) -> String {
    let value = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{value}") } else { value.to_string() };
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

/// CSV con BOM, para que Excel lea bien las tildes.
pub fn to_csv(rows: &[Value]) -> String {
    let mut out = String::from("\u{FEFF}Fecha,Usuario,IP,Instancia,Acción,Resultado,Detalle\r\n");
    let names = |r: &str| match r {
        "ok" => "Correcto",
        "warn" => "Con aviso",
        "error" => "Error",
        other => other,
    }
    .to_string();
    for r in rows {
        let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
        let cells = [s("time"), s("user"), s("ip"), s("instance"), s("action"), names(&s("result")), s("detail")];
        out.push_str(&cells.iter().map(|c| field(c)).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("tp-audit-{}", rand::random::<u64>()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn separa_por_mes_y_filtra() {
        let dir = temp();
        let lines = [
            json!({"time":"2026-10-03 10:00:00","user":"ana","instance":"Alfa","action":"Iniciar","result":"ok","detail":""}),
            json!({"time":"2026-11-15 09:00:00","user":"luis","instance":"Beta","action":"Detener","result":"error","detail":"x"}),
            json!({"time":"2026-12-01 08:00:00","user":"ana","instance":"Beta","action":"Desplegar","result":"ok","detail":"demo.war"}),
        ];
        fs::write(dir.join("audit.log"), lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        migrate(&dir).unwrap();
        assert!(!dir.join("audit.log").exists());
        assert_eq!(months(&dir), ["2026-12", "2026-11", "2026-10"]);

        let all = search(&dir, &Filter::default(), |_| true, None);
        assert_eq!(all.total, 3);
        assert_eq!(all.rows[0]["action"], "Desplegar");
        assert_eq!(all.users, ["ana", "luis"]);

        let f = Filter { from: NaiveDate::from_ymd_opt(2026, 11, 1), user: "ana".into(), ..Default::default() };
        assert_eq!(search(&dir, &f, |_| true, None).total, 1);
        let f = Filter { text: "DEMO".into(), ..Default::default() };
        assert_eq!(search(&dir, &f, |_| true, None).total, 1);
        let only_alfa = search(&dir, &Filter::default(), |r| r["instance"] == "Alfa", Some(10));
        assert_eq!((only_alfa.total, only_alfa.instances.len()), (1, 1));
        let limited = search(&dir, &Filter::default(), |_| true, Some(2));
        assert_eq!((limited.rows.len(), limited.total), (2, 3));

        assert_eq!(prune(&dir, 2, NaiveDate::from_ymd_opt(2026, 12, 26).unwrap()), ["2026-10"]);
        assert_eq!(months(&dir), ["2026-12", "2026-11"]);
        assert!(prune(&dir, 0, NaiveDate::from_ymd_opt(2030, 1, 1).unwrap()).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn csv_seguro() {
        let csv = to_csv(&[json!({"time":"2026-12-01 08:00:00","user":"ana","ip":"1.2.3.4","instance":"Alfa","action":"=HYPERLINK(\"x\")","result":"ok","detail":"a, b"})]);
        assert!(csv.starts_with('\u{FEFF}'));
        assert!(csv.contains("\"'=HYPERLINK(\"\"x\"\")\""));
        assert!(csv.contains("\"a, b\""));
        assert!(csv.contains(",Correcto,"));
    }
}
