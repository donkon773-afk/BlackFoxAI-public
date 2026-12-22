//! Запуск внешней программы (hub_toolbox/external.py `run`) с проверкой бюджета памяти хоста (hub_budget.py `ensure`).

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::proc::{self, RunErr};

const MAX_RUN_OUTPUT: usize = 4 * 1024 * 1024;
const GIB: f64 = (1u64 << 30) as f64;

/// Код завершения, stdout, stderr.
pub type Ran = (i32, String, String);

#[cfg(test)]
pub type Fake = Box<dyn FnMut(&[String], &Path, u64) -> Result<Ran, String>>;

#[cfg(test)]
thread_local! {
    /// Подставная программа вместо настоящей (в Python-тестах — `monkeypatch external.run`).
    pub static FAKE: std::cell::RefCell<Option<Fake>> = const { std::cell::RefCell::new(None) };
}

/// Раздел `settings.budget` из `config.json` хаба: `BLACKFOX_DATA` или папка `data` рядом с программой.
fn budget_config() -> Value {
    let folder = std::env::var_os("BLACKFOX_DATA").filter(|v| !v.is_empty()).map(Into::into);
    let folder = folder.or_else(|| Some(std::env::current_exe().ok()?.parent()?.join("data")));
    let read = |dir: std::path::PathBuf| -> Option<Value> {
        let raw = std::fs::read(dir.join("config.json")).ok()?;
        let text = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
        Some(serde_json::from_slice::<Value>(text).ok()?["settings"]["budget"].take())
    };
    folder.and_then(read).unwrap_or(Value::Null)
}

/// `hub_budget.ensure()`: в режиме «Игра» и без запаса виртуальной памяти тяжёлые программы не запускаются.
pub fn budget(config: &Value, free: Option<u64>) -> Result<(), String> {
    if config["mode"] == "game" {
        return Err("В режиме «Игра» новые тяжёлые программы не запускаются. Переключите режим на «Работа» или \
                    «Ночь»."
            .into());
    }
    let free = free.ok_or(
        "Не удалось узнать свободную виртуальную память. Тяжёлый запуск отложен; проверьте датчик памяти.",
    )? as f64;
    let need = config["virtual_min_gb"].as_f64().filter(|x| (1.0..=256.0).contains(x)).unwrap_or(6.0) * GIB;
    if free < need {
        return Err(format!(
            "Недостаточно свободной виртуальной памяти: {:.1} ГБ; нужен запас {:.1} ГБ. Закройте тяжёлые программы.",
            free / GIB,
            need / GIB
        ));
    }
    Ok(())
}

fn clip_text(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(&raw[..raw.len().min(MAX_RUN_OUTPUT)]).into_owned();
    if raw.len() > MAX_RUN_OUTPUT {
        return text + "\n… (вывод обрезан)";
    }
    text
}

/// Запустить программу без оболочки в папке `cwd`; `timeout` — в секундах.
pub fn run(argv: &[String], cwd: &Path, timeout: u64) -> Result<Ran, String> {
    #[cfg(test)]
    if let Some(answer) = FAKE.with_borrow_mut(|f| f.as_mut().map(|f| f(argv, cwd, timeout))) {
        return answer;
    }
    budget(&budget_config(), crate::t_memory::system_memory().and_then(|m| m.commit_free))?;
    if argv.iter().any(|a| a.contains('\0')) {
        return Err("Недопустимый символ в аргументах программы".into());
    }
    match proc::run_tree(argv, Duration::from_secs(timeout), None, Some(cwd)) {
        Ok(d) => Ok((d.code.unwrap_or(-1), clip_text(&d.stdout), clip_text(&d.stderr))),
        Err(RunErr::Timeout) => Err(format!("Программа не ответила за {timeout} с и была остановлена")),
        Err(RunErr::Spawn(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("Не найдена программа для запуска: {}", argv[0]))
        }
        Err(RunErr::Spawn(e)) => Err(format!("Не удалось запустить программу: {e}")),
    }
}
