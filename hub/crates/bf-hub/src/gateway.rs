//! Шлюз собственных веб-приложений `/x/<имя>/…` (hub_parts/32_app_gateway.py).
//!
//! Ворота перенесены 1:1: сетевой фильтр и строгий контур хаба, обязательная сессия супер-админа, kill-switch 423,
//! Origin (и у WebSocket), Origin у изменяющего запроса по cookie, разбор адреса без выхода за префикс приложения.
//! После ворот — аренда приложения у менеджера (supervisor.rs) и проксирование на 127.0.0.1:<порт>: только
//! разрешённые заголовки запроса (без cookie и токенов хаба), без hop-by-hop и Set-Cookie в ответе, `Location`
//! не выходит за префикс, `frame-ancestors` приложения вырезается; тело ответа идёт потоком, пока сессия жива и
//! приложение готово; WebSocket — туннелем после проверки `Sec-WebSocket-Accept`, с отзывом по сессии и kill-switch.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::app::{is_super_admin_role, App};
use crate::http::{Req, Resp};

pub(crate) const REQUEST_HEADERS: [&str; 14] = [
    "accept",
    "accept-encoding",
    "accept-language",
    "content-type",
    "content-encoding",
    "range",
    "if-range",
    "if-none-match",
    "if-modified-since",
    "cache-control",
    "sec-websocket-key",
    "sec-websocket-version",
    "sec-websocket-protocol",
    "sec-websocket-extensions",
];
pub(crate) const HOP_HEADERS: [&str; 12] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "set-cookie",
    "x-frame-options",
    "server",
    "date",
];

/// `app_path(raw)`: (имя приложения, префикс) или текст отказа.
pub fn app_path(raw: &str) -> Result<(String, String), String> {
    if raw.contains('#') || raw.starts_with("//") || raw.contains("://") && !raw.starts_with('/') {
        return Err("Недопустимый адрес приложения".into());
    }
    let original = raw.split('?').next().unwrap_or("");
    let mut path = original.to_string();
    for _ in 0..5 {
        if path.contains(['\\', '\r', '\n', '\0'])
            || path.split('/').any(|p| p == "." || p == "..")
            || path.contains("//")
        {
            return Err("Путь не может выходить за префикс приложения".into());
        }
        let decoded = percent_encoding::percent_decode_str(&path)
            .decode_utf8()
            .map_err(|_| "Недопустимое кодирование адреса приложения".to_string())?
            .into_owned();
        if decoded == path {
            break;
        }
        path = decoded;
    }
    let shape_ok = path
        .strip_prefix("/x/")
        .and_then(|r| r.split_once('/'))
        .is_some_and(|(id, _)| {
            let mut ch = id.chars();
            ch.next().is_some_and(|c| c.is_ascii_lowercase())
                && id.len() <= 40
                && ch.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        });
    if path.contains('%') || !shape_ok {
        return Err("Нужен адрес /x/имя/ внутри приложения".into());
    }
    let ident = path.split('/').nth(2).unwrap_or("").to_string();
    let prefix = format!("/x/{ident}/");
    if !original.starts_with(&prefix) {
        return Err("Недопустимое кодирование префикса приложения".into());
    }
    Ok((ident, prefix))
}

