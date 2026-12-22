//! Маршруты чатов (hub_parts/18_post_handlers.py `r_thread_*`, `r_message_*`; 17_http.py GET /api/threads).

use serde_json::{json, Map, Value};

use crate::api::Ctx;
use crate::app::is_super_admin_role;
use crate::http::Resp;
use crate::threads::{self as th, chars, MAX_CHAT_TEXT};
use crate::util::truthy;

fn refused(r: th::Refusal) -> Resp {
    Resp::json(r.0, &r.1)
}

fn err(code: u16, text: &str) -> Resp {
    Resp::json(code, &json!({"error": text}))
}

fn who(c: &Ctx<'_>) -> (String, String) {
    c.app.request_identity(c.req, Some(&c.client))
}

fn tid_of(body: &Value) -> String {
    body.get("thread_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// `thread_text_error`: короткие строки чата.
fn text_error(body: &Value) -> Option<Resp> {
    for k in ["title", "mode", "node", "skill"] {
        match body.get(k) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if chars(s) <= MAX_CHAT_TEXT => {}
            _ => {
                return Some(err(
                    400,
                    &format!("{k}: строка до {MAX_CHAT_TEXT} символов"),
                ))
            }
        }
    }
    None
}

fn protocol_bad(body: &Value) -> bool {
    body.get("pipeline_protocol")
        .is_some_and(|v| !matches!(v.as_str(), Some("text" | "aml")))
}

fn nodes(c: &Ctx<'_>) -> Map<String, Value> {
    c.app.cfg().nodes.clone()
}

fn str_or<'a>(body: &'a Value, k: &str, d: &'a str) -> &'a str {
    match body.get(k) {
        Some(Value::String(s)) if !s.is_empty() => s,
        _ => d,
    }
}

pub fn r_thread_create(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (user_id, user_name) = who(c);
    if let Some(r) = text_error(body) {
        return r;
    }
    if protocol_bad(body) {
        return err(400, "Формат обмена конвейера: text или aml");
    }
    let fields = match th::chat_fields(body, &nodes(c)) {
        Ok(f) => f,
        Err(e) => return err(400, &e),
    };
    let role = c.role.clone();
    let size = th::size_of(&Value::Object(fields.clone()));
    if let Some(r) = th::chat_refusal(c.app, &role, &user_id, c.ip(), size) {
        return refused(r);
    }
    let visibility = if body.get("visibility").and_then(|v| v.as_str()) == Some("shared") {
        "shared"
    } else {
        "private"
    };
    let lab = truthy(body.get("lab"));
    let llm = body
        .get("llm_enabled")
        .map_or(visibility == "private", |v| truthy(Some(v)));
    let node = match body.get("node") {
        Some(Value::String(s)) => s.as_str(),
        None => "pc_primary",
        Some(_) => "",
    };
    let get = |k: &str| fields.get(k).cloned().unwrap_or(Value::Null);
    let t = c.app.threads.create(
        str_or(body, "title", "Новый чат"),
        str_or(body, "mode", if lab { "aml" } else { "single" }),
        node,
        &user_id,
        &user_name,
        visibility,
        llm,
        lab,
        get("plan"),
        get("council"),
        get("aml"),
    );
    let tid = t["id"].as_str().unwrap_or("").to_string();
    let mut meta = Map::new();
    if let Some(p) = body.get("pipeline_protocol") {
        meta.insert("pipeline_protocol".into(), p.clone());
    }
    if truthy(fields.get("pipeline_plan")) {
        meta.insert("pipeline_plan".into(), get("pipeline_plan"));
    }
    if !meta.is_empty() {
        c.app.threads.set_meta(&tid, meta);
    }
    let t = c.app.threads.get(&tid).unwrap_or(t);
    c.ok(
        200,
        json!({"status": "ok", "thread": th::public_thread(&t, &role, &user_id, true)}),
    )
}

pub fn r_thread_delete(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (user_id, _) = who(c);
    let role = c.role.clone();
    let tid = tid_of(body);
    if !tid.is_empty() {
        if !th::can_manage(c.app.threads.get(&tid).as_ref(), &role, &user_id) {
            return err(403, "Удалять чат может только владелец или супер-админ");
        }
        c.app.runner.cancel(None, Some(&tid));
        c.app.threads.delete(&tid);
    }
    let mut out = json!({"status": "ok"});
    if let Value::Object(p) = th::page(c.app, &role, &user_id) {
        for (k, v) in p {
            out[k] = v;
        }
    }
    c.ok(200, out)
}

fn managed(c: &Ctx<'_>, tid: &str, msg: &str) -> Result<(String, String), Resp> {
    let (user_id, _) = who(c);
    if !th::can_manage(c.app.threads.get(tid).as_ref(), &c.role, &user_id) {
        return Err(err(403, msg));
    }
    Ok((c.role.clone(), user_id))
}

pub fn r_thread_rename(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let tid = tid_of(body);
    if let Err(r) = managed(
        c,
        &tid,
        "Переименовывать чат может только владелец или супер-админ",
    ) {
        return r;
    }
    if let Some(r) = text_error(body) {
        return r;
    }
    c.app.threads.rename(
        &tid,
        body.get("title").and_then(|v| v.as_str()).unwrap_or(""),
    );
    c.ok(200, json!({"status": "ok"}))
}

pub fn r_thread_meta(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let tid = tid_of(body);
    let (role, user_id) = match managed(
        c,
        &tid,
        "Настройки чата меняет только владелец или супер-админ",
    ) {
        Ok(x) => x,
        Err(r) => return r,
    };
    if let Some(r) = text_error(body) {
        return r;
    }
    let mut kw = match th::chat_fields(body, &nodes(c)) {
        Ok(f) => f,
        Err(e) => return err(400, &e),
    };
    if !kw.is_empty() {
        let size = th::size_of(&Value::Object(kw.clone()));
        if let Some(r) = th::volume_refusal(c.app, &tid, &role, &user_id, size) {
            return refused(r);
        }
    }
    for k in ["mode", "node", "skill"] {
        if let Some(v) = body.get(k) {
            kw.insert(k.into(), v.clone());
        }
    }
    for k in ["pinned", "no_roles", "llm_enabled", "no_history"] {
        if let Some(v) = body.get(k) {
            kw.insert(k.into(), json!(truthy(Some(v))));
        }
    }
    if let Some(p) = body.get("pipeline_protocol") {
        if protocol_bad(body) {
            return err(400, "Формат обмена конвейера: text или aml");
        }
        kw.insert("pipeline_protocol".into(), p.clone());
    }
    if let Some(g) = body.get("gui_node") {
        let known = g
            .as_str()
            .is_some_and(|k| c.app.cfg().nodes.contains_key(k));
        if !known {
            return err(400, "Неизвестный управляемый узел");
        }
        kw.insert("gui_node".into(), g.clone());
    }
    c.app.threads.set_meta(&tid, kw);
    let t = c.app.threads.get(&tid).unwrap_or(Value::Null);
    c.ok(
        200,
        json!({"status": "ok", "thread": th::public_thread(&t, &role, &user_id, true)}),
    )
}

pub fn r_thread_clear(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let tid = tid_of(body);
    if let Err(r) = managed(c, &tid, "Очищать чат может только владелец или супер-админ")
    {
        return r;
    }
    c.app.runner.cancel(None, Some(&tid));
    c.app.threads.clear(&tid);
    c.ok(200, json!({"status": "ok"}))
}

pub fn r_message_delete(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let tid = tid_of(body);
    let mid = body
        .get("message_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let (user_id, _) = who(c);
    let thread = c.app.threads.get(&tid);
    let own = thread
        .as_ref()
        .and_then(|t| t.get("messages"))
        .and_then(|m| m.as_array())
        .and_then(|a| {
            a.iter()
                .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(mid.as_str()))
        })
        .is_some_and(|m| {
            m.get("role").and_then(|v| v.as_str()) == Some("user")
                && m.get("author_id").and_then(|v| v.as_str()) == Some(user_id.as_str())
        });
    if !th::can_manage(thread.as_ref(), &c.role, &user_id) && !own {
        return err(403, "Можно удалить только своё сообщение");
    }
    c.app.threads.delete_message(&tid, &mid);
    c.ok(200, json!({"status": "ok"}))
}

pub fn r_message_send(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let tid = tid_of(body);
    let text = match th::message_text(body.get("content")) {
        Ok(t) => t,
        Err(e) => return err(400, &e),
    };
    let thread = c.app.threads.get(&tid);
    let role = c.role.clone();
    let (user_id, user_name) = who(c);
    if text.is_empty() {
        return err(400, "Сообщение пустое");
    }
    if !th::can_view(thread.as_ref(), &role, &user_id) {
        return err(403, "Нет доступа к чату");
    }
    if thread
        .as_ref()
        .and_then(|t| t.get("visibility"))
        .and_then(|v| v.as_str())
        .unwrap_or("private")
        != "shared"
    {
        return err(400, "Сообщения без LLM доступны только в общем чате");
    }
    let files = match crate::files::attachment_metas(c.app, body.get("files"), &role, &user_id) {
        Ok(f) => f,
        Err((code, e)) => return err(code, &e),
    };
    let size = th::size_of(&json!([text, files]));
    if let Some(r) = th::message_refusal(c.app, &tid, &role, &user_id, c.ip(), size) {
        return refused(r);
    }
    let msg = json!({"role": "user", "content": text, "mode": "human", "author": user_name,
        "author_id": user_id, "author_ip": c.ip(), "files": files});
    let actor = crate::account_activity::request_actor(c.app, c.req);
    let Some(msg) = c.app.threads.add_message_as(&tid, msg, actor.as_ref()) else {
        return err(403, "Нет доступа к чату");
    };
    let shown = th::public_thread(
        &json!({"messages": [msg], "visibility": "shared"}),
        &role,
        &user_id,
        true,
    );
    c.ok(
        200,
        json!({"status": "sent", "message": shown["messages"][0]}),
    )
}

pub fn r_thread_participants(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let tid = tid_of(body);
    let thread = c.app.threads.get(&tid);
    let role = c.role.clone();
    let (user_id, _) = who(c);
    if !th::can_view(thread.as_ref(), &role, &user_id) {
        return err(403, "Нет доступа к чату");
    }
    let t = thread.unwrap();
    let owner = t.get("owner_id").and_then(|v| v.as_str()).unwrap_or("");
    let empty = vec![];
    let msgs = t
        .get("messages")
        .and_then(|m| m.as_array())
        .unwrap_or(&empty);
    let sv = |m: &Value, k: &str| m.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut seen = std::collections::HashSet::new();
    let mut out = vec![];
    let bans = if is_super_admin_role(Some(&role)) {
        c.app.sec().bans()
    } else {
        vec![]
    };
    for m in msgs {
        let aid = sv(m, "author_id");
        if sv(m, "role") != "user" || seen.contains(&aid) {
            continue;
        }
        seen.insert(aid.clone());
        let mine = |x: &&Value| sv(x, "author_id") == aid && sv(x, "role") == "user";
        let name = sv(m, "author");
        let mut item = json!({"name": if name.is_empty() { "Без имени".to_string() } else { name },
            "is_owner": !aid.is_empty() && aid == owner, "messages": msgs.iter().filter(mine).count()});
        if is_super_admin_role(Some(&role)) {
            let mut ips: std::collections::BTreeSet<String> = msgs
                .iter()
                .filter(mine)
                .map(|x| sv(x, "author_ip"))
                .collect();
            let sec = c.app.sec();
            ips.extend(sec.ips_of(&aid));
            let ips: Vec<String> = ips
                .into_iter()
                .filter(|ip| !ip.is_empty() && crate::security::ban_ip_ok(ip))
                .collect();
            let ban_ids: Vec<Value> = bans
                .iter()
                .filter(|b| {
                    b.get("id").and_then(|v| v.as_str()) == Some(aid.as_str())
                        || b.get("ips").and_then(|v| v.as_array()).is_some_and(|a| {
                            a.iter()
                                .any(|x| x.as_str().is_some_and(|x| ips.iter().any(|i| i == x)))
                        })
                })
                .filter_map(|b| b.get("id").cloned())
                .collect();
            let banned_ips: Vec<&String> = ips
                .iter()
                .filter(|ip| sec.is_banned("", Some(ip)))
                .collect();
            item["id"] = json!(aid);
            item["ips_banned"] = json!(banned_ips);
            item["ips"] = json!(ips);
            item["banned"] = json!(!ban_ids.is_empty());
            item["ban_ids"] = json!(ban_ids);
        }
        out.push(item);
    }
    c.ok(200, json!({"participants": out, "owner_name": t.get("owner_name").cloned().unwrap_or("".into())}))
}

fn digits(s: &str, min: usize) -> bool {
    s.len() >= min && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit())
}

