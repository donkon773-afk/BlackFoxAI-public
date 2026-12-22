//! Dev AI: POST /api/devai/snapshot, /api/devai/template, /api/devai/proposal (hub_parts/19_auth_security.py
//! `r_devai_snapshot`, `r_devai_template`, `r_devai_proposal`; devai_snapshot.py; devai_proposal.py).
//!
//! Все три маршрута — только супер-админ (ворота). Снапшот вводных A → B собирается по белому списку полей и
//! проверяется целиком (имена полей, PEM, значения секретов хаба, рабочие данные и живые чаты в коде). Пакет
//! предложения B → D → A проверяется подписью Ed25519 одноразового ключа запуска (ring), хэшами и строгим
//! разбором патча; перенос в рабочее дерево — с резервной копией и откатом.
//!
//! Срез телеметрии и VRAM-fit в снапшоте — из сборщика телеметрии хаба (telemetry.rs) и списка моделей узлов
//! онлайн, как `devai_state()`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::api::{Ctx, Handler};
use crate::app::App;
use crate::devai_tpl as tpl;

/// Источник содержимого файла для замены дерева (None — удалить).
type SrcFn<'a> = dyn Fn(&Value) -> Result<Option<Vec<u8>>, String> + 'a;
use crate::devai_tpl::py_repr;
use crate::http::Resp;

static PROP_LOCK: Mutex<()> = Mutex::new(());

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/devai/snapshot" => r_devai_snapshot,
        "/api/devai/template" => r_devai_template,
        "/api/devai/proposal" => r_devai_proposal,
        _ => return None,
    })
}

fn sha_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn now_z() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn who_of(c: &Ctx<'_>) -> String {
    let n = c.client.get("name").and_then(Value::as_str).unwrap_or("");
    if n.is_empty() {
        "super_admin".into()
    } else {
        n.into()
    }
}

fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(x) if crate::util::truthy(Some(x)) => crate::util::py_str(x),
        _ => String::new(),
    }
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ---- tar ----------------------------------------------------------------------------------------------------

pub struct Member {
    pub name: String,
    pub kind: u8,
    pub data: Vec<u8>,
}

impl Member {
    pub fn is_file(&self) -> bool {
        matches!(self.kind, b'0' | 0 | b'7')
    }
}

fn octal(field: &[u8]) -> Result<u64, String> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        let mut n: u64 = 0;
        for (i, b) in field.iter().enumerate() {
            n = (n << 8) | (if i == 0 { b & 0x7f } else { *b }) as u64;
        }
        return Ok(n);
    }
    let s: String = field
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| *b as char)
        .collect();
    let s = s.trim();
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| "invalid header".to_string())
}

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

/// Чтение tar (ustar, pax, GNU longname) -> члены архива без служебных заголовков.
pub fn tar_read(data: &[u8]) -> Result<Vec<Member>, String> {
    if data.is_empty() {
        return Err("empty file".into());
    }
    let mut out = vec![];
    let mut pos = 0;
    let mut next_name: Option<String> = None;
    let mut first = true;
    while pos + 512 <= data.len() || first {
        if pos + 512 > data.len() {
            return Err("truncated header".into());
        }
        let h = &data[pos..pos + 512];
        if h.iter().all(|b| *b == 0) {
            if first {
                return Err("empty file".into());
            }
            break;
        }
        let stored: u64 = octal(&h[148..156])?;
        let sum: u64 = h
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    *b as u64
                }
            })
            .sum();
        if stored != sum {
            return Err(if first {
                "invalid header".into()
            } else {
                "bad checksum".into()
            });
        }
        first = false;
        let size = octal(&h[124..136])? as usize;
        let kind = h[156];
        let mut name = cstr(&h[0..100]);
        if &h[257..262] == b"ustar" {
            let prefix = cstr(&h[345..500]);
            if !prefix.is_empty() {
                name = format!("{prefix}/{name}");
            }
        }
        let start = pos + 512;
        let end = start.checked_add(size).ok_or("unexpected end of data")?;
        if end > data.len() {
            return Err("unexpected end of data".into());
        }
        let body = &data[start..end];
        pos = start + size.div_ceil(512) * 512;
        match kind {
            b'x' | b'X' => {
                let mut rest = body;
                while !rest.is_empty() {
                    let sp = rest
                        .iter()
                        .position(|b| *b == b' ')
                        .ok_or("invalid header")?;
                    let len: usize = std::str::from_utf8(&rest[..sp])
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or("invalid header")?;
                    if len <= sp || len > rest.len() {
                        return Err("invalid header".into());
                    }
                    let rec = &rest[sp + 1..len];
                    let rec = rec.strip_suffix(b"\n").unwrap_or(rec);
                    if let Some(v) = rec.strip_prefix(b"path=") {
                        next_name = Some(String::from_utf8_lossy(v).into_owned());
                    }
                    rest = &rest[len..];
                }
            }
            b'g' => {}
            b'L' => next_name = Some(cstr(body)),
            _ => {
                if let Some(n) = next_name.take() {
                    name = n;
                }
                out.push(Member {
                    name,
                    kind,
                    data: body.to_vec(),
                });
            }
        }
    }
    Ok(out)
}

