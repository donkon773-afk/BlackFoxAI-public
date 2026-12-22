//! bf-agent — узел BlackFox на машине.
//!
//! Библиотека: всё, что делает узел OnePC Plus, — канал и сопряжение, права
//! (мониторинг, полный доступ, владелец), файлы, процессы, вычисления, экран и ввод,
//! профиль state.bin, автозапуск; и действия машины, которые раньше выполнял агент
//! BlackFox Link (`machine`: rpc-server, питание, брандмауэр, настройки, замер скорости).
//! Окно OnePC (`onepc`) и BlackFox Link — клиенты этой библиотеки.
//! Бинарник `bf-agent` запускает тот же узел в фоне, без окна (`src/main.rs`), и проводит
//! сопряжение в консоли (`--pair`, модуль `pair`).
pub mod actions;
pub mod autostart;
pub mod hubnode;
pub mod jobs;
pub mod machine;
pub mod metrics;
pub mod node;
pub mod pair;
pub mod screen;
pub mod store;
pub mod tree;
pub mod wire;

/// Версия агента в ответе `MachineStatus`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests;
