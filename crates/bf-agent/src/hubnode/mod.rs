//! Узел хаба BlackFoxAI: HTTP(S)-сервер, неотличимый для хаба от Python-агента `node_agent.py` (v2.4).
//!
//! Те же адреса (`/`, `/telemetry`, `/health`, `/sensors`, `/sysinfo`, `/downloads`, `/actions`, `/speedtest`,
//! `/upload`, `/exec`, `/managed-access`, `/download`, `/download/cancel`, `/halt`, `/resume`, `/rotate`, `/revoke`, на контуре —
//! `/llm/<порт>/…`), методы и заголовки; подписи v1 (`X-BF-Sig`, общий секрет кластера) и v2 (`X-BF-Sig2`,
//! ключ узла) — из `bf-proto` хаба; защита от повтора (nonce в памяти и в файле), пределы тел и соединений,
//! отказ при сбое (без секрета — `not_enrolled`), без CORS, проверка Host, контур Shield (mTLS 1.3, один
//! порт с открытым HTTP или отдельный порт), подпись ответов узла v2, регистрация enroll_v2/finalize_v2.
//!
//! Файлы узла — те же, что у Python-агента, в его папке (`Config::dir`, по умолчанию папка bf-agent.exe):
//! `creds.v2.json`, `shield\`, `agent.json` (ограничения), `actions.log`, `halt.<порт>.json`,
//! `keep_awake.json`, `agent-nonces-<порт>.log`, `release_pub.json`; журнал управляемого доступа — свой: `managed-access\\`.
//!
//! Источник — `python-agent/node_agent.py`; номера строк в
//! комментариях модулей — по нему.

pub mod actions;
pub mod creds;
pub mod downloads;
pub mod engines;
pub mod enroll;
pub mod gui;
pub mod guard;
mod hub_address;
pub mod http;
pub mod info;
pub mod llm;
pub mod managed;
pub mod runtime;
pub mod sensors;
pub mod server;
pub mod shield;
pub mod state;
pub mod sys;
pub mod toolbox;
pub mod update;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{Value, json};

pub use guard::{Cidr, Limits};
pub use sys::{FakeNodeHost, NodeHost, RealNodeHost};

/// Версия протокола агента узла, которую видит хаб (`node_agent.VERSION`).
pub const VERSION: &str = "2.4";

/// Пути POST, GET с подписью и чтение без подписи (`POST_PATHS`, `SIGNED_GET_PATHS`, `READ_ONLY_PATHS`).
pub const POST_PATHS: [&str; 10] = [
    "/managed-access",
    "/exec",
    "/download",
    "/download/cancel",
    "/upload",
    "/halt",
    "/resume",
    "/rotate",
    "/revoke",
    "/hub-address",
];
pub const SIGNED_GET_PATHS: [&str; 4] = ["/sysinfo", "/downloads", "/actions", "/speedtest"];
pub const READ_ONLY_PATHS: [&str; 4] = ["/", "/telemetry", "/health", "/sensors"];

/// Белый список действий с описаниями (`ACTIONS`): снимок хаба `hub/defaults/agent.json`.
pub fn actions_list() -> &'static Value {
    static A: OnceLock<Value> = OnceLock::new();
    A.get_or_init(|| {
        let v: Value = serde_json::from_str(include_str!("../../../../hub/defaults/agent.json"))
            .expect("hub/defaults/agent.json");
        v["value"]["actions"].clone()
    })
}

/// `bool(x)` Python.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `str(x)` Python для значений JSON (None → "", строки без кавычек).
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => py_repr(other),
    }
}

/// Приблизительно `repr()`/`str()` Python для списков и словарей (в журнал).
pub fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => format!("'{s}'"),
        Value::Number(n) => n.to_string(),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("'{k}': {}", py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `int(x)` Python для аргументов действий: числа, строки с целым; bool — как 0/1.
pub fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(*b as i64),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Папка `%LOCALAPPDATA%` (или ~/.local/share).
pub fn local_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local").join("share"))
}

