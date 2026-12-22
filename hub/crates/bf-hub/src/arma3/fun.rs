//! Вкладка «Arma 3 AI Fun» (в открытую версию не входит): действия `fun_*`
//! маршрута `/api/arma3`.
//!
//! Вкладка — не ядро хаба: она подключает внешний проект Arma3_MCP (`ARMA3_MCP_DIR`, по умолчанию
//! `~\Desktop\ИИ\Arma3_MCP`) как библиотеку Python и вызывает его инструменты, держит фоновые задачи, партию «Генералов»
//! (`war.WarRunner`). Переписывать Arma3_MCP не нужно, поэтому модули вкладки остаются
//! на Python без изменений и живут в постоянном дочернем процессе хаба — исполнителе (`py/bf_arma3_worker.py`).
//! Исходники вшиты в bf-hub.exe и распаковываются в `data\arma3\worker` (хабу не нужна папка Python-хаба).
//!
//! Связь — строки JSON через stdin/stdout исполнителя (см. `bf_arma3_worker.py`). Исполнитель спрашивает хаб:
//!   * `guard` — «супер-админ с повторным паролем» для текущего запроса (`require_super(h, stepup=True, what)`);
//!   * `call_model`, `uses_cli`, `list_models` — нейросети хаба (`models.rs`), в том числе из фоновых задач.
//! Штабы — отдельные процессы Arma3_MCP; их `import arma3_ai` находит посредника из
//! `data\arma3\worker` (PYTHONPATH) и зовёт нейросети по локальному каналу хаба: 127.0.0.1, порт и одноразовый ключ —
//! в файле `BF_ARMA3_RPC_FILE`.
//!
//! Нет Arma3_MCP — ответ как у Python-хаба при отсутствии библиотеки; нет Python — понятная ошибка того же вида.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};

use crate::api::Ctx;
use crate::app::App;
use crate::util::{clip, py_str};

use super::models;

/// Исходники исполнителя: (имя файла, текст). arma3_*.py — копии модулей Python-хаба без изменений.
const SOURCES: [(&str, &str); 0] = [];

/// Мост игры `arma3_mod\relay.py` Python-хаба — на случай, если рядом с хабом его нет.
pub const RELAY_SOURCE: &str = include_str!("py/relay.py");

/// Запрос вкладки ждёт ответа исполнителя (Python ждал без предела: сборка PBO, индексация модов, мост к игре).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(900);
/// Исполнитель запускается и подключает модули вкладки.
const READY_TIMEOUT: Duration = Duration::from_secs(60);

/// Что исполнитель прислал по запросу вкладки.
enum Msg {
    /// проверка прав: (номер вызова, что разрешить)
    Guard(u64, String),
    /// ответ: (http-код, тело)
    Done(u16, Value),
}

type Pending = Arc<Mutex<HashMap<u64, Sender<Msg>>>>;

struct Worker {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Pending,
}

static WORKER: Mutex<Option<Worker>> = Mutex::new(None);
static NEXT: Mutex<u64> = Mutex::new(0);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `os.path.expanduser("~")`.
fn home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("~"))
}

/// `root_dir()`: папка проекта Arma3_MCP.
pub fn root_dir() -> PathBuf {
    match std::env::var_os("ARMA3_MCP_DIR").filter(|v| !v.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => home().join("Desktop").join("ИИ").join("Arma3_MCP"),
    }
}

/// Текст ошибки `_lib()`, когда Arma3_MCP нет на машине хаба.
fn missing_lib() -> Option<String> {
    let root = root_dir();
    if root.join("arma_mcp").join("tools.py").is_file() {
        return None;
    }
    Some(format!(
        "Проект Arma3_MCP не найден: {} (переменная ARMA3_MCP_DIR)",
        root.display()
    ))
}

/// Папка исполнителя: `data\arma3\worker` с распакованными модулями.
pub fn worker_dir(app: &App) -> PathBuf {
    super::arma_dir(app).join("worker")
}

/// Распаковать вшитые модули (файл перезаписывается, только если текст другой).
fn unpack(dir: &Path, files: &[(&str, &str)]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for (name, text) in files {
        let p = dir.join(name);
        if std::fs::read(&p).ok().as_deref() != Some(text.as_bytes()) {
            std::fs::write(&p, text)?;
        }
    }
    Ok(())
}

