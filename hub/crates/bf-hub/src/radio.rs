//! Радио: POST /api/radio. Python: hub_radio.py, hub_parts/31_toolbox.py (`r_radio`, `_radio_nodes`,
//! `_radio_openwebrx`, `halt_blocks`), node_agent.py (`discover_sdr`, `parse_sdr_usb`).
//!
//! Перенесено 1:1: проверки прав (супер-админ и step-up для изменяющих действий), kill-switch, danger_gate, аудит,
//! обнаружение приёмников, каталог программ, запуск RX-процессов, установка релизов с проверкой SHA-256 и
//! веб-приёмник OpenWebRX+ в мастерской (модуль `radio_run`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::api::{Ctx, Handler};
use crate::app::App;
use crate::http::Resp;
use crate::maps::{
    gate, halted_resp, maps_owner, require_stepup, role_of, sha_hex, with_ok_false, AppErr, Res,
};

#[path = "radio_run.rs"]
pub mod run;

pub use run::{
    openwebrx_rec_ready, openwebrx_stop_all, reserved_mb, stop_all, sup_call, sup_lease,
};

pub const READ_ACTIONS: [&str; 7] = [
    "receivers",
    "catalog",
    "status",
    "active",
    "events_433",
    "traffic",
    "match_radiopulse",
];
const CHANGE_ACTIONS: [&str; 8] = [
    "scan",
    "start",
    "stop",
    "install",
    "openwebrx_install",
    "openwebrx_start",
    "openwebrx_stop",
    "openwebrx_status",
];

fn radio_err(msg: impl Into<String>) -> AppErr {
    AppErr::shown("RadioError", msg)
}

/// Маршрут /api/radio под kill-switch (`halt_blocks`): всё, кроме чтения и остановки.
pub fn halt_blocks(path: &str, body: &Value) -> Option<bool> {
    if path != "/api/radio" {
        return None;
    }
    let a = body.get("action").and_then(Value::as_str);
    Some(!a.is_some_and(|a| {
        READ_ACTIONS.contains(&a) || matches!(a, "stop" | "openwebrx_stop" | "openwebrx_status")
    }))
}

pub fn post_handler(path: &str) -> Option<Handler> {
    match path {
        "/api/radio" => Some(r_radio),
        _ => None,
    }
}

// ---- приёмники ---------------------------------------------------------------------------------------------------

/// `parse_sdr_usb(text)`: только известные USB-приёмники; драйвер не запускается, устройство не открывается.
pub fn parse_sdr_usb(text: &str) -> Vec<Value> {
    let mut rows = vec![];
    let mut seen = std::collections::HashSet::new();
    for line in text.lines() {
        if line.to_uppercase().contains("&MI_") {
            continue;
        }
        let Some((vid, pid)) = find_vid_pid(line) else {
            continue;
        };
        let family = match (vid.as_str(), pid.as_str()) {
            ("0bda", "2832" | "2838") => "RTL-SDR",
            ("1d50", "6089") => "HackRF",
            ("1d50", "60a1") => "Airspy",
            ("1df7", _) => "SDRplay",
            _ => continue,
        };
        let identity = line.trim();
        if !seen.insert(identity.to_string()) {
            continue;
        }
        let mut serial = if identity.contains('|') {
            identity.rsplit('|').next().unwrap_or("")
        } else if identity.contains('\\') {
            identity.rsplit('\\').next().unwrap_or("")
        } else {
            ""
        }
        .to_string();
        if !safe_id(&serial) {
            serial.clear();
        }
        rows.push(json!({"id": &sha_hex(identity)[..24], "family": family, "vid": vid, "pid": pid, "serial": serial}));
    }
    rows
}

fn safe_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `(?:VID_|\b)(0bda|1d50|1df7)(?:&PID_|:)([0-9a-f]{4})`, без учёта регистра.
fn find_vid_pid(line: &str) -> Option<(String, String)> {
    let low = line.to_ascii_lowercase();
    let b = low.as_bytes();
    for vid in ["0bda", "1d50", "1df7"] {
        let mut from = 0;
        while let Some(pos) = low[from..].find(vid) {
            let i = from + pos;
            from = i + 1;
            let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
            let before_ok = low[..i].ends_with("vid_") || i == 0 || !word(b[i - 1]);
            if !before_ok {
                continue;
            }
            let rest = &low[i + 4..];
            let tail = rest
                .strip_prefix("&pid_")
                .or_else(|| rest.strip_prefix(':'));
            if let Some(t) = tail {
                let pid: String = t.chars().take(4).collect();
                if pid.len() == 4 && pid.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Some((vid.to_string(), pid));
                }
            }
        }
    }
    None
}

