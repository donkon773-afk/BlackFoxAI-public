//! Сеть контура Shield: второй слушатель хаба (`start_shield_server`, `ShieldServer.handshake`) и запросы хаба к узлам
//! по контуру (`shield_route`, `shield_opener`, `ShieldHTTPSConnection`).
//!
//! Порт контура: кадр `BFX1\n` (или сразу TLS — браузер), затем TLS 1.3 с сертификатом хаба от ЦС кластера.
//! Сертификат клиента необязателен, но предъявленный должен быть от ЦС кластера и действовать по реестру
//! (отозванный или чужой — соединение рвётся до HTTP). Всё остальное — тот же интерфейс и API, что на основном
//! порту; запрос помечается `Req.shield` и личностью клиента.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::ToSocketAddrs;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

use crate::app::App;
use crate::http::{Req, Resp};
use crate::shield;
use crate::util::truthy;

/// Клиент порта контура с сертификатом: DER и личность (CN).
#[derive(Clone, Debug, Default)]
pub struct Peer {
    pub der: Vec<u8>,
    pub identity: String,
}

struct Running {
    stop: tokio::sync::watch::Sender<bool>,
}

struct State {
    running: Option<Running>,
    error: String,
}

static STATE: Mutex<State> = Mutex::new(State {
    running: None,
    error: String::new(),
});
static RT: OnceLock<tokio::runtime::Handle> = OnceLock::new();
static BIND: Mutex<String> = Mutex::new(String::new());

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Запуск хаба: среда исполнения и адрес основного порта (контур слушает тот же адрес).
pub fn init(handle: tokio::runtime::Handle, bind: &str) {
    let _ = RT.set(handle);
    set_bind(bind);
}

/// Адрес слушателя контура: адрес основного порта (после позднего bind=tailscale — адрес Tailscale).
pub fn set_bind(bind: &str) {
    *BIND.lock().unwrap_or_else(|e| e.into_inner()) = bind.to_string();
}

fn bind_addr() -> String {
    let b = BIND.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if b.is_empty() {
        "0.0.0.0".into()
    } else {
        b
    }
}

pub fn running() -> bool {
    state().running.is_some()
}

pub fn last_error() -> String {
    state().error.clone()
}

/// `start_shield_server`: второй слушатель хаба. -> запущен ли (уже работал — тоже true).
pub fn start(app: &App) -> bool {
    if running() {
        return true;
    }
    if !shield::shield_on(app) {
        return false;
    }
    let port = shield::hub_port(app);
    let res = (|| -> Result<(std::net::TcpListener, Arc<rustls::ServerConfig>), String> {
        let ips: Vec<String> = crate::nodes::host_ips().into_iter().collect();
        shield::ensure(app, &ips)?; // новые адреса тейлнета -> перевыпуск листа хаба
        let cfg = shield::server_config(app)?;
        let port = u16::try_from(port).map_err(|_| format!("порт контура {port} вне диапазона"))?;
        let bind = bind_addr();
        let l = std::net::TcpListener::bind((bind.as_str(), port)).map_err(|e| e.to_string())?;
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok((l, cfg))
    })();
    let (listener, cfg) = match res {
        Ok(x) => x,
        Err(e) => {
            state().error = crate::util::clip(&e, 300);
            println!("[!] Контур не запущен: {e}");
            return false;
        }
    };
    let Some(rt) = RT.get().cloned() else {
        state().error = "среда исполнения хаба не готова".into();
        return false;
    };
    let (tx, rx) = tokio::sync::watch::channel(false);
    {
        let mut g = state();
        if g.running.is_some() {
            return true; // запустил параллельный запрос
        }
        g.running = Some(Running { stop: tx });
        g.error.clear();
    }
    let acceptor = tokio_rustls::TlsAcceptor::from(cfg);
    let mut gates = LanGates { bind: bind_addr(), port: port as u16, acceptor: acceptor.clone(), stop: rx.clone(), open: vec![], said: String::new() };
    if !gates.open_missing(app, &rt) {
        // домашняя сеть поднялась позже хаба: ждать её отдельно, не задерживая запуск
        let rt2 = rt.clone();
        rt.spawn(async move {
            let mut stop = gates.stop.clone();
            loop {
                tokio::select! {
                    () = tokio::time::sleep(LAN_RETRY) => {}
                    _ = stop.changed() => return,
                }
                let Some(app) = crate::app::global() else { continue };
                if gates.open_missing(&app, &rt2) {
                    return;
                }
            }
        });
    }
    rt.spawn(async move {
        match tokio::net::TcpListener::from_std(listener) {
            Ok(l) => accept_loop(l, acceptor, rx, None).await,
            Err(e) => println!("[!] Контур не запущен: {e}"),
        }
    });
    println!(
        "[*] Контур: TLS 1.3 на порту {port}, отпечаток ЦС {}",
        bf_proto::shield::pretty_pin(&shield::pin(app), Some(5))
    );
    app.audit("shield_start", "", &format!("port {port}"), "");
    true
}

