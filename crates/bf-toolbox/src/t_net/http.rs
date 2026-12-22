//! Запрос HEAD по HTTP/1.1, как его шлёт `urllib`: своё подключение на каждый шаг, тело не читается.

use std::io::{ErrorKind, Read, Write};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use serde_json::json;

use super::{connect, elapsed, host::to_ascii, reason, seconds, tls};
use crate::py::clip;
use crate::t_dev::{strip, url};
use crate::{Out, Res, A};

const MAX_LINE: usize = 65_536;
const MAX_HEADERS: usize = 100;

/// `_url`: только http и https с узлом и без пароля; этой же проверке подлежит каждое перенаправление.
fn checked(value: &str) -> Result<String, String> {
    let value = strip(value);
    if value.chars().any(|c| c < ' ') {
        return Err("URL содержит служебные символы".into());
    }
    let bad = |e: String| format!("Неверный URL: {}", clip(&e, 180));
    let u = url::split(value, "").map_err(bad)?;
    u.port().map_err(bad)?;
    if !matches!(&*u.scheme, "http" | "https") || u.host().is_none() {
        return Err("Разрешены только абсолютные адреса http:// и https://".into());
    }
    if u.login().is_some() {
        return Err("Логин и пароль в URL не поддерживаются".into());
    }
    Ok(value.into())
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
}

