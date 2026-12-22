//! Установка узла одной командой (hub_parts/20_enroll.py `enroll_release`, `enroll_get`, `runtime_pins`;
//! enroll_boot.py `version`, `render`, `commands`).
//!
//! GET /e/…: всё, что нужно команде установки с открытого порта хаба. Секретов и кодов здесь нет:
//!   /e/check                         — это не машина хаба (409 на машине хаба; код не тратится)
//!   /e/b-<версия>.ps1|sh             — скрипт установки; его хэш владелец передаёт в самой команде
//!   /e/agent/<версия>/<файл>         — файл агента, только с действующим кодом в заголовке X-BF-Enroll
//!   /e/release/<файл>?u=<билет>      — файл опубликованного релиза по билету из подписанной команды
//!   /e/bundle/<файл>?u=<билет>       — архив инструментов, модуль контура и bf-agent.exe текущей сборки по билету
//!   /e/runtime/<платформа>           — приватная среда Python: по билету или живому коду; хэш сверяется перед отдачей
//! Шаблоны скриптов — defaults/boot.json (сняты с enroll_boot.py). С этапа 5 скрипт Windows (ps1) ставит агента
//! bf-agent.exe — Python на узле не нужен; скрипт macOS/Linux (sh) по-прежнему ставит Python-агента (node_agent.py и
//! shield.py), потому что bf-agent для этих систем пока не собирается. Скрипт собирается, только если его файлы есть
//! на хабе: bf-agent.exe — рядом с bf-hub.exe (release::agent_exe), Python-агент — в корне хаба.

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::api::Ctx;
use crate::app::App;
use crate::http::Resp;
use crate::util::now;

const DEFAULTS: &str = include_str!("../../../defaults/boot.json");

fn defaults() -> &'static Value {
    static D: OnceLock<Value> = OnceLock::new();
    D.get_or_init(|| {
        let v: Value = serde_json::from_str(DEFAULTS).expect("вшитые шаблоны — корректный JSON");
        v["value"].clone()
    })
}

pub(crate) fn platforms() -> Vec<String> {
    defaults()["platforms"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn files_list() -> Vec<String> {
    defaults()["files"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn sha_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `bootlib.version(files, runtimes)`: 12 знаков sha256 от файлов агента и хэшей сред Python.
pub fn version(files: &[(String, Vec<u8>)], runtimes: &Map<String, Value>) -> String {
    let mut h = Sha256::new();
    for name in files_list() {
        let data = files
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, d)| d.as_slice())
            .unwrap_or(b"");
        h.update(name.as_bytes());
        h.update(b"\0");
        h.update(Sha256::digest(data));
    }
    for plat in platforms() {
        h.update(plat.as_bytes());
        h.update(b"\0");
        h.update(
            runtimes
                .get(&plat)
                .and_then(Value::as_str)
                .unwrap_or("")
                .as_bytes(),
        );
    }
    hex::encode(h.finalize())[..12].to_string()
}

/// `bootlib.render(kind, files, shield_port, runtimes)`: скрипт установки (ps1 — UTF-8 с BOM).
pub fn render(
    kind: &str,
    files: &[(String, Vec<u8>)],
    port: i64,
    runtimes: &Map<String, Value>,
) -> Result<Vec<u8>, String> {
    if kind != "ps1" && kind != "sh" {
        return Err("kind: ps1 | sh".into());
    }
    let plats = platforms();
    for (plat, digest) in runtimes {
        if !plats.contains(plat) || !is_hex64(digest.as_str().unwrap_or("")) {
            return Err(format!(
                "среда Python: платформа из {} и sha256 (64 hex)",
                plats.join(", ")
            ));
        }
    }
    let mut text = defaults()[kind]
        .as_str()
        .unwrap_or("")
        .replace("@@VER@@", &version(files, runtimes))
        .replace("@@SHIELD_PORT@@", &port.to_string());
    for plat in &plats {
        text = text.replace(
            &format!("@@RT_{plat}@@"),
            runtimes.get(plat).and_then(Value::as_str).unwrap_or(""),
        );
    }
    for name in files_list() {
        let data = files
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, d)| d.as_slice())
            .unwrap_or(b"");
        text = text.replace(&format!("@@SHA_{name}@@"), &sha_hex(data));
    }
    if text.contains("@@") {
        return Err("в шаблоне остались незаполненные поля".into());
    }
    let raw = text.replace("\r\n", "\n").into_bytes();
    Ok(if kind == "ps1" {
        let mut b = vec![0xef, 0xbb, 0xbf];
        b.extend(raw);
        b
    } else {
        raw
    })
}

