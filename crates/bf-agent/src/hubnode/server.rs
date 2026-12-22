//! Обработчик запросов хаба: `Handler`, `ShieldAgentHandler`, `start_shield`, `plain_allowed` из
//! `node_agent.py` (стр. ~6731–7300) и рукопожатие `shield.ShieldServer.handshake` (shield.py, стр. ~599).
//!
//! Порядок проверок тот же: Host (DNS-rebinding) → подпись чтения до слота (`_proof`) → слот → путь →
//! Content-Length → `_pre_body_auth` (зачислен ли узел, сети, формат и свежесть подписи) → тело со сроком →
//! HMAC по телу (`_authorized`) → действие. Отказ — всегда отказ: при сбое проверки ничего не исполняется.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::guard::{self, SIG_WINDOW_S};
use super::http::{self, Conn, ReadErr, Request};
use super::{HubNode, POST_PATHS, READ_ONLY_PATHS, SIGNED_GET_PATHS};

/// Состояние одного запроса.
pub struct Cx {
    pub ip: IpAddr,
    /// Контур: собеседник доказал сертификатом, что он хаб.
    pub shield: bool,
    presigned: bool,
    pub v2_nonce: Option<String>,
    pub v2_key: Option<Vec<u8>>,
    deny: String,
    close: bool,
}

impl Cx {
    fn new(ip: IpAddr, shield: bool) -> Self {
        Self {
            ip,
            shield,
            presigned: false,
            v2_nonce: None,
            v2_key: None,
            deny: String::new(),
            close: false,
        }
    }
}

fn server_name() -> String {
    format!("BlackFoxAgent/{}", super::VERSION)
}

/// Принимать соединения открытого порта (mux — и TLS контура на нём же).
pub fn listen(node: &Arc<HubNode>, l: TcpListener, mux: bool) {
    let w = Arc::downgrade(node);
    std::thread::Builder::new()
        .name("hub-node".into())
        .spawn(move || {
            for s in l.incoming() {
                let Some(node) = w.upgrade() else { return };
                if node.stopped() {
                    return;
                }
                let Ok(s) = s else { continue };
                let Ok(peer) = s.peer_addr() else { continue };
                let _ = std::thread::Builder::new()
                    .name("hub-conn".into())
                    .spawn(move || {
                        if mux {
                            serve_shield(&node, s, peer, true)
                        } else {
                            serve_plain(&node, Box::new(s), peer.ip())
                        }
                    });
            }
        })
        .expect("поток узла хаба");
}

/// Порт контура (отдельный, `--shield-port`).
pub fn listen_shield(node: &Arc<HubNode>, l: TcpListener) {
    let w = Arc::downgrade(node);
    std::thread::Builder::new()
        .name("hub-shield".into())
        .spawn(move || {
            for s in l.incoming() {
                let Some(node) = w.upgrade() else { return };
                if node.stopped() {
                    return;
                }
                let Ok(s) = s else { continue };
                let Ok(peer) = s.peer_addr() else { continue };
                let _ = std::thread::Builder::new()
                    .name("hub-shield-conn".into())
                    .spawn(move || serve_shield(&node, s, peer, false));
            }
        })
        .expect("поток контура");
}

/// `plain_allowed`: открытый HTTP на общем порту — самой машине всегда, частным адресам — пока узел ещё
/// принимает общий секрет кластера.
pub fn plain_allowed(node: &HubNode, ip: IpAddr) -> bool {
    if guard::is_loopback(ip) {
        return true;
    }
    !node.creds().is_some_and(|c| c.v1_disabled) && guard::is_private(ip)
}

