//! Управление узлами (hub_parts/18_post_handlers.py `r_node_*`, 08_node_identity.py `ping_node`) и библиотека ролей
//! (01_defaults.py `role_library`).

use std::time::Instant;

use serde_json::{json, Value};

use crate::api::Ctx;
use crate::app::{spawn_bg, App};
use crate::http::Resp;
use crate::outbound;
use crate::util::truthy;

const LIBRARY: &str = include_str!("../../../defaults/library.json");

fn library() -> Value {
    let v: Value = serde_json::from_str(LIBRARY).expect("вшитая библиотека — корректный JSON");
    v["value"].clone()
}

pub fn builtin_skills() -> Value {
    library()["skills"].clone()
}

/// `node_ref`: имя или ключ узла для сравнения.
pub fn node_ref(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_digit() || c.is_ascii_lowercase())
        .collect()
}

/// `role_library`: встроенные роли и data/roles_custom.json (читается на каждый запрос).
pub fn role_library(app: &App) -> Vec<Value> {
    let mut lib: Vec<Value> = library()["roles"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut r| {
            r["builtin"] = json!(true);
            r
        })
        .collect();
    let path = app.data_dir.join("roles_custom.json");
    let custom = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return lib,
        Err(e) => {
            println!("[!] roles_custom.json: {e}");
            return lib;
        }
        Ok(b) => match serde_json::from_slice::<Value>(&b) {
            Ok(v) => v,
            Err(e) => {
                println!("[!] roles_custom.json: {e}");
                return lib;
            }
        },
    };
    let text = |v: Option<&Value>| match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
    };
    for r in custom
        .get("roles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if !(r.is_object() && truthy(r.get("name")) && truthy(r.get("prompt"))) {
            continue;
        }
        let id = if truthy(r.get("id")) {
            text(r.get("id"))
        } else {
            text(r.get("name"))
        };
        let or = |k: &str, d: &str| {
            if truthy(r.get(k)) {
                text(r.get(k))
            } else {
                d.to_string()
            }
        };
        let nodes: Vec<String> = r
            .get("nodes")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|n| node_ref(&text(Some(n))))
                    .filter(|n| !n.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let item = json!({"id": id, "name": text(r.get("name")), "tag": or("tag", "ROLE").chars().take(10).collect::<String>(),
            "avatar": or("avatar", "🧩"), "prompt": text(r.get("prompt")), "description": or("description", ""), "model": or("model", ""),
            "fallback_model": or("fallback_model", ""), "params": if truthy(r.get("params")) { r["params"].clone() } else { json!({}) },
            "nodes": nodes, "builtin": false});
        match lib
            .iter()
            .position(|x| x.get("id").and_then(Value::as_str) == Some(id.as_str()))
        {
            Some(i) => lib[i] = item,
            None => lib.push(item),
        }
    }
    lib
}

/// `ping_node`: /v1/models узла, состояние пишется в его записи.
pub fn ping_node(app: &App, key: &str) -> Value {
    let Some(endpoint) = app.cfg().nodes.get(key).map(|c| {
        c.get("endpoint")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }) else {
        return json!({"status": "error", "error": "Unknown node"});
    };
    let url = outbound::node_base_url(&endpoint) + "/v1/models";
    let t0 = Instant::now();
    let res = outbound::get_json(app, &url, 5.0, vec![]);
    let mut c = app.cfg();
    let Some(cfg) = c.nodes.get_mut(key) else {
        return json!({"status": "error", "error": "Unknown node"});
    };
    match res {
        Ok(_) => {
            let lat = std::cmp::max(1, t0.elapsed().as_millis() as i64);
            cfg["status"] = json!("online");
            cfg["latency_ms"] = json!(lat);
            cfg["last_error"] = json!("");
            json!({"status": "online", "latency_ms": lat})
        }
        Err(e) => {
            drop(c);
            // порт из настройки молчит — возможно, владелец сменил движок: переходим на живой движок того же узла
            let (status, out) = if crate::node_engines::node_port_loading(app, key) {
                // на порту узла грузится новая модель (смена движка): узел на связи, просто ещё не отвечает
                (
                    "loading",
                    json!({"status": "loading", "error": "модель загружается"}),
                )
            } else {
                let why = format!("пинг: {}", e.chars().take(60).collect::<String>());
                match crate::node_engines::failover(app, key, &why) {
                    Some(moved) => {
                        let lat = std::cmp::max(1, t0.elapsed().as_millis() as i64);
                        let mut c = app.cfg();
                        if let Some(cfg) = c.nodes.get_mut(key) {
                            cfg["status"] = json!("online");
                            cfg["latency_ms"] = json!(lat);
                            cfg["last_error"] = json!("");
                        }
                        return json!({"status": "online", "latency_ms": lat, "switched": moved});
                    }
                    None => ("offline", json!({"status": "offline", "error": e})),
                }
            };
            // узел с контуром молчит, а его сервер модели открыт: понятная причина вместо «connection timed out»
            let e = match (status, agent_down_hint(app, key, &endpoint)) {
                ("offline", Some(hint)) => hint,
                _ => e,
            };
            let out = if status == "offline" {
                json!({"status": "offline", "error": e})
            } else {
                out
            };
            let mut c = app.cfg();
            if let Some(cfg) = c.nodes.get_mut(key) {
                cfg["status"] = json!(status);
                cfg["last_error"] = json!(if status == "loading" {
                    "модель загружается".to_string()
                } else {
                    e.chars().take(200).collect::<String>()
                });
            }
            out
        }
    }
}

