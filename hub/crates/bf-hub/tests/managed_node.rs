//! Управляемый доступ насквозь: bf-hub.exe (копия в пустой папке, свободный порт 127.0.0.1) и узел bf-agent в процессе
//! теста. Владелец зачисляет узел, входит под DevAdmin, выдаёт участнику чата права на папку обмена узла; поддельная
//! модель просит действие, хаб подписывает команду ключом узла, узел проверяет разрешение и подтверждение сам.
//! Случаи tests/test_managed_access.py: чтение и запись через очередь с карточкой, отзыв, остановленный узел.
//! Живой хаб (порт 8765), его данные и настоящие модели не участвуют.
#![cfg(windows)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bf_agent::hubnode::{Config, FakeNodeHost, HubNode};
use serde_json::{json, Value};

const PASSWORD: &str = "Fixture-managed-node-1";
const MODEL: &str = "local-fixed";

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn id() -> String {
    bf_agent::hubnode::managed::new_id()
}

// ---- поддельная модель ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Script {
    /// Сообщение пользователя → аргументы managed_target.
    commands: Vec<(String, Value)>,
    /// Последние сообщения, которые видела модель.
    seen: Vec<String>,
}

/// OpenAI-совместимый сервер на 127.0.0.1: на заданные сообщения отвечает вызовом инструмента.
fn provider(script: Arc<Mutex<Script>>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let script = script.clone();
            std::thread::spawn(move || answer(s, &script));
        }
    });
    port
}

fn answer(mut s: TcpStream, script: &Mutex<Script>) -> Option<()> {
    let mut r = BufReader::new(s.try_clone().ok()?);
    let (mut line, mut len) = (String::new(), 0usize);
    r.read_line(&mut line).ok()?;
    let post = line.starts_with("POST");
    loop {
        line.clear();
        if r.read_line(&mut line).ok()? <= 2 {
            break;
        }
        if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    let mut ctype = "application/json";
    let out = if post {
        let q: Value = serde_json::from_slice(&body).ok()?;
        let last = &q["messages"].as_array()?.last()?["content"];
        let text = last.as_str().map_or_else(|| last.to_string(), String::from);
        let mut st = script.lock().unwrap();
        st.seen.push(text.clone());
        let call = st.commands.iter().find(|(k, _)| *k == text).map(|(_, v)| v.clone());
        drop(st);
        let (msg, finish) = match call {
            Some(a) if q["tools"].is_array() => (
                json!({"content": null, "tool_calls": [{"id": "call_test", "type": "function",
                       "function": {"name": "managed_target", "arguments": a.to_string()}}]}),
                "tool_calls",
            ),
            Some(a) => (json!({"content": format!("```tool\n{}\n```", json!({"name": "managed_target", "args": a}))}), "stop"),
            None => (json!({"content": "Готово"}), "stop"),
        };
        if q["stream"] == true {
            ctype = "text/event-stream";
            format!("data: {}\n\ndata: [DONE]\n\n", json!({"model": MODEL, "choices": [{"delta": msg, "finish_reason": finish}]}))
        } else {
            json!({"model": MODEL, "choices": [{"message": msg, "finish_reason": finish}]}).to_string()
        }
    } else {
        json!({"data": [{"id": MODEL}]}).to_string()
    };
    write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len()).ok()
}

// ---- хаб -----------------------------------------------------------------------------------------------------------

struct Hub {
    dir: PathBuf,
    port: u16,
    child: Child,
    token: String,
}