/// Соединение порта контура: сигнатура, TLS 1.3 с сертификатом клиента — за FIRST_BYTE_S + HEADER_S
/// целиком; до конца рукопожатия соединение «ожидающее».
fn serve_shield(node: &Arc<HubNode>, s: TcpStream, peer: SocketAddr, mux: bool) {
    let ip = guard::canon(peer.ip());
    let l = &node.cfg.limits;
    let Some(key) = node.shield_pending.enter(ip, node.trusted.is(ip, l.trust), l.pending_per_ip, l.pending_total) else {
        return;
    };
    let deadline = Instant::now() + l.first_byte + l.header;
    let res = handshake(node, s, deadline, &|| node.shield_pending.evicted(&key), mux, ip);
    node.shield_pending.leave(&key);
    match res {
        Some(Hand::Plain(s)) => serve_plain(node, Box::new(s), ip),
        Some(Hand::Tls(tls)) => {
            // C0+C1: личность — сразу после рукопожатия, до слота
            let ident = tls
                .conn
                .peer_certificates()
                .and_then(|c| c.first())
                .map(|c| super::shield::identity_of(c.as_ref()))
                .unwrap_or_default();
            if ident != super::shield::HUB_IDENTITY {
                return;
            }
            node.trusted.mark(ip);
            if !node.shield_slots.acquire(l.slot_wait) {
                let mut t = tls;
                let _ = t.write_all(http::BUSY);
                return;
            }
            let mut conn = Conn::new(Box::new(tls), l.pending_poll, l.recv);
            loop {
                let mut cx = Cx::new(ip, true);
                if !conn.first_byte(&|| node.stopped()) {
                    break;
                }
                match one_request(node, &mut conn, &mut cx) {
                    Ok(true) | Err(_) => break,
                    Ok(false) => {}
                }
            }
            node.shield_slots.release();
        }
        None => {}
    }
}

enum Hand {
    Plain(TcpStream),
    Tls(rustls::StreamOwned<rustls::ServerConnection, TcpStream>),
}

fn handshake(
    node: &HubNode,
    s: TcpStream,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
    mux: bool,
    ip: IpAddr,
) -> Option<Hand> {
    let poll = node.cfg.limits.pending_poll;
    let wait = || -> io::Result<Duration> {
        let now = Instant::now();
        if now >= deadline || cancelled() || node.stopped() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "срок рукопожатия истёк"));
        }
        Ok((deadline - now).min(poll).max(Duration::from_millis(1)))
    };
    let mut first = [0u8; 1];
    loop {
        s.set_read_timeout(Some(wait().ok()?)).ok()?;
        match s.peek(&mut first) {
            Ok(0) => return None,
            Ok(_) => break,
            Err(e) if http::timed_out(&e) => continue,
            Err(_) => return None,
        }
    }
    if first[0] == super::shield::MAGIC[0] {
        let mut got = Vec::new();
        while got.len() < super::shield::MAGIC.len() {
            let mut b = vec![0u8; super::shield::MAGIC.len() - got.len()];
            s.set_read_timeout(Some(wait().ok()?)).ok()?;
            match (&s).read(&mut b) {
                Ok(0) => return None,
                Ok(n) => got.extend_from_slice(&b[..n]),
                Err(e) if http::timed_out(&e) => continue,
                Err(_) => return None,
            }
        }
        if got != super::shield::MAGIC {
            return None;
        }
    } else if first[0] != 0x16 {
        if mux && first[0].is_ascii_alphabetic() && plain_allowed(node, ip) {
            s.set_read_timeout(None).ok();
            return Some(Hand::Plain(s));
        }
        return None;
    }
    let cfg = node.shield.read().unwrap().clone()?;
    let mut conn = rustls::ServerConnection::new(cfg).ok()?;
    let mut sock = s;
    while conn.is_handshaking() {
        sock.set_read_timeout(Some(wait().ok()?)).ok()?;
        sock.set_write_timeout(Some(Duration::from_secs(10))).ok()?;
        match conn.complete_io(&mut sock) {
            Ok(_) => {}
            Err(e) if http::timed_out(&e) => continue,
            Err(_) => return None,
        }
    }
    sock.set_read_timeout(None).ok();
    Some(Hand::Tls(rustls::StreamOwned::new(conn, sock)))
}

