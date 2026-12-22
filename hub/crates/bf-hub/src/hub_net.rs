//! POST /api/net — встроенная сетевая диагностика Э6 (hub_net.py; hub_parts/31_toolbox.py `r_net`, `toolbox_net`,
//! `_net_nodes`, `_net_speed`; hub_budget.py `ensure`).
//!
//! Чтение (status, result, capture_summary) — любой вошедший; остальное — супер-админ с повторным паролем,
//! kill-switch и danger_gate. Внешние программы — только из фиксированного списка (Trippy с проверкой SHA-256,
//! tracert/ping, dumpcap/tshark), без оболочки; обзор портов — только частные сети, не больше 256 адресов.
//! Файлы — в папке владельца (sha256 идентификатора учётной записи или сессии), удаляются через 7 дней.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::api::{Ctx, Handler};
use crate::app::App;
use crate::http::Resp;

const TRIP_SHA256: &str = "74a184434d96eec6c7f8e4b467147c40fa8841fa3722a3ddf51267208fcbbbe6";
const TRIP_NAME: &str = "trippy-0.13.0-x86_64-pc-windows-msvc";
const READ_ACTIONS: [&str; 3] = ["status", "result", "capture_summary"];
const TITLES: [&str; 6] = [
    "trace",
    "speed",
    "capture_summary",
    "analyze",
    "scan",
    "explain",
];
const MAX_PCAP: u64 = 50 * 1024 * 1024;
const MAX_UPLOAD: usize = 24 * 1024 * 1024;
const MAX_BYTES: i64 = 16 * 1024 * 1024;
const RETENTION: f64 = 7.0 * 86400.0;
const PRIVATE: [(u32, u8); 4] = [
    (0x0a00_0000, 8),
    (0xac10_0000, 12),
    (0xc0a8_0000, 16),
    (0x6440_0000, 10),
];
const TS_FIELDS: [&str; 10] = [
    "frame.protocols",
    "ip.src",
    "ip.dst",
    "ipv6.src",
    "ipv6.dst",
    "frame.len",
    "dns.qry.name",
    "tcp.analysis.retransmission",
    "tcp.analysis.lost_segment",
    "tcp.flags.reset",
];

pub fn post_handler(path: &str) -> Option<Handler> {
    match path {
        "/api/net" => Some(r_net),
        _ => None,
    }
}

/// `halt_blocks('/api/net', body)`: при kill-switch закрыто всё, кроме чтения и остановки.
pub fn halt_blocks(body: &Value) -> bool {
    let a = body
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("\u{0}");
    !(READ_ACTIONS.contains(&a) || a == "stop")
}

#[derive(Debug)]
enum NetErr {
    Net(String),
    Budget(String),
    Os(String),
}

type R<T> = Result<T, NetErr>;

fn ne<T>(s: impl Into<String>) -> R<T> {
    Err(NetErr::Net(s.into()))
}

fn os_err(e: std::io::Error) -> NetErr {
    NetErr::Os(e.to_string())
}

// ---- проверки входа -----------------------------------------------------------------------------------------

fn integer(v: Option<&Value>, low: i64, high: i64, title: &str) -> R<i64> {
    match v
        .filter(|v| v.is_i64() || v.is_u64())
        .and_then(Value::as_i64)
    {
        Some(n) if (low..=high).contains(&n) => Ok(n),
        _ => ne(format!("{title}: целое число от {low} до {high}")),
    }
}

fn label_ok(p: &str) -> bool {
    let b = p.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
}

/// `target(value)`: IP или имя хоста без порта и параметров.
fn target(v: Option<&Value>) -> R<String> {
    let Some(s) = v
        .and_then(Value::as_str)
        .filter(|s| s.chars().count() <= 253)
    else {
        return ne("Укажите имя хоста или IP без порта, пути и параметров команды");
    };
    if let Ok(ip) = s.parse::<std::net::IpAddr>() {
        return Ok(ip.to_string());
    }
    if s.contains(':') || !s.trim_end_matches('.').split('.').all(label_ok) {
        return ne("Неверное имя хоста");
    }
    Ok(s.to_string())
}

/// IPv4-сеть как `ipaddress.ip_network(value, strict=False)`: (адрес сети, префикс).
fn ipv4_network(v: Option<&Value>) -> Option<Result<(u32, u8), ()>> {
    let v = v?;
    if let Some(n) = v.as_u64().filter(|_| !v.is_f64()) {
        return Some(if n <= u32::MAX as u64 {
            Ok((n as u32, 32))
        } else {
            Err(())
        });
    }
    let s = v.as_str()?;
    let (a, p) = s.split_once('/').map_or((s, None), |(a, p)| (a, Some(p)));
    if let Ok(std::net::IpAddr::V6(_)) = a.parse::<std::net::IpAddr>() {
        let ok = p.is_none_or(|p| p.parse::<u8>().is_ok_and(|x| x <= 128));
        return Some(if ok { Err(()) } else { Ok((0, 255)) });
    }
    let Ok(addr) = a.parse::<Ipv4Addr>() else {
        return Some(Ok((0, 255)));
    };
    let prefix = match p {
        None => 32,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            match p.parse::<u8>() {
                Ok(x) if x <= 32 => x,
                _ => return Some(Ok((0, 255))),
            }
        }
        Some(p) => match p.parse::<Ipv4Addr>() {
            Ok(m) => {
                let bits = u32::from(m);
                if bits.leading_ones() + bits.trailing_zeros() == 32 {
                    bits.leading_ones() as u8
                } else if (!bits).leading_ones() + (!bits).trailing_zeros() == 32 {
                    (!bits).leading_ones() as u8
                } else {
                    return Some(Ok((0, 255)));
                }
            }
            Err(_) => return Some(Ok((0, 255))),
        },
    };
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    Some(Ok((u32::from(addr) & mask, prefix)))
}

struct Scan {
    net: u32,
    prefix: u8,
    ports: Vec<u16>,
}

impl Scan {
    fn text(&self) -> String {
        format!("{}/{}", Ipv4Addr::from(self.net), self.prefix)
    }

    fn hosts(&self) -> Vec<Ipv4Addr> {
        let n = 1u64 << (32 - self.prefix as u32);
        if self.prefix >= 31 {
            return (0..n)
                .map(|i| Ipv4Addr::from(self.net + i as u32))
                .collect();
        }
        (1..n - 1)
            .map(|i| Ipv4Addr::from(self.net + i as u32))
            .collect()
    }
}

/// `scan_spec(value, ports)`.
fn scan_spec(v: Option<&Value>, ports: Option<&Value>) -> R<Scan> {
    let bad = "Укажите частную IPv4-сеть, например 192.168.1.0/24";
    let (net, prefix) = match ipv4_network(v) {
        None | Some(Ok((_, 255))) => return ne(bad),
        Some(Err(())) => return ne(
            "Публичные адреса запрещены. Разрешены только 10/8, 172.16/12, 192.168/16 и 100.64/10",
        ),
        Some(Ok(x)) => x,
    };
    let private = PRIVATE
        .iter()
        .any(|(base, p)| prefix >= *p && (net & (u32::MAX << (32 - *p as u32))) == *base);
    if !private {
        return ne(
            "Публичные адреса запрещены. Разрешены только 10/8, 172.16/12, 192.168/16 и 100.64/10",
        );
    }
    if (1u64 << (32 - prefix as u32)) > 256 {
        return ne("За один обзор разрешено не больше 256 адресов");
    }
    let list = match ports {
        None | Some(Value::Null) => [22, 53, 80, 443, 445, 3389, 8766]
            .iter()
            .map(|p| json!(p))
            .collect(),
        Some(Value::Array(a)) if (1..=1024).contains(&a.len()) => a.clone(),
        _ => return ne("Нужно от 1 до 1024 TCP-портов"),
    };
    let mut out = vec![];
    for p in &list {
        out.push(integer(Some(p), 1, 65535, "Порт")? as u16);
    }
    out.sort();
    out.dedup();
    Ok(Scan {
        net,
        prefix,
        ports: out,
    })
}

// ---- разбор вывода программ ---------------------------------------------------------------------------------

fn round(x: f64, n: i32) -> f64 {
    let m = 10f64.powi(n);
    (x * m).round() / m
}

fn num(v: Option<&Value>) -> Value {
    let s = match v {
        None | Some(Value::Null) => "None".to_string(),
        Some(v) => crate::util::py_str(v),
    };
    let s = s.trim_end_matches('%').replace(',', ".");
    match s.trim().parse::<f64>() {
        Ok(n) if n.is_finite() && n >= 0.0 => json!(round(n, 3)),
        _ => Value::Null,
    }
}

