//! Жизненный цикл узлов и установка агента (hub_parts/19_auth_security.py `r_install_token`, `r_pair_code`,
//! `r_node_pair`, `r_security_agent_secret`, `r_security_agent_check`, `r_security_retire_v1`; 20_enroll.py —
//! зачисление, hello/bye/renew, ротация, отзыв, перевод на v2; 17_http.py — раздача установщика и агента).
//!
//! Маршруты контура Shield (код зачисления, claim/complete, hello/bye/renew) — в `shield_enroll.rs`; ЦС и порт
//! контура — `shield.rs`, `shield_net.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::{is_super_admin_role, App};
use crate::exec::DangerCtx;
use crate::http::Resp;
use crate::nodes::resolve_telemetry;
use crate::util::{as_int, now, now_iso, str_or_empty, truthy};

const DEFAULTS: &str = include_str!("../../../defaults/enroll.json");
const LOOPBACK: [&str; 3] = ["127.0.0.1", "::1", "::ffff:127.0.0.1"];
const PAIR_ALPHABET: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

fn defaults() -> &'static Value {
    static D: OnceLock<Value> = OnceLock::new();
    D.get_or_init(|| {
        let v: Value = serde_json::from_str(DEFAULTS).expect("вшитые умолчания — корректный JSON");
        v["value"].clone()
    })
}

fn dstr(k: &str) -> &'static str {
    defaults()[k].as_str().unwrap_or("")
}

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/security/install_token" => r_install_token,
        "/api/security/pair_code" => r_pair_code,
        "/api/node/pair" => r_node_pair,
        "/api/security/agent_secret" => r_agent_secret,
        "/api/security/agent_check" => r_agent_check,
        "/api/security/retire_v1" => r_retire_v1,
        "/api/nodes/enroll_codes" => r_enroll_codes,
        "/api/nodes/enroll_code/revoke" => r_enroll_code_revoke,
        "/api/nodes/migrate" => r_nodes_migrate,
        "/api/nodes/rotate" => r_nodes_rotate,
        "/api/nodes/revoke" => r_nodes_revoke,
        "/api/node/test" => r_node_test,
        "/api/node/agent_status" => r_node_agent_status,
        _ => return None,
    })
}

pub fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    Some(match path {
        "/install-agent.ps1" | "/install-agent.sh" => get_installer,
        "/node_agent.py" | "/agent.py" => get_agent,
        "/api/speedtest" => get_speedtest,
        "/api/node/agent_status" => get_node_agent_status,
        _ => return None,
    })
}

// ---- общее ---------------------------------------------------------------------------------------------------

fn err(code: u16, msg: &str) -> Resp {
    Resp::json(code, &json!({"error": msg}))
}

fn text(code: u16, body: String) -> Resp {
    Resp::bytes(code, "text/plain; charset=utf-8", body.into_bytes())
}

pub(crate) fn locked_reply(wait: i64) -> Resp {
    Resp::json(
        429,
        &json!({"error": format!("Слишком много неудачных попыток. Повторите через {} мин.", wait / 60 + 1)}),
    )
}

fn locked_text(wait: i64) -> String {
    format!(
        "Слишком много неудачных попыток. Повторите через {} мин.",
        wait / 60 + 1
    )
}

pub(crate) fn internal(c: &Ctx<'_>, what: &str) -> Resp {
    Resp::json(500, &c.app.internal_error(c.req, what, ""))
}

/// `int(body.get(k) or default)`: число, строка с числом; иначе умолчание.
fn int_or(v: Option<&Value>, d: i64) -> i64 {
    if !truthy(v) {
        return d;
    }
    as_int(v).unwrap_or(d)
}

fn clip(s: &str, n: usize) -> String {
    crate::util::clip(s, n)
}

/// `q_int`: целый параметр query; не число — 400 «name: нужно целое число».
fn q_int(c: &Ctx<'_>, name: &str, d: i64, lo: i64, hi: i64) -> Result<i64, Resp> {
    let raw = c.req.q1(name);
    let raw = crate::security::py_strip(&raw);
    if raw.is_empty() {
        return Ok(d);
    }
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    if digits.is_empty() || digits.len() > 12 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(err(400, &format!("{name}: нужно целое число")));
    }
    let v: i64 = raw.parse().unwrap_or(d);
    Ok(v.clamp(lo, hi))
}

pub(crate) fn agent_port_default(app: &App) -> i64 {
    as_int(app.cfg().settings.pointer("/telemetry/agent_port")).unwrap_or(8766)
}

/// `is_hub_machine`: запрос с самой машины хаба по её сетевому адресу (не loopback).
pub(crate) fn is_hub_machine(ip: &str) -> bool {
    !LOOPBACK.contains(&ip) && crate::nodes::host_ips().contains(ip)
}

fn node_auth_mode(app: &App) -> String {
    let m = app
        .cfg()
        .settings
        .pointer("/security/node_auth/mode")
        .and_then(Value::as_str)
        .unwrap_or("dual")
        .to_string();
    if matches!(m.as_str(), "legacy" | "dual" | "v2_only") {
        m
    } else {
        "dual".into()
    }
}

/// `legacy_retired`: общий секрет кластера выведен (Э8) — прежние пути установки закрыты.
fn legacy_retired(app: &App) -> bool {
    node_auth_mode(app) == "v2_only"
}

fn retired_msg() -> &'static str {
    dstr("retired_msg")
}

fn shield_dir(app: &App) -> PathBuf {
    app.data_dir.join("shield")
}

/// `shield_on()` Python-хаба: контур включён в настройках и ЦС с сертификатом хаба на диске.
fn shield_configured(app: &App) -> bool {
    crate::shield::shield_on(app)
}

fn https(app: &App) -> bool {
    let s = app.settings();
    truthy(s.pointer("/security/tls/enabled"))
        && truthy(s.pointer("/security/tls/cert"))
        && truthy(s.pointer("/security/tls/key"))
}

// ---- отпечатки сертификата TLS (cert_pins) ------------------------------------------------------------------

/// Элемент DER: (тег, полный срез элемента, содержимое, остаток буфера).
type Der<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

fn der_item(buf: &[u8]) -> Option<Der<'_>> {
    let tag = *buf.first()?;
    let b1 = *buf.get(1)? as usize;
    let (len, hl) = if b1 < 0x80 {
        (b1, 2)
    } else {
        let n = b1 & 0x7f;
        if n == 0 || n > 4 {
            return None;
        }
        let mut l = 0usize;
        for i in 0..n {
            l = (l << 8) | *buf.get(2 + i)? as usize;
        }
        (l, 2 + n)
    };
    let end = hl.checked_add(len)?;
    if end > buf.len() {
        return None;
    }
    Some((tag, &buf[..end], &buf[hl..end], &buf[end..]))
}

/// (issuer, subject, SubjectPublicKeyInfo) из сертификата X.509 в DER.
fn cert_parts(der: &[u8]) -> Option<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    let (t, _, cert, _) = der_item(der)?;
    if t != 0x30 {
        return None;
    }
    let (t, _, tbs, _) = der_item(cert)?;
    if t != 0x30 {
        return None;
    }
    let mut rest = tbs;
    let mut items = vec![];
    while !rest.is_empty() && items.len() < 8 {
        let (tag, whole, _, r) = der_item(rest)?;
        items.push((tag, whole));
        rest = r;
    }
    let start = usize::from(items.first()?.0 == 0xa0);
    let f = |i: usize| items.get(start + i).map(|x| x.1.to_vec());
    // serial, signature, issuer, validity, subject, spki
    Some((f(2)?, f(4)?, f(5)?))
}

#[derive(Default, Clone)]
struct CertPins {
    self_signed: bool,
    sha256: String,
    spki: String,
}

/// `cert_pins()`: отпечаток SHA-256 и пин SPKI действующего сертификата хаба (для установки с пиннингом).
fn cert_pins(app: &App) -> Option<CertPins> {
    let cert = app
        .settings()
        .pointer("/security/tls/cert")
        .map(|v| str_or_empty(Some(v)))
        .unwrap_or_default();
    if cert.is_empty() {
        return None;
    }
    let p = Path::new(&cert);
    let pem = std::fs::read(p).ok()?;
    let mut out = CertPins {
        self_signed: p
            .file_name()
            .map(|n| n.to_string_lossy().contains("selfsigned"))
            .unwrap_or(false),
        ..Default::default()
    };
    if let Some(der) = bf_proto::shield::pem_to_der(&String::from_utf8_lossy(&pem)) {
        use base64::Engine;
        use sha2::Digest;
        out.sha256 = hex::encode_upper(sha2::Sha256::digest(&der));
        if let Some((issuer, subject, spki)) = cert_parts(&der) {
            out.self_signed = issuer == subject;
            out.spki =
                base64::engine::general_purpose::STANDARD.encode(sha2::Sha256::digest(&spki));
        }
    }
    Some(out)
}

// ---- одноразовые ключи установки и парные коды (security_store.py) ------------------------------------------

fn section<'a>(data: &'a mut Map<String, Value>, k: &str) -> &'a mut Map<String, Value> {
    if !data.get(k).is_some_and(Value::is_object) {
        data.insert(k.into(), json!({}));
    }
    data.get_mut(k).and_then(Value::as_object_mut).unwrap()
}

fn expires_of(r: &Value) -> f64 {
    crate::util::float_or0(r.get("expires"))
}

fn mins_left(r: &Value, t: f64) -> i64 {
    (((expires_of(r) - t) / 60.0).round_ties_even() as i64).max(0)
}

fn new_install_token(app: &App, minutes: i64, uses: i64, note: &str, ip: &str) -> String {
    let tok = crate::util::new_token(18);
    let mut s = app.sec();
    section(&mut s.data, "install_tokens").insert(
        tok.clone(),
        json!({"created": now_iso(), "expires": now() + (minutes * 60) as f64, "uses_left": uses.max(1),
               "note": crate::util::clip(note, 80), "by_ip": ip, "used_by": []}),
    );
    s.save_quiet();
    tok
}

