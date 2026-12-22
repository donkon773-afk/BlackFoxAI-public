//! Узлы и контур Shield (hub_parts/20_enroll.py): код зачисления, зачисление по коду на порту контура
//! (`/api/enroll/claim`, `/api/enroll/complete`), запросы узла по контуру (`/api/node/hello|bye|renew|renew/confirm`),
//! перевод работающего узла на свои ключи (`node_migrate_start`), выпуск сертификата при спаривании приложением
//! (`r_node_pair` по контуру).
//!
//! Ключи узлу выдаются только по порту контура (`Req.shield`): по открытому порту — отказ всегда. Запрос узла
//! хабу — соединение по контуру с сертификатом ЭТОГО узла и подпись v2 его ключом (направление узел → хаб).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use base64::Engine;
use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::App;
use crate::http::Resp;
use crate::nodes_life as nl;
use crate::shield;
use crate::util::{as_int, now, now_iso, str_or_empty, truthy};

const TTL_MIN_DEFAULT: i64 = 30;
const TTL_MIN_MAX: i64 = 24 * 60;
const RESERVE_S: i64 = 600;
/// Один ответ на всё: нет такого, истёк, отозван, использован.
const NOT_FOUND: &str = "код недействителен — попросите новый";
const PLATFORMS: [&str; 5] = [
    "win-amd64",
    "macos-arm64",
    "macos-x86_64",
    "linux-x86_64",
    "linux-aarch64",
];

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/node/hello" => r_node_hello,
        "/api/node/bye" => r_node_bye,
        "/api/node/renew" => r_node_renew,
        "/api/node/renew/confirm" => r_node_renew_confirm,
        "/api/enroll/claim" => r_enroll_claim,
        "/api/enroll/complete" => r_enroll_complete,
        "/api/nodes/enroll_code" => r_enroll_code,
        _ => return None,
    })
}

fn err(code: u16, msg: &str) -> Resp {
    Resp::json(code, &json!({"error": msg}))
}

fn err2(code: u16, error: &str, message: &str) -> Resp {
    Resp::json(code, &json!({"error": error, "message": message}))
}

fn clip(s: &str, n: usize) -> String {
    crate::util::clip(s, n)
}

fn internal(c: &Ctx<'_>, what: &str) -> Resp {
    Resp::json(500, &c.app.internal_error(c.req, what, ""))
}

/// Пароль зашифрованного ключа узла: 32 случайных байта, urlsafe base64 без `=`.
fn new_key_pass() -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(crate::util::random_bytes(32))
}

// ---- состояние в памяти: незавершённые зачисления и последний hello -------------------------------------------

#[derive(Clone)]
struct Probe {
    probe: String,
    node: String,
    ip: String,
    ident: String,
}

fn probes() -> &'static Mutex<HashMap<String, Probe>> {
    static P: OnceLock<Mutex<HashMap<String, Probe>>> = OnceLock::new();
    P.get_or_init(Default::default)
}

/// Зачисление по коду не завершится: забыть его проверочное слово (`_enroll_probes.pop`). -> (узел, личность).
pub fn forget_probe(code_id: &str) -> Option<(String, String)> {
    probes()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(code_id)
        .map(|p| (p.node, p.ident))
}

/// `_node_seen`: узел -> последний hello {at, ip, llm, agent_version, build}.
pub fn node_seen() -> &'static Mutex<HashMap<String, Value>> {
    static S: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

// ---- коды зачисления (enroll.py Codes) ------------------------------------------------------------------------

/// `Codes.issue`. -> (код, запись для интерфейса). Сам код на хабе не хранится — только хэш.
fn codes_issue(
    app: &App,
    trust: &Value,
    ttl_min: Option<&Value>,
    note: &str,
    for_node: &str,
    by: &str,
) -> Result<Result<(String, Value), String>, String> {
    let trust = match trust.as_str() {
        Some(t @ ("friend" | "owner")) => t.to_string(),
        _ => return Ok(Err("trust: friend | owner".into())),
    };
    let ttl = match ttl_min {
        None => TTL_MIN_DEFAULT,
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.as_i64().unwrap_or(0),
        _ => 0,
    };
    if !(1..=TTL_MIN_MAX).contains(&ttl) {
        return Ok(Err(format!("ttl_min: целое от 1 до {TTL_MIN_MAX}")));
    }
    let code = bf_proto::enroll::new_code().map_err(|e| e.to_string())?;
    let hash = bf_proto::enroll::code_hash(&code).unwrap_or_default();
    let t = now();
    let cid = format!("c{}", crate::util::token_hex(6));
    let hint: String = code
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let rec = json!({"hash": hash, "state": "issued", "trust": trust, "note": clip(note, 120),
                     "for_node": clip(for_node, 32), "by": clip(by, 60), "created": t, "expires": t + (ttl * 60) as f64,
                     "claims": 0, "hint": hint});
    let public = nl::code_public(&cid, &rec);
    nl::codes_update(app, |codes| {
        nl::codes_tick(codes, t);
        codes.insert(cid.clone(), rec);
        ((), true)
    })?;
    Ok(Ok((code, public)))
}

fn find_code<'a>(codes: &'a Map<String, Value>, code: &str) -> Option<&'a String> {
    let h = bf_proto::enroll::code_hash(code)?;
    codes.iter().find_map(|(cid, r)| {
        let stored = r.get("hash").and_then(Value::as_str).unwrap_or("");
        bf_proto::util::ct_eq(stored.as_bytes(), h.as_bytes()).then_some(cid)
    })
}