pub fn get_threads(c: &mut Ctx<'_>) -> Resp {
    let offset = {
        let q = c.req.q("offset");
        q.into_iter().next().unwrap_or_else(|| "0".into())
    };
    let limit = c.req.q1("limit");
    if !digits(&offset, 1) || !digits(&limit, 0) {
        return err(400, "offset и limit — целые числа");
    }
    let (user_id, _) = who(c);
    let lim = if limit.is_empty() {
        None
    } else {
        limit.parse().ok()
    };
    c.ok(
        200,
        th::page_at(c.app, &c.role, &user_id, offset.parse().unwrap_or(0), lim),
    )
}

pub fn get_thread(c: &mut Ctx<'_>) -> Resp {
    let tid = c.req.path.split('/').nth(3).unwrap_or("").to_string();
    let Some(t) = c.app.threads.get(&tid) else {
        return err(404, "not found");
    };
    let (user_id, _) = who(c);
    if !th::can_view(Some(&t), &c.role, &user_id) {
        return err(403, "Приватный чат недоступен");
    }
    note_supervision(c, &t, &user_id);
    let active: Vec<Value> = c
        .app
        .runner
        .active_info()
        .into_iter()
        .filter(|a| a.get("thread_id").and_then(|v| v.as_str()) == Some(tid.as_str()))
        .collect();
    c.ok(200, json!({"thread": th::public_thread(&t, &c.role, &user_id, true), "busy": c.app.runner.thread_busy(&tid), "active": active}))
}

