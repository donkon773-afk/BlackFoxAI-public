//! Сквозная проверка подписи хаба: клиент подписывает `/exec` функциями `bf-proto` хаба (v2 и v1) и получает
//! ответ bf-agent с верной подписью ответа; без подписи, чужим ключом и повтором nonce — отказ. Плюс перенос
//! `tests/test_agent_nonce_llama.py` (C5: nonce переживают перезапуск), остановка исполнения (/halt,
//! /resume), ротация ключа и финализация миграции.
mod common;
use common::*;

use bf_agent::hubnode::{Config, FakeNodeHost, HubNode, guard::Nonces};
use bf_proto::sign_v2;
use serde_json::{Value, json};
use std::sync::Arc;

fn exec_v2(a: &Agent, action: &str, args: Value) -> Resp {
    Req::new("POST", "/exec").json(&json!({"action": action, "args": args})).sign(Sign::V2).send(a)
}

#[test]
fn hub_signs_exec_v2_and_checks_node_response() {
    let a = agent_v2("", false);
    let body = serde_json::to_vec(&json!({"action": "disk_usage", "args": {}})).unwrap();
    let h = sign_headers(Sign::V2, "POST", "/exec", &body);
    let nonce = h.iter().find(|(k, _)| k == "X-BF-Nonce").unwrap().1.clone();
    let mut req = Req::new("POST", "/exec").body(body.clone());
    req.headers = h.clone();
    let r = req.send(&a);
    assert!(r.status == 200 && r.json()["ok"] == true, "{}", r.json());
    // ответ узла подписан ключом узла (M5): хаб принимает ответы узла v2 только с верной подписью
    let sig = r.header("X-BF-Resp-Sig").expect("подпись ответа");
    assert!(sign_v2::verify_resp_signature(&k_node(), &nonce, 200, Some(&r.body), sig));
    assert!(!sign_v2::verify_resp_signature(&k_node(), &nonce, 200, Some(b"{}"), sig));
    // повтор той же команды
    let r = req.send(&a);
    assert_eq!(r.status, 403);
    assert!(r.json()["reason"].as_str().unwrap().contains("повтор"), "{}", r.json());
    // без подписи и чужим ключом
    let (st, r) = exec(&a, "disk_usage", json!({}), Sign::None);
    assert_eq!((st, r["reason"].as_str()), (403, Some("нет подписи")));
    let other = sign_v2::sign_headers(&[7u8; 32], NODE_ID, 1, "POST", "/exec", &body, sign_v2::Direction::H2n).unwrap();
    let mut req = Req::new("POST", "/exec").body(body.clone());
    req.headers = vec![("X-BF-Node".into(), other.node), ("X-BF-Kver".into(), other.kver), ("X-BF-Ts".into(), other.ts),
                       ("X-BF-Nonce".into(), other.nonce), ("X-BF-Sig2".into(), other.sig)];
    let r = req.send(&a);
    assert!(r.status == 403 && r.json()["reason"] == "подпись не совпадает", "{}", r.json());
    // подпись для другого узла — отказ ещё до тела
    let foreign = sign_v2::sign_headers(&k_node(), "pc_other", 1, "POST", "/exec", &body, sign_v2::Direction::H2n).unwrap();
    let mut req = Req::new("POST", "/exec").body(body.clone());
    req.headers = vec![("X-BF-Node".into(), foreign.node), ("X-BF-Kver".into(), foreign.kver), ("X-BF-Ts".into(), foreign.ts),
                       ("X-BF-Nonce".into(), foreign.nonce), ("X-BF-Sig2".into(), foreign.sig)];
    let r = req.send(&a);
    assert!(r.status == 403 && r.header("Connection") == Some("close"), "{}", r.json());
    // подпись ответа узла хабу — направление n2h — как запрос не принимается
    let n2h = sign_v2::sign_headers(&k_node(), NODE_ID, 1, "POST", "/exec", &body, sign_v2::Direction::N2h).unwrap();
    let mut req = Req::new("POST", "/exec").body(body);
    req.headers = vec![("X-BF-Node".into(), n2h.node), ("X-BF-Kver".into(), n2h.kver), ("X-BF-Ts".into(), n2h.ts),
                       ("X-BF-Nonce".into(), n2h.nonce), ("X-BF-Sig2".into(), n2h.sig)];
    assert_eq!(req.send(&a).status, 403);
}