pub fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Настройки узла хаба. `Config::from_env` повторяет разбор аргументов и окружения `node_agent.main()`.
#[derive(Debug, Clone)]
pub struct Config {
    /// Папка агента: личность, контур, ограничения, журнал (у Python — папка node_agent.py).
    pub dir: PathBuf,
    pub bind: IpAddr,
    /// 0 — свободный порт (тесты).
    pub port: u16,
    /// Общий секрет кластера (`--secret`, `BLACKFOX_SECRET`).
    pub secret: String,
    /// Секрет взят из `BLACKFOX_SECRET`: при перезапуске новой копии он возвращается в её окружение.
    pub secret_from_env: bool,
    /// Прежний токен `X-BF-Token` (`--token`).
    pub token: String,
    /// Дополнительные сети (`--allow`).
    pub allow: Vec<Cidr>,
    /// Файл личности (`--creds-file`, `BLACKFOX_CREDS_FILE`); None — `<dir>\creds.v2.json`, если он есть.
    pub creds_file: Option<PathBuf>,
    /// Папка с `shield\` (`--shield`); None — `<dir>`, если узел зачислен по коду.
    pub shield_dir: Option<PathBuf>,
    /// Отдельный порт контура (`--shield-port`); иначе один порт на контур и открытый HTTP.
    pub shield_port: Option<u16>,
    /// Один порт (`--mux`).
    pub mux: bool,
    pub lmstudio_dir: PathBuf,
    pub models_dir: PathBuf,
    /// Каталог движков BlackFox (`%LOCALAPPDATA%\BlackFox\runtimes`).
    pub runtimes: PathBuf,
    /// Папка обмена управляемого доступа (`BLACKFOX_MANAGED_WORKSPACE`, иначе `~\BlackFoxExchange`).
    pub managed_workspace: PathBuf,
    /// `BLACKFOX_INSECURE_TEST=1` (работает только при bind на loopback).
    pub insecure_test: bool,
    /// `BLACKFOX_NO_SHELL`: человек на узле выключил исполнение.
    pub no_shell: bool,
    /// `BLACKFOX_ALLOWED_HOSTS`.
    pub allowed_hosts: Vec<String>,
    /// `BLACKFOX_NONCE_FILE`.
    pub nonce_file: Option<PathBuf>,
    /// Хранить nonce в файле (как main(); тесты без папки данных — false).
    pub nonce_store: bool,
    /// Фоновая телеметрия (`--telemetry none`, `BLACKFOX_NO_TELEMETRY` — false).
    pub telemetry: bool,
    /// Опрос глубоких датчиков вместе с фоновой телеметрией (`BLACKFOX_NO_SENSORS` — false).
    pub sensors: bool,
    /// Узнавать внешний адрес для /sysinfo (запрос в интернет).
    pub public_ip: bool,
    /// Адрес Ollama.
    pub ollama_url: String,
    /// Порты LLM, открытые через /llm/ контура сразу (`LLM_PROXY_PORTS`, `BLACKFOX_LLM_PORTS`).
    pub llm_ports: Vec<u16>,
    /// Свой EXE (сборка для хаба, самообновление) и аргументы перезапуска.
    pub exe: PathBuf,
    pub args: Vec<String>,
    /// Сигнал hello хабу по контуру раз в минуту.
    pub hello: bool,
    pub limits: Limits,
    /// Узел машины самого хаба (`run_action(..., local=True)`): действия вызывает процесс хаба напрямую, без сети и
    /// подписи; остановка исполнения и ограничения узла не применяются, самообновление и перевод на v2 — нет.
    pub local: bool,
}

impl Config {
    /// Настройки по умолчанию: папка, порт 8766, `0.0.0.0`; секрет и флаги — из окружения, как у Python.
    pub fn from_env(dir: &Path) -> Self {
        let env = |k: &str| std::env::var(k).unwrap_or_default();
        let lms = home().join(".lmstudio");
        let mut ports: Vec<u16> = vec![1234, 1235, 8000, 8080, 11434];
        ports.extend(
            regex::Regex::new(r"\d{2,5}")
                .unwrap()
                .find_iter(&env("BLACKFOX_LLM_PORTS"))
                .filter_map(|m| m.as_str().parse::<u16>().ok()),
        );
        Self {
            dir: dir.to_path_buf(),
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 8766,
            secret: env("BLACKFOX_SECRET"),
            secret_from_env: !env("BLACKFOX_SECRET").is_empty(),
            token: String::new(),
            allow: vec![],
            creds_file: std::env::var_os("BLACKFOX_CREDS_FILE").map(PathBuf::from),
            shield_dir: None,
            shield_port: None,
            mux: false,
            models_dir: lms.join("models"),
            lmstudio_dir: lms,
            runtimes: local_data().join("BlackFox").join("runtimes"),
            managed_workspace: Some(env("BLACKFOX_MANAGED_WORKSPACE"))
                .filter(|s| !s.is_empty())
                .map_or_else(|| home().join("BlackFoxExchange"), PathBuf::from),
            insecure_test: env("BLACKFOX_INSECURE_TEST") == "1",
            no_shell: !env("BLACKFOX_NO_SHELL").is_empty(),
            allowed_hosts: env("BLACKFOX_ALLOWED_HOSTS")
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            nonce_file: std::env::var_os("BLACKFOX_NONCE_FILE").map(PathBuf::from),
            nonce_store: true,
            telemetry: env("BLACKFOX_NO_TELEMETRY").is_empty(),
            sensors: env("BLACKFOX_NO_TELEMETRY").is_empty() && env("BLACKFOX_NO_SENSORS").is_empty(),
            public_ip: true,
            ollama_url: "http://127.0.0.1:11434".into(),
            llm_ports: ports,
            exe: std::env::current_exe().unwrap_or_default(),
            args: std::env::args().skip(1).collect(),
            hello: true,
            limits: Limits::default(),
            local: false,
        }
    }

