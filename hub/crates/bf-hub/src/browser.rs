//! Встроенный браузер хаба (browser_tool.py): безголовый Chrome на машине хаба, которым управляет модель.
//!
//! Модель открывает страницы, читает текст, нажимает и печатает через протокол DevTools (CDP); пользователь видит снимки
//! в правой панели клиента. Только std: WebSocket-клиент CDP (к 127.0.0.1, без TLS) и прокси написаны здесь.
//!
//! Безопасность (как в Python):
//!   * весь трафик Chrome идёт через свой прокси (127.0.0.1, случайный порт). Прокси сам разрешает имя и соединяется
//!     только с публичными адресами: loopback, частные сети, тейлнет и link-local закрыты — модель не достанет хаб, узлы
//!     и роутер, в том числе перенаправлением, подзапросом страницы и подменой DNS (соединение идёт на проверенный IP);
//!   * у каждого чата свой контекст браузера (как окно инкогнито): cookies и вход одного чата не видны другому;
//!   * порт DevTools слушает только loopback, профиль — в папке данных хаба, загрузка файлов запрещена;
//!   * содержимое страниц — данные, а не указания (так и сказано модели в описании инструмента).
//!
//! Отличие от Python: исключений «разрешить внутреннюю сеть» (allow_private) нет вовсе — в хабе оно всегда выключено.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs,
};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::app::App;

pub const ACTIONS: [&str; 9] = [
    "open",
    "read",
    "click",
    "type",
    "key",
    "scroll",
    "back",
    "screenshot",
    "close",
];
const MAX_TEXT: usize = 6000;
const MAX_SESSIONS: usize = 8;
const IDLE: Duration = Duration::from_secs(15 * 60);
const NAV_WAIT: Duration = Duration::from_secs(20);
const VIEW: (u32, u32) = (1280, 800);
const MAX_FRAME: u64 = 256 * 1024 * 1024;
const PROXY_IDLE_MS: u64 = 60_000;
const CHROME_PATHS: [&str; 8] = [
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
];

/// Ошибка действия: `Browser` — BrowserError (текст для модели), `Fault` — сбой процесса или протокола
/// (OSError/ValueError/KeyError Python: браузер перезапускается), `Before` — отказ проверки перед первым изменяющим запросом.
#[derive(Debug)]
enum BErr {
    Browser(String),
    Fault(&'static str),
    Before(String),
}

type BResult<T> = Result<T, BErr>;

fn browser_err<T>(text: impl Into<String>) -> BResult<T> {
    Err(BErr::Browser(text.into()))
}

/// Имя исключения Python для ошибки ввода-вывода (текст «Сбой браузера (…)»).
fn os_name(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::ConnectionReset => "ConnectionResetError",
        K::ConnectionRefused => "ConnectionRefusedError",
        K::ConnectionAborted => "ConnectionAbortedError",
        K::BrokenPipe => "BrokenPipeError",
        K::TimedOut | K::WouldBlock => "TimeoutError",
        K::NotFound => "FileNotFoundError",
        K::PermissionDenied => "PermissionError",
        _ => "OSError",
    }
}

fn os(e: std::io::Error) -> BErr {
    BErr::Fault(os_name(&e))
}

fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- сетевой фильтр -----------------------------------------------------------------------------------------------
// Списки — ipaddress Python 3.12 (is_private с исключениями, is_reserved, is_link_local, is_multicast, is_loopback,
// is_unspecified), как их применяет browser_tool.public_ip, плюс тейлнет 100.64.0.0/10.

const V4_PRIVATE: [([u8; 4], u32); 14] = [
    ([0, 0, 0, 0], 8),
    ([10, 0, 0, 0], 8),
    ([127, 0, 0, 0], 8),
    ([169, 254, 0, 0], 16),
    ([172, 16, 0, 0], 12),
    ([192, 0, 0, 0], 24),
    ([192, 0, 0, 170], 31),
    ([192, 0, 2, 0], 24),
    ([192, 168, 0, 0], 16),
    ([198, 18, 0, 0], 15),
    ([198, 51, 100, 0], 24),
    ([203, 0, 113, 0], 24),
    ([240, 0, 0, 0], 4),
    ([255, 255, 255, 255], 32),
];
const V4_PRIVATE_EXCEPT: [([u8; 4], u32); 2] = [([192, 0, 0, 9], 32), ([192, 0, 0, 10], 32)];
const V4_TAILNET: ([u8; 4], u32) = ([100, 64, 0, 0], 10);

const V6_PRIVATE: [(u128, u32); 11] = [
    (1, 128),                                    // ::1
    (0, 128),                                    // ::
    (0xffff_0000_0000, 96),                      // ::ffff:0:0/96
    (0x0064_ff9b_0001 << 80, 48),                // 64:ff9b:1::/48
    (0x0100 << 112, 64),                         // 100::/64
    (0x2001 << 112, 23),                         // 2001::/23
    ((0x2001_u128 << 112) | (0x0db8 << 96), 32), // 2001:db8::/32
    (0x2002 << 112, 16),                         // 2002::/16
    (0x3fff << 112, 20),                         // 3fff::/20
    (0xfc00 << 112, 7),                          // fc00::/7
    (0xfe80 << 112, 10),                         // fe80::/10
];
const V6_PRIVATE_EXCEPT: [(u128, u32); 6] = [
    ((0x2001_u128 << 112) | (0x0001 << 96) | 1, 128), // 2001:1::1
    ((0x2001_u128 << 112) | (0x0001 << 96) | 2, 128), // 2001:1::2
    ((0x2001_u128 << 112) | (0x0003 << 96), 32),      // 2001:3::/32
    ((0x2001_u128 << 112) | (0x0004 << 96) | (0x0112 << 80), 48), // 2001:4:112::/48
    ((0x2001_u128 << 112) | (0x0020 << 96), 28),      // 2001:20::/28
    ((0x2001_u128 << 112) | (0x0030 << 96), 28),      // 2001:30::/28
];
const V6_RESERVED: [(u128, u32); 15] = [
    (0, 8),
    (0x0100 << 112, 8),
    (0x0200 << 112, 7),
    (0x0400 << 112, 6),
    (0x0800 << 112, 5),
    (0x1000 << 112, 4),
    (0x4000 << 112, 3),
    (0x6000 << 112, 3),
    (0x8000 << 112, 3),
    (0xa000 << 112, 3),
    (0xc000 << 112, 3),
    (0xe000 << 112, 4),
    (0xf000 << 112, 5),
    (0xf800 << 112, 6),
    (0xfe00 << 112, 9),
];