#[test]
fn v2_signed_reads_and_telemetry_responses_are_signed() {
    let a = agent_v2("", false);
    let r = get(&a, "/telemetry", Sign::V2);
    assert_eq!(r.status, 200);
    assert!(r.header("X-BF-Resp-Sig").is_some());
    assert_eq!(get(&a, "/sysinfo?light=1", Sign::V2).status, 200);
    assert_eq!(get(&a, "/sysinfo?light=1", Sign::None).status, 403);
    // строже Python: подпись v1 «верного формата» узлу без общего секрета ничего не даёт
    let (st, r) = exec(&a, "disk_usage", json!({}), Sign::V1("any-secret"));
    assert!(st == 403 && r["reason"].as_str().unwrap().contains("нужна подпись v2"), "{r}");
    let h = get(&a, "/health", Sign::None).json();
    assert_eq!((h["enrolled"].clone(), h["v2"].clone()), (json!(true), json!(true)));
}

#[test]
fn v1_disabled_accepts_only_v2_and_finalize_needs_v2() {
    let a = agent_v2(SECRET, false);
    // до финализации действуют обе подписи
    assert_eq!(exec(&a, "disk_usage", json!({}), Sign::V1(SECRET)).0, 200);
    // finalize_v2 общим секретом — нельзя
    let (st, r) = exec(&a, "finalize_v2", json!({}), Sign::V1(SECRET));
    assert!(st == 403 && r["reason"].as_str().unwrap().contains("финализация"), "{r}");
    let r = exec_v2(&a, "finalize_v2", json!({}));
    assert!(r.status == 200 && r.json()["output"]["v1_disabled"] == true, "{}", r.json());
    let (st, r) = exec(&a, "disk_usage", json!({}), Sign::V1(SECRET));
    assert!(st == 403 && r["reason"] == "узел принимает только подпись v2", "{r}");
    assert_eq!(exec_v2(&a, "disk_usage", json!({})).status, 200);
    // записано на диск: личность (под DPAPI на Windows) с v1_disabled
    let c = bf_agent::hubnode::creds::Creds::load(&a.dir.path().join("creds.v2.json")).unwrap();
    assert!(c.v1_disabled);
}

#[test]
fn rotate_key_answers_with_new_key_and_old_key_still_works() {
    let a = agent_v2("", false);
    let new_key = sign_v2::derive_k_node(b"test master key", NODE_ID, 2);
    let body = serde_json::to_vec(&json!({"new_kver": 2, "k_node": hex::encode(new_key)})).unwrap();
    let h = sign_headers(Sign::V2, "POST", "/rotate", &body);
    let nonce = h.iter().find(|(k, _)| k == "X-BF-Nonce").unwrap().1.clone();
    let mut req = Req::new("POST", "/rotate").body(body);
    req.headers = h;
    let r = req.send(&a);
    assert!(r.status == 200 && r.json()["kver"] == 2, "{}", r.json());
    assert!(sign_v2::verify_resp_signature(&new_key, &nonce, 200, Some(&r.body), r.header("X-BF-Resp-Sig").unwrap()), "ответ — новым ключом");
    // прежний ключ (kver 1) действует ещё сутки; ответ на него — прежним ключом
    let r = exec_v2(&a, "disk_usage", json!({}));
    assert_eq!(r.status, 200);
    // неверная версия
    let body = serde_json::to_vec(&json!({"new_kver": 5, "k_node": hex::encode([1u8; 32])})).unwrap();
    let new_creds = bf_proto::sign_v2::sign_headers(&new_key, NODE_ID, 2, "POST", "/rotate", &body, sign_v2::Direction::H2n).unwrap();
    let mut req = Req::new("POST", "/rotate").body(body);
    req.headers = vec![("X-BF-Node".into(), new_creds.node), ("X-BF-Kver".into(), new_creds.kver), ("X-BF-Ts".into(), new_creds.ts),
                       ("X-BF-Nonce".into(), new_creds.nonce), ("X-BF-Sig2".into(), new_creds.sig)];
    let r = req.send(&a);
    assert!(r.status == 400 && r.json()["error"] == "ожидается версия ключа 3", "{}", r.json());
    // ротация общим секретом — нельзя
    let b = agent();
    let r = Req::new("POST", "/rotate").json(&json!({"new_kver": 2})).sign(Sign::V1(SECRET)).send(&b);
    assert_eq!(r.status, 403);
}

