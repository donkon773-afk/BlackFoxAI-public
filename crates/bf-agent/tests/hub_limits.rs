//! Перенос `tests/test_agent_body_limits.py` и `tests/test_agent_dos.py` (M6, C2, C3): доступ проверяется до
//! чтения тела, пределы тел, слоты, запас хаба, предел на адрес, ожидающие соединения, медленные заголовки
//! и тела.
mod common;
use common::*;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use bf_agent::hubnode::FakeNodeHost;
use serde_json::json;

fn connect_from(port: u16, src: &str) -> Option<TcpStream> {
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).ok()?;
    s.bind(&format!("{src}:0").parse::<SocketAddr>().ok()?.into()).ok()?;
    s.connect(&SocketAddr::from(([127, 0, 0, 1], port)).into()).ok()?;
    Some(s.into())
}

fn src_ok(src: &str) -> bool {
    std::net::TcpListener::bind(format!("{src}:0")).is_ok()
}

fn head(port: u16, method: &str, path: &str, len: usize, extra: &[String]) -> String {
    let mut h = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\n");
    for e in extra {
        h.push_str(e);
        h.push_str("\r\n");
    }
    h.push_str("\r\n");
    h
}

fn sig_lines(method: &str, path: &str, body: &[u8]) -> Vec<String> {
    sign_headers(Sign::V1(SECRET), method, path, body).into_iter().map(|(k, v)| format!("{k}: {v}")).collect()
}

/// Только заголовки (и кусок тела): если бы сервер ждал всё тело, ответа не было бы.
fn partial(port: u16, req: String, body: &[u8]) -> (Resp, f64) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let t0 = Instant::now();
    s.write_all(req.as_bytes()).unwrap();
    let _ = s.write_all(body);
    let r = read_response(&mut s);
    (r, t0.elapsed().as_secs_f64())
}

/// Держит слот: POST /exec с подписью верного формата (precheck проходит, HMAC — нет) и недосланным телом.
fn holder(port: u16, src: &str, len: usize) -> TcpStream {
    let mut s = connect_from(port, src).expect("соединение");
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).unwrap();
    let forged = vec![format!("X-BF-Ts: {}", bf_proto::unix_now() as i64), format!("X-BF-Nonce: {}", hex::encode(nonce)), format!("X-BF-Sig: {}", "0".repeat(64))];
    s.write_all(head(port, "POST", "/exec", len, &forged).as_bytes()).unwrap();
    s.write_all(b"{").unwrap();
    s
}

/// Сервер закрыл соединение (или ответил 503) за `secs`. -> время или None.
fn closed_within(s: &mut TcpStream, secs: f64) -> Option<f64> {
    let t0 = Instant::now();
    s.set_read_timeout(Some(Duration::from_secs_f64(secs))).unwrap();
    let mut b = [0u8; 4096];
    match s.read(&mut b) {
        Ok(0) => Some(t0.elapsed().as_secs_f64()),
        Ok(_) if b.starts_with(b"HTTP/1.1 503") => Some(t0.elapsed().as_secs_f64()),
        Ok(_) => None,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => None,
        Err(_) => Some(t0.elapsed().as_secs_f64()),
    }
}

fn signed_exec(port: u16, src: &str) -> (u16, f64) {
    let body = serde_json::to_vec(&json!({"action": "disk_usage", "args": {}})).unwrap();
    let mut s = connect_from(port, src).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let t0 = Instant::now();
    s.write_all(head(port, "POST", "/exec", body.len(), &sig_lines("POST", "/exec", &body)).as_bytes()).unwrap();
    s.write_all(&body).unwrap();
    let r = read_response(&mut s);
    (r.status, t0.elapsed().as_secs_f64())
}

fn health(port: u16) -> u16 {
    raw(port, format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes()).status
}

#[test]
fn unauthenticated_50mb_upload_rejected_without_reading_body() {
    let a = agent();
    let (r, dt) = partial(a.node.port(), head(a.node.port(), "POST", "/upload", 50_000_000, &[]), &[0u8; 1000]);
    assert!(r.status == 403 && r.header("Connection") == Some("close") && dt < 5.0, "{} {dt}", r.status);
}

