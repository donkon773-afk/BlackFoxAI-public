//! Ядро BlackFox Link: конфигурация, модель «машин» и общие типы.
//!
//! Совместимость: `terminal.json` старой Python-версии читается. Неизвестные ключи
//! сохраняются при записи, устаревший `laptop` переносится в список машин.

pub mod config;
pub mod info;
pub mod machine;
pub mod paths;

pub use config::{ConfigError, TerminalConfig};
pub use info::{Gpu, Ram, Snapshot};
pub use machine::{AGENT_PORT, Machine, MachineKind};
