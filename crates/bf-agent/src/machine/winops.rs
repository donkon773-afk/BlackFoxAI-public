//! Действия с Windows, которых нет в `bflink-sys`: запуск команд с таймаутом, схема питания,
//! брандмауэр, Wi-Fi, поиск процессов. Перенесено из агента BlackFox Link (`bflink-agent`).
//!
//! Всё, что меняет машину (схема питания, брандмауэр, запуск и остановка rpc-server,
//! командная строка), идёт через прослойку [`Host`]. Настоящая — [`RealHost`]; в тестах —
//! [`Fake`]: она ничего не выполняет, а записывает команды, которые были бы выполнены.

use std::collections::HashSet;
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

/// Прослойка между агентом и Windows.
pub trait Host: Send + Sync {
    /// Команда без окна с таймаутом: (код, вывод). Код −1 — не запустилась или не уложилась.
    fn run(&self, argv: &[&str], timeout: Duration, cwd: Option<&Path>) -> (i32, String);
    /// Долгий процесс с выводом в журнал: PID и, если процесс наш, его дескриптор.
    fn spawn(
        &self,
        cmd: &[String],
        cwd: Option<&Path>,
        log: std::fs::File,
    ) -> std::io::Result<(u32, Option<Child>)>;
    /// Жив ли процесс с этим PID и одним из этих имён exe.
    fn alive(&self, pid: u32, images: &[&str]) -> bool;
    fn is_admin(&self) -> bool;
}

/// Настоящая Windows.
pub struct RealHost;

impl Host for RealHost {
    fn run(&self, argv: &[&str], timeout: Duration, cwd: Option<&Path>) -> (i32, String) {
        run(argv, timeout, cwd)
    }
    fn spawn(
        &self,
        cmd: &[String],
        cwd: Option<&Path>,
        log: std::fs::File,
    ) -> std::io::Result<(u32, Option<Child>)> {
        let (program, args) = cmd
            .split_first()
            .ok_or_else(|| std::io::Error::other("пустая команда"))?;
        let mut c = bflink_sys::command(program);
        c.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log));
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        let child = c.spawn()?;
        Ok((child.id(), Some(child)))
    }
    fn alive(&self, pid: u32, images: &[&str]) -> bool {
        pid_alive(pid, images)
    }
    fn is_admin(&self) -> bool {
        is_admin()
    }
}

/// Прослойка для тестов: ничего не запускает и ничего в Windows не меняет, только
/// записывает команды в [`Fake::commands`] и помнит, что «запущено».
pub struct Fake {
    pub admin: bool,
    pub commands: Mutex<Vec<String>>,
    alive: Mutex<HashSet<u32>>,
    rules: Mutex<HashSet<String>>,
    scheme: Mutex<String>,
}

impl Fake {
    pub fn new(admin: bool) -> Self {
        Self {
            admin,
            commands: Mutex::default(),
            alive: Mutex::default(),
            rules: Mutex::default(),
            scheme: Mutex::new(POWER_PLANS[1].1.into()),
        }
    }
    /// Записанные команды, содержащие `part`.
    pub fn find(&self, part: &str) -> Vec<String> {
        let all = self.commands.lock().unwrap_or_else(|e| e.into_inner());
        all.iter().filter(|c| c.contains(part)).cloned().collect()
    }
}