/// IPv4, записанный как ::ffff:a.b.c.d, — обычный IPv4.
fn canon_ip(ip: std::net::IpAddr) -> std::net::IpAddr {
    match ip {
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, std::net::IpAddr::V4),
        v4 => v4,
    }
}

/// Адрес этого ПК, с которого он ходит к `peer` (маршрут ОС; пакеты не отправляются).
pub(crate) fn local_toward(peer: std::net::Ipv4Addr, port: u16) -> Option<std::net::Ipv4Addr> {
    let s = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    s.connect((peer, port)).ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

/// Как часто повторять попытку, пока сети узлов ещё нет.
const LAN_RETRY: Duration = Duration::from_secs(5);

/// Входы контура по локальной сети одного запуска контура.
struct LanGates {
    bind: String,
    port: u16,
    acceptor: tokio_rustls::TlsAcceptor,
    stop: tokio::sync::watch::Receiver<bool>,
    /// Узлы, для которых вход уже открыт.
    open: Vec<std::net::IpAddr>,
    /// О чём уже сказано в консоли: повторные попытки её не засоряют.
    said: String,
}

impl LanGates {
    /// Открыть недостающие входы. -> открыты ли все.
    fn open_missing(&mut self, app: &App, rt: &tokio::runtime::Handle) -> bool {
        if *self.stop.borrow() {
            return true;
        }
        let peers: Vec<_> = shield::lan_peers(app).into_iter().filter(|p| !self.open.contains(&(*p).into())).collect();
        let port = self.port;
        let (ready, problems) = lan_listeners(&peers, &self.bind, port);
        let problems = problems.join("; ");
        if problems != self.said {
            if !problems.is_empty() {
                println!("[!] Вход контура по локальной сети ждёт: {problems}");
            }
            state().error = crate::util::clip(&problems, 300);
            self.said = problems;
        }
        for (local, peers, l) in ready {
            println!(
                "[*] Контур: вход по локальной сети {local}:{port} только для {}",
                peers.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
            );
            app.audit("shield_lan_gate", "", &format!("{local}:{port} для {peers:?}"), "");
            self.open.extend(&peers);
            let (acceptor, rx) = (self.acceptor.clone(), self.stop.clone());
            rt.spawn(async move {
                match tokio::net::TcpListener::from_std(l) {
                    Ok(l) => accept_loop(l, acceptor, rx, Some(Arc::new(peers))).await,
                    Err(e) => println!("[!] Вход контура по локальной сети не запущен: {e}"),
                }
            });
        }
        self.said.is_empty()
    }
}

type LanListener = (std::net::Ipv4Addr, Vec<std::net::IpAddr>, std::net::TcpListener);

/// Входы контура для узлов локальной сети (`security.shield.lan_peers`): по слушателю на каждый адрес хаба,
/// обращённый к ним, если основной порт контура этот адрес ещё не слушает. Пускаются только перечисленные узлы.
/// Второе — что не открылось и почему.
fn lan_listeners(peers: &[std::net::Ipv4Addr], bind: &str, port: u16) -> (Vec<LanListener>, Vec<String>) {
    let mut problems = Vec::new();
    if peers.is_empty() || bind == "0.0.0.0" {
        return (Vec::new(), problems); // 0.0.0.0: основной порт и так слушает все адреса, фильтр узлов — в `gate`
    }
    let mut by_local: Vec<(std::net::Ipv4Addr, Vec<std::net::IpAddr>)> = Vec::new();
    for &p in peers {
        // без домашней сети маршрут ведёт в VPN или никуда — это ещё не адрес для входа
        let Some(local) = local_toward(p, port).filter(std::net::Ipv4Addr::is_private) else {
            problems.push(format!("{p}: нет маршрута в его сеть"));
            continue;
        };
        if local.to_string() == bind {
            continue;
        }
        match by_local.iter_mut().find(|(l, _)| *l == local) {
            Some((_, v)) => v.push(p.into()),
            None => by_local.push((local, vec![p.into()])),
        }
    }
    let mut out = Vec::new();
    for (local, peers) in by_local {
        match std::net::TcpListener::bind((local, port)).and_then(|l| l.set_nonblocking(true).map(|_| l)) {
            Ok(l) => out.push((local, peers, l)),
            Err(e) => problems.push(format!("вход {local}:{port}: {e}")),
        }
    }
    (out, problems)
}

/// `stop_shield_server`: порт контура закрывается (идущие запросы дорабатывают).
pub fn stop() {
    if let Some(r) = state().running.take() {
        let _ = r.stop.send(true);
    }
}

async fn accept_loop(
    listener: tokio::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    mut stop: tokio::sync::watch::Receiver<bool>,
    only: Option<Arc<Vec<std::net::IpAddr>>>,
) {
    loop {
        let (sock, peer) = tokio::select! {
            r = listener.accept() => match r {
                Ok(x) => x,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
            _ = stop.changed() => return,
        };
        // вход по локальной сети: чужой адрес закрывается до TLS
        if only.as_ref().is_some_and(|o| !o.contains(&canon_ip(peer.ip()))) {
            drop(sock);
            continue;
        }
        let _ = sock.set_nodelay(true);
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            let Some(app) = crate::app::global() else {
                return;
            };
            if let Some((tls, who)) = handshake(&app, sock, acceptor).await {
                crate::server::serve_conn(app, tls, peer, true, Some(who)).await;
            }
        });
    }
}