/// Соединение открытого HTTP (`Handler.handle`): до конца заголовков — «ожидающее» (без слота, срок
/// HEADER_S), слот — на время одного запроса.
fn serve_plain(node: &Arc<HubNode>, s: Box<dyn http::Stream>, ip: IpAddr) {
    let ip = guard::canon(ip);
    let l = node.cfg.limits.clone();
    let mut conn = Conn::new(s, l.pending_poll, l.recv);
    loop {
        if node.stopped() {
            return;
        }
        let Some(key) = node
            .pending
            .enter(ip, node.trusted.is(ip, l.trust), l.pending_per_ip, l.pending_total)
        else {
            return; // сверх предела ожидающих — закрыть сразу (C2)
        };
        let cancel = || node.pending.evicted(&key) || node.stopped();
        conn.arm(Some(l.first_byte));
        if !conn.first_byte(&cancel) {
            node.pending.leave(&key);
            return;
        }
        conn.arm(Some(l.header));
        let head = conn.read_head(&cancel);
        conn.arm(None);
        let req = match head {
            Ok(r) => r,
            Err(ReadErr::Bad(code, msg)) => {
                node.pending.leave(&key);
                let _ = conn.write_all(&http::error_page(code, msg, &server_name()));
                return;
            }
            Err(_) => {
                node.pending.leave(&key);
                return;
            }
        };
        let mut cx = Cx::new(ip, false);
        // _admit: доказанный HMAC запрос или доверенный адрес — с запасом хаба и без лимита на адрес
        let proven = proof(node, &req, &mut cx);
        node.pending.leave(&key);
        let trusted = proven || node.trusted.is(ip, l.trust);
        let over = {
            let mut m = node.per_ip.lock().unwrap();
            let n = m.get(&ip).copied().unwrap_or(0);
            let over = !trusted && n >= l.slot_per_ip;
            if !over {
                m.insert(ip, n + 1);
            }
            over
        };
        if over {
            let _ = conn.write_all(http::BUSY);
            return;
        }
        let slot = pick_slot(node, ip, trusted);
        let close = match slot {
            None => {
                let _ = conn.write_all(http::BUSY);
                true
            }
            Some(sem) => {
                let r = dispatch(node, &mut conn, &req, &mut cx);
                sem.release();
                r.unwrap_or(true)
            }
        };
        {
            let mut m = node.per_ip.lock().unwrap();
            match m.get(&ip).copied().unwrap_or(0) {
                0 | 1 => {
                    m.remove(&ip);
                }
                n => {
                    m.insert(ip, n - 1);
                }
            }
        }
        if close {
            return;
        }
    }
}

/// -> занятый семафор или None (503).
fn pick_slot<'a>(node: &'a HubNode, ip: IpAddr, hub: bool) -> Option<&'a guard::Sem> {
    let l = &node.cfg.limits;
    if !(guard::is_private(ip) || guard::ip_in(ip, &node.cfg.allow)) {
        return node.outside_slots.acquire(l.slot_wait).then_some(&node.outside_slots);
    }
    if node.conn_slots.acquire(if hub { Duration::ZERO } else { l.slot_wait }) {
        return Some(&node.conn_slots);
    }
    (hub && node.hub_slots.acquire(l.slot_wait)).then_some(&node.hub_slots)
}

/// Один запрос на соединении контура (слот уже взят).
fn one_request(node: &Arc<HubNode>, conn: &mut Conn, cx: &mut Cx) -> io::Result<bool> {
    conn.arm(None);
    let req = match conn.read_head(&|| false) {
        Ok(r) => r,
        Err(ReadErr::Bad(code, msg)) => {
            conn.write_all(&http::error_page(code, msg, &server_name()))?;
            return Ok(true);
        }
        Err(_) => return Ok(true),
    };
    dispatch(node, conn, &req, cx)
}

/// `_proof`: подпись чтения доказана HMAC уже по заголовкам (GET без тела; nonce расходуется).
fn proof(node: &HubNode, req: &Request, cx: &mut Cx) -> bool {
    cx.presigned = false;
    let secret = node.secret();
    if secret.is_empty() || req.h("X-BF-Sig").is_empty() || req.method != "GET" {
        return false;
    }
    if verify_v1(node, &secret, "GET", req.path(), b"", req).is_ok() {
        cx.presigned = true;
        node.trusted.mark(cx.ip);
        return true;
    }
    false
}

fn v1_headers(req: &Request) -> bf_proto::sign_v1::Headers {
    bf_proto::sign_v1::Headers {
        ts: req.h("X-BF-Ts").into(),
        nonce: req.h("X-BF-Nonce").into(),
        sig: req.h("X-BF-Sig").into(),
    }
}

/// `verify_signature` v1: missing → ts → окно → формат nonce (если nonce хранятся в файле) → HMAC → повтор.
pub fn verify_v1(node: &HubNode, secret: &str, method: &str, path: &str, body: &[u8], req: &Request) -> Result<(), String> {
    let h = v1_headers(req);
    let now = bf_proto::unix_now();
    let r = bf_proto::sign_v1::verify_signature(secret, method, path, body, &h, now, None);
    use bf_proto::SigError as E;
    match r {
        Err(e @ (E::Missing | E::BadTimestamp | E::Stale(_))) => return Err(e.to_string()),
        _ if node.nonces.lock().unwrap().active() && !guard::nonce_ok(&h.nonce) => {
            return Err("некорректный nonce".into());
        }
        Err(e) => return Err(e.to_string()),
        Ok(()) => {}
    }
    let ts = h.ts.trim().parse::<i64>().unwrap_or(now as i64);
    if !node.nonces.lock().unwrap().remember(&h.nonce, ts) {
        return Err(bf_proto::SigError::Replay.to_string());
    }
    Ok(())
}

