//! Шлюз Gitea `/x/gitea/…` (hub_parts/31_toolbox.py `configure_code_gateway`, `_code_gitea_gateway`,
//! `_code_gitea_root_url`).
//!
//! Те же ворота, что у шлюза веб-приложений (gateway.rs): сетевой фильтр и контур, вход супер-админа, kill-switch 423,
//! Origin (и у WebSocket); изменяющий запрос — Origin при входе по cookie, повторный пароль и danger_gate
//! (channel `toolbox`, action `gitea_change`). Отличия от общего шлюза:
//! - Gitea получает личность хаба: `X-WEBAUTH-USER`/`X-WEBAUTH-EMAIL` = `hub-<sha256>` вошедшего (заголовки клиента
//!   с этими именами не проходят), адрес хаба из настроек подключения (`X-Forwarded-Host`, `X-Forwarded-Proto`,
//!   `Origin`), токен CSRF Gitea и из cookie — только `_csrf` (сессия Gitea и cookie хаба не передаются: смена
//!   пользователя хаба всегда меняет личность Gitea, даже в том же браузере);
//! - из Set-Cookie Gitea в браузер идёт только `_csrf` (Path — префикс шлюза, SameSite=Strict, без Domain);
//! - `Location` с адресом хаба из настроек сокращается до пути и остаётся внутри префикса;
//! - любой сбой до ответа — 502 с общим текстом и запись `gitea_gateway_denied` в журнал.

use std::io::{BufReader, Write};
use std::net::TcpStream;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use serde_json::{json, Value};

use crate::app::{is_super_admin_role, App};
use crate::code_apps::{gitea_root_url, os_name, read_head};
use crate::exec::DangerCtx;
use crate::http::{Req, Resp};

const FAILED: &str = "Gitea не ответила или запрос отклонён. Проверьте состояние программы";

// ---- cookie (http.cookies.SimpleCookie Python 3.12) ------------------------------------------------------------

/// `Morsel._reserved`: атрибут → имя в выводе.
const RESERVED: [(&str, &str); 9] = [
    ("expires", "expires"),
    ("path", "Path"),
    ("comment", "Comment"),
    ("domain", "Domain"),
    ("max-age", "Max-Age"),
    ("secure", "Secure"),
    ("httponly", "HttpOnly"),
    ("version", "Version"),
    ("samesite", "SameSite"),
];
const FLAGS: [&str; 2] = ["secure", "httponly"];
/// `_LegalChars`: допустимые знаки имени cookie.
const LEGAL: &str = "!#$%&'*+-.^_`|~:";

/// `_CookiePattern` (re.ASCII): имя, необязательное значение и разделитель.
static COOKIE_RE: LazyLock<Regex> = LazyLock::new(|| {
    let key = r"[0-9A-Za-z_!#%&'~`><@,:/$*+\-.^|)(?}{=]";
    let val = r"[0-9A-Za-z_!#%&'~`><@,:/$*+\-.^|)(?}{=\[\]]";
    let s = r"[ \t\n\r\x0B\x0C]";
    Regex::new(&format!(
        r#"^{s}*(?P<key>{key}+?)({s}*={s}*(?P<val>"(?:[^\\"]|\\.)*"|[0-9A-Za-z_]{{3}},{s}[0-9A-Za-z_{s}-]{{9,11}}{s}[0-9:]{{8}}{s}GMT|{val}*))?{s}*({s}+|;|$)"#
    ))
    .unwrap()
});

/// Значение атрибута: флаг без значения или текст.
#[derive(Clone, Debug, PartialEq)]
enum Attr {
    Flag,
    Text(String),
}

/// `Morsel`: имя, значение как пришло (`coded_value`) и атрибуты (имя в нижнем регистре).
#[derive(Clone, Debug, PartialEq)]
struct Morsel {
    key: String,
    coded: String,
    attrs: Vec<(String, Attr)>,
}

