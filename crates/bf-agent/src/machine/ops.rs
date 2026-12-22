//! Действия машины поверх канала bf-core. Перенесены из маршрутов агента BlackFox Link
//! (`routes.rs`): те же проверки и те же поля JSON в ответах; вместо HTTP-кодов — текст ошибки.
//!
//! Права проверяет узел (`node.rs`) по [`need`]: чтение — мониторинг, действия — «Владелец»
//! без вопросов или «Полный доступ» с подтверждением, командная строка — только «Владелец».

use std::io::Write;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};
use serde_json::{Map, Value, json};

use super::auth;
use super::config::{self, as_int, as_str, truthy};
use super::llama::{self, RPC_IMAGES};
use super::state::Agent;
use super::winops;
use crate::actions::{Reply, Request, ShellRun, receive};
use crate::wire::{BLOCK, Channel};

pub const FW_RULE: &str = "BlackFoxLink RPC";
/// Правила для порта самого узла (TCP — канал, UDP — поиск по коду).
pub const AGENT_FW_RULE_TCP: &str = "BlackFox Agent TCP";
pub const AGENT_FW_RULE_UDP: &str = "BlackFox Agent UDP";
const SHELL_MAX_OUT: usize = 64 * 1024;
pub const MAX_SPEED_BYTES: u64 = 2000 * 1024 * 1024;

/// Какое право нужно запросу машины.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Только чтение: хватает мониторинга.
    Read,
    /// Меняет машину: «Владелец» без вопросов, «Полный доступ» — с подтверждением.
    Act,
    /// Командная строка: только «Владелец».
    Owner,
}

/// `None` — запрос не относится к машине.
pub fn need(r: &Request) -> Option<Need> {
    Some(match r {
        Request::MachineStatus
        | Request::Devices
        | Request::RpcStatus
        | Request::RpcLog(_)
        | Request::GetConfig
        | Request::Models => Need::Read,
        Request::RpcStart(_)
        | Request::RpcStop
        | Request::Power(_)
        | Request::Firewall { .. }
        | Request::SetConfig(_)
        | Request::SpeedUp(_)
        | Request::SpeedDown(_) => Need::Act,
        Request::Shell(_) => Need::Owner,
        _ => return None,
    })
}

/// Опрос состояния раз в несколько секунд: в audit.log не пишется, как `Monitor`.
pub fn quiet(r: &Request) -> bool {
    matches!(r, Request::MachineStatus | Request::RpcStatus)
}

/// Явный список `allowed_clients` в `agent.json`: со списком — только он и loopback.
pub fn allowed(a: &Agent, ip: Ipv4Addr) -> Result<()> {
    let list = config::get_list(&a.cfg(), "allowed_clients");
    ensure!(
        auth::client_allowed(ip.into(), &list),
        "Адрес {ip} не допущен к агенту."
    );
    Ok(())
}

/// Параметры, которые терминал может менять, и их тип.
#[derive(Clone, Copy)]
enum Kind {
    Str,
    Int,
    Bool,
}

const CONFIG_KEYS: [(&str, Kind); 8] = [
    ("bin_dir", Kind::Str),
    ("rpc_bind", Kind::Str),
    ("rpc_port", Kind::Int),
    ("rpc_threads", Kind::Int),
    ("rpc_device", Kind::Str),
    ("rpc_cache", Kind::Bool),
    ("rpc_autostart", Kind::Bool),
    ("model_dir", Kind::Str),
];

fn kind_of(key: &str) -> Option<Kind> {
    CONFIG_KEYS.iter().find(|(k, _)| *k == key).map(|(_, t)| *t)
}

fn convert(kind: Kind, v: &Value) -> Result<Value> {
    Ok(match kind {
        Kind::Str => Value::String(as_str(v)),
        Kind::Int => json!(as_int(v).map_err(bad)?),
        Kind::Bool => Value::Bool(truthy(Some(v))),
    })
}

/// Ошибка в запросе: «Неверный запрос: …», как у агента BlackFox Link.
fn bad(msg: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("Неверный запрос: {msg}")
}

fn merge(mut a: Value, b: Value) -> Value {
    if let (Value::Object(a), Value::Object(b)) = (&mut a, b) {
        a.extend(b);
    }
    a
}

