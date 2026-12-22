//! Разбор запроса по методам (hub_parts/17_http.py `do_GET`, `do_POST`, …) и общие заголовки ответа (`end_headers`).

use serde_json::{json, Value};

use crate::api::{self, Ctx, Handler};
use crate::app::{is_admin_role, App, MCP_ENDPOINT};
use crate::http::{send_error, BodyError, Req, Resp};
use crate::routes::R_STEPUP;

/// Маршрут из таблицы есть, а обработчик ещё не перенесён в Rust: честный ответ вместо тихой подмены.
fn not_ported(path: &str) -> Resp {
    Resp::json(
        501,
        &json!({"error": "not_ported", "message": format!("{path}: этот раздел ещё не перенесён в Rust-хаб (docs/MIGRATION_PLAN.md, раздел 0)")}),
    )
}

fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/auth/status" => api::r_auth_status,
        "/api/auth/setup" => api::r_auth_setup,
        "/api/auth/login" => api::r_auth_login,
        "/api/auth/stepup" => api::r_auth_stepup,
        "/api/auth/logout" => api::r_auth_logout,
        "/api/auth/password" => api::r_auth_password,
        "/api/auth/sessions" => api::r_auth_sessions,
        "/api/auth/revoke" => api::r_auth_revoke,
        "/api/security/enforce_login" => api::r_security_enforce_login,
        "/api/settings" => api::r_settings,
        _ => return crate::extra::post_handler(path),
    })
}

fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    Some(match path {
        "/api/state" => api::get_state,
        "/api/clients" => api::get_clients,
        "/api/settings" => api::get_settings,
        "/api/skills" => api::get_skills,
        _ => return crate::extra::get_handler(path),
    })
}

/// `_no_route`: отказ по умолчанию.
fn no_route(method: &str, path: &str) -> Resp {
    let r = if path == "/lab" || path.starts_with("/lab/") {
        Resp::json(405, &json!({"error": "только GET для страниц лаборатории"}))
    } else if method == "PUT" || method == "DELETE" {
        send_error(501, Some("Unsupported method"))
    } else if path.starts_with("/api/") || method == "POST" {
        Resp::json(404, &json!({"error": "Not found"}))
    } else {
        send_error(404, Some("File not found"))
    };
    if method != "GET" {
        r.closing()
    } else {
        r
    }
}

/// `_origin_ok`: Origin изменяющего запроса совпадает с Host или есть в allowed_origins.
pub(crate) fn origin_ok(app: &App, req: &Req) -> bool {
    let origin = req.h("Origin").trim();
    if origin.is_empty() {
        return true;
    }
    let allowed = app
        .cfg()
        .settings
        .pointer("/security/web/allowed_origins")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if allowed.iter().any(|a| a.as_str() == Some(origin)) {
        return true;
    }
    if origin == "null" {
        return false;
    }
    let (scheme, rest) = match origin.split_once("://") {
        Some(x) => x,
        None => return false,
    };
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !netloc.is_empty()
        && netloc.to_lowercase() == req.h("Host").trim().to_lowercase()
}

/// `_json_ct`: тело изменяющего /api/* — только application/json.
pub(crate) fn json_ct(req: &Req) -> bool {
    let ct = req
        .h("Content-Type")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let n = req.header("Content-Length");
    ct == "application/json" || (ct.is_empty() && matches!(n, None | Some("") | Some("0")))
}

fn touch(app: &App, req: &Req, path: &str) -> Value {
    if !path.starts_with("/api/") {
        return Value::Null;
    }
    let sess = app.request_session(req, false);
    match sess {
        Some(s) if crate::util::truthy(s.get("user_id")) => {
            let role = s.get("role").and_then(Value::as_str).map(String::from);
            let name = s
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
                .map(String::from)
                .or(role.clone())
                .unwrap_or_default();
            let mut c = app
                .clients
                .lock()
                .unwrap()
                .touch(req, path, role.as_deref(), Some(&name));
            if let Some(cid) = s
                .get("client_id")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
            {
                c["id"] = cid.into();
            }
            c
        }
        _ => {
            let role = app.client_role(req);
            app.clients
                .lock()
                .unwrap()
                .touch(req, path, role.as_deref(), None)
        }
    }
}