impl Host for Fake {
    fn run(&self, argv: &[&str], _: Duration, _: Option<&Path>) -> (i32, String) {
        let line = argv.join(" ");
        self.commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(line.clone());
        let arg = |i: usize| argv.get(i).copied().unwrap_or("");
        let rule = |s: &str| s.strip_prefix("name=").unwrap_or(s).to_string();
        match (arg(0), arg(1)) {
            ("powercfg", "/getactivescheme") => {
                let guid = self.scheme.lock().unwrap().clone();
                let name = POWER_PLANS.iter().find(|p| p.1 == guid).map_or("?", |p| p.2);
                (0, format!("GUID схемы питания: {guid}  ({name})"))
            }
            ("powercfg", "/setactive") => {
                *self.scheme.lock().unwrap() = arg(2).into();
                (0, String::new())
            }
            ("netsh", "advfirewall") => {
                let mut rules = self.rules.lock().unwrap();
                match arg(3) {
                    "show" if rules.contains(&rule(arg(5))) => (0, format!("Rule Name: {}", rule(arg(5)))),
                    "show" => (1, "No rules match the specified criteria.".into()),
                    "add" => {
                        rules.insert(rule(arg(5)));
                        (0, "Ok.".into())
                    }
                    "delete" => (i32::from(!rules.remove(&rule(arg(5)))), String::new()),
                    _ => (0, String::new()),
                }
            }
            ("taskkill", _) => {
                if let Ok(pid) = arg(2).parse() {
                    self.alive.lock().unwrap().remove(&pid);
                }
                (0, String::new())
            }
            ("tasklist", _) => (0, "INFO: No tasks are running which match the specified criteria.".into()),
            ("cmd" | "powershell", _) if argv.len() > 3 => (0, format!("fake: {}", argv[argv.len() - 1])),
            _ => (1, String::new()),
        }
    }
    fn spawn(
        &self,
        cmd: &[String],
        _: Option<&Path>,
        _: std::fs::File,
    ) -> std::io::Result<(u32, Option<Child>)> {
        self.commands
            .lock()
            .unwrap()
            .push(format!("spawn {}", cmd.join(" ")));
        let mut alive = self.alive.lock().unwrap();
        let pid = 900_000 + alive.len() as u32;
        alive.insert(pid);
        Ok((pid, None))
    }
    fn alive(&self, pid: u32, _: &[&str]) -> bool {
        self.alive.lock().unwrap().contains(&pid)
    }
    fn is_admin(&self) -> bool {
        self.admin
    }
}

/// Запуск без окна; вывод — stdout, затем stderr, в кодировке консоли (OEM), как в Python.
/// Код −1 — не запустилось или не уложилось во время.
pub fn run(argv: &[&str], timeout: Duration, cwd: Option<&Path>) -> (i32, String) {
    let Some((program, args)) = argv.split_first() else {
        return (-1, "пустая команда".into());
    };
    let mut cmd = bflink_sys::command(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (-1, e.to_string()),
    };
    let mut out = child.stdout.take().expect("stdout piped");
    let mut err = child.stderr.take().expect("stderr piped");
    let t_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out.read_to_end(&mut b);
        b
    });
    let t_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = err.read_to_end(&mut b);
        b
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(_) => break None,
        }
    };
    let mut raw = t_out.join().unwrap_or_default();
    raw.extend(t_err.join().unwrap_or_default());
    match status {
        Some(s) => (s.code().unwrap_or(-1), decode_console(&raw)),
        None => (
            -1,
            format!(
                "Command '{}' timed out after {} seconds",
                argv.join(" "),
                timeout.as_secs()
            ),
        ),
    }
}

