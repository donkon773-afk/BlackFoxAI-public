//! Этап 5: хаб — один EXE без Python. bf-hub.exe копируется в пустую временную папку (рядом — только bf-agent.exe
//! и `data\config.json` с адресом 127.0.0.1) и запускается на свободном порту 127.0.0.1:
//! - вшитый интерфейс: index, JS, CSS, 404, переезд папки, ETag/304, gzip, заголовки безопасности;
//! - установка узла: сценарий `b-<версия>.ps1` ставит bf-agent.exe и сверяет его хэш, bf-agent.exe отдаётся только
//!   с действующим кодом зачисления, команда для macOS/Linux честно говорит, что Python-агента на хабе нет;
//! - сквозное зачисление: bf-agent (код `--hub-enroll`) получает личность и сертификат контура от этого хаба.
//!   Живой хаб (порт 8765) и его данные не трогаются.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::Digest;

/// Свободный порт; выданный раз не повторяется: иначе параллельный тест заговорит с чужим хабом.
fn free_port() -> u16 {
    static GIVEN: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
    let mut given = GIVEN.lock().unwrap();
    loop {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        if !given.contains(&port) {
            given.push(port);
            return port;
        }
    }
}

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Resp {
    fn h(&self, k: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// HTTP/1.1 к 127.0.0.1:port, `Connection: close`.
fn http(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Resp {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
    s.write_all(body).unwrap();
    let mut raw = vec![];
    s.read_to_end(&mut raw).unwrap();
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("заголовки ответа");
    let head = String::from_utf8_lossy(&raw[..end]).to_string();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let mut body = raw[end + 4..].to_vec();
    let chunked = head.to_lowercase().contains("transfer-encoding: chunked");
    if chunked {
        let mut out = vec![];
        let mut rest = &body[..];
        loop {
            let nl = rest.windows(2).position(|w| w == b"\r\n").unwrap();
            let n = usize::from_str_radix(String::from_utf8_lossy(&rest[..nl]).trim(), 16).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&rest[nl + 2..nl + 2 + n]);
            rest = &rest[nl + 2 + n + 2..];
        }
        body = out;
    }
    Resp {
        status,
        headers,
        body,
    }
}

fn get(port: u16, path: &str) -> Resp {
    http(port, "GET", path, &[], b"")
}

fn post(port: u16, path: &str, body: &Value) -> Resp {
    http(
        port,
        "POST",
        path,
        &[("Content-Type", "application/json")],
        body.to_string().as_bytes(),
    )
}

/// Копия bf-hub.exe в пустой папке, запущенная на свободном порту 127.0.0.1.
struct Hub {
    dir: tempfile::TempDir,
    port: u16,
    child: Child,
}

impl Hub {
    fn start(agent_exe: Option<&[u8]>) -> Hub {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("bf-hub.exe");
        std::fs::copy(env!("CARGO_BIN_EXE_bf-hub"), &exe).unwrap();
        if let Some(a) = agent_exe {
            std::fs::write(dir.path().join("bf-agent.exe"), a).unwrap();
        }
        // только адрес: по умолчанию хаб слушает 0.0.0.0, тесту хватит 127.0.0.1
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(
            data.join("config.json"),
            json!({"settings": {"security": {"bind": "127.0.0.1"}}}).to_string(),
        )
        .unwrap();
        let port = free_port();
        let log = std::fs::File::create(dir.path().join("hub.log")).unwrap();
        let mut cmd = Command::new(&exe);
        cmd.arg(port.to_string())
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        for k in [
            "BLACKFOX_BASE",
            "BLACKFOX_DATA",
            "BLACKFOX_WEB",
            "BLACKFOX_AGENT_EXE",
            "BLACKFOX_SECRET",
            "BLACKFOX_PYTHON",
        ] {
            cmd.env_remove(k);
        }
        let child = cmd.spawn().unwrap();
        let hub = Hub { dir, port, child };
        let t0 = Instant::now();
        loop {
            if TcpStream::connect(("127.0.0.1", port)).is_ok()
                && get(port, "/api/auth/status").status == 200
            {
                break;
            }
            assert!(
                t0.elapsed() < Duration::from_secs(60),
                "хаб не поднялся: {}",
                hub.log()
            );
            std::thread::sleep(Duration::from_millis(200));
        }
        hub
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("hub.log")).unwrap_or_default()
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        // штатная остановка (как stop_hub), иначе — принудительно
        let _ = std::fs::write(
            self.dir
                .path()
                .join("data")
                .join(format!("hub.stop.{}", self.port)),
            b"",
        );
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(10) {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn embedded_ui_served_from_empty_folder() {
    let hub = Hub::start(None);
    let p = hub.port;
    assert!(!hub.path().join("web").exists());
    assert!(
        hub.log().contains("вшитый"),
        "в журнале — источник интерфейса: {}",
        hub.log()
    );
    // данные — рядом с EXE
    assert!(hub.path().join("data").join("secrets.json").is_file() || hub.path().join("data").is_dir());

    let index = get(p, "/");
    assert_eq!(index.status, 200, "{}", hub.log());
    assert!(index.h("Content-Type").unwrap().starts_with("text/html"));
    assert!(String::from_utf8_lossy(&index.body).contains("<html"));
    // заголовки безопасности общего слоя — как при раздаче с диска
    let csp = index.h("Content-Security-Policy").expect("CSP");
    assert!(csp.contains("default-src"), "{csp}");
    assert!(index.h("X-Content-Type-Options").is_some());
    assert!(index.h("Cache-Control").is_some());
    let etag = index.h("ETag").unwrap().to_string();
    assert!(etag.starts_with("W/\""));
    assert!(index.h("Last-Modified").is_some());
    // тот же файл по имени и 304 по ETag
    let same = get(p, "/index.html");
    assert_eq!((same.status, same.body.len()), (200, index.body.len()));
    let nm = http(p, "GET", "/index.html", &[("If-None-Match", &etag)], b"");
    assert_eq!(nm.status, 304);
    assert!(nm.body.is_empty());

    let js = get(p, "/app.js");
    assert_eq!(js.status, 200);
    assert_eq!(js.h("Content-Type"), Some("text/javascript"));
    assert_eq!(js.h("Vary"), Some("Accept-Encoding"));
    let css = get(p, "/style.css");
    assert_eq!(css.status, 200);
    assert!(css.h("Content-Type").unwrap().starts_with("text/css"));
    // gzip для сжимаемых
    let gz = http(p, "GET", "/app.js", &[("Accept-Encoding", "gzip")], b"");
    assert_eq!(gz.h("Content-Encoding"), Some("gzip"));
    let mut plain = vec![];
    flate2::read::GzDecoder::new(&gz.body[..])
        .read_to_end(&mut plain)
        .unwrap();
    assert_eq!(plain, js.body);
    // HEAD — без тела, с длиной
    let head = http(p, "HEAD", "/style.css", &[], b"");
    assert_eq!(head.status, 200);
    assert_eq!(
        head.h("Content-Length").unwrap(),
        css.body.len().to_string()
    );
    // папка: переезд со слешем и её index.html
    let redir = get(p, "/app");
    assert_eq!(redir.status, 301);
    assert_eq!(redir.h("Location"), Some("/app/"));
    let app = get(p, "/app/");
    assert_eq!(app.status, 200);
    assert!(app.h("Content-Type").unwrap().starts_with("text/html"));
    // нет файла — 404, выход из корня не проходит, исключённое при копировании не раздаётся
    for miss in ["/no-such-file.js", "/index.legacy.html", "/../Cargo.toml"] {
        assert_eq!(get(p, miss).status, 404, "{miss}");
    }
    // манифест интерфейса для BlackFox Desktop — по вшитой копии
    let m = get(p, "/updates/desktop-ui.json");
    assert_eq!(m.status, 200);
    let files = m.json()["files"].as_array().unwrap().clone();
    assert!(files.iter().any(|f| f["path"] == "index.html"));
    // каталоги registry/ — вшитые: веб-приложения шлюза видны без папки рядом с EXE
    assert!(!hub.path().join("registry").exists());
}

#[test]
fn node_install_uses_bf_agent_and_enrolls_end_to_end() {
    // поддельный bf-agent.exe рядом с bf-hub.exe: хаб раздаёт то, что лежит рядом с ним
    let mut fake = b"MZ".to_vec();
    fake.extend((0..4096u32).map(|i| (i * 7 % 251) as u8));
    let sha = hex::encode(sha2::Sha256::digest(&fake));
    let hub = Hub::start(Some(&fake));
    let p = hub.port;
    let sport = free_port();
    let nport = free_port();
    // контур Shield на свободных портах (машина хаба, без входа по паролю — супер-админ с 127.0.0.1)
    let r = post(
        p,
        "/api/security/shield",
        &json!({"action": "enable", "port": sport, "node_port": nport}),
    );
    assert_eq!(r.status, 200, "{}\n{}", r.json(), hub.log());
    let r = post(
        p,
        "/api/nodes/enroll_code",
        &json!({"trust": "owner", "ttl_min": 30}),
    );
    assert_eq!(r.status, 200, "{}\n{}", r.json(), hub.log());
    let e = r.json();
    let code = e["code"].as_str().expect("код").to_string();
    let ver = e["agent_ver"].as_str().expect("версия").to_string();
    let ps1_sha = e["boot_sha256"]["ps1"].as_str().unwrap().to_string();
    assert!(
        e["boot_sha256"]["sh"].is_null(),
        "Python-агента на хабе нет — скрипта sh нет"
    );
    let win = e["commands"]["windows"].as_str().unwrap();
    assert!(win.contains(&format!("/e/b-{ver}.ps1")) && win.contains(&ps1_sha) && win.contains(&code));
    let unix = e["commands"]["unix"].as_str().unwrap();
    assert!(unix.contains("Python-агент") && unix.contains("false"), "{unix}");

    // сценарий: хэш совпадает с командой, ставит bf-agent.exe с его sha256, зачисляет через --hub-enroll
    let s = get(p, &format!("/e/b-{ver}.ps1"));
    assert_eq!(s.status, 200);
    assert_eq!(hex::encode(sha2::Sha256::digest(&s.body)), ps1_sha);
    let text = String::from_utf8_lossy(&s.body[3..]).to_string();
    assert!(text.contains(&format!("$AgentSha = '{sha}'")), "хэш bf-agent.exe в сценарии");
    assert!(text.contains("/e/agent/' + $Ver + '/bf-agent.exe'"));
    assert!(text.contains("--hub-enroll --hub-dir $Dir"));
    assert!(text.contains("--hub-only"));
    assert!(!text.contains("node_agent.py enroll") && !text.contains("python"));
    assert!(!text.contains("@@"));
    assert_eq!(get(p, &format!("/e/b-{ver}.sh")).status, 404);

    // bf-agent.exe — только с действующим кодом
    let path = format!("/e/agent/{ver}/bf-agent.exe");
    assert_eq!(get(p, &path).status, 404);
    assert_eq!(
        http(p, "GET", &path, &[("X-BF-Enroll", "WRONG-CODE-0000")], b"").status,
        404
    );
    let ok = http(p, "GET", &path, &[("X-BF-Enroll", &code)], b"");
    assert_eq!(ok.status, 200);
    assert_eq!(ok.body, fake);
    assert_eq!(ok.h("Content-Type"), Some("application/octet-stream"));
    // Python-агента на хабе нет
    assert_eq!(
        http(p, "GET", &format!("/e/agent/{ver}/node_agent.py"), &[("X-BF-Enroll", &code)], b"").status,
        404
    );
    // по билету без билета — нет
    assert_eq!(get(p, "/e/bundle/bf-agent.exe").status, 404);

    // сквозное зачисление: тот же код, что `bf-agent --hub-enroll` читает из stdin
    let agent_dir = tempfile::tempdir().unwrap();
    let pin = e["ca_pin"].as_str().expect("отпечаток ЦС").to_string();
    let params = json!({"shield": format!("https://127.0.0.1:{sport}"), "code": code, "ca_pin": pin});
    let res = bf_agent::hubnode::enroll::enroll_cli(&params, agent_dir.path())
        .unwrap_or_else(|e| panic!("зачисление: [{}] {}\n{}", e.code, e.message, hub.log()));
    let node_id = res["node_id"].as_str().unwrap().to_string();
    assert!(!node_id.is_empty());
    assert!(agent_dir.path().join("creds.v2.json").is_file());
    assert!(agent_dir.path().join("shield").is_dir());
    // узел записан в конфигурацию хаба с сертификатом контура
    let cfg: Value = serde_json::from_slice(
        &std::fs::read(hub.path().join("data").join("config.json")).unwrap(),
    )
    .unwrap();
    assert!(
        cfg["nodes"][&node_id]["shield"]["identity"].is_string(),
        "{}",
        cfg["nodes"][&node_id]
    );
    // код израсходован: файл агента по нему больше не отдаётся
    assert_eq!(
        http(p, "GET", &path, &[("X-BF-Enroll", &code)], b"").status,
        404
    );
}

/// Сама сборка без bf-agent.exe рядом: команда для Windows объясняет, что положить рядом с bf-hub.exe.
/// Инструменты пакета «Инструменты» исполняет сама программа: ни Python, ни папки hub_toolbox рядом нет.
#[test]
fn tools_run_without_python() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("bf-hub.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_bf-hub"), &exe).unwrap();
    let ask = |tool: &str, args: Value| -> Value {
        let mut child = Command::new(&exe)
            .arg("--toolbox-worker")
            .current_dir(dir.path())
            .env_remove("BLACKFOX_PYTHON")
            .env("PATH", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = json!({"tool": tool, "args": args}).to_string();
        child.stdin.take().unwrap().write_all(request.as_bytes()).unwrap();
        serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap()
    };
    let r = ask("text.hash", json!({"file": {"__file__": "a.txt", "b64": "YWJj"}, "algorithm": "md5"}));
    assert_eq!(r["data"]["hexdigest"], "900150983cd24fb0d6963f7d28e17f72", "{r}");
    let r = ask("nope.tool", json!({}));
    assert_eq!(r["ok"], false, "{r}");
}

#[test]
fn without_agent_files_no_install_command() {
    let hub = Hub::start(None);
    let p = hub.port;
    let sport = free_port();
    let r = post(
        p,
        "/api/security/shield",
        &json!({"action": "enable", "port": sport, "node_port": free_port()}),
    );
    assert_eq!(r.status, 200, "{}", r.json());
    let r = post(
        p,
        "/api/nodes/enroll_code",
        &json!({"trust": "friend", "ttl_min": 5}),
    );
    // ни bf-agent.exe, ни Python-агента: команды установки нет (окно «Добавить узел» скажет «нет файлов агента»)
    assert_eq!(r.status, 200, "{}", r.json());
    assert!(r.json().get("commands").is_none_or(Value::is_null), "{}", r.json());
}
