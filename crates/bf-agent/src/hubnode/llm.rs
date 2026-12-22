//! Локальные LLM-серверы узла: прокси контура `/llm/<порт>/…` (`ShieldAgentHandler._llm_proxy`,
//! `llm_port_allowed`, node_agent.py стр. ~7158–7230) и опрос известных портов (`LLM_PROBES`, `detect_llm`,
//! стр. ~7305–7460).
//!
//! Через контур LM Studio, Ollama и llama-server могут слушать только 127.0.0.1 и не светиться в тейлнете.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::HubNode;
use super::http::{self, Conn, Request};
use super::server::{Cx, send_json};

/// Известные порты движков: (порт, движок, путь списка моделей).
pub const LLM_PROBES: [(u16, &str, &str); 8] = [
    (1234, "lmstudio", "/v1/models"),
    (1235, "llamacpp", "/v1/models"),
    (1236, "llamacpp", "/v1/models"),
    (8080, "llamacpp", "/v1/models"),
    (8000, "vllm", "/v1/models"),
    (11434, "ollama", "/api/tags"),
    (5000, "tabbyapi", "/v1/models"),
    (30000, "sglang", "/v1/models"),
];

/// Простой GET к 127.0.0.1:`port` с ответом JSON. -> (код, тело).
pub fn local_get(port: u16, path: &str, timeout: Duration) -> Option<(u16, Value)> {
    let (code, body) = local_request(port, "GET", path, &[], timeout).ok()?;
    Some((code, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

/// Запрос к локальному серверу с `Connection: close`. -> (код, тело).
pub fn local_request(port: u16, method: &str, path: &str, body: &[u8], timeout: Duration) -> io::Result<(u16, Vec<u8>)> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(5)))?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAccept-Encoding: identity\r\n");
    if method != "GET" {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    let mut rd = BufReader::new(s);
    let (code, hdrs) = read_head(&mut rd)?;
    let mut out = vec![];
    read_body(&mut rd, &hdrs, &mut out, 64 * 1024 * 1024)?;
    Ok((code, out))
}

/// Строка состояния и заголовки ответа.
pub fn read_head(rd: &mut impl BufRead) -> io::Result<(u16, Vec<(String, String)>)> {
    let mut line = String::new();
    rd.read_line(&mut line)?;
    let code = line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| io::Error::other("ответ не HTTP"))?;
    let mut hdrs = vec![];
    loop {
        let mut h = String::new();
        if rd.read_line(&mut h)? == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            hdrs.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Ok((code, hdrs))
}

fn hget<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

pub fn read_body(rd: &mut impl BufRead, hdrs: &[(String, String)], out: &mut Vec<u8>, max: usize) -> io::Result<()> {
    if hget(hdrs, "Transfer-Encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        return read_chunked(rd, out, max);
    }
    match hget(hdrs, "Content-Length").and_then(|v| v.parse::<u64>().ok()) {
        Some(n) => {
            rd.take(n.min(max as u64)).read_to_end(out)?;
        }
        None => {
            rd.take(max as u64).read_to_end(out)?;
        }
    }
    Ok(())
}

/// Тело `Transfer-Encoding: chunked`.
pub fn read_chunked(rd: &mut impl BufRead, out: &mut Vec<u8>, max: usize) -> io::Result<()> {
    loop {
        let mut line = String::new();
        if rd.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| io::Error::other("неверный кусок chunked"))?;
        if size == 0 {
            let mut t = String::new();
            while rd.read_line(&mut t)? > 2 {
                t.clear();
            }
            return Ok(());
        }
        let mut buf = vec![0u8; size];
        rd.read_exact(&mut buf)?;
        if out.len() + size > max {
            return Err(io::Error::other("ответ больше предела"));
        }
        out.extend_from_slice(&buf);
        let mut crlf = [0u8; 2];
        rd.read_exact(&mut crlf)?;
    }
}

/// Ответил ли на порту LLM-сервер (`detect_llm` по одному порту): список моделей отдаётся и это JSON.
pub fn probe(port: u16, path: &str) -> Option<Value> {
    let (code, v) = local_get(port, path, Duration::from_millis(400))?;
    (code == 200 && (v.get("data").is_some() || v.get("models").is_some())).then_some(v)
}

/// `detect_llm`: какие известные LLM-серверы отвечают на 127.0.0.1.
pub fn detect(extra: &[(u16, String)]) -> Vec<Value> {
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    let probes = LLM_PROBES
        .iter()
        .map(|(p, e, path)| (*p, e.to_string(), path.to_string()))
        .chain(extra.iter().map(|(p, e)| {
            let path = if e == "ollama" { "/api/tags" } else { "/v1/models" };
            (*p, e.clone(), path.to_string())
        }));
    for (port, engine, path) in probes {
        if !seen.insert(port) {
            continue;
        }
        if let Some(v) = probe(port, &path) {
            let models: Vec<Value> = if engine == "ollama" {
                v["models"].as_array().into_iter().flatten().filter_map(|m| m.get("name").cloned()).collect()
            } else {
                v["data"].as_array().into_iter().flatten().filter_map(|m| m.get("id").cloned()).collect()
            };
            out.push(json!({"port": port, "engine": engine, "models": models,
                            "url": format!("http://127.0.0.1:{port}")}));
        }
    }
    out
}