/// `bootlib.commands(hub, ver, boot_sha, code, ca_pin)`: команды установки для окна «Добавить узел».
pub fn commands(
    hub_url: &str,
    ver: &str,
    boot_sha: &Value,
    code: &str,
    ca_pin: &str,
) -> Result<Value, String> {
    let hub = hub_url.trim_end_matches('/');
    for v in [hub, code, ca_pin, ver] {
        if v.contains('\'') || v.contains('\n') {
            return Err("недопустимый символ в параметре команды".into());
        }
    }
    let ps1 = boot_sha["ps1"].as_str().unwrap_or("");
    let sh = boot_sha["sh"].as_str().unwrap_or("");
    // скрипта нет (нет его файлов на хабе) — вместо команды безвредная строка с причиной: окно «Добавить узел» её покажет
    let windows = if ps1.is_empty() {
        "throw 'BlackFox: на хабе нет bf-agent.exe — владельцу: положите bf-agent.exe рядом с bf-hub.exe и выпустите код заново'".to_string()
    } else {
        format!(
        "[Net.ServicePointManager]::SecurityProtocol=3072; \
         $b=(iwr -UseBasicParsing '{hub}/e/b-{ver}.ps1').RawContentStream.ToArray(); \
         if((-join([Security.Cryptography.SHA256]::Create().ComputeHash($b)|%{{$_.ToString('x2')}})) -ne '{ps1}')\
         {{throw 'BlackFox: скрипт не совпал, установка остановлена'}}; \
         & ([scriptblock]::Create([Text.Encoding]::UTF8.GetString($b).TrimStart([char]0xFEFF))) -Hub '{hub}' -Code '{code}' -CaPin '{ca_pin}'"
        )
    };
    let unix = if sh.is_empty() {
        "echo 'BlackFox: на macOS и Linux ставится Python-агент (node_agent.py, shield.py), а на хабе его нет; bf-agent для этих систем пока не собирается' >&2; false".to_string()
    } else {
        format!(
            "f=$(mktemp) && curl -fsS '{hub}/e/b-{ver}.sh' -o \"$f\" && {{ sha256sum \"$f\" 2>/dev/null || shasum -a 256 \"$f\"; }} \
             | grep -q '^{sh} ' && sh \"$f\" '{hub}' '{code}' '{ca_pin}'; r=$?; rm -f \"$f\"; [ \"$r\" = 0 ]"
        )
    };
    Ok(json!({"windows": windows, "unix": unix}))
}

/// `runtime_pins()`: зарегистрированные среды Python {платформа: запись} (файл есть, sha256 — 64 hex).
pub(crate) fn runtime_pins(app: &App) -> Map<String, Value> {
    let dir = app.data_dir.join("runtimes");
    let plats = platforms();
    let mut out = Map::new();
    if let Ok(Some(Value::Object(m))) = bf_store::read_json(&dir.join("runtimes.json")) {
        for (plat, rec) in m {
            if !plats.contains(&plat) || !rec.is_object() {
                continue;
            }
            let sha = crate::util::py_str(rec.get("sha256").unwrap_or(&Value::Null));
            let file = crate::util::py_str(rec.get("file").unwrap_or(&json!("")));
            if is_hex64(&sha) && !file.is_empty() && dir.join(&file).is_file() {
                out.insert(plat, rec);
            }
        }
    }
    out
}

