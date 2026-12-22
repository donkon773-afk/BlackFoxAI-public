//! bf-agent — узел BlackFox на машине, без окна.
//!
//! Профиль тот же, что у окна OnePC: `profiles\<имя>` рядом с EXE (код устройства,
//! разрешения, адрес и порт; `agent.json` — настройки действий машины). Без окна
//! подтверждать некому, поэтому фоновый узел принимает только тех, кому разрешение уже
//! выдано, а новые запросы отклоняет с записью в audit.log. Разрешения выдаются в окне
//! OnePC или в консоли: `bf-agent --pair`.
use anyhow::{Context, Result, bail, ensure};
use bf_agent::{
    autostart,
    machine::{config, ops, winops},
    metrics::interfaces,
    node::{Access, Confirm, Node, admin},
    pair,
    store::State,
    wire::{Addr, code},
};
use std::{
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    thread,
    time::Duration,
};

const HELP: &str = "bf-agent — узел BlackFox на машине, без окна

  bf-agent [--profile <имя>] [--bind <IPv4>] [--port <порт>]   работать в фоне
  bf-agent --pair [--profile <имя>] [--bind …] [--port …]      сопряжение в консоли
  bf-agent --autostart on|off [--profile <имя>]                автозапуск при входе
  bf-agent --shell on|off [--profile <имя>]                    удалённая командная строка
  bf-agent --hub [параметры узла хаба] [--profile …]           узел BlackFox и узел хаба
  bf-agent --hub-only [параметры узла хаба]                    только узел хаба (вместо node_agent.py)
  bf-agent --hub-enroll [--hub-dir <папка>]  < параметры.json  зачислить узел хаба по коду

  --hidden   без окна консоли (автозапуск узла хаба: HKCU Run, «bf-agent.exe --hub-only --hidden»)

  --profile  профиль в profiles\\<имя> рядом с EXE, по умолчанию default
  --bind     свой IPv4: 127.0.0.1 или частный адрес этого ПК; по умолчанию
             адрес из профиля, иначе первая локальная сеть (192.168.*, 10.*, 172.16–31.*)
  --port     TCP и UDP, по умолчанию из профиля (45321)

Сопряжение: --pair печатает код этой машины и ждёт запрос (BlackFox Link: «Машины» →
«Сопряжение»; окно OnePC). Покажет код того, кто просит, — сверьте его — и спросит право:
мониторинг, полный доступ или владелец. Полный доступ и владелец — только при запуске от
имени администратора. Если узел уже работает из автозапуска, на время сопряжения он
останавливается и потом запускается снова.

Узел хаба — то же, что node_agent.py: хаб BlackFox (порт 8765) управляет машиной по
подписи кластера. Параметры:
  --hub-port <порт>    порт узла хаба, по умолчанию 8766
  --hub-dir <папка>    папка агента: личность creds.v2.json, контур shield\\, halt.<порт>.json,
                       agent.json (ограничения владельца), actions.log, keep_awake.json; по
                       умолчанию папка bf-agent.exe. Укажите папку node_agent.py — и машина
                       перейдёт на bf-agent без повторного зачисления
  --hub-bind <IP>      по умолчанию 0.0.0.0
  --secret <секрет>    общий секрет кластера (или BLACKFOX_SECRET); --token — прежний токен
  --allow <сети>       дополнительные сети через запятую (CIDR)
  --shield <папка>     папка с shield\\ (сертификаты контура); --shield-port <порт> — отдельный
                       порт контура, --mux — один порт на контур и открытый HTTP
  --creds-file <файл>  файл личности узла (или BLACKFOX_CREDS_FILE)
  --telemetry none     без фоновой телеметрии
Действия хаба, их итог и отказы по ограничениям пишутся в actions.log папки агента и в
audit.log профиля.

Без окна узел принимает только ПК с уже выданным разрешением: «владелец» — всё; «полный
доступ» — чтение и то, что окно делает без вопроса; действия, которые окно подтверждает
вопросом, и новые сопряжения отклоняются и записываются в audit.log. LAN требует запуска
администратором. Командная строка (--shell on) — только владельцу, каждая команда — в shell.log.";