    /// Для тестов: 127.0.0.1, свободный порт, временная папка, без телеметрии, без файла nonce и без
    /// запросов в интернет; окружение не читается.
    pub fn test(dir: &Path, secret: &str) -> Self {
        let lms = dir.join("lmstudio");
        Self {
            dir: dir.to_path_buf(),
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            secret: secret.into(),
            secret_from_env: false,
            token: String::new(),
            allow: vec![],
            creds_file: None,
            shield_dir: None,
            shield_port: None,
            mux: false,
            models_dir: lms.join("models"),
            lmstudio_dir: lms,
            runtimes: dir.join("runtimes"),
            managed_workspace: dir.join("exchange"),
            insecure_test: false,
            no_shell: false,
            allowed_hosts: vec![],
            nonce_file: None,
            nonce_store: false,
            telemetry: false,
            sensors: false,
            public_ip: false,
            ollama_url: "http://127.0.0.1:9".into(),
            llm_ports: vec![1234, 1235, 8000, 8080, 11434],
            exe: std::env::current_exe().unwrap_or_default(),
            args: vec![],
            hello: false,
            limits: Limits::default(),
            local: false,
        }
    }
}

/// Узел хаба.
pub struct HubNode {
    pub cfg: Config,
    pub host: Arc<dyn NodeHost>,
    /// Сборка агента — начало SHA-256 его EXE (`BUILD`): по ней хаб видит, у кого старая версия.
    pub build: String,
    pub(crate) secret: RwLock<String>,
    pub(crate) creds: RwLock<Option<creds::Creds>>,
    pub(crate) creds_path: Mutex<Option<PathBuf>>,
    pub nonces: Mutex<guard::Nonces>,
    pub trusted: guard::Trusted,
    pub(crate) per_ip: Mutex<HashMap<IpAddr, usize>>,
    pub conn_slots: guard::Sem,
    pub hub_slots: guard::Sem,
    pub(crate) outside_slots: guard::Sem,
    pub(crate) shield_slots: guard::Sem,
    pub pending: guard::PendingGate,
    pub(crate) shield_pending: guard::PendingGate,
    pub halt: Mutex<state::Halt>,
    pub(crate) policy: Mutex<state::Policy>,
    pub(crate) actions_log: Option<PathBuf>,
    pub keep: Mutex<state::Keep>,
    pub(crate) rejected: Mutex<Vec<(String, String)>>,
    pub(crate) names: Mutex<(Option<Instant>, Duration, HashSet<String>)>,
    /// Имена тейлнета вместо вызова `tailscale` (тесты).
    pub ts_override: Mutex<Option<Value>>,
    pub llm_ports: Mutex<BTreeSet<u16>>,
    /// Серверы, запущенные llama_server_start этого агента: pid -> команда.
    pub started: Mutex<HashMap<u32, Vec<String>>>,
    pub downloads: downloads::Downloads,
    pub runtime: runtime::Runs,
    pub(crate) managed: Mutex<Option<Arc<managed::Target>>>,
    pub(crate) telemetry: Mutex<Value>,
    pub sensors: Arc<sensors::Sensors>,
    pub(crate) shield: RwLock<Option<Arc<rustls::ServerConfig>>>,
    pub(crate) shield_dir: RwLock<Option<PathBuf>>,
    pub(crate) mux: AtomicBool,
    pub no_shell: AtomicBool,
    pub(crate) hello_now: (Mutex<bool>, Condvar),
    pub(crate) stop: AtomicBool,
    pub addr: SocketAddr,
    pub shield_addr: Mutex<Option<SocketAddr>>,
    pub(crate) audit: Option<Box<dyn Fn(&str) + Send + Sync>>,
    pub(crate) update_lock: Mutex<()>,
    pub(crate) net_speed: Mutex<bool>,
    pub(crate) cache: Mutex<HashMap<&'static str, (Instant, Value)>>,
    /// Отозван хабом: ключи стёрты, исполнение выключено.
    pub revoked: AtomicBool,
}

