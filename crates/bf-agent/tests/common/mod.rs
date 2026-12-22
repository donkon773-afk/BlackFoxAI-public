//! Общее для тестов узла хаба (`tests/_agent_server.py`): узел на 127.0.0.1 на свободном порту, временная
//! папка моделей, тестовый секрет; клиент HTTP/1.1 с подписями v1 и v2 из `bf-proto` хаба.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bf_agent::hubnode::{Config, FakeNodeHost, HubNode};
use serde_json::{Value, json};

pub const SECRET: &str = "test-cluster-secret-0123456789abcdef";
pub const NODE_ID: &str = "pc_test";

pub struct Agent {
    pub node: Arc<HubNode>,
    pub host: Arc<FakeNodeHost>,
    pub dir: tempfile::TempDir,
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.node.shutdown();
    }
}

pub fn models(dir: &std::path::Path) -> PathBuf {
    dir.join("lmstudio").join("models")
}

/// Ключ узла v2 для тестов.
pub fn k_node() -> Vec<u8> {
    bf_proto::sign_v2::derive_k_node(b"test master key", NODE_ID, 1).to_vec()
}

/// Узел с секретом кластера (`agent` из _agent_server.py).
pub fn agent() -> Agent {
    agent_with(SECRET, |_| {}, FakeNodeHost::new())
}

/// Узел без секрета (`bare`).
pub fn bare() -> Agent {
    agent_with("", |_| {}, FakeNodeHost::new())
}

pub fn agent_with(secret: &str, tune: impl FnOnce(&mut Config), host: FakeNodeHost) -> Agent {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::test(dir.path(), secret);
    tune(&mut cfg);
    let host = Arc::new(host);
    let node = HubNode::start_with(cfg, host.clone(), None).unwrap();
    // имена тейлнета — без вызова настоящего tailscale
    *node.ts_override.lock().unwrap() = Some(json!({"available": true, "self": {"dns_name": "my-node.tail1234.ts.net", "hostname": "My-Node"}}));
    Agent { node, host, dir }
}

/// Записать личность v2 узла в папку (до старта узла).
pub fn write_creds(dir: &std::path::Path, v1_disabled: bool) -> PathBuf {
    let p = dir.join("creds.v2.json");
    let v = json!({"v": 2, "node_id": NODE_ID, "kver": 1, "k_node": hex::encode(k_node()), "v1_disabled": v1_disabled});
    std::fs::write(&p, serde_json::to_vec(&v).unwrap()).unwrap();
    p
}

/// Узел с личностью v2 (и общим секретом, если `secret` не пуст).
pub fn agent_v2(secret: &str, v1_disabled: bool) -> Agent {
    let dir = tempfile::tempdir().unwrap();
    let creds = write_creds(dir.path(), v1_disabled);
    let mut cfg = Config::test(dir.path(), secret);
    cfg.creds_file = Some(creds);
    let host = Arc::new(FakeNodeHost::new());
    let node = HubNode::start_with(cfg, host.clone(), None).unwrap();
    *node.ts_override.lock().unwrap() = Some(json!({"available": false}));
    Agent { node, host, dir }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Sign<'a> {
    None,
    V1(&'a str),
    V2,
}

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    pub fn header(&self, k: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
    }
}

pub fn sign_headers(sign: Sign, method: &str, target: &str, body: &[u8]) -> Vec<(String, String)> {
    match sign {
        Sign::None => vec![],
        Sign::V1(secret) => {
            let path = target.split('?').next().unwrap();
            let h = bf_proto::sign_v1::sign_headers(secret, method, path, body).unwrap();
            vec![("X-BF-Ts".into(), h.ts), ("X-BF-Nonce".into(), h.nonce), ("X-BF-Sig".into(), h.sig)]
        }
        Sign::V2 => {
            let h = bf_proto::sign_v2::sign_headers(&k_node(), NODE_ID, 1, method, target, body, bf_proto::sign_v2::Direction::H2n).unwrap();
            vec![("X-BF-Node".into(), h.node), ("X-BF-Kver".into(), h.kver), ("X-BF-Ts".into(), h.ts),
                 ("X-BF-Nonce".into(), h.nonce), ("X-BF-Sig2".into(), h.sig)]
        }
    }
}