/// Запись tar как у Python `tarfile` (PAX_FORMAT, короткие ASCII-имена): права 0444, заданный mtime.
pub fn tar_write(files: &[(String, &[u8])], mtime: i64) -> Vec<u8> {
    let mut out = vec![];
    for (name, data) in files {
        let mut h = [0u8; 512];
        let put =
            |h: &mut [u8; 512], off: usize, s: &[u8]| h[off..off + s.len()].copy_from_slice(s);
        put(&mut h, 0, name.as_bytes());
        put(&mut h, 100, b"0000444\0");
        put(&mut h, 108, b"0000000\0");
        put(&mut h, 116, b"0000000\0");
        put(&mut h, 124, format!("{:011o}\0", data.len()).as_bytes());
        put(&mut h, 136, format!("{:011o}\0", mtime.max(0)).as_bytes());
        put(&mut h, 148, b"        ");
        h[156] = b'0';
        put(&mut h, 257, b"ustar\x0000");
        put(&mut h, 329, b"0000000\0");
        put(&mut h, 337, b"0000000\0");
        let sum: u32 = h.iter().map(|b| *b as u32).sum();
        put(&mut h, 148, format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(data);
        let pad = (512 - data.len() % 512) % 512;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    out.extend([0u8; 1024]);
    let rec = 10240;
    let pad = (rec - out.len() % rec) % rec;
    out.extend(std::iter::repeat_n(0u8, pad));
    out
}

// ---- снапшот вводных (devai_snapshot.py) ----------------------------------------------------------------------

const NODE_FIELDS: [&str; 7] = [
    "name", "hardware", "kind", "model", "enabled", "status", "vision",
];
const CPU_FIELDS: [&str; 3] = ["name", "percent", "cores"];
const RAM_FIELDS: [&str; 3] = ["total_gb", "used_gb", "percent"];
const GPU_FIELDS: [&str; 7] = [
    "index",
    "name",
    "mem_total_mb",
    "mem_used_mb",
    "mem_percent",
    "util_percent",
    "unified",
];
const FIT_FIELDS: [&str; 9] = [
    "class",
    "profile",
    "vram_gb",
    "ram_gb",
    "unified",
    "gpu",
    "bandwidth_gbs",
    "best_model",
    "kind",
];
const FIT_MODEL_FIELDS: [&str; 10] = [
    "id",
    "params_b",
    "quant",
    "weights_gb",
    "kv_gb",
    "total_gb",
    "budget_gb",
    "fit",
    "est_tok_s",
    "quality",
];
const FORBIDDEN_KEY: [&str; 28] = [
    "pass",
    "secret",
    "token",
    "key",
    "hmac",
    "private",
    "cert",
    "pin",
    "prompt",
    "role",
    "thread",
    "chat",
    "message",
    "endpoint",
    "url",
    "ip",
    "addr",
    "host",
    "cidr",
    "tailscale",
    "session",
    "cookie",
    "auth",
    "security",
    "shield",
    "synapse",
    "sky",
    "admin",
];
const ALLOWED_KEYS: [&str; 4] = [
    "max_tokens",
    "critique_max_tokens",
    "pipeline",
    "pipeline_context_chars",
];
const ID_MAPS: [&str; 3] = ["$.nodes", "$.telemetry.nodes", "$.fit"];
const CODE_EXT: [&str; 22] = [
    ".py",
    ".js",
    ".mjs",
    ".html",
    ".css",
    ".md",
    ".txt",
    ".ps1",
    ".cmd",
    ".bat",
    ".sh",
    ".yml",
    ".yaml",
    ".ini",
    ".cfg",
    ".toml",
    ".spec",
    ".png",
    ".ico",
    ".svg",
    ".webmanifest",
    ".json",
];
const CODE_NAMES: [&str; 6] = [
    ".gitignore",
    ".gitattributes",
    ".editorconfig",
    "LICENSE",
    "Makefile",
    "Dockerfile",
];
const CODE_EXCLUDE: [&str; 5] = [
    ".agent-sync",
    "android",
    "arma3_mod",
    "desktop",
    "docs/evidence",
];
const CODE_JSON_KEY: [&str; 13] = [
    "thread", "chat", "message", "role", "prompt", "passw", "secret", "token", "session",
    "private", "hmac", "owner", "cookie",
];
const CODE_JSON_ALLOWED: [&str; 3] = ["input_tokens", "output_tokens", "max_tokens"];

/// Начало заголовка PEM; собирается по частям, чтобы исходник хаба сам не попадал под проверку.
fn pem_begin() -> String {
    ["-----", "BEGIN "].concat()
}

/// `-----BEGIN [A-Z ]*PRIVATE KEY-----` в тексте.
fn has_private_pem(text: &[u8]) -> bool {
    let begin = pem_begin().into_bytes();
    let tail = ["PRIVATE", " KEY-----"].concat().into_bytes();
    let mut i = 0;
    while let Some(p) = find(&text[i..], &begin) {
        let start = i + p + begin.len();
        let mut j = start;
        while j < text.len() && (text[j].is_ascii_uppercase() || text[j] == b' ') {
            j += 1;
        }
        // [A-Z ]* с возвратом: «PRIVATE KEY-----» начинается где-то внутри захваченного участка
        if (start..=j).any(|k| text[k..].starts_with(&tail)) {
            return true;
        }
        i = i + p + 1;
    }
    false
}

fn has_cert_pem(text: &[u8]) -> bool {
    find(
        text,
        [pem_begin().as_str(), "CERTIFICATE-----"]
            .concat()
            .as_bytes(),
    )
    .is_some()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return if needle.is_empty() { Some(0) } else { None };
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn scalar(v: &Value) -> bool {
    !v.is_object() && !v.is_array()
}

fn pick(src: Option<&Value>, fields: &[&str]) -> Value {
    let mut out = Map::new();
    if let Some(m) = src.and_then(Value::as_object) {
        for f in fields {
            if let Some(v) = m.get(*f).filter(|v| scalar(v)) {
                out.insert((*f).into(), v.clone());
            }
        }
    }
    Value::Object(out)
}

fn hw(d: Option<&Value>) -> Value {
    let e = json!({});
    let d = d.filter(|x| x.is_object()).unwrap_or(&e);
    json!({"online": crate::util::truthy(d.get("online")),
        "platform": d.get("platform").and_then(Value::as_str).unwrap_or(""),
        "cpu": pick(d.get("cpu"), &CPU_FIELDS), "ram": pick(d.get("ram"), &RAM_FIELDS),
        "gpus": d.get("gpus").and_then(Value::as_array).into_iter().flatten().filter(|g| g.is_object())
            .map(|g| pick(Some(g), &GPU_FIELDS)).collect::<Vec<_>>()})
}

fn filter_fit(recs: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for (k, rec) in recs {
        let mut r = pick(Some(rec), &FIT_FIELDS);
        r["fits"] = rec
            .get("fits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|f| f.is_object())
            .map(|f| pick(Some(f), &FIT_MODEL_FIELDS))
            .collect::<Vec<_>>()
            .into();
        out.insert(k.clone(), r);
    }
    Value::Object(out)
}

fn filter_modes(settings: &Value) -> Value {
    let llm = [
        "max_tokens",
        "temperature",
        "top_p",
        "reasoning_effort",
        "timeout_s",
        "stream",
        "history_turns",
        "pipeline_context_chars",
        "force_language",
    ];
    let council = [
        "rounds",
        "draft_chars",
        "critique_chars",
        "critique_max_tokens",
    ];
    let files = ["max_mb", "per_file_chars", "total_chars", "history_chars"];
    let steps = match settings.get("pipeline") {
        Some(Value::Array(a)) => a.len(),
        Some(Value::Object(m)) => m.len(),
        Some(Value::String(s)) => s.chars().count(),
        _ => 0,
    };
    json!({"llm": pick(settings.get("llm"), &llm), "council": pick(settings.get("council"), &council),
        "files": pick(settings.get("files"), &files), "pipeline": {"steps": steps}})
}

fn forbidden_key(k: &str) -> bool {
    let low = k.to_lowercase();
    FORBIDDEN_KEY.iter().any(|w| low.contains(w))
}

/// `audit_payload(obj, secrets, path)`.
fn audit_payload(obj: &Value, secrets: &[String], path: &str) -> Result<(), String> {
    match obj {
        Value::Object(m) => {
            for (k, v) in m {
                if !ID_MAPS.contains(&path)
                    && !ALLOWED_KEYS.contains(&k.as_str())
                    && forbidden_key(k)
                {
                    return Err(format!("запрещённое поле {path}.{k}"));
                }
                audit_payload(v, secrets, &format!("{path}.{k}"))?;
            }
        }
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                audit_payload(v, secrets, &format!("{path}[{i}]"))?;
            }
        }
        Value::String(s) => {
            if has_private_pem(s.as_bytes()) || has_cert_pem(s.as_bytes()) {
                return Err(format!("PEM в {path}"));
            }
            if secrets
                .iter()
                .any(|x| x.chars().count() >= 6 && s.contains(x.as_str()))
            {
                return Err(format!("значение секрета в {path}"));
            }
        }
        _ => {}
    }
    Ok(())
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `FORBIDDEN_CODE_PATH.search(name)`.
fn forbidden_code_path(name: &str) -> bool {
    let low = name.to_lowercase();
    if low.starts_with("data/") {
        return true;
    }
    let base = low.rsplit('/').next().unwrap_or("");
    for w in [
        "threads",
        "thread",
        "roles",
        "role",
        "secrets",
        "secret",
        "sessions",
        "session",
        "passwords",
        "password",
        "keys",
        "users",
    ] {
        if let Some(rest) = base.strip_prefix(w) {
            if rest == ".json" {
                return true;
            }
            if let Some(mid) = rest.strip_prefix('.').and_then(|r| r.strip_suffix(".json")) {
                if !mid.is_empty() && mid.chars().all(|c| word_char(c) || c == '.' || c == '-') {
                    return true;
                }
            }
        }
    }
    if base == "synapse.key" {
        return true;
    }
    [".pem", ".key", ".crt", ".cer", ".p12", ".pfx", ".jks"]
        .iter()
        .any(|e| low.ends_with(e))
}

fn json_keys(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                out.push(k.clone());
                json_keys(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| json_keys(x, out)),
        _ => {}
    }
}

fn fixture_json(name: &str) -> bool {
    let parts: Vec<&str> = name.rsplitn(2, '/').collect();
    if parts.len() != 2 {
        return false;
    }
    let (base, dir) = (parts[0], parts[1]);
    (dir == "tests" || dir.ends_with("/tests"))
        && base.strip_suffix(".fixtures.json").is_some_and(|p| {
            !p.is_empty() && p.chars().all(|c| word_char(c) || c == '.' || c == '-')
        })
}

/// `audit_code_paths(code)`.
fn audit_code_paths(members: &[Member]) -> Result<(), String> {
    let mut bad: Vec<String> = vec![];
    for m in members.iter().filter(|m| m.is_file()) {
        let name = &m.name;
        let base = name.rsplit('/').next().unwrap_or("");
        let ext = if base.trim_start_matches('.').contains('.') {
            format!(".{}", base.rsplit('.').next().unwrap_or("").to_lowercase())
        } else {
            String::new()
        };
        if forbidden_code_path(name)
            || (!CODE_EXT.contains(&ext.as_str()) && !CODE_NAMES.contains(&base))
        {
            bad.push(name.clone());
            continue;
        }
        if ext == ".json" || ext == ".webmanifest" {
            let text = String::from_utf8_lossy(&m.data);
            let strict = std::str::from_utf8(&m.data).is_ok();
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            let parsed = if strict {
                serde_json::from_str::<Value>(&crate::util::py_json_compat(text, false)).ok()
            } else {
                None
            };
            let Some(obj) = parsed else {
                bad.push(name.clone());
                continue;
            };
            let mut keys = vec![];
            json_keys(&obj, &mut keys);
            let hit = keys.iter().any(|k| {
                let low = k.to_lowercase();
                !CODE_JSON_ALLOWED.contains(&k.as_str())
                    && CODE_JSON_KEY.iter().any(|w| low.contains(w))
            });
            if !fixture_json(name) && hit {
                bad.push(name.clone());
            }
        }
    }
    if !bad.is_empty() {
        bad.sort();
        let n = bad.len();
        bad.truncate(5);
        return Err(format!("рабочие данные в коде ({n}): {}", bad.join(", ")));
    }
    Ok(())
}

/// `json.dumps(line)[1:-1]` (ensure_ascii=True).
fn json_inner_ascii(s: &str) -> String {
    let j = tpl::ascii_json(&serde_json::to_string(s).unwrap_or_default());
    // serde_json пишет управляющие символы как \u001f, Python — так же; '/' не экранируют оба
    j[1..j.len() - 1].to_string()
}

/// `private_fragments(values)`.
fn private_fragments(values: &[String]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = vec![];
    for v in values {
        let mut best = String::new();
        for l in tpl::splitlines(v) {
            let l = l.trim();
            if l.chars().count() > best.chars().count() {
                best = l.to_string();
            }
        }
        let line: String = best.chars().take(120).collect();
        if line.chars().count() >= 20 {
            for f in [
                line.clone().into_bytes(),
                json_inner_ascii(&line).into_bytes(),
            ] {
                if !out.contains(&f) {
                    out.push(f);
                }
            }
        }
    }
    out
}

fn walk_strings(v: &Value, acc: &mut Vec<String>) {
    match v {
        Value::Object(m) => m.values().for_each(|x| walk_strings(x, acc)),
        Value::Array(a) => a.iter().for_each(|x| walk_strings(x, acc)),
        Value::String(s) => acc.push(s.clone()),
        _ => {}
    }
}

/// `_hub_secret_values()`.
fn hub_secret_values(app: &App) -> Vec<String> {
    let mut vals = vec![];
    let token = app.settings().pointer("/telemetry/agent_token").cloned();
    {
        let sec = app.sec();
        let d = &sec.data;
        if let Some(p) = d.get("passwords").and_then(Value::as_object) {
            for rec in p.values().filter(|r| r.is_object()) {
                walk_strings(
                    &json!([text_of(rec.get("salt")), text_of(rec.get("hash"))]),
                    &mut vals,
                );
            }
        }
        walk_strings(
            &json!([
                text_of(d.get("agent_secret")),
                text_of(d.get("synapse_key"))
            ]),
            &mut vals,
        );
        for s in ["sessions", "install_tokens", "pair_codes"] {
            if let Some(m) = d.get(s).and_then(Value::as_object) {
                vals.extend(m.keys().cloned());
            }
        }
    }
    if let Some(t) = token.filter(|t| crate::util::truthy(Some(t))) {
        walk_strings(&t, &mut vals);
    }
    if let Ok(raw) = std::fs::read(app.data_dir.join("sky").join("keys.json")) {
        let t = String::from_utf8_lossy(&raw);
        if let Ok(v) = serde_json::from_str::<Value>(t.strip_prefix('\u{feff}').unwrap_or(&t)) {
            walk_strings(&v, &mut vals);
        }
    }
    vals.sort();
    vals.dedup();
    vals.retain(|v| v.chars().count() >= 12);
    vals
}

/// `_hub_private_values()`: живые чаты, промпты/роли узлов и пользовательские роли (кроме встроенных текстов).
fn hub_private_values(app: &App) -> Vec<String> {
    let mut vals = vec![];
    {
        let inner = app.threads.lock();
        for t in inner.threads.values() {
            let mut items = vec![t.get("title").cloned().unwrap_or(Value::Null)];
            for m in t
                .get("messages")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if m.is_object() && m.get("role").and_then(Value::as_str) == Some("user") {
                    items.push(m.get("content").cloned().unwrap_or(Value::Null));
                }
            }
            walk_strings(&Value::Array(items), &mut vals);
        }
    }
    {
        let cfg = app.cfg();
        for n in cfg.nodes.values() {
            walk_strings(&json!([n.get("system_prompt"), n.get("role")]), &mut vals);
        }
    }
    if let Ok(raw) = std::fs::read(app.data_dir.join("roles_custom.json")) {
        if let Ok(v) = serde_json::from_slice::<Value>(&raw) {
            for r in v
                .get("roles")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|r| r.is_object())
            {
                walk_strings(
                    &json!([[
                        r.get("prompt").cloned().unwrap_or(Value::Null),
                        r.get("description").cloned().unwrap_or(Value::Null)
                    ]]),
                    &mut vals,
                );
            }
        }
    }
    let mut builtin = vec![];
    let lib: Value =
        serde_json::from_str(include_str!("../../../defaults/library.json")).unwrap_or_default();
    walk_strings(
        lib.pointer("/value/roles").unwrap_or(&Value::Null),
        &mut builtin,
    );
    walk_strings(&Value::Object(crate::config::default_nodes()), &mut builtin);
    vals.sort();
    vals.dedup();
    vals.retain(|v| !builtin.contains(v));
    vals
}