#[derive(Debug, PartialEq, Clone, Copy)]
enum Mode {
    Run,
    Pair,
    Autostart(bool),
    Shell(bool),
    HubEnroll,
}

/// Узел хаба (протокол node_agent.py), см. `bf_agent::hubnode`.
#[derive(Debug, PartialEq, Default)]
struct HubOpts {
    on: bool,
    only: bool,
    port: Option<u16>,
    dir: Option<PathBuf>,
    bind: Option<IpAddr>,
    secret: Option<String>,
    token: Option<String>,
    allow: Option<String>,
    shield: Option<PathBuf>,
    shield_port: Option<u16>,
    mux: bool,
    creds_file: Option<PathBuf>,
    no_telemetry: bool,
    /// Задано что-то, кроме --hub-dir (для --hub-enroll — лишнее).
    extra: bool,
}

#[derive(Debug, PartialEq)]
struct Options {
    profile: String,
    bind: Option<Ipv4Addr>,
    port: Option<u16>,
    mode: Mode,
    hub: HubOpts,
    /// Отпустить окно консоли при запуске (автозапуск без окна).
    hidden: bool,
}
fn on_off(a: &str, v: &str) -> Result<bool> {
    match v {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => bail!("{a}: on или off"),
    }
}
impl Options {
    /// None — показать справку.
    fn parse(args: &[String]) -> Result<Option<Self>> {
        let mut o = Options {
            profile: "default".into(),
            bind: None,
            port: None,
            mode: Mode::Run,
            hub: HubOpts::default(),
            hidden: false,
        };
        let mut modes = 0;
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let mut value = || it.next().with_context(|| format!("{a}: нужно значение"));
            match a.as_str() {
                "--profile" => o.profile = value()?.clone(),
                "--bind" => o.bind = Some(value()?.parse().context("--bind: нужен IPv4")?),
                "--port" => o.port = Some(value()?.parse().context("--port: число 0–65535")?),
                "--pair" => {
                    o.mode = Mode::Pair;
                    modes += 1;
                }
                "--autostart" => {
                    o.mode = Mode::Autostart(on_off(a, value()?)?);
                    modes += 1;
                }
                "--shell" => {
                    o.mode = Mode::Shell(on_off(a, value()?)?);
                    modes += 1;
                }
                "--hub-enroll" => {
                    o.mode = Mode::HubEnroll;
                    modes += 1;
                }
                "--hidden" => o.hidden = true,
                "--hub" => o.hub.on = true,
                "--hub-only" => {
                    o.hub.on = true;
                    o.hub.only = true;
                }
                "--hub-dir" => o.hub.dir = Some(PathBuf::from(value()?)),
                k @ ("--hub-port" | "--hub-bind" | "--secret" | "--token" | "--allow" | "--shield"
                | "--shield-port" | "--mux" | "--creds-file" | "--telemetry") => {
                    o.hub.extra = true;
                    let h = &mut o.hub;
                    match k {
                        "--hub-port" => h.port = Some(value()?.parse().context("--hub-port: число 1–65535")?),
                        "--hub-bind" => h.bind = Some(value()?.parse().context("--hub-bind: нужен IP")?),
                        "--secret" => h.secret = Some(value()?.clone()),
                        "--token" => h.token = Some(value()?.clone()),
                        "--allow" => h.allow = Some(value()?.clone()),
                        "--shield" => h.shield = Some(PathBuf::from(value()?)),
                        "--shield-port" => {
                            h.shield_port = Some(value()?.parse().context("--shield-port: число 1–65535")?)
                        }
                        "--mux" => h.mux = true,
                        "--creds-file" => h.creds_file = Some(PathBuf::from(value()?)),
                        _ => {
                            ensure!(value()? == "none", "--telemetry: только none");
                            h.no_telemetry = true;
                        }
                    }
                }
                "-h" | "--help" => return Ok(None),
                _ => bail!("Неизвестный аргумент {a} · см. --help"),
            }
        }
        ensure!(modes <= 1, "--pair, --autostart, --shell и --hub-enroll — по одному");
        ensure!(!o.hidden || o.mode == Mode::Run, "--hidden — только для работы в фоне");
        ensure!(
            o.hub.on || !(o.hub.extra || (o.hub.dir.is_some() && o.mode != Mode::HubEnroll)),
            "параметры узла хаба — только вместе с --hub или --hub-only"
        );
        ensure!(
            !o.hub.on || o.mode == Mode::Run,
            "--hub — только для работы в фоне, не с --pair, --autostart, --shell, --hub-enroll"
        );
        ensure!(o.mode != Mode::HubEnroll || !o.hub.extra, "--hub-enroll: из параметров — только --hub-dir");
        ensure!(o.hub.port != Some(0) && o.hub.shield_port != Some(0), "порт узла хаба — 1–65535");
        ensure!(
            !o.profile.is_empty()
                && o.profile
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "Профиль: латиница, цифры, - или _"
        );
        Ok(Some(o))
    }
}
/// Адрес из аргументов, затем из профиля, затем первая локальная сеть, как у окна
/// OnePC при автозапуске. None — подходящей сети ещё нет.
fn pick(o: &Options, saved: &State) -> Option<Ipv4Addr> {
    let list = interfaces();
    if let Some(ip) = o.bind.or(saved.bind) {
        return list.iter().any(|x| x.0 == ip).then_some(ip);
    }
    let rank = |ip: Ipv4Addr| match ip.octets() {
        [192, 168, ..] => 0,
        [10, ..] => 1,
        _ => 2,
    };
    list.into_iter()
        .skip(1)
        .map(|x| x.0)
        .min_by_key(|&ip| rank(ip))
}
fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // скрытый режим: рабочий процесс инструмента хаба, запрос из stdin, ответ в stdout
    if args.first().map(String::as_str) == Some(bf_toolbox::FLAG) {
        std::process::exit(bf_toolbox::worker_main());
    }
    let Some(o) = Options::parse(&args)? else {
        println!("{HELP}");
        return Ok(());
    };
    if o.hidden {
        drop_console();
    }
    let dir: PathBuf = std::env::current_exe()?
        .with_file_name("profiles")
        .join(&o.profile);
    match o.mode {
        Mode::Run => run(&o, &dir),
        Mode::Pair => pair_mode(&o, &dir),
        Mode::Autostart(on) => {
            if on {
                autostart::enable_agent(&o.profile)?;
                println!(
                    "Автозапуск включён: задача «{}» запускает bf-agent при входе в Windows.",
                    autostart::agent_task_name(&o.profile)
                );
            } else {
                autostart::disable_agent(&o.profile)?;
                println!("Автозапуск выключен.");
            }
            Ok(())
        }
        Mode::Shell(on) => set_shell(&dir, on),
        Mode::HubEnroll => hub_enroll(&o),
    }
}

