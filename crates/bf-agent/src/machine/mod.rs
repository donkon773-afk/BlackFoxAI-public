//! Машина: то, что раньше делал отдельный агент BlackFox Link (`bflink-agent`), —
//! состояние и загрузка, rpc-server llama.cpp, схема питания, брандмауэр, настройки
//! `agent.json`, модели, замер скорости и командная строка. Теперь это запросы узла
//! (`Request::MachineStatus` и др.) по каналу bf-core с правами узла.
//!
//! Код перенесён из `link/crates/bflink-agent` (`git log --follow`), HTTP и токен заменены
//! каналом Noise и сопряжением.

pub mod auth;
pub mod config;
pub mod llama;
pub mod ops;
pub mod procs;
pub mod state;
pub mod winops;

pub use ops::{Need, need, quiet};
pub use state::Agent;
pub use winops::{Fake, Host, RealHost};
