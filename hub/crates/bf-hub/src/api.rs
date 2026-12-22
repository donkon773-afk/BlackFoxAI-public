//! Обработчики API (hub_parts/19_auth_security.py, 18_post_handlers.py, 17_http.py `do_GET`). Каждый получает
//! [`Ctx`] и тело запроса и отдаёт готовый ответ.

use serde_json::{json, Map, Value};

use crate::app::{is_admin_role, is_super_admin_role, App, STEPUP_S};
use crate::http::{Req, Resp};
use crate::net::is_loopback_str;
use crate::security::{clip_name, py_strip, Security};
use crate::util::{str_or_empty, token_hash, truthy};

pub struct Ctx<'a> {
    pub app: &'a App,
    pub req: &'a Req,
    pub client: Value,
    pub role: String,
    /// Set-Cookie для этого ответа (вход и выход)
    pub cookies: Vec<String>,
}

impl Ctx<'_> {
    pub fn ip(&self) -> &str {
        &self.req.peer
    }

    pub fn ok(&self, code: u16, v: Value) -> Resp {
        Resp::json(code, &v)
    }
}

pub type Handler = fn(&mut Ctx<'_>, &Value) -> Resp;

fn locked_reply(wait: i64) -> Resp {
    Resp::json(
        429,
        &json!({"error": format!("Слишком много неудачных попыток. Повторите через {} мин.", wait / 60 + 1)}),
    )
}

fn auth_text_error(body: &Value) -> Option<Resp> {
    for key in ["name", "client_id"] {
        if let Some(v) = body.get(key) {
            if !v.is_null() && !v.is_string() {
                return Some(Resp::json(400, &json!({"error": format!("{key}: строка")})));
            }
        }
    }
    None
}

fn body_str(body: &Value, k: &str) -> String {
    str_or_empty(body.get(k))
}

/// `account_activity.device_id`.
pub fn device_id(principal: &str, address: &str, label: &str, ua: &str) -> String {
    if principal.is_empty() {
        return String::new();
    }
    let marker = if label.is_empty() {
        format!("{address}|{}", crate::util::clip(ua, 180))
    } else {
        crate::util::clip(label, 80)
    };
    token_hash(&format!("{principal}|{marker}"))[..16].to_string()
}

// ---- вход -------------------------------------------------------------------------------------------------------

pub fn r_auth_status(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let ip = c.ip().to_string();
    let s = c.app.sec_settings();
    let setup = c.app.setup_pending();
    let can_setup = setup && is_loopback_str(&ip);
    if can_setup && !c.app.sec().setup_code_active() {
        c.app
            .issue_setup_code("запрос с машины хаба, прежний код истёк");
    }
    let role = c.app.client_role(c.req);
    let (user_pw, super_pw, dev_pw) = {
        let sec = c.app.sec();
        (
            sec.has_password("user"),
            sec.has_password("super_admin"),
            sec.has_password("dev_admin"),
        )
    };
    c.ok(
        200,
        json!({"enabled": truthy(s.get("enabled")), "needs_setup": setup, "can_setup": can_setup, "authenticated": role.is_some(),
            "role": role, "user_password_set": user_pw, "super_admin_password_set": super_pw, "dev_admin_password_set": dev_pw, "ip": ip,
            "tls": truthy(s.get("tls").and_then(|t| t.get("enabled"))), "login_enforce": c.app.login_enforce_info()}),
    )
}

pub fn r_auth_setup(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let ip = c.ip().to_string();
    if let Some(r) = auth_text_error(body) {
        return r;
    }
    if !c.app.setup_pending() {
        return c.ok(409, json!({"error": "Пароль супер-админа уже задан"}));
    }
    if !is_loopback_str(&ip) {
        c.app.audit("setup_denied", &ip, "", "");
        return c.ok(
            403,
            json!({"error": "Первичная настройка возможна только на машине хаба (localhost)"}),
        );
    }
    let (fails, mins) = c.app.lock_params();
    let app = c.app;
    let denied = app.password_gate("setup", &ip, || {
        let wait = app.sec().locked_for(&ip, "setup");
        if wait > 0 {
            return Some(locked_reply(wait));
        }
        let ok = app.sec().check_setup_code(body.get("code"));
        if !ok {
            let expired = {
                let mut sec = app.sec();
                sec.note_fail(&ip, fails, mins, "setup");
                let expired = !sec.setup_code_active();
                sec.audit("setup_code_failed", &ip, if expired { "истёк" } else { "неверный" }, "");
                expired
            };
            if expired {
                app.issue_setup_code("прежний код истёк");
            }
            let tail = if expired {
                "новый код напечатан в консоли и логе хаба (data/hub.log)"
            } else {
                "он в консоли и логе запуска хаба (data/hub.log), вид BFS-XXXX-XXXX"
            };
            return Some(Resp::json(403, &json!({"error": format!("Код настройки неверный или истёк — {tail}"), "setup_code": true})));
        }
        None
    });
    if let Some(r) = denied {
        return r;
    }
    let legacy = !(truthy(body.get("password")) || truthy(body.get("super_admin_password")))
        && truthy(body.get("admin_password"));
    let pick = ["password", "super_admin_password", "admin_password"]
        .iter()
        .map(|k| body.get(*k))
        .find(|v| truthy(*v))
        .flatten();
    let super_pw = py_strip(&str_or_empty(pick)).to_string();
    let admin_pw = py_strip(&body_str(body, "admin_password")).to_string();
    let user_pw = py_strip(&body_str(body, "user_password")).to_string();
    if super_pw.chars().count() < 8 {
        return c.ok(
            400,
            json!({"error": "Пароль супер-админа (владельца): минимум 8 символов"}),
        );
    }
    if !admin_pw.is_empty() && admin_pw.chars().count() < 8 {
        return c.ok(
            400,
            json!({"error": "Пароль администратора: минимум 8 символов"}),
        );
    }
    if !user_pw.is_empty() && user_pw.chars().count() < 6 {
        return c.ok(
            400,
            json!({"error": "Пароль пользователя: минимум 6 символов"}),
        );
    }
    let recs: Vec<(&str, Value)> = [
        ("super_admin", &super_pw),
        ("admin", &admin_pw),
        ("user", &user_pw),
    ]
    .iter()
    .filter(|(_, p)| !p.is_empty())
    .map(|(w, p)| (*w, crate::security::hash_password(p)))
    .collect();
    {
        let mut sec = c.app.sec();
        for (w, r) in recs {
            if let Err(e) = sec.set_password_record(w, Some(r)) {
                drop(sec);
                return Resp::json(500, &c.app.internal_error(c.req, &e, ""));
            }
        }
        sec.clear_setup_code();
        sec.note_success(&ip, "setup");
    }
    let secret = c.app.sec().ensure_agent_secret();
    if let Err(e) = c
        .app
        .update_settings(&json!({"security": {"enabled": true}}))
    {
        return Resp::json(500, &c.app.internal_error(c.req, &e, ""));
    }
    let detail = format!(
        "super_admin{}{}{}",
        if admin_pw.is_empty() { "" } else { " + admin" },
        if user_pw.is_empty() { "" } else { " + user" },
        if legacy {
            " (прежняя форма admin_password)"
        } else {
            ""
        }
    );
    c.app.audit("setup_complete", &ip, &detail, "");
    let cid = if truthy(body.get("client_id")) {
        body_str(body, "client_id")
    } else {
        c.req.h("X-BF-Client-Id").to_string()
    };
    let name = c
        .client
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let hours = (c.app.session_limits().1 / 3600.0).floor();
    let token = match c.app.sec().create_session(
        "super_admin",
        &ip,
        &name,
        c.req.h("User-Agent"),
        hours,
        &cid,
        "",
        "",
        None,
    ) {
        Ok(t) => t,
        Err(e) => return Resp::json(500, &c.app.internal_error(c.req, &e, "")),
    };
    c.cookies.push(
        c.app
            .session_cookie(c.req, &token, c.app.session_limits().1 as i64),
    );
    let csrf = c
        .app
        .sec()
        .session(&token, false)
        .and_then(|s| s.get("csrf").cloned())
        .unwrap_or("".into());
    c.ok(200, json!({"status": "ok", "token": token, "role": "super_admin", "csrf": csrf, "agent_secret_set": !secret.is_empty()}))
}

/// `legacy_login_on()`.
fn legacy_login_on(app: &App) -> bool {
    let on = app
        .cfg()
        .settings
        .pointer("/security/accounts/legacy_login")
        .cloned();
    on != Some(Value::Bool(false)) || app.sec().super_accounts("") == 0
}

/// `user_check(name, password)`: PBKDF2 всегда (NS4-2), вне замка.
fn user_check(app: &App, name: &Value, password: &str) -> Option<(String, Value)> {
    let found = app.sec().user_find(Some(name));
    let usable = found
        .as_ref()
        .is_some_and(|(_, r)| !truthy(r.get("disabled")) && !truthy(r.get("pending")));
    let rec_pw = found
        .as_ref()
        .and_then(|(_, r)| r.get("pw").cloned())
        .filter(|p| usable && truthy(Some(p)));
    let matched = crate::security::verify_password(
        password,
        Some(
            rec_pw
                .as_ref()
                .unwrap_or(crate::security::dummy_password_record()),
        ),
    );
    if !usable || rec_pw.is_none() || !matched {
        return None;
    }
    let (uid, _) = found?;
    let mut sec = app.sec();
    let out = sec.user_login_mark(&uid, rec_pw.as_ref().unwrap());
    out
}

/// `check_password(password, role)` -> роль | None (PBKDF2 вне замка).
pub fn check_password(app: &App, password: &str, role: Option<&str>) -> Option<String> {
    let pw = app.sec().passwords().clone();
    let order: &[&str] = match role {
        Some("dev_admin") => &["dev_admin"],
        Some("super_admin") => &["super_admin"],
        Some("admin") => &["super_admin", "admin"],
        Some("user") => &["user"],
        _ => &["super_admin", "dev_admin", "admin", "user"],
    };
    order
        .iter()
        .find(|r| crate::security::verify_password(password, pw.get(**r)))
        .map(|r| r.to_string())
}

pub fn r_auth_login(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let ip = c.ip().to_string();
    if let Some(r) = auth_text_error(body) {
        return r;
    }
    let (fails, mins) = c.app.lock_params();
    let want = py_strip(&body_str(body, "role")).to_string();
    if !want.is_empty() && !["admin", "user", "super_admin", "dev_admin"].contains(&want.as_str()) {
        return c.ok(
            400,
            json!({"error": "role: admin|user|super_admin|dev_admin"}),
        );
    }
    let cid_raw = [
        body_str(body, "client_id"),
        c.req.h("X-BF-Client-Id").to_string(),
        str_or_empty(c.client.get("id")),
    ]
    .into_iter()
    .find(|x| !x.is_empty())
    .unwrap_or_default();
    let mut cid = py_strip(&cid_raw).to_string();
    let password = body_str(body, "password");
    let app = c.app;
    let name_v = body.get("name").cloned().unwrap_or(Value::Null);
    let result = app.password_gate("login", &ip, || {
        let wait = app.sec().locked_for(&ip, "login");
        if wait > 0 {
            let d = format!("{}locked", if want.is_empty() { String::new() } else { format!("role={want} ") });
            app.audit("login_failed", &ip, &d, "");
            return Err(locked_reply(wait));
        }
        let acct = if name_v.is_string() { user_check(app, &name_v, &password) } else { None };
        let mut uid = String::new();
        let role = if let Some((u, rec)) = &acct {
            uid = u.clone();
            cid = str_or_empty(rec.get("owner_cid"));
            rec.get("role").and_then(Value::as_str).map(String::from)
        } else if app.sec().user_find(Some(&name_v)).is_some() || app.sec().owner_cid_taken(&cid) || !legacy_login_on(app) {
            None
        } else {
            check_password(app, &password, if want.is_empty() { None } else { Some(want.as_str()) })
        };
        let Some(role) = role else {
            let locked = app.sec().note_fail(&ip, fails, mins, "login");
            let d = format!("{}{}", if want.is_empty() { String::new() } else { format!("role={want} ") }, if locked { "lockout" } else { "" });
            app.audit("login_failed", &ip, &d, "");
            let mut msg = match want.as_str() {
                "admin" => "Неверный пароль администратора",
                "super_admin" => "Неверный пароль супер-админа",
                "user" => "Неверный пароль пользователя",
                _ => "Неверный пароль",
            }
            .to_string();
            if want == "user" && !app.sec().has_password("user") {
                msg = "Пароль пользователя не задан — вход только как администратор".into();
            }
            if want == "super_admin" && !app.sec().has_password("super_admin") {
                msg = "Пароль супер-админа ещё не задан — первичная настройка на машине хаба (код BFS-… в консоли запуска)".into();
            }
            let named = name_v.as_str().is_some_and(|n| !py_strip(n).is_empty());
            if !legacy_login_on(app) {
                msg = if named { "Неверное имя или пароль" } else { "Вход — по имени и паролю своей учётной записи" }.into();
            } else if named && want.is_empty() {
                msg = "Неверное имя или пароль".into();
            }
            return Err(Resp::json(401, &json!({"error": msg})));
        };
        Ok((role, uid, acct))
    });
    let (role, uid, acct) = match result {
        Ok(x) => x,
        Err(r) => return r,
    };
    {
        let sec = c.app.sec();
        let banned = sec.is_banned(&cid, None)
            || (!is_super_admin_role(Some(&role)) && sec.is_banned("", Some(&ip)));
        drop(sec);
        if banned {
            c.app.audit(
                "login_banned",
                &ip,
                if cid.is_empty() {
                    "по адресу устройства"
                } else {
                    &cid
                },
                "",
            );
            return c.ok(
                403,
                json!({"error": "Доступ к хабу закрыт администратором", "banned": true}),
            );
        }
    }
    if role == "super_admin" || role == "dev_admin" {
        c.app.sec().note_success(&ip, "login");
    }
    let name = match &acct {
        Some((_, rec)) => {
            if truthy(rec.get("alias")) {
                str_or_empty(rec.get("alias"))
            } else {
                str_or_empty(rec.get("name"))
            }
        }
        None => clip_name(body.get("name")),
    };
    let sess_name = if name.is_empty() {
        str_or_empty(c.client.get("name"))
    } else {
        name.clone()
    };
    let ua = c.req.h("User-Agent").to_string();
    let principal = if uid.is_empty() {
        format!("legacy:{role}")
    } else {
        uid.clone()
    };
    let dev = device_id(&principal, &ip, &cid_raw_label(&cid_raw, &acct), &ua);
    let hours = (c.app.session_limits().1 / 3600.0).floor();
    let cred = acct.as_ref().and_then(|(_, r)| r.get("pw").cloned());
    let token = match c.app.sec().create_session(
        &role,
        &ip,
        &sess_name,
        &ua,
        hours,
        &cid,
        &uid,
        &dev,
        cred.as_ref(),
    ) {
        Ok(t) => t,
        Err(e) => return Resp::json(500, &c.app.internal_error(c.req, &e, "")),
    };
    if token.is_empty() {
        return c.ok(
            401,
            json!({"error": "Учётная запись изменилась. Войдите ещё раз."}),
        );
    }
    c.cookies.push(
        c.app
            .session_cookie(c.req, &token, c.app.session_limits().1 as i64),
    );
    let csrf = c
        .app
        .sec()
        .session(&token, false)
        .and_then(|s| s.get("csrf").cloned())
        .unwrap_or("".into());
    c.app.audit(
        "login_ok",
        &ip,
        &format!(
            "{name}{}",
            if uid.is_empty() {
                ""
            } else {
                " [учётная запись]"
            }
        ),
        &role,
    );
    c.ok(200, json!({"status": "ok", "token": token, "role": role, "csrf": csrf, "account": !uid.is_empty(), "name": if uid.is_empty() { String::new() } else { name }}))
}

/// Метка устройства при входе: присланный клиентом идентификатор (до замены владельцем учётки).
fn cid_raw_label(cid_raw: &str, _acct: &Option<(String, Value)>) -> String {
    py_strip(cid_raw).to_string()
}

pub(crate) fn stepup_password_ok(c: &Ctx<'_>, password: &str) -> bool {
    let sess = c.app.request_session(c.req, false).unwrap_or(json!({}));
    let uid = str_or_empty(sess.get("user_id"));
    if !uid.is_empty() {
        let rec = c.app.sec().user_get(&uid).unwrap_or(json!({}));
        return truthy(Some(&rec))
            && !truthy(rec.get("pending"))
            && !truthy(rec.get("disabled"))
            && crate::security::verify_password(
                password,
                Some(rec.get("pw").unwrap_or(&json!({}))),
            );
    }
    let role = sess
        .get("role")
        .and_then(Value::as_str)
        .filter(|r| !r.is_empty())
        .unwrap_or("super_admin")
        .to_string();
    is_super_admin_role(Some(&role))
        && check_password(c.app, password, Some(&role)).as_deref() == Some(role.as_str())
}

pub fn r_auth_stepup(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let ip = c.ip().to_string();
    let (tok, _) = App::session_token(c.req);
    let has_sess = !tok.is_empty() && c.app.sec().session(&tok, false).is_some();
    if !c.app.login_enabled() && !has_sess {
        return c.ok(200, json!({"status": "ok", "stepup": false, "note": "вход выключен — повторный пароль не нужен"}));
    }
    if !is_super_admin_role(c.app.client_role(c.req).as_deref()) {
        return c.ok(
            403,
            json!({"error": "Повторный пароль подтверждает опасные действия супер-админа"}),
        );
    }
    let (fails, mins) = c.app.lock_params();
    let password = body_str(body, "password");
    let denied = c.app.password_gate("stepup", &ip, || {
        let wait = c.app.sec().locked_for(&ip, "stepup");
        if wait > 0 {
            c.app.audit("stepup_failed", &ip, "locked", "super_admin");
            return Some(locked_reply(wait));
        }
        if !stepup_password_ok(c, &password) {
            let locked = c.app.sec().note_fail(&ip, fails, mins, "stepup");
            c.app.audit(
                "stepup_failed",
                &ip,
                if locked { "lockout" } else { "" },
                "super_admin",
            );
            return Some(Resp::json(
                403,
                &json!({"error": "Неверный пароль супер-админа"}),
            ));
        }
        None
    });
    if let Some(r) = denied {
        return r;
    }
    {
        let mut sec = c.app.sec();
        sec.note_success(&ip, "stepup");
        sec.set_stepup(&tok, STEPUP_S);
        sec.audit("stepup_ok", &ip, &format!("{STEPUP_S} с"), "super_admin");
    }
    let mut out = json!({"status": "ok", "stepup": true, "expires_in_s": STEPUP_S});
    if let Value::Object(m) = c.app.stepup_status(c.req) {
        for (k, v) in m {
            out[k] = v;
        }
    }
    c.ok(200, out)
}

pub fn r_auth_logout(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let (tok, _) = App::session_token(c.req);
    if c.app.sec().revoke(&tok) {
        c.app.audit("logout", c.ip(), "", "");
    }
    c.cookies.push(c.app.clear_cookie(c.req));
    c.ok(200, json!({"status": "ok"}))
}

pub fn r_auth_password(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let which = body
        .get("which")
        .and_then(Value::as_str)
        .unwrap_or(if body.get("which").is_some() {
            "?"
        } else {
            "user"
        })
        .to_string();
    if !["admin", "user", "super_admin", "dev_admin"].contains(&which.as_str()) {
        return c.ok(
            400,
            json!({"error": "which must be admin|user|super_admin|dev_admin"}),
        );
    }
    let role = c.app.client_role(c.req);
    if which == "dev_admin"
        && role.as_deref() != Some("dev_admin")
        && c.app.sec().has_password("dev_admin")
    {
        return c.ok(
            403,
            json!({"error": "Действующий пароль DevAdmin меняет DevAdmin"}),
        );
    }
    let new = py_strip(&body_str(body, "new_password")).to_string();
    let min_len = if which == "user" { 6 } else { 8 };
    if !new.is_empty() && new.chars().count() < min_len {
        return c.ok(
            400,
            json!({"error": format!("Минимальная длина: {min_len} символов")}),
        );
    }
    if which == "admin" && new.is_empty() {
        return c.ok(400, json!({"error": "Пароль администратора нельзя убрать"}));
    }
    if which == "super_admin" && new.is_empty() {
        return c.ok(
            400,
            json!({"error": "Пароль супер-админа нельзя убрать — только сменить"}),
        );
    }
    if role.as_deref() != Some("dev_admin") {
        let ip = c.ip().to_string();
        let (fails, mins) = c.app.lock_params();
        let current = body_str(body, "current_password");
        let denied = c.app.password_gate("stepup", &ip, || {
            let wait = c.app.sec().locked_for(&ip, "stepup");
            if wait > 0 {
                c.app
                    .audit("password_change_failed", &ip, "locked", "super_admin");
                return Some(locked_reply(wait));
            }
            if check_password(c.app, &current, None).as_deref() != Some("super_admin") {
                let locked = c.app.sec().note_fail(&ip, fails, mins, "stepup");
                c.app.audit(
                    "password_change_failed",
                    &ip,
                    if locked { "lockout" } else { "" },
                    "super_admin",
                );
                return Some(Resp::json(
                    403,
                    &json!({"error": "Нужен текущий пароль супер-админа"}),
                ));
            }
            None
        });
        if let Some(r) = denied {
            return r;
        }
        c.app.sec().note_success(&ip, "stepup");
    }
    let rec = if new.is_empty() {
        None
    } else {
        Some(crate::security::hash_password(&new))
    };
    if let Err(e) = c.app.sec().set_password_record(&which, rec) {
        return Resp::json(500, &c.app.internal_error(c.req, &e, ""));
    }
    c.app
        .audit("password_changed", c.ip(), &which, "super_admin");
    c.ok(
        200,
        json!({"status": "ok", "which": which, "set": !new.is_empty()}),
    )
}

pub fn r_auth_sessions(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let (tok, _) = App::session_token(c.req);
    let list: Vec<Value> = c
        .app
        .sec()
        .sessions_list()
        .into_iter()
        .map(|mut s| {
            s.as_object_mut().map(|m| m.remove("key"));
            s
        })
        .collect();
    c.ok(200, json!({"sessions": list, "current": if tok.is_empty() { String::new() } else { token_hash(&tok)[..8].to_string() }}))
}

pub fn r_auth_revoke(c: &mut Ctx<'_>, body: &Value) -> Resp {
    if truthy(body.get("all")) {
        let (tok, _) = App::session_token(c.req);
        c.app.sec().revoke_all(if truthy(body.get("keep_me")) {
            Some(&tok)
        } else {
            None
        });
        c.app
            .audit("sessions_revoked_all", c.ip(), "", "super_admin");
        return c.ok(200, json!({"status": "ok"}));
    }
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let key = if truthy(Some(&id)) {
        c.app
            .sec()
            .sessions_list()
            .into_iter()
            .find(|s| s.get("id") == Some(&id))
            .and_then(|s| s.get("key").and_then(Value::as_str).map(String::from))
    } else {
        None
    };
    let ok = key.map(|k| c.app.sec().revoke_key(&k)).unwrap_or(false);
    c.app.audit(
        "session_revoked",
        c.ip(),
        &crate::util::clip(&str_or_empty(body.get("id")), 8),
        "super_admin",
    );
    c.ok(200, json!({"status": if ok { "ok" } else { "not_found" }}))
}

pub fn r_security_enforce_login(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    if c.app.setup_pending() {
        return c.ok(409, json!({"error": "Сначала задайте пароль супер-админа (первичная настройка на машине хаба)"}));
    }
    if let Err(e) = c
        .app
        .update_settings(&json!({"security": {"enabled": true}}))
    {
        return Resp::json(500, &c.app.internal_error(c.req, &e, ""));
    }
    c.app.audit(
        "login_enforced",
        c.ip(),
        "кнопка «Включить вход сейчас»",
        "super_admin",
    );
    let has = c.app.request_session(c.req, false).is_some();
    c.ok(
        200,
        json!({"status": "ok", "enabled": true, "login_required": !has}),
    )
}

// ---- настройки --------------------------------------------------------------------------------------------------

const DEDICATED_SECTIONS: [&str; 4] = ["security", "synapse", "devai_templates", "mcp"];
/// ConfigStore.PROTECTED_SECTIONS; «budget» добавляет 31_toolbox.py (режим «Игра» меняет только супер-админ).
pub const PROTECTED_SECTIONS: [&str; 15] = [
    "security",
    "synapse",
    "devai_templates",
    "mcp",
    "sky",
    "admin",
    "connection",
    "telemetry",
    "tools",
    "memory",
    "hub_context",
    "runtime",
    "chat_limits",
    "memory_control",
    "budget",
];
const SECURITY_SETTINGS_KEYS: [&str; 14] = [
    "enabled",
    "restrict_network",
    "allow_cidrs",
    "bind",
    "session_hours",
    "lockout_fails",
    "lockout_minutes",
    "sign_agents",
    "web",
    "notify",
    "network",
    "audit",
    "node_auth",
    "accounts",
];

/// `redact_settings(settings, role)`.
pub fn redact_settings(app: &App, settings: &Value, role: &str) -> Value {
    let mut out = settings.clone();
    let admin = is_admin_role(Some(role));
    let o = out.as_object_mut().unwrap();
    if !admin {
        if let Some(tel) = o.get_mut("telemetry").and_then(Value::as_object_mut) {
            if truthy(tel.get("agent_token")) {
                tel.insert("agent_token".into(), "***".into());
            }
        }
        o.remove("admin");
        o.remove("runtime");
        if let Some(s) = o.get_mut("security").and_then(Value::as_object_mut) {
            s.remove("allow_cidrs");
            if let Some(Value::Object(ks)) = s.get("killswitch") {
                let active = truthy(ks.get("active"));
                s.insert("killswitch".into(), json!({"active": active}));
            }
        }
        let sk = o.get("sky").cloned().unwrap_or(json!({}));
        o.insert("sky".into(), json!({"enabled": sk.get("enabled"), "who": sk.get("who"), "trigger": sk.get("trigger")}));
        for k in ["synapse", "mcp", "devai_templates", "tools"] {
            o.remove(k);
        }
    } else if let Some(tel) = o.get_mut("telemetry").and_then(Value::as_object_mut) {
        if truthy(tel.get("agent_token")) {
            tel.insert("agent_token".into(), "***".into());
        }
    }
    let (secret, admin_pw, user_pw) = {
        let sec = app.sec();
        (
            !sec.agent_secret().is_empty(),
            sec.has_password("admin"),
            sec.has_password("user"),
        )
    };
    let sc = o
        .entry("security")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap();
    sc.insert("agent_secret_set".into(), secret.into());
    sc.insert("admin_password_set".into(), admin_pw.into());
    sc.insert("user_password_set".into(), user_pw.into());
    out
}

fn is_int(v: &Value) -> bool {
    crate::util::as_int(Some(v)).is_some()
}

pub fn security_patch_error(app: &App, patch: &Map<String, Value>) -> String {
    let extra: Vec<&String> = patch
        .keys()
        .filter(|k| !SECURITY_SETTINGS_KEYS.contains(&k.as_str()))
        .collect();
    if !extra.is_empty() {
        if extra.iter().any(|k| *k == "killswitch") {
            return "security.killswitch через /api/settings только читается — /api/security/halt и /api/security/resume".into();
        }
        return format!(
            "security: через /api/settings меняются только {}; остальное — разделом «Безопасность»",
            SECURITY_SETTINGS_KEYS.join(", ")
        );
    }
    if patch
        .get("enabled")
        .is_some_and(|v| v != &Value::Bool(true))
    {
        return "Вход по паролю выключить нельзя (ADR Bastion L6). Забыли пароль — bf-hub.exe --reset-auth на машине хаба".into();
    }
    if truthy(patch.get("enabled")) && app.setup_pending() {
        return "Сначала задайте пароль супер-админа (первичная настройка)".into();
    }
    if let Some(b) = patch.get("bind") {
        if !b.is_null()
            && !["0.0.0.0", "tailscale", "127.0.0.1"].contains(&b.as_str().unwrap_or("?"))
        {
            return "bind: 0.0.0.0 | tailscale | 127.0.0.1".into();
        }
    }
    if let Some(c) = patch.get("allow_cidrs") {
        let ok = c.as_array().is_some_and(|a| {
            a.iter()
                .all(|x| !crate::net::parse_cidrs(std::slice::from_ref(x)).is_empty())
        });
        if !ok {
            return "allow_cidrs: список сетей".into();
        }
    }
    for (k, lo, hi) in [
        ("session_hours", 1, 720),
        ("lockout_fails", 3, 20),
        ("lockout_minutes", 1, 1440),
    ] {
        if let Some(v) = patch.get(k) {
            if !is_int(v) || !(lo..=hi).contains(&v.as_i64().unwrap_or(-1)) {
                return format!("{k}: целое от {lo} до {hi}");
            }
        }
    }
    if let Some(web) = patch.get("web").filter(|w| !w.is_null()) {
        let list_keys = [
            "allowed_hosts",
            "allowed_origins",
            "csp_extra_connect",
            "frame_ancestors",
        ];
        // login_enforce_at ставит сам хаб (§6.1), через настройки не меняется (как в Python)
        let session_keys = ["session_idle_h", "session_max_h"];
        let Some(w) = web.as_object() else {
            return format!(
                "security.web: {}, csp_script_enforce",
                list_keys
                    .iter()
                    .chain(session_keys.iter())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        };
        if w.keys().any(|k| {
            !list_keys.contains(&k.as_str())
                && !session_keys.contains(&k.as_str())
                && k != "csp_script_enforce"
        }) {
            return format!(
                "security.web: {}, csp_script_enforce",
                list_keys
                    .iter()
                    .chain(session_keys.iter())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        if w.get("csp_script_enforce").is_some_and(|v| !v.is_boolean()) {
            return "security.web.csp_script_enforce: true | false".into();
        }
        let mut w = w.clone();
        if w.get("allowed_hosts").and_then(Value::as_str) == Some("auto") {
            w.remove("allowed_hosts");
        }
        for k in ["session_idle_h", "session_max_h"] {
            if let Some(v) = w.get(k) {
                if !is_int(v) || !(1..=720).contains(&v.as_i64().unwrap_or(0)) {
                    return format!("security.web.{k}: целое от 1 до 720");
                }
            }
        }
        let cur = app.sec_settings();
        let cur_web = crate::util::obj(cur.get("web"));
        let pick = |k: &str, d: i64| {
            w.get(k)
                .or_else(|| cur_web.get(k))
                .and_then(|v| crate::util::as_int(Some(v)))
                .or(Some(d))
                .filter(|_| true)
        };
        if (w.contains_key("session_idle_h") || w.contains_key("session_max_h"))
            && pick("session_idle_h", 12) > pick("session_max_h", 168)
        {
            return "security.web: session_idle_h не больше session_max_h".into();
        }
        for k in list_keys {
            if let Some(v) = w.get(k) {
                if v.as_array().is_none_or(|a| a.len() > 20) {
                    return "security.web: списки до 20 значений".into();
                }
            }
        }
        // источники CSP, Origin и имена — те же правила, что у Python (CSP_SOURCE_RE, ORIGIN_RE)
        let srcs = |k: &str| {
            w.get(k)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let csp_ok = |x: &Value| {
            x.as_str().is_some_and(|s| {
                let h = crate::http::security_headers("/", &{
                    let mut m = Map::new();
                    m.insert("web".into(), json!({"frame_ancestors": [s]}));
                    m
                });
                h[0].1.contains(&format!("frame-ancestors {s};"))
            })
        };
        if ["csp_extra_connect", "frame_ancestors"]
            .iter()
            .any(|k| srcs(k).iter().any(|x| !csp_ok(x)))
        {
            return "csp_extra_connect, frame_ancestors: источники вида https://host[:port] или 'self'".into();
        }
        if srcs("allowed_origins")
            .iter()
            .any(|o| !o.as_str().is_some_and(origin_ok))
        {
            return "allowed_origins: адреса вида https://host[:port] без пути".into();
        }
        if srcs("allowed_hosts").iter().any(|x| {
            !x.as_str().is_some_and(|s| {
                (1..=200).contains(&s.chars().count())
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
            })
        }) {
            return "allowed_hosts: имена хостов".into();
        }
    }
    if let Some(n) = patch.get("notify").filter(|v| !v.is_null()) {
        if !n
            .as_object()
            .is_some_and(|m| m.iter().all(|(k, v)| k == "danger_toast" && v.is_boolean()))
        {
            return "security.notify: {danger_toast: true|false}".into();
        }
    }
    if let Some(n) = patch.get("audit").filter(|v| !v.is_null()) {
        if !n
            .as_object()
            .is_some_and(|m| m.iter().all(|(k, v)| k == "chat_text" && v.is_boolean()))
        {
            return "security.audit: {chat_text: true|false}".into();
        }
    }
    if let Some(acc) = patch.get("accounts") {
        let ok = acc
            .as_object()
            .is_some_and(|m| m.len() == 1 && m.get("legacy_login").is_some_and(Value::is_boolean));
        if !ok {
            return "security.accounts: {legacy_login: true | false}".into();
        }
        if acc["legacy_login"] == Value::Bool(false) && app.sec().super_accounts("") == 0 {
            return "security.accounts.legacy_login=false: сначала заведите учётную запись супер-админа".into();
        }
    }
    if let Some(na) = patch.get("node_auth") {
        let shape = na.as_object().is_some_and(|m| {
            !m.is_empty()
                && m.keys().all(|k| k == "mode" || k == "rotate_days")
                && m.get("mode")
                    .is_none_or(|v| matches!(v.as_str(), Some("legacy" | "dual" | "v2_only")))
        });
        if !shape {
            return "security.node_auth: {mode: legacy | dual | v2_only, rotate_days: 0…3650}"
                .into();
        }
        if let Some(r) = na.get("rotate_days") {
            if !(r.is_i64() || r.is_u64()) || !r.as_i64().is_some_and(|d| (0..=3650).contains(&d)) {
                return "security.node_auth.rotate_days: целое от 0 (не менять) до 3650".into();
            }
        }
        if na.get("mode").and_then(Value::as_str) == Some("v2_only") {
            let (nodes, settings) = {
                let c = app.cfg();
                (c.nodes.clone(), c.settings.clone())
            };
            let mut missing: Vec<String> = nodes
                .iter()
                .filter(|(k, cfg)| {
                    cfg.get("enabled").is_none_or(|v| truthy(Some(v)))
                        && crate::nodes::resolve_telemetry(cfg, &settings)
                            .get("type")
                            .and_then(Value::as_str)
                            == Some("agent")
                        && crate::outbound::identity_active(app, k).is_none()
                })
                .map(|(k, _)| k.clone())
                .collect();
            missing.sort();
            if !missing.is_empty() {
                return format!(
                    "security.node_auth.mode=v2_only: у узлов нет личности v2 — {}",
                    missing.join(", ")
                );
            }
        }
    }
    String::new()
}

fn origin_ok(o: &str) -> bool {
    let rest = o
        .strip_prefix("https://")
        .or_else(|| o.strip_prefix("http://"));
    rest.is_some_and(|r| {
        !r.is_empty()
            && r.len() <= 200
            && r.chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-[]:".contains(c))
    })
}

pub fn r_settings(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let mut body = body.as_object().cloned().unwrap_or_default();
    let role = c.app.client_role(c.req).unwrap_or_default();
    let protected: Vec<String> = body
        .keys()
        .filter(|k| PROTECTED_SECTIONS.contains(&k.as_str()))
        .cloned()
        .collect();
    if !protected.is_empty() && !is_super_admin_role(Some(&role)) {
        c.app.audit(
            "denied_protected_settings",
            c.ip(),
            &protected.join(", "),
            &role,
        );
        return c.ok(
            403,
            json!({"error": format!("Разделы {} меняет только супер-админ", protected.join(", "))}),
        );
    }
    if body.contains_key("runtime") {
        return c.ok(
            400,
            json!({"error": "Профили загрузчика меняются через /api/models/runtime"}),
        );
    }
    for k in DEDICATED_SECTIONS.iter().filter(|k| **k != "security") {
        body.remove(*k);
    }
    if let Some(s) = body.get("security") {
        let Some(sm) = s.as_object() else {
            return c.ok(400, json!({"error": "security: объект"}));
        };
        let why = security_patch_error(c.app, sm);
        if !why.is_empty() {
            return c.ok(
                if why.contains("killswitch") { 403 } else { 400 },
                json!({"error": why}),
            );
        }
        if let Some(r) = c.app.require_super(c.req, true, "раздел security") {
            return r;
        }
    }
    let mut sky_changes = vec![];
    if let Some(sb) = body.get("sky").filter(|v| v.is_object()) {
        let cur = crate::sky::settings(c.app);
        sky_changes = crate::sky::sensitive_changes(sb, &cur);
        if !sky_changes.is_empty() {
            if let Some(r) = c
                .app
                .require_super(c.req, true, "адрес или команда облачного агента")
            {
                return r;
            }
        }
    }
    if let Some(Value::Object(a)) = body.get_mut("admin") {
        a.remove("nl_whitelist");
    }
    let previous = c
        .app
        .cfg()
        .settings
        .pointer("/tools/gui_approve")
        .cloned()
        .unwrap_or("auto".into());
    if let Err(e) = c.app.update_settings(&Value::Object(body.clone())) {
        return c.ok(400, json!({"error": e}));
    }
    let current = c
        .app
        .cfg()
        .settings
        .pointer("/tools/gui_approve")
        .cloned()
        .unwrap_or("auto".into());
    let (_, who) = c.app.request_identity(c.req, Some(&c.client));
    if current != previous {
        c.app.audit(
            "dev_gui_policy",
            c.ip(),
            &format!(
                "GUI: {} → {}",
                crate::util::py_str(&previous),
                crate::util::py_str(&current)
            ),
            &who,
        );
    }
    if let Some(s) = body.get("security") {
        c.app.audit(
            "security_settings",
            c.ip(),
            &crate::util::clip(&crate::util::dumps(s), 300),
            &role,
        );
    }
    if !sky_changes.is_empty() {
        let w = if who.is_empty() { &role } else { &who };
        c.app.audit(
            "sky_upstream_changed",
            c.ip(),
            &crate::util::clip(&sky_changes.join(", "), 300),
            w,
        );
    }
    let settings = c.app.settings();
    c.ok(200, json!({"status": "ok", "settings": redact_settings(c.app, &settings, if role.is_empty() { "admin" } else { &role })}))
}

// ---- состояние ---------------------------------------------------------------------------------------------------

/// `_you(client, role)`.
pub fn you(c: &Ctx<'_>) -> Value {
    let role = if c.role.is_empty() || c.role == "anon" {
        c.app.client_role(c.req).unwrap_or_else(|| "user".into())
    } else {
        c.role.clone()
    };
    let (uid, uname) = c.app.request_identity(c.req, Some(&c.client));
    let sess = c.app.request_session(c.req, false);
    let has_sess = sess.is_some();
    let account = sess.as_ref().is_some_and(|s| truthy(s.get("user_id")));
    let auth_enabled = c.app.login_enabled() || has_sess;
    let mut out = json!({"ip": c.ip(), "role": role, "is_admin": is_admin_role(Some(&role)), "is_super_admin": is_super_admin_role(Some(&role)),
        "account": account, "can_claim": has_sess && !account && crate::security::USER_ROLES.contains(&role.as_str()),
        "id": if uid.is_empty() { str_or_empty(c.client.get("id")) } else { uid },
        "name": if uname.is_empty() { str_or_empty(c.client.get("name")) } else { uname },
        "auth_enabled": auth_enabled});
    if let Some(s) = &sess {
        out["features"] = json!(c.app.account_features(c.req));
        out["csrf"] = s.get("csrf").cloned().unwrap_or("".into());
    }
    if auth_enabled && is_super_admin_role(Some(&role)) {
        if let Value::Object(m) = c.app.stepup_status(c.req) {
            for (k, v) in m {
                out[k] = v;
            }
        }
    }
    out
}

pub fn killswitch(settings: &Value) -> Value {
    match settings.pointer("/security/killswitch") {
        Some(v @ Value::Object(_)) => v.clone(),
        _ => json!({"active": false}),
    }
}

pub fn get_state(c: &mut Ctx<'_>) -> Resp {
    let role = c.role.clone();
    let admin = is_admin_role(Some(&role));
    let (user_id, _) = c.app.request_identity(c.req, Some(&c.client));
    let (nodes, settings) = {
        let cfg = c.app.cfg();
        (cfg.nodes.clone(), cfg.settings.clone())
    };
    let threads = crate::threads::page(c.app, &role, &user_id);
    let mut out = json!({"nodes": crate::nodes::nodes_public(&nodes, &settings)});
    if let Value::Object(t) = threads {
        for (k, v) in t {
            out[k] = v;
        }
    }
    let active: Vec<Value> = c
        .app
        .runner
        .active_info()
        .into_iter()
        .filter(|a| {
            let t = a
                .get("thread_id")
                .and_then(Value::as_str)
                .and_then(|t| c.app.threads.get(t));
            crate::threads::can_view(t.as_ref(), &role, &user_id)
        })
        .collect();
    out["is_busy"] = json!(!active.is_empty());
    out["active_task_info"] = active.first().cloned().unwrap_or(Value::Null);
    out["active"] = json!(active);
    out["tasks"] = if admin {
        json!(c.app.runner.legacy_tasks())
    } else {
        json!([])
    };
    out["tunnel_host"] = settings
        .pointer("/connection/tunnel_host")
        .cloned()
        .unwrap_or(Value::Null);
    out["port"] = settings
        .pointer("/connection/port")
        .cloned()
        .unwrap_or(Value::Null);
    out["settings"] = redact_settings(c.app, &settings, &role);
    out["you"] = you(c);
    out["server_time"] = crate::util::now_iso().into();
    out["sky"] = crate::sky::public(c.app, Some(&role));
    out["login_enforce"] = c.app.login_enforce_info();
    out["legion_enabled"] = json!(admin);
    if admin {
        // чаты отвечают 200, а на диск не попадают: администратор должен это видеть
        let e = c
            .app
            .threads
            .save_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !e.is_empty() {
            out["threads_save_error"] = json!(e);
        }
    }
    let ks = killswitch(&settings);
    let active = truthy(ks.get("active"));
    out["killswitch"] = if admin {
        let mut m = Map::new();
        for k in ["active", "since", "reason", "by"] {
            m.insert(k.into(), ks.get(k).cloned().unwrap_or("".into()));
        }
        m.insert("active".into(), active.into());
        Value::Object(m)
    } else {
        json!({"active": active})
    };
    if is_super_admin_role(Some(&role)) && truthy(settings.pointer("/security/notify/danger_toast"))
    {
        let raw = c
            .req
            .q("danger_after")
            .into_iter()
            .next()
            .unwrap_or_default();
        let after = (!raw.is_empty() && raw.len() <= 12 && raw.bytes().all(|b| b.is_ascii_digit()))
            .then(|| raw.parse::<u64>().ok())
            .flatten();
        out["danger"] = crate::exec::danger_feed_after(after);
    }
    c.ok(200, out)
}

pub fn get_clients(c: &mut Ctx<'_>) -> Resp {
    let mut list = c.app.clients.lock().unwrap().list();
    if !is_super_admin_role(Some(&c.role)) {
        let me = c.client.get("id").cloned();
        for item in list.iter_mut() {
            if item.get("id") != me.as_ref() {
                if let Some(m) = item.as_object_mut() {
                    m.remove("id");
                    m.remove("last_path");
                }
            }
        }
    }
    let y = you(c);
    c.ok(200, json!({"clients": list, "you": y}))
}

pub fn get_settings(c: &mut Ctx<'_>) -> Resp {
    let settings = c.app.settings();
    let defaults = c.app.cfg().defaults().clone();
    c.ok(200, json!({"settings": redact_settings(c.app, &settings, &c.role), "defaults": defaults, "builtin_skills": crate::nodes_api::builtin_skills(), "role_library": crate::nodes_api::role_library(c.app)}))
}

pub fn get_skills(c: &mut Ctx<'_>) -> Resp {
    let skills: Vec<Value> = c
        .app
        .cfg()
        .settings
        .get("skills")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| !truthy(s.get("hidden")))
        .collect();
    c.ok(200, json!({"skills": skills}))
}

/// Ключ сессии -> её запись, для `Security` вне модуля.
pub fn _unused(_: &Security) {}
