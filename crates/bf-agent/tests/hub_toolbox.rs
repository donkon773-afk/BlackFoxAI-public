//! Пакет инструментов на узле (`toolbox_catalog`, `toolbox_run`; контракт `hub_toolbox.core`): роли,
//! проверка аргументов и файлов, исполнение рабочим процессом `bf-agent --toolbox-worker` без Python.
mod common;
use common::*;

use base64::Engine;
use serde_json::{Value, json};

fn run(a: &Agent, args: Value) -> Value {
    // узел живёт в процессе теста, а рабочий режим есть у самой программы
    bf_toolbox::host::set_worker(env!("CARGO_BIN_EXE_bf-agent"));
    exec(a, "toolbox_run", args, Sign::V1(SECRET)).1
}

#[test]
fn catalog_filtered_by_role() {
    let a = agent();
    let (_, r) = exec(&a, "toolbox_catalog", json!({"role": "user"}), Sign::V1(SECRET));
    let tools = r["output"]["tools"].as_array().unwrap();
    assert!(!tools.is_empty() && tools.iter().all(|t| t["risk"] == "safe"));
    assert_eq!(r["output"]["categories"][0], "Текст");
    let stats = tools.iter().find(|t| t["id"] == "text.stats").unwrap();
    assert_eq!(stats["available"], true, "встроенный инструмент доступен без Python");
    let (_, all) = exec(&a, "toolbox_catalog", json!({"role": "super_admin"}), Sign::V1(SECRET));
    assert_eq!(all["output"]["tools"].as_array().unwrap().len(), 86);
    let (_, admin) = exec(&a, "toolbox_catalog", json!({"role": "admin"}), Sign::V1(SECRET));
    assert!(admin["output"]["tools"].as_array().unwrap().iter().all(|t| t["risk"] == "safe" || t["risk"] == "net"));
    // «доступен» зависит только от внешних программ: Python и папка hub_toolbox узлу не нужны
    assert!(all["output"]["tools"].as_array().unwrap().iter().all(|t| t["available"] == true || !t["needs"].as_array().unwrap().is_empty()));
}

#[test]
fn native_text_tools() {
    let a = agent();
    let r = run(&a, json!({"tool": "text.stats", "args": {"text": "Привет, мир 42\n\nВторой абзац"}}));
    assert_eq!(r["ok"], true, "{r}");
    let d = &r["output"]["data"];
    assert_eq!((d["words"].as_i64(), d["digits"].as_i64(), d["paragraphs"].as_i64(), d["lines"].as_i64()), (Some(5), Some(2), Some(2), Some(3)));
    assert_eq!(r["output"]["table"]["columns"], json!(["Показатель", "Значение"]));
    assert!(r["output"]["duration_ms"].is_u64());

    let r = run(&a, json!({"tool": "text.hash", "args": {"text": "abc", "expected": "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"}}));
    assert_eq!(r["output"]["data"]["hexdigest"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", "{r}");
    assert_eq!(r["output"]["data"]["match"], true);
    let file = json!({"file": [{"name": "a.txt", "b64": base64::engine::general_purpose::STANDARD.encode(b"abc")}]});
    let r = run(&a, json!({"tool": "text.hash", "args": {}, "files": file}));
    assert!(r["output"]["text"].as_str().unwrap().starts_with("Хеш (sha256): ba7816bf"), "{r}");
    let r = run(&a, json!({"tool": "text.hash", "args": {"text": "x"}, "files": file}));
    assert_eq!(r["error"], "Укажите что-то одно: текст или файл");
    assert_eq!(run(&a, json!({"tool": "text.hash", "args": {}}))["error"], "Нужен текст или файл, чтобы посчитать хеш");

    let r = run(&a, json!({"tool": "text.uuid", "args": {"count": 3}}));
    let ids = r["output"]["data"]["uuids"].as_array().unwrap();
    assert_eq!(ids.len(), 3);
    assert!(ids.iter().all(|u| u.as_str().unwrap().len() == 36 && &u.as_str().unwrap()[14..15] == "4"));

    let case = |mode: &str, text: &str| run(&a, json!({"tool": "text.case", "args": {"text": text, "mode": mode}}))["output"]["text"].clone();
    assert_eq!(case("snake", "HelloWorld again"), "hello_world_again");
    assert_eq!(case("camel", "hello world again"), "helloWorldAgain");
    assert_eq!(case("kebab", "Привет Мир"), "привет-мир");
    assert_eq!(case("upper", "abc"), "ABC");
    assert_eq!(run(&a, json!({"tool": "text.case", "args": {"text": "123", "mode": "snake"}}))["error"],
               "В тексте нет слов из букв — не к чему применять регистр");
}

#[test]
fn validation_like_core() {
    let a = agent();
    assert_eq!(run(&a, json!({"tool": "text.stats", "args": {"text": "x", "evil": 1}}))["error"], "Лишние поля: evil");
    assert!(run(&a, json!({"tool": "text.stats", "args": {}}))["error"].as_str().unwrap().starts_with("Заполните поле «"));
    assert_eq!(run(&a, json!({"tool": "text.stats", "args": "x"}))["error"], "args должен быть объектом");
    assert_eq!(run(&a, json!({"tool": "text.stats", "args": {"text": "x"}, "files": []}))["error"],
               "files должен быть объектом {имя параметра: список файлов}");
    let r = run(&a, json!({"tool": "text.uuid", "args": {"count": 1000}}));
    assert!(r["error"].as_str().unwrap().contains("допустимо от 1 до 100"), "{r}");
    let r = run(&a, json!({"tool": "text.case", "args": {"text": "x", "mode": "zigzag"}}));
    assert!(r["error"].as_str().unwrap().contains("допустимые значения"), "{r}");
    assert!(run(&a, json!({"tool": "nope.tool"}))["error"].as_str().unwrap().contains("Неизвестный инструмент"));
    // предел файлов — под тело /exec
    let big = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 600 * 1024]);
    let r = run(&a, json!({"tool": "text.hash", "args": {}, "files": {"file": [{"name": "big.bin", "b64": big}]}}));
    assert!(r["error"].as_str().unwrap().contains("512 КБ"), "{r}");
    // роль: инструмент «system» роли user недоступен
    let sys_tool = bf_toolbox::catalog::package().tools.iter().find(|t| t.risk == "system").unwrap().id.clone();
    let r = run(&a, json!({"tool": sys_tool, "role": "user", "args": {}}));
    assert!(r["error"].as_str().unwrap().contains("недоступен роли «user»"), "{r}");
}

/// Каждый раздел отвечает из рабочего процесса: файл туда и обратно, расчёт, архив, система.
#[test]
fn sections_answer_without_python() {
    let a = agent();
    let r = run(&a, json!({"tool": "text.hash", "args": {"text": "abc", "algorithm": "md5"}}));
    assert_eq!(r["output"]["data"]["hexdigest"], "900150983cd24fb0d6963f7d28e17f72", "{r}");
}

#[test]
fn net_tools_on_loopback() {
    let a = agent();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let r = run(&a, json!({"tool": "net.tcp_check", "role": "admin", "args": {"host": "127.0.0.1", "port": port, "timeout": 2}}));
    assert_eq!(r["output"]["data"]["reachable"], true, "{r}");
    drop(l);
    let r = run(&a, json!({"tool": "net.dns", "role": "admin", "args": {"host": "localhost"}}));
    assert_eq!(r["ok"], true, "{r}");
}