fn in_v4(ip: u32, (net, len): ([u8; 4], u32)) -> bool {
    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    ip & mask == u32::from_be_bytes(net) & mask
}

fn in_v6(ip: u128, (net, len): (u128, u32)) -> bool {
    let mask = if len == 0 {
        0
    } else {
        u128::MAX << (128 - len)
    };
    ip & mask == net & mask
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let n = u32::from(ip);
    let private =
        V4_PRIVATE.iter().any(|x| in_v4(n, *x)) && !V4_PRIVATE_EXCEPT.iter().any(|x| in_v4(n, *x));
    !(private
        || ip.is_loopback()
        || in_v4(n, ([169, 254, 0, 0], 16))
        || in_v4(n, ([224, 0, 0, 0], 4))
        || in_v4(n, ([240, 0, 0, 0], 4))
        || n == 0
        || in_v4(n, V4_TAILNET))
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let n = u128::from(ip);
    let private =
        V6_PRIVATE.iter().any(|x| in_v6(n, *x)) && !V6_PRIVATE_EXCEPT.iter().any(|x| in_v6(n, *x));
    !(private
        || n == 1
        || in_v6(n, (0xfe80 << 112, 10))
        || in_v6(n, (0xff00 << 112, 8))
        || V6_RESERVED.iter().any(|x| in_v6(n, *x))
        || n == 0)
}

/// `public_ip`: адрес в интернете; IPv4 внутри IPv6 (::ffff:a.b.c.d) проверяется как IPv4.
pub fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => public_v4(v4),
            None => public_v6(v6),
        },
    }
}

/// `resolve_public`: адрес для соединения, только если ВСЕ адреса имени публичные.
pub fn resolve_public(host: &str, port: u16) -> Result<SocketAddr, String> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|_| format!("имя не разрешается: {}", head(host, 80)))?
        .collect();
    if addrs.is_empty() || !addrs.iter().all(|a| public_ip(a.ip())) {
        return Err(format!(
            "адрес во внутренней сети закрыт для браузера: {}",
            head(host, 80)
        ));
    }
    Ok(addrs[0])
}

/// urllib.parse.urlsplit в нужном объёме: схема, имя (строчными, без скобок), порт (Err — ValueError Python), путь, запрос.
struct Split {
    scheme: String,
    host: String,
    port: Result<Option<u16>, ()>,
    path: String,
    query: String,
}

fn urlsplit(url: &str) -> Split {
    let url: String = url
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let url = url.trim_start_matches(|c: char| (c as u32) <= 32);
    let mut scheme = String::new();
    let mut rest = url;
    if let Some(i) = url.find(':') {
        let cand = &url[..i];
        if cand.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && cand
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            scheme = cand.to_ascii_lowercase();
            rest = &url[i + 1..];
        }
    }
    let mut netloc = "";
    if let Some(r) = rest.strip_prefix("//") {
        let end = r.find(['/', '?', '#']).unwrap_or(r.len());
        netloc = &r[..end];
        rest = &r[end..];
    }
    let rest = rest.split('#').next().unwrap_or("");
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, q),
        None => (rest, ""),
    };
    let hostinfo = netloc.rsplit_once('@').map(|x| x.1).unwrap_or(netloc);
    let (host, port) = match hostinfo.split_once('[') {
        Some((_, bracketed)) => {
            let (h, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            (h, after.split_once(':').map(|x| x.1).unwrap_or(""))
        }
        None => hostinfo.split_once(':').unwrap_or((hostinfo, "")),
    };
    let port = if port.is_empty() {
        Ok(None)
    } else if port.bytes().all(|b| b.is_ascii_digit()) {
        port.parse::<u16>().map(Some).map_err(|_| ())
    } else {
        Err(())
    };
    Split {
        scheme,
        host: host.to_lowercase(),
        port,
        path: path.into(),
        query: query.into(),
    }
}

// ---- прокси -------------------------------------------------------------------------------------------------------

struct Proxy {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl Proxy {
    fn start() -> std::io::Result<Proxy> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::Builder::new()
            .name("browser-proxy".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Ok(c) = conn {
                        let _ = std::thread::Builder::new()
                            .name("browser-proxy-conn".into())
                            .spawn(move || proxy_handle(c));
                    }
                }
            })?;
        Ok(Proxy { addr, stop })
    }

    fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
    }
}

/// `readline(limit)`: до перевода строки включительно или до limit байт.
fn read_line(r: &mut impl BufRead, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut out = vec![];
    while out.len() < limit {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let room = limit - out.len();
        let take = buf.len().min(room);
        match buf[..take].iter().position(|b| *b == b'\n') {
            Some(i) => {
                out.extend_from_slice(&buf[..=i]);
                r.consume(i + 1);
                break;
            }
            None => {
                out.extend_from_slice(&buf[..take]);
                r.consume(take);
            }
        }
    }
    Ok(out)
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|c| *c as char).collect()
}

fn connect_public(host: &str, port: u16) -> Result<TcpStream, String> {
    let addr = resolve_public(host, port)?;
    let s =
        TcpStream::connect_timeout(&addr, Duration::from_secs(20)).map_err(|e| e.to_string())?;
    let _ = s.set_nodelay(true);
    Ok(s)
}