/// Узел зачислен в контур (хаб ходит к нему только через порт агента), пинг не прошёл. Если при этом порт сервера
/// модели на той же машине принимает соединение, машина в сети и модель работает — не отвечает именно агент.
/// Проверка — одно TCP-соединение без данных: открытым HTTP хаб такому узлу по-прежнему ничего не шлёт.
fn agent_down_hint(app: &App, key: &str, endpoint: &str) -> Option<String> {
    use std::net::ToSocketAddrs;
    let agent_port = {
        let c = app.cfg();
        let sh = c.nodes.get(key)?.get("shield")?;
        if sh.get("identity").and_then(Value::as_str).unwrap_or("").is_empty() {
            return None;
        }
        sh.get("port").and_then(Value::as_u64).unwrap_or(8768)
    };
    let rest = endpoint.split_once("://").map_or(endpoint, |(_, r)| r);
    let hostport = rest.split('/').next().unwrap_or("");
    let (host, port) = hostport.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    if host.is_empty() || host == "localhost" || host.starts_with("127.") || u64::from(port) == agent_port {
        return None;
    }
    let addr = (host, port).to_socket_addrs().ok()?.next()?;
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(1500)).ok()?;
    // не длиннее 200 знаков: столько хранит last_error
    Some(format!(
        "агент узла не отвечает (порт {agent_port}), а сервер модели {host}:{port} открыт — на узле не запущен \
         агент или вход закрыт брандмауэром"
    ))
}

fn ping_later(key: &str) {
    let key = key.to_string();
    spawn_bg("node-ping", move |app| {
        ping_node(app, &key);
    });
}

fn node_key(body: &Value) -> String {
    body.get("node_key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn unknown(code: u16) -> Resp {
    Resp::json(code, &json!({"status": "error", "message": "Unknown node"}))
}

fn public(app: &App, key: &str) -> Value {
    let c = app.cfg();
    crate::nodes::node_public(key, &c.nodes[key], &c.settings)
}

fn known(app: &App, key: &str) -> bool {
    app.cfg().nodes.contains_key(key)
}

pub fn r_node_toggle(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = node_key(body);
    if !known(c.app, &key) {
        return unknown(404);
    }
    let on = body.get("enabled").is_none_or(|v| truthy(Some(v)));
    if let Err(e) = c.app.cfg().update_node(&key, &json!({"enabled": on})) {
        return Resp::json(500, &json!({"error": e}));
    }
    if on {
        ping_later(&key);
    }
    c.ok(200, json!({"status": "ok", "node_key": key, "enabled": on}))
}

pub fn r_node_ping(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = node_key(body);
    if !known(c.app, &key) {
        return unknown(404);
    }
    let r = ping_node(c.app, &key);
    c.ok(200, json!({"status": "ok", "node_key": key, "result": r}))
}

/// `node_guarded_changes`: поля, которые решают, где и что исполняется (H3).
fn guarded_changes(app: &App, key: &str, body: &Value) -> Vec<String> {
    let cfg = app.cfg().nodes.get(key).cloned().unwrap_or(json!({}));
    let text = |v: Option<&Value>| match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => crate::security::py_strip(s).to_string(),
        Some(v) if !truthy(Some(v)) => String::new(),
        Some(v) => v.to_string(),
    };
    let mut out = vec![];
    for f in ["exec_enabled", "gui_enabled", "endpoint"] {
        if let Some(v) = body.get(f) {
            let changed = if f == "endpoint" {
                text(Some(v)) != text(cfg.get(f))
            } else {
                truthy(Some(v)) != truthy(cfg.get(f))
            };
            if changed {
                out.push(f.to_string());
            }
        }
    }
    if let Some(t) = body.get("telemetry").filter(|t| t.is_object()) {
        let cur = cfg.get("telemetry").cloned().unwrap_or(json!({}));
        if text(t.get("url")) != text(cur.get("url")) {
            out.push("telemetry.url".into());
        }
        let ty = |x: &Value| match x.get("type") {
            Some(v) if truthy(Some(v)) => text(Some(v)),
            _ => "auto".into(),
        };
        if ty(t) != ty(&cur) {
            out.push("telemetry.type".into());
        }
    }
    out
}

