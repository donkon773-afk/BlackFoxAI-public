//! Охрана порта узла: частные сети и `--allow`, ожидающие соединения (`PendingGate`), слоты, доверенные
//! адреса хаба, nonce подписей с записью в файл (C5), проверка Host (DNS-rebinding).
//!
//! Перенесено из `node_agent.py`: `PRIVATE_NETS`, `ip_in`, `parse_cidrs` (стр. ~5171), `nonce_store_open`,
//! `_nonce_persist`, `_nonce_compact` (~5079), `PendingGate`, слоты `_CONN_SLOTS`/`_HUB_SLOTS`/`_OUTSIDE_SLOTS`,
//! `_mark_trusted`/`_is_trusted` (~5666–5832), `host_allowed`, `machine_names` (~6671).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Сеть: адрес и длина префикса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    pub net: IpAddr,
    pub bits: u8,
}

impl Cidr {
    /// `ipaddress.ip_network(c, strict=False)`; голый адрес — /32 или /128.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (a, b) = match s.split_once('/') {
            Some((a, b)) => (a, Some(b)),
            None => (s, None),
        };
        let net: IpAddr = a.trim().parse().ok()?;
        let max = if net.is_ipv4() { 32 } else { 128 };
        let bits = match b {
            Some(b) => b.trim().parse::<u8>().ok().filter(|b| *b <= max)?,
            None => max,
        };
        Some(Self { net, bits })
    }
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.net, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let m = if self.bits == 0 {
                    0
                } else {
                    u32::MAX << (32 - self.bits as u32)
                };
                (u32::from(n) & m) == (u32::from(a) & m)
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let m = if self.bits == 0 {
                    0
                } else {
                    u128::MAX << (128 - self.bits as u32)
                };
                (u128::from(n) & m) == (u128::from(a) & m)
            }
            _ => false,
        }
    }
}

/// `parse_cidrs`: неверные записи пропускаются.
pub fn parse_cidrs(items: &[String]) -> Vec<Cidr> {
    items.iter().filter_map(|c| Cidr::parse(c)).collect()
}

/// Адрес из IPv4-в-IPv6 (::ffff:a.b.c.d) — как IPv4.
pub fn canon(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// `PRIVATE_NETS`: loopback, частные, link-local, тейлнет (100.64/10), ULA.
pub fn is_private(ip: IpAddr) -> bool {
    const NETS: [&str; 9] = [
        "127.0.0.0/8",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "169.254.0.0/16",
        "100.64.0.0/10",
        "::1/128",
        "fc00::/7",
        "fe80::/10",
    ];
    let ip = canon(ip);
    NETS.iter()
        .filter_map(|n| Cidr::parse(n))
        .any(|n| n.contains(ip))
}

pub fn is_loopback(ip: IpAddr) -> bool {
    canon(ip).is_loopback()
}

pub fn ip_in(ip: IpAddr, nets: &[Cidr]) -> bool {
    let ip = canon(ip);
    nets.iter().any(|n| n.contains(ip))
}

/// Пределы порта. Значения по умолчанию — как в `node_agent.py`; тесты их уменьшают (как monkeypatch в Python).
#[derive(Debug, Clone)]
pub struct Limits {
    pub max_threads: usize,
    pub hub_reserve: usize,
    pub outside_slots: usize,
    pub shield_threads: usize,
    pub slot_per_ip: usize,
    pub slot_wait: Duration,
    pub first_byte: Duration,
    pub header: Duration,
    pub body_min_rate: f64,
    pub pending_per_ip: usize,
    pub pending_total: usize,
    pub pending_poll: Duration,
    pub trust: Duration,
    /// Таймаут одного чтения тела (`Handler.timeout`).
    pub recv: Duration,
    pub exec_max_body: usize,
    pub upload_max_body: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_threads: 32,
            hub_reserve: 8,
            outside_slots: 4,
            shield_threads: 64,
            slot_per_ip: 8,
            slot_wait: Duration::from_secs(5),
            first_byte: Duration::from_secs(10),
            header: Duration::from_secs(10),
            body_min_rate: 16384.0,
            pending_per_ip: 16,
            pending_total: 128,
            pending_poll: Duration::from_millis(500),
            trust: Duration::from_secs(600),
            recv: Duration::from_secs(120),
            exec_max_body: 1024 * 1024,
            upload_max_body: 50_000_000,
        }
    }
}

