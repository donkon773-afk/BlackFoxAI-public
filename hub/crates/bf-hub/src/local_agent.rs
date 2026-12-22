//! Узел хаба: действия агента узла в процессе на машине хаба (16_nodes.py `agentlib.run_action(..., local=True)`).
//!
//! Windows: агент узла — bf-agent, вшитый в bf-hub.exe как библиотека (`bf_agent::hubnode::HubNode::local`): без
//! порта, сети и подписи, Python не нужен. Папка узла — `data\local_agent` (agent.json — ограничения владельца,
//! actions.log, keep_awake.json). Фоновые задачи агента (установка движков, загрузки) живут вместе с хабом.
//!
//! Другие системы: bf-agent для них пока не собирается — Rust-хаб держит один постоянный дочерний процесс Python,
//! который импортирует node_agent.py из корня хаба и исполняет действия по запросам через stdin/stdout (JSON-строки
//! с id). Сеть не открывается; danger_gate и классификация действий выполняются хабом до вызова, как в Python.

#[cfg(windows)]
mod imp {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use bf_agent::hubnode::{Config, HubNode, RealNodeHost};
    use serde_json::{json, Value};

    use crate::app::App;

    static NODE: Mutex<Option<Arc<HubNode>>> = Mutex::new(None);

    fn node(app: &App) -> Result<Arc<HubNode>, String> {
        let mut g = NODE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = g.as_ref() {
            return Ok(n.clone());
        }
        let dir = app.data_dir.join("local_agent");
        let n = HubNode::local(Config::from_env(&dir), Arc::new(RealNodeHost::default()))
            .map_err(|e| format!("агент узла хаба не запущен: {e:#}"))?;
        // замеры машины хаба (ЦП, ОЗУ, видеокарты) — фоновый сборщик bf-agent, раз в 1,5 с
        bf_agent::hubnode::info::start_telemetry(&n);
        *g = Some(n.clone());
        Ok(n)
    }

    /// `agentlib.telemetry.get()` машины хаба: последний замер bf-agent (ЦП, ОЗУ, видеокарты NVIDIA).
    pub fn host_telemetry(app: &App) -> Option<Value> {
        let n = node(app).ok()?;
        Some(bf_agent::hubnode::info::telemetry(&n)).filter(Value::is_object)
    }

    /// `agentlib.sysinfo(light)` машины хаба: ОС, диски, сеть, LM Studio и процессы llama — как у узла с bf-agent.
    pub fn host_sysinfo(app: &App, light: bool) -> Option<Value> {
        let n = node(app).ok()?;
        Some(bf_agent::hubnode::info::sysinfo(&n, light)).filter(Value::is_object)
    }