fn git_out(app: &App, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut c = Command::new("git");
    c.arg("-C").arg(&app.base).args(args);
    match crate::net::run_timeout(c, Duration::from_secs(120)) {
        Some(o) if o.status.success() => Ok(o.stdout),
        Some(o) => Err(format!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        None => Err(format!("git {}: не запустился или превысил время", args[0])),
    }
}

enum SnapErr {
    Leak(String),
    Fail(String),
}

/// `devai_state()` + `filter_telemetry(snapshot, nodes)`: срез телеметрии (железо и загрузка, без hostname, сети и
/// ошибок) и `{узел: recommend_node(hw, models, kind)}` для узлов онлайн. -> (телеметрия, fit до фильтра полей).
fn telemetry_and_fit(app: &App, nodes: &Map<String, Value>) -> (Value, Map<String, Value>) {
    let snap = crate::telemetry::snapshot();
    let mut tnodes = Map::new();
    for k in nodes.keys() {
        if let Some(d) = snap.pointer("/nodes").and_then(|n| n.get(k)) {
            tnodes.insert(k.clone(), hw(Some(d)));
        }
    }
    let ts = match snap.get("ts") {
        Some(v) if crate::util::truthy(Some(v)) => v.clone(),
        _ => json!(""),
    };
    let telemetry = json!({"ts": ts, "hub": hw(snap.get("host")), "nodes": tnodes});
    let mut fit = Map::new();
    for k in nodes.keys() {
        let hwv = crate::telemetry::hardware_for(k);
        if !crate::util::truthy(hwv.get("online")) {
            continue;
        }
        let models = crate::admin_models::list_node_models(app, k, false)
            .get("models")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let kind = app
            .cfg()
            .nodes
            .get(k)
            .and_then(|n| n.get("kind"))
            .cloned()
            .unwrap_or(json!(""));
        fit.insert(
            k.clone(),
            crate::telemetry::recommend_node(&hwv, &models, &kind),
        );
    }
    (telemetry, fit)
}

/// `devaisnap.build(state, out_dir, ...)`.
fn build_snapshot(
    app: &App,
    who: &str,
    template: &str,
    plan: Option<Value>,
    secrets: &[String],
    private: &[String],
) -> Result<Value, SnapErr> {
    let leak = SnapErr::Leak;
    let now = crate::util::now();
    let created = now_z();
    let (nodes, settings) = {
        let cfg = app.cfg();
        (
            crate::nodes::nodes_public(&cfg.nodes, &cfg.settings),
            cfg.settings.clone(),
        )
    };
    let mut fnodes = Map::new();
    for (k, v) in nodes.as_object().into_iter().flatten() {
        fnodes.insert(k.clone(), pick(Some(v), &NODE_FIELDS));
    }
    let (telemetry, fit) = telemetry_and_fit(app, &fnodes);
    let mut files: Vec<(String, Value)> = vec![
        ("state/nodes.json".into(), json!({"nodes": fnodes})),
        (
            "state/telemetry.json".into(),
            json!({"telemetry": telemetry}),
        ),
        ("state/fit.json".into(), json!({"fit": filter_fit(&fit)})),
        (
            "state/modes.json".into(),
            json!({"modes": filter_modes(&settings)}),
        ),
    ];
    if let Some(p) = plan {
        files.push(("template.json".into(), p));
    }
    let mut blobs: Vec<(String, Vec<u8>)> = vec![];
    for (name, obj) in &files {
        audit_payload(obj, secrets, "$").map_err(leak)?;
        blobs.push((name.clone(), tpl::canon_pretty(obj)));
    }
    let commit =
        String::from_utf8_lossy(&git_out(app, &["rev-parse", "HEAD"]).map_err(SnapErr::Fail)?)
            .trim()
            .to_string();
    let mut args: Vec<String> = ["archive", "--format=tar", "HEAD", "--", "."]
        .iter()
        .map(|s| s.to_string())
        .collect();
    args.extend(CODE_EXCLUDE.iter().map(|p| format!(":(exclude){p}")));
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let code = git_out(app, &argv).map_err(SnapErr::Fail)?;
    let members = tar_read(&code).map_err(|e| SnapErr::Fail(format!("git archive: {e}")))?;
    audit_code_paths(&members).map_err(leak)?;
    if has_private_pem(&code) {
        return Err(leak("закрытый ключ PEM в коде".into()));
    }
    if secrets
        .iter()
        .any(|s| s.chars().count() >= 6 && find(&code, s.as_bytes()).is_some())
    {
        return Err(leak("значение секрета в коде".into()));
    }
    let frags = private_fragments(private);
    if !frags.is_empty() {
        for m in members.iter().filter(|m| m.is_file()) {
            if frags.iter().any(|f| find(&m.data, f).is_some()) {
                return Err(leak(format!("данные чатов/ролей хаба в коде: {}", m.name)));
            }
        }
    }
    blobs.push(("code.tar".into(), code));
    blobs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut fmeta = Map::new();
    for (n, b) in &blobs {
        fmeta.insert(n.clone(), json!({"sha256": sha_hex(b), "bytes": b.len()}));
    }
    let head = json!({"format": "blackfox-devai-inputs/1", "created_at": created, "commit": commit, "who": who,
        "template": template});
    audit_payload(&head, secrets, "$").map_err(leak)?;
    let mut manifest = head.clone();
    manifest["files"] = Value::Object(fmeta.clone());
    let man = tpl::canon_pretty(&manifest);
    let mut entries: Vec<(String, &[u8])> = vec![("MANIFEST.json".into(), &man)];
    entries.extend(blobs.iter().map(|(n, b)| (n.clone(), b.as_slice())));
    let data = tar_write(&entries, now as i64);
    let digest = sha_hex(&data);
    let dir = snap_dir(app);
    std::fs::create_dir_all(&dir).map_err(|e| SnapErr::Fail(e.to_string()))?;
    let fname = format!("devai-inputs-{}.tar", created.replace([':', '-'], ""));
    let path = dir.join(&fname);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &data)
        .and_then(|_| std::fs::rename(&tmp, &path))
        .and_then(|_| {
            std::fs::write(
                dir.join(format!("{fname}.sha256")),
                format!("{digest}  {fname}\n"),
            )
        })
        .map_err(|e| SnapErr::Fail(e.to_string()))?;
    Ok(
        json!({"file": fname, "sha256": digest, "created_at": created, "commit": commit, "bytes": data.len(),
        "files": fmeta}),
    )
}