/// `parse_trip(raw)`: JSON отчёта Trippy -> хопы.
fn parse_trip(raw: &str) -> R<Vec<Value>> {
    let err = || NetErr::Net("Не удалось разобрать JSON отчёта Trippy".into());
    let data: Value = serde_json::from_str(raw).map_err(|_| err())?;
    let hops = if data.is_object() {
        data.get("hops").ok_or_else(err)?
    } else {
        &data
    };
    let hops = hops.as_array().filter(|h| h.len() <= 64).ok_or_else(err)?;
    let mut out = vec![];
    for (i, h) in hops.iter().enumerate() {
        let h = h.as_object().ok_or_else(err)?;
        let hosts = h
            .get("hosts")
            .or_else(|| h.get("addrs"))
            .cloned()
            .unwrap_or(json!([]));
        let hosts: Vec<Value> = match hosts {
            Value::Object(m) => m.keys().map(|k| json!(k)).collect(),
            Value::Array(a) => a,
            x => vec![x],
        };
        let addrs: Vec<String> = hosts
            .iter()
            .take(8)
            .map(|v| match v {
                Value::Object(m) => {
                    crate::util::py_str(m.get("ip").or(m.get("addr")).unwrap_or(&json!("")))
                }
                x => crate::util::py_str(x),
            })
            .collect();
        let addr: String = addrs.join(", ").chars().take(512).collect();
        let first = |ks: &[&str]| ks.iter().find_map(|k| h.get(*k));
        out.push(
            json!({"hop": h.get("ttl").cloned().unwrap_or(json!(i + 1)), "address": addr,
            "loss_pct": num(first(&["loss_pct", "loss"])), "rtt_ms": num(first(&["avg_ms", "avg"])),
            "jitter_ms": num(first(&["jitter_ms", "javg", "jitter"]))}),
        );
    }
    if out.is_empty() {
        return Err(err());
    }
    Ok(out)
}

/// Числа перед «ms»/«мс» (`<?\s*(\d+(?:[.,]\d+)?)\s*(?:ms|мс)`, без учёта регистра).
fn ms_samples(text: &str, prefix: Option<&[&str]>) -> Vec<f64> {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = text.to_lowercase().chars().collect();
    let lower = if lower.len() == chars.len() {
        lower
    } else {
        chars.clone()
    };
    let mut out = vec![];
    let mut i = 0;
    while i < chars.len() {
        let mut j = i;
        if let Some(words) = prefix {
            // (?:time|время)\s*[=<]\s*
            let Some(w) = words.iter().find(|w| {
                let wc: Vec<char> = w.chars().collect();
                lower[i..].starts_with(&wc)
            }) else {
                i += 1;
                continue;
            };
            j += w.chars().count();
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j >= chars.len() || !(chars[j] == '=' || chars[j] == '<') {
                i += 1;
                continue;
            }
            j += 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
        } else if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = j;
        while j < chars.len() && chars[j].is_ascii_digit() {
            j += 1;
        }
        if j == start {
            i += 1;
            continue;
        }
        if j + 1 < chars.len()
            && (chars[j] == '.' || chars[j] == ',')
            && chars[j + 1].is_ascii_digit()
        {
            j += 1;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
        }
        let numtext: String = chars[start..j].iter().collect::<String>().replace(',', ".");
        let mut k = j;
        while k < chars.len() && chars[k].is_whitespace() {
            k += 1;
        }
        let unit = lower.get(k..k + 2).map(|u| u.iter().collect::<String>());
        if matches!(unit.as_deref(), Some("ms" | "мс")) {
            if let Ok(n) = numtext.parse::<f64>() {
                out.push(n);
            }
            i = k + 2;
        } else {
            i = if prefix.is_some() {
                i + 1
            } else {
                j.max(i + 1)
            };
        }
    }
    out
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

fn jitter(v: &[f64]) -> Value {
    if v.len() > 1 {
        let d: Vec<f64> = v.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
        json!(round(mean(&d), 3))
    } else {
        Value::Null
    }
}

fn ipv4_tokens(text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_digit() || b[i - 1] == b'.')) {
            let mut j = i;
            let mut parts = 0;
            let mut ok = true;
            loop {
                let s = j;
                while j < b.len() && b[j].is_ascii_digit() && j - s < 3 {
                    j += 1;
                }
                if j == s {
                    ok = false;
                    break;
                }
                parts += 1;
                if parts == 4 {
                    break;
                }
                if j < b.len() && b[j] == b'.' {
                    j += 1;
                } else {
                    ok = false;
                    break;
                }
            }
            if ok && !(j < b.len() && (b[j].is_ascii_digit() || b[j] == b'.')) {
                out.push(text[i..j].to_string());
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// `parse_tracert(raw)`.
fn parse_tracert(raw: &str) -> Vec<Value> {
    let mut rows = vec![];
    for line in crate::devai_tpl::splitlines(raw) {
        let t = line.trim_start();
        let d = t.bytes().take_while(u8::is_ascii_digit).count();
        if d == 0 || d > 2 {
            continue;
        }
        let rest_ws = &t[d..];
        let rest = rest_ws.trim_start();
        if rest.len() == rest_ws.len() || rest.is_empty() {
            continue;
        }
        let samples = ms_samples(rest, None);
        let addrs = ipv4_tokens(rest);
        if samples.is_empty() && !rest.contains('*') {
            continue;
        }
        let stars = rest.matches('*').count() as f64;
        rows.push(json!({"hop": t[..d].parse::<i64>().unwrap_or(0), "address": addrs.last().cloned().unwrap_or_default(),
            "loss_pct": round(100.0 * stars / 3.0, 2),
            "rtt_ms": if samples.is_empty() { Value::Null } else { json!(round(mean(&samples), 3)) },
            "jitter_ms": jitter(&samples)}));
    }
    rows.truncate(64);
    rows
}

/// `parse_ping(raw)`.
fn parse_ping(raw: &str) -> Value {
    let s = ms_samples(raw, Some(&["time", "время"]));
    json!({"rtt_ms": if s.is_empty() { Value::Null } else { json!(round(mean(&s), 3)) },
        "loss_pct": round(100.0 * (4 - s.len().min(4)) as f64 / 4.0, 2), "jitter_ms": jitter(&s)})
}

/// Счётчик с порядком первого появления (как `collections.Counter`).
#[derive(Default)]
struct Counter(Vec<(String, i64)>);

impl Counter {
    fn add(&mut self, k: &str) {
        match self.0.iter_mut().find(|(x, _)| x == k) {
            Some(e) => e.1 += 1,
            None => self.0.push((k.to_string(), 1)),
        }
    }

    fn top(&self) -> Vec<Value> {
        let mut v = self.0.clone();
        v.sort_by_key(|a| std::cmp::Reverse(a.1));
        v.into_iter()
            .take(20)
            .map(|(k, n)| json!({"name": k, "packets": n}))
            .collect()
    }
}

/// `summarize(raw)`: JSON tshark -> сводка.
fn summarize(raw: &str) -> R<Value> {
    let err = || NetErr::Net("Не удалось разобрать JSON пакетов tshark".into());
    let rows: Value = serde_json::from_str(raw).map_err(|_| err())?;
    let rows = rows
        .as_array()
        .filter(|r| r.len() <= 10000)
        .ok_or_else(err)?;
    let (mut protocols, mut peers, mut dns, mut errors) = (
        Counter::default(),
        Counter::default(),
        Counter::default(),
        Counter::default(),
    );
    let mut total: i64 = 0;
    for packet in rows {
        let fields = packet
            .get("_source")
            .and_then(|s| s.get("layers"))
            .ok_or_else(err)?;
        let fields = fields.as_object().ok_or_else(err)?;
        let val = |k: &str| -> String {
            let v = fields.get(k).cloned().unwrap_or(json!(""));
            let v = match &v {
                Value::Array(a) if !a.is_empty() => a[0].clone(),
                x => x.clone(),
            };
            let s = match &v {
                Value::Array(a) if a.is_empty() => "[]".to_string(),
                x => crate::util::py_str(x),
            };
            s.chars().take(512).collect()
        };
        let proto = val("frame.protocols")
            .rsplit(':')
            .next()
            .unwrap_or("")
            .to_string();
        protocols.add(if proto.is_empty() {
            "неизвестно"
        } else {
            &proto
        });
        let src = Some(val("ip.src"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| val("ipv6.src"));
        let dst = Some(val("ip.dst"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| val("ipv6.dst"));
        if !src.is_empty() && !dst.is_empty() {
            let mut pair = [src, dst];
            pair.sort();
            peers.add(&pair.join(" ↔ "));
        }
        let q = val("dns.qry.name");
        if !q.is_empty() {
            dns.add(&q);
        }
        for (key, title) in [
            ("tcp.analysis.retransmission", "Повторная передача"),
            ("tcp.analysis.lost_segment", "Пропущенный сегмент"),
            ("tcp.flags.reset", "Сброс соединения"),
        ] {
            if fields.contains_key(key)
                && !matches!(val(key).as_str(), "" | "0" | "False" | "false")
            {
                errors.add(title);
            }
        }
        let len = val("frame.len");
        let len = len.trim();
        total += if len.is_empty() {
            0
        } else {
            len.replace('_', "").parse::<i64>().map_err(|_| err())?
        };
    }
    Ok(
        json!({"packets": rows.len(), "bytes": total, "protocols": protocols.top(), "peers": peers.top(),
        "dns": dns.top(), "tcp_errors": errors.top(), "limited": rows.len() == 10000,
        "note": "Разобрано до 10 000 пакетов. Пропуски и повторы могут быть особенностью захвата; это не доказательство атаки."}),
    )
}

// ---- бюджет хоста (hub_budget.ensure) -----------------------------------------------------------------------

fn virtual_free() -> Option<u64> {
    if cfg!(windows) {
        let mut c = Command::new("powershell");
        c.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-CimInstance Win32_OperatingSystem).FreeVirtualMemory",
        ]);
        let o = crate::net::run_timeout(c, Duration::from_secs(10))?;
        return String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<u64>()
            .ok()
            .map(|kb| kb * 1024);
    }
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut v: HashMap<String, u64> = HashMap::new();
    for line in text.lines() {
        if let Some((k, rest)) = line.split_once(':') {
            if let Some(n) = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
            {
                v.insert(k.to_string(), n * 1024);
            }
        }
    }
    let free = v
        .get("MemAvailable")
        .or(v.get("MemFree"))
        .copied()
        .unwrap_or(0);
    Some(free + v.get("SwapFree").copied().unwrap_or(0))
}

/// `hub_budget.ensure(ram_mb=…)` с текстом отказа (`BudgetError`).
pub(crate) fn budget_check(app: &App, ram_mb: u64) -> Result<(), String> {
    match budget_ensure(app, ram_mb) {
        Ok(()) => Ok(()),
        Err(NetErr::Budget(m) | NetErr::Net(m) | NetErr::Os(m)) => Err(m),
    }
}

/// `hub_budget.ensure(ram_mb=…)` прошёл (для других разделов).
pub(crate) fn budget_ok(app: &App, ram_mb: u64) -> bool {
    budget_ensure(app, ram_mb).is_ok()
}

fn budget_ensure(app: &App, ram_mb: u64) -> R<()> {
    let b = app.settings().get("budget").cloned().unwrap_or(json!({}));
    let mode = b
        .get("mode")
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "work" | "game" | "night"))
        .unwrap_or("work");
    if mode == "game" {
        return Err(NetErr::Budget("В режиме «Игра» новые тяжёлые программы не запускаются. Переключите режим на «Работа» или «Ночь».".into()));
    }
    let min_gb = b
        .get("virtual_min_gb")
        .filter(|v| v.is_number() && !v.is_boolean())
        .and_then(Value::as_f64)
        .filter(|v| (1.0..=256.0).contains(v))
        .unwrap_or(6.0);
    let Some(free) = virtual_free() else {
        return Err(NetErr::Budget("Не удалось узнать свободную виртуальную память. Тяжёлый запуск отложен; проверьте датчик памяти.".into()));
    };
    let gib = 1024f64.powi(3);
    let need = min_gb * gib;
    if (free as f64) < need + (ram_mb * 1_048_576) as f64 {
        return Err(NetErr::Budget(format!(
            "Недостаточно свободной виртуальной памяти: {:.1} ГБ; нужен запас {:.1} ГБ{}. Закройте тяжёлые программы.",
            free as f64 / gib,
            need / gib,
            if ram_mb > 0 { format!(" и {:.1} ГБ для приложения", ram_mb as f64 / 1024.0) } else { String::new() }
        )));
    }
    Ok(())
}

