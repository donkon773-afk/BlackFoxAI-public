//! «Код 2.0»: обёрточные программы маршрута `/api/code` — Gitea, редактор в Мастерской и сервис эмбеддингов знаний
//! (hub_parts/31_toolbox.py `_code_gitea_prepare`, `_code_cli`, `_code_json`, `_code_git`, `_code_install`,
//! `_CodeWorkshopSupervisor`, `_RadioBudgetSupervisor.launch_values/installed`, ветки `r_code20`; hub_knowledge.py
//! `ASSETS`, `asset`, `TITLES['git']`, `tool_schema('git', …)`).
//!
//! Программы — записи менеджера веб-приложений (supervisor.rs): бюджет памяти, запуск без оболочки, проверка
//! готовности и владения портом, автоостанов, останов дерева процессов и по kill-switch. Здесь — то, что Python
//! добавляет поверх менеджера:
//! - Gitea: перед запуском — SHA-256 программы из `~/.blackfox/downloads`, своя папка, ключи в закрытом хранилище и
//!   в `code-secrets`, `app.ini` (вход только через шлюз хаба: reverse-proxy с личностью `hub-<sha256>` вошедшего
//!   супер-админа, code_gitea.rs). Git для модели — токен Gitea на личность: его выпускает служебная команда Gitea
//!   в собственном Job Object; модель получает только короткие поля ответа, без адресов и токена.
//! - эмбеддинги: запись `knowledge-embeddings` из настроек знаний (llama-server.exe и модель с проверенной суммой).
//! - редактор (code-server): живёт в Мастерской (ВМ); запуск, останов и состояние — действия гостевого сервера по уже
//!   проверенному каналу, пакет передаётся тем же каналом (`PUT /code-package`), без нового NAT-порта.
//!
//! Векторный поиск знаний (sqlite-vec) в Rust-хабе не переносится (knowledge.rs): сервис эмбеддингов запускается и
//! останавливается, но индекс его не использует.

use std::cell::Cell;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::app::App;
use crate::supervisor::{Lease, SupErr, Supervisor, SR};
use crate::toolbox::vm::workshop::{self, WErr};
use crate::util::{obj, py_str, str_or_empty, truthy};

/// `hub_knowledge.ASSETS`: (имя, путь в папке загрузок, SHA-256).
pub const ASSETS: [(&str, &str, &str); 4] = [
    (
        "gitea",
        "gitea/gitea-28.4.0-windows-amd64.exe",
        "f67cfc9179dbcf43d730622df5006ee2fa64f626422c734cea89af50f7ad7cc3",
    ),
    (
        "vec",
        "sqlite-vec/sqlite-vec-0.1.9-loadable-windows-x86_64.tar.gz",
        "51581189d52066b4dfc6631f6d7a3eab7dedc2260656ab09ca97ab3fb8165983",
    ),
    (
        "code",
        "code-server/code-server_4.146.0_amd64.deb",
        "e4825ae7afb441dfa63a4f579c121569de7c7958d2f35c3d18d803c8a3c7018f",
    ),
    (
        "model",
        "embeddings/nomic-embed-text-v1.5.Q8_0.gguf",
        "3e24342164b3d94991ba9692fdc0dd08e3fd7362e0aacc396a9a5c54a544c3b7",
    ),
];

/// `hub_knowledge.TITLES['git']`: действия Git для модели и вкладки.
pub const GIT_ACTIONS: [&str; 4] = ["list_repos", "issues", "create_issue", "open_pr"];

/// Записи менеджера, которые показывает «Код» (`code_status`).
const CODE_APPS: [&str; 4] = ["gitea", "code", "jupyterlab", "knowledge-embeddings"];

static OWNER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,99}$").unwrap());
static HOST_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9.-]+$").unwrap());
static TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[a-fA-F0-9]{40}$").unwrap());