fn snap_dir(app: &App) -> PathBuf {
    app.data_dir.join("devai").join("snapshots")
}

/// `devai_templates_section()`: раздел настроек (копия) со встроенными примерами.
fn templates_section(app: &App) -> Value {
    let mut cfg = app.cfg();
    let s = cfg
        .settings
        .as_object_mut()
        .map(|m| m.entry("devai_templates").or_insert(json!({})));
    let Some(sec) = s else {
        return json!({});
    };
    if tpl::seed(sec) {
        let out = sec.clone();
        let _ = cfg.save();
        return out;
    }
    sec.clone()
}

fn r_devai_snapshot(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let action = body
        .get("action")
        .filter(|a| crate::util::truthy(Some(a)))
        .cloned()
        .unwrap_or(json!("list"));
    let ip = c.ip().to_string();
    if action == "create" {
        let who = who_of(c);
        let mut template = clip(&text_of(body.get("template")), 80);
        let sec = templates_section(c.app);
        let rec = sec
            .pointer("/templates")
            .and_then(|t| t.get(&template))
            .and_then(Value::as_object)
            .cloned();
        if !template.is_empty() && rec.is_none() {
            c.app.audit(
                "devai_template_unknown",
                &ip,
                &clip(&template, 80),
                "super_admin",
            );
            return Resp::json(
                404,
                &json!({"error": format!("шаблон {template} не найден (имя без версии; пусто — снапшот без шаблона)")}),
            );
        }
        let mut plan = None;
        if let Some(rec) = &rec {
            let p = match tpl::instantiate(rec, body.get("params")) {
                Ok(p) => p,
                Err(e) => {
                    return Resp::json(400, &json!({"error": format!("шаблон {template}: {e}")}))
                }
            };
            let ver = crate::util::py_str(rec.get("version").unwrap_or(&Value::Null));
            if p["level"] == "approve" && body.get("approve") != Some(&json!(true)) {
                c.app.audit(
                    "devai_template_unapproved",
                    &ip,
                    &format!("{template}@v{ver}"),
                    "super_admin",
                );
                return Resp::json(
                    409,
                    &json!({"error": format!("шаблон {template} уровня approve: нужен approve: true"), "plan": p}),
                );
            }
            template = format!("{template}@v{ver}");
            plan = Some(p);
        }
        let secrets = hub_secret_values(c.app);
        let private = hub_private_values(c.app);
        return match build_snapshot(c.app, &who, &template, plan, &secrets, &private) {
            Err(SnapErr::Leak(e)) => {
                c.app
                    .audit("devai_snapshot_blocked", &ip, &e, "super_admin");
                Resp::json(409, &json!({"error": format!("снапшот не создан: {e}")}))
            }
            Err(SnapErr::Fail(e)) => {
                Resp::json(500, &c.app.internal_error(c.req, &e, "devai_snapshot"))
            }
            Ok(res) => {
                let sha = res["sha256"].as_str().unwrap_or("");
                c.app.audit(
                    "devai_snapshot",
                    &ip,
                    &format!(
                        "{} sha256={}",
                        res["file"].as_str().unwrap_or(""),
                        &sha[..16.min(sha.len())]
                    ),
                    "super_admin",
                );
                Resp::json(200, &json!({"status": "ok", "snapshot": res}))
            }
        };
    }
    if action == "list" {
        let dir = snap_dir(c.app);
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("devai-inputs-") && n.ends_with(".tar"))
            .collect();
        names.sort();
        names.reverse();
        names.truncate(50);
        let out: Vec<Value> = names
            .iter()
            .map(|n| {
                let p = dir.join(n);
                let side = std::fs::read_to_string(dir.join(format!("{n}.sha256")))
                    .ok()
                    .and_then(|t| t.split_whitespace().next().map(String::from))
                    .unwrap_or_default();
                json!({"file": n, "bytes": std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0), "sha256": side})
            })
            .collect();
        c.app.audit(
            "devai_snapshot_list",
            &ip,
            &format!("{} архив(ов)", out.len()),
            "super_admin",
        );
        return Resp::json(200, &json!({"snapshots": out}));
    }
    Resp::json(400, &json!({"error": "action: create | list"}))
}

fn r_devai_template(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let action = body
        .get("action")
        .filter(|a| crate::util::truthy(Some(a)))
        .cloned()
        .unwrap_or(json!("list"));
    let action = action.as_str().unwrap_or("\u{0}").to_string();
    let who = who_of(c);
    let ip = c.ip().to_string();
    let name = text_of(body.get("name"));
    let sec = templates_section(c.app);
    let items = sec
        .get("templates")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if action == "ops" {
        return Resp::json(200, &tpl::ops_info());
    }
    if action == "list" {
        let mut keys: Vec<&String> = items.keys().collect();
        keys.sort();
        let list: Vec<Value> = keys
            .iter()
            .filter_map(|k| items[*k].as_object().map(tpl::public))
            .collect();
        return Resp::json(200, &json!({"templates": list}));
    }
    let rec = items.get(&name).and_then(Value::as_object).cloned();
    if (action == "show" || action == "render") && rec.is_none() {
        return Resp::json(404, &json!({"error": "шаблон не найден"}));
    }
    let res: Result<Resp, String> = (|| match action.as_str() {
        "show" => Ok(Resp::json(
            200,
            &json!({"template": tpl::public(rec.as_ref().unwrap())}),
        )),
        "render" => Ok(Resp::json(
            200,
            &json!({"plan": tpl::instantiate(rec.as_ref().unwrap(), body.get("params"))?}),
        )),
        "save" | "rollback" => {
            let out = {
                let mut cfg = c.app.cfg();
                let Some(live) = cfg
                    .settings
                    .as_object_mut()
                    .map(|m| m.entry("devai_templates").or_insert(json!({})))
                else {
                    return Err("настройки недоступны".into());
                };
                let out = if action == "save" {
                    let mut spec = Map::new();
                    for k in ["title", "frame", "params", "limits"] {
                        spec.insert(k.into(), body.get(k).cloned().unwrap_or(Value::Null));
                    }
                    tpl::put(live, &name, &spec, &who, &text_of(body.get("note")))?
                } else {
                    let ver = body
                        .get("version")
                        .filter(|v| v.is_i64() || v.is_u64())
                        .and_then(Value::as_i64);
                    let Some(ver) = ver else {
                        return Ok(Resp::json(400, &json!({"error": "version: целое"})));
                    };
                    tpl::rollback(live, &name, ver, &who)?
                };
                let _ = cfg.save();
                out
            };
            c.app.audit(
                &format!("devai_template_{action}"),
                &ip,
                &format!(
                    "{name}@v{} level={}",
                    crate::util::py_str(&out["version"]),
                    crate::util::py_str(&out["level"])
                ),
                "super_admin",
            );
            Ok(Resp::json(200, &json!({"status": "ok", "template": out})))
        }
        _ => Ok(Resp::json(
            400,
            &json!({"error": "action: ops | list | show | save | rollback | render"}),
        )),
    })();
    match res {
        Ok(r) => r,
        Err(e) => {
            if action == "save" || action == "rollback" {
                c.app.audit(
                    "devai_template_rejected",
                    &ip,
                    &format!("{name}: {}", clip(&e, 160)),
                    "super_admin",
                );
            }
            Resp::json(400, &json!({"error": e}))
        }
    }
}

