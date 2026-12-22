//! Лимиты подписок CLI в «Кредитах» (credits.py: `codex_limits`, `claude_limits`; hub_parts/22_terminal.py:
//! `_credits_external`, `credits_refresh`; studio_runtime.py: событие rate_limit_event).
//!
//! Подписки CLI — не деньги, а доля лимита. Codex пишет остаток лимита подписки в файлы своих сессий (событие
//! token_count, поле rate_limits): хаб читает их не чаще раза в 5 минут, в фоне, при открытии «Кредитов».
//! Claude Code в режиме без окна присылает только событие rate_limit_event в потоке ответа — и, как правило, лишь
//! когда лимит близко или исчерпан; его записывает ход Студии (`record_cli_limits`). Хаб эти числа не хранит.
//! Баланс DeepSeek из `_credits_external` здесь не опрашивается.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{Local, TimeZone};
use serde_json::{json, Map, Value};

use crate::app::App;
use crate::util::{py_str, truthy};

const REFRESH: Duration = Duration::from_secs(300);

/// `window_label(minutes)`.
fn window_label(minutes: i64) -> String {
    match minutes {
        300 => "5 часов".into(),
        10080 => "неделя".into(),
        1440 => "сутки".into(),
        0 => "окно".into(),
        m => format!("{m} мин"),
    }
}

/// `round(x, 1)` Python: десятичное округление, половина — к чётному.
fn round1(x: f64) -> f64 {
    format!("{x:.1}").parse().unwrap_or(x)
}

/// Число JSON, но не bool.
fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}

/// `_percent(value)`.
fn percent(v: Option<&Value>) -> Option<f64> {
    num(v)
        .filter(|x| (0.0..=1000.0).contains(x))
        .map(round1)
}

/// `_epoch(value)`: время сброса — секунды или миллисекунды с начала эпохи -> местное ISO, иначе пусто.
fn epoch(v: Option<&Value>) -> String {
    let Some(x) = num(v).filter(|x| *x > 0.0) else {
        return String::new();
    };
    let secs = if x > 1e11 { x / 1000.0 } else { x };
    if !secs.is_finite() || secs >= 253_402_300_800.0 {
        return String::new(); // за 9999 годом datetime Python не считает
    }
    match Local.timestamp_opt(secs.floor() as i64, 0).single() {
        Some(t) => t.naive_local().format("%Y-%m-%dT%H:%M:%S").to_string(),
        None => String::new(),
    }
}

/// `str(value or "")[:n]`.
fn text(v: Option<&Value>, n: usize) -> String {
    if truthy(v) {
        crate::util::clip(&py_str(v.unwrap()), n)
    } else {
        String::new()
    }
}

/// `codex_limits(home)`: последняя запись rate_limits из сессий Codex -> {plan, windows, reached, ts} или None.
pub fn codex_limits(home: Option<&Path>) -> Option<Value> {
    codex_limits_in(&home.map(Path::to_path_buf).or_else(codex_home)?, 12, 400_000)
}

/// `CODEX_HOME`, иначе `~/.codex`.
fn codex_home() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("CODEX_HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(h));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    Some(PathBuf::from(home).join(".codex"))
}