impl Morsel {
    fn set(&mut self, key: &str, value: Attr) {
        match self.attrs.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = value,
            None => self.attrs.push((key.into(), value)),
        }
    }

    fn get(&self, key: &str) -> Option<&Attr> {
        self.attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// `OutputString()`: `имя=значение` и непустые атрибуты в порядке имён.
    fn output(&self) -> String {
        let mut parts = vec![format!("{}={}", self.key, self.coded)];
        let mut names: Vec<&str> = RESERVED.iter().map(|r| r.0).collect();
        names.sort_unstable();
        for name in names {
            let shown = RESERVED.iter().find(|r| r.0 == name).unwrap().1;
            match self.get(name) {
                None => {}
                Some(Attr::Text(v)) if v.is_empty() => {}
                Some(_) if FLAGS.contains(&name) => parts.push(shown.into()),
                Some(Attr::Text(v)) if name == "comment" => parts.push(format!("{shown}={}", quote(v))),
                Some(Attr::Text(v)) => parts.push(format!("{shown}={v}")),
                Some(Attr::Flag) => parts.push(format!("{shown}=True")),
            }
        }
        parts.join("; ")
    }
}

/// `_quote(str)`: в кавычках, если есть недопустимые знаки.
fn quote(v: &str) -> String {
    if v.chars().all(|c| c.is_ascii_alphanumeric() || LEGAL.contains(c)) {
        return v.into();
    }
    let mut out = String::from("\"");
    for c in v.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 || (0x7f..=0xff).contains(&(c as u32)) => {
                out.push_str(&format!("\\{:03o}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `_unquote(str)`: значение в кавычках — без них и без экранирования.
fn unquote(v: &str) -> String {
    if v.len() < 2 || !v.starts_with('"') || !v.ends_with('"') {
        return v.into();
    }
    let inner: Vec<char> = v[1..v.len() - 1].chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < inner.len() {
        if inner[i] == '\\' && i + 1 < inner.len() {
            let oct: String = inner[i + 1..(i + 4).min(inner.len())].iter().collect();
            if oct.len() == 3 && oct.chars().all(|c| ('0'..='3').contains(&c) || ('0'..='7').contains(&c)) {
                if let Ok(n) = u32::from_str_radix(&oct, 8) {
                    out.push(char::from_u32(n).unwrap_or('?'));
                    i += 4;
                    continue;
                }
            }
            out.push(inner[i + 1]);
            i += 2;
            continue;
        }
        out.push(inner[i]);
        i += 1;
    }
    out
}

/// `SimpleCookie(text)`: cookie из заголовка; строка с ошибкой разбора не даёт ни одной (как у Python).
fn parse_cookies(text: &str) -> Vec<Morsel> {
    enum Item {
        Attr(String, Attr),
        Pair(String, String),
    }
    let mut items = vec![];
    let mut seen = false;
    let mut i = 0;
    while i < text.len() {
        let Some(c) = COOKIE_RE.captures(&text[i..]) else {
            break;
        };
        let end = c.get(0).map_or(0, |m| m.end());
        if end == 0 {
            break;
        }
        i += end;
        let key = c.name("key").map_or("", |m| m.as_str()).to_string();
        let val = c.name("val").map(|m| m.as_str().to_string());
        let lower = key.to_lowercase();
        if let Some(rest) = key.strip_prefix('$') {
            if !seen {
                continue;
            }
            match val {
                Some(v) => items.push(Item::Attr(rest.into(), Attr::Text(unquote(&v)))),
                None => items.push(Item::Attr(rest.into(), Attr::Flag)),
            }
        } else if RESERVED.iter().any(|r| r.0 == lower) {
            if !seen {
                return vec![];
            }
            match val {
                None if FLAGS.contains(&lower.as_str()) => items.push(Item::Attr(key, Attr::Flag)),
                None => return vec![],
                Some(v) => items.push(Item::Attr(key, Attr::Text(unquote(&v)))),
            }
        } else if let Some(v) = val {
            items.push(Item::Pair(key, v));
            seen = true;
        } else {
            return vec![];
        }
    }
    let mut out: Vec<Morsel> = vec![];
    let mut cur: Option<usize> = None;
    for item in items {
        match item {
            Item::Attr(k, v) => {
                let k = k.to_lowercase();
                // неизвестный атрибут или недопустимое имя: CookieError у Python — разбор не даёт ничего
                if !RESERVED.iter().any(|r| r.0 == k) {
                    return vec![];
                }
                if let Some(i) = cur {
                    out[i].set(&k, v);
                }
            }
            Item::Pair(k, v) => {
                if !k.chars().all(|c| c.is_ascii_alphanumeric() || LEGAL.contains(c)) {
                    return vec![];
                }
                match out.iter().position(|m| m.key == k) {
                    Some(i) => {
                        out[i].coded = v;
                        cur = Some(i);
                    }
                    None => {
                        out.push(Morsel {
                            key: k,
                            coded: v,
                            attrs: vec![],
                        });
                        cur = Some(out.len() - 1);
                    }
                }
            }
        }
    }
    out
}

/// Cookie запроса к Gitea: только `_csrf` (`cookies['_csrf'].OutputString(attrs=[])`).
fn csrf_request_cookie(header: &str) -> Option<String> {
    parse_cookies(header)
        .into_iter()
        .find(|m| m.key == "_csrf")
        .map(|m| format!("_csrf={}", m.coded))
}

/// Set-Cookie Gitea для браузера: только `_csrf`, путь — префикс шлюза, без Domain, SameSite=Strict.
fn csrf_set_cookie(value: &str, prefix: &str) -> Option<String> {
    let mut m = parse_cookies(value).into_iter().find(|m| m.key == "_csrf")?;
    m.set("path", Attr::Text(prefix.into()));
    m.set("domain", Attr::Text(String::new()));
    m.set("samesite", Attr::Text("Strict".into()));
    Some(m.output())
}

// ---- адреса -------------------------------------------------------------------------------------------------------

/// `urlsplit(url)` → (схема в нижнем регистре, netloc, путь с запросом и фрагментом).
fn split_url(url: &str) -> (String, String, String) {
    let mut scheme = String::new();
    let mut rest = url;
    if let Some(i) = url.find(':').filter(|&i| i > 0) {
        let s = &url[..i];
        if s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        {
            scheme = s.to_lowercase();
            rest = &url[i + 1..];
        }
    }
    let mut netloc = String::new();
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        netloc = after[..end].to_string();
        rest = &after[end..];
    }
    (scheme, netloc, rest.to_string())
}

/// Заголовки ответа Gitea для браузера (без Connection/Upgrade, которые добавляет шлюз).
fn response_headers(
    up: &[(String, String)],
    port: u64,
    prefix: &str,
    path: &str,
    root: &str,
) -> Result<Vec<(String, String)>, &'static str> {
    let conn: Vec<String> = up
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("Connection"))
        .map(|(_, v)| v.as_str())
        .collect::<Vec<_>>()
        .join(", ")
        .split(',')
        .map(|t| t.trim().to_lowercase())
        .collect();
    let (root_scheme, root_netloc, _) = split_url(root);
    let mut out = vec![];
    for (name, value) in up {
        let lower = name.to_lowercase();
        if lower == "set-cookie" {
            if let Some(c) = csrf_set_cookie(value, prefix) {
                out.push(("Set-Cookie".to_string(), c));
            }
            continue;
        }
        if crate::gateway::HOP_HEADERS.contains(&lower.as_str())
            || conn.contains(&lower)
            || lower.starts_with("access-control-")
        {
            continue;
        }
        let mut value = value.clone();
        if lower == "location" {
            // Gitea с ROOT_URL возвращает адрес хаба; проверяем origin и префикс.
            let (scheme, netloc, tail) = split_url(&value);
            if netloc == root_netloc && scheme == root_scheme {
                value = tail;
            }
            value = crate::gateway::app_location(&value, port, prefix, path).map_err(|_| "ValueError")?;
        }
        if lower == "content-security-policy" || lower == "content-security-policy-report-only" {
            value = value
                .split(';')
                .map(str::trim)
                .filter(|p| {
                    !p.is_empty()
                        && !p
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .eq_ignore_ascii_case("frame-ancestors")
                })
                .collect::<Vec<_>>()
                .join("; ");
        }
        out.push((name.clone(), value));
    }
    Ok(out)
}

/// Заголовок словаря Python: та же запись (точное имя) заменяется на месте, новая — в конец.
fn put(h: &mut Vec<(String, String)>, k: &str, v: String) {
    match h.iter_mut().find(|(n, _)| n == k) {
        Some(slot) => slot.1 = v,
        None => h.push((k.into(), v)),
    }
}

/// Запрос к Gitea на 127.0.0.1:`port` (`_app_headers` + личность хаба + адрес хаба из настроек `root`).
/// -> путь у Gitea, код, заголовки и поток ответа; Err — имя класса исключения.
#[allow(clippy::type_complexity)]
fn forward(
    req: &Req,
    port: u16,
    prefix: &str,
    user: &str,
    root: &str,
    websocket: bool,
) -> Result<(String, u16, Vec<(String, String)>, BufReader<TcpStream>), &'static str> {
    let raw_path = req.target.split('?').next().unwrap_or("");
    let query = req.target.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut path = format!("/{}", raw_path.get(prefix.len()..).unwrap_or(""));
    if !query.is_empty() {
        path.push('?');
        path.push_str(query);
    }
    // `_app_headers`: только разрешённые заголовки клиента (без cookie и токенов хаба)
    let tokens: Vec<String> = req
        .h("Connection")
        .split(',')
        .map(|t| t.trim().to_lowercase())
        .collect();
    let mut headers: Vec<(String, String)> = vec![];
    for (k, v) in req.headers() {
        let l = k.to_lowercase();
        if crate::gateway::REQUEST_HEADERS.contains(&l.as_str()) && !tokens.contains(&l) {
            put(&mut headers, k, v.clone());
        }
    }
    put(&mut headers, "Host", format!("127.0.0.1:{port}"));
    put(&mut headers, "X-Forwarded-Prefix", prefix.trim_end_matches('/').into());
    put(&mut headers, "Origin", format!("http://127.0.0.1:{port}"));
    put(
        &mut headers,
        "Connection",
        if websocket { "Upgrade" } else { "close" }.into(),
    );
    if websocket {
        put(&mut headers, "Upgrade", "websocket".into());
    }
    put(&mut headers, "X-WEBAUTH-USER", user.into());
    put(&mut headers, "X-WEBAUTH-EMAIL", format!("{user}@blackfox.invalid"));
    let (scheme, netloc, _) = split_url(root);
    put(&mut headers, "X-Forwarded-Host", netloc.clone());
    put(&mut headers, "X-Forwarded-Proto", scheme.clone());
    put(&mut headers, "Origin", format!("{scheme}://{netloc}"));
    // Заголовок CSRF и cookie относятся только к Gitea. Авторизация хаба не передаётся.
    let csrf = req.h("X-Csrf-Token");
    if !csrf.is_empty() {
        put(&mut headers, "X-Csrf-Token", csrf.into());
    }
    if let Some(c) = csrf_request_cookie(req.h("Cookie")) {
        put(&mut headers, "Cookie", c);
    }
    // http.client: Accept-Encoding: identity, если клиент его не прислал, затем длина тела, затем заголовки
    let mut head = format!("{} {path} HTTP/1.1\r\n", req.method);
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept-encoding")) {
        head.push_str("Accept-Encoding: identity\r\n");
    }
    if !req.body.is_empty() || matches!(req.method.as_str(), "POST" | "PUT" | "PATCH") {
        head.push_str(&format!("Content-Length: {}\r\n", req.body.len()));
    }
    for (k, v) in &headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let latin1: Vec<u8> = head
        .chars()
        .map(|c| if (c as u32) < 256 { c as u8 } else { b'?' })
        .collect();
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(20)).map_err(|e| os_name(&e))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(20)));
    s.write_all(&latin1)
        .and_then(|_| s.write_all(&req.body))
        .map_err(|e| os_name(&e))?;
    let mut reader = BufReader::with_capacity(64 * 1024, s);
    let (status, up) = read_head(&mut reader).map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidData {
            "BadStatusLine"
        } else {
            os_name(&e)
        }
    })?;
    Ok((path, status, up, reader))
}

