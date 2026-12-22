//! Пакет «Инструменты»: POST /api/toolbox (hub_parts/31_toolbox.py `r_toolbox`, hub_toolbox/core.py, runner.py,
//! external.py; бюджет памяти hub_budget.py).
//!
//! Перенесено 1:1: каталог по ролям (снимок `defaults/toolbox.json`), проверка аргументов `core.validate`,
//! файлы (inline base64 и file_id с правами хранилища), дневной лимит, одновременные запуски, история без содержимого,
//! цепочки в `data/toolbox_chains.json`, запуск на узле (подписанный /exec), установка внешних
//! программ из `external.PROGRAMS` в фоне, бюджет памяти (`budget`, `mode_set`), реестр для user/admin и
//! машины VirtualBox (`vm_*`, модуль toolbox_vm).
//!
//! Каталог, проверка аргументов и сами инструменты — крейт bf-toolbox (его же использует bf-agent на узлах). Инструмент
//! исполняется отдельным процессом этой же программы, `bf-hub.exe --toolbox-worker` (JSON в stdin/stdout, срок —
//! `tool.timeout`, по сроку снимается всё дерево процессов, окружение без секретов); Python не нужен.
//!
//! Программы ПК хаба (`apps`, `app_open`, реестр супер-админа) — модуль pc_apps, живые окна (`live_*`) — hub_live,
//! веб-приложения — supervisor, мастерская — workshop, прямой экран машины — vmconsole.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::{is_admin_role, is_super_admin_role, App};
use crate::exec::DangerCtx;
use crate::http::Resp;
use crate::maps::with_ok_false;
use crate::util::{now_iso, py_str, truthy};
pub use bf_toolbox::catalog::*;

#[path = "toolbox_vm.rs"]
pub mod vm;

pub const HTTP_BODY_LIMIT: usize = 40 * 1024 * 1024;
pub const MAX_FILES_BYTES: usize = 24 * 1024 * 1024;
const NODE_FILES_BYTES: usize = 512 * 1024;
const USER_DAILY_LIMIT: i64 = 500;
const MAX_PER_USER: usize = 2;
const MAX_PER_HUB: usize = 4;
const MAX_CHAIN_STEPS: usize = 10;
const MAX_CHAINS_PER_OWNER: usize = 50;
const MAX_CHAIN_ARGS_BYTES: usize = 64 * 1024;
const HISTORY_LIMIT: usize = 50;
const MAX_HISTORY_OWNERS: usize = 2000;
const INSTALL_TIMEOUT_S: u64 = 600;
const INSTALL_OUTPUT_MAX: usize = 8000;
const WINGET_ALREADY: [u32; 2] = [0x8A15_002B, 0x8A15_0061];
const SECRET_ENV: [&str; 6] = ["KEY", "TOKEN", "SECRET", "PASSW", "CREDENTIAL", "AUTH"];

fn node_files_limit_text() -> String {
    format!(
        "Общий размер файлов превышает {} КБ — предел отправки на узел (тело запроса /exec агента ограничено 1 МБ)",
        NODE_FILES_BYTES / 1024
    )
}

fn hub_files_limit_text() -> String {
    format!(
        "Общий размер входных файлов превышает {} МБ (ограничено под предел тела HTTP-запроса хаба {} МБ)",
        MAX_FILES_BYTES / 1_048_576,
        HTTP_BODY_LIMIT / 1_048_576
    )
}

// ---- внешние программы (external.py) -----------------------------------------------------------------------------

/// `external.status()`.
fn programs_status() -> Vec<Value> {
    package()
        .programs
        .iter()
        .map(|prog| {
            let mut paths = Map::new();
            let mut first: Option<String> = None;
            for exe in prog["executables"].as_array().into_iter().flatten() {
                if let Some(found) = find_program(&py_str(exe)) {
                    paths.insert(py_str(exe), json!(found));
                    first.get_or_insert(found);
                }
            }
            let mut item = prog.as_object().cloned().unwrap_or_default();
            item.insert("installed".into(), first.is_some().into());
            item.insert("path".into(), json!(first));
            item.insert("paths".into(), Value::Object(paths));
            Value::Object(item)
        })
        .collect()
}

/// `external.get_program(id)`.
fn get_program(id: &str) -> Option<&'static Value> {
    let key = id.trim().to_lowercase();
    let progs = &package().programs;
    progs.iter().find(|p| py_str(&p["id"]) == key).or_else(|| {
        progs.iter().find(|p| {
            py_str(&p["title"]).to_lowercase() == key
                || p["executables"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|e| py_str(e) == key))
        })
    })
}

/// `external.install_argv(program_id)` для платформы хаба.
fn install_argv(id: &str) -> Option<Vec<String>> {
    let prog = get_program(id)?;
    let pkg = |k: &str| {
        prog.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    if cfg!(windows) {
        let p = pkg("winget")?;
        Some(
            [
                "winget",
                "install",
                "-e",
                "--id",
                &p,
                "--accept-source-agreements",
                "--accept-package-agreements",
                "--disable-interactivity",
            ]
            .map(String::from)
            .to_vec(),
        )
    } else if cfg!(target_os = "linux") {
        Some(vec![
            "apt-get".into(),
            "install".into(),
            "-y".into(),
            pkg("apt")?,
        ])
    } else if cfg!(target_os = "macos") {
        Some(vec!["brew".into(), "install".into(), pkg("brew")?])
    } else {
        None
    }
}

// ---- аргументы и проверка (core.validate) ----------------------------------------------------------------------

/// Ошибка `_ToolboxHttpError` (код, текст).
struct HttpErr(u16, String);

fn herr<T>(code: u16, msg: impl Into<String>) -> Result<T, HttpErr> {
    Err(HttpErr(code, msg.into()))
}

// ---- исполнение инструмента (runner.run) -----------------------------------------------------------------------

fn b64() -> &'static base64::engine::GeneralPurpose {
    &base64::engine::general_purpose::STANDARD
}

/// `base64.b64decode(s, validate=True)`.
fn b64_strict(s: &str) -> Option<Vec<u8>> {
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireCanonical),
    );
    engine.decode(s).ok()
}

/// `clean_env()` для других разделов (менеджер веб-приложений).
pub fn clean_env_pub() -> Vec<(String, String)> {
    clean_env()
}

/// Окружение дочернего процесса без секретов (`runner._env`, `external.clean_env`).
fn clean_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            let up = k.to_uppercase();
            !SECRET_ENV.iter().any(|m| up.contains(m))
        })
        .filter(|(k, _)| k != "PYTHONIOENCODING")
        .collect();
    env.push(("PYTHONIOENCODING".into(), "utf-8".into()));
    env
}

/// Интерпретатор для частей, которые остаются на Python (модули владельца, `agent_systems`, Arma 3 MCP).
pub(crate) fn python() -> Option<String> {
    if let Ok(p) = std::env::var("BLACKFOX_PYTHON") {
        if !p.trim().is_empty() {
            return Some(p);
        }
    }
    let names: &[&str] = if cfg!(windows) {
        &["python", "python3"]
    } else {
        &["python3", "python"]
    };
    names
        .iter()
        .find_map(|n| which_in(n, &path_dirs()))
        .map(|p| p.to_string_lossy().into_owned())
}

pub enum TreeErr {
    Timeout,
    Spawn(std::io::Error),
}

