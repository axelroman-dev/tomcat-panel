//! Uso de CPU, memoria y sesiones de cada Tomcat, para las gráficas. Se guarda en
//! panel-data/metrics.json cada minuto, así sobrevive a un reinicio del panel; nunca más de
//! 24 horas.

use crate::tomcat::{self, Instance};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Cada cuánto se toma una muestra, en segundos.
pub const INTERVAL: u64 = 15;
/// Cuánto historial se guarda: 24 horas.
const KEEP: i64 = 24 * 3600;
/// Puntos como máximo en una respuesta: más no se distinguen en la gráfica.
const MAX_POINTS: usize = 360;
/// Las sesiones se piden al Manager con menos frecuencia: cada minuto.
pub const SESSIONS_EVERY: u64 = 60;

/// Sesiones abiertas de cada app en un momento.
#[derive(Clone, Serialize, Deserialize)]
pub struct SessionSample {
    pub t: i64,
    pub apps: Vec<(String, u64)>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Sample {
    /// Segundos Unix.
    pub t: i64,
    /// Por ciento de todo el servidor (0 a 100).
    pub cpu: f32,
    /// Memoria del proceso (RSS), en bytes.
    pub mem: u64,
}

pub struct Sampler {
    sys: System,
    cpus: usize,
    pub started: i64,
    history: HashMap<String, VecDeque<Sample>>,
    /// -Xmx de la última muestra, en bytes.
    heap: HashMap<String, u64>,
    /// PID de la última muestra: con un proceso nuevo, la primera lectura de CPU no sirve.
    pids: HashMap<String, u32>,
    sessions: HashMap<String, VecDeque<SessionSample>>,
    /// Por qué no hay sesiones de una instancia (sin acceso al Manager, error al leerlas).
    pub session_note: HashMap<String, String>,
}

impl Default for Sampler {
    fn default() -> Self {
        let mut sys = System::new();
        sys.refresh_cpu_usage();
        let cpus = sys.cpus().len().max(1);
        Sampler { sys, cpus, started: chrono::Utc::now().timestamp(), history: HashMap::new(), heap: HashMap::new(), pids: HashMap::new(), sessions: HashMap::new(), session_note: HashMap::new() }
    }
}

/// Lo que se guarda en el archivo.
#[derive(Serialize, Deserialize, Default)]
struct Saved {
    #[serde(default)]
    samples: HashMap<String, Vec<Sample>>,
    #[serde(default)]
    sessions: HashMap<String, Vec<SessionSample>>,
    #[serde(default)]
    heap: HashMap<String, u64>,
}

impl Sampler {
    /// El historial, para guardarlo en el archivo.
    pub fn snapshot(&self) -> String {
        let saved = Saved {
            samples: self.history.iter().map(|(k, v)| (k.clone(), v.iter().copied().collect())).collect(),
            sessions: self.sessions.iter().map(|(k, v)| (k.clone(), v.iter().cloned().collect())).collect(),
            heap: self.heap.clone(),
        };
        serde_json::to_string(&saved).unwrap_or_default()
    }

    /// Carga lo guardado, sin lo de hace más de 24 horas. Un archivo dañado se ignora.
    pub fn restore(&mut self, text: &str) {
        let Ok(saved) = serde_json::from_str::<Saved>(text) else { return };
        let oldest = chrono::Utc::now().timestamp() - KEEP;
        for (id, list) in saved.samples {
            let list: VecDeque<Sample> = list.into_iter().filter(|s| s.t >= oldest).collect();
            if !list.is_empty() {
                self.history.insert(id, list);
            }
        }
        for (id, list) in saved.sessions {
            let list: VecDeque<SessionSample> = list.into_iter().filter(|s| s.t >= oldest).collect();
            if !list.is_empty() {
                self.sessions.insert(id, list);
            }
        }
        self.heap = saved.heap;
        // El historial empieza con la muestra más vieja que quedó, no al arrancar el panel.
        let first = self.history.values().filter_map(|l| l.front().map(|s| s.t)).chain(self.sessions.values().filter_map(|l| l.front().map(|s| s.t))).min();
        if let Some(t) = first {
            self.started = self.started.min(t);
        }
    }