/// Мост игры для запуска: `arma3_mod\relay.py` рядом с хабом, иначе вшитая копия в `data\arma3\worker`.
pub fn relay_script(app: &App) -> Option<PathBuf> {
    let own = app.base.join("arma3_mod").join("relay.py");
    if own.is_file() {
        return Some(own);
    }
    let dir = worker_dir(app);
    unpack(&dir, &[("relay.py", RELAY_SOURCE)]).ok()?;
    Some(dir.join("relay.py"))
}

fn write_line(stdin: &Mutex<ChildStdin>, v: &Value) -> bool {
    let mut line = v.to_string();
    line.push('\n');
    let mut s = lock(stdin);
    s.write_all(line.as_bytes()).and_then(|_| s.flush()).is_ok()
}

/// Ответ на вызов нейросетей хаба (`call_model`, `uses_cli`, `list_models`): `{"result": …}` |
/// `{"error": текст, "etype": имя исключения}`.
pub fn hub_call(app: &App, func: &str, args: &Value) -> Value {
    match func {
        "call_model" => {
            let s = |k: &str| args.get(k).map(py_str).unwrap_or_default();
            let max_tokens = args
                .get("max_tokens")
                .and_then(Value::as_f64)
                .map(|f| f as i64)
                .unwrap_or(1024);
            let timeout = args.get("timeout").and_then(Value::as_f64).unwrap_or(90.0);
            let effort = args.get("effort").and_then(Value::as_str).unwrap_or("low");
            match models::call_model(
                app,
                &s("model"),
                &s("system"),
                &s("user"),
                max_tokens,
                timeout,
                effort,
            ) {
                Ok(text) => json!({"result": text}),
                Err(e) => json!({"error": e.msg, "etype": e.etype}),
            }
        }
        "uses_cli" => {
            let refs: Vec<String> = args
                .get("refs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|r| crate::util::truthy(Some(r)))
                .map(py_str)
                .collect();
            json!({"result": models::uses_cli(app, &refs)})
        }
        "list_models" => json!({"result": models::list_models(app)}),
        _ => json!({"error": format!("неизвестный вызов: {func}"), "etype": "ValueError"}),
    }
}

/// Поток чтения ответов исполнителя.
fn reader(stdout: std::process::ChildStdout, stdin: Arc<Mutex<ChildStdin>>, pending: Pending, ready: Sender<Value>) {
    let mut ready = Some(ready);
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&crate::util::py_json_compat(&line, false)) else {
            continue;
        };
        if v.get("ready").is_some() {
            if let Some(tx) = ready.take() {
                let _ = tx.send(v);
            }
            continue;
        }
        if let Some(id) = v.get("id").and_then(Value::as_u64) {
            let code = v.get("code").and_then(Value::as_u64).unwrap_or(500) as u16;
            let obj = v.get("obj").cloned().unwrap_or(Value::Null);
            if let Some(tx) = lock(&pending).remove(&id) {
                let _ = tx.send(Msg::Done(code, obj));
            }
            continue;
        }
        let Some(call) = v.get("call").and_then(Value::as_u64) else {
            continue;
        };
        let func = v.get("fn").and_then(Value::as_str).unwrap_or("").to_string();
        let args = v.get("args").cloned().unwrap_or(json!({}));
        if func == "guard" {
            // проверку прав делает поток запроса: у него сессия и адрес клиента
            let what = args.get("what").map(py_str).unwrap_or_default();
            let req = v.get("req").and_then(Value::as_u64);
            let tx = req.and_then(|r| lock(&pending).get(&r).cloned());
            let sent = tx.is_some_and(|tx| tx.send(Msg::Guard(call, what)).is_ok());
            if !sent {
                write_line(
                    &stdin,
                    &json!({"reply": call, "result": [403, {"error": "запрос уже завершён"}]}),
                );
            }
            continue;
        }
        // нейросети хаба — и из фоновых задач вкладки, без ожидающего запроса
        let stdin2 = stdin.clone();
        let _ = std::thread::Builder::new()
            .name("arma3-fun-call".into())
            .spawn(move || {
                let mut r = match crate::app::global() {
                    Some(app) => hub_call(&app, &func, &args),
                    None => json!({"error": "хаб не готов", "etype": "RuntimeError"}),
                };
                r["reply"] = json!(call);
                write_line(&stdin2, &r);
            });
    }
    // исполнитель завершился: ждущие запросы получат отказ
    lock(&pending).clear();
}