fn v2_headers(req: &Request) -> bf_proto::sign_v2::Headers {
    bf_proto::sign_v2::Headers {
        node: req.h(bf_proto::sign_v2::HEADER_NODE).into(),
        kver: req.h(bf_proto::sign_v2::HEADER_KVER).into(),
        ts: req.h("X-BF-Ts").into(),
        nonce: req.h("X-BF-Nonce").into(),
        sig: req.h(bf_proto::sign_v2::HEADER_SIG).into(),
    }
}

/// `verify_signature_v2` (направление хаб → узел) с общим хранилищем nonce.
pub fn verify_v2(node: &HubNode, method: &str, target: &str, body: &[u8], req: &Request) -> Result<(), String> {
    let creds = node.creds().ok_or("нет подписи v2")?;
    let h = v2_headers(req);
    let now = bf_proto::unix_now();
    bf_proto::sign_v2::verify_signature(
        Some(&creds.proto()),
        method,
        target,
        body,
        &h,
        bf_proto::sign_v2::Direction::H2n,
        now,
        None,
    )
    .map_err(|e| e.to_string())?;
    let ts = h.ts.trim().parse::<i64>().unwrap_or(now as i64);
    if !node.nonces.lock().unwrap().remember(&h.nonce, ts) {
        return Err(bf_proto::SigError::Replay.to_string());
    }
    Ok(())
}

/// `request_key`: ключ, которым подписан принятый запрос v2 — им же подписывается ответ.
fn request_key(node: &HubNode, req: &Request) -> Option<Vec<u8>> {
    let c = node.creds()?;
    let kver = req.h(bf_proto::sign_v2::HEADER_KVER).trim().parse::<i64>().ok();
    match (&c.prev, kver) {
        (Some((pk, key, _)), Some(k)) if k == *pk && k != c.kver => Some(key.clone()),
        _ => Some(c.k_node.clone()),
    }
}

/// Ответ JSON (`_json`): без CORS, `Cache-Control: no-store`, подпись ответа на запрос v2.
pub fn send_json(conn: &mut Conn, node: &HubNode, cx: &mut Cx, code: u16, data: &Value, close: bool) -> io::Result<()> {
    let body = bf_proto::pyjson::to_string(data).unwrap_or_else(|_| "{}".into()).into_bytes();
    let mut h: Vec<(&str, String)> = vec![
        ("Content-Type", "application/json; charset=utf-8".into()),
        ("Content-Length", body.len().to_string()),
        ("Cache-Control", "no-store".into()),
    ];
    if let Some(nonce) = &cx.v2_nonce
        && let Some(c) = node.creds()
    {
        let key = cx.v2_key.clone().unwrap_or(c.k_node);
        h.push(("X-BF-Resp-Sig", bf_proto::sign_v2::resp_signature(&key, nonce, code, Some(&body))));
    }
    if close {
        h.push(("Connection", "close".into()));
        cx.close = true;
    }
    let mut out = http::head(code, &server_name(), &h);
    out.extend_from_slice(&body);
    conn.write_all(&out)
}

fn forbidden(conn: &mut Conn, node: &HubNode, cx: &mut Cx, close: bool) -> io::Result<()> {
    let d = json!({"error": "forbidden", "reason": cx.deny});
    send_json(conn, node, cx, 403, &d, close)
}

/// `_host_ok`: защита от DNS-rebinding; подписанный запрос — не страница браузера.
fn host_ok(node: &HubNode, conn: &mut Conn, req: &Request, cx: &mut Cx) -> io::Result<bool> {
    if cx.shield || cx.presigned {
        return Ok(true);
    }
    let path = req.path();
    let host = req.header("Host");
    let ro = req.method == "GET" && READ_ONLY_PATHS.contains(&path);
    if guard::host_allowed(host, ro, &|| node.machine_names()) {
        return Ok(true);
    }
    if !node.secret().is_empty() && req.method == "POST" && POST_PATHS.contains(&path) && !req.h("X-BF-Sig").is_empty() {
        return Ok(true);
    }
    if node.creds().is_some() && !req.h("X-BF-Sig2").is_empty() && (req.method == "GET" || POST_PATHS.contains(&path)) {
        return Ok(true);
    }
    let name: String = host.unwrap_or("").chars().take(120).collect();
    {
        let mut r = node.rejected.lock().unwrap();
        if !r.iter().any(|x| x.0 == name) {
            eprintln!(
                "[!] Host «{name}» отвергнут (DNS-rebinding?): если это имя узла, задайте его в BLACKFOX_ALLOWED_HOSTS"
            );
        }
        r.retain(|x| x.0 != name);
        let skip = r.len().saturating_sub(4);
        r.drain(..skip);
        r.push((name.clone(), super::state::now_iso()));
    }
    send_json(
        conn,
        node,
        cx,
        421,
        &json!({"error": "misdirected request", "reason": format!(
            "неизвестное имя в Host (защита от DNS-rebinding): {name} — задайте адрес узла IP-адресом или добавьте имя в BLACKFOX_ALLOWED_HOSTS")}),
        true,
    )?;
    Ok(false)
}