pub fn r_node_update(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = node_key(body);
    if !known(c.app, &key) {
        return unknown(404);
    }
    let guarded = guarded_changes(c.app, &key, body);
    if !guarded.is_empty() {
        if let Some(denied) =
            c.app
                .require_super(c.req, true, &format!("изменение {}", guarded.join(", ")))
        {
            return denied;
        }
        let role = c.app.client_role(c.req).unwrap_or_default();
        c.app.audit(
            "node_guarded_update",
            c.ip(),
            &format!("{key}: {}", guarded.join(", ")),
            &role,
        );
    }
    if let Err(e) = c.app.cfg().update_node(&key, body) {
        return Resp::json(500, &json!({"error": e}));
    }
    if body.get("endpoint").is_some() || body.get("model").is_some() {
        crate::admin_models::forget_node_models(&key);
        crate::admin_models::forget_sysinfo();
        ping_later(&key);
    }
    c.ok(200, json!({"status": "ok", "node": public(c.app, &key)}))
}

pub fn r_node_set_model(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = node_key(body);
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .map(|s| crate::security::py_strip(s).to_string())
        .unwrap_or_default();
    if !known(c.app, &key) || model.is_empty() {
        return Resp::json(
            400,
            &json!({"status": "error", "message": "node_key and model required"}),
        );
    }
    if let Err(e) = c.app.cfg().update_node(&key, &json!({"model": model})) {
        return Resp::json(500, &json!({"error": e}));
    }
    let mut out = json!({"status": "ok", "node_key": key, "model": model});
    if truthy(body.get("warmup")) {
        let opts = json!({"max_tokens": 1, "temperature": 0, "stream": false, "timeout_s": 300, "reasoning_effort": "off"});
        let r = crate::llm::query(
            c.app,
            &key,
            &[json!({"role": "user", "content": "ping"})],
            &opts,
            None,
        );
        out["warmup"] = json!({"ok": r.get("error").is_none(), "latency_ms": r.get("latency_ms"), "error": r.get("error")});
        crate::admin_models::forget_node_models(&key);
    }
    c.ok(200, out)
}

pub fn r_node_reset_prompt(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = node_key(body);
    if !known(c.app, &key) {
        return unknown(404);
    }
    if let Err(e) = c.app.cfg().reset_node_prompt(&key) {
        return Resp::json(500, &json!({"error": e}));
    }
    c.ok(200, json!({"status": "ok", "node": public(c.app, &key)}))
}

fn full_endpoint(endpoint: &str) -> String {
    if endpoint.ends_with("/chat/completions") {
        endpoint.to_string()
    } else {
        outbound::node_base_url(endpoint) + "/v1/chat/completions"
    }
}

pub fn r_node_add(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let endpoint = body
        .get("endpoint")
        .and_then(Value::as_str)
        .map(|s| crate::security::py_strip(s).to_string())
        .unwrap_or_default();
    if endpoint.is_empty() {
        return Resp::json(400, &json!({"error": "endpoint required"}));
    }
    let mut body = body.clone();
    body["endpoint"] = json!(full_endpoint(&endpoint));
    if let Some(a) = body
        .get("agent_url")
        .filter(|v| truthy(Some(v)))
        .and_then(Value::as_str)
    {
        body["telemetry"] = json!({"type": "agent", "url": crate::security::py_strip(a)});
    }
    let prompt = library()["roles"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|r| r.get("prompt"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let key = {
        let mut cfg = c.app.cfg();
        let key = match cfg.add_node(&body, &prompt) {
            Ok(k) => k,
            Err(e) => return Resp::json(500, &json!({"error": e})),
        };
        if truthy(body.get("add_to_pipeline")) {
            let name = cfg.nodes[&key].get("name").cloned().unwrap_or(json!(""));
            let n = cfg
                .settings
                .get("pipeline")
                .and_then(Value::as_array)
                .map_or(0, |a| a.len());
            let step = json!({"node": key, "label": format!("Шаг {}: {}", n + 1, name.as_str().unwrap_or("")), "prompt": ""});
            match cfg
                .settings
                .get_mut("pipeline")
                .and_then(Value::as_array_mut)
            {
                Some(p) => p.push(step),
                None => cfg.settings["pipeline"] = json!([step]),
            }
            let _ = cfg.save();
        }
        key
    };
    ping_later(&key);
    c.ok(
        200,
        json!({"status": "ok", "key": key, "node": public(c.app, &key)}),
    )
}

pub fn r_node_delete(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = node_key(body);
    let ident = c
        .app
        .cfg()
        .nodes
        .get(&key)
        .and_then(|n| n.pointer("/shield/identity"))
        .and_then(Value::as_str)
        .map(String::from);
    match c.app.cfg().delete_node(&key) {
        Ok(true) => {}
        Ok(false) => {
            return Resp::json(
                400,
                &json!({"error": "нельзя удалить (неизвестный или последний узел)"}),
            )
        }
        Err(e) => return Resp::json(500, &json!({"error": e})),
    }
    if let Some(ident) = ident.filter(|s| !s.is_empty()) {
        // отзыв сертификата контура переносится вместе с Shield; запись в журнал — чтобы владелец отозвал его вручную
        c.app
            .audit("shield_revoke_pending", c.ip(), &ident, "admin");
    }
    c.ok(200, json!({"status": "ok"}))
}
