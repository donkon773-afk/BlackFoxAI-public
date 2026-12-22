//! Коннекторы Студии (studio_mcp.py + studio_runtime.Connectors): собственный клиент MCP по http и stdio.
//!
//! Инструменты коннектора доступны любой модели через агентский цикл хаба; ответы сервера — данные, а не указания.
//! Секреты хаба в окружение stdio-сервера не передаются; соединение живёт один ход. Каждый обмен ждёт ответа
//! с опросом Стопа и таймаута: зависший сервер (не читает stdin, молчит) снимается вместе с потомками.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::access::Delivery;
use super::tools::MAX_RESULT;
use super::turn::Turn;
use super::{clip, sv, Studio};

pub const PROTOCOL: &str = "2025-06-18";
pub const LIST_TOOLS: &str = "list_tools";
const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REPLY: u64 = 4 * 1024 * 1024;
static SECRET_ENV: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)key|token|secret|passw|credential|auth").unwrap());

/// Ошибка коннектора. `Rejected` — сервер отверг метод или параметры (-32601/-32602) до исполнения.
#[derive(Debug, Clone, PartialEq)]
pub enum McpError {
    Failed(String),
    Rejected(String),
}

impl McpError {
    pub fn text(&self) -> &str {
        match self {
            McpError::Failed(s) | McpError::Rejected(s) => s,
        }
    }
}

fn fail(s: impl Into<String>) -> McpError {
    McpError::Failed(s.into())
}

type R<T> = Result<T, McpError>;

fn lk<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- транспорт ----------------------------------------------------------------------------------------------------

enum Transport {
    Http {
        url: String,
        session: Mutex<String>,
    },
    Stdio {
        pid: u32,
        child: Mutex<Option<Child>>,
        writer: Mutex<Option<Sender<Vec<u8>>>>,
        replies: Mutex<Receiver<Value>>,
        broken: Arc<AtomicBool>,
    },
}

pub struct Client {
    transport: Transport,
    next_id: AtomicI64,
    exchange_lock: Mutex<()>,
    closed: AtomicBool,
}

/// Признак Стопа хода: опрашивается, пока идёт обмен.
pub type Stop<'a> = &'a dyn Fn() -> bool;