fn enrolled(node: &HubNode) -> bool {
    node.has_creds() || node.insecure_test()
}

fn net_ok(node: &HubNode, cx: &mut Cx) -> bool {
    if guard::is_private(cx.ip) || guard::ip_in(cx.ip, &node.cfg.allow) {
        return true;
    }
    cx.deny = format!("адрес {} вне разрешённых сетей", cx.ip);
    false
}

/// `_authorized`: сети → подпись v2 → (v1 выключена?) → подпись v1 → токен → открыто (без секрета).
fn authorized(node: &HubNode, req: &Request, body: &[u8], cx: &mut Cx) -> bool {
    if !net_ok(node, cx) {
        return false;
    }
    let creds = node.creds();
    if creds.is_some() && !req.h("X-BF-Sig2").is_empty() {
        if cx.v2_nonce.is_some() {
            return true;
        }
        return match verify_v2(node, &req.method, &req.target, body, req) {
            Ok(()) => {
                cx.v2_nonce = Some(req.h("X-BF-Nonce").to_string());
                cx.v2_key = request_key(node, req);
                node.trusted.mark(cx.ip);
                true
            }
            Err(why) => {
                cx.deny = why;
                false
            }
        };
    }
    if creds.as_ref().is_some_and(|c| c.v1_disabled) {
        cx.deny = "узел принимает только подпись v2".into();
        return false;
    }
    let secret = node.secret();
    if creds.is_some() && secret.is_empty() {
        // Строже Python: у node_agent.py узел с личностью v2 без общего секрета пропускал запрос с подписью v1
        // «верного формата» (проверять её нечем) и неподписанное чтение. Хаб подписывает такому узлу всё ключом
        // узла (bf-hub `outbound::node_guard`), поэтому без подписи v2 — отказ.
        cx.deny = "нужна подпись v2: у узла нет общего секрета кластера".into();
        return false;
    }
    if !secret.is_empty() {
        if cx.presigned {
            return true;
        }
        return match verify_v1(node, &secret, &req.method, req.path(), body, req) {
            Ok(()) => {
                node.trusted.mark(cx.ip);
                true
            }
            Err(why) => {
                cx.deny = why;
                false
            }
        };
    }
    if !node.cfg.token.is_empty() {
        let ok = bf_proto::ct_eq(req.h("X-BF-Token").as_bytes(), node.cfg.token.as_bytes());
        if !ok {
            cx.deny = "неверный токен".into();
        }
        return ok;
    }
    true
}

fn get_allowed(node: &HubNode, req: &Request, path: &str, cx: &mut Cx) -> bool {
    if cx.shield {
        return path != "/sysinfo" || authorized(node, req, b"", cx);
    }
    if path == "/actions" && guard::is_loopback(cx.ip) {
        return true;
    }
    authorized(node, req, b"", cx)
}

/// Разбор одного запроса. -> закрыть ли соединение.
fn dispatch(node: &Arc<HubNode>, conn: &mut Conn, req: &Request, cx: &mut Cx) -> io::Result<bool> {
    let conn_hdr = req.h("Connection").to_ascii_lowercase();
    cx.close = conn_hdr == "close" || (req.version == "HTTP/1.0" && conn_hdr != "keep-alive");
    match req.method.as_str() {
        "GET" => do_get(node, conn, req, cx)?,
        "POST" => do_post(node, conn, req, cx)?,
        m => {
            let page = http::error_page(501, &format!("Unsupported method ('{m}')"), &server_name());
            conn.write_all(&page)?;
            return Ok(true);
        }
    }
    Ok(cx.close)
}