/// Счётный семафор с ожиданием (`threading.BoundedSemaphore`).
pub struct Sem {
    free: Mutex<usize>,
    cv: Condvar,
}

impl Sem {
    pub fn new(n: usize) -> Self {
        Self {
            free: Mutex::new(n),
            cv: Condvar::new(),
        }
    }
    pub fn acquire(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut g = self.free.lock().unwrap();
        loop {
            if *g > 0 {
                *g -= 1;
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            g = self.cv.wait_timeout(g, deadline - now).unwrap().0;
        }
    }
    pub fn release(&self) {
        *self.free.lock().unwrap() += 1;
        self.cv.notify_one();
    }
    pub fn available(&self) -> usize {
        *self.free.lock().unwrap()
    }
}

/// Адреса, недавно доказавшие подпись хаба (`_trusted_ips`).
#[derive(Default)]
pub struct Trusted {
    map: Mutex<HashMap<IpAddr, Instant>>,
}

impl Trusted {
    pub fn mark(&self, ip: IpAddr) {
        let mut g = self.map.lock().unwrap();
        g.insert(canon(ip), Instant::now());
        if g.len() > 256 {
            let mut v: Vec<_> = g.iter().map(|(k, t)| (*k, *t)).collect();
            v.sort_by_key(|x| x.1);
            for (k, _) in v.into_iter().take(128) {
                g.remove(&k);
            }
        }
    }
    pub fn is(&self, ip: IpAddr, ttl: Duration) -> bool {
        self.map
            .lock()
            .unwrap()
            .get(&canon(ip))
            .is_some_and(|t| t.elapsed() < ttl)
    }
    pub fn clear(&self) {
        self.map.lock().unwrap().clear();
    }
}

/// Ключ ожидающего соединения.
pub type PendingKey = (IpAddr, u64);

struct GateState {
    by_ip: HashMap<IpAddr, usize>,
    n: usize,
    live: VecDeque<PendingKey>,
    out: HashSet<PendingKey>,
    seq: u64,
}

/// `PendingGate`: соединения, ещё не доказавшие, кто они (до конца заголовков или TLS-рукопожатия).
/// Не больше `per_ip` с адреса и `total` всего; при заполненном пределе новое соединение вытесняет самое
/// старое у адреса, где ожидающих больше всех (и больше, чем у нового). Адрес хаба (доверенный) общим
/// пределом не ограничен, а на адрес ему дано `total`.
pub struct PendingGate {
    st: Mutex<GateState>,
}

impl Default for PendingGate {
    fn default() -> Self {
        Self {
            st: Mutex::new(GateState {
                by_ip: HashMap::new(),
                n: 0,
                live: VecDeque::new(),
                out: HashSet::new(),
                seq: 0,
            }),
        }
    }
}

impl PendingGate {
    /// -> ключ или None (закрыть сразу).
    pub fn enter(&self, ip: IpAddr, trusted: bool, per_ip: usize, total: usize) -> Option<PendingKey> {
        let ip = canon(ip);
        let mut s = self.st.lock().unwrap();
        let k = s.by_ip.get(&ip).copied().unwrap_or(0);
        if k >= if trusted { total } else { per_ip } {
            return None;
        }
        if !trusted
            && (s.live.len() + s.out.len() >= total * 2
                || (s.live.len() >= total && !Self::evict(&mut s, k)))
        {
            return None;
        }
        s.seq += 1;
        let key = (ip, s.seq);
        s.by_ip.insert(ip, k + 1);
        s.n += 1;
        if !trusted {
            s.live.push_back(key);
        }
        Some(key)
    }