/// Файлы, которые ставит скрипт вида `kind`: ps1 — bf-agent.exe, sh — Python-агент.
pub fn kind_files(kind: &str) -> &'static [&'static str] {
    if kind == "ps1" {
        &[crate::release::AGENT_EXE]
    } else {
        &["node_agent.py", "shield.py"]
    }
}

#[derive(Clone)]
pub struct EnrollRelease {
    pub ver: String,
    pub files: Vec<(String, Vec<u8>)>,
    /// Скрипт Windows (bf-agent.exe); None — на хабе нет bf-agent.exe.
    pub boot_ps1: Option<Vec<u8>>,
    /// Скрипт macOS/Linux (Python-агент); None — на хабе нет node_agent.py или shield.py.
    pub boot_sh: Option<Vec<u8>>,
    pub boot_sha: Value,
    port: i64,
}

/// `enroll_release(max_age)`: файлы агента, их версия и скрипты установки с хэшами; None — нет файлов ни для
/// одного скрипта. Версия — от всех файлов сразу (нет файла — хэш пустого), одна на оба скрипта.
pub fn enroll_release(app: &App, max_age: f64) -> Option<EnrollRelease> {
    static CACHE: OnceLock<Mutex<Option<(f64, EnrollRelease)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let port = crate::shield::hub_port(app);
    if let Some((at, rel)) = cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if now() - at < max_age && rel.port == port {
            return Some(rel.clone());
        }
    }
    let files: Vec<(String, Vec<u8>)> = files_list()
        .into_iter()
        .map(|n| {
            let d = crate::release::served_file(app, &n);
            (n, d)
        })
        .collect();
    let has = |kind: &str| {
        kind_files(kind).iter().all(|n| {
            files
                .iter()
                .any(|(f, d)| f.as_str() == *n && !d.is_empty())
        })
    };
    let runtimes: Map<String, Value> = runtime_pins(app)
        .into_iter()
        .map(|(k, v)| (k, v.get("sha256").cloned().unwrap_or(Value::Null)))
        .collect();
    let ps1 = if has("ps1") {
        Some(render("ps1", &files, port, &runtimes).ok()?)
    } else {
        None
    };
    let sh = if has("sh") {
        Some(render("sh", &files, port, &runtimes).ok()?)
    } else {
        None
    };
    if ps1.is_none() && sh.is_none() {
        return None;
    }
    let sha = |b: &Option<Vec<u8>>| b.as_ref().map(|b| json!(sha_hex(b))).unwrap_or(Value::Null);
    let rel = EnrollRelease {
        ver: version(&files, &runtimes),
        boot_sha: json!({"ps1": sha(&ps1), "sh": sha(&sh)}),
        boot_ps1: ps1,
        boot_sh: sh,
        files,
        port,
    };
    *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((now(), rel.clone()));
    Some(rel)
}

fn not_found() -> Resp {
    Resp::json(404, &json!({"error": "not_found"}))
}

const TEXT: &str = "text/plain; charset=utf-8";

fn ctype_for(name: &str) -> &'static str {
    if name.ends_with(".zip") {
        "application/zip"
    } else if name.ends_with(".exe") {
        "application/octet-stream"
    } else {
        TEXT
    }
}

/// Живой код зачисления в X-BF-Enroll, при блокировке перебора — нет. Неверный код считается попыткой.
fn enroll_code_ok(c: &Ctx<'_>) -> bool {
    let app = c.app;
    let ip = c.ip().to_string();
    let (fails, mins) = app.lock_params();
    if app.sec().locked_for(&ip, "enroll") > 0 {
        return false;
    }
    if !crate::shield_enroll::codes_peek(app, c.req.h("X-BF-Enroll")) {
        app.sec().note_fail(&ip, fails, mins, "enroll");
        app.audit(
            "enroll_failed",
            &ip,
            "файл агента без действующего кода",
            "",
        );
        return false;
    }
    true
}

