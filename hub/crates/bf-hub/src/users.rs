//! Учётные записи и приглашения (hub_parts/19_auth_security.py `r_users*`, security_store.py), клиенты
//! (18_post_handlers.py `r_client_hello`, `r_client_forget`) и библиотека ролей (`r_role_save`, `r_role_delete`).
//!
//! Журнал действий учётных записей (`/api/users` с action logs/log_text) — модуль account_activity.

use std::sync::Mutex;

use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::{is_admin_role, is_super_admin_role, App};
use crate::http::Resp;
use crate::security::{hash_password, py_strip, verify_password, Security, USER_ROLES};
use crate::util::{now, now_iso, str_or_empty, token_hash, truthy};

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/users" => r_users,
        "/api/users/claim" => r_users_claim,
        "/api/users/accept" => r_users_accept,
        "/api/users/invite_info" => r_users_invite_info,
        "/api/client/hello" => r_client_hello,
        "/api/client/forget" => r_client_forget,
        "/api/role/save" => r_role_save,
        "/api/role/delete" => r_role_delete,
        _ => return None,
    })
}

fn err(code: u16, text: &str) -> Resp {
    Resp::json(code, &json!({"error": text}))
}

const FEATURES: [(&str, &str); 3] = [
    ("agents", "Каталог агентов"),
    ("usage", "Статистика использования моделей"),
    ("requests", "Состояние очереди запросов"),
];

fn locked_reply(wait: i64) -> Resp {
    Resp::json(
        429,
        &json!({"error": format!("Слишком много неудачных попыток. Повторите через {} мин.", wait / 60 + 1)}),
    )
}

/// `security.accounts.legacy_login` не выключен (настройка).
fn legacy_setting(app: &App) -> bool {
    app.cfg()
        .settings
        .pointer("/security/accounts/legacy_login")
        != Some(&Value::Bool(false))
}

/// `clip_name(" ".join(str(name or "").split()))`.
fn account_name(v: Option<&Value>) -> String {
    let raw = str_or_empty(v);
    let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::util::clip(&joined, crate::security::SESSION_NAME_MAX)
}

/// `account_ttl(value, default, maximum)`.
fn account_ttl(v: Option<&Value>, default: i64, maximum: i64) -> Result<i64, String> {
    match v {
        None | Some(Value::Null) => Ok(default),
        _ => match crate::util::as_int(v) {
            Some(n) if (0..=maximum).contains(&n) => Ok(n),
            _ => Err(format!(
                "Срок должен быть целым числом от 0 до {maximum} часов"
            )),
        },
    }
}

fn users_list(sec: &Security) -> Vec<Value> {
    let mut out: Vec<Value> = sec
        .users_map()
        .iter()
        .map(|(u, r)| Security::user_public(u, r))
        .collect();
    out.sort_by_key(|r| r["name"].as_str().unwrap_or("").to_lowercase());
    out
}

fn invites_map(sec: &mut Security) -> &mut Map<String, Value> {
    sec.data
        .entry("invites")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("invites — объект")
}

fn invites_list(sec: &Security) -> Vec<Value> {
    let t = now();
    crate::util::obj(sec.data.get("invites"))
        .values()
        .filter(|r| crate::util::float_or0(r.get("expires")) >= t)
        .map(|r| {
            let exp = crate::util::float_or0(r.get("expires"));
            let left = ((exp - t) / 3600.0 * 10.0).round() / 10.0;
            json!({"id": r.get("id"), "name": r.get("name").cloned().unwrap_or(json!("")), "role": r.get("role").cloned().unwrap_or(json!("")),
                "reset": truthy(r.get("uid")), "created": r.get("created").cloned().unwrap_or(json!("")), "expires": r.get("expires"),
                "expires_in_h": left.max(0.0)})
        })
        .collect()
}