    fn evict(s: &mut GateState, k: usize) -> bool {
        let mut count: HashMap<IpAddr, usize> = HashMap::new();
        let mut order: Vec<IpAddr> = vec![];
        for (ip, _) in &s.live {
            let c = count.entry(*ip).or_insert(0);
            if *c == 0 {
                order.push(*ip);
            }
            *c += 1;
        }
        // max по числу; при равенстве — первый по порядку появления (как max() по dict в Python)
        let Some(ip) = order
            .iter()
            .copied()
            .fold(None::<(IpAddr, usize)>, |best, ip| {
                let c = count[&ip];
                match best {
                    Some((_, bc)) if bc >= c => best,
                    _ => Some((ip, c)),
                }
            })
            .map(|x| x.0)
        else {
            return false;
        };
        if count[&ip] <= k {
            return false;
        }
        let pos = s.live.iter().position(|key| key.0 == ip).unwrap();
        let victim = s.live.remove(pos).unwrap();
        s.out.insert(victim);
        true
    }

    pub fn evicted(&self, key: &PendingKey) -> bool {
        self.st.lock().unwrap().out.contains(key)
    }

    pub fn leave(&self, key: &PendingKey) {
        let mut s = self.st.lock().unwrap();
        if let Some(pos) = s.live.iter().position(|k| k == key) {
            s.live.remove(pos);
        }
        s.out.remove(key);
        let ip = key.0;
        match s.by_ip.get(&ip).copied().unwrap_or(0) {
            0 | 1 => {
                s.by_ip.remove(&ip);
            }
            k => {
                s.by_ip.insert(ip, k - 1);
            }
        }
        s.n = s.n.saturating_sub(1);
    }