fn dirs(p: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

fn codex_limits_in(home: &Path, files: usize, tail: u64) -> Option<Value> {
    use std::io::{Read, Seek, SeekFrom};
    let root = home.join("sessions");
    if !root.is_dir() {
        return None;
    }
    // sorted(root.glob("*/*/*") — папки), новые дни первыми
    let mut days: Vec<PathBuf> = dirs(&root)
        .iter()
        .flat_map(|y| dirs(y))
        .flat_map(|m| dirs(&m))
        .collect();
    let key = |p: &PathBuf| {
        let s = p.to_string_lossy().into_owned();
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s
        }
    };
    days.sort_by_key(|p| std::cmp::Reverse(key(p)));
    days.truncate(4);
    let mut paths: Vec<(std::time::SystemTime, PathBuf)> = vec![];
    for d in &days {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            let ext = p
                .extension()
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or_default();
            let jsonl = if cfg!(windows) {
                ext.eq_ignore_ascii_case("jsonl")
            } else {
                ext == "jsonl"
            };
            if !jsonl {
                continue;
            }
            // путь, у которого не читается время изменения, — ошибка всего поиска, как p.stat() в sorted
            let mtime = p.metadata().and_then(|m| m.modified()).ok()?;
            paths.push((mtime, p));
        }
    }
    paths.sort_by(|a, b| b.0.cmp(&a.0));
    paths.truncate(files);
    let pattern = regex::Regex::new(r#""rate_limits"\s*:\s*\{"#).expect("шаблон");
    for (_, path) in paths {
        let Ok(mut f) = std::fs::File::open(&path) else {
            continue;
        };
        let Ok(meta) = f.metadata() else {
            continue;
        };
        let mut raw = vec![];
        if f.seek(SeekFrom::Start(meta.len().saturating_sub(tail))).is_err()
            || f.read_to_end(&mut raw).is_err()
        {
            continue;
        }
        let text = String::from_utf8_lossy(&raw);
        let Some(at) = pattern.find_iter(&text).last().map(|m| m.end() - 1) else {
            continue;
        };
        let Some(Ok(Value::Object(raw))) = serde_json::Deserializer::from_str(&text[at..])
            .into_iter::<Value>()
            .next()
        else {
            continue;
        };
        let mut windows = vec![];
        for key in ["primary", "secondary"] {
            let Some(w) = raw.get(key).filter(|w| w.is_object()) else {
                continue;
            };
            let Some(used) = percent(w.get("used_percent")) else {
                continue;
            };
            // isinstance(window_minutes, int): bool в Python — тоже int
            let minutes = match w.get("window_minutes") {
                Some(Value::Bool(b)) => i64::from(*b),
                v => crate::util::as_int(v).unwrap_or(0),
            };
            windows.push(json!({"label": window_label(minutes), "used": used, "resets": epoch(w.get("resets_at"))}));
        }
        if windows.is_empty() {
            continue;
        }
        let Ok(mtime) = std::fs::metadata(&path).and_then(|m| m.modified()) else {
            continue;
        };
        let ts = chrono::DateTime::<Local>::from(mtime)
            .naive_local()
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        return Some(json!({"plan": text_of(&raw, "plan_type", 30), "windows": windows,
            "reached": truthy(raw.get("rate_limit_reached_type")), "ts": ts}));
    }
    None
}

fn text_of(m: &Map<String, Value>, k: &str, n: usize) -> String {
    text(m.get(k), n)
}

/// `claude_limits(info, now)`: rate_limit_info из события Claude Code -> тот же вид, что у Codex.
pub fn claude_limits(info: &Value, now: &str) -> Option<Value> {
    let info = info.as_object()?;
    let names = |k: &str| match k {
        "five_hour" => Some(300),
        "seven_day" => Some(10080),
        _ => None,
    };
    let share = |v: Option<&Value>| {
        num(v)
            .filter(|x| (0.0..=10.0).contains(x))
            .map(|x| round1(x * 100.0))
    };
    let mut windows = vec![];
    if let Some(Value::Object(ws)) = info.get("unifiedWindows") {
        for (key, w) in ws {
            let used = if w.is_object() {
                share(w.get("utilization"))
            } else {
                None
            };
            if let Some(used) = used {
                let label = match names(key) {
                    Some(m) => window_label(m),
                    None => crate::util::clip(key, 30),
                };
                windows.push(json!({"label": label, "used": used, "resets": epoch(w.get("resetsAt"))}));
            }
        }
    }
    let kind = text(info.get("rateLimitType"), 30);
    if windows.is_empty() && (!kind.is_empty() || truthy(info.get("resetsAt"))) {
        let label = match names(&kind) {
            Some(m) => window_label(m),
            None if kind.is_empty() => "окно".into(),
            None => kind.clone(),
        };
        windows.push(json!({"label": label, "used": share(info.get("utilization")),
            "resets": epoch(info.get("resetsAt"))}));
    }
    let status = text(info.get("status"), 30);
    if windows.is_empty() && status.is_empty() {
        return None;
    }
    Some(json!({"plan": "", "windows": windows, "reached": status == "rejected", "status": status, "ts": now}))
}

/// `_credits_external()`: лимит подписки Codex из файлов его сессий.
fn external(app: &App) {
    let codex = codex_limits(None);
    super::credits(app).set_cli("codex", "Codex", codex);
}

static AT: Mutex<Option<Instant>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);