/// Закрыть консоль, которую Windows открыла для автозапуска, и увести вывод в NUL.
/// Дескрипторы закрытой консоли остаются недействительными, и первый же println!/eprintln!
/// завершал бы процесс паникой (код 101) — например, пока агент ждёт сеть.
fn drop_console() {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{FreeConsole, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
    // SAFETY: вызов без аргументов, до запуска потоков
    unsafe { FreeConsole() };
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // Без NUL — пустой дескриптор: std считает такой вывод отсутствующим, а не ошибкой.
        let h = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("NUL")
            .map_or(std::ptr::null_mut(), IntoRawHandle::into_raw_handle);
        // SAFETY: дескриптор намеренно не закрывается — он нужен до конца процесса
        unsafe { SetStdHandle(id, h) };
    }
}

/// Папка агента узла хаба: `--hub-dir` или папка bf-agent.exe (у Python — папка node_agent.py).
fn hub_dir(o: &Options) -> Result<PathBuf> {
    match &o.hub.dir {
        Some(d) => Ok(d.clone()),
        None => Ok(std::env::current_exe()?
            .parent()
            .context("папка bf-agent.exe")?
            .to_path_buf()),
    }
}

/// `node_agent.py enroll`: параметры — одной строкой JSON в stdin (PowerShell может приписать BOM).
fn hub_enroll(o: &Options) -> Result<()> {
    let dir = hub_dir(o)?;
    let mut raw = Vec::new();
    std::io::stdin().read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let text = text.trim_start_matches('\u{feff}').trim();
    let params: serde_json::Value = if text.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(text).context("BlackFox: параметры зачисления не разобраны")?
    };
    ensure!(params.is_object(), "BlackFox: параметры зачисления не разобраны (ожидается объект JSON)");
    match bf_agent::hubnode::enroll::enroll_cli(&params, &dir) {
        Ok(res) => {
            // на экран — только имя узла, ключей нет
            println!("Готово: узел {} подключён к BlackFox.", res["node_id"].as_str().unwrap_or(""));
            println!("Запуск: bf-agent --hub{}", o.hub.dir.as_ref().map(|d| format!(" --hub-dir \"{}\"", d.display())).unwrap_or_default());
            Ok(())
        }
        Err(e) => {
            let hint = match e.code.as_str() {
                "mitm_suspected" => "Подключение небезопасно (mitm_suspected). Сообщите владельцу.",
                "not_found" => "Код недействителен, попросите новый.",
                "pair_self_blocked" => "На машине хаба агент не ставится.",
                "locked" => "Слишком много попыток — подождите и повторите.",
                _ => "",
            };
            eprintln!(
                "BlackFox: зачисление не выполнено [{}]: {}",
                e.code,
                if hint.is_empty() { e.message.as_str() } else { hint }
            );
            std::process::exit(if e.code == "mitm_suspected" { 3 } else { 1 });
        }
    }
}

