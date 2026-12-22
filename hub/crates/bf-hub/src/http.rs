//! Запрос и ответ хаба: заголовки как у Python `BaseHTTPRequestHandler` (latin-1), страницы ошибок `send_error`,
//! JSON-ответ `_json`.

use serde_json::Value;

pub struct Req {
    pub method: String,
    /// цель запроса как пришла (`self.path`): путь и query
    pub target: String,
    /// путь без query (`urlsplit(self.path).path`), не раскодированный
    pub path: String,
    pub query: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// тело не прочитано: длина неверна или больше предела (ответ 400/413 — в обработчике)
    pub body_error: Option<BodyError>,
    pub peer: String,
    pub tls: bool,
    /// запрос пришёл по порту контура Shield (`ShieldRequestHandler.shield`)
    pub shield: bool,
    /// сертификат клиента контура (DER) и его личность (CN); пусто — клиент без сертификата (браузер, новый узел)
    pub shield_der: Vec<u8>,
    pub shield_peer: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyError {
    TransferEncoding,
    DuplicateLength,
    BadLength,
    TooLarge,
    Incomplete,
}

pub const MAX_BODY: u64 = 40 * 1024 * 1024;

impl Req {
    pub fn new(
        method: &str,
        target: &str,
        headers: Vec<(String, String)>,
        peer: String,
        tls: bool,
    ) -> Req {
        let (path, query) = split_target(target);
        Req {
            method: method.to_string(),
            target: target.to_string(),
            path,
            query,
            headers,
            body: vec![],
            body_error: None,
            peer,
            tls,
            shield: false,
            shield_der: vec![],
            shield_peer: String::new(),
        }
    }

    /// Первый заголовок с этим именем (без учёта регистра).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn h(&self, name: &str) -> &str {
        self.header(name).unwrap_or("")
    }

    pub fn header_all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    /// `parse_qs(query)`: значения параметра (пустые отбрасываются, как у Python по умолчанию).
    pub fn q(&self, name: &str) -> Vec<String> {
        parse_qs(&self.query, name)
    }

    /// Первое значение параметра или "".
    pub fn q1(&self, name: &str) -> String {
        self.q(name).into_iter().next().unwrap_or_default()
    }
}

/// `urlsplit(target)`: путь и query. Цель вида `http://host/p` (прокси-форма) — путь берётся из неё.
pub fn split_target(target: &str) -> (String, String) {
    let t = target.split('#').next().unwrap_or("");
    let t = if let Some(rest) = t
        .strip_prefix("http://")
        .or_else(|| t.strip_prefix("https://"))
    {
        match rest.find('/') {
            Some(i) => &rest[i..],
            None => "",
        }
    } else {
        t
    };
    match t.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (t.to_string(), String::new()),
    }
}

fn unquote_plus(s: &str) -> String {
    crate::routes::unquote(&s.replace('+', " "))
}

pub fn parse_qs(query: &str, name: &str) -> Vec<String> {
    query
        .split('&')
        .filter_map(|part| {
            let (k, v) = part.split_once('=')?;
            (unquote_plus(k) == name && !v.is_empty()).then(|| unquote_plus(v))
        })
        .collect()
}

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub close: bool,
    /// Тело — отрезок уже открытого (и проверенного) файла: начало, длина. Сетевой слой отдаёт его кусками,
    /// не читая целиком в память (`shutil.copyfileobj` в Python). Если задано, `body` не используется.
    pub file: Option<Box<(std::fs::File, u64, u64)>>,
    /// Тело — поток (ответ приложения за шлюзом /x/): читается порциями в отдельном потоке, пока не кончится.
    pub stream: Option<Box<dyn std::io::Read + Send>>,
    /// Ответ 101: после него соединение клиента связывается с `upstream` (WebSocket за шлюзом /x/).
    pub tunnel: Option<Box<Tunnel>>,
}

/// Туннель после 101: сокет приложения, байты, уже прочитанные из него вместе с заголовками, и проверка, что
/// туннель ещё разрешён (сессия, kill-switch, приложение) — раз в 250 мс; `false` закрывает оба конца.
pub struct Tunnel {
    pub upstream: std::net::TcpStream,
    pub pending: Vec<u8>,
    pub alive: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Resp {
    pub fn new(status: u16) -> Resp {
        Resp {
            status,
            headers: vec![],
            body: vec![],
            close: false,
            file: None,
            stream: None,
            tunnel: None,
        }
    }

    /// Ответ с телом из файла: `Content-Length` ставится по длине отрезка.
    pub fn file_range(status: u16, ctype: &str, f: std::fs::File, start: u64, len: u64) -> Resp {
        let mut r = Resp::new(status).header("Content-Type", ctype);
        r.add("Content-Length", len.to_string());
        r.file = Some(Box::new((f, start, len)));
        r
    }

    pub fn header(mut self, k: &str, v: impl Into<String>) -> Resp {
        self.headers.push((k.to_string(), v.into()));
        self
    }

    pub fn add(&mut self, k: &str, v: impl Into<String>) {
        self.headers.push((k.to_string(), v.into()));
    }

    pub fn has(&self, k: &str) -> bool {
        self.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(k))
    }