/// Тело JSON-запроса (`_read_body`): ошибки — 400/413.
fn read_body(req: &Req) -> Result<Value, Resp> {
    if let Some(e) = req.body_error {
        let msg = match e {
            BodyError::TransferEncoding => "Transfer-Encoding is not supported",
            BodyError::DuplicateLength => "duplicate Content-Length",
            BodyError::BadLength => "invalid literal for int() with base 10",
            BodyError::TooLarge => "request exceeds 40 MiB",
            BodyError::Incomplete => "incomplete request body",
        };
        return Err(Resp::json(
            if e == BodyError::TooLarge { 413 } else { 400 },
            &json!({"error": msg}),
        )
        .closing());
    }
    let raw = if req.body.is_empty() {
        b"{}".as_slice()
    } else {
        req.body.as_slice()
    };
    let text = match std::str::from_utf8(raw) {
        Ok(t) => t,
        Err(_) => {
            return Err(Resp::json(
                400,
                &json!({"error": "'utf-8' codec can't decode request body"}),
            )
            .closing())
        }
    };
    let text = if text.is_empty() { "{}" } else { text };
    let v: Value = match serde_json::from_str(&crate::util::py_json_compat(text, false)) {
        Ok(v) => v,
        Err(e) => {
            return Err(
                Resp::json(400, &json!({"error": format!("Expecting value: {e}")})).closing(),
            )
        }
    };
    if !v.is_object() {
        return Err(Resp::json(400, &json!({"error": "JSON body must be an object"})).closing());
    }
    Ok(v)
}

fn ctx<'a>(app: &'a App, req: &'a Req, role: String, client: Value) -> Ctx<'a> {
    Ctx {
        app,
        req,
        client,
        role,
        cookies: vec![],
    }
}

fn finish_cookies(mut r: Resp, cookies: Vec<String>) -> Resp {
    for c in cookies {
        r.add("Set-Cookie", c);
    }
    r
}

pub fn do_get(app: &App, req: &Req, head: bool) -> Resp {
    let path = req.path.clone();
    let method = if head { "HEAD" } else { "GET" };
    if head {
        if path.starts_with("/x/") {
            return if app.routes.rule("HEAD", &path, &app.web_dir).is_some() {
                crate::gateway::app_gateway(app, req)
            } else {
                no_route("HEAD", &path)
            };
        }
        if app.routes.rule("HEAD", &path, &app.web_dir).is_none() {
            return send_error(404, Some("File not found"));
        }
        return match app.gate(req, &path) {
            Err(r) => r,
            Ok(_) => crate::statics::serve(app, req),
        };
    }
    let rule = app.routes.rule(method, &path, &app.web_dir);
    if path.starts_with("/x/") || path == "/lab" || path.starts_with("/lab/") {
        return if rule.is_none() {
            no_route(method, &path)
        } else if path.starts_with("/x/") {
            crate::gateway::app_gateway(app, req)
        } else {
            crate::synapse::lab(app, req)
        };
    }
    let role = match app.gate(req, &path) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let Some((pattern, cls)) = rule else {
        return no_route(method, &path);
    };
    if let Some(r) = app.route_denied(req, method, &path, &role, &cls) {
        return r;
    }
    if path == MCP_ENDPOINT {
        return crate::mcp::serve(app, req, "GET");
    }
    let client = touch(app, req, &path);
    if path == "/api/auth/status" {
        let mut c = ctx(app, req, role, client);
        return api::r_auth_status(&mut c, &json!({}));
    }
    if let Some(h) = get_handler(&path) {
        let mut c = ctx(app, req, role, client);
        return h(&mut c);
    }
    if pattern == app.routes.web_static {
        return crate::statics::serve(app, req);
    }
    let _ = is_admin_role(Some(&role));
    not_ported(&path)
}