impl Hub {
    fn start(dir: &Path) -> Hub {
        let exe = dir.join("bf-hub.exe");
        if !exe.exists() {
            std::fs::copy(env!("CARGO_BIN_EXE_bf-hub"), &exe).unwrap();
        }
        let port = free_port();
        let log = std::fs::File::options().create(true).append(true).open(dir.join("hub.log")).unwrap();
        let mut cmd = Command::new(&exe);
        cmd.arg(port.to_string()).current_dir(dir).stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log);
        for k in ["BLACKFOX_BASE", "BLACKFOX_DATA", "BLACKFOX_WEB", "BLACKFOX_AGENT_EXE", "BLACKFOX_SECRET", "BLACKFOX_PYTHON"] {
            cmd.env_remove(k);
        }
        cmd.env("BLACKFOX_MANAGED_WORKSPACE", dir.join("hub-exchange"));
        let hub = Hub { dir: dir.into(), port, child: cmd.spawn().unwrap(), token: String::new() };
        let t0 = Instant::now();
        while TcpStream::connect(("127.0.0.1", port)).is_err() || hub.call("/api/auth/status", None).0 != 200 {
            assert!(t0.elapsed() < Duration::from_secs(120), "хаб не поднялся: {}", hub.log());
            std::thread::sleep(Duration::from_millis(200));
        }
        hub
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("hub.log")).unwrap_or_default()
    }

    /// Запрос как у клиента: повторный пароль — только если хаб его просит.
    fn call(&self, path: &str, body: Option<&Value>) -> (u16, Value) {
        let (code, r) = self.send(path, body);
        if r["error"] == "stepup_required" && path != "/api/auth/stepup" {
            assert_eq!(self.send("/api/auth/stepup", Some(&json!({"password": PASSWORD}))).0, 200);
            return self.send(path, body);
        }
        (code, r)
    }

    fn send(&self, path: &str, body: Option<&Value>) -> (u16, Value) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        let data = body.map(Value::to_string).unwrap_or_default();
        // HTTP/1.0: тело ответа без кусочной передачи
        write!(
            s,
            "{} {path} HTTP/1.0\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nX-BF-Client-Id: managed-test\r\nX-BF-Auth: {}\r\nContent-Length: {}\r\n\r\n{data}",
            if body.is_some() { "POST" } else { "GET" }, self.port, self.token, data.len()
        )
        .unwrap();
        let mut raw = vec![];
        s.read_to_end(&mut raw).unwrap();
        let end = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("заголовки ответа");
        let head = String::from_utf8_lossy(&raw[..end]).to_string();
        let code = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (code, serde_json::from_slice(&raw[end + 4..]).unwrap_or(Value::Null))
    }

    #[track_caller]
    fn ok(&self, path: &str, body: Value) -> Value {
        let (code, r) = self.call(path, Some(&body));
        assert_eq!(code, 200, "{path} {body}: {r}\n{}", self.log());
        r
    }

    #[track_caller]
    fn app(&self, action: &str, mut body: Value) -> Value {
        body["action"] = json!(action);
        self.ok("/api/app", body)
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        // штатная остановка (как stop_hub), иначе — принудительно
        let _ = std::fs::write(self.dir.join("data").join(format!("hub.stop.{}", self.port)), b"");
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(15) {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_json(p: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

/// Дождаться состояния чата.
#[track_caller]
fn until(hub: &Hub, cid: &str, f: impl Fn(&Value) -> bool) -> Value {
    let t0 = Instant::now();
    loop {
        let st = hub.app("poll", json!({"chat_id": cid}));
        if f(&st) {
            return st;
        }
        assert!(t0.elapsed() < Duration::from_secs(60), "{}\n{}\n{}", st["queue"], st["items"], hub.log());
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[test]
fn owner_grant_reaches_bf_agent_through_the_hub() {
    // не системная временная папка и не имя с точки: такую рабочую папку узел владельцу выбрать не даёт
    let root = tempfile::Builder::new().prefix("bf-managed-hub-").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (hub_dir, agent_dir, exchange) = (root.path().join("hub"), root.path().join("agent"), root.path().join("exchange"));
    for d in [hub_dir.join("data"), agent_dir.clone(), exchange.join("notes")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(exchange.join(r"notes\brief.txt"), "stand-marker").unwrap();
    let config = hub_dir.join(r"data\config.json");
    std::fs::write(&config, json!({"settings": {"security": {"bind": "127.0.0.1"}}}).to_string()).unwrap();

    // зачисление узла и пароли владельца (хаб первого запуска, запросы с 127.0.0.1)
    let mut hub = Hub::start(&hub_dir);
    let sport = free_port();
    hub.ok("/api/security/shield", json!({"action": "enable", "port": sport, "node_port": free_port()}));
    let e = hub.ok("/api/nodes/enroll_code", json!({"trust": "owner", "ttl_min": 30}));
    let params = json!({"shield": format!("https://127.0.0.1:{sport}"), "code": e["code"], "ca_pin": e["ca_pin"]});
    let enrolled = bf_agent::hubnode::enroll::enroll_cli(&params, &agent_dir)
        .unwrap_or_else(|e| panic!("зачисление: [{}] {}\n{}", e.code, e.message, hub.log()));
    let key = enrolled["node_id"].as_str().unwrap().to_string();
    let log = hub.log();
    let at = log.rfind("BFS-").unwrap_or_else(|| panic!("код настройки: {log}"));
    let code: String = log[at..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let r = hub.ok("/api/auth/setup", json!({"code": code, "password": PASSWORD}));
    hub.token = r["token"].as_str().unwrap_or("").into();
    let dev = format!("{PASSWORD}-dev");
    hub.ok("/api/auth/password", json!({"which": "dev_admin", "new_password": dev, "current_password": PASSWORD}));
    drop(hub);

    // узел в процессе теста; команды и движок — поддельные
    let mut cfg = Config::test(&agent_dir, "");
    cfg.managed_workspace = exchange.clone();
    let host = Arc::new(FakeNodeHost::new());
    let node = HubNode::start_with(cfg, host.clone(), None).unwrap();
    *node.ts_override.lock().unwrap() = Some(json!({"available": false}));

    let script = Arc::new(Mutex::new(Script::default()));
    let llm = provider(script.clone());
    let mut c = read_json(&config);
    let n = &mut c["nodes"][&key];
    n["endpoint"] = json!(format!("http://127.0.0.1:{llm}/v1/chat/completions"));
    n["model"] = json!(MODEL);
    n["enabled"] = json!(true);
    n["exec_enabled"] = json!(true);
    n["telemetry"] = json!({"type": "agent", "url": format!("http://127.0.0.1:{}", node.port())});
    std::fs::write(&config, c.to_string()).unwrap();

    let mut hub = Hub::start(&hub_dir);
    let r = hub.ok("/api/auth/login", json!({"role": "dev_admin", "password": dev}));
    hub.token = r["token"].as_str().expect("сессия").into();
    let engine = format!("node:{key}");
    let chat = hub.app("chat_create", json!({"participants": [{"id": "local", "name": "local", "engine": engine}]}));
    let cid = chat["chat"]["id"].as_str().unwrap().to_string();
    let access = |op: &str, mut more: Value| {
        more["op"] = json!(op);
        more["chat_id"] = json!(cid);
        more["target"] = json!(engine);
        more
    };

    let caps = hub.app("managed_access", access("describe", json!({})));
    assert!(caps["agent"] == "2.4" && caps["platform"] == "Windows" && caps["confirmation_policy"] == true, "{caps}");
    assert!(caps["operations"].as_array().unwrap().contains(&json!("file_change")), "{caps}");
    let issue = |scope: &str| access("issue", json!({"seat": "local", "profile": "partial", "scope": scope, "operations": ["list", "read", "write"], "minutes": 5}));
    // отказ узла доходит до владельца, разрешение на хабе не остаётся
    let (code, r) = hub.call("/api/app", Some(&{
        let mut v = issue("absent");
        v["action"] = json!("managed_access");
        v
    }));
    assert_eq!(code, 409, "{r}");
    let grant = hub.app("managed_access", issue("notes"))["grant"].clone();
    assert_eq!(grant["state"], "active");

    let ask = |text: &str, args: Value| {
        script.lock().unwrap().commands.push((text.into(), args));
        hub.app("send", json!({"chat_id": cid, "command_id": id(), "text": text}))["job_id"].clone()
    };
    let finished = |job: &Value| {
        until(&hub, &cid, |st| {
            st["queue"]["jobs"].as_array().into_iter().flatten()
                .any(|j| j["job_id"] == *job && ["completed", "failed", "unknown", "stopped"].iter().any(|s| j["state"] == *s))
        })
    };
    let seen = |what: &str| script.lock().unwrap().seen.iter().any(|t| t.contains(what));

    let job = ask("read-please", json!({"op": "read", "path": "brief.txt"}));
    let st = finished(&job);
    assert!(seen("stand-marker"), "{}\n{}", st["items"], hub.log());

    // запись — только после карточки владельца; узел сверяет отпечаток подтверждения
    let job = ask("write-please", json!({"op": "write", "path": "new.txt", "text": "approved", "expected": ""}));
    let pending = |i: &&Value| i["kind"] == "approval" && i["status"] == "pending";
    let st = until(&hub, &cid, |st| st["items"].as_array().into_iter().flatten().any(|i| pending(&i)));
    assert!(!exchange.join(r"notes\new.txt").exists());
    let card = st["items"].as_array().unwrap().iter().find(pending).unwrap().clone();
    assert!(card["input"].as_str().unwrap().contains("new.txt"), "{card}");
    hub.app("approve", json!({"chat_id": cid, "job_id": card["job_id"], "attempt_id": card["turn"], "request_id": card["request_id"],
                              "version": card["version"], "command_id": id(), "allow": true, "always": false}));
    let st = finished(&job);
    assert_eq!(std::fs::read_to_string(exchange.join(r"notes\new.txt")).unwrap_or_default(), "approved", "{}", st["items"]);

    // остановка узла закрывает маршрут, но не отзыв; отзыв подтверждает сам узел
    std::fs::write(agent_dir.join(format!("halt.{}.json", node.port())), r#"{"active": true, "by": "human"}"#).unwrap();
    assert_eq!(hub.app("managed_access", access("describe", json!({})))["operations"], json!([]));
    std::fs::write(exchange.join(r"notes\brief.txt"), "after-halt").unwrap();
    finished(&ask("read-halted", json!({"op": "read", "path": "brief.txt"})));
    assert!(!seen("after-halt") && seen("выключено"), "{:?}", script.lock().unwrap().seen);
    assert_eq!(hub.app("managed_access", access("revoke", json!({"id": grant["id"]})))["state"], "revoked");
    let ledger = std::fs::read_to_string(agent_dir.join(r"managed-access\grants.jsonl")).unwrap();
    let last: Value = ledger.lines().rev().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|l| l["id"] == grant["id"]).unwrap();
    assert_eq!(last["v"]["revoked"], true);
    // телеметрия, которую спрашивает хаб, читает видеокарту; больше узел не запускал ничего
    let ran: Vec<_> = host.ran().into_iter().filter(|a| a[0] != "nvidia-smi").collect();
    assert!(ran.is_empty() && host.spawned().is_empty(), "{ran:?} {:?}", host.spawned());
    node.shutdown();
}