/// Отказ действия с программами.
#[derive(Debug, Clone, PartialEq)]
pub enum CErr {
    /// Текст для человека и имя класса Python для журнала: KnowledgeError, AppError (менеджер), VMError.
    Shown(&'static str, String),
    /// Прочие перехваченные исключения (OSError, ValueError, KeyError, TypeError, BudgetError, AppError
    /// apps_mcp…): общий текст, имя класса — в журнал.
    Other(&'static str),
    /// Исключение, которое `r_code20` не перехватывает (AttributeError, IndexError): ответ 500.
    Crash(&'static str),
}

pub type CRes<T> = Result<T, CErr>;

fn kerr<T>(m: impl Into<String>) -> CRes<T> {
    Err(CErr::Shown("KnowledgeError", m.into()))
}

impl From<WErr> for CErr {
    fn from(e: WErr) -> Self {
        match e {
            WErr::Vm(m) => CErr::Shown("VMError", m),
            other => CErr::Other(other.kind()),
        }
    }
}

impl CErr {
    /// Имя класса исключения (`type(exc).__name__`).
    pub fn class(&self) -> &'static str {
        match self {
            CErr::Shown(n, _) | CErr::Other(n) | CErr::Crash(n) => n,
        }
    }

    /// Текст для человека: свой у показываемых отказов, общий у прочих.
    pub fn text(&self) -> String {
        match self {
            CErr::Shown(_, m) => m.clone(),
            _ => "Не удалось выполнить действие с кодом и знаниями".into(),
        }
    }

    /// Отказ для менеджера веб-приложений (вкладка «Программы»): `str(exc)` — текст как есть.
    fn sup(self) -> SupErr {
        SupErr(self.text(), false, self.class())
    }
}

/// Отказ менеджера в `r_code20`: BudgetError — общий отказ (ответ 400, как у Python), прочее — AppError с текстом.
fn from_sup(e: SupErr) -> CErr {
    if e.1 {
        CErr::Other("BudgetError")
    } else {
        CErr::Shown("AppError", e.0)
    }
}

/// Имя класса OSError Python по ошибке ввода-вывода.
pub fn os_name(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NotFound => "FileNotFoundError",
        K::PermissionDenied => "PermissionError",
        K::ConnectionRefused => "ConnectionRefusedError",
        K::ConnectionReset => "ConnectionResetError",
        K::ConnectionAborted => "ConnectionAbortedError",
        K::BrokenPipe => "BrokenPipeError",
        K::TimedOut | K::WouldBlock => "TimeoutError",
        K::UnexpectedEof => "RemoteDisconnected",
        _ => "OSError",
    }
}

fn io(e: std::io::Error) -> CErr {
    CErr::Other(os_name(&e))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn halted(app: &App) -> bool {
    crate::exec::halted(app)
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// ---- файлы программ ----------------------------------------------------------------------------------------------

/// `Path.home()`: в Windows — USERPROFILE (HOME Python там не читает), иначе HOMEDRIVE+HOMEPATH; в других
/// системах — HOME.
fn home_dir() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    if cfg!(windows) {
        if let Some(p) = var("USERPROFILE") {
            return PathBuf::from(p);
        }
        if let (Some(d), Some(p)) = (var("HOMEDRIVE"), var("HOMEPATH")) {
            let mut s = d;
            s.push(p);
            return PathBuf::from(s);
        }
    } else if let Some(p) = var("HOME") {
        return PathBuf::from(p);
    }
    PathBuf::from(".")
}

/// `hub_knowledge.DOWNLOADS`: `~/.blackfox/downloads`.
pub fn downloads() -> PathBuf {
    home_dir().join(".blackfox").join("downloads")
}

/// `DOWNLOADS / relative`: части пути через разделитель системы, как у pathlib.
fn under(base: &Path, relative: &str) -> PathBuf {
    relative.split('/').fold(base.to_path_buf(), |p, c| p.join(c))
}

fn asset_row(name: &str) -> (&'static str, &'static str) {
    ASSETS
        .iter()
        .find(|a| a.0 == name)
        .map(|a| (a.1, a.2))
        .expect("известный файл программы")
}

fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// `hub_knowledge.asset(name)`: файл программы в папке загрузок с закреплённой суммой.
pub fn asset_in(downloads: &Path, name: &str) -> CRes<PathBuf> {
    let (relative, digest) = asset_row(name);
    let path = under(downloads, relative);
    if !path.is_file() || file_sha256(&path).map_err(io)? != digest {
        return kerr(format!("Нет проверенного файла программы: {name}"));
    }
    Ok(path)
}

/// `_RadioBudgetSupervisor.installed(row)` для Gitea: программа скачана (сумма — при запуске).
pub fn gitea_downloaded() -> bool {
    under(&downloads(), asset_row("gitea").0).is_file()
}

// ---- закрытое хранилище -------------------------------------------------------------------------------------------

/// `_code_settings()`: настройки знаний.
pub fn code_settings(app: &App) -> Map<String, Value> {
    obj(app.sec().data.get("knowledge_settings")).clone()
}

/// `_code_save(section, value)`: запись раздела с возвратом прежнего значения при сбое диска (OSError).
fn code_save(app: &App, section: &str, value: Value) -> CRes<()> {
    let mut sec = app.sec();
    let old = sec.data.insert(section.into(), value);
    if sec.save().is_err() {
        match old {
            Some(v) => sec.data.insert(section.into(), v),
            None => sec.data.remove(section),
        };
        return Err(CErr::Other("OSError"));
    }
    Ok(())
}

/// `_CODE_LOCK`: ключи и токены Gitea выпускаются по одному.
static CODE_LOCK: Mutex<()> = Mutex::new(());

// ---- Gitea: подготовка ---------------------------------------------------------------------------------------------

/// `int(x or 8765)` для порта из настроек подключения.
fn py_port(v: Option<&Value>) -> CRes<i64> {
    if !truthy(v) {
        return Ok(8765);
    }
    match v.unwrap() {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .ok_or(CErr::Other("ValueError")),
        Value::String(s) => s.trim().parse().map_err(|_| CErr::Other("ValueError")),
        _ => Err(CErr::Other("TypeError")),
    }
}

/// Хост хаба из настроек подключения: `str(tunnel_host or '127.0.0.1')`.
fn hub_host(settings: &Value) -> String {
    let h = str_or_empty(obj(settings.get("connection")).get("tunnel_host"));
    if h.is_empty() {
        "127.0.0.1".into()
    } else {
        h
    }
}

/// `_code_gitea_root_url()`: адрес Gitea за шлюзом задаёт конфигурация владельца, никогда Host браузера.
pub fn gitea_root_url(settings: &Value) -> CRes<String> {
    let host = hub_host(settings);
    let port = py_port(obj(settings.get("connection")).get("port"))?;
    let scheme = if host == "127.0.0.1" { "http" } else { "https" };
    Ok(format!("{scheme}://{host}:{port}/x/gitea/"))
}

/// `Path.as_posix()`.
fn as_posix(p: &Path) -> String {
    let s = path_str(p);
    if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s
    }
}

/// `Path.as_uri()` (pathlib Python 3.12): `file:///C:/…` с процентным кодированием всего, кроме `A-Za-z0-9_.-~/`.
fn as_uri(p: &Path) -> CRes<String> {
    if !p.is_absolute() {
        return Err(CErr::Other("ValueError"));
    }
    let posix = as_posix(p);
    let quote = |s: &str| -> String {
        let mut out = String::new();
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    };
    let bytes = posix.as_bytes();
    if cfg!(windows) && bytes.len() >= 2 && bytes[1] == b':' {
        return Ok(format!("file:///{}{}", &posix[..2], quote(&posix[2..])));
    }
    if cfg!(windows) && posix.starts_with("//") {
        return Ok(format!("file:{}", quote(&posix)));
    }
    Ok(format!("file://{}", quote(&posix)))
}

/// `Path.resolve()` без префикса `\\?\` (Python его снимает).
fn py_resolve(p: &Path) -> PathBuf {
    let r = path_str(&crate::maps::resolve(p));
    if let Some(rest) = r.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    PathBuf::from(r.strip_prefix(r"\\?\").unwrap_or(&r))
}

/// Текст `app.ini` как у `configparser.write` (раздел `[DEFAULT]` первым, `ключ = значение`, пустая строка после
/// раздела); перевод строки — системный (файл Python открыт в текстовом режиме).
pub fn gitea_ini(home: &Path, keys: &Path, root_url: &str, port: u64) -> CRes<String> {
    let h = |rel: &str| as_posix(&home.join(rel));
    let k = |name: &str| as_uri(&keys.join(name));
    let sections: Vec<(&str, Vec<(&str, String)>)> = vec![
        (
            "DEFAULT",
            vec![
                ("APP_NAME", "Проекты BlackFox".into()),
                ("RUN_MODE", "prod".into()),
                ("WORK_PATH", as_posix(home)),
            ],
        ),
        (
            "server",
            vec![
                ("PROTOCOL", "http".into()),
                ("HTTP_ADDR", "127.0.0.1".into()),
                ("HTTP_PORT", port.to_string()),
                ("ROOT_URL", root_url.into()),
                ("LOCAL_ROOT_URL", format!("http://127.0.0.1:{port}/")),
                ("DISABLE_SSH", "true".into()),
                ("START_SSH_SERVER", "false".into()),
                ("APP_DATA_PATH", h("data")),
                ("LFS_JWT_SECRET_URI", k("lfs")?),
            ],
        ),
        (
            "database",
            vec![("DB_TYPE", "sqlite3".into()), ("PATH", h("gitea.sqlite3"))],
        ),
        (
            "repository",
            vec![("ROOT", h("repositories")), ("DISABLE_HTTP_GIT", "false".into())],
        ),
        (
            "security",
            vec![
                ("INSTALL_LOCK", "true".into()),
                ("SECRET_KEY_URI", k("secret")?),
                ("INTERNAL_TOKEN_URI", k("internal")?),
                ("REVERSE_PROXY_LIMIT", "1".into()),
                ("REVERSE_PROXY_TRUSTED_PROXIES", "127.0.0.1/32".into()),
                ("REVERSE_PROXY_AUTHENTICATION_USER", "X-WEBAUTH-USER".into()),
                ("REVERSE_PROXY_AUTHENTICATION_EMAIL", "X-WEBAUTH-EMAIL".into()),
            ],
        ),
        ("oauth2", vec![("JWT_SECRET_URI", k("jwt")?)]),
        (
            "service",
            vec![
                ("DISABLE_REGISTRATION", "true".into()),
                ("REQUIRE_SIGNIN_VIEW", "true".into()),
                ("ENABLE_REVERSE_PROXY_AUTHENTICATION", "true".into()),
                ("ENABLE_REVERSE_PROXY_AUTO_REGISTRATION", "true".into()),
                ("REVERSE_PROXY_AUTHENTICATION_USER", "X-WEBAUTH-USER".into()),
                ("REVERSE_PROXY_AUTHENTICATION_EMAIL", "X-WEBAUTH-EMAIL".into()),
                ("ENABLE_BASIC_AUTHENTICATION", "false".into()),
                ("DEFAULT_ALLOW_CREATE_ORGANIZATION", "false".into()),
            ],
        ),
        ("actions", vec![("ENABLED", "false".into())]),
        (
            "session",
            vec![
                ("COOKIE_NAME", "bf_gitea_session".into()),
                ("COOKIE_PATH", "/x/gitea/".into()),
            ],
        ),
        (
            "i18n",
            vec![("LANGS", "ru-RU".into()), ("NAMES", "Русский".into())],
        ),
        (
            "log",
            vec![("MODE", "console".into()), ("LEVEL", "Error".into())],
        ),
    ];
    let nl = if cfg!(windows) { "\r\n" } else { "\n" };
    let mut out = String::new();
    for (name, items) in sections {
        out.push_str(&format!("[{name}]{nl}"));
        for (key, value) in items {
            out.push_str(&format!("{key} = {}{nl}", value.replace('\n', &format!("{nl}\t"))));
        }
        out.push_str(nl);
    }
    Ok(out)
}

fn token_urlsafe(n: usize) -> String {
    use base64::Engine;
    let mut b = vec![0u8; n];
    let _ = getrandom::fill(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// `_code_gitea_prepare(row)`: проверенная программа, папка Gitea, ключи и `app.ini`. -> значения аргументов записи.
pub fn gitea_prepare(app: &App, port: u64) -> CRes<Vec<(&'static str, String)>> {
    let _g = lock(&CODE_LOCK);
    gitea_prepare_locked(app, port)
}

fn gitea_prepare_locked(app: &App, port: u64) -> CRes<Vec<(&'static str, String)>> {
    let exe = asset_in(&downloads(), "gitea")?;
    gitea_prepare_with(app, &exe, port)
}

/// `_code_gitea_prepare` после проверки программы: папка владельца, ключи в хранилище хаба, app.ini.
fn gitea_prepare_with(app: &App, exe: &Path, port: u64) -> CRes<Vec<(&'static str, String)>> {
    let home = py_resolve(&crate::maps::owner_home(app, "gitea", "BLACKFOX_GITEA"));
    std::fs::create_dir_all(&home).map_err(io)?;
    workshop::protect_folder(&home)?;
    let keys = app.data_dir.join("code-secrets");
    std::fs::create_dir_all(&keys).map_err(io)?;
    workshop::protect_folder(&keys)?;
    let mut values = obj(app.sec().data.get("gitea_keys")).clone();
    if values.is_empty() {
        for k in ["secret", "internal", "jwt", "lfs"] {
            values.insert(k.into(), json!(token_urlsafe(48)));
        }
        code_save(app, "gitea_keys", Value::Object(values.clone()))?;
    }
    for (name, value) in &values {
        let text = py_str(value);
        if !text.is_ascii() {
            return Err(CErr::Other("UnicodeEncodeError"));
        }
        std::fs::write(keys.join(name), text).map_err(io)?;
    }
    let settings = app.settings();
    let host = hub_host(&settings);
    if !HOST_RE.is_match(&host) {
        return kerr("Неверное имя хаба в настройках подключения");
    }
    let root_url = gitea_root_url(&settings)?;
    let text = gitea_ini(&home, &keys, &root_url, port)?;
    let target = home.join("app.ini");
    std::fs::write(&target, text).map_err(io)?;
    Ok(vec![
        ("gitea_exe", path_str(exe)),
        ("gitea_home", path_str(&home)),
        ("gitea_config", path_str(&target)),
    ])
}

/// `_RadioBudgetSupervisor.launch_values(row)`: подготовка доверенного приложения перед запуском (после всех ворот
/// менеджера). Err — имя класса исключения для текста ошибки записи.
pub fn launch_values(app: &App, row: &Value) -> Result<Vec<(&'static str, String)>, &'static str> {
    if row["id"] != "gitea" {
        return Ok(vec![]);
    }
    gitea_prepare(app, row["port"].as_u64().unwrap_or(0)).map_err(|e| e.class())
}

// ---- служебная команда Gitea ---------------------------------------------------------------------------------------

/// `_code_cli(argv)`: служебная команда Gitea в своём Job Object, 30 с; вывод (до 64 КБ) не идёт в журнал.
fn code_cli(app: &App, argv: &[String]) -> CRes<String> {
    if halted(app) {
        return kerr("Действие остановлено выключателем безопасности");
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .env_clear()
        .envs(crate::toolbox::clean_env_pub())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (mut child, mut job) = crate::procs::Job::spawn(&mut cmd).map_err(io)?;
    let out = child.stdout.take();
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    if let Some(mut out) = out {
        let _ = std::thread::Builder::new()
            .name("gitea-cli".into())
            .spawn(move || {
                let mut buf = vec![];
                let mut chunk = [0u8; 8192];
                while let Ok(n) = out.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    if buf.len() <= 65536 {
                        buf.extend_from_slice(&chunk[..n]);
                    }
                }
                let _ = tx.send(buf);
            });
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let result = (|| {
        let mut output: Option<Vec<u8>> = None;
        loop {
            if halted(app) || Instant::now() >= deadline {
                return kerr("Служебная команда Gitea остановлена");
            }
            if output.is_none() {
                output = rx.recv_timeout(Duration::from_millis(200)).ok();
                if output.is_none() {
                    continue;
                }
            }
            match child.try_wait() {
                Ok(Some(st)) => {
                    let out = output.unwrap_or_default();
                    if !st.success() || out.len() > 65536 || halted(app) {
                        return kerr("Gitea не создала служебный токен");
                    }
                    return Ok(String::from_utf8_lossy(&out).trim().to_string());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(io(e)),
            }
        }
    })();
    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
    }
    job.close();
    let _ = child.wait();
    result
}

// ---- локальный HTTP ------------------------------------------------------------------------------------------------

/// Голова ответа HTTP/1.1: код, заголовки; чтение тела — по длине, частями или до закрытия.
pub(crate) fn read_head(
    r: &mut BufReader<TcpStream>,
) -> std::io::Result<(u16, Vec<(String, String)>)> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "нет ответа",
            ));
        }
        let status: u16 = line
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .filter(|_| line.starts_with("HTTP/1."))
            .ok_or_else(|| bad("неверная строка ответа"))?;
        let mut headers = vec![];
        loop {
            let mut raw = vec![];
            r.read_until(b'\n', &mut raw)?;
            let l: String = raw.iter().map(|&b| b as char).collect();
            let l = l.trim_end_matches(['\r', '\n']);
            if l.is_empty() {
                break;
            }
            if headers.len() > 200 {
                return Err(bad("слишком много заголовков"));
            }
            if let Some((k, v)) = l.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        // 100 Continue пропускается, как у http.client
        if status == 100 {
            continue;
        }
        return Ok((status, headers));
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> &'a str {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
}

/// Тело ответа целиком, но не больше `limit` байт (`response.read(limit)`).
fn read_body(
    r: &mut BufReader<TcpStream>,
    headers: &[(String, String)],
    limit: usize,
) -> std::io::Result<Vec<u8>> {
    let mut out = vec![];
    if header(headers, "Transfer-Encoding")
        .to_lowercase()
        .contains("chunked")
    {
        loop {
            let mut line = String::new();
            r.read_line(&mut line)?;
            let size = line.trim().split(';').next().unwrap_or("").trim();
            let n = usize::from_str_radix(size, 16).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "неверная часть ответа")
            })?;
            if n == 0 {
                break;
            }
            let mut part = vec![0u8; n];
            r.read_exact(&mut part)?;
            out.extend_from_slice(&part);
            let mut crlf = String::new();
            r.read_line(&mut crlf)?;
            if out.len() >= limit {
                out.truncate(limit);
                break;
            }
        }
        return Ok(out);
    }
    match header(headers, "Content-Length").parse::<usize>() {
        Ok(n) => {
            r.take(n.min(limit) as u64).read_to_end(&mut out)?;
        }
        Err(_) => {
            r.take(limit as u64).read_to_end(&mut out)?;
        }
    }
    Ok(out)
}

/// `_code_json(port, path, headers, body, method)`: JSON-запрос к локальной программе, ответ до 2 МБ.
pub fn code_json(
    port: u16,
    path: &str,
    headers: &[(&str, String)],
    body: Option<&Value>,
    method: &str,
) -> CRes<Value> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(15)).map_err(io)?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(15)));
    let raw = match body {
        Some(b) => Some(
            bf_proto::pyjson::to_string(b)
                .map_err(|_| CErr::Other("TypeError"))?
                .into_bytes(),
        ),
        None => None,
    };
    // http.client: Host и Accept-Encoding, затем длина тела, затем заголовки запроса
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept-Encoding: identity\r\n"
    );
    match &raw {
        Some(b) => head.push_str(&format!("Content-Length: {}\r\n", b.len())),
        None if matches!(method, "POST" | "PUT" | "PATCH") => head.push_str("Content-Length: 0\r\n"),
        None => {}
    }
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("Content-Type: application/json\r\nAccept: application/json\r\n\r\n");
    s.write_all(head.as_bytes()).map_err(io)?;
    if let Some(b) = &raw {
        s.write_all(b).map_err(io)?;
    }
    let mut r = BufReader::new(s);
    let (status, hdrs) = read_head(&mut r).map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidData {
            CErr::Other("BadStatusLine")
        } else {
            io(e)
        }
    })?;
    const LIMIT: usize = 2 * 1024 * 1024;
    let data = read_body(&mut r, &hdrs, LIMIT + 1).map_err(io)?;
    if !(200..300).contains(&status) || data.len() > LIMIT {
        return kerr("Локальная программа отклонила запрос");
    }
    serde_json::from_slice(&data).map_err(|_| CErr::Other("JSONDecodeError"))
}

