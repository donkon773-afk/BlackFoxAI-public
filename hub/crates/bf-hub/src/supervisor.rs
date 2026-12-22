//! Собственные процессы веб-приложений (hub_supervisor.py `Supervisor`, hub_registry.py `webapps`): реестр,
//! бюджет памяти, запуск без оболочки в своей группе процессов, проверка готовности, владение портом, аренда на
//! время запроса, автоостанов по простою и по kill-switch, журнал с вымаранным токеном, останов всего дерева.
//!
//! Владение портом проверяется по /proc (Linux): слушатель порта должен быть процессом из группы, запущенной хабом,
//! и слушать только 127.0.0.1. Windows: группа процессов — Job Object в Python; здесь — группа по taskkill /T и
//! слушатель по `netstat -ano`. Ветка Windows не проверялась (облако — Linux).
//!
//! Обёртки Python поверх менеджера: мастерская и OpenWebRX (workshop.rs, radio_run.rs), «Код 2.0» — Gitea с
//! подготовкой перед запуском, эмбеддинги знаний и редактор в мастерской (code_apps.rs, `_CodeWorkshopSupervisor`).
//! Не перенесён учёт сборки карт в бюджете.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::app::App;

pub type R<T> = Result<T, String>;

/// Отказ менеджера: текст, признак отказа бюджета памяти (`BudgetError` — ответ 409, остальное — 400) и имя класса
/// исключения Python (`type(exc).__name__` в аудите: AppError, BudgetError, KnowledgeError, VMError, RadioError…).
#[derive(Debug)]
pub struct SupErr(pub String, pub bool, pub &'static str);

/// Текст отказа менеджера без класса — `AppError`, как у `hub_supervisor.Supervisor`.
impl From<String> for SupErr {
    fn from(s: String) -> Self {
        SupErr(s, false, "AppError")
    }
}

impl From<&str> for SupErr {
    fn from(s: &str) -> Self {
        SupErr(s.into(), false, "AppError")
    }
}

pub type SR<T> = Result<T, SupErr>;

const LIVE: [&str; 3] = ["starting", "ready", "installing"];

fn id_ok(id: &str) -> bool {
    let mut ch = id.chars();
    ch.next().is_some_and(|c| c.is_ascii_lowercase())
        && id.len() <= 40
        && ch.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn nonblank(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn strict_int(v: Option<&Value>) -> Option<i64> {
    v.filter(|x| x.is_i64() || x.is_u64())
        .and_then(Value::as_i64)
}

/// `hub_registry.webapps(folder)`: записи `registry/webapps/*.json` с проверкой схемы.
pub fn webapps_in(folder: &Path) -> R<Vec<Value>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder)
        .map(|d| {
            d.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    let mut texts = vec![];
    for path in files {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        texts.push((name, std::fs::read_to_string(&path).map_err(|e| e.to_string())?));
    }
    webapps_from(texts)
}

/// Записи каталога веб-приложений из (имя файла, текст), в порядке имён.
fn webapps_from(files: Vec<(String, String)>) -> R<Vec<Value>> {
    let mut rows = vec![];
    let (mut ports, mut ids) = (HashSet::new(), HashSet::new());
    for (name, text) in files {
        let mut r: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let id = r
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !r.is_object() || !id_ok(&id) {
            return Err(format!("Неверный идентификатор веб-приложения: {name}"));
        }
        for key in ["title", "about", "license", "license_url"] {
            if !nonblank(r.get(key)) {
                return Err(format!("В записи {name} нет поля {key}"));
            }
        }
        let argv_ok = r.get("argv").and_then(Value::as_array).is_some_and(|a| {
            !a.is_empty()
                && a.iter().all(|x| {
                    x.as_str()
                        .is_some_and(|s| !s.is_empty() && !s.contains(['\0', '\r', '\n']))
                })
        });
        if !argv_ok {
            return Err(format!("Нужен список аргументов без оболочки: {name}"));
        }
        let port = strict_int(r.get("port"));
        if !port.is_some_and(|p| (1024..=65535).contains(&p) && p != 8765)
            || ports.contains(&port)
            || ids.contains(&id)
        {
            return Err(format!(
                "Недопустимый или повторный порт/идентификатор: {name}"
            ));
        }
        let ready = r.get("ready_path").and_then(Value::as_str).unwrap_or("");
        if !ready.starts_with('/')
            || ready.starts_with("//")
            || ready.contains(['\r', '\n', '\\', '#'])
        {
            return Err(format!("Неверный путь проверки готовности: {name}"));
        }
        let ram = strict_int(r.get("ram_mb"));
        if !r.get("prefix").is_some_and(Value::is_boolean)
            || !ram.is_some_and(|m| (1..=262144).contains(&m))
        {
            return Err(format!("Укажите поддержку префикса и расход ОЗУ: {name}"));
        }
        if !matches!(
            r.pointer("/model/kind").and_then(Value::as_str),
            Some("http" | "cli" | "mcp" | "computer")
        ) {
            return Err(format!("Не указан путь работы модели: {name}"));
        }
        if !matches!(r.get("install"), None | Some(Value::Null))
            && r.get("install").and_then(Value::as_str) != Some("jupyter-venv")
        {
            return Err(format!("Неизвестный способ установки: {name}"));
        }
        for (k, v) in [
            ("kind", "webapp"),
            ("where", "host"),
            ("role", "super_admin"),
            ("risk", "change"),
        ] {
            r[k] = json!(v);
        }
        ids.insert(id);
        ports.insert(port);
        rows.push(r);
    }
    Ok(rows)
}

/// Каталог `registry/webapps`: папка в корне хаба или вшитая копия, плюс мастерская (`_workshop_webapps`).
pub fn webapps(app: &App) -> R<Vec<Value>> {
    let rows = webapps_from(crate::embedded::registry(&app.base, "webapps"))?;
    crate::toolbox::vm::workshop::registry_rows(app, rows)
}

struct Rec {
    id: String,
    row: Value,
    state: String,
    error: String,
    log: Arc<Mutex<VecDeque<String>>>,
    child: Option<Child>,
    token: String,
    last: Instant,
    active: i64,
}

pub struct Supervisor {
    runtime: PathBuf,
    base: PathBuf,
    records: Mutex<HashMap<String, Rec>>,
    /// Срок проверки готовности, с (карты поднимают его до часа на первую сборку графа).
    pub timeout: AtomicU64,
}

static SUP: OnceLock<Arc<Supervisor>> = OnceLock::new();

/// `webapps_supervisor()`: один менеджер на хаб; папка — `data/webapps`.
pub fn manager(app: &App) -> Arc<Supervisor> {
    SUP.get_or_init(|| {
        let s = Arc::new(Supervisor {
            runtime: app.data_dir.join("webapps"),
            base: app.base.clone(),
            records: Mutex::new(HashMap::new()),
            timeout: AtomicU64::new(40),
        });
        let w = Arc::downgrade(&s);
        let _ = std::thread::Builder::new()
            .name("webapps-watch".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(500));
                let Some(s) = w.upgrade() else { return };
                if let Some(app) = crate::app::global() {
                    s.watch(&app);
                }
            });
        s
    })
    .clone()
}

/// Менеджер, если он уже создан (kill-switch останавливает только то, что запускалось).
pub fn existing() -> Option<Arc<Supervisor>> {
    SUP.get().cloned()
}

/// `_WEBAPPS._reserved_mb()` без графики: запас уже запущенных веб-приложений для бюджета графики
/// (`toolbox_graphics`, параметр `reserve`). Менеджера ещё нет — 0.
pub fn reserved_mb_now() -> f64 {
    existing().map_or(0.0, |s| {
        let g = s.lock();
        s.reserved_mb(&g)
    })
}

fn blocked(app: &App) -> bool {
    crate::exec::halted(app)
}

fn audit(app: &App, action: &str, detail: &str) {
    app.audit(action, "", detail, "super_admin");
}

fn token() -> String {
    use base64::Engine;
    let mut b = [0u8; 32];
    let _ = getrandom::fill(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// `hub_budget.process_memory(pid)`: рабочий набор процесса.
fn process_memory(pid: u32) -> Option<u64> {
    let t = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let pages: u64 = t.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096)
}

/// Процессы группы, запущенной хабом (pgrp == pid корня; корень запускается в новой группе).
fn group_pids(root: u32) -> Vec<u32> {
    if cfg!(windows) {
        return vec![root];
    }
    let mut out = vec![];
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
            continue;
        };
        let Some((_, tail)) = stat.rsplit_once(')') else {
            continue;
        };
        if tail
            .split_whitespace()
            .nth(2)
            .and_then(|g| g.parse::<u32>().ok())
            == Some(root)
        {
            out.push(pid);
        }
    }
    out
}