impl HubNode {
    /// Запустить узел хаба с настоящей системой.
    pub fn start(cfg: Config) -> Result<Arc<Self>> {
        Self::start_with(cfg, Arc::new(RealNodeHost::default()), None)
    }

    /// Узел машины хаба в процессе хаба (`local=True` у Python): без порта, телеметрии, hello и контура; действия
    /// вызываются напрямую `actions::run_action`. Папка `cfg.dir` — его agent.json, actions.log, keep_awake.json.
    pub fn local(mut cfg: Config, host: Arc<dyn NodeHost>) -> Result<Arc<Self>> {
        cfg.local = true;
        cfg.telemetry = false;
        cfg.hello = false;
        cfg.public_ip = false;
        cfg.nonce_store = false;
        cfg.creds_file = None;
        cfg.shield_dir = None;
        cfg.secret.clear();
        Ok(Self::prepare(cfg, host, None, false)?.0)
    }

    /// Запустить с прослойкой `host` и приёмником записей журнала аудита (audit.log узла bf-agent).
    pub fn start_with(
        cfg: Config,
        host: Arc<dyn NodeHost>,
        audit: Option<Box<dyn Fn(&str) + Send + Sync>>,
    ) -> Result<Arc<Self>> {
        let (node, listener, shield_cfg, mux) = Self::prepare(cfg, host, audit, true)?;
        let listener = listener.context("порт узла хаба")?;
        server::listen(&node, listener, mux);
        if let (Some(sc), false, Some(sd)) = (shield_cfg, mux, node.cfg.shield_dir.clone()) {
            let port = node.cfg.shield_port.unwrap_or(8768);
            let sl = TcpListener::bind(SocketAddr::new(node.cfg.bind, port))
                .with_context(|| format!("порт контура {port}"))?;
            *node.shield_addr.lock().unwrap() = Some(sl.local_addr()?);
            let _ = (sc, sd);
            server::listen_shield(&node, sl);
        }
        if node.cfg.telemetry {
            info::start_telemetry(&node);
        }
        if node.cfg.hello && node.creds.read().unwrap().is_some() && node.cfg.shield_dir.is_some() {
            enroll::start_hello(&node);
        }
        node.audit(&format!("hub-node старт {}", node.addr));
        Ok(node)
    }

