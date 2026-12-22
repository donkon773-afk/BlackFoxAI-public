//! Телеметрия узлов (hub_parts/14_telemetry.py `NodeTelemetry`, `agent_autoupdate_once`, `agent_autoupdate_loop`;
//! 17_http.py GET `/api/telemetry`, `/api/node/models`, `/api/node/recommend`; 18_post_handlers.py `r_node_probe`;
//! 09_recommend.py `recommend_node` с подбором моделей; 19_auth_security.py `node_halt_sync`).
//!
//! Фоновый цикл опрашивает агентов узлов (`GET /telemetry` с подписью v1, как в Python), чистит их показания
//! (`tel_clean`: строки без знаков разметки, обрезка глубины и длины), ведёт историю, замер скорости канала,
//! автоудержание от сна и сверку kill-switch с узлом. Машина самого хаба (узел «local»): на Windows замеры и
//! сведения даёт bf-agent внутри хаба (`local_agent::host_telemetry`, `host_sysinfo`: ЦП, ОЗУ, видеокарты NVIDIA,
//! диски, LM Studio); на других системах — упрощённо по /proc (имя, платформа, загрузка ЦП и ОЗУ, сеть, диски),
//! без GPU. Глубоких датчиков хаба Rust-хаб не собирает.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Map, Value};
use sha2::Digest;

use crate::api::{Ctx, Handler};
use crate::app::{is_admin_role, App};
use crate::exec::DangerCtx;
use crate::http::Resp;
use crate::nodes::resolve_telemetry;
use crate::util::{now, now_iso, truthy};

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/node/probe" => r_node_probe,
        _ => return None,
    })
}

pub fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    Some(match path {
        "/api/telemetry" => get_telemetry,
        "/api/node/models" => get_node_models,
        "/api/node/recommend" => get_node_recommend,
        _ => return None,
    })
}

const KEEP_RECHECK_S: f64 = 300.0;
const KEEP_RETRY_S: f64 = 60.0;
const KEEP_UNSUPPORTED_S: f64 = 3600.0;
const HIST_KEYS: [&str; 7] = ["cpu", "ram", "gpu", "vram", "lat", "llm_lat", "mbps"];
const AGENT_UPDATE_SETTLE_S: f64 = 300.0;

#[derive(Default)]
struct Keep {
    next: f64,
    active: Value,
    error: String,
    managed: bool,
}

struct Hist {
    cap: usize,
    series: Vec<VecDeque<Value>>,
}

impl Hist {
    fn new(cap: usize) -> Self {
        Hist {
            cap,
            series: HIST_KEYS.iter().map(|_| VecDeque::new()).collect(),
        }
    }
    fn push(&mut self, k: &str, v: Value) {
        let i = HIST_KEYS.iter().position(|x| *x == k).unwrap_or(0);
        let s = &mut self.series[i];
        s.push_back(v);
        while s.len() > self.cap {
            s.pop_front();
        }
    }
    fn view(&self) -> Value {
        let mut m = Map::new();
        for (i, k) in HIST_KEYS.iter().enumerate() {
            m.insert(
                (*k).into(),
                Value::Array(self.series[i].iter().cloned().collect()),
            );
        }
        Value::Object(m)
    }
}

#[derive(Default)]
struct State {
    data: Map<String, Value>,
    hist: HashMap<String, Hist>,
    last_speed: HashMap<String, Map<String, Value>>,
    last_llm_ping: HashMap<String, f64>,
    host_cpu: VecDeque<Value>,
    host_ram: VecDeque<Value>,
    release_build: String,
    release_dirty: bool,
    /// Сборка bf-agent.exe рядом с bf-hub.exe (пусто — файла нет).
    exe_build: String,
    keep: HashMap<String, Keep>,
    keep_busy: HashSet<String>,
    poll_errors: HashMap<String, f64>,
    host: Value,
    halt_sent: HashMap<String, (bool, f64)>,
}

fn st() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(Default::default)
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    st().lock().unwrap_or_else(|e| e.into_inner())
}

pub fn agent_version() -> Value {
    static V: OnceLock<Value> = OnceLock::new();
    V.get_or_init(|| {
        let v: Value = serde_json::from_str(include_str!("../../../defaults/enroll.json"))
            .unwrap_or(Value::Null);
        v["value"]["agent_version"].clone()
    })
    .clone()
}

// ---- очистка показаний агента (NS2-4) ---------------------------------------------------------------------------

const TEL_TEXT_MAX: usize = 200;
const TEL_ITEMS_MAX: usize = 128;
const TEL_DEPTH_MAX: usize = 6;

fn no_markup(s: &str, n: usize) -> String {
    s.chars()
        .filter(|c| !"<>&\"'`".contains(*c))
        .take(n)
        .collect()
}

/// `tel_clean`: числа остаются числами, строки обрезаются и теряют <>&"'`, лишняя глубина и хвосты отбрасываются.
pub fn tel_clean(v: &Value, depth: usize) -> Value {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => v.clone(),
        Value::String(s) => Value::String(no_markup(s, TEL_TEXT_MAX)),
        _ if depth >= TEL_DEPTH_MAX => Value::Null,
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, x) in m.iter().take(TEL_ITEMS_MAX) {
                out.insert(no_markup(k, 64), tel_clean(x, depth + 1));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(
            a.iter()
                .take(TEL_ITEMS_MAX)
                .map(|x| tel_clean(x, depth + 1))
                .collect(),
        ),
    }
}

