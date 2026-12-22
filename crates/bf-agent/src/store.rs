//! Постоянный профиль OnePC Plus: ключ устройства, разрешения, сохранённые ПК, настройки.
//! Файл state.bin шифруется DPAPI текущей учётной записи Windows: скопированный на другой
//! ПК или под другого пользователя, он не расшифруется. Шифрование — `bf_core::vault`.
use crate::node::Access;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{net::Ipv4Addr, path::Path};

/// Входящее разрешение, выданное локально владельцем этого ПК.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Trusted {
    pub key: String,
    pub access: Access,
    pub source: String,
}
/// Исходящая связь: ПК, которым управляет этот узел.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Saved {
    pub key: String,
    pub addr: String,
    pub access: String,
    pub name: String,
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct State {
    pub secret: Option<(Vec<u8>, Vec<u8>)>,
    pub bind: Option<Ipv4Addr>,
    pub port: u16,
    pub trusted: Vec<Trusted>,
    pub remotes: Vec<Saved>,
    /// Открывать экран ПК с правом «Владелец», как только он выходит на связь.
    pub auto_screen: bool,
    pub fps: u8,
    pub lossy: bool,
}
impl Default for State {
    fn default() -> Self {
        Self {
            secret: None,
            bind: None,
            port: 45321,
            trusted: vec![],
            remotes: vec![],
            auto_screen: false,
            fps: 30,
            lossy: false,
        }
    }
}
const ENTROPY: &[u8] = b"OnePC Plus/state/1";
fn dpapi(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    if encrypt {
        bf_core::vault::protect(data, ENTROPY)
    } else {
        bf_core::vault::unprotect(data, ENTROPY)
    }
}
impl State {
    pub fn load(profile: &Path) -> Result<Self> {
        let path = profile.join("state.bin");
        if !path.exists() {
            return Ok(Self::default());
        }
        let plain = dpapi(&std::fs::read(&path)?, false)
            .map_err(|e| anyhow::anyhow!("Профиль создан другой учётной записью или ПК · {e}"))?;
        Ok(serde_json::from_slice(&plain)?)
    }
    /// Запись через временный файл: обрыв питания не оставит половину профиля.
    pub fn save(&self, profile: &Path) -> Result<()> {
        std::fs::create_dir_all(profile)?;
        let tmp = profile.join("state.tmp");
        std::fs::write(&tmp, dpapi(&serde_json::to_vec(self)?, true)?)?;
        std::fs::rename(tmp, profile.join("state.bin"))?;
        Ok(())
    }
}