    /// Сколько соединений сейчас ожидает (`gate.n`).
    pub fn count(&self) -> usize {
        self.st.lock().unwrap().n
    }
}

/// Окно метки времени подписи (`SIG_WINDOW_S`).
pub const SIG_WINDOW_S: f64 = bf_proto::SIG_WINDOW_S;

/// `NONCE_RE`: так nonce пишется в файл одной строкой.
pub fn nonce_ok(n: &str) -> bool {
    (8..=128).contains(&n.len())
        && n
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Использованные nonce подписей v1 и v2 (`_nonce_seen`) и их файл (C5: повтор после перезапуска отвергается).
pub struct Nonces {
    seen: HashMap<String, Instant>,
    file: Option<PathBuf>,
    fh: Option<std::fs::File>,
    ts: HashMap<String, i64>,
    appended: usize,
    compacted: Instant,
    warned: bool,
}

impl Default for Nonces {
    fn default() -> Self {
        Self {
            seen: HashMap::new(),
            file: None,
            fh: None,
            ts: HashMap::new(),
            appended: 0,
            compacted: Instant::now(),
            warned: false,
        }
    }
}

impl Nonces {
    /// `nonce_store_open`: включить файл и загрузить ещё действующие (по метке ts запроса). -> сколько загружено.
    pub fn open(&mut self, path: &Path) -> usize {
        let now = bf_proto::unix_now();
        let mut loaded = HashMap::new();
        if let Ok(text) = std::fs::read(path) {
            for line in String::from_utf8_lossy(&text).lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() == 2
                    && !parts[0].is_empty()
                    && parts[0].bytes().all(|b| b.is_ascii_digit())
                    && nonce_ok(parts[1])
                    && let Ok(ts) = parts[0].parse::<i64>()
                    && (now - ts as f64).abs() <= SIG_WINDOW_S * 2.0
                {
                    loaded.insert(parts[1].to_string(), ts);
                }
            }
        }
        let n = loaded.len();
        let mono = Instant::now();
        for k in loaded.keys() {
            self.seen.entry(k.clone()).or_insert(mono);
        }
        self.ts.extend(loaded);
        self.file = Some(path.to_path_buf());
        self.compact();
        n
    }

    pub fn active(&self) -> bool {
        self.file.is_some()
    }

    pub fn path(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    fn forget_old(&mut self) {
        let ttl = Duration::from_secs_f64(SIG_WINDOW_S * 2.0);
        self.seen.retain(|_, t| t.elapsed() <= ttl);
    }

    pub fn seen(&self, nonce: &str) -> bool {
        self.seen.contains_key(nonce)
    }

    /// Запомнить nonce (после верной подписи). false — повтор.
    pub fn remember(&mut self, nonce: &str, ts: i64) -> bool {
        self.forget_old();
        if self.seen.contains_key(nonce) {
            return false;
        }
        self.seen.insert(nonce.to_string(), Instant::now());
        self.persist(nonce, ts);
        true
    }

    fn warn(&mut self, e: &std::io::Error) {
        if !self.warned {
            self.warned = true;
            eprintln!(
                "[!] nonce подписи не сохраняются в файл ({e}): повтор команды после перезапуска агента не исключён"
            );
        }
    }

    fn persist(&mut self, nonce: &str, ts: i64) {
        let Some(path) = self.file.clone() else {
            return;
        };
        self.ts.insert(nonce.to_string(), ts);
        if self.fh.is_none() {
            match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                Ok(f) => self.fh = Some(f),
                Err(e) => {
                    self.warn(&e);
                }
            }
        }
        if let Some(f) = self.fh.as_mut() {
            match writeln!(f, "{ts} {nonce}").and_then(|_| f.flush()) {
                Ok(()) => self.appended += 1,
                Err(e) => {
                    self.fh = None;
                    self.warn(&e);
                }
            }
        }
        if self.appended >= 1000
            || (self.appended > 0 && self.compacted.elapsed().as_secs_f64() > SIG_WINDOW_S * 4.0)
        {
            self.compact();
        }
    }

    /// Переписать файл только действующими nonce (атомарно).
    fn compact(&mut self) {
        self.fh = None;
        let seen = &self.seen;
        self.ts.retain(|k, _| seen.contains_key(k));
        let Some(path) = self.file.clone() else {
            return;
        };
        let mut tmp = path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let text: String = self.ts.iter().map(|(n, ts)| format!("{ts} {n}\n")).collect();
        if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)) {
            self.warn(&e);
        }
        self.appended = 0;
        self.compacted = Instant::now();
    }

    pub fn appended(&self) -> usize {
        self.appended
    }
}

/// Убрать порт и скобки из Host.
fn host_only(h: &str) -> String {
    let h = h.trim().to_ascii_lowercase();
    let h = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("").to_string()
    } else if h.matches(':').count() == 1 {
        h.split(':').next().unwrap_or("").to_string()
    } else {
        h
    };
    h.trim_end_matches('.').to_string()
}

/// `host_allowed`: Host — IP-литерал, localhost, имя этой машины (или её имя в тейлнете). `read_only` —
/// ещё и по первой метке имени (имя из DNS роутера).
pub fn host_allowed(header: Option<&str>, read_only: bool, names: &dyn Fn() -> HashSet<String>) -> bool {
    let raw = header.unwrap_or("").trim();
    if raw.is_empty() {
        return true;
    }
    let h = host_only(raw);
    if h.split('%').next().unwrap_or("").parse::<IpAddr>().is_ok() {
        return true;
    }
    if h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    let me = hostname().to_ascii_lowercase();
    let me = me.trim_end_matches('.');
    if h == me || h == me.split('.').next().unwrap_or("") {
        return true;
    }
    let names = names();
    if names.contains(&h) {
        return true;
    }
    read_only && {
        let first = h.split('.').next().unwrap_or("");
        names
            .iter()
            .filter(|n| n.as_str() != "localhost")
            .any(|n| n.split('.').next().unwrap_or("") == first)
    }
}

pub fn hostname() -> String {
    crate::machine::winops::hostname()
}