pub struct Done {
    pub code: Option<i64>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Снять процесс вместе с потомками (`external.kill_tree`) — без внешних программ, см. `procs::kill_tree`.
pub fn kill_tree(pid: u32) {
    crate::procs::kill_tree(pid);
}

fn exit_code(st: std::process::ExitStatus) -> Option<i64> {
    if let Some(c) = st.code() {
        return Some(if cfg!(windows) {
            c as u32 as i64
        } else {
            c as i64
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        return st.signal().map(|s| -(s as i64));
    }
    #[allow(unreachable_code)]
    None
}

/// `external.run_tree(argv, timeout, data)`: по сроку снимается всё дерево процессов.
pub fn run_tree(
    argv: &[String],
    timeout: Duration,
    data: Option<&[u8]>,
    cwd: Option<&Path>,
    env: Vec<(String, String)>,
) -> Result<Done, TreeErr> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .env_clear()
        .envs(env)
        .stdin(if data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(TreeErr::Spawn)?;
    let pid = child.id();
    let feeder = data.map(|d| {
        let mut stdin = child.stdin.take().expect("stdin");
        let d = d.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&d);
        })
    });
    let mut out = child.stdout.take().expect("stdout");
    let mut err = child.stderr.take().expect("stderr");
    let ro = std::thread::spawn(move || {
        let mut b = vec![];
        let _ = out.read_to_end(&mut b);
        b
    });
    let re = std::thread::spawn(move || {
        let mut b = vec![];
        let _ = err.read_to_end(&mut b);
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() >= deadline => break None,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    let Some(status) = status else {
        kill_tree(pid);
        let _ = child.kill();
        let _ = child.wait();
        return Err(TreeErr::Timeout);
    };
    // потомок, унаследовавший каналы, не держит вызов дольше короткого предела
    let wait_reader = |h: std::thread::JoinHandle<Vec<u8>>| {
        let t0 = Instant::now();
        while !h.is_finished() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        if h.is_finished() {
            h.join().unwrap_or_default()
        } else {
            kill_tree(pid);
            vec![]
        }
    };
    let stdout = wait_reader(ro);
    let stderr = wait_reader(re);
    if let Some(f) = feeder {
        let _ = f.join();
    }
    Ok(Done {
        code: exit_code(status),
        stdout,
        stderr,
    })
}

pub struct Answer {
    pub ok: bool,
    pub error: String,
    pub text: Value,
    pub data: Value,
    pub table: Option<Value>,
    pub files: Vec<FileArg>,
}

fn answer_err(msg: impl Into<String>) -> Answer {
    Answer {
        ok: false,
        error: msg.into(),
        text: Value::Null,
        data: Value::Null,
        table: None,
        files: vec![],
    }
}

/// `runner.run(tool_id, args, role)`.
pub fn runner_run(app: &App, tool: &Tool, args: &Args, role: &str) -> Answer {
    if !allowed(tool, role) {
        return answer_err("Этот инструмент недоступен вашей роли");
    }
    let values = match validate(tool, args) {
        Ok(v) => v,
        Err(e) => return answer_err(e),
    };
    let ans = bf_toolbox::host::call(tool, &values, &app.base);
    if !truthy(ans.get("ok")) {
        return answer_err(py_str(ans.get("error").unwrap_or(&Value::Null)));
    }
    let mut files = vec![];
    for f in ans["files"].as_array().into_iter().flatten() {
        let Some(data) = f["b64"].as_str().and_then(|s| b64().decode(s).ok()) else {
            return answer_err("Инструмент вернул неверный ответ");
        };
        files.push(FileArg {
            name: py_str(&f["name"]),
            data,
        });
    }
    Answer {
        ok: true,
        error: String::new(),
        text: ans.get("text").cloned().unwrap_or(Value::Null),
        data: ans.get("data").cloned().unwrap_or(Value::Null),
        table: ans.get("table").cloned(),
        files,
    }
}

// ---- состояние: лимиты, история, цепочки, установка -------------------------------------------------------------

#[derive(Default)]
struct Limits {
    active_total: usize,
    active_by_owner: HashMap<String, usize>,
    quota_day: String,
    daily: HashMap<String, i64>,
    /// владельцы по давности обращения (первый — самый старый) и их последние записи
    history: VecDeque<(String, VecDeque<Value>)>,
}

struct Chains {
    loaded: bool,
    writable: bool,
    owners: Map<String, Value>,
}

struct State {
    limits: Mutex<Limits>,
    chains: Mutex<Chains>,
    install: Mutex<Value>,
}

fn idle_install() -> Value {
    json!({"id": "", "program": "", "state": "idle", "running": false, "ok": null, "returncode": null,
        "started_at": "", "finished_at": "", "duration_ms": 0, "output": "", "error": ""})
}

fn state() -> &'static State {
    static S: OnceLock<State> = OnceLock::new();
    S.get_or_init(|| State {
        limits: Mutex::new(Limits::default()),
        chains: Mutex::new(Chains {
            loaded: false,
            writable: true,
            owners: Map::new(),
        }),
        install: Mutex::new(idle_install()),
    })
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

impl Limits {
    fn roll(&mut self) {
        let day = today();
        if self.quota_day != day {
            self.quota_day = day;
            self.daily.clear();
        }
    }
}

fn daily_used(owner: &str) -> i64 {
    let mut l = state().limits.lock().unwrap_or_else(|e| e.into_inner());
    l.roll();
    l.daily.get(owner).copied().unwrap_or(0)
}

fn daily_text() -> String {
    format!("Исчерпан дневной лимит запусков инструментов (не более {USER_DAILY_LIMIT} в сутки)")
}

fn check_daily_available(owner: &str) -> Result<(), HttpErr> {
    if daily_used(owner) >= USER_DAILY_LIMIT {
        return herr(429, daily_text());
    }
    Ok(())
}

fn consume_daily(owner: &str) -> Result<(), HttpErr> {
    let mut l = state().limits.lock().unwrap_or_else(|e| e.into_inner());
    l.roll();
    let used = l.daily.get(owner).copied().unwrap_or(0);
    if used >= USER_DAILY_LIMIT {
        return herr(429, daily_text());
    }
    l.daily.insert(owner.to_string(), used + 1);
    Ok(())
}

/// `acquire_slot(owner)`: место освобождается при выходе из области видимости.
struct Slot(String);

fn acquire_slot(owner: &str) -> Result<Slot, HttpErr> {
    let mut l = state().limits.lock().unwrap_or_else(|e| e.into_inner());
    if l.active_by_owner.get(owner).copied().unwrap_or(0) >= MAX_PER_USER {
        return herr(429, format!("Слишком много одновременных запусков: дождитесь завершения текущих (не более {MAX_PER_USER} одновременно)"));
    }
    if l.active_total >= MAX_PER_HUB {
        return herr(429, format!("Инструменты хаба сейчас заняты другими задачами (не более {MAX_PER_HUB} одновременных запусков на хаб). Повторите чуть позже"));
    }
    l.active_total += 1;
    *l.active_by_owner.entry(owner.to_string()).or_insert(0) += 1;
    Ok(Slot(owner.to_string()))
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut l = state().limits.lock().unwrap_or_else(|e| e.into_inner());
        l.active_total = l.active_total.saturating_sub(1);
        let left = l.active_by_owner.get(&self.0).copied().unwrap_or(1) - 1;
        if left > 0 {
            l.active_by_owner.insert(self.0.clone(), left);
        } else {
            l.active_by_owner.remove(&self.0);
        }
    }
}

fn add_history(owner: &str, tool: &Tool, ok: bool, duration_ms: u64) {
    let entry = json!({"tool": tool.id, "title": tool.title, "ts": now_iso(), "ok": ok, "duration_ms": duration_ms});
    let mut l = state().limits.lock().unwrap_or_else(|e| e.into_inner());
    let mut bucket = match l.history.iter().position(|(o, _)| o == owner) {
        Some(i) => l.history.remove(i).map(|x| x.1).unwrap_or_default(),
        None => {
            while l.history.len() >= MAX_HISTORY_OWNERS {
                l.history.pop_front();
            }
            VecDeque::new()
        }
    };
    bucket.push_back(entry);
    while bucket.len() > HISTORY_LIMIT {
        bucket.pop_front();
    }
    l.history.push_back((owner.to_string(), bucket));
}

fn get_history(owner: &str) -> Vec<Value> {
    let l = state().limits.lock().unwrap_or_else(|e| e.into_inner());
    l.history
        .iter()
        .find(|(o, _)| o == owner)
        .map(|(_, b)| b.iter().rev().cloned().collect())
        .unwrap_or_default()
}

fn chains_path(app: &App) -> PathBuf {
    app.data_dir.join("toolbox_chains.json")
}

fn ensure_chains(app: &App, c: &mut Chains) {
    if c.loaded {
        return;
    }
    let path = chains_path(app);
    let (raw, writable) = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, true),
        Err(_) => (None, crate::security::quarantine(&path)),
        Ok(b) => {
            let b = b.strip_prefix(b"\xef\xbb\xbf".as_slice()).unwrap_or(&b);
            match serde_json::from_slice::<Value>(b) {
                Ok(Value::Object(m)) => (Some(m), true),
                _ => (None, crate::security::quarantine(&path)),
            }
        }
    };
    let mut owners = Map::new();
    if let Some(raw) = raw {
        let src = match raw.get("owners") {
            Some(Value::Object(o)) => o.clone(),
            _ => raw,
        };
        for (k, v) in src {
            if let Value::Array(list) = v {
                let kept: Vec<Value> = list
                    .into_iter()
                    .filter(|c| c["id"].is_string() && c["steps"].is_array())
                    .collect();
                owners.insert(k, Value::Array(kept));
            }
        }
    }
    c.owners = owners;
    c.writable = writable;
    c.loaded = true;
}

fn save_chains(app: &App, c: &Chains) -> Result<(), HttpErr> {
    if !c.writable {
        return herr(
            503,
            "Файл цепочек не читается и защищён от перезаписи до перезапуска хаба",
        );
    }
    let text = bf_store::render(
        &json!({"version": 1, "owners": c.owners}),
        bf_store::Layout::Indent(2),
    );
    bf_store::write_atomic(&chains_path(app), text.as_bytes(), false)
        .map_err(|e| HttpErr(500, format!("Не удалось сохранить цепочки: {e}")))
}

fn owner_list(c: &Chains, owner: &str) -> Vec<Value> {
    c.owners
        .get(owner)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn list_chains(app: &App, owner: &str) -> Vec<Value> {
    let mut c = state().chains.lock().unwrap_or_else(|e| e.into_inner());
    ensure_chains(app, &mut c);
    owner_list(&c, owner)
}

fn get_chain(app: &App, owner: &str, cid: &Value) -> Option<Value> {
    let cid = cid.as_str()?.trim();
    if cid.is_empty() {
        return None;
    }
    let mut c = state().chains.lock().unwrap_or_else(|e| e.into_inner());
    ensure_chains(app, &mut c);
    owner_list(&c, owner)
        .into_iter()
        .find(|x| x["id"].as_str() == Some(cid))
}

fn valid_chain_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn save_chain(
    c_: &Ctx<'_>,
    owner: &str,
    raw: &Value,
    role: &str,
    user_id: &str,
) -> Result<Value, HttpErr> {
    let Some(raw) = raw.as_object() else {
        return herr(400, "Описание цепочки должно быть объектом");
    };
    let steps = validate_chain_steps(c_, raw.get("steps"), role, user_id)?;
    let cid = match raw.get("id") {
        None | Some(Value::Null) => crate::util::clip(&crate::util::uuid_hex(), 12),
        Some(Value::String(s)) if s.is_empty() => crate::util::clip(&crate::util::uuid_hex(), 12),
        Some(Value::String(s)) if valid_chain_id(s.trim()) => s.trim().to_string(),
        _ => return herr(400, "Некорректный идентификатор цепочки (допустимы латинские буквы, цифры, дефис и подчёркивание)"),
    };
    let has_title = raw.contains_key("title") || raw.contains_key("name");
    let raw_title = if raw.contains_key("title") {
        raw.get("title")
    } else {
        raw.get("name")
    };
    let mut c = state().chains.lock().unwrap_or_else(|e| e.into_inner());
    ensure_chains(c_.app, &mut c);
    let mut list = owner_list(&c, owner);
    let idx = list
        .iter()
        .position(|x| x["id"].as_str() == Some(cid.as_str()));
    let title = if !has_title {
        match idx {
            Some(i) => list[i].get("title").cloned().unwrap_or(json!("Цепочка")),
            None => json!(format!("Цепочка {}", list.len() + 1)),
        }
    } else {
        match raw_title.and_then(Value::as_str).map(str::trim) {
            Some(t) if (1..=120).contains(&t.chars().count()) => json!(t),
            _ => return herr(400, "Укажите название цепочки (от 1 до 120 символов)"),
        }
    };
    if idx.is_none() && list.len() >= MAX_CHAINS_PER_OWNER {
        return herr(
            400,
            format!("Достигнут предел: не более {MAX_CHAINS_PER_OWNER} цепочек у одного владельца"),
        );
    }
    let now = now_iso();
    let created = idx
        .and_then(|i| list[i].get("created_at").cloned())
        .unwrap_or_else(|| json!(now));
    let rec = json!({"id": cid, "title": title, "steps": steps, "created_at": created, "updated_at": now});
    match idx {
        Some(i) => list[i] = rec.clone(),
        None => list.push(rec.clone()),
    }
    let before = c.owners.insert(owner.to_string(), Value::Array(list));
    if let Err(e) = save_chains(c_.app, &c) {
        match before {
            Some(b) => c.owners.insert(owner.to_string(), b),
            None => c.owners.remove(owner),
        };
        return Err(e);
    }
    Ok(rec)
}

fn delete_chain(app: &App, owner: &str, cid: &Value) -> Result<String, HttpErr> {
    let cid = match cid.as_str().map(str::trim) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => return herr(400, "Укажите идентификатор цепочки (id)"),
    };
    let mut c = state().chains.lock().unwrap_or_else(|e| e.into_inner());
    ensure_chains(app, &mut c);
    let list = owner_list(&c, owner);
    let kept: Vec<Value> = list
        .iter()
        .filter(|x| x["id"].as_str() != Some(cid.as_str()))
        .cloned()
        .collect();
    if kept.len() == list.len() {
        return herr(404, "Цепочка не найдена");
    }
    let before = if kept.is_empty() {
        c.owners.remove(owner)
    } else {
        c.owners.insert(owner.to_string(), Value::Array(kept))
    };
    if let Err(e) = save_chains(app, &c) {
        if let Some(b) = before {
            c.owners.insert(owner.to_string(), b);
        }
        return Err(e);
    }
    Ok(cid)
}