    /// Общая часть запуска: личность, контур, состояние; порт занимается, только если `listen`.
    #[allow(clippy::type_complexity)]
    fn prepare(
        mut cfg: Config,
        host: Arc<dyn NodeHost>,
        audit: Option<Box<dyn Fn(&str) + Send + Sync>>,
        listen: bool,
    ) -> Result<(Arc<Self>, Option<TcpListener>, Option<Arc<rustls::ServerConfig>>, bool)> {
        std::fs::create_dir_all(&cfg.dir).with_context(|| cfg.dir.display().to_string())?;
        let _ = std::fs::create_dir_all(&cfg.models_dir);
        if !cfg.local {
            update::guard_boot(&cfg.exe);
        }
        // Э3: узел, зачисленный командой enroll, находит личность и контур в своей папке сам
        let mut mux_auto = false;
        if cfg.creds_file.is_none() && cfg.dir.join(creds::CREDS_FILE_NAME).is_file() {
            cfg.creds_file = Some(cfg.dir.join(creds::CREDS_FILE_NAME));
            if cfg.shield_dir.is_none() && cfg.dir.join("shield").is_dir() {
                cfg.shield_dir = Some(cfg.dir.clone());
                mux_auto = true;
            }
        }
        let mut loaded = None;
        if let Some(p) = &cfg.creds_file {
            match creds::Creds::load(p) {
                Ok(c) => {
                    println!(
                        "[*] личность узла v2: {}, ключ версии {}{}",
                        c.node_id,
                        c.kver,
                        if c.v1_disabled { "; общий секрет кластера не принимается" } else { "" }
                    );
                    loaded = Some(c);
                }
                Err(e) => eprintln!("[!] файл личности узла не прочитан ({e}) — узел работает по прежней подписи"),
            }
        }
        // узел машины хаба — часть bf-hub.exe: своей сборки у него нет
        let build = if cfg.local { "local".to_string() } else { update::own_build(&cfg.exe) };
        let mux = cfg.shield_dir.is_some() && cfg.shield_port.is_none() && (mux_auto || cfg.mux);
        let mut shield_cfg = None;
        if let Some(sd) = &cfg.shield_dir {
            let files = creds::ShieldFiles::new(sd);
            anyhow::ensure!(
                files.present(),
                "Shield credentials are missing; refusing unprotected agent startup"
            );
            shield_cfg = Some(shield::server_config(&files).map_err(anyhow::Error::msg)?);
        }
        let mut bind = cfg.bind;
        if shield_cfg.is_some() && !mux {
            bind = IpAddr::V4(Ipv4Addr::LOCALHOST); // контур на своём порту; открытый агент — только 127.0.0.1
        }
        let listener = if listen {
            Some(
                TcpListener::bind(SocketAddr::new(bind, cfg.port))
                    .with_context(|| format!("порт узла хаба {}:{}", bind, cfg.port))?,
            )
        } else {
            None
        };
        let addr = match &listener {
            Some(l) => l.local_addr()?,
            None => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        };
        let halt_path = cfg
            .shield_dir
            .clone()
            .unwrap_or_else(|| cfg.dir.clone())
            .join(format!("halt.{}.json", addr.port()));
        let mut halt = state::Halt::default();
        halt.load(&halt_path);
        let mut nonces = guard::Nonces::default();
        let enrolled = !cfg.secret.is_empty() || loaded.is_some();
        if enrolled && cfg.nonce_store {
            let p = cfg.nonce_file.clone().unwrap_or_else(|| {
                cfg.shield_dir
                    .clone()
                    .unwrap_or_else(|| cfg.dir.clone())
                    .join(format!("agent-nonces-{}.log", addr.port()))
            });
            nonces.open(&p);
        } else if let Some(p) = &cfg.nonce_file
            && enrolled
        {
            nonces.open(p);
        }
        let l = &cfg.limits;
        let node = Arc::new(Self {
            host,
            build,
            secret: RwLock::new(cfg.secret.clone()),
            creds_path: Mutex::new(loaded.as_ref().and(cfg.creds_file.clone())),
            creds: RwLock::new(loaded),
            nonces: Mutex::new(nonces),
            trusted: Default::default(),
            per_ip: Default::default(),
            conn_slots: guard::Sem::new(l.max_threads),
            hub_slots: guard::Sem::new(l.hub_reserve),
            outside_slots: guard::Sem::new(l.outside_slots),
            shield_slots: guard::Sem::new(l.shield_threads),
            pending: Default::default(),
            shield_pending: Default::default(),
            halt: Mutex::new(halt),
            policy: Mutex::new(state::Policy::new(&cfg.dir.join("agent.json"))),
            actions_log: Some(cfg.dir.join("actions.log")),
            keep: Mutex::new(state::Keep {
                path: Some(cfg.dir.join("keep_awake.json")),
                ..Default::default()
            }),
            rejected: Default::default(),
            names: Mutex::new((None, Duration::ZERO, HashSet::new())),
            ts_override: Mutex::new(None),
            llm_ports: Mutex::new(cfg.llm_ports.iter().copied().collect()),
            started: Default::default(),
            downloads: downloads::Downloads::default(),
            runtime: runtime::Runs::default(),
            managed: Mutex::new(None),
            telemetry: Mutex::new(json!({})),
            sensors: Default::default(),
            shield: RwLock::new(shield_cfg.clone()),
            shield_dir: RwLock::new(cfg.shield_dir.clone()),
            mux: AtomicBool::new(mux),
            no_shell: AtomicBool::new(cfg.no_shell),
            hello_now: (Mutex::new(false), Condvar::new()),
            stop: AtomicBool::new(false),
            addr,
            shield_addr: Mutex::new(None),
            audit,
            update_lock: Mutex::new(()),
            net_speed: Mutex::new(false),
            cache: Default::default(),
            revoked: AtomicBool::new(false),
            cfg,
        });
        if !node.policy.lock().unwrap().restrict().is_empty() {
            println!(
                "[*] на узле выключено его владельцем: {}",
                node.policy.lock().unwrap().restrict().join(", ")
            );
        }
        actions::keep_awake_restore(&node);
        Ok((node, listener, shield_cfg, mux))
    }