/// Сырой запрос: заголовки как есть, ответ — целиком (Content-Length или chunked).
pub fn raw(port: u16, request: &[u8]) -> Resp {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(request).unwrap();
    read_response(&mut s)
}

pub fn read_response(s: &mut impl Read) -> Resp {
    let mut buf = vec![];
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        match s.read(&mut b) {
            Ok(1) => buf.push(b[0]),
            _ => break,
        }
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let mut lines = text.split("\r\n");
    let status = lines.next().and_then(|l| l.split_whitespace().nth(1)).and_then(|c| c.parse().ok()).unwrap_or(0);
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let get = |k: &str| headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
    let mut body = vec![];
    if get("Transfer-Encoding").is_some_and(|v| v.contains("chunked")) {
        let mut rd = std::io::BufReader::new(s);
        use std::io::BufRead;
        loop {
            let mut l = String::new();
            if rd.read_line(&mut l).unwrap_or(0) == 0 {
                break;
            }
            let n = usize::from_str_radix(l.trim(), 16).unwrap_or(0);
            if n == 0 {
                break;
            }
            let mut c = vec![0u8; n + 2];
            rd.read_exact(&mut c).unwrap();
            body.extend_from_slice(&c[..n]);
        }
    } else if let Some(n) = get("Content-Length").and_then(|v| v.parse::<usize>().ok()) {
        body.resize(n, 0);
        let _ = s.read_exact(&mut body);
    }
    Resp { status, headers, body }
}

pub struct Req<'a> {
    pub method: &'a str,
    pub target: &'a str,
    pub body: Vec<u8>,
    pub sign: Sign<'a>,
    pub host: Option<&'a str>,
    pub headers: Vec<(String, String)>,
}

impl<'a> Req<'a> {
    pub fn new(method: &'a str, target: &'a str) -> Self {
        Self { method, target, body: vec![], sign: Sign::None, host: None, headers: vec![] }
    }
    pub fn body(mut self, b: impl Into<Vec<u8>>) -> Self {
        self.body = b.into();
        self
    }
    pub fn json(self, v: &Value) -> Self {
        self.body(serde_json::to_vec(v).unwrap())
    }
    pub fn sign(mut self, s: Sign<'a>) -> Self {
        self.sign = s;
        self
    }
    pub fn host(mut self, h: &'a str) -> Self {
        self.host = Some(h);
        self
    }
    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
    pub fn bytes(&self, port: u16) -> Vec<u8> {
        let mut h = format!("{} {} HTTP/1.1\r\n", self.method, self.target);
        let host = self.host.map(String::from).unwrap_or_else(|| format!("127.0.0.1:{port}"));
        if !host.is_empty() {
            h.push_str(&format!("Host: {host}\r\n"));
        }
        let signed = sign_headers(self.sign, self.method, self.target, &self.body);
        for (k, v) in signed.iter().chain(self.headers.iter()) {
            h.push_str(&format!("{k}: {v}\r\n"));
        }
        if self.method == "POST" {
            h.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", self.body.len()));
        }
        h.push_str("Connection: close\r\n\r\n");
        let mut out = h.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
    pub fn send(&self, a: &Agent) -> Resp {
        raw(a.node.port(), &self.bytes(a.node.port()))
    }
}

/// `agent.exec(action, args)`: POST /exec.
pub fn exec(a: &Agent, action: &str, args: Value, sign: Sign) -> (u16, Value) {
    let r = Req::new("POST", "/exec").json(&json!({"action": action, "args": args})).sign(sign).send(a);
    (r.status, r.json())
}

pub fn get(a: &Agent, target: &str, sign: Sign) -> Resp {
    Req::new("GET", target).sign(sign).send(a)
}
