//! Kill-switch для Студии: идущие ходы останавливаются, поручения очереди ставятся на паузу (studio_core.py
//! `Studio.halt`, вызывается из `halt_running` в hub_parts/19_auth_security.py).

use std::sync::atomic::Ordering;

use bf_db::Read;

use super::store::s;
use super::Studio;

impl Studio {
    /// `Studio.halt`: отменить все ходы (и их сессии кода), очередь — на паузу, проверки ревизий — стоп.
    /// -> сколько ходов остановлено.
    pub fn halt(&self) -> usize {
        let turns: Vec<_> = {
            let _g = self.big_lock();
            let turns = self.running().values().cloned().collect();
            // ошибка базы не мешает остановить сами ходы
            let _ = self.store.write(|w| {
                for (_, row) in w.scan("turn_jobs")? {
                    let state = s(&row, "state");
                    if matches!(state.as_str(), "queued" | "starting" | "running") {
                        let next = if state == "queued" { "reauth" } else { "stopping" };
                        self.queue
                            .pause(w, &row, next, "Работа остановлена общим выключателем")?;
                    }
                }
                Ok(())
            });
            turns
        };
        for turn in &turns {
            turn.cancel();
            if let Some(session) = turn.session.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                session.cancel.store(true, Ordering::Relaxed);
            }
        }
        super::evidence::halt();
        turns.len()
    }
}