/// `app_gateway(h)`: маршрут /x/* уже есть в таблице (проверяет вызывающий).
pub fn app_gateway(app: &App, req: &Req) -> Resp {
    if req.path.starts_with("/x/drawio/") {
        return crate::graphics::drawio_gateway(app, req);
    }
    if req.target.starts_with("/x/gitea/") {
        return crate::code_gitea::gitea_gateway(app, req);
    }
    if let Err(r) = app.gate(req, "/api/auth/status") {
        return r.closing();
    }
    let Some(session) = app.request_session(req, true) else {
        return Resp::json(401, &json!({"error": "Для приложения войдите в хаб"})).closing();
    };
    let role = session.get("role").and_then(|v| v.as_str());
    if !is_super_admin_role(role) {
        return Resp::json(
            403,
            &json!({"error": "Веб-приложения доступны только супер-админу"}),
        )
        .closing();
    }
    if crate::exec::halted(app) {
        return crate::extra::halted_reply(&app.settings()).closing();
    }
    let websocket = req.h("Upgrade").eq_ignore_ascii_case("websocket");
    if !crate::handler::origin_ok(app, req) || (websocket && req.h("Origin").is_empty()) {
        return Resp::json(403, &json!({"error": "Запрос с чужой страницы отклонён"})).closing();
    }
    if !matches!(req.method.as_str(), "GET" | "HEAD")
        && req.h("Origin").is_empty()
        && App::session_token(req).1 == "cookie"
    {
        return Resp::json(
            403,
            &json!({"error": "Для изменяющего запроса приложения нужен заголовок Origin"}),
        )
        .closing();
    }
    let ident = match app_path(&req.target) {
        Ok((ident, _)) => ident,
        Err(e) => {
            app.audit(
                "webapp_gateway_error",
                &req.peer,
                "ValueError",
                "super_admin",
            );
            return Resp::json(400, &json!({"error": e})).closing();
        }
    };
    let session_key = crate::util::str_or_empty(session.get("key"));
    match proxy(app, req, &ident, websocket, session_key) {
        Ok(r) => r,
        Err(GwErr(kind, msg, class)) => {
            // `type(exc).__name__`; отказ без исключения (прямой ответ в Python) в журнал не пишется
            if !class.is_empty() {
                app.audit("webapp_gateway_error", &req.peer, class, "super_admin");
            }
            let text = if kind == 502 {
                "Приложение не ответило. Проверьте его состояние и журнал.".to_string()
            } else {
                msg
            };
            Resp::json(kind, &json!({"error": text})).closing()
        }
    }
}