/// `Codes.claim`: зарезервировать код за адресом и отпечатком устройства. -> (code_id, запись) или причина.
fn codes_claim(
    app: &App,
    code: &str,
    ip: &str,
    device_fp: &str,
) -> Result<Result<(String, Value), &'static str>, String> {
    let fp = clip(device_fp, 128);
    nl::codes_update(app, |codes| {
        let t = now();
        let changed = nl::codes_tick(codes, t);
        let Some(cid) = find_code(codes, code).cloned() else {
            return (Err(NOT_FOUND), true);
        };
        let rec = codes.get_mut(&cid).and_then(Value::as_object_mut).unwrap();
        let state = rec
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !matches!(state.as_str(), "issued" | "fetched" | "claimed") {
            return (Err(NOT_FOUND), true);
        }
        if state == "claimed" {
            if rec.get("reserved_ip").and_then(Value::as_str) != Some(ip)
                || rec.get("reserved_fp").and_then(Value::as_str) != Some(fp.as_str())
            {
                return (Err(NOT_FOUND), changed); // код занят другим узлом — тот же ответ
            }
        } else {
            let n = as_int(rec.get("claims")).unwrap_or(0) + 1;
            rec.insert("claims".into(), json!(n));
        }
        rec.insert("state".into(), "claimed".into());
        rec.insert("reserved_ip".into(), ip.into());
        rec.insert("reserved_fp".into(), fp.clone().into());
        rec.insert("reserved_until".into(), json!(t + RESERVE_S as f64));
        let public = nl::code_public(&cid, &Value::Object(rec.clone()));
        (Ok((cid, public)), true)
    })
}

/// `Codes.peek`: код действует (файлы агента и среда Python — только обладателю живого кода); выданный код
/// становится «fetched».
pub(crate) fn codes_peek(app: &App, code: &str) -> bool {
    if code.is_empty() {
        return false;
    }
    nl::codes_update(app, |codes| {
        let changed = nl::codes_tick(codes, now());
        let Some(cid) = find_code(codes, code).cloned() else {
            return (false, changed);
        };
        let rec = codes.get_mut(&cid).and_then(Value::as_object_mut).unwrap();
        match rec.get("state").and_then(Value::as_str).unwrap_or("") {
            "issued" => {
                rec.insert("state".into(), "fetched".into());
                (true, true)
            }
            "fetched" | "claimed" => (true, changed),
            _ => (false, changed),
        }
    })
    .unwrap_or(false)
}

fn codes_bind_node(app: &App, code_id: &str, node: &str) -> Result<(), String> {
    nl::codes_update(app, |codes| match codes.get_mut(code_id) {
        Some(r) => {
            r["node_id"] = json!(clip(node, 32));
            ((), true)
        }
        None => ((), false),
    })
}

/// `Codes.complete`: узел доказал владение ключами — код израсходован (только тот адрес, что резервировал).
fn codes_complete(app: &App, code_id: &str, ip: &str, node: &str) -> Result<bool, String> {
    nl::codes_update(app, |codes| {
        let t = now();
        nl::codes_tick(codes, t);
        let Some(rec) = codes.get_mut(code_id).and_then(Value::as_object_mut) else {
            return (false, true);
        };
        if rec.get("state").and_then(Value::as_str) != Some("claimed")
            || rec.get("reserved_ip").and_then(Value::as_str) != Some(ip)
            || rec.get("node_id").and_then(Value::as_str) != Some(node)
        {
            return (false, true);
        }
        rec.insert("state".into(), "consumed".into());
        rec.insert("done_at".into(), json!(t));
        for k in ["reserved_ip", "reserved_fp", "reserved_until"] {
            rec.remove(k);
        }
        (true, true)
    })
}

// ---- реестр личностей (node_identity.py Registry) --------------------------------------------------------------