/// Имена машины без Tailscale: имя хоста, его первая метка и `<метка>.local`, BLACKFOX_ALLOWED_HOSTS.
pub fn base_names(extra: &[String]) -> HashSet<String> {
    let mut names: HashSet<String> = ["localhost".to_string()].into();
    let n = hostname().to_ascii_lowercase();
    let n = n.trim_end_matches('.');
    if !n.is_empty() {
        let first = n.split('.').next().unwrap_or("").to_string();
        names.insert(n.to_string());
        names.insert(first.clone());
        names.insert(format!("{first}.local"));
    }
    for h in extra {
        let h = h.trim().to_ascii_lowercase();
        if !h.is_empty() {
            names.insert(h);
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn private_networks() {
        for a in ["127.0.0.1", "10.1.2.3", "172.31.0.1", "192.168.1.5", "100.100.1.1", "::1", "fe80::1", "fd7a:115c:a1e0::5", "::ffff:192.168.0.1"] {
            assert!(is_private(ip(a)), "{a}");
        }
        for a in ["8.8.8.8", "172.32.0.1", "100.128.0.1", "2001:db8::1"] {
            assert!(!is_private(ip(a)), "{a}");
        }
        let nets = parse_cidrs(&["8.8.8.0/24".into(), "1.2.3.4".into(), "мусор".into()]);
        assert_eq!(nets.len(), 2);
        assert!(ip_in(ip("8.8.8.9"), &nets) && ip_in(ip("1.2.3.4"), &nets) && !ip_in(ip("1.2.3.5"), &nets));
    }

    #[test]
    fn pending_gate_limits() {
        // test_agent_dos.test_pending_gate_limits
        let g = PendingGate::default();
        let a = ip("10.0.0.1");
        let a1 = g.enter(a, false, 2, 3).unwrap();
        let a2 = g.enter(a, false, 2, 3).unwrap();
        assert!(g.enter(a, false, 2, 3).is_none());
        let b1 = g.enter(ip("10.0.0.2"), false, 2, 3).unwrap();
        assert_eq!(g.count(), 3);
        let _c1 = g.enter(ip("10.0.0.3"), false, 2, 3).unwrap();
        assert!(g.evicted(&a1) && !g.evicted(&a2) && !g.evicted(&b1));
        assert!(g.enter(ip("10.0.0.2"), false, 2, 3).is_none());
        let _d1 = g.enter(ip("10.0.0.4"), false, 2, 3).unwrap();
        assert!(g.evicted(&a2));
        assert!(g.enter(ip("10.0.0.5"), false, 2, 3).is_some());
        assert!(g.enter(ip("10.0.0.6"), false, 2, 3).is_none());
        g.leave(&a1);
        g.leave(&a2);
        assert!(g.enter(ip("10.0.0.7"), false, 2, 3).is_some());
        let hub: Vec<_> = (0..4).map(|_| g.enter(ip("10.0.0.9"), true, 2, 3)).collect();
        assert!(hub[..3].iter().all(Option::is_some) && hub[3].is_none());
        assert!(!hub[..3].iter().flatten().any(|k| g.evicted(k)));
    }

    #[test]
    fn host_rules() {
        let names = || -> HashSet<String> {
            let mut s = base_names(&[]);
            s.insert("my-node.tail1234.ts.net".into());
            s.insert("my-node".into());
            s
        };
        for h in ["127.0.0.1", "127.0.0.1:8766", "[::1]:8766", "100.101.102.103:8766", "localhost:8766", "my-node.tail1234.ts.net:8766", "MY-NODE:8766", ""] {
            assert!(host_allowed(Some(h), false, &names), "{h}");
        }
        for h in ["evil.example", "attacker.tail9999.ts.net", "127.0.0.1.nip.io", "localhost.evil.example"] {
            assert!(!host_allowed(Some(h), false, &names), "{h}");
        }
        assert!(host_allowed(Some("my-node.lan"), true, &names));
        assert!(!host_allowed(Some("my-node.lan"), false, &names));
    }
}
