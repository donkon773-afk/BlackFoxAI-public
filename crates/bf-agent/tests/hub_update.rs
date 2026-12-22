//! Самообновление bf-agent с хаба (этап 5): bf-agent.exe по sha256 из подписанной команды, подписанный выпуск
//! на узле с закреплённым ключом (запрет отката, только свой состав файлов), отказ на команду Python-агента; узел
//! машины хаба (`HubNode::local`). Система подменена (`FakeNodeHost`), сеть — только 127.0.0.1.
mod common;
use common::*;

use bf_agent::hubnode::{Config, FakeNodeHost, HubNode, sys::Call};
use rsa::traits::PublicKeyParts;
use serde_json::{Value, json};
use sha2::Digest;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Файловый сервер на 127.0.0.1: путь → байты.
fn files(blobs: Vec<(&'static str, Vec<u8>)>) -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let blobs = blobs.clone();
            std::thread::spawn(move || {
                let mut rd = BufReader::new(&s);
                let mut line = String::new();
                rd.read_line(&mut line).unwrap_or(0);
                let path = line.split_whitespace().nth(1).unwrap_or("").split('?').next().unwrap_or("").to_string();
                loop {
                    let mut h = String::new();
                    if rd.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let data = blobs.iter().find(|(p, _)| *p == path).map(|(_, d)| d.clone());
                let mut w = &s;
                let (code, body) = match data {
                    Some(d) => ("200 OK", d),
                    None => ("404 Not Found", vec![]),
                };
                let _ = write!(w, "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = w.write_all(&body);
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn sha(b: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(b))
}

const OLD: &[u8] = b"MZ old bf-agent";
const NEW: &[u8] = b"MZ new bf-agent build";

/// Узел, чей «свой EXE» — файл во временной папке (не исполняемый файл теста).
fn agent_exe(tune: impl FnOnce(&Path)) -> (Agent, PathBuf, tempfile::TempDir) {
    let exe_dir = tempfile::tempdir().unwrap();
    let exe = exe_dir.path().join("bf-agent.exe");
    std::fs::write(&exe, OLD).unwrap();
    let a = agent_with(
        SECRET,
        |c| {
            c.exe = exe.clone();
            c.args = vec!["--hub-only".into(), "--hidden".into()];
            tune(&c.dir);
        },
        FakeNodeHost::new(),
    );
    (a, exe, exe_dir)
}

fn wait_restart(a: &Agent) -> Vec<String> {
    let t0 = Instant::now();
    loop {
        if let Some(args) = a.host.calls().iter().find_map(|c| match c {
            Call::Restart(args) => Some(args.clone()),
            _ => None,
        }) {
            return args;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "перезапуска нет");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn update_by_hash_replaces_exe_and_restarts() {
    let (a, exe, _d) = agent_exe(|_| {});
    let base = files(vec![("/e/bundle/bf-agent.exe", NEW.to_vec())]);
    let url = format!("{base}/e/bundle/bf-agent.exe?u=ticket");
    // чужой хэш — отказ, файл на месте
    let r = exec(&a, "self_update", json!({"agent": "bf-agent", "url": url, "sha256": "0".repeat(64)}), Sign::V1(SECRET));
    assert!(r.1["ok"] == false && r.1["error"].as_str().unwrap().contains("не совпал"), "{}", r.1);
    assert_eq!(std::fs::read(&exe).unwrap(), OLD);
    // верный — замена, прежний EXE в .old, перезапуск теми же аргументами
    let r = exec(&a, "self_update", json!({"agent": "bf-agent", "url": url, "sha256": sha(NEW)}), Sign::V1(SECRET));
    assert!(r.0 == 200 && r.1["ok"] == true, "{}", r.1);
    assert_eq!(r.1["output"]["to"], json!(&sha(NEW)[..12]));
    assert_eq!(std::fs::read(&exe).unwrap(), NEW);
    assert_eq!(std::fs::read(exe.with_file_name("bf-agent.exe.old")).unwrap(), OLD);
    assert_eq!(wait_restart(&a), vec!["--hub-only", "--hidden"]);
    assert!(a.host.calls().iter().any(|c| matches!(c, Call::Exit(0))));
    // та же сборка — ничего не скачивается и не перезапускается
    let r = exec(&a, "self_update", json!({"agent": "bf-agent", "url": "http://127.0.0.1:9/x", "sha256": sha(NEW)}), Sign::V1(SECRET));
    assert!(r.1["ok"] == true && r.1["output"]["unchanged"] == true, "{}", r.1);
}

#[test]
fn not_a_windows_program_refused() {
    let (a, exe, _d) = agent_exe(|_| {});
    let bad = b"#!/bin/sh\necho".to_vec();
    let base = files(vec![("/x", bad.clone())]);
    let r = exec(&a, "self_update", json!({"agent": "bf-agent", "url": format!("{base}/x"), "sha256": sha(&bad)}), Sign::V1(SECRET));
    assert!(r.1["error"].as_str().unwrap().contains("не программа Windows"), "{}", r.1);
    assert_eq!(std::fs::read(&exe).unwrap(), OLD);
}

/// Ключ выпуска 2048 бит (на узле проверяется от 2048) и подпись манифеста, как у хаба.
struct Key(rsa::RsaPrivateKey);

impl Key {
    fn new() -> Key {
        Key(rsa::RsaPrivateKey::new(&mut rand_core::OsRng, 2048).unwrap())
    }
    fn pub_json(&self) -> Value {
        json!({"n": self.0.n().to_str_radix(16), "e": 65537})
    }
    fn sign(&self, manifest: &Value) -> String {
        let canon = bf_proto::release::canonical(manifest).unwrap();
        let sig = self.0.sign(rsa::Pkcs1v15Sign::new::<sha2::Sha256>(), &sha2::Sha256::digest(&canon)).unwrap();
        hex::encode(sig)
    }
}

fn manifest(seq: i64, files: Value) -> Value {
    json!({"v": 1, "channel": "stable", "seq": seq, "build": "b", "created": 1, "next_release_pub": null, "files": files})
}

#[test]
fn pinned_node_takes_only_signed_bf_agent_release() {
    let key = Key::new();
    let pubj = key.pub_json();
    let (a, exe, _d) = agent_exe(|dir| {
        std::fs::write(dir.join("release_pub.json"), pubj.to_string()).unwrap();
        std::fs::write(dir.join("release_seq"), "3").unwrap();
    });
    let base = files(vec![("/e/release/bf-agent.exe", NEW.to_vec())]);
    let urls = json!({"bf-agent.exe": format!("{base}/e/release/bf-agent.exe?u=t")});
    let good = manifest(4, json!([{"name": "bf-agent.exe", "sha256": sha(NEW), "size": NEW.len()}]));
    let run = |args: Value| exec(&a, "self_update", args, Sign::V1(SECRET)).1;
    let error = |v: &Value| v["error"].as_str().unwrap_or("").to_string();
    // без манифеста — только подписанные выпуски (sha256 из команды ничего не решает)
    let r = run(json!({"agent": "bf-agent", "url": format!("{base}/e/release/bf-agent.exe"), "sha256": sha(NEW)}));
    assert!(error(&r).contains("только подписанные"), "{r}");
    // чужая подпись
    let other = Key::new();
    let r = run(json!({"agent": "bf-agent", "manifest": good, "sig": other.sign(&good), "urls": urls}));
    assert!(error(&r).contains("подпись релиза не прошла"), "{r}");
    // выпуск Python-агента — не для bf-agent
    let py = manifest(5, json!([{"name": "node_agent.py", "sha256": sha(b"x"), "size": 1}, {"name": "shield.py", "sha256": sha(b"y"), "size": 1}]));
    let r = run(json!({"agent": "bf-agent", "manifest": py, "sig": key.sign(&py), "urls": urls}));
    assert!(error(&r).contains("встроен в приложение"), "{r}");
    // лишний файл в составе
    let extra = manifest(5, json!([{"name": "bf-agent.exe", "sha256": sha(NEW), "size": 1}, {"name": "x.dll", "sha256": sha(b"x"), "size": 1}]));
    let r = run(json!({"agent": "bf-agent", "manifest": extra, "sig": key.sign(&extra), "urls": urls}));
    assert!(error(&r).contains("состав файлов"), "{r}");
    // откат: номер не выше применённого
    let old = manifest(3, json!([{"name": "bf-agent.exe", "sha256": sha(NEW), "size": NEW.len()}]));
    let r = run(json!({"agent": "bf-agent", "manifest": old, "sig": key.sign(&old), "urls": urls}));
    assert!(error(&r).contains("откат релиза запрещён"), "{r}");
    assert_eq!(std::fs::read(&exe).unwrap(), OLD);
    // верный выпуск: файл с адреса из urls, номер записан
    let r = run(json!({"agent": "bf-agent", "manifest": good, "sig": key.sign(&good), "urls": urls, "sha256": "0".repeat(64)}));
    assert!(r["ok"] == true && r["output"]["release"] == 4, "{r}");
    assert_eq!(std::fs::read(&exe).unwrap(), NEW);
    assert_eq!(std::fs::read_to_string(a.dir.path().join("release_seq")).unwrap(), "4");
    wait_restart(&a);
    // тот же выпуск ещё раз — откат
    let r = run(json!({"agent": "bf-agent", "manifest": good, "sig": key.sign(&good), "urls": urls}));
    assert!(error(&r).contains("откат релиза запрещён"), "{r}");
}

#[test]
fn local_node_of_hub_runs_without_port_or_signature() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(FakeNodeHost::new());
    let node = HubNode::local(Config::test(dir.path(), ""), host.clone()).unwrap();
    assert_eq!(node.addr.port(), 0, "узел машины хаба порт не занимает");
    assert_eq!(node.build, "local");
    let run = |action: &str, args: Value| bf_agent::hubnode::actions::run_action(&node, action, &args, None);
    // сам хаб на своей машине — как local=True у Python: подписи не нужно
    let r = run("runtime_status", json!({}));
    assert!(r["ok"] == true, "{r}");
    // самообновление и замер скорости — только по сети с подписью
    let r = run("self_update", json!({"agent": "bf-agent", "url": "http://127.0.0.1:9/x", "sha256": "0".repeat(64)}));
    assert!(r["error"].as_str().unwrap().contains("подписанному каналу"), "{r}");
    let r = run("net_speed", json!({}));
    assert!(r["ok"] == false, "{r}");
    // остановка исполнения узла к хабу на своей машине не относится (local=True)
    node.halt.lock().unwrap().set(true, "agent", "test");
    let r = run("runtime_status", json!({}));
    assert!(r["ok"] == true, "{r}");
}