/// `tel_version`: короткая строка из букв, цифр и . _ + -.
fn tel_version(v: Option<&Value>) -> String {
    match v {
        Some(x @ (Value::String(_) | Value::Number(_))) => crate::util::py_str(x)
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || "._+-".contains(*c))
            .take(32)
            .collect(),
        _ => String::new(),
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn num(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(0.0)
}

/// `filter_sensors`: датчики хоста только с GPU этого узла.
fn filter_sensors(sensors: &Value, gpu_match: &str) -> Value {
    let Some(m) = sensors.as_object().filter(|m| !m.is_empty()) else {
        return json!({});
    };
    let mut out = m.clone();
    if !gpu_match.is_empty() {
        let kept: Vec<Value> = out
            .get("gpus")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter(|g| {
                        g.get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(gpu_match)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if !kept.is_empty() {
            let gw = round1(kept.iter().map(|g| num(g.get("power_w"))).sum());
            let mut p = out
                .get("power")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            p.insert(
                "gpu_w".into(),
                if gw == 0.0 { Value::Null } else { json!(gw) },
            );
            let total =
                num(p.get("cpu_w")) + gw + num(p.get("ram_w_est")) + num(p.get("platform_w_est"));
            p.insert("total_w_est".into(), json!(round1(total)));
            p.insert("shared_host".into(), json!(true));
            out.insert("gpus".into(), Value::Array(kept));
            out.insert("power".into(), Value::Object(p));
        }
    }
    Value::Object(out)
}

// ---- машина хаба (узел «local») ---------------------------------------------------------------------------------

fn cpu_times() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
    let v: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|x| x.parse().ok())
        .collect();
    if v.len() < 4 {
        return None;
    }
    let idle = v[3] + v.get(4).copied().unwrap_or(0);
    Some((v.iter().sum(), idle))
}

fn host_ram() -> Value {
    let Ok(text) = std::fs::read_to_string("/proc/meminfo") else {
        return Value::Null;
    };
    let kb = |name: &str| -> Option<f64> {
        text.lines()
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse().ok())
    };
    match (kb("MemTotal:"), kb("MemAvailable:")) {
        (Some(t), Some(a)) if t > 0.0 => {
            let gb = 1024.0 * 1024.0;
            json!({"percent": round1((t - a) / t * 100.0), "used_gb": round1((t - a) / gb), "total_gb": round1(t / gb)})
        }
        _ => Value::Null,
    }
}

fn platform() -> String {
    let os = match std::env::consts::OS {
        "linux" => "Linux",
        "windows" => "Windows",
        "macos" => "Darwin",
        o => o,
    };
    let rel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    format!("{os} {rel} ({})", std::env::consts::ARCH)
}

/// Показания машины хаба (`agentlib.telemetry.get()` в упрощённом виде).
fn sample_host(app: &App, prev: &mut Option<(u64, u64)>) -> Value {
    // Windows: /proc нет — замер даёт bf-agent, вшитый в хаб (ЦП с именем и ядрами, ОЗУ, видеокарты)
    if let Some(t) = crate::local_agent::host_telemetry(app).filter(|t| t["cpu"].is_object()) {
        let disk_io = match &t["disk_io"] {
            Value::Object(m) if !m.is_empty() => t["disk_io"].clone(),
            _ => Value::Null,
        };
        return json!({"hostname": app.hostname, "platform": t["platform"], "cpu": t["cpu"], "ram": t["ram"],
            "gpus": if t["gpus"].is_array() { t["gpus"].clone() } else { json!([]) }, "disk_io": disk_io});
    }
    let cur = cpu_times();
    let cpu = match (cur, *prev) {
        (Some((t1, i1)), Some((t0, i0))) if t1 > t0 => {
            let busy = (t1 - t0).saturating_sub(i1.saturating_sub(i0));
            json!({"percent": round1(busy as f64 / (t1 - t0) as f64 * 100.0), "name": ""})
        }
        (Some(_), _) => json!({"percent": 0, "name": ""}),
        _ => Value::Null,
    };
    *prev = cur;
    json!({"hostname": app.hostname, "platform": platform(), "cpu": cpu, "ram": host_ram(), "gpus": []})
}

/// Видеокарты машины хаба для узла: все или только с `gpu_match` в имени (несколько узлов на одной машине).
fn host_gpus(host: &Value, gpu_match: &str) -> Value {
    let all = host.get("gpus").and_then(Value::as_array);
    Value::Array(
        all.into_iter()
            .flatten()
            .filter(|g| {
                gpu_match.is_empty()
                    || g.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(gpu_match)
            })
            .cloned()
            .collect(),
    )
}

/// `agentlib.cpu_brand()`: имя процессора из /proc/cpuinfo (на других ОС — архитектура).
fn cpu_brand() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|t| {
            t.lines()
                .find(|l| l.to_lowercase().starts_with("model name"))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| v.trim().to_string())
        })
        .unwrap_or_else(|| std::env::consts::ARCH.to_string())
}

fn uptime_s() -> i64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|t| t.split_whitespace().next()?.parse::<f64>().ok())
        .map(|v| v as i64)
        .unwrap_or(0)
}

/// `agentlib.default_gateway()`: шлюз по умолчанию из /proc/net/route (Linux), без запуска `ip route`.
fn default_gateway() -> String {
    let Ok(t) = std::fs::read_to_string("/proc/net/route") else {
        return String::new();
    };
    for line in t.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() > 2 && f[1] == "00000000" {
            if let Ok(g) = u32::from_str_radix(f[2], 16) {
                return std::net::Ipv4Addr::from(g.to_le_bytes()).to_string();
            }
        }
    }
    String::new()
}

/// `agentlib.disks()`: место на диске данных хаба и на корне — через `df -kP` (Unix); на Windows пусто.
fn host_disks(app: &App) -> Value {
    let mut out = Vec::new();
    if cfg!(windows) {
        return json!(out);
    }
    let mut seen = HashSet::new();
    for p in [app.data_dir.to_string_lossy().to_string(), "/".to_string()] {
        let mut c = std::process::Command::new("df");
        c.args(["-kP", &p]);
        let Some(o) = crate::net::run_timeout(c, Duration::from_secs(5)) else {
            continue;
        };
        let text = String::from_utf8_lossy(&o.stdout).to_string();
        let Some(line) = text.lines().nth(1) else {
            continue;
        };
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(total), Some(free)) = (
            f.get(1).and_then(|v| v.parse::<f64>().ok()),
            f.get(3).and_then(|v| v.parse::<f64>().ok()),
        ) else {
            continue;
        };
        if !seen.insert((total as u64, free as u64)) {
            continue;
        }
        let gb = 1024.0 * 1024.0;
        out.push(
            json!({"path": p, "total_gb": round1(total / gb), "free_gb": round1(free / gb),
            "used_percent": round1((total - free) / total.max(1.0) * 100.0)}),
        );
    }
    json!(out)
}