// ---- шлюз ----------------------------------------------------------------------------------------------------------

/// `_code_gitea_gateway(h)`: маршрут `/x/gitea/` (вызывает `gateway::app_gateway`).
pub fn gitea_gateway(app: &App, req: &Req) -> Resp {
    if let Err(r) = app.gate(req, "/api/auth/status") {
        return r.closing();
    }
    let session = app.request_session(req, true);
    let role = session
        .as_ref()
        .and_then(|s| s.get("role"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let had = session.is_some();
    let Some(session) = session.filter(|_| is_super_admin_role(Some(&role))) else {
        let code = if had { 403 } else { 401 };
        return Resp::json(code, &json!({"error": "Для Gitea войдите как супер-админ"})).closing();
    };
    if crate::exec::halted(app) {
        return crate::extra::halted_reply(&app.settings()).closing();
    }
    let websocket = req.h("Upgrade").to_lowercase() == "websocket";
    if !crate::handler::origin_ok(app, req) || (websocket && req.h("Origin").is_empty()) {
        return Resp::json(403, &json!({"error": "Запрос с чужой страницы отклонён"})).closing();
    }
    let user = crate::knowledge::code_user(&session);
    if !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
        if req.h("Origin").is_empty() && App::session_token(req).1 == "cookie" {
            return Resp::json(403, &json!({"error": "Изменяющему запросу нужен Origin хаба"}))
                .closing();
        }
        if let Some(r) = app.require_super(req, true, "Изменения Gitea") {
            return r.closing();
        }
        if !app.sec().stepup_ok(&App::session_token(req).0) {
            return Resp::json(
                403,
                &json!({"error": "stepup_required", "message": "Повторите пароль супер-админа"}),
            )
            .closing();
        }
        let ctx = DangerCtx {
            channel: "toolbox".into(),
            node: "hub".into(),
            action: "gitea_change".into(),
            args: json!({"method": req.method}),
            who: user.clone(),
            role: Some(role.clone()),
            ip: req.peer.clone(),
            ..Default::default()
        };
        if let Some((code, v)) = crate::exec::danger_gate(app, &ctx) {
            return Resp::json(code, &v).closing();
        }
    }
    let key = crate::util::str_or_empty(session.get("key"));
    match proxy(app, req, &role, &user, websocket, key) {
        Ok(r) => r,
        Err(class) => {
            app.audit("gitea_gateway_denied", &req.peer, class, &role);
            Resp::json(502, &json!({"error": FAILED})).closing()
        }
    }
}

fn proxy(
    app: &App,
    req: &Req,
    role: &str,
    user: &str,
    websocket: bool,
    session_key: String,
) -> Result<Resp, &'static str> {
    let (ident, prefix) = crate::gateway::app_path(&req.target).map_err(|_| "ValueError")?;
    if ident != "gitea" {
        return Err("ValueError");
    }
    if !req.h("Transfer-Encoding").is_empty() || req.header_all("Content-Length").len() > 1 {
        return Err("ValueError");
    }
    let raw_length = req.header("Content-Length").unwrap_or("0");
    if raw_length.is_empty()
        || raw_length.len() > 10
        || !raw_length.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("ValueError");
    }
    let length: u64 = raw_length.parse().unwrap_or(u64::MAX);
    if length > 40 * 1024 * 1024
        || (websocket && (req.method != "GET" || length > 0))
        || req.body.len() as u64 != length
    {
        return Err("ValueError");
    }
    let manager = crate::supervisor::manager(app);
    let lease = manager.lease(app, "gitea").map_err(|_| "AppError")?;
    let port = lease.row["port"].as_u64().unwrap_or(0);
    // `_app_headers` обёртки: личность — только у вошедшего супер-админа
    if !app
        .request_session(req, false)
        .is_some_and(|s| is_super_admin_role(s.get("role").and_then(Value::as_str)))
    {
        return Err("KnowledgeError");
    }
    let root = gitea_root_url(&app.settings()).map_err(|e| e.class())?;
    let (path, status, up, reader) = forward(req, port as u16, &prefix, user, &root, websocket)?;
    if crate::exec::halted(app) || !lease.still_owned() || app.request_session(req, false).is_none() {
        return Err("KnowledgeError");
    }
    let get = |name: &str| {
        up.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    if status == 101
        && (!websocket
            || !get("Upgrade").eq_ignore_ascii_case("websocket")
            || get("Sec-WebSocket-Accept") != crate::gateway::ws_accept(req.h("Sec-WebSocket-Key")))
    {
        return Err("ValueError");
    }
    let chunked = get("Transfer-Encoding").to_lowercase().contains("chunked");
    let content_length = get("Content-Length").parse::<u64>().ok();
    let headers = response_headers(&up, port, &prefix, &path, &root)?;
    let mut r = Resp::new(status);
    for (k, v) in headers {
        r.add(&k, v);
    }
    r.add("Connection", if status == 101 { "Upgrade" } else { "close" });
    if status == 101 {
        r.add("Upgrade", "websocket");
    }
    app.audit(
        "gitea_request",
        &req.peer,
        &format!("{} {status}", req.method),
        role,
    );
    let (target, hdrs, peer) = (req.target.clone(), req.headers().to_vec(), req.peer.clone());
    let token = lease.token.clone();
    let session = move |app: &App| {
        let probe = Req::new("GET", &target, hdrs.clone(), peer.clone(), false);
        app.request_session(&probe, false)
    };
    if status == 101 {
        let pending = reader.buffer().to_vec();
        let upstream = reader.into_inner();
        let _ = upstream.set_read_timeout(None);
        let _ = upstream.set_write_timeout(None);
        let alive: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            let _keep = &lease;
            let Some(app) = crate::app::global() else {
                return false;
            };
            !crate::exec::halted(&app)
                && manager.is_ready("gitea", &token)
                && session(&app).is_some_and(|s| {
                    crate::util::str_or_empty(s.get("key")) == session_key
                        && is_super_admin_role(s.get("role").and_then(Value::as_str))
                })
        });
        r.tunnel = Some(Box::new(crate::http::Tunnel {
            upstream,
            pending,
            alive,
        }));
        return Ok(r);
    }
    if req.method == "HEAD" || status == 204 || status == 304 {
        return Ok(r);
    }
    let alive: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
        let Some(app) = crate::app::global() else {
            return false;
        };
        !crate::exec::halted(&app) && manager.is_ready("gitea", &token) && session(&app).is_some()
    });
    r.stream = Some(crate::gateway::body_stream(
        reader,
        chunked,
        content_length,
        alive,
        lease,
    ));
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Read};
    use std::net::TcpListener;

    /// Строки сверены с `SimpleCookie` Python 3.12.
    #[test]
    fn cookies_like_simplecookie() {
        assert_eq!(
            csrf_request_cookie("bf_s=hub-secret; bf_gitea_session=oldaccount; _csrf=csrf-value"),
            Some("_csrf=csrf-value".into())
        );
        assert_eq!(csrf_request_cookie("bf_s=x"), None);
        assert_eq!(csrf_request_cookie("Path=/; _csrf=x"), None);
        assert_eq!(csrf_request_cookie(""), None);
        assert_eq!(
            csrf_set_cookie(
                "_csrf=abc123; Path=/; Max-Age=86400; HttpOnly; Secure; SameSite=Lax",
                "/x/gitea/"
            ),
            Some("_csrf=abc123; HttpOnly; Max-Age=86400; Path=/x/gitea/; SameSite=Strict; Secure".into())
        );
        assert_eq!(
            csrf_set_cookie("_csrf=v; Domain=evil.example; Path=/", "/x/gitea/"),
            Some("_csrf=v; Path=/x/gitea/; SameSite=Strict".into())
        );
        assert_eq!(
            csrf_set_cookie(
                "_csrf=v; expires=Wed, 21 Oct 2015 07:28:00 GMT; path=/",
                "/x/gitea/"
            ),
            Some("_csrf=v; expires=Wed, 21 Oct 2015 07:28:00 GMT; Path=/x/gitea/; SameSite=Strict".into())
        );
        assert_eq!(csrf_set_cookie("i_like_gitea=x; Path=/", "/x/gitea/"), None);
        assert_eq!(csrf_set_cookie("_csrf=v; Partitioned", "/x/gitea/"), None);
        assert_eq!(
            csrf_set_cookie("_csrf=\"a b\"; Path=/", "/x/gitea/"),
            Some("_csrf=\"a b\"; Path=/x/gitea/; SameSite=Strict".into())
        );
    }

    #[test]
    fn urls_like_urlsplit() {
        assert_eq!(
            split_url("http://127.0.0.1:19550/x/gitea/user?a=1#f"),
            ("http".into(), "127.0.0.1:19550".into(), "/x/gitea/user?a=1#f".into())
        );
        assert_eq!(split_url("/x/gitea/"), (String::new(), String::new(), "/x/gitea/".into()));
        assert_eq!(split_url("HTTPS://h/p").0, "https");
    }

    /// Как tests/test_hub_code.py::test_real_dispatcher_fake_gitea_identity_headers_and_roles (запрос к Gitea):
    /// личность хаба вместо присланной, из cookie — только `_csrf`, без авторизации хаба; ответ — только `_csrf`,
    /// перенаправление внутри префикса.
    #[test]
    fn forward_identity_csrf_and_response() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = std::io::BufReader::new(s.try_clone().unwrap());
            let mut head = String::new();
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let mut s = s;
            let body = b"{\"ok\":1}";
            write!(
                s,
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:19550/x/gitea/user/login?redirect_to=%2F\r\n\
Set-Cookie: i_like_gitea=sess; Path=/; HttpOnly\r\nSet-Cookie: _csrf=tok; Path=/; Max-Age=86400; HttpOnly; SameSite=Lax\r\n\
Content-Security-Policy: default-src 'self'; frame-ancestors 'none'\r\nX-Frame-Options: DENY\r\n\
Access-Control-Allow-Origin: *\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            s.write_all(body).unwrap();
            head
        });
        let req = Req::new(
            "GET",
            "/x/gitea/api/v1/user?x=1",
            vec![
                ("Host".into(), "127.0.0.1:19550".into()),
                ("X-WEBAUTH-USER".into(), "administrator".into()),
                ("X-WEBAUTH-EMAIL".into(), "evil@bad".into()),
                ("Authorization".into(), "Bearer stolen".into()),
                ("X-BF-Auth".into(), "hub-token".into()),
                (
                    "Cookie".into(),
                    "bf_s=hub-secret; bf_gitea_session=oldaccount; _csrf=csrf-value".into(),
                ),
                ("X-Csrf-Token".into(), "csrf-value".into()),
                ("Accept".into(), "application/json".into()),
            ],
            "127.0.0.1".into(),
            false,
        );
        let root = "http://127.0.0.1:19550/x/gitea/";
        let (path, status, up, mut reader) =
            forward(&req, port, "/x/gitea/", "hub-abc", root, false).unwrap();
        assert_eq!((path.as_str(), status), ("/api/v1/user?x=1", 302));
        let mut body = vec![];
        reader.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"{\"ok\":1}");
        let head = t.join().unwrap();
        assert_eq!(
            head,
            format!(
                "GET /api/v1/user?x=1 HTTP/1.1\r\nAccept-Encoding: identity\r\nAccept: application/json\r\n\
Host: 127.0.0.1:{port}\r\nX-Forwarded-Prefix: /x/gitea\r\nOrigin: http://127.0.0.1:19550\r\nConnection: close\r\n\
X-WEBAUTH-USER: hub-abc\r\nX-WEBAUTH-EMAIL: hub-abc@blackfox.invalid\r\nX-Forwarded-Host: 127.0.0.1:19550\r\n\
X-Forwarded-Proto: http\r\nX-Csrf-Token: csrf-value\r\nCookie: _csrf=csrf-value\r\n"
            )
        );
        let out = response_headers(&up, u64::from(port), "/x/gitea/", &path, root).unwrap();
        assert_eq!(
            out,
            vec![
                ("Location".to_string(), "/x/gitea/user/login?redirect_to=%2F".to_string()),
                (
                    "Set-Cookie".to_string(),
                    "_csrf=tok; HttpOnly; Max-Age=86400; Path=/x/gitea/; SameSite=Strict".to_string()
                ),
                ("Content-Security-Policy".to_string(), "default-src 'self'".to_string()),
                ("Content-Length".to_string(), "8".to_string()),
            ]
        );
        // перенаправление за префикс — отказ
        let bad = vec![("Location".to_string(), "http://evil.example/".to_string())];
        assert!(response_headers(&bad, u64::from(port), "/x/gitea/", "/", root).is_err());
        // Gitea не отвечает
        let free = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        assert_eq!(
            forward(&req, free, "/x/gitea/", "u", root, false).err(),
            Some("ConnectionRefusedError")
        );
    }
}