/// Выполнить запрос машины. Права уже проверены узлом; `check` — повторная проверка
/// права (его могут отозвать посреди долгой передачи).
pub fn execute(
    a: &Agent,
    c: &mut Channel,
    r: Request,
    peer: Ipv4Addr,
    check: impl Fn() -> Result<()>,
) -> Result<Reply> {
    allowed(a, peer)?;
    let v = match r {
        Request::MachineStatus => status(a, peer)?,
        Request::RpcStatus => rpc_state(a),
        Request::RpcStart(b) => rpc_start(a, &b)?,
        Request::RpcStop => rpc_stop(a),
        Request::Devices => devices(a),
        Request::RpcLog(lines) => json!({"text": a.rpc().tail(lines.clamp(1, 2000) as usize)}),
        Request::Power(plan) => power(a, &plan)?,
        Request::Firewall { open, port } => firewall(a, peer, open, port)?,
        Request::GetConfig => config_get(a),
        Request::SetConfig(b) => config_set(a, &b)?,
        Request::Models => models(a),
        Request::Shell(s) => shell(a, peer, &s)?,
        Request::SpeedUp(n) => {
            ensure!(n <= MAX_SPEED_BYTES, "Слишком много данных для теста.");
            c.put(&Reply::Ready)?;
            let t0 = Instant::now();
            let mut got = 0u64;
            receive(c, n, |b| Ok(got += b.len() as u64), &check)?;
            json!({"ok": true, "bytes": got, "seconds": t0.elapsed().as_secs_f64()})
        }
        Request::SpeedDown(n) => {
            ensure!(n <= MAX_SPEED_BYTES, "Слишком много данных для теста.");
            c.put(&Reply::Size(n))?;
            let zeros = vec![0u8; BLOCK];
            let mut left = n;
            while left > 0 {
                check()?;
                let k = left.min(BLOCK as u64) as usize;
                c.send(&zeros[..k])?;
                left -= k as u64;
            }
            c.send(&[])?;
            json!({"ok": true, "bytes": n})
        }
        _ => bail!("Нет такого действия."),
    };
    Ok(Reply::Json(v))
}

// ----------------------------------------------------------------- действия

fn status(a: &Agent, peer: Ipv4Addr) -> Result<Value> {
    let h = &*a.host;
    let mut out = serde_json::to_value(a.snapshot())?;
    let bin_dir = a.bin_dir();
    let md = {
        let cfg = a.cfg();
        [
            config::get_str(&cfg, "model_dir"),
            config::get_str(&cfg, "bin_dir"),
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| "C:\\".into())
    };
    let admin = h.is_admin();
    let extra = json!({
        "host": winops::hostname(),
        "power": winops::power_plan(h),
        "wifi": winops::wifi(h),
        "admin": admin,
        "ts": winops::unix_now(),
        "rpc": rpc_state(a),
        "firewall_rule": winops::firewall_rule_exists(h, FW_RULE),
        "agent": {
            "shell_enabled": a.shell_enabled(),
            "version": crate::VERSION,
            "uptime": a.started.elapsed().as_secs_f64(),
            "admin": admin,
            "bin_dir": bin_dir,
            "rpc_exe": llama::rpc_exe(&bin_dir).is_some(),
            "ip": winops::primary_ip(&peer.to_string()),
            "impl": "bf-agent",
        },
        "disk_free_gb": bflink_sys::disk_free_gb(Path::new(&md)),
    });
    out = merge(out, extra);
    Ok(out)
}

pub fn rpc_state(a: &Agent) -> Value {
    let h = &*a.host;
    let (port, bind) = {
        let cfg = a.cfg();
        (
            config::get_int(&cfg, "rpc_port", 50052),
            config::get_str(&cfg, "rpc_bind"),
        )
    };
    let (running, pid, uptime, cmd) = {
        let mut rpc = a.rpc();
        let pid = rpc.pid();
        let uptime = rpc.uptime();
        let cmd = if rpc.cmd.is_empty() {
            String::new()
        } else {
            llama::cmd_to_text(&rpc.cmd)
        };
        (pid != 0, pid, uptime, cmd)
    };
    // rpc-server может слушать не loopback, а конкретный адрес (-H 192.168.1.84): пробуем все
    let port_open = u16::try_from(port).is_ok_and(|p| {
        [
            "127.0.0.1".to_string(),
            bind,
            winops::primary_ip("192.168.0.1"),
        ]
        .iter()
        .filter(|a| !a.is_empty() && *a != "0.0.0.0")
        .any(|a| winops::tcp_probe(a, p, Duration::from_millis(400)).is_some())
    });
    let external: Vec<u32> = RPC_IMAGES
        .iter()
        .flat_map(|img| winops::find_by_name(h, img))
        .filter(|p| *p != pid)
        .collect();
    let external_cmd = external
        .first()
        .map(|p| winops::command_line_of(h, *p))
        .unwrap_or_default();
    json!({
        "running": running, "pid": pid, "uptime": uptime, "port": port, "port_open": port_open,
        "cmd": cmd, "external": external, "external_cmd": external_cmd,
    })
}