/// `agentlib.sysinfo(light)` для машины самого хаба (узел с телеметрией «local»). Собирается то, что видно без
/// сторонних библиотек: /proc (Linux), `df`, тейлнет. Не собираются (честно пустые): GPU и датчики хаба,
/// USB-приёмники, публичный IP (Python спрашивает его у сторонних сервисов — Rust-хаб туда не ходит), LM Studio
/// и процессы llama на машине хаба.
pub fn host_sysinfo(app: &App, light: bool) -> Value {
    // Windows: полные сведения (диски, LM Studio, процессы llama, видеокарты) собирает bf-agent внутри хаба
    if let Some(mut info) = crate::local_agent::host_sysinfo(app, light) {
        info["hostname"] = json!(app.hostname);
        return info;
    }
    let host = lock().host.clone();
    let ram = host
        .get("ram")
        .filter(|r| r.is_object())
        .cloned()
        .unwrap_or_else(host_ram);
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    let os_detail = platform();
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let ips: Vec<String> = crate::nodes::local_ips().into_iter().collect();
    let mut info = json!({
        "version": agent_version(), "hostname": app.hostname, "platform": platform(), "os_detail": os_detail,
        "user": user, "python": null, "cpu": {"name": cpu_brand(), "cores": cores},
        "ram": ram, "gpus": [], "uptime_s": uptime_s(), "ts": now(), "sensors": {},
        "sdr": {"known": false, "receivers": [], "note": "USB-приёмники машины хаба Rust-хаб не опрашивает"},
        "network": {"local_ips": ips, "gateway": default_gateway(), "wifi_ssid": "", "public_ip": "",
            "tailscale": crate::net::tailscale_cached()},
    });
    if light {
        return info;
    }
    info["disks"] = host_disks(app);
    info["lms"] = json!({"path": null, "models_dir": "", "models_dir_exists": false, "models": [], "loaded": [],
        "error": "LM Studio на машине хаба Rust-хаб не опрашивает — поставьте агент узла"});
    info["processes"] = json!([]);
    info["downloads"] = json!([]);
    info
}

// ---- цикл опроса ------------------------------------------------------------------------------------------------

static STARTED: OnceLock<()> = OnceLock::new();

/// Фоновые потоки телеметрии и авто-обновления агентов (hub_server.py: `node_telemetry.run`, `agent_autoupdate_loop`).
pub fn start(app: Arc<App>) {
    if STARTED.set(()).is_err() {
        return;
    }
    let a = app.clone();
    let _ = std::thread::Builder::new()
        .name("telemetry".into())
        .spawn(move || run(&a));
    let _ = std::thread::Builder::new()
        .name("agent-autoupdate".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(20));
            loop {
                let _ = agent_autoupdate_once(&app);
                let iv = crate::util::as_int(
                    app.settings()
                        .pointer("/telemetry/agent_auto_update_interval_s"),
                )
                .unwrap_or(120)
                .max(30);
                std::thread::sleep(Duration::from_secs(iv as u64));
            }
        });
}

fn note_poll_error(where_: &str, e: &str) {
    let mut s = lock();
    let t = now();
    if t - s.poll_errors.get(where_).copied().unwrap_or(0.0) >= 60.0 {
        s.poll_errors.insert(where_.into(), t);
        println!(
            "[!] телеметрия ({}): {}",
            crate::config::ascii(where_),
            crate::util::clip(e, 200)
        );
    }
}

fn refresh_release(app: &App) {
    let rel = crate::nodes_life::agent_release(app);
    let build = if rel.data.is_empty() {
        String::new()
    } else {
        hex::encode(sha2::Sha256::digest(&rel.data))[..12].to_string()
    };
    let exe_build = crate::release::agent_exe_build(app);
    let mut s = lock();
    s.release_build = build;
    s.release_dirty = rel.dirty;
    s.exe_build = exe_build;
}

/// Сбой одного узла или круга не должен останавливать опрос: паника в потоке `thread::scope` иначе роняет весь цикл,
/// и телеметрия всех узлов застывает до перезапуска хаба (`_poll_node_safe`).
fn guarded<T>(where_: &str, f: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => Some(v),
        Err(e) => {
            let why = e
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| e.downcast_ref::<&str>().copied())
                .unwrap_or("внутренний сбой");
            note_poll_error(where_, why);
            None
        }
    }
}

fn run(app: &App) {
    let mut prev = None;
    let mut last_release = 0.0;
    loop {
        let pause =
            guarded("цикл", || poll_round(app, &mut prev, &mut last_release)).unwrap_or(1.5);
        std::thread::sleep(Duration::from_secs_f64(if pause.is_finite() {
            pause.clamp(0.5, 3600.0)
        } else {
            1.5
        }));
    }
}

fn poll_round(app: &App, prev: &mut Option<(u64, u64)>, last_release: &mut f64) -> f64 {
    let ts = app
        .settings()
        .get("telemetry")
        .cloned()
        .unwrap_or(json!({}));
    let host = sample_host(app, prev);
    {
        let mut s = lock();
        if let Some(p) = host.pointer("/cpu/percent").cloned() {
            s.host_cpu.push_back(p);
            let r = host.pointer("/ram/percent").cloned().unwrap_or(json!(0));
            s.host_ram.push_back(r);
            while s.host_cpu.len() > 120 {
                s.host_cpu.pop_front();
            }
            while s.host_ram.len() > 120 {
                s.host_ram.pop_front();
            }
        }
        s.host = host.clone();
    }
    if now() - *last_release >= 30.0 {
        *last_release = now();
        refresh_release(app);
    }
    let keys: Vec<String> = app.cfg().nodes.keys().cloned().collect();
    std::thread::scope(|sc| {
        for k in &keys {
            let (host, ts) = (&host, &ts);
            let _ = std::thread::Builder::new()
                .name("telemetry-node".into())
                .spawn_scoped(sc, move || {
                    guarded(&crate::util::clip(k, 64), || poll_node(app, k, host, ts))
                });
        }
    });
    ts.get("interval_s")
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .unwrap_or(1.5)
}

fn ts_f(ts: &Value, k: &str, d: f64) -> f64 {
    ts.get(k)
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .unwrap_or(d)
}