/// `note_supervision`: просмотр чужого приватного чата супер-админом — событие журнала, не чаще раза в 10 минут.
pub(crate) fn note_supervision(c: &Ctx<'_>, t: &Value, user_id: &str) {
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<std::collections::HashMap<(String, String), f64>>> =
        OnceLock::new();
    if !is_super_admin_role(Some(&c.role)) {
        return;
    }
    let owner = t.get("owner_id").and_then(|v| v.as_str()).unwrap_or("");
    if t.get("visibility")
        .and_then(|v| v.as_str())
        .unwrap_or("private")
        != "private"
        || owner.is_empty()
        || owner == user_id
    {
        return;
    }
    let tid = t.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let key = (
        if user_id.is_empty() {
            c.ip().to_string()
        } else {
            user_id.to_string()
        },
        tid.to_string(),
    );
    let now = crate::util::now();
    {
        let mut g = SEEN
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if now - g.get(&key).copied().unwrap_or(0.0) < 600.0 {
            return;
        }
        g.insert(key, now);
        if g.len() > 500 {
            let mut v: Vec<_> = g.iter().map(|(k, t)| (k.clone(), *t)).collect();
            v.sort_by(|a, b| a.1.total_cmp(&b.1));
            for (k, _) in v.into_iter().take(200) {
                g.remove(&k);
            }
        }
    }
    c.app.audit(
        "thread_supervised",
        c.ip(),
        &format!("приватный чат {tid} пользователя {owner}"),
        "super_admin",
    );
}