impl Client {
    /// Ждать ответа с опросом Стопа и таймаута; при них клиент закрывается (`_Rpc.wait`).
    fn wait<T>(&self, stop: Stop<'_>, mut poll: impl FnMut(Duration) -> Option<R<T>>) -> R<T> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(r) = poll(Duration::from_millis(50)) {
                return r;
            }
            let stopped = stop();
            if stopped || Instant::now() > deadline {
                self.close();
                return Err(fail(if stopped {
                    "Остановлено"
                } else {
                    "Сервер не ответил"
                }));
            }
        }
    }

    fn exchange(&self, stop: Stop<'_>, message: &Value) -> R<Value> {
        match &self.transport {
            Transport::Http { url, session } => {
                let rx = http_post(url.clone(), lk(session).clone(), message.clone());
                let (reply, sid) = self.wait(stop, |d| match rx.recv_timeout(d) {
                    Ok(r) => Some(r),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => Some(Err(fail("Нет связи"))),
                })?;
                if !sid.is_empty() {
                    *lk(session) = sid;
                }
                Ok(reply)
            }
            Transport::Stdio {
                writer,
                replies,
                broken,
                ..
            } => {
                let _g = lk(&self.exchange_lock);
                let id = message.get("id").cloned();
                write_line(writer, message)?;
                let rx = lk(replies);
                self.wait(stop, |d| {
                    if broken.load(Ordering::Relaxed) {
                        return Some(Err(fail("Сервер закрыл соединение")));
                    }
                    match rx.recv_timeout(d) {
                        Ok(v) if id.is_some() && v.get("id") == id.as_ref() => Some(Ok(v)),
                        Ok(_) => None,
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => {
                            Some(Err(fail("Сервер закрыл соединение")))
                        }
                    }
                })
            }
        }
    }

    fn notify(&self, stop: Stop<'_>, method: &str) -> R<()> {
        let message = json!({"jsonrpc": "2.0", "method": method});
        match &self.transport {
            Transport::Http { url, session } => {
                let rx = http_post(url.clone(), lk(session).clone(), message);
                self.wait(stop, |d| match rx.recv_timeout(d) {
                    Ok(r) => Some(r.map(|_| ())),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => Some(Err(fail("Нет связи"))),
                })
            }
            Transport::Stdio { writer, .. } => write_line(writer, &message),
        }
    }

    /// JSON-RPC запрос: ответ сверяется с отправленным (jsonrpc, тот же id, ровно одно из result/error).
    pub fn request(&self, stop: Stop<'_>, method: &str, params: Value) -> R<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let params = if params.is_null() { json!({}) } else { params };
        let reply = self.exchange(
            stop,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )?;
        let Some(obj) = reply.as_object() else {
            return Err(fail("Сервер вернул не объект"));
        };
        if obj.get("jsonrpc") != Some(&json!("2.0"))
            || obj.get("id").and_then(Value::as_i64) != Some(id)
        {
            // старые конечные точки обнаружения отвечают ошибкой верхнего уровня без полей JSON-RPC
            if method != "tools/call" && !obj.contains_key("id") {
                if let Some(e) = obj.get("error").and_then(Value::as_str) {
                    return Err(fail(clip(e, 300)));
                }
            }
            return Err(fail("Сервер не подтвердил отправленный запрос"));
        }
        if obj.contains_key("result") == obj.contains_key("error") {
            return Err(fail("Некорректный результат запроса"));
        }
        if let Some(error) = obj.get("error").filter(|e| crate::util::truthy(Some(e))) {
            let msg = match error {
                Value::Object(o) => o
                    .get("message")
                    .map(crate::util::py_str)
                    .unwrap_or_else(|| "ошибка сервера".into()),
                other => crate::util::py_str(other),
            };
            let msg = clip(&msg, 300);
            if error
                .get("code")
                .and_then(Value::as_i64)
                .is_some_and(|c| c == -32601 || c == -32602)
            {
                return Err(McpError::Rejected(msg));
            }
            return Err(fail(msg));
        }
        Ok(obj
            .get("result")
            .filter(|r| r.is_object())
            .cloned()
            .unwrap_or(json!({})))
    }

    fn start(&self, stop: Stop<'_>) -> R<()> {
        self.request(
            stop,
            "initialize",
            json!({"protocolVersion": PROTOCOL, "capabilities": {},
                   "clientInfo": {"name": "blackfox-studio", "version": "1"}}),
        )?;
        self.notify(stop, "notifications/initialized")
    }

    pub fn tools(&self, stop: Stop<'_>) -> R<Vec<Value>> {
        let r = self.request(stop, "tools/list", Value::Null)?;
        Ok(r.get("tools")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter(|x| x.is_object() && crate::util::truthy(x.get("name")))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    pub fn call(&self, stop: Stop<'_>, name: &str, arguments: &Value) -> R<Value> {
        let a = if arguments.is_object() {
            arguments.clone()
        } else {
            json!({})
        };
        self.request(stop, "tools/call", json!({"name": name, "arguments": a}))
    }

    pub fn close(&self) {
        if self.closed.swap(true, Ordering::Relaxed) {
            return;
        }
        if let Transport::Stdio {
            pid, child, writer, ..
        } = &self.transport
        {
            // сначала дерево: зависшая запись держит поток записи
            crate::toolbox::kill_tree(*pid);
            lk(writer).take();
            if let Some(mut c) = lk(child).take() {
                let _ = c.kill();
                std::thread::spawn(move || {
                    let _ = c.wait();
                });
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}

fn write_line(writer: &Mutex<Option<Sender<Vec<u8>>>>, message: &Value) -> R<()> {
    let mut line = serde_json::to_vec(message).map_err(|e| fail(e.to_string()))?;
    line.push(b'\n');
    match lk(writer).as_ref() {
        Some(tx) => tx.send(line).map_err(|_| fail("Сервер закрыл соединение")),
        None => Err(fail("Сервер закрыл соединение")),
    }
}

fn http_agent() -> &'static ureq::Agent {
    static A: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    A.get_or_init(|| {
        crate::tls_out::agent_config()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(TIMEOUT))
            .build()
            .new_agent()
    })
}

/// POST одного сообщения в отдельном потоке -> (ответ, Mcp-Session-Id). Пустой ответ — `{}`; поток SSE — последний `data:`.
fn http_post(url: String, session: String, message: Value) -> Receiver<R<(Value, String)>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let r = (|| -> R<(Value, String)> {
            let body = serde_json::to_vec(&message).map_err(|e| fail(e.to_string()))?;
            let mut b = ureq::http::Request::builder()
                .method("POST")
                .uri(url.as_str())
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .header("MCP-Protocol-Version", PROTOCOL);
            if !session.is_empty() {
                b = b.header("Mcp-Session-Id", session.as_str());
            }
            let req = b.body(body).map_err(|_| fail("Нет связи: ValueError"))?;
            let resp = http_agent()
                .run(req)
                .map_err(|e| fail(format!("Нет связи: {}", net_kind(&e))))?;
            let status = resp.status().as_u16();
            if status >= 300 {
                return Err(fail(format!("HTTP {status}")));
            }
            let header = |k: &str| {
                resp.headers()
                    .get(k)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string()
            };
            let sid = header("Mcp-Session-Id");
            let kind = header("Content-Type");
            let mut raw = vec![];
            resp.into_body()
                .into_reader()
                .take(MAX_REPLY)
                .read_to_end(&mut raw)
                .map_err(|_| fail("Нет связи: OSError"))?;
            let text = String::from_utf8_lossy(&raw).into_owned();
            if text.trim().is_empty() {
                return Ok((json!({}), sid));
            }
            let text = if kind.contains("text/event-stream") {
                text.lines()
                    .filter_map(|x| x.strip_prefix("data:"))
                    .map(|x| x.trim().to_string())
                    .next_back()
                    .unwrap_or_else(|| "{}".into())
            } else {
                text
            };
            serde_json::from_str(&text)
                .map(|v| (v, sid))
                .map_err(|_| fail("Ответ сервера не JSON"))
        })();
        let _ = tx.send(r);
    });
    rx
}

