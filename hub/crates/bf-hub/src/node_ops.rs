//! Подключение маршрутов узлов и моделей, перенесённых вместе: телеметрия (telemetry.rs), обновление агентов
//! (agent_update.rs), консоль и загрузчик моделей (models_console.rs), каталог агентов (agents.rs),
//! загрузчик установки узла `/e/*` (boot.rs), обновления приложения `/updates/*` (desktop_updates.rs).

use crate::api::{Ctx, Handler};
use crate::http::Resp;

pub fn post_handler(path: &str) -> Option<Handler> {
    crate::telemetry::post_handler(path)
        .or_else(|| crate::agent_update::post_handler(path))
        .or_else(|| crate::models_console::post_handler(path))
        .or_else(|| crate::agents::post_handler(path))
}

pub fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    if path.starts_with("/e/") {
        return Some(crate::boot::get_enroll);
    }
    if path.starts_with("/updates/") {
        return Some(crate::desktop_updates::get_updates);
    }
    crate::telemetry::get_handler(path)
}