/// Вывод консольных программ Windows приходит в OEM-кодировке (cp866 у русской Windows).
#[cfg(windows)]
pub fn decode_console(raw: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{GetOEMCP, MultiByteToWideChar};
    if raw.is_empty() {
        return String::new();
    }
    if raw.is_ascii() {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let Ok(len) = i32::try_from(raw.len()) else {
        return String::from_utf8_lossy(raw).into_owned();
    };
    // SAFETY: первый вызов только считает длину; буфер второго вызова ровно этой длины.
    unsafe {
        let cp = GetOEMCP();
        let n = MultiByteToWideChar(cp, 0, raw.as_ptr(), len, std::ptr::null_mut(), 0);
        if n <= 0 {
            return String::from_utf8_lossy(raw).into_owned();
        }
        let mut w = vec![0u16; n as usize];
        let n = MultiByteToWideChar(cp, 0, raw.as_ptr(), len, w.as_mut_ptr(), n);
        String::from_utf16_lossy(&w[..n.max(0) as usize])
    }
}

#[cfg(not(windows))]
pub fn decode_console(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

#[cfg(windows)]
pub fn is_admin() -> bool {
    // SAFETY: функция без аргументов.
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

#[cfg(not(windows))]
pub fn is_admin() -> bool {
    false
}

/// Местное время `ГГГГ-ММ-ДД чч:мм:сс` для журналов.
#[cfg(windows)]
pub fn local_time() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: структура заполняется функцией целиком.
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

#[cfg(not(windows))]
pub fn local_time() -> String {
    format!("{:.0}", unix_now())
}

pub fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

// ------------------------------------------------------------------ питание

pub const POWER_PLANS: [(&str, &str, &str); 3] = [
    (
        "high",
        "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c",
        "Высокая производительность",
    ),
    (
        "balanced",
        "381b4222-f694-41f0-9685-ff5bb260df2e",
        "Сбалансированная",
    ),
    (
        "saver",
        "a1841308-3541-4fab-bc81-f71556f20b4a",
        "Экономия энергии",
    ),
];

/// Разбор `powercfg /getactivescheme`: GUID и имя в скобках после него.
pub fn parse_power_plan(out: &str) -> Option<(String, String)> {
    let b = out.as_bytes();
    let is_guid = |s: &[u8]| {
        s.len() == 36
            && s.iter().enumerate().all(|(i, c)| match i {
                8 | 13 | 18 | 23 => *c == b'-',
                _ => c.is_ascii_hexdigit(),
            })
    };
    for i in 0..b.len().saturating_sub(35) {
        if !is_guid(&b[i..i + 36]) {
            continue;
        }
        let guid = out[i..i + 36].to_ascii_lowercase();
        let rest = out[i + 36..].trim_start();
        let name = rest
            .strip_prefix('(')
            .and_then(|r| r.split_once(')'))
            .map(|(n, _)| n.to_string())?;
        return Some((guid, name));
    }
    None
}

pub fn power_plan(h: &dyn Host) -> Value {
    let (rc, out) = h.run(
        &["powercfg", "/getactivescheme"],
        Duration::from_secs(5),
        None,
    );
    match parse_power_plan(&out).filter(|_| rc == 0) {
        Some((guid, name)) => json!({"guid": guid, "name": name}),
        None => json!({"guid": "", "name": "неизвестно"}),
    }
}

pub fn set_power_plan(h: &dyn Host, key: &str) -> (bool, String) {
    let Some(&(_, guid, label)) = POWER_PLANS.iter().find(|p| p.0 == key) else {
        return (false, "неизвестная схема".into());
    };
    let t = Duration::from_secs(8);
    let (mut rc, mut out) = h.run(&["powercfg", "/setactive", guid], t, None);
    if rc != 0 && key == "high" {
        // на некоторых ноутбуках схемы «Высокая производительность» нет — создаём копию
        h.run(&["powercfg", "-duplicatescheme", guid, guid], t, None);
        (rc, out) = h.run(&["powercfg", "/setactive", guid], t, None);
    }
    if rc == 0 {
        (true, format!("Включена схема «{label}»."))
    } else {
        let msg = out.trim();
        (
            false,
            if msg.is_empty() {
                "не удалось".into()
            } else {
                msg.into()
            },
        )
    }
}

// ------------------------------------------------------------------ брандмауэр

pub fn firewall_rule_exists(h: &dyn Host, name: &str) -> bool {
    let rule = format!("name={name}");
    let (rc, out) = h.run(
        &["netsh", "advfirewall", "firewall", "show", "rule", &rule],
        Duration::from_secs(8),
        None,
    );
    rc == 0 && (out.contains("Rule Name") || out.contains("Имя правила"))
}

/// Входящее правило TCP на порт. Нужны права администратора.
pub fn firewall_open(h: &dyn Host, name: &str, port: u16, remote_ip: &str) -> (bool, String) {
    firewall_open_proto(h, name, "TCP", port, remote_ip)
}

/// Входящее правило на порт для протокола `TCP` или `UDP`. Нужны права администратора.
pub fn firewall_open_proto(
    h: &dyn Host,
    name: &str,
    proto: &str,
    port: u16,
    remote_ip: &str,
) -> (bool, String) {
    if !h.is_admin() {
        return (
            false,
            "Нужны права администратора: запустите программу «от имени администратора».".into(),
        );
    }
    let t = Duration::from_secs(10);
    let rule = format!("name={name}");
    h.run(
        &["netsh", "advfirewall", "firewall", "delete", "rule", &rule],
        t,
        None,
    );
    let localport = format!("localport={port}");
    let remote = if remote_ip.is_empty() {
        "remoteip=localsubnet".to_string()
    } else {
        format!("remoteip={remote_ip}")
    };
    let (rc, out) = h.run(
        &[
            "netsh",
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &rule,
            "dir=in",
            "action=allow",
            &format!("protocol={proto}"),
            &localport,
            "profile=any",
            &remote,
        ],
        t,
        None,
    );
    (
        rc == 0,
        if rc == 0 {
            "Правило добавлено.".into()
        } else {
            out.trim().into()
        },
    )
}

pub fn firewall_close(h: &dyn Host, name: &str) -> (bool, String) {
    if !h.is_admin() {
        return (false, "Нужны права администратора.".into());
    }
    let rule = format!("name={name}");
    let (rc, out) = h.run(
        &["netsh", "advfirewall", "firewall", "delete", "rule", &rule],
        Duration::from_secs(8),
        None,
    );
    (
        rc == 0,
        if rc == 0 {
            "Правило удалено.".into()
        } else {
            out.trim().into()
        },
    )
}

// ------------------------------------------------------------------ Wi-Fi

/// Разбор `netsh wlan show interfaces` (русская и английская Windows), как `_WIFI_KEYS`.
pub fn parse_wifi(out: &str) -> Map<String, Value> {
    let mut res = Map::new();
    let mut put = |k: &str, v: Value| {
        if !res.contains_key(k) {
            res.insert(k.into(), v);
        }
    };
    for line in out.lines() {
        let Some((label, value)) = line.split_once(':') else {
            continue;
        };
        let label_l = label.trim().to_lowercase();
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let num = |s: &str| -> String {
            s.chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
                .collect()
        };
        if label_l == "ssid" {
            put("ssid", json!(value));
        } else if label_l.contains("тип радио") || label_l.contains("radio type") {
            put("radio", json!(value));
        } else if label_l.contains("диапазон") || label_l == "band" {
            put("band", json!(value));
        } else if label_l.contains("канал") || label_l == "channel" {
            let d: String = value.chars().take_while(char::is_ascii_digit).collect();
            if !d.is_empty() {
                put("channel", json!(d));
            }
        } else if label_l.starts_with("скорость приема")
            || label_l.starts_with("скорость приёма")
            || label_l.starts_with("receive rate")
        {
            if let Ok(f) = num(value).replace(',', ".").parse::<f64>() {
                put("rx", json!(f));
            }
        } else if label_l.starts_with("скорость передачи") || label_l.starts_with("transmit rate")
        {
            if let Ok(f) = num(value).replace(',', ".").parse::<f64>() {
                put("tx", json!(f));
            }
        } else if label_l == "сигнал" || label_l == "signal" {
            let d: String = value.chars().take_while(char::is_ascii_digit).collect();
            if !d.is_empty() && value[d.len()..].trim_start().starts_with('%') {
                put("signal", json!(d));
            }
        }
    }
    res
}

pub fn wifi(h: &dyn Host) -> Value {
    let (rc, out) = h.run(
        &["netsh", "wlan", "show", "interfaces"],
        Duration::from_secs(6),
        None,
    );
    let looks_like_wifi = ["SSID", "Канал", "Channel"].iter().any(|k| out.contains(k));
    if rc != 0 || !looks_like_wifi {
        // Windows 11 отдаёт netsh wlan только с включённой геолокацией: берём скорость у адаптера
        return wifi_fallback(h);
    }
    Value::Object(parse_wifi(&out))
}

/// Скорость беспроводного адаптера через `Get-NetAdapter` (без SSID и канала), как в Python.
fn wifi_fallback(h: &dyn Host) -> Value {
    let ps = "Get-NetAdapter -Physical | Where-Object { $_.Status -eq 'Up' -and ($_.PhysicalMediaType -match \
              '802.11|Native 802.11' -or $_.Name -match 'Wi-?Fi|Wireless|WLAN') } | Select-Object -First 1 Name,\
              ReceiveLinkSpeed,TransmitLinkSpeed | ConvertTo-Json -Compress";
    let (rc, out) = h.run(
        &["powershell", "-NoProfile", "-Command", ps],
        Duration::from_secs(12),
        None,
    );
    parse_wifi_fallback(rc, &out)
}

pub fn parse_wifi_fallback(rc: i32, out: &str) -> Value {
    if rc != 0 || out.trim().is_empty() {
        return json!({});
    }
    let Ok(Value::Object(d)) = serde_json::from_str::<Value>(out.trim()) else {
        return json!({});
    };
    if d.is_empty() {
        return json!({});
    }
    let name = d.get("Name").and_then(Value::as_str).unwrap_or("Wi-Fi");
    let mut res = Map::new();
    res.insert("ssid".into(), json!(name));
    res.insert("note".into(), json!("по данным адаптера (без канала)"));
    for (k, src) in [("rx", "ReceiveLinkSpeed"), ("tx", "TransmitLinkSpeed")] {
        if let Some(bps) = d.get(src).and_then(Value::as_f64).filter(|v| *v != 0.0) {
            res.insert(k.into(), json!(bps / 1e6));
        }
    }
    Value::Object(res)
}

/// Имя компьютера, как `socket.gethostname()` (DNS-имя, с исходным регистром).
#[cfg(windows)]
pub fn hostname() -> String {
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNameDnsHostname, GetComputerNameExW,
    };
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    // SAFETY: буфер и его длина в символах соответствуют друг другу.
    let ok = unsafe { GetComputerNameExW(ComputerNameDnsHostname, buf.as_mut_ptr(), &mut len) };
    if ok == 0 {
        return std::env::var("COMPUTERNAME").unwrap_or_default();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

#[cfg(not(windows))]
pub fn hostname() -> String {
    std::env::var("HOSTNAME").unwrap_or_default()
}

// ------------------------------------------------------------------ процессы

/// Все процессы с данным именем exe (через `tasklist`, как в Python).
pub fn find_by_name(h: &dyn Host, image: &str) -> Vec<u32> {
    let filter = format!("IMAGENAME eq {image}");
    let (rc, out) = h.run(
        &["tasklist", "/FI", &filter, "/NH", "/FO", "CSV"],
        Duration::from_secs(8),
        None,
    );
    if rc != 0 {
        return Vec::new();
    }
    parse_tasklist(&out, image)
}

pub fn parse_tasklist(out: &str, image: &str) -> Vec<u32> {
    out.lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line
                .trim()
                .split("\",\"")
                .map(|p| p.trim_matches('"'))
                .collect();
            (parts.len() >= 2 && parts[0].eq_ignore_ascii_case(image))
                .then(|| parts[1].parse().ok())
                .flatten()
        })
        .collect()
}

pub fn command_line_of(h: &dyn Host, pid: u32) -> String {
    let script = format!("(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').CommandLine");
    let (rc, out) = h.run(
        &["powershell", "-NoProfile", "-Command", &script],
        Duration::from_secs(12),
        None,
    );
    if rc == 0 {
        out.trim().to_string()
    } else {
        String::new()
    }
}

pub fn exe_path_of(h: &dyn Host, pid: u32) -> String {
    let script = format!("(Get-Process -Id {pid}).Path");
    let (rc, out) = h.run(
        &["powershell", "-NoProfile", "-Command", &script],
        Duration::from_secs(12),
        None,
    );
    if rc != 0 {
        return String::new();
    }
    out.lines().next().unwrap_or("").trim().to_string()
}

/// Жив ли процесс с таким PID и одним из этих имён exe (защита от повторно выданного PID).
pub fn pid_alive(pid: u32, images: &[&str]) -> bool {
    pid != 0
        && images
            .iter()
            .any(|img| bflink_sys::process_running(pid, img))
}

// ------------------------------------------------------------------ сеть

/// Время TCP-соединения в мс, `None` — порт закрыт.
pub fn tcp_probe(host: &str, port: u16, timeout: Duration) -> Option<f64> {
    let addr: SocketAddr = (host, port).to_socket_addrs().ok()?.next()?;
    let t0 = Instant::now();
    TcpStream::connect_timeout(&addr, timeout).ok()?;
    Some(t0.elapsed().as_secs_f64() * 1000.0)
}

/// Адрес этого компьютера в сети, из которой достижим `peer`.
pub fn primary_ip(peer: &str) -> String {
    let peer: Ipv4Addr = peer.parse().unwrap_or(Ipv4Addr::new(192, 168, 0, 1));
    bflink_sys::primary_ip(peer)
        .map(|ip| ip.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_plan_ru_and_en() {
        let ru = "GUID схемы питания: 381b4222-f694-41f0-9685-ff5bb260df2e  (Сбалансированная)";
        assert_eq!(
            parse_power_plan(ru),
            Some((
                "381b4222-f694-41f0-9685-ff5bb260df2e".into(),
                "Сбалансированная".into()
            ))
        );
        let en = "Power Scheme GUID: 8C5E7FDA-E8BF-4A96-9A85-A6E23A8C635C  (High performance) *";
        assert_eq!(
            parse_power_plan(en).unwrap().0,
            "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c"
        );
        assert_eq!(parse_power_plan("ничего"), None);
    }

    #[test]
    fn wifi_ru() {
        let out = "    Имя                    : Беспроводная сеть\n\
                   \x20   Описание               : Intel(R) Wi-Fi 6 AX201 160MHz\n\
                   \x20   Состояние              : подключено\n\
                   \x20   SSID                   : Black Hole 5Gzh\n\
                   \x20   BSSID                  : aa:bb:cc:dd:ee:ff\n\
                   \x20   Тип радио              : 802.11ax\n\
                   \x20   Диапазон               : 5 ГГц\n\
                   \x20   Канал                  : 36\n\
                   \x20   Скорость приема (Мбит/с)  : 2402\n\
                   \x20   Скорость передачи (Мбит/с) : 1921,5\n\
                   \x20   Сигнал                 : 92% \n";
        let w = parse_wifi(out);
        assert_eq!(w["ssid"], "Black Hole 5Gzh");
        assert_eq!(w["radio"], "802.11ax");
        assert_eq!(w["band"], "5 ГГц");
        assert_eq!(w["channel"], "36");
        assert_eq!(w["rx"], 2402.0);
        assert_eq!(w["tx"], 1921.5);
        assert_eq!(w["signal"], "92");
    }

    #[test]
    fn wifi_en() {
        let out = "    SSID                   : home\n    Radio type             : 802.11ac\n\
                   \x20   Band                   : 5 GHz\n    Channel                : 149\n\
                   \x20   Receive rate (Mbps)    : 866.7\n    Transmit rate (Mbps)   : 780\n\
                   \x20   Signal                 : 80%\n";
        let w = parse_wifi(out);
        assert_eq!(w["channel"], "149");
        assert_eq!(w["rx"], 866.7);
        assert_eq!(w["signal"], "80");
    }

    #[test]
    fn wifi_fallback_from_get_netadapter() {
        let w = parse_wifi_fallback(
            0,
            r#"{"Name":"Wi-Fi","ReceiveLinkSpeed":2269000000,"TransmitLinkSpeed":1922000000}"#,
        );
        assert_eq!(w["ssid"], "Wi-Fi");
        assert_eq!(w["rx"], 2269.0);
        assert_eq!(w["tx"], 1922.0);
        assert_eq!(w["note"], "по данным адаптера (без канала)");
        assert_eq!(parse_wifi_fallback(0, ""), json!({}));
        assert_eq!(parse_wifi_fallback(1, "{}"), json!({}));
    }

    #[test]
    fn tasklist_csv() {
        let out = "\"ggml-rpc-server.exe\",\"4242\",\"Console\",\"1\",\"120 000 K\"\n\
                   INFO: No tasks are running which match the specified criteria.\n";
        assert_eq!(parse_tasklist(out, "ggml-rpc-server.exe"), vec![4242]);
        assert!(parse_tasklist(out, "rpc-server.exe").is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn run_captures_and_times_out() {
        let (rc, out) = run(
            &["cmd", "/d", "/c", "echo hi"],
            Duration::from_secs(10),
            None,
        );
        assert_eq!(rc, 0);
        assert_eq!(out.trim(), "hi");
        let (rc, out) = run(
            &["ping", "-n", "30", "127.0.0.1"],
            Duration::from_secs(1),
            None,
        );
        assert_eq!(rc, -1);
        assert!(out.contains("timed out"));
        let (rc, _) = run(
            &["нет-такой-программы-bflink"],
            Duration::from_secs(2),
            None,
        );
        assert_eq!(rc, -1);
    }
}