/// `Registry.enroll`: выдать узлу личность (версия ключа растёт). -> файл личности для узла (creds.v2).
pub(crate) fn id_enroll(app: &App, node: &str, v1_disabled: bool) -> Result<Value, String> {
    if !bf_proto::sign_v2::valid_node_id(node) {
        return Err("имя узла: строчные латинские буквы, цифры и _, до 32 знаков".into());
    }
    let kver = nl::id_update(app, |nodes| {
        let old = nodes.get(node).cloned().unwrap_or(json!({}));
        let had = nodes.contains_key(node);
        let kver = as_int(old.get("kver")).unwrap_or(0) + 1;
        let enrolled = old
            .get("enrolled_at")
            .filter(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or_else(|| json!(now_iso()));
        nodes.insert(
            node.into(),
            json!({"status": "active", "kver": kver, "v1_disabled": v1_disabled, "key_at": now(),
                   "enrolled_at": enrolled, "rotated_at": if had { now_iso() } else { String::new() }}),
        );
        (kver, true)
    })?;
    let master = app.sec().node_master();
    let k = bf_proto::sign_v2::derive_k_node(&master, node, kver);
    Ok(
        json!({"v": 2, "node_id": node, "kver": kver, "k_node": hex::encode(k), "v1_disabled": v1_disabled}),
    )
}

/// `Registry.bind_device`: закрепить узел за устройством Tailscale.
pub(crate) fn id_bind_device(app: &App, node: &str, ts: &Value) -> Result<bool, String> {
    nl::id_update(app, |nodes| {
        let Some(rec) = nodes.get_mut(node).and_then(Value::as_object_mut) else {
            return (false, false);
        };
        if truthy(Some(ts)) {
            let mut b = Map::new();
            for k in ["stable_id", "login", "hostname"] {
                b.insert(k.into(), json!(clip(&str_or_empty(ts.get(k)), 120)));
            }
            rec.insert("ts".into(), Value::Object(b));
        }
        rec.remove("ts_mismatch");
        (true, true)
    })
}

/// `ts_whois`: устройство тейлнета за адресом {stable_id, login, hostname} или None.
pub(crate) fn ts_whois(ip: &str) -> Option<Value> {
    let d = crate::net::tailscale_whois(ip)?;
    let n = d.get("Node")?;
    let sid = n
        .get("StableID")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let host = n
        .get("ComputedName")
        .filter(|v| truthy(Some(v)))
        .or_else(|| n.get("Name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let login = d
        .pointer("/UserProfile/LoginName")
        .and_then(Value::as_str)
        .unwrap_or("");
    Some(json!({"stable_id": sid, "login": login, "hostname": host}))
}

// ---- релизы агента (release_sign.Releases) ----------------------------------------------------------------------

/// `RELEASES.public_key()`: {"n", "e": 65537} или None.
fn release_public_key(app: &App) -> Option<Value> {
    let d = bf_store::read_json(&app.data_dir.join("releases").join("release_pub.json")).ok()??;
    (truthy(d.get("n")) && d.get("e") == Some(&json!(65537))).then_some(d)
}

/// Файл, который хаб раздаёт узлам: закоммиченный HEAD (в git-репозитории) или файл с диска.
fn release_file(app: &App, name: &str) -> Vec<u8> {
    if name == crate::release::AGENT_EXE {
        return crate::release::agent_exe(app);
    }
    if name == "node_agent.py" {
        return nl::agent_release(app).data;
    }
    let mut c = std::process::Command::new("git");
    c.arg("-C")
        .arg(&app.base)
        .args(["show", &format!("HEAD:{name}")]);
    if let Some(o) = crate::net::run_timeout(c, std::time::Duration::from_secs(20)) {
        if o.status.success() && !o.stdout.is_empty() {
            return o.stdout;
        }
    }
    std::fs::read(app.base.join(name)).unwrap_or_default()
}

/// `release_for_head()["seq"]`: номер последнего неотозванного релиза вида агента, который зачисляется (bf-agent —
/// выпуски с bf-agent.exe, Python-агент — с node_agent.py), если его файлы совпадают с тем, что хаб раздаёт; иначе 0.
/// Архив пакета инструментов здесь не сверяется — номер может оказаться выше, чем у Python (порог отката на узле
/// строже), но не ниже.
fn release_seq_for_head(app: &App, kind: crate::release::Kind) -> i64 {
    let root = app.data_dir.join("releases");
    let Ok(Some(idx)) = bf_store::read_json(&root.join("releases.json")) else {
        return 0;
    };
    let rows = idx
        .as_array()
        .cloned()
        .or_else(|| idx.get("releases").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let names: &[&str] = match kind {
        crate::release::Kind::Agent => &[crate::release::AGENT_EXE],
        crate::release::Kind::Python => &["node_agent.py", "shield.py"],
    };
    for rec in rows.iter().rev() {
        let has_exe = rec
            .pointer("/manifest/files")
            .and_then(Value::as_array)
            .is_some_and(|f| {
                f.iter().any(|x| {
                    x.get("name").and_then(Value::as_str) == Some(crate::release::AGENT_EXE)
                })
            });
        if truthy(rec.get("revoked")) || has_exe != (kind == crate::release::Kind::Agent) {
            continue;
        }
        let seq = as_int(rec.get("seq")).unwrap_or(0);
        let d = root.join(seq.to_string());
        for name in names {
            match std::fs::read(d.join(name)) {
                Ok(data) if data == release_file(app, name) => {}
                _ => return 0,
            }
        }
        return seq;
    }
    0
}

// ---- узлы ------------------------------------------------------------------------------------------------------

/// `enroll_node_id`: имя узла из имени хоста — [a-z0-9_]{1,32}, уникальное.
fn enroll_node_id(hostname: &str, taken: &Map<String, Value>) -> String {
    let lower = hostname.to_lowercase();
    let mut s = String::new();
    let mut gap = false;
    for ch in lower.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            if gap {
                s.push('_');
                gap = false;
            }
            s.push(ch);
        } else {
            gap = true;
        }
    }
    if gap {
        s.push('_');
    }
    let base: String = s.trim_matches('_').chars().take(28).collect();
    let base = if base.is_empty() {
        "node".to_string()
    } else {
        base
    };
    let (mut name, mut n) = (base.clone(), 2);
    while taken.contains_key(&name) {
        name = format!("{base}_{n}");
        n += 1;
    }
    name
}

/// `node_autoconfig`: адрес и модель LLM-сервера узла, зачисленного по коду, — из того, что узел нашёл у себя.
/// Только узел с пометкой auto. -> изменилось ли что-то.
pub fn node_autoconfig(app: &App, node: &str, llm: Option<&Value>) -> bool {
    let Some(list) = llm.and_then(Value::as_array).filter(|l| !l.is_empty()) else {
        return false;
    };
    let cfg = app.cfg().nodes.get(node).cloned().unwrap_or(json!({}));
    if !truthy(cfg.get("auto")) || truthy(cfg.get("enabled")) {
        return false;
    }
    let best = list
        .iter()
        .find(|i| i.is_object() && truthy(i.get("models")))
        .or_else(|| list.iter().find(|i| i.is_object()));
    let Some(best) = best else {
        return false;
    };
    let port = match best.get("port") {
        Some(Value::Number(n)) => n.as_f64().map(|f| f.trunc() as i64),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        Some(Value::Bool(b)) => Some(*b as i64),
        _ => None,
    };
    let Some(port) = port.filter(|p| (1..=65535).contains(p)) else {
        return false;
    };
    let host =
        crate::nodes::endpoint_host(cfg.get("endpoint").and_then(Value::as_str).unwrap_or(""));
    let hh = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    let endpoint = format!("http://{hh}:{port}/v1/chat/completions");
    let models: Vec<String> = best
        .get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|m| clip(m, 160))
                .collect()
        })
        .unwrap_or_default();
    let mut upd: Vec<(&str, String)> = vec![];
    if cfg.get("endpoint").and_then(Value::as_str) != Some(endpoint.as_str()) {
        upd.push(("endpoint", endpoint));
    }
    let cur_model = cfg.get("model").and_then(Value::as_str).unwrap_or("");
    if !models.is_empty() && !models.iter().any(|m| m == cur_model) {
        upd.push(("model", models[0].clone()));
    }
    if upd.is_empty() {
        return false;
    }
    {
        let mut c = app.cfg();
        if let Some(n) = c.nodes.get_mut(node) {
            for (k, v) in &upd {
                n[*k] = json!(v);
            }
        }
        let _ = c.save();
    }
    let detail = upd
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ");
    app.audit(
        "node_autoconfig",
        "",
        &format!("{node}: {}", clip(&detail, 200)),
        "",
    );
    true
}