/// Отказ шлюза: код ответа (409 — AppError менеджера, 400 — ValueError запроса/адреса и прочих отказов менеджера,
/// 502 — приложение не ответило), текст и класс исключения Python для журнала (пусто — прямой ответ без исключения).
struct GwErr(u16, String, &'static str);

fn bad(msg: &str) -> GwErr {
    GwErr(400, msg.into(), "ValueError")
}

/// Прямой ответ `h._json(..., code)` внутри `app_gateway` — не исключение, без записи в журнал.
fn reply(code: u16, msg: &str) -> GwErr {
    GwErr(code, msg.into(), "")
}

/// Сетевая ошибка обмена с приложением: класс OSError Python по виду ошибки.
fn net(e: std::io::Error) -> GwErr {
    GwErr(502, e.to_string(), crate::code_apps::os_name(&e))
}

/// Отказ менеджера при аренде: AppError — 409, другие подклассы ValueError (бюджет, мастерская, радио, знания) —
/// 400, OSError — 502, как `isinstance` в `app_gateway`.
fn lease_err(e: crate::supervisor::SupErr) -> GwErr {
    const VALUE_ERRORS: [&str; 9] = [
        "ValueError", "BudgetError", "VMError", "RadioError", "KnowledgeError", "MapsError", "NetError", "WorkError",
        "UnicodeDecodeError",
    ];
    let code = match e.2 {
        "AppError" => 409,
        c if VALUE_ERRORS.contains(&c) => 400,
        _ => 502,
    };
    GwErr(code, e.0, e.2)
}

/// `app_location(value, row, prefix, request_path)`: перенаправление приложения остаётся внутри его префикса.
pub fn app_location(
    value: &str,
    port: u64,
    prefix: &str,
    request_path: &str,
) -> Result<String, String> {
    let split_path = |v: &str| -> String {
        let no_frag = v.split('#').next().unwrap_or("");
        let after = match no_frag.find("://") {
            Some(i) if !no_frag[..i].contains('/') => {
                let rest = &no_frag[i + 3..];
                rest.find('/').map_or("", |j| &rest[j..])
            }
            _ if no_frag.starts_with("//") => {
                let rest = &no_frag[2..];
                rest.find('/').map_or("", |j| &rest[j..])
            }
            _ => no_frag,
        };
        after.split('?').next().unwrap_or("").to_string()
    };
    app_path(&format!(
        "{prefix}{}",
        split_path(value).trim_start_matches('/')
    ))?;
    let base = format!("http://127.0.0.1:{port}");
    // urljoin(base + request_path, value)
    let joined = if let Some(i) = value.find("://").filter(|i| !value[..*i].contains('/')) {
        let _ = i;
        value.to_string()
    } else if value.starts_with("//") {
        format!("http:{value}")
    } else if value.starts_with('/') {
        format!("{base}{value}")
    } else {
        let rp = request_path.split('?').next().unwrap_or("/");
        let dir = &rp[..rp.rfind('/').map_or(0, |i| i + 1)];
        format!("{base}{dir}{value}")
    };
    let rest = joined
        .strip_prefix("http://")
        .ok_or("Приложение перенаправляет за свой префикс")?;
    let (netloc, tail) = rest
        .find(['/', '?', '#'])
        .map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
    let (host, p) = netloc.rsplit_once(':').unwrap_or((netloc, ""));
    if netloc.contains('@')
        || !matches!(host, "127.0.0.1" | "localhost")
        || p.parse::<u64>().ok() != Some(port)
    {
        return Err("Приложение перенаправляет за свой префикс".into());
    }
    let (path_q, frag) = tail
        .split_once('#')
        .map_or((tail, None), |(a, b)| (a, Some(b)));
    let (path, query) = path_q
        .split_once('?')
        .map_or((path_q, None), |(a, b)| (a, Some(b)));
    let path = normalize_dots(path);
    let path = if path.starts_with(prefix) {
        path
    } else {
        format!("{prefix}{}", path.trim_start_matches('/'))
    };
    let mut result = path;
    if let Some(q) = query.filter(|q| !q.is_empty()) {
        result.push('?');
        result.push_str(q);
    }
    if let Some(f) = frag.filter(|f| !f.is_empty()) {
        result.push('#');
        result.push_str(f);
    }
    app_path(result.split('#').next().unwrap_or(""))?;
    Ok(result)
}

/// Нормализация `.`/`..` как у urljoin.
fn normalize_dots(path: &str) -> String {
    let mut out: Vec<&str> = vec![];
    let segs: Vec<&str> = path.split('/').collect();
    for (i, seg) in segs.iter().enumerate() {
        match *seg {
            "." => {
                if i == segs.len() - 1 {
                    out.push("");
                }
            }
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
                if i == segs.len() - 1 {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    let j = out.join("/");
    if j.is_empty() {
        "/".into()
    } else {
        j
    }
}

pub(crate) fn ws_accept(key: &str) -> String {
    use base64::Engine;
    let d = ring::digest::digest(
        &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    );
    base64::engine::general_purpose::STANDARD.encode(d.as_ref())
}

/// Тело ответа приложения: по Content-Length, по частям (chunked) или до закрытия; каждая порция — только пока
/// сессия жива, kill-switch не включён и приложение готово (держит аренду до конца).
struct Body {
    inner: BufReader<TcpStream>,
    mode: Framing,
    alive: Arc<dyn Fn() -> bool + Send + Sync>,
    _lease: crate::supervisor::Lease,
}

enum Framing {
    Length(u64),
    Chunked { left: u64, done: bool },
    Close,
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if !(self.alive)() {
            return Ok(0);
        }
        match &mut self.mode {
            Framing::Length(left) => {
                if *left == 0 {
                    return Ok(0);
                }
                let want = (*left).min(buf.len() as u64) as usize;
                let n = self.inner.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "приложение оборвало ответ",
                    ));
                }
                *left -= n as u64;
                Ok(n)
            }
            Framing::Close => self.inner.read(buf),
            Framing::Chunked { left, done } => {
                if *done {
                    return Ok(0);
                }
                if *left == 0 {
                    let mut line = String::new();
                    self.inner.read_line(&mut line)?;
                    let size = line.trim().split(';').next().unwrap_or("").trim();
                    let n = u64::from_str_radix(size, 16).map_err(|_| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "неверная часть ответа",
                        )
                    })?;
                    if n == 0 {
                        // завершающие заголовки до пустой строки
                        loop {
                            let mut l = String::new();
                            if self.inner.read_line(&mut l)? == 0 || l.trim().is_empty() {
                                break;
                            }
                        }
                        *done = true;
                        return Ok(0);
                    }
                    *left = n;
                }
                let want = (*left).min(buf.len() as u64) as usize;
                let n = self.inner.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "приложение оборвало ответ",
                    ));
                }
                *left -= n as u64;
                if *left == 0 {
                    let mut crlf = String::new();
                    self.inner.read_line(&mut crlf)?;
                }
                Ok(n)
            }
        }
    }
}

/// Тело ответа приложения потоком (шлюз Gitea, code_gitea.rs): по длине, частями или до закрытия, пока `alive`.
pub(crate) fn body_stream(
    reader: BufReader<TcpStream>,
    chunked: bool,
    length: Option<u64>,
    alive: Arc<dyn Fn() -> bool + Send + Sync>,
    lease: crate::supervisor::Lease,
) -> Box<dyn Read + Send> {
    let mode = if chunked {
        Framing::Chunked {
            left: 0,
            done: false,
        }
    } else if let Some(n) = length {
        Framing::Length(n)
    } else {
        Framing::Close
    };
    Box::new(Body {
        inner: reader,
        mode,
        alive,
        _lease: lease,
    })
}