pub fn do_post(app: &App, req: &Req) -> Resp {
    let path = req.path.clone();
    let rule = app.routes.rule("POST", &path, &app.web_dir);
    if path.starts_with("/x/") || path == "/lab" || path.starts_with("/lab/") {
        return if rule.is_none() {
            no_route("POST", &path)
        } else if path.starts_with("/x/") {
            crate::gateway::app_gateway(app, req)
        } else {
            crate::synapse::lab(app, req)
        };
    }
    if path == crate::synapse::SERVICE_PATH {
        return crate::synapse::service_exec(app, req);
    }
    if path.starts_with("/api/") && path != MCP_ENDPOINT {
        if !origin_ok(app, req) {
            app.audit(
                "origin_denied",
                &req.peer,
                &format!("{path} Origin={}", crate::util::clip(req.h("Origin"), 80)),
                "",
            );
            return Resp::json(
                403,
                &json!({"error": "Запрос с чужого сайта (Origin) отклонён"}),
            )
            .closing();
        }
        if !json_ct(req) {
            return Resp::json(
                415,
                &json!({"error": "Нужен Content-Type: application/json"}),
            )
            .closing();
        }
    }
    let role = match app.gate(req, &path) {
        Ok(r) => r,
        Err(r) => return r.closing(),
    };
    if path == MCP_ENDPOINT {
        return crate::mcp::serve(app, req, "POST");
    }
    let client = touch(app, req, &path);
    let body = match read_body(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let handler = post_handler(&path);
    let Some((_, cls)) = rule else {
        return Resp::json(404, &json!({"error": "Not found"}));
    };
    if handler.is_none() && app.routes.class_of("POST", &path).is_none() {
        return Resp::json(404, &json!({"error": "Not found"}));
    }
    if let Some(r) = app.route_denied(req, "POST", &path, &role, &cls) {
        return r;
    }
    let settings = app.settings();
    if crate::util::truthy(api::killswitch(&settings).get("active"))
        && crate::extra::halt_blocks(&path, &body)
    {
        crate::exec::route_halt_event(app, &path, &body, &role, &req.peer);
        return crate::extra::halted_reply(&settings);
    }
    if cls == R_STEPUP {
        if let Some(r) = app.require_super(req, true, "") {
            return r;
        }
    }
    let Some(h) = handler else {
        return not_ported(&path);
    };
    let mut c = ctx(app, req, role, client);
    let r = h(&mut c, &body);
    let cookies = std::mem::take(&mut c.cookies);
    finish_cookies(r, cookies)
}

pub fn do_options(app: &App, req: &Req) -> Resp {
    if req.path.starts_with("/x/") {
        return if app
            .routes
            .rule("OPTIONS", &req.path, &app.web_dir)
            .is_some()
        {
            crate::gateway::app_gateway(app, req)
        } else {
            no_route("OPTIONS", &req.path)
        };
    }
    let mut r = Resp::new(204);
    r.add("Content-Length", "0");
    r
}

pub fn do_put_delete(app: &App, req: &Req) -> Resp {
    let m = req.method.as_str();
    if app.routes.rule(m, &req.path, &app.web_dir).is_none() {
        return no_route(m, &req.path);
    }
    if req.path.starts_with("/x/") {
        return crate::gateway::app_gateway(app, req);
    }
    if req.path == "/lab" || req.path.starts_with("/lab/") {
        return crate::synapse::lab(app, req);
    }
    if m == "DELETE" && req.path == MCP_ENDPOINT {
        return match app.gate(req, MCP_ENDPOINT) {
            Err(r) => r,
            Ok(_) => crate::mcp::serve(app, req, "DELETE"),
        };
    }
    not_ported(&req.path)
}

/// Весь путь запроса: ворота Host, метод, общие заголовки ответа.
pub fn handle(app: &App, req: &Req) -> Resp {
    let mut r = if !app.check_host(req) {
        app.host_denied_note(&req.peer, req.h("Host"));
        Resp::json(
            421,
            &json!({"error": "misdirected_request", "message": "Хаб не отвечает на это имя (Host). Откройте его по своему адресу или добавьте имя в security.web.allowed_hosts"}),
        )
        .closing()
    } else {
        let actor = crate::account_activity::before(app, req);
        let r = match req.method.as_str() {
            "GET" => do_get(app, req, false),
            "HEAD" => do_get(app, req, true),
            "POST" => do_post(app, req),
            "OPTIONS" => do_options(app, req),
            "PUT" | "DELETE" => do_put_delete(app, req),
            "PATCH" => {
                if req.path.starts_with("/x/")
                    && app.routes.rule("PATCH", &req.path, &app.web_dir).is_some()
                {
                    crate::gateway::app_gateway(app, req)
                } else {
                    send_error(501, Some("Unsupported method"))
                }
            }
            other => send_error(
                501,
                Some(&format!(
                    "Unsupported method ({})",
                    crate::config::ascii(other)
                )),
            ),
        };
        crate::account_activity::after(app, req, actor, &r);
        r
    };
    end_headers(app, req, &mut r);
    r
}

/// `end_headers`: CORS для MCP, заголовки безопасности, HSTS по TLS, Cache-Control.
pub fn end_headers(app: &App, req: &Req, r: &mut Resp) {
    let path = req.path.as_str();
    let settings = app.settings();
    if path == MCP_ENDPOINT {
        let origin = req.h("Origin");
        let allowed = settings
            .pointer("/mcp/allowed_origins")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(origin)));
        if !origin.is_empty() && allowed {
            r.add("Access-Control-Allow-Origin", origin);
            r.add("Vary", "Origin");
            r.add("Access-Control-Allow-Methods", "POST, OPTIONS");
            r.add(
                "Access-Control-Allow-Headers",
                "Content-Type, Authorization, Mcp-Session-Id, MCP-Protocol-Version, X-BF-MCP-Token",
            );
            r.add("Access-Control-Expose-Headers", "Mcp-Session-Id");
        }
    }
    let sec = crate::util::obj(settings.get("security")).clone();
    for (k, v) in crate::http::security_headers(path, &sec) {
        if !r.has(&k) || k.to_lowercase().starts_with("content-security-policy") {
            r.add(&k, v);
        }
    }
    if req.tls && !r.has("Strict-Transport-Security") {
        r.add("Strict-Transport-Security", "max-age=86400");
    }
    if !r.has("Cache-Control") {
        if path.starts_with("/api/") {
            r.add("Cache-Control", "no-store");
        } else if [".js", ".css", ".html", ".webmanifest", "/"]
            .iter()
            .any(|s| path.ends_with(s))
        {
            r.add("Cache-Control", "no-cache, must-revalidate");
        }
    }
    if r.close && !r.has("Connection") {
        r.add("Connection", "close");
    }
}