#[test]
fn signed_upload_kept_and_capped() {
    let a = agent();
    let mut req = Req::new("POST", "/upload").body(vec![0u8; 300_000]);
    req.headers = sign_headers(Sign::V1(SECRET), "POST", "/upload", b"");
    let r = req.send(&a);
    assert_eq!((r.status, r.json()["received"].clone()), (200, json!(300_000)));
    let (r, dt) = partial(a.node.port(), head(a.node.port(), "POST", "/upload", 50_000_001, &sig_lines("POST", "/upload", b"")), b"");
    assert!(r.status == 413 && dt < 5.0);
}

#[test]
fn exec_over_1mb_is_413_without_reading() {
    let a = agent();
    let (r, dt) = partial(a.node.port(), head(a.node.port(), "POST", "/exec", 2 * 1024 * 1024, &sig_lines("POST", "/exec", b"x")), b"{");
    assert!(r.status == 413 && r.header("Connection") == Some("close") && dt < 5.0);
    assert_eq!(r.json()["max"], 1024 * 1024);
}

#[test]
fn unsigned_exec_rejected_before_body() {
    let a = agent();
    let (r, dt) = partial(a.node.port(), head(a.node.port(), "POST", "/exec", 900_000, &[]), b"{");
    assert!(r.status == 403 && dt < 5.0 && r.json()["reason"] == "нет подписи");
    let bad = vec!["X-BF-Ts: 1".into(), "X-BF-Nonce: abcdefgh".into(), format!("X-BF-Sig: {}", "0".repeat(64))];
    let (r, dt) = partial(a.node.port(), head(a.node.port(), "POST", "/exec", 900_000, &bad), b"{");
    assert!(r.status == 403 && dt < 5.0 && r.json()["reason"].as_str().unwrap().contains("устарела"));
}

#[test]
fn chunked_and_unknown_paths_not_read() {
    let a = agent();
    let p = a.node.port();
    let (r, dt) = partial(p, format!("POST /exec HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nTransfer-Encoding: chunked\r\n\r\n"), b"5\r\nhello");
    assert!(r.status == 411 && dt < 5.0);
    let (r, dt) = partial(p, head(p, "POST", "/whatever", 10_000_000, &[]), b"");
    assert!(r.status == 404 && dt < 5.0);
}

#[test]
fn reads_require_signature_when_enrolled() {
    let a = agent();
    for path in ["/speedtest?bytes=2000", "/downloads", "/sysinfo"] {
        assert_eq!(get(&a, path, Sign::None).status, 403, "{path}");
    }
    let r = get(&a, "/speedtest?bytes=2000", Sign::V1(SECRET));
    assert!(r.status == 200 && r.body.len() == 2000 && r.header("Content-Type") == Some("application/octet-stream"));
    assert_eq!(get(&a, "/speedtest?bytes=5", Sign::V1(SECRET)).body.len(), 1000);
    assert_eq!(get(&a, "/speedtest?bytes=x", Sign::V1(SECRET)).status, 400);
    assert!(get(&a, "/downloads", Sign::V1(SECRET)).json()["downloads"].is_array());
    let r = get(&a, "/actions", Sign::V1(SECRET)).json();
    assert_eq!(r["build"], json!(a.node.build));
    let r = get(&a, "/actions", Sign::None);
    assert!(r.status == 200 && r.json()["actions"]["shell"].is_string());
    assert_eq!(r.json()["actions"].as_object().unwrap().len(), 44);
}

#[test]
fn connection_slots_bounded_and_keepalive_idle_does_not_hold_slot() {
    let a = agent_with(SECRET, |c| { c.limits.max_threads = 1; c.limits.hub_reserve = 0; c.limits.slot_wait = Duration::from_millis(300); }, FakeNodeHost::new());
    let p = a.node.port();
    // keep-alive: между запросами слот свободен
    let mut ka = TcpStream::connect(("127.0.0.1", p)).unwrap();
    ka.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let req = format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n\r\n");
    ka.write_all(req.as_bytes()).unwrap();
    assert_eq!(read_response(&mut ka).status, 200);
    assert_eq!(health(p), 200);
    ka.write_all(req.as_bytes()).unwrap();
    assert_eq!(read_response(&mut ka).status, 200, "то же соединение keep-alive живо");
    drop(ka);
    let hold = holder(p, "127.0.0.1", 100);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(health(p), 503);
    drop(hold);
    let ok = (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        health(p) == 200
    });
    assert!(ok, "слот вернулся");
}