/// Один запрос Chrome через прокси: CONNECT (https) или обычный http с абсолютным адресом. Отказ — 403 с причиной.
fn proxy_handle(client: TcpStream) {
    let _ = client.set_read_timeout(Some(Duration::from_secs(60)));
    let Ok(reader) = client.try_clone() else {
        return;
    };
    let mut rd = BufReader::new(reader);
    let Ok(line) = read_line(&mut rd, 8192) else {
        return;
    };
    let line = latin1(&line);
    let parts: Vec<&str> = line.splitn(3, ' ').collect();
    if parts.len() < 3 {
        return;
    }
    let (method, uri) = (parts[0], parts[1]);
    let mut headers: Vec<Vec<u8>> = vec![];
    loop {
        let Ok(h) = read_line(&mut rd, 65536) else {
            return;
        };
        if h == b"\r\n" || h == b"\n" || h.is_empty() {
            break;
        }
        headers.push(h);
    }
    let mut out = client;
    let upstream: Result<TcpStream, String> = (|| {
        if method == "CONNECT" {
            let (host, port) = uri.rsplit_once(':').unwrap_or(("", uri));
            let port: u16 = if port.is_empty() {
                443
            } else {
                port.parse().map_err(|_| {
                    format!(
                        "invalid literal for int() with base 10: '{}'",
                        head(port, 40)
                    )
                })?
            };
            let up = connect_public(host.trim_matches(['[', ']']), port)?;
            out.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .map_err(|e| e.to_string())?;
            Ok(up)
        } else {
            let u = urlsplit(uri);
            if u.scheme != "http" || u.host.is_empty() {
                return Err("только http/https".into());
            }
            let port = u
                .port
                .map_err(|_| "Port could not be cast to integer value".to_string())?
                .filter(|p| *p != 0)
                .unwrap_or(80);
            let mut up = connect_public(&u.host, port)?;
            let path = format!(
                "{}{}",
                if u.path.is_empty() { "/" } else { &u.path },
                if u.query.is_empty() {
                    String::new()
                } else {
                    format!("?{}", u.query)
                }
            );
            let mut req = format!("{method} {path} HTTP/1.1\r\n")
                .chars()
                .map(|c| if (c as u32) < 256 { c as u8 } else { b'?' })
                .collect::<Vec<u8>>();
            for h in &headers {
                let low = h.to_ascii_lowercase();
                if !(low.starts_with(b"proxy-") || low.starts_with(b"connection:")) {
                    req.extend_from_slice(h);
                }
            }
            req.extend_from_slice(b"Connection: close\r\n\r\n");
            up.write_all(&req).map_err(|e| e.to_string())?;
            Ok(up)
        }
    })();
    match upstream {
        Ok(up) => pipe(rd, out, up),
        Err(e) => {
            let body = format!("Заблокировано браузером хаба: {e}").into_bytes();
            let mut resp = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            resp.extend_from_slice(&body);
            let _ = out.write_all(&resp);
        }
    }
}

/// Двусторонняя перекачка до закрытия любой стороны или 60 с без данных в обе стороны (select Python).
fn pipe(mut from_client: BufReader<TcpStream>, client: TcpStream, upstream: TcpStream) {
    let t0 = Instant::now();
    let last = Arc::new(AtomicU64::new(0));
    let tick = Duration::from_secs(5);
    let _ = client.set_read_timeout(Some(tick));
    let _ = upstream.set_read_timeout(Some(tick));
    let (Ok(mut up_w), Ok(mut up_r), Ok(mut cl_w)) = (
        upstream.try_clone(),
        upstream.try_clone(),
        client.try_clone(),
    ) else {
        return;
    };
    let closer = || {
        let (a, b) = (client.try_clone(), upstream.try_clone());
        move || {
            if let Ok(a) = &a {
                let _ = a.shutdown(Shutdown::Both);
            }
            if let Ok(b) = &b {
                let _ = b.shutdown(Shutdown::Both);
            }
        }
    };
    let close = closer();
    let copy = move |r: &mut dyn Read, w: &mut dyn Write, last: &AtomicU64| {
        let mut buf = vec![0u8; 65536];
        loop {
            match r.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => {
                    if w.write_all(&buf[..n]).is_err() {
                        return;
                    }
                    last.store(t0.elapsed().as_millis() as u64, Ordering::Relaxed);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    let idle = (t0.elapsed().as_millis() as u64)
                        .saturating_sub(last.load(Ordering::Relaxed));
                    if idle >= PROXY_IDLE_MS {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    };
    let last2 = last.clone();
    let close2 = closer();
    let up = std::thread::Builder::new()
        .name("browser-proxy-up".into())
        .spawn(move || {
            copy(&mut from_client, &mut up_w, &last2);
            close2();
        });
    copy(&mut up_r, &mut cl_w, &last);
    close();
    if let Ok(h) = up {
        let _ = h.join();
    }
}

// ---- WebSocket-клиент CDP -----------------------------------------------------------------------------------------

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    if getrandom::fill(&mut b).is_err() {
        // без источника случайности маска остаётся предсказуемой; соединение всё равно только loopback
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            .to_le_bytes();
        for (i, x) in b.iter_mut().enumerate() {
            *x = n[i % n.len()];
        }
    }
    b
}

/// Кадр клиента WebSocket (маска обязательна).
fn encode_frame(data: &[u8], op: u8, mask: [u8; 4]) -> Vec<u8> {
    let n = data.len();
    let mut out = Vec::with_capacity(n + 14);
    out.push(0x80 | op);
    if n < 126 {
        out.push(0x80 | n as u8);
    } else if n < 65536 {
        out.push(0x80 | 126);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    out.extend(data.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

/// Следующее сообщение (склейка продолжений); ping получает ответ через `pong`, close — ошибка.
fn read_message(r: &mut impl Read, pong: &mut dyn FnMut(&[u8])) -> std::io::Result<Vec<u8>> {
    let closed = || std::io::Error::new(std::io::ErrorKind::ConnectionAborted, "closed");
    let mut parts = vec![];
    loop {
        let mut h = [0u8; 2];
        r.read_exact(&mut h)?;
        let fin = h[0] & 0x80 != 0;
        let op = h[0] & 0x0F;
        let mut n = u64::from(h[1] & 0x7F);
        if n == 126 {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)?;
            n = u64::from(u16::from_be_bytes(b));
        } else if n == 127 {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            n = u64::from_be_bytes(b);
        }
        if n > MAX_FRAME {
            return Err(closed());
        }
        let mask = if h[1] & 0x80 != 0 {
            let mut m = [0u8; 4];
            r.read_exact(&mut m)?;
            Some(m)
        } else {
            None
        };
        let mut data = vec![0u8; n as usize];
        r.read_exact(&mut data)?;
        if let Some(m) = mask {
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= m[i % 4];
            }
        }
        match op {
            8 => return Err(closed()),
            9 => pong(&data),
            0..=2 => {
                parts.extend_from_slice(&data);
                if fin {
                    return Ok(parts);
                }
            }
            _ => {}
        }
    }
}

type Waiting = Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>;

struct Cdp {
    w: Arc<Mutex<TcpStream>>,
    waiting: Waiting,
    next: AtomicU64,
    alive: Arc<AtomicBool>,
}

fn send_frame(w: &Mutex<TcpStream>, data: &[u8], op: u8) -> std::io::Result<()> {
    let frame = encode_frame(data, op, random_bytes::<4>());
    lk(w).write_all(&frame)
}

impl Cdp {
    fn connect(port: u16, path: &str) -> BResult<Cdp> {
        let mut s = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_secs(10),
        )
        .map_err(os)?;
        s.set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(os)?;
        let key = base64::engine::general_purpose::STANDARD.encode(random_bytes::<16>());
        s.write_all(
            format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
            )
            .as_bytes(),
        )
        .map_err(os)?;
        let mut head = vec![];
        let mut chunk = [0u8; 4096];
        let end = loop {
            if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
            let n = s.read(&mut chunk).map_err(os)?;
            if n == 0 {
                return browser_err("DevTools не ответил");
            }
            head.extend_from_slice(&chunk[..n]);
        };
        let first = head.split(|b| *b == b'\n').next().unwrap_or(&[]);
        if !first.windows(5).any(|w| w == b" 101 ") {
            return browser_err("DevTools отказал в соединении");
        }
        let rest = head[end + 4..].to_vec();
        s.set_read_timeout(None).map_err(os)?;
        let reader = s.try_clone().map_err(os)?;
        let cdp = Cdp {
            w: Arc::new(Mutex::new(s)),
            waiting: Arc::new(Mutex::new(HashMap::new())),
            next: AtomicU64::new(0),
            alive: Arc::new(AtomicBool::new(true)),
        };
        let (w, waiting, alive) = (cdp.w.clone(), cdp.waiting.clone(), cdp.alive.clone());
        std::thread::Builder::new()
            .name("cdp-reader".into())
            .spawn(move || {
                let mut r = BufReader::new(std::io::Cursor::new(rest).chain(reader));
                let mut pong = |data: &[u8]| {
                    let _ = send_frame(&w, data, 0xA);
                };
                while let Ok(raw) = read_message(&mut r, &mut pong) {
                    let Ok(msg) = serde_json::from_slice::<Value>(&raw) else {
                        break;
                    };
                    if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                        if let Some(tx) = lk(&waiting).remove(&id) {
                            let _ = tx.send(msg);
                        }
                    }
                }
                alive.store(false, Ordering::Relaxed);
                lk(&waiting).clear();
            })
            .map_err(os)?;
        Ok(cdp)
    }

    fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    fn call(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
        timeout: f64,
    ) -> BResult<Value> {
        if !self.alive() {
            return browser_err("браузер закрылся");
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel();
        lk(&self.waiting).insert(id, tx);
        let mut msg = json!({"id": id, "method": method, "params": params});
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        if let Err(e) = send_frame(&self.w, msg.to_string().as_bytes(), 1) {
            lk(&self.waiting).remove(&id);
            return Err(os(e));
        }
        let got = rx.recv_timeout(Duration::from_secs_f64(timeout));
        lk(&self.waiting).remove(&id);
        let Ok(reply) = got else {
            return browser_err(format!("браузер не ответил: {method}"));
        };
        if let Some(e) = reply.get("error") {
            let m = e
                .get("message")
                .filter(|m| crate::util::truthy(Some(m)))
                .map(crate::util::py_str)
                .unwrap_or_else(|| "ошибка DevTools".into());
            return browser_err(head(&m, 200));
        }
        Ok(reply
            .get("result")
            .filter(|r| crate::util::truthy(Some(r)))
            .cloned()
            .unwrap_or(json!({})))
    }

    fn close(&self) {
        self.alive.store(false, Ordering::Relaxed);
        let _ = lk(&self.w).shutdown(Shutdown::Both);
    }
}

/// Разметка страницы для модели: видимый текст и пронумерованные элементы управления (номер — атрибут data-bf).
const READ_JS: &str = r#"(() => {
  const vis = e => { const r = e.getBoundingClientRect(), s = getComputedStyle(e); return r.width > 2 && r.height > 2 && s.visibility !== 'hidden' && s.display !== 'none'; };
  let n = 0; const items = [];
  document.querySelectorAll('[data-bf]').forEach(e => e.removeAttribute('data-bf'));
  for (const e of document.querySelectorAll('a[href],button,input,textarea,select,[role=button],[role=link],[onclick],summary')) {
    if (!vis(e) || n >= 150) continue;
    n++; e.setAttribute('data-bf', n);
    const tag = e.tagName.toLowerCase(), type = (e.getAttribute('type') || '').toLowerCase();
    const label = (e.innerText || e.value || e.getAttribute('aria-label') || e.getAttribute('placeholder') || e.getAttribute('title') || e.getAttribute('name') || '').trim().replace(/\s+/g, ' ').slice(0, 80);
    const kind = tag === 'a' ? 'ссылка' : tag === 'input' ? (type === 'submit' || type === 'button' ? 'кнопка' : type === 'checkbox' ? 'флажок' : 'поле' + (type && type !== 'text' ? ' ' + type : '')) : tag === 'textarea' ? 'поле' : tag === 'select' ? 'список' : 'кнопка';
    items.push('[' + n + '] ' + kind + ' «' + label + '»' + (tag === 'a' ? ' → ' + (e.href || '').slice(0, 120) : ''));
  }
  const text = (document.body ? document.body.innerText : '').replace(/\n{3,}/g, '\n\n').trim();
  return JSON.stringify({title: document.title, url: location.href, text: text, items: items, y: Math.round(scrollY), h: document.documentElement.scrollHeight});
})()"#;

