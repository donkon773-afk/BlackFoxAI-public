//! Маршруты, перенесённые позже этапов A–B, и kill-switch (hub_parts/16_nodes.py).

use serde_json::{json, Value};

use crate::api::{Ctx, Handler};
use crate::http::Resp;

pub fn post_handler(path: &str) -> Option<Handler> {
    if let Some(h) = crate::studio::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::node_ops::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::toolbox::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::memory_api::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::cognitive::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::work::post_handler(path) {
        return Some(h);
    }
    if let Some(h) =
        crate::shield_api::post_handler(path).or_else(|| crate::shield_enroll::post_handler(path))
    {
        return Some(h);
    }
    if let Some(h) = crate::maps::post_handler(path)
        .or_else(|| crate::radio::post_handler(path))
        .or_else(|| crate::graphics::post_handler(path))
    {
        return Some(h);
    }
    if let Some(h) = crate::release::post_handler(path)
        .or_else(|| crate::devai::post_handler(path))
        .or_else(|| crate::hub_net::post_handler(path))
    {
        return Some(h);
    }
    if let Some(h) = crate::logs_api::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::nodes_life::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::settings_extra::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::users::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::files::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::mcp::post_handler(path).or_else(|| crate::synapse::post_handler(path)) {
        return Some(h);
    }
    if let Some(h) = crate::admin_models::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::lab_tasks::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::sky::api::post_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::code::post_handler(path) {
        return Some(h);
    }
    use crate::chats as ch;
    Some(match path {
        "/api/threads/create" => ch::r_thread_create,
        "/api/threads/delete" => ch::r_thread_delete,
        "/api/threads/rename" => ch::r_thread_rename,
        "/api/threads/meta" => ch::r_thread_meta,
        "/api/threads/clear" => ch::r_thread_clear,
        "/api/threads/participants" => ch::r_thread_participants,
        "/api/messages/delete" => ch::r_message_delete,
        "/api/messages/send" => ch::r_message_send,
        "/api/execute" => ch::r_execute,
        "/api/cancel" => ch::r_cancel,
        "/api/clear" => ch::r_clear,
        "/api/task/steer" => ch::r_task_steer,
        "/api/node/add" => crate::nodes_api::r_node_add,
        "/api/node/update" => crate::nodes_api::r_node_update,
        "/api/node/delete" => crate::nodes_api::r_node_delete,
        "/api/node/toggle" => crate::nodes_api::r_node_toggle,
        "/api/node/ping" => crate::nodes_api::r_node_ping,
        "/api/node/set_model" => crate::nodes_api::r_node_set_model,
        "/api/node/reset_prompt" => crate::nodes_api::r_node_reset_prompt,
        "/api/security/update" => crate::security_api::r_security_update,
        "/api/security/tls" => crate::security_tls::r_security_tls,
        "/api/security/halt" => crate::security_api::r_security_halt,
        "/api/security/resume" => crate::security_api::r_security_resume,
        "/api/security/audit" => crate::security_api::r_security_audit,
        "/api/security/audit_verify" => crate::security_api::r_security_audit_verify,
        "/api/admin/ban" => r_admin_ban,
        "/api/admin/unban" => r_admin_unban,
        "/api/admin/bans" => r_admin_bans,
        "/api/admin/exec" => crate::exec::r_admin_exec,
        "/api/admin/whitelist" => crate::exec::r_admin_whitelist,
        "/api/tools/exec" => crate::exec::r_tools_exec,
        "/api/tools/approve" => crate::runner::r_tools_approve,
        "/api/models/download" => crate::exec::r_models_download,
        "/api/models/download/cancel" => crate::exec::r_models_download_cancel,
        "/api/terminal/exec" => crate::exec::r_terminal_exec,
        "/api/security/node_off" => crate::exec::r_security_node_off,
        _ => return None,
    })
}

pub fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    if let Some(h) = crate::node_ops::get_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::work::get_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::shield_api::get_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::maps::get_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::nodes_life::get_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::files::get_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::admin_models::get_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::sky::api::get_handler(path) {
        return Some(h);
    }
    if let Some(h) = crate::code::get_handler(path) {
        return Some(h);
    }
    Some(match path {
        "/api/threads" => crate::chats::get_threads,
        "/api/admin/whitelist" => crate::exec::get_admin_whitelist,
        p if p.starts_with("/api/threads/") => crate::chats::get_thread,
        _ => return None,
    })
}