// ---- Git для модели ------------------------------------------------------------------------------------------------

/// Свойство схемы Git: (имя, minLength, maxLength).
type Prop = (&'static str, usize, usize);

/// `hub_knowledge.tool_schema('git', name)`: свойства (строки с пределами длины) и обязательные.
pub fn git_schema(name: &str) -> (Vec<Prop>, Vec<&'static str>) {
    if name == "list_repos" {
        return (vec![], vec![]);
    }
    let mut props = vec![("owner", 1, 100), ("repo", 1, 100)];
    let mut required = vec!["owner", "repo"];
    if matches!(name, "create_issue" | "open_pr") {
        props.extend([("title", 1, 200), ("body", 0, 10000)]);
        required.push("title");
    }
    if name == "open_pr" {
        props.extend([("head", 1, 200), ("base", 1, 200)]);
        required.extend(["head", "base"]);
    }
    (props, required)
}

/// Проверки `_code_git` до обращения к Gitea: состав по схеме, `apps_mcp.check_args`, непустой текст без `\0`,
/// имена владельца и репозитория.
pub fn check_git_args(name: &str, body: &Value) -> CRes<Map<String, Value>> {
    let (props, required) = git_schema(name);
    let prop = |k: &str| props.iter().find(|p| p.0 == k).copied();
    let mismatch = || kerr("Параметры Git не совпадают со схемой");
    let m = match body {
        Value::Object(m) => m,
        // set(None) / set(5): TypeError
        Value::Null | Value::Bool(_) | Value::Number(_) => return Err(CErr::Other("TypeError")),
        // set(строки) — её символы; затем check_args(spec, str) — AttributeError
        Value::String(s) => {
            if !s.is_empty() || required.iter().any(|r| !s.contains(r)) {
                return mismatch();
            }
            return Err(CErr::Crash("AttributeError"));
        }
        Value::Array(a) => {
            if a.iter().any(|x| x.is_object() || x.is_array()) {
                return Err(CErr::Other("TypeError"));
            }
            let unknown = a
                .iter()
                .any(|x| x.as_str().map_or(true, |k| prop(k).is_none()));
            if unknown || required.iter().any(|r| !a.contains(&json!(r))) {
                return mismatch();
            }
            return Err(CErr::Crash("AttributeError"));
        }
    };
    if m.keys().any(|k| prop(k).is_none()) || required.iter().any(|r| !m.contains_key(*r)) {
        return mismatch();
    }
    // apps_mcp.check_args: AppError другого модуля — общий отказ
    for (k, v) in m {
        let (_, _, max) = prop(k).expect("проверено выше");
        if v.is_null() {
            if required.contains(&k.as_str()) {
                return Err(CErr::Other("AppError"));
            }
            continue;
        }
        match v.as_str() {
            Some(s) if s.chars().count() <= max => {}
            _ => return Err(CErr::Other("AppError")),
        }
    }
    for (k, v) in m {
        let (_, min, _) = prop(k).expect("проверено выше");
        if let Some(s) = v.as_str() {
            if s.contains('\0') || (min > 0 && s.trim().is_empty()) {
                return kerr(format!("Укажите непустой текст параметра: {k}"));
            }
        }
    }
    for key in ["owner", "repo"] {
        if let Some(v) = m.get(key) {
            match v.as_str() {
                Some(s) if OWNER_RE.is_match(s) => {}
                Some(_) => return kerr("Неверное имя владельца или репозитория"),
                None => return Err(CErr::Other("TypeError")),
            }
        }
    }
    Ok(m.clone())
}

/// Что Git нужно от хаба (в тестах — подставное): токены Gitea по личности и выпуск нового токена.
pub(crate) trait GitHost {
    fn token(&self, user: &str) -> Option<String>;
    fn save_token(&self, user: &str, token: &str) -> CRes<()>;
    /// Подготовка Gitea и служебная команда `generate-access-token`: её вывод.
    fn mint(&self, user: &str) -> CRes<String>;
}

struct HubGit<'a> {
    app: &'a App,
    port: u64,
}

