//! POST /api/node/agent_update — обновление агентов узлов (hub_parts/18_post_handlers.py `node_agent_update`,
//! `r_node_agent_update`; 20_enroll.py `release_update_args`).
//!
//! Узлу уходит подписанная команда `self_update` (подпись v1/v2 и danger_gate — в `exec::node_exec`). Узлу с
//! bf-agent (поле `agent` телеметрии) — bf-agent.exe, который лежит рядом с bf-hub.exe (`release::agent_update_args`);
//! узлу с Python-агентом — только закоммиченный HEAD:node_agent.py: sha256 в команде — от него. Агент v1 качает файл по короткому билету
//! в URL этой команды; узел с закреплённым ключом релиза принимает только подписанный манифест опубликованного
//! релиза (номер релиза и подпись — из release.rs, как в Python), sha256 из команды для него ничего не решает.

use serde_json::{json, Map, Value};
use sha2::Digest;

use crate::api::{Ctx, Handler};
use crate::app::{is_admin_role, App};
use crate::exec::DangerCtx;
use crate::http::Resp;
use crate::nodes::resolve_telemetry;
use crate::release::Kind;
use crate::util::truthy;

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/node/agent_update" => r_node_agent_update,
        _ => return None,
    })
}

fn update_ctx(base: &DangerCtx) -> DangerCtx {
    let mut c = base.clone();
    if c.channel.is_empty() {
        c.channel = "agent_update".into();
    }
    c
}

/// Вид агента узла по последней телеметрии (`agent` в ответе /telemetry): bf-agent или Python-агент.
pub fn node_kind(key: &str) -> Kind {
    let snap = crate::telemetry::snapshot();
    Kind::of_agent(
        snap.pointer(&format!("/nodes/{}/agent_kind", key.replace('~', "~0").replace('/', "~1")))
            .and_then(Value::as_str)
            .unwrap_or(""),
    )
}