/// `invite_issue`: код показывается один раз, в secrets.json — только его sha256.
fn invite_issue(
    app: &App,
    name: &str,
    role: &str,
    ttl_h: i64,
    uid: &str,
    by: &str,
    activation: Option<&str>,
) -> Result<(String, Value), String> {
    if uid.is_empty() {
        if name.is_empty() {
            return Err("Имя учётной записи обязательно".into());
        }
        if !USER_ROLES.contains(&role) {
            return Err("role: user | admin | super_admin | dev_admin".into());
        }
    }
    let activation_hash = activation.map(hash_password);
    let code = format!("BFI-{}", crate::util::new_token(18));
    let t = now();
    let mut sec = app.sec();
    invites_map(&mut sec).retain(|_, r| crate::util::float_or0(r.get("expires")) >= t);
    if invites_map(&mut sec).len() >= 50 {
        return Err("Слишком много действующих приглашений: отзовите ненужные".into());
    }
    let key = Security::user_key(name);
    if uid.is_empty() {
        let taken = sec.users_map().values().any(|r| {
            let alias = match r.get("alias") {
                Some(a) if truthy(Some(a)) => str_or_empty(Some(a)),
                _ => str_or_empty(r.get("name")),
            };
            Security::user_key(&alias) == key
        });
        if taken {
            return Err("Учётная запись с таким кодовым именем уже есть".into());
        }
        let issued = crate::util::obj(sec.data.get("invites")).values().any(|r| {
            Security::user_key(&str_or_empty(r.get("name"))) == key && !truthy(r.get("uid"))
        });
        if issued {
            return Err("Приглашение на это имя уже выпущено".into());
        }
    }
    let h = token_hash(&code);
    let mut rec = json!({"id": &h[..12], "name": name, "role": role, "uid": uid, "created": now_iso(),
        "expires": t + (ttl_h.clamp(1, 720) as f64) * 3600.0, "by": crate::util::clip(by, 60)});
    if let Some(a) = activation_hash {
        rec["activation"] = a;
    }
    invites_map(&mut sec).insert(h.clone(), rec.clone());
    if let Err(e) = sec.save() {
        invites_map(&mut sec).remove(&h);
        return Err(format!("secrets.json: {e}"));
    }
    Ok((code, rec))
}

fn invite_peek(app: &App, code: &str) -> Option<Value> {
    let sec = app.sec();
    let rec = crate::util::obj(sec.data.get("invites"))
        .get(&token_hash(code))
        .cloned()?;
    (crate::util::float_or0(rec.get("expires")) >= now()).then_some(rec)
}

fn invite_reply(c: &Ctx<'_>, code: &str, rec: &Value, activation: Option<&str>) -> Value {
    let link = format!(
        "{}/invite.html#{code}",
        c.app.hub_public_url(c.req.h("Host")).trim_end_matches('/')
    );
    let mut out = json!({"status": "ok", "code": code, "link": link,
        "invite": {"id": rec["id"], "name": rec["name"], "role": rec["role"], "expires": rec["expires"]}});
    if let Some(a) = activation {
        out["activation_code"] = json!(a);
    }
    out
}

// ---- /api/users -------------------------------------------------------------------------------------------------