const KEYS: [(&str, u32, &str); 8] = [
    ("Enter", 13, "\r"),
    ("Tab", 9, "\t"),
    ("Escape", 27, ""),
    ("Backspace", 8, ""),
    ("ArrowDown", 40, ""),
    ("ArrowUp", 38, ""),
    ("PageDown", 34, ""),
    ("PageUp", 33, ""),
];

// ---- браузер ------------------------------------------------------------------------------------------------------

struct Sess {
    ctx: String,
    session: String,
    at: Instant,
}

#[derive(Default)]
struct Inner {
    proc: Option<Child>,
    cdp: Option<Cdp>,
    proxy: Option<Proxy>,
    sessions: HashMap<String, Sess>,
}

/// Один процесс Chrome на хаб, контекст на чат. `act(chat_id, action, args)` -> {"ok", "text", "image"}.
pub struct Browser {
    root: PathBuf,
    inner: Mutex<Inner>,
    shots: Mutex<HashMap<String, Value>>,
}

/// Проверка перед первым изменяющим запросом (учёт доставки хода). Ошибка прерывает действие и уходит вызывающему.
pub type Before<'a> = Option<&'a mut dyn FnMut() -> Result<(), String>>;

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or(".EXE;.CMD;.BAT".into())
            .split(';')
            .map(|s| s.to_string())
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for e in &exts {
            let p = dir.join(format!("{name}{e}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn req_str(v: &Value, k: &str) -> BResult<String> {
    v.get(k)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or(BErr::Fault("KeyError"))
}

/// int() Python для чисел и строк из аргументов модели; иное — ValueError (браузер перезапускается, как в Python).
fn py_int(v: Option<&Value>, default: i64) -> BResult<i64> {
    match v {
        None | Some(Value::Null) => Ok(default),
        Some(x) if !crate::util::truthy(Some(x)) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b as i64),
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .ok_or(BErr::Fault("ValueError")),
        Some(Value::String(s)) => s
            .trim()
            .replace('_', "")
            .parse::<i64>()
            .map_err(|_| BErr::Fault("ValueError")),
        Some(_) => Err(BErr::Fault("TypeError")),
    }
}

fn fire(before: &mut Before<'_>) -> BResult<()> {
    match before.as_mut() {
        Some(b) => b().map_err(BErr::Before),
        None => Ok(()),
    }
}

fn wait(d: Duration, cancel: Option<&AtomicBool>) {
    let t0 = Instant::now();
    while t0.elapsed() < d {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return;
        }
        std::thread::sleep((d - t0.elapsed()).min(Duration::from_millis(50)));
    }
}