/// `install_tokens()`: действующие ключи (истёкшие удаляются), новые первыми.
fn install_tokens(app: &App) -> Vec<Value> {
    let t = now();
    let mut s = app.sec();
    let toks = section(&mut s.data, "install_tokens");
    toks.retain(|_, r| expires_of(r) >= t);
    let mut rows: Vec<(String, Value)> = toks.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    rows.sort_by(|a, b| {
        let ca = a.1.get("created").and_then(Value::as_str).unwrap_or("");
        let cb = b.1.get("created").and_then(Value::as_str).unwrap_or("");
        cb.cmp(ca)
    });
    rows.into_iter()
        .map(|(k, r)| {
            json!({"id": k.chars().take(6).collect::<String>(), "token": k, "note": r.get("note").cloned().unwrap_or("".into()),
                   "created": r.get("created").cloned().unwrap_or(Value::Null), "uses_left": r.get("uses_left").cloned().unwrap_or(json!(1)),
                   "by_ip": r.get("by_ip").cloned().unwrap_or("".into()), "expires_in_min": mins_left(&r, t)})
        })
        .collect()
}

fn revoke_install_token(app: &App, tok: &str) -> bool {
    let mut s = app.sec();
    let gone = section(&mut s.data, "install_tokens").remove(tok).is_some();
    if gone {
        s.save_quiet();
    }
    gone
}

/// `use_install_token`: списывает одно использование. -> Err(причина отказа).
fn use_install_token(app: &App, tok: &str, ip: &str) -> Result<(), &'static str> {
    if tok.is_empty() {
        return Err("ключ установки не указан");
    }
    let mut s = app.sec();
    let toks = section(&mut s.data, "install_tokens");
    let Some(rec) = toks.get_mut(tok) else {
        return Err("ключ установки неизвестен или уже использован");
    };
    let expired = expires_of(rec) < now();
    if expired {
        toks.remove(tok);
    } else {
        let left = as_int(rec.get("uses_left")).unwrap_or(1) - 1;
        rec["uses_left"] = json!(left);
        if !rec.get("used_by").is_some_and(Value::is_array) {
            rec["used_by"] = json!([]);
        }
        rec["used_by"]
            .as_array_mut()
            .unwrap()
            .push(json!({"ip": ip, "ts": now_iso()}));
        if left <= 0 {
            toks.remove(tok);
        }
    }
    s.save_quiet();
    if expired {
        Err("срок действия ключа установки истёк")
    } else {
        Ok(())
    }
}

fn new_pair_code(app: &App, minutes: i64, note: &str, ip: &str) -> String {
    let raw = crate::util::random_choice(PAIR_ALPHABET, 8);
    let code = format!("{}-{}", &raw[..4], &raw[4..]);
    let t = now();
    let mut s = app.sec();
    let codes = section(&mut s.data, "pair_codes");
    codes.retain(|_, r| expires_of(r) >= t);
    codes.insert(
        code.clone(),
        json!({"created": now_iso(), "expires": t + (minutes * 60) as f64, "note": crate::util::clip(note, 80), "by_ip": ip}),
    );
    s.save_quiet();
    code
}

fn pair_norm(code: &str) -> String {
    let c: String = crate::security::py_strip(code)
        .to_uppercase()
        .replace(' ', "");
    if c.chars().count() == 8 {
        let ch: Vec<char> = c.chars().collect();
        format!(
            "{}-{}",
            ch[..4].iter().collect::<String>(),
            ch[4..].iter().collect::<String>()
        )
    } else {
        c
    }
}

/// `use_pair_code`: код гасится при первом предъявлении. -> Err(причина).
fn use_pair_code(app: &App, code: &str) -> Result<(), &'static str> {
    let code = pair_norm(code);
    let rec = {
        let mut s = app.sec();
        let rec = section(&mut s.data, "pair_codes").remove(&code);
        if rec.is_some() {
            s.save_quiet();
        }
        rec
    };
    match rec {
        None => Err("парный код неизвестен или уже использован"),
        Some(r) if expires_of(&r) < now() => Err("срок действия парного кода истёк"),
        Some(_) => Ok(()),
    }
}

fn pair_codes(app: &App) -> Vec<Value> {
    let t = now();
    let mut s = app.sec();
    let codes = section(&mut s.data, "pair_codes");
    codes.retain(|_, r| expires_of(r) >= t);
    let mut rows: Vec<(String, Value)> =
        codes.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    rows.sort_by(|a, b| {
        let ca = a.1.get("created").and_then(Value::as_str).unwrap_or("");
        let cb = b.1.get("created").and_then(Value::as_str).unwrap_or("");
        cb.cmp(ca)
    });
    rows.into_iter()
        .map(|(k, r)| {
            json!({"code": k, "note": r.get("note").cloned().unwrap_or("".into()),
                   "created": r.get("created").cloned().unwrap_or(Value::Null), "expires_in_min": mins_left(&r, t)})
        })
        .collect()
}

// ---- билеты на скачивание агента (agent_ticket) и раздаваемый node_agent.py (agent_release) ----------------

fn tickets() -> &'static Mutex<HashMap<String, f64>> {
    static T: OnceLock<Mutex<HashMap<String, f64>>> = OnceLock::new();
    T.get_or_init(Default::default)
}

pub fn agent_ticket(ttl_s: f64) -> String {
    let tok = crate::util::new_token(18);
    let mut g = tickets().lock().unwrap();
    let t = now();
    g.retain(|_, exp| *exp >= t);
    g.insert(tok.clone(), t + ttl_s);
    tok
}

pub(crate) fn agent_ticket_valid(tok: &str) -> bool {
    agent_ticket_ok(tok)
}

fn agent_ticket_ok(tok: &str) -> bool {
    if tok.is_empty() {
        return false;
    }
    let t = now();
    tickets()
        .lock()
        .unwrap()
        .iter()
        .any(|(k, exp)| bf_proto::util::ct_eq(k.as_bytes(), tok.as_bytes()) && *exp > t)
}

#[derive(Clone)]
pub struct AgentRelease {
    pub data: Vec<u8>,
    pub source: &'static str,
    pub dirty: bool,
}

/// `agent_release`: закоммиченный HEAD:node_agent.py (в git-репозитории) или файл рядом с хабом. Кэш 5 с.
pub fn agent_release(app: &App) -> AgentRelease {
    agent_release_aged(app, 5.0)
}

/// `agent_release(max_age=0)`: без кэша (авто-обновление узлов).
pub fn agent_release_fresh(app: &App) -> AgentRelease {
    agent_release_aged(app, 0.0)
}

fn agent_release_aged(app: &App, max_age: f64) -> AgentRelease {
    static CACHE: OnceLock<Mutex<Option<(f64, AgentRelease)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut g = cache.lock().unwrap();
    if let Some((at, rel)) = g.as_ref() {
        if now() - at < max_age {
            return rel.clone();
        }
    }
    let started = now();
    let git = |args: &[&str]| {
        let mut c = std::process::Command::new("git");
        c.arg("-C").arg(&app.base).args(args);
        crate::net::run_timeout(c, Duration::from_secs(20))
    };
    let mut rel = None;
    if let Some(o) = git(&["show", "HEAD:node_agent.py"]) {
        if o.status.success() && !o.stdout.is_empty() {
            let dirty = git(&["diff", "--quiet", "HEAD", "--", "node_agent.py"])
                .map(|d| !d.status.success())
                .unwrap_or(true);
            rel = Some(AgentRelease {
                data: o.stdout,
                source: "git",
                dirty,
            });
        }
    }
    let rel = rel.unwrap_or_else(|| match std::fs::read(app.base.join("node_agent.py")) {
        Ok(d) => AgentRelease {
            data: d,
            source: "file",
            dirty: false,
        },
        Err(_) => AgentRelease {
            data: vec![],
            source: "",
            dirty: false,
        },
    });
    *g = Some((started, rel.clone()));
    rel
}

pub(crate) fn v1_nonces() -> &'static Mutex<(bf_proto::util::NonceCache, Instant)> {
    static N: OnceLock<Mutex<(bf_proto::util::NonceCache, Instant)>> = OnceLock::new();
    N.get_or_init(|| Mutex::new((bf_proto::util::NonceCache::new(), Instant::now())))
}

/// `_agent_download_denied`: "" — отдать /node_agent.py, иначе причина отказа.
fn agent_download_denied(c: &Ctx<'_>) -> String {
    let app = c.app;
    if is_super_admin_role(app.client_role(c.req).as_deref()) {
        return String::new();
    }
    if agent_ticket_ok(&c.req.q1("u")) {
        return String::new();
    }
    let itok = install_token_of(c);
    if app.sec().install_token_valid(&itok) {
        return String::new();
    }
    let secret = app.sec().agent_secret();
    if !secret.is_empty() && !c.req.h("X-BF-Sig").is_empty() {
        let hs = bf_proto::sign_v1::Headers {
            ts: c.req.h("X-BF-Ts").to_string(),
            nonce: c.req.h("X-BF-Nonce").to_string(),
            sig: c.req.h("X-BF-Sig").to_string(),
        };
        for p in [c.req.path.as_str(), c.req.target.as_str()] {
            let mut g = v1_nonces().lock().unwrap();
            let mono = g.1.elapsed().as_secs_f64();
            if bf_proto::sign_v1::verify_signature(
                &secret,
                "GET",
                p,
                b"",
                &hs,
                bf_proto::util::unix_now(),
                Some((&mut g.0, mono)),
            )
            .is_ok()
            {
                return String::new();
            }
        }
    }
    format!(
        "{}: нужен вход супер-админа, ключ установки или подпись узла",
        c.req.path
    )
}

fn install_token_of(c: &Ctx<'_>) -> String {
    let h = c.req.h("X-Install-Token");
    let raw = if h.is_empty() {
        c.req.q1("t")
    } else {
        h.to_string()
    };
    crate::security::py_strip(&raw).to_string()
}

// ---- рекомендации узлу (09_recommend.py, без подбора моделей) -----------------------------------------------

fn gpu_bandwidth(name: &str) -> i64 {
    let n = name.to_lowercase();
    for row in defaults()["gpu_bandwidth"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        let k = row[0].as_str().unwrap_or("");
        if !k.is_empty() && n.contains(k) {
            return row[1].as_i64().unwrap_or(0);
        }
    }
    if n.is_empty() {
        60
    } else {
        300
    }
}