fn validate_chain_steps(
    c: &Ctx<'_>,
    steps: Option<&Value>,
    role: &str,
    user_id: &str,
) -> Result<Value, HttpErr> {
    let steps = match steps {
        Some(Value::Array(a)) if (1..=MAX_CHAIN_STEPS).contains(&a.len()) => a,
        _ => {
            return herr(
                400,
                format!("В цепочке должно быть от 1 до {MAX_CHAIN_STEPS} шагов"),
            )
        }
    };
    let mut cleaned = vec![];
    for (idx, step) in steps.iter().enumerate() {
        let n = idx + 1;
        let Some(step) = step.as_object() else {
            return herr(400, format!("Шаг {n} должен быть объектом"));
        };
        let raw_tool = match step.get("tool") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
            _ => {
                return herr(
                    400,
                    format!("Шаг {n}: укажите идентификатор инструмента (tool)"),
                )
            }
        };
        let tool = get_tool(&raw_tool).map_err(|e| HttpErr(400, format!("Шаг {n}: {e}")))?;
        if !allowed(tool, role) {
            c.app.audit(
                "toolbox_denied",
                c.ip(),
                &format!("шаг цепочки {role} -> {} (risk={})", tool.id, tool.risk),
                role,
            );
            return herr(
                403,
                format!(
                    "Шаг {n} («{}»): этот инструмент недоступен вашей роли",
                    tool.title
                ),
            );
        }
        let raw_args = match step.get("args") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            _ => return herr(400, format!("Шаг {n}: поле args должно быть объектом")),
        };
        let unknown: Vec<String> = raw_args
            .keys()
            .filter(|k| !tool.params.iter().any(|p| &p.name == *k))
            .cloned()
            .collect();
        if !unknown.is_empty() {
            return herr(
                400,
                format!(
                    "Шаг {n}: лишние поля — {}",
                    sorted_unknown(unknown.into_iter())
                ),
            );
        }
        for (name, val) in &raw_args {
            let p = tool.params.iter().find(|p| &p.name == name).unwrap();
            if p.ty == "file" || p.ty == "files" {
                let specs: Vec<&Value> = match val {
                    Value::Array(a) => a.iter().collect(),
                    Value::Object(_) => vec![val],
                    _ => vec![],
                };
                for spec in specs {
                    if let Some(o) = spec.as_object() {
                        if o.contains_key("file_id") {
                            let fid = crate::util::str_or_empty(o.get("file_id"))
                                .trim()
                                .to_string();
                            let meta = if fid.is_empty() {
                                None
                            } else {
                                file_meta(c.app, &fid)
                            };
                            if !can_use_file(c.app, meta.as_ref(), role, user_id) {
                                c.app.audit(
                                    "toolbox_denied",
                                    c.ip(),
                                    &format!(
                                        "нет доступа к файлу в цепочке file_id={}",
                                        crate::util::clip(&fid, 24)
                                    ),
                                    role,
                                );
                                return herr(
                                    403,
                                    format!("Шаг {n}: нет доступа к приложенному файлу"),
                                );
                            }
                        }
                    }
                }
            }
        }
        let inp = match step.get("input") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_string(),
            _ => {
                return herr(
                    400,
                    format!("Шаг {n}: поле input должно быть строкой с именем параметра"),
                )
            }
        };
        if !inp.is_empty() && !tool.params.iter().any(|p| p.name == inp) {
            return herr(
                400,
                format!(
                    "Шаг {n}: у инструмента «{}» нет параметра «{inp}»",
                    tool.title
                ),
            );
        }
        cleaned.push(json!({"tool": tool.id, "args": raw_args, "input": inp}));
    }
    let cleaned = Value::Array(cleaned);
    if crate::util::dumps(&cleaned).len() > MAX_CHAIN_ARGS_BYTES {
        return herr(
            413,
            "Описание цепочки слишком велико (не более 64 КБ параметров)",
        );
    }
    Ok(cleaned)
}

// ---- файлы -----------------------------------------------------------------------------------------------------

fn file_meta(app: &App, fid: &str) -> Option<Value> {
    crate::files::store(app).ok()?.get(fid)
}

/// `_toolbox_can_use_file`.
fn can_use_file(app: &App, meta: Option<&Value>, role: &str, user_id: &str) -> bool {
    let Some(m) = meta else { return false };
    if is_super_admin_role(Some(role)) {
        return true;
    }
    if !is_admin_role(Some(role)) {
        return !user_id.is_empty() && m.get("owner_id").and_then(Value::as_str) == Some(user_id);
    }
    crate::files::can_view_file(app, Some(m), role, user_id)
}

struct Who<'a> {
    role: &'a str,
    user_id: &'a str,
}

fn resolve_one_file(
    c: &Ctx<'_>,
    spec: &Value,
    label: &str,
    who: &Who<'_>,
    budget: &mut usize,
    limit_text: &str,
) -> Result<FileArg, HttpErr> {
    let shape = || {
        HttpErr(
            400,
            format!("«{label}»: укажите файл как {{\"name\", \"b64\"}} или {{\"file_id\"}}"),
        )
    };
    let Some(o) = spec.as_object() else {
        return Err(shape());
    };
    let has_id = o.get("file_id").is_some_and(|v| !v.is_null());
    let has_b64 = o.get("b64").is_some_and(|v| !v.is_null());
    if has_id && has_b64 {
        return herr(
            400,
            format!("«{label}»: укажите либо file_id, либо b64, но не оба поля сразу"),
        );
    }
    if o.contains_key("file_id") {
        if o.keys().any(|k| k != "file_id" && k != "name") {
            return herr(400, format!("«{label}»: лишние поля в описании файла"));
        }
        let fid = match o.get("file_id") {
            Some(Value::String(s)) if (1..=80).contains(&s.trim().chars().count()) => {
                s.trim().to_string()
            }
            _ => {
                return herr(
                    400,
                    format!("«{label}»: некорректный идентификатор файла (file_id)"),
                )
            }
        };
        let (meta, path) = match crate::files::store(c.app) {
            Ok(st) => (st.get(&fid), st.path(&fid)),
            Err(_) => (None, None),
        };
        if !can_use_file(c.app, meta.as_ref(), who.role, who.user_id) {
            c.app.audit(
                "toolbox_denied",
                c.ip(),
                &format!(
                    "нет доступа к файлу file_id={}",
                    crate::util::clip(&fid, 24)
                ),
                who.role,
            );
            if meta.is_none() && is_super_admin_role(Some(who.role)) {
                return herr(404, "Файл не найден в хранилище хаба");
            }
            return herr(403, "Нет доступа к приложенному файлу");
        }
        let Some(path) = path.filter(|p| p.is_file()) else {
            return herr(404, "Файл вложения не найден на диске");
        };
        let size = std::fs::metadata(&path)
            .map_err(|_| HttpErr(404, "Не удалось прочитать файл вложения".into()))?
            .len() as usize;
        if size > *budget {
            return herr(413, limit_text);
        }
        let raw = std::fs::read(&path)
            .map_err(|_| HttpErr(404, "Не удалось прочитать файл вложения".into()))?;
        if raw.len() > *budget {
            return herr(413, limit_text);
        }
        *budget -= raw.len();
        return Ok(FileArg {
            name: crate::util::str_or_empty(meta.as_ref().and_then(|m| m.get("name"))),
            data: raw,
        });
    }
    if o.contains_key("b64") {
        if o.keys().any(|k| k != "name" && k != "b64") {
            return herr(400, format!("«{label}»: лишние поля в описании файла"));
        }
        let raw_name = match o.get("name") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
            _ => return herr(400, format!("«{label}»: укажите имя файла (name)")),
        };
        let base = raw_name.replace('\\', "/");
        let base = base.rsplit('/').next().unwrap_or("").trim();
        let clean: String = base.chars().take(120).collect();
        if clean.is_empty() || clean.chars().any(|ch| (ch as u32) < 32 || ch as u32 == 127) {
            return herr(400, format!("«{label}»: некорректное имя файла"));
        }
        let Some(Value::String(b64s)) = o.get("b64") else {
            return herr(
                400,
                format!("«{label}»: поле b64 должно быть строкой base64"),
            );
        };
        if b64s.len() > (*budget * 4) / 3 + 64 {
            return herr(413, limit_text);
        }
        let Some(raw) = b64_strict(b64s) else {
            return herr(
                400,
                format!("«{label}»: содержимое файла «{clean}» не является корректным base64"),
            );
        };
        if raw.len() > *budget {
            return herr(413, limit_text);
        }
        *budget -= raw.len();
        return Ok(FileArg {
            name: clean,
            data: raw,
        });
    }
    Err(shape())
}

fn take_budget(f: &FileArg, budget: &mut usize, limit_text: &str) -> Result<(), HttpErr> {
    if f.data.len() > *budget {
        return herr(413, limit_text);
    }
    *budget -= f.data.len();
    Ok(())
}

/// `_toolbox_resolve_args`.
fn resolve_args(
    c: &Ctx<'_>,
    tool: &Tool,
    raw: &Args,
    who: &Who<'_>,
    node_mode: bool,
) -> Result<Args, HttpErr> {
    let unknown: Vec<String> = raw
        .iter()
        .filter(|(k, _)| !tool.params.iter().any(|p| &p.name == k))
        .map(|(k, _)| k.clone())
        .collect();
    if !unknown.is_empty() {
        return herr(
            400,
            format!("Лишние поля: {}", sorted_unknown(unknown.into_iter())),
        );
    }
    let mut budget = if node_mode {
        NODE_FILES_BYTES
    } else {
        MAX_FILES_BYTES
    };
    let limit_text = if node_mode {
        node_files_limit_text()
    } else {
        hub_files_limit_text()
    };
    let mut out = vec![];
    for p in &tool.params {
        let Some(val) = args_get(raw, &p.name) else {
            continue;
        };
        let empty_like = |v: &Value, empty: &Value| {
            v.is_null() || v.as_str() == Some("") || (v == empty && !p.required)
        };
        let resolved = if p.ty == "file" {
            match val {
                Arg::F(f) => {
                    take_budget(f, &mut budget, &limit_text)?;
                    Arg::F(f.clone())
                }
                Arg::J(v) if empty_like(v, &json!({})) => Arg::J(Value::Null),
                Arg::J(v) => Arg::F(resolve_one_file(
                    c,
                    v,
                    &p.label,
                    who,
                    &mut budget,
                    &limit_text,
                )?),
                Arg::Fs(_) => {
                    return herr(
                        400,
                        format!(
                            "«{}»: укажите файл как {{\"name\", \"b64\"}} или {{\"file_id\"}}",
                            p.label
                        ),
                    )
                }
            }
        } else if p.ty == "files" {
            match val {
                Arg::J(v) if empty_like(v, &json!([])) => Arg::J(Value::Null),
                Arg::F(f) => {
                    take_budget(f, &mut budget, &limit_text)?;
                    Arg::Fs(vec![f.clone()])
                }
                Arg::Fs(list) => {
                    for f in list {
                        take_budget(f, &mut budget, &limit_text)?;
                    }
                    Arg::Fs(list.clone())
                }
                Arg::J(v @ Value::Object(_)) => Arg::Fs(vec![resolve_one_file(
                    c,
                    v,
                    &p.label,
                    who,
                    &mut budget,
                    &limit_text,
                )?]),
                Arg::J(Value::Array(items)) => {
                    if items.is_empty() || items.len() > package().max_files {
                        return herr(
                            400,
                            format!(
                                "«{}»: приложите от 1 до {} файлов",
                                p.label,
                                package().max_files
                            ),
                        );
                    }
                    let mut files = vec![];
                    for it in items {
                        files.push(resolve_one_file(
                            c,
                            it,
                            &p.label,
                            who,
                            &mut budget,
                            &limit_text,
                        )?);
                    }
                    Arg::Fs(files)
                }
                Arg::J(_) => return herr(400, format!("«{}»: ожидается список файлов", p.label)),
            }
        } else {
            match val {
                Arg::J(v) => Arg::J(v.clone()),
                _ => return herr(400, format!("«{}»: ожидается текст, а не файл", p.label)),
            }
        };
        out.push((p.name.clone(), resolved));
    }
    Ok(out)
}

fn pack_output_files(files: &[FileArg]) -> Result<Vec<Value>, HttpErr> {
    let total: usize = files.iter().map(|f| f.data.len()).sum();
    if total > MAX_FILES_BYTES {
        return herr(
            413,
            format!(
                "Выходные файлы инструмента превышают предел {} МБ",
                MAX_FILES_BYTES / 1_048_576
            ),
        );
    }
    Ok(files
        .iter()
        .map(|f| json!({"name": f.name, "size": f.data.len(), "b64": b64().encode(&f.data)}))
        .collect())
}

