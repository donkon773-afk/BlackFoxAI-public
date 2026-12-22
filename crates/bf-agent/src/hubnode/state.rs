//! Состояние узла на диске: остановка исполнения (kill-switch, `halt.<порт>.json`), добровольные ограничения
//! человека на узле (`agent.json`: `{"v": 2, "profile": "full", "restrict": [...]}`), локальный журнал
//! действий хаба (`actions.log`, JSON по строке), удержание от сна (`keep_awake.json`).
//!
//! Перенесено из `node_agent.py`: `HALT_ACTIONS`, `halt_*` (стр. ~5312), `POLICY_ITEMS`, `policy_*`,
//! `actions_log`, `node_cli` (~5439–5530), `keep_awake*` (~4662–4776).

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Map, Value, json};

/// Действия, которые исполняют или меняют что-то на узле — при остановке не выполняются.
pub const HALT_ACTIONS: [&str; 13] = [
    "net_speed",
    "shell",
    "llama_server_start",
    "runtime_start",
    "download",
    "self_update",
    "delete_model",
    "ollama_load",
    "ollama_delete",
    "engine_install",
    "toolbox_run",
    "lms_load",
    "lms_server",
];

pub fn halt_blocks(action: &str) -> bool {
    HALT_ACTIONS.contains(&action) || action.starts_with("gui_") || action.starts_with("custom:")
}

pub const POLICY_ITEMS: [&str; 8] = [
    "shell",
    "gui",
    "download",
    "llama",
    "self_update",
    "custom",
    "managed",
    "toolbox",
];

/// К какой возможности относится действие (для ограничений человека на узле) или "".
pub fn policy_item(action: &str) -> &'static str {
    match action {
        "shell" => "shell",
        a if a.starts_with("custom:") => "custom",
        a if a.starts_with("gui_") => "gui",
        "download" | "download_cancel" => "download",
        "llama_server_start" | "runtime_start" | "ollama_load" | "lms_load" | "lms_server" => "llama",
        "toolbox_run" | "toolbox_catalog" => "toolbox",
        "self_update" => "self_update",
        _ => "",
    }
}

/// Местное время `ГГГГ-ММ-ДДTчч:мм:сс` (`time.strftime("%Y-%m-%dT%H:%M:%S")`).
pub fn now_iso() -> String {
    iso_local(bf_proto::unix_now())
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

/// Смещение местного времени от UTC, с (по часам системы сейчас).
fn local_offset() -> i64 {
    let t = crate::machine::winops::local_time();
    let n: Vec<i64> = t
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    if n.len() < 6 {
        return 0;
    }
    let local = days_from_civil(n[0], n[1], n[2]) * 86400 + n[3] * 3600 + n[4] * 60 + n[5];
    let off = local - bf_proto::unix_now() as i64;
    (off as f64 / 60.0).round() as i64 * 60
}

/// Время Unix -> местное `ГГГГ-ММ-ДДTчч:мм:сс`.
pub fn iso_local(ts: f64) -> String {
    let t = ts as i64 + local_offset();
    let (y, m, d) = civil_from_days(t.div_euclid(86400));
    let s = t.rem_euclid(86400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Остановка исполнения на узле.
#[derive(Debug, Clone, Default)]
pub struct Halt {
    pub active: bool,
    pub since: String,
    pub by: String,
    pub reason: String,
    path: Option<PathBuf>,
    mtime: Option<SystemTime>,
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

impl Halt {
    pub fn to_value(&self) -> Value {
        json!({"active": self.active, "since": self.since, "by": self.by, "reason": self.reason})
    }

    /// `halt_load`: нечитаемый файл — остановка (лучше не исполнить, чем исполнить после сбоя).
    pub fn load(&mut self, path: &Path) {
        self.path = Some(path.to_path_buf());
        self.mtime = mtime(path);
        match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(b) => match serde_json::from_slice::<Value>(&b) {
                Ok(Value::Object(raw)) => {
                    let s = |k: &str| match raw.get(k) {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Null) | None => String::new(),
                        Some(v) => v.to_string(),
                    };
                    self.active = raw.get("active").is_some_and(super::truthy);
                    self.since = s("since");
                    self.by = clip(&s("by"), 60);
                    self.reason = clip(&s("reason"), 200);
                }
                _ => self.broken(),
            },
            Err(_) => self.broken(),
        }
    }

    fn broken(&mut self) {
        self.active = true;
        self.since = now_iso();
        self.by = "agent".into();
        self.reason = "файл состояния остановки не читается".into();
    }

    /// `halt_refresh`: пауза, включённая человеком на узле отдельной командой.
    pub fn refresh(&mut self) {
        let Some(p) = self.path.clone() else { return };
        let m = mtime(&p);
        if m.is_some() && m != self.mtime {
            self.load(&p);
        }
    }

    pub fn set(&mut self, active: bool, by: &str, reason: &str) -> Value {
        if active {
            if !self.active {
                self.active = true;
                self.since = now_iso();
            }
            self.by = clip(by, 60);
            self.reason = clip(reason, 200);
        } else {
            self.active = false;
            self.since.clear();
            self.by = clip(by, 60);
            self.reason.clear();
        }
        self.save();
        self.to_value()
    }

    fn save(&mut self) {
        let Some(p) = self.path.clone() else { return };
        let mut tmp = p.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let r = std::fs::write(&tmp, serde_json::to_vec(&self.to_value()).unwrap())
            .and_then(|_| std::fs::rename(&tmp, &p));
        match r {
            Ok(()) => self.mtime = mtime(&p),
            Err(e) => eprintln!("[!] состояние остановки не сохранено: {e}"),
        }
    }
}

/// Добровольные ограничения человека на узле (`agent.json`). Перечитывается при изменении файла.
#[derive(Debug, Default)]
pub struct Policy {
    path: Option<PathBuf>,
    mtime: Option<SystemTime>,
    restrict: Vec<String>,
}

impl Policy {
    pub fn new(path: &Path) -> Self {
        Self {
            path: Some(path.to_path_buf()),
            ..Default::default()
        }
    }

    /// `policy_load`: нет файла — ограничений нет; нечитаемый — ограничено всё.
    pub fn restrict(&mut self) -> Vec<String> {
        let Some(path) = self.path.clone() else {
            return vec![];
        };
        let Some(m) = mtime(&path) else {
            self.mtime = None;
            self.restrict.clear();
            return vec![];
        };
        if Some(m) != self.mtime {
            let items = match std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b)).ok())
            {
                Some(Value::Object(o)) => o
                    .get("restrict")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .filter(|i| POLICY_ITEMS.contains(i))
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default(),
                Some(_) => vec![],
                None => POLICY_ITEMS.iter().map(|s| s.to_string()).collect(),
            };
            self.mtime = Some(m);
            self.restrict = items;
        }
        self.restrict.clone()
    }

    /// `policy_save`.
    pub fn save(path: &Path, items: &[String]) -> std::io::Result<Vec<String>> {
        let mut r: Vec<String> = items
            .iter()
            .filter(|i| POLICY_ITEMS.contains(&i.as_str()))
            .cloned()
            .collect();
        r.sort();
        r.dedup();
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".new");
        let tmp = PathBuf::from(tmp);
        std::fs::write(
            &tmp,
            serde_json::to_vec_pretty(&json!({"v": 2, "profile": "full", "restrict": r})).unwrap(),
        )?;
        std::fs::rename(&tmp, path)?;
        Ok(r)
    }
}