/// `discover_sdr()`: один опрос USB за 30 с, включая неудачный (подставной отчёт тестов — `BLACKFOX_RADIO_HOST_REPORT`).
fn discover_sdr() -> Value {
    if let Ok(raw) = std::env::var("BLACKFOX_RADIO_HOST_REPORT") {
        if !raw.is_empty() {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                return v;
            }
        }
    }
    static CACHE: Mutex<Option<(Instant, Value)>> = Mutex::new(None);
    let mut g = CACHE.lock().unwrap();
    if let Some((at, v)) = g.as_ref() {
        if at.elapsed() < Duration::from_secs(30) {
            return v.clone();
        }
    }
    let v = match usb_listing() {
        Ok(raw) => json!({"known": true, "receivers": parse_sdr_usb(&raw), "note": ""}),
        Err(()) => {
            json!({"known": false, "receivers": [], "note": "Не удалось опросить USB-приёмники"})
        }
    };
    *g = Some((Instant::now(), v.clone()));
    v
}

fn usb_listing() -> Result<String, ()> {
    if cfg!(windows) {
        let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_PnPEntity -Filter \"PNPDeviceID LIKE 'USB%'\" | Where-Object Status -eq 'OK' | Select-Object -ExpandProperty PNPDeviceID";
        let out = run_limited(
            "powershell.exe",
            &["-NoProfile", "-NonInteractive", "-Command", script],
            12,
        )?;
        return Ok(out);
    }
    if cfg!(target_os = "linux") {
        let usb = Path::new("/sys/bus/usb/devices");
        if usb.is_dir() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(usb)
                .map_err(|_| ())?
                .flatten()
                .map(|e| e.path())
                .collect();
            entries.sort();
            let mut raw = String::new();
            for path in entries {
                let read =
                    |n: &str| std::fs::read_to_string(path.join(n)).map(|s| s.trim().to_string());
                let (Ok(vid), Ok(pid)) = (read("idVendor"), read("idProduct")) else {
                    continue;
                };
                let serial = if path.join("serial").exists() {
                    match read("serial") {
                        Ok(s) => s,
                        Err(_) => continue,
                    }
                } else {
                    String::new()
                };
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                raw.push_str(&format!("{vid}:{pid}|{name}|{serial}\n"));
            }
            return Ok(raw);
        }
        return run_limited("lsusb", &[], 5);
    }
    Err(())
}

fn run_limited(exe: &str, args: &[&str], timeout_s: u64) -> Result<String, ()> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ())?;
    let mut out = child.stdout.take().ok_or(())?;
    let reader = std::thread::spawn(move || {
        let mut buf = vec![];
        let _ = std::io::Read::read_to_end(&mut out, &mut buf);
        buf
    });
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let buf = reader.join().unwrap_or_default();
                return if st.success() {
                    Ok(String::from_utf8_lossy(&buf).into_owned())
                } else {
                    Err(())
                };
            }
            Ok(None) if t0.elapsed() < Duration::from_secs(timeout_s) => {
                std::thread::sleep(Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
        }
    }
}

type NodeRows = Vec<(String, Value)>;

/// `_radio_nodes()`: подписанный отчёт агента по настроенному адресу (адрес от клиента не принимается), кеш 30 с.
fn radio_nodes(app: &App) -> Vec<(String, Value)> {
    static CACHE: Mutex<Option<(Instant, NodeRows)>> = Mutex::new(None);
    if let Some((at, rows)) = CACHE.lock().unwrap().as_ref() {
        if at.elapsed() < Duration::from_secs(30) {
            return rows.clone();
        }
    }
    let (nodes, settings) = {
        let c = app.cfg();
        (c.nodes.clone(), c.settings.clone())
    };
    let mut rows = vec![];
    for (key, cfg) in nodes.iter().take(64) {
        let tel = crate::nodes::resolve_telemetry(cfg, &settings);
        let enabled = cfg
            .get("enabled")
            .is_none_or(|v| crate::util::truthy(Some(v)));
        if !enabled || tel.get("type").and_then(Value::as_str) != Some("agent") {
            continue;
        }
        let base = crate::util::str_or_empty(tel.get("url"));
        let base = base.trim_end_matches('/');
        let headers = crate::outbound::agent_headers(app, "GET", "/telemetry", b"");
        let v = crate::outbound::get_json(app, &format!("{base}/telemetry"), 2.5, headers)
            .unwrap_or_else(|_| json!({}));
        rows.push((key.clone(), v));
    }
    *CACHE.lock().unwrap() = Some((Instant::now(), rows.clone()));
    rows
}