#[test]
fn per_ip_cap_and_hub_signature_passes() {
    let a = agent_with(SECRET, |c| c.limits.slot_per_ip = 2, FakeNodeHost::new());
    let p = a.node.port();
    let socks: Vec<_> = (0..2).map(|_| holder(p, "127.0.0.1", 100)).collect();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(health(p), 503);
    assert_eq!(get(&a, "/sysinfo?light=1", Sign::V1(SECRET)).status, 200, "подпись по HMAC — сверх предела");
    drop(socks);
}

#[test]
fn forged_post_gets_no_hub_reserve() {
    if !src_ok("127.0.0.2") || !src_ok("127.0.0.3") {
        eprintln!("адреса 127.0.0.x недоступны — пропуск");
        return;
    }
    let a = agent_with(SECRET, |c| { c.limits.max_threads = 2; c.limits.hub_reserve = 2; c.limits.slot_per_ip = 2; c.limits.slot_wait = Duration::from_millis(300); }, FakeNodeHost::new());
    let p = a.node.port();
    assert_eq!(get(&a, "/sysinfo?light=1", Sign::V1(SECRET)).status, 200);
    let mut socks = vec![];
    for src in ["127.0.0.2", "127.0.0.2", "127.0.0.2", "127.0.0.3", "127.0.0.3"] {
        socks.push(holder(p, src, 1_000_000));
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(a.node.hub_slots.available(), 2, "поддельная подпись заняла запас хаба");
    for s in socks.iter_mut().skip(2) {
        assert!(closed_within(s, 2.0).is_some());
    }
    let (st, dt) = signed_exec(p, "127.0.0.1");
    assert!(st == 200 && dt < 3.0, "{st} {dt}");
    assert_eq!(get(&a, "/sysinfo?light=1", Sign::V1(SECRET)).status, 200);
}

#[test]
fn idle_and_slow_sockets_do_not_starve_hub() {
    if !["127.0.0.2", "127.0.0.3", "127.0.0.4", "127.0.0.5"].iter().all(|s| src_ok(s)) {
        return;
    }
    let a = agent_with(SECRET, |c| { c.limits.max_threads = 4; c.limits.slot_wait = Duration::from_millis(300); }, FakeNodeHost::new());
    let p = a.node.port();
    let mut socks = vec![];
    for _ in 0..40 {
        if let Some(s) = connect_from(p, "127.0.0.2") {
            socks.push(s);
        }
    }
    for _ in 0..6 {
        let mut s = connect_from(p, "127.0.0.3").unwrap();
        s.write_all(b"GET /health HTTP/1.1\r\n").unwrap();
        socks.push(s);
    }
    std::thread::sleep(Duration::from_millis(500));
    let (st, dt) = signed_exec(p, "127.0.0.1");
    assert!(st == 200 && dt < 3.0, "{st} {dt}");
    let probe = |src: &str| {
        let mut s = connect_from(p, src).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.write_all(format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
        read_response(&mut s).status
    };
    assert_eq!(probe("127.0.0.4"), 200);
    for _ in 0..4 {
        socks.push(holder(p, "127.0.0.5", 100));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(probe("127.0.0.4"), 503, "общие слоты заняты, неподписанному места нет");
    a.node.trusted.clear();
    assert_eq!(get(&a, "/sysinfo?light=1", Sign::V1(SECRET)).status, 200, "GET хаба — из запаса по HMAC");
    let (st, dt) = signed_exec(p, "127.0.0.1");
    assert!(st == 200 && dt < 3.0);
}

#[test]
fn pending_per_ip_closed_at_once() {
    if !src_ok("127.0.0.2") {
        return;
    }
    let a = agent_with(SECRET, |c| c.limits.pending_per_ip = 3, FakeNodeHost::new());
    let p = a.node.port();
    let mut socks: Vec<_> = (0..8).map(|_| connect_from(p, "127.0.0.2").unwrap()).collect();
    let closed = socks.iter_mut().filter_map(|s| closed_within(s, 1.0)).count();
    assert_eq!(closed, 5);
    let (st, dt) = signed_exec(p, "127.0.0.1");
    assert!(st == 200 && dt < 3.0);
}

#[test]
fn pending_total_but_hub_passes_and_untrusted_hub_evicts_oldest() {
    if !src_ok("127.0.0.2") || !src_ok("127.0.0.3") {
        return;
    }
    let a = agent_with(SECRET, |c| { c.limits.pending_per_ip = 3; c.limits.pending_total = 4; }, FakeNodeHost::new());
    let p = a.node.port();
    let mut socks = vec![];
    for src in ["127.0.0.2", "127.0.0.3"] {
        for _ in 0..3 {
            socks.push(connect_from(p, src).unwrap());
        }
    }
    let closed = socks.iter_mut().filter_map(|s| closed_within(s, 1.0)).count();
    assert_eq!(closed, 2);
    a.node.trusted.mark("127.0.0.1".parse().unwrap());
    let (st, dt) = signed_exec(p, "127.0.0.1");
    assert!(st == 200 && dt < 3.0);
    drop(socks);

    let b = agent_with(SECRET, |c| { c.limits.pending_per_ip = 3; c.limits.pending_total = 5; }, FakeNodeHost::new());
    let p = b.node.port();
    let mut socks = vec![];
    for src in ["127.0.0.2", "127.0.0.2", "127.0.0.2", "127.0.0.3", "127.0.0.3"] {
        socks.push(connect_from(p, src).unwrap());
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(b.node.pending.count(), 5);
    b.node.trusted.clear();
    let (st, dt) = signed_exec(p, "127.0.0.1");
    assert!(st == 200 && dt < 3.0, "{st} {dt}");
    assert!(closed_within(&mut socks[0], 2.0).is_some(), "вытеснено старейшее у 127.0.0.2");
    assert!(socks[1..].iter_mut().all(|s| closed_within(s, 0.2).is_none()));
}

#[test]
fn slow_headers_cut_by_total_deadline() {
    let a = agent_with(SECRET, |c| c.limits.header = Duration::from_secs(1), FakeNodeHost::new());
    let mut s = TcpStream::connect(("127.0.0.1", a.node.port())).unwrap();
    s.write_all(b"GET /health HTTP/1.1\r\n").unwrap();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(6) {
        if s.write_all(b"X").is_err() || closed_within(&mut s, 0.3).is_some() {
            break;
        }
    }
    assert!(t0.elapsed() < Duration::from_secs(4), "медленные заголовки не оборваны");
}

#[test]
fn idle_connection_cut_after_first_byte_wait() {
    let a = agent_with(SECRET, |c| c.limits.first_byte = Duration::from_millis(500), FakeNodeHost::new());
    let mut s = TcpStream::connect(("127.0.0.1", a.node.port())).unwrap();
    let dt = closed_within(&mut s, 4.0);
    assert!(dt.is_some_and(|d| d < 3.0), "{dt:?}");
}

#[test]
fn slow_body_before_hmac_cut_but_signed_body_read() {
    let a = agent_with(SECRET, |c| c.limits.header = Duration::from_secs(1), FakeNodeHost::new());
    let mut s = holder(a.node.port(), "127.0.0.1", 1000);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(6) {
        if s.write_all(b" ").is_err() || closed_within(&mut s, 0.3).is_some() {
            break;
        }
    }
    assert!(t0.elapsed() < Duration::from_secs(4), "медленное тело не оборвано");
    let (st, r) = exec(&a, "disk_usage", json!({"pad": "x".repeat(600_000)}), Sign::V1(SECRET));
    assert!(st == 200 && r["ok"] == true, "{r}");
}