/// `node_agent_update(node_key, host_header, custom_url, ctx)`: один узел или все (`all`). Узлу с bf-agent уходит
/// bf-agent.exe, узлу с Python-агентом — node_agent.py (custom_url — только для него).
pub fn node_agent_update(
    app: &App,
    node_key: &str,
    host_header: &str,
    custom_url: &str,
    ctx: DangerCtx,
) -> Value {
    let rel = crate::nodes_life::agent_release(app);
    let exe = crate::release::agent_exe(app);
    if rel.data.is_empty() && exe.is_empty() {
        return json!({"ok": false, "status": "error", "error": "Файлы агента не найдены на хабе: ни node_agent.py, ни bf-agent.exe"});
    }
    let public = app
        .hub_public_url(host_header)
        .trim_end_matches('/')
        .to_string();
    let ticket = crate::nodes_life::agent_ticket(900.0);
    let py_args = (!rel.data.is_empty()).then(|| {
        let sha256 = hex::encode(sha2::Sha256::digest(&rel.data));
        let mut url = crate::security::py_strip(custom_url).to_string();
        if url.is_empty() {
            url = format!("{public}/node_agent.py?u={ticket}");
        }
        crate::release::release_update_args(app, &url, &sha256)
    });
    let exe_args =
        (!exe.is_empty()).then(|| crate::release::agent_update_args(app, &public, &ticket, &exe));
    let hub_build = if rel.data.is_empty() {
        String::new()
    } else {
        hex::encode(sha2::Sha256::digest(&rel.data))[..12].to_string()
    };
    let exe_build = crate::release::agent_exe_build(app);
    let version = crate::telemetry::agent_version();
    let ctx = update_ctx(&ctx);
    let args_for = |key: &str| -> Result<&Value, Value> {
        match node_kind(key) {
            Kind::Agent => exe_args.as_ref().ok_or_else(|| {
                json!({"ok": false, "error": "на узле bf-agent, а на хабе нет bf-agent.exe — положите его рядом с bf-hub.exe"})
            }),
            Kind::Python => py_args.as_ref().ok_or_else(|| {
                json!({"ok": false, "error": "на узле Python-агент, а на хабе нет node_agent.py — переустановите узел командой «Добавить узел» (поставится bf-agent)"})
            }),
        }
    };
    let (nodes, settings) = {
        let c = app.cfg();
        (c.nodes.clone(), c.settings.clone())
    };
    if node_key == "all" {
        let targets: Vec<String> = nodes
            .iter()
            .filter(|(_, n)| n.get("enabled").is_none_or(|v| truthy(Some(v))))
            .filter(|(_, n)| {
                let tel = resolve_telemetry(n, &settings);
                tel["type"] == "agent" && truthy(tel.get("url"))
            })
            .map(|(k, _)| k.clone())
            .collect();
        if targets.is_empty() {
            return json!({"ok": true, "status": "ok", "message": "Нет доступных внешних узлов с агентами", "nodes": {},
                          "total": 0, "updated": 0, "build": hub_build, "agent_build": exe_build, "version": version});
        }
        let results: Vec<(String, Value)> = std::thread::scope(|sc| {
            let hs: Vec<_> = targets
                .iter()
                .map(|k| {
                    let (args, ctx) = (args_for(k), ctx.clone());
                    (
                        k.clone(),
                        sc.spawn(move || match args {
                            Ok(args) => {
                                crate::exec::node_exec(app, k, "self_update", args, 60.0, ctx)
                            }
                            Err(e) => e,
                        }),
                    )
                })
                .collect();
            hs.into_iter()
                .map(|(k, h)| {
                    let r = h.join().unwrap_or_else(
                        |_| json!({"ok": false, "error": "сбой потока обновления"}),
                    );
                    (k, r)
                })
                .collect()
        });
        let ok_n = results.iter().filter(|(_, r)| truthy(r.get("ok"))).count();
        let mut m = Map::new();
        for (k, r) in results {
            m.insert(k, r);
        }
        return json!({"status": "ok", "ok": ok_n == targets.len(), "build": hub_build, "agent_build": exe_build,
                      "version": version, "nodes": m, "total": targets.len(), "updated": ok_n});
    }
    let Some(cfg) = nodes.get(node_key) else {
        return json!({"ok": false, "status": "error", "error": format!("Узел {node_key} не найден")});
    };
    let tel = resolve_telemetry(cfg, &settings);
    let ttype = tel.get("type").and_then(Value::as_str).unwrap_or("");
    let endpoint = crate::util::str_or_empty(cfg.get("endpoint"));
    if ttype == "local" || (ttype == "none" && crate::nodes::is_local_endpoint(&endpoint)) {
        return json!({"ok": true, "status": "ok", "node_key": node_key,
                      "message": "Локальный узел встроен в хаб и уже использует текущую версию",
                      "build": hub_build, "agent_build": exe_build, "version": version, "local": true});
    }
    if ttype != "agent" || !truthy(tel.get("url")) {
        let name = match cfg.get("name") {
            Some(Value::String(s)) => s.clone(),
            Some(v) => crate::util::py_str(v),
            None => node_key.to_string(),
        };
        return json!({"ok": false, "status": "error", "error": format!("У узла «{name}» не настроен адрес агента")});
    }
    let res = match args_for(node_key) {
        Ok(args) => crate::exec::node_exec(app, node_key, "self_update", args, 60.0, ctx),
        Err(e) => e,
    };
    let ok = truthy(res.get("ok"));
    json!({"ok": ok, "status": if ok { "ok" } else { "error" }, "node_key": node_key, "result": res,
           "build": hub_build, "agent_build": exe_build, "version": version,
           "error": if ok { Value::Null } else { res.get("error").cloned().unwrap_or(Value::Null) }})
}

fn py_bool(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "None".into(),
        Some(Value::Bool(true)) => "True".into(),
        Some(Value::Bool(false)) => "False".into(),
        Some(x) => crate::util::py_str(x),
    }
}

fn r_node_agent_update(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let role = c.app.client_role(c.req);
    if !is_admin_role(role.as_deref()) {
        return Resp::json(403, &json!({"error": "Только администратор"}));
    }
    let node_key = match body.get("node_key") {
        Some(v) if truthy(Some(v)) => crate::util::py_str(v),
        _ => "all".into(),
    };
    let node_key = crate::security::py_strip(&node_key).to_string();
    let url = match body.get("url") {
        Some(v) if truthy(Some(v)) => crate::util::py_str(v),
        _ => String::new(),
    };
    let ctx = DangerCtx {
        channel: "agent_update".into(),
        role: role.clone(),
        ip: c.ip().to_string(),
        ..Default::default()
    };
    let host = c.req.h("Host").to_string();
    let res = node_agent_update(c.app, &node_key, &host, &url, ctx);
    c.app.audit(
        "agent_update",
        c.ip(),
        &format!("node={node_key} ok={}", py_bool(res.get("ok"))),
        role.as_deref().filter(|r| !r.is_empty()).unwrap_or("admin"),
    );
    let not_found = res
        .get("error")
        .and_then(Value::as_str)
        .is_some_and(|e| e.contains("не найден"));
    if !truthy(res.get("ok")) && not_found {
        return Resp::json(400, &res);
    }
    c.ok(200, res)
}