/// `normalize_report(report, source)`.
pub fn normalize_report(report: Option<&Value>, source: &str) -> Value {
    let ok = report.is_some_and(|r| {
        r.is_object()
            && crate::util::truthy(r.get("known"))
            && r.get("receivers").is_some_and(Value::is_array)
    });
    if !ok {
        return json!({"source": source, "known": false, "note": "Неизвестно: агент не сообщает SDR или USB недоступен", "receivers": []});
    }
    let mut rows = vec![];
    for raw in report.unwrap()["receivers"]
        .as_array()
        .unwrap()
        .iter()
        .take(64)
    {
        let fam = raw.get("family").and_then(Value::as_str).unwrap_or("");
        if !raw.is_object() || !["RTL-SDR", "HackRF", "Airspy", "SDRplay"].contains(&fam) {
            continue;
        }
        let s = |k: &str| match raw.get(k) {
            None => String::new(),
            Some(v) => crate::util::py_str(v),
        };
        let ident = s("id");
        let serial = s("serial");
        if !safe_id(&ident) {
            continue;
        }
        rows.push(
            json!({"id": format!("{source}:{ident}"), "source": source, "family": fam,
            "serial": if safe_id(&serial) { serial } else { String::new() },
            "vid": crate::util::clip(&s("vid"), 4), "pid": crate::util::clip(&s("pid"), 4)}),
        );
    }
    let note = if rows.is_empty() {
        "Приёмник не подключён"
    } else {
        "Приёмники найдены"
    };
    json!({"source": source, "known": true, "note": note, "receivers": rows})
}

pub(crate) fn raw_reports_pub(app: &App) -> Vec<Value> {
    let host = discover_sdr();
    let mut reports = vec![normalize_report(Some(&host), "host")];
    for (key, value) in radio_nodes(app) {
        let sdr = value.as_object().and_then(|m| m.get("sdr"));
        reports.push(normalize_report(sdr, &format!("node:{key}")));
    }
    reports
}

/// Каталог `registry/radio`: папка в корне хаба или вшитая копия.
pub(crate) fn catalog_pub(app: &App) -> Vec<Value> {
    catalog(app)
}

// ---- каталог программ --------------------------------------------------------------------------------------------

/// Каталог `registry/radio`: папка в корне хаба или вшитая копия.
fn catalog(app: &App) -> Vec<Value> {
    crate::embedded::registry(&app.base, "radio")
        .iter()
        .filter_map(|(_, t)| serde_json::from_str(t).ok())
        .collect()
}

fn installed(root: &Path, row: &Value) -> bool {
    let rel = row.get("release").cloned().unwrap_or(json!({}));
    let s = |k: &str| crate::util::str_or_empty(rel.get(k));
    let (version, exe) = (s("version"), s("executable"));
    if version.is_empty() || exe.is_empty() {
        return false;
    }
    let id = crate::util::str_or_empty(row.get("id"));
    let base = crate::maps::resolve(&root.join(&id).join(&version));
    let path = crate::maps::resolve(&base.join(&exe));
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    path.starts_with(&base) && path.is_file() && !["bat", "cmd", "ps1"].contains(&ext.as_str())
}

fn programs(app: &App) -> Value {
    let root = crate::maps::resolve(&crate::maps::owner_home(app, "radio", "BLACKFOX_RADIO"));
    let rows: Vec<Value> = catalog(app)
        .into_iter()
        .map(|mut row| {
            let inst = installed(&root, &row);
            if let Some(m) = row.as_object_mut() {
                m.insert("installed".into(), inst.into());
                m.insert("installation".into(), json!({"state": "idle"}));
            }
            row
        })
        .collect();
    json!({"programs": rows})
}

// ---- обработчик --------------------------------------------------------------------------------------------------

fn r_radio(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let role = role_of(c);
    let ip = c.ip().to_string();
    match radio_inner(c, body, &role) {
        Ok(r) => r,
        Err(e) => {
            c.app.audit("radio_denied", &ip, e.kind, &role);
            let msg = if e.shown && e.kind == "RadioError" {
                e.msg
            } else {
                "Не удалось выполнить действие радио".into()
            };
            Resp::json(400, &json!({"ok": false, "error": msg}))
        }
    }
}