fn net_kind(e: &ureq::Error) -> &'static str {
    match e {
        ureq::Error::Io(_) | ureq::Error::ConnectionFailed => "URLError",
        ureq::Error::Timeout(_) => "TimeoutError",
        _ => "HTTPException",
    }
}

/// Программа в PATH (с PATHEXT на Windows) или путь к существующему файлу.
fn which(command: &str) -> Option<PathBuf> {
    let p = Path::new(command);
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        vec![]
    };
    let candidates = |base: &Path| -> Vec<PathBuf> {
        let mut out = vec![];
        let has_ext = base.extension().is_some();
        if !cfg!(windows) || has_ext {
            out.push(base.to_path_buf());
        }
        for e in &exts {
            out.push(PathBuf::from(format!("{}{e}", base.display())));
        }
        out
    };
    let runnable = |c: &Path| c.is_file();
    if p.components().count() > 1 || p.is_absolute() {
        return candidates(p).into_iter().find(|c| runnable(c));
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if let Some(found) = candidates(&dir.join(command))
            .into_iter()
            .find(|c| runnable(c))
        {
            return Some(found);
        }
    }
    None
}

/// `resolve_command`: команда коннектора -> argv. Обёртка .cmd заново разбиралась бы cmd.exe: npx и npm — прямо через node.
pub fn resolve_command(command: &str) -> R<Vec<String>> {
    let Some(exe) = which(command) else {
        let base = Path::new(command)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        return Err(fail(format!(
            "Команда коннектора не найдена: {}",
            clip(&base, 80)
        )));
    };
    let lower = exe.to_string_lossy().to_lowercase();
    if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        let stem = exe
            .file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let script = exe
            .parent()
            .unwrap_or(Path::new(""))
            .join("node_modules")
            .join("npm")
            .join("bin")
            .join(format!("{stem}-cli.js"));
        if let (true, Some(node)) = (script.is_file(), which("node")) {
            return Ok(vec![
                node.to_string_lossy().into(),
                script.to_string_lossy().into(),
            ]);
        }
        let name = exe
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        return Err(fail(format!(
            "{} — обёртка .cmd: укажите настоящую программу, например node и путь к скрипту",
            clip(&name, 80)
        )));
    }
    Ok(vec![exe.to_string_lossy().into()])
}

