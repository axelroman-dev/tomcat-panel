//! Uso de CPU y memoria de cada Tomcat, para las gráficas. Se guarda en memoria: el
//! historial empieza cuando arranca el panel.

use crate::tomcat::{self, Instance};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Cada cuánto se toma una muestra, en segundos.
pub const INTERVAL: u64 = 15;
/// Cuánto historial se guarda: 24 horas.
const KEEP: i64 = 24 * 3600;
/// Puntos como máximo en una respuesta: más no se distinguen en la gráfica.
const MAX_POINTS: usize = 360;

#[derive(Clone, Copy, Serialize)]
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
}

impl Default for Sampler {
    fn default() -> Self {
        let mut sys = System::new();
        sys.refresh_cpu_usage();
        let cpus = sys.cpus().len().max(1);
        Sampler { sys, cpus, started: chrono::Utc::now().timestamp(), history: HashMap::new(), heap: HashMap::new(), pids: HashMap::new() }
    }
}

impl Sampler {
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
        // Un Tomcat apagado olvida su PID: al volver es un proceso nuevo.
        let alive: Vec<&str> = instances.iter().filter(|i| found.contains_key(&tomcat::base_key(i))).map(|i| i.id.as_str()).collect();
        self.pids.retain(|id, _| alive.contains(&id.as_str()));
        for list in self.history.values_mut() {
            while list.front().is_some_and(|s| now - s.t > KEEP) {
                list.pop_front();
            }
        }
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
    fn lee_el_xmx() {
        assert_eq!(tomcat::heap_bytes("512m"), Some(512 << 20));
        assert_eq!(tomcat::heap_bytes("2G"), Some(2 << 30));
        assert_eq!(tomcat::heap_bytes("1048576"), Some(1 << 20));
        assert_eq!(tomcat::heap_bytes("mucho"), None);
    }
}