fn proxy(
    app: &App,
    req: &Req,
    ident: &str,
    websocket: bool,
    session_key: String,
) -> Result<Resp, GwErr> {
    let (_, prefix) = app_path(&req.target).map_err(|e| bad(&e))?;
    let manager = crate::supervisor::manager(app);
    let lease = manager
        .lease(app, ident)
        .map_err(lease_err)?;
    let row = lease.row.clone();
    let port = row["port"].as_u64().unwrap_or(0);
    let raw_path = req.target.split('?').next().unwrap_or("");
    let query = req.target.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut path = if row["prefix"] == json!(true) {
        raw_path.to_string()
    } else {
        format!("/{}", &raw_path[prefix.len()..])
    };
    if !query.is_empty() {
        path.push('?');
        path.push_str(query);
    }
    if req.header("Transfer-Encoding").is_some() || req.header_all("Content-Length").len() > 1 {
        return Err(reply(
            400,
            "Передача частями и повторная длина запроса не поддерживаются",
        ));
    }
    let raw_length = req.header("Content-Length").unwrap_or("0");
    if raw_length.is_empty()
        || raw_length.len() > 10
        || !raw_length.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(reply(400, "Неверная длина запроса"));
    }
    let length: u64 = raw_length.parse().unwrap_or(0);
    if length > 40 * 1024 * 1024 {
        return Err(reply(413, "Запрос больше 40 МБ"));
    }
    if websocket && (req.method != "GET" || length > 0) {
        return Err(reply(400, "Неверный запрос WebSocket"));
    }
    if req.body.len() as u64 != length {
        return Err(reply(400, "Тело запроса не получено целиком"));
    }
    // заголовки запроса к приложению (`_app_headers`)
    let tokens: Vec<String> = req
        .h("Connection")
        .split(',')
        .map(|t| t.trim().to_lowercase())
        .collect();
    let mut headers: Vec<(String, String)> = req
        .headers()
        .iter()
        .filter(|(k, _)| {
            let l = k.to_lowercase();
            REQUEST_HEADERS.contains(&l.as_str()) && !tokens.contains(&l)
        })
        .cloned()
        .collect();
    headers.push(("Host".into(), format!("127.0.0.1:{port}")));
    headers.push((
        "X-Forwarded-Prefix".into(),
        prefix.trim_end_matches('/').to_string(),
    ));
    headers.push(("Origin".into(), format!("http://127.0.0.1:{port}")));
    if row.get("install").and_then(|v| v.as_str()) == Some("jupyter-venv") {
        headers.push(("Authorization".into(), format!("token {}", lease.token)));
    }
    headers.push((
        "Connection".into(),
        if websocket { "Upgrade" } else { "close" }.into(),
    ));
    if websocket {
        headers.push(("Upgrade".into(), "websocket".into()));
    }
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port as u16));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(20))
        .map_err(net)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(20)));
    let mut head = format!("{} {path} HTTP/1.1\r\n", req.method);
    for (k, v) in &headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if length > 0 || matches!(req.method.as_str(), "POST" | "PUT" | "PATCH") {
        head.push_str(&format!("Content-Length: {length}\r\n"));
    }
    head.push_str("\r\n");
    let latin1: Vec<u8> = head
        .chars()
        .map(|c| if (c as u32) < 256 { c as u8 } else { b'?' })
        .collect();
    stream
        .write_all(&latin1)
        .and_then(|_| stream.write_all(&req.body))
        .map_err(net)?;
    let mut reader = BufReader::with_capacity(64 * 1024, stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(net)?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .filter(|_| status_line.starts_with("HTTP/1."))
        .ok_or_else(|| {
            let class = if status_line.is_empty() { "RemoteDisconnected" } else { "BadStatusLine" };
            GwErr(502, "bad status line".into(), class)
        })?;
    let mut up_headers: Vec<(String, String)> = vec![];
    loop {
        let mut raw = vec![];
        reader
            .read_until(b'\n', &mut raw)
            .map_err(net)?;
        let line: String = raw.iter().map(|&b| b as char).collect();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if up_headers.len() > 200 {
            return Err(GwErr(502, "too many headers".into(), "HTTPException"));
        }
        if let Some((k, v)) = line.split_once(':') {
            up_headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let get = |name: &str| {
        up_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    if !lease.still_owned() || crate::exec::halted(app) {
        return Err(GwErr(
            409,
            "Собственное приложение завершилось или остановлено".into(),
            "AppError",
        ));
    }
    if websocket && status == 101 {
        if get("Sec-WebSocket-Accept") != ws_accept(req.h("Sec-WebSocket-Key"))
            || !get("Upgrade").eq_ignore_ascii_case("websocket")
        {
            return Err(bad("Приложение не подтвердило соединение WebSocket"));
        }
    } else if status == 101 {
        return Err(bad("Неожиданное переключение протокола"));
    }
    let conn_tokens: Vec<String> = get("Connection")
        .split(',')
        .map(|t| t.trim().to_lowercase())
        .collect();
    let chunked = get("Transfer-Encoding").to_lowercase().contains("chunked");
    let content_length = get("Content-Length").parse::<u64>().ok();
    let mut r = Resp::new(status);
    for (name, value) in &up_headers {
        let lower = name.to_lowercase();
        if HOP_HEADERS.contains(&lower.as_str())
            || conn_tokens.contains(&lower)
            || lower.starts_with("access-control-")
        {
            continue;
        }
        let mut value = value.clone();
        if lower == "location" {
            value = app_location(&value, port, &prefix, &path).map_err(|e| bad(&e))?;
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
        if lower == "content-length" && status == 101 {
            continue;
        }
        r.add(name, value);
    }
    if status == 101 {
        r.add("Upgrade", "websocket");
        r.add("Connection", "Upgrade");
    } else {
        r.add("Connection", "close");
        r.add("Referrer-Policy", "no-referrer");
    }
    app.audit(
        "webapp_request",
        &req.peer,
        &format!("{ident} {} {status}", req.method),
        "super_admin",
    );
    let alive: Arc<dyn Fn() -> bool + Send + Sync> = {
        let target = req.target.clone();
        let headers = req.headers().to_vec();
        let peer = req.peer.clone();
        let (id, token) = (lease.id.clone(), lease.token.clone());
        let manager = manager.clone();
        Arc::new(move || {
            let Some(app) = crate::app::global() else {
                return false;
            };
            let probe = Req::new("GET", &target, headers.clone(), peer.clone(), false);
            let session = app.request_session(&probe, false);
            !crate::exec::halted(&app)
                && manager.is_ready(&id, &token)
                && session.is_some_and(|s| {
                    crate::util::str_or_empty(s.get("key")) == session_key
                        && is_super_admin_role(s.get("role").and_then(|v| v.as_str()))
                })
        })
    };
    if status == 101 {
        let pending = reader.buffer().to_vec();
        let upstream = reader.into_inner();
        let _ = upstream.set_read_timeout(None);
        let _ = upstream.set_write_timeout(None);
        let alive: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            let _keep = &lease;
            alive()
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
    let _ = reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(300)));
    let mode = if chunked {
        Framing::Chunked {
            left: 0,
            done: false,
        }
    } else if let Some(n) = content_length {
        Framing::Length(n)
    } else {
        Framing::Close
    };
    r.stream = Some(Box::new(Body {
        inner: reader,
        mode,
        alive,
        _lease: lease,
    }));
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(app_path("/x/echo/api?q=1").unwrap().0, "echo");
        assert!(app_path("/x/echo/../admin").is_err());
        assert!(app_path("/x/echo/%2e%2e/admin").is_err());
        assert!(app_path("/x/%65cho/").is_err());
        assert!(app_path("/x/Echo/").is_err());
        assert!(app_path("/x/echo").is_err());
        assert!(app_path("//evil/x/echo/").is_err());
    }

    #[test]
    fn locations() {
        assert_eq!(
            app_location("/next?q=1", 8897, "/x/echo/", "/redirect").unwrap(),
            "/x/echo/next?q=1"
        );
        assert_eq!(
            app_location("/x/echo/a", 8897, "/x/echo/", "/x/echo/b").unwrap(),
            "/x/echo/a"
        );
        for bad in [
            "https://evil.invalid/a",
            "//evil.invalid/a",
            "http://127.0.0.1:8765/api",
            "/../../api",
        ] {
            assert!(app_location(bad, 8897, "/x/echo/", "/").is_err(), "{bad}");
        }
        assert_eq!(
            ws_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }
}