// ---- запуск --------------------------------------------------------------------------------------------------

struct Run<'a> {
    role: &'a str,
    owner: &'a str,
    user_id: &'a str,
    who: &'a str,
}

fn danger(c: &Ctx<'_>, run: &Run<'_>, node: &str, action: &str, args: Value) -> Option<Resp> {
    let ctx = DangerCtx {
        channel: "toolbox".into(),
        node: node.into(),
        action: action.into(),
        args,
        who: run.who.to_string(),
        role: Some(run.role.to_string()),
        ip: c.ip().to_string(),
        ..Default::default()
    };
    crate::exec::danger_gate(c.app, &ctx).map(|(code, v)| with_ok_false(Resp::json(code, &v)))
}

fn json_resp(code: u16, v: Value) -> Resp {
    Resp::json(code, &v)
}

fn halted_ok_false(app: &App) -> Resp {
    with_ok_false(crate::maps::halted_resp(app))
}

/// `_toolbox_check_step_permission`.
fn check_step_permission(
    c: &Ctx<'_>,
    tool: &Tool,
    run: &Run<'_>,
    label_prefix: &str,
    node: &str,
) -> Option<Resp> {
    let what = if label_prefix.is_empty() {
        format!("Инструмент: {}", tool.title)
    } else {
        format!("{label_prefix}{}", tool.title)
    };
    let danger_risk = if node.is_empty() {
        tool.risk == "change"
    } else {
        matches!(tool.risk.as_str(), "system" | "change")
    };
    if danger_risk {
        if let Some(r) = c.app.require_super(c.req, true, &what) {
            return Some(with_ok_false(r));
        }
        let n = if node.is_empty() { "hub" } else { node };
        if let Some(r) = danger(c, run, n, "toolbox_run", json!({"tool": tool.id})) {
            return Some(r);
        }
    }
    if !allowed(tool, run.role) || (!is_admin_role(Some(run.role)) && tool.risk != "safe") {
        c.app.audit(
            "toolbox_denied",
            c.ip(),
            &format!("{} -> {} (risk={})", run.role, tool.id, tool.risk),
            run.role,
        );
        return Some(json_resp(
            403,
            json!({"ok": false, "error": "Этот инструмент недоступен вашей роли"}),
        ));
    }
    None
}

struct StepOut {
    text: Value,
    files: Vec<FileArg>,
}

fn ms(t0: Instant) -> u64 {
    (t0.elapsed().as_secs_f64() * 1000.0).round().max(0.0) as u64
}

/// `_toolbox_execute_single` -> (код, ответ, выход шага) | ошибка HTTP.
fn execute_single(
    c: &Ctx<'_>,
    tool: &Tool,
    raw: &Args,
    run: &Run<'_>,
    label_prefix: &str,
) -> Result<(u16, Value, Option<StepOut>), HttpErr> {
    if crate::exec::halted(c.app) {
        let r = halted_ok_false(c.app);
        return Ok((
            r.status,
            serde_json::from_slice(&r.body).unwrap_or(json!({})),
            None,
        ));
    }
    if let Some(r) = check_step_permission(c, tool, run, label_prefix, "") {
        return Ok((
            r.status,
            serde_json::from_slice(&r.body).unwrap_or(json!({})),
            None,
        ));
    }
    let is_user = !is_admin_role(Some(run.role));
    if is_user {
        check_daily_available(run.owner)?;
    }
    let resolved = resolve_args(
        c,
        tool,
        raw,
        &Who {
            role: run.role,
            user_id: run.user_id,
        },
        false,
    )?;
    if let Err(e) = validate(tool, &resolved) {
        return Ok((400, json!({"ok": false, "error": e}), None));
    }
    if is_user {
        consume_daily(run.owner)?;
    }
    let t0 = Instant::now();
    let answer = runner_run(c.app, tool, &resolved, run.role);
    let duration = ms(t0);
    if !answer.ok {
        add_history(run.owner, tool, false, duration);
        c.app.audit(
            "toolbox_run",
            c.ip(),
            &format!("{} risk={} ok=False ({duration} мс)", tool.id, tool.risk),
            run.role,
        );
        let err = if answer.error.is_empty() {
            "Инструмент завершился с ошибкой".to_string()
        } else {
            answer.error
        };
        return Ok((400, json!({"ok": false, "error": err}), None));
    }
    let packed = match pack_output_files(&answer.files) {
        Ok(p) => p,
        Err(e) => {
            add_history(run.owner, tool, false, duration);
            c.app.audit(
                "toolbox_run",
                c.ip(),
                &format!(
                    "{} risk={} ok=False ({duration} мс, превышен лимит выходных файлов)",
                    tool.id, tool.risk
                ),
                run.role,
            );
            return Err(e);
        }
    };
    add_history(run.owner, tool, true, duration);
    c.app.audit(
        "toolbox_run",
        c.ip(),
        &format!("{} risk={} ok=True ({duration} мс)", tool.id, tool.risk),
        run.role,
    );
    let text = if answer.text.is_null() {
        json!("")
    } else {
        answer.text
    };
    let mut payload = json!({"ok": true, "tool": tool.id, "text": text, "files": packed, "data": answer.data,
        "duration_ms": duration});
    if let Some(t) = answer.table {
        payload["table"] = t;
    }
    Ok((
        200,
        payload,
        Some(StepOut {
            text,
            files: answer.files,
        }),
    ))
}

/// `_toolbox_node_run`: на узел — подписанный /exec (node_exec), файлы — в пределе тела запроса агента.
fn node_run(
    c: &Ctx<'_>,
    node_key: &str,
    tool: &Tool,
    raw: &Args,
    run: &Run<'_>,
) -> Result<Resp, HttpErr> {
    if !is_admin_role(Some(run.role)) {
        c.app.audit(
            "toolbox_denied",
            c.ip(),
            &format!(
                "узел {node_key}: роль {} не запускает инструменты на узлах",
                run.role
            ),
            run.role,
        );
        return Ok(json_resp(
            403,
            json!({"ok": false, "error": "Запуск инструментов на узле доступен только администратору"}),
        ));
    }
    if !c.app.cfg().nodes.contains_key(node_key) {
        return Ok(json_resp(
            404,
            json!({"ok": false, "error": "Узел не найден"}),
        ));
    }
    if let Some(r) = check_step_permission(c, tool, run, "", node_key) {
        return Ok(r);
    }
    let resolved = resolve_args(
        c,
        tool,
        raw,
        &Who {
            role: run.role,
            user_id: run.user_id,
        },
        true,
    )?;
    if let Err(e) = validate(tool, &resolved) {
        return Ok(json_resp(400, json!({"ok": false, "error": e})));
    }
    let mut args_payload = Map::new();
    let mut files_payload = Map::new();
    for (name, val) in &resolved {
        let enc = |f: &FileArg| json!({"name": f.name, "b64": b64().encode(&f.data)});
        match val {
            Arg::F(f) => {
                files_payload.insert(name.clone(), json!([enc(f)]));
            }
            Arg::Fs(v) => {
                files_payload.insert(name.clone(), Value::Array(v.iter().map(enc).collect()));
            }
            Arg::J(Value::Null) => {
                let p = tool.params.iter().find(|p| &p.name == name);
                if p.is_some_and(|p| p.ty == "file" || p.ty == "files") {
                    files_payload.insert(name.clone(), json!([]));
                }
            }
            Arg::J(v) => {
                args_payload.insert(name.clone(), v.clone());
            }
        }
    }
    let payload =
        json!({"tool": tool.id, "args": args_payload, "files": files_payload, "role": run.role});
    let ctx = DangerCtx {
        channel: "toolbox".into(),
        role: Some(run.role.to_string()),
        who: run.who.to_string(),
        ip: c.ip().to_string(),
        no_event: true,
        ..Default::default()
    };
    let t0 = Instant::now();
    let timeout = (tool.timeout + 30).max(60) as f64;
    let res = crate::exec::node_exec(c.app, node_key, "toolbox_run", &payload, timeout, ctx);
    let duration = ms(t0);
    if !truthy(res.get("ok")) {
        let err = match res.get("error") {
            Some(e) if truthy(Some(e)) => py_str(e),
            _ => "узел не выполнил инструмент".into(),
        };
        add_history(run.owner, tool, false, duration);
        c.app.audit(
            "toolbox_run",
            c.ip(),
            &format!(
                "{} risk={} node={node_key} ok=False ({duration} мс): {}",
                tool.id,
                tool.risk,
                crate::util::clip(&err, 160)
            ),
            run.role,
        );
        let code = match res.get("code").and_then(Value::as_u64) {
            Some(403) => 403,
            Some(423) => 423,
            _ => 400,
        };
        return Ok(json_resp(code, json!({"ok": false, "error": err})));
    }
    let out = res
        .get("output")
        .filter(|o| o.is_object())
        .cloned()
        .unwrap_or(json!({}));
    let parsed: Option<Vec<FileArg>> = match out.get("files") {
        None | Some(Value::Null) => Some(vec![]),
        Some(Value::Array(a)) => a
            .iter()
            .map(|f| {
                Some(FileArg {
                    name: py_str(f.get("name")?),
                    data: b64_strict(f.get("b64")?.as_str()?)
                        .or_else(|| b64().decode(f.get("b64")?.as_str()?).ok())?,
                })
            })
            .collect(),
        Some(v) if !truthy(Some(v)) => Some(vec![]),
        _ => None,
    };
    let packed = parsed.and_then(|f| pack_output_files(&f).ok());
    let Some(packed) = packed else {
        add_history(run.owner, tool, false, duration);
        c.app.audit(
            "toolbox_run",
            c.ip(),
            &format!(
                "{} risk={} node={node_key} ok=False ({duration} мс, ответ узла не разобран)",
                tool.id, tool.risk
            ),
            run.role,
        );
        return Ok(json_resp(
            400,
            json!({"ok": false, "error": "Ответ узла не удалось разобрать"}),
        ));
    };
    add_history(run.owner, tool, true, duration);
    c.app.audit(
        "toolbox_run",
        c.ip(),
        &format!(
            "{} risk={} node={node_key} ok=True ({duration} мс)",
            tool.id, tool.risk
        ),
        run.role,
    );
    let dur = match out.get("duration_ms") {
        Some(v) if truthy(Some(v)) => v.clone(),
        _ => json!(duration),
    };
    let mut result = json!({"ok": true, "tool": tool.id, "node": node_key,
        "text": out.get("text").cloned().unwrap_or(json!("")), "files": packed,
        "data": out.get("data").cloned().unwrap_or(Value::Null), "duration_ms": dur});
    if let Some(t) = out.get("table").filter(|t| truthy(Some(t))) {
        result["table"] = t.clone();
    }
    Ok(json_resp(200, result))
}

// ---- маршрут ---------------------------------------------------------------------------------------------------

pub fn post_handler(path: &str) -> Option<Handler> {
    match path {
        "/api/toolbox" => Some(r_toolbox),
        _ => None,
    }
}

/// `halt_blocks('/api/toolbox', body)`.
pub fn halt_blocks(path: &str, body: &Value) -> Option<bool> {
    if path != "/api/toolbox" {
        return None;
    }
    let act = body.get("action");
    let a = act.and_then(Value::as_str);
    Some(match a {
        Some(
            "run" | "chain_run" | "install" | "app_open" | "live_open" | "live_input"
            | "live_resize" | "webapp_start" | "webapp_install" | "mode_set",
        ) => true,
        Some(a) => {
            (a.starts_with("vm_") && a != "vm_list" && a != "vm_snapshots")
                || (a.starts_with("workshop_") && a != "workshop_status")
        }
        None => false,
    })
}