/// `ShieldServer.handshake`: сигнатура BFX1 (или голый TLS), рукопожатие TLS 1.3 (по 10 с на этап) и сверка
/// сертификата клиента с реестром. None — соединение закрыто.
async fn handshake(
    app: &Arc<App>,
    mut sock: tokio::net::TcpStream,
    acceptor: tokio_rustls::TlsAcceptor,
) -> Option<(tokio_rustls::server::TlsStream<tokio::net::TcpStream>, Peer)> {
    let step = Duration::from_secs(10);
    let mut first = [0u8; 1];
    match tokio::time::timeout(step, sock.peek(&mut first)).await {
        Ok(Ok(1)) => {}
        _ => return None,
    }
    if first[0] == shield::MAGIC[0] {
        let mut got = [0u8; 5];
        match tokio::time::timeout(step, sock.read_exact(&mut got)).await {
            Ok(Ok(_)) if got[..] == shield::MAGIC[..] => {}
            _ => return None, // обрыв или неизвестная сигнатура
        }
    } else if first[0] != 0x16 {
        return None; // не TLS и не BFX1: открытый HTTP на порт контура не принимается
    }
    let tls = match tokio::time::timeout(step, acceptor.accept(sock)).await {
        Ok(Ok(s)) => s,
        _ => return None,
    };
    let der = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .map(|c| c.as_ref().to_vec())
        .unwrap_or_default();
    let identity = if der.is_empty() {
        String::new()
    } else {
        shield::identity_of(&der)
    };
    if !der.is_empty() {
        let (app2, id2, der2) = (app.clone(), identity.clone(), der.clone());
        let ok = tokio::task::spawn_blocking(move || shield::is_active(&app2, &id2, &der2))
            .await
            .unwrap_or(false);
        if !ok {
            return None; // отозванный или чужой сертификат — рвём до HTTP
        }
    }
    Some((tls, Peer { der, identity }))
}

/// Перед каждым запросом по контуру: сертификат клиента всё ещё действует (отзыв — сразу, без нового соединения).
pub fn recheck(app: &App, req: &Req) -> Option<Resp> {
    if !req.shield || req.shield_der.is_empty() {
        return None;
    }
    if shield::is_active(app, &req.shield_peer, &req.shield_der) {
        return None;
    }
    let mut r = Resp::json(
        403,
        &json!({"error": "сертификат контура отозван", "shield_required": true}),
    );
    r.headers.push(("Connection".into(), "close".into()));
    Some(r)
}

// ---- хаб -> узел по контуру --------------------------------------------------------------------------------------

