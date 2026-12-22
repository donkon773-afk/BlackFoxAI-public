//! HTTP/1.1 узла хаба на потоках, как `http.server.BaseHTTPRequestHandler` (protocol_version HTTP/1.1,
//! keep-alive, у всех ответов Content-Length или chunked).
//!
//! Чтение со сроком (`_DeadlineReader`, C3): пока срок взведён, каждое чтение ждёт не дольше остатка срока
//! и раз в `poll` проверяет, не вытеснено ли соединение из ожидающих. Без select(): только таймауты сокета.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// Поток соединения: открытый TCP или TLS контура поверх него.
pub trait Stream: Read + Write + Send {
    fn tcp(&self) -> &TcpStream;
}

impl Stream for TcpStream {
    fn tcp(&self) -> &TcpStream {
        self
    }
}

impl Stream for rustls::StreamOwned<rustls::ServerConnection, TcpStream> {
    fn tcp(&self) -> &TcpStream {
        &self.sock
    }
}

pub fn timed_out(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

/// Соединение с буфером чтения.
pub struct Conn {
    pub s: Box<dyn Stream>,
    buf: Vec<u8>,
    deadline: Option<Instant>,
    poll: Duration,
    recv: Duration,
}

/// Отказ разбора запроса: код ответа и текст (или None — просто закрыть).
#[derive(Debug)]
pub enum ReadErr {
    Closed,
    Timeout,
    Bad(u16, &'static str),
    Io(io::Error),
}

impl From<io::Error> for ReadErr {
    fn from(e: io::Error) -> Self {
        if timed_out(&e) {
            ReadErr::Timeout
        } else {
            ReadErr::Io(e)
        }
    }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    /// Путь с запросом ровно как в строке запроса (`self.path`).
    pub target: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
}

impl Request {
    /// Первый заголовок с этим именем (`self.headers.get`).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    /// Пустой заголовок — как отсутствующий (`headers.get(...) or ""`).
    pub fn h(&self, name: &str) -> &str {
        self.header(name).unwrap_or("")
    }
    /// Путь без запроса (`urlparse(self.path).path`).
    pub fn path(&self) -> &str {
        let t = self.target.as_str();
        let t = t.split(['?', '#']).next().unwrap_or("");
        // абсолютная форма (`GET http://host/path`) — путь после хоста
        if let Some(rest) = t.strip_prefix("http://").or_else(|| t.strip_prefix("https://")) {
            return rest.find('/').map_or("", |i| &rest[i..]);
        }
        t
    }
    pub fn query(&self) -> &str {
        self.target
            .split_once('?')
            .map(|(_, q)| q.split('#').next().unwrap_or(""))
            .unwrap_or("")
    }
    /// Первое значение параметра запроса (`parse_qs(...)[name][0]`), без пустых значений.
    pub fn query_value(&self, name: &str) -> Option<String> {
        for part in self.query().split(['&', ';']) {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            if pct_decode(k) == name && !v.is_empty() {
                return Some(pct_decode(v));
            }
        }
        None
    }
}

/// Раскодировать %XX и «+» (`urllib.parse.unquote_plus`).
pub fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `urllib.parse.unquote` (без «+»).
pub fn unquote(s: &str) -> String {
    pct_decode(&s.replace('+', "%2B"))
}

const MAX_HEAD: usize = 64 * 1024;

impl Conn {
    pub fn new(s: Box<dyn Stream>, poll: Duration, recv: Duration) -> Self {
        Self {
            s,
            buf: Vec::new(),
            deadline: None,
            poll,
            recv,
        }
    }

    /// Взвести срок чтения (`_DeadlineReader.arm`); None — обычный таймаут одного чтения.
    pub fn arm(&mut self, d: Option<Duration>) {
        self.deadline = d.map(|d| Instant::now() + d);
    }

    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    /// Прочитать ещё кусок в буфер. 0 — соединение закрыто.
    fn fill(&mut self, cancel: &dyn Fn() -> bool) -> io::Result<usize> {
        let mut tmp = [0u8; 16 * 1024];
        loop {
            let wait = match self.deadline {
                Some(d) => {
                    let now = Instant::now();
                    if now >= d || cancel() {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "срок чтения запроса истёк"));
                    }
                    (d - now).min(self.poll).max(Duration::from_millis(1))
                }
                None => self.recv,
            };
            let _ = self.s.tcp().set_read_timeout(Some(wait));
            match self.s.read(&mut tmp) {
                Ok(n) => {
                    self.buf.extend_from_slice(&tmp[..n]);
                    return Ok(n);
                }
                Err(e) if timed_out(&e) && self.deadline.is_some() => continue,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Дождаться первого байта запроса (данные keep-alive могли уже лежать в буфере). -> false — закрыть.
    pub fn first_byte(&mut self, cancel: &dyn Fn() -> bool) -> bool {
        if !self.buf.is_empty() {
            return true;
        }
        matches!(self.fill(cancel), Ok(n) if n > 0)
    }

    /// Строка запроса и заголовки.
    pub fn read_head(&mut self, cancel: &dyn Fn() -> bool) -> Result<Request, ReadErr> {
        let end = loop {
            if let Some(i) = find_head_end(&self.buf) {
                break i;
            }
            if self.buf.len() > MAX_HEAD {
                return Err(ReadErr::Bad(431, "Request Header Fields Too Large"));
            }
            if self.fill(cancel)? == 0 {
                return Err(ReadErr::Closed);
            }
        };
        let (head_len, sep) = end;
        let raw: Vec<u8> = self.buf.drain(..head_len + sep).collect();
        let text = String::from_utf8_lossy(&raw[..head_len]).into_owned();
        let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
        let line = lines.next().unwrap_or("");
        let words: Vec<&str> = line.split_whitespace().collect();
        let (method, target, version) = match words.as_slice() {
            [m, t, v] => (m.to_string(), t.to_string(), v.to_string()),
            [m, t] => (m.to_string(), t.to_string(), "HTTP/0.9".to_string()),
            _ => return Err(ReadErr::Bad(400, "Bad request syntax")),
        };
        if !version.starts_with("HTTP/") {
            return Err(ReadErr::Bad(400, "Bad request version"));
        }
        if version != "HTTP/1.1" && version != "HTTP/1.0" {
            return Err(ReadErr::Bad(505, "Invalid HTTP version"));
        }
        let mut headers = vec![];
        for l in lines {
            if l.is_empty() {
                continue;
            }
            match l.split_once(':') {
                Some((k, v)) if !k.trim().is_empty() => {
                    headers.push((k.trim().to_string(), v.trim().to_string()))
                }
                _ => return Err(ReadErr::Bad(400, "Bad header")),
            }
            if headers.len() > 100 {
                return Err(ReadErr::Bad(431, "Too many headers"));
            }
        }
        Ok(Request {
            method,
            target,
            version,
            headers,
        })
    }

    /// Ровно `n` байт тела (с текущим сроком или обычным таймаутом).
    pub fn read_body(&mut self, n: usize) -> io::Result<Vec<u8>> {
        while self.buf.len() < n {
            if self.fill(&|| false)? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "обрыв тела"));
            }
        }
        Ok(self.buf.drain(..n).collect())
    }

    /// Прочитать и выбросить до `n` байт. -> сколько прочитано.
    pub fn discard(&mut self, n: usize) -> usize {
        let mut got = 0;
        while got < n {
            if self.buf.is_empty() {
                match self.fill(&|| false) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            let take = self.buf.len().min(n - got);
            self.buf.drain(..take);
            got += take;
        }
        got
    }

    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let _ = self.s.tcp().set_write_timeout(Some(self.recv));
        self.s.write_all(data)?;
        self.s.flush()
    }
}