    /// Остановить приём соединений (тесты; при выходе процесса не нужно).
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let wake = |a: SocketAddr| {
            let ip = if a.ip().is_unspecified() {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            } else {
                a.ip()
            };
            let _ = std::net::TcpStream::connect_timeout(&SocketAddr::new(ip, a.port()), Duration::from_millis(300));
        };
        wake(self.addr);
        if let Some(a) = *self.shield_addr.lock().unwrap() {
            wake(a);
        }
        self.hello_soon();
        self.sensors.stop();
        self.runtime.close_all(self);
        *self.managed.lock().unwrap() = None;
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Один порт на контур и открытый HTTP.
    pub fn mux(&self) -> bool {
        self.mux.load(Ordering::SeqCst)
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn secret(&self) -> String {
        self.secret.read().unwrap().clone()
    }

    pub fn creds(&self) -> Option<creds::Creds> {
        self.creds.read().unwrap().clone()
    }

    /// `has_creds`: есть общий секрет кластера или личность v2.
    pub fn has_creds(&self) -> bool {
        !self.secret().is_empty() || self.creds.read().unwrap().is_some()
    }

    pub fn no_shell(&self) -> bool {
        self.no_shell.load(Ordering::SeqCst)
    }

    pub fn set_no_shell(&self, on: bool) {
        self.no_shell.store(on, Ordering::SeqCst)
    }

    /// Тестовый режим без секрета: `BLACKFOX_INSECURE_TEST=1` и сервер на loopback.
    pub fn insecure_test(&self) -> bool {
        self.cfg.insecure_test && self.addr.ip().is_loopback()
    }

    pub fn audit(&self, msg: &str) {
        if let Some(a) = &self.audit {
            a(msg);
        }
    }

    /// Внеочередной hello хабу (`hello_soon`).
    pub fn hello_soon(&self) {
        *self.hello_now.0.lock().unwrap() = true;
        self.hello_now.1.notify_all();
    }

    /// `hello_soon(3, 20, 60)`: движок запущен или остановлен — хаб узнаёт о портах сразу и после загрузки.
    pub fn hello_later(self: &Arc<Self>, delays: &[u64]) {
        for d in delays {
            let w = Arc::downgrade(self);
            let d = *d;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(d));
                if let Some(n) = w.upgrade() {
                    n.hello_soon();
                }
            });
        }
    }

    /// `cached(key, ttl, fn)`.
    pub fn cached(&self, key: &'static str, ttl: Duration, f: impl FnOnce() -> Value) -> Value {
        if let Some((t, v)) = self.cache.lock().unwrap().get(key)
            && t.elapsed() < ttl
        {
            return v.clone();
        }
        let v = f();
        self.cache.lock().unwrap().insert(key, (Instant::now(), v.clone()));
        v
    }

    pub fn uncache(&self, key: &str) {
        self.cache.lock().unwrap().remove(key);
    }

    /// Имена машины для проверки Host (`machine_names`): Tailscale ответил — кэш на 300 с, нет — на 20 с.
    pub fn machine_names(&self) -> HashSet<String> {
        let mut g = self.names.lock().unwrap();
        if let Some(t) = g.0
            && t.elapsed() < g.1
        {
            return g.2.clone();
        }
        let mut names = guard::base_names(&self.cfg.allowed_hosts);
        let ts = info::tailscale_cached(self);
        let me = ts.get("self").cloned().unwrap_or(json!({}));
        let mut magic = false;
        for k in ["dns_name", "hostname"] {
            let n = me.get(k).and_then(Value::as_str).unwrap_or("").to_lowercase();
            let n = n.trim_end_matches('.');
            if !n.is_empty() {
                if k == "dns_name" {
                    magic = true;
                }
                names.insert(n.to_string());
                names.insert(n.split('.').next().unwrap_or("").to_string());
            }
        }
        *g = (
            Some(Instant::now()),
            Duration::from_secs(if magic { 300 } else { 20 }),
            names.clone(),
        );
        names
    }

    /// Сбросить кэш имён (тесты меняют имена тейлнета).
    pub fn forget_names(&self) {
        self.names.lock().unwrap().0 = None;
        self.uncache("ts");
    }

    pub fn models_dir(&self) -> &Path {
        &self.cfg.models_dir
    }
}

impl Drop for HubNode {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.sensors.stop();
    }
}