// ---- менеджер ------------------------------------------------------------------------------------------------

struct Net {
    root: PathBuf,
    jobs: Mutex<Vec<Value>>,
    procs: Mutex<Vec<u32>>,
    cancel: AtomicBool,
    busy: AtomicBool,
    last_cleanup: Mutex<Option<Instant>>,
}

static NET: OnceLock<Arc<Net>> = OnceLock::new();

/// `_owner_home('net', 'BLACKFOX_NET')`.
fn owner_home(app: &App) -> PathBuf {
    if let Some(p) = std::env::var_os("BLACKFOX_NET").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if canon(&app.data_dir) == canon(&app.base.join("data")) {
        let home =
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
        if let Some(h) = home {
            return h.join(".blackfox").join("net");
        }
    }
    app.data_dir.join("net")
}

fn manager(app: &App) -> Arc<Net> {
    NET.get_or_init(|| {
        let net = Arc::new(Net {
            root: owner_home(app),
            jobs: Mutex::new(vec![]),
            procs: Mutex::new(vec![]),
            cancel: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            last_cleanup: Mutex::new(None),
        });
        let weak = Arc::downgrade(&net);
        std::thread::Builder::new()
            .name("net-cleanup".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(3600));
                let Some(n) = weak.upgrade() else { return };
                if n.cleanup().is_err() {
                    if let Some(app) = crate::app::global() {
                        app.audit(
                            "net_cleanup_error",
                            "",
                            "не удалось удалить старые файлы",
                            "super_admin",
                        );
                    }
                }
            })
            .ok();
        net
    })
    .clone()
}

/// Остановить сетевые задания (kill-switch), если менеджер уже создан.
pub fn stop_all() {
    if let Some(n) = NET.get() {
        n.stop_all();
    }
}

fn now() -> f64 {
    crate::util::now()
}

fn mtime(p: &Path) -> f64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64())
}

fn is_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

fn kill_pid(pid: u32) {
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .output();
    #[cfg(not(windows))]
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
}

impl Net {
    fn blocked(&self, app: &App) -> bool {
        crate::exec::halted(app)
    }

    fn check(&self, app: &App) -> R<()> {
        if self.cancel.load(Ordering::SeqCst) || self.blocked(app) {
            return ne("Действие остановлено выключателем безопасности");
        }
        Ok(())
    }