/// Запустить исполнитель и дождаться, пока он подключит модули вкладки.
fn spawn(app: &App) -> Result<Worker, String> {
    if SOURCES.is_empty() {
        return Err("Раздел «Arma 3 AI Fun» не входит в открытую версию хаба".into());
    }
    let py = crate::toolbox::python().ok_or_else(|| {
        "Python не найден на машине хаба: вкладка «Arma 3 AI Fun» работает через библиотеку Arma3_MCP на Python"
            .to_string()
    })?;
    let dir = worker_dir(app);
    unpack(&dir, &SOURCES).map_err(|e| format!("модули вкладки не распакованы в {}: {e}", dir.display()))?;
    let rpc_file = rpc::ensure(app, &dir);
    let mut pypath = std::ffi::OsString::from(dir.as_os_str());
    if let Some(old) = std::env::var_os("PYTHONPATH").filter(|v| !v.is_empty()) {
        pypath.push(if cfg!(windows) { ";" } else { ":" });
        pypath.push(old);
    }
    let mut cmd = Command::new(py);
    cmd.arg("-u")
        .arg(dir.join("bf_arma3_worker.py"))
        .current_dir(&dir)
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONPATH", pypath)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if let Some(f) = rpc_file {
        cmd.env("BF_ARMA3_RPC_FILE", f);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("исполнитель вкладки Arma 3 не запущен: {e}"))?;
    let stdin = Arc::new(Mutex::new(child.stdin.take().ok_or("нет stdin")?));
    let stdout = child.stdout.take().ok_or("нет stdout")?;
    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
    let (tx, rx) = channel();
    {
        let (stdin, pending) = (stdin.clone(), pending.clone());
        std::thread::Builder::new()
            .name("arma3-fun-reader".into())
            .spawn(move || reader(stdout, stdin, pending, tx))
            .map_err(|e| e.to_string())?;
    }
    if rx.recv_timeout(READY_TIMEOUT).is_err() {
        let _ = child.kill();
        return Err("исполнитель вкладки Arma 3 не запустился: модули arma3_fun не подключились (подробности — в журнале хаба)".into());
    }
    Ok(Worker {
        child,
        stdin,
        pending,
    })
}

/// Отправить запрос исполнителю -> (номер запроса, очередь его сообщений, канал записи).
fn submit(c: &Ctx<'_>, action: &str, body: &Value, who: &str) -> Result<(u64, Receiver<Msg>, Arc<Mutex<ChildStdin>>), String> {
    let id = {
        let mut n = lock(&NEXT);
        *n += 1;
        *n
    };
    let (tx, rx) = channel();
    let mut g = lock(&WORKER);
    let alive = g
        .as_mut()
        .is_some_and(|w| matches!(w.child.try_wait(), Ok(None)));
    if !alive {
        *g = Some(spawn(c.app)?);
    }
    let w = g.as_mut().expect("worker");
    lock(&w.pending).insert(id, tx);
    let line = json!({"id": id, "action": action, "body": body, "who": who});
    if !write_line(&w.stdin, &line) {
        lock(&w.pending).remove(&id);
        let _ = w.child.kill();
        *g = None;
        return Err("исполнитель вкладки Arma 3 не отвечает".into());
    }
    Ok((id, rx, w.stdin.clone()))
}

/// `arma3_fun.handle(action, body, guard, who)` -> (http-код, ответ). guard — `require_super(h, stepup=True, what)`
/// по сессии этого запроса.
pub fn handle(c: &mut Ctx<'_>, action: &str, body: &Value, who: &str) -> (u16, Value) {
    if let Some(err) = missing_lib() {
        // как `_lib()` Python-хаба без библиотеки: обзор говорит «недоступно», остальное — 400
        return if action == "fun_overview" {
            (
                200,
                json!({"available": false, "error": clip(&err, 300), "root": root_dir().display().to_string()}),
            )
        } else {
            (400, json!({"error": clip(&err, 600)}))
        };
    }
    let (id, rx, stdin) = match submit(c, action, body, who) {
        Ok(x) => x,
        Err(e) => {
            return if action == "fun_overview" {
                (
                    200,
                    json!({"available": false, "error": clip(&e, 300), "root": root_dir().display().to_string()}),
                )
            } else {
                (400, json!({"error": clip(&e, 600)}))
            }
        }
    };
    let deadline = std::time::Instant::now() + REQUEST_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok(Msg::Guard(call, what)) => {
                let deny = c.app.require_super(c.req, true, &what).map(|r| {
                    let obj = serde_json::from_slice::<Value>(&r.body).unwrap_or(Value::Null);
                    json!([r.status, obj])
                });
                write_line(
                    &stdin,
                    &json!({"reply": call, "result": deny.unwrap_or(Value::Null)}),
                );
            }
            Ok(Msg::Done(code, obj)) => return (code, obj),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Some(w) = lock(&WORKER).as_ref() {
                    lock(&w.pending).remove(&id);
                }
                return (
                    504,
                    json!({"error": "исполнитель вкладки Arma 3 не ответил вовремя"}),
                );
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return (
                    500,
                    json!({"error": "исполнитель вкладки Arma 3 завершился, не ответив (подробности — в журнале хаба)"}),
                )
            }
        }
    }
}