fn py_float(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e16 {
        format!("{x:.1}")
    } else {
        format!("{x}")
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round_ties_even() / 10.0
}

/// `recommend_node(hw, [], "")`: профиль узла и подходящие роли по железу.
pub(crate) fn recommend_node(hw: &Value) -> Value {
    let gpus: Vec<Value> = hw
        .get("gpus")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|g| g.is_object()).cloned().collect())
        .unwrap_or_default();
    let ram_gb = crate::util::float_or0(hw.pointer("/ram/total_gb"));
    let platform = hw
        .get("platform")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let gname = |g: &Value| {
        g.get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let unified = gpus.iter().any(|g| truthy(g.get("unified")))
        || (platform.contains("darwin")
            && !gpus
                .iter()
                .any(|g| gname(g).to_lowercase().contains("nvidia")));
    let mem = |g: &Value| crate::util::float_or0(g.get("mem_total_mb"));
    let mut gpu: Option<&Value> = None;
    for g in &gpus {
        if gpu.is_none_or(|b| mem(g) > mem(b)) {
            gpu = Some(g);
        }
    }
    let mut vram = match gpu {
        Some(g) => json!(round1(mem(g) / 1024.0)),
        None => json!(0),
    };
    if unified {
        vram = json!(round1(ram_gb * 0.75));
    }
    let vram_gb = vram.as_f64().unwrap_or(0.0);
    let bw_name = gpu
        .map(gname)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            hw.pointer("/cpu/name")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_default();
    let mut bw = gpu_bandwidth(&bw_name);
    if gpu.is_none() && !unified {
        bw = 50;
    }
    let budget = if gpu.is_some() || unified {
        vram_gb
    } else {
        ram_gb * 0.6
    };
    let (cls, profile, classes, stage, settings, mut notes): (
        i64,
        &str,
        Vec<&str>,
        &str,
        Value,
        Vec<String>,
    ) = if budget < 4.5 {
        (0, "Лёгкий вспомогательный узел", vec!["1–3B (Q4_K_M…Q8_0, 1–3 ГБ)", "эмбеддинги (nomic, bge)"],
         "последний этап (быстрая проверка, классификация) или предобработка",
         json!({"ctx": 4096, "max_tokens": 1024, "parallel": 1, "timeout_s": 120}),
         vec!["Модели крупнее 3–4B будут выгружаться в ОЗУ и работать очень медленно.".into(), "Хорош для линтинга, чек-листов, извлечения полей, маршрутизации запросов, эмбеддингов.".into()])
    } else if budget < 9.5 {
        (
            1,
            "Компактный рабочий узел",
            vec![
                "7–9B Q4_K_M (5–6 ГБ) с контекстом 8–16k",
                "3–4B Q8_0 для скорости",
                "12–14B только IQ3/Q3 (потеря качества)",
            ],
            "проверка, ревью, тесты, перевод, быстрые ответы; второй/третий этап конвейера",
            json!({"ctx": 8192, "max_tokens": 2048, "parallel": 1, "timeout_s": 180}),
            vec![
                "9B Q4 занимает ~6 ГБ + KV-кэш: контекст выше 16k уже не поместится.".into(),
                "Не запускайте две модели одновременно.".into(),
            ],
        )
    } else if budget < 14.0 {
        (2, "Основной рабочий узел", vec!["9B Q6_K/Q8_0 (7–10 ГБ) — лучшее качество/скорость", "12–14B Q4_K_M (8–9 ГБ)", "20B MoE (gpt-oss MXFP4 ~12 ГБ) — впритык"],
         "основная генерация (код, анализ); первый или центральный этап",
         json!({"ctx": 16384, "max_tokens": 3000, "parallel": 2, "timeout_s": 240}),
         vec!["Держите один основной чат-модель + при необходимости маленькую вспомогательную (2B) на другом порту.".into(), "27B даже в Q4 не помещается целиком — только с выгрузкой на CPU (2–5 tok/s).".into()])
    } else if budget < 26.0 {
        (
            3,
            "Мощный узел рассуждений",
            vec![
                "27–32B Q4_K_M (16–20 ГБ)",
                "14B Q8_0 (15 ГБ) для точности",
                "9B с длинным контекстом 64k+",
            ],
            "архитектура, сложный анализ, глубокое рассуждение; первый этап",
            json!({"ctx": 32768, "max_tokens": 4096, "parallel": 2, "timeout_s": 300}),
            vec!["Хороший кандидат на роль «архитектор / глубокое рассуждение».".into()],
        )
    } else {
        (4, "Флагманский узел (большая память)", vec!["27–32B Q8_0 или 70B Q4 (35–45 ГБ)", "MoE 100B+ при 96 ГБ+", "длинный контекст 128k"],
         "архитектура, длинные документы, финальная проверка качества",
         json!({"ctx": 65536, "max_tokens": 6000, "parallel": 2, "timeout_s": 600}),
         vec!["Объём памяти позволяет крупные модели, но скорость ограничена пропускной способностью памяти — смотрите оценку tok/s.".into()])
    };
    if unified {
        notes.push(format!("Unified memory: под модель доступно ~75% ОЗУ ({} ГБ); скорость ≈ {bw} ГБ/с шины памяти — ниже, чем у дискретных GPU.",
            if vram.is_i64() { "0".to_string() } else { py_float(vram_gb) }));
    }
    if gpu.is_none() && !unified {
        notes.push(
            "GPU не обнаружен: работа только на CPU, реально лишь 1–4B модели с 3–10 tok/s.".into(),
        );
    }
    let lib: Value = serde_json::from_str(include_str!("../../../defaults/library.json"))
        .expect("вшитая библиотека — корректный JSON");
    let mut roles: Vec<Value> = lib["value"]["roles"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r["min_class"].as_i64().unwrap_or(0) <= cls)
        .collect();
    let pref: &[&str] = match cls {
        0 => &["auditor", "router", "translator", "writer"],
        1 => &[
            "reviewer",
            "redteam",
            "translator",
            "generalist",
            "researcher",
        ],
        2 => &["coder", "generalist", "reviewer", "researcher"],
        _ => &["architect", "coder", "researcher"],
    };
    roles.sort_by_key(|r| {
        let id = r["id"].as_str().unwrap_or("");
        pref.iter().position(|p| *p == id).unwrap_or(99)
    });
    let roles: Vec<Value> = roles
        .iter()
        .take(5)
        .map(|r| json!({"id": r["id"], "name": r["name"], "tag": r["tag"], "avatar": r["avatar"], "prompt": r["prompt"]}))
        .collect();
    json!({"class": cls, "profile": profile, "vram_gb": vram, "ram_gb": ram_gb, "unified": unified,
           "gpu": gpu.map(gname).unwrap_or_default(), "bandwidth_gbs": bw, "model_classes": classes, "stage": stage,
           "settings": settings, "notes": notes, "roles": roles, "fits": [], "best_model": Value::Null, "kind": ""})
}

// ---- реестр личностей узлов (node_identity.py) --------------------------------------------------------------

pub(crate) fn id_nodes(app: &App) -> Map<String, Value> {
    match bf_store::read_json(&app.data_dir.join("node_identity.json")) {
        Ok(Some(v)) => v
            .get("nodes")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter(|(k, v)| bf_proto::sign_v2::valid_node_id(k) && v.is_object())
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Map::new(),
    }
}