/// `llm_port_allowed`: порт не из списка открывается, только если на нём сейчас отвечает LLM-сервер
/// (известный порт движка или порт из командной строки LLM-процесса).
fn port_allowed(node: &HubNode, port: u16) -> bool {
    let probe_path = LLM_PROBES
        .iter()
        .find(|p| p.0 == port)
        .map(|p| p.2.to_string())
        .or_else(|| {
            super::engines::llm_port_owners(node)
                .get(&port)
                .map(|e| if e == "ollama" { "/api/tags".to_string() } else { "/v1/models".to_string() })
        });
    probe_path.is_some_and(|p| probe(port, &p).is_some())
}

/// `/llm/<порт>/<путь>` → `http://127.0.0.1:<порт>/<путь>`; ответ — потоком (chunked), как есть.
pub fn proxy(node: &Arc<HubNode>, conn: &mut Conn, req: &Request, cx: &mut Cx) -> io::Result<()> {
    let rest = &req.target["/llm/".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let tail = &rest[digits.len()..];
    let port = digits.parse::<u16>().ok().filter(|_| (2..=5).contains(&digits.len()) && tail.starts_with('/'));
    if let Some(p) = port
        && !node.llm_ports.lock().unwrap().contains(&p)
        && port_allowed(node, p)
    {
        node.llm_ports.lock().unwrap().insert(p); // движок поднят после старта агента
    }
    let Some(port) = port.filter(|p| node.llm_ports.lock().unwrap().contains(p)) else {
        return send_json(conn, node, cx, 403, &json!({"error": "порт LLM не разрешён"}), false);
    };
    let n = req.h("Content-Length").trim().parse::<usize>().unwrap_or(0);
    let body = if n > 0 { conn.read_body(n)? } else { vec![] };
    let up = (|| -> io::Result<_> {
        let mut s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_secs(10))?;
        s.set_read_timeout(Some(Duration::from_secs(600)))?;
        let mut head = format!("{} {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n", req.method, tail);
        for (k, v) in &req.headers {
            let lk = k.to_ascii_lowercase();
            if !["host", "connection", "content-length", "transfer-encoding", "accept-encoding"].contains(&lk.as_str()) {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
        }
        if n > 0 || req.method == "POST" {
            head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        head.push_str("Accept-Encoding: identity\r\nConnection: close\r\n\r\n");
        s.write_all(head.as_bytes())?;
        s.write_all(&body)?;
        let mut rd = BufReader::new(s);
        let (code, hdrs) = read_head(&mut rd)?;
        Ok((rd, code, hdrs))
    })();
    let (mut rd, code, hdrs) = match up {
        Ok(x) => x,
        Err(e) => {
            return send_json(conn, node, cx, 502, &json!({"error": format!("LLM-сервер узла недоступен: {e}")}), false);
        }
    };
    let mut h: Vec<(&str, String)> = vec![];
    for (k, v) in &hdrs {
        let lk = k.to_ascii_lowercase();
        if !["transfer-encoding", "connection", "content-length"].contains(&lk.as_str()) {
            h.push((k.as_str(), v.clone()));
        }
    }
    h.push(("Transfer-Encoding", "chunked".into()));
    conn.write_all(&http::head(code, &format!("BlackFoxAgent/{}", super::VERSION), &h))?;
    let chunked = hget(&hdrs, "Transfer-Encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let mut left = hget(&hdrs, "Content-Length").and_then(|v| v.parse::<u64>().ok());
    let send = |conn: &mut Conn, data: &[u8]| -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut f = format!("{:x}\r\n", data.len()).into_bytes();
        f.extend_from_slice(data);
        f.extend_from_slice(b"\r\n");
        conn.write_all(&f)
    };
    if chunked {
        loop {
            let mut line = String::new();
            if rd.read_line(&mut line)? == 0 {
                break;
            }
            let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or("").trim(), 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            let mut buf = vec![0u8; size];
            rd.read_exact(&mut buf)?;
            let mut crlf = [0u8; 2];
            rd.read_exact(&mut crlf)?;
            send(conn, &buf)?;
        }
    } else {
        let mut buf = vec![0u8; 65536];
        loop {
            let want = match left {
                Some(0) => break,
                Some(n) => (n as usize).min(buf.len()),
                None => buf.len(),
            };
            let k = rd.read(&mut buf[..want])?;
            if k == 0 {
                break;
            }
            if let Some(n) = left.as_mut() {
                *n -= k as u64;
            }
            send(conn, &buf[..k])?;
        }
    }
    conn.write_all(b"0\r\n\r\n")
}