pub fn r_users(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let action = match body.get("action") {
        v if !truthy(v) => "list".to_string(),
        Some(v) => crate::util::py_str(v),
        None => "list".into(),
    };
    let ip = c.ip().to_string();
    let role = c.app.client_role(c.req).unwrap_or_default();
    let sess = c.app.request_session(c.req, false);
    if action == "logs" || action == "log_text" {
        let sess_role = sess
            .as_ref()
            .and_then(|s| s.get("role"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if sess.is_none() || !is_super_admin_role(Some(sess_role)) {
            return err(403, "Войдите как супер-админ или DevAdmin");
        }
        return crate::account_activity::account_log(c, body);
    }
    let Some(sess) = sess.filter(|_| is_super_admin_role(Some(&role))) else {
        return err(403, "Войдите как супер-админ или DevAdmin");
    };
    if action == "list" {
        let legacy_set = legacy_setting(c.app);
        let sec = c.app.sec();
        let legacy_on = legacy_set || sec.super_accounts("") == 0;
        let features: Map<String, Value> = FEATURES
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        return c.ok(
            200,
            json!({"status": "ok", "users": users_list(&sec), "invites": invites_list(&sec), "role": role,
                "features": features, "legacy_login": legacy_on,
                "can_claim": !truthy(sess.get("user_id")) && USER_ROLES.contains(&role.as_str()),
                "legacy_login_setting": legacy_set}),
        );
    }
    const ACTIONS: [&str; 10] = [
        "invite",
        "revoke_invite",
        "approve",
        "disable",
        "enable",
        "set_role",
        "grant",
        "revoke_grant",
        "reset",
        "delete",
    ];
    if !ACTIONS.contains(&action.as_str()) {
        return err(400, "Неизвестное действие с учётной записью");
    }
    if let Some(denied) = c.app.require_super(c.req, true, "учётные записи") {
        return denied;
    }
    if action == "revoke_invite" {
        let id = str_or_empty(body.get("id"));
        let hit = {
            let mut sec = c.app.sec();
            let before = invites_map(&mut sec).len();
            invites_map(&mut sec)
                .retain(|_, r| r.get("id").and_then(Value::as_str) != Some(id.as_str()));
            let hit = invites_map(&mut sec).len() != before;
            if hit {
                sec.save_quiet();
            }
            hit
        };
        if hit {
            c.app.audit(
                "user_invite_revoked",
                &ip,
                &crate::util::clip(&id, 12),
                &role,
            );
            return c.ok(200, json!({"status": "ok"}));
        }
        return err(404, "нет такого приглашения");
    }
    if action == "invite" {
        let target = match body.get("role") {
            v if !truthy(v) => "user".to_string(),
            Some(v) => crate::util::py_str(v),
            None => "user".into(),
        };
        if target == "dev_admin" && role != "dev_admin" {
            return err(403, "Роль DevAdmin выдаёт DevAdmin");
        }
        let activation = match body.get("activation_code") {
            None | Some(Value::Null) => format!("{:08}", crate::util::rand_below(100_000_000)),
            Some(Value::String(s)) if s.is_empty() => {
                format!("{:08}", crate::util::rand_below(100_000_000))
            }
            Some(Value::String(s)) => s.clone(),
            Some(_) => String::new(),
        };
        let ok = (6..=32).contains(&activation.len())
            && activation
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !ok {
            return err(
                400,
                "Код активации: от 6 до 32 латинских букв, цифр или дефисов",
            );
        }
        let ttl = match account_ttl(body.get("ttl_h"), 72, 720) {
            Ok(0) => return err(400, "Приглашение должно действовать не меньше часа"),
            Ok(t) => t,
            Err(e) => return err(400, &e),
        };
        let name = account_name(body.get("name"));
        let (code, rec) =
            match invite_issue(c.app, &name, &target, ttl, "", &role, Some(&activation)) {
                Ok(r) => r,
                Err(e) => return err(400, &e),
            };
        c.app.audit(
            "user_invited",
            &ip,
            &format!(
                "{} ({}), приглашение {}",
                s(&rec, "name"),
                s(&rec, "role"),
                s(&rec, "id")
            ),
            &role,
        );
        let reply = invite_reply(c, &code, &rec, Some(&activation));
        return c.ok(200, reply);
    }
    account_update(c, &action, body, &role)
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn account_update(c: &mut Ctx<'_>, action: &str, body: &Value, role: &str) -> Resp {
    let ip = c.ip().to_string();
    let uid = str_or_empty(body.get("id"));
    let legacy_set = legacy_setting(c.app);
    let Some(user) = c.app.sec().user_get(&uid) else {
        return err(404, "нет такой учётной записи");
    };
    let urole = s(&user, "role").to_string();
    if role != "dev_admin"
        && (body.get("role") == Some(&json!("dev_admin"))
            || (urole == "dev_admin" && action != "approve"))
    {
        return err(403, "Учётной записью DevAdmin управляет DevAdmin");
    }
    if matches!(action, "grant" | "revoke_grant") && role != "dev_admin" {
        return err(403, "Права на отдельные функции выдаёт DevAdmin");
    }
    if truthy(user.get("pending")) && !matches!(action, "approve" | "delete" | "set_role") {
        return err(409, "Учётная запись ещё не подтверждена");
    }
    let last_super = is_super_admin_role(Some(&urole))
        && !truthy(user.get("disabled"))
        && !truthy(user.get("pending"))
        && c.app.sec().super_accounts(&uid) == 0;
    let demote =
        action == "set_role" && !is_super_admin_role(body.get("role").and_then(Value::as_str));
    if (matches!(action, "disable" | "delete") || demote) && last_super && !legacy_set {
        return err(
            409,
            "Это последняя учётная запись владельца, а вход общим паролем выключен",
        );
    }
    if action == "reset" {
        let ttl = match account_ttl(body.get("ttl_h"), 24, 720) {
            Ok(0) => return err(400, "Ссылка должна действовать не меньше часа"),
            Ok(t) => t,
            Err(e) => return err(400, &e),
        };
        let name = match user.get("alias") {
            Some(a) if truthy(Some(a)) => account_name(Some(a)),
            _ => account_name(user.get("name")),
        };
        let (code, rec) = match invite_issue(c.app, &name, &urole, ttl, &uid, role, None) {
            Ok(r) => r,
            Err(e) => return err(400, &e),
        };
        c.app.audit(
            "user_reset_issued",
            &ip,
            &format!("{uid}, приглашение {}", s(&rec, "id")),
            role,
        );
        let reply = invite_reply(c, &code, &rec, None);
        return c.ok(200, reply);
    }
    let mut detail = uid.clone();
    let result: Result<(), Resp> = {
        let mut sec = c.app.sec();
        fn user_mut<'a>(sec: &'a mut Security, uid: &str) -> &'a mut Value {
            sec.data
                .get_mut("users")
                .and_then(|u| u.get_mut(uid))
                .expect("учётка проверена выше")
        }
        if sec.user_get(&uid).is_none() {
            return err(404, "нет такой учётной записи");
        }
        match action {
            "delete" => {
                if let Some(u) = sec.data.get_mut("users").and_then(Value::as_object_mut) {
                    u.remove(&uid);
                }
                sec.drop_user_sessions(&uid);
                invites_map(&mut sec).retain(|_, r| s(r, "uid") != uid);
                sec.save()
                    .map_err(|e| err(500, &format!("secrets.json: {e}")))
            }
            "approve" => {
                let rec = user_mut(&mut sec, &uid);
                if !truthy(rec.get("pending")) {
                    Err(err(409, "Учётная запись уже подтверждена"))
                } else {
                    rec["pending"] = json!(false);
                    sec.save()
                        .map_err(|e| err(500, &format!("secrets.json: {e}")))
                }
            }
            "set_role" => {
                let new_role = str_or_empty(body.get("role"));
                if !USER_ROLES.contains(&new_role.as_str()) {
                    Err(err(400, "role: user | admin | super_admin | dev_admin"))
                } else {
                    let rec = user_mut(&mut sec, &uid);
                    if s(rec, "role") != new_role {
                        rec["role"] = json!(new_role);
                        invites_map(&mut sec).retain(|_, r| s(r, "uid") != uid);
                    }
                    sec.drop_user_sessions(&uid);
                    detail = format!("{detail} {}", crate::util::py_str(&body["role"]));
                    sec.save()
                        .map_err(|e| err(500, &format!("secrets.json: {e}")))
                }
            }
            "grant" | "revoke_grant" => {
                let feature = body.get("feature").and_then(Value::as_str).unwrap_or("");
                if !FEATURES.iter().any(|(k, _)| *k == feature) {
                    Err(err(400, "Неизвестная функция"))
                } else {
                    match account_ttl(body.get("ttl_h"), 0, 8760) {
                        Err(e) => Err(err(400, &e)),
                        Ok(ttl) => {
                            let rec = user_mut(&mut sec, &uid);
                            let mut grants = crate::util::obj(rec.get("grants")).clone();
                            if action == "revoke_grant" {
                                grants.remove(feature);
                            } else {
                                grants.insert(
                                    feature.into(),
                                    if ttl > 0 {
                                        json!(now() + ttl as f64 * 3600.0)
                                    } else {
                                        Value::Null
                                    },
                                );
                            }
                            rec["grants"] = Value::Object(grants);
                            detail = format!(
                                "{detail} {feature}{}",
                                if ttl > 0 {
                                    format!(" ({ttl} ч)")
                                } else {
                                    String::new()
                                }
                            );
                            sec.save()
                                .map_err(|e| err(500, &format!("secrets.json: {e}")))
                        }
                    }
                }
            }
            _ => {
                let rec = user_mut(&mut sec, &uid);
                let disabled = action == "disable";
                rec["disabled"] = json!(disabled);
                if disabled {
                    // выданная раньше ссылка сброса пароля иначе вернула бы заблокированную учётку в строй
                    invites_map(&mut sec).retain(|_, r| s(r, "uid") != uid);
                }
                sec.drop_user_sessions(&uid);
                sec.save()
                    .map_err(|e| err(500, &format!("secrets.json: {e}")))
            }
        }
    };
    if let Err(r) = result {
        return r;
    }
    let event = match action {
        "delete" => "deleted",
        "set_role" => "role_changed",
        "disable" => "disabled",
        "enable" => "enabled",
        "approve" => "approved",
        "grant" => "grant_issued",
        _ => "grant_revoked",
    };
    c.app.audit(&format!("user_{event}"), &ip, &detail, role);
    let users = users_list(&c.app.sec());
    c.ok(200, json!({"status": "ok", "users": users}))
}

// ---- вход прежним паролем -> своя учётная запись ----------------------------------------------------------------

pub fn r_users_claim(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (tok, _) = App::session_token(c.req);
    let sess = if tok.is_empty() {
        None
    } else {
        c.app.sec().session(&tok, false)
    };
    let Some(sess) = sess else {
        return err(403, "Сначала войдите");
    };
    if truthy(sess.get("user_id")) {
        return err(409, "Вы уже вошли по своей учётной записи");
    }
    let role = s(&sess, "role").to_string();
    if !USER_ROLES.contains(&role.as_str()) {
        return err(403, "Для этой роли учётная запись не заводится");
    }
    if is_super_admin_role(Some(&role)) {
        if let Some(d) = c
            .app
            .require_super(c.req, true, "учётная запись супер-админа")
        {
            return d;
        }
    }
    let name = account_name(if truthy(body.get("name")) {
        body.get("name")
    } else {
        sess.get("name")
    });
    if name.is_empty() {
        return err(400, "Имя учётной записи обязательно");
    }
    let bad = Security::password_error(&role, body.get("password"));
    if !bad.is_empty() {
        return err(400, &bad);
    }
    let pw = hash_password(body["password"].as_str().unwrap_or(""));
    let key = token_hash(&tok);
    let uid = {
        let mut sec = c.app.sec();
        let uid = match sec.insert_user(&name, &role, pw, s(&sess, "client_id"), Map::new()) {
            Ok(u) => u,
            Err(e) => return err(400, &e),
        };
        let rec = sec.user_get(&uid).unwrap_or(json!({}));
        let alias = match rec.get("alias") {
            Some(a) if truthy(Some(a)) => a.clone(),
            _ => rec["name"].clone(),
        };
        if let Some(live) = sec.sessions_mut().get_mut(&key) {
            live["user_id"] = json!(uid);
            live["client_id"] = rec["owner_cid"].clone();
            live["name"] = alias;
        }
        if let Err(e) = sec.save() {
            if let Some(u) = sec.data.get_mut("users").and_then(Value::as_object_mut) {
                u.remove(&uid);
            }
            return err(500, &format!("secrets.json: {e}"));
        }
        uid
    };
    c.app
        .audit("user_claimed", c.ip(), &format!("{name} ({role})"), &role);
    c.ok(
        200,
        json!({"status": "ok", "user": {"id": uid, "name": name, "role": role},
            "note": "Дальше входите по имени и своему паролю. Ваши чаты остались за вами."}),
    )
}

// ---- открытые маршруты приглашения ------------------------------------------------------------------------------

/// `_invite_guard`: тот же счётчик блокировки, что у входа.
fn invite_guard(c: &Ctx<'_>, body: &Value) -> Result<Value, Resp> {
    let ip = c.ip().to_string();
    let (fails, mins) = c.app.lock_params();
    let wait = c.app.sec().locked_for(&ip, "login");
    if wait > 0 {
        return Err(locked_reply(wait));
    }
    let rec = match body.get("code") {
        Some(Value::String(code)) if code.chars().count() <= 80 => invite_peek(c.app, code),
        _ => None,
    };
    let Some(rec) = rec else {
        let mut sec = c.app.sec();
        sec.note_fail(&ip, fails, mins, "login");
        sec.audit("user_invite_bad", &ip, "", "");
        return Err(err(404, "Приглашение не найдено или его срок вышел"));
    };
    if !truthy(rec.get("uid")) && !truthy(rec.get("activation")) {
        return Err(err(
            410,
            "Попросите администратора выпустить новое приглашение с кодом активации",
        ));
    }
    Ok(rec)
}

pub fn r_users_invite_info(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let rec = match invite_guard(c, body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    c.ok(
        200,
        json!({"status": "ok", "name": rec["name"], "role": rec["role"], "reset": truthy(rec.get("uid")),
            "registration": truthy(rec.get("activation"))}),
    )
}

fn printable(s: &str) -> bool {
    s.chars().all(|ch| {
        ch == ' '
            || !(ch.is_control()
                || ch.is_whitespace()
                || matches!(ch, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{feff}')
                || ('\u{e000}'..='\u{f8ff}').contains(&ch))
    })
}

fn tailscale_phone(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(a) => {
            let o = a.octets();
            o[0] == 100 && (64..128).contains(&o[1])
        }
        std::net::IpAddr::V6(a) => {
            let s = a.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

pub fn r_users_accept(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let rec = match invite_guard(c, body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let ip = c.ip().to_string();
    let password = body.get("password");
    let mut profile: Option<Map<String, Value>> = None;
    if truthy(rec.get("activation")) {
        let ok = match body.get("activation_code") {
            Some(Value::String(a)) if a.chars().count() <= 32 => {
                verify_password(a, rec.get("activation"))
            }
            _ => false,
        };
        if !ok {
            let (fails, mins) = c.app.lock_params();
            let mut sec = c.app.sec();
            sec.note_fail(&ip, fails, mins, "login");
            sec.audit("user_activation_failed", &ip, s(&rec, "id"), "");
            return err(403, "Неверный код активации");
        }
        if password != body.get("password_confirm") {
            return err(400, "Пароли не совпадают");
        }
        let name = match body.get("name") {
            Some(Value::String(n)) => {
                let t = py_strip(n);
                let len = t.chars().count();
                ((2..=40).contains(&len) && printable(t)).then(|| t.to_string())
            }
            _ => None,
        };
        let Some(name) = name else {
            return err(400, "Логин должен содержать от 2 до 40 допустимых символов");
        };
        let age = crate::util::as_int(body.get("age")).filter(|a| (1..=120).contains(a));
        let Some(age) = age else {
            return err(400, "Укажите возраст от 1 до 120 лет");
        };
        let gender = body.get("gender").and_then(Value::as_str).unwrap_or("");
        if !matches!(gender, "female" | "male" | "other" | "undisclosed") {
            return err(400, "Укажите пол");
        }
        let phone = match body.get("phone_ip") {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(p)) if py_strip(p).is_empty() => Ok(String::new()),
            Some(Value::String(p)) => match py_strip(p).parse::<std::net::IpAddr>() {
                Ok(a) if tailscale_phone(&a) => Ok(a.to_string()),
                _ => Err(()),
            },
            Some(_) => Err(()),
        };
        let Ok(phone) = phone else {
            return err(400, "Укажите IP телефона в сети Tailscale");
        };
        let mut p = Map::new();
        p.insert("name".into(), json!(name));
        p.insert("phone_ip".into(), json!(phone));
        p.insert("gender".into(), json!(gender));
        p.insert("age".into(), json!(age));
        profile = Some(p);
    }
    let code = body["code"].as_str().unwrap_or("").to_string();
    // роль для проверки длины пароля; хэш (PBKDF2) считается вне замка
    let reset_uid = s(&rec, "uid").to_string();
    let role_now = if reset_uid.is_empty() {
        s(&rec, "role").to_string()
    } else {
        c.app
            .sec()
            .user_get(&reset_uid)
            .map(|u| s(&u, "role").to_string())
            .unwrap_or_else(|| s(&rec, "role").to_string())
    };
    let bad = Security::password_error(&role_now, password);
    if !bad.is_empty() {
        return err(400, &bad);
    }
    let pw_hash = hash_password(password.and_then(Value::as_str).unwrap_or(""));
    let key = token_hash(&code);
    let accepted: Result<(String, String, String), String> = (|| {
        let mut sec = c.app.sec();
        let live = crate::util::obj(sec.data.get("invites")).get(&key).cloned();
        let Some(live) = live.filter(|r| crate::util::float_or0(r.get("expires")) >= now()) else {
            return Err("Приглашение не найдено или его срок вышел".to_string());
        };
        let mut role = s(&live, "role").to_string();
        let reset = truthy(live.get("uid"));
        let uid;
        if reset {
            uid = s(&live, "uid").to_string();
            let user = sec.user_get(&uid);
            let Some(user) = user.filter(|u| !truthy(u.get("pending"))) else {
                return Err("Учётная запись недоступна".into());
            };
            role = s(&user, "role").to_string();
            let bad = Security::password_error(&role, password);
            if !bad.is_empty() {
                return Err(bad);
            }
            if let Some(u) = sec.data.get_mut("users").and_then(|u| u.get_mut(&uid)) {
                u["pw"] = pw_hash.clone();
                u["disabled"] = json!(false);
            }
            sec.drop_user_sessions(&uid);
        } else {
            let Some(p) = profile.clone().filter(|_| truthy(live.get("activation"))) else {
                return Err("Требуется новое приглашение с кодом активации".into());
            };
            let mut extra: Map<String, Value> = p.clone();
            extra.remove("name");
            extra.insert("alias".into(), live["name"].clone());
            extra.insert("pending".into(), json!(true));
            uid = sec.insert_user(
                s(&Value::Object(p.clone()), "name"),
                &role,
                pw_hash.clone(),
                "",
                extra,
            )?;
        }
        invites_map(&mut sec).remove(&key);
        if let Err(e) = sec.save() {
            return Err(format!("secrets.json: {e}"));
        }
        Ok((uid, s(&live, "name").to_string(), role))
    })();
    let (uid, name, role) = match accepted {
        Ok(r) => r,
        Err(e) => return err(400, &e),
    };
    let event = if profile.is_some() {
        "user_registration_pending"
    } else if truthy(rec.get("uid")) {
        "user_reset_done"
    } else {
        "user_created"
    };
    c.app.audit(event, &ip, &uid, "");
    let phone = profile.as_ref().map(|p| {
        p.get("phone_ip")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    });
    crate::account_activity::on_accept(c.app, c.req, &uid, &name, &role, phone.as_deref());
    let pending = profile.is_some();
    c.ok(
        200,
        json!({"status": "ok", "name": name, "role": role, "pending": pending,
            "note": if pending { "Заявка отправлена. Дождитесь подтверждения администратором." } else { "Теперь войдите на хабе со своим логином и паролем." }}),
    )
}

// ---- клиенты ----------------------------------------------------------------------------------------------------

pub fn r_client_hello(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let cid = s(&c.client, "id").to_string();
    if c.client.is_object() && !c.client.as_object().unwrap().is_empty() {
        if let Some(Value::Object(dev)) = body.get("device") {
            c.app
                .clients
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_device_info(&cid, dev);
        }
    }
    let admin = is_admin_role(c.app.client_role(c.req).as_deref());
    c.ok(
        200,
        json!({"status": "ok", "id": cid, "ip": c.ip(), "is_admin": admin}),
    )
}

pub fn r_client_forget(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let cid = match body.get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(v) => crate::util::py_str(v),
        None => String::new(),
    };
    c.app
        .clients
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map
        .0
        .shift_remove(&cid);
    c.ok(200, json!({"status": "ok"}))
}

// ---- библиотека ролей (data/roles_custom.json) ------------------------------------------------------------------

static ROLES_LOCK: Mutex<()> = Mutex::new(());

fn text_of(v: Option<&Value>, default: &str) -> String {
    if truthy(v) {
        py_strip(&crate::util::py_str(v.unwrap())).to_string()
    } else {
        default.to_string()
    }
}

fn write_roles(path: &std::path::Path, data: &Value) -> Result<(), String> {
    let text = bf_proto::pyjson::to_string_indent(data, 2).map_err(|e| e.to_string())?;
    bf_store::write_atomic(path, text.as_bytes(), false).map_err(|e| e.to_string())
}

pub fn r_role_save(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let role = c.app.client_role(c.req);
    if !is_admin_role(role.as_deref()) {
        return err(403, "Только администратор");
    }
    let role = role.unwrap_or_default();
    let name = text_of(body.get("name"), "");
    let prompt = text_of(body.get("prompt"), "");
    if name.is_empty() || prompt.is_empty() {
        return err(400, "Имя роли и системный промпт обязательны");
    }
    let mut role_id = text_of(body.get("id"), "");
    if role_id.is_empty() {
        let slug: String = name
            .to_lowercase()
            .replace(' ', "_")
            .chars()
            .filter(|c| c.is_ascii_digit() || c.is_ascii_lowercase() || *c == '_')
            .take(24)
            .collect();
        role_id = if slug.is_empty() {
            format!("role_{}", &crate::util::uuid_hex()[..8])
        } else {
            slug
        };
    }
    let tag = crate::util::clip(py_strip(&text_of(body.get("tag"), "ROLE")), 10);
    let avatar = crate::util::clip(py_strip(&text_of(body.get("avatar"), "🧩")), 4);
    let avatar = if avatar.is_empty() {
        "🧩".to_string()
    } else {
        avatar
    };
    let desc = text_of(body.get("description"), "");
    let model = text_of(body.get("model"), "");
    let fallback = text_of(body.get("fallback_model"), "");
    let refs: Vec<String> = match body.get("nodes") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|n| {
                crate::nodes_api::node_ref(&if truthy(Some(n)) {
                    crate::util::py_str(n)
                } else {
                    String::new()
                })
            })
            .collect(),
        Some(Value::String(s)) => s
            .chars()
            .map(|ch| crate::nodes_api::node_ref(&ch.to_string()))
            .collect(),
        _ => vec![],
    };
    let nodes: Vec<String> = refs.into_iter().filter(|r| !r.is_empty()).collect();
    let params = match body.get("params") {
        Some(Value::Object(p)) => Value::Object(p.clone()),
        _ => json!({}),
    };
    let path = c.app.data_dir.join("roles_custom.json");
    let role_obj = json!({"id": role_id, "name": name, "tag": tag, "avatar": avatar, "description": desc, "model": model,
        "fallback_model": fallback, "nodes": nodes, "params": params, "prompt": prompt});
    {
        let _g = ROLES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut data = json!({});
        if path.exists() {
            let parsed = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|b| {
                    let b = b.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&b).to_vec();
                    serde_json::from_slice::<Value>(&b).map_err(|e| e.to_string())
                })
                .and_then(|v| {
                    if v.is_object() {
                        Ok(v)
                    } else {
                        Err("корень не объект".into())
                    }
                });
            match parsed {
                Ok(v) => data = v,
                Err(e) => {
                    println!("[!] roles_custom.json read error: {e}");
                    crate::security::quarantine(&path);
                    return err(
                        500,
                        "roles_custom.json не читается — роль не сохранена, чтобы не стереть остальные. Копия файла отложена рядом (roles_custom.json.unreadable-…); исправьте или удалите файл.",
                    );
                }
            }
        }
        let o = data.as_object_mut().expect("объект проверен");
        o.entry("_about").or_insert(json!(
            "Пользовательские роли для библиотеки «Промпт-роли → Библиотека». Читается хабом при каждом запросе."
        ));
        if !o.get("roles").is_some_and(Value::is_array) {
            o.insert("roles".into(), json!([]));
        }
        let roles = o
            .get_mut("roles")
            .and_then(Value::as_array_mut)
            .expect("список ролей");
        let idx = roles
            .iter()
            .position(|r| r.is_object() && r.get("id") == Some(&json!(role_id)))
            .or_else(|| {
                roles
                    .iter()
                    .position(|r| r.is_object() && r.get("name") == Some(&json!(name)))
            });
        match idx {
            Some(i) => roles[i] = role_obj.clone(),
            None => roles.push(role_obj.clone()),
        }
        if let Err(e) = write_roles(&path, &data) {
            let r = c.app.internal_error(c.req, "OSError", "roles_custom.json");
            println!("[!] roles_custom.json: {e}");
            return Resp::json(500, &r);
        }
    }
    c.app.audit(
        "role_saved",
        c.ip(),
        &format!("role={role_id} name={name}"),
        &role,
    );
    c.ok(
        200,
        json!({"status": "ok", "role": role_obj, "role_library": crate::nodes_api::role_library(c.app)}),
    )
}