/// `_toolbox_owner(h, client, role)`.
fn toolbox_owner(c: &Ctx<'_>, role: &str) -> String {
    let sess = c.app.request_session(c.req, false).unwrap_or(json!({}));
    if truthy(sess.get("user_id")) {
        return format!("account:{}", py_str(&sess["user_id"]));
    }
    let r = if role.is_empty() { "user" } else { role };
    if is_super_admin_role(Some(role)) {
        return "super".into();
    }
    let (cid, _) = c.app.request_identity(c.req, Some(&c.client));
    if !cid.is_empty() && !cid.starts_with("anon:") {
        return format!("role:{r}:client:{cid}");
    }
    let tok = App::session_token(c.req).0;
    if !tok.is_empty() {
        let h = bf_proto::util::sha256_hex(tok.as_bytes());
        return format!("role:{r}:session:{}", &h[..24]);
    }
    format!("role:{r}:host:{}:{cid}", crate::net::plain_ip(c.ip()))
}

fn r_toolbox(c: &mut Ctx<'_>, body: &Value) -> Resp {
    if !body.is_object() {
        return json_resp(
            400,
            json!({"ok": false, "error": "Тело запроса должно быть JSON-объектом"}),
        );
    }
    let role = crate::maps::role_of(c);
    if role.is_empty() {
        return json_resp(401, json!({"ok": false, "error": "Требуется вход"}));
    }
    let (user_id, who_name) = c.app.request_identity(c.req, Some(&c.client));
    let who = if !who_name.is_empty() {
        who_name
    } else if !user_id.is_empty() {
        user_id.clone()
    } else {
        c.ip().to_string()
    };
    let owner = toolbox_owner(c, &role);
    let action = match body.get("action") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => {
            return json_resp(
                400,
                json!({"ok": false, "error": "Укажите действие (action)"}),
            )
        }
    };
    let run = Run {
        role: &role,
        owner: &owner,
        user_id: &user_id,
        who: &who,
    };
    match dispatch(c, body, &action, &run) {
        Ok(r) => r,
        Err(HttpErr(code, msg)) => json_resp(code, json!({"ok": false, "error": msg})),
    }
}

fn dispatch(c: &Ctx<'_>, body: &Value, action: &str, run: &Run<'_>) -> Result<Resp, HttpErr> {
    let role = run.role;
    let owner = run.owner;
    if matches!(
        action,
        "budget"
            | "mode_set"
            | "registry"
            | "webapps"
            | "webapp_start"
            | "webapp_stop"
            | "webapp_install"
            | "webapp_status"
    ) {
        return Ok(platform(c, body, action, run));
    }
    if action.starts_with("live_") {
        return Ok(live_action(c, body, action, run));
    }
    if action.starts_with("vm_console") {
        return Ok(crate::toolbox::vm::console_action(
            c, body, action, run.role, run.who,
        ));
    }
    if action.starts_with("vm_") {
        return Ok(crate::toolbox::vm::vm_action(
            c, body, action, run.role, run.who,
        ));
    }
    if action.starts_with("workshop_") {
        return Ok(workshop_action(c, body, action, run));
    }
    match action {
        "catalog" => Ok(catalog_action(c, body, run)),
        "history" => Ok(json_resp(
            200,
            json!({"ok": true, "history": get_history(owner)}),
        )),
        "chains" => Ok(json_resp(
            200,
            json!({"ok": true, "chains": list_chains(c.app, owner)}),
        )),
        "chain_save" => {
            let src = match body.get("chain") {
                Some(v @ Value::Object(_)) => v,
                _ => body,
            };
            let saved = save_chain(c, owner, src, role, run.user_id)?;
            let n = saved["steps"].as_array().map(Vec::len).unwrap_or(0);
            c.app.audit(
                "toolbox_chain_save",
                c.ip(),
                &format!("{} ({n} шагов)", py_str(&saved["id"])),
                role,
            );
            Ok(json_resp(200, json!({"ok": true, "chain": saved})))
        }
        "chain_delete" => {
            let cid = chain_id(body);
            let deleted = delete_chain(c.app, owner, &cid)?;
            c.app.audit(
                "toolbox_chain_delete",
                c.ip(),
                &crate::util::clip(&deleted, 64),
                role,
            );
            Ok(json_resp(200, json!({"ok": true, "deleted": deleted})))
        }
        "run" => run_action(c, body, run),
        "chain_run" => chain_run(c, body, run),
        "install_status" => {
            if let Some(r) = c
                .app
                .require_super(c.req, false, "Статус установки внешней программы")
            {
                return Ok(with_ok_false(r));
            }
            let snap = state()
                .install
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            Ok(json_resp(200, json!({"ok": true, "install": snap})))
        }
        "apps" => {
            if let Some(r) = c.app.require_super(c.req, false, "Список программ ПК хаба")
            {
                return Ok(with_ok_false(r));
            }
            Ok(json_resp(200, crate::pc_apps::apps_action(c.app)))
        }
        "app_open" => {
            if crate::exec::halted(c.app) {
                return Ok(halted_ok_false(c.app));
            }
            let app_id = match body.get("app") {
                Some(Value::String(s)) if app_id_ok(s.trim()) => s.trim().to_string(),
                _ => {
                    return Ok(json_resp(
                        400,
                        json!({"ok": false, "error": "Укажите программу (app) — идентификатор из действия apps"}),
                    ))
                }
            };
            if let Some(r) =
                c.app
                    .require_super(c.req, true, &format!("Открытие окна программы «{app_id}»"))
            {
                return Ok(with_ok_false(r));
            }
            if let Some(r) = danger(c, run, "hub", "app_open", json!({"app": app_id})) {
                return Ok(r);
            }
            let (code, answer) = crate::pc_apps::app_open_action(c.app, c.ip(), role, &app_id);
            Ok(json_resp(code, answer))
        }
        "install" => install_action(c, body, run),
        _ => Ok(json_resp(
            400,
            json!({"ok": false, "error": format!(
            "Неизвестное действие «{}». Доступны: catalog, run, chains, chain_save, chain_delete, chain_run, history, install, install_status, apps, app_open",
            crate::util::clip(action, 40))}),
        )),
    }
}

fn app_id_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 40
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

fn chain_id(body: &Value) -> Value {
    match body.get("id") {
        Some(v) if !v.is_null() => v.clone(),
        _ => body.get("chain_id").cloned().unwrap_or(Value::Null),
    }
}

fn catalog_action(c: &Ctx<'_>, body: &Value, run: &Run<'_>) -> Resp {
    let role = run.role;
    let node_key = crate::util::str_or_empty(body.get("node"))
        .trim()
        .to_string();
    if !node_key.is_empty() {
        if !is_admin_role(Some(role)) {
            c.app.audit(
                "toolbox_denied",
                c.ip(),
                &format!("каталог узла {node_key}: роль {role}"),
                role,
            );
            return json_resp(
                403,
                json!({"ok": false, "error": "Каталог инструментов узла доступен только администратору"}),
            );
        }
        if !c.app.cfg().nodes.contains_key(&node_key) {
            return json_resp(404, json!({"ok": false, "error": "Узел не найден"}));
        }
        let ctx = DangerCtx {
            channel: "toolbox".into(),
            role: Some(role.to_string()),
            who: run.who.to_string(),
            ip: c.ip().to_string(),
            no_event: true,
            ..Default::default()
        };
        let res = crate::exec::node_exec(
            c.app,
            &node_key,
            "toolbox_catalog",
            &json!({"role": role}),
            30.0,
            ctx,
        );
        if !truthy(res.get("ok")) {
            let err = match res.get("error") {
                Some(e) if truthy(Some(e)) => py_str(e),
                _ => "узел не ответил".into(),
            };
            return json_resp(400, json!({"ok": false, "error": err}));
        }
        let out = res
            .get("output")
            .filter(|o| o.is_object())
            .cloned()
            .unwrap_or(json!({}));
        let or_list = |k: &str| match out.get(k) {
            Some(v) if truthy(Some(v)) => v.clone(),
            _ => json!([]),
        };
        return json_resp(
            200,
            json!({"ok": true, "node": node_key, "tools": or_list("tools"), "categories": or_list("categories")}),
        );
    }
    let mut out = json!({"ok": true, "tools": catalog(role), "categories": package().categories});
    if is_admin_role(Some(role)) {
        out["budget"] = budget_snapshot(c.app, false);
        out["programs"] = Value::Array(programs_status());
    } else {
        let used = daily_used(run.owner);
        out["daily_limit"] = json!(USER_DAILY_LIMIT);
        out["daily_used"] = json!(used);
        out["daily_remaining"] = json!((USER_DAILY_LIMIT - used).max(0));
    }
    json_resp(200, out)
}

fn run_action(c: &Ctx<'_>, body: &Value, run: &Run<'_>) -> Result<Resp, HttpErr> {
    if crate::exec::halted(c.app) {
        return Ok(halted_ok_false(c.app));
    }
    let raw_tool = match body.get("tool") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => {
            return Ok(json_resp(
                400,
                json!({"ok": false, "error": "Укажите идентификатор инструмента (tool)"}),
            ))
        }
    };
    let tool = match get_tool(&raw_tool) {
        Ok(t) => t,
        Err(e) => return Ok(json_resp(400, json!({"ok": false, "error": e}))),
    };
    let raw_args: Args = match body.get("args") {
        None | Some(Value::Null) => vec![],
        Some(Value::Object(m)) => args_from(m),
        Some(_) => return herr(400, "Аргументы инструмента (args) должны быть объектом"),
    };
    let node_key = crate::util::str_or_empty(body.get("node"))
        .trim()
        .to_string();
    let _slot = acquire_slot(run.owner)?;
    if !node_key.is_empty() {
        return node_run(c, &node_key, tool, &raw_args, run);
    }
    let (code, mut payload, _) = execute_single(c, tool, &raw_args, run, "")?;
    if code == 200 && !is_admin_role(Some(run.role)) {
        payload["daily_remaining"] = json!((USER_DAILY_LIMIT - daily_used(run.owner)).max(0));
    }
    Ok(json_resp(code, payload))
}