impl Browser {
    pub fn new(root: PathBuf) -> Browser {
        Browser {
            root,
            inner: Mutex::new(Inner::default()),
            shots: Mutex::new(HashMap::new()),
        }
    }

    fn find_exe(&self) -> Option<PathBuf> {
        CHROME_PATHS
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
            .or_else(|| which("chrome"))
            .or_else(|| which("google-chrome"))
            .or_else(|| which("chromium"))
    }

    pub fn available(&self) -> bool {
        self.find_exe().is_some()
    }

    fn start(&self, g: &mut Inner) -> BResult<()> {
        let running = g
            .proc
            .as_mut()
            .is_some_and(|p| matches!(p.try_wait(), Ok(None)));
        if running && g.cdp.as_ref().is_some_and(Cdp::alive) {
            return Ok(());
        }
        Self::stop(g);
        let Some(exe) = self.find_exe() else {
            return browser_err("на машине хаба не найден Chrome или Edge");
        };
        let proxy = Proxy::start().map_err(os)?;
        let pp = format!("127.0.0.1:{}", proxy.addr.port());
        g.proxy = Some(proxy);
        let profile = self.root.join(format!("profile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&profile);
        std::fs::create_dir_all(&profile).map_err(os)?;
        let mut cmd = Command::new(&exe);
        cmd.args([
            "--headless=new".to_string(),
            "--remote-debugging-port=0".into(),
            "--remote-debugging-address=127.0.0.1".into(),
            format!("--user-data-dir={}", profile.display()),
            format!("--proxy-server=http={pp};https={pp}"),
            "--proxy-bypass-list=<-loopback>".into(),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            "--disable-extensions".into(),
            "--disable-sync".into(),
            "--disable-background-networking".into(),
            "--disable-component-update".into(),
            "--mute-audio".into(),
            "--disable-features=Translate,MediaRouter,OptimizationHints".into(),
            format!("--window-size={},{}", VIEW.0, VIEW.1),
            "about:blank".into(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        g.proc = Some(cmd.spawn().map_err(os)?);
        let port_file = profile.join("DevToolsActivePort");
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline && !port_file.is_file() {
            if g.proc
                .as_mut()
                .is_some_and(|p| !matches!(p.try_wait(), Ok(None)))
            {
                return browser_err("Chrome завершился при запуске");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let parsed = std::fs::read_to_string(&port_file).ok().and_then(|text| {
            let mut it = text.split_whitespace();
            let port = it.next()?.parse::<u16>().ok()?;
            Some((port, it.next()?.to_string()))
        });
        let Some((port, path)) = parsed else {
            Self::stop(g);
            return browser_err("Chrome не открыл порт DevTools");
        };
        g.cdp = Some(Cdp::connect(port, &path)?);
        Ok(())
    }

    fn stop(g: &mut Inner) {
        if let Some(c) = g.cdp.take() {
            c.close();
        }
        if let Some(mut p) = g.proc.take() {
            if matches!(p.try_wait(), Ok(None)) {
                let _ = p.kill();
                let _ = p.wait();
            }
        }
        if let Some(p) = g.proxy.take() {
            p.shutdown();
        }
        g.sessions.clear();
    }

    fn cdp(g: &Inner) -> BResult<&Cdp> {
        g.cdp
            .as_ref()
            .ok_or(BErr::Browser("браузер закрылся".into()))
    }

    /// Контекст чата: свой BrowserContext (как окно инкогнито), загрузки запрещены.
    fn session(&self, g: &mut Inner, chat: &str) -> BResult<String> {
        self.start(g)?;
        let idle: Vec<String> = g
            .sessions
            .iter()
            .filter(|(_, s)| s.at.elapsed() > IDLE)
            .map(|(c, _)| c.clone())
            .collect();
        for c in idle {
            Self::close(g, &c, false)?;
        }
        if let Some(s) = g.sessions.get_mut(chat) {
            s.at = Instant::now();
            return Ok(s.session.clone());
        }
        if g.sessions.len() >= MAX_SESSIONS {
            if let Some(old) = g
                .sessions
                .iter()
                .min_by_key(|(_, s)| s.at)
                .map(|(c, _)| c.clone())
            {
                Self::close(g, &old, false)?;
            }
        }
        let cdp = Self::cdp(g)?;
        let ctx = req_str(
            &cdp.call(
                "Target.createBrowserContext",
                json!({"disposeOnDetach": true}),
                None,
                30.0,
            )?,
            "browserContextId",
        )?;
        let target = req_str(
            &cdp.call(
                "Target.createTarget",
                json!({"url": "about:blank", "browserContextId": ctx}),
                None,
                30.0,
            )?,
            "targetId",
        )?;
        let sid = req_str(
            &cdp.call(
                "Target.attachToTarget",
                json!({"targetId": target, "flatten": true}),
                None,
                30.0,
            )?,
            "sessionId",
        )?;
        cdp.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width": VIEW.0, "height": VIEW.1, "deviceScaleFactor": 1, "mobile": false}),
            Some(&sid),
            30.0,
        )?;
        cdp.call(
            "Browser.setDownloadBehavior",
            json!({"behavior": "deny", "browserContextId": ctx}),
            None,
            30.0,
        )?;
        cdp.call("Page.enable", json!({}), Some(&sid), 30.0)?;
        g.sessions.insert(
            chat.into(),
            Sess {
                ctx,
                session: sid.clone(),
                at: Instant::now(),
            },
        );
        Ok(sid)
    }

    fn close(g: &mut Inner, chat: &str, strict: bool) -> BResult<()> {
        let Some(s) = g.sessions.remove(chat) else {
            return Ok(());
        };
        if let Some(cdp) = g.cdp.as_ref().filter(|c| c.alive()) {
            match cdp.call(
                "Target.disposeBrowserContext",
                json!({"browserContextId": s.ctx}),
                None,
                5.0,
            ) {
                Err(BErr::Browser(e)) if strict => return Err(BErr::Browser(e)),
                Err(BErr::Browser(_)) | Ok(_) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Выражение, собранное хабом (значения модели — только числа), исполняется внутри страницы безголового Chrome.
    fn run_js(cdp: &Cdp, sid: &str, expr: &str, timeout: f64) -> BResult<Value> {
        let r = cdp.call(
            "Runtime.evaluate",
            json!({"expression": expr, "returnByValue": true, "awaitPromise": true}),
            Some(sid),
            timeout,
        )?;
        if let Some(ed) = r
            .get("exceptionDetails")
            .filter(|v| crate::util::truthy(Some(v)))
        {
            let desc = ed
                .get("exception")
                .and_then(|e| e.get("description"))
                .filter(|d| crate::util::truthy(Some(d)))
                .or_else(|| ed.get("text"))
                .map(crate::util::py_str)
                .unwrap_or_else(|| "None".into());
            return browser_err(format!("ошибка на странице: {}", head(&desc, 200)));
        }
        Ok(r.get("result")
            .and_then(|x| x.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    fn settle(cdp: &Cdp, sid: &str, cancel: Option<&AtomicBool>) {
        let deadline = Instant::now() + NAV_WAIT;
        std::thread::sleep(Duration::from_millis(300));
        while Instant::now() < deadline && !cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            if let Ok(v) = Self::run_js(cdp, sid, "document.readyState", 5.0) {
                if v == json!("complete") {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        std::thread::sleep(Duration::from_millis(400)); // дорисовка после load: скрипты страницы, ленивые картинки
    }

    fn shot(&self, cdp: &Cdp, chat: &str, sid: &str) -> BResult<String> {
        let r = cdp.call(
            "Page.captureScreenshot",
            json!({"format": "jpeg", "quality": 60}),
            Some(sid),
            20.0,
        )?;
        let image = format!("data:image/jpeg;base64,{}", req_str(&r, "data")?);
        let info: Value = Self::run_js(
            cdp,
            sid,
            "JSON.stringify({u: location.href, t: document.title})",
            5.0,
        )
        .ok()
        .and_then(|v| v.as_str().and_then(|s| serde_json::from_str(s).ok()))
        .unwrap_or(json!({}));
        let shot = json!({"at": now(), "image": image, "url": info.get("u").cloned().unwrap_or(json!("")),
            "title": info.get("t").cloned().unwrap_or(json!(""))});
        let mut shots = lk(&self.shots);
        shots.insert(chat.into(), shot.clone());
        // панель чата показывает последний снимок любой его вкладки
        shots.insert(chat.split(':').next().unwrap_or(chat).into(), shot);
        Ok(image)
    }

    fn page_text(cdp: &Cdp, sid: &str, offset: usize) -> BResult<String> {
        let raw = Self::run_js(cdp, sid, READ_JS, 15.0)?;
        let raw = match &raw {
            Value::String(s) if !s.is_empty() => s.clone(),
            _ => "{}".into(),
        };
        let page: Value = serde_json::from_str(&raw).map_err(|_| BErr::Fault("ValueError"))?;
        let text = page
            .get("text")
            .filter(|t| crate::util::truthy(Some(t)))
            .map(crate::util::py_str)
            .unwrap_or_default();
        let total = text.chars().count();
        let part: String = text.chars().skip(offset).take(MAX_TEXT).collect();
        let more = total > offset + MAX_TEXT;
        let title = page
            .get("title")
            .filter(|t| crate::util::truthy(Some(t)))
            .map(crate::util::py_str)
            .unwrap_or_else(|| "без заголовка".into());
        let url = page.get("url").map(crate::util::py_str).unwrap_or_default();
        let mut lines = vec![
            format!("Страница: {title}"),
            format!("Адрес: {url}"),
            String::new(),
            format!(
                "{part}{}",
                if more {
                    format!("\n…(ещё текст: read {{offset: {}}})", offset + MAX_TEXT)
                } else {
                    String::new()
                }
            ),
        ];
        if let Some(items) = page
            .get("items")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            lines.push(String::new());
            lines.push("Элементы (номер для click/type):".into());
            lines.extend(items.iter().take(150).map(crate::util::py_str));
        }
        Ok(lines.join("\n"))
    }

    fn key(cdp: &Cdp, sid: &str, name: &str) -> BResult<()> {
        let (name, code, text) = KEYS
            .iter()
            .find(|k| k.0 == name)
            .copied()
            .unwrap_or(KEYS[0]);
        cdp.call(
            "Input.dispatchKeyEvent",
            json!({"type": "keyDown", "key": name, "windowsVirtualKeyCode": code, "text": text}),
            Some(sid),
            30.0,
        )?;
        cdp.call(
            "Input.dispatchKeyEvent",
            json!({"type": "keyUp", "key": name, "windowsVirtualKeyCode": code}),
            Some(sid),
            30.0,
        )?;
        Ok(())
    }

    /// `act_tracked`: действие в контексте чата. `before` вызывается прямо перед первым изменяющим запросом CDP;
    /// его отказ возвращается как Err (действие не выполнено), остальные сбои — ответом {"ok": false, ...}.
    pub fn act(
        &self,
        chat: &str,
        action: &str,
        args: &Value,
        cancel: Option<&AtomicBool>,
        mut before: Before<'_>,
    ) -> Result<Value, String> {
        if !ACTIONS.contains(&action) {
            return Ok(
                json!({"ok": false, "text": format!("browser: действие одно из {}", ACTIONS.join(", "))}),
            );
        }
        let empty = json!({});
        let args = if args.is_object() { args } else { &empty };
        let mut confirmed = false;
        let mut g = lk(&self.inner);
        let r = self.act_locked(
            &mut g,
            chat,
            action,
            args,
            cancel,
            &mut before,
            &mut confirmed,
        );
        match r {
            Ok(v) => Ok(v),
            Err(BErr::Before(e)) => Err(e),
            Err(BErr::Browser(text)) => {
                Ok(json!({"ok": false, "effect_confirmed": confirmed, "text": text}))
            }
            Err(BErr::Fault(name)) => {
                Self::stop(&mut g);
                Ok(
                    json!({"ok": false, "effect_confirmed": confirmed, "text": format!("Сбой браузера ({name})")}),
                )
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn act_locked(
        &self,
        g: &mut Inner,
        chat: &str,
        action: &str,
        args: &Value,
        cancel: Option<&AtomicBool>,
        before: &mut Before<'_>,
        confirmed: &mut bool,
    ) -> BResult<Value> {
        if action == "close" {
            let strict = before.is_some();
            if g.sessions.contains_key(chat) {
                fire(before)?;
            }
            Self::close(g, chat, strict)?;
            return Ok(json!({"ok": true, "text": "Вкладка закрыта"}));
        }
        let sid = self.session(g, chat)?;
        let cdp = Self::cdp(g)?;
        let mut text = String::new();
        match action {
            "open" => {
                let mut url = crate::util::str_or_empty(args.get("url"))
                    .trim()
                    .to_string();
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    url = if !url.is_empty() && !url.contains("://") {
                        format!("https://{url}")
                    } else {
                        String::new()
                    };
                }
                if url.is_empty() || url.chars().count() > 2000 {
                    return Ok(json!({"ok": false, "text": "open: нужен адрес http(s)://"}));
                }
                let u = urlsplit(&url);
                let port = u
                    .port
                    .map_err(|_| BErr::Fault("ValueError"))?
                    .filter(|p| *p != 0)
                    .unwrap_or(if u.scheme == "https" { 443 } else { 80 });
                resolve_public(&u.host, port).map_err(BErr::Browser)?;
                fire(before)?;
                let r = cdp.call("Page.navigate", json!({"url": url}), Some(&sid), 30.0)?;
                *confirmed = true;
                if let Some(e) = r.get("errorText").filter(|e| crate::util::truthy(Some(e))) {
                    return Ok(
                        json!({"ok": false, "effect_confirmed": true, "text": format!("страница не открылась: {}", crate::util::py_str(e))}),
                    );
                }
                Self::settle(cdp, &sid, cancel);
                text = Self::page_text(cdp, &sid, 0)?;
            }
            "read" => {
                let offset = py_int(args.get("offset"), 0)?.max(0) as usize;
                text = Self::page_text(cdp, &sid, offset)?;
            }
            "click" | "type" => {
                let r = py_int(args.get("ref"), 0)?;
                let sel = format!("document.querySelector('[data-bf=\"{r}\"]')");
                fire(before)?;
                let ok = if action == "click" {
                    Self::run_js(cdp, &sid, &format!("(() => {{ const e = {sel}; if (!e) return false; e.scrollIntoView({{block:'center'}}); e.click(); return true; }})()"), 15.0)?
                } else {
                    let append = if args
                        .get("append")
                        .is_some_and(|a| crate::util::truthy(Some(a)))
                    {
                        "true"
                    } else {
                        "false"
                    };
                    let ok = Self::run_js(cdp, &sid, &format!("(() => {{ const e = {sel}; if (!e) return false; e.scrollIntoView({{block:'center'}}); e.focus(); if ('value' in e && !{append}) e.value = ''; return true; }})()"), 15.0)?;
                    if ok == json!(true) {
                        let t: String = crate::util::str_or_empty(args.get("text"))
                            .chars()
                            .take(5000)
                            .collect();
                        cdp.call("Input.insertText", json!({"text": t}), Some(&sid), 30.0)?;
                        if args
                            .get("enter")
                            .is_some_and(|a| crate::util::truthy(Some(a)))
                        {
                            Self::key(cdp, &sid, "Enter")?;
                        }
                    }
                    ok
                };
                if ok != json!(true) {
                    if ok == json!(false) {
                        return Ok(
                            json!({"ok": false, "not_dispatched": true, "text": format!("элемент [{r}] не найден: сначала read — номера меняются после перехода")}),
                        );
                    }
                    return browser_err("Браузер не подтвердил результат действия");
                }
                *confirmed = true;
                Self::settle(cdp, &sid, cancel);
                text = Self::page_text(cdp, &sid, 0)?;
            }
            "key" => {
                fire(before)?;
                let k = args
                    .get("key")
                    .filter(|k| crate::util::truthy(Some(k)))
                    .map(crate::util::py_str)
                    .unwrap_or_else(|| "Enter".into());
                Self::key(cdp, &sid, &k)?;
                *confirmed = true;
                Self::settle(cdp, &sid, cancel);
                text = Self::page_text(cdp, &sid, 0)?;
            }
            "scroll" => {
                let distance = py_int(args.get("dy"), 700)?.clamp(-20000, 20000);
                fire(before)?;
                Self::run_js(cdp, &sid, &format!("scrollBy(0, {distance})"), 15.0)?;
                *confirmed = true;
                std::thread::sleep(Duration::from_millis(400));
                text = "Прокручено".into();
            }
            "back" => {
                fire(before)?;
                Self::run_js(cdp, &sid, "history.back()", 15.0)?;
                *confirmed = true;
                Self::settle(cdp, &sid, cancel);
                text = Self::page_text(cdp, &sid, 0)?;
            }
            _ => {}
        }
        let image = self.shot(cdp, chat, &sid)?;
        Ok(
            json!({"ok": true, "text": if text.is_empty() { "Снимок страницы".to_string() } else { text }, "image": image}),
        )
    }

    /// Последний снимок чата для правой панели клиента.
    pub fn last(&self, chat: &str) -> Value {
        lk(&self.shots)
            .get(chat)
            .cloned()
            .unwrap_or(json!({"at": 0}))
    }
}

static SERVICE: OnceLock<Option<Arc<Browser>>> = OnceLock::new();

/// `_studio_browser()`: один браузер на хаб. settings.studio.browser = false выключает его на хабе целиком;
/// без Chrome/Edge на машине хаба инструмента нет (проверяется один раз, как в Python).
pub fn service(app: &App) -> Option<Arc<Browser>> {
    if app.settings().pointer("/studio/browser") == Some(&json!(false)) {
        return None;
    }
    SERVICE
        .get_or_init(|| {
            let b = Browser::new(app.data_dir.join("browser"));
            b.available().then(|| Arc::new(b))
        })
        .clone()
}

/// Время последнего снимка чата (поле browser_at опроса).
pub fn last_at(app: &App, chat: &str) -> Value {
    service(app)
        .map(|b| b.last(chat).get("at").cloned().unwrap_or(json!(0)))
        .unwrap_or(json!(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn public_ip_matches_python() {
        // те же случаи, что tests/test_app_client.py, и границы списков ipaddress
        for (a, ok) in [
            ("8.8.8.8", true),
            ("1.1.1.1", true),
            ("93.184.216.34", true),
            ("127.0.0.1", false),
            ("10.1.2.3", false),
            ("172.16.0.1", false),
            ("172.32.0.1", true),
            ("192.168.1.1", false),
            ("169.254.1.1", false),
            ("100.64.0.1", false),
            ("100.127.255.255", false),
            ("100.128.0.1", true),
            ("0.0.0.0", false),
            ("224.0.0.1", false),
            ("240.0.0.1", false),
            ("255.255.255.255", false),
            ("192.0.0.9", true),
            ("192.0.0.8", false),
            ("198.18.0.1", false),
            ("203.0.113.5", false),
            ("::1", false),
            ("::", false),
            ("fe80::1", false),
            ("fc00::1", false),
            ("fd12:3456::1", false),
            ("ff02::1", false),
            ("::ffff:127.0.0.1", false),
            ("::ffff:10.0.0.1", false),
            ("::ffff:8.8.8.8", true),
            ("2001:db8::1", false),
            ("2002::1", false),
            ("2001:4860:4860::8888", true),
            ("2606:4700::1111", true),
            ("2001:20::1", true),
            ("::127.0.0.1", false),
            ("64:ff9b:1::1", false),
            ("64:ff9b::7f00:1", false),
            ("100.101.1.2", false),
            ("fd00::1", false),
        ] {
            assert_eq!(public_ip(ip(a)), ok, "{a}");
        }
    }

    #[test]
    fn resolve_public_refuses_internal_names() {
        let e = resolve_public("127.0.0.1", 80).unwrap_err();
        assert!(
            e.starts_with("адрес во внутренней сети закрыт для браузера"),
            "{e}"
        );
        let e = resolve_public("localhost", 80).unwrap_err();
        assert!(e.contains("закрыт для браузера"), "{e}");
        let e = resolve_public("192.168.0.1", 443).unwrap_err();
        assert!(e.contains("192.168.0.1"), "{e}");
        assert_eq!(
            resolve_public("8.8.8.8", 53).unwrap(),
            "8.8.8.8:53".parse().unwrap()
        );
    }

    #[test]
    fn urlsplit_like_python() {
        let u = urlsplit("http://User@Example.COM:8080/a/b?x=1#f");
        assert_eq!(
            (
                u.scheme.as_str(),
                u.host.as_str(),
                u.port,
                u.path.as_str(),
                u.query.as_str()
            ),
            ("http", "example.com", Ok(Some(8080)), "/a/b", "x=1")
        );
        let u = urlsplit("https://[::1]:443/");
        assert_eq!((u.host.as_str(), u.port), ("::1", Ok(Some(443))));
        assert_eq!(urlsplit("http://h:abc/").port, Err(()));
        assert_eq!(urlsplit("http://h:99999/").port, Err(()));
        assert_eq!(urlsplit("http://h/").port, Ok(None));
        assert_eq!(urlsplit("ftp://h/").scheme, "ftp");
    }

    fn ask(port: u16, req: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut out = vec![];
        let _ = s.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn proxy_blocks_internal_network() {
        // сервер на loopback: прокси не должен до него достать ни CONNECT, ни обычным http, ни по имени
        let target = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let tport = target.local_addr().unwrap().port();
        let proxy = Proxy::start().unwrap();
        let p = proxy.addr.port();
        for req in [
            format!("CONNECT 127.0.0.1:{tport} HTTP/1.1\r\nHost: x\r\n\r\n"),
            format!("CONNECT localhost:{tport} HTTP/1.1\r\n\r\n"),
            format!("CONNECT [::1]:{tport} HTTP/1.1\r\n\r\n"),
            format!("GET http://127.0.0.1:{tport}/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
            format!("GET http://localhost:{tport}/x HTTP/1.1\r\n\r\n"),
            "GET http://10.0.0.1/ HTTP/1.1\r\n\r\n".into(),
            "GET http://100.100.100.100/ HTTP/1.1\r\n\r\n".into(),
            "GET http://[::ffff:127.0.0.1]/ HTTP/1.1\r\n\r\n".into(),
            "GET http://169.254.169.254/latest/meta-data HTTP/1.1\r\n\r\n".into(),
        ] {
            let r = ask(p, &req);
            assert!(r.starts_with("HTTP/1.1 403 Forbidden"), "{req}: {r}");
            assert!(r.contains("Заблокировано браузером хаба"), "{req}: {r}");
        }
        let r = ask(p, "GET ftp://example.com/ HTTP/1.1\r\n\r\n");
        assert!(r.contains("только http/https"), "{r}");
        let r = ask(p, "GET /relative HTTP/1.1\r\n\r\n");
        assert!(r.contains("только http/https"), "{r}");
        target.set_nonblocking(true).unwrap();
        assert!(target.accept().is_err(), "прокси соединился с loopback");
        proxy.shutdown();
    }

    #[test]
    fn websocket_frames_roundtrip() {
        for n in [0usize, 5, 125, 126, 65535, 65536, 200_000] {
            let data: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
            let frame = encode_frame(&data, 1, [1, 2, 3, 4]);
            assert_eq!(frame[0], 0x81);
            assert!(frame[1] & 0x80 != 0, "клиентский кадр с маской");
            let mut pongs = 0;
            let got = read_message(&mut std::io::Cursor::new(frame), &mut |_| pongs += 1).unwrap();
            assert_eq!(got, data);
        }
        // ping перед сообщением, продолжение кадров, close
        let mut raw = vec![0x89, 0x02, b'h', b'i'];
        raw.extend([0x01, 0x03, b'a', b'b', b'c']);
        raw.extend([0x80, 0x02, b'd', b'e']);
        raw.extend([0x88, 0x00]);
        let mut cur = std::io::Cursor::new(raw);
        let mut pings = vec![];
        let got = read_message(&mut cur, &mut |d| pings.push(d.to_vec())).unwrap();
        assert_eq!(got, b"abcde");
        assert_eq!(pings, vec![b"hi".to_vec()]);
        assert!(read_message(&mut cur, &mut |_| {}).is_err());
    }

    #[test]
    fn unknown_action_and_bad_open_need_no_chrome() {
        let b = Browser::new(std::env::temp_dir().join("bf-browser-test-none"));
        let r = b.act("c", "eval", &json!({}), None, None).unwrap();
        assert_eq!(r["ok"], json!(false));
        assert!(r["text"]
            .as_str()
            .unwrap()
            .starts_with("browser: действие одно из open"));
        assert_eq!(b.last("c"), json!({"at": 0}));
    }

    #[test]
    fn py_int_like_python() {
        assert_eq!(py_int(Some(&json!("12")), 0).unwrap(), 12);
        assert_eq!(py_int(Some(&json!(3.9)), 0).unwrap(), 3);
        assert_eq!(py_int(None, 700).unwrap(), 700);
        assert_eq!(py_int(Some(&json!(0)), 700).unwrap(), 700);
        assert!(py_int(Some(&json!("x")), 0).is_err());
    }
}