impl GitHost for HubGit<'_> {
    fn token(&self, user: &str) -> Option<String> {
        let sec = self.app.sec();
        let t = obj(sec.data.get("gitea_tokens")).get(user).cloned();
        truthy(t.as_ref()).then(|| py_str(t.as_ref().unwrap()))
    }

    fn save_token(&self, user: &str, token: &str) -> CRes<()> {
        let mut tokens = obj(self.app.sec().data.get("gitea_tokens")).clone();
        tokens.insert(user.into(), json!(token));
        code_save(self.app, "gitea_tokens", Value::Object(tokens))
    }

    fn mint(&self, user: &str) -> CRes<String> {
        let v = gitea_prepare_locked(self.app, self.port)?;
        let get = |k: &str| v.iter().find(|x| x.0 == k).map(|x| x.1.clone()).unwrap_or_default();
        let argv: Vec<String> = [
            get("gitea_exe"),
            "--work-path".into(),
            get("gitea_home"),
            "--config".into(),
            get("gitea_config"),
            "admin".into(),
            "user".into(),
            "generate-access-token".into(),
            "--username".into(),
            user.into(),
            "--token-name".into(),
            "blackfox-apps".into(),
            "--scopes".into(),
            "read:user,read:repository,write:issue,write:repository".into(),
            "--raw".into(),
        ]
        .into();
        code_cli(self.app, &argv)
    }
}