    fn cleanup(&self) -> std::io::Result<()> {
        {
            let mut g = self.last_cleanup.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
                return Ok(());
            }
            *g = Some(Instant::now());
        }
        if !self.root.exists() {
            return Ok(());
        }
        let cutoff = now() - RETENTION;
        if let Ok(rd) = std::fs::read_dir(self.root.join("owners")) {
            for folder in rd.flatten().map(|e| e.path()) {
                if is_link(&folder) || !folder.is_dir() {
                    continue;
                }
                for p in std::fs::read_dir(&folder)?.flatten().map(|e| e.path()) {
                    if p.is_file() && !is_link(&p) && mtime(&p) < cutoff {
                        std::fs::remove_file(&p)?;
                    } else if p.is_dir() && !is_link(&p) && mtime(&p) < cutoff {
                        for c in std::fs::read_dir(&p)?.flatten().map(|e| e.path()) {
                            if c.is_file() && !is_link(&c) {
                                std::fs::remove_file(&c)?;
                            }
                        }
                        if std::fs::read_dir(&p)?.next().is_none() {
                            std::fs::remove_dir(&p)?;
                        }
                    }
                }
            }
        }
        self.jobs.lock().unwrap().retain(|r| {
            !(r["created"].as_f64().unwrap_or(0.0) < cutoff && r["state"] != "running")
        });
        Ok(())
    }

    fn home(&self, owner: &str) -> R<PathBuf> {
        let f = self
            .root
            .join("owners")
            .join(hex::encode(Sha256::digest(owner.as_bytes())));
        std::fs::create_dir_all(&f).map_err(os_err)?;
        Ok(f)
    }

    fn file(&self, owner: &str, ident: Option<&Value>, suffix: &str) -> R<PathBuf> {
        let ok = ident.and_then(Value::as_str).filter(|s| {
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        let Some(ident) = ok else {
            return ne("Неверный номер своего файла или задания");
        };
        let home = self.home(owner)?;
        let p = home.join(format!("{ident}{suffix}"));
        let parent = std::fs::canonicalize(&home).unwrap_or(home.clone());
        let real = std::fs::canonicalize(&p)
            .ok()
            .and_then(|r| r.parent().map(Path::to_path_buf))
            .unwrap_or(parent.clone());
        if is_link(&p) || real != parent {
            return ne("Выход из папки сетевых данных запрещён");
        }
        Ok(p)
    }

    fn save(&self, owner: &str, ident: &str, result: &Value) -> R<()> {
        let p = self.file(owner, Some(&json!(ident)), ".summary.json")?;
        let tmp = p.with_extension("new");
        std::fs::write(
            &tmp,
            bf_proto::pyjson::to_string(result).unwrap_or_default(),
        )
        .and_then(|_| std::fs::rename(&tmp, &p))
        .map_err(os_err)
    }

    fn executable(&self, name: &str) -> R<String> {
        let p = if matches!(name, "tshark" | "dumpcap") {
            PathBuf::from(std::env::var("ProgramFiles").unwrap_or("C:/Program Files".into()))
                .join("Wireshark")
                .join(format!("{name}.exe"))
        } else {
            PathBuf::from(std::env::var("SystemRoot").unwrap_or("C:/Windows".into()))
                .join("System32")
                .join(format!("{name}.exe"))
        };
        if p.is_file() {
            return Ok(p.to_string_lossy().into());
        }
        if !cfg!(windows) {
            if let Some(path) = std::env::var_os("PATH") {
                for d in std::env::split_paths(&path) {
                    let c = d.join(name);
                    if c.is_file() {
                        return Ok(c.to_string_lossy().into());
                    }
                }
            }
        }
        ne(format!(
            "Не найдена программа {name}. Установите официальный пакет на хосте хаба"
        ))
    }

    /// `run(argv, seconds, limit, allow_failure)`: без оболочки, с пределом времени и размера вывода.
    fn run(
        &self,
        app: &App,
        argv: &[String],
        seconds: u64,
        limit: usize,
        allow_failure: bool,
    ) -> R<String> {
        self.check(app)?;
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        let mut child: Child = c.spawn().map_err(os_err)?;
        let pid = child.id();
        self.procs.lock().unwrap().push(pid);
        let mut out = child.stdout.take();
        let overflow = Arc::new(AtomicBool::new(false));
        let ov = overflow.clone();
        let reader = std::thread::spawn(move || {
            let mut data = vec![];
            let mut buf = vec![0u8; 65536];
            if let Some(o) = out.as_mut() {
                while let Ok(n) = o.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if data.len() + n > limit {
                        ov.store(true, Ordering::SeqCst);
                        break;
                    }
                    data.extend_from_slice(&buf[..n]);
                }
            }
            data
        });
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let res = (|| -> R<i32> {
            loop {
                if let Some(st) = child.try_wait().map_err(os_err)? {
                    return Ok(st.code().unwrap_or(-1));
                }
                self.check(app)?;
                if overflow.load(Ordering::SeqCst) || Instant::now() >= deadline {
                    return ne("Программа превысила предел времени или размера ответа");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })();
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
        let data = reader.join().unwrap_or_default();
        self.procs.lock().unwrap().retain(|p| *p != pid);
        let code = res?;
        if overflow.load(Ordering::SeqCst) {
            return ne("Ответ программы слишком большой");
        }
        if code != 0 && !allow_failure {
            return ne("Программа завершилась с ошибкой. Проверьте её установку и права Windows");
        }
        Ok(match String::from_utf8(data) {
            Ok(s) => s,
            Err(e) => cp866(e.as_bytes()),
        })
    }

    fn trip(&self, app: &App) -> R<String> {
        self.check(app)?;
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .unwrap_or_default();
        let archive = home
            .join(".blackfox/downloads/trippy")
            .join(format!("{TRIP_NAME}.zip"));
        let size = std::fs::metadata(&archive)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len());
        if size.is_none_or(|s| s > 64 * 1024 * 1024) {
            return ne("Проверенный архив Trippy не найден");
        }
        let raw = std::fs::read(&archive).map_err(os_err)?;
        if hex::encode(Sha256::digest(&raw)) != TRIP_SHA256 {
            return ne("SHA256 архива Trippy не совпал");
        }
        let folder = self.root.join("trippy-0.13.0");
        std::fs::create_dir_all(&folder).map_err(os_err)?;
        let path = folder.join("trip.exe");
        if is_link(&path) {
            return ne("Недопустимый путь Trippy");
        }
        let entries =
            crate::release::zip_entries(&raw).ok_or_else(|| NetErr::Os("BadZipFile".into()))?;
        let want = format!("{TRIP_NAME}/trip.exe");
        let exe = entries
            .into_iter()
            .find(|(n, _)| *n == want)
            .ok_or_else(|| NetErr::Os("KeyError".into()))?
            .1;
        if exe.len() > 64 * 1024 * 1024 {
            return ne("Trippy больше допустимого размера");
        }
        if std::fs::read(&path)
            .ok()
            .is_none_or(|cur| Sha256::digest(&cur) != Sha256::digest(&exe))
        {
            let tmp = path.with_extension("new");
            std::fs::write(&tmp, &exe)
                .and_then(|_| std::fs::rename(&tmp, &path))
                .map_err(os_err)?;
        }
        Ok(path.to_string_lossy().into())
    }

    fn resolve(&self, app: &App, v: Option<&Value>) -> R<String> {
        let nodes = net_nodes(app);
        let row = v.and_then(Value::as_str).and_then(|k| nodes.get(k));
        match row {
            Some(r) => target(r.get("host")),
            None => target(v),
        }
    }

    fn trace(&self, app: &App, v: Option<&Value>) -> R<Value> {
        let host = self.resolve(app, v)?;
        let note: String = if !cfg!(windows) || elevated() {
            let r = (|| -> R<Value> {
                std::fs::create_dir_all(&self.root).map_err(os_err)?;
                let config = self.root.join("trippy-empty.toml");
                std::fs::write(&config, "").map_err(os_err)?;
                let argv: Vec<String> = [
                    self.trip(app)?.as_str(),
                    "--mode",
                    "json",
                    "--report-cycles",
                    "5",
                    "--max-ttl",
                    "32",
                    "--config-file",
                    &config.to_string_lossy(),
                    "--dns-resolve-method",
                    "system",
                    "--dns-timeout",
                    "2s",
                    &host,
                ]
                .iter()
                .map(|s| s.to_string())
                .collect();
                let raw = self.run(app, &argv, 20, 32 * 1024 * 1024, false)?;
                Ok(
                    json!({"target": host, "method": "Trippy", "hops": parse_trip(&raw)?, "note": ""}),
                )
            })();
            match r {
                Ok(v) => return Ok(v),
                Err(_) => {
                    self.check(app)?;
                    "Trippy недоступен или не дал отчёт. ".into()
                }
            }
        } else {
            "Trippy на Windows использует сырые сокеты и требует запуска хаба от администратора. "
                .into()
        };
        let tr: Vec<String> = [
            self.executable("tracert")?,
            "-d".into(),
            "-h".into(),
            "16".into(),
            "-w".into(),
            "500".into(),
            host.clone(),
        ]
        .to_vec();
        let raw = self.run(app, &tr, 30, 32 * 1024 * 1024, false)?;
        let pg: Vec<String> = [
            self.executable("ping")?,
            "-n".into(),
            "4".into(),
            "-w".into(),
            "500".into(),
            host.clone(),
        ]
        .to_vec();
        let ping = self.run(app, &pg, 8, 32 * 1024 * 1024, true)?;
        Ok(
            json!({"target": host, "method": "tracert + ping", "hops": parse_tracert(&raw), "ping": parse_ping(&ping),
            "note": format!("{note}Запасной путь: 3 пробы на хоп, джиттер — средняя разница этих проб; <1 мс округлено до 1 мс.")}),
        )
    }

    fn interfaces(&self, app: &App) -> R<Value> {
        let raw = self.run(
            app,
            &[self.executable("dumpcap")?, "-D".into()],
            5,
            65536,
            false,
        )?;
        let mut rows = vec![];
        for line in crate::devai_tpl::splitlines(&raw) {
            let d = line.bytes().take_while(u8::is_ascii_digit).count();
            if d == 0 || !line[d..].starts_with('.') {
                continue;
            }
            let after = &line[d + 1..];
            let rest = after.trim_start();
            if rest.len() == after.len() || rest.is_empty() {
                continue;
            }
            let id: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
            let tail = rest[id.len()..].trim_start();
            let ok = if cfg!(windows) {
                id.starts_with("\\Device\\NPF_")
            } else {
                id.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
            };
            if ok {
                rows.push(json!({"id": id, "title": format!("{id} {tail}")}));
            }
        }
        Ok(
            json!({"interfaces": rows, "note": "Список локальных интерфейсов; удалённые захватчики исключены. Сам захват не запускался."}),
        )
    }

    fn pcaps(folder: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "pcapng"))
            .collect();
        v.sort();
        v
    }

    fn capture(&self, app: &App, owner: &str, body: &Value) -> R<Value> {
        let seconds = integer(
            Some(body.get("seconds").unwrap_or(&json!(10))),
            1,
            60,
            "Время захвата, с",
        )?;
        let iface = body.get("interface");
        let list = self.interfaces(app)?;
        let known = list["interfaces"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| Some(&r["id"]) == iface);
        if !known {
            return ne("Выберите локальный интерфейс из свежего списка");
        }
        let ident = crate::util::uuid_hex();
        let folder = self.home(owner)?.join(&ident);
        std::fs::create_dir(&folder).map_err(os_err)?;
        let output = folder.join("capture.pcapng");
        let res = (|| -> R<Value> {
            let argv: Vec<String> = [
                self.executable("dumpcap")?.as_str(),
                "-i",
                iface.and_then(Value::as_str).unwrap_or(""),
                "-s",
                "256",
                "-q",
                "-p",
                "-a",
                &format!("duration:{seconds}"),
                "-a",
                "files:2",
                "-b",
                "filesize:24000",
                "-b",
                "files:2",
                "-w",
                &output.to_string_lossy(),
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            self.run(app, &argv, seconds as u64 + 3, 65536, false)?;
            let files = Self::pcaps(&folder);
            let size: u64 = files
                .iter()
                .map(|p| std::fs::metadata(p).map_or(0, |m| m.len()))
                .sum();
            if files.is_empty() || size > MAX_PCAP {
                return ne("Захват пуст или превысил 50 МиБ");
            }
            let mut sums = vec![];
            for p in &files {
                sums.push(self.analyze_path(app, p)?);
            }
            let result = json!({"id": ident, "files": files.len(), "summaries": sums,
                "note": "Кольцо до двух файлов, суммарно до 50 МиБ, до 60 секунд. Сохранены первые 256 байт пакета; данные могут быть неполными."});
            self.save(owner, &ident, &result)?;
            Ok(result)
        })();
        if res.is_err() {
            for e in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
                if e.path().is_file() {
                    let _ = std::fs::remove_file(e.path());
                }
            }
            let _ = std::fs::remove_dir(&folder);
        }
        res
    }

    fn analyze_path(&self, app: &App, p: &Path) -> R<Value> {
        if !p.is_file() || std::fs::metadata(p).map_or(0, |m| m.len()) > MAX_PCAP {
            return ne("Свой файл не найден или больше 50 МиБ");
        }
        let mut argv: Vec<String> = vec![
            self.executable("tshark")?,
            "-n".into(),
            "-r".into(),
            p.to_string_lossy().into(),
            "-c".into(),
            "10000".into(),
            "-T".into(),
            "json".into(),
        ];
        for f in TS_FIELDS {
            argv.push("-e".into());
            argv.push(f.into());
        }
        summarize(&self.run(app, &argv, 20, 32 * 1024 * 1024, false)?)
    }

    fn analyze(&self, app: &App, owner: &str, ident: Option<&Value>) -> R<Value> {
        let path = self.file(owner, ident, ".pcapng")?;
        let folder = self.file(owner, ident, "")?;
        let id = ident.and_then(Value::as_str).unwrap_or("").to_string();
        let result = if folder.is_dir() {
            let files = Self::pcaps(&folder);
            let size: u64 = files
                .iter()
                .map(|p| std::fs::metadata(p).map_or(0, |m| m.len()))
                .sum();
            if !(1..=2).contains(&files.len()) || size > MAX_PCAP {
                return ne("Неверный размер своего кольца захвата");
            }
            let mut sums = vec![];
            for p in &files {
                sums.push(self.analyze_path(app, p)?);
            }
            json!({"id": id, "summaries": sums})
        } else {
            let mut r = self.analyze_path(app, &path)?;
            r["id"] = json!(id);
            r
        };
        self.save(owner, &id, &result)?;
        Ok(result)
    }

    fn summary(&self, owner: &str, ident: Option<&Value>) -> R<Value> {
        let p = self.file(owner, ident, ".summary.json")?;
        if !p.is_file() || std::fs::metadata(&p).map_or(0, |m| m.len()) > 2 * 1024 * 1024 {
            return ne("Сводка своего файла не найдена. Сначала выполните разбор");
        }
        let t = std::fs::read_to_string(&p).map_err(os_err)?;
        serde_json::from_str(&crate::util::py_json_compat(&t, false))
            .map_err(|e| NetErr::Os(e.to_string()))
    }

    fn quota(&self, owner: &str) -> R<()> {
        fn walk(p: &Path, n: &mut usize, size: &mut u64) {
            for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
                let ft = e.file_type();
                if ft.as_ref().is_ok_and(|t| t.is_dir()) {
                    walk(&e.path(), n, size);
                } else if e.path().is_file() {
                    *n += 1;
                    *size += e.metadata().map_or(0, |m| m.len());
                }
            }
        }
        let (mut n, mut size) = (0usize, 0u64);
        walk(&self.home(owner)?, &mut n, &mut size);
        if n >= 128 || size + MAX_PCAP > 512 * 1024 * 1024 {
            return ne("Папка сети заполнена. Файлы удаляются автоматически через семь дней");
        }
        Ok(())
    }

    fn upload(&self, app: &App, owner: &str, body: &Value) -> R<Value> {
        let Some(enc) = body
            .get("b64")
            .and_then(Value::as_str)
            .filter(|s| s.len() <= MAX_UPLOAD.div_ceil(3) * 4)
        else {
            return ne("Загрузите pcap или pcapng размером до 24 МиБ");
        };
        let engine = base64::engine::GeneralPurpose::new(
            &base64::alphabet::STANDARD,
            base64::engine::GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
        );
        let Ok(raw) = engine.decode(enc.as_bytes()) else {
            return ne("Повреждена передача файла");
        };
        let magic: [&[u8]; 5] = [
            b"\xd4\xc3\xb2\xa1",
            b"\xa1\xb2\xc3\xd4",
            b"\x4d\x3c\xb2\xa1",
            b"\xa1\xb2\x3c\x4d",
            b"\x0a\x0d\x0d\x0a",
        ];
        if raw.len() > MAX_UPLOAD || raw.len() < 24 || !magic.contains(&&raw[..4]) {
            return ne("Это не pcap/pcapng или файл слишком большой");
        }
        self.check(app)?;
        self.quota(owner)?;
        let ident = crate::util::uuid_hex();
        std::fs::write(self.file(owner, Some(&json!(ident)), ".pcapng")?, &raw).map_err(os_err)?;
        Ok(json!({"pcap_id": ident, "bytes": raw.len()}))
    }

    fn scan(&self, app: &App, body: &Value) -> R<Value> {
        let spec = scan_spec(body.get("range"), body.get("ports"))?;
        if body.get("confirm").and_then(Value::as_str) != Some(spec.text().as_str()) {
            return ne(format!("Подтвердите точный диапазон: {}", spec.text()));
        }
        let hosts = spec.hosts();
        let total = hosts.len() * spec.ports.len();
        let (mut rows, mut checked, start) = (vec![], 0, Instant::now());
        for a in &hosts {
            for &port in &spec.ports {
                self.check(app)?;
                if start.elapsed() > Duration::from_secs(120) {
                    return Ok(
                        json!({"open": rows, "checked": checked, "total": total, "partial": true,
                        "note": "Достигнут предел 120 секунд; часть портов не проверена. Сузьте диапазон."}),
                    );
                }
                let before = Instant::now();
                let addr = SocketAddr::from((*a, port));
                if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
                    rows.push(json!({"address": a.to_string(), "port": port}));
                }
                checked += 1;
                let wait = Duration::from_millis(20).saturating_sub(before.elapsed());
                if !wait.is_zero() && !self.cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(wait);
                }
            }
        }
        Ok(
            json!({"open": rows, "checked": checked, "total": total, "partial": false,
            "note": "TCP connect без баннеров и определения уязвимостей. Закрытый порт и фильтрация не различаются."}),
        )
    }

    fn explain(&self, app: &App, owner: &str, body: &Value) -> R<Value> {
        let node = body.get("node");
        let (mut trace, mut speed, mut summary) = (Value::Null, Value::Null, Value::Null);
        let mut errors = Map::new();
        for name in ["trace", "speed", "summary"] {
            self.check(app)?;
            let r = match name {
                "trace" => self.trace(app, node),
                "speed" => net_speed(app, self, node.and_then(Value::as_str).unwrap_or("")),
                _ => match body.get("pcap_id").filter(|v| crate::util::truthy(Some(v))) {
                    Some(id) => self.summary(owner, Some(id)),
                    None => Ok(Value::Null),
                },
            };
            match r {
                Ok(v) => match name {
                    "trace" => trace = v,
                    "speed" => speed = v,
                    _ => summary = v,
                },
                Err(e) => {
                    self.check(app)?;
                    let text = match e {
                        NetErr::Net(s) | NetErr::Budget(s) => s,
                        NetErr::Os(_) => "Компонент диагностики недоступен".into(),
                    };
                    errors.insert(name.into(), json!(text));
                }
            }
        }
        let mut reasons = vec![];
        if speed
            .get("rtt_ms")
            .and_then(Value::as_f64)
            .is_some_and(|r| r > 100.0)
        {
            reasons.push("Большая задержка между хабом и узлом.");
        }
        if !speed.is_null() {
            let up = speed["up_mbps"].as_f64().unwrap_or(0.0);
            let down = speed["down_mbps"].as_f64().unwrap_or(0.0);
            if up.min(down) < 10.0 {
                reasons.push("Низкая скорость короткого теста; повторите без фоновых загрузок.");
            }
        }
        let tcp = |s: &Value| {
            s.get("tcp_errors")
                .is_some_and(|t| crate::util::truthy(Some(t)))
        };
        if !summary.is_null()
            && (tcp(&summary)
                || summary
                    .get("summaries")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .any(tcp))
        {
            reasons
                .push("Есть повторы, пропуски или сбросы TCP; сопоставьте время захвата с тестом.");
        }
        reasons.push("Потеря ответов промежуточного хопа сама по себе не означает потерю пользовательского трафика.");
        let note = if summary.is_null() {
            "Сводка пакетов не собиралась"
        } else {
            "Использована выбранная сводка своего файла"
        };
        Ok(
            json!({"trace": trace, "speed": speed, "summary": summary, "partial": !errors.is_empty(), "errors": errors,
            "explanation": reasons, "note": note}),
        )
    }

    fn work(&self, app: &App, owner: &str, action: &str, body: &Value) -> R<Value> {
        match action {
            "trace" => self.trace(app, body.get("target")),
            "speed" => net_speed(
                app,
                self,
                body.get("node").and_then(Value::as_str).unwrap_or(""),
            ),
            "scan" => self.scan(app, body),
            "capture" => self.capture(app, owner, body),
            "analyze" => self.analyze(app, owner, body.get("pcap_id")),
            _ => self.explain(app, owner, body),
        }
    }

    fn start(self: &Arc<Self>, app: &App, owner: &str, action: &str, body: &Value) -> R<Value> {
        self.check(app)?;
        budget_ensure(app, 256)?;
        self.quota(owner)?;
        let ident = {
            let mut jobs = self.jobs.lock().unwrap();
            if self.busy.load(Ordering::SeqCst) {
                return ne("Дождитесь завершения сетевого задания или остановите его");
            }
            self.busy.store(true, Ordering::SeqCst);
            self.cancel.store(false, Ordering::SeqCst);
            let ident = crate::util::uuid_hex();
            jobs.push(json!({"id": ident, "owner": owner, "action": action, "state": "running", "created": now()}));
            ident
        };
        let (me, owner, action, body, id) = (
            self.clone(),
            owner.to_string(),
            action.to_string(),
            body.clone(),
            ident.clone(),
        );
        let spawned = std::thread::Builder::new()
            .name("blackfox-net".into())
            .spawn(move || {
                let Some(app) = crate::app::global() else {
                    me.busy.store(false, Ordering::SeqCst);
                    return;
                };
                let res = me
                    .work(&app, &owner, &action, &body)
                    .and_then(|r| me.check(&app).map(|_| r))
                    .and_then(|r| me.save(&owner, &id, &r).map(|_| r));
                {
                    let mut jobs = me.jobs.lock().unwrap();
                    if let Some(rec) = jobs.iter_mut().find(|r| r["id"] == json!(id)) {
                        match &res {
                            Ok(r) => {
                                rec["state"] = json!("done");
                                rec["result"] = r.clone();
                            }
                            Err(e) => {
                                rec["state"] = json!("error");
                                rec["error"] = json!(match e {
                                    NetErr::Net(s) => s.clone(),
                                    _ => "Сетевое задание завершилось с ошибкой".to_string(),
                                });
                            }
                        }
                    }
                }
                app.audit(
                    if res.is_ok() { "net_done" } else { "net_error" },
                    "",
                    &action,
                    "super_admin",
                );
                let mut jobs = me.jobs.lock().unwrap();
                me.busy.store(false, Ordering::SeqCst);
                while jobs.len() > 32 {
                    jobs.remove(0);
                }
            });
        if spawned.is_err() {
            self.busy.store(false, Ordering::SeqCst);
            return Err(NetErr::Os("thread".into()));
        }
        Ok(json!({"id": ident, "state": "running"}))
    }

    fn stop_all(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        for pid in self.procs.lock().unwrap().iter() {
            kill_pid(*pid);
        }
    }

    fn call(self: &Arc<Self>, app: &App, owner: &str, action: &str, body: &Value) -> R<Value> {
        let _ = self.cleanup();
        let strip = |r: &Value, drop: &[&str]| -> Value {
            Value::Object(
                r.as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(k, _)| !drop.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            )
        };
        if action == "status" || action == "result" {
            let jobs: Vec<Value> = self
                .jobs
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r["owner"] == json!(owner))
                .cloned()
                .collect();
            if action == "result" {
                let Some(j) = jobs.iter().find(|r| Some(&r["id"]) == body.get("id")) else {
                    return ne("Своё задание не найдено");
                };
                return Ok(json!({"job": strip(j, &["owner"])}));
            }
            let files: Vec<Value> = std::fs::read_dir(self.home(owner)?)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n.ends_with(".summary.json"))
                .map(|n| json!(n[..n.len() - 13]))
                .collect();
            let nodes: Vec<Value> = net_nodes(app)
                .iter()
                .map(
                    |(k, v)| json!({"id": k, "title": v.get("title").cloned().unwrap_or(json!(k))}),
                )
                .collect();
            return Ok(
                json!({"jobs": jobs.iter().map(|r| strip(r, &["owner", "result"])).collect::<Vec<_>>(),
                "summaries": files, "nodes": nodes}),
            );
        }
        if action == "capture_summary" {
            {
                let jobs = self.jobs.lock().unwrap();
                if let Some(r) = jobs
                    .iter()
                    .find(|r| Some(&r["id"]) == body.get("id") && r["owner"] == json!(owner))
                {
                    return Ok(json!({"job": strip(r, &["owner"])}));
                }
            }
            return self.summary(owner, body.get("id"));
        }
        if self.blocked(app) && action != "stop" {
            return ne("Действие остановлено выключателем безопасности");
        }
        if action != "stop" && self.busy.load(Ordering::SeqCst) {
            return ne("Дождитесь завершения сетевого задания или остановите его");
        }
        if action == "stop" {
            let foreign = self
                .jobs
                .lock()
                .unwrap()
                .iter()
                .any(|r| r["state"] == "running" && r["owner"] != json!(owner));
            if foreign {
                return ne("Нельзя остановить чужое задание");
            }
            self.stop_all();
            return Ok(json!({"stopped": true}));
        }
        if action == "upload" {
            self.cancel.store(false, Ordering::SeqCst);
            return self.upload(app, owner, body);
        }
        if action == "interfaces" {
            self.cancel.store(false, Ordering::SeqCst);
            return self.interfaces(app);
        }
        if !(TITLES.contains(&action) || action == "capture") {
            return ne("Неизвестное действие сети");
        }
        self.cancel.store(false, Ordering::SeqCst);
        if action == "scan" {
            let spec = scan_spec(body.get("range"), body.get("ports"))?;
            if body.get("confirm").and_then(Value::as_str) != Some(spec.text().as_str()) {
                return ne(format!("Подтвердите точный диапазон: {}", spec.text()));
            }
        }
        if action == "trace" {
            self.resolve(app, body.get("target"))?;
        }
        if (action == "speed" || action == "explain")
            && !body
                .get("node")
                .and_then(Value::as_str)
                .is_some_and(|k| net_nodes(app).contains_key(k))
        {
            return ne("Выберите доступный узел кластера с агентом");
        }
        self.start(app, owner, action, body)
    }
}