/// GET /e/*.
pub fn get_enroll(c: &mut Ctx<'_>) -> Resp {
    let app = c.app;
    let path = c.req.path.clone();
    let ip = c.ip().to_string();
    if path == "/e/check" {
        if crate::nodes_life::is_hub_machine(&ip) {
            app.audit("pair_self_blocked", &ip, "/e/check", "");
            return Resp::json(
                409,
                &json!({"error": "pair_self_blocked", "message": "Это машина самого хаба: её агент уже встроен."}),
            );
        }
        return Resp::json(200, &json!({"ok": true}));
    }
    let rest = &path[3..];
    let rel = || {
        if crate::shield::shield_on(app) {
            enroll_release(app, 30.0)
        } else {
            None
        }
    };
    let ver_ok = |v: &str| {
        v.len() == 12
            && v.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    if let Some(name) = rest.strip_prefix("b-") {
        if let Some((ver, kind)) = name.rsplit_once('.') {
            if ver_ok(ver) && (kind == "ps1" || kind == "sh") {
                let Some(r) = rel().filter(|r| r.ver == ver) else {
                    return not_found();
                };
                let Some(script) = (if kind == "ps1" { r.boot_ps1 } else { r.boot_sh }) else {
                    return not_found();
                };
                return Resp::bytes(200, TEXT, script);
            }
        }
        return not_found();
    }
    if let Some(tail) = rest.strip_prefix("agent/") {
        if let Some((ver, name)) = tail.split_once('/') {
            if ver_ok(ver) && files_list().iter().any(|n| n == name) {
                if !enroll_code_ok(c) {
                    return not_found();
                }
                let Some(r) = rel().filter(|r| r.ver == ver) else {
                    return not_found();
                };
                let data = r
                    .files
                    .into_iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, d)| d)
                    .unwrap_or_default();
                if data.is_empty() {
                    return not_found();
                }
                return Resp::bytes(200, ctype_for(name), data);
            }
        }
        return not_found();
    }
    if let Some(name) = rest.strip_prefix("release/") {
        if matches!(
            name,
            "node_agent.py" | "shield.py" | "hub_toolbox.zip" | crate::release::AGENT_EXE
        ) {
            let ticket = c.req.q1("u");
            let cur = crate::release::current_release_of(app, crate::release::kind_of_file(name));
            let Some((_, files)) = cur else {
                return not_found();
            };
            if !crate::nodes_life::agent_ticket_valid(&ticket) {
                return not_found();
            }
            return match files.into_iter().find(|(n, _)| n == name) {
                Some((_, d)) => Resp::bytes(200, ctype_for(name), d),
                None => not_found(),
            };
        }
        return not_found();
    }
    if let Some(name) = rest.strip_prefix("bundle/") {
        if matches!(name, "hub_toolbox.zip" | "shield.py" | crate::release::AGENT_EXE) {
            if !crate::nodes_life::agent_ticket_valid(&c.req.q1("u")) {
                return not_found();
            }
            let data = crate::release::served_file(app, name);
            if data.is_empty() {
                return not_found();
            }
            return Resp::bytes(200, ctype_for(name), data);
        }
        return not_found();
    }
    if let Some(plat) = rest.strip_prefix("runtime/") {
        let plat_ok = (3..=20).contains(&plat.len())
            && plat
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        if !plat_ok {
            return not_found();
        }
        let ticket = c.req.q1("u");
        if !(!ticket.is_empty() && crate::nodes_life::agent_ticket_valid(&ticket)) {
            // перевод узла на контур идёт по билету; установка — по живому коду
            let (fails, mins) = app.lock_params();
            let locked = app.sec().locked_for(&ip, "enroll") > 0;
            if locked || !crate::shield_enroll::codes_peek(app, c.req.h("X-BF-Enroll")) {
                app.sec().note_fail(&ip, fails, mins, "enroll");
                return not_found();
            }
        }
        let pins = runtime_pins(app);
        let Some(rec) = pins.get(plat) else {
            app.audit(
                "enroll_runtime_missing",
                &ip,
                &format!("узлу нужна среда Python {plat}, на хабе её нет"),
                "",
            );
            return Resp::json(
                404,
                &json!({"error": "runtime_missing", "message": format!("на хабе нет среды Python для {plat}")}),
            );
        };
        let file = crate::util::py_str(&rec["file"]);
        let data = std::fs::read(app.data_dir.join("runtimes").join(&file)).unwrap_or_default();
        if sha_hex(&data) != crate::util::py_str(&rec["sha256"]) {
            app.audit("enroll_runtime_corrupt", &ip, &file, "");
            return Resp::json(404, &json!({"error": "runtime_missing"}));
        }
        return Resp::bytes(200, "application/octet-stream", data);
    }
    not_found()
}