fn spawn_stdio(command: &str, args: &[String]) -> R<Transport> {
    let argv = resolve_command(command)?;
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .args(args)
        .env_clear()
        .envs(std::env::vars_os().filter(|(k, _)| {
            let k = k.to_string_lossy();
            !SECRET_ENV.is_match(&k) && !k.to_uppercase().starts_with("BLACKFOX_")
        }))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| {
        fail(format!(
            "Сервер не запустился: {}",
            match e.kind() {
                std::io::ErrorKind::NotFound => "FileNotFoundError",
                std::io::ErrorKind::PermissionDenied => "PermissionError",
                _ => "OSError",
            }
        ))
    })?;
    let pid = child.id();
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| fail("Сервер не запустился: OSError"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| fail("Сервер не запустился: OSError"))?;
    let broken = Arc::new(AtomicBool::new(false));
    let (wtx, wrx) = mpsc::channel::<Vec<u8>>();
    let b = broken.clone();
    std::thread::Builder::new()
        .name("studio-mcp-write".into())
        .spawn(move || {
            for line in wrx {
                if stdin.write_all(&line).and_then(|_| stdin.flush()).is_err() {
                    b.store(true, Ordering::Relaxed);
                    break;
                }
            }
        })
        .map_err(|_| fail("Сервер не запустился: OSError"))?;
    let (rtx, rrx) = mpsc::channel::<Value>();
    std::thread::Builder::new()
        .name("studio-mcp-read".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = vec![];
            loop {
                line.clear();
                match reader.by_ref().take(MAX_REPLY).read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        // не JSON — строка пропускается, как у Python
                        if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                            if rtx.send(v).is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        })
        .map_err(|_| fail("Сервер не запустился: OSError"))?;
    Ok(Transport::Stdio {
        pid,
        child: Mutex::new(Some(child)),
        writer: Mutex::new(Some(wtx)),
        replies: Mutex::new(rrx),
        broken,
    })
}

/// `connect(row, cancel)`: запуск и рукопожатие; сбой закрывает клиента.
pub fn connect(row: &Value, stop: Stop<'_>) -> R<Arc<Client>> {
    let transport = if sv(row, "type") == "http" {
        Transport::Http {
            url: sv(row, "url"),
            session: Mutex::new(String::new()),
        }
    } else {
        let args: Vec<String> = row
            .get("args")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(crate::util::py_str).collect())
            .unwrap_or_default();
        spawn_stdio(&sv(row, "command"), &args)?
    };
    let client = Arc::new(Client {
        transport,
        next_id: AtomicI64::new(0),
        exchange_lock: Mutex::new(()),
        closed: AtomicBool::new(false),
    });
    if let Err(e) = client.start(stop) {
        client.close();
        return Err(e);
    }
    Ok(client)
}

/// `probe(row)`: проверка коннектора из настроек -> {ok, tools | error}.
pub fn probe(row: &Value) -> Value {
    let never = || false;
    let r = connect(row, &never).and_then(|c| {
        let t = c.tools(&never);
        c.close();
        t
    });
    match r {
        Ok(tools) => json!({"ok": true, "tools": tools.iter().map(|t| json!({
            "name": t.get("name"),
            "description": clip(&t.get("description").filter(|d| crate::util::truthy(Some(d)))
                .map(crate::util::py_str).unwrap_or_default(), 200)})).collect::<Vec<_>>()}),
        Err(e) => json!({"ok": false, "error": e.text()}),
    }
}