/// Декодирование вывода консоли Windows (cp866) при не-UTF-8.
fn cp866(b: &[u8]) -> String {
    b.iter()
        .map(|&c| match c {
            0..=0x7f => c as char,
            0x80..=0xaf => char::from_u32(0x410 + (c as u32 - 0x80)).unwrap_or('\u{fffd}'),
            0xe0..=0xef => char::from_u32(0x440 + (c as u32 - 0xe0)).unwrap_or('\u{fffd}'),
            0xf0 => 'Ё',
            0xf1 => 'ё',
            _ => '\u{fffd}',
        })
        .collect()
}

/// Хаб запущен с правами администратора Windows (`IsUserAnAdmin`): `net session` удаётся только у администратора.
fn elevated() -> bool {
    if !cfg!(windows) {
        return true;
    }
    let mut c = Command::new("net");
    c.arg("session");
    crate::net::run_timeout(c, Duration::from_secs(10)).is_some_and(|o| o.status.success())
}

/// `_net_nodes()`: включённые узлы с агентом и разрешённым исполнением -> {ключ: {title, host}}.
fn net_nodes(app: &App) -> Map<String, Value> {
    let (nodes, settings) = {
        let cfg = app.cfg();
        (cfg.nodes.clone(), cfg.settings.clone())
    };
    let mut rows = Map::new();
    for (key, cfg) in nodes.iter().take(256) {
        let enabled = cfg
            .get("enabled")
            .is_none_or(|v| crate::util::truthy(Some(v)));
        if !enabled || !crate::util::truthy(cfg.get("exec_enabled")) {
            continue;
        }
        let tel = crate::nodes::resolve_telemetry(cfg, &settings);
        if tel.get("type").and_then(Value::as_str) == Some("agent") {
            let host =
                crate::nodes::endpoint_host(tel.get("url").and_then(Value::as_str).unwrap_or(""));
            if !host.is_empty() {
                let title = cfg
                    .get("name")
                    .filter(|n| crate::util::truthy(Some(n)))
                    .cloned()
                    .unwrap_or(json!(key));
                rows.insert(key.clone(), json!({"title": title, "host": host}));
            }
        }
    }
    rows
}