fn do_get(node: &Arc<HubNode>, conn: &mut Conn, req: &Request, cx: &mut Cx) -> io::Result<()> {
    cx.v2_nonce = None;
    cx.v2_key = None;
    if cx.shield && req.target.starts_with("/llm/") {
        return super::llm::proxy(node, conn, req, cx);
    }
    if !host_ok(node, conn, req, cx)? {
        return Ok(());
    }
    if node.creds().is_some() && !req.h("X-BF-Sig2").is_empty() {
        // чтение, подписанное ключом узла: проверяется сразу, ответ на него узел подпишет
        if let Err(why) = verify_v2(node, "GET", &req.target, b"", req) {
            cx.deny = why;
            return forbidden(conn, node, cx, false);
        }
        cx.v2_nonce = Some(req.h("X-BF-Nonce").to_string());
        cx.v2_key = request_key(node, req);
        node.trusted.mark(cx.ip);
    }
    let path = req.path().to_string();
    if matches!(path.as_str(), "/" | "/telemetry" | "/sensors") {
        node.sensors.viewed();
    }
    match path.as_str() {
        "/" | "/telemetry" => {
            let mut t = super::info::telemetry(node);
            let h = node.halt.lock().unwrap().clone();
            t["halt"] = json!({"active": h.active, "since": h.since, "by": h.by});
            return send_json(conn, node, cx, 200, &t, false);
        }
        "/health" => {
            let rej: Vec<Value> = node
                .rejected
                .lock()
                .unwrap()
                .iter()
                .map(|(h, t)| json!({"host": h, "at": t}))
                .collect();
            let d = json!({"ok": true, "version": super::VERSION, "build": node.build, "enrolled": node.has_creds(),
                           "v2": node.creds().is_some(), "release_pinned": super::update::release_pub(node).is_some(),
                           "rejected_hosts": rej});
            return send_json(conn, node, cx, 200, &d, false);
        }
        "/sensors" => {
            let d = super::info::sensors(node);
            return send_json(conn, node, cx, 200, &d, false);
        }
        _ => {}
    }
    if SIGNED_GET_PATHS.contains(&path.as_str()) && !get_allowed(node, req, &path, cx) {
        return forbidden(conn, node, cx, false);
    }
    match path.as_str() {
        "/sysinfo" => {
            let d = super::info::sysinfo(node, req.query_value("light").is_some());
            send_json(conn, node, cx, 200, &d, false)
        }
        "/downloads" => {
            let d = json!({"downloads": node.downloads.list()});
            send_json(conn, node, cx, 200, &d, false)
        }
        "/actions" => {
            let d = json!({"actions": super::actions_list(), "build": node.build, "version": super::VERSION});
            send_json(conn, node, cx, 200, &d, false)
        }
        "/speedtest" => {
            let n = match req.query_value("bytes") {
                None => 1_000_000,
                Some(v) => match v.trim().parse::<i64>() {
                    Ok(n) => n.clamp(1000, 50_000_000),
                    Err(_) => return send_json(conn, node, cx, 400, &json!({"error": "bytes — число"}), false),
                },
            } as usize;
            let mut h: Vec<(&str, String)> = vec![
                ("Content-Type", "application/octet-stream".into()),
                ("Content-Length", n.to_string()),
                ("Cache-Control", "no-store".into()),
            ];
            if cx.close {
                h.push(("Connection", "close".into()));
            }
            conn.write_all(&http::head(200, &server_name(), &h))?;
            let mut chunk = vec![0u8; 65536];
            let _ = getrandom::fill(&mut chunk);
            let mut sent = 0;
            while sent < n {
                let k = chunk.len().min(n - sent);
                conn.s.write_all(&chunk[..k])?;
                sent += k;
            }
            conn.s.flush()
        }
        _ => send_json(conn, node, cx, 404, &json!({"error": "not found"}), false),
    }
}