/// Локальный канал нейросетей хаба для процессов штаба, запущенных вкладкой:
/// одна строка JSON `{"token", "fn", "args"}` → одна строка ответа. Слушает только 127.0.0.1; ключ — случайный на
/// каждый запуск хаба, лежит в `data\arma3\worker\rpc.json`.
mod rpc {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    static FILE: OnceLock<Option<PathBuf>> = OnceLock::new();

    /// Поднять канал (один раз на процесс хаба) -> путь к файлу с портом и ключом.
    pub fn ensure(app: &App, dir: &Path) -> Option<PathBuf> {
        FILE.get_or_init(|| {
            let listener = TcpListener::bind("127.0.0.1:0").ok()?;
            let port = listener.local_addr().ok()?.port();
            let token = crate::util::token_hex(24);
            let path = dir.join("rpc.json");
            std::fs::write(&path, json!({"port": port, "token": token}).to_string()).ok()?;
            let _ = app;
            std::thread::Builder::new()
                .name("arma3-rpc".into())
                .spawn(move || {
                    for conn in listener.incoming() {
                        let Ok(conn) = conn else { continue };
                        let token = token.clone();
                        let _ = std::thread::Builder::new()
                            .name("arma3-rpc-conn".into())
                            .spawn(move || serve(conn, &token));
                    }
                })
                .ok()?;
            Some(path)
        })
        .clone()
    }

    fn serve(conn: TcpStream, token: &str) {
        let _ = conn.set_read_timeout(Some(Duration::from_secs(30)));
        let Ok(mut out) = conn.try_clone() else { return };
        let mut line = String::new();
        if BufReader::new(conn.take(8 << 20)).read_line(&mut line).is_err() {
            return;
        }
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let ok = req
            .get("token")
            .and_then(Value::as_str)
            .is_some_and(|t| ct_eq(t.as_bytes(), token.as_bytes()));
        let func = req.get("fn").and_then(Value::as_str).unwrap_or("");
        let r = if !ok {
            json!({"error": "неверный ключ канала хаба", "etype": "PermissionError"})
        } else if !matches!(func, "call_model" | "uses_cli" | "list_models") {
            json!({"error": format!("неизвестный вызов: {func}"), "etype": "ValueError"})
        } else {
            match crate::app::global() {
                Some(app) => hub_call(&app, func, req.get("args").unwrap_or(&json!({}))),
                None => json!({"error": "хаб не готов", "etype": "RuntimeError"}),
            }
        };
        let _ = out.write_all((r.to_string() + "\n").as_bytes());
    }

    use std::io::Read;

    /// Сравнение ключа за постоянное время.
    fn ct_eq(a: &[u8], b: &[u8]) -> bool {
        a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_library_text_like_python() {
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var("ARMA3_MCP_DIR", tmp.path());
        let err = missing_lib().unwrap();
        assert_eq!(
            err,
            format!(
                "Проект Arma3_MCP не найден: {} (переменная ARMA3_MCP_DIR)",
                tmp.path().display()
            )
        );
        std::fs::create_dir_all(tmp.path().join("arma_mcp")).unwrap();
        std::fs::write(tmp.path().join("arma_mcp").join("tools.py"), "").unwrap();
        assert!(missing_lib().is_none());
        std::env::remove_var("ARMA3_MCP_DIR");
    }

    #[test]
    fn unpack_writes_only_changes() {
        let tmp = tempfile::tempdir().unwrap();
        unpack(tmp.path(), &[("a.py", "x = 1\n")]).unwrap();
        assert_eq!(std::fs::read_to_string(tmp.path().join("a.py")).unwrap(), "x = 1\n");
        unpack(tmp.path(), &[("a.py", "x = 2\n")]).unwrap();
        assert_eq!(std::fs::read_to_string(tmp.path().join("a.py")).unwrap(), "x = 2\n");
    }
}