/// `credits_refresh(force)`: не чаще раза в 5 минут и вне запроса — опрос вкладки не ждёт сеть и диск.
pub fn refresh(force: bool) {
    let Some(app) = crate::app::global() else {
        return;
    };
    let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
    if !force && at.is_some_and(|t| t.elapsed() < REFRESH) {
        return;
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    *at = Some(Instant::now());
    drop(at);
    /// Замок освобождается и после сбоя потока (`finally` у Python).
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            BUSY.store(false, Ordering::SeqCst);
        }
    }
    let release = Release;
    let _ = std::thread::Builder::new()
        .name("credits-refresh".into())
        .spawn(move || {
            let _release = release;
            external(&app);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_limits_come_from_its_session_files() {
        let tmp = tempfile::tempdir().unwrap();
        let day = tmp.path().join("sessions").join("2026").join("11").join("11");
        std::fs::create_dir_all(&day).unwrap();
        let limits = json!({"primary": {"used_percent": 33.0, "window_minutes": 10080, "resets_at": 1794943580u64},
            "secondary": {"used_percent": 5, "window_minutes": 300, "resets_at": null},
            "plan_type": "prolite", "rate_limit_reached_type": null});
        let a = json!({"type": "event_msg", "payload": {"type": "token_count", "rate_limits": {"primary": {"used_percent": 1.0, "window_minutes": 10080}}}});
        let b = json!({"type": "event_msg", "payload": {"type": "token_count", "rate_limits": limits}});
        std::fs::write(day.join("rollout-a.jsonl"), format!("{a}\n{b}\n")).unwrap();
        let got = codex_limits(Some(tmp.path())).unwrap();
        assert_eq!(got["plan"], "prolite");
        assert_eq!(got["reached"], false, "берётся последняя запись файла");
        let w: Vec<(String, f64)> = got["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (w["label"].as_str().unwrap().into(), w["used"].as_f64().unwrap()))
            .collect();
        assert_eq!(w, [("неделя".into(), 33.0), ("5 часов".into(), 5.0)]);
        assert!(got["windows"][0]["resets"].as_str().unwrap().starts_with("2026-11-1"));
        assert_eq!(got["windows"][1]["resets"], "");
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(
            day.join("rollout-b.jsonl"),
            "{\"rate_limits\":{\"primary\":\"мусор\"}}\n{\"rate_limits\":{oops",
        )
        .unwrap();
        assert_eq!(
            codex_limits(Some(tmp.path())).unwrap()["plan"],
            "prolite",
            "битый файл пропускается"
        );
        assert!(codex_limits(Some(&tmp.path().join("нет"))).is_none());
    }

    #[test]
    fn claude_event() {
        let now = "2026-12-18T10:00:00";
        let warn = claude_limits(
            &json!({"status": "allowed_warning", "resetsAt": 1794943580u64, "rateLimitType": "five_hour", "utilization": 0.85}),
            now,
        )
        .unwrap();
        assert_eq!(warn["windows"][0]["label"], "5 часов");
        assert_eq!(warn["windows"][0]["used"], 85.0);
        assert!(!warn["windows"][0]["resets"].as_str().unwrap().is_empty());
        assert_eq!(warn["reached"], false);
        assert_eq!(warn["ts"], now);
        let full = claude_limits(
            &json!({"status": "rejected", "unifiedWindows": {"five_hour": {"utilization": 1.0, "resetsAt": 1794943580u64}, "seven_day": {"utilization": 0.4}}}),
            now,
        )
        .unwrap();
        assert_eq!(full["reached"], true);
        let w: Vec<(String, f64)> = full["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (w["label"].as_str().unwrap().into(), w["used"].as_f64().unwrap()))
            .collect();
        assert_eq!(w, [("5 часов".into(), 100.0), ("неделя".into(), 40.0)]);
        assert_eq!(
            claude_limits(&json!({"status": "allowed"}), now).unwrap()["windows"],
            json!([])
        );
        assert!(claude_limits(&json!("x"), now).is_none());
        assert!(claude_limits(&json!({}), now).is_none());
        let odd = claude_limits(&json!({"resetsAt": 5, "utilization": true}), now).unwrap();
        assert_eq!(
            odd["windows"],
            json!([{"label": "окно", "used": null, "resets": epoch(Some(&json!(5)))}])
        );
    }

    #[test]
    fn report_lists_cli_limits_without_storing_them() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = super::super::Credits::load(tmp.path().join("credits.json"));
        let warn = claude_limits(
            &json!({"status": "allowed_warning", "rateLimitType": "five_hour", "utilization": 0.85}),
            "t",
        );
        c.set_cli("claude", "Claude Code", warn);
        c.set_cli("codex", "Codex", None);
        let r = c.report(&[]);
        let cli = r["cli"].as_array().unwrap();
        assert_eq!(cli.len(), 1);
        assert_eq!((&cli[0]["id"], &cli[0]["name"]), (&json!("claude"), &json!("Claude Code")));
        assert!(!c.to_json().contains("Claude Code"), "лимиты подписок не хранятся");
    }

    #[test]
    fn labels_and_rounding() {
        assert_eq!(window_label(1440), "сутки");
        assert_eq!(window_label(60), "60 мин");
        assert_eq!(window_label(0), "окно");
        assert_eq!(round1(0.25), 0.2);
        assert_eq!(round1(33.333), 33.3);
        assert_eq!(percent(Some(&json!(true))), None);
        assert_eq!(percent(Some(&json!(1001))), None);
        assert_eq!(epoch(Some(&json!(0))), "");
        assert_eq!(epoch(Some(&json!(-5))), "");
        assert_eq!(epoch(Some(&json!(1794943580000u64))), epoch(Some(&json!(1794943580u64))));
    }
}