/// `_pre_body_auth`: всё, что проверяется без тела, — до его чтения. При отказе ответ уже отправлен.
fn pre_body_auth(node: &HubNode, conn: &mut Conn, req: &Request, cx: &mut Cx) -> io::Result<bool> {
    if !enrolled(node) {
        send_json(
            conn,
            node,
            cx,
            403,
            &json!({"error": "not_enrolled", "reason": "у узла нет секрета кластера — исполнение выключено"}),
            true,
        )?;
        return Ok(false);
    }
    if node.insecure_test() && !node.has_creds() && req.header("Origin").is_some() {
        cx.deny = "тестовый режим без секрета не принимает запросы браузерных страниц".into();
        forbidden(conn, node, cx, true)?;
        return Ok(false);
    }
    if cx.shield || !node.has_creds() {
        return Ok(true);
    }
    if !net_ok(node, cx) {
        forbidden(conn, node, cx, true)?;
        return Ok(false);
    }
    if let Some(c) = node.creds()
        && !req.h("X-BF-Sig2").is_empty()
    {
        let fresh = req
            .h("X-BF-Ts")
            .trim()
            .parse::<i64>()
            .is_ok_and(|ts| (bf_proto::unix_now() - ts as f64).abs() <= SIG_WINDOW_S);
        if fresh && req.h(bf_proto::sign_v2::HEADER_NODE) == c.node_id {
            return Ok(true);
        }
        cx.deny = "подпись v2: устаревшая метка времени или чужой узел".into();
        forbidden(conn, node, cx, true)?;
        return Ok(false);
    }
    if let Err(why) = precheck(node, req) {
        cx.deny = why;
        forbidden(conn, node, cx, true)?;
        return Ok(false);
    }
    Ok(true)
}

/// `precheck_signature`: наличие, формат, окно времени, nonce ещё не был — до чтения тела.
fn precheck(node: &HubNode, req: &Request) -> Result<(), String> {
    let (ts, nonce, sig) = (req.h("X-BF-Ts"), req.h("X-BF-Nonce"), req.h("X-BF-Sig"));
    if ts.is_empty() || nonce.is_empty() || sig.is_empty() {
        return Err("нет подписи".into());
    }
    let hex64 = sig.len() == 64 && sig.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let ts_ok = (1..=12).contains(&ts.len()) && ts.bytes().all(|b| b.is_ascii_digit());
    if !hex64 || !guard::nonce_ok(nonce) || !ts_ok {
        return Err("некорректные заголовки подписи".into());
    }
    let drift = (bf_proto::unix_now() - ts.parse::<f64>().unwrap_or(0.0)).abs();
    if drift > SIG_WINDOW_S {
        return Err(format!("метка времени устарела на {} с (проверьте часы)", drift as i64));
    }
    if node.nonces.lock().unwrap().seen(nonce) {
        return Err("повтор запроса (nonce уже использован)".into());
    }
    Ok(())
}