/// Поля команды установки для ответа /api/nodes/enroll_code (`agent_ver`, `boot_sha256`, `commands`).
pub fn enroll_command_fields(
    app: &App,
    hub: &str,
    code: &str,
    ca_pin: &str,
) -> Option<Map<String, Value>> {
    let rel = enroll_release(app, 0.0)?;
    let cmds = commands(hub, &rel.ver, &rel.boot_sha, code, ca_pin).ok()?;
    let mut m = Map::new();
    m.insert("agent_ver".into(), json!(rel.ver));
    m.insert("boot_sha256".into(), rel.boot_sha);
    m.insert("commands".into(), cmds);
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_fills_all_fields() {
        let files = vec![
            ("node_agent.py".to_string(), b"a".to_vec()),
            ("shield.py".to_string(), b"b".to_vec()),
        ];
        let rt = Map::new();
        let ps1 = render("ps1", &files, 8767, &rt).unwrap();
        assert_eq!(&ps1[..3], &[0xef, 0xbb, 0xbf]);
        let sh = String::from_utf8(render("sh", &files, 8767, &rt).unwrap()).unwrap();
        assert!(sh.contains(&version(&files, &rt)) && !sh.contains("@@"));
        assert!(commands(
            "https://h:1",
            "abc",
            &json!({"ps1": "1", "sh": "2"}),
            "x'y",
            "p"
        )
        .is_err());
    }
    #[test]
    fn commands_match_python() {
        let c = commands(
            "https://h:1",
            "abc",
            &json!({"ps1": "pppp", "sh": "ssss"}),
            "C0DE",
            "pin",
        )
        .unwrap();
        assert_eq!(
            c["windows"].as_str().unwrap(),
            r#"[Net.ServicePointManager]::SecurityProtocol=3072; $b=(iwr -UseBasicParsing 'https://h:1/e/b-abc.ps1').RawContentStream.ToArray(); if((-join([Security.Cryptography.SHA256]::Create().ComputeHash($b)|%{$_.ToString('x2')})) -ne 'pppp'){throw 'BlackFox: скрипт не совпал, установка остановлена'}; & ([scriptblock]::Create([Text.Encoding]::UTF8.GetString($b).TrimStart([char]0xFEFF))) -Hub 'https://h:1' -Code 'C0DE' -CaPin 'pin'"#
        );
        assert_eq!(
            c["unix"].as_str().unwrap(),
            r#"f=$(mktemp) && curl -fsS 'https://h:1/e/b-abc.sh' -o "$f" && { sha256sum "$f" 2>/dev/null || shasum -a 256 "$f"; } | grep -q '^ssss ' && sh "$f" 'https://h:1' 'C0DE' 'pin'; r=$?; rm -f "$f"; [ "$r" = 0 ]"#
        );
    }
}