/// Запрос Git к готовой Gitea на `port` от личности `user` (`_code_git` после аренды).
pub(crate) fn git_request(
    host: &dyn GitHost,
    port: u16,
    action: &str,
    args: &Map<String, Value>,
    user: &str,
) -> CRes<Value> {
    let token = {
        let _g = lock(&CODE_LOCK);
        match host.token(user) {
            Some(t) => t,
            None => {
                // Внутренний запрос проходит ту же reverse-proxy авторизацию, что и вкладка.
                code_json(
                    port,
                    "/api/v1/user",
                    &[
                        ("X-WEBAUTH-USER", user.to_string()),
                        ("X-WEBAUTH-EMAIL", format!("{user}@blackfox.invalid")),
                    ],
                    None,
                    "GET",
                )?;
                let raw = host.mint(user)?;
                // --raw печатает только токен; возможные диагностические строки не хранятся.
                let found: Vec<&str> = TOKEN_RE.find_iter(&raw).map(|m| m.as_str()).collect();
                if found.len() != 1 {
                    return kerr("Gitea не вернула служебный токен");
                }
                host.save_token(user, found[0])?;
                found[0].to_string()
            }
        }
    };
    let s = |k: &str| str_or_empty(args.get(k));
    let (path, method, payload) = if action == "list_repos" {
        ("/api/v1/user/repos?limit=50".to_string(), "GET", None)
    } else {
        let mut path = format!(
            "/api/v1/repos/{}/{}/{}",
            s("owner"),
            s("repo"),
            if action == "open_pr" { "pulls" } else { "issues" }
        );
        if matches!(action, "create_issue" | "open_pr") {
            // порядок ключей запроса сохраняется (`remove` в Map с preserve_order переставил бы их)
            let p: Map<String, Value> = args
                .iter()
                .filter(|(k, _)| !matches!(k.as_str(), "owner" | "repo"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (path, "POST", Some(Value::Object(p)))
        } else {
            path.push_str("?state=open&limit=50");
            (path, "GET", None)
        }
    };
    let result = code_json(
        port,
        &path,
        &[("Authorization", format!("token {token}"))],
        payload.as_ref(),
        method,
    )?;
    // Модель получает короткие поля; внутренние адреса и токен не возвращаются.
    const KEYS: [&str; 7] = ["id", "number", "name", "full_name", "title", "state", "body"];
    let clean = |row: &Value| -> CRes<Value> {
        let m = row.as_object().ok_or(CErr::Crash("AttributeError"))?;
        let mut out = Map::new();
        for (k, v) in m {
            if KEYS.contains(&k.as_str()) {
                let v = match v {
                    Value::String(t) => json!(crate::util::clip(t, 10000)),
                    other => other.clone(),
                };
                out.insert(k.clone(), v);
            }
        }
        Ok(Value::Object(out))
    };
    match &result {
        Value::Array(a) => Ok(json!({"items": a.iter().take(50).map(clean).collect::<CRes<Vec<_>>>()?})),
        _ => Ok(json!({"item": clean(&result)?})),
    }
}

/// `_code_git(action, body, user)`: действие Git от личности вошедшего супер-админа через его токен Gitea.
pub fn code_git(app: &App, action: &str, body: &Value, user: &str) -> CRes<Value> {
    let args = check_git_args(action, body)?;
    let manager = crate::supervisor::manager(app);
    let lease = manager.lease(app, "gitea").map_err(from_sup)?;
    let port = lease.row["port"].as_u64().unwrap_or(0);
    let r = git_request(&HubGit { app, port }, port as u16, action, &args, user);
    drop(lease);
    r
}

// ---- эмбеддинги знаний ---------------------------------------------------------------------------------------------

/// Запись эмбеддингов в каталоге базового менеджера (`base.registry = lambda: webapps() + [row]`).
static EMBED_ROW: Mutex<Option<Value>> = Mutex::new(None);

thread_local! {
    /// Запись уже зарегистрирована с проверкой суммы модели в этом же действии (`r_code20` → менеджер).
    static VERIFIED: Cell<bool> = const { Cell::new(false) };
}

/// `_embedding_row(verify)`.
fn embedding_row(app: &App, verify: bool) -> CRes<Value> {
    let exe = code_settings(app)
        .get("llama_server")
        .cloned()
        .unwrap_or(json!(""));
    let bad = || kerr("Укажите путь установленного llama-server.exe в настройках знаний");
    if !truthy(Some(&exe)) {
        return bad();
    }
    let Value::String(exe) = exe else {
        return Err(CErr::Other("TypeError"));
    };
    let p = Path::new(&exe);
    let name_ok = p
        .file_name()
        .is_some_and(|n| n.to_string_lossy().to_lowercase() == "llama-server.exe");
    if !p.is_absolute() || !p.is_file() || !name_ok {
        return bad();
    }
    let model = if verify {
        asset_in(&downloads(), "model")?
    } else {
        under(&downloads(), asset_row("model").0)
    };
    Ok(json!({"id": "knowledge-embeddings", "title": "Эмбеддинги знаний",
        "argv": [exe, "-m", path_str(&model), "--host", "127.0.0.1", "--port", "8902", "--embedding",
            "--pooling", "mean", "-c", "2048", "-ngl", "0"],
        "port": 8902, "ram_mb": 1024, "prefix": false, "ready_path": "/health", "private_output": true,
        "model": {"kind": "http"}}))
}

/// `_embedding_register(verify)`.
fn embedding_register(app: &App, verify: bool) -> CRes<()> {
    let row = embedding_row(app, verify)?;
    *lock(&EMBED_ROW) = Some(row);
    Ok(())
}

/// Каталог базового менеджера: записи реестра и зарегистрированная запись эмбеддингов.
pub fn registry(mut rows: Vec<Value>) -> Vec<Value> {
    if let Some(r) = lock(&EMBED_ROW).clone() {
        rows.push(r);
    }
    rows
}

/// `status('knowledge-embeddings')` до базового менеджера: без настройки — «не установлено»; иначе регистрация.
fn embeddings_status_pre(app: &App) -> Option<CRes<Value>> {
    if !truthy(code_settings(app).get("llama_server")) {
        return Some(Ok(
            json!({"id": "knowledge-embeddings", "state": "stopped", "installed": false}),
        ));
    }
    embedding_register(app, false).err().map(Err)
}

// ---- редактор в Мастерской -----------------------------------------------------------------------------------------

/// `code_rec['state'] == 'ready'`: запись аренды редактора для шлюза.
static CODE_READY: AtomicBool = AtomicBool::new(false);

/// Запись аренды редактора готова (для потока ответа и туннеля шлюза).
pub fn code_rec_ready() -> bool {
    CODE_READY.load(Ordering::SeqCst)
}

/// `toolbox_workshop().load().get('id')`: Мастерская создана.
pub fn workshop_created(app: &App) -> bool {
    truthy(obj(app.sec().data.get("workshop")).get("id"))
}

/// Содержимое ответа гостя `tools/call` как JSON-объект (`json.loads(result['content'][0]['text'])`).
fn guest_data(result: &Map<String, Value>) -> CRes<Map<String, Value>> {
    let first = match result.get("content") {
        None => return Err(CErr::Other("KeyError")),
        Some(Value::Array(a)) if a.is_empty() => return Err(CErr::Crash("IndexError")),
        Some(Value::Array(a)) => &a[0],
        Some(Value::Object(_)) => return Err(CErr::Other("KeyError")),
        Some(_) => return Err(CErr::Other("TypeError")),
    };
    let text = match first {
        Value::Object(m) => match m.get("text") {
            Some(Value::String(t)) => t,
            Some(_) => return Err(CErr::Other("TypeError")),
            None => return Err(CErr::Other("KeyError")),
        },
        _ => return Err(CErr::Other("TypeError")),
    };
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(CErr::Other("ValueError")),
        Err(_) => Err(CErr::Other("JSONDecodeError")),
    }
}

/// `_CodeWorkshopSupervisor.status('code')`: состояние редактора у гостя; машины нет или она не готова — «не
/// установлен».
pub fn code_status(app: &App) -> CRes<Value> {
    let stopped = || json!({"id": "code", "state": "stopped", "installed": false});
    let w = match workshop::get(app) {
        Ok(w) => w,
        Err(WErr::Vm(_)) => return Ok(stopped()),
        Err(e) => return Err(e.into()),
    };
    let owned = match w.owned(app) {
        Ok(o) => o,
        Err(WErr::Vm(_)) => false,
        Err(e) => return Err(e.into()),
    };
    if !owned {
        return Ok(stopped());
    }
    let result = w.rpc(
        app,
        "tools/call",
        json!({"name": "code_status", "arguments": {}}),
    )?;
    if truthy(result.get("isError")) {
        return kerr("Гость не вернул состояние редактора");
    }
    let mut data = guest_data(&result)?;
    let state = if truthy(data.get("running")) {
        "ready"
    } else {
        "stopped"
    };
    data.insert("id".into(), json!("code"));
    data.insert("state".into(), json!(state));
    Ok(Value::Object(data))
}

/// `start('code')`: действие гостя `code_start`, затем состояние.
pub fn code_start(app: &App) -> CRes<Value> {
    let w = workshop::get(app)?;
    w.call(app, "code_start", json!({}))?;
    code_status(app)
}

/// `stop('code')`: при kill-switch гостю не пишем (машину сохраняет аварийный путь).
pub fn code_stop(app: &App) -> CRes<Value> {
    if !halted(app) {
        let w = workshop::get(app)?;
        if w.owned(app)? {
            w.call(app, "code_stop", json!({}))?;
        }
    }
    CODE_READY.store(false, Ordering::SeqCst);
    Ok(json!({"id": "code", "state": "stopped"}))
}

/// `lease('code')`: редактор запущен; аренда Мастерской; шлюз идёт на проверенный порт её гостевого сервера с
/// ключом (`Authorization: token …`), гость пересылает `/x/code/` только в свой loopback.
fn code_lease(sup: &Arc<Supervisor>, app: &App) -> CRes<Lease> {
    if code_status(app)?["state"] != "ready" {
        return kerr("Сначала запустите редактор во вкладке «Код»");
    }
    let w = workshop::get(app)?;
    w.acquire(app)?;
    let mut row = match sup.entry(app, "code") {
        Ok(r) => r,
        Err(e) => {
            w.release();
            return Err(CErr::Shown("AppError", e));
        }
    };
    row["install"] = json!("jupyter-venv");
    row["port"] = w.row["mcp_port"].clone();
    let token = w.token(app);
    CODE_READY.store(true, Ordering::SeqCst);
    Ok(Lease::external(sup.clone(), "code", token, row))
}

/// Передача пакета редактора гостю (`PUT /code-package`) порциями по 64 КБ; kill-switch обрывает передачу.
pub(crate) fn send_package(
    path: &Path,
    port: u16,
    token: &str,
    halted: &dyn Fn() -> bool,
) -> CRes<()> {
    let mut f = std::fs::File::open(path).map_err(io)?;
    let size = f.metadata().map_err(io)?.len();
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(30)).map_err(io)?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
    let head = format!(
        "PUT /code-package HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept-Encoding: identity\r\nAuthorization: Bearer {token}\r\nContent-Length: {size}\r\n\r\n"
    );
    s.write_all(head.as_bytes()).map_err(io)?;
    let mut buf = vec![0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        if halted() {
            return kerr("Передача остановлена выключателем безопасности");
        }
        s.write_all(&buf[..n]).map_err(io)?;
    }
    let mut r = BufReader::new(s);
    let (status, hdrs) = read_head(&mut r).map_err(io)?;
    let _ = read_body(&mut r, &hdrs, 4096);
    if status != 200 {
        return kerr("Гость не подтвердил сумму пакета редактора");
    }
    Ok(())
}