    /// `_send_bytes(body, ctype, code)`.
    pub fn bytes(status: u16, ctype: &str, body: Vec<u8>) -> Resp {
        let mut r = Resp::new(status).header("Content-Type", ctype);
        r.add("Content-Length", body.len().to_string());
        r.body = body;
        r
    }

    /// `_json(data, code)`.
    pub fn json(status: u16, v: &Value) -> Resp {
        Resp::bytes(
            status,
            "application/json; charset=utf-8",
            crate::util::dumps(v).into_bytes(),
        )
    }

    pub fn closing(mut self) -> Resp {
        self.close = true;
        self
    }
}

/// `send_error(code, message)` Python 3.12: HTML-страница, Connection: close.
pub fn send_error(code: u16, message: Option<&str>) -> Resp {
    let (short, explain) = reason(code);
    let message = message.unwrap_or(short);
    let mut r = Resp::new(code);
    r.close = true;
    r.add("Connection", "close");
    if code >= 200 && code != 204 && code != 304 {
        let body = format!(
            "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <title>Error response</title>\n    </head>\n    <body>\n        <h1>Error response</h1>\n        <p>Error code: {code}</p>\n        <p>Message: {}.</p>\n        <p>Error code explanation: {code} - {}.</p>\n    </body>\n</html>\n",
            html_escape(message),
            html_escape(explain)
        );
        r.add("Content-Type", "text/html;charset=utf-8");
        r.add("Content-Length", body.len().to_string());
        r.body = body.into_bytes();
    }
    r
}

/// `html.escape(s, quote=False)` — так `send_error` экранирует текст.
pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Краткий и длинный текст кода (http.HTTPStatus).
pub fn reason(code: u16) -> (&'static str, &'static str) {
    match code {
        200 => ("OK", "Request fulfilled, document follows"),
        204 => ("No Content", "Request fulfilled, nothing follows"),
        301 => ("Moved Permanently", "Object moved permanently -- see URI list"),
        304 => ("Not Modified", "Document has not changed since given time"),
        307 => ("Temporary Redirect", "Object moved temporarily -- see URI list"),
        400 => ("Bad Request", "Bad request syntax or unsupported method"),
        401 => ("Unauthorized", "No permission -- see authorization schemes"),
        403 => ("Forbidden", "Request forbidden -- authorization will not help"),
        404 => ("Not Found", "Nothing matches the given URI"),
        405 => ("Method Not Allowed", "Specified method is invalid for this resource"),
        408 => ("Request Timeout", "Request timed out; try again later"),
        411 => ("Length Required", "Client must specify Content-Length"),
        413 => ("Content Too Large", "Content is too large"),
        414 => ("URI Too Long", "URI is too long"),
        415 => ("Unsupported Media Type", "Entity body in unsupported format"),
        421 => ("Misdirected Request", "Server is not able to produce a response"),
        423 => ("Locked", ""),
        429 => ("Too Many Requests", "The user has sent too many requests in a given amount of time (\"rate limiting\")"),
        431 => ("Request Header Fields Too Large", "The server is unwilling to process the request because its header fields are too large"),
        500 => ("Internal Server Error", "Server got itself in trouble"),
        501 => ("Not Implemented", "Server does not support this operation"),
        502 => ("Bad Gateway", "Invalid responses from another server/proxy"),
        503 => ("Service Unavailable", "The server cannot process the request due to a high load"),
        504 => ("Gateway Timeout", "The gateway server did not receive a timely response"),
        _ => ("", ""),
    }
}

