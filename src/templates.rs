//! Plantillas para crear instancias: versión de Tomcat, Java, memoria y desde qué puertos buscar.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct Template {
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// Versión de Tomcat que se elige al usarla, si está descargada. Vacío: la que elija quien crea.
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub java_home: String,
    /// Memoria inicial y máxima en MB.
    #[serde(default)]
    pub xms: Option<u64>,
    #[serde(default)]
    pub xmx: Option<u64>,
    /// Otras opciones de Java, sin -Xms ni -Xmx.
    #[serde(default)]
    pub java_opts: String,
    /// Desde qué puerto buscar uno libre para HTTP y para el apagado.
    #[serde(default)]
    pub http_port: Option<u16>,
    #[serde(default)]
    pub shutdown_port: Option<u16>,
}

pub const DEFAULT_HTTP: u16 = 8080;
pub const DEFAULT_SHUTDOWN: u16 = 8005;

impl Template {
    /// Revisa y limpia lo que llega del formulario.
    pub fn clean(mut self) -> Result<Self, String> {
        self.name = self.name.trim().to_string();
        self.version = self.version.trim().to_string();
        self.java_home = self.java_home.trim().to_string();
        self.java_opts = crate::settings::other_opts(self.java_opts.trim());
        if self.name.is_empty() || self.name.chars().count() > 60 {
            return Err("Escribe un nombre para la plantilla (hasta 60 caracteres).".into());
        }
        if !self.version.is_empty() && !crate::versions::valid(&self.version) {
            return Err("La versión de Tomcat no es válida.".into());
        }
        if let (Some(a), Some(b)) = (self.xms, self.xmx) {
            if a > b {
                return Err("La memoria inicial no puede ser mayor que la máxima.".into());
            }
        }
        if [self.xms, self.xmx].into_iter().flatten().any(|v| v < 64) {
            return Err("La memoria va en MB y necesita al menos 64.".into());
        }
        for p in [self.http_port, self.shutdown_port].into_iter().flatten() {
            if p < 1024 {
                return Err(format!("El puerto {p} es de sistema: usa uno desde el 1024."));
            }
        }
        if self.http_port.is_some() && self.http_port == self.shutdown_port {
            return Err("Los puertos HTTP y de apagado tienen que ser distintos.".into());
        }
        Ok(self)
    }

    /// Las opciones de Java de una instancia creada con esta plantilla.
    pub fn java_options(&self, total_mb: u64) -> Result<String, String> {
        crate::settings::with_heap(&self.java_opts, self.xms, self.xmx, total_mb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revisa_plantillas() {
        let t = Template { name: " Producción ".into(), xms: Some(512), xmx: Some(2048), java_opts: "-Xmx1g -Dfile.encoding=UTF-8".into(), http_port: Some(9080), ..Default::default() };
        let t = t.clean().unwrap();
        assert_eq!(t.name, "Producción");
        assert_eq!(t.java_opts, "-Dfile.encoding=UTF-8");
        let opts = t.java_options(16384).unwrap();
        assert_eq!(crate::settings::heap(&opts), (Some(512), Some(2048)));
        assert!(opts.ends_with("-Dfile.encoding=UTF-8"), "{opts}");
        assert!(Template { name: "x".into(), xms: Some(4096), xmx: Some(1024), ..Default::default() }.clean().is_err());
        assert!(Template { name: "x".into(), http_port: Some(80), ..Default::default() }.clean().is_err());
        assert!(Template { name: "".into(), ..Default::default() }.clean().is_err());
        assert!(Template { name: "x".into(), version: "11".into(), ..Default::default() }.clean().is_err());
    }
}