/// Журнал профиля до запуска узла и для узла хаба: пока узел BlackFox не запущен (ждёт сеть) или его нет (--hub-only) —
/// прямо в audit.log профиля, тем же форматом «секунды сообщение».
type AuditSink = Arc<OnceLock<Arc<Node>>>;

fn hub_audit(profile: &Path, sink: AuditSink) -> Box<dyn Fn(&str) + Send + Sync> {
    let path = profile.join("audit.log");
    Box::new(move |msg: &str| {
        if let Some(n) = sink.get() {
            let _ = n.audit(msg);
            return;
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{ts} {}", msg.replace(['\r', '\n'], " "));
        }
    })
}

/// Запустить узел хаба. Порт может быть ещё занят прежней копией (перезапуск после зачисления) — ждём.
fn start_hub(o: &Options, profile: &Path, sink: AuditSink) -> Result<Arc<bf_agent::hubnode::HubNode>> {
    use bf_agent::hubnode::{Config, HubNode, RealNodeHost, guard};
    let dir = hub_dir(o)?;
    let h = &o.hub;
    let mut cfg = Config::from_env(&dir);
    if let Some(s) = &h.secret {
        cfg.secret = s.clone();
        cfg.secret_from_env = false;
    }
    // H8: shell и llama-server секрет не наследуют
    // SAFETY: вызывается до запуска потоков узлов, окружение больше никто не читает одновременно
    unsafe { std::env::remove_var("BLACKFOX_SECRET") };
    cfg.token = h.token.clone().unwrap_or_default();
    let allow: Vec<String> = h.allow.as_deref().unwrap_or("").split(',').filter(|c| !c.trim().is_empty()).map(String::from).collect();
    cfg.allow = guard::parse_cidrs(&allow);
    cfg.bind = h.bind.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    cfg.port = h.port.unwrap_or(8766);
    if h.creds_file.is_some() {
        cfg.creds_file = h.creds_file.clone();
    }
    cfg.shield_dir = h.shield.clone();
    cfg.shield_port = h.shield_port;
    cfg.mux = h.mux;
    if h.no_telemetry {
        cfg.telemetry = false;
    }
    let mut last = String::new();
    for _ in 0..12 {
        match HubNode::start_with(cfg.clone(), Arc::new(RealNodeHost::default()), Some(hub_audit(profile, sink.clone()))) {
            Ok(n) => return Ok(n),
            Err(e) if port_busy(&e) => {
                let e = format!("{e:#}");
                if e != last {
                    eprintln!("{e} — жду, пока порт освободится");
                    last = e;
                }
                thread::sleep(Duration::from_secs(5));
            }
            Err(e) => return Err(e),
        }
    }
    bail!("порт узла хаба {} занят", cfg.port)
}