pub fn r_role_delete(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let role = c.app.client_role(c.req);
    if !is_admin_role(role.as_deref()) {
        return err(403, "Только администратор");
    }
    let role = role.unwrap_or_default();
    let role_id = text_of(body.get("id"), "");
    let name = text_of(body.get("name"), "");
    if role_id.is_empty() && name.is_empty() {
        return err(400, "id или name обязательны");
    }
    let path = c.app.data_dir.join("roles_custom.json");
    {
        let _g = ROLES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !path.exists() {
            return err(404, "roles_custom.json не найден");
        }
        let parsed = std::fs::read(&path)
            .map_err(|_| "OSError")
            .and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|_| "JSONDecodeError"));
        let mut data = match parsed {
            Ok(v) => v,
            Err(kind) => {
                let r = c.app.internal_error(c.req, kind, "roles_custom.json");
                return Resp::json(500, &r);
            }
        };
        let roles = match data.get("roles") {
            Some(v) if truthy(Some(v)) => v.as_array().cloned().unwrap_or_default(),
            _ => vec![],
        };
        let keep: Vec<Value> = roles
            .iter()
            .filter(|r| {
                r.is_object()
                    && r.get("id") != Some(&json!(role_id))
                    && r.get("name") != Some(&json!(name))
            })
            .cloned()
            .collect();
        if keep.len() == roles.len() {
            return err(404, "Роль не найдена в пользовательских ролях");
        }
        if let Some(o) = data.as_object_mut() {
            o.insert("roles".into(), Value::Array(keep));
        }
        if let Err(e) = write_roles(&path, &data) {
            println!("[!] roles_custom.json: {e}");
            let r = c.app.internal_error(c.req, "OSError", "roles_custom.json");
            return Resp::json(500, &r);
        }
    }
    c.app
        .audit("role_deleted", c.ip(), &format!("role={role_id}"), &role);
    c.ok(
        200,
        json!({"status": "ok", "role_library": crate::nodes_api::role_library(c.app)}),
    )
}