fn devices(a: &Agent) -> Value {
    let bd = a.bin_dir();
    let exe = llama::server_exe(&bd);
    if !exe.is_file() {
        return json!({
            "devices": [], "note": "llama-server.exe не найден — устройства не определить.",
        });
    }
    let exe = exe.to_string_lossy().into_owned();
    let (_, out) = a
        .host
        .run(&[&exe, "--list-devices"], Duration::from_secs(40), None);
    let raw: String = {
        let n = out.chars().count();
        out.chars().skip(n.saturating_sub(2000)).collect()
    };
    json!({"devices": llama::parse_devices(&out), "raw": raw})
}

fn rpc_start(a: &Agent, b: &Map<String, Value>) -> Result<Value> {
    {
        let _op = a.op();
        {
            let mut cfg = a.cfg();
            for k in [
                "rpc_bind",
                "rpc_port",
                "rpc_threads",
                "rpc_device",
                "rpc_cache",
            ] {
                if let Some(v) = b.get(k) {
                    let kind = kind_of(k).expect("известный ключ");
                    cfg.insert(k.into(), convert(kind, v)?);
                }
            }
        }
        a.save()?;
        if a.rpc().running() {
            return Ok(merge(
                json!({"ok": true, "note": "Уже запущен."}),
                rpc_state(a),
            ));
        }
        let ext: Vec<u32> = RPC_IMAGES
            .iter()
            .flat_map(|i| winops::find_by_name(&*a.host, i))
            .collect();
        if let Some(pid) = ext.first() {
            bail!(
                "rpc-server уже запущен не агентом (PID {pid}). Остановите его или используйте как есть."
            );
        }
        let (bind, port, threads, device, cache) = {
            let cfg = a.cfg();
            (
                config::get_str(&cfg, "rpc_bind"),
                config::get_int(&cfg, "rpc_port", 50052),
                config::get_int(&cfg, "rpc_threads", 6),
                config::get_str(&cfg, "rpc_device"),
                truthy(cfg.get("rpc_cache")),
            )
        };
        let port = match u16::try_from(port) {
            Ok(p) if p != 0 => p,
            _ => return Err(bad(format!("порт RPC {port} вне 1–65535"))),
        };
        let threads = u32::try_from(threads.max(1)).unwrap_or(1);
        ensure!(
            bflink_sys::port_free("0.0.0.0", port),
            "Порт {port} занят другой программой."
        );
        let bin_dir = a.bin_dir();
        let cmd = llama::build_rpc_cmd(&bin_dir, &bind, port, threads, &device, cache).map_err(
            |e| anyhow::anyhow!("{e}. Укажите папку со сборкой llama.cpp в настройках машины."),
        )?;
        let cwd = Path::new(&bin_dir);
        a.rpc().start(&cmd, cwd.is_dir().then_some(cwd))?;
        a.rpc_wanted.store(true, Ordering::SeqCst);
    }
    std::thread::sleep(Duration::from_millis(1200));
    Ok(merge(json!({"ok": true}), rpc_state(a)))
}

/// Сторож автозапуска: при `rpc_autostart` в agent.json поднимает rpc-server, если он
/// не работает, не был остановлен вручную и его не запустил кто-то другой. Вызывается
/// фоновым узлом при старте и затем раз в минуту. `None` — делать было нечего.
pub fn keep_rpc(a: &Agent) -> Option<Result<String>> {
    if !truthy(a.cfg().get("rpc_autostart")) || !a.rpc_wanted.load(Ordering::SeqCst) {
        return None;
    }
    if a.rpc().running() {
        return None;
    }
    let external = RPC_IMAGES
        .iter()
        .any(|i| !winops::find_by_name(&*a.host, i).is_empty());
    if external {
        return None;
    }
    Some(
        rpc_start(a, &Map::new())
            .map(|v| format!("rpc-server запущен автоматически (PID {})", v["pid"])),
    )
}

fn rpc_stop(a: &Agent) -> Value {
    // остановили вручную: сторож автозапуска больше не поднимает rpc-server
    a.rpc_wanted.store(false, Ordering::SeqCst);
    let ok = {
        let _op = a.op();
        a.rpc().stop()
    };
    merge(json!({"ok": ok}), rpc_state(a))
}

fn power(a: &Agent, plan: &str) -> Result<Value> {
    let (ok, msg) = winops::set_power_plan(&*a.host, plan);
    ensure!(ok, "{msg}");
    Ok(json!({"ok": ok, "message": msg, "power": winops::power_plan(&*a.host)}))
}

/// Правило открывается только для адреса того, кто просит: другой адрес указать нельзя.
fn firewall(a: &Agent, peer: Ipv4Addr, open: bool, port: Option<u16>) -> Result<Value> {
    let h = &*a.host;
    let port = match port {
        Some(p) => i64::from(p),
        None => config::get_int(&a.cfg(), "rpc_port", 50052),
    };
    let port = match u16::try_from(port) {
        Ok(p) if p != 0 => p,
        _ => return Err(bad(format!("порт {port} вне 1–65535"))),
    };
    let (ok, msg) = if open {
        winops::firewall_open(h, FW_RULE, port, &peer.to_string())
    } else {
        winops::firewall_close(h, FW_RULE)
    };
    ensure!(ok, "{msg}");
    Ok(json!({"ok": ok, "message": msg, "rule": winops::firewall_rule_exists(h, FW_RULE)}))
}