fn chain_run(c: &Ctx<'_>, body: &Value, run: &Run<'_>) -> Result<Resp, HttpErr> {
    if crate::exec::halted(c.app) {
        return Ok(halted_ok_false(c.app));
    }
    let cid = chain_id(body);
    let steps: Vec<Value> = if !cid.is_null() && cid != json!("") {
        match get_chain(c.app, run.owner, &cid) {
            Some(ch) => ch["steps"].as_array().cloned().unwrap_or_default(),
            None => {
                return Ok(json_resp(
                    404,
                    json!({"ok": false, "error": "Цепочка не найдена"}),
                ))
            }
        }
    } else if body.get("steps").is_some() {
        match body.get("steps") {
            Some(Value::Array(a)) if (1..=MAX_CHAIN_STEPS).contains(&a.len()) => a.clone(),
            _ => {
                return Ok(json_resp(
                    400,
                    json!({"ok": false, "error": format!("В цепочке должно быть от 1 до {MAX_CHAIN_STEPS} шагов")}),
                ))
            }
        }
    } else {
        return Ok(json_resp(
            400,
            json!({"ok": false, "error": "Укажите id сохранённой цепочки или список шагов (steps)"}),
        ));
    };
    let override_args = match body.get("args") {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => Some(m.clone()),
        Some(_) => {
            return Ok(json_resp(
                400,
                json!({"ok": false, "error": "Поле args должно быть объектом"}),
            ))
        }
    };
    let mut completed: Vec<Value> = vec![];
    let mut prev: Option<StepOut> = None;
    let mut last_payload = json!({});
    let _slot = acquire_slot(run.owner)?;
    for (idx, step) in steps.iter().enumerate() {
        let n = idx + 1;
        let fail = |code: u16, msg: String, completed: &Vec<Value>| {
            Ok(json_resp(
                code,
                json!({"ok": false, "error": msg, "failed_step": idx, "steps": completed}),
            ))
        };
        let Some(step) = step.as_object() else {
            return fail(400, format!("Шаг {n} должен быть объектом"), &completed);
        };
        let raw_tool = match step.get("tool") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
            _ => return fail(400, format!("Шаг {n}: не указан инструмент"), &completed),
        };
        let tool = match get_tool(&raw_tool) {
            Ok(t) => t,
            Err(e) => return fail(400, format!("Шаг {n}: {e}"), &completed),
        };
        let mut step_args: Args = match step.get("args") {
            Some(v) if !truthy(Some(v)) => vec![],
            None => vec![],
            Some(Value::Object(m)) => args_from(m),
            Some(_) => {
                return fail(
                    400,
                    format!("Шаг {n}: поле args должно быть объектом"),
                    &completed,
                )
            }
        };
        if idx == 0 {
            if let Some(o) = override_args.as_ref().filter(|o| !o.is_empty()) {
                for (k, v) in o {
                    args_set(&mut step_args, k, Arg::J(v.clone()));
                }
            }
        }
        let inp = match step.get("input") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_string(),
            Some(_) => {
                return fail(
                    400,
                    format!("Шаг {n}: поле input должно быть именем параметра"),
                    &completed,
                )
            }
        };
        if !inp.is_empty() {
            let Some(target) = tool.params.iter().find(|p| p.name == inp) else {
                return fail(
                    400,
                    format!(
                        "Шаг {n}: у инструмента «{}» нет параметра «{inp}»",
                        tool.title
                    ),
                    &completed,
                );
            };
            if idx > 0 {
                if let Some(prev) = &prev {
                    if target.ty == "file" || target.ty == "files" {
                        let Some(first) = prev.files.first() else {
                            return fail(400, format!("Шаг {n} («{}»): предыдущий шаг не создал выходного файла для поля «{}»", tool.title, target.label), &completed);
                        };
                        let arg = if target.ty == "files" {
                            Arg::Fs(vec![first.clone()])
                        } else {
                            Arg::F(first.clone())
                        };
                        args_set(&mut step_args, &inp, arg);
                    } else {
                        args_set(&mut step_args, &inp, Arg::J(prev.text.clone()));
                    }
                }
            } else if let Some(v) = body.get("input").filter(|v| !v.is_null()) {
                args_set(&mut step_args, &inp, Arg::J(v.clone()));
            }
        }
        let prefix = format!("Цепочка, шаг {n}: ");
        let (code, payload, out) = match execute_single(c, tool, &step_args, run, &prefix) {
            Ok(x) => x,
            Err(HttpErr(code, msg)) => {
                return fail(
                    code,
                    format!("Шаг {n} («{}»): {msg}", tool.title),
                    &completed,
                );
            }
        };
        if code != 200 {
            let mut err = payload.as_object().cloned().unwrap_or_default();
            err.insert("ok".into(), false.into());
            err.insert("failed_step".into(), json!(idx));
            err.insert("steps".into(), json!(completed));
            if let Some(e) = err.get("error").filter(|e| truthy(Some(e))) {
                let es = py_str(e);
                if es != "stepup_required" && es != "halted" {
                    err.insert(
                        "error".into(),
                        json!(format!("Шаг {n} («{}»): {es}", tool.title)),
                    );
                }
            }
            return Ok(json_resp(code, Value::Object(err)));
        }
        let mut summary = json!({"step": idx, "tool": tool.id, "ok": true, "duration_ms": payload["duration_ms"],
            "text": payload["text"], "data": payload.get("data").cloned().unwrap_or(Value::Null),
            "files": payload["files"].as_array().map(|a| a.iter().map(|f| json!({"name": f["name"], "size": f["size"]})).collect::<Vec<_>>()).unwrap_or_default()});
        if let Some(t) = payload.get("table") {
            summary["table"] = t.clone();
        }
        completed.push(summary);
        prev = out;
        last_payload = payload;
    }
    let mut result = last_payload.as_object().cloned().unwrap_or_default();
    result.insert("steps".into(), json!(completed));
    if !is_admin_role(Some(run.role)) {
        result.insert(
            "daily_remaining".into(),
            json!((USER_DAILY_LIMIT - daily_used(run.owner)).max(0)),
        );
    }
    Ok(json_resp(200, Value::Object(result)))
}

fn valid_program_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn install_action(c: &Ctx<'_>, body: &Value, run: &Run<'_>) -> Result<Resp, HttpErr> {
    if crate::exec::halted(c.app) {
        return Ok(halted_ok_false(c.app));
    }
    let raw_prog = body.get("program");
    let what = match raw_prog.and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => {
            format!("Установка внешней программы: {}", crate::util::clip(s, 40))
        }
        _ => "Установка внешней программы".to_string(),
    };
    if let Some(r) = c.app.require_super(c.req, true, &what) {
        return Ok(with_ok_false(r));
    }
    let program = match raw_prog.and_then(Value::as_str) {
        Some(s) if valid_program_id(s.trim()) => s.trim().to_string(),
        _ => {
            return Ok(json_resp(
                400,
                json!({"ok": false, "error": "Укажите корректный идентификатор программы из каталога"}),
            ))
        }
    };
    if !package()
        .programs
        .iter()
        .any(|p| p["id"].as_str() == Some(program.as_str()))
    {
        c.app.audit(
            "toolbox_install_denied",
            c.ip(),
            &format!("нет в external.PROGRAMS: {program}"),
            run.role,
        );
        return Ok(json_resp(
            400,
            json!({"ok": false, "error": format!("Программы «{program}» нет в разрешённом списке external.PROGRAMS")}),
        ));
    }
    let argv = match install_argv(&program) {
        Some(a)
            if (1..=64).contains(&a.len())
                && a.iter().all(|x| !x.is_empty() && !x.contains('\0')) =>
        {
            a
        }
        _ => {
            return Ok(json_resp(
                400,
                json!({"ok": false, "error": format!("Для программы «{program}» нет допустимой команды автоматической установки на этой системе")}),
            ))
        }
    };
    if let Some(r) = danger(
        c,
        run,
        "hub",
        "toolbox_install",
        json!({"program": program, "argv": argv}),
    ) {
        return Ok(r);
    }
    if let Err(e) = budget_ensure(c.app, 0) {
        return Ok(json_resp(409, json!({"ok": false, "error": e})));
    }
    let snap = start_install(c.app, &program, argv, c.ip(), run.role)?;
    Ok(json_resp(200, json!({"ok": true, "install": snap})))
}

fn start_install(
    app: &App,
    program: &str,
    argv: Vec<String>,
    ip: &str,
    role: &str,
) -> Result<Value, HttpErr> {
    let job = {
        let mut info = state().install.lock().unwrap_or_else(|e| e.into_inner());
        if truthy(info.get("running")) {
            return herr(
                409,
                format!(
                    "Сейчас уже идёт установка программы «{}». Дождитесь её завершения",
                    py_str(info.get("program").unwrap_or(&json!("")))
                ),
            );
        }
        let job = crate::util::clip(&crate::util::uuid_hex(), 12);
        *info = json!({"id": job, "program": program, "state": "running", "running": true, "ok": null,
            "returncode": null, "started_at": now_iso(), "finished_at": "", "duration_ms": 0, "output": "", "error": ""});
        job
    };
    let snap = state()
        .install
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    app.audit(
        "toolbox_install_start",
        ip,
        &format!("{program} argv={}", crate::util::clip(&argv.join(" "), 240)),
        role,
    );
    let (program, ip, role) = (program.to_string(), ip.to_string(), role.to_string());
    crate::app::spawn_bg("toolbox-install", move |app| {
        run_install(app, &job, &program, &argv, &ip, &role);
    });
    Ok(snap)
}