fn poll_node(app: &App, key: &str, host: &Value, ts: &Value) {
    let (cfg, settings) = {
        let c = app.cfg();
        match c.nodes.get(key) {
            Some(n) => (n.clone(), c.settings.clone()),
            None => return,
        }
    };
    let tel = resolve_telemetry(&cfg, &settings);
    let ttype = tel.get("type").and_then(Value::as_str).unwrap_or("none");
    let t = now();
    let hist_len = crate::util::as_int(settings.pointer("/telemetry/history_len"))
        .unwrap_or(60)
        .max(0) as usize;
    let mut entry = json!({"node_key": key, "source": ttype, "online": false, "updated_at": now_iso(), "cpu": null,
        "ram": null, "gpus": [], "net": {}, "error": ""});
    let ping_due = {
        let mut s = lock();
        let due = t - s.last_llm_ping.get(key).copied().unwrap_or(0.0)
            > ts_f(ts, "llm_ping_interval_s", 10.0);
        if due {
            s.last_llm_ping.insert(key.into(), t);
        }
        due
    };
    let mut llm_lat = None;
    if ping_due {
        let r = crate::nodes_api::ping_node(app, key);
        if r.get("status").and_then(Value::as_str) == Some("online") {
            llm_lat = r.get("latency_ms").cloned();
        }
    }
    let cfg = app.cfg().nodes.get(key).cloned().unwrap_or(cfg);
    {
        let net = entry["net"].as_object_mut().unwrap();
        net.insert(
            "llm_status".into(),
            cfg.get("status").cloned().unwrap_or(json!("unknown")),
        );
        net.insert(
            "llm_latency_ms".into(),
            cfg.get("latency_ms").cloned().unwrap_or(json!(0)),
        );
        net.insert(
            "llm_error".into(),
            cfg.get("last_error").cloned().unwrap_or(json!("")),
        );
    }
    let mut agent_lat = None;
    if ttype == "local" {
        let gm = crate::util::str_or_empty(tel.get("gpu_match")).to_lowercase();
        entry["online"] = json!(true);
        entry["hostname"] = host.get("hostname").cloned().unwrap_or(Value::Null);
        entry["platform"] = host.get("platform").cloned().unwrap_or(Value::Null);
        entry["cpu"] = host.get("cpu").cloned().unwrap_or(Value::Null);
        entry["ram"] = host
            .get("ram")
            .filter(|r| r.is_object())
            .cloned()
            .unwrap_or(json!({}));
        entry["disk_io"] = host.get("disk_io").cloned().unwrap_or(Value::Null);
        entry["agent_version"] = agent_version();
        entry["agent_build"] = json!(lock().release_build.clone());
        entry["gpus"] = host_gpus(host, &gm);
        entry["sensors"] = filter_sensors(&json!({}), &gm);
        let net = entry["net"].as_object_mut().unwrap();
        net.insert("agent_latency_ms".into(), json!(0));
        net.insert("down_mbps".into(), Value::Null);
        net.insert("local".into(), json!(true));
    } else if ttype == "agent" && truthy(tel.get("url")) {
        let base = crate::util::str_or_empty(tel.get("url")).to_string();
        let t0 = std::time::Instant::now();
        let headers = crate::outbound::agent_headers(app, "GET", "/telemetry", b"");
        let mut h2 = vec![("User-Agent".to_string(), "BlackFoxHub/3".to_string())];
        h2.extend(headers);
        match crate::outbound::get_json(app, &format!("{base}/telemetry"), 2.5, h2) {
            Ok(agent) if agent.is_object() => {
                let lat = std::cmp::max(1, t0.elapsed().as_millis() as i64);
                let bld = crate::util::str_or_empty(agent.get("build")).to_string();
                let shown = |k: &str| {
                    let v = tel_clean(agent.get(k).unwrap_or(&Value::Null), 0);
                    if v.is_object() {
                        v
                    } else {
                        Value::Null
                    }
                };
                let gpus = match tel_clean(agent.get("gpus").unwrap_or(&Value::Null), 0) {
                    Value::Array(a) => a.into_iter().filter(Value::is_object).collect(),
                    _ => vec![],
                };
                let kind = crate::util::str_or_empty(agent.get("agent")).to_string();
                let release_build =
                    if crate::release::Kind::of_agent(&kind) == crate::release::Kind::Agent {
                        lock().exe_build.clone()
                    } else {
                        lock().release_build.clone()
                    };
                let gm = crate::util::str_or_empty(tel.get("gpu_match")).to_lowercase();
                entry["online"] = json!(true);
                entry["hostname"] = agent.get("hostname").cloned().unwrap_or(Value::Null);
                entry["platform"] = agent.get("platform").cloned().unwrap_or(Value::Null);
                entry["cpu"] = shown("cpu");
                entry["ram"] = shown("ram");
                entry["gpus"] = Value::Array(gpus);
                entry["disk_io"] = tel_clean(agent.get("disk_io").unwrap_or(&Value::Null), 0);
                entry["agent_version"] = json!(tel_version(agent.get("version")));
                entry["agent_build"] = agent.get("build").cloned().unwrap_or(json!(""));
                entry["agent_kind"] = json!(kind);
                entry["agent_upgrade_available"] =
                    json!(!bld.is_empty() && !release_build.is_empty() && bld != release_build);
                entry["sensors"] =
                    filter_sensors(agent.get("sensors").unwrap_or(&Value::Null), &gm);
                entry["net"]["agent_latency_ms"] = json!(lat);
                entry["halted"] = json!(truthy(agent.pointer("/halt/active")));
                node_halt_sync(app, key, agent.get("halt"));
                agent_lat = Some(lat);
                let st_int = ts_f(ts, "speedtest_interval_s", 30.0);
                let due = {
                    let mut s = lock();
                    let last = s
                        .last_speed
                        .get(key)
                        .and_then(|m| m.get("ts"))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    let due = st_int > 0.0 && t - last > st_int;
                    if due {
                        s.last_speed
                            .entry(key.into())
                            .or_default()
                            .insert("ts".into(), json!(t));
                    }
                    due
                };
                if due {
                    let nbytes = ts_f(ts, "speedtest_bytes", 2_000_000.0).max(0.0) as usize;
                    let (k, b) = (key.to_string(), base.clone());
                    crate::app::spawn_bg("speedtest", move |app| speedtest(app, &k, &b, nbytes));
                }
            }
            Ok(_) => {
                entry["error"] = json!(format!(
                    "агент недоступен ({base}): ответ агента — не объект"
                ));
                entry["net"]["agent_latency_ms"] = Value::Null;
            }
            Err(e) => {
                entry["error"] = json!(format!(
                    "агент недоступен ({base}): {}",
                    e.chars().take(100).collect::<String>()
                ));
                entry["net"]["agent_latency_ms"] = Value::Null;
            }
        }
        let sp = lock().last_speed.get(key).cloned().unwrap_or_default();
        let net = entry["net"].as_object_mut().unwrap();
        for (k, sk) in [
            ("down_mbps", "down_mbps"),
            ("up_mbps", "up_mbps"),
            ("speed_ts", "done_ts"),
        ] {
            net.insert(k.into(), sp.get(sk).cloned().unwrap_or(Value::Null));
        }
        net.insert("agent_url".into(), json!(base));
    } else {
        entry["error"] = json!("телеметрия отключена для узла");
    }
    if truthy(entry.get("online")) {
        keep_awake_tick(app, key, &cfg);
    } else {
        let mut s = lock();
        if let Some(k) = s.keep.get_mut(key) {
            k.next = 0.0;
            k.active = Value::Null;
        }
    }
    let mut s = lock();
    if let Some(k) = s.keep.get(key) {
        if truthy(cfg.get("keep_awake")) || k.managed {
            entry["keep_awake"] = json!({"wanted": truthy(cfg.get("keep_awake")), "active": k.active, "error": k.error});
        }
    }
    let h = s
        .hist
        .entry(key.to_string())
        .or_insert_with(|| Hist::new(hist_len));
    if h.cap != hist_len {
        *h = Hist::new(hist_len);
    }
    if let Some(l) = llm_lat {
        h.push("llm_lat", l);
    }
    if let Some(l) = agent_lat {
        h.push("lat", json!(l));
    }
    let pct = |v: &Value, k: &str| -> Value {
        match v.get(k) {
            Some(x) if truthy(Some(x)) => x.clone(),
            _ => json!(0),
        }
    };
    if truthy(entry.get("cpu")) {
        h.push("cpu", pct(&entry["cpu"], "percent"));
    }
    if truthy(entry.get("ram")) {
        h.push("ram", pct(&entry["ram"], "percent"));
    }
    if let Some(g) = entry["gpus"].as_array().filter(|a| !a.is_empty()) {
        let mx = |k: &str| {
            g.iter()
                .map(|x| pct(x, k))
                .max_by(|a, b| {
                    a.as_f64()
                        .unwrap_or(0.0)
                        .partial_cmp(&b.as_f64().unwrap_or(0.0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .unwrap_or(json!(0))
        };
        let (u, m) = (mx("util_percent"), mx("mem_percent"));
        h.push("gpu", u);
        h.push("vram", m);
    }
    entry["history"] = h.view();
    s.data.insert(key.to_string(), entry);
}

fn speedtest(app: &App, key: &str, base: &str, nbytes: usize) {
    let t0 = std::time::Instant::now();
    let headers = crate::outbound::agent_headers(app, "GET", "/speedtest", b"");
    let down = crate::outbound::node_request(
        app,
        "GET",
        &format!("{base}/speedtest?bytes={nbytes}"),
        None,
        headers,
        Duration::from_secs(20),
        false,
    );
    let mut s_down = Value::Null;
    let mut s_up = Value::Null;
    if let Ok(r) = down {
        let secs = t0.elapsed().as_secs_f64().max(0.001);
        s_down = json!(round1(r.body.len() as f64 * 8.0 / secs / 1e6));
        let t1 = std::time::Instant::now();
        let mut h = vec![(
            "Content-Type".to_string(),
            "application/octet-stream".to_string(),
        )];
        h.extend(crate::outbound::agent_headers(app, "POST", "/upload", b""));
        let body = vec![0u8; nbytes];
        if crate::outbound::node_request(
            app,
            "POST",
            &format!("{base}/upload"),
            Some(&body),
            h,
            Duration::from_secs(20),
            false,
        )
        .is_ok()
        {
            let secs = t1.elapsed().as_secs_f64().max(0.001);
            s_up = json!(round1(nbytes as f64 * 8.0 / secs / 1e6));
        }
    }
    // настройки — до замка телеметрии: `pc_online` берёт замки в обратном порядке
    let hl = crate::util::as_int(app.settings().pointer("/telemetry/history_len"))
        .unwrap_or(60)
        .max(0) as usize;
    let mut s = lock();
    let ok = !s_down.is_null();
    let e = s.last_speed.entry(key.into()).or_default();
    e.insert("down_mbps".into(), s_down.clone());
    e.insert("up_mbps".into(), s_up);
    if ok {
        e.insert("done_ts".into(), json!(now_iso()));
        s.hist
            .entry(key.into())
            .or_insert_with(|| Hist::new(hl))
            .push("mbps", s_down);
    }
}

// ---- kill-switch на узле, автоудержание от сна ------------------------------------------------------------------

/// `node_halt_sync`: узел был не в сети, когда включали или снимали kill-switch — сверка при опросе.
fn node_halt_sync(app: &App, key: &str, reported: Option<&Value>) {
    let Some(rep) = reported.filter(|r| r.is_object()) else {
        return;
    };
    let ks = crate::api::killswitch(&app.settings());
    let want = truthy(ks.get("active"));
    let have = truthy(rep.get("active"));
    let by = rep.get("by").and_then(Value::as_str).unwrap_or("");
    if want == have || (have && !want && by != "hub" && by != "agent") {
        return;
    }
    {
        let mut s = lock();
        if let Some((w, at)) = s.halt_sent.get(key) {
            if *w == want && now() - at < 60.0 {
                return;
            }
        }
        s.halt_sent.insert(key.into(), (want, now()));
    }
    let reason = crate::util::str_or_empty(ks.get("reason")).to_string();
    let k = key.to_string();
    crate::app::spawn_bg("node-halt", move |app| {
        crate::security_api::node_halt_send(app, &k, want, &reason);
    });
}

fn keep_awake_tick(app: &App, key: &str, cfg: &Value) {
    let want = truthy(cfg.get("keep_awake")) && cfg.get("enabled").is_none_or(|v| truthy(Some(v)));
    {
        let mut s = lock();
        let managed = s.keep.entry(key.into()).or_default().managed;
        if !want && !managed {
            return;
        }
        if now() < s.keep[key].next || s.keep_busy.contains(key) {
            return;
        }
        s.keep_busy.insert(key.into());
    }
    let _ = app;
    let k = key.to_string();
    crate::app::spawn_bg("keep_awake", move |app| keep_awake_run(app, &k, want));
}

fn keep_exec(app: &App, key: &str, mode: &str) -> Value {
    crate::exec::node_exec(
        app,
        key,
        "keep_awake",
        &json!({"mode": mode}),
        8.0,
        DangerCtx {
            channel: "internal".into(),
            node: key.into(),
            action: "keep_awake".into(),
            ..Default::default()
        },
    )
}

fn keep_awake_run(app: &App, key: &str, want: bool) {
    let out_of = |r: &Value| {
        r.get("output")
            .filter(|o| o.is_object())
            .cloned()
            .unwrap_or(json!({}))
    };
    let errs = |r: &Value, d: &str| {
        let e = crate::util::str_or_empty(r.get("error"));
        crate::util::clip(if e.is_empty() { d } else { &e }, 160)
    };
    let res: Result<(bool, f64, bool), String> = (|| {
        let r = keep_exec(app, key, "status");
        let mut out = out_of(&r);
        if !truthy(r.get("ok")) {
            return Err(errs(&r, "агент не ответил"));
        }
        if want && !out.get("supported").is_none_or(|v| truthy(Some(v))) {
            return Ok((false, KEEP_UNSUPPORTED_S, false));
        }
        if want && !truthy(out.get("active")) {
            let r = keep_exec(app, key, "on");
            out = out_of(&r);
            if !(truthy(r.get("ok")) && truthy(out.get("active"))) {
                return Err(errs(&r, "удержание не запустилось"));
            }
            println!(
                "[*] keep_awake: удержание от сна включено на узле {}",
                crate::config::ascii(key)
            );
        } else if !want && truthy(out.get("active")) {
            let r = keep_exec(app, key, "off");
            if !truthy(r.get("ok")) {
                return Err(errs(&r, "не удалось снять удержание"));
            }
            out = json!({"active": false});
        }
        Ok((truthy(out.get("active")), KEEP_RECHECK_S, true))
    })();
    let mut s = lock();
    let k = s.keep.entry(key.into()).or_default();
    let delay = match res {
        Ok((active, delay, done)) => {
            k.active = json!(active);
            if done {
                k.error = String::new();
                k.managed = want;
            } else {
                k.error = "на узле удержание от сна не поддерживается".into();
            }
            delay
        }
        Err(e) => {
            k.active = json!(false);
            k.error = e;
            KEEP_RETRY_S
        }
    };
    k.next = now() + delay;
    s.keep_busy.remove(key);
}

// ---- снимок, загрузка, железо -----------------------------------------------------------------------------------

/// `node_telemetry.snapshot()`.
pub fn snapshot() -> Value {
    let s = lock();
    let mut host = s.host.as_object().cloned().unwrap_or_default();
    if !truthy(host.get("cpu")) {
        host.insert("cpu".into(), json!({"percent": 0, "name": ""}));
    }
    host.insert(
        "history".into(),
        json!({"cpu": s.host_cpu.iter().cloned().collect::<Vec<_>>(), "ram": s.host_ram.iter().cloned().collect::<Vec<_>>()}),
    );
    json!({"nodes": s.data, "host": host, "hub_agent_version": agent_version(), "hub_agent_build": s.release_build,
           "hub_bf_agent_build": s.exe_build, "hub_dirty": s.release_dirty, "ts": now_iso()})
}

/// Отвечает ли сам компьютер узла (агент, а не сервер модели): `null` — телеметрии нет или она ещё не снята.
pub fn pc_online(key: &str) -> Value {
    let s = lock();
    s.data
        .get(key)
        .filter(|e| e["source"] != "none")
        .map_or(Value::Null, |e| e["online"].clone())
}

/// `node_telemetry.load_for(key)`: текущая загрузка узла без истории и датчиков.
pub fn load_for(app: &App, key: &str) -> Value {
    let (cfg, settings) = {
        let c = app.cfg();
        (
            c.nodes.get(key).cloned().unwrap_or(json!({})),
            c.settings.clone(),
        )
    };
    let tel = resolve_telemetry(&cfg, &settings);
    let mut d = lock()
        .data
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if tel.get("type").and_then(Value::as_str) == Some("local") {
        let host = lock().host.clone();
        d.insert("online".into(), json!(true));
        d.insert(
            "cpu".into(),
            host.get("cpu").cloned().unwrap_or(Value::Null),
        );
        d.insert(
            "ram".into(),
            host.get("ram").cloned().unwrap_or(Value::Null),
        );
        d.insert(
            "disk_io".into(),
            host.get("disk_io").cloned().unwrap_or(Value::Null),
        );
        let gm = crate::util::str_or_empty(tel.get("gpu_match")).to_lowercase();
        d.insert("gpus".into(), host_gpus(&host, &gm));
    }
    if !truthy(d.get("online")) {
        return json!({"online": false});
    }
    let ram = d.get("ram").cloned().unwrap_or(Value::Null);
    let fields = [
        "name",
        "util_percent",
        "mem_used_mb",
        "mem_total_mb",
        "temp_c",
        "power_w",
        "unified",
    ];
    let gpus: Vec<Value> = d
        .get("gpus")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|g| {
                    let mut m = Map::new();
                    for f in fields {
                        m.insert(f.into(), g.get(f).cloned().unwrap_or(Value::Null));
                    }
                    Value::Object(m)
                })
                .collect()
        })
        .unwrap_or_default();
    let rk = |k: &str| ram.get(k).cloned().unwrap_or(Value::Null);
    json!({"online": true, "cpu": d.get("cpu").and_then(|c| c.get("percent")).cloned().unwrap_or(Value::Null),
           "ram": {"percent": rk("percent"), "used_gb": rk("used_gb"), "total_gb": rk("total_gb")},
           "gpus": gpus, "disk_io": d.get("disk_io").cloned().unwrap_or(Value::Null)})
}

/// `node_telemetry.hardware_for(key)`.
pub fn hardware_for(key: &str) -> Value {
    let s = lock();
    let d = s.data.get(key).cloned().unwrap_or(json!({}));
    let or = |k: &str, dv: Value| match d.get(k) {
        Some(v) if truthy(Some(v)) => v.clone(),
        _ => dv,
    };
    json!({"gpus": or("gpus", json!([])), "ram": or("ram", json!({})), "cpu": or("cpu", json!({})),
           "platform": or("platform", json!("")), "hostname": or("hostname", json!("")),
           "online": d.get("online").cloned().unwrap_or(json!(false))})
}

// ---- рекомендации с подбором моделей ----------------------------------------------------------------------------

/// `recommend_node(hw, models, kind)`.
pub fn recommend_node(hw: &Value, models: &[Value], kind: &Value) -> Value {
    let mut out = crate::nodes_life::recommend_node(hw);
    let vram = crate::util::float_or0(out.get("vram_gb"));
    let ram = crate::util::float_or0(out.get("ram_gb"));
    let bw = crate::util::float_or0(out.get("bandwidth_gbs"));
    let unified = truthy(out.get("unified"));
    let ctx = crate::util::float_or0(out.pointer("/settings/ctx"));
    let mut fits: Vec<Value> = vec![];
    for m in models {
        if m.get("type").and_then(Value::as_str) == Some("embeddings") {
            continue;
        }
        let pb = crate::util::float_or0(m.get("params_b"));
        let bpw = crate::admin_models::quant_bpw(&crate::util::str_or_empty(m.get("quant")));
        let size = m.get("size_bytes").and_then(Value::as_f64);
        let est = crate::admin_models::estimate_model(pb, bpw, ctx, vram, ram, bw, unified, size);
        if let Value::Object(e) = est {
            let mut f = Map::new();
            f.insert("id".into(), m.get("id").cloned().unwrap_or(Value::Null));
            f.insert(
                "params_b".into(),
                m.get("params_b").cloned().unwrap_or(Value::Null),
            );
            f.insert(
                "quant".into(),
                m.get("quant").cloned().unwrap_or(Value::Null),
            );
            f.extend(e);
            fits.push(Value::Object(f));
        }
    }
    let rank = |f: &Value| match f["fit"].as_str().unwrap_or("") {
        "ok" => 0,
        "tight" => 1,
        "offload" => 2,
        _ => 3,
    };
    fits.sort_by(|a, b| {
        rank(a).cmp(&rank(b)).then(
            crate::util::float_or0(b.get("quality"))
                .partial_cmp(&crate::util::float_or0(a.get("quality")))
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
    let best = fits
        .iter()
        .find(|f| matches!(f["fit"].as_str(), Some("ok" | "tight")))
        .map(|f| f["id"].clone())
        .unwrap_or(Value::Null);
    out["fits"] = Value::Array(fits);
    out["best_model"] = best;
    out["kind"] = kind.clone();
    out
}

// ---- маршруты ---------------------------------------------------------------------------------------------------

fn get_telemetry(c: &mut Ctx<'_>) -> Resp {
    c.ok(200, snapshot())
}

fn node_key_q(c: &Ctx<'_>) -> Option<String> {
    let key = c.req.q1("node_key");
    c.app.cfg().nodes.contains_key(&key).then_some(key)
}

fn get_node_models(c: &mut Ctx<'_>) -> Resp {
    let Some(key) = node_key_q(c) else {
        return Resp::json(404, &json!({"error": "Unknown node"}));
    };
    let force = !c.req.q1("force").is_empty();
    let v = crate::admin_models::list_node_models(c.app, &key, force);
    c.ok(200, v)
}

fn get_node_recommend(c: &mut Ctx<'_>) -> Resp {
    let Some(key) = node_key_q(c) else {
        return Resp::json(404, &json!({"error": "Unknown node"}));
    };
    let hw = hardware_for(&key);
    let models = crate::admin_models::list_node_models(c.app, &key, false)
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let kind = c
        .app
        .cfg()
        .nodes
        .get(&key)
        .and_then(|n| n.get("kind"))
        .cloned()
        .unwrap_or(json!(""));
    let rec = recommend_node(&hw, &models, &kind);
    c.ok(200, json!({"hardware": hw, "recommendation": rec}))
}

fn hw_of(t: &Value) -> Value {
    let or = |k: &str, d: Value| match t.get(k) {
        Some(v) if truthy(Some(v)) => v.clone(),
        _ => d,
    };
    json!({"gpus": or("gpus", json!([])), "ram": or("ram", json!({})), "cpu": or("cpu", json!({})),
           "platform": t.get("platform").cloned().unwrap_or(Value::Null), "hostname": t.get("hostname").cloned().unwrap_or(Value::Null)})
}

/// POST /api/node/probe: проверка адреса до добавления узла.
fn r_node_probe(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let mut endpoint =
        crate::security::py_strip(&crate::util::str_or_empty(body.get("endpoint"))).to_string();
    if endpoint.is_empty() {
        return Resp::json(400, &json!({"error": "endpoint required"}));
    }
    if !endpoint.ends_with("/chat/completions") {
        endpoint = crate::outbound::node_base_url(&endpoint) + "/v1/chat/completions";
    }
    let app = c.app;
    let mut out = json!({"endpoint": endpoint, "reachable": false, "models": [], "kind": "", "hardware": null,
                         "agent_url": "", "agent_ok": false});
    if let Some(e) = crate::outbound::tcp_reachable_node(app, &endpoint, 3.0) {
        out["error"] = json!(format!("недоступен: {e}"));
        return c.ok(200, out);
    }
    out["reachable"] = json!(true);
    match crate::admin_models::probe_models_pub(app, &endpoint) {
        Ok((m, k)) => {
            out["models"] = Value::Array(m);
            out["kind"] = json!(k);
        }
        Err(e) => out["models_error"] = json!(e),
    }
    let host = crate::nodes::endpoint_host(&endpoint);
    let local = crate::nodes::is_local_endpoint(&endpoint);
    out["is_local"] = json!(local);
    if local {
        out["hardware"] = hw_of(&lock().host.clone());
        out["agent_ok"] = json!(true);
    } else {
        let given = crate::security::py_strip(&crate::util::str_or_empty(body.get("agent_url")))
            .to_string();
        let agent_url = if given.is_empty() {
            format!(
                "http://{host}:{}",
                crate::util::py_str(
                    app.settings()
                        .pointer("/telemetry/agent_port")
                        .unwrap_or(&json!(8766))
                )
            )
        } else {
            given
        };
        out["agent_url"] = json!(agent_url);
        match crate::outbound::get_json(
            app,
            &format!("{agent_url}/telemetry"),
            4.0,
            vec![("User-Agent".into(), "BlackFoxHub/3".into())],
        ) {
            Ok(t) => {
                out["hardware"] = hw_of(&t);
                out["agent_ok"] = json!(true);
            }
            Err(e) => out["agent_error"] = json!(e),
        }
    }
    let peer = crate::admin_models::tailscale_peer_pub(&host);
    if truthy(Some(&peer)) {
        out["tailscale_peer"] = peer.clone();
        if out["hardware"].is_null() {
            out["hardware"] = json!({"gpus": [], "ram": {}, "cpu": {}, "platform": peer.get("os"), "hostname": peer.get("hostname")});
        }
    }
    let mut hw = if out["hardware"].is_null() {
        json!({"gpus": [], "ram": {}, "cpu": {}, "platform": ""})
    } else {
        out["hardware"].clone()
    };
    if let Some(mh) = body.get("manual_hw").filter(|m| truthy(Some(m))) {
        let f = |v: Option<&Value>| -> Option<f64> {
            v.and_then(|x| {
                x.as_f64()
                    .or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))
            })
        };
        if truthy(mh.get("vram_gb")) {
            let Some(v) = f(mh.get("vram_gb")) else {
                return Resp::json(
                    500,
                    &app.internal_error(c.req, "ValueError", "r_node_probe"),
                );
            };
            let name = match mh.get("gpu_name") {
                Some(n) if truthy(Some(n)) => n.clone(),
                _ => json!("GPU"),
            };
            hw["gpus"] = json!([{"name": name, "mem_total_mb": (v * 1024.0) as i64, "unified": truthy(mh.get("unified"))}]);
        }
        if truthy(mh.get("ram_gb")) {
            let Some(v) = f(mh.get("ram_gb")) else {
                return Resp::json(
                    500,
                    &app.internal_error(c.req, "ValueError", "r_node_probe"),
                );
            };
            hw["ram"] = json!({"total_gb": v});
        }
    }
    let models = out["models"].as_array().cloned().unwrap_or_default();
    out["recommendation"] = recommend_node(&hw, &models, &out["kind"].clone());
    let _ = is_admin_role(None);
    c.ok(200, out)
}

// ---- авто-обновление агентов ------------------------------------------------------------------------------------

fn autoupdate_state() -> &'static Mutex<HashMap<String, Value>> {
    static S: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// `agent_autoupdate_once`: один проход авто-обновления. Раскатывается только закоммиченный HEAD:node_agent.py.
pub fn agent_autoupdate_once(app: &App) -> Value {
    let t = app
        .settings()
        .get("telemetry")
        .cloned()
        .unwrap_or(json!({}));
    if !t.get("agent_auto_update").is_none_or(|v| truthy(Some(v)))
        || app.sec().agent_secret().is_empty()
    {
        return json!({"status": "off", "updated": []});
    }
    if crate::exec::halted(app) {
        return json!({"status": "halted", "updated": []});
    }
    let rel = crate::nodes_life::agent_release_fresh(app);
    let py_hb = if rel.data.is_empty() {
        String::new()
    } else {
        hex::encode(sha2::Sha256::digest(&rel.data))[..12].to_string()
    };
    let exe_hb = crate::release::agent_exe_build(app);
    // незакоммиченный node_agent.py останавливает раскатку только Python-агента; bf-agent.exe — готовая сборка
    let py_dirty = rel.dirty;
    if py_dirty {
        let logged = {
            let mut g = autoupdate_state().lock().unwrap();
            let l = g.get("_dirty").and_then(Value::as_str) == Some(py_hb.as_str());
            g.insert("_dirty".into(), json!(py_hb));
            l
        };
        if !logged {
            app.audit("agent_autoupdate_dirty", "", "node_agent.py в рабочей копии хаба не закоммичен — авто-обновление Python-агентов приостановлено", "");
        }
    } else {
        autoupdate_state().lock().unwrap().remove("_dirty");
    }
    let snap = snapshot()["nodes"].clone();
    let (nodes, settings) = {
        let c = app.cfg();
        (c.nodes.clone(), c.settings.clone())
    };
    let mut updated = vec![];
    for (key, cfg) in &nodes {
        if !cfg.get("enabled").is_none_or(|v| truthy(Some(v))) {
            continue;
        }
        let tel = resolve_telemetry(cfg, &settings);
        if tel["type"] != "agent" || !truthy(tel.get("url")) {
            continue;
        }
        let nd = snap.get(key).cloned().unwrap_or(json!({}));
        let nb = crate::util::str_or_empty(nd.get("agent_build")).to_string();
        let kind = crate::release::Kind::of_agent(&crate::util::str_or_empty(nd.get("agent_kind")));
        let hb = match kind {
            crate::release::Kind::Agent => exe_hb.clone(),
            crate::release::Kind::Python if py_dirty => continue,
            crate::release::Kind::Python => py_hb.clone(),
        };
        if !truthy(nd.get("online")) || nb.is_empty() || hb.is_empty() || nb == hb {
            continue;
        }
        if truthy(cfg.get("release_pinned")) && crate::release::head_release(app, kind).is_none() {
            continue;
        }
        {
            let mut g = autoupdate_state().lock().unwrap();
            let mut st = g.get(key).cloned().unwrap_or(json!({}));
            if st.get("failed").and_then(Value::as_str) == Some(hb.as_str()) {
                continue;
            }
            if st.get("tried_build").and_then(Value::as_str) == Some(hb.as_str()) {
                if now() - crate::util::float_or0(st.get("last")) < AGENT_UPDATE_SETTLE_S {
                    continue;
                }
                st["failed"] = json!(hb);
                g.insert(key.clone(), st);
                drop(g);
                app.audit("agent_autoupdate_rolled_back", "", &format!("{key}: сборка {hb} не запустилась, узел остался на {nb}; повтор — после новой сборки хаба"), "");
                continue;
            }
            g.insert(key.clone(), json!({"last": now(), "tried_build": hb}));
        }
        app.audit("agent_autoupdate", "", &format!("{key}: {nb} → {hb}"), "");
        crate::agent_update::node_agent_update(
            app,
            key,
            "",
            "",
            DangerCtx {
                channel: "autoupdate".into(),
                ..Default::default()
            },
        );
        updated.push(key.clone());
    }
    json!({"status": "ok", "updated": updated})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_bad_node_does_not_stop_polling() {
        let done = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for k in ["bad", "good"] {
                let done = &done;
                sc.spawn(move || {
                    guarded(k, || {
                        assert_ne!(k, "bad", "кривой ответ");
                        done.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    })
                });
            }
        });
        assert_eq!(done.into_inner(), 1);
        assert!(lock().poll_errors.contains_key("bad"));
        assert_eq!(guarded("ok", || 7), Some(7));
    }

    #[test]
    fn clean_strips_markup_and_depth() {
        let v = json!({"a<b": "x<y>&\"'`z", "n": 1.5, "deep": [[[[[[[1]]]]]]]});
        let c = tel_clean(&v, 0);
        assert_eq!(c["ab"], json!("xyz"));
        assert_eq!(c["n"], json!(1.5));
        assert_eq!(c["deep"][0][0][0][0][0], Value::Null);
    }

    #[test]
    fn version_filter() {
        assert_eq!(tel_version(Some(&json!("1.2<script>"))), "1.2script");
        assert_eq!(tel_version(Some(&json!(true))), "");
    }
}