fn r_admin_ban(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let sv = |k: &str| {
        body.get(k)
            .and_then(|v| v.as_str())
            .map(|s| crate::security::py_strip(s).to_string())
            .unwrap_or_default()
    };
    let mut cid = sv("client_id");
    let mut ip = match body.get("ip") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => crate::security::py_strip(s).to_string(),
        Some(v) => v.to_string(),
    };
    if !ip.is_empty() {
        match ip.parse::<std::net::IpAddr>() {
            Ok(a) => ip = a.to_string(),
            Err(_) => return Resp::json(400, &json!({"error": "ip: неверный адрес"})),
        }
        if ip == c.ip() || !crate::security::ban_ip_ok(&ip) {
            return Resp::json(
                400,
                &json!({"error": "Этот адрес банить нельзя (ваш или локальный)"}),
            );
        }
        if cid.is_empty() {
            cid = format!("ip:{ip}");
        }
    }
    if cid.is_empty() {
        return Resp::json(400, &json!({"error": "Не указан участник"}));
    }
    let (me, _) = c.app.request_identity(c.req, Some(&c.client));
    if cid == me {
        return Resp::json(400, &json!({"error": "Нельзя забанить самого себя"}));
    }
    let known = c
        .app
        .clients
        .lock()
        .unwrap()
        .list()
        .into_iter()
        .find(|x| x.get("id").and_then(|v| v.as_str()) == Some(cid.as_str()));
    let kv = |k: &str| {
        known
            .as_ref()
            .and_then(|x| x.get(k))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let mut ips = vec![];
    if !ip.is_empty() {
        ips.push(ip.clone());
    }
    let kip = kv("ip");
    if !kip.is_empty() && kip != c.ip() {
        ips.push(kip);
    }
    let name = {
        let n = sv("name");
        if n.is_empty() {
            kv("name")
        } else {
            n
        }
    };
    let reason = sv("reason");
    let (rec, bans) = {
        let mut sec = c.app.sec();
        let rec = sec
            .ban(&cid, &name, &reason, "super_admin", &ips)
            .unwrap_or(Value::Null);
        (rec, sec.bans())
    };
    let ips_s: Vec<&str> = rec
        .get("ips")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    let rn = rec.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let rr = rec.get("reason").and_then(|v| v.as_str()).unwrap_or("");
    c.app.audit(
        "user_banned",
        c.ip(),
        &format!(
            "{}: {} · адреса: {}",
            if rn.is_empty() { &cid } else { rn },
            if rr.is_empty() {
                "без причины"
            } else {
                rr
            },
            if ips_s.is_empty() {
                "нет".to_string()
            } else {
                ips_s.join(", ")
            }
        ),
        "super_admin",
    );
    let mut out = json!({"status": "ok", "bans": bans, "ban": rec});
    if ips_s.is_empty() {
        out["warning"] = json!("Адрес устройства участника хабу неизвестен — бан держится только на client_id. Забаньте и по адресу (поле ip).");
    }
    Resp::json(200, &out)
}

fn r_admin_unban(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let cid = body
        .get("client_id")
        .and_then(|v| v.as_str())
        .map(|s| crate::security::py_strip(s).to_string())
        .unwrap_or_default();
    let (ok, bans) = {
        let mut sec = c.app.sec();
        (sec.unban(&cid), sec.bans())
    };
    if !ok {
        return Resp::json(404, &json!({"error": "Этот участник не забанен"}));
    }
    c.app.audit("user_unbanned", c.ip(), &cid, "super_admin");
    Resp::json(200, &json!({"status": "ok", "bans": bans}))
}

fn r_admin_bans(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let bans = c.app.sec().bans();
    Resp::json(200, &json!({"bans": bans}))
}

use crate::exec::HALT_TEXT;

/// Маршрут исполнения, который kill-switch закрывает целиком (`halt_blocks`). Непереносённые пути исполнения отвечают
/// 501 сами; здесь — те, что открыты в Rust-хабе, и пути, которые закрыты в Python всегда.
pub fn halt_blocks(path: &str, body: &Value) -> bool {
    if let Some(b) = crate::studio::halt_blocks(path, body) {
        return b;
    }
    if let Some(b) = crate::radio::halt_blocks(path, body)
        .or_else(|| crate::graphics::halt_blocks(path, body))
        .or_else(|| crate::toolbox::halt_blocks(path, body))
    {
        return b;
    }
    let t = |k: &str| crate::util::truthy(body.get(k));
    match path {
        "/api/terminal/exec" | "/api/tools/exec" | "/api/sky/test" | "/api/node/agent_update" => {
            true
        }
        "/api/execute" => t("tools") || t("devmode"),
        "/api/net" => crate::hub_net::halt_blocks(body),
        "/api/admin/exec" => {
            let a = crate::util::str_or_empty(body.get("action"));
            let args = body
                .get("args")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or(json!({}));
            a.starts_with(crate::exec::NL_CUSTOM_PREFIX)
                || crate::exec::exec_class(&a, &args) == "danger"
        }
        "/api/models/download" => {
            let src = crate::util::str_or_empty(body.get("source"));
            let dest = body.get("dest_subdir").cloned().unwrap_or("".into());
            crate::exec::exec_class(
                "download",
                &json!({"source": src.trim(), "dest_subdir": dest}),
            ) == "danger"
        }
        "/api/models/runtime" => matches!(
            body.get("action").and_then(|v| v.as_str()),
            Some("start" | "activate")
        ),
        "/api/code" => crate::code::halt_blocks(body),
        _ => false,
    }
}

pub fn halted_reply(settings: &Value) -> Resp {
    let ks = crate::api::killswitch(settings);
    let why = crate::util::str_or_empty(ks.get("reason"));
    let why = why.trim();
    Resp::json(
        423,
        &json!({"error": "halted", "message": format!("{HALT_TEXT}{}. Снять — «Безопасность» → «Снять» (супер-админ с паролем)",
            if why.is_empty() { String::new() } else { format!(" ({why})") }), "since": ks.get("since").cloned().unwrap_or("".into())}),
    )
}
