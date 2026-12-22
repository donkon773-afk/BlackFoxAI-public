//! Маршруты /api/sky/* (hub_parts/21_sky.py): состояние, модели, журнал, почтовый ящик, ключи, проверка связи,
//! команда клиента CLI. Роли маршрутов проверяют ворота (routes.json); здесь — проверки самих обработчиков.

use serde_json::{json, Value};

use super::{of, s, settings, transport, TRIAGE_ENV, TRIAGE_KEY_ID};
use crate::api::{Ctx, Handler};
use crate::app::is_admin_role;
use crate::http::Resp;
use crate::util::{str_or_empty, truthy};

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/sky/key" => r_sky_key,
        "/api/sky/test" => r_sky_test,
        "/api/sky/cli" => r_sky_cli,
        "/api/sky/desk/token" => r_sky_desk_token,
        "/api/sky/desk/claim" => r_sky_desk_claim,
        "/api/sky/desk/answer" => r_sky_desk_answer,
        "/api/sky/desk/cancel" => r_sky_desk_cancel,
        _ => return None,
    })
}

pub fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    Some(match path {
        "/api/sky/status" => get_status,
        "/api/sky/models" => get_models,
        "/api/sky/ledger" => get_ledger,
        "/api/sky/desk" => get_desk,
        p if p.starts_with("/api/sky/") => get_not_found,
        _ => return None,
    })
}

fn err(code: u16, msg: &str) -> Resp {
    Resp::json(code, &json!({"error": msg}))
}

fn role(c: &Ctx<'_>) -> Option<String> {
    c.app.client_role(c.req)
}

fn query(c: &Ctx<'_>, k: &str) -> String {
    let q = c.req.query.as_str();
    for part in q.split('&') {
        let (name, val) = part.split_once('=').unwrap_or((part, ""));
        if name == k {
            let val = val.replace('+', " ");
            return percent_encoding::percent_decode_str(&val)
                .decode_utf8_lossy()
                .into_owned();
        }
    }
    String::new()
}

fn admin_only(c: &Ctx<'_>) -> Option<Resp> {
    (!is_admin_role(role(c).as_deref())).then(|| err(403, "admin only"))
}

fn get_not_found(_c: &mut Ctx<'_>) -> Resp {
    err(404, "Not found")
}

fn get_status(c: &mut Ctx<'_>) -> Resp {
    if let Some(r) = admin_only(c) {
        return r;
    }
    let t = super::table();
    let providers: serde_json::Map<String, Value> = t["providers"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            let g = |f: &str| v.get(f).cloned().unwrap_or(json!(""));
            (k.clone(), json!({"label": v["label"], "transport": v["transport"], "base_url": g("base_url"), "model": g("model"), "env": g("env")}))
        })
        .collect();
    let kinds: serde_json::Map<String, Value> = t["kinds"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), json!({"icon": v["icon"], "name": v["name"]})))
        .collect();
    let sky = of(c.app);
    c.ok(
        200,
        json!({"settings": c.app.cfg().settings.get("sky").cloned().unwrap_or(Value::Null), "status": sky.status(c.app),
            "defaults": t["defaults"], "providers": providers, "kinds": kinds, "cli_presets": t["cli_presets"]}),
    )
}

fn get_models(c: &mut Ctx<'_>) -> Resp {
    if let Some(r) = admin_only(c) {
        return r;
    }
    let (aid, refresh) = (query(c, "agent"), query(c, "refresh") == "1");
    c.ok(200, of(c.app).models(c.app, &aid, refresh))
}

fn get_ledger(c: &mut Ctx<'_>) -> Resp {
    if let Some(r) = admin_only(c) {
        return r;
    }
    let sky = of(c.app);
    c.ok(
        200,
        json!({"entries": sky.ledger.tail(200), "usage": sky.ledger.summary()}),
    )
}

/// `sky_desk_caller`: -> (агент токена | None для админа) или отказ. Сессия — из заголовков этого запроса.
fn desk_caller(c: &Ctx<'_>) -> Result<Option<String>, Resp> {
    if is_admin_role(role(c).as_deref()) {
        return Ok(None);
    }
    let tok = c
        .req
        .header("x-sky-token")
        .map(|t| t.trim().to_string())
        .unwrap_or_default();
    match of(c.app).keys().desk_agent(&tok) {
        Some(aid) => Ok(Some(aid)),
        None => {
            c.app.audit("sky_desk_denied", c.ip(), &c.req.path, "");
            Err(err(
                401,
                "нужен токен ящика (X-Sky-Token) или вход администратора",
            ))
        }
    }
}

fn get_desk(c: &mut Ctx<'_>) -> Resp {
    let aid = match desk_caller(c) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let admin = is_admin_role(role(c).as_deref());
    let want = aid.clone().unwrap_or_else(|| query(c, "agent"));
    let history = admin && query(c, "all") == "1";
    let sky = of(c.app);
    let reqs: Vec<Value> = sky
        .desk
        .list(if want.is_empty() { None } else { Some(&want) }, !history)
        .into_iter()
        .take(100)
        .map(|mut r| {
            if let Some(o) = r.as_object_mut() {
                o.shift_remove("deadline");
            }
            r
        })
        .collect();
    c.ok(
        200,
        json!({"requests": reqs, "agent": want, "desk_root": if admin { sky.desk.root.to_string_lossy().into_owned() } else { String::new() }}),
    )
}