/// `_listener_pids(port)`: кто слушает порт. Слушатель не на 127.0.0.1 или на IPv6 — отказ.
pub fn listener_pids(port: u16) -> R<HashSet<u32>> {
    if cfg!(windows) {
        let mut c = Command::new("netstat");
        c.args(["-ano", "-p", "TCP"]);
        let o = crate::net::run_timeout(c, Duration::from_secs(10))
            .ok_or("Не удалось определить владельца порта")?;
        let mut out = HashSet::new();
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 5 || !f[3].eq_ignore_ascii_case("LISTENING") {
                continue;
            }
            let Some((addr, p)) = f[1].rsplit_once(':') else {
                continue;
            };
            if p.parse::<u16>().ok() != Some(port) {
                continue;
            }
            if addr != "127.0.0.1" {
                return Err("Приложение должно слушать только 127.0.0.1".into());
            }
            if let Ok(pid) = f[4].parse() {
                out.insert(pid);
            }
        }
        return Ok(out);
    }
    let hexport = |field: &str| {
        field
            .rsplit_once(':')
            .and_then(|(_, p)| u16::from_str_radix(p, 16).ok())
    };
    if let Ok(t6) = std::fs::read_to_string("/proc/net/tcp6") {
        for line in t6.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() > 3 && hexport(f[1]) == Some(port) && f[3] == "0A" {
                return Err(
                    "Приложение должно слушать только 127.0.0.1, без дополнительных слушателей IPv6".into(),
                );
            }
        }
    }
    let t4 = std::fs::read_to_string("/proc/net/tcp").map_err(|e| e.to_string())?;
    let mut inodes = HashSet::new();
    for line in t4.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() > 9 && hexport(f[1]) == Some(port) && f[3] == "0A" {
            if !f[1].starts_with("0100007F:") {
                return Err("Приложение должно слушать только 127.0.0.1".into());
            }
            inodes.insert(format!("socket:[{}]", f[9]));
        }
    }
    let mut owners = HashSet::new();
    if inodes.is_empty() {
        return Ok(owners);
    }
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        for fd in std::fs::read_dir(e.path().join("fd"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if let Ok(target) = std::fs::read_link(fd.path()) {
                if inodes.contains(&target.to_string_lossy().to_string()) {
                    owners.insert(pid);
                }
            }
        }
    }
    Ok(owners)
}

fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    {
        // os.killpg(proc.pid, SIGKILL): корень запущен в своей группе, её номер — pid корня
        if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
    #[cfg(windows)]
    crate::toolbox::kill_tree(child.id());
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Убрать управляющие последовательности терминала (`\x1b[..m`).
fn strip_ansi(s: &str) -> String {
    let re = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap();
    re.replace_all(s, "").to_string()
}

/// `_pump`: вывод приложения в кольцо журнала; токен вымарывается и на стыке двух чтений.
fn pump(mut out: impl Read, log: Arc<Mutex<VecDeque<String>>>, token: String, private: bool) {
    let mut buf = [0u8; 2048];
    if private {
        while matches!(out.read(&mut buf), Ok(n) if n > 0) {}
        return;
    }
    let mut carry = String::new();
    let mut raw_tail: Vec<u8> = vec![];
    let save = |text: &str| {
        let t = strip_ansi(text);
        if !t.is_empty() {
            let mut l = log.lock().unwrap_or_else(|e| e.into_inner());
            if l.len() >= 128 {
                l.pop_front();
            }
            l.push_back(t);
        }
    };
    loop {
        let n = match out.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        raw_tail.extend_from_slice(&buf[..n]);
        // неполный символ UTF-8 в конце порции ждёт следующую
        let valid = match std::str::from_utf8(&raw_tail) {
            Ok(_) => raw_tail.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => raw_tail.len(),
        };
        let chunk = String::from_utf8_lossy(&raw_tail[..valid]).to_string();
        raw_tail.drain(..valid);
        let text = (carry.clone() + &chunk).replace(&token, "[скрыто]");
        let tchars: Vec<char> = token.chars().collect();
        let keep = (1..=text.chars().count().min(tchars.len().saturating_sub(1)))
            .filter(|&n| text.ends_with(&tchars[..n].iter().collect::<String>()))
            .max()
            .unwrap_or(0);
        let total = text.chars().count();
        let cut: String = text.chars().take(total - keep).collect();
        save(&cut);
        carry = text.chars().skip(total - keep).collect();
    }
    let last = carry + &String::from_utf8_lossy(&raw_tail);
    save(&last.replace(&token, "[скрыто]"));
}

impl Supervisor {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Rec>> {
        self.records.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn entry(&self, app: &App, ident: &str) -> R<Value> {
        crate::code_apps::registry(webapps(app)?)
            .into_iter()
            .find(|r| r["id"] == ident)
            .ok_or_else(|| "Веб-приложение не найдено в реестре".to_string())
    }

    fn python(&self, row: &Value) -> PathBuf {
        let id = row["id"].as_str().unwrap_or("");
        self.runtime.join(id).join("venv").join(if cfg!(windows) {
            "Scripts/python.exe"
        } else {
            "bin/python"
        })
    }

    pub fn installed(&self, row: &Value) -> bool {
        if row["id"] == "gitea" {
            return crate::code_apps::gitea_downloaded();
        }
        if row.get("install").and_then(Value::as_str) != Some("jupyter-venv") {
            return true;
        }
        let py = self.python(row);
        let venv = py
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        if cfg!(windows) {
            return py.is_file() && venv.join("Lib/site-packages/jupyterlab").is_dir();
        }
        py.is_file()
            && std::fs::read_dir(venv.join("lib"))
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| {
                    e.file_name().to_string_lossy().starts_with("python")
                        && e.path().join("site-packages/jupyterlab").exists()
                })
    }

    fn new_rec(row: &Value, state: &str) -> Rec {
        Rec {
            id: row["id"].as_str().unwrap_or("").to_string(),
            row: row.clone(),
            state: state.into(),
            error: String::new(),
            log: Arc::new(Mutex::new(VecDeque::new())),
            child: None,
            token: token(),
            last: Instant::now(),
            active: 0,
        }
    }

    fn launch(&self, app: &App, rec: &mut Rec, argv: &[String]) -> R<()> {
        if blocked(app) || rec.state == "stopped" {
            return Err("Запуски остановлены выключателем безопасности".into());
        }
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .env_clear()
            .envs(crate::toolbox::clean_env_pub())
            .env("PYTHONIOENCODING", "utf-8")
            .env("JUPYTER_TOKEN", &rec.token)
            .env_remove("PYTHONPATH")
            .env_remove("PYTHONHOME")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .current_dir(self.runtime.join(&rec.id));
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
        let mut child = cmd.spawn().map_err(|e| format!("{:?}", e.kind()))?;
        let private = rec.row.get("private_output") == Some(&json!(true));
        // stdout и stderr — в один журнал (у Python stderr=STDOUT)
        let (log, tok) = (rec.log.clone(), rec.token.clone());
        if let Some(o) = child.stdout.take() {
            let (log, tok) = (log.clone(), tok.clone());
            let _ = std::thread::Builder::new()
                .name("webapp-pump".into())
                .spawn(move || pump(o, log, tok, private));
        }
        if let Some(e) = child.stderr.take() {
            let _ = std::thread::Builder::new()
                .name("webapp-pump".into())
                .spawn(move || pump(e, log, tok, private));
        }
        rec.child = Some(child);
        Ok(())
    }

    fn own_reserved_mb(&self, recs: &HashMap<String, Rec>) -> f64 {
        recs.values()
            .filter(|r| LIVE.contains(&r.state.as_str()))
            .map(|r| {
                let used = self.ram_bytes(r).unwrap_or(0) as f64;
                (r.row["ram_mb"].as_f64().unwrap_or(0.0) - used / 1_048_576.0).max(0.0)
            })
            .sum()
    }

    /// Резерв памяти веб-приложений без учёта радио (для расчёта бюджета радио без двойного счёта).
    pub fn webapps_reserved_mb(&self) -> f64 {
        self.own_reserved_mb(&self.lock())
    }

    fn reserved_mb(&self, recs: &HashMap<String, Rec>) -> f64 {
        // `MapsSupervisor._reserved_mb`: ещё не выделенная память идущей сборки карт
        self.own_reserved_mb(recs) + crate::radio::reserved_mb() + crate::maps_build::reserved_mb()
    }

    fn ram_bytes(&self, rec: &Rec) -> Option<u64> {
        let child = rec.child.as_ref()?;
        let mem: Vec<Option<u64>> = group_pids(child.id())
            .into_iter()
            .map(process_memory)
            .collect();
        if mem.is_empty() {
            return None;
        }
        Some(mem.into_iter().flatten().sum())
    }

    fn public(&self, rec: &Rec) -> Value {
        let out: String = rec
            .log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect();
        let n = out.chars().count();
        let out: String = out.chars().skip(n.saturating_sub(16000)).collect();
        json!({"id": rec.id, "state": rec.state, "error": rec.error, "output": out,
            "ram_bytes": self.ram_bytes(rec), "ram_mb": rec.row["ram_mb"], "active": rec.active})
    }

    fn owned(rec: &mut Rec) -> bool {
        let Some(child) = rec.child.as_mut() else {
            return false;
        };
        if !matches!(child.try_wait(), Ok(None)) {
            return false;
        }
        let port = rec.row["port"].as_u64().unwrap_or(0) as u16;
        let Ok(owners) = listener_pids(port) else {
            return false;
        };
        let group: HashSet<u32> = group_pids(child.id()).into_iter().collect();
        !owners.is_empty() && owners.is_subset(&group)
    }

    fn stop_rec(rec: &mut Rec) {
        if let Some(mut child) = rec.child.take() {
            kill_group(&mut child);
        }
        rec.state = "stopped".into();
    }

    pub fn status(&self, app: &App, ident: &str) -> SR<Value> {
        if let Some(r) = crate::code_apps::sup_pre(app, "status", ident)
            .or_else(|| crate::toolbox::vm::workshop::sup_call(app, "status", ident))
            .or_else(|| crate::radio::sup_call(app, "status", ident))
        {
            return r;
        }
        let row = self.entry(app, ident)?;
        let g = self.lock();
        let mut v = match g.get(ident) {
            Some(r) => self.public(r),
            None => json!({"id": ident, "state": "stopped"}),
        };
        v["installed"] = json!(self.installed(&row));
        Ok(v)
    }

    pub fn start(self: &Arc<Self>, app: &App, ident: &str) -> SR<Value> {
        if let Some(r) = crate::code_apps::sup_pre(app, "start", ident)
            .or_else(|| crate::toolbox::vm::workshop::sup_call(app, "start", ident))
            .or_else(|| crate::radio::sup_call(app, "start", ident))
        {
            return r;
        }
        let row = self.entry(app, ident)?;
        let mut g = self.lock();
        if let Some(old) = g.get_mut(ident) {
            if LIVE.contains(&old.state.as_str()) {
                old.last = Instant::now();
                return Ok(self.public(old));
            }
        }
        if blocked(app) {
            return Err("Запуски остановлены выключателем безопасности".into());
        }
        // `_RadioBudgetSupervisor._reserved_mb`: запас идущих рендера и распаковки графики — тоже
        let need = row["ram_mb"].as_f64().unwrap_or(0.0)
            + self.reserved_mb(&g)
            + crate::graphics_jobs::reserved_mb();
        crate::hub_net::budget_check(app, need.ceil() as u64).map_err(|e| SupErr(e, true, "BudgetError"))?;
        if !self.installed(&row) {
            return Err(
                "JupyterLab ещё не установлен. Нажмите «Установить в отдельное окружение».".into(),
            );
        }
        let port = row["port"].as_u64().unwrap_or(0) as u16;
        if !listener_pids(port)?.is_empty() {
            return Err(
                "Порт приложения занят. Чужой процесс не будет использован или остановлен.".into(),
            );
        }
        if let Some(old) = g.get_mut(ident) {
            Self::stop_rec(old);
        }
        let mut rec = Self::new_rec(&row, "starting");
        let folder = self.runtime.join(ident);
        let _ = std::fs::create_dir_all(folder.join("workspace"));
        let mut values: HashMap<&str, String> = HashMap::from([
            (
                "venv_python",
                self.python(&row).to_string_lossy().to_string(),
            ),
            ("port", port.to_string()),
            ("prefix", format!("/x/{ident}/")),
            (
                "workspace",
                folder.join("workspace").to_string_lossy().to_string(),
            ),
            ("home", crate::pc_apps::home().replace('\\', "/")),
            ("java", java()),
        ]);
        // `launch_values(row)`: подготовка доверенного приложения (Gitea) после всех ворот; Err — имя класса
        let prepared = crate::code_apps::launch_values(app, &row).map(|v| values.extend(v));
        let argv: R<Vec<String>> = row["argv"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|a| format_map(a, &values))
            .collect();
        let launched = prepared.and_then(|_| {
            argv.and_then(|argv| self.launch(app, &mut rec, &argv))
                .map_err(|_| "OSError")
        });
        if let Err(name) = launched {
            rec.state = "error".into();
            rec.error = format!("Не удалось запустить приложение: {name}");
            let err = rec.error.clone();
            g.insert(ident.into(), rec);
            audit(app, "webapp_error", ident);
            return Err(err.into());
        }
        let token = rec.token.clone();
        let public = self.public(&rec);
        g.insert(ident.into(), rec);
        drop(g);
        audit(app, "webapp_start", ident);
        let (me, id) = (self.clone(), ident.to_string());
        let _ = std::thread::Builder::new()
            .name("webapp-ready".into())
            .spawn(move || {
                if let Some(app) = crate::app::global() {
                    me.ready(&app, &id, &token);
                }
            });
        Ok(public)
    }

    /// `_ready`: приложение должно ответить 2xx на ready_path и слушать порт само.
    fn ready(&self, app: &App, ident: &str, token: &str) {
        let deadline = Instant::now() + Duration::from_secs(self.timeout.load(Ordering::SeqCst));
        while Instant::now() < deadline {
            let probe = {
                let mut g = self.lock();
                let Some(rec) = g.get_mut(ident).filter(|r| r.token == token) else {
                    return;
                };
                if rec.state != "starting" {
                    return;
                }
                if blocked(app) {
                    Self::stop_rec(rec);
                    return;
                }
                if rec
                    .child
                    .as_mut()
                    .is_some_and(|c| !matches!(c.try_wait(), Ok(None)))
                {
                    break;
                }
                Self::owned(rec).then(|| {
                    let prefix = if rec.row["prefix"] == json!(true) {
                        format!("/x/{ident}")
                    } else {
                        String::new()
                    };
                    (
                        rec.row["port"].as_u64().unwrap_or(0) as u16,
                        prefix + rec.row["ready_path"].as_str().unwrap_or("/"),
                    )
                })
            };
            if let Some((port, path)) = probe {
                if probe_ok(port, &path, token) {
                    let mut g = self.lock();
                    if let Some(rec) = g.get_mut(ident).filter(|r| r.token == token) {
                        if rec.state == "starting" && !blocked(app) {
                            rec.state = "ready".into();
                            rec.last = Instant::now();
                            drop(g);
                            audit(app, "webapp_ready", ident);
                            return;
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut g = self.lock();
        if let Some(rec) = g.get_mut(ident).filter(|r| r.token == token) {
            if rec.state == "starting" {
                Self::stop_rec(rec);
                rec.state = "error".into();
                rec.error =
                    "Приложение не прошло проверку готовности; дерево процессов остановлено."
                        .into();
                drop(g);
                audit(app, "webapp_error", ident);
            }
        }
    }

    pub fn stop(&self, app: &App, ident: &str) -> SR<Value> {
        if let Some(r) = crate::code_apps::sup_pre(app, "stop", ident)
            .or_else(|| crate::toolbox::vm::workshop::sup_call(app, "stop", ident))
            .or_else(|| crate::radio::sup_call(app, "stop", ident))
        {
            return r;
        }
        self.entry(app, ident)?;
        let mut g = self.lock();
        if let Some(rec) = g.get_mut(ident) {
            Self::stop_rec(rec);
            drop(g);
            audit(app, "webapp_stop", ident);
        }
        Ok(json!({"id": ident, "state": "stopped"}))
    }

    pub fn stop_all(&self, app: &App) {
        let mut stopped = vec![];
        {
            let mut g = self.lock();
            for rec in g.values_mut() {
                if LIVE.contains(&rec.state.as_str()) {
                    Self::stop_rec(rec);
                    stopped.push(rec.id.clone());
                }
            }
        }
        for id in stopped {
            audit(app, "webapp_stop", &id);
        }
        crate::radio::openwebrx_stop_all();
        crate::code_apps::on_stop_all();
        crate::toolbox::vm::workshop::on_halt(app);
    }

    pub fn install(self: &Arc<Self>, app: &App, ident: &str) -> SR<Value> {
        if let Some(r) = crate::code_apps::sup_pre(app, "install", ident)
            .or_else(|| crate::toolbox::vm::workshop::sup_call(app, "install", ident))
            .or_else(|| crate::radio::sup_call(app, "install", ident))
        {
            return r;
        }
        let row = self.entry(app, ident)?;
        if row.get("install").and_then(Value::as_str) != Some("jupyter-venv") {
            return Err("Установка этой записи не поддерживается".into());
        }
        let mut g = self.lock();
        if blocked(app) {
            return Err("Установка остановлена выключателем безопасности".into());
        }
        if g.get(ident)
            .is_some_and(|o| LIVE.contains(&o.state.as_str()))
        {
            return Err("Сначала остановите приложение или дождитесь установки".into());
        }
        // `_RadioBudgetSupervisor._reserved_mb`: запас идущих рендера и распаковки графики — тоже
        let need = row["ram_mb"].as_f64().unwrap_or(0.0)
            + self.reserved_mb(&g)
            + crate::graphics_jobs::reserved_mb();
        crate::hub_net::budget_check(app, need.ceil() as u64).map_err(|e| SupErr(e, true, "BudgetError"))?;
        let rec = Self::new_rec(&row, "installing");
        let token = rec.token.clone();
        let _ = std::fs::create_dir_all(self.runtime.join(ident));
        let public = self.public(&rec);
        g.insert(ident.into(), rec);
        drop(g);
        audit(app, "webapp_install", ident);
        let (me, id) = (self.clone(), ident.to_string());
        let _ = std::thread::Builder::new()
            .name("webapp-install".into())
            .spawn(move || {
                if let Some(app) = crate::app::global() {
                    me.do_install(&app, &id, &token, &row);
                }
            });
        Ok(public)
    }

    fn do_install(&self, app: &App, ident: &str, token: &str, row: &Value) {
        let py = self.python(row);
        let venv = py
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let system_py = if cfg!(windows) { "python" } else { "python3" };
        let commands = [
            vec![
                system_py.to_string(),
                "-m".into(),
                "venv".into(),
                venv.to_string_lossy().to_string(),
            ],
            vec![
                py.to_string_lossy().to_string(),
                "-m".into(),
                "pip".into(),
                "--isolated".into(),
                "install".into(),
                "--disable-pip-version-check".into(),
                "jupyterlab".into(),
            ],
        ];
        let fail = |me: &Self| {
            let mut g = me.lock();
            if let Some(rec) = g.get_mut(ident).filter(|r| r.token == token) {
                if rec.state == "installing" {
                    Self::stop_rec(rec);
                    rec.state = "error".into();
                    rec.error = "Установка не завершена. Проверьте журнал приложения.".into();
                    drop(g);
                    audit(app, "webapp_install_error", ident);
                }
            }
        };
        for argv in commands {
            {
                let mut g = self.lock();
                let Some(rec) = g.get_mut(ident).filter(|r| r.token == token) else {
                    return;
                };
                if self.launch(app, rec, &argv).is_err() {
                    drop(g);
                    return fail(self);
                }
            }
            let deadline = Instant::now() + Duration::from_secs(600);
            let code = loop {
                let mut g = self.lock();
                let Some(rec) = g.get_mut(ident).filter(|r| r.token == token) else {
                    return;
                };
                if rec.state != "installing" {
                    return;
                }
                match rec.child.as_mut().map(Child::try_wait) {
                    Some(Ok(Some(st))) => break st.code(),
                    Some(Ok(None)) if Instant::now() < deadline => {}
                    _ => break None,
                }
                drop(g);
                std::thread::sleep(Duration::from_millis(200));
            };
            let mut g = self.lock();
            let Some(rec) = g.get_mut(ident).filter(|r| r.token == token) else {
                return;
            };
            if rec.state != "installing" {
                return;
            }
            if let Some(mut c) = rec.child.take() {
                kill_group(&mut c);
            }
            if code != Some(0) || blocked(app) {
                drop(g);
                return fail(self);
            }
        }
        let mut g = self.lock();
        if let Some(rec) = g.get_mut(ident).filter(|r| r.token == token) {
            rec.state = "stopped".into();
            drop(g);
            audit(app, "webapp_install_done", ident);
        }
    }

    /// `lease(ident)`: приложение готово и владеет портом; пока аренда жива, простой не останавливает его.
    pub fn lease(self: &Arc<Self>, app: &App, ident: &str) -> SR<Lease> {
        if let Some(r) = crate::toolbox::vm::workshop::sup_lease(self, app, ident)
            .or_else(|| crate::radio::sup_lease(self, app, ident))
            .or_else(|| crate::code_apps::sup_lease(self, app, ident))
        {
            return r;
        }
        let mut g = self.lock();
        let rec = g.get_mut(ident);
        let ok = !blocked(app) && rec.is_some_and(|r| r.state == "ready" && Self::owned(r));
        if !ok {
            return Err(
                "Приложение не готово. Откройте его кнопкой во вкладке «Программы и приложения»."
                    .into(),
            );
        }
        let rec = g.get_mut(ident).unwrap();
        rec.active += 1;
        rec.last = Instant::now();
        Ok(Lease {
            sup: self.clone(),
            id: ident.into(),
            token: rec.token.clone(),
            row: rec.row.clone(),
            external: false,
        })
    }

    /// Запись ещё та же, готова и владеет портом (`manager._owned(rec)` после ответа приложения).
    pub fn still_owned(&self, ident: &str, token: &str) -> bool {
        if let Some(owned) = crate::toolbox::vm::workshop::sup_owned(ident) {
            return owned;
        }
        let mut g = self.lock();
        g.get_mut(ident)
            .filter(|r| r.token == token)
            .is_some_and(|r| r.state == "ready" && Self::owned(r))
    }

    /// Состояние записи с тем же токеном — «ready» (для потоковой передачи и туннеля).
    pub fn is_ready(&self, ident: &str, token: &str) -> bool {
        if ident == "workshop" {
            return crate::toolbox::vm::workshop::existing().is_some_and(|w| w.rec_ready());
        }
        if ident == "openwebrx" {
            return crate::radio::openwebrx_rec_ready();
        }
        if ident == "code" {
            return crate::code_apps::code_rec_ready();
        }
        self.lock()
            .get(ident)
            .is_some_and(|r| r.token == token && r.state == "ready")
    }

    fn watch(&self, app: &App) {
        let idle = crate::toolbox::budget_settings(app)
            .get("idle_s")
            .and_then(Value::as_f64)
            .unwrap_or(900.0);
        let halted = blocked(app);
        let mut auto = vec![];
        {
            let mut g = self.lock();
            for rec in g.values_mut() {
                if !LIVE.contains(&rec.state.as_str()) {
                    continue;
                }
                if halted
                    || (rec.state == "ready"
                        && rec.active == 0
                        && rec.last.elapsed().as_secs_f64() > idle)
                {
                    Self::stop_rec(rec);
                    auto.push(rec.id.clone());
                } else if rec.state == "ready"
                    && rec
                        .child
                        .as_mut()
                        .is_some_and(|c| !matches!(c.try_wait(), Ok(None)))
                {
                    Self::stop_rec(rec);
                    rec.state = "error".into();
                    rec.error = "Приложение завершилось; дочерние процессы остановлены.".into();
                }
            }
        }
        for id in auto {
            audit(app, "webapp_auto_stop", &id);
        }
    }

    pub fn runtime(&self) -> &Path {
        &self.runtime
    }

    pub fn base(&self) -> &Path {
        &self.base
    }
}

/// Аренда приложения на время запроса шлюза.
pub struct Lease {
    sup: Arc<Supervisor>,
    pub id: String,
    pub token: String,
    pub row: Value,
    external: bool,
}

impl Lease {
    /// Аренда внешнего адаптера (мастерская, OpenWebRX+): освобождается через `workshop::sup_release`.
    pub fn external(sup: Arc<Supervisor>, id: &str, token: String, row: Value) -> Lease {
        Lease {
            sup,
            id: id.into(),
            token,
            row,
            external: true,
        }
    }

    pub fn still_owned(&self) -> bool {
        self.sup.still_owned(&self.id, &self.token)
    }

    pub fn ready(&self) -> bool {
        self.sup.is_ready(&self.id, &self.token)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.external {
            crate::toolbox::vm::workshop::sup_release(&self.id);
            return;
        }
        let mut g = self.sup.lock();
        if let Some(rec) = g.get_mut(&self.id).filter(|r| r.token == self.token) {
            rec.active -= 1;
            rec.last = Instant::now();
        }
    }
}

/// `str.format_map` для аргументов записи: `{имя}` из известных значений, неизвестное имя — ошибка.
fn format_map(s: &str, values: &HashMap<&str, String>) -> R<String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let c = rest.as_bytes()[i];
        let after = &rest[i + 1..];
        if after.starts_with(c as char) {
            out.push(c as char);
            rest = &after[1..];
            continue;
        }
        if c == b'}' {
            return Err("Single '}' encountered in format string".into());
        }
        let end = after.find('}').ok_or("expected '}' before end of string")?;
        let key = &after[..end];
        out.push_str(values.get(key).ok_or_else(|| format!("KeyError: {key}"))?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn probe_ok(port: u16, path: &str, token: &str) -> bool {
    use std::io::Write;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: token {token}\r\nConnection: close\r\n\r\n"
    );
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut head = [0u8; 12];
    if s.read_exact(&mut head).is_err() {
        return false;
    }
    let line = String::from_utf8_lossy(&head);
    line.starts_with("HTTP/1.")
        && line
            .get(9..12)
            .and_then(|c| c.parse::<u16>().ok())
            .is_some_and(|c| (200..300).contains(&c))
}

/// `{java}` в реестре: JAVA_HOME, новейший Microsoft OpenJDK, иначе `java` из PATH.
fn java() -> String {
    let exe = if cfg!(windows) { "java.exe" } else { "java" };
    let version = |dir: &Path| -> Vec<u32> {
        let name = dir.file_name().unwrap_or_default().to_string_lossy().to_string();
        name.split(|c: char| !c.is_ascii_digit()).filter_map(|x| x.parse().ok()).collect()
    };
    let env = std::env::var_os("JAVA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut found: Vec<PathBuf> = std::env::var_os("ProgramFiles")
        .and_then(|p| std::fs::read_dir(Path::new(&p).join("Microsoft")).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("jdk-"))
        .map(|e| e.path())
        .collect();
    found.sort_by_key(|p| version(p));
    env.into_iter()
        .chain(found.into_iter().rev())
        .map(|dir| dir.join("bin").join(exe))
        .find(|p| p.is_file())
        .map_or_else(|| "java".into(), |p| p.to_string_lossy().replace('\\', "/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_and_format() {
        let rows = webapps_in(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../registry/webapps"),
        )
        .unwrap();
        let ids: Vec<&str> = rows.iter().filter_map(|r| r["id"].as_str()).collect();
        assert!(ids.contains(&"jupyterlab") && ids.contains(&"gitea"));
        assert!(rows
            .iter()
            .all(|r| r["kind"] == "webapp" && r["role"] == "super_admin"));
        let v = HashMap::from([("port", "8897".to_string())]);
        assert_eq!(format_map("--port={port}", &v).unwrap(), "--port=8897");
        assert_eq!(format_map("{{x}}", &v).unwrap(), "{x}");
        assert!(format_map("{nope}", &v).is_err());
    }

    #[test]
    fn pump_redacts_split_token() {
        let log = Arc::new(Mutex::new(VecDeque::new()));
        let data = b"start SECRETTOKEN end".to_vec();
        struct Slow(Vec<u8>, usize);
        impl Read for Slow {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                let n = 3.min(self.0.len() - self.1).min(b.len());
                b[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
                self.1 += n;
                Ok(n)
            }
        }
        pump(Slow(data, 0), log.clone(), "SECRETTOKEN".into(), false);
        let all: String = log.lock().unwrap().iter().cloned().collect();
        assert_eq!(all, "start [скрыто] end");
    }
}

#[cfg(all(test, unix))]
mod kill_probe {
    #[test]
    fn toolbox_kill_tree_kills_group() {
        use std::os::unix::process::CommandExt;
        let mut c = std::process::Command::new("sh");
        c.args(["-c", "sleep 60 & echo $!; wait"])
            .stdout(std::process::Stdio::piped())
            .process_group(0);
        let mut child = c.spawn().unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.stdout.take().unwrap()),
            &mut line,
        )
        .unwrap();
        let inner: u32 = line.trim().parse().unwrap();
        crate::toolbox::kill_tree(child.id());
        let _ = child.wait();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let st = std::fs::read_to_string(format!("/proc/{inner}/stat")).unwrap_or_default();
        eprintln!("inner stat: {st}");
        assert!(st.is_empty() || st.contains(") Z"), "{st}");
    }
}