fn do_post(node: &Arc<HubNode>, conn: &mut Conn, req: &Request, cx: &mut Cx) -> io::Result<()> {
    cx.v2_nonce = None;
    cx.v2_key = None;
    if cx.shield && req.target.starts_with("/llm/") {
        return super::llm::proxy(node, conn, req, cx);
    }
    if !host_ok(node, conn, req, cx)? {
        return Ok(());
    }
    let path = req.path().to_string();
    if !POST_PATHS.contains(&path.as_str()) {
        return send_json(conn, node, cx, 404, &json!({"error": "not found"}), true);
    }
    if req.header("Transfer-Encoding").is_some_and(|v| !v.is_empty()) {
        return send_json(conn, node, cx, 411, &json!({"error": "нужен Content-Length (chunked не принимается)"}), true);
    }
    let n = {
        let raw = req.h("Content-Length").trim();
        if raw.is_empty() {
            0usize
        } else {
            match raw.parse::<i64>() {
                Ok(n) if n >= 0 => n as usize,
                _ => return send_json(conn, node, cx, 400, &json!({"error": "некорректный Content-Length"}), true),
            }
        }
    };
    if !pre_body_auth(node, conn, req, cx)? {
        return Ok(());
    }
    let l = node.cfg.limits.clone();
    if path == "/upload" {
        // тело — мусор для замера скорости, в подпись не входит: хаб подписывает /upload с пустым телом
        // по контуру хаб уже опознан сертификатом, но подпись v2 сверяем и там: по ней подписывается ответ
        if node.has_creds() && !authorized(node, req, b"", cx) && !cx.shield {
            return forbidden(conn, node, cx, true);
        }
        if n > l.upload_max_body {
            return send_json(conn, node, cx, 413, &json!({"error": "слишком большое тело", "max": l.upload_max_body}), true);
        }
        let got = conn.discard(n);
        if got < n {
            cx.close = true;
        }
        return send_json(conn, node, cx, 200, &json!({"received": got}), false);
    }
    if n > l.exec_max_body {
        return send_json(conn, node, cx, 413, &json!({"error": "слишком большое тело", "max": l.exec_max_body}), true);
    }
    if !cx.shield {
        // с поддельной подписью тело «по байту в 100 с» держало бы слот вечно; настоящий хаб шлёт ≤1 МБ быстро
        conn.arm(Some(l.header + Duration::from_secs_f64(n as f64 / l.body_min_rate)));
    }
    let raw = if n > 0 { conn.read_body(n) } else { Ok(vec![]) };
    conn.arm(None);
    let Ok(raw) = raw else {
        cx.close = true;
        return Ok(());
    };
    if !authorized(node, req, &raw, cx) {
        return forbidden(conn, node, cx, false);
    }
    let body: Value = serde_json::from_slice::<Value>(&raw)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let s = |k: &str| super::py_str(body.get(k).unwrap_or(&Value::Null));
    match path.as_str() {
        "/managed-access" => {
            if cx.v2_nonce.is_none() || node.creds().is_none() {
                cx.deny = "Требуется персональная подпись зарегистрированного узла".into();
                return forbidden(conn, node, cx, false);
            }
            let result = super::managed::route(node, &body);
            send_json(conn, node, cx, 200, &result, false)
        }
        "/rotate" | "/revoke" => {
            if cx.v2_nonce.is_none() {
                cx.deny = "нужна команда хаба, подписанная ключом узла".into();
                return forbidden(conn, node, cx, false);
            }
            if path == "/rotate" {
                let (ok, why) = super::enroll::rotate_key(node, body.get("new_kver"), body.get("k_node"));
                if ok {
                    cx.v2_key = node.creds().map(|c| c.k_node);
                }
                let kver = node.creds().map(|c| json!(c.kver)).unwrap_or(Value::Null);
                return send_json(conn, node, cx, if ok { 200 } else { 400 },
                                 &json!({"ok": ok, "kver": kver, "error": why}), false);
            }
            send_json(conn, node, cx, 200, &json!({"ok": true, "revoked": true}), false)?;
            let n2 = node.clone();
            let reason = s("reason");
            std::thread::spawn(move || super::enroll::revoke_self(&n2, &reason));
            Ok(())
        }
        "/hub-address" => {
            // адрес хаба меняет только сам хаб: соединение по контуру (сертификат `hub`) и подпись ключом узла
            if cx.v2_nonce.is_none() || !cx.shield {
                cx.deny = "смена адреса хаба — только командой хаба по контуру, подписанной ключом узла".into();
                return forbidden(conn, node, cx, false);
            }
            let result = super::hub_address::change(node, &body);
            send_json(conn, node, cx, 200, &result, false)
        }
        "/halt" | "/resume" => {
            let signed = cx.v2_nonce.is_some() || (!node.secret().is_empty() && !req.h("X-BF-Sig").is_empty());
            if path == "/resume" && !signed {
                cx.deny = "снять остановку можно только подписанной командой хаба".into();
                return forbidden(conn, node, cx, false);
            }
            let state = node.halt.lock().unwrap().set(path == "/halt", "hub", &s("reason"));
            println!(
                "[*] исполнение на узле {} командой хаба",
                if state["active"] == true { "остановлено" } else { "возобновлено" }
            );
            node.audit(&format!("hub-node {}: {}", path, s("reason")));
            send_json(conn, node, cx, 200, &json!({"ok": true, "halt": state}), false)
        }
        "/exec" => {
            let action = s("action");
            if action == "finalize_v2" && cx.v2_nonce.is_none() {
                cx.deny = "финализация миграции — только командой, подписанной ключом узла".into();
                return forbidden(conn, node, cx, false);
            }
            let args = body.get("args").filter(|a| super::truthy(a)).cloned().unwrap_or_else(|| json!({}));
            let result = super::actions::run_action(node, &action, &args, Some(cx.ip));
            let code = if result.get("halted").is_some_and(super::truthy) { 503 } else { 200 };
            send_json(conn, node, cx, code, &result, false)
        }
        "/download" => {
            if node.halt.lock().unwrap().active {
                return send_json(conn, node, cx, 503, &json!({"ok": false, "error": "halted", "halted": true}), false);
            }
            let job = node.downloads.start(node, &s("source"), &s("dest_subdir"), &s("sha256"));
            let code = if job.get("error").is_some_and(super::truthy) { 400 } else { 200 };
            send_json(conn, node, cx, code, &job, false)
        }
        "/download/cancel" => {
            let ok = node.downloads.cancel(&s("id"));
            send_json(conn, node, cx, 200, &json!({"ok": ok}), false)
        }
        _ => send_json(conn, node, cx, 404, &json!({"error": "not found"}), true),
    }
}