fn r_sky_key(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let aid = str_or_empty(body.get("agent_id"));
    let sky = of(c.app);
    let a = sky.agent(c.app, &aid);
    let service = aid == TRIAGE_KEY_ID;
    if !service
        && a.as_ref()
            .is_none_or(|a| transport(s(a, "provider")) != "api")
    {
        return err(404, "нет такого агента с API");
    }
    let mut key = str_or_empty(body.get("key")).trim().to_string();
    let vertex = a.as_ref().is_some_and(|a| s(a, "provider") == "vertex");
    if !key.is_empty() && !service && vertex && key.starts_with('{') {
        // JSON ключа служебного аккаунта Google: в нём есть пробелы («BEGIN PRIVATE KEY») — проверяем разбором
        if let Err(e) = super::vertex::parse_credential(&key) {
            return err(
                400,
                &format!("ключ Vertex: {}", crate::util::clip(&e.msg, 200)),
            );
        }
        match serde_json::from_str::<Value>(&key) {
            Ok(v) => key = serde_json::to_string(&v).unwrap_or(key),
            Err(e) => {
                return err(
                    400,
                    &format!("ключ Vertex: {}", crate::util::clip(&e.to_string(), 200)),
                )
            }
        }
    } else if !key.is_empty() && (key.chars().count() < 8 || key.chars().any(char::is_whitespace)) {
        return err(400, "ключ выглядит неверно");
    }
    if key.is_empty() {
        key.clear();
    }
    if let Err(e) = sky.keys().set_api_key(&aid, &key) {
        return err(500, &e);
    }
    let who = role(c).unwrap_or_default();
    c.app.audit(
        if key.is_empty() {
            "sky_key_cleared"
        } else {
            "sky_key_set"
        },
        c.ip(),
        &aid,
        &who,
    );
    let src = if service {
        sky.keys().service_source(&aid, TRIAGE_ENV)
    } else {
        sky.keys().key_source(a.as_ref().unwrap())
    };
    c.ok(200, json!({"status": "ok", "key": src}))
}

fn r_sky_test(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let aid = str_or_empty(body.get("agent_id"));
    let r = of(c.app).test(c.app, &aid);
    let detail = if truthy(r.get("ok")) {
        "ok".to_string()
    } else {
        crate::util::clip(&str_or_empty(r.get("error")), 120)
    };
    c.app.audit(
        "sky_test",
        c.ip(),
        &format!(
            "{}: {detail}",
            crate::util::py_str(body.get("agent_id").unwrap_or(&Value::Null))
        ),
        "",
    );
    let content: String = str_or_empty(r.get("content")).chars().take(500).collect();
    c.ok(
        200,
        json!({"ok": r.get("ok"), "content": content, "error": r.get("error").cloned().unwrap_or(json!("")), "latency_ms": r.get("latency_ms"),
            "model": r.get("model").cloned().unwrap_or(json!("")), "attempts": r.get("attempts").cloned().unwrap_or(json!([]))}),
    )
}

fn r_sky_cli(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let aid = str_or_empty(body.get("agent_id"));
    let sky = of(c.app);
    if sky
        .agent(c.app, &aid)
        .is_none_or(|a| transport(s(&a, "provider")) != "cli")
    {
        return err(404, "нет такого агента с клиентом CLI");
    }
    let Some(cli) = body.get("cli").and_then(Value::as_object) else {
        return err(400, "cli: {argv, cwd, model, effort}");
    };
    let agents: Vec<Value> = settings(c.app)["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            if s(x, "id") != aid {
                return x.clone();
            }
            let mut merged = x
                .get("cli")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            merged.extend(cli.clone());
            let mut y = x.clone();
            y["cli"] = Value::Object(merged);
            y
        })
        .collect();
    if let Err(e) = c.app.update_settings(&json!({"sky": {"agents": agents}})) {
        return err(400, &e);
    }
    let a = sky.agent(c.app, &aid).unwrap_or(json!({}));
    let argv: Vec<String> = a
        .pointer("/cli/argv")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(crate::util::py_str)
        .collect();
    let who = role(c).unwrap_or_default();
    c.app.audit(
        "sky_cli_changed",
        c.ip(),
        &format!("{aid}: {}", crate::util::clip(&argv.join(" "), 200)),
        &who,
    );
    c.ok(200, json!({"status": "ok", "agent": a}))
}

/// `token_ttl_days`: срок токена от 0 до 3650 дней; 0 или пусто — без срока.
fn ttl_days(body: &Value) -> Result<f64, String> {
    let bad = || "ttl_days: число дней от 0 до 3650".to_string();
    let ttl = match body.get("ttl_days") {
        None | Some(Value::Null) => return Ok(0.0),
        Some(Value::String(x)) if x.is_empty() => return Ok(0.0),
        Some(Value::Number(n)) => n.as_f64().ok_or_else(bad)?,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::String(x)) => x.trim().parse::<f64>().map_err(|_| bad())?,
        _ => return Err(bad()),
    };
    if ttl == 0.0 {
        return Ok(0.0);
    }
    if !(0.0..=3650.0).contains(&ttl) {
        return Err(bad());
    }
    Ok(ttl)
}