/// Заголовки CSP и прочие (ADR L6) для ответа на путь — `security_headers(path)`.
pub fn security_headers(path: &str, sec: &serde_json::Map<String, Value>) -> Vec<(String, String)> {
    const SELF_FRAMED: [&str; 4] = ["/lab/", "/atlas/", "/agents/", "/app/"];
    const SANDBOXED: [&str; 2] = ["/atlas/", "/agents/"];
    const SANDBOX_EXEMPT: [&str; 0] = [];
    const SANDBOX: &str = "sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox allow-downloads allow-modals allow-forms";
    if path.starts_with("/x/") {
        // шлюз собственных веб-приложений (hub_parts/32_app_gateway.py `security_headers`)
        return vec![
            (
                "Content-Security-Policy".into(),
                "frame-ancestors 'self'; object-src 'none'".into(),
            ),
            ("X-Frame-Options".into(), "SAMEORIGIN".into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
            ("Referrer-Policy".into(), "no-referrer".into()),
        ];
    }
    let web = crate::util::obj(sec.get("web"));
    let framed = path == "/lab" || SELF_FRAMED.iter().any(|p| path.starts_with(p));
    let fonts = framed;
    let extra_fa = csp_list(web, "frame_ancestors");
    let ancestors = if framed {
        std::iter::once("'self'".to_string())
            .chain(extra_fa.iter().filter(|x| *x != "'self'").cloned())
            .collect::<Vec<_>>()
            .join(" ")
    } else if extra_fa.is_empty() {
        "'none'".to_string()
    } else {
        extra_fa.join(" ")
    };
    let mut connect = vec!["'self'".to_string()];
    connect.extend(csp_list(web, "csp_extra_connect"));
    if path.starts_with("/atlas/") {
        connect.push("http://127.0.0.1:*".into());
        connect.push("http://localhost:*".into());
    }
    let script_enforce = web.get("csp_script_enforce") == Some(&Value::Bool(true));
    let mut csp = vec![
        "default-src 'self'".to_string(),
        format!(
            "script-src 'self'{}",
            if script_enforce {
                ""
            } else {
                " 'unsafe-inline'"
            }
        ),
        "img-src 'self' data: blob:".to_string(),
        format!(
            "style-src 'self' 'unsafe-inline'{}",
            if fonts {
                " https://fonts.googleapis.com"
            } else {
                ""
            }
        ),
        format!(
            "font-src 'self' data:{}",
            if fonts {
                " https://fonts.gstatic.com"
            } else {
                ""
            }
        ),
        format!("connect-src {}", connect.join(" ")),
        format!("frame-ancestors {ancestors}"),
        "base-uri 'none'".to_string(),
        "form-action 'self'".to_string(),
        "object-src 'none'".to_string(),
    ];
    if SANDBOXED.iter().any(|p| path.starts_with(p))
        && !SANDBOX_EXEMPT.iter().any(|p| path.starts_with(p))
    {
        csp.push(SANDBOX.to_string());
    }
    let mut out = vec![("Content-Security-Policy".to_string(), csp.join("; "))];
    if !script_enforce {
        out.push((
            "Content-Security-Policy-Report-Only".into(),
            "script-src 'self'; object-src 'none'; base-uri 'none'".into(),
        ));
    }
    out.push(("X-Content-Type-Options".into(), "nosniff".into()));
    out.push(("Referrer-Policy".into(), "no-referrer".into()));
    if framed {
        out.push(("X-Frame-Options".into(), "SAMEORIGIN".into()));
    } else if extra_fa.is_empty() {
        out.push(("X-Frame-Options".into(), "DENY".into()));
    }
    out
}

/// `_csp_list(key)`: только корректные источники, не больше 20.
fn csp_list(web: &serde_json::Map<String, Value>, key: &str) -> Vec<String> {
    let Some(Value::Array(v)) = web.get(key) else {
        return vec![];
    };
    v.iter()
        .filter_map(Value::as_str)
        .filter(|x| csp_source_ok(x))
        .take(20)
        .map(String::from)
        .collect()
}

fn csp_source_ok(x: &str) -> bool {
    if x == "'self'" || x == "'none'" {
        return true;
    }
    let rest = ["https://", "http://", "wss://", "ws://"]
        .iter()
        .find_map(|p| x.strip_prefix(p));
    match rest {
        Some(r) => {
            let n = r.chars().count();
            (1..=200).contains(&n)
                && r.chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".-[]:*".contains(c))
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qs_and_target() {
        assert_eq!(
            split_target("/a/b?x=1&y=%D0%96#f"),
            ("/a/b".into(), "x=1&y=%D0%96".into())
        );
        assert_eq!(parse_qs("x=1&y=%D0%96&x=2&z=", "x"), vec!["1", "2"]);
        assert_eq!(parse_qs("y=%D0%96+a", "y"), vec!["Ж a"]);
        assert!(parse_qs("z=", "z").is_empty());
    }

    #[test]
    fn csp() {
        let sec = serde_json::json!({"web": {"frame_ancestors": ["https://ok.example", "bad;x"]}});
        let h = security_headers("/", sec.as_object().unwrap());
        assert!(h[0].1.contains("frame-ancestors https://ok.example;"));
        assert!(!h.iter().any(|(k, _)| k == "X-Frame-Options"));
        let h = security_headers("/atlas/x.html", serde_json::Map::new().as_object_ref());
        assert!(h[0].1.ends_with(" allow-forms"));
        assert_eq!(h.last().unwrap().1, "SAMEORIGIN");
    }

    trait AsRef2 {
        fn as_object_ref(&self) -> &serde_json::Map<String, Value>;
    }
    impl AsRef2 for serde_json::Map<String, Value> {
        fn as_object_ref(&self) -> &serde_json::Map<String, Value> {
            self
        }
    }
}