// ---- пакет предложения (devai_proposal.py) ---------------------------------------------------------------------

const PFORMAT: &str = "blackfox-devai-proposal/1";
const MAX_PACKAGE: usize = 8 * 1024 * 1024;
const REQUIRED: [&str; 3] = ["MANIFEST.json", "MANIFEST.sig", "proposal.diff"];
const PROP_ACTIONS: [&str; 7] = [
    "register_run",
    "import",
    "list",
    "show",
    "apply",
    "rollback",
    "reject",
];

fn max_file(name: &str) -> Option<usize> {
    Some(match name {
        "MANIFEST.json" => 256 * 1024,
        "MANIFEST.sig" => 256,
        "proposal.diff" => 6 * 1024 * 1024,
        "report.aml" | "report.md" => 512 * 1024,
        _ => return None,
    })
}

/// `RUN_RE`: `^r[0-9]{14}-[0-9a-f]{8}$`.
fn run_ok(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 24
        && b[0] == b'r'
        && b[1..15].iter().all(u8::is_ascii_digit)
        && b[15] == b'-'
        && b[16..]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

fn read_json_or(path: &Path, default: Value) -> Value {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(default)
}

/// `_write_json`: indent=2, sort_keys, через временный файл.
fn write_json(path: &Path, obj: &Value) -> Result<(), String> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_file_name(format!(
        "{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    std::fs::write(&tmp, tpl::canon_pretty(obj)).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn ed25519_public(seed: &[u8; 32]) -> Vec<u8> {
    use ring::signature::KeyPair;
    ring::signature::Ed25519KeyPair::from_seed_unchecked(seed)
        .map(|k| k.public_key().as_ref().to_vec())
        .unwrap_or_default()
}

fn ed25519_verify(public: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    public.len() == 32
        && sig.len() == 64
        && ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public)
            .verify(msg, sig)
            .is_ok()
}

struct Store {
    runs: PathBuf,
    keys: PathBuf,
    proposals: PathBuf,
    root: PathBuf,
}

fn store(app: &App) -> Store {
    let d = app.data_dir.join("devai");
    let root = std::env::var_os("BLACKFOX_DEVAI_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| app.base.clone());
    Store {
        runs: d.join("runs.json"),
        keys: d.join("runs"),
        proposals: d.join("proposals"),
        root,
    }
}

/// `new_run(...)`.
fn new_run(st: &Store, inputs_sha256: &str, template: &str, who: &str) -> Result<Value, String> {
    if inputs_sha256.len() != 64
        || !inputs_sha256
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("нужен SHA-256 архива вводных".into());
    }
    let run = format!(
        "r{}-{}",
        chrono::Utc::now().format("%Y%m%d%H%M%S"),
        crate::util::token_hex(4)
    );
    let raw = crate::util::random_bytes(32);
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&raw[..32]);
    let public = hex::encode(ed25519_public(&seed));
    let mut reg = read_json_or(&st.runs, json!({"runs": {}}));
    if !reg.get("runs").is_some_and(Value::is_object) {
        reg["runs"] = json!({});
    }
    let tpl_s = clip(template, 80);
    reg["runs"][&run] = json!({"public_key": public, "inputs_sha256": inputs_sha256, "template": tpl_s,
        "who": clip(who, 80), "created_at": now_z(), "proposal": ""});
    std::fs::create_dir_all(&st.keys).map_err(|e| e.to_string())?;
    let key_file = format!("{run}.key");
    let key = json!({"format": PFORMAT, "run": run, "inputs_sha256": inputs_sha256, "template": tpl_s,
        "seed": hex::encode(seed)});
    let text = tpl::ascii_json(&bf_proto::pyjson::to_string(&key).unwrap_or_default()) + "\n";
    std::fs::write(st.keys.join(&key_file), text).map_err(|e| e.to_string())?;
    crate::security::restrict(&st.keys.join(&key_file));
    write_json(&st.runs, &reg)?;
    Ok(
        json!({"run": run, "public_key": public, "inputs_sha256": inputs_sha256, "template": tpl_s,
        "key_file": key_file}),
    )
}

fn read_package(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if data.len() > MAX_PACKAGE {
        return Err(format!("пакет больше {} МиБ", MAX_PACKAGE / (1024 * 1024)));
    }
    let members = tar_read(data).map_err(|e| format!("не tar-архив: {e}"))?;
    let mut blobs: Vec<(String, Vec<u8>)> = vec![];
    for m in members {
        if !m.is_file() {
            return Err(format!("в пакете не файл: {}", m.name));
        }
        let Some(limit) = max_file(&m.name) else {
            return Err(format!("лишний файл в пакете: {}", clip(&m.name, 80)));
        };
        if blobs.iter().any(|(n, _)| *n == m.name) {
            return Err(format!("файл повторяется: {}", m.name));
        }
        if m.data.len() > limit {
            return Err(format!("{} слишком большой", m.name));
        }
        blobs.push((m.name, m.data));
    }
    for r in REQUIRED {
        if !blobs.iter().any(|(n, _)| n == r) {
            return Err(format!("нет {r}"));
        }
    }
    Ok(blobs)
}

#[derive(Debug)]
struct Patch {
    path: String,
    op: &'static str,
    hunks: Vec<(usize, Vec<String>, Vec<String>)>,
}

struct Checked {
    manifest: Value,
    sha256: String,
    diff: String,
    aml: String,
    report: String,
    patches: Vec<Patch>,
}

fn verify(data: &[u8], runs: &Path) -> Result<Checked, String> {
    let blobs = read_package(data)?;
    let get = |n: &str| {
        blobs
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.as_slice())
    };
    let manifest: Value = std::str::from_utf8(get("MANIFEST.json").unwrap_or_default())
        .ok()
        .and_then(|t| serde_json::from_str(&crate::util::py_json_compat(t, false)).ok())
        .ok_or("MANIFEST.json не JSON")?;
    if !manifest.is_object() || manifest.get("format").and_then(Value::as_str) != Some(PFORMAT) {
        return Err("неизвестный формат пакета".into());
    }
    let run = manifest
        .get("run")
        .and_then(Value::as_str)
        .filter(|r| run_ok(r));
    let Some(run) = run else {
        return Err("неверный идентификатор запуска".into());
    };
    let reg = read_json_or(runs, json!({}));
    let Some(rec) = reg
        .pointer("/runs")
        .and_then(|r| r.get(run))
        .filter(|r| crate::util::truthy(Some(r)))
    else {
        return Err("запуск не зарегистрирован в этом хабе".into());
    };
    let sig = std::str::from_utf8(get("MANIFEST.sig").unwrap_or_default())
        .ok()
        .and_then(|s| hex::decode(s.trim()).ok())
        .ok_or("подпись не hex")?;
    let public = hex::decode(rec.get("public_key").and_then(Value::as_str).unwrap_or(""))
        .unwrap_or_default();
    if !ed25519_verify(&public, get("MANIFEST.json").unwrap_or_default(), &sig) {
        return Err("подпись манифеста неверна".into());
    }
    if manifest.get("inputs_sha256") != rec.get("inputs_sha256") {
        return Err("пакет не относится к вводным этого запуска".into());
    }
    if manifest.get("template") != Some(rec.get("template").unwrap_or(&json!(""))) {
        return Err("шаблон пакета не совпадает с шаблоном запуска".into());
    }
    if crate::util::truthy(rec.get("proposal")) {
        return Err(format!(
            "предложение этого запуска уже импортировано ({})",
            crate::util::py_str(&rec["proposal"])
        ));
    }
    let payload: Vec<&(String, Vec<u8>)> = blobs
        .iter()
        .filter(|(n, _)| !n.starts_with("MANIFEST"))
        .collect();
    let files = manifest.get("files").and_then(Value::as_object);
    let same = files.is_some_and(|f| {
        f.len() == payload.len() && payload.iter().all(|(n, _)| f.contains_key(n))
    });
    if !same {
        return Err("состав пакета не совпадает с манифестом".into());
    }
    let files = files.unwrap();
    for (n, b) in &payload {
        let ok = files[n].is_object()
            && files[n].get("sha256").and_then(Value::as_str) == Some(sha_hex(b).as_str());
        if !ok {
            return Err(format!("хэш {n} не совпадает"));
        }
    }
    let mut text = Map::new();
    for (n, b) in &payload {
        let t = String::from_utf8(b.clone()).map_err(|_| "файлы пакета — не UTF-8".to_string())?;
        text.insert(n.clone(), json!(t));
    }
    let diff = text
        .get("proposal.diff")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let patches = parse_diff(&diff)?;
    Ok(Checked {
        manifest: manifest.clone(),
        sha256: sha_hex(data),
        aml: text
            .get("report.aml")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into(),
        report: text
            .get("report.md")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into(),
        diff,
        patches,
    })
}

