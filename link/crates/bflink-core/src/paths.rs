//! Где лежат настройки: `%APPDATA%\BlackFoxLink`, либо `BFLINK_HOME` (тесты, портативный запуск).

use std::path::PathBuf;

pub fn home_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("BFLINK_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("BlackFoxLink")
}

pub fn terminal_path() -> PathBuf {
    home_dir().join("terminal.json")
}

/// Отдельный файл для токена Hugging Face: в `terminal.json` секретам не место.
pub fn secrets_path() -> PathBuf {
    home_dir().join("secrets.json")
}