/// `node_autoenable`: узел с пометкой auto включается сам, когда его LLM-сервер ответил хабу.
fn node_autoenable(app: &App, node: &str) {
    let cfg = app.cfg().nodes.get(node).cloned().unwrap_or(json!({}));
    if !truthy(cfg.get("auto")) || truthy(cfg.get("enabled")) || !truthy(cfg.get("model")) {
        return;
    }
    if crate::nodes_api::ping_node(app, node)
        .get("status")
        .and_then(Value::as_str)
        == Some("online")
    {
        {
            let mut c = app.cfg();
            if let Some(n) = c.nodes.get_mut(node).and_then(Value::as_object_mut) {
                n.insert("enabled".into(), json!(true));
                n.shift_remove("auto");
            }
            let _ = c.save();
        }
        app.audit(
            "node_autoenabled",
            "",
            &format!("{node}: LLM-сервер отвечает, узел включён"),
            "",
        );
    }
}

fn set_node_enabled(app: &App, node: &str, on: bool) {
    let mut c = app.cfg();
    if let Some(n) = c.nodes.get_mut(node) {
        n["enabled"] = json!(on);
        let _ = c.save();
    }
}

// ---- запрос узла по контуру -------------------------------------------------------------------------------------

/// `node_signed_request`: соединение по контуру с сертификатом ЭТОГО узла и подпись его ключом (узел → хаб).
fn node_signed_request(c: &Ctx<'_>, body: &Value) -> Result<String, Resp> {
    let app = c.app;
    let ip = c.ip();
    let node = str_or_empty(body.get("node_id"));
    if !(c.req.shield && shield::shield_on(app))
        || node.is_empty()
        || c.req.shield_peer != bf_proto::shield::node_identity(&node)
    {
        return Err(err2(
            403,
            "node_cert_required",
            "нужно соединение по контуру с сертификатом этого узла",
        ));
    }
    let ident = crate::outbound::identity_active(app, &node);
    let Some((kver, k_node)) = ident.filter(|_| app.cfg().nodes.contains_key(&node)) else {
        return Err(err2(403, "node_unknown", "у узла нет действующей личности"));
    };
    if let Err(why) = verify_n2h(c, &node, kver, &k_node) {
        app.audit("node_request_denied", ip, &format!("{node}: {why}"), "");
        return Err(err2(403, "bad_signature", &why));
    }
    Ok(node)
}

/// `verify_signature_v2(..., direction="n2h")` с запоминанием nonce (общий кэш с подписью v1, как `_nonce_seen`).
fn verify_n2h(c: &Ctx<'_>, node: &str, kver: i64, k_node: &[u8; 32]) -> Result<(), String> {
    let h = |k: &str| c.req.h(k).to_string();
    let hs = bf_proto::sign_v2::Headers {
        node: h("X-BF-Node"),
        kver: h("X-BF-Kver"),
        ts: h("X-BF-Ts"),
        nonce: h("X-BF-Nonce"),
        sig: h("X-BF-Sig2"),
    };
    let creds = bf_proto::sign_v2::NodeCreds {
        node_id: node.to_string(),
        kver,
        k_node: k_node.to_vec(),
        prev: None,
    };
    let mut g = nl::v1_nonces().lock().unwrap_or_else(|e| e.into_inner());
    let mono = g.1.elapsed().as_secs_f64();
    bf_proto::sign_v2::verify_signature(
        Some(&creds),
        "POST",
        &c.req.target,
        &c.req.body,
        &hs,
        bf_proto::sign_v2::Direction::N2h,
        now(),
        Some((&mut g.0, mono)),
    )
    .map_err(|e| e.to_string())
}

/// POST /api/node/hello — «я жив» от узла: найденные LLM-серверы и версия; в ответе — состояние kill-switch.
fn r_node_hello(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let node = match node_signed_request(c, body) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let app = c.app;
    let llm: Vec<Value> = body
        .get("llm")
        .and_then(Value::as_array)
        .map(|a| a.iter().take(16).cloned().collect())
        .unwrap_or_default();
    node_seen()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            node.clone(),
            json!({"at": now(), "ip": c.ip(), "llm": llm,
               "agent_version": clip(&str_or_empty(body.get("agent_version")), 20),
               "build": clip(&str_or_empty(body.get("build")), 16)}),
        );
    // `abs(time.time() - int(body.get("time") or 0))`; не число — 0
    let drift = match body.get("time") {
        v if !truthy(v) => now(),
        Some(Value::Number(n)) => (now() - n.as_f64().map(f64::trunc).unwrap_or(0.0)).abs(),
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .map(|t| (now() - t as f64).abs())
            .unwrap_or(0.0),
        Some(Value::Bool(true)) => now() - 1.0,
        _ => 0.0,
    };
    let llm_v = body.get("llm").filter(|v| v.is_array());
    let auto = node_autoconfig(app, &node, llm_v)
        || truthy(app.cfg().nodes.get(&node).and_then(|n| n.get("auto")));
    if auto {
        let n = node.clone();
        crate::app::spawn_bg("node-autoenable", move |app| node_autoenable(app, &n));
    } else {
        let n = node.clone();
        crate::app::spawn_bg("node-engine-failover", move |app| {
            crate::node_engines::hello_failover(app, &n)
        });
    }
    let (ks, enabled) = {
        let c = app.cfg();
        (
            crate::api::killswitch(&c.settings),
            truthy(c.nodes.get(&node).and_then(|n| n.get("enabled"))),
        )
    };
    Resp::json(
        200,
        &json!({"status": "ok", "halt": truthy(ks.get("active")),
                "halt_reason": clip(&str_or_empty(ks.get("reason")), 200),
                "hub_time": now() as i64, "clock_drift_s": drift as i64, "enabled": enabled}),
    )
}