fn fmt_g(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        format!("{}", x as i64)
    } else {
        format!("{x}")
    }
}

fn r_sky_desk_token(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let aid = str_or_empty(body.get("agent_id"));
    let sky = of(c.app);
    if sky
        .agent(c.app, &aid)
        .is_none_or(|a| transport(s(&a, "provider")) != "desk")
    {
        return err(404, "нет такого агента с почтовым ящиком");
    }
    if body.get("action").and_then(Value::as_str) == Some("revoke") {
        if let Err(e) = sky.keys().revoke_desk_token(&aid) {
            return err(500, &e);
        }
        c.app.audit("sky_desk_token_revoked", c.ip(), &aid, "");
        return c.ok(200, json!({"status": "ok"}));
    }
    if let Some(denied) = c
        .app
        .require_super(c.req, true, "токен почтового ящика Sky")
    {
        return denied;
    }
    let ttl = match ttl_days(body) {
        Ok(t) => t,
        Err(e) => return err(400, &e),
    };
    let tok = match sky.keys().issue_desk_token(&aid, ttl) {
        Ok(t) => t,
        Err(e) => return err(500, &e),
    };
    let detail = if ttl > 0.0 {
        format!("{aid} срок {} дн.", fmt_g(ttl))
    } else {
        aid.clone()
    };
    c.app.audit("sky_desk_token_issued", c.ip(), &detail, "");
    let expires = sky.keys().desk_expires(&aid);
    c.ok(
        200,
        json!({"status": "ok", "token": tok, "expires": expires}),
    )
}

fn rid_ok(rid: &str) -> bool {
    let b = rid.as_bytes();
    b.len() == 26
        && rid.starts_with("sky-")
        && b[4..12].iter().all(u8::is_ascii_digit)
        && b[12] == b'-'
        && b[13..19].iter().all(u8::is_ascii_digit)
        && b[19] == b'-'
        && b[20..]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

/// `_sky_desk_req`: задача ящика, видимая вызывающему.
fn desk_req(c: &Ctx<'_>, body: &Value) -> Result<(Value, Option<String>), Resp> {
    let aid = desk_caller(c)?;
    let rid = str_or_empty(body.get("rid"));
    let r = if rid_ok(&rid) {
        of(c.app).desk.get(&rid)
    } else {
        None
    };
    match r {
        Some(r) if aid.as_deref().is_none_or(|a| s(&r, "agent") == a) => Ok((r, aid)),
        _ => Err(err(404, "нет такой задачи")),
    }
}

fn by_of(c: &Ctx<'_>, body: &Value, aid: &Option<String>) -> String {
    let by = str_or_empty(body.get("by"));
    let by = if !by.is_empty() {
        by
    } else if let Some(a) = aid.as_ref().filter(|a| !a.is_empty()) {
        a.clone()
    } else {
        let n = str_or_empty(c.client.get("name"));
        if n.is_empty() {
            "администратор".into()
        } else {
            n
        }
    };
    by.chars().take(60).collect()
}

fn r_sky_desk_claim(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (r, aid) = match desk_req(c, body) {
        Ok(x) => x,
        Err(e) => return e,
    };
    let by = by_of(c, body, &aid);
    if of(c.app).desk.claim(s(&r, "rid"), &by) {
        c.ok(200, json!({"status": "ok"}))
    } else {
        err(409, "задача уже взята или закрыта")
    }
}

fn r_sky_desk_answer(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (r, aid) = match desk_req(c, body) {
        Ok(x) => x,
        Err(e) => return e,
    };
    let content = str_or_empty(body.get("content")).trim().to_string();
    if content.is_empty() {
        return err(400, "пустой ответ");
    }
    let by = by_of(c, body, &aid);
    let clipped: String = content.chars().take(400_000).collect();
    let ok = of(c.app).desk.answer(s(&r, "rid"), &clipped, &by);
    c.app.audit(
        "sky_desk_answer",
        c.ip(),
        &format!(
            "{} {} {} симв.",
            s(&r, "agent"),
            s(&r, "rid"),
            content.chars().count()
        ),
        &by,
    );
    if ok {
        c.ok(200, json!({"status": "ok"}))
    } else {
        err(409, "задача уже закрыта")
    }
}

fn r_sky_desk_cancel(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let rid = str_or_empty(body.get("rid"));
    if rid_ok(&rid)
        && of(c.app)
            .desk
            .close(&rid, "cancelled", "снята администратором")
    {
        c.ok(200, json!({"status": "ok"}))
    } else {
        err(404, "нет открытой задачи")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rid() {
        assert!(super::rid_ok("sky-20261211-120000-a1b2c3"));
        assert!(!super::rid_ok("sky-20261211-120000-A1B2C3"));
        assert!(!super::rid_ok("../../secrets"));
    }
}