fn config_get(a: &Agent) -> Value {
    let cfg = a.cfg().clone();
    let shown: Map<String, Value> = CONFIG_KEYS
        .iter()
        .map(|(k, _)| (k.to_string(), cfg.get(*k).cloned().unwrap_or(Value::Null)))
        .collect();
    let bin_dirs = llama::find_bin_dirs(&[config::get_str(&cfg, "bin_dir")]);
    json!({"config": shown, "bin_dirs": bin_dirs})
}

fn config_set(a: &Agent, b: &Map<String, Value>) -> Result<Value> {
    let mut changed = Map::new();
    for (k, v) in b {
        let Some(kind) = kind_of(k) else {
            return Err(bad(format!("параметр «{k}» менять нельзя")));
        };
        let val = convert(kind, v)?;
        if k == "rpc_port" && !(1024..=65535).contains(&val.as_i64().unwrap_or(0)) {
            return Err(bad("порт RPC: 1024–65535"));
        }
        if k == "rpc_threads" && !(1..=256).contains(&val.as_i64().unwrap_or(0)) {
            return Err(bad("потоков: 1–256"));
        }
        if k == "bin_dir" || k == "model_dir" {
            let s = val.as_str().unwrap_or("");
            if !s.is_empty() && !Path::new(s).is_dir() {
                return Err(bad(format!("папка не найдена: {s}")));
            }
        }
        changed.insert(k.clone(), val);
    }
    {
        let _op = a.op();
        a.cfg().extend(changed.clone());
        a.save()?;
    }
    let keys: Vec<&String> = changed.keys().collect();
    Ok(json!({"ok": true, "changed": keys}))
}

fn models(a: &Agent) -> Value {
    let md = config::get_str(&a.cfg(), "model_dir");
    let mut files = Vec::new();
    if !md.is_empty() {
        for m in bflink_gguf::scan_models(std::slice::from_ref(&md))
            .into_iter()
            .take(200)
        {
            if let Ok(meta) = std::fs::metadata(&m.path) {
                let gb = (meta.len() as f64 / (1u64 << 30) as f64 * 100.0).round() / 100.0;
                files.push(json!({"path": m.path.to_string_lossy(), "gb": gb}));
            }
        }
    }
    json!({"model_dir": md, "files": files})
}

fn shell(a: &Agent, peer: Ipv4Addr, s: &ShellRun) -> Result<Value> {
    ensure!(
        a.shell_enabled(),
        "Удалённая командная строка выключена на машине. Чтобы включить, запустите на самой машине enable_shell.bat (bf-agent --shell on)."
    );
    let cmd = s.cmd.trim();
    if cmd.is_empty() {
        return Err(bad("пустая команда"));
    }
    if cmd.chars().count() > 8000 {
        return Err(bad("команда длиннее 8000 знаков"));
    }
    let kind = if s.shell.is_empty() {
        "powershell"
    } else {
        s.shell.as_str()
    };
    if kind != "powershell" && kind != "cmd" {
        return Err(bad("shell: powershell | cmd"));
    }
    let timeout = u64::from(s.timeout.clamp(1, 300));
    let cwd = (!s.cwd.is_empty()).then_some(s.cwd.as_str());
    if let Some(d) = cwd
        && !Path::new(d).is_dir()
    {
        return Err(bad(format!("папка не найдена: {d}")));
    }
    let argv: Vec<&str> = if kind == "powershell" {
        vec![
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            cmd,
        ]
    } else {
        vec!["cmd", "/d", "/c", cmd]
    };
    let Ok(_guard) = a.shell.try_lock() else {
        bail!("Другая команда ещё выполняется.");
    };
    let t0 = Instant::now();
    let (rc, out) = a
        .host
        .run(&argv, Duration::from_secs(timeout), cwd.map(Path::new));
    let dt = t0.elapsed().as_secs_f64();
    let short: String = cmd.chars().take(300).collect();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(a.home.join("shell.log"))
    {
        let _ = writeln!(
            f,
            "{}  {peer}  {kind}  rc={rc}  {short:?}",
            winops::local_time(),
        );
    }
    let n = out.chars().count();
    let truncated = n > SHELL_MAX_OUT;
    let tail: String = out.chars().skip(n.saturating_sub(SHELL_MAX_OUT)).collect();
    Ok(json!({
        "rc": rc, "out": tail, "truncated": truncated, "seconds": (dt * 100.0).round() / 100.0,
    }))
}