/// POST /api/node/bye — узел выходит из кластера по воле человека на нём: сертификат и личность отзываются.
fn r_node_bye(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let node = match node_signed_request(c, body) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let app = c.app;
    if let Err(e) = nl::id_revoke(app, &node) {
        return internal(c, &clip(&e, 120));
    }
    if let Err(e) = shield::revoke(app, &bf_proto::shield::node_identity(&node)) {
        return internal(c, &clip(&e, 120));
    }
    set_node_enabled(app, &node, false);
    node_seen()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&node);
    app.audit(
        "node_left",
        c.ip(),
        &format!("{node}: узел вышел сам, сертификат и личность отозваны"),
        "",
    );
    Resp::json(200, &json!({"status": "ok"}))
}

/// POST /api/node/renew — продление сертификата контура: новый ключ зашифрован, прежний сертификат действует,
/// пока узел не подтвердит новый.
fn r_node_renew(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let node = match node_signed_request(c, body) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let app = c.app;
    let ip = c.ip().to_string();
    let pass = new_key_pass();
    let res = shield::issue(
        app,
        &bf_proto::shield::node_identity(&node),
        std::slice::from_ref(&ip),
        &[],
        Some(&pass),
        None,
        Some(shield::NODE_LEAF_DAYS),
        true,
    );
    match res {
        Err(e) => {
            app.audit(
                "node_renew_failed",
                &ip,
                &format!("{node}: {}", clip(&e, 160)),
                "",
            );
            Resp::json(500, &json!({"error": "issue_failed"}))
        }
        Ok((cert, key_enc)) => {
            app.audit("node_renew_issued", &ip, &node, "");
            Resp::json(
                200,
                &json!({"status": "ok", "cert_pem": cert, "key_pem_enc": key_enc, "key_pass": pass,
                        "sha256": shield::cert_pin_pem(&cert)}),
            )
        }
    }
}

/// POST /api/node/renew/confirm — узел пришёл уже с НОВЫМ сертификатом: прежний отзывается.
fn r_node_renew_confirm(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let node = match node_signed_request(c, body) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let app = c.app;
    let ident = bf_proto::shield::node_identity(&node);
    match shield::confirm_renewal(app, &ident, &c.req.shield_der) {
        Ok(true) => {}
        Ok(false) => {
            return err2(
                409,
                "renew_not_confirmed",
                "подтверждение должно прийти с новым сертификатом",
            )
        }
        Err(e) => return internal(c, &clip(&e, 120)),
    }
    {
        let mut cfg = app.cfg();
        if let Some(n) = cfg.nodes.get_mut(&node) {
            if !n.get("shield").is_some_and(Value::is_object) {
                n["shield"] = json!({});
            }
            n["shield"]["issued"] = json!(now_iso());
            n["shield"]["sha256"] = json!(bf_proto::shield::cert_pin_der(&c.req.shield_der));
            let _ = cfg.save();
        }
    }
    app.audit(
        "node_renewed",
        c.ip(),
        &format!("{node}: сертификат продлён, прежний отозван"),
        "",
    );
    Resp::json(200, &json!({"status": "ok"}))
}

// ---- зачисление по коду ----------------------------------------------------------------------------------------

/// POST /api/nodes/enroll_code {trust?, ttl_min?, note?, for_node?} — код зачисления (супер-админ с паролем).
fn r_enroll_code(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    if !shield::shield_on(app) {
        return err(409, "Сначала включите защищённый контур (Безопасность → Контур): ключи узлу выдаются только через него");
    }
    let for_node = str_or_empty(body.get("for_node"));
    if !for_node.is_empty() && !app.cfg().nodes.contains_key(&for_node) {
        return err(400, "for_node: такого узла нет");
    }
    let by = {
        let (_, name) = app.request_identity(c.req, Some(&c.client));
        if name.is_empty() {
            app.client_role(c.req).unwrap_or_default()
        } else {
            name
        }
    };
    let trust = body
        .get("trust")
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or(json!("friend"));
    let note = body
        .get("note")
        .filter(|v| truthy(Some(v)))
        .map(crate::util::py_str)
        .unwrap_or_default();
    let (code, rec) = match codes_issue(
        app,
        &trust,
        body.get("ttl_min"),
        &note,
        &for_node,
        &clip(&by, 60),
    ) {
        Ok(Ok(x)) => x,
        Ok(Err(e)) => return err(400, &e),
        Err(e) => return err(400, &e),
    };
    app.audit(
        "enroll_code_issued",
        c.ip(),
        &format!(
            "{}, {}{}",
            rec["code_id"].as_str().unwrap_or(""),
            rec["trust"].as_str().unwrap_or(""),
            if for_node.is_empty() {
                String::new()
            } else {
                format!(", для узла {for_node}")
            }
        ),
        "super_admin",
    );
    let hub = app.hub_public_url(c.req.h("Host"));
    let mut out = json!({"status": "ok", "code": code, "ca_pin": shield::pin(app), "profile": "full",
                         "shield_port": shield::hub_port(app), "hub": hub});
    if let Value::Object(m) = rec {
        for (k, v) in m {
            out[k] = v;
        }
    }
    // команда установки: хэш скрипта и отпечаток ЦС едут в ней самой (boot.rs)
    let pin = out["ca_pin"].as_str().unwrap_or("").to_string();
    if let Some(m) = crate::boot::enroll_command_fields(app, &hub, &code, &pin) {
        for (k, v) in m {
            out[k] = v;
        }
    }
    Resp::json(200, &out)
}

