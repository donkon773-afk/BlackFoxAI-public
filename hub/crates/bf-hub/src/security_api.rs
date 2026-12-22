//! Раздел «Безопасность» (hub_parts/19_auth_security.py `r_security_update`, `r_security_halt`, `r_security_resume`,
//! `r_security_audit`, `r_security_audit_verify`, `audit_read_mark`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Map, Value};

use crate::api::{killswitch, redact_settings, security_patch_error, Ctx};
use crate::http::Resp;
use crate::util::{now, now_iso, truthy};

const ALLOWED: [&str; 12] = [
    "enabled",
    "restrict_network",
    "allow_cidrs",
    "bind",
    "session_hours",
    "lockout_fails",
    "lockout_minutes",
    "sign_agents",
    "web",
    "network",
    "node_auth",
    "accounts",
];

pub fn r_security_update(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let mut patch: Map<String, Value> = body
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(k, _)| ALLOWED.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();
    if let Some(Value::Object(w)) = patch.get("web").cloned() {
        let kept: Map<String, Value> = w
            .into_iter()
            .filter(|(k, _)| k == "session_idle_h" || k == "session_max_h")
            .collect();
        patch.insert("web".into(), Value::Object(kept));
    }
    if let Some(Value::String(sv)) = patch.get("allow_cidrs").cloned() {
        let list: Vec<Value> = sv
            .split(|ch: char| ch == ',' || ch.is_whitespace())
            .filter(|x| !x.is_empty())
            .map(|x| json!(x))
            .collect();
        patch.insert("allow_cidrs".into(), Value::Array(list));
    }
    if let Some(ac) = patch.get("allow_cidrs") {
        let bad: Vec<String> = match ac {
            Value::Array(a) => a
                .iter()
                .filter(|x| crate::net::parse_cidrs(std::slice::from_ref(x)).is_empty())
                .map(|x| {
                    x.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| x.to_string())
                })
                .collect(),
            _ => vec!["?".into()],
        };
        if !bad.is_empty() {
            return Resp::json(
                400,
                &json!({"error": format!("Некорректные сети: {}", bad.join(", "))}),
            );
        }
    }
    let e = security_patch_error(c.app, &patch);
    if !e.is_empty() {
        return Resp::json(400, &json!({"error": e}));
    }
    if let Err(e) = c.app.update_settings(&json!({"security": patch})) {
        return Resp::json(400, &json!({"error": e}));
    }
    let detail = bf_proto::pyjson::to_string(&Value::Object(patch.clone())).unwrap_or_default();
    c.app
        .audit("security_settings", c.ip(), &detail, "super_admin");
    let settings = c.app.settings();
    c.ok(200, json!({"status": "ok", "settings": redact_settings(c.app, &settings, "super_admin"), "restart_required": patch.contains_key("bind")}))
}

fn who_label(c: &Ctx<'_>) -> String {
    let (_, name) = c.app.request_identity(c.req, Some(&c.client));
    let w = if !name.is_empty() {
        name
    } else {
        c.app
            .client_role(c.req)
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| c.ip().to_string())
    };
    w.chars().take(60).collect()
}

pub fn r_security_halt(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let reason: String = match body.get("reason") {
        Some(v) if truthy(Some(v)) => crate::security::py_strip(
            v.as_str()
                .map(String::from)
                .unwrap_or_else(|| v.to_string())
                .as_str(),
        )
        .chars()
        .take(200)
        .collect(),
        _ => String::new(),
    };
    let cur = killswitch(&c.app.settings());
    let was = truthy(cur.get("active"));
    let since = if was {
        cur.get("since").cloned().unwrap_or(json!(""))
    } else {
        json!(now_iso())
    };
    let why = if !reason.is_empty() {
        json!(reason)
    } else if was {
        cur.get("reason").cloned().unwrap_or(json!(""))
    } else {
        json!("")
    };
    let ks = json!({"active": true, "since": since, "reason": why, "by": who_label(c)});
    if let Err(e) = c
        .app
        .update_settings(&json!({"security": {"killswitch": ks}}))
    {
        return Resp::json(500, &json!({"error": e}));
    }
    if !was {
        let role = c.app.client_role(c.req).unwrap_or_default();
        c.app.audit(
            "killswitch_on",
            c.ip(),
            &if reason.is_empty() {
                String::new()
            } else {
                format!("причина: {reason}")
            },
            &role,
        );
    }
    // ждущие подтверждения команды отпускаются без решения (не исполняются); задачи «Агента ПК» сами завершатся
    // на следующем шаге с сообщением в чате, исполнение на узлах отвергает danger_gate (halt_running)
    let mut stopped = c.app.runner.release_exec_pending() + crate::work::halt_running();
    // _studio_service.halt(): ходы Студии отменяются, её очередь — на паузу (только если сервис уже открыт)
    if let Some(studio) = crate::studio::loaded() {
        stopped += studio.halt();
    }
    node_halt_all(true, &reason);
    // как _NET.stop_all() и _RADIO.stop_all() в 31_toolbox: остановить задания сетевой и радио вкладок
    crate::hub_net::stop_all();
    crate::radio::stop_all(c.app);
    // _GRAPHICS.stop_all(): распаковка пакетов отменяется, рендер Blender снимается вместе с деревом процессов
    crate::graphics_jobs::stop_all();
    // _MAPS.cancel(): идущая сборка карт останавливается вместе с деревом процессов Planetiler
    crate::maps_build::cancel_all();
    // _WEBAPPS.stop_all(): собственные веб-приложения останавливаются вместе со всем деревом процессов
    if let Some(m) = crate::supervisor::existing() {
        m.stop_all(c.app);
    }
    // Studio.halt: проверки ревизий журнала доказательств
    crate::studio::evidence::halt();
    // как r_security_halt в 31_toolbox: гостевые пароли забываются, работающие машины сохраняются
    let machines_saved = crate::toolbox::on_halt(c.app);
    c.ok(
        200,
        json!({"status": "ok", "killswitch": killswitch(&c.app.settings()), "stopped": stopped, "machines_saved": machines_saved}),
    )
}