/// `_net_speed(key, check)`: одноразовый TCP-поток хаб ↔ узел (только частная сеть или loopback).
fn net_speed(app: &App, net: &Net, key: &str) -> R<Value> {
    let nodes = net_nodes(app);
    let Some(row) = nodes.get(key) else {
        return ne("Выберите включённый узел с агентом и разрешённым исполнением");
    };
    net.check(app)?;
    let host = row["host"].as_str().unwrap_or("");
    let addr = (host, 0u16)
        .to_socket_addrs()
        .map_err(os_err)?
        .find_map(|a| match a {
            SocketAddr::V4(v) => Some(*v.ip()),
            _ => None,
        });
    let Some(ip) = addr else {
        return ne("Не удалось определить адрес узла");
    };
    let n = u32::from(ip);
    let private = PRIVATE
        .iter()
        .any(|(base, p)| (n & (u32::MAX << (32 - *p as u32))) == *base);
    if !ip.is_loopback() && !private {
        return ne("Тест скорости разрешён только в частной сети кластера");
    }
    let res = crate::exec::node_exec(
        app,
        key,
        "net_speed",
        &json!({"bytes": MAX_BYTES}),
        5.0,
        Default::default(),
    );
    if !crate::util::truthy(res.get("ok")) || !res.get("output").is_some_and(Value::is_object) {
        return ne("Агент не открыл измеритель. Обновите агент; проверьте подпись команды, защиту и доступность узла");
    }
    net.check(app)?;
    stream_speed(app, net, ip, &res["output"])
}

