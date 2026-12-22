//! Сетевые ворота (hub_parts/04_security.py): адреса и подсети, фильтр пиров, Tailscale, ворота Host.

use std::net::IpAddr;
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Map, Value};

pub const LOOPBACK: [&str; 3] = ["127.0.0.1", "::1", "::ffff:127.0.0.1"];

pub fn is_loopback_str(ip: &str) -> bool {
    LOOPBACK.contains(&ip)
}

#[derive(Clone, Copy, Debug)]
pub struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl Net {
    /// `ipaddress.ip_network(c, strict=False)`.
    pub fn parse(c: &str) -> Option<Net> {
        let c = c.trim();
        let (a, p) = match c.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (c, None),
        };
        let addr: IpAddr = a.parse().ok()?;
        let max: u32 = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match p {
            None => max as u8,
            Some(p) => {
                if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                    // маска вида 255.255.0.0 — Python её принимает
                    if let (IpAddr::V4(_), Ok(IpAddr::V4(m))) = (addr, p.parse::<IpAddr>()) {
                        let bits = u32::from(m);
                        if bits.leading_ones() + bits.trailing_zeros() == 32 {
                            bits.leading_ones() as u8
                        } else {
                            return None;
                        }
                    } else {
                        return None;
                    }
                } else {
                    let n: u32 = p.parse().ok()?;
                    if n > max {
                        return None;
                    }
                    n as u8
                }
            }
        };
        Some(Net { addr, prefix })
    }

    pub fn contains(&self, ip: &IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - u32::from(self.prefix))
                };
                u32::from(n) & mask == u32::from(*a) & mask
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - u32::from(self.prefix))
                };
                u128::from(n) & mask == u128::from(*a) & mask
            }
            _ => false,
        }
    }
}

/// `parse_cidrs(items)`: строка без маски — адрес /32 или /128; неверные пропускаются.
pub fn parse_cidrs(items: &[Value]) -> Vec<Net> {
    items
        .iter()
        .filter_map(|c| {
            let c = crate::util::py_str(c);
            let c = c.trim();
            if c.is_empty() {
                return None;
            }
            Net::parse(c).or_else(|| {
                Net::parse(&format!(
                    "{c}{}",
                    if c.contains(':') { "/128" } else { "/32" }
                ))
            })
        })
        .collect()
}

pub fn nets(list: &[&str]) -> Vec<Net> {
    list.iter().filter_map(|c| Net::parse(c)).collect()
}

/// `ip_in(ip, nets)`: адрес с зоной (`%eth0`) — без зоны.
pub fn ip_in(ip: &str, nets: &[Net]) -> bool {
    let Ok(a) = ip.split('%').next().unwrap_or("").parse::<IpAddr>() else {
        return false;
    };
    nets.iter().any(|n| n.contains(&a))
}

pub fn private_nets() -> Vec<Net> {
    nets(&[
        "127.0.0.0/8",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "169.254.0.0/16",
        "100.64.0.0/10",
        "::1/128",
        "fc00::/7",
        "fe80::/10",
    ])
}

pub fn tailnet_nets() -> Vec<Net> {
    nets(&["100.64.0.0/10", "fd7a:115c:a1e0::/48"])
}

pub fn loopback_nets() -> Vec<Net> {
    nets(&["127.0.0.0/8", "::1/128"])
}

pub fn is_private(ip: &str) -> bool {
    ip_in(ip, &private_nets())
}

/// `_plain_ip`: без зоны, ::ffff:a.b.c.d -> a.b.c.d.
pub fn plain_ip(ip: &str) -> String {
    let ip = ip.split('%').next().unwrap_or("");
    if ip.to_ascii_lowercase().starts_with("::ffff:") && ip.contains('.') {
        ip[7..].to_string()
    } else {
        ip.to_string()
    }
}

/// Адрес клиента так, как его видит Python (`client_address[0]`): IPv4 через двойной стек — ::ffff:a.b.c.d.
pub fn peer_str(addr: &std::net::SocketAddr) -> String {
    addr.ip().to_string()
}