pub fn r_security_resume(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let cur = killswitch(&c.app.settings());
    if truthy(cur.get("active")) {
        let ks = json!({"active": false, "since": "", "reason": "", "by": who_label(c)});
        if let Err(e) = c
            .app
            .update_settings(&json!({"security": {"killswitch": ks}}))
        {
            return Resp::json(500, &json!({"error": e}));
        }
        let role = c.app.client_role(c.req).unwrap_or_default();
        let since = cur
            .get("since")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("?")
            .to_string();
        c.app.audit(
            "killswitch_off",
            c.ip(),
            &format!("был включён с {since}"),
            &role,
        );
        node_halt_all(false, "");
    }
    c.ok(
        200,
        json!({"status": "ok", "killswitch": killswitch(&c.app.settings())}),
    )
}

/// `node_halt_send`: /halt или /resume агенту узла (ADR L4). -> подтвердил ли узел.
pub fn node_halt_send(app: &crate::app::App, key: &str, active: bool, reason: &str) -> bool {
    let (cfg, settings) = {
        let c = app.cfg();
        (
            c.nodes.get(key).cloned().unwrap_or(json!({})),
            c.settings.clone(),
        )
    };
    let tel = crate::nodes::resolve_telemetry(&cfg, &settings);
    let url = tel.get("url").and_then(Value::as_str).unwrap_or("");
    if tel.get("type").and_then(Value::as_str) != Some("agent") || url.is_empty() {
        return false;
    }
    let path = if active { "/halt" } else { "/resume" };
    let raw = if active {
        serde_json::to_vec(&json!({"reason": reason.chars().take(200).collect::<String>()}))
    } else {
        serde_json::to_vec(&json!({}))
    }
    .unwrap_or_default();
    let headers = crate::outbound::agent_headers(app, "POST", path, &raw);
    let ok = match crate::outbound::post_json(
        app,
        &format!("{}{path}", url.trim_end_matches('/')),
        &raw,
        6.0,
        headers,
    ) {
        Ok(v) => truthy(v.get("ok")),
        Err(e) => {
            app.audit(
                "node_halt_failed",
                "",
                &format!(
                    "{key}: {path} — {}",
                    e.chars().take(120).collect::<String>()
                ),
                "",
            );
            false
        }
    };
    if ok {
        app.audit(
            if active {
                "node_halted"
            } else {
                "node_resumed"
            },
            "",
            key,
            "",
        );
    }
    ok
}

/// `node_halt_all`: kill-switch хаба доводится до каждого агента, не дожидаясь медленных узлов.
pub fn node_halt_all(active: bool, reason: &str) {
    let Some(app) = crate::app::global() else {
        return;
    };
    let (nodes, settings) = {
        let c = app.cfg();
        (c.nodes.clone(), c.settings.clone())
    };
    for (key, cfg) in nodes {
        if cfg.get("enabled").is_none_or(|v| truthy(Some(v)))
            && crate::nodes::resolve_telemetry(&cfg, &settings)
                .get("type")
                .and_then(Value::as_str)
                == Some("agent")
        {
            let reason = reason.to_string();
            crate::app::spawn_bg("node-halt", move |app| {
                node_halt_send(app, &key, active, &reason);
            });
        }
    }
}

/// `audit_read_mark`: чтение журнала само попадает в журнал, не чаще раза в 10 минут на адрес и роль.
pub(crate) fn audit_read_mark(c: &Ctx<'_>, what: &str) {
    type Key = (String, String, String);
    static SEEN: OnceLock<Mutex<HashMap<Key, f64>>> = OnceLock::new();
    let key = (c.ip().to_string(), c.role.clone(), what.to_string());
    {
        let mut g = SEEN
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if now() - g.get(&key).copied().unwrap_or(0.0) < 600.0 {
            return;
        }
        if g.len() > 500 {
            g.clear();
        }
        g.insert(key, now());
    }
    c.app.audit("audit_read", c.ip(), what, &c.role);
}

pub fn r_security_audit(c: &mut Ctx<'_>, body: &Value) -> Resp {
    audit_read_mark(c, "журнал безопасности");
    let limit = match body.get("limit") {
        Some(v) if truthy(Some(v)) => v
            .as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())),
        _ => Some(200),
    };
    let Some(limit) = limit else {
        return Resp::json(500, &json!({"error": "internal_error"}));
    };
    let events = c.app.sec().audit_tail(limit.max(0) as usize);
    c.ok(200, json!({"events": events}))
}

pub fn r_security_audit_verify(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let res = c.app.sec().audit_verify(200);
    let mut v = serde_json::to_value(&res).unwrap_or(json!({}));
    let detail = if res.ok {
        "цепочка цела".to_string()
    } else {
        format!("разрывов: {}", res.broken.len())
    };
    c.app.audit("audit_verify", c.ip(), &detail, &c.role);
    v["status"] = json!("ok");
    c.ok(200, v)
}