/// `shield_route`: адрес узла -> (адрес порта контура узла, личность узла) или None (узел без контура, loopback).
/// Запрос к агенту идёт по тому же пути, к LLM-серверу — через `/llm/<порт>/…` узла.
pub fn route(app: &App, url: &str) -> Option<(String, String)> {
    if !shield::shield_on(app) {
        return None;
    }
    let (host, port, _scheme, target) = split_url(url)?;
    if host.is_empty() || host == "localhost" || crate::net::is_loopback_str(&host) {
        return None;
    }
    let default_node_port = shield::node_port(app);
    let c = app.cfg();
    for cfg in c.nodes.values() {
        let sh = cfg.get("shield").cloned().unwrap_or(Value::Null);
        let Some(identity) = sh
            .get("identity")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let tel = cfg
            .pointer("/telemetry/url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let ep = cfg.get("endpoint").and_then(Value::as_str).unwrap_or("");
        if host != crate::nodes::endpoint_host(ep) && host != crate::nodes::endpoint_host(tel) {
            continue;
        }
        // `urlparse(tel).port`: только явно указанный порт
        let agent_port = tel
            .trim()
            .parse::<ureq::http::Uri>()
            .ok()
            .and_then(|u| u.port_u16());
        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p.to_string(), Some(q.to_string())),
            None => (target.clone(), None),
        };
        let path = if path.is_empty() {
            "/".to_string()
        } else {
            path
        };
        let eff_port = port.unwrap_or(80);
        let path = if Some(eff_port) != agent_port {
            format!("/llm/{eff_port}{path}") // LLM-сервер узла слушает только 127.0.0.1
        } else {
            path
        };
        let sport = sh
            .get("port")
            .filter(|v| truthy(Some(v)))
            .and_then(|v| crate::util::as_int(Some(v)))
            .unwrap_or(default_node_port);
        let hh = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        };
        let mut new = format!("https://{hh}:{sport}{path}");
        if let Some(q) = query.filter(|q| !q.is_empty()) {
            new.push('?');
            new.push_str(&q);
        }
        return Some((new, identity.to_string()));
    }
    None
}

/// (хост без скобок, порт (по умолчанию схемы), схема, путь с query).
fn split_url(url: &str) -> Option<(String, Option<u16>, String, String)> {
    let uri: ureq::http::Uri = url.trim().parse().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let host = uri
        .host()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let port = uri.port_u16().or(match scheme.as_str() {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    });
    let target = uri
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    Some((host, port, scheme, target))
}

/// Тело ответа с `Transfer-Encoding: chunked`.
struct Chunked<R> {
    inner: R,
    left: usize,
    done: bool,
}

impl<R: BufRead> Chunked<R> {
    fn next_chunk(&mut self) -> std::io::Result<()> {
        let mut line = String::new();
        self.inner.read_line(&mut line)?;
        let size = line.trim().split(';').next().unwrap_or("").trim();
        let n = usize::from_str_radix(size, 16)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "chunked: размер"))?;
        if n == 0 {
            // хвостовые заголовки до пустой строки
            loop {
                let mut t = String::new();
                if self.inner.read_line(&mut t)? == 0 || t.trim().is_empty() {
                    break;
                }
            }
            self.done = true;
        }
        self.left = n;
        Ok(())
    }
}

impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            self.next_chunk()?;
            if self.done {
                return Ok(0);
            }
        }
        let want = buf.len().min(self.left);
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "chunked: обрыв",
            ));
        }
        self.left -= n;
        if self.left == 0 {
            let mut crlf = String::new();
            self.inner.read_line(&mut crlf)?;
        }
        Ok(n)
    }
}

/// Поток TLS, где обрыв без close_notify — конец данных (как `suppress_ragged_eofs` у Python `ssl`).
struct Ragged<S>(S);

impl<S: Read> Read for Ragged<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.read(buf) {
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(0),
            r => r,
        }
    }
}

type TlsStream = rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>;