/// «Прочитать — изменить — записать» файла состояния `{"v": N, <раздел>: {...}}` под блокировкой файла.
/// Нечитаемый файл не перезаписывается (как `state_files.read_json` → writable=False). f -> (итог, записывать ли).
fn locked_edit<R>(
    path: &Path,
    part: &str,
    version: i64,
    keep: impl Fn(&str, &Value) -> bool,
    f: impl FnOnce(&mut Map<String, Value>) -> (R, bool),
) -> Result<R, String> {
    let _lock = bf_store::FileLock::acquire(path).map_err(|e| e.to_string())?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let data = bf_store::read_json(path)
        .map_err(|e| format!("{name} не прочитался и не перезаписывается — проверьте файл: {e}"))?;
    let mut recs: Map<String, Value> = data
        .as_ref()
        .and_then(|d| d.get(part))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter(|(k, v)| v.is_object() && keep(k, v))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();
    let (r, write) = f(&mut recs);
    if write {
        let mut doc = Map::new();
        doc.insert("v".into(), json!(version));
        doc.insert(part.into(), Value::Object(recs));
        bf_store::write_json(
            path,
            &Value::Object(doc),
            bf_store::Layout::Indent(1),
            false,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(r)
}

/// Изменить реестр личностей. f -> (итог, записывать ли).
pub(crate) fn id_update<R>(
    app: &App,
    f: impl FnOnce(&mut Map<String, Value>) -> (R, bool),
) -> Result<R, String> {
    locked_edit(
        &app.data_dir.join("node_identity.json"),
        "nodes",
        2,
        |k, _| bf_proto::sign_v2::valid_node_id(k),
        f,
    )
}

fn id_public(app: &App) -> Value {
    let mut out = Map::new();
    for (k, v) in id_nodes(app) {
        let mut r = Map::new();
        for f in [
            "status",
            "kver",
            "v1_disabled",
            "enrolled_at",
            "rotated_at",
            "revoked_at",
        ] {
            r.insert(f.into(), v.get(f).cloned().unwrap_or(Value::Null));
        }
        out.insert(k, Value::Object(r));
    }
    Value::Object(out)
}

pub(crate) fn id_status(app: &App, node: &str) -> String {
    id_nodes(app)
        .get(node)
        .and_then(|r| r.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn id_migrating(app: &App) -> Vec<String> {
    id_nodes(app)
        .iter()
        .filter(|(_, v)| v.get("status").and_then(Value::as_str) == Some("migrating"))
        .map(|(k, _)| k.clone())
        .collect()
}

fn id_kver(r: &Value) -> i64 {
    as_int(r.get("kver")).unwrap_or(0)
}

pub(crate) fn id_revoke(app: &App, node: &str) -> Result<bool, String> {
    id_update(app, |nodes| {
        let Some(rec) = nodes.get_mut(node).and_then(Value::as_object_mut) else {
            return (false, false);
        };
        let k = as_int(rec.get("kver")).unwrap_or(0) + 1;
        rec.insert("status".into(), "revoked".into());
        rec.insert("kver".into(), json!(k));
        rec.insert("revoked_at".into(), now_iso().into());
        rec.remove("kver_prev");
        rec.remove("kver_prev_until");
        (true, true)
    })
}

pub(crate) fn id_set_state(
    app: &App,
    node: &str,
    status: &str,
    v1_disabled: bool,
) -> Result<bool, String> {
    id_update(app, |nodes| {
        let Some(rec) = nodes.get_mut(node).and_then(Value::as_object_mut) else {
            return (false, false);
        };
        if rec.get("status").and_then(Value::as_str) == Some("revoked") {
            return (false, false);
        }
        rec.insert("status".into(), status.into());
        rec.insert("v1_disabled".into(), v1_disabled.into());
        (true, true)
    })
}

fn id_rotate(app: &App, node: &str) -> Result<bool, String> {
    id_update(app, |nodes| {
        let Some(rec) = nodes.get_mut(node).and_then(Value::as_object_mut) else {
            return (false, false);
        };
        if !matches!(
            rec.get("status").and_then(Value::as_str),
            Some("active" | "migrating")
        ) {
            return (false, false);
        }
        let prev = as_int(rec.get("kver")).unwrap_or(0);
        let t = now();
        rec.insert("kver".into(), json!(prev + 1));
        rec.insert("kver_prev".into(), json!(prev));
        rec.insert("kver_prev_until".into(), json!(t + 24.0 * 3600.0));
        rec.insert("rotated_at".into(), now_iso().into());
        rec.insert("key_at".into(), json!(t));
        (true, true)
    })
}

/// `next_key`: (версия, ключ) следующей версии для команды /rotate.
fn id_next_key(app: &App, node: &str) -> Option<(i64, [u8; 32])> {
    let rec = id_nodes(app).get(node).cloned()?;
    if !matches!(
        rec.get("status").and_then(Value::as_str),
        Some("active" | "migrating")
    ) {
        return None;
    }
    let kver = id_kver(&rec) + 1;
    let master = app.sec().node_master();
    Some((kver, bf_proto::sign_v2::derive_k_node(&master, node, kver)))
}

/// `shield_ca.revoke(identity)`: отметка об отзыве в реестре сертификатов контура (если запись есть).
fn shield_revoke(app: &App, identity: &str) -> bool {
    crate::shield::revoke(app, identity).unwrap_or(false)
}

// ---- коды зачисления (enroll.py) ----------------------------------------------------------------------------

const MAX_CLAIMS: i64 = 3;
const KEEP_DONE_S: f64 = 7.0 * 86400.0;

fn f(r: &Map<String, Value>, k: &str) -> f64 {
    crate::util::float_or0(r.get(k))
}

/// `Codes._tick`: истёкшие коды и резервы, старые записи. -> изменилось ли что-то.
pub(crate) fn codes_tick(codes: &mut Map<String, Value>, t: f64) -> bool {
    let mut changed = false;
    let ids: Vec<String> = codes.keys().cloned().collect();
    for cid in ids {
        let rec = codes[&cid].as_object_mut().unwrap();
        let mut state = rec
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if state == "claimed" && t >= f(rec, "reserved_until") {
            for k in ["reserved_ip", "reserved_fp", "reserved_until"] {
                rec.remove(k);
            }
            state = if as_int(rec.get("claims")).unwrap_or(0) >= MAX_CLAIMS {
                "expired"
            } else {
                "issued"
            }
            .into();
            rec.insert("state".into(), state.clone().into());
            changed = true;
        }
        if (state == "issued" || state == "fetched") && t >= f(rec, "expires") {
            state = "expired".into();
            rec.insert("state".into(), state.clone().into());
            changed = true;
        }
        let done = if truthy(rec.get("done_at")) {
            f(rec, "done_at")
        } else if truthy(rec.get("expires")) {
            f(rec, "expires")
        } else {
            t
        };
        if matches!(state.as_str(), "consumed" | "expired" | "revoked") && t - done > KEEP_DONE_S {
            codes.remove(&cid);
            changed = true;
        } else if state == "expired" && !truthy(rec.get("done_at")) {
            rec.insert("done_at".into(), json!(t));
            changed = true;
        }
    }
    changed
}

pub(crate) fn code_public(cid: &str, r: &Value) -> Value {
    let s = |k: &str| r.get(k).cloned().unwrap_or("".into());
    json!({"code_id": cid, "state": r.get("state").cloned().unwrap_or(Value::Null), "trust": r.get("trust").cloned().unwrap_or(Value::Null),
           "note": s("note"), "for_node": s("for_node"), "by": s("by"),
           "created_at": crate::util::iso_from_ts(crate::util::float_or0(r.get("created"))),
           "expires_at": crate::util::iso_from_ts(crate::util::float_or0(r.get("expires"))),
           "claims": as_int(r.get("claims")).unwrap_or(0), "node_id": s("node_id"), "hint": s("hint")})
}

/// Изменить коды зачисления. f -> (итог, записывать ли).
pub(crate) fn codes_update<R>(
    app: &App,
    f: impl FnOnce(&mut Map<String, Value>) -> (R, bool),
) -> Result<R, String> {
    locked_edit(
        &app.data_dir.join("enroll_codes.json"),
        "codes",
        1,
        |_, _| true,
        f,
    )
}

fn codes_list(app: &App) -> Result<Vec<Value>, String> {
    codes_update(app, |codes| {
        let changed = codes_tick(codes, now());
        let mut rows: Vec<(&String, &Value)> = codes.iter().collect();
        rows.sort_by(|a, b| {
            crate::util::float_or0(b.1.get("created"))
                .partial_cmp(&crate::util::float_or0(a.1.get("created")))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        (
            rows.into_iter().map(|(k, v)| code_public(k, v)).collect(),
            changed,
        )
    })
}

pub(crate) fn codes_revoke(app: &App, code_id: &str) -> Result<bool, String> {
    codes_update(app, |codes| {
        let changed = codes_tick(codes, now());
        let Some(rec) = codes.get_mut(code_id).and_then(Value::as_object_mut) else {
            return (false, changed);
        };
        if matches!(
            rec.get("state").and_then(Value::as_str),
            Some("consumed" | "revoked")
        ) {
            return (false, changed);
        }
        rec.insert("state".into(), "revoked".into());
        rec.insert("done_at".into(), json!(now()));
        for k in ["reserved_ip", "reserved_fp", "reserved_until"] {
            rec.remove(k);
        }
        (true, true)
    })
}

/// `Codes.pending`: резервы, истёкшие без завершения. -> [(code_id, node_id)], каждая пара один раз.
fn codes_pending(app: &App) -> Result<Vec<(String, String)>, String> {
    codes_update(app, |codes| {
        let t = now();
        let mut out = vec![];
        for (cid, rec) in codes.iter_mut() {
            let r = rec.as_object_mut().unwrap();
            if r.get("state").and_then(Value::as_str) == Some("claimed")
                && t >= f(r, "reserved_until")
                && truthy(r.get("node_id"))
            {
                out.push((cid.clone(), str_or_empty(r.get("node_id"))));
                r.insert("node_id".into(), "".into());
            }
        }
        let changed = codes_tick(codes, t) || !out.is_empty();
        (out, changed)
    })
}

/// `enroll_sweep`: личности, выданные по незавершённым резервам, отзываются.
pub(crate) fn enroll_sweep(app: &App) -> Result<(), String> {
    for (cid, node) in codes_pending(app)? {
        crate::shield_enroll::forget_probe(&cid);
        let _ = id_revoke(app, &node);
        shield_revoke(app, &bf_proto::shield::node_identity(&node));
        app.audit(
            "enroll_expired",
            "",
            &format!("{node}: установка не завершена в срок — сертификат и личность отозваны"),
            "",
        );
    }
    Ok(())
}

// ---- маршруты: ключ установки, парный код, регистрация узла ---------------------------------------------------

/// POST /api/security/install_token {action: issue | list | revoke}.
fn r_install_token(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let action = body
        .get("action")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| crate::security::py_strip(s).to_string())
        .unwrap_or_else(|| "issue".into());
    let app = c.app;
    if action == "list" {
        let toks: Vec<Value> = install_tokens(app)
            .into_iter()
            .map(|mut t| {
                t.as_object_mut().unwrap().remove("token");
                t
            })
            .collect();
        return Resp::json(200, &json!({"tokens": toks}));
    }
    if action == "revoke" {
        let raw = [body.get("token"), body.get("id")]
            .into_iter()
            .flatten()
            .find(|v| truthy(Some(v)))
            .map(crate::util::py_str)
            .unwrap_or_default();
        let tok = crate::security::py_strip(&raw).to_string();
        let full: Vec<String> = install_tokens(app)
            .into_iter()
            .filter_map(|t| t["token"].as_str().map(String::from))
            .filter(|t| tok.chars().count() >= 6 && t.starts_with(&tok))
            .collect();
        let revoked = full.len() == 1 && revoke_install_token(app, &full[0]);
        return Resp::json(200, &json!({"status": "ok", "revoked": revoked}));
    }
    if let Some(r) = app.require_super(c.req, true, "ключ установки (несёт секрет кластера)")
    {
        return r;
    }
    let ip = c.ip().to_string();
    let minutes = int_or(body.get("minutes"), 30).clamp(5, 240);
    let uses = int_or(body.get("uses"), 1).clamp(1, 10);
    let port = int_or(body.get("port"), agent_port_default(app));
    let note = str_or_empty(body.get("note"));
    let tok = new_install_token(app, minutes, uses, &note, &ip);
    app.audit(
        "install_token_issued",
        &ip,
        &format!("{minutes} мин, установок: {uses}"),
        "super_admin",
    );
    let hub = app.hub_public_url(c.req.h("Host"));
    let pin = if https(app) {
        cert_pins(app)
            .filter(|p| p.self_signed)
            .map(|p| p.spki)
            .unwrap_or_default()
    } else {
        String::new()
    };
    let url_ps = format!("\"{hub}/install-agent.ps1?port={port}\"");
    let url_sh = format!("\"{hub}/install-agent.sh?port={port}\"");
    let hdr = format!("X-Install-Token: {tok}");
    let (win, unix) = if !pin.is_empty() {
        (
            format!("curl.exe -sS -k --pinnedpubkey sha256//{pin} -H \"{hdr}\" -o \"$env:TEMP\\bf-install.ps1\" {url_ps}; & \"$env:TEMP\\bf-install.ps1\""),
            format!("curl -fsSL -k --pinnedpubkey sha256//{pin} -H \"{hdr}\" {url_sh} | sh"),
        )
    } else {
        (
            format!("$h=@{{'X-Install-Token'='{tok}'}}; irm -Headers $h {url_ps} | iex"),
            format!("curl -fsSL -H \"{hdr}\" {url_sh} | sh"),
        )
    };
    Resp::json(
        200,
        &json!({"status": "ok", "token": tok, "expires_in_min": minutes, "uses": uses, "hub": hub, "pinned": !pin.is_empty(),
                "agent_port": port, "install_win": win, "install_unix": unix,
                "note": format!("Ключ действует {minutes} мин и гасится после установки. Выполнять на самом новом узле.")}),
    )
}

/// POST /api/security/pair_code {action: issue | list} — парный код для регистрации узла из приложения.
fn r_pair_code(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let action = body
        .get("action")
        .filter(|v| truthy(Some(v)))
        .map(crate::util::py_str)
        .unwrap_or_else(|| "issue".into());
    if action == "list" {
        let codes: Vec<Value> = pair_codes(app)
            .into_iter()
            .map(|mut r| {
                let short: String = r["code"].as_str().unwrap_or("").chars().take(2).collect();
                r["code"] = json!(format!("{short}…"));
                r
            })
            .collect();
        return Resp::json(200, &json!({"codes": codes}));
    }
    if let Some(r) = app.require_super(c.req, true, "парный код (обменивается на секрет кластера)")
    {
        return r;
    }
    let ip = c.ip().to_string();
    let minutes = int_or(body.get("minutes"), 10).clamp(2, 60);
    let code = new_pair_code(app, minutes, &str_or_empty(body.get("note")), &ip);
    let hub = app.hub_public_url(c.req.h("Host"));
    app.audit(
        "pair_code_issued",
        &ip,
        &format!("{minutes} мин"),
        "super_admin",
    );
    // отпечаток ЦС контура: передавать вместе с кодом ВНЕ тейлнета (голосом, QR, мессенджер)
    let pin = if crate::shield::shield_on(app) {
        crate::shield::pin(app)
    } else {
        String::new()
    };
    let shield = if pin.is_empty() {
        Value::Null
    } else {
        json!({"pin": pin, "pin_short": bf_proto::shield::pretty_pin(&pin, Some(5)),
               "port": crate::shield::hub_port(app)})
    };
    let pin_q = if pin.is_empty() {
        String::new()
    } else {
        format!("&pin={pin}")
    };
    let q: String = percent_encoding::utf8_percent_encode(&hub, percent_encoding::NON_ALPHANUMERIC)
        .to_string()
        .replace("%2D", "-")
        .replace("%2E", ".")
        .replace("%5F", "_")
        .replace("%7E", "~");
    Resp::json(
        200,
        &json!({"status": "ok", "code": code, "expires_in_min": minutes, "hub": hub, "shield": shield,
                "link": format!("blackfox://pair?hub={q}&code={code}{pin_q}"),
                "note": format!("Введите код в мастере приложения на новой машине. Код действует {minutes} мин и гаснет после использования.")}),
    )
}

/// POST /api/node/pair — регистрация узла по парному коду: секрет кластера и запись узла. Публичный, lockout enroll.
fn r_node_pair(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let ip = c.ip().to_string();
    if legacy_retired(app) {
        return err(410, retired_msg());
    }
    let (fails, mins) = app.lock_params();
    let hostname_raw = str_or_empty(body.get("hostname"));
    let gate = app.password_gate("enroll", &ip, || {
        let wait = app.sec().locked_for(&ip, "enroll");
        if is_hub_machine(&ip) {
            app.audit("pair_self_blocked", &ip, &clip(&hostname_raw, 40), "");
            return Err(err(409, "Это машина самого хаба: её агент уже встроен, второй узел не нужен. Код не израсходован."));
        }
        if wait > 0 {
            app.audit("pair_failed", &ip, "locked", "");
            return Err(locked_reply(wait));
        }
        if let Err(why) = use_pair_code(app, &str_or_empty(body.get("code"))) {
            let locked = app.sec().note_fail(&ip, fails, mins, "enroll");
            app.audit(
                "pair_failed",
                &ip,
                &format!("{why}{}", if locked { " lockout" } else { "" }),
                "",
            );
            return Err(err(403, why));
        }
        Ok(())
    });
    if let Err(r) = gate {
        return r;
    }
    app.sec().note_success(&ip, "enroll");
    let hostname = {
        let h = crate::security::py_strip(&hostname_raw).to_string();
        clip(if h.is_empty() { "node" } else { &h }, 40)
    };
    let agent_port = int_or(body.get("agent_port"), agent_port_default(app));
    let gpus: Vec<Value> = body
        .get("gpus")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let or_obj = |k: &str| {
        body.get(k)
            .filter(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or(json!({}))
    };
    let platform = str_or_empty(body.get("platform"));
    let hw =
        json!({"gpus": gpus, "ram": or_obj("ram"), "cpu": or_obj("cpu"), "platform": platform});
    let hw_text = {
        let parts: Vec<String> = gpus
            .iter()
            .map(|g| {
                let name = g
                    .get("name")
                    .map(crate::util::py_str)
                    .unwrap_or_else(|| "GPU".into());
                let gb = (crate::util::float_or0(g.get("mem_total_mb")) / 1024.0).round_ties_even();
                format!("{name} {}GB", gb as i64)
            })
            .collect();
        if parts.is_empty() {
            platform.clone()
        } else {
            parts.join(", ")
        }
    };
    let rec = recommend_node(&hw);
    let role = rec["roles"].get(0).cloned().unwrap_or(json!({}));
    let rs = |k: &str| {
        role.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let tel = json!({"type": "agent", "url": format!("http://{ip}:{agent_port}")});
    let prefix = format!("http://{ip}:");
    let (key, existing) = {
        let mut cfg = app.cfg();
        let existing = cfg
            .nodes
            .iter()
            .find(|(_, n)| {
                crate::nodes::endpoint_host(n.get("endpoint").and_then(Value::as_str).unwrap_or(""))
                    == ip
                    || n.pointer("/telemetry/url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .starts_with(&prefix)
            })
            .map(|(k, _)| k.clone());
        let res = if let Some(k) = existing.clone() {
            let node = cfg.nodes.get_mut(&k).unwrap();
            node["hardware"] = json!(hw_text);
            let local = crate::nodes::is_local_endpoint(
                node.get("endpoint").and_then(Value::as_str).unwrap_or(""),
            );
            if !local {
                node["telemetry"] = tel.clone();
            }
            cfg.save().map(|_| k)
        } else {
            let tag: String = {
                let t = rs("tag");
                (if t.is_empty() { "NODE".to_string() } else { t })
                    .chars()
                    .take(10)
                    .collect()
            };
            let node = json!({"name": hostname, "tag": tag, "avatar": if rs("avatar").is_empty() { "🖥️".into() } else { rs("avatar") },
                "role": if rs("name").is_empty() { "Универсальный ассистент".into() } else { rs("name") },
                "system_prompt": rs("prompt"), "hardware": hw_text,
                "endpoint": format!("http://{ip}:1234/v1/chat/completions"), "telemetry": tel});
            // пустой system_prompt в Python заменяется промптом последней роли библиотеки (add_node)
            let default_prompt = {
                let lib: Value =
                    serde_json::from_str(include_str!("../../../defaults/library.json"))
                        .unwrap_or(json!({}));
                lib.pointer("/value/roles")
                    .and_then(Value::as_array)
                    .and_then(|a| a.last())
                    .and_then(|r| r.get("prompt"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            match cfg.add_node(&node, &default_prompt) {
                Ok(k) => {
                    cfg.nodes.get_mut(&k).unwrap()["enabled"] = json!(false);
                    cfg.save().map(|_| k)
                }
                Err(e) => Err(e),
            }
        };
        match res {
            Ok(k) => (k, existing.is_some()),
            Err(e) => return internal(c, &format!("config: {}", clip(&e, 100))),
        }
    };
    // ключ узла выпускается только по контуру, который узел уже проверил отпечатком ЦС
    let bundle = crate::shield_enroll::pair_bundle(c, &key, body);
    {
        let k = key.clone();
        crate::app::spawn_bg("node-ping", move |app| {
            crate::nodes_api::ping_node(app, &k);
        });
    }
    app.audit(
        "node_paired",
        &ip,
        &format!(
            "{hostname} → {key}{}",
            if bundle.is_null() {
                ""
            } else {
                " (контур)"
            }
        ),
        "",
    );
    let secret = app.sec().ensure_agent_secret();
    Resp::json(
        200,
        &json!({"status": "ok", "key": key, "secret": secret, "hub": app.hub_public_url(c.req.h("Host")),
                "agent_port": agent_port, "recommendation": rec, "existing": existing, "shield": bundle,
                "note": "Узел добавлен выключенным: администратор укажет LLM-сервер и включит его в Настройки → Узлы."}),
    )
}

// ---- общий секрет кластера: смена, проверка агентов, вывод (Э8) ---------------------------------------------

/// POST /api/security/agent_secret — новый секрет кластера (показывается один раз).
fn r_agent_secret(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let app = c.app;
    if legacy_retired(app) {
        return err(410, retired_msg());
    }
    let secret = app.sec().rotate_agent_secret();
    app.audit("agent_secret_rotated", c.ip(), "", "super_admin");
    let (host, port) = {
        let s = app.settings();
        (
            s.pointer("/connection/tunnel_host")
                .map(crate::util::py_str)
                .unwrap_or_default(),
            s.pointer("/connection/port")
                .map(crate::util::py_str)
                .unwrap_or_default(),
        )
    };
    let hub = format!("http://{host}:{port}");
    Resp::json(
        200,
        &json!({"status": "ok", "secret": secret, "install_win": format!("irm {hub}/install-agent.ps1 | iex"),
                "install_unix": format!("curl -fsSL {hub}/install-agent.sh | sh"),
                "note": "Переустановите агент на каждом узле — старый секрет больше не действует."}),
    )
}

/// POST /api/security/agent_check — каждый агент принимает подписанную команду и отвергает неподписанную.
fn r_agent_check(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let app = c.app;
    let (nodes, settings) = {
        let cfg = app.cfg();
        (cfg.nodes.clone(), cfg.settings.clone())
    };
    let mut out = Map::new();
    std::thread::scope(|s| {
        let handles: Vec<_> = nodes
            .iter()
            .map(|(key, cfg)| {
                let settings = &settings;
                s.spawn(move || {
                    if resolve_telemetry(cfg, settings)["type"] == "local" {
                        return (key.clone(), json!({"ok": true, "detail": "локальный узел — сетевой канал не используется", "unsigned_accepted": false}));
                    }
                    let url = crate::nodes::agent_url_for(cfg, settings);
                    if url.is_empty() {
                        return (key.clone(), json!({"ok": false, "detail": "нет адреса агента", "unsigned_accepted": Value::Null}));
                    }
                    let signed = crate::exec::node_exec(app, key, "disk_usage", &json!({}), 15.0, DangerCtx::default());
                    let mut ok = truthy(signed.get("ok"));
                    let mut detail = signed
                        .get("error")
                        .filter(|e| truthy(Some(e)))
                        .map(crate::util::py_str)
                        .unwrap_or_else(|| "подписанный запрос принят".into());
                    let raw = br#"{"action": "disk_usage"}"#;
                    let unsigned = match crate::outbound::node_request_any(
                        app,
                        "POST",
                        &format!("{url}/exec"),
                        Some(raw),
                        vec![("Content-Type".into(), "application/json".into())],
                        Duration::from_secs(8),
                        true,
                    ) {
                        Ok(r) if r.status < 400 => {
                            ok = false;
                            detail += " | ОПАСНО: агент принимает неподписанные команды — обновите его";
                            json!(true)
                        }
                        Ok(r) => {
                            if r.status == 403 {
                                detail += " | неподписанные команды отклоняются";
                            } else {
                                detail += &format!(" | агент ответил {} на неподписанный запрос", r.status);
                            }
                            json!(r.status != 403)
                        }
                        Err(e) => {
                            detail += &format!(" | проверка без подписи не удалась: {}", clip(&e, 60));
                            Value::Null
                        }
                    };
                    (key.clone(), json!({"ok": ok, "detail": detail, "unsigned_accepted": unsigned}))
                })
            })
            .collect();
        for h in handles {
            if let Ok((k, v)) = h.join() {
                out.insert(k, v);
            }
        }
    });
    let set = !app.sec().agent_secret().is_empty();
    Resp::json(200, &json!({"nodes": out, "secret_set": set}))
}

/// `retire_blockers`: узлы с агентом, которые ещё принимают общий секрет или не имеют своей личности.
fn retire_blockers(app: &App) -> Vec<String> {
    let ids = id_public(app);
    let (nodes, settings) = {
        let c = app.cfg();
        (c.nodes.clone(), c.settings.clone())
    };
    let mut keys: Vec<&String> = nodes.keys().collect();
    keys.sort();
    let mut out = vec![];
    for k in keys {
        if resolve_telemetry(&nodes[k], &settings)["type"] != "agent" {
            continue;
        }
        let rec = ids.get(k).cloned().unwrap_or(json!({}));
        let status = rec.get("status").and_then(Value::as_str).unwrap_or("");
        if status != "active" {
            out.push(format!(
                "{k}: нет своей личности{}",
                if status == "migrating" {
                    " (перевод не завершён)"
                } else {
                    ""
                }
            ));
        } else if !truthy(rec.get("v1_disabled")) {
            out.push(format!("{k}: ещё принимает общий секрет"));
        }
    }
    out
}

fn secrets_path(app: &App) -> PathBuf {
    app.sec().path.clone()
}

/// `retire_agent_secret`: секрет уходит в архив рядом с secrets.json. -> имя архива | "".
fn retire_agent_secret(app: &App) -> Result<String, String> {
    let secret = app.sec().agent_secret();
    if secret.is_empty() {
        return Ok(String::new());
    }
    let path = secrets_path(app);
    let name = format!(
        "{}.v1-{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    let arc = path.with_file_name(&name);
    let text = format!(
        "{{\"agent_secret\": {}, \"archived\": {}}}",
        serde_json::to_string(&secret).unwrap(),
        serde_json::to_string(&now_iso()).unwrap()
    );
    bf_store::write_atomic(&arc, text.as_bytes(), true).map_err(|e| e.to_string())?;
    let mut s = app.sec();
    s.data.insert("agent_secret".into(), "".into());
    s.save()?;
    Ok(name)
}

/// `restore_agent_secret`: секрет из самого свежего архива. -> имя архива | "".
fn restore_agent_secret(app: &App) -> Result<String, String> {
    let path = secrets_path(app);
    let base = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let prefix = format!("{base}.v1-");
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut arcs: Vec<String> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with(&prefix))
                .collect()
        })
        .unwrap_or_default();
    arcs.sort();
    for name in arcs.iter().rev() {
        let secret = bf_store::read_json(&dir.join(name))
            .ok()
            .flatten()
            .and_then(|v| {
                v.get("agent_secret")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .unwrap_or_default();
        if !secret.is_empty() {
            let mut s = app.sec();
            s.data.insert("agent_secret".into(), secret.into());
            s.save()?;
            return Ok(name.clone());
        }
    }
    Ok(String::new())
}

/// POST /api/security/retire_v1 {action: status | retire | restore} — вывод общего секрета кластера (Э8).
fn r_retire_v1(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let ip = c.ip().to_string();
    let action = body
        .get("action")
        .filter(|v| truthy(Some(v)))
        .map(crate::util::py_str)
        .unwrap_or_else(|| "status".into());
    if action == "status" {
        let secret = !app.sec().agent_secret().is_empty();
        return Resp::json(
            200,
            &json!({"status": "ok", "retired": legacy_retired(app), "mode": node_auth_mode(app), "blockers": retire_blockers(app),
                    "secret_present": secret}),
        );
    }
    if action != "retire" && action != "restore" {
        return err(400, "action: status | retire | restore");
    }
    if let Some(r) = app.require_super(c.req, true, "вывод общего секрета кластера")
    {
        return r;
    }
    if action == "retire" {
        let blockers = retire_blockers(app);
        if !blockers.is_empty() {
            return Resp::json(
                409,
                &json!({"error": format!("Сначала переведите узлы на свои ключи: {}", blockers.join("; ")), "blockers": blockers}),
            );
        }
        let arc = match retire_agent_secret(app) {
            Ok(a) => a,
            Err(e) => return internal(c, &format!("retire: {}", clip(&e, 100))),
        };
        if let Err(e) = app.update_settings(
            &json!({"security": {"node_auth": {"mode": "v2_only"}, "sign_agents": true}}),
        ) {
            return internal(c, &format!("settings: {}", clip(&e, 100)));
        }
        app.audit(
            "legacy_retired",
            &ip,
            &format!(
                "общий секрет в архиве {}, режим v2_only",
                if arc.is_empty() {
                    "— (секрета не было)"
                } else {
                    &arc
                }
            ),
            "super_admin",
        );
        return Resp::json(
            200,
            &json!({"status": "ok", "retired": true, "archive": arc,
                    "note": "Прежние установщики и парные коды закрыты. Отмена — action: restore, пока архив цел."}),
        );
    }
    let arc = match restore_agent_secret(app) {
        Ok(a) => a,
        Err(e) => return internal(c, &format!("restore: {}", clip(&e, 100))),
    };
    if let Err(e) = app.update_settings(&json!({"security": {"node_auth": {"mode": "dual"}}})) {
        return internal(c, &format!("settings: {}", clip(&e, 100)));
    }
    app.audit(
        "legacy_restored",
        &ip,
        &format!(
            "общий секрет возвращён из {}, режим dual",
            if arc.is_empty() {
                "— (архива нет)"
            } else {
                &arc
            }
        ),
        "super_admin",
    );
    Resp::json(
        200,
        &json!({"status": "ok", "retired": false, "archive": arc,
                "note": "Режим dual. Узлы, уже финализированные, общий секрет всё равно не принимают."}),
    )
}

// ---- запросы узла по контуру и зачисление (20_enroll.py) -----------------------------------------------------

/// POST /api/nodes/enroll_codes — выпущенные коды и их состояние (самих кодов хаб не хранит).
fn r_enroll_codes(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let res = enroll_sweep(c.app).and_then(|_| codes_list(c.app));
    match res {
        Ok(codes) => Resp::json(200, &json!({"codes": codes})),
        Err(e) => internal(c, &clip(&e, 120)),
    }
}

/// POST /api/nodes/enroll_code/revoke {code_id} — отозвать код (только ужесточает).
fn r_enroll_code_revoke(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let code_id = str_or_empty(body.get("code_id"));
    match codes_revoke(c.app, &code_id) {
        Ok(false) => err(404, "код не найден или уже использован"),
        Ok(true) => {
            // код отозван посреди установки — выданное по нему тоже отзывается
            if let Some((node, ident)) = crate::shield_enroll::forget_probe(&code_id) {
                let _ = id_revoke(c.app, &node);
                shield_revoke(c.app, &ident);
            }
            c.app
                .audit("enroll_code_revoked", c.ip(), &code_id, "super_admin");
            match codes_list(c.app) {
                Ok(codes) => Resp::json(200, &json!({"status": "ok", "codes": codes})),
                Err(e) => internal(c, &clip(&e, 120)),
            }
        }
        Err(e) => internal(c, &clip(&e, 120)),
    }
}

fn node_known(app: &App, node: &str) -> bool {
    app.cfg().nodes.contains_key(node)
}

fn node_tel(app: &App, node: &str) -> Value {
    let c = app.cfg();
    c.nodes
        .get(node)
        .map(|n| resolve_telemetry(n, &c.settings))
        .unwrap_or(json!({}))
}

fn tel_agent_url(tel: &Value) -> Option<String> {
    (tel["type"] == "agent" && truthy(tel.get("url"))).then(|| {
        crate::util::py_str(&tel["url"])
            .trim_end_matches('/')
            .to_string()
    })
}

fn migrate_reply(app: &App, extra: Value) -> Resp {
    let mut out =
        json!({"status": "ok", "migrating": id_migrating(app), "identities": id_public(app)});
    if let Value::Object(m) = extra {
        for (k, v) in m {
            out[k] = v;
        }
    }
    Resp::json(200, &out)
}

/// POST /api/nodes/migrate {node, action: start | finalize | status} — перевод узла на свои ключи.
fn r_nodes_migrate(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let node = str_or_empty(body.get("node"));
    let action = body
        .get("action")
        .filter(|v| truthy(Some(v)))
        .map(crate::util::py_str)
        .unwrap_or_else(|| "status".into());
    if action == "status" {
        return migrate_reply(app, json!({}));
    }
    if !node_known(app, &node) {
        return err(404, "нет такого узла");
    }
    if action != "start" && action != "finalize" {
        return err(400, "action: start | finalize | status");
    }
    let res: Result<String, String> = if action == "start" {
        if !shield_configured(app) {
            Err("сначала включите защищённый контур".into())
        } else if tel_agent_url(&node_tel(app, &node)).is_none() {
            Err("у узла нет агента".into())
        } else if crate::outbound::identity_active(app, &node).is_some() {
            Err("у узла уже есть личность v2".into())
        } else if !id_migrating(app).is_empty() {
            Err(format!(
                "сначала завершите миграцию узла: {}",
                id_migrating(app).join(", ")
            ))
        } else if app.sec().agent_secret().is_empty() {
            Err(
                "у хаба нет общего секрета кластера — узел старого образца не примет команду"
                    .into(),
            )
        } else {
            crate::shield_enroll::migrate_start(app, &node, c.req.h("Host"))
        }
    } else if id_status(app, &node) != "migrating" {
        Err("узел не в состоянии миграции".into())
    } else {
        let ctx = DangerCtx {
            channel: "migrate".into(),
            ..Default::default()
        };
        let res = crate::exec::node_exec(app, &node, "finalize_v2", &json!({}), 30.0, ctx);
        if !truthy(res.get("ok")) {
            Err(clip(
                &res.get("error")
                    .filter(|e| truthy(Some(e)))
                    .map(crate::util::py_str)
                    .unwrap_or_else(|| "узел не ответил".into()),
                300,
            ))
        } else {
            match id_set_state(app, &node, "active", true) {
                Err(e) => return internal(c, &clip(&e, 120)),
                Ok(_) => {
                    app.audit(
                        "node_migrate_finalized",
                        "",
                        &format!("{node}: узел принимает только подпись своим ключом"),
                        "",
                    );
                    Ok("миграция завершена".to_string())
                }
            }
        }
    };
    match res {
        Err(msg) => err(409, &msg),
        Ok(msg) => migrate_reply(app, json!({"message": msg})),
    }
}

/// `node_rotate_key`: команда /rotate подписана действующим ключом, ответ узла — новым. -> Err(причина).
pub(crate) fn node_rotate_key(app: &App, node: &str) -> Result<(), String> {
    let tel = node_tel(app, node);
    let nxt = id_next_key(app, node);
    let (Some((new_kver, new_key)), Some(url)) = (nxt, tel_agent_url(&tel)) else {
        return Err("у узла нет действующей личности или агента".into());
    };
    let raw = format!(
        "{{\"new_kver\": {new_kver}, \"k_node\": \"{}\"}}",
        hex::encode(new_key)
    );
    let url = format!("{url}/rotate");
    let attempt = || -> Result<Value, String> {
        let (headers, _node, ident, route) = crate::outbound::node_guard(
            app,
            "POST",
            &url,
            Some(raw.as_bytes()),
            vec![("Content-Type".into(), "application/json".into())],
        )?;
        let r = crate::outbound::raw_routed(
            app,
            "POST",
            &url,
            Some(raw.as_bytes()),
            &headers,
            Duration::from_secs(15),
            1 << 20,
            &route,
        )?;
        if r.status >= 400 {
            return Err(format!(
                "HTTP Error {}: {}",
                r.status,
                crate::http::reason(r.status).0
            ));
        }
        if ident.is_some() {
            let nonce = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("X-BF-Nonce"))
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let got = r.headers.get("x-bf-resp-sig").cloned().unwrap_or_default();
            let want = bf_proto::sign_v2::resp_signature(&new_key, &nonce, r.status, Some(&r.body));
            if !bf_proto::util::ct_eq(got.as_bytes(), want.as_bytes()) {
                return Err(format!("ответ узла «{node}» без верной подписи — отброшен"));
            }
        }
        r.json()
    };
    let res = match attempt() {
        Ok(v) => v,
        Err(e) => {
            app.audit(
                "node_rotate_failed",
                "",
                &format!("{node}: {}", clip(&e, 160)),
                "",
            );
            return Err(clip(&e, 200));
        }
    };
    if !(truthy(res.get("ok")) && as_int(res.get("kver")) == Some(new_kver)) {
        return Err(clip(
            &res.get("error")
                .filter(|e| truthy(Some(e)))
                .map(crate::util::py_str)
                .unwrap_or_else(|| "узел не принял ключ".into()),
            200,
        ));
    }
    match id_rotate(app, node) {
        Ok(true) => {}
        Ok(false) => return Err("у узла нет действующей личности".into()),
        Err(e) => return Err(clip(&e, 200)),
    }
    app.audit(
        "node_key_rotated",
        "",
        &format!("{node}: ключ версии {new_kver}"),
        "",
    );
    Ok(())
}

/// POST /api/nodes/rotate {node} — сменить ключ узла сейчас.
fn r_nodes_rotate(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let node = str_or_empty(body.get("node"));
    if !node_known(c.app, &node) {
        return err(404, "нет такого узла");
    }
    if let Err(why) = node_rotate_key(c.app, &node) {
        return err(409, &format!("ключ не сменён: {why}"));
    }
    Resp::json(
        200,
        &json!({"status": "ok", "identities": id_public(c.app)}),
    )
}

/// `node_revoke`: стереть ключи на узле (если доступен), отозвать личность и сертификат, выключить узел,
/// аннулировать его коды переустановки. -> дошла ли команда до узла.
fn node_revoke(app: &App, node: &str, reason: &str, wipe: bool) -> bool {
    let tel = node_tel(app, node);
    let mut wiped = false;
    if wipe && crate::outbound::identity_active(app, node).is_some() {
        if let Some(url) = tel_agent_url(&tel) {
            let raw = serde_json::to_vec(&json!({"reason": clip(reason, 200)})).unwrap_or_default();
            let hs = crate::outbound::agent_headers(app, "POST", "/revoke", &raw);
            if let Ok(res) =
                crate::outbound::post_json(app, &format!("{url}/revoke"), &raw, 8.0, hs)
            {
                wiped = truthy(res.get("revoked"));
            }
        }
    }
    let _ = id_revoke(app, node);
    shield_revoke(app, &bf_proto::shield::node_identity(node));
    {
        let mut c = app.cfg();
        if let Some(n) = c.nodes.get_mut(node) {
            n["enabled"] = json!(false);
            let _ = c.save();
        }
    }
    if let Ok(codes) = codes_list(app) {
        for r in codes {
            if r["for_node"] == node
                && matches!(r["state"].as_str(), Some("issued" | "fetched" | "claimed"))
            {
                let _ = codes_revoke(app, r["code_id"].as_str().unwrap_or(""));
            }
        }
    }
    wiped
}

/// POST /api/nodes/revoke {node, reason?, wipe?} — отозвать узел.
fn r_nodes_revoke(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let node = str_or_empty(body.get("node"));
    if !node_known(c.app, &node) {
        return err(404, "нет такого узла");
    }
    let reason_v = body.get("reason").filter(|v| truthy(Some(v)));
    let reason = reason_v.map(crate::util::py_str).unwrap_or_default();
    let wipe = body.get("wipe") != Some(&Value::Bool(false));
    let wiped = node_revoke(c.app, &node, &reason, wipe);
    c.app.audit(
        "node_revoked",
        c.ip(),
        &format!(
            "{node}{}{}",
            if reason_v.is_some() {
                format!(": {}", clip(&reason, 120))
            } else {
                String::new()
            },
            if wiped {
                " (ключи на узле стёрты)"
            } else {
                " (узел недоступен — ключи на нём не стёрты)"
            }
        ),
        "super_admin",
    );
    Resp::json(
        200,
        &json!({"status": "ok", "wiped": wiped, "identities": id_public(c.app)}),
    )
}

/// POST /api/node/test {node_key, prompt?, system_prompt?} — пробный запрос к модели узла.
fn r_node_test(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let key = str_or_empty(body.get("node_key"));
    let (sys_cfg, llm) = {
        let cfg = app.cfg();
        let Some(n) = cfg.nodes.get(&key) else {
            return Resp::json(404, &json!({"status": "error", "message": "Unknown node"}));
        };
        (
            str_or_empty(n.get("system_prompt")),
            cfg.settings.get("llm").cloned().unwrap_or(json!({})),
        )
    };
    let mut sys_p = if truthy(body.get("system_prompt")) {
        str_or_empty(body.get("system_prompt"))
    } else {
        sys_cfg
    };
    let prompt = if truthy(body.get("prompt")) {
        str_or_empty(body.get("prompt"))
    } else {
        "Кратко представься.".to_string()
    };
    if llm.get("force_language").is_none_or(|v| truthy(Some(v))) {
        sys_p = crate::security::py_strip(&format!(
            "{sys_p}\n\n{}",
            crate::llm::language_rule(&prompt)
        ))
        .to_string();
    }
    let mut opts = llm;
    let mt = as_int(opts.get("max_tokens")).unwrap_or(512);
    opts["stream"] = json!(false);
    opts["max_tokens"] = json!(mt.min(512));
    let mut msgs = vec![];
    if !sys_p.is_empty() {
        msgs.push(json!({"role": "system", "content": sys_p}));
    }
    msgs.push(json!({"role": "user", "content": prompt}));
    Resp::json(200, &crate::llm::query(app, &key, &msgs, &opts, None))
}

/// `r_node_agent_status`: версии и сборки агентов узлов по снимку телеметрии (telemetry.rs).
fn agent_status(app: &App) -> Value {
    use sha2::Digest;
    let rel = agent_release(app);
    let hub_build = if rel.data.is_empty() {
        String::new()
    } else {
        hex::encode(sha2::Sha256::digest(&rel.data))[..12].to_string()
    };
    let version = defaults()["agent_version"].clone();
    let exe_build = crate::release::agent_exe_build(app);
    let (nodes, settings) = {
        let c = app.cfg();
        (c.nodes.clone(), c.settings.clone())
    };
    let snap = crate::telemetry::snapshot()["nodes"].clone();
    let mut out = Map::new();
    for (k, n) in &nodes {
        let t = snap.get(k).cloned().unwrap_or(json!({}));
        let tel = resolve_telemetry(n, &settings);
        let is_local = tel["type"] == "local";
        let is_agent = tel["type"] == "agent" && truthy(tel.get("url"));
        let online = truthy(t.get("online")) || is_local;
        let tb = str_or_empty(t.get("agent_build")).to_string();
        let build = if !tb.is_empty() {
            tb
        } else if is_local {
            "local".to_string()
        } else {
            String::new()
        };
        let kind = crate::release::Kind::of_agent(&str_or_empty(t.get("agent_kind")));
        let want = if kind == crate::release::Kind::Agent {
            exe_build.clone()
        } else {
            hub_build.clone()
        };
        let tv = str_or_empty(t.get("agent_version")).to_string();
        let ver = if !tv.is_empty() {
            json!(tv)
        } else if is_local {
            version.clone()
        } else {
            json!("")
        };
        out.insert(
            k.clone(),
            json!({"name": n.get("name").cloned().unwrap_or(json!(k)), "type": tel.get("type").cloned().unwrap_or(Value::Null),
                   "agent_url": tel.get("url").cloned().unwrap_or("".into()), "online": online,
                   "version": ver, "build": build, "is_local": is_local,
                   "can_update": is_agent && online,
                   "agent": kind.name(),
                   "update_available": is_agent && online && !build.is_empty() && !want.is_empty() && build != want}),
        );
    }
    let any = out.values().any(|v| truthy(v.get("update_available")));
    json!({"status": "ok", "hub_build": hub_build, "hub_version": version, "hub_source": rel.source, "hub_dirty": rel.dirty,
           "hub_bf_agent_build": exe_build,
           "nodes": out, "any_update_available": any})
}

fn r_node_agent_status(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    Resp::json(200, &agent_status(c.app))
}

fn get_node_agent_status(c: &mut Ctx<'_>) -> Resp {
    Resp::json(200, &agent_status(c.app))
}

// ---- GET: установщик, код агента, контур, замер скорости -----------------------------------------------------

fn installer_msg(ps1: bool, msg: &str) -> Vec<u8> {
    let body = if ps1 {
        format!(
            "Write-Host '{}' -ForegroundColor Red",
            msg.replace('\'', "''")
        )
    } else {
        format!("echo '{}' >&2; exit 1", msg.replace('\'', ""))
    };
    let mut raw = if ps1 { vec![0xef, 0xbb, 0xbf] } else { vec![] };
    raw.extend(format!("{body}\n").into_bytes());
    raw
}

/// GET /install-agent.ps1 | /install-agent.sh — установщик с секретом кластера: супер-админу или по ключу установки.
fn get_installer(c: &mut Ctx<'_>) -> Resp {
    let app = c.app;
    let path = c.req.path.clone();
    let ps1 = path.ends_with(".ps1");
    let ip = c.ip().to_string();
    if legacy_retired(app) {
        return text(410, format!("# {}\n", retired_msg()));
    }
    let hub = app.hub_public_url(c.req.h("Host"));
    let port = match q_int(c, "port", agent_port_default(app), 1, 65535) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let itok = install_token_of(c);
    let mut allowed = is_super_admin_role(app.client_role(c.req).as_deref());
    if !itok.is_empty() && is_hub_machine(&ip) {
        app.audit(
            "installer_self_blocked",
            &ip,
            &format!("{path}: установщик на машине хаба, ключ сохранён"),
            "",
        );
        return Resp::bytes(
            409,
            "text/plain; charset=utf-8",
            installer_msg(ps1, dstr("self_install_msg")),
        );
    }
    if !allowed && !itok.is_empty() {
        let (fails, mins) = app.lock_params();
        let wait = app.sec().locked_for(&ip, "enroll");
        if wait > 0 {
            app.audit("installer_denied", &ip, &format!("{path}: locked"), "");
            return text(429, format!("# {}\n", locked_text(wait)));
        }
        match use_install_token(app, &itok, &ip) {
            Ok(()) => {
                allowed = true;
                app.audit("install_token_used", &ip, &path, "");
            }
            Err(why) => {
                app.sec().note_fail(&ip, fails, mins, "enroll");
                app.audit("installer_denied", &ip, &format!("{path}: {why}"), "");
                return text(
                    403,
                    format!(
                        "# {why}\n# Выпустите новый ключ: Настройки -> Узлы -> Установить агент\n"
                    ),
                );
            }
        }
    }
    if !allowed {
        app.audit(
            "installer_denied",
            &ip,
            &format!("{path}: нет ключа установки"),
            "",
        );
        return text(403, "# Установщик доступен супер-админу кластера или по одноразовому ключу.\n# Откройте интерфейс -> Настройки -> Узлы -> «Установить агент»: там готовая команда с ключом.\n".into());
    }
    let secret = app.sec().ensure_agent_secret();
    let token = app
        .settings()
        .pointer("/telemetry/agent_token")
        .filter(|v| truthy(Some(v)))
        .map(crate::util::py_str)
        .unwrap_or_default();
    let pins = if https(app) {
        cert_pins(app).filter(|p| p.self_signed).unwrap_or_default()
    } else {
        CertPins::default()
    };
    let pair = if ps1 {
        new_pair_code(app, 60, "установщик агента", &ip)
    } else {
        String::new()
    };
    let agentq = format!("?u={}", agent_ticket(3600.0));
    let body = dstr(if ps1 { "install_ps1" } else { "install_sh" })
        .replace("%HUB%", &hub)
        .replace("%PORT%", &port.to_string())
        .replace("%TOKEN%", &token)
        .replace("%PAIR%", &pair)
        .replace("%AGENTQ%", &agentq)
        .replace("%SECRET%", &secret)
        .replace("%FP%", &pins.sha256)
        .replace("%PIN%", &pins.spki);
    app.audit("installer_served", &ip, &path, "");
    let mut raw = if ps1 { vec![0xef, 0xbb, 0xbf] } else { vec![] };
    raw.extend(body.into_bytes());
    Resp::bytes(200, "text/plain; charset=utf-8", raw)
}

/// GET /node_agent.py | /agent.py — закоммиченный код агента: супер-админу, по ключу установки, билету или подписи v1.
fn get_agent(c: &mut Ctx<'_>) -> Resp {
    let why = agent_download_denied(c);
    if !why.is_empty() {
        c.app.audit("agent_download_denied", c.ip(), &why, "");
        return text(403, format!("# {why}\n"));
    }
    let rel = agent_release(c.app);
    if rel.data.is_empty() {
        return err(404, "node_agent.py не найден на хабе");
    }
    Resp::bytes(200, "text/plain; charset=utf-8", rel.data)
}

/// GET /api/speedtest?bytes=N — замер скорости (с сессией, как любой /api/*).
fn get_speedtest(c: &mut Ctx<'_>) -> Resp {
    let n = match q_int(c, "bytes", 1_000_000, 1000, 20_000_000) {
        Ok(n) => n as usize,
        Err(r) => return r,
    };
    let chunk = crate::util::random_bytes(65536);
    let mut body = Vec::with_capacity(n);
    while body.len() < n {
        let take = chunk.len().min(n - body.len());
        body.extend_from_slice(&chunk[..take]);
    }
    let mut r = Resp::bytes(200, "application/octet-stream", body);
    r.add("Cache-Control", "no-store");
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_code_is_normalised() {
        assert_eq!(pair_norm(" abcd efgh "), "ABCD-EFGH");
        assert_eq!(pair_norm("ABCD-EFGH"), "ABCD-EFGH");
    }

    #[test]
    fn recommend_small_cpu_node() {
        let r = recommend_node(&json!({"gpus": [], "ram": {"total_gb": 4}, "platform": "Linux"}));
        assert_eq!(r["class"], 0);
        assert_eq!(r["bandwidth_gbs"], 50);
        assert_eq!(r["roles"][0]["id"], "auditor");
    }

    #[test]
    fn recommend_gpu_node() {
        let r = recommend_node(
            &json!({"gpus": [{"name": "NVIDIA GeForce RTX 3070", "mem_total_mb": 8192}], "ram": {"total_gb": 32}}),
        );
        assert_eq!(r["class"], 1);
        assert_eq!(r["bandwidth_gbs"], 448);
        assert_eq!(r["vram_gb"], json!(8.0));
    }

    #[test]
    fn codes_tick_expires_and_drops() {
        let t = 1_000_000.0;
        let mut codes = Map::new();
        codes.insert(
            "a".into(),
            json!({"state": "issued", "expires": t - 1.0, "created": t - 100.0}),
        );
        codes.insert(
            "b".into(),
            json!({"state": "revoked", "expires": t, "done_at": t - KEEP_DONE_S - 1.0}),
        );
        codes.insert(
            "c".into(),
            json!({"state": "claimed", "reserved_until": t - 1.0, "claims": 3, "expires": t + 100.0}),
        );
        assert!(codes_tick(&mut codes, t));
        assert_eq!(codes["a"]["state"], "expired");
        assert!(!codes.contains_key("b"));
        assert_eq!(codes["c"]["state"], "expired");
    }

    #[test]
    fn der_walker_rejects_garbage() {
        assert!(cert_parts(b"\x30\x03\x02\x01").is_none());
        assert!(der_item(&[]).is_none());
    }
}