fn run_install(app: &App, job: &str, program: &str, argv: &[String], ip: &str, role: &str) {
    let t0 = Instant::now();
    let mut rc: Option<i64> = None;
    let mut output = String::new();
    let mut err_msg = String::new();
    let mut ok = false;
    match run_tree(
        argv,
        Duration::from_secs(INSTALL_TIMEOUT_S),
        None,
        None,
        clean_env(),
    ) {
        Ok(done) => {
            rc = done.code;
            let out_text = String::from_utf8_lossy(&done.stdout).to_string();
            let err_text = String::from_utf8_lossy(&done.stderr).to_string();
            let combined = [out_text.trim(), err_text.trim()]
                .iter()
                .filter(|p| !p.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join("\n");
            let n = combined.chars().count();
            output = if n > INSTALL_OUTPUT_MAX {
                combined.chars().skip(n - INSTALL_OUTPUT_MAX).collect()
            } else {
                combined
            };
            let code = rc.unwrap_or(-1);
            ok = code == 0 || WINGET_ALREADY.contains(&((code as u64 & 0xFFFF_FFFF) as u32));
            if !ok {
                let src = if !err_text.trim().is_empty() {
                    err_text.trim().to_string()
                } else {
                    out_text.trim().to_string()
                };
                let tail = src
                    .lines()
                    .last()
                    .map(|l| format!(": {}", crate::util::clip(l, 240)));
                err_msg = format!(
                    "Установка завершилась с кодом {code}{}",
                    tail.unwrap_or_default()
                );
            }
        }
        Err(TreeErr::Timeout) => {
            err_msg = format!(
                "Установка превысила предел времени ({INSTALL_TIMEOUT_S} с) и была остановлена"
            );
        }
        Err(TreeErr::Spawn(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            err_msg = format!("На машине хаба не найден установщик пакетов ({})", argv[0]);
        }
        Err(TreeErr::Spawn(e)) => {
            err_msg = format!(
                "Не удалось запустить установщик: {}",
                crate::util::clip(&e.to_string(), 240)
            );
        }
    }
    let duration = ms(t0);
    let rc_text = rc.map(|r| r.to_string()).unwrap_or_else(|| "None".into());
    app.audit(
        if ok {
            "toolbox_install_done"
        } else {
            "toolbox_install_failed"
        },
        ip,
        &format!(
            "{program} rc={rc_text} ({duration} мс){}",
            if err_msg.is_empty() {
                String::new()
            } else {
                format!(": {}", crate::util::clip(&err_msg, 160))
            }
        ),
        role,
    );
    let mut info = state().install.lock().unwrap_or_else(|e| e.into_inner());
    if info["id"].as_str() == Some(job) {
        let m = info.as_object_mut().unwrap();
        m.insert("state".into(), json!(if ok { "done" } else { "error" }));
        m.insert("running".into(), json!(false));
        m.insert("ok".into(), json!(ok));
        m.insert("returncode".into(), json!(rc));
        m.insert("finished_at".into(), json!(now_iso()));
        m.insert("duration_ms".into(), json!(duration));
        m.insert("output".into(), json!(output));
        m.insert("error".into(), json!(err_msg));
    }
}

// ---- бюджет хоста (hub_budget) ---------------------------------------------------------------------------------

pub const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const HEAVY: [&str; 9] = [
    "arma3.exe",
    "arma3_x64.exe",
    "arma3server.exe",
    "arma3server_x64.exe",
    "arma3battleye.exe",
    "virtualboxvm.exe",
    "vboxheadless.exe",
    "blender.exe",
    "llama-server.exe",
];

fn mode_title(mode: &str) -> &'static str {
    match mode {
        "game" => "Игра",
        "night" => "Ночь",
        _ => "Работа",
    }
}

/// `hub_budget.settings()`.
pub fn budget_settings(app: &App) -> Map<String, Value> {
    let mut out: Map<String, Value> = json!({"mode": "work", "virtual_min_gb": 6, "idle_s": 900})
        .as_object()
        .cloned()
        .unwrap();
    if let Some(Value::Object(raw)) = app.settings().get("budget") {
        for (k, v) in raw {
            out.insert(k.clone(), v.clone());
        }
    }
    if !matches!(out["mode"].as_str(), Some("work" | "game" | "night")) {
        out.insert("mode".into(), json!("work"));
    }
    for (k, lo, hi, d) in [
        ("virtual_min_gb", 1.0, 256.0, 6),
        ("idle_s", 30.0, 86400.0, 900),
    ] {
        let v = &out[k];
        let good = v.is_number() && v.as_f64().is_some_and(|x| (lo..=hi).contains(&x));
        if !good {
            out.insert(k.into(), json!(d));
        }
    }
    out
}

#[cfg(windows)]
mod win {
    #[repr(C)]
    pub struct MemStatus {
        pub length: u32,
        pub load: u32,
        pub total_phys: u64,
        pub avail_phys: u64,
        pub total_page: u64,
        pub avail_page: u64,
        pub total_virtual: u64,
        pub avail_virtual: u64,
        pub extended: u64,
    }

    #[repr(C)]
    pub struct ProcEntry {
        pub size: u32,
        pub usage: u32,
        pub pid: u32,
        pub heap: usize,
        pub module: u32,
        pub threads: u32,
        pub parent: u32,
        pub priority: i32,
        pub flags: u32,
        pub name: [u16; 260],
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct Counters {
        pub cb: u32,
        pub faults: u32,
        pub peak: usize,
        pub working: usize,
        pub qpeak: usize,
        pub q: usize,
        pub npeak: usize,
        pub n: usize,
        pub page: usize,
        pub pagepeak: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GlobalMemoryStatusEx(s: *mut MemStatus) -> i32;
        pub fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        pub fn Process32FirstW(h: isize, e: *mut ProcEntry) -> i32;
        pub fn Process32NextW(h: isize, e: *mut ProcEntry) -> i32;
        pub fn CloseHandle(h: isize) -> i32;
        pub fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        pub fn K32GetProcessMemoryInfo(h: isize, c: *mut Counters, cb: u32) -> i32;
    }
}

/// `hub_budget.memory()`.
fn memory() -> Result<Map<String, Value>, ()> {
    #[cfg(windows)]
    {
        let mut s = win::MemStatus {
            length: std::mem::size_of::<win::MemStatus>() as u32,
            load: 0,
            total_phys: 0,
            avail_phys: 0,
            total_page: 0,
            avail_page: 0,
            total_virtual: 0,
            avail_virtual: 0,
            extended: 0,
        };
        // SAFETY: структура нужного размера, поле length заполнено, указатель живёт до конца вызова
        if unsafe { win::GlobalMemoryStatusEx(&mut s) } == 0 {
            return Err(());
        }
        return Ok(json!({"ram_total": s.total_phys, "ram_free": s.avail_phys,
            "virtual_total": s.total_page, "virtual_free": s.avail_page})
        .as_object()
        .cloned()
        .unwrap());
    }
    #[allow(unreachable_code)]
    {
        let text = std::fs::read_to_string("/proc/meminfo").map_err(|_| ())?;
        let mut v: HashMap<String, u64> = HashMap::new();
        for line in text.lines() {
            let (k, rest) = line.split_once(':').ok_or(())?;
            let n = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
                .ok_or(())?;
            v.insert(k.to_string(), n * 1024);
        }
        let total = *v.get("MemTotal").ok_or(())?;
        let free = v
            .get("MemAvailable")
            .or(v.get("MemFree"))
            .copied()
            .unwrap_or(0);
        Ok(json!({"ram_total": total, "ram_free": free,
            "virtual_total": total + v.get("SwapTotal").copied().unwrap_or(0),
            "virtual_free": free + v.get("SwapFree").copied().unwrap_or(0)})
        .as_object()
        .cloned()
        .unwrap())
    }
}

/// `hub_budget.heavy_processes()`: только Windows.
fn heavy_processes() -> Result<Vec<Value>, ()> {
    #[cfg(windows)]
    {
        let mut rows = vec![];
        // SAFETY: вызовы Toolhelp с проверкой дескриптора; структура записи с заполненным size
        unsafe {
            let h = win::CreateToolhelp32Snapshot(2, 0);
            if h == -1 {
                return Err(());
            }
            let mut e: win::ProcEntry = std::mem::zeroed();
            e.size = std::mem::size_of::<win::ProcEntry>() as u32;
            let mut ok = win::Process32FirstW(h, &mut e);
            while ok != 0 {
                let len = e.name.iter().position(|&c| c == 0).unwrap_or(260);
                let name = String::from_utf16_lossy(&e.name[..len]);
                if HEAVY.contains(&name.to_lowercase().as_str()) {
                    let mut ram = Value::Null;
                    let p = win::OpenProcess(0x410, 0, e.pid);
                    if p != 0 {
                        let mut c = win::Counters {
                            cb: std::mem::size_of::<win::Counters>() as u32,
                            ..Default::default()
                        };
                        if win::K32GetProcessMemoryInfo(p, &mut c, c.cb) != 0 {
                            ram = json!(c.working);
                        }
                        win::CloseHandle(p);
                    }
                    rows.push(json!({"pid": e.pid, "name": name, "ram_bytes": ram}));
                }
                ok = win::Process32NextW(h, &mut e);
            }
            win::CloseHandle(h);
        }
        return Ok(rows);
    }
    #[allow(unreachable_code)]
    {
        let _ = HEAVY;
        Ok(vec![])
    }
}

/// `hub_budget.vram()`.
fn vram() -> Result<Vec<Value>, ()> {
    let Some(exe) = which_in("nvidia-smi", &path_dirs()) else {
        return Ok(vec![]);
    };
    let argv = vec![
        exe.to_string_lossy().into_owned(),
        "--query-gpu=name,memory.total,memory.free".into(),
        "--format=csv,noheader,nounits".into(),
    ];
    let done = run_tree(
        &argv,
        Duration::from_secs(2),
        None,
        None,
        std::env::vars().collect(),
    )
    .map_err(|_| ())?;
    if done.code != Some(0) {
        return Ok(vec![]);
    }
    let mut out = vec![];
    for line in String::from_utf8_lossy(&done.stdout).lines() {
        let r: Vec<&str> = line.split(',').collect();
        if r.len() != 3 {
            continue;
        }
        let total = r[1].trim().parse::<u64>().map_err(|_| ())?;
        let free = r[2].trim().parse::<u64>().map_err(|_| ())?;
        out.push(
            json!({"name": r[0].trim(), "total": total * 1_048_576, "free": free * 1_048_576}),
        );
    }
    Ok(out)
}

/// `hub_budget.snapshot(fresh)`.
pub fn budget_snapshot(app: &App, fresh: bool) -> Value {
    static CACHE: Mutex<Option<(Instant, Map<String, Value>)>> = Mutex::new(None);
    let cached = {
        let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let stale = fresh
            || g.as_ref()
                .is_none_or(|(t, _)| t.elapsed() > Duration::from_secs(3));
        if stale {
            let mut out: Map<String, Value> =
                json!({"ram_free": null, "virtual_free": null, "gpus": [], "processes": [], "warnings": []})
                    .as_object()
                    .cloned()
                    .unwrap();
            let mut warnings = vec![];
            match memory() {
                Ok(m) => out.extend(m),
                Err(_) => warnings.push("Не удалось прочитать датчик: память"),
            }
            match vram() {
                Ok(g) => {
                    out.insert("gpus".into(), json!(g));
                }
                Err(_) => warnings.push("Не удалось прочитать датчик: видеопамять"),
            }
            match heavy_processes() {
                Ok(p) => {
                    out.insert("processes".into(), json!(p));
                }
                Err(_) => warnings.push("Не удалось прочитать датчик: процессы"),
            }
            out.insert("warnings".into(), json!(warnings));
            *g = Some((Instant::now(), out));
        }
        g.as_ref().map(|x| x.1.clone()).unwrap_or_default()
    };
    let mut out = cached;
    for (k, v) in budget_settings(app) {
        out.insert(k, v);
    }
    let mode = out["mode"].as_str().unwrap_or("work").to_string();
    out.insert("mode_title".into(), json!(mode_title(&mode)));
    let arma = out["processes"].as_array().is_some_and(|a| {
        a.iter()
            .any(|r| py_str(&r["name"]).to_lowercase().starts_with("arma3"))
    });
    out.insert("arma_running".into(), json!(arma));
    out.insert(
        "warning".into(),
        json!(if arma {
            "Запущена Arma 3. Освободите память или включите режим «Игра»."
        } else {
            ""
        }),
    );
    Value::Object(out)
}

/// `hub_budget.ensure(ram_mb)`: Err — текст BudgetError.
pub fn budget_ensure(app: &App, ram_mb: u64) -> Result<(), String> {
    let s = budget_snapshot(app, false);
    if s["mode"] == "game" {
        return Err("В режиме «Игра» новые тяжёлые программы не запускаются. Переключите режим на «Работа» или «Ночь».".into());
    }
    let Some(free) = s["virtual_free"].as_f64() else {
        return Err("Не удалось узнать свободную виртуальную память. Тяжёлый запуск отложен; проверьте датчик памяти.".into());
    };
    let need = s["virtual_min_gb"].as_f64().unwrap_or(6.0) * GIB;
    if free < need + (ram_mb * 1_048_576) as f64 {
        return Err(format!(
            "Недостаточно свободной виртуальной памяти: {:.1} ГБ; нужен запас {:.1} ГБ{}. Закройте тяжёлые программы.",
            free / GIB,
            need / GIB,
            if ram_mb > 0 {
                format!(" и {:.1} ГБ для приложения", ram_mb as f64 / 1024.0)
            } else {
                String::new()
            }
        ));
    }
    Ok(())
}

// ---- платформа: бюджет, режим, реестр, веб-приложения ---------------------------------------------------------

/// `hub_registry.catalog(role)` для user и admin; добавка супер-админа — `pc_apps::registry_rows`.
fn registry_catalog(role: &str) -> Vec<Value> {
    let mut rows: Vec<Value> = catalog(role)
        .into_iter()
        .map(|mut r| {
            r["kind"] = json!("tool");
            r["where"] = json!("host");
            r
        })
        .collect();
    if matches!(role, "admin" | "super_admin" | "dev_admin") {
        for p in &package().programs {
            rows.push(json!({"id": format!("program:{}", py_str(&p["id"])), "source_id": p["id"], "title": p["title"],
                "about": p["about"], "kind": "program", "where": "host",
                "license": p.get("license").cloned().unwrap_or(json!("Не указана в исходном каталоге"))}));
        }
    }
    rows
}

fn registry_search(query: &str, rows: Vec<Value>) -> Vec<Value> {
    let re = regex::Regex::new(r"[\w-]+").expect("regex");
    let low = query.to_lowercase();
    let words: Vec<&str> = re.find_iter(&low).map(|m| m.as_str()).take(20).collect();
    let mut ranked: Vec<(usize, Value)> = vec![];
    for r in rows {
        let text = ["id", "title", "about", "help", "kind"]
            .iter()
            .map(|k| r.get(*k).map(py_str).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let score = words.iter().filter(|w| text.contains(**w)).count();
        if score > 0 {
            ranked.push((score, r));
        }
    }
    ranked.sort_by_key(|x| std::cmp::Reverse(x.0));
    ranked.into_iter().take(30).map(|x| x.1).collect()
}

fn platform(c: &Ctx<'_>, body: &Value, action: &str, run: &Run<'_>) -> Resp {
    let role = run.role;
    if body.get("id").and_then(Value::as_str) == Some("workshop") && action.starts_with("webapp_") {
        let mapped = match action {
            "webapp_start" => "workshop_open",
            "webapp_stop" => "workshop_save",
            "webapp_status" => "workshop_status",
            _ => "workshop_install",
        };
        return workshop_action(c, body, mapped, run);
    }
    if action == "budget" {
        if !is_admin_role(Some(role)) {
            return json_resp(
                403,
                json!({"ok": false, "error": "Состояние памяти доступно администратору"}),
            );
        }
        return json_resp(
            200,
            json!({"ok": true, "budget": budget_snapshot(c.app, false)}),
        );
    }
    if action == "registry" {
        let mut rows = registry_catalog(role);
        if matches!(role, "super_admin" | "dev_admin") {
            match crate::pc_apps::registry_rows(c.app) {
                Ok(extra) => rows.extend(extra),
                Err(e) => return json_resp(500, json!({"ok": false, "error": e})),
            }
        }
        let entries = match body.get("query") {
            Some(q) if truthy(Some(q)) => registry_search(&py_str(q), rows),
            _ => rows,
        };
        return json_resp(200, json!({"ok": true, "entries": entries}));
    }
    let changing = matches!(
        action,
        "mode_set" | "webapp_start" | "webapp_stop" | "webapp_install"
    );
    let halted = crate::exec::halted(c.app);
    if changing && halted && action != "webapp_stop" {
        return halted_ok_false(c.app);
    }
    if let Some(r) = c
        .app
        .require_super(c.req, changing, "Режим хаба и веб-приложения")
    {
        return with_ok_false(r);
    }
    if !is_super_admin_role(Some(role)) {
        return json_resp(
            403,
            json!({"ok": false, "error": "Доступно только вошедшему супер-админу"}),
        );
    }
    if c.app.request_session(c.req, false).is_none() {
        return json_resp(
            401,
            json!({"ok": false, "error": "Для веб-приложений и режимов войдите в хаб"}),
        );
    }
    if changing && !halted {
        let mut args = Map::new();
        for k in ["id", "mode", "virtual_min_gb", "idle_s"] {
            if let Some(v) = body.get(k) {
                args.insert(k.into(), v.clone());
            }
        }
        if let Some(r) = danger(c, run, "hub", action, Value::Object(args)) {
            return r;
        }
    }
    if action == "mode_set" {
        return match mode_set(c, body, role) {
            Ok(r) => r,
            Err(e) => {
                c.app
                    .audit(&format!("{action}_error"), c.ip(), "ValueError", role);
                json_resp(400, json!({"ok": false, "error": e}))
            }
        };
    }
    let manager = crate::supervisor::manager(c.app);
    let fail = |e: crate::supervisor::SupErr| {
        // класс исключения в аудите, как type(e).__name__ в r_toolbox; 409 — только BudgetError
        c.app.audit(&format!("{action}_error"), c.ip(), e.2, role);
        json_resp(
            if e.2 == "BudgetError" { 409 } else { 400 },
            json!({"ok": false, "error": e.0}),
        )
    };
    if action == "webapps" {
        let rows = match crate::supervisor::webapps(c.app) {
            Ok(r) => r,
            Err(e) => return fail(crate::supervisor::SupErr(e, false, "ValueError")),
        };
        let mut out = vec![];
        for mut r in rows {
            let id = r["id"].as_str().unwrap_or("").to_string();
            match manager.status(c.app, &id) {
                Ok(st) => {
                    for (k, v) in st.as_object().into_iter().flatten() {
                        r[k.as_str()] = v.clone();
                    }
                }
                Err(e) => return fail(e),
            }
            out.push(r);
        }
        return json_resp(
            200,
            json!({"ok": true, "webapps": out, "budget": budget_snapshot(c.app, false)}),
        );
    }
    let Some(ident) = body.get("id").and_then(Value::as_str) else {
        return fail(crate::supervisor::SupErr(
            "Укажите веб-приложение".into(),
            false,
            "ValueError",
        ));
    };
    let result = match action {
        "webapp_start" => manager.start(c.app, ident),
        "webapp_stop" => manager.stop(c.app, ident),
        "webapp_install" => manager.install(c.app, ident),
        _ => manager.status(c.app, ident),
    };
    match result {
        Ok(app) => json_resp(200, json!({"ok": true, "app": app})),
        Err(e) => fail(e),
    }
}

fn mode_set(c: &Ctx<'_>, body: &Value, role: &str) -> Result<Resp, String> {
    let mode = match body.get("mode").and_then(Value::as_str) {
        Some(m @ ("work" | "game" | "night")) => m.to_string(),
        _ => return Err("Выберите режим: Работа, Игра или Ночь".into()),
    };
    let mut new = budget_settings(c.app);
    new.insert("mode".into(), json!(mode));
    for (k, lo, hi) in [("virtual_min_gb", 1.0, 256.0), ("idle_s", 30.0, 86400.0)] {
        if let Some(v) = body.get(k) {
            if !v.is_number() || !v.as_f64().is_some_and(|x| (lo..=hi).contains(&x)) {
                return Err(format!("Недопустимое значение: {k}"));
            }
            new.insert(k.into(), v.clone());
        }
    }
    {
        let mut cfg = c.app.cfg();
        let before = cfg.settings.get("budget").cloned();
        cfg.settings["budget"] = Value::Object(new);
        if let Err(e) = cfg.save() {
            match before {
                Some(v) => cfg.settings["budget"] = v,
                None => {
                    if let Some(m) = cfg.settings.as_object_mut() {
                        m.remove("budget");
                    }
                }
            }
            return Err(e);
        }
    }
    c.app.audit("budget_mode_set", c.ip(), &mode, role);
    if mode == "game" {
        crate::maps_build::cancel_all(); // _MAPS.cancel()
    }
    let saved = if mode == "game" {
        crate::toolbox::vm::save_machines(c.app)
    } else {
        Value::Null
    };
    Ok(json_resp(
        200,
        json!({"ok": true, "budget": budget_snapshot(c.app, false), "machines_saved": saved}),
    ))
}

/// `_toolbox_live_action`: проверки прав, kill-switch и danger_gate; сами окна — модуль hub_live.
fn live_action(c: &Ctx<'_>, body: &Value, action: &str, run: &Run<'_>) -> Resp {
    let role = run.role;
    let denied = c.app.require_super(
        c.req,
        matches!(action, "live_open" | "live_input") && !crate::hub_live::session_confirmed(c),
        "Живые окна программ ПК хаба",
    );
    if !is_super_admin_role(Some(role)) {
        return json_resp(
            403,
            json!({"ok": false, "error": "Живые окна доступны только супер-админу"}),
        );
    }
    if let Some(r) = denied {
        return with_ok_false(r);
    }
    crate::hub_live::session_confirm(c, action);
    let halted = crate::exec::halted(c.app);
    if halted {
        crate::hub_live::close_all(c.app);
    }
    if halted && !matches!(action, "live_list" | "live_close") {
        c.app.audit(
            &format!("{action}_denied"),
            c.ip(),
            "Выключатель безопасности включён",
            role,
        );
        return halted_ok_false(c.app);
    }
    if matches!(
        action,
        "live_open" | "live_input" | "live_resize" | "live_close"
    ) && !halted
    {
        let mut args = Map::new();
        for k in ["app", "id"] {
            if let Some(v @ Value::String(_)) = body.get(k) {
                args.insert(k.into(), v.clone());
            }
        }
        if let Some(r) = danger(c, run, "hub", action, Value::Object(args)) {
            return r;
        }
    }
    if !matches!(
        action,
        "live_list" | "live_open" | "live_frame" | "live_input" | "live_resize" | "live_close"
    ) {
        return json_resp(
            400,
            json!({"ok": false, "error": "Неизвестное действие живого окна"}),
        );
    }
    crate::hub_live::api_action(c, body, action, role)
}

/// `_toolbox_workshop_action`: проверки прав, kill-switch и danger_gate.
fn workshop_action(c: &Ctx<'_>, body: &Value, action: &str, run: &Run<'_>) -> Resp {
    let role = run.role;
    let session = c.app.request_session(c.req, false);
    let changing = action != "workshop_status";
    if !is_super_admin_role(Some(role))
        || session
            .as_ref()
            .is_none_or(|s| s.get("role").and_then(Value::as_str) != Some(role))
    {
        c.app.audit("workshop_denied", c.ip(), action, role);
        return json_resp(
            403,
            json!({"ok": false, "error": "Мастерская доступна вошедшему супер-админу"}),
        );
    }
    if let Some(r) = c.app.require_super(c.req, changing, "Мастерская") {
        return with_ok_false(r);
    }
    if changing && !c.app.sec().stepup_ok(&App::session_token(c.req).0) {
        return json_resp(
            403,
            json!({"ok": false, "error": "stepup_required", "message": "Подтвердите действие паролем владельца"}),
        );
    }
    if changing && crate::exec::halted(c.app) {
        return halted_ok_false(c.app);
    }
    if changing {
        let mut args = Map::new();
        for k in ["ram_mb", "disk_gb", "program"] {
            if let Some(v) = body.get(k) {
                args.insert(k.into(), v.clone());
            }
        }
        if let Some(r) = danger(c, run, "hub", action, Value::Object(args)) {
            return r;
        }
    }
    crate::toolbox::vm::workshop::action(c, body, action, role)
}

/// Kill-switch (`r_security_halt` в 31_toolbox): гостевые пароли забываются, экраны закрываются, машины сохраняются.
pub fn on_halt(app: &App) -> Value {
    crate::hub_live::close_all(app);
    crate::toolbox::vm::forget_guests();
    crate::toolbox::vm::console::close_all();
    crate::toolbox::vm::save_machines(app)
}

#[allow(dead_code)]
fn _unused(_: BTreeMap<(), ()>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_loads() {
        let p = package();
        assert!(p.tools.len() > 50);
        assert!(get_tool("text.stats").is_ok());
        assert_eq!(action_risk(&json!({"tool": "nope"})), "change");
    }

    #[test]
    fn numbers_like_python() {
        assert_eq!(py_int(" 1_000 "), Some(1000));
        assert_eq!(py_int("1__0"), None);
        assert_eq!(py_int("+5"), Some(5));
        assert_eq!(py_float("1e3"), Some(1000.0));
        assert!(py_float("inf").is_some_and(|f| f.is_infinite()));
        assert_eq!(py_float("abc"), None);
    }

    #[test]
    fn halt_blocks_like_python() {
        for a in ["run", "chain_run", "install", "vm_exec", "workshop_open"] {
            assert_eq!(
                halt_blocks("/api/toolbox", &json!({"action": a})),
                Some(true)
            );
        }
        for a in [
            "catalog",
            "chains",
            "chain_save",
            "chain_delete",
            "history",
            "install_status",
            "vm_list",
            "vm_snapshots",
            "workshop_status",
        ] {
            assert_eq!(
                halt_blocks("/api/toolbox", &json!({"action": a})),
                Some(false)
            );
        }
    }
}