    /// `agentlib.run_action(action, args, local=True)`: действие bf-agent в процессе хаба, не дольше `timeout_s`.
    pub fn run_action(app: &App, action: &str, args: &Value, timeout_s: f64) -> Value {
        let n = match node(app) {
            Ok(n) => n,
            Err(e) => return json!({"ok": false, "error": e}),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let (action, args) = (action.to_string(), args.clone());
        let spawned = std::thread::Builder::new()
            .name("local-agent".into())
            .spawn(move || {
                let _ = tx.send(bf_agent::hubnode::actions::run_action(&n, &action, &args, None));
            });
        if spawned.is_err() {
            return json!({"ok": false, "error": "агент узла хаба: поток не запущен"});
        }
        match rx.recv_timeout(Duration::from_secs_f64(timeout_s.clamp(1.0, 3600.0))) {
            Ok(v) if v.is_object() => v,
            Ok(_) => json!({"ok": false, "error": "агент узла хаба вернул пустой ответ"}),
            Err(_) => json!({"ok": false, "error": "агент узла хаба не ответил вовремя"}),
        }
    }
}

#[cfg(windows)]
pub use imp::{host_sysinfo, host_telemetry, run_action};

#[cfg(not(windows))]
pub use python::run_action;

/// На других системах машину хаба описывает сам хаб по /proc (`telemetry::sample_host`).
#[cfg(not(windows))]
pub fn host_telemetry(_app: &crate::app::App) -> Option<serde_json::Value> {
    None
}

#[cfg(not(windows))]
pub fn host_sysinfo(_app: &crate::app::App, _light: bool) -> Option<serde_json::Value> {
    None
}

#[cfg(not(windows))]
mod python {
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

/// Исполнитель: настоящий stdout сохраняется для ответов, печать node_agent уходит в stderr.
const RUNNER: &str = r#"
import sys, os, json, threading
base = sys.argv[1]
sys.path.insert(0, base)
os.chdir(base)
out = os.fdopen(os.dup(1), "w", encoding="utf-8")
os.dup2(2, 1)
sys.stdout = sys.stderr
import node_agent as agent
lock = threading.Lock()
def run(req):
    try:
        r = agent.run_action(req.get("action"), req.get("args") or {}, local=True)
    except Exception as e:
        r = {"ok": False, "error": "%s: %s" % (type(e).__name__, str(e)[:300])}
    line = json.dumps({"id": req.get("id"), "result": r}, ensure_ascii=False, default=str)
    with lock:
        out.write(line + "\n")
        out.flush()
print("[*] local node agent ready", file=sys.stderr, flush=True)
for raw in sys.stdin:
    try:
        req = json.loads(raw)
    except ValueError:
        continue
    threading.Thread(target=run, args=(req,), daemon=True).start()
"#;

type Pending = Arc<Mutex<HashMap<u64, Sender<Value>>>>;

struct Worker {
    child: Child,
    stdin: ChildStdin,
    pending: Pending,
}

static WORKER: Mutex<Option<Worker>> = Mutex::new(None);
static NEXT: Mutex<u64> = Mutex::new(1);

fn spawn(base: &std::path::Path) -> Result<Worker, String> {
    let py = crate::toolbox::python()
        .ok_or("Python не найден: агент узла хаба (node_agent.py) не запускается")?;
    if !base.join("node_agent.py").is_file() {
        return Err("node_agent.py не найден рядом с хабом".into());
    }
    let mut cmd = Command::new(py);
    cmd.arg("-u")
        .arg("-c")
        .arg(RUNNER)
        .arg(base)
        .current_dir(base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("агент узла хаба не запущен: {e}"))?;
    let stdin = child.stdin.take().ok_or("нет stdin")?;
    let stdout = child.stdout.take().ok_or("нет stdout")?;
    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
    let p2 = pending.clone();
    std::thread::Builder::new()
        .name("local-agent-reader".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let Some(id) = v.get("id").and_then(Value::as_u64) else {
                    continue;
                };
                if let Some(tx) = p2.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                    let _ = tx.send(v.get("result").cloned().unwrap_or(Value::Null));
                }
            }
            // процесс завершился: ждущие получат отказ по таймауту отправителя
            p2.lock().unwrap_or_else(|e| e.into_inner()).clear();
        })
        .map_err(|e| e.to_string())?;
    Ok(Worker {
        child,
        stdin,
        pending,
    })
}

/// `agentlib.run_action(action, args, local=True)` в постоянном процессе агента узла хаба.
pub fn run_action(app: &crate::app::App, action: &str, args: &Value, timeout_s: f64) -> Value {
    let base = app.base.as_path();
    let id = {
        let mut n = NEXT.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
        *n
    };
    let (tx, rx) = channel();
    {
        let mut g = WORKER.lock().unwrap_or_else(|e| e.into_inner());
        let alive = g
            .as_mut()
            .is_some_and(|w| matches!(w.child.try_wait(), Ok(None)));
        if !alive {
            match spawn(base) {
                Ok(w) => *g = Some(w),
                Err(e) => return json!({"ok": false, "error": e}),
            }
        }
        let w = g.as_mut().expect("worker");
        w.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let line = json!({"id": id, "action": action, "args": args}).to_string() + "\n";
        if w.stdin
            .write_all(line.as_bytes())
            .and_then(|_| w.stdin.flush())
            .is_err()
        {
            w.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            let _ = w.child.kill();
            *g = None;
            return json!({"ok": false, "error": "агент узла хаба не отвечает"});
        }
    }
    match rx.recv_timeout(Duration::from_secs_f64(timeout_s.clamp(1.0, 3600.0))) {
        Ok(v) if v.is_object() => v,
        Ok(_) => json!({"ok": false, "error": "агент узла хаба вернул пустой ответ"}),
        Err(_) => {
            if let Some(w) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                w.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
            }
            json!({"ok": false, "error": "агент узла хаба не ответил вовремя"})
        }
    }
}

/// При остановке хаба процесс агента завершается вместе с ним.
pub fn shutdown() {
    if let Some(mut w) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = w.child.kill();
    }
}
}