    /// Lee los procesos y anota una muestra por cada Tomcat encendido.
    pub fn sample(&mut self, instances: &[Instance]) {
        let what = ProcessRefreshKind::nothing().with_cmd(UpdateKind::OnlyIfNotSet).with_memory().with_cpu().without_tasks();
        self.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, what);
        let found = tomcat::tomcats_in(&self.sys);
        let now = chrono::Utc::now().timestamp();
        for inst in instances {
            let Some(f) = found.get(&tomcat::base_key(inst)) else { continue };
            // La primera lectura de un proceso nuevo no tiene con qué comparar la CPU: se salta.
            if self.pids.insert(inst.id.clone(), f.proc.pid) != Some(f.proc.pid) {
                continue;
            }
            let cpu = (f.cpu / self.cpus as f32).clamp(0.0, 100.0);
            self.history.entry(inst.id.clone()).or_default().push_back(Sample { t: now, cpu, mem: f.proc.memory });
            match f.proc.heap.as_deref().and_then(tomcat::heap_bytes) {
                Some(h) => self.heap.insert(inst.id.clone(), h),
                None => self.heap.remove(&inst.id),
            };
        }
        let ids: Vec<&str> = instances.iter().map(|i| i.id.as_str()).collect();
        self.history.retain(|id, _| ids.contains(&id.as_str()));
        self.sessions.retain(|id, _| ids.contains(&id.as_str()));
        for list in self.sessions.values_mut() {
            while list.front().is_some_and(|s| now - s.t > KEEP) {
                list.pop_front();
            }
        }
        // Un Tomcat apagado olvida su PID: al volver es un proceso nuevo.
        let alive: Vec<&str> = instances.iter().filter(|i| found.contains_key(&tomcat::base_key(i))).map(|i| i.id.as_str()).collect();
        self.pids.retain(|id, _| alive.contains(&id.as_str()));
        for list in self.history.values_mut() {
            while list.front().is_some_and(|s| now - s.t > KEEP) {
                list.pop_front();
            }
        }
    }

    /// Anota las sesiones de cada app. Las del Manager no cuentan: son del propio panel.
    pub fn record_sessions(&mut self, id: &str, counts: HashMap<String, u64>) {
        let mut apps: Vec<(String, u64)> = counts.into_iter().filter(|(ctx, _)| !matches!(ctx.as_str(), "/manager" | "/host-manager")).collect();
        apps.sort();
        self.session_note.remove(id);
        self.sessions.entry(id.to_string()).or_default().push_back(SessionSample { t: chrono::Utc::now().timestamp(), apps });
    }

    /// Las sesiones de las últimas `hours` horas: por tramo, el máximo de cada app.
    pub fn session_series(&self, id: &str, hours: i64) -> Vec<SessionSample> {
        let since = chrono::Utc::now().timestamp() - hours * 3600;
        let list: Vec<SessionSample> = self.sessions.get(id).map(|l| l.iter().filter(|s| s.t >= since).cloned().collect()).unwrap_or_default();
        downsample_sessions(&list, (hours * 3600) / MAX_POINTS as i64)
    }

    pub fn cpus(&self) -> usize {
        self.cpus
    }

    pub fn heap(&self, id: &str) -> Option<u64> {
        self.heap.get(id).copied()
    }

    /// Las muestras de las últimas `hours` horas, promediadas para no pasar de MAX_POINTS.
    pub fn series(&self, id: &str, hours: i64) -> Vec<Sample> {
        let since = chrono::Utc::now().timestamp() - hours * 3600;
        let list: Vec<Sample> = self.history.get(id).map(|l| l.iter().filter(|s| s.t >= since).copied().collect()).unwrap_or_default();
        downsample(&list, (hours * 3600) / MAX_POINTS as i64)
    }
}

/// Agrupa en tramos de `step` segundos: promedio de la CPU y de la memoria. Un tramo sin
/// muestras queda como hueco, así la gráfica muestra cuándo estuvo apagado.
pub fn downsample(list: &[Sample], step: i64) -> Vec<Sample> {
    if step <= INTERVAL as i64 {
        return list.to_vec();
    }
    let mut out: Vec<Sample> = Vec::new();
    let mut bucket: Vec<&Sample> = Vec::new();
    let flush = |bucket: &mut Vec<&Sample>, out: &mut Vec<Sample>| {
        if bucket.is_empty() {
            return;
        }
        let n = bucket.len() as f64;
        let t = bucket[bucket.len() - 1].t;
        let cpu = (bucket.iter().map(|s| s.cpu as f64).sum::<f64>() / n) as f32;
        let mem = (bucket.iter().map(|s| s.mem as f64).sum::<f64>() / n) as u64;
        out.push(Sample { t, cpu, mem });
        bucket.clear();
    };
    let mut current = None;
    for s in list {
        let b = s.t.div_euclid(step);
        if current != Some(b) {
            flush(&mut bucket, &mut out);
            current = Some(b);
        }
        bucket.push(s);
    }
    flush(&mut bucket, &mut out);
    out
}