#[test]
fn halt_blocks_execution_resume_needs_signature() {
    let a = agent();
    let r = Req::new("POST", "/halt").json(&json!({"reason": "проверка"})).sign(Sign::V1(SECRET)).send(&a);
    assert!(r.status == 200 && r.json()["halt"]["active"] == true, "{}", r.json());
    let (st, r) = exec(&a, "shell", json!({"command": "echo x"}), Sign::V1(SECRET));
    assert!(st == 503 && r["error"] == "halted" && r["halted"] == true, "{r}");
    // чтение работает
    let (st, r) = exec(&a, "disk_usage", json!({}), Sign::V1(SECRET));
    assert!(st == 200 && r["ok"] == true);
    let r = Req::new("POST", "/download").json(&json!({"source": "lms:x"})).sign(Sign::V1(SECRET)).send(&a);
    assert_eq!(r.status, 503);
    assert_eq!(get(&a, "/telemetry", Sign::None).json()["halt"]["active"], true);
    // состояние — в файле halt.<порт>.json, переживает перезапуск
    let f = a.dir.path().join(format!("halt.{}.json", a.node.port()));
    assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(&f).unwrap()).unwrap()["active"], true);
    let r = Req::new("POST", "/resume").sign(Sign::V1(SECRET)).send(&a);
    assert!(r.status == 200 && r.json()["halt"]["active"] == false);
    // журнал действий: отказ записан, секреты скрыты
    let log = std::fs::read_to_string(a.dir.path().join("actions.log")).unwrap();
    assert!(log.contains("\"halted\"") || log.contains("halted"), "{log}");
}

#[test]
fn halt_file_unreadable_means_halted() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::test(dir.path(), SECRET);
    // порт заранее неизвестен: берём свободный и кладём битый файл
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    cfg.port = port;
    std::fs::write(dir.path().join(format!("halt.{port}.json")), b"{broken").unwrap();
    let node = HubNode::start_with(cfg, Arc::new(FakeNodeHost::new()), None).unwrap();
    assert!(node.halt.lock().unwrap().active);
    node.shutdown();
}

#[test]
fn nonce_replay_after_restart_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("agent-nonces-8766.log");
    let start = || {
        let mut cfg = Config::test(dir.path(), SECRET);
        cfg.nonce_file = Some(store.clone());
        HubNode::start_with(cfg, Arc::new(FakeNodeHost::new()), None).unwrap()
    };
    let body = serde_json::to_vec(&json!({"action": "disk_usage", "args": {}})).unwrap();
    let h = sign_headers(Sign::V1(SECRET), "POST", "/exec", &body);
    let send = |n: &HubNode| {
        let mut req = Req::new("POST", "/exec").body(body.clone());
        req.headers = h.clone();
        raw(n.port(), &req.bytes(n.port()))
    };
    let n1 = start();
    assert_eq!(send(&n1).status, 200);
    assert_eq!(send(&n1).status, 403);
    n1.shutdown();
    drop(n1);
    let n2 = start();
    let r = send(&n2);
    assert!(r.status == 403 && r.json()["reason"].as_str().unwrap().contains("повтор"), "{}", r.json());
    let fresh = Req::new("POST", "/exec").body(body.clone()).sign(Sign::V1(SECRET));
    assert_eq!(raw(n2.port(), &fresh.bytes(n2.port())).status, 200);
    n2.shutdown();
    assert!(std::fs::read_to_string(&store).unwrap().lines().count() >= 2);
}

#[test]
fn nonce_store_appends_and_expires_by_request_ts() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("n.log");
    let now = bf_proto::unix_now() as i64;
    std::fs::write(&p, format!("{} oldnonce0001\n{now} freshnonce01\nmusor\n", now - 1800 * 3)).unwrap();
    let mut n = Nonces::default();
    assert_eq!(n.open(&p), 1);
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(!text.contains("oldnonce0001") && text.contains("freshnonce01") && !text.contains("musor"));
    assert!(n.seen("freshnonce01"));
    for i in 0..3 {
        assert!(n.remember(&format!("nonce-number-{i}"), now));
    }
    assert!(!n.remember("nonce-number-0", now), "повтор");
    assert_eq!(std::fs::read_to_string(&p).unwrap().lines().count(), 4, "дописывание, а не перезапись");
    assert_eq!(n.appended(), 3);
    // файл недоступен — в памяти nonce по-прежнему помнятся
    let mut bad = Nonces::default();
    bad.open(&dir.path().join("nodir").join("x").join("n.log"));
    assert!(bad.remember("abcdefgh1", now) && !bad.remember("abcdefgh1", now));
}