/// `result_text`: текстовые блоки ответа инструмента, остальные — `[тип]`.
pub fn result_text(result: &Value) -> String {
    let parts: Vec<String> = result
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b.is_object())
                .map(|b| {
                    if b.get("type") == Some(&json!("text")) {
                        crate::util::py_str(b.get("text").unwrap_or(&Value::Null))
                    } else {
                        format!(
                            "[{}]",
                            crate::util::py_str(b.get("type").unwrap_or(&Value::Null))
                        )
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let text = parts.join("\n");
    if text.is_empty() {
        "(пустой ответ)".into()
    } else {
        text
    }
}

// ---- коннекторы хода ----------------------------------------------------------------------------------------------

/// `builtin_connector`: серверы из поставки хаба (pc-apps, apps), их приносит дополнение чата.
fn builtin_connector(app: &crate::app::App, name: &str) -> Option<Value> {
    let script = match name {
        "pc-apps" => "pc_apps_mcp.py",
        "apps" => "apps_mcp.py",
        _ => return None,
    };
    let py = crate::toolbox::python().unwrap_or_else(|| "python".into());
    Some(
        json!({"name": name, "type": "stdio", "enabled": true, "builtin": true, "command": py,
                "args": [app.base.join(script).to_string_lossy()]}),
    )
}

fn is_builtin_name(name: &str) -> bool {
    matches!(name, "pc-apps" | "apps")
}

/// Коннекторы хода. Запускаются при первом вызове инструмента; stdio — исполнение на машине хаба, через ворота.
pub struct Connectors {
    rows: Vec<(String, Value)>,
    pub addon_names: HashSet<String>,
    clients: Mutex<HashMap<String, Arc<Client>>>,
}

impl Connectors {
    pub fn new(studio: &Studio, t: &Turn) -> Connectors {
        let chat = t.chat();
        let off: HashSet<String> = chat["disabled_servers"]
            .as_array()
            .map(|a| a.iter().map(crate::util::py_str).collect())
            .unwrap_or_default();
        let settings = lk(&t.settings).clone();
        let mut rows: Vec<(String, Value)> = vec![];
        for row in settings["connectors"].as_array().into_iter().flatten() {
            let name = sv(row, "name");
            if row.get("enabled") == Some(&json!(true))
                && !off.contains(&name)
                && !is_builtin_name(&name)
                && !rows.iter().any(|(n, _)| n == &name)
            {
                rows.push((name, row.clone()));
            }
        }
        let mut addon_names = HashSet::new();
        let names: Vec<String> = chat["addons"]
            .as_array()
            .map(|a| a.iter().take(4).map(crate::util::py_str).collect())
            .unwrap_or_default();
        if !names.is_empty() && super::is_super(&t.role) {
            for n in names {
                let Some(row) = studio.registry.find(&n) else {
                    continue;
                };
                let server = sv(&row, "connector");
                if row["addon"] == json!(true)
                    && row["enabled"] == json!(true)
                    && !server.is_empty()
                    && !off.contains(&server)
                {
                    if let Some(b) = builtin_connector(&t.app, &server) {
                        // встроенный сервер побеждает пользовательскую запись с тем же именем
                        rows.retain(|(n, _)| n != &server);
                        rows.push((server.clone(), b));
                        addon_names.insert(server);
                    } else if rows.iter().any(|(n, _)| n == &server) {
                        addon_names.insert(server);
                    }
                }
            }
        }
        Connectors {
            rows,
            addon_names,
            clients: Mutex::new(HashMap::new()),
        }
    }

    pub fn names(&self) -> Vec<String> {
        self.rows.iter().map(|(n, _)| n.clone()).collect()
    }

    /// `Agent.connector_names` с набором модели (seat.kit.connectors): None — все, список — только выбранные + дополнения.
    /// В «Разговоре» и «Плане» — только коннекторы дополнений (каждый вызов подтверждает человек).
    pub fn for_seat(&self, mode: &str, kit: Option<&Value>) -> Vec<String> {
        let mine: Option<std::collections::HashSet<String>> = kit
            .and_then(|k| k.get("connectors"))
            .and_then(Value::as_array)
            .map(|a| a.iter().map(crate::util::py_str).collect());
        self.names()
            .into_iter()
            .filter(|n| {
                if matches!(mode, "chat" | "plan") {
                    self.addon_names.contains(n)
                } else {
                    mine.as_ref().is_none_or(|m| m.contains(n)) || self.addon_names.contains(n)
                }
            })
            .collect()
    }

    fn client(&self, t: &Turn, server: &str) -> Result<Arc<Client>, String> {
        let mut clients = lk(&self.clients);
        if let Some(c) = clients.get(server) {
            return Ok(c.clone());
        }
        let Some((_, row)) = self.rows.iter().find(|(n, _)| n == server) else {
            return Err("Коннектор не подключён".into());
        };
        if sv(row, "type") == "stdio" {
            let command = json!([row.get("command"), row.get("args")]).to_string();
            super::actions::gate_pub(
                &t.app,
                &t.ctx,
                "studio_connector",
                json!({"command": command}),
            )
            .map_err(|e| e.msg)?;
        }
        let c = connect(row, &|| t.stopped()).map_err(|e| e.text().to_string())?;
        clients.insert(server.to_string(), c.clone());
        Ok(c)
    }

    /// `Connectors.call`: list_tools — список; иначе вызов. С доставкой (очередь) — подтверждение формы результата.
    pub fn call(
        &self,
        t: &Turn,
        server: &str,
        tool: &str,
        args: &Value,
        delivery: &mut Option<Delivery<'_>>,
    ) -> Result<String, String> {
        let client = self.client(t, server)?;
        if tool == LIST_TOOLS {
            let tools = client
                .tools(&|| t.stopped())
                .map_err(|e| e.text().to_string())?;
            let text = tools
                .iter()
                .map(|x| {
                    format!(
                        "- {} — {}",
                        sv(x, "name"),
                        clip(
                            &x.get("description")
                                .filter(|d| crate::util::truthy(Some(d)))
                                .map(crate::util::py_str)
                                .unwrap_or_default(),
                            160
                        )
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(clip(
                if text.is_empty() {
                    "инструментов нет"
                } else {
                    &text
                },
                MAX_RESULT,
            ));
        }
        if let Some(d) = delivery.as_mut() {
            d.dispatch().map_err(|e| e.msg)?;
        }
        let reply = match client.call(&|| t.stopped(), tool, args) {
            Ok(r) => r,
            Err(McpError::Rejected(m)) => {
                if let Some(d) = delivery.as_mut() {
                    d.not_sent = true;
                }
                return Err(m);
            }
            Err(e) => return Err(e.text().to_string()),
        };
        if delivery.is_some() {
            let shaped = reply.get("isError").is_none_or(Value::is_boolean)
                && (reply.get("content").is_some_and(Value::is_array)
                    || reply.get("structuredContent").is_some_and(Value::is_object));
            if !shaped {
                return Err("Коннектор не подтвердил результат вызова".into());
            }
            if reply.get("isError") == Some(&json!(true)) {
                // инструмент мог сообщить об ошибке после частичного действия
                return Err(clip(&result_text(&reply), MAX_RESULT));
            }
        }
        Ok(clip(&result_text(&reply), MAX_RESULT))
    }

    pub fn close(&self) {
        for (_, c) in lk(&self.clients).drain() {
            c.close();
        }
    }
}

impl Drop for Connectors {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_text_and_missing_command() {
        assert_eq!(
            result_text(&json!({"content": [{"type": "text", "text": "a"}, {"type": "image"}]})),
            "a\n[image]"
        );
        assert_eq!(result_text(&json!({})), "(пустой ответ)");
        let e = resolve_command("bf-no-such-command-xyz").unwrap_err();
        assert!(e.text().starts_with("Команда коннектора не найдена"));
        let r = probe(
            &json!({"name": "x", "type": "stdio", "command": "bf-no-such-command-xyz", "args": []}),
        );
        assert_eq!(r["ok"], json!(false));
    }
}
