//! Узлы: адреса, телеметрия, публичный вид (hub_parts/02_config.py `node_public`, 03_endpoints.py).

use std::collections::BTreeSet;
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::util::{now, truthy};

pub const NODE_ORDER: [&str; 4] = ["macbook", "pc_primary", "laptop_3070", "gtx_1060"];

static HOST_IPS: Mutex<(f64, BTreeSet<String>)> = Mutex::new((0.0, BTreeSet::new()));

fn grab_ips(text: &str, marker: &str, out: &mut BTreeSet<String>) {
    for (i, _) in text.match_indices(marker) {
        let rest = &text[i + marker.len()..];
        let rest = rest.strip_prefix("addr:").unwrap_or(rest);
        let ip: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        if ip.parse::<std::net::Ipv4Addr>().is_ok() {
            out.insert(ip);
        }
    }
}

/// `agentlib.local_ips()`: IPv4 этой машины.
pub fn local_ips() -> BTreeSet<String> {
    let mut ips = BTreeSet::new();
    if let Ok(s) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if s.connect("8.8.8.8:80").is_ok() {
            if let Ok(a) = s.local_addr() {
                ips.insert(a.ip().to_string());
            }
        }
    }
    if cfg!(windows) {
        let mut c = Command::new("ipconfig");
        c.env("LANG", "C");
        if let Some(o) = crate::net::run_timeout(c, Duration::from_secs(5)) {
            let t = String::from_utf8_lossy(&o.stdout).to_string();
            for line in t.lines().filter(|l| l.contains("IPv4")) {
                if let Some((_, v)) = line.split_once(':') {
                    let ip = v.trim().trim_end_matches("(Preferred)").trim();
                    if ip.parse::<std::net::Ipv4Addr>().is_ok() {
                        ips.insert(ip.to_string());
                    }
                }
            }
        }
    } else {
        let mut out = crate::net::run_timeout(Command::new("ifconfig"), Duration::from_secs(5))
            .filter(|o| o.status.success());
        if out.is_none() {
            let mut c = Command::new("ip");
            c.args(["-4", "addr"]);
            out = crate::net::run_timeout(c, Duration::from_secs(5));
        }
        if let Some(o) = out {
            grab_ips(&String::from_utf8_lossy(&o.stdout), "inet ", &mut ips);
        }
    }
    ips.remove("127.0.0.1");
    ips
}

/// `host_ips()`: адреса этой машины и её адреса Tailscale (кэш 120 с).
pub fn host_ips() -> BTreeSet<String> {
    {
        let g = HOST_IPS.lock().unwrap();
        if now() - g.0 <= 120.0 {
            return g.1.clone();
        }
    }
    let mut ips = local_ips();
    let ts = crate::net::tailscale_status();
    for ip in ts
        .pointer("/self/ips")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if let Some(s) = ip.as_str() {
            ips.insert(s.to_string());
        }
    }
    *HOST_IPS.lock().unwrap() = (now(), ips.clone());
    ips
}