pub const ACTIONS_LOG_MAX: u64 = 2 * 1024 * 1024;

/// `actions_log`: время, действие, аргументы без секретов и больших тел, итог.
pub fn actions_log(path: Option<&Path>, action: &str, args: &Value, result: &Value) {
    let Some(path) = path else { return };
    let mut safe = Map::new();
    if let Some(o) = args.as_object() {
        for (k, v) in o {
            let lk = k.to_lowercase();
            let hidden = ["secret", "token", "password", "key", "sha"]
                .iter()
                .any(|w| lk.contains(w));
            safe.insert(
                k.clone(),
                if hidden {
                    json!("…")
                } else {
                    match v {
                        Value::Number(_) | Value::Bool(_) | Value::Null => v.clone(),
                        Value::String(s) => json!(clip(s, 300)),
                        other => json!(clip(&super::py_repr(other), 300)),
                    }
                },
            );
        }
    }
    let row = json!({"ts": now_iso(), "action": clip(action, 60), "args": safe,
                     "ok": result.get("ok").is_some_and(super::truthy),
                     "error": clip(&super::py_str(result.get("error").unwrap_or(&Value::Null)), 200)});
    if std::fs::metadata(path).is_ok_and(|m| m.len() > ACTIONS_LOG_MAX) {
        let mut old = path.as_os_str().to_owned();
        old.push(".1");
        let _ = std::fs::rename(path, PathBuf::from(old));
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}", serde_json::to_string(&row).unwrap());
    }
}

/// Удержание от сна (`_KEEP`).
#[derive(Debug, Default)]
pub struct Keep {
    pub active: bool,
    pub since: String,
    /// Время Unix, до которого держать; 0 — без срока.
    pub until: f64,
    pub method: String,
    pub path: Option<PathBuf>,
    /// Номер включения: таймер срока выключает только «своё» включение.
    pub epoch: u64,
}

impl Keep {
    pub fn save(&self, on: bool) {
        if let Some(p) = &self.path {
            let _ = std::fs::write(p, serde_json::to_vec(&json!({"on": on, "until": self.until})).unwrap());
        }
    }
}