fn print_hub(n: &bf_agent::hubnode::HubNode) {
    let mode = if let Some(c) = n.creds() {
        format!(
            "подпись ключом узла v2 ({}){}",
            c.node_id,
            if n.secret().is_empty() { "" } else { " и общим секретом" }
        )
    } else if !n.secret().is_empty() {
        "подпись HMAC общим секретом".into()
    } else if n.insecure_test() {
        "ТЕСТОВЫЙ режим без секрета (только loopback)".into()
    } else {
        "секрета нет — исполнение выключено, доступно только чтение".into()
    };
    println!(
        "Узел хаба v{} на {} · папка {} · {}",
        bf_agent::hubnode::VERSION,
        n.addr,
        n.cfg.dir.display(),
        mode
    );
    if let Some(s) = *n.shield_addr.lock().unwrap() {
        println!("Контур: mTLS на {s}");
    } else if n.mux() {
        println!("Контур: один порт — TLS контура и открытый HTTP");
    }
}
/// Порт узла в брандмауэре для локальной подсети (TCP — канал, UDP — поиск по коду),
/// как делал агент BlackFox Link при запуске. Только с правами администратора.
fn open_firewall(node: &Node) {
    let h = &*node.machine.host;
    let port = node.id.addr.port();
    if node.id.addr.ip().is_loopback() {
        return;
    }
    if !h.is_admin() {
        println!("Подсказка: без прав администратора порт в брандмауэре не открыть.");
        return;
    }
    for (rule, proto) in [
        (ops::AGENT_FW_RULE_TCP, "TCP"),
        (ops::AGENT_FW_RULE_UDP, "UDP"),
    ] {
        if winops::firewall_rule_exists(h, rule) {
            continue;
        }
        let (ok, msg) = winops::firewall_open_proto(h, rule, proto, port, "localsubnet");
        if ok {
            println!("Брандмауэр: {proto} {port} открыт для локальной сети.");
        } else {
            println!("Брандмауэр: {proto} {port} не открыт: {msg}");
        }
    }
}
fn run(o: &Options, dir: &Path) -> Result<()> {
    let sink: AuditSink = Arc::default();
    let hub = if o.hub.on {
        let n = start_hub(o, dir, sink.clone())?;
        print_hub(&n);
        Some(n)
    } else {
        None
    };
    if o.hub.only {
        while hub.as_ref().is_some_and(|n| !n.stopped()) {
            thread::sleep(Duration::from_secs(1));
        }
        return Ok(());
    }
    let saved = State::load(dir)?;
    let port = o.port.unwrap_or(saved.port);
    // После загрузки сеть поднимается не сразу: ждём, как окно OnePC при автозапуске.
    // Причина — и в журнал профиля: у скрытого агента консоли нет.
    let audit = hub_audit(dir, sink.clone());
    let mut last = String::new();
    let node = loop {
        let result = match pick(o, &saved) {
            Some(ip) => Node::start_with(Addr::new(ip, port), dir, Confirm::Deny),
            None => Err(anyhow::anyhow!("Ожидание локальной сети…")),
        };
        match result {
            Ok(n) => break n,
            Err(e) => {
                let e = format!("{e:#}");
                if e != last {
                    eprintln!("{e}");
                    audit(&format!("Ожидание запуска: {e}"));
                    last = e;
                }
                thread::sleep(Duration::from_secs(5));
            }
        }
    };
    let _ = sink.set(node.clone());
    remember_address(&node)?;
    open_firewall(&node);
    // rpc_autostart: сторож поднимает rpc-server после загрузки и после сбоя
    {
        let node = node.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(15));
            let mut last = String::new();
            loop {
                if let Some(r) = bf_agent::machine::ops::keep_rpc(&node.machine) {
                    let msg = r.unwrap_or_else(|e| format!("автозапуск rpc-server: {e:#}"));
                    if msg != last {
                        println!("{msg}");
                        last = msg;
                    }
                }
                thread::sleep(Duration::from_secs(60));
            }
        });
    }
    let count = |a: Access| {
        let g = node.grants.lock().unwrap();
        g.values().filter(|g| g.0 == a).count()
    };
    println!(
        "Узел без окна {} · профиль {} · код {}",
        node.id.addr,
        dir.display(),
        code(&node.id.key())
    );
    println!(
        "Разрешения: владелец {}, полный доступ {}, мониторинг {} · новые — bf-agent --pair",
        count(Access::Owner),
        count(Access::Full),
        count(Access::Monitor)
    );
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}
fn remember_address(node: &Arc<Node>) -> Result<()> {
    let (ip, port) = (*node.id.addr.ip(), node.id.addr.port());
    node.remember(|s| {
        s.bind = Some(ip);
        s.port = port;
    })
}
/// Порт занят — скорее всего, тем же узлом из автозапуска.
fn port_busy(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::AddrInUse)
    })
}
fn pair_mode(o: &Options, dir: &Path) -> Result<()> {
    let saved = State::load(dir)?;
    let port = o.port.unwrap_or(saved.port);
    let ip = pick(o, &saved).context("Нет локальной сети: укажите --bind")?;
    let start = || Node::start_with(Addr::new(ip, port), dir, Confirm::Console);
    let mut restart = false;
    let node = match start() {
        Ok(n) => n,
        Err(e) if port_busy(&e) && autostart::agent_enabled(&o.profile) => {
            println!(
                "Порт {port} занят узлом из автозапуска: останавливаю его на время сопряжения."
            );
            ensure!(
                autostart::end_agent(&o.profile),
                "Не удалось остановить задачу «{}»: запустите от имени администратора",
                autostart::agent_task_name(&o.profile)
            );
            restart = true;
            thread::sleep(Duration::from_secs(2));
            start()?
        }
        Err(e) if port_busy(&e) => {
            bail!(
                "Порт {port} занят: закройте работающий bf-agent или окно OnePC с этим профилем и повторите"
            )
        }
        Err(e) => return Err(e),
    };
    remember_address(&node)?;
    open_firewall(&node);
    println!("Сопряжение · профиль {}", dir.display());
    println!("Адрес этой машины: {}", node.id.addr);
    println!("Код этой машины:   {}", code(&node.id.key()));
    println!(
        "Введите адрес и код в BlackFox Link («Машины» → «Сопряжение») или в окне OnePC и отправьте запрос.\nЖду 5 минут…"
    );
    let stdin = std::io::stdin();
    let result = pair::console(
        &node,
        &mut stdin.lock(),
        &mut std::io::stdout(),
        admin(),
        Duration::from_secs(300),
    );
    drop(node);
    if restart {
        thread::sleep(Duration::from_millis(500));
        if autostart::run_agent(&o.profile) {
            println!("Узел из автозапуска снова запущен.");
        } else {
            println!("Запустите узел снова: start_agent.bat или вход в Windows.");
        }
    }
    result.map(|_| ())
}
/// Переключатель удалённой командной строки. Меняется только здесь, на самой машине.
fn set_shell(dir: &Path, on: bool) -> Result<()> {
    if on {
        println!(
            "ВКЛЮЧИТЬ удалённую командную строку: владелец (BlackFox Link на ПК) сможет выполнять ЛЮБЫЕ команды на этой машине."
        );
        println!(
            "Работает только для сопряжённого устройства с правом «владелец». Каждая команда пишется в shell.log профиля."
        );
        print!("Включить? [д/н]: ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        // PowerShell при передаче по конвейеру может приписать BOM
        let a = answer
            .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
            .to_lowercase();
        if !matches!(a.as_str(), "д" | "да" | "y" | "yes" | "l") {
            println!("Отменено, ничего не изменено.");
            return Ok(());
        }
    }
    let path = config::agent_path(dir);
    let mut cfg = config::load(&path, &config::agent_defaults());
    cfg.insert("shell_enabled".into(), on.into());
    config::save(&path, &cfg)
        .with_context(|| format!("Не удалось сохранить {}", path.display()))?;
    println!(
        "Удалённая командная строка {}",
        if on { "ВКЛЮЧЕНА" } else { "выключена" }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }
    #[test]
    fn options() -> Result<()> {
        assert_eq!(
            Options::parse(&[])?,
            Some(Options {
                profile: "default".into(),
                bind: None,
                port: None,
                mode: Mode::Run,
                hub: HubOpts::default(),
                hidden: false,
            })
        );
        assert_eq!(
            Options::parse(&args("--profile B --bind 127.0.0.1 --port 45322"))?,
            Some(Options {
                profile: "B".into(),
                bind: Some(Ipv4Addr::LOCALHOST),
                port: Some(45322),
                mode: Mode::Run,
                hub: HubOpts::default(),
                hidden: false,
            })
        );
        assert_eq!(Options::parse(&args("--pair"))?.unwrap().mode, Mode::Pair);
        assert_eq!(
            Options::parse(&args("--autostart on --profile x"))?
                .unwrap()
                .mode,
            Mode::Autostart(true)
        );
        assert_eq!(
            Options::parse(&args("--shell off"))?.unwrap().mode,
            Mode::Shell(false)
        );
        assert_eq!(Options::parse(&args("--help"))?, None);
        for bad in [
            "--profile ..\\x",
            "--profile",
            "--bind host",
            "--port 70000",
            "--auto",
            "--autostart",
            "--autostart yes",
            "--shell 1",
            "--pair --autostart on",
            "--secret x",
            "--hub-port 8766",
            "--hub-dir x",
            "--hub --pair",
            "--hub-enroll --secret x",
            "--hub --hub-port 0",
            "--hub --telemetry all",
        ] {
            assert!(Options::parse(&args(bad)).is_err(), "{bad}");
        }
        let o = Options::parse(&args("--hub --hub-port 8770 --secret s --allow 10.0.0.0/8 --shield D --mux --telemetry none"))?.unwrap();
        assert!(o.hub.on && !o.hub.only && o.hub.mux && o.hub.no_telemetry);
        assert_eq!((o.hub.port, o.hub.secret.as_deref(), o.hub.shield.as_deref()), (Some(8770), Some("s"), Some(Path::new("D"))));
        assert!(Options::parse(&args("--hub-only"))?.unwrap().hub.only);
        let o = Options::parse(&args("--hub-only --hidden"))?.unwrap();
        assert!(o.hidden && o.hub.only);
        assert!(Options::parse(&args("--pair --hidden")).is_err());
        let o = Options::parse(&args("--hub-enroll --hub-dir C:\\agent"))?.unwrap();
        assert_eq!((o.mode, o.hub.dir), (Mode::HubEnroll, Some(PathBuf::from("C:\\agent"))));
        // Явный адрес, которого нет на этом ПК, не подставляется.
        let o = Options::parse(&args("--bind 192.0.2.1"))?.unwrap();
        assert_eq!(pick(&o, &State::default()), None);
        let o = Options::parse(&args("--bind 127.0.0.1"))?.unwrap();
        assert_eq!(pick(&o, &State::default()), Some(Ipv4Addr::LOCALHOST));
        Ok(())
    }
    #[test]
    fn busy_port_is_recognised() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let busy = std::net::TcpListener::bind(held.local_addr().unwrap()).unwrap_err();
        let e = anyhow::Error::from(busy).context("старт узла");
        assert!(port_busy(&e));
        assert!(!port_busy(&anyhow::anyhow!("другое")));
    }
}