/// POST /api/enroll/claim — узел предъявляет код и получает личность. Только на порту контура.
fn r_enroll_claim(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let ip = c.ip().to_string();
    if !(c.req.shield && shield::shield_on(app)) {
        return err2(
            403,
            "shield_required",
            "зачисление — только через порт защищённого контура",
        );
    }
    if nl::is_hub_machine(&ip) {
        app.audit(
            "pair_self_blocked",
            &ip,
            &clip(&str_or_empty(body.get("hostname")), 40),
            "",
        );
        return err2(
            409,
            "pair_self_blocked",
            "Это машина самого хаба: её агент уже встроен. Код не израсходован.",
        );
    }
    let (fails, mins) = app.lock_params();
    let wait = app.sec().locked_for(&ip, "enroll");
    if wait > 0 {
        app.audit("enroll_failed", &ip, "locked", "");
        return nl::locked_reply(wait);
    }
    if let Err(e) = enroll_sweep(app) {
        return internal(c, &clip(&e, 120));
    }
    if str_or_empty(body.get("ts_ip")) != ip {
        app.audit(
            "enroll_failed",
            &ip,
            "ts_ip не совпал с адресом собеседника",
            "",
        );
        return err2(
            403,
            "ts_ip_mismatch",
            "адрес узла в запросе не совпал с адресом соединения",
        );
    }
    let claimed = match codes_claim(
        app,
        &str_or_empty(body.get("code")),
        &ip,
        &str_or_empty(body.get("device_fp")),
    ) {
        Ok(r) => r,
        Err(e) => return internal(c, &clip(&e, 120)),
    };
    let (code_id, rec) = match claimed {
        Ok(x) => x,
        Err(why) => {
            let locked = app.sec().note_fail(&ip, fails, mins, "enroll");
            app.audit(
                "enroll_failed",
                &ip,
                &format!("код{}", if locked { " lockout" } else { "" }),
                "",
            );
            return err2(404, "not_found", why);
        }
    };
    app.sec().note_success(&ip, "enroll");
    let hostname = clip(
        crate::security::py_strip(
            &body
                .get("hostname")
                .filter(|v| truthy(Some(v)))
                .map(crate::util::py_str)
                .unwrap_or_else(|| "node".into()),
        ),
        40,
    );
    let hw = body
        .get("hw")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(json!({}));
    let gpus: Vec<Value> = hw
        .get("gpus")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|g| g.is_object())
                .take(8)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let agent_port = {
        let d = nl::agent_port_default(app);
        let v = if truthy(body.get("agent_port")) {
            as_int(body.get("agent_port")).unwrap_or(8766)
        } else {
            d
        };
        if (1..=65535).contains(&v) {
            v
        } else {
            8766
        }
    };
    let platform = str_or_empty(body.get("platform"));
    let hw_text = {
        let parts: Vec<String> = gpus
            .iter()
            .map(|g| {
                let name = g
                    .get("name")
                    .map(crate::util::py_str)
                    .unwrap_or_else(|| "GPU".into());
                let gb = (crate::util::float_or0(g.get("mem_total_mb")) / 1024.0).round_ties_even();
                format!("{} {}GB", clip(&name, 40), gb as i64)
            })
            .collect();
        if parts.is_empty() {
            clip(&platform, 40)
        } else {
            parts.join(", ")
        }
    };
    let for_node = str_or_empty(rec.get("for_node"));
    let trust = str_or_empty(rec.get("trust"));
    let tel = json!({"type": "agent", "url": format!("http://{ip}:{agent_port}")});
    let existing = {
        let cfg = app.cfg();
        if !for_node.is_empty() && cfg.nodes.contains_key(&for_node) {
            Some(for_node.clone())
        } else {
            let prefix = format!("http://{ip}:");
            cfg.nodes
                .iter()
                .find(|(_, n)| {
                    n.pointer("/telemetry/url")
                        .and_then(Value::as_str)
                        .is_some_and(|u| u.starts_with(&prefix))
                })
                .map(|(k, _)| k.clone())
        }
    };
    let key = if let Some(k) = existing.clone() {
        // переустановка: настройки узла сохраняются
        let mut cfg = app.cfg();
        if let Some(n) = cfg.nodes.get_mut(&k) {
            if !hw_text.is_empty() {
                n["hardware"] = json!(hw_text);
            } else if n.get("hardware").is_none() {
                n["hardware"] = json!("");
            }
            n["telemetry"] = tel.clone();
        }
        if let Err(e) = cfg.save() {
            drop(cfg);
            return internal(c, &format!("config: {}", clip(&e, 100)));
        }
        k
    } else {
        let hwv = json!({"gpus": gpus, "ram": hw.get("ram").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({})),
                         "cpu": hw.get("cpu").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({})), "platform": platform});
        let role = nl::recommend_node(&hwv)
            .get("roles")
            .and_then(|r| r.get(0))
            .cloned()
            .unwrap_or(json!({}));
        let rs = |k: &str| {
            role.get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let mut cfg = app.cfg();
        let key = enroll_node_id(&hostname, &cfg.nodes);
        let tag = rs("tag");
        let avatar = rs("avatar");
        let rname = rs("name");
        let node = json!({"name": hostname, "tag": clip(if tag.is_empty() { "NODE" } else { &tag }, 10),
                          "avatar": if avatar.is_empty() { "🖥️".to_string() } else { avatar },
                          "role": if rname.is_empty() { "Универсальный ассистент".to_string() } else { rname },
                          "system_prompt": rs("prompt"), "hardware": hw_text,
                          "endpoint": format!("http://{ip}:1234/v1/chat/completions"), "enabled": false,
                          "auto": true, "telemetry": tel});
        cfg.nodes.insert(key.clone(), node);
        if let Err(e) = cfg.save() {
            drop(cfg);
            return internal(c, &format!("config: {}", clip(&e, 100)));
        }
        drop(cfg);
        node_autoconfig(app, &key, body.get("llm"));
        key
    };
    let ident = bf_proto::shield::node_identity(&key);
    let pass = new_key_pass();
    let issued = (|| -> Result<(String, String, Value), String> {
        // ключ узла на хабе не остаётся
        let (cert, key_enc) = shield::issue(
            app,
            &ident,
            std::slice::from_ref(&ip),
            &[],
            Some(&pass),
            None,
            Some(shield::NODE_LEAF_DAYS),
            false,
        )?;
        // перевод работающего узла (Э6): общий секрет действует до финализации; новый узел его не получает вовсе
        let migrating = truthy(body.get("migrate"))
            && existing.is_some()
            && existing.as_deref() == Some(for_node.as_str());
        let creds = id_enroll(app, &key, !migrating)?;
        if migrating {
            nl::id_set_state(app, &key, "migrating", false)?;
        }
        Ok((cert, key_enc, creds))
    })();
    let (cert, key_enc, creds) = match issued {
        Ok(x) => x,
        Err(e) => {
            app.audit(
                "enroll_failed",
                &ip,
                &format!("выпуск: {}", clip(&e, 160)),
                "",
            );
            return err2(500, "issue_failed", "хаб не смог выпустить ключи узла");
        }
    };
    let seen = ts_whois(&ip);
    if let Some(s) = &seen {
        let _ = id_bind_device(app, &key, s);
    }
    let pub_key = release_public_key(app);
    {
        let mut cfg = app.cfg();
        if let Some(n) = cfg.nodes.get_mut(&key) {
            // один порт (Э6): узел, зачисленный по коду, принимает контур на порту агента
            let sport = if truthy(body.get("mux")) {
                agent_port
            } else {
                shield::node_port(app)
            };
            n["shield"] = json!({"identity": ident, "port": sport, "issued": now_iso(),
                                 "sha256": shield::cert_pin_pem(&cert), "required": true});
            n["trust"] = json!(trust);
            if pub_key.is_some() {
                n["release_pinned"] = json!(true); // ключ релиза закрепляется на узле при установке (L5)
            }
        }
        if let Err(e) = cfg.save() {
            drop(cfg);
            return internal(c, &format!("config: {}", clip(&e, 100)));
        }
    }
    let probe = crate::util::new_token(24);
    probes().lock().unwrap_or_else(|e| e.into_inner()).insert(
        code_id.clone(),
        Probe {
            probe: probe.clone(),
            node: key.clone(),
            ip: ip.clone(),
            ident: ident.clone(),
        },
    );
    if let Err(e) = codes_bind_node(app, &code_id, &key) {
        return internal(c, &clip(&e, 120));
    }
    let login = seen
        .as_ref()
        .and_then(|s| s.get("login"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|l| format!(", Tailscale: {l}"))
        .unwrap_or_default();
    app.audit(
        "enroll_claimed",
        &ip,
        &format!("{hostname} → {key} ({trust}{login})"),
        "",
    );
    let mut hub_ips: Vec<String> = crate::nodes::host_ips().into_iter().collect();
    hub_ips.sort();
    Resp::json(
        200,
        &json!({"status": "ok", "node_id": key, "code_id": code_id, "profile": "full", "trust": trust,
                "release_pub": pub_key.as_ref().map(|p| json!({"n": p["n"], "e": p["e"]})),
                "release_seq": release_seq_for_head(app, crate::release::Kind::of_agent(&str_or_empty(body.get("agent")))),
                "creds": creds, "ca_pem": shield::ca_pem(app), "cert_pem": cert, "key_pem_enc": key_enc, "key_pass": pass,
                "identity": ident, "node_port": shield::node_port(app), "hub_port": shield::hub_port(app),
                "hub_ips": hub_ips, "probe": probe, "hub_time": now() as i64, "reserve_s": RESERVE_S}),
    )
}