impl Answer {
    fn get(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// Куда подключаться и что запросить.
struct Target {
    secure: bool,
    /// Узел с портом, как в адресе: заголовок Host.
    authority: String,
    host: String,
    port: u16,
    path: String,
}

fn target(url: &str) -> Result<Target, String> {
    // схема и узел уже проверены в `checked`
    let (scheme, rest) = url.split_once(':').unwrap_or(("", url));
    let secure = scheme.eq_ignore_ascii_case("https");
    let rest = rest.split('#').next().unwrap_or("");
    let rest = rest.strip_prefix("//").ok_or("в адресе нет узла")?;
    let (authority, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let path = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
    let authority = percent_encoding::percent_decode_str(authority).decode_utf8_lossy().into_owned();
    let (mut host, mut port) = (authority.as_str(), if secure { 443 } else { 80 });
    if let Some(i) = authority.rfind(':').filter(|i| authority.rfind(']').is_none_or(|j| *i > j)) {
        host = &authority[..i];
        if i + 1 < authority.len() {
            let digits = &authority[i + 1..];
            let good = digits.bytes().all(|c| c.is_ascii_digit());
            port = digits.parse().ok().filter(|_| good).ok_or("неверный номер порта")?;
        }
    }
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host).to_string();
    let control = |s: &str| s.chars().any(|c| c <= ' ' || c == '\x7f');
    if control(&authority) || control(&path) {
        return Err("в адресе есть пробел или служебный символ: замените его на %20 или уберите".into());
    }
    if !path.is_ascii() {
        return Err("ordinal not in range(128)".into());
    }
    if authority.chars().any(|c| c as u32 > 255) {
        return Err("ordinal not in range(256)".into());
    }
    // как и urllib, разделители IDNA и пустые метки — ошибка до обращения к DNS
    let host = to_ascii(&host).ok_or("label empty or too long")?;
    Ok(Target { secure, authority, host, port, path })
}

trait Duplex: Read + Write {}
impl<T: Read + Write> Duplex for T {}

fn request(url: &str, timeout: Duration, tls: &dyn Fn() -> Result<rustls::ClientConfig, String>) -> Result<Answer, String> {
    let t = target(url)?;
    let sock = connect(&t.host, t.port, timeout)?;
    let mut stream: Box<dyn Duplex> = if t.secure {
        let mut config = tls()?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Box::new(tls::handshake(&t.host, sock, timeout, config).map_err(tls::Failure::text)?)
    } else {
        Box::new(sock)
    };
    let head = format!(
        "HEAD {} HTTP/1.1\r\nAccept-Encoding: identity\r\nHost: {}\r\nUser-Agent: BlackFox-Toolbox/1.0\r\nAccept: */*\r\n\
         Connection: close\r\n\r\n",
        t.path, t.authority
    );
    // заголовки HTTP — в latin-1
    let head: Vec<u8> = head.chars().map(|c| c as u8).collect();
    stream.write_all(&head).and_then(|_| stream.flush()).map_err(|e| reason(&e))?;
    read_answer(&mut std::io::BufReader::new(stream))
}

/// Строка вместе с переводом; пустая — соединение закрыто.
fn line(from: &mut impl Read) -> Result<Vec<u8>, String> {
    let (mut out, mut c) = (vec![], [0]);
    while out.last() != Some(&b'\n') {
        match from.read(&mut c) {
            Ok(0) => break,
            Ok(_) => out.push(c[0]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            // сервер закрыл TLS без прощания
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(reason(&e)),
        }
        if out.len() > MAX_LINE {
            return Err("сервер прислал слишком длинную строку".into());
        }
    }
    Ok(out)
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|c| *c as char).collect()
}

fn status(first: &str) -> Option<u16> {
    let mut parts = first.split_whitespace();
    parts.next().filter(|v| v.starts_with("HTTP/1.") || *v == "HTTP/0.9")?;
    parts.next()?.parse().ok().filter(|s| (100..=999).contains(s))
}

fn read_answer(from: &mut impl Read) -> Result<Answer, String> {
    loop {
        let first = line(from)?;
        if first.is_empty() {
            return Err("Remote end closed connection without response".into());
        }
        let status = status(&latin1(&first)).ok_or("сервер ответил не по протоколу HTTP")?;
        let mut raw = vec![];
        for n in 1.. {
            if n > MAX_HEADERS {
                return Err("сервер прислал слишком много заголовков".into());
            }
            let l = line(from)?;
            if matches!(&l[..], b"\r\n" | b"\n" | b"") {
                break;
            }
            raw.extend(l);
        }
        // 100 Continue — ещё не ответ
        if status != 100 {
            return Ok(Answer { status, headers: headers(&latin1(&raw)) });
        }
    }
}

/// Правила `email.parser`: строка с отступом продолжает прежний заголовок, первая негодная строка кончает разбор.
fn headers(raw: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    let mut rest = raw;
    while !rest.is_empty() {
        let end = rest.find(['\r', '\n']).map_or(rest.len(), |i| i + if rest[i..].starts_with("\r\n") { 2 } else { 1 });
        let (l, tail) = rest.split_at(end);
        rest = tail;
        if l.starts_with([' ', '\t']) {
            if let Some((_, v)) = out.last_mut() {
                v.push_str(l);
            }
            continue;
        }
        match l.split_once(':') {
            Some((k, v)) if k.bytes().all(|c| c.is_ascii_graphic()) => {
                if !k.is_empty() {
                    out.push((k.into(), v.trim_start_matches([' ', '\t']).into()));
                }
            }
            _ => break,
        }
    }
    for (_, v) in &mut out {
        v.truncate(v.trim_end_matches(['\r', '\n']).len());
    }
    out
}

pub fn head(a: &A) -> Res {
    head_with(a.str("url"), seconds(a), a.int("redirects").unwrap_or(5) as usize, &tls::config)
}

pub fn head_with(
    source: &str,
    timeout: Duration,
    allowed: usize,
    tls: &dyn Fn() -> Result<rustls::ClientConfig, String>,
) -> Res {
    let failed = |e: String| format!("HEAD-запрос не выполнен: {}", clip(&e, 240));
    let mut current = checked(source)?;
    let (mut redirects, mut statuses) = (vec![], vec![]);
    let started = Instant::now();
    let answer = loop {
        let answer = request(&current, timeout, tls).map_err(failed)?;
        statuses.push(answer.status);
        let location = answer.get("Location").filter(|l| !l.is_empty());
        let Some(location) = location.filter(|_| matches!(answer.status, 301 | 302 | 303 | 307 | 308)) else {
            break answer;
        };
        let next = url::join(&current, location).map_err(failed)?;
        if redirects.len() >= allowed {
            return Err(format!("Число перенаправлений больше разрешённого ({allowed})"));
        }
        let next = checked(&next)?;
        redirects.push(json!({"from": current, "to": next, "status": answer.status, "location": location}));
        current = next;
    };
    let ms = elapsed(started);
    let (mut named, mut rows) = (IndexMap::<&str, String>::new(), vec![]);
    for (k, v) in &answer.headers {
        let clean = clip(&v.replace(['\r', '\n'], " "), 2000);
        rows.push(vec![json!(clip(k, 200)), json!(clean)]);
        named.entry(k).and_modify(|old| *old += &format!(", {clean}")).or_insert(clean);
    }
    let chain = statuses.iter().map(u16::to_string).collect::<Vec<_>>().join(" → ");
    let text = format!(
        "Статус: {}\nИтоговый адрес: {current}\nЦепочка статусов: {chain}\nПеренаправлений: {}\nОбщее время: {ms:.1} мс\n\
         Тело не читалось.",
        answer.status,
        redirects.len()
    );
    let named: serde_json::Map<_, _> = named.into_iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    Ok(Out::text(text).table(&["Заголовок", "Значение"], rows).data(json!({"url": source, "final_url": current,
        "status": answer.status, "headers": named, "redirects": redirects, "statuses": statuses, "elapsed_ms": ms,
        "method": "HEAD", "body_read": false})))
}
