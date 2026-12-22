//! Вызов инструмента из программы-хозяина (`runner.run`): отдельный процесс той же программы с `--toolbox-worker`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Map, Value};

use crate::catalog::{Arg, Args, FileArg, Tool};
use crate::proc::{run_tree, RunErr};

const MAX_ANSWER: usize = 96 * 1024 * 1024;

static WORKER: OnceLock<PathBuf> = OnceLock::new();

/// Тестам: их собственная программа рабочего режима не знает. Действует один раз, до первого вызова.
pub fn set_worker(exe: impl Into<PathBuf>) {
    let _ = WORKER.set(exe.into());
}

fn pack(a: &Arg) -> Value {
    let f = |x: &FileArg| json!({"__file__": x.name, "b64": base64::engine::general_purpose::STANDARD.encode(&x.data)});
    match a {
        Arg::J(v) => v.clone(),
        Arg::F(x) => f(x),
        Arg::Fs(v) => v.iter().map(f).collect(),
    }
}

/// Ответ рабочего процесса: `{"ok": true, "text", "data", "files", "table"?}` или `{"ok": false, "error"}`.
/// Значения уже проверены `catalog::validate`; срок — `tool.timeout`.
pub fn call(tool: &Tool, values: &Args, cwd: &Path) -> Value {
    let args: Map<String, Value> = values.iter().filter(|(_, v)| !v.is_none()).map(|(k, v)| (k.clone(), pack(v))).collect();
    let request = json!({"tool": tool.id, "args": args}).to_string();
    let fail = |e: String| json!({"ok": false, "error": e});
    let exe = match WORKER.get().cloned().map_or_else(std::env::current_exe, Ok) {
        Ok(p) => p,
        Err(e) => return fail(format!("Не удалось запустить инструмент: {e}")),
    };
    let argv = [exe.to_string_lossy().into_owned(), crate::FLAG.into()];
    let done = match run_tree(&argv, Duration::from_secs(tool.timeout), Some(request.as_bytes()), Some(cwd)) {
        Ok(d) => d,
        Err(RunErr::Timeout) => return fail(format!("Инструмент не уложился в {} с и остановлен", tool.timeout)),
        Err(RunErr::Spawn(e)) => return fail(format!("Не удалось запустить инструмент: {e}")),
    };
    let answer = Some(&done.stdout)
        .filter(|o| done.code == Some(0) && o.len() <= MAX_ANSWER)
        .and_then(|o| serde_json::from_slice::<Value>(o).ok());
    answer.unwrap_or_else(|| {
        let err = String::from_utf8_lossy(&done.stderr);
        let line = err.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("thread "));
        fail(format!("Инструмент завершился с ошибкой{}", line.map(|l| format!(": {}", crate::py::clip(l, 300))).unwrap_or_default()))
    })
}