/// POST /api/enroll/complete — узел доказывает, что получил ключи: соединение по контуру с НОВЫМ сертификатом и
/// подпись его ключом. Только после этого код израсходован.
fn r_enroll_complete(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let ip = c.ip().to_string();
    let node = str_or_empty(body.get("node_id"));
    let code_id = str_or_empty(body.get("code_id"));
    let info = probes()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&code_id)
        .cloned();
    if !(c.req.shield && shield::shield_on(app))
        || c.req.shield_peer != bf_proto::shield::node_identity(&node)
    {
        app.audit(
            "enroll_failed",
            &ip,
            &format!("complete без сертификата узла {}", clip(&node, 40)),
            "",
        );
        return err2(
            403,
            "node_cert_required",
            "нужно соединение по контуру с сертификатом этого узла",
        );
    }
    let ident = crate::outbound::identity_active(app, &node);
    let probe_ok = info.as_ref().is_some_and(|i| {
        i.node == node
            && i.ip == ip
            && bf_proto::util::ct_eq(
                str_or_empty(body.get("probe")).as_bytes(),
                i.probe.as_bytes(),
            )
    });
    let Some((kver, k_node)) = ident.filter(|_| probe_ok) else {
        app.audit(
            "enroll_failed",
            &ip,
            &format!("complete: неверные сведения для {}", clip(&node, 40)),
            "",
        );
        return err2(
            403,
            "enroll_mismatch",
            "зачисление не найдено или начато с другого адреса",
        );
    };
    if let Err(why) = verify_n2h(c, &node, kver, &k_node) {
        app.audit(
            "enroll_failed",
            &ip,
            &format!("complete: подпись узла {node} — {why}"),
            "",
        );
        return err2(403, "bad_signature", &why);
    }
    match codes_complete(app, &code_id, &ip, &node) {
        Ok(true) => {}
        Ok(false) => {
            return err2(
                403,
                "enroll_mismatch",
                "срок зачисления истёк — повторите команду установки",
            )
        }
        Err(e) => return internal(c, &clip(&e, 120)),
    }
    forget_probe(&code_id);
    app.audit(
        "enroll_completed",
        &ip,
        &format!("{node}: узел зачислен, код израсходован"),
        "",
    );
    {
        let n = node.clone();
        crate::app::spawn_bg("node-ping", move |app| {
            crate::nodes_api::ping_node(app, &n);
        });
    }
    let enabled = truthy(app.cfg().nodes.get(&node).and_then(|n| n.get("enabled")));
    Resp::json(
        200,
        &json!({"status": "ok", "node_id": node, "enabled": enabled,
                "note": "Узел зачислен. Он добавлен выключенным: владелец укажет LLM-сервер и включит его в Настройки → Узлы."}),
    )
}