fn radio_inner(c: &mut Ctx<'_>, body: &Value, role: &str) -> Res<Resp> {
    let app = c.app;
    let owner = maps_owner(app, c.req)?;
    let Some(action) = body.get("action").and_then(Value::as_str) else {
        return Err(radio_err("Укажите действие радио"));
    };
    if !READ_ACTIONS.contains(&action) && !CHANGE_ACTIONS.contains(&action) {
        return Err(radio_err("Неизвестное действие радио"));
    }
    let changing = !READ_ACTIONS.contains(&action) && action != "openwebrx_status";
    if changing {
        if let Some(r) =
            require_stepup(c, role, "Управление радио", "Повторите пароль супер-админа")
        {
            return Ok(r);
        }
    }
    let halted = crate::exec::halted(app);
    if changing && halted && action != "stop" && action != "openwebrx_stop" {
        return Ok(halted_resp(app));
    }
    if changing && !halted {
        if let Some(r) = gate(
            c,
            role,
            &owner,
            format!("radio_{action}"),
            json!({"action": action}),
        ) {
            return Ok(r);
        }
    }
    let res = if action.starts_with("openwebrx_") {
        if let Some(r) = app.require_super(c.req, changing, "Радио в мастерской") {
            return Ok(with_ok_false(r));
        }
        run::openwebrx_action(app, action, body, &owner)
    } else {
        run::manager(app).call(app, &owner, action, body)
    };
    let mut result = match res {
        Ok(v) => v,
        Err(e) => {
            app.audit("radio_denied", c.ip(), e.kind(), role);
            return Ok(Resp::json(
                e.status(),
                &json!({"ok": false, "error": e.message()}),
            ));
        }
    };
    app.audit(
        &format!("radio_{action}"),
        c.ip(),
        &format!("радио: {action}"),
        role,
    );
    if let Some(m) = result.as_object_mut() {
        m.insert("ok".into(), true.into());
        m.insert("owner".into(), sha_hex(&owner).into());
    }
    Ok(Resp::json(200, &result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_known_devices() {
        let rows = parse_sdr_usb(
            "0bda:2838|1-1|00000001\n1d50:6089|1-2|HACK1\n046d:c52b|1-3|\n0bda:2838|1-1|00000001\nUSB\\VID_1D50&PID_60A1&MI_00\\x\nUSB\\VID_1DF7&PID_3000\\SER-9\n",
        );
        let fams: Vec<&str> = rows.iter().map(|r| r["family"].as_str().unwrap()).collect();
        assert_eq!(fams, ["RTL-SDR", "HackRF", "SDRplay"]);
        assert_eq!(rows[0]["serial"], "00000001");
        assert_eq!(rows[2]["serial"], "SER-9");
        assert_eq!(rows[0]["id"].as_str().unwrap().len(), 24);
        assert!(parse_sdr_usb("x0bda:2838").is_empty());
    }

    #[test]
    fn reports() {
        let r = normalize_report(
            Some(&json!({"known": true, "receivers": [
            {"id": "abc", "family": "RTL-SDR", "serial": "bad serial", "vid": "0bda12", "pid": "2838"},
            {"id": "../x", "family": "RTL-SDR"}, {"id": "y", "family": "Other"}]})),
            "node:pc",
        );
        assert_eq!(r["receivers"].as_array().unwrap().len(), 1);
        assert_eq!(r["receivers"][0]["id"], "node:pc:abc");
        assert_eq!(r["receivers"][0]["serial"], "");
        assert_eq!(r["receivers"][0]["vid"], "0bda");
        assert_eq!(normalize_report(None, "host")["known"], false);
    }

    #[test]
    fn halt() {
        assert_eq!(
            halt_blocks("/api/radio", &json!({"action": "status"})),
            Some(false)
        );
        assert_eq!(
            halt_blocks("/api/radio", &json!({"action": "stop"})),
            Some(false)
        );
        assert_eq!(
            halt_blocks("/api/radio", &json!({"action": "scan"})),
            Some(true)
        );
        assert_eq!(halt_blocks("/api/radio", &json!({})), Some(true));
        assert_eq!(halt_blocks("/api/maps", &json!({})), None);
    }
}