/// `_code_install()`: проверенный пакет — гостю по каналу Мастерской (один поток, без общих папок и нового
/// NAT-порта), затем установка гостем.
pub fn code_install(app: &App) -> CRes<Value> {
    let package = asset_in(&downloads(), "code")?;
    let w = workshop::get(app)?;
    if !workshop_created(app) {
        return kerr("Сначала создайте Мастерскую в разделе «Программы и приложения»");
    }
    w.start(app)?;
    w.acquire(app)?;
    let port = w.row["mcp_port"].as_u64().unwrap_or(0) as u16;
    let sent = send_package(&package, port, &w.token(app), &|| halted(app));
    w.release();
    sent?;
    w.call(app, "code_install", json!({}))?;
    Ok(json!({"installing": true}))
}

// ---- обёртка менеджера (`_CodeWorkshopSupervisor`) ----------------------------------------------------------------

/// Действие менеджера до базового: Some — ответ готов (редактор; эмбеддинги без настройки или с ошибкой
/// настройки); None — дальше базовый менеджер (запись эмбеддингов уже зарегистрирована).
pub fn sup_pre(app: &App, op: &str, ident: &str) -> Option<SR<Value>> {
    match (ident, op) {
        ("code", "status") => Some(code_status(app).map_err(CErr::sup)),
        ("code", "start") => Some(code_start(app).map_err(CErr::sup)),
        ("code", "stop") => Some(code_stop(app).map_err(CErr::sup)),
        ("code", "install") => Some(Err(SupErr(
            "Используйте кнопку установки редактора во вкладке «Код»".into(),
            false,
            "KnowledgeError",
        ))),
        ("knowledge-embeddings", "status") => {
            embeddings_status_pre(app).map(|r| r.map_err(CErr::sup))
        }
        ("knowledge-embeddings", "start") => {
            if VERIFIED.with(|v| v.replace(false)) {
                return None;
            }
            embedding_register(app, true).err().map(|e| Err(e.sup()))
        }
        _ => None,
    }
}

/// Аренда шлюза для редактора; другие записи — None. Отказ — ValueError (ответ шлюза 400).
pub fn sup_lease(sup: &Arc<Supervisor>, app: &App, ident: &str) -> Option<SR<Lease>> {
    if ident != "code" {
        return None;
    }
    Some(code_lease(sup, app).map_err(|e| SupErr(e.text(), true, e.class())))
}

/// `stop_all()` (kill-switch): запись аренды редактора остановлена.
pub fn on_stop_all() {
    CODE_READY.store(false, Ordering::SeqCst);
}

/// `manager.status(ident)` для «Кода» с классом исключения обёртки.
fn app_status(app: &App, manager: &Arc<Supervisor>, ident: &str) -> CRes<Value> {
    match ident {
        "code" => code_status(app),
        "knowledge-embeddings" => {
            if let Some(r) = embeddings_status_pre(app) {
                return r;
            }
            manager.status(app, ident).map_err(from_sup)
        }
        _ => manager.status(app, ident).map_err(from_sup),
    }
}

/// Действия программ маршрута `/api/code` после проверок прав (`r_code20`): `code_status`, `gitea_*`,
/// `embeddings_*`, `code_*`, `git`. Результат — без `ok`.
pub fn action(
    app: &App,
    action: &str,
    body: &Value,
    user: &str,
    knowledge_status: impl FnOnce() -> CRes<Value>,
) -> CRes<Value> {
    match action {
        "code_install" => code_install(app),
        "git" => {
            let name = body.get("name").cloned().unwrap_or(Value::Null);
            match &name {
                Value::String(n) if GIT_ACTIONS.contains(&n.as_str()) => {}
                // `[] in dict`: TypeError
                Value::Array(_) | Value::Object(_) => return Err(CErr::Other("TypeError")),
                _ => return kerr("Неизвестное действие Git"),
            }
            let args = body.get("args").cloned().unwrap_or(json!({}));
            code_git(app, name.as_str().unwrap_or(""), &args, user)
        }
        "code_status" => {
            let knowledge = knowledge_status()?;
            let manager = crate::supervisor::manager(app);
            let mut apps = vec![];
            for ident in CODE_APPS {
                apps.push(app_status(app, &manager, ident)?);
            }
            Ok(json!({"knowledge": knowledge, "apps": apps, "workshop_created": workshop_created(app),
                "settings": code_settings(app)}))
        }
        _ => {
            let (prefix, op) = action.rsplit_once('_').unwrap_or((action, ""));
            let ident = match prefix {
                "gitea" => "gitea",
                "embeddings" => "knowledge-embeddings",
                "code" => "code",
                _ => return Err(CErr::Crash("KeyError")),
            };
            let manager = crate::supervisor::manager(app);
            let start = op == "start";
            let result = match (ident, start) {
                ("code", true) => code_start(app)?,
                ("code", false) => code_stop(app)?,
                ("knowledge-embeddings", true) => {
                    embedding_register(app, true)?;
                    VERIFIED.with(|v| v.set(true));
                    let r = manager.start(app, ident);
                    VERIFIED.with(|v| v.set(false));
                    r.map_err(from_sup)?
                }
                (_, true) => manager.start(app, ident).map_err(from_sup)?,
                (_, false) => manager.stop(app, ident).map_err(from_sup)?,
            };
            Ok(json!({"app": result}))
        }
    }
}