/// `stream_speed(host, info, blocked)`.
fn stream_speed(app: &App, net: &Net, host: Ipv4Addr, info: &Value) -> R<Value> {
    let count = integer(info.get("bytes"), 65536, MAX_BYTES, "Объём потока")? as usize;
    let port = integer(info.get("port"), 1024, 65535, "Порт потока")? as u16;
    let token = info.get("token").and_then(Value::as_str).filter(|t| {
        t.len() == 64
            && t.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    let Some(token) = token else {
        return ne("Агент не выдал одноразовый пропуск потока");
    };
    let deadline = Instant::now() + Duration::from_secs(14);
    let check = |s: &TcpStream| -> R<()> {
        if net.check(app).is_err() || Instant::now() >= deadline {
            return ne("Измерение остановлено или заняло больше 15 секунд");
        }
        let left = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(500));
        let left = left.max(Duration::from_millis(1));
        let _ = s.set_read_timeout(Some(left));
        let _ = s.set_write_timeout(Some(left));
        Ok(())
    };
    let timeout = |e: &std::io::Error| {
        matches!(
            e.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        )
    };
    let read = |s: &mut TcpStream, n: usize| -> R<Vec<u8>> {
        let mut data = Vec::with_capacity(n);
        let mut buf = vec![0u8; 65536];
        while data.len() < n {
            check(s)?;
            let want = (n - data.len()).min(65536);
            match s.read(&mut buf[..want]) {
                Ok(0) => return ne("Агент оборвал измерение скорости"),
                Ok(k) => data.extend_from_slice(&buf[..k]),
                Err(e) if timeout(&e) => continue,
                Err(e) => return Err(os_err(e)),
            }
        }
        Ok(data)
    };
    let send = |s: &mut TcpStream, data: &[u8]| -> R<()> {
        let mut pos = 0;
        while pos < data.len() {
            check(s)?;
            match s.write(&data[pos..(pos + 65536).min(data.len())]) {
                Ok(k) => pos += k,
                Err(e) if timeout(&e) => continue,
                Err(e) => return Err(os_err(e)),
            }
        }
        Ok(())
    };
    let mut s = TcpStream::connect_timeout(&SocketAddr::from((host, port)), Duration::from_secs(2))
        .map_err(os_err)?;
    let _ = s.set_nodelay(true);
    send(&mut s, token.as_bytes())?;
    if read(&mut s, 2)? != b"OK" {
        return ne("Поток не подтверждён агентом");
    }
    let t = Instant::now();
    send(&mut s, b"PING")?;
    let echo = read(&mut s, 4)?;
    let rtt = t.elapsed().as_secs_f64() * 1000.0;
    if echo != b"PING" {
        return ne("Неверный ответ измерителя RTT");
    }
    let t = Instant::now();
    send(&mut s, &vec![0u8; count])?;
    if read(&mut s, 2)? != b"UP" {
        return ne("Агент не подтвердил приём потока");
    }
    let up = count as f64 * 8.0 / t.elapsed().as_secs_f64().max(0.000001) / 1e6;
    send(&mut s, b"GO")?;
    let t = Instant::now();
    read(&mut s, count)?;
    let down = count as f64 * 8.0 / t.elapsed().as_secs_f64().max(0.000001) / 1e6;
    Ok(
        json!({"up_mbps": round(up, 3), "down_mbps": round(down, 3), "rtt_ms": round(rtt, 3), "bytes_each": count,
        "note": "Короткий TCP-тест хаб ↔ узел; результат зависит от объёма, RTT и загрузки."}),
    )
}

/// `str(scan_spec(range, ports)[0])`: проверенная частная сеть обзора — её видит человек в карточке модели.
pub(crate) fn scan_confirm(range: Option<&Value>, ports: Option<&Value>) -> Result<String, String> {
    match scan_spec(range, ports) {
        Ok(s) => Ok(s.text()),
        Err(NetErr::Net(m) | NetErr::Budget(m) | NetErr::Os(m)) => Err(m),
    }
}

/// `toolbox_net().call(owner, action, body)` для модели Студии (studio/tools_apps.rs): ошибка — (класс
/// исключения Python, текст, если он показывается).
pub(crate) fn model_call(
    app: &App,
    owner: &str,
    action: &str,
    body: &Value,
) -> Result<Value, (&'static str, Option<String>)> {
    manager(app)
        .call(app, owner, action, body)
        .map_err(|e| match e {
            NetErr::Net(s) => ("NetError", Some(s)),
            NetErr::Budget(s) => ("BudgetError", Some(s)),
            NetErr::Os(_) => ("OSError", None),
        })
}

/// `_maps_owner(h)`: учётная запись (общая для её устройств) или своя сессия.
fn owner_of(session: &Value) -> String {
    match session
        .get("user_id")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
    {
        Some(u) => format!("account:{u}"),
        None => format!(
            "session:{}",
            crate::util::py_str(session.get("key").unwrap_or(&Value::Null))
        ),
    }
}

fn r_net(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let role = if c.role.is_empty() {
        c.app.client_role(c.req).unwrap_or_default()
    } else {
        c.role.clone()
    };
    let ip = c.ip().to_string();
    let Some(session) = c.app.request_session(c.req, false) else {
        return Resp::json(
            401,
            &json!({"ok": false, "error": "Для сети войдите в хаб"}),
        );
    };
    let owner = owner_of(&session);
    let res = (|| -> R<Result<Value, Resp>> {
        let Some(action) = body.get("action").and_then(Value::as_str) else {
            return ne("Укажите действие сети");
        };
        let known = READ_ACTIONS.contains(&action)
            || TITLES.contains(&action)
            || matches!(action, "capture" | "interfaces" | "upload" | "stop");
        if !known {
            return ne("Неизвестное действие сети");
        }
        if !READ_ACTIONS.contains(&action) {
            if let Some(denied) = c.app.require_super(c.req, true, "Сетевая диагностика")
            {
                c.app
                    .audit("net_denied", &ip, "нет подтверждения верхней роли", &role);
                return Ok(Err(with_ok_false(denied)));
            }
            let (tok, _) = App::session_token(c.req);
            let stepup = c.app.sec().stepup_ok(&tok);
            if !crate::app::is_super_admin_role(Some(&role))
                || session.get("role").and_then(Value::as_str) != Some(role.as_str())
                || !stepup
            {
                return Ok(Err(Resp::json(
                    403,
                    &json!({"ok": false, "error": "stepup_required", "message": "Повторите пароль супер-админа"}),
                )));
            }
            let halted = crate::exec::halted(c.app);
            if halted && action != "stop" {
                return Ok(Err(crate::extra::halted_reply(&c.app.settings())));
            }
            if !halted {
                let ctx = crate::exec::DangerCtx {
                    channel: "toolbox".into(),
                    node: "hub".into(),
                    action: format!("net_{action}"),
                    args: json!({"action": action}),
                    role: Some(role.clone()),
                    who: owner.clone(),
                    ip: ip.clone(),
                    ..Default::default()
                };
                if let Some((code, b)) = crate::exec::danger_gate(c.app, &ctx) {
                    return Ok(Err(Resp::json(code, &b)));
                }
            }
        }
        let result = manager(c.app).call(c.app, &owner, action, body)?;
        c.app.audit(
            &format!("net_{action}"),
            &ip,
            &format!("сеть: {action}"),
            &role,
        );
        Ok(Ok(result))
    })();
    match res {
        Ok(Err(r)) => r,
        Ok(Ok(result)) => {
            let mut out = result.as_object().cloned().unwrap_or_default();
            out.insert("ok".into(), json!(true));
            out.insert(
                "owner".into(),
                json!(hex::encode(Sha256::digest(owner.as_bytes()))),
            );
            Resp::json(200, &Value::Object(out))
        }
        Err(e) => {
            let (kind, code, text) = match e {
                NetErr::Net(s) => ("NetError", 400, s),
                NetErr::Budget(s) => ("BudgetError", 409, s),
                NetErr::Os(_) => ("OSError", 400, "Не удалось выполнить действие сети".into()),
            };
            c.app.audit("net_denied", &ip, kind, &role);
            Resp::json(code, &json!({"ok": false, "error": text}))
        }
    }
}

/// Ответ отказа `require_super` с полем ok: false (`dict(denied[1], ok=False)`).
fn with_ok_false(r: Resp) -> Resp {
    let code = r.status;
    let mut v: Value = serde_json::from_slice(&r.body).unwrap_or(json!({}));
    if let Some(m) = v.as_object_mut() {
        m.insert("ok".into(), json!(false));
    }
    Resp::json(code, &v)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACERT: &str = "  1    <1 ms     2 ms     3 ms  192.168.1.1\n  2     *        *        *     Превышен интервал ожидания\n";
    const PING: &str = "Ответ от 192.168.1.1: число байт=32 время<1мс TTL=64\nReply from 192.168.1.1: bytes=32 time=3ms TTL=64\n";

    #[test]
    fn trip_tracert_ping() {
        let trip = r#"{"hops": [{"ttl": 1, "hosts": [{"ip": "192.168.1.1"}], "loss_pct": "0.00", "avg_ms": "1.21", "javg": "0.30"},
            {"ttl": 2, "hosts": [], "loss_pct": "100.00", "avg_ms": null}]}"#;
        let h = parse_trip(trip).unwrap();
        assert_eq!(h[0]["address"], "192.168.1.1");
        assert_eq!(h[0]["jitter_ms"], json!(0.3));
        assert_eq!(h[1]["rtt_ms"], Value::Null);
        let t = parse_tracert(TRACERT);
        assert_eq!(t[0]["rtt_ms"], json!(2.0));
        assert_eq!(t[0]["jitter_ms"], json!(1.0));
        assert_eq!(t[1]["loss_pct"], json!(100.0));
        let p = parse_ping(PING);
        assert_eq!(p["rtt_ms"], json!(2.0));
        assert_eq!(p["loss_pct"], json!(50.0));
    }

    #[test]
    fn scan_limits() {
        for bad in ["8.8.8.8/32", "192.168.0.0/23", "fd00::/120", "x"] {
            assert!(scan_spec(Some(&json!(bad)), None).is_err(), "{bad}");
        }
        for good in [
            "10.1.2.0/24",
            "172.16.5.5",
            "192.168.1.0/255.255.255.0",
            "100.64.0.1/32",
        ] {
            assert!(scan_spec(Some(&json!(good)), None).is_ok(), "{good}");
        }
        let s = scan_spec(Some(&json!("192.168.1.7/30")), Some(&json!([80, 22, 80]))).unwrap();
        assert_eq!(s.text(), "192.168.1.4/30");
        assert_eq!(s.ports, vec![22, 80]);
        assert_eq!(s.hosts().len(), 2);
        assert!(scan_spec(Some(&json!("10.0.0.1")), Some(&json!([0]))).is_err());
        assert!(scan_spec(Some(&json!("10.0.0.1")), Some(&json!([true]))).is_err());
    }

    #[test]
    fn targets() {
        assert!(target(Some(&json!("example.org"))).is_ok());
        assert!(target(Some(&json!("-x.org"))).is_err());
        assert!(target(Some(&json!("a.b:80"))).is_err());
        assert!(target(Some(&json!("--help"))).is_err());
        assert_eq!(
            target(Some(&json!("192.168.1.1"))).ok(),
            Some("192.168.1.1".into())
        );
    }

    #[test]
    fn packets_summary() {
        let raw = r#"[{"_source": {"layers": {"frame.protocols": ["eth:ip:udp:dns"], "ip.src": ["192.168.1.2"], "ip.dst": ["192.168.1.1"],
            "frame.len": ["100"], "dns.qry.name": ["<script>"]}}},
            {"_source": {"layers": {"frame.protocols": ["eth:ip:tcp"], "ip.src": ["192.168.1.1"], "ip.dst": ["192.168.1.2"],
            "frame.len": ["60"], "tcp.analysis.retransmission": ["1"], "tcp.flags.reset": ["0"]}}}]"#;
        let s = summarize(raw).unwrap();
        assert_eq!(s["bytes"], 160);
        assert_eq!(s["peers"][0]["packets"], 2);
        assert_eq!(
            s["tcp_errors"],
            json!([{"name": "Повторная передача", "packets": 1}])
        );
        assert!(summarize("{}").is_err());
    }
}