/// Конец заголовков: (длина заголовков, длина разделителя).
fn find_head_end(b: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\n' {
            if b.get(i + 1) == Some(&b'\n') {
                return Some((i, 2));
            }
            if b.get(i + 1) == Some(&b'\r') && b.get(i + 2) == Some(&b'\n') {
                return Some((i, 3));
            }
        }
        i += 1;
    }
    None
}

pub fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        206 => "Partial Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        411 => "Length Required",
        413 => "Request Entity Too Large",
        421 => "Misdirected Request",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

/// Строка состояния и заголовки ответа.
pub fn head(code: u16, server: &str, headers: &[(&str, String)]) -> Vec<u8> {
    let mut h = format!("HTTP/1.1 {code} {}\r\nServer: {server}\r\n", reason(code));
    for (k, v) in headers {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str("\r\n");
    h.into_bytes()
}

/// Сырой 503 без слота (`Handler._busy`).
pub const BUSY: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Ответ ошибки разбора (`send_error`): HTML, как у BaseHTTPRequestHandler.
pub fn error_page(code: u16, msg: &str, server: &str) -> Vec<u8> {
    let body = format!(
        "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <title>Error response</title>\n    </head>\n    <body>\n        <h1>Error response</h1>\n        <p>Error code: {code}</p>\n        <p>Message: {msg}.</p>\n    </body>\n</html>\n"
    );
    let mut out = head(
        code,
        server,
        &[
            ("Connection", "close".into()),
            ("Content-Type", "text/html;charset=utf-8".into()),
            ("Content-Length", body.len().to_string()),
        ],
    );
    out.extend_from_slice(body.as_bytes());
    out
}