/// `urlparse(endpoint).hostname`.
pub fn endpoint_host(endpoint: &str) -> String {
    let e = endpoint.trim();
    let rest = match e.find("://") {
        Some(i) => &e[i + 3..],
        None => {
            if let Some(r) = e.strip_prefix("//") {
                r
            } else {
                return String::new();
            }
        }
    };
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = netloc.rsplit('@').next().unwrap_or("");
    let host = if let Some(r) = hostport.strip_prefix('[') {
        r.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    host.to_lowercase()
}

pub fn is_local_endpoint(endpoint: &str) -> bool {
    let h = endpoint_host(endpoint);
    matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1" | "0.0.0.0") || host_ips().contains(&h)
}

fn endpoint(cfg: &Value) -> &str {
    cfg.get("endpoint").and_then(Value::as_str).unwrap_or("")
}

pub fn agent_url_for(cfg: &Value, settings: &Value) -> String {
    let tel = crate::util::obj(cfg.get("telemetry"));
    let t = tel.get("type").and_then(Value::as_str).unwrap_or("");
    if t == "agent" && truthy(tel.get("url")) {
        return crate::util::py_str(&tel["url"])
            .trim_end_matches('/')
            .to_string();
    }
    if t == "local" || is_local_endpoint(endpoint(cfg)) {
        return String::new();
    }
    let port = settings
        .pointer("/telemetry/agent_port")
        .map(crate::util::py_str)
        .unwrap_or_else(|| "8766".into());
    format!("http://{}:{port}", endpoint_host(endpoint(cfg)))
}

pub fn resolve_telemetry(cfg: &Value, settings: &Value) -> Value {
    let tel = match cfg.get("telemetry") {
        Some(Value::Object(m)) if !m.is_empty() => m.clone(),
        _ => {
            let mut m = Map::new();
            m.insert("type".into(), "auto".into());
            m
        }
    };
    let t = tel.get("type").and_then(Value::as_str).unwrap_or("auto");
    let gm = tel.get("gpu_match").cloned().unwrap_or("".into());
    if t == "local" {
        return json!({"type": "local", "gpu_match": gm});
    }
    if t == "agent" && truthy(tel.get("url")) {
        return json!({"type": "agent", "url": crate::util::py_str(&tel["url"]).trim_end_matches('/')});
    }
    if t == "none" {
        return json!({"type": "none"});
    }
    if is_local_endpoint(endpoint(cfg)) {
        return json!({"type": "local", "gpu_match": gm});
    }
    json!({"type": "agent", "url": agent_url_for(cfg, settings), "auto": true})
}

pub fn safe_node_color(v: Option<&Value>) -> String {
    let s = crate::util::str_or_empty(v);
    let s = s.trim();
    let ok = s.starts_with('#')
        && (4..=9).contains(&s.len())
        && s[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if ok {
        s.to_string()
    } else {
        "#64748b".into()
    }
}

pub fn safe_node_avatar(v: Option<&Value>) -> String {
    let s = crate::util::str_or_empty(v);
    let cleaned: String = s
        .chars()
        .filter(|c| !("<>&\"'`=\\".contains(*c) || (*c as u32) < 0x20))
        .collect();
    let cleaned = crate::util::clip(crate::security::py_strip(&cleaned), 8);
    let cleaned = crate::security::py_strip(&cleaned).to_string();
    if cleaned.is_empty() {
        "💻".into()
    } else {
        cleaned
    }
}

pub fn node_public(key: &str, cfg: &Value, settings: &Value) -> Value {
    let g = |k: &str, d: Value| cfg.get(k).cloned().unwrap_or(d);
    let launch = if truthy(cfg.get("launch")) {
        cfg["launch"].clone()
    } else {
        json!({})
    };
    json!({
        "key": key, "name": g("name", Value::Null), "tag": g("tag", "NODE".into()), "role": g("role", "".into()),
        "hardware": g("hardware", "".into()), "location": g("location", "".into()), "endpoint": g("endpoint", Value::Null),
        "model": g("model", "".into()), "enabled": g("enabled", true.into()), "status": g("status", "unknown".into()),
        "color": safe_node_color(cfg.get("color")), "avatar": safe_node_avatar(cfg.get("avatar")), "latency_ms": g("latency_ms", 0.into()),
        "pc_online": crate::telemetry::pc_online(key), "last_error": g("last_error", "".into()), "telemetry": g("telemetry", json!({"type": "auto"})),
        "telemetry_resolved": resolve_telemetry(cfg, settings), "system_prompt": g("system_prompt", "".into()),
        "timeout_s": g("timeout_s", Value::Null), "kind": g("kind", "".into()), "is_local": is_local_endpoint(endpoint(cfg)),
        "agent_url": agent_url_for(cfg, settings), "launch": launch,
        "exec_enabled": truthy(cfg.get("exec_enabled")), "gui_enabled": truthy(cfg.get("gui_enabled")), "vision": truthy(cfg.get("vision")),
        "keep_awake": truthy(cfg.get("keep_awake")), "engines": crate::node_engines::node_engines(key), "engine_pin": truthy(cfg.get("engine_pin")),
    })
}

pub fn nodes_public(nodes: &Map<String, Value>, settings: &Value) -> Value {
    let mut out = Map::new();
    for k in NODE_ORDER
        .iter()
        .filter(|k| nodes.contains_key(**k))
        .map(|k| k.to_string())
        .chain(
            nodes
                .keys()
                .filter(|k| !NODE_ORDER.contains(&k.as_str()))
                .cloned(),
        )
    {
        out.insert(k.clone(), node_public(&k, &nodes[&k], settings));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert_eq!(
            endpoint_host("http://User@Host.Example:8080/v1"),
            "host.example"
        );
        assert_eq!(endpoint_host("http://[::1]:80/"), "::1");
        assert_eq!(endpoint_host("localhost:8080"), "");
        assert_eq!(safe_node_color(Some(&json!("#ABC"))), "#ABC");
        assert_eq!(safe_node_color(Some(&json!("red"))), "#64748b");
        assert_eq!(safe_node_avatar(Some(&json!("<b>"))), "b");
    }
}