/// `enroll_sweep`: резервы, не завершённые в срок, — выданные по ним личность и сертификат отзываются.
pub fn enroll_sweep(app: &App) -> Result<(), String> {
    nl::enroll_sweep(app)
}

// ---- перевод работающего узла на свои ключи (node_migrate_start) -------------------------------------------------

/// `runtime_pins`: зарегистрированные среды Python для узлов {платформа: sha256}.
fn runtime_pins(app: &App) -> Map<String, Value> {
    let dir = app.data_dir.join("runtimes");
    let mut out = Map::new();
    if let Ok(Some(Value::Object(m))) = bf_store::read_json(&dir.join("runtimes.json")) {
        for (plat, rec) in m {
            let sha = str_or_empty(rec.get("sha256"));
            let file = str_or_empty(rec.get("file"));
            if PLATFORMS.contains(&plat.as_str())
                && sha.len() == 64
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && !file.is_empty()
                && dir.join(&file).is_file()
            {
                out.insert(plat, json!(sha));
            }
        }
    }
    out
}

/// `node_migrate_start` после общих проверок: код для этого узла и подписанная общим секретом команда `enroll_v2`;
/// узел сам проходит зачисление по контуру. -> сообщение или причина отказа.
pub fn migrate_start(app: &App, node: &str, host_header: &str) -> Result<String, String> {
    let trust = app
        .cfg()
        .nodes
        .get(node)
        .and_then(|n| n.get("trust"))
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or(json!("owner"));
    let (code, rec) = codes_issue(
        app,
        &trust,
        Some(&json!(15)),
        "перевод на v2",
        node,
        "migrate",
    )?
    .map_err(|e| e.to_string())?;
    let code_id = str_or_empty(rec.get("code_id"));
    let public = app.hub_public_url(host_header);
    let host = crate::nodes::endpoint_host(&public);
    let host = if host.is_empty() {
        "127.0.0.1".to_string()
    } else {
        host
    };
    let hh = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    let mut args = json!({"shield": format!("https://{hh}:{}", shield::hub_port(app)), "code": code,
                          "ca_pin": shield::pin(app)});
    let pins = runtime_pins(app);
    let has_pins = !pins.is_empty();
    if has_pins {
        // узел на Python без TLS 1.3 сам ставит приватную среду: качает её по короткоживущему билету
        args["runtime"] = json!({"base": public.trim_end_matches('/'), "ticket": nl::agent_ticket(1800.0), "pins": pins});
    }
    let ctx = crate::exec::DangerCtx {
        channel: "migrate".into(),
        ..Default::default()
    };
    let res = crate::exec::node_exec(
        app,
        node,
        "enroll_v2",
        &args,
        if has_pins { 300.0 } else { 90.0 },
        ctx,
    );
    if !truthy(res.get("ok")) {
        let _ = nl::codes_revoke(app, &code_id);
        return Err(clip(
            &res.get("error")
                .filter(|e| truthy(Some(e)))
                .map(crate::util::py_str)
                .unwrap_or_else(|| "узел не принял команду".into()),
            300,
        ));
    }
    app.audit(
        "node_migrate_started",
        "",
        &format!("{node}: узел получил личность v2, общий секрет действует до финализации"),
        "",
    );
    Ok("узел перезапускается с личностью v2; после проверки завершите миграцию".into())
}

// ---- спаривание приложением по контуру (r_node_pair) ------------------------------------------------------------

/// Сертификат узла при спаривании приложением: только если запрос пришёл по контуру (узел уже проверил отпечаток
/// ЦС); по открытому порту ключи не выдаются никогда. -> набор для узла или Null.
pub fn pair_bundle(c: &Ctx<'_>, key: &str, body: &Value) -> Value {
    let app = c.app;
    if !(c.req.shield && shield::shield_on(app)) {
        return Value::Null;
    }
    let ip = c.ip().to_string();
    let ident = bf_proto::shield::node_identity(key);
    let node_port = if truthy(body.get("shield_port")) {
        as_int(body.get("shield_port")).unwrap_or(shield::node_port(app))
    } else {
        shield::node_port(app)
    };
    match shield::issue(
        app,
        &ident,
        std::slice::from_ref(&ip),
        &[],
        None,
        None,
        None,
        false,
    ) {
        Ok((cert, key_pem)) => {
            {
                let mut cfg = app.cfg();
                if let Some(n) = cfg.nodes.get_mut(key) {
                    n["shield"] = json!({"identity": ident, "port": node_port, "issued": now_iso(),
                                         "sha256": shield::cert_pin_pem(&cert)});
                }
                let _ = cfg.save();
            }
            app.audit("shield_issued", &ip, &ident, "");
            json!({"ca_pem": shield::ca_pem(app), "cert_pem": cert, "key_pem": key_pem, "identity": ident,
                   "node_port": node_port, "hub_port": shield::hub_port(app)})
        }
        Err(e) => {
            app.audit("shield_issue_failed", &ip, &clip(&e, 200), "");
            Value::Null
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_id_from_hostname() {
        let mut taken = Map::new();
        assert_eq!(enroll_node_id("My-PC.local", &taken), "my_pc_local");
        assert_eq!(enroll_node_id("  ", &taken), "node");
        assert_eq!(enroll_node_id("Ноутбук", &taken), "node");
        taken.insert("node".into(), json!({}));
        taken.insert("node_2".into(), json!({}));
        assert_eq!(enroll_node_id("", &taken), "node_3");
        assert_eq!(enroll_node_id(&"a".repeat(40), &Map::new()), "a".repeat(28));
    }
}
