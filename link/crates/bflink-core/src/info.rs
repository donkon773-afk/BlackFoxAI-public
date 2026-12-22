//! Сведения о компьютере. Один и тот же вид у этого ПК и у ответа агента `/status`,
//! поэтому все поля необязательны: старый агент может что-то не присылать.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ram {
    pub total_gb: f64,
    pub free_gb: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gpu {
    pub name: String,
    pub mem_total_mb: Option<f64>,
    pub mem_used_mb: Option<f64>,
    pub mem_free_mb: Option<f64>,
    pub temp_c: Option<f64>,
    pub util: Option<f64>,
    pub power_w: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub host: String,
    pub cpu_name: String,
    pub cpu_load: f64,
    pub ram: Ram,
    pub gpus: Vec<Gpu>,
}