/// Agrupa en tramos de `step` segundos y se queda con el máximo de cada app: el pico es lo
/// que importa de las sesiones.
pub fn downsample_sessions(list: &[SessionSample], step: i64) -> Vec<SessionSample> {
    if step <= SESSIONS_EVERY as i64 {
        return list.to_vec();
    }
    let mut out: Vec<SessionSample> = Vec::new();
    for s in list {
        let b = s.t.div_euclid(step);
        match out.last_mut() {
            Some(last) if last.t.div_euclid(step) == b => {
                for (app, n) in &s.apps {
                    match last.apps.iter_mut().find(|(a, _)| a == app) {
                        Some(slot) => slot.1 = slot.1.max(*n),
                        None => last.apps.push((app.clone(), *n)),
                    }
                }
                last.t = s.t;
            }
            _ => out.push(s.clone()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promedia_por_tramos() {
        let s = |t, cpu, mem| Sample { t, cpu, mem };
        let list = [s(0, 10.0, 100), s(15, 20.0, 200), s(30, 30.0, 300), s(45, 40.0, 400), s(600, 50.0, 500)];
        let out = downsample(&list, 30);
        let got: Vec<(i64, f32, u64)> = out.iter().map(|x| (x.t, x.cpu, x.mem)).collect();
        assert_eq!(got, vec![(15, 15.0, 150), (45, 35.0, 350), (600, 50.0, 500)]);
        assert_eq!(downsample(&list, 15).len(), 5);
    }

    #[test]
    fn sesiones_por_tramo_con_el_maximo() {
        let s = |t, a: u64, b: u64| SessionSample { t, apps: vec![("/a".into(), a), ("/b".into(), b)] };
        let out = downsample_sessions(&[s(0, 1, 9), s(60, 5, 2), s(120, 3, 3), s(400, 0, 0)], 180);
        let got: Vec<(i64, Vec<u64>)> = out.iter().map(|x| (x.t, x.apps.iter().map(|a| a.1).collect())).collect();
        assert_eq!(got, vec![(120, vec![5, 9]), (400, vec![0, 0])]);
        let mut m = Sampler::default();
        m.record_sessions("i", HashMap::from([("/tienda".into(), 4), ("/manager".into(), 1)]));
        assert_eq!(m.session_series("i", 1)[0].apps, vec![("/tienda".to_string(), 4)]);
    }

    #[test]
    fn guarda_y_recupera_el_historial() {
        let now = chrono::Utc::now().timestamp();
        let mut a = Sampler::default();
        a.history.insert("i".into(), VecDeque::from([Sample { t: now - KEEP - 60, cpu: 1.0, mem: 1 }, Sample { t: now - 30, cpu: 2.5, mem: 2048 }]));
        a.record_sessions("i", HashMap::from([("/tienda".into(), 3)]));
        let mut b = Sampler::default();
        b.restore(&a.snapshot());
        // Lo de hace más de 24 horas no vuelve.
        let got: Vec<(f32, u64)> = b.history["i"].iter().map(|s| (s.cpu, s.mem)).collect();
        assert_eq!(got, vec![(2.5, 2048)]);
        assert_eq!(b.session_series("i", 1)[0].apps, vec![("/tienda".to_string(), 3)]);
        assert_eq!(b.started, now - 30);
        b.restore("basura");
        assert_eq!(b.history["i"].len(), 1);
    }

    #[test]
    fn lee_el_xmx() {
        assert_eq!(tomcat::heap_bytes("512m"), Some(512 << 20));
        assert_eq!(tomcat::heap_bytes("2G"), Some(2 << 30));
        assert_eq!(tomcat::heap_bytes("1048576"), Some(1 << 20));
        assert_eq!(tomcat::heap_bytes("mucho"), None);
    }
}