// ---------------------------------------------------------------------------
// Ход чата (r_execute, r_cancel, r_task_steer, r_clear)

fn status_err(code: u16, msg: &str) -> Resp {
    Resp::json(code, &json!({"status": "error", "message": msg}))
}

fn status_refusal(r: th::Refusal) -> Resp {
    let mut b = r.1;
    b["status"] = json!("error");
    b["message"] = b["error"].clone();
    Resp::json(r.0, &b)
}

pub fn r_execute(c: &mut Ctx<'_>, body: &Value) -> Resp {
    if body.get("request_key").is_some_and(|v| !v.is_null()) {
        return crate::work::execute_with_key(c, body, r_execute);
    }
    let prompt = match th::message_text(body.get("prompt")) {
        Ok(p) => p,
        Err(e) => return status_err(400, &e),
    };
    if prompt.is_empty() {
        return status_err(400, "Prompt is required");
    }
    let role = c.role.clone();
    let (user_id, user_name) = who(c);
    if truthy(body.get("tools")) || truthy(body.get("devmode")) {
        let what = if truthy(body.get("tools")) {
            "«Агент ПК»"
        } else {
            "Dev Mode"
        };
        if let Some(denied) = c.app.require_super(c.req, true, what) {
            let mut b: Value = serde_json::from_slice(&denied.body).unwrap_or(json!({}));
            b["status"] = json!("error");
            if !truthy(b.get("message")) {
                b["message"] = b["error"].clone();
            }
            return Resp::json(denied.status, &b);
        }
    }
    let sky_asked =
        truthy(body.get("sky")) || body.get("mode").and_then(Value::as_str) == Some("sky");
    if sky_asked
        && crate::app::is_super_admin_role(Some(&role))
        && crate::sky::allowed(c.app, Some(&role))
        && !crate::sky::exec_agents(c.app).is_empty()
    {
        if let Some(denied) = c
            .app
            .require_super(c.req, true, "Sky: клиент CLI / агент NeuroLaB")
        {
            return denied;
        }
    }
    let probe = json!({"mode": body.get("mode"), "node": body.get("target_node"), "skill": body.get("skill")});
    if let Some(bad) = text_error(&probe) {
        let mut b: Value = serde_json::from_slice(&bad.body).unwrap_or(json!({}));
        b["status"] = json!("error");
        b["message"] = b["error"].clone();
        return Resp::json(bad.status, &b);
    }
    let mut fields = match th::chat_fields(body, &nodes(c)) {
        Ok(f) => f,
        Err(e) => return status_err(400, &e),
    };
    if !matches!(body.get("history_turns"), None | Some(Value::Null))
        && body.get("history_turns") != Some(&json!(""))
    {
        match th::history_limit(&body["history_turns"]) {
            Ok(n) => {
                fields.insert("history_turns".into(), json!(n));
            }
            Err(e) => return status_err(400, &e),
        }
    }
    let ip = c.ip().to_string();
    let size = th::size_of(&json!(prompt));
    let mut tid = body
        .get("thread_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let fresh = tid.is_empty() || c.app.threads.get(&tid).is_none();
    if fresh {
        let refused = th::chat_refusal(c.app, &role, &user_id, &ip, size).or_else(|| {
            if is_super_admin_role(Some(&role)) {
                None
            } else {
                c.app.threads.rate.refuse(
                    ("message", &ip),
                    th::chat_limits(c.app)["messages_per_min"],
                    "сообщений",
                )
            }
        });
        if let Some(r) = refused {
            return status_refusal(r);
        }
        let t = c.app.threads.create(
            "Новый чат",
            "single",
            "pc_primary",
            &user_id,
            &user_name,
            "private",
            true,
            false,
            Value::Null,
            Value::Null,
            Value::Null,
        );
        tid = t["id"].as_str().unwrap_or("").to_string();
    }
    let thread = c.app.threads.get(&tid).unwrap_or(Value::Null);
    if !th::can_view(Some(&thread), &role, &user_id) {
        return status_err(403, "Приватный чат недоступен");
    }
    let shared = thread
        .get("visibility")
        .and_then(|v| v.as_str())
        .unwrap_or("private")
        == "shared";
    if shared && !truthy(thread.get("llm_enabled")) {
        return status_err(409, "В этом общем чате LLM не подключена");
    }
    if c.app.runner.thread_busy(&tid) {
        return status_err(409, "В этой ветке уже выполняется задача");
    }
    if !fresh {
        if let Some(r) = th::message_refusal(c.app, &tid, &role, &user_id, &ip, size) {
            return status_refusal(r);
        }
    }
    let manages = th::can_manage(Some(&thread), &role, &user_id);
    let participant = shared && !manages;
    let tget = |k: &str, d: &str| {
        thread
            .get(k)
            .and_then(|v| v.as_str())
            .unwrap_or(d)
            .to_string()
    };
    let mode = if participant {
        tget("mode", "single")
    } else {
        body.get("mode")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| tget("mode", "single"))
    };
    let mut target = if participant {
        tget("node", "pc_primary")
    } else {
        body.get("target_node")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| tget("node", "pc_primary"))
    };
    if target == "auto" {
        target = crate::runner::auto_node(c.app, "").unwrap_or_else(|| tget("node", "pc_primary"));
    }
    if truthy(body.get("plan")) {
        if participant {
            return status_err(
                403,
                "План общей комнаты меняет только владелец или супер-админ",
            );
        }
        let mut m = Map::new();
        m.insert(
            "plan".into(),
            fields.get("plan").cloned().unwrap_or(Value::Null),
        );
        c.app.threads.set_meta(&tid, m);
    }
    if body.get("pipeline_plan").is_some() {
        if participant {
            return status_err(
                403,
                "План общей комнаты меняет только владелец или супер-админ",
            );
        }
        let mut m = Map::new();
        m.insert(
            "pipeline_plan".into(),
            fields.get("pipeline_plan").cloned().unwrap_or(Value::Null),
        );
        c.app.threads.set_meta(&tid, m);
    }
    let mut ov = Map::new();
    for k in [
        "max_tokens",
        "temperature",
        "top_p",
        "reasoning_effort",
        "stream",
        "timeout_s",
        "history_turns",
        "skill",
        "no_roles",
        "no_history",
        "pipeline_protocol",
    ] {
        if let Some(v) = body.get(k) {
            ov.insert(k.into(), v.clone());
        }
    }
    ov.extend(fields);
    if participant {
        for k in [
            "skill",
            "no_roles",
            "council",
            "aml",
            "pipeline_protocol",
            "pipeline_plan",
        ] {
            ov.insert(k.into(), thread.get(k).cloned().unwrap_or(Value::Null));
        }
    }
    if truthy(body.get("files")) {
        match crate::files::attachment_metas(c.app, body.get("files"), &role, &user_id) {
            Ok(f) => {
                ov.insert("files".into(), json!(f));
            }
            Err((code, e)) => return err(code, &e),
        }
    }
    ov.insert("_role".into(), json!(role));
    if truthy(body.get("tools")) {
        ov.insert("tools".into(), json!(true));
    }
    if truthy(body.get("devmode")) {
        // проверки Dev Mode до запуска (как в Python)
        if participant || !matches!(mode.as_str(), "single" | "aml" | "pipeline") {
            return status_err(400, "Dev Mode работает в режимах «Один узел», «AML» и «Конвейер»; A/B не исполняет действия");
        }
        let gui_node = [body.get("gui_node"), thread.get("gui_node")]
            .into_iter()
            .flatten()
            .find(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or(json!(target));
        let all = nodes(c);
        let Some(cfg) = gui_node.as_str().and_then(|k| all.get(k)) else {
            return status_err(400, "Неизвестный управляемый узел");
        };
        if !cfg.get("enabled").is_none_or(|v| truthy(Some(v))) || !truthy(cfg.get("gui_enabled")) {
            return status_err(
                403,
                "Сначала включите Dev Mode у управляемого узла в Промпт-роли → узел",
            );
        }
        ov.insert("gui".into(), json!(true));
        ov.insert("gui_node".into(), gui_node);
        ov.insert(
            "gui_approve".into(),
            body.get("gui_approve").cloned().unwrap_or(json!("default")),
        );
    }
    let sky_ok = crate::sky::allowed(c.app, Some(&role));
    ov.insert("_sky_allowed".into(), json!(sky_ok));
    let sky_asked = truthy(body.get("sky")) || mode == "sky";
    if sky_asked && !sky_ok {
        return status_err(
            403,
            "Sky Support выключен или недоступен вашей роли (☁ Sky → политика)",
        );
    }
    ov.insert("sky".into(), json!(truthy(body.get("sky"))));
    ov.insert("_sky_role".into(), json!(role));
    let sup = crate::app::is_super_admin_role(Some(&role));
    if sky_asked && sup && !crate::sky::exec_agents(c.app).is_empty() {
        if let Some(denied) = c
            .app
            .require_super(c.req, true, "Sky: клиент CLI / агент NeuroLaB")
        {
            return denied;
        }
    }
    ov.insert(
        "_sky_exec".into(),
        json!(sup && !c.app.stepup_missing(c.req)),
    );
    let client = json!({"id": user_id, "name": if user_name.is_empty() { c.client.get("name").cloned().unwrap_or(json!("")) } else { json!(user_name) }, "ip": ip,
        "account_actor": crate::account_activity::request_actor(c.app, c.req)});
    match crate::runner::start(c.app, &tid, &mode, &target, &prompt, &ov, &client) {
        Ok(task_id) => c.ok(
            200,
            json!({"status": "started", "task_id": task_id, "thread_id": tid}),
        ),
        Err(e) => status_err(
            if e == "В этой ветке уже выполняется задача" {
                409
            } else {
                400
            },
            &e,
        ),
    }
}