fn clean_path(raw: &str) -> Result<Option<String>, String> {
    let p = raw.split('\t').next().unwrap_or("").trim();
    if p == "/dev/null" {
        return Ok(None);
    }
    let p = p
        .strip_prefix("a/")
        .or_else(|| p.strip_prefix("b/"))
        .unwrap_or(p);
    let parts: Vec<&str> = p.split('/').collect();
    if p.is_empty()
        || p.contains('\\')
        || p.contains(':')
        || p.starts_with('/')
        || parts.iter().any(|s| matches!(*s, "" | "." | ".."))
        || parts.iter().any(|s| s.to_lowercase() == ".git")
        || p.chars().any(|c| (c as u32) < 32)
    {
        return Err(format!(
            "недопустимый путь в патче: {}",
            py_repr(&clip(p, 120))
        ));
    }
    if !p.starts_with("atlas/") {
        return Err(format!("патч вне атласа: {}", clip(p, 120)));
    }
    Ok(Some(p.to_string()))
}

/// `_HUNK`: `^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@`.
fn hunk_header(ln: &str) -> Option<(usize, usize, usize)> {
    let rest = ln.strip_prefix("@@ -")?;
    let num = |s: &str| -> Option<(usize, usize)> {
        let n = s.bytes().take_while(u8::is_ascii_digit).count();
        (n > 0).then(|| (s[..n].parse().unwrap_or(usize::MAX), n))
    };
    let (ostart, n) = num(rest)?;
    let mut rest = &rest[n..];
    let mut olen = 1;
    if let Some(r) = rest.strip_prefix(',') {
        let (v, n) = num(r)?;
        olen = v;
        rest = &r[n..];
    }
    let rest = rest.strip_prefix(" +")?;
    let (_, n) = num(rest)?;
    let mut rest = &rest[n..];
    let mut nlen = 1;
    if let Some(r) = rest.strip_prefix(',') {
        let (v, n) = num(r)?;
        nlen = v;
        rest = &r[n..];
    }
    rest.starts_with(" @@").then_some((ostart, olen, nlen))
}

const FORBIDDEN_HDR: [&str; 10] = [
    "old mode",
    "new mode",
    "new file mode",
    "deleted file mode",
    "rename ",
    "copy ",
    "similarity",
    "dissimilarity",
    "GIT binary patch",
    "Binary files",
];

/// `parse_diff(text)`.
fn parse_diff(text: &str) -> Result<Vec<Patch>, String> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let mut patches: Vec<Patch> = vec![];
    let mut i = 0;
    while i < lines.len() {
        let ln = lines[i];
        if ln.starts_with("diff --git ") || ln.starts_with("index ") {
            i += 1;
            continue;
        }
        if ln == "new file mode 100644" || ln == "deleted file mode 100644" {
            i += 1;
            continue;
        }
        if FORBIDDEN_HDR.iter().any(|h| ln.starts_with(h)) {
            return Err(format!("в патче недопустимо: {}", clip(ln, 60)));
        }
        if let Some(old_raw) = ln.strip_prefix("--- ") {
            let Some(new_raw) = lines.get(i + 1).and_then(|l| l.strip_prefix("+++ ")) else {
                return Err("за '---' нет '+++'".into());
            };
            let (old, new) = (clean_path(old_raw)?, clean_path(new_raw)?);
            if old.is_none() && new.is_none() {
                return Err("пустой заголовок файла".into());
            }
            if old.is_some() && new.is_some() && old != new {
                return Err("переименования в патче недопустимы".into());
            }
            let path = new.clone().or(old.clone()).unwrap();
            if patches.iter().any(|p| p.path == path) {
                return Err(format!("файл дважды в патче: {path}"));
            }
            let op = if old.is_none() {
                "create"
            } else if new.is_none() {
                "delete"
            } else {
                "modify"
            };
            patches.push(Patch {
                path,
                op,
                hunks: vec![],
            });
            i += 2;
            continue;
        }
        if let Some((ostart, olen, nlen)) = hunk_header(ln) {
            let Some(cur) = patches.last_mut() else {
                return Err("часть патча без заголовка файла".into());
            };
            let (mut old, mut new): (Vec<String>, Vec<String>) = (vec![], vec![]);
            let (mut o, mut n) = (0, 0);
            i += 1;
            // last: 0 — нет, 1 — обе стороны, 2 — только old, 3 — только new
            let mut last = 0;
            while o < olen || n < nlen || (i < lines.len() && lines[i].starts_with("\\ ")) {
                if i >= lines.len() {
                    return Err(format!("патч обрывается: {}", cur.path));
                }
                let body = lines[i];
                let mut chars = body.chars();
                let tag = chars.next();
                let content = format!("{}\n", chars.as_str());
                match tag {
                    Some('\\') => {
                        if last == 0 {
                            return Err("'\\ No newline' не на месте".into());
                        }
                        if last == 1 || last == 2 {
                            if let Some(s) = old.last_mut() {
                                s.pop();
                            }
                        }
                        if last == 1 || last == 3 {
                            if let Some(s) = new.last_mut() {
                                s.pop();
                            }
                        }
                        last = 0;
                    }
                    Some(' ') if o < olen && n < nlen => {
                        old.push(content.clone());
                        new.push(content);
                        o += 1;
                        n += 1;
                        last = 1;
                    }
                    Some('-') if o < olen => {
                        old.push(content);
                        o += 1;
                        last = 2;
                    }
                    Some('+') if n < nlen => {
                        new.push(content);
                        n += 1;
                        last = 3;
                    }
                    _ => return Err(format!("битая часть патча: {}", cur.path)),
                }
                i += 1;
            }
            if let Some((ps, pold, _)) = cur.hunks.last() {
                if ostart < ps + pold.len() {
                    return Err(format!("части патча не по порядку: {}", cur.path));
                }
            }
            cur.hunks.push((ostart, old, new));
            continue;
        }
        return Err(format!(
            "непонятная строка патча: {}",
            py_repr(&clip(ln, 60))
        ));
    }
    if patches.is_empty() {
        return Err("патч пуст".into());
    }
    for p in &patches {
        if p.hunks.is_empty() {
            return Err(format!("нет изменений для {}", p.path));
        }
    }
    Ok(patches)
}

fn split_keep(text: &str) -> Vec<String> {
    let parts: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = parts[..parts.len() - 1]
        .iter()
        .map(|s| format!("{s}\n"))
        .collect();
    if let Some(l) = parts.last().filter(|l| !l.is_empty()) {
        out.push(l.to_string());
    }
    out
}

fn is_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| {
        if m.file_type().is_symlink() {
            return true;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 {
                return true;
            }
        }
        false
    })
}

/// `safe_target(root, rel)`.
fn safe_target(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut cur = root.to_path_buf();
    for part in rel.split('/') {
        cur = cur.join(part);
        if is_link(&cur) {
            return Err(format!("ссылка или junction на пути: {rel}"));
        }
    }
    let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let real = realpath(&cur);
    if !real.starts_with(&real_root) {
        return Err(format!("путь выходит за рабочее дерево: {rel}"));
    }
    if cur.exists() && !cur.is_file() {
        return Err(format!("не обычный файл: {rel}"));
    }
    Ok(cur)
}

/// `os.path.realpath` для пути, которого может не быть: существующий предок канонизируется, хвост дописывается.
fn realpath(p: &Path) -> PathBuf {
    let mut tail = vec![];
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(c) = std::fs::canonicalize(&cur) {
            let mut out = c;
            for t in tail.iter().rev() {
                out.push(t);
            }
            return out;
        }
        match (cur.file_name().map(|s| s.to_os_string()), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name);
                cur = parent.to_path_buf();
            }
            _ => return p.to_path_buf(),
        }
    }
}