// ---- Tailscale ---------------------------------------------------------------------------------------------------

pub(crate) fn tailscale_cmd() -> Option<String> {
    // подмена программы для проверок (поддельный tailscale): путь к ней; нет файла — как без Tailscale
    if let Some(p) = std::env::var_os("BLACKFOX_TAILSCALE").filter(|p| !p.is_empty()) {
        let p = std::path::PathBuf::from(p);
        return p.is_file().then(|| p.to_string_lossy().into_owned());
    }
    let cands = [
        "tailscale",
        r"C:\Program Files\Tailscale\tailscale.exe",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/usr/bin/tailscale",
    ];
    for c in cands {
        if std::path::Path::new(c).exists() {
            return Some(c.to_string());
        }
        if !c.contains(['/', '\\']) {
            if let Some(paths) = std::env::var_os("PATH") {
                for d in std::env::split_paths(&paths) {
                    for ext in ["", ".exe"] {
                        if d.join(format!("{c}{ext}")).is_file() {
                            return Some(c.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

/// `tailscale whois --json <ip>`: None — CLI нет или адрес не из тейлнета.
pub fn tailscale_whois(ip: &str) -> Option<Value> {
    let mut c = Command::new(tailscale_cmd()?);
    c.args(["whois", "--json", ip]);
    let out = run_timeout(c, Duration::from_secs(5))?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

/// `tailscale_status()` (node_agent.py).
pub fn tailscale_status() -> Value {
    let Some(cmd) = tailscale_cmd() else {
        return serde_json::json!({"available": false});
    };
    let mut c = Command::new(cmd);
    c.args(["status", "--json"]);
    let out = match run_timeout(c, Duration::from_secs(8)) {
        Some(o) => o,
        None => return serde_json::json!({"available": true, "error": "timeout"}),
    };
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return serde_json::json!({"available": true, "error": if err.is_empty() { stdout.trim().to_string() } else { err }});
    }
    let d: Value = match serde_json::from_str(&stdout) {
        Ok(d) => d,
        Err(e) => return serde_json::json!({"available": true, "error": e.to_string()}),
    };
    let peer = |p: &Value| {
        serde_json::json!({"hostname": p.get("HostName"), "dns_name": p.get("DNSName").and_then(Value::as_str).unwrap_or("").trim_end_matches('.'),
            "os": p.get("OS"), "ips": p.get("TailscaleIPs").cloned().unwrap_or(Value::Array(vec![])), "online": p.get("Online"),
            "relay": p.get("Relay"), "last_seen": p.get("LastSeen"), "cur_addr": p.get("CurAddr"), "exit_node": p.get("ExitNode"),
            "rx_bytes": p.get("RxBytes"), "tx_bytes": p.get("TxBytes")})
    };
    let peers: Vec<Value> = d
        .get("Peer")
        .and_then(Value::as_object)
        .map(|m| m.values().map(peer).collect())
        .unwrap_or_default();
    serde_json::json!({"available": true, "self": peer(d.get("Self").unwrap_or(&Value::Null)), "magic_dns": d.get("MagicDNSSuffix"),
        "peers": peers, "backend_state": d.get("BackendState")})
}

/// Запуск процесса с пределом времени; None — не запустился или не уложился.
pub fn run_timeout(mut c: Command, limit: Duration) -> Option<std::process::Output> {
    use std::process::Stdio;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let child = c
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let id = child.id();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(limit) {
        Ok(r) => r.ok(),
        Err(_) => {
            kill_pid(id);
            None
        }
    }
}

fn kill_pid(pid: u32) {
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .output();
    #[cfg(not(windows))]
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
}

struct Cached {
    at: f64,
    value: Value,
}

static TS_CACHE: Mutex<Option<Cached>> = Mutex::new(None);
static TS_REFRESH: Mutex<f64> = Mutex::new(0.0);

/// `tailscale_cached()`: опрос не чаще раза в 20 с (`agentlib.cached("ts", 20, …)`).
pub fn tailscale_cached() -> Value {
    tailscale_cached_ttl(20.0)
}

fn tailscale_cached_ttl(ttl: f64) -> Value {
    let now = crate::util::now();
    if let Some(c) = TS_CACHE.lock().unwrap().as_ref() {
        if now - c.at < ttl {
            return c.value.clone();
        }
    }
    let v = tailscale_status();
    *TS_CACHE.lock().unwrap() = Some(Cached {
        at: now,
        value: v.clone(),
    });
    v
}

fn ts_listed(st: &Value, ip: &str) -> bool {
    let mut all = vec![st.get("self").cloned().unwrap_or(Value::Null)];
    all.extend(
        st.get("peers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    );
    all.iter().any(|p| {
        p.get("ips")
            .and_then(Value::as_array)
            .is_some_and(|ips| ips.iter().any(|x| x.as_str() == Some(ip)))
    })
}

/// `tailnet_peer(ip)`.
pub fn tailnet_peer(ip: &str) -> bool {
    let ts = tailscale_cached();
    if !crate::util::truthy(ts.get("available")) || crate::util::truthy(ts.get("error")) {
        return ip_in(ip, &tailnet_nets());
    }
    if ts_listed(&ts, ip) {
        return true;
    }
    if ip_in(ip, &tailnet_nets()) {
        let now = crate::util::now();
        let mut last = TS_REFRESH.lock().unwrap();
        if now - *last > 10.0 {
            *last = now;
            drop(last);
            let ts = tailscale_cached_ttl(0.0);
            return crate::util::truthy(ts.get("available"))
                && !crate::util::truthy(ts.get("error"))
                && ts_listed(&ts, ip);
        }
    }
    false
}

/// `peer_ok(ip)` — пропускает ли фильтр пиров адрес (без учёта режима).
pub fn peer_ok(sec: &Map<String, Value>, ip: &str) -> bool {
    let ip = plain_ip(ip);
    if ip_in(&ip, &loopback_nets()) {
        return true;
    }
    let extra = parse_cidrs(
        sec.get("allow_cidrs")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    );
    if !extra.is_empty() && ip_in(&ip, &extra) {
        return true;
    }
    if crate::util::truthy(sec.get("network").and_then(|n| n.get("allow_lan"))) && is_private(&ip) {
        return true;
    }
    tailnet_peer(&ip)
}

/// `peer_filter_mode()`.
pub fn peer_filter_mode(sec: &Map<String, Value>) -> &'static str {
    let a = sec
        .get("network")
        .and_then(|n| n.get("peer_filter"))
        .filter(|v| crate::util::truthy(Some(v)));
    let b = sec.get("web").and_then(|n| n.get("peer_filter"));
    match a.or(b).and_then(Value::as_str) {
        Some("audit") => "audit",
        _ => "enforce",
    }
}

pub fn hostname() -> String {
    #[cfg(windows)]
    {
        if let Ok(h) = std::env::var("COMPUTERNAME") {
            return h;
        }
    }
    if let Ok(h) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        return h.trim().to_string();
    }
    if let Ok(h) = std::env::var("HOSTNAME") {
        return h;
    }
    Command::new("hostname")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// `host_trusted(raw)` — имя из Host наше (DNS-rebinding, H2).
pub fn host_trusted(raw: Option<&str>, settings: &Value, me: &str) -> bool {
    let raw = raw.unwrap_or("").trim().to_lowercase();
    let host = if raw.starts_with('[') && raw.contains(']') {
        raw[1..raw.find(']').unwrap()].to_string()
    } else if raw.matches(':').count() == 1 {
        raw.rsplit_once(':').unwrap().0.to_string()
    } else {
        raw.clone()
    };
    let host = host.trim_end_matches('.').to_string();
    if host.is_empty() || host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    if host.parse::<IpAddr>().is_ok() || py_ip_literal(&host) {
        return true;
    }
    let me = me.to_lowercase();
    let me = me.trim_end_matches('.');
    let first = me.split('.').next().unwrap_or("");
    let tunnel = settings
        .pointer("/connection/tunnel_host")
        .map(crate::util::py_str)
        .unwrap_or_default()
        .to_lowercase();
    let tunnel = if settings
        .pointer("/connection/tunnel_host")
        .is_some_and(|v| crate::util::truthy(Some(v)))
    {
        tunnel
    } else {
        String::new()
    };
    let tunnel = tunnel.trim_end_matches('.').to_string();
    let mut names: Vec<String> = vec![
        me.to_string(),
        first.to_string(),
        format!("{first}.local"),
        tunnel.clone(),
    ];
    if let Some(Value::Array(extra)) = settings.pointer("/security/web/allowed_hosts") {
        names.extend(
            extra
                .iter()
                .filter_map(Value::as_str)
                .map(|x| x.to_lowercase().trim_end_matches('.').to_string()),
        );
    }
    if names.iter().any(|n| !n.is_empty() && *n == host) {
        return true;
    }
    let mut suffixes: Vec<String> = Vec::new();
    if tunnel.ends_with(".ts.net") && tunnel.contains('.') {
        suffixes.push(tunnel.split_once('.').unwrap().1.to_string());
    }
    if host.ends_with(".ts.net") || !host.contains('.') {
        let ts = tailscale_cached();
        if crate::util::truthy(ts.get("available")) {
            let dns = ts
                .pointer("/self/dns_name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            let dns = dns.trim_end_matches('.').to_string();
            if !dns.is_empty() && (host == dns || host == dns.split('.').next().unwrap_or("")) {
                return true;
            }
            let magic = ts
                .get("magic_dns")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            suffixes.push(magic.trim_matches('.').to_string());
            if let Some((_, rest)) = dns.split_once('.') {
                suffixes.push(rest.to_string());
            }
        }
    }
    suffixes
        .iter()
        .any(|s| !s.is_empty() && host.ends_with(&format!(".{s}")))
}

/// Адреса, которые `ipaddress.ip_address` принимает, а `IpAddr::parse` нет (IPv6 с зоной).
fn py_ip_literal(host: &str) -> bool {
    if let Some((a, zone)) = host.split_once('%') {
        return !zone.is_empty() && a.parse::<std::net::Ipv6Addr>().is_ok();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_contains() {
        let n = Net::parse("100.64.0.0/10").unwrap();
        assert!(n.contains(&"100.100.1.2".parse().unwrap()));
        assert!(!n.contains(&"100.128.0.1".parse().unwrap()));
        assert!(ip_in("fd7a:115c:a1e0::1", &tailnet_nets()));
        assert!(!ip_in("::ffff:127.0.0.1", &loopback_nets()));
        assert_eq!(plain_ip("::ffff:127.0.0.1"), "127.0.0.1");
        assert_eq!(
            parse_cidrs(&[
                Value::from("10.1.2.3"),
                Value::from("bad"),
                Value::from("10.0.0.0/255.0.0.0")
            ])
            .len(),
            2
        );
    }

    #[test]
    fn host_gate() {
        let s = serde_json::json!({"connection": {"tunnel_host": "hub.tail1234.ts.net"}, "security": {"web": {"allowed_hosts": ["Extra.Example"]}}});
        for ok in [
            "",
            "localhost:8765",
            "127.0.0.1:1",
            "[::1]:8765",
            "box",
            "BOX.local",
            "hub.tail1234.ts.net",
            "other.tail1234.ts.net",
            "extra.example.",
        ] {
            assert!(host_trusted(Some(ok), &s, "box"), "{ok}");
        }
        for bad in ["evil.example", "box.attacker.example", "x.tail9999.ts.net"] {
            assert!(!host_trusted(Some(bad), &s, "box"), "{bad}");
        }
    }
}