fn task_id_of(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    }
}

pub fn r_cancel(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let mut tid = body
        .get("thread_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);
    let task = body.get("task_id").filter(|v| truthy(Some(v)));
    if tid.is_none() && task.is_none() {
        return err(400, "Нужен thread_id или task_id");
    }
    let mut task_id = None;
    if let Some(t) = task {
        let Some(id) = task_id_of(Some(t)) else {
            return c.ok(200, json!({"status": "ok"}));
        };
        let Some(owner) = c.app.runner.task_thread(id) else {
            return c.ok(200, json!({"status": "ok"}));
        };
        if tid.as_ref().is_some_and(|x| *x != owner) {
            return err(403, "Задача из другого чата");
        }
        tid = Some(owner);
        task_id = Some(id);
    }
    let tid = tid.unwrap();
    let (user_id, _) = who(c);
    if !th::can_view(c.app.threads.get(&tid).as_ref(), &c.role, &user_id) {
        return err(403, "Нет доступа к чату");
    }
    c.app
        .runner
        .cancel(task_id, if task_id.is_some() { None } else { Some(&tid) });
    c.ok(200, json!({"status": "ok"}))
}

pub fn r_clear(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let tid = tid_of(body);
    if !tid.is_empty() {
        if let Err(r) = managed(c, &tid, "Очищать чат может только владелец или супер-админ")
        {
            return r;
        }
        c.app.threads.clear(&tid);
    } else {
        if !crate::app::is_admin_role(Some(&c.role)) {
            return err(403, "Доступно только администратору");
        }
        c.app.runner.clear_legacy();
    }
    c.ok(200, json!({"status": "cleared"}))
}

pub fn r_task_steer(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let tid = tid_of(body);
    let (user_id, _) = who(c);
    let Some(thread) = c.app.threads.get(&tid) else {
        return status_err(404, "Ветка не найдена");
    };
    if !th::can_view(Some(&thread), &c.role, &user_id) {
        return status_err(403, "Приватный чат недоступен");
    }
    let text = match th::message_text(body.get("text")) {
        Ok(t) => t,
        Err(e) => return status_err(400, &e),
    };
    if text.is_empty() {
        return status_err(400, "Пустое сообщение");
    }
    let role = c.role.clone();
    if let Some(r) = th::message_refusal(
        c.app,
        &tid,
        &role,
        &user_id,
        c.ip(),
        th::size_of(&json!(text)),
    ) {
        return status_refusal(r);
    }
    if !c.app.runner.add_steer(&tid, &text) {
        return status_err(409, "Вмешательство доступно во время активного одиночного запроса; в других режимах остановите задачу и отправьте уточнение заново");
    }
    let actor = crate::account_activity::request_actor(c.app, c.req);
    crate::account_activity::account_chat(c.app, actor.as_ref(), "user", "Чат", None, &text);
    let at = crate::runner::audit_text(c.app, &text, 120);
    c.app
        .audit("task_steer", c.ip(), &format!("{tid}: {at}"), &role);
    c.ok(200, json!({"status": "ok"}))
}