struct Change {
    path: String,
    op: &'static str,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}

/// `apply_patch(root, patches)` — без записи.
fn apply_patch(root: &Path, patches: &[Patch]) -> Result<Vec<Change>, String> {
    let mut out = vec![];
    for p in patches {
        let f = safe_target(root, &p.path)?;
        let before = if f.exists() {
            std::fs::read(&f).ok()
        } else {
            None
        };
        let mut lines: Vec<String> = if p.op == "create" {
            if before.is_some() {
                return Err(format!("файл уже существует: {}", p.path));
            }
            vec![]
        } else {
            let Some(b) = &before else {
                return Err(format!("нет файла: {}", p.path));
            };
            let t = std::str::from_utf8(b).map_err(|_| format!("не текст UTF-8: {}", p.path))?;
            split_keep(t)
        };
        let mut delta: i64 = 0;
        for (ostart, old, new) in &p.hunks {
            let pos = (if old.is_empty() {
                *ostart as i64
            } else {
                *ostart as i64 - 1
            }) + delta;
            if pos < 0
                || pos as usize > lines.len()
                || lines.get(pos as usize..pos as usize + old.len()) != Some(old.as_slice())
            {
                return Err(format!(
                    "часть патча не ложится: {} строка {ostart}",
                    p.path
                ));
            }
            let pos = pos as usize;
            lines.splice(pos..pos + old.len(), new.iter().cloned());
            delta += new.len() as i64 - old.len() as i64;
        }
        let after = if p.op == "delete" {
            if !lines.is_empty() {
                return Err(format!("удаление не до конца: {}", p.path));
            }
            None
        } else {
            Some(lines.concat().into_bytes())
        };
        out.push(Change {
            path: p.path.clone(),
            op: p.op,
            before,
            after,
        });
    }
    Ok(out)
}

fn sha_opt(b: &Option<Vec<u8>>) -> Value {
    b.as_ref().map(|b| json!(sha_hex(b))).unwrap_or(Value::Null)
}

impl Store {
    fn dir(&self, pid: &str) -> Result<PathBuf, String> {
        if !run_ok(pid) {
            return Err("неверный id предложения".into());
        }
        Ok(self.proposals.join(pid))
    }

    fn meta(&self, pid: &str) -> Result<Value, String> {
        let m = read_json_or(&self.dir(pid)?.join("meta.json"), Value::Null);
        if m.is_null() {
            return Err("предложение не найдено".into());
        }
        Ok(m)
    }

    fn save_meta(&self, pid: &str, meta: &Value) -> Result<(), String> {
        write_json(&self.dir(pid)?.join("meta.json"), meta)
    }