/// Запрос хаба по контуру: TCP, кадр BFX1, TLS 1.3 (сертификат `hub`, доверие только ЦС кластера, ожидается CN
/// `identity`), HTTP/1.1 с `Connection: close`, без прокси и без перехода по редиректам.
pub fn open(
    app: &App,
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    timeout: Duration,
    identity: &str,
) -> Result<crate::outbound::Open, String> {
    let (host, port, scheme, target) =
        split_url(url).ok_or_else(|| format!("неверный адрес: {url}"))?;
    if scheme != "https" {
        return Err(format!("контур: только https ({url})"));
    }
    let port = port.unwrap_or(443);
    let cfg = shield::client_config(app, identity)?;
    let addrs: Vec<_> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .collect();
    let mut last = "нет адреса".to_string();
    let mut sock = None;
    for a in addrs {
        match std::net::TcpStream::connect_timeout(&a, timeout) {
            Ok(s) => {
                sock = Some(s);
                break;
            }
            Err(e) => last = e.to_string(),
        }
    }
    let mut sock = sock.ok_or(last)?;
    sock.set_read_timeout(Some(timeout)).ok();
    sock.set_write_timeout(Some(timeout)).ok();
    sock.set_nodelay(true).ok();
    sock.write_all(shield::MAGIC).map_err(|e| e.to_string())?;
    let name = match host.parse::<std::net::IpAddr>() {
        Ok(ip) => rustls::pki_types::ServerName::IpAddress(ip.into()),
        Err(_) => rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|e| format!("{host}: {e}"))?,
    };
    let conn = rustls::ClientConnection::new(cfg, name).map_err(|e| e.to_string())?;
    let mut tls: TlsStream = rustls::StreamOwned::new(conn, sock);
    let hh = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let mut head = format!("{method} {target} HTTP/1.1\r\nHost: {hh}:{port}\r\nAccept-Encoding: identity\r\nConnection: close\r\n");
    let mut has_ua = false;
    for (k, v) in headers {
        let lk = k.to_ascii_lowercase();
        if matches!(
            lk.as_str(),
            "host" | "connection" | "content-length" | "transfer-encoding" | "accept-encoding"
        ) {
            continue;
        }
        if k.contains(['\r', '\n', ':']) || v.contains(['\r', '\n']) {
            return Err("недопустимый заголовок".into());
        }
        has_ua |= lk == "user-agent";
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_ua {
        head.push_str(&format!("User-Agent: {}\r\n", crate::outbound::UA));
    }
    if body.is_some() || method.eq_ignore_ascii_case("POST") {
        head.push_str(&format!(
            "Content-Length: {}\r\n",
            body.map_or(0, <[u8]>::len)
        ));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    if let Some(b) = body {
        out.extend_from_slice(b);
    }
    tls.write_all(&out).map_err(|e| e.to_string())?;
    tls.flush().map_err(|e| e.to_string())?;
    let mut rd = BufReader::new(Ragged(tls));
    let mut line = String::new();
    rd.read_line(&mut line).map_err(|e| e.to_string())?;
    let mut parts = line.trim_end().splitn(3, ' ');
    let proto = parts.next().unwrap_or("");
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|_| proto.starts_with("HTTP/1."))
        .ok_or_else(|| "контур: ответ узла не HTTP".to_string())?;
    let mut hs = std::collections::HashMap::new();
    loop {
        let mut h = String::new();
        if rd.read_line(&mut h).map_err(|e| e.to_string())? == 0 {
            break;
        }
        let h = h.trim_end_matches(['\r', '\n']);
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            hs.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let no_body = method.eq_ignore_ascii_case("HEAD")
        || status == 204
        || status == 304
        || (100..200).contains(&status);
    let body: Box<dyn Read + Send> = if no_body {
        Box::new(std::io::empty())
    } else if hs
        .get("transfer-encoding")
        .is_some_and(|t| t.to_ascii_lowercase().contains("chunked"))
    {
        Box::new(Chunked {
            inner: rd,
            left: 0,
            done: false,
        })
    } else if let Some(n) = hs.get("content-length").and_then(|n| n.parse::<u64>().ok()) {
        Box::new(rd.take(n))
    } else {
        Box::new(rd)
    };
    Ok(crate::outbound::Open {
        status,
        headers: hs,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunked_body() {
        let raw = b"4\r\nWiki\r\n5;x=1\r\npedia\r\n0\r\nT: 1\r\n\r\n";
        let mut c = Chunked {
            inner: BufReader::new(&raw[..]),
            left: 0,
            done: false,
        };
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        assert_eq!(out, "Wikipedia");
    }

    #[test]
    fn split() {
        assert_eq!(
            split_url("http://[fd7a::1]:1234/v1/x?a=1").unwrap(),
            (
                "fd7a::1".into(),
                Some(1234),
                "http".into(),
                "/v1/x?a=1".into()
            )
        );
        assert_eq!(split_url("https://h/").unwrap().1, Some(443));
    }

    #[test]
    fn lan_peers_list() {
        let v = serde_json::json!(["192.168.1.93", " 10.0.0.5 ", "192.168.1.93", "100.64.1.2", "8.8.8.8", "x", 5]);
        let got = crate::shield::parse_lan_peers(Some(&v));
        assert_eq!(got, vec!["192.168.1.93".parse::<std::net::Ipv4Addr>().unwrap(), "10.0.0.5".parse().unwrap()]);
        assert!(crate::shield::parse_lan_peers(None).is_empty());
    }

    #[test]
    fn mapped_v4() {
        let m: std::net::IpAddr = "::ffff:192.168.1.93".parse().unwrap();
        assert_eq!(canon_ip(m), "192.168.1.93".parse::<std::net::IpAddr>().unwrap());
        assert_eq!(local_toward("127.0.0.1".parse().unwrap(), 9), None);
        // маршрута нет — вход не открыт, причина названа, попытка повторится
        let (open, why) = lan_listeners(&["127.0.0.1".parse().unwrap()], "100.64.0.1", 9);
        assert!(open.is_empty() && why.len() == 1, "{why:?}");
        assert!(lan_listeners(&[], "100.64.0.1", 9).1.is_empty());
    }
}