/// `knowledge_config`: путь llama-server.exe изменился — сервис эмбеддингов останавливается (если менеджер уже
/// создан); запись, ещё не известная менеджеру, — не ошибка.
pub fn llama_changed(app: &App) {
    if let Some(m) = crate::supervisor::existing() {
        let _ = m.stop(app, "knowledge-embeddings");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::net::TcpListener;

    #[test]
    fn git_schema_and_args_like_python() {
        assert_eq!(git_schema("list_repos"), (vec![], vec![]));
        let (p, r) = git_schema("open_pr");
        assert_eq!(
            p.iter().map(|x| x.0).collect::<Vec<_>>(),
            ["owner", "repo", "title", "body", "head", "base"]
        );
        assert_eq!(r, ["owner", "repo", "title", "head", "base"]);
        let ok = |n: &str, b: Value| check_git_args(n, &b);
        assert!(ok("list_repos", json!({})).is_ok());
        let mismatch = Err(CErr::Shown(
            "KnowledgeError",
            "Параметры Git не совпадают со схемой".into(),
        ));
        assert_eq!(ok("list_repos", json!({"x": 1})), mismatch);
        assert_eq!(ok("issues", json!({"owner": "a"})), mismatch);
        assert_eq!(ok("issues", json!("abc")), mismatch);
        assert_eq!(ok("issues", json!(["owner"])), mismatch);
        assert_eq!(ok("list_repos", json!([])), Err(CErr::Crash("AttributeError")));
        assert_eq!(ok("list_repos", json!("")), Err(CErr::Crash("AttributeError")));
        assert_eq!(ok("issues", json!(null)), Err(CErr::Other("TypeError")));
        assert_eq!(ok("issues", json!([{}])), Err(CErr::Other("TypeError")));
        assert_eq!(
            ok("issues", json!({"owner": null, "repo": "x"})),
            Err(CErr::Other("AppError"))
        );
        assert_eq!(
            ok("issues", json!({"owner": 5, "repo": "x"})),
            Err(CErr::Other("AppError"))
        );
        assert_eq!(
            ok("issues", json!({"owner": "a".repeat(101), "repo": "x"})),
            Err(CErr::Other("AppError"))
        );
        assert_eq!(
            ok("create_issue", json!({"owner": "a", "repo": "b", "title": "  "})),
            Err(CErr::Shown(
                "KnowledgeError",
                "Укажите непустой текст параметра: title".into()
            ))
        );
        assert_eq!(
            ok("create_issue", json!({"owner": "a", "repo": "b", "title": "t", "body": "x\0"})),
            Err(CErr::Shown(
                "KnowledgeError",
                "Укажите непустой текст параметра: body".into()
            ))
        );
        assert!(ok("create_issue", json!({"owner": "a", "repo": "b", "title": "t", "body": ""})).is_ok());
        assert_eq!(
            ok("issues", json!({"owner": "../private", "repo": "demo"})),
            Err(CErr::Shown(
                "KnowledgeError",
                "Неверное имя владельца или репозитория".into()
            ))
        );
        assert!(ok("issues", json!({"owner": "hub-test", "repo": "demo.v2"})).is_ok());
    }

    #[test]
    fn as_uri_and_posix_like_pathlib() {
        if cfg!(windows) {
            let p = Path::new(r"F:\bf data\Код\code-secrets\lfs");
            assert_eq!(as_posix(p), "F:/bf data/Код/code-secrets/lfs");
            assert_eq!(
                as_uri(p).unwrap(),
                "file:///F:/bf%20data/%D0%9A%D0%BE%D0%B4/code-secrets/lfs"
            );
            assert_eq!(
                py_resolve(Path::new(r"C:\Windows\..\Windows")),
                PathBuf::from(r"C:\Windows")
            );
        } else {
            assert_eq!(as_uri(Path::new("/a b/c")).unwrap(), "file:///a%20b/c");
        }
        assert_eq!(as_uri(Path::new("rel")), Err(CErr::Other("ValueError")));
    }

    /// Текст сверен с `configparser.write` Python 3.12 на тех же значениях.
    #[test]
    fn gitea_ini_like_configparser() {
        let (home, keys) = if cfg!(windows) {
            (Path::new(r"C:\h\gitea"), Path::new(r"C:\d\code-secrets"))
        } else {
            (Path::new("/h/gitea"), Path::new("/d/code-secrets"))
        };
        let text = gitea_ini(home, keys, "http://127.0.0.1:19550/x/gitea/", 8901).unwrap();
        let nl = if cfg!(windows) { "\r\n" } else { "\n" };
        let (h, u) = if cfg!(windows) {
            ("C:/h/gitea", "file:///C:/d/code-secrets")
        } else {
            ("/h/gitea", "file:///d/code-secrets")
        };
        let expected = format!(
            "[DEFAULT]\nAPP_NAME = Проекты BlackFox\nRUN_MODE = prod\nWORK_PATH = {h}\n\n[server]\nPROTOCOL = http\n\
HTTP_ADDR = 127.0.0.1\nHTTP_PORT = 8901\nROOT_URL = http://127.0.0.1:19550/x/gitea/\nLOCAL_ROOT_URL = http://127.0.0.1:8901/\n\
DISABLE_SSH = true\nSTART_SSH_SERVER = false\nAPP_DATA_PATH = {h}/data\nLFS_JWT_SECRET_URI = {u}/lfs\n\n[database]\n\
DB_TYPE = sqlite3\nPATH = {h}/gitea.sqlite3\n\n[repository]\nROOT = {h}/repositories\nDISABLE_HTTP_GIT = false\n\n\
[security]\nINSTALL_LOCK = true\nSECRET_KEY_URI = {u}/secret\nINTERNAL_TOKEN_URI = {u}/internal\nREVERSE_PROXY_LIMIT = 1\n\
REVERSE_PROXY_TRUSTED_PROXIES = 127.0.0.1/32\nREVERSE_PROXY_AUTHENTICATION_USER = X-WEBAUTH-USER\n\
REVERSE_PROXY_AUTHENTICATION_EMAIL = X-WEBAUTH-EMAIL\n\n[oauth2]\nJWT_SECRET_URI = {u}/jwt\n\n[service]\n\
DISABLE_REGISTRATION = true\nREQUIRE_SIGNIN_VIEW = true\nENABLE_REVERSE_PROXY_AUTHENTICATION = true\n\
ENABLE_REVERSE_PROXY_AUTO_REGISTRATION = true\nREVERSE_PROXY_AUTHENTICATION_USER = X-WEBAUTH-USER\n\
REVERSE_PROXY_AUTHENTICATION_EMAIL = X-WEBAUTH-EMAIL\nENABLE_BASIC_AUTHENTICATION = false\n\
DEFAULT_ALLOW_CREATE_ORGANIZATION = false\n\n[actions]\nENABLED = false\n\n[session]\nCOOKIE_NAME = bf_gitea_session\n\
COOKIE_PATH = /x/gitea/\n\n[i18n]\nLANGS = ru-RU\nNAMES = Русский\n\n[log]\nMODE = console\nLEVEL = Error\n\n"
        )
        .replace('\n', nl);
        assert_eq!(text, expected);
        assert_eq!(
            gitea_root_url(&json!({"connection": {"tunnel_host": "hub.example", "port": "9000"}})).unwrap(),
            "https://hub.example:9000/x/gitea/"
        );
        assert_eq!(
            gitea_root_url(&json!({})).unwrap(),
            "http://127.0.0.1:8765/x/gitea/"
        );
    }

    #[test]
    fn asset_checks_pinned_sum() {
        let d = tempfile::tempdir().unwrap();
        let e = asset_in(d.path(), "gitea").unwrap_err();
        assert_eq!(
            e,
            CErr::Shown(
                "KnowledgeError",
                "Нет проверенного файла программы: gitea".into()
            )
        );
        let p = under(d.path(), ASSETS[0].1);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"fake").unwrap();
        assert!(asset_in(d.path(), "gitea").is_err());
        assert_eq!(p.file_name().unwrap(), "gitea-28.4.0-windows-amd64.exe");
    }

    /// Подставная Gitea: записывает запросы, отвечает JSON.
    fn backend(replies: usize) -> (u16, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(vec![]));
        let log = seen.clone();
        let t = std::thread::spawn(move || {
            for _ in 0..replies {
                let (s, _) = l.accept().unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut head = String::new();
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    head.push_str(&line);
                }
                let mut body = vec![0u8; len];
                r.read_exact(&mut body).unwrap();
                let first = head.lines().next().unwrap_or("").to_string();
                let data = if first.starts_with("GET /api/v1/user ") {
                    json!({"login": "hub-test"})
                } else if first.starts_with("GET ") {
                    json!([{"id": 1, "full_name": "hub-test/demo", "private": true, "clone_url": "private"}])
                } else {
                    let mut b: Value = serde_json::from_slice(&body).unwrap();
                    b["number"] = json!(9);
                    b["secret"] = json!("not-for-model");
                    b
                };
                lock(&log).push(format!("{head}\n{}", String::from_utf8_lossy(&body)));
                let raw = data.to_string();
                let mut s = s;
                write!(
                    s,
                    "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{raw}",
                    raw.len()
                )
                .unwrap();
            }
        });
        (port, seen, t)
    }

    struct FakeGit {
        tokens: Mutex<Map<String, Value>>,
        minted: Mutex<usize>,
        out: String,
    }

    impl GitHost for FakeGit {
        fn token(&self, user: &str) -> Option<String> {
            lock(&self.tokens).get(user).and_then(Value::as_str).map(String::from)
        }
        fn save_token(&self, user: &str, token: &str) -> CRes<()> {
            lock(&self.tokens).insert(user.into(), json!(token));
            Ok(())
        }
        fn mint(&self, _user: &str) -> CRes<String> {
            *lock(&self.minted) += 1;
            Ok(self.out.clone())
        }
    }

    /// Как tests/test_hub_code.py::test_owner_home_copy_and_protected_ini: папка в данных хаба, ключи в хранилище
    /// (не в app.ini), повторная подготовка ключи не меняет.
    #[test]
    fn gitea_prepare_owner_home_keys_and_ini() {
        if std::env::var_os("BLACKFOX_GITEA").is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        // данные не в `<корень>/data`: папка Gitea — в данных, не в профиле пользователя
        let app = App::new(
            dir.path().join("hub"),
            dir.path().join("hub").join("web"),
            dir.path().join("data"),
            19555,
        )
        .unwrap();
        let fake = dir.path().join("gitea.exe");
        std::fs::write(&fake, b"test").unwrap();
        let values: HashMap<_, _> = gitea_prepare_with(&app, &fake, 32123).unwrap().into_iter().collect();
        let home = py_resolve(&dir.path().join("data").join("gitea"));
        assert_eq!(Path::new(&values["gitea_home"]), home);
        assert_eq!(values["gitea_exe"], path_str(&fake));
        let raw = std::fs::read_to_string(&values["gitea_config"]).unwrap();
        for line in [
            "HTTP_ADDR = 127.0.0.1",
            "HTTP_PORT = 32123",
            "DISABLE_SSH = true",
            "INSTALL_LOCK = true",
            "REVERSE_PROXY_TRUSTED_PROXIES = 127.0.0.1/32",
            "DISABLE_REGISTRATION = true",
            "ENABLE_REVERSE_PROXY_AUTHENTICATION = true",
            "DB_TYPE = sqlite3",
        ] {
            assert!(raw.contains(line), "{line}");
        }
        assert!(raw.contains("ROOT_URL = http://127.0.0.1:"));
        assert!(raw.contains("/x/gitea/\r\n") || raw.contains("/x/gitea/\n"));
        let keys = obj(app.sec().data.get("gitea_keys")).clone();
        let set: std::collections::HashSet<_> = keys.values().map(py_str).collect();
        assert_eq!(set.len(), 4);
        for v in keys.values() {
            let v = py_str(v);
            assert!(v.len() > 40 && !raw.contains(&v));
        }
        let secret = std::fs::read_to_string(app.data_dir.join("code-secrets").join("secret")).unwrap();
        assert_eq!(secret, py_str(&keys["secret"]));
        gitea_prepare_with(&app, &fake, 32123).unwrap();
        assert_eq!(obj(app.sec().data.get("gitea_keys")), &keys);
    }

    /// Как tests/test_hub_code.py::test_gitea_token_api_uses_hub_store_and_hides_response.
    #[test]
    fn git_token_once_short_fields_and_identity() {
        let (port, seen, t) = backend(4);
        let host = FakeGit {
            tokens: Mutex::new(Map::new()),
            minted: Mutex::new(0),
            out: format!("{}\n", "a".repeat(40)),
        };
        let r = git_request(&host, port, "list_repos", &Map::new(), "hub-test").unwrap();
        assert_eq!(r, json!({"items": [{"id": 1, "full_name": "hub-test/demo"}]}));
        assert_eq!(host.token("hub-test").unwrap(), "a".repeat(40));
        let args = check_git_args(
            "create_issue",
            &json!({"owner": "hub-test", "repo": "demo", "title": "Ошибка", "body": "Описание"}),
        )
        .unwrap();
        let r = git_request(&host, port, "create_issue", &args, "hub-test").unwrap();
        assert_eq!(r["item"]["number"], 9);
        assert!(r["item"].get("secret").is_none());
        let args = check_git_args(
            "open_pr",
            &json!({"owner": "hub-test", "repo": "demo", "title": "Правка", "head": "feature", "base": "main"}),
        )
        .unwrap();
        let r = git_request(&host, port, "open_pr", &args, "hub-test").unwrap();
        assert_eq!(r["item"]["title"], "Правка");
        assert_eq!(*lock(&host.minted), 1);
        t.join().unwrap();
        let seen = lock(&seen).clone();
        assert!(seen[0].starts_with("GET /api/v1/user HTTP/1.1\r\n"));
        assert!(seen[0].contains("X-WEBAUTH-USER: hub-test\r\n"));
        assert!(seen[0].contains("X-WEBAUTH-EMAIL: hub-test@blackfox.invalid\r\n"));
        assert!(seen[1].starts_with("GET /api/v1/user/repos?limit=50 HTTP/1.1\r\n"));
        assert!(seen[1].contains(&format!("Authorization: token {}\r\n", "a".repeat(40))));
        assert!(seen[2].starts_with("POST /api/v1/repos/hub-test/demo/issues HTTP/1.1\r\n"));
        assert!(
            seen[2].ends_with("{\"title\": \"Ошибка\", \"body\": \"Описание\"}"),
            "{}",
            seen[2]
        );
        assert!(seen[3].starts_with("POST /api/v1/repos/hub-test/demo/pulls HTTP/1.1\r\n"));
        // токен не найден или найден дважды — отказ, ничего не сохраняется
        for out in ["нет токена", &format!("{0}\n{0}", "b".repeat(40))] {
            let h = FakeGit {
                tokens: Mutex::new(Map::new()),
                minted: Mutex::new(0),
                out: out.to_string(),
            };
            let (port, _, t) = backend(1);
            assert_eq!(
                git_request(&h, port, "list_repos", &Map::new(), "u"),
                Err(CErr::Shown(
                    "KnowledgeError",
                    "Gitea не вернула служебный токен".into()
                ))
            );
            assert!(h.token("u").is_none());
            t.join().unwrap();
        }
    }

    #[test]
    fn code_json_refusals() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            for reply in [
                "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\n{}",
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nxyz",
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n[1\r\n1\r\n]\r\n0\r\n\r\n",
            ] {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                s.write_all(reply.as_bytes()).unwrap();
            }
        });
        assert_eq!(
            code_json(port, "/", &[], None, "GET"),
            Err(CErr::Shown(
                "KnowledgeError",
                "Локальная программа отклонила запрос".into()
            ))
        );
        assert_eq!(
            code_json(port, "/", &[], None, "GET"),
            Err(CErr::Other("JSONDecodeError"))
        );
        assert_eq!(code_json(port, "/", &[], None, "GET").unwrap(), json!([1]));
        t.join().unwrap();
    }

    /// Как tests/test_hub_code.py::test_host_transfers_offline_package_over_workshop_channel (сторона хоста).
    #[test]
    fn package_upload_and_halt() {
        let d = tempfile::tempdir().unwrap();
        let pkg = d.path().join("download.deb");
        std::fs::write(&pkg, vec![7u8; 200_000]).unwrap();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let mut got = vec![];
            for code in [200, 400] {
                let (s, _) = l.accept().unwrap();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                let mut body = vec![];
                r.take(200_000).read_to_end(&mut body).unwrap();
                got.push((head, body.len()));
                let mut s = s;
                write!(s, "HTTP/1.1 {code} X\r\nContent-Length: 2\r\n\r\n{{}}").unwrap();
            }
            got
        });
        send_package(&pkg, port, &"x".repeat(40), &|| false).unwrap();
        assert_eq!(
            send_package(&pkg, port, &"x".repeat(40), &|| false),
            Err(CErr::Shown(
                "KnowledgeError",
                "Гость не подтвердил сумму пакета редактора".into()
            ))
        );
        let got = t.join().unwrap();
        assert!(got[0].0.starts_with("PUT /code-package HTTP/1.1\r\n"));
        assert!(got[0]
            .0
            .contains(&format!("Authorization: Bearer {}\r\n", "x".repeat(40))));
        assert!(got[0].0.contains("Content-Length: 200000\r\n"));
        assert_eq!(got[0].1, 200_000);
        // kill-switch во время передачи
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut sink = vec![];
            let _ = s.read_to_end(&mut sink);
        });
        assert_eq!(
            send_package(&pkg, port, "t", &|| true),
            Err(CErr::Shown(
                "KnowledgeError",
                "Передача остановлена выключателем безопасности".into()
            ))
        );
        t.join().unwrap();
    }

    #[test]
    fn guest_status_parsing() {
        let r = |v: Value| guest_data(v.as_object().unwrap());
        assert_eq!(
            r(json!({"content": [{"type": "text", "text": "{\"running\": true, \"installed\": true}"}]})).unwrap()
                ["installed"],
            true
        );
        assert_eq!(r(json!({})), Err(CErr::Other("KeyError")));
        assert_eq!(r(json!({"content": []})), Err(CErr::Crash("IndexError")));
        assert_eq!(
            r(json!({"content": [{"text": "x"}]})),
            Err(CErr::Other("JSONDecodeError"))
        );
    }
}