    fn list(&self) -> Vec<Value> {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&self.proposals)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with('r'))
            .map(|e| e.path())
            .collect();
        dirs.sort();
        dirs.reverse();
        dirs.truncate(100);
        let mut out = vec![];
        for d in dirs {
            let m = read_json_or(&d.join("meta.json"), Value::Null);
            if crate::util::truthy(Some(&m)) {
                let mut r = Map::new();
                for k in [
                    "id",
                    "status",
                    "summary",
                    "template",
                    "imported_at",
                    "who",
                    "applied_at",
                    "rolled_back_at",
                    "sha256",
                ] {
                    r.insert(k.into(), m.get(k).cloned().unwrap_or(Value::Null));
                }
                r.insert(
                    "files".into(),
                    json!(m
                        .get("changes")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len)),
                );
                out.push(Value::Object(r));
            }
        }
        out
    }

    fn stage(&self, checked: &Checked, package: &[u8], who: &str) -> Result<Value, String> {
        let pid = checked.manifest["run"].as_str().unwrap_or("").to_string();
        let d = self.dir(&pid)?;
        if d.exists() {
            return Err("предложение уже импортировано".into());
        }
        let changes = apply_patch(&self.root, &checked.patches)?;
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        std::fs::write(d.join("package.tar"), package).map_err(|e| e.to_string())?;
        for c in &changes {
            if let Some(a) = &c.after {
                let dst = d.join("version").join(&c.path);
                if let Some(p) = dst.parent() {
                    std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                std::fs::write(&dst, a).map_err(|e| e.to_string())?;
            }
        }
        let man = &checked.manifest;
        let meta = json!({"id": pid, "status": "imported", "sha256": checked.sha256, "who": clip(who, 80),
            "imported_at": now_z(), "summary": clip(&text_of(man.get("summary")), 2000),
            "template": clip(&text_of(man.get("template")), 80), "inputs_sha256": man.get("inputs_sha256"),
            "usage": man.get("usage").filter(|u| crate::util::truthy(Some(u))).cloned().unwrap_or(json!({})),
            "limits": man.get("limits").filter(|u| crate::util::truthy(Some(u))).cloned().unwrap_or(json!({})),
            "changes": changes.iter().map(|c| json!({"path": c.path, "op": c.op, "before": sha_opt(&c.before),
                "after": sha_opt(&c.after)})).collect::<Vec<_>>()});
        self.save_meta(&pid, &meta)?;
        Ok(meta)
    }

    fn changes(meta: &Value) -> Vec<Value> {
        meta.get("changes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    fn check_tree(&self, meta: &Value, side: &str) -> Result<(), String> {
        for c in Self::changes(meta) {
            let path = c["path"].as_str().unwrap_or("");
            let f = safe_target(&self.root, path)?;
            let cur = if f.exists() {
                std::fs::read(&f).ok()
            } else {
                None
            };
            if sha_opt(&cur) != c[side] {
                return Err(format!("файл изменился: {path}"));
            }
        }
        Ok(())
    }

    fn write(&self, path: &str, data: Option<&[u8]>) -> Result<(), String> {
        let f = safe_target(&self.root, path)?;
        let Some(data) = data else {
            if f.exists() {
                std::fs::remove_file(&f).map_err(|e| e.to_string())?;
            }
            return Ok(());
        };
        if let Some(p) = f.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let tmp = f.with_file_name(format!(
            "{}.devai-tmp",
            f.file_name().unwrap_or_default().to_string_lossy()
        ));
        std::fs::write(&tmp, data)
            .and_then(|_| std::fs::rename(&tmp, &f))
            .map_err(|e| e.to_string())
    }

    fn swap(&self, meta: &Value, src: &SrcFn) -> Result<(), String> {
        let mut done: Vec<(String, Option<Vec<u8>>)> = vec![];
        let res = (|| {
            for c in Self::changes(meta) {
                let path = c["path"].as_str().unwrap_or("").to_string();
                let f = safe_target(&self.root, &path)?;
                done.push((
                    path.clone(),
                    if f.exists() {
                        std::fs::read(&f).ok()
                    } else {
                        None
                    },
                ));
                self.write(&path, src(&c)?.as_deref())?;
            }
            Ok(())
        })();
        if res.is_err() {
            for (path, data) in done.iter().rev() {
                let _ = self.write(path, data.as_deref());
            }
        }
        res
    }

    fn promote(&self, pid: &str, who: &str) -> Result<Value, String> {
        let d = self.dir(pid)?;
        let mut meta = self.meta(pid)?;
        let status = crate::util::py_str(&meta["status"]);
        if status != "imported" && status != "rolled_back" {
            return Err(format!("нельзя применить из статуса {status}"));
        }
        self.check_tree(&meta, "before")?;
        for c in Self::changes(&meta) {
            if !c["before"].is_null() {
                let path = c["path"].as_str().unwrap_or("");
                let dst = d.join("backup").join(path);
                if let Some(p) = dst.parent() {
                    std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                let data =
                    std::fs::read(safe_target(&self.root, path)?).map_err(|e| e.to_string())?;
                std::fs::write(&dst, data).map_err(|e| e.to_string())?;
            }
        }
        self.swap(&meta, &|c| {
            if c["after"].is_null() {
                Ok(None)
            } else {
                std::fs::read(d.join("version").join(c["path"].as_str().unwrap_or("")))
                    .map(Some)
                    .map_err(|e| e.to_string())
            }
        })?;
        meta["status"] = json!("applied");
        meta["applied_at"] = json!(now_z());
        meta["applied_by"] = json!(clip(who, 80));
        self.save_meta(pid, &meta)?;
        Ok(meta)
    }

    fn rollback(&self, pid: &str, who: &str) -> Result<Value, String> {
        let d = self.dir(pid)?;
        let mut meta = self.meta(pid)?;
        if meta["status"] != "applied" {
            return Err("откатывать нечего: предложение не применено".into());
        }
        self.check_tree(&meta, "after")?;
        self.swap(&meta, &|c| {
            if c["before"].is_null() {
                Ok(None)
            } else {
                std::fs::read(d.join("backup").join(c["path"].as_str().unwrap_or("")))
                    .map(Some)
                    .map_err(|e| e.to_string())
            }
        })?;
        meta["status"] = json!("rolled_back");
        meta["rolled_back_at"] = json!(now_z());
        meta["rolled_back_by"] = json!(clip(who, 80));
        self.save_meta(pid, &meta)?;
        Ok(meta)
    }

    fn reject(&self, pid: &str, who: &str) -> Result<Value, String> {
        let mut meta = self.meta(pid)?;
        if meta["status"] == "applied" {
            return Err("сначала откат".into());
        }
        meta["status"] = json!("rejected");
        meta["rejected_at"] = json!(now_z());
        meta["rejected_by"] = json!(clip(who, 80));
        self.save_meta(pid, &meta)?;
        Ok(meta)
    }
}

/// `_devai_proposal(action, body, who)` -> (код, ответ, строка для журнала); Err — отказ 409.
fn devai_proposal(
    app: &App,
    action: &str,
    body: &Value,
    who: &str,
) -> Result<(u16, Value, String), String> {
    let st = store(app);
    let pid = text_of(body.get("id"));
    match action {
        "register_run" => {
            let name = text_of(body.get("snapshot"));
            let side = snap_dir(app).join(format!("{name}.sha256"));
            let name_ok = name
                .strip_prefix("devai-inputs-")
                .and_then(|r| r.strip_suffix(".tar"))
                .is_some_and(|m| {
                    !m.is_empty()
                        && m.bytes()
                            .all(|b| b.is_ascii_digit() || b == b'T' || b == b'Z')
                });
            if !name_ok || !side.exists() {
                return Ok((404, json!({"error": "снапшот не найден"}), String::new()));
            }
            let sha = std::fs::read_to_string(&side)
                .ok()
                .and_then(|t| t.split_whitespace().next().map(String::from))
                .unwrap_or_default();
            let res = new_run(&st, &sha, &clip(&text_of(body.get("template")), 80), who)?;
            let detail = format!(
                "{} inputs={} template={}",
                res["run"].as_str().unwrap_or(""),
                &sha[..16.min(sha.len())],
                res["template"].as_str().unwrap_or("")
            );
            Ok((200, json!({"status": "ok", "run": res}), detail))
        }
        "import" => {
            let raw = text_of(body.get("package_b64"));
            let engine = base64::engine::GeneralPurpose::new(
                &base64::alphabet::STANDARD,
                base64::engine::GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
            );
            let Ok(package) = engine.decode(raw.as_bytes()) else {
                return Ok((
                    400,
                    json!({"error": "package_b64: не base64"}),
                    String::new(),
                ));
            };
            let checked = match verify(&package, &st.runs) {
                Ok(c) => c,
                Err(e) => {
                    return Ok((
                        400,
                        json!({"error": format!("пакет отклонён: {e}")}),
                        String::new(),
                    ))
                }
            };
            let meta = match st.stage(&checked, &package, who) {
                Ok(m) => m,
                Err(e) => {
                    return Ok((
                        400,
                        json!({"error": format!("пакет отклонён: {e}")}),
                        String::new(),
                    ))
                }
            };
            let id = meta["id"].as_str().unwrap_or("").to_string();
            let mut reg = read_json_or(&st.runs, json!({"runs": {}}));
            reg["runs"][&id]["proposal"] = json!(id);
            write_json(&st.runs, &reg)?;
            let sha = meta["sha256"].as_str().unwrap_or("");
            let detail = format!(
                "{id} sha256={} files={}",
                &sha[..16.min(sha.len())],
                meta["changes"].as_array().map_or(0, Vec::len)
            );
            Ok((
                200,
                json!({"status": "ok", "proposal": meta, "diff": checked.diff, "aml": checked.aml, "report": checked.report}),
                detail,
            ))
        }
        "list" => {
            let out = st.list();
            let n = out.len();
            Ok((200, json!({"proposals": out}), format!("{n} предложений")))
        }
        "show" => {
            let meta = st.meta(&pid)?;
            let raw = std::fs::read(st.proposals.join(&pid).join("package.tar"))
                .map_err(|e| e.to_string())?;
            let blobs = read_package(&raw)?;
            let dec = |n: &str| {
                blobs
                    .iter()
                    .find(|(k, _)| k == n)
                    .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
                    .unwrap_or_default()
            };
            Ok((
                200,
                json!({"proposal": meta, "diff": dec("proposal.diff"), "aml": dec("report.aml"), "report": dec("report.md")}),
                pid.clone(),
            ))
        }
        "apply" | "rollback" | "reject" => {
            let meta = match action {
                "apply" => st.promote(&pid, who)?,
                "rollback" => st.rollback(&pid, who)?,
                _ => st.reject(&pid, who)?,
            };
            Ok((200, json!({"status": "ok", "proposal": meta}), pid.clone()))
        }
        _ => Ok((
            400,
            json!({"error": format!("action: {}", PROP_ACTIONS.join(" | "))}),
            String::new(),
        )),
    }
}

fn r_devai_proposal(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let action = {
        let a = text_of(body.get("action"));
        if a.is_empty() {
            "list".to_string()
        } else {
            a
        }
    };
    let who = who_of(c);
    let (st, resp, detail) = {
        let _g = PROP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        devai_proposal(c.app, &action, body, &who)
            .unwrap_or_else(|e| (409, json!({"error": e}), String::new()))
    };
    let act = if PROP_ACTIONS.contains(&action.as_str()) {
        action.as_str()
    } else {
        "unknown"
    };
    if st == 200 {
        let ev = match act {
            "register_run" => "devai_run_registered".to_string(),
            "import" => "devai_proposal_imported".to_string(),
            a => format!("devai_proposal_{a}"),
        };
        c.app.audit(&ev, c.ip(), &detail, "super_admin");
    } else {
        let err = resp
            .get("error")
            .map(crate::util::py_str)
            .unwrap_or_default();
        c.app.audit(
            "devai_proposal_rejected",
            c.ip(),
            &clip(&format!("{act} {st}: {err}"), 240),
            "super_admin",
        );
    }
    Resp::json(st, &resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ed25519_rfc8032_vector() {
        // RFC 8032 §7.1, TEST 1
        let seed: [u8; 32] =
            hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .unwrap()
                .try_into()
                .unwrap();
        assert_eq!(
            hex::encode(ed25519_public(&seed)),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        let sig = hex::decode("e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b").unwrap();
        assert!(ed25519_verify(&ed25519_public(&seed), b"", &sig));
        assert!(!ed25519_verify(&ed25519_public(&seed), b"x", &sig));
    }

    #[test]
    fn tar_roundtrip() {
        let a = b"hello".to_vec();
        let t = tar_write(
            &[("MANIFEST.json".into(), &a), ("x.txt".into(), b"")],
            1_700_000_000,
        );
        assert_eq!(t.len() % 10240, 0);
        let m = tar_read(&t).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].name, "MANIFEST.json");
        assert_eq!(m[0].data, a);
        assert!(tar_read(b"").is_err());
        assert!(tar_read(&[7u8; 600]).is_err());
    }

    #[test]
    fn code_paths() {
        assert!(forbidden_code_path("data/x.py"));
        assert!(forbidden_code_path("a/roles.json"));
        assert!(forbidden_code_path("a/Threads.backup.json"));
        assert!(!forbidden_code_path("a/rolesx.json"));
        assert!(forbidden_code_path("synapse.key"));
        assert!(forbidden_code_path("x/c.PEM"));
        assert!(!forbidden_code_path("atlas/cluster/data/x.json"));
        assert!(fixture_json("atlas/tests/cluster.fixtures.json"));
        assert!(!fixture_json("atlas/tests/sub/.fixtures.json"));
        let pem = [pem_begin().as_str(), "RSA PRIVATE KEY-----"].concat();
        assert!(has_private_pem(pem.as_bytes()));
        assert!(has_private_pem(
            [pem_begin().as_str(), "PRIVATE KEY-----"]
                .concat()
                .as_bytes()
        ));
        assert!(!has_private_pem(
            [pem_begin().as_str(), "[A-Z ]*PRIVATE KEY-----"]
                .concat()
                .as_bytes()
        ));
    }

    #[test]
    fn diff_strict() {
        let d = "--- a/atlas/x.html\n+++ b/atlas/x.html\n@@ -1,2 +1,2 @@\n a\n-b\n+c\n";
        let p = parse_diff(d).unwrap();
        assert_eq!(p[0].hunks[0].1, vec!["a\n", "b\n"]);
        assert!(
            parse_diff("--- a/x.html\n+++ b/x.html\n@@ -1 +1 @@\n-a\n+b\n")
                .unwrap_err()
                .contains("вне атласа")
        );
        assert!(parse_diff("--- a/atlas/x\n+++ b/atlas/y\n")
            .unwrap_err()
            .contains("переименования"));
        assert!(parse_diff(
            "--- /dev/null\n+++ b/atlas/n\n@@ -0,0 +1 @@\n+z\n\\ No newline at end of file\n"
        )
        .is_ok());
        assert_eq!(hunk_header("@@ -3,4 +5 @@ ctx"), Some((3, 4, 1)));
        assert_eq!(split_keep("a\nb"), vec!["a\n", "b"]);
        assert!(run_ok("r20261002120000-0a1b2c3d") && !run_ok("../../secrets"));
    }

    #[test]
    fn payload_audit() {
        assert!(audit_payload(&json!({"nodes": {"pass1": {"name": "x"}}}), &[], "$").is_ok());
        assert!(audit_payload(&json!({"a": {"host": 1}}), &[], "$")
            .unwrap_err()
            .contains("$.a.host"));
        assert!(audit_payload(&json!({"m": {"pipeline": 1, "max_tokens": 2}}), &[], "$").is_ok());
        assert!(audit_payload(
            &json!({"x": ["abcdefsecretvalue"]}),
            &["secretvalue".into()],
            "$"
        )
        .unwrap_err()
        .contains("$.x[0]"));
    }
}
