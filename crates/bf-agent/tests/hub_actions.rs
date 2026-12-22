//! Перенос `tests/test_agent_capabilities_kept.py`, `test_agent_no_shell_bypass.py`,
//! `test_agent_llama_bypass.py`, `test_agent_keep_awake.py`, `test_agent_path_traversal.py`,
//! `test_agent_update.py` (в части узла) и проверка, что все 44 действия хаба известны узлу.
//! Система подменена (`FakeNodeHost`); сеть — только 127.0.0.1.
mod common;
use common::*;

use bf_agent::hubnode::{FakeNodeHost, downloads::safe_model_dest, sys::Call};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::{Duration, Instant};

fn ok(r: &(u16, Value)) -> bool {
    r.0 == 200 && r.1["ok"] == true
}

fn models(a: &Agent) -> std::path::PathBuf {
    a.node.models_dir().to_path_buf()
}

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

fn wait_job(a: &Agent, id: &str) -> Value {
    let t0 = Instant::now();
    loop {
        let list = a.node.downloads.list();
        if let Some(j) = list.iter().find(|j| j["id"] == id)
            && !["queued", "running"].contains(&j["status"].as_str().unwrap_or(""))
        {
            return j.clone();
        }
        assert!(t0.elapsed() < Duration::from_secs(30), "загрузка не завершилась");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn all_44_actions_known_to_node() {
    let a = agent();
    let list = bf_agent::hubnode::actions_list();
    assert_eq!(list.as_object().unwrap().len(), 44);
    for action in list.as_object().unwrap().keys() {
        let (st, r) = exec(&a, action, json!({"__probe": true}), Sign::V1(SECRET));
        if action == "finalize_v2" {
            // финализация миграции — только подписью v2
            assert_eq!(st, 403, "{r}");
            continue;
        }
        assert_eq!(st, 200, "{action}");
        let e = r["error"].as_str().unwrap_or("");
        assert!(!e.contains("неизвестное действие"), "{action}: {r}");
    }
    let (_, r) = exec(&a, "rm_rf", json!({}), Sign::V1(SECRET));
    assert!(r["error"] == "неизвестное действие: rm_rf" && r["actions"].as_array().unwrap().len() == 44, "{r}");
}

#[test]
fn shell_runs_and_custom_command_path_is_shell() {
    let a = agent_with(SECRET, |_| {}, FakeNodeHost::real_commands());
    let r = exec(&a, "shell", json!({"shell": "cmd", "command": "echo kept-shell", "timeout": 30}), Sign::V1(SECRET));
    assert!(ok(&r) && r.1["output"]["stdout"].as_str().unwrap().contains("kept-shell"), "{}", r.1);
    // секрет кластера дочерним процессам не передаётся
    let r = exec(&a, "shell", json!({"shell": "cmd", "command": "set", "timeout": 30}), Sign::V1(SECRET));
    assert!(ok(&r) && !r.1["output"]["stdout"].as_str().unwrap().contains(SECRET));
}

#[test]
fn gui_actions_dispatched() {
    let a = agent();
    for action in ["gui_screenshot", "gui_click", "gui_type", "gui_key", "gui_move", "gui_scroll", "gui_drag"] {
        let r = exec(&a, action, json!({"x": 1, "y": 1, "text": "t", "key": "ENTER"}), Sign::V1(SECRET));
        assert!(ok(&r), "{action} {}", r.1);
    }
    let gui: Vec<String> = a.host.calls().into_iter().filter_map(|c| if let Call::Gui(g) = c { Some(g) } else { None }).collect();
    assert_eq!(gui.len(), 7);
}

#[test]
fn download_from_any_host_lands_in_models_dir() {
    let a = agent();
    let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let base = files(vec![("/bartowski/Some-Repo-GGUF/resolve/main/Some-Q4_K_M.gguf", data.clone())]);
    let url = format!("{base}/bartowski/Some-Repo-GGUF/resolve/main/Some-Q4_K_M.gguf?download=true");
    let r = exec(&a, "download", json!({"source": format!("url:{url}"), "dest_subdir": "bartowski/Some-Repo-GGUF"}), Sign::V1(SECRET));
    assert!(ok(&r), "{}", r.1);
    let job = wait_job(&a, r.1["output"]["id"].as_str().unwrap());
    assert_eq!(job["status"], "done", "{job}");
    let dest = models(&a).join("bartowski").join("Some-Repo-GGUF").join("Some-Q4_K_M.gguf");
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert!(!dest.with_file_name("Some-Q4_K_M.gguf.part").exists());
    // повтор через /download и без подкаталога
    let r = Req::new("POST", "/download").json(&json!({"source": url, "dest_subdir": "bartowski/Some-Repo-GGUF"})).sign(Sign::V1(SECRET)).send(&a);
    assert_eq!(r.status, 200);
    assert_eq!(wait_job(&a, r.json()["id"].as_str().unwrap())["status"], "done");
    let r = Req::new("POST", "/download").json(&json!({"source": url})).sign(Sign::V1(SECRET)).send(&a);
    assert_eq!(wait_job(&a, r.json()["id"].as_str().unwrap())["status"], "done");
    assert_eq!(std::fs::read(models(&a).join("downloads").join("Some-Q4_K_M.gguf")).unwrap(), data);
    // список загрузок — по подписи
    let r = get(&a, "/downloads", Sign::V1(SECRET)).json();
    assert!(r["downloads"].as_array().unwrap().len() >= 3);
}

#[test]
fn llama_server_start_with_arbitrary_exe_host_model() {
    let a = agent();
    let exe = a.dir.path().join("custom").join("my-llama-server.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, b"").unwrap();
    let model = a.dir.path().join("elsewhere").join("big.gguf");
    std::fs::create_dir_all(model.parent().unwrap()).unwrap();
    std::fs::write(&model, b"GGUF").unwrap();
    let r = exec(&a, "llama_server_start", json!({"exe": exe, "host": "0.0.0.0", "model_path": model, "port": 18123}), Sign::V1(SECRET));
    assert!(ok(&r), "{}", r.1);
    let spawned = a.host.spawned();
    assert_eq!(spawned.len(), 1);
    let cmd = &spawned[0];
    let at = |f: &str| cmd[cmd.iter().position(|x| x == f).unwrap() + 1].clone();
    assert_eq!((cmd[0].as_str(), at("-m"), at("--host")), (exe.to_str().unwrap(), model.to_string_lossy().into_owned(), "0.0.0.0".into()));
}

#[test]
fn delete_model_and_llama_stop_only_llm_processes() {
    let a = agent();
    std::fs::create_dir_all(models(&a).join("pub")).unwrap();
    std::fs::write(models(&a).join("pub").join("old.gguf"), b"GGUF").unwrap();
    let r = exec(&a, "delete_model", json!({"path": "pub/old.gguf"}), Sign::V1(SECRET));
    assert!(ok(&r) && !models(&a).join("pub").join("old.gguf").exists(), "{}", r.1);
    assert_eq!(exec(&a, "delete_model", json!({"path": "../../x"}), Sign::V1(SECRET)).1["ok"], false);
    // чужой pid — не llama-server
    let r = exec(&a, "llama_server_stop", json!({"pid": std::process::id()}), Sign::V1(SECRET));
    assert!(r.1["ok"] == false && r.1["error"].as_str().unwrap().contains("не llama-server"), "{}", r.1);
    assert_eq!(exec(&a, "llama_server_stop", json!({"pid": "x; calc"}), Sign::V1(SECRET)).1["ok"], false);
    assert!(!a.host.calls().iter().any(|c| matches!(c, Call::Kill(_))));
    // процесс из списка LLM-серверов узла — можно
    a.host.procs.lock().unwrap().push(bf_agent::hubnode::sys::Proc { pid: 777, name: "llama-server.exe".into(), cmd: "--port 8090".into() });
    a.host.alive.lock().unwrap().push(777);
    a.host.reply("taskkill", 0, "SUCCESS: The process with PID 777 has been terminated.");
    let r = exec(&a, "llama_server_stop", json!({"pid": 777}), Sign::V1(SECRET));
    assert!(ok(&r), "{}", r.1);
    assert!(a.host.ran().iter().any(|c| c[0] == "taskkill" && c.contains(&"777".to_string())), "{:?}", a.host.ran());
}

#[test]
fn self_update_refused_like_embedded_agent() {
    let a = agent();
    let r = exec(&a, "self_update", json!({"url": "http://127.0.0.1:9/node_agent.py", "sha256": "0".repeat(64)}), Sign::V1(SECRET));
    assert!(r.0 == 200 && r.1["ok"] == false && r.1["error"].as_str().unwrap().contains("встроен в приложение"), "{}", r.1);
    // без подписи — 403
    assert_eq!(exec(&a, "self_update", json!({}), Sign::None).0, 403);
    // при NO_SHELL — отказ про ручное обновление, как у Python (C4)
    let b = agent_with(SECRET, |c| c.no_shell = true, FakeNodeHost::new());
    let r = exec(&b, "self_update", json!({"url": "http://127.0.0.1:9/x", "sha256": "0".repeat(64)}), Sign::V1(SECRET));
    assert!(r.1["error"].as_str().unwrap().contains("BLACKFOX_NO_SHELL") && r.1["error"].as_str().unwrap().contains("вручную"), "{}", r.1);
}

// ------------------------------------------------------------------ NO_SHELL (M7)

fn no_shell_agent() -> Agent {
    agent_with(SECRET, |c| c.no_shell = true, FakeNodeHost::new())
}

#[test]
fn no_shell_rejects_signed_execution() {
    let a = no_shell_agent();
    for (action, args) in [("shell", json!({"shell": "cmd", "command": "echo pwned"})), ("shell", json!({"shell": "powershell", "command": "Write-Output pwned"})),
        ("gui_screenshot", json!({})), ("gui_click", json!({"x": 1, "y": 1})), ("gui_type", json!({"text": "powershell -c pwned"})),
        ("gui_key", json!({"key": "ENTER"})), ("gui_move", json!({"x": 1, "y": 1})), ("custom:say_ok", json!({}))] {
        let (st, r) = exec(&a, action, args, Sign::V1(SECRET));
        assert!(st == 200 && r["ok"] == false && r["error"].as_str().unwrap().contains("BLACKFOX_NO_SHELL"), "{action} {r}");
    }
    assert!(a.host.calls().is_empty(), "{:?}", a.host.calls());
}

#[test]
fn no_shell_rejects_downloaded_file_as_exe_and_keeps_non_exec_actions() {
    let a = no_shell_agent();
    let m = models(&a);
    std::fs::create_dir_all(m.join("downloads")).unwrap();
    let evil = m.join("downloads").join("evil.exe");
    std::fs::write(&evil, b"MZ").unwrap();
    std::fs::write(m.join("m.gguf"), b"GGUF").unwrap();
    for model in ["m.gguf", "downloads/evil.exe"] {
        let (_, r) = exec(&a, "llama_server_start", json!({"exe": evil, "model_path": model}), Sign::V1(SECRET));
        assert!(r["ok"] == false && r["error"].as_str().unwrap().contains("BLACKFOX_NO_SHELL"), "{r}");
    }
    assert!(a.host.spawned().is_empty());
    std::fs::remove_file(&evil).unwrap();
    let (_, r) = exec(&a, "list_models_dir", json!({}), Sign::V1(SECRET));
    let paths: Vec<&str> = r["output"]["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["m.gguf"], "{r}");
    assert!(ok(&exec(&a, "delete_model", json!({"path": "m.gguf"}), Sign::V1(SECRET))));
}

fn llama_setup(a: &Agent) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let found = a.dir.path().join("lmstudio").join("extensions").join("backends").join("llama-server-fake.exe");
    std::fs::create_dir_all(found.parent().unwrap()).unwrap();
    std::fs::write(&found, b"").unwrap();
    std::fs::create_dir_all(models(a).join("pub")).unwrap();
    std::fs::write(models(a).join("pub").join("m.gguf"), b"GGUF").unwrap();
    let outside = a.dir.path().join("outside.gguf");
    std::fs::write(&outside, b"GGUF").unwrap();
    let other = a.dir.path().join("other-server.exe");
    std::fs::write(&other, b"").unwrap();
    (found, other, outside)
}

#[test]
fn llama_unsigned_start_is_403_and_without_secret_never_runs() {
    let a = agent();
    llama_setup(&a);
    let (st, r) = exec(&a, "llama_server_start", json!({"model_path": "pub/m.gguf"}), Sign::None);
    assert!(st == 403 && r["error"] == "forbidden");
    assert_eq!(exec(&a, "llama_server_start", json!({"model_path": "pub/m.gguf"}), Sign::V1("wrong-secret")).0, 403);
    let b = bare();
    let (_, other, outside) = llama_setup(&b);
    let (st, r) = exec(&b, "llama_server_start", json!({"exe": other, "model_path": outside}), Sign::None);
    assert!(st == 403 && r["error"] == "not_enrolled");
    assert!(a.host.spawned().is_empty() && b.host.spawned().is_empty());
}

#[test]
fn no_shell_closes_llama_bypasses_but_keeps_safe_launch() {
    let a = no_shell_agent();
    let (found, other, outside) = llama_setup(&a);
    for (args, why) in [(json!({"exe": other, "model_path": "pub/m.gguf"}), "найденный"),
                        (json!({"model_path": "pub/m.gguf", "host": "0.0.0.0"}), "127.0.0.1"),
                        (json!({"model_path": "pub/m.gguf", "host": "100.64.1.2"}), "127.0.0.1"),
                        (json!({"model_path": outside}), "каталога моделей"),
                        (json!({"model_path": "../../outside.gguf"}), "каталога моделей")] {
        let (st, r) = exec(&a, "llama_server_start", args.clone(), Sign::V1(SECRET));
        let e = r["error"].as_str().unwrap_or("");
        assert!(st == 200 && r["ok"] == false && e.contains("BLACKFOX_NO_SHELL") && e.contains(why), "{args} {r}");
    }
    assert!(a.host.spawned().is_empty());
    let r = exec(&a, "llama_server_start", json!({"model_path": "pub/m.gguf", "port": 18099}), Sign::V1(SECRET));
    assert!(ok(&r), "{}", r.1);
    let cmd = &a.host.spawned()[0];
    assert_eq!(Path::new(&cmd[0]), found.as_path());
    assert_eq!(cmd[cmd.iter().position(|x| x == "--host").unwrap() + 1], "127.0.0.1");
}

#[test]
fn lms_arguments_cannot_be_flags() {
    let a = agent();
    for (action, args) in [("lms_load", json!({"model": "--help"})), ("lms_load", json!({"model": "-y"})),
        ("lms_load", json!({"model": "qwen", "identifier": "--evil"})), ("lms_estimate", json!({"model": "--yes"})),
        ("lms_unload", json!({"identifier": "--all"})), ("lms_unload", json!({"identifier": "-x"})),
        ("download", json!({"source": "lms:--help"}))] {
        let (_, r) = exec(&a, action, args, Sign::V1(SECRET));
        assert!(r["ok"] == false && r["error"].as_str().unwrap().contains("'-'"), "{action} {r}");
    }
    assert!(a.host.ran().is_empty() && a.host.spawned().is_empty());
    assert_eq!(exec(&a, "download", json!({"source": "-y"}), Sign::V1(SECRET)).1["ok"], false);
}

// ------------------------------------------------------------------ keep_awake

#[test]
fn keep_awake_on_off_status_and_bad_arguments() {
    let a = agent();
    let r = exec(&a, "keep_awake", json!({"mode": "on", "cmd": "rm -rf /"}), Sign::V1(SECRET));
    assert!(ok(&r) && r.1["output"]["active"] == true, "{}", r.1);
    let r = exec(&a, "keep_awake", json!({"mode": "on"}), Sign::V1(SECRET));
    assert!(ok(&r));
    let r = exec(&a, "keep_awake", json!({"mode": "off"}), Sign::V1(SECRET));
    assert!(ok(&r) && r.1["output"]["active"] == false);
    assert_eq!(exec(&a, "keep_awake", json!({"mode": "status"}), Sign::V1(SECRET)).1["output"]["active"], false);
    let keeps: Vec<bool> = a.host.calls().into_iter().filter_map(|c| if let Call::Keep(b) = c { Some(b) } else { None }).collect();
    assert_eq!(keeps.last(), Some(&false));
    for args in [json!({"mode": "sleep"}), json!({"mode": "on", "hours": "abc"}), json!({"mode": "on", "hours": 1000}), json!({"mode": "on", "hours": -1})] {
        let r = exec(&a, "keep_awake", args.clone(), Sign::V1(SECRET));
        assert_eq!(r.1["ok"], false, "{args}");
    }
    assert!(!a.node.keep.lock().unwrap().active);
    let r = exec(&a, "keep_awake", json!({"mode": "on", "hours": 2}), Sign::V1(SECRET));
    assert!(ok(&r) && r.1["output"]["until"].as_str().is_some_and(|s| !s.is_empty()), "{}", r.1);
    let left = a.node.keep.lock().unwrap().until - bf_proto::unix_now();
    assert!(7000.0 < left && left <= 7200.0);
    // остановка исполнения удержание от сна не трогает
    assert!(!bf_agent::hubnode::state::HALT_ACTIONS.contains(&"keep_awake"));
}

#[test]
fn keep_awake_state_survives_restart_but_expired_is_not_restored() {
    let dir = tempfile::tempdir().unwrap();
    let start = || {
        let cfg = bf_agent::hubnode::Config::test(dir.path(), SECRET);
        let host = std::sync::Arc::new(FakeNodeHost::new());
        (bf_agent::hubnode::HubNode::start_with(cfg, host.clone(), None).unwrap(), host)
    };
    let (n, _) = start();
    assert_eq!(bf_agent::hubnode::actions::keep_awake(&n, &json!({"mode": "on"}))["ok"], true);
    let saved: Value = serde_json::from_slice(&std::fs::read(dir.path().join("keep_awake.json")).unwrap()).unwrap();
    assert_eq!(saved["on"], true);
    n.shutdown();
    drop(n);
    let (n, host) = start();
    assert!(n.keep.lock().unwrap().active, "восстановлено после перезапуска");
    assert!(host.calls().contains(&Call::Keep(true)));
    n.shutdown();
    drop(n);
    std::fs::write(dir.path().join("keep_awake.json"), serde_json::to_vec(&json!({"on": true, "until": bf_proto::unix_now() - 5.0})).unwrap()).unwrap();
    let (n, _) = start();
    assert!(!n.keep.lock().unwrap().active);
    n.shutdown();
}

// ------------------------------------------------------------------ path traversal (C1)

#[test]
fn bad_file_names_and_subdirs_rejected() {
    let d = tempfile::tempdir().unwrap();
    for url in ["https://example.com/..%2F..%2Fevil.gguf", "https://example.com/%2e%2e%2f%2e%2e%2fevil.gguf", "https://example.com/x/%2Fetc%2Fpasswd",
        "https://example.com/C:%5CWindows%5Cevil.gguf", "https://example.com/%5C%5Cserver%5Cshare%5Cx.gguf", "https://example.com/..%5Cevil.gguf",
        "https://example.com/evil%00.gguf", "https://example.com/..", "https://example.com/CON.gguf", "https://huggingface.co/r/CON%20.gguf",
        "https://example.com/nul%20%20.txt", "https://example.com/COM%C2%B9.gguf", "https://example.com/LPT%C2%B3.bin",
        "https://example.com/model.gguf.", "https://example.com/.hidden", "file:///etc/passwd"] {
        assert!(safe_model_dest(d.path(), url, "").is_err(), "{url}");
    }
    for sub in ["../x", "a/../../x", "..", "/abs", "C:\\x", "a\\b", "C:", "a/b/c/d", "a/./b", "a//..//b", "a/ b", "COM¹", "a/LPT²", "nul"] {
        assert!(safe_model_dest(d.path(), "https://example.com/model.gguf", sub).is_err(), "{sub}");
    }
}

#[test]
fn good_paths_stay_inside() {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let p = safe_model_dest(d.path(), "https://huggingface.co/a/b/resolve/main/Qwen3-4B-Q4_K_M.gguf?download=true", "bartowski/Qwen3-4B-GGUF").unwrap();
    assert_eq!(p, base.join("bartowski").join("Qwen3-4B-GGUF").join("Qwen3-4B-Q4_K_M.gguf"));
    assert_eq!(safe_model_dest(d.path(), "http://10.0.0.5:8000/m%20(1).gguf", "").unwrap(), base.join("downloads").join("m (1).gguf"));
    assert_eq!(safe_model_dest(d.path(), "https://example.com/", "").unwrap(), base.join("downloads").join("model.bin"));
    assert_eq!(safe_model_dest(d.path(), "https://example.com/Concord.gguf", "").unwrap().file_name().unwrap(), "Concord.gguf");
    assert_eq!(safe_model_dest(d.path(), "https://example.com/com10.gguf", "").unwrap().file_name().unwrap(), "com10.gguf");
}

fn junction(link: &Path, target: &Path) -> bool {
    std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn junction_in_chain_rejected_but_models_dir_itself_may_be_a_link() {
    let d = tempfile::tempdir().unwrap();
    let models = d.path().join("models");
    let outside = d.path().join("outside");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    if !junction(&models.join("evil"), &outside) {
        eprintln!("mklink /J недоступен — пропуск");
        return;
    }
    let e = safe_model_dest(&models, "https://example.com/model.gguf", "evil").unwrap_err();
    assert!(e.contains("ссылка"), "{e}");
    std::fs::create_dir_all(models.join("pub")).unwrap();
    assert!(junction(&models.join("pub").join("repo"), &outside));
    assert!(safe_model_dest(&models, "https://example.com/model.gguf", "pub/repo").unwrap_err().contains("ссылка"));
    let _ = std::fs::remove_dir(models.join("evil"));
    let _ = std::fs::remove_dir(models.join("pub").join("repo"));
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    // каталог моделей, перенесённый ссылкой, — законная настройка
    let real = d.path().join("real_models");
    std::fs::create_dir_all(&real).unwrap();
    assert!(junction(&d.path().join("models_link"), &real));
    let p = safe_model_dest(&d.path().join("models_link"), "https://example.com/model.gguf", "pub").unwrap();
    assert_eq!(p, real.canonicalize().unwrap().join("pub").join("model.gguf"));
}

#[test]
fn traversal_via_exec_and_download_endpoint() {
    let a = agent();
    let (st, r) = exec(&a, "download", json!({"source": "url:https://example.com/..%2F..%2F..%2Fescaped.gguf"}), Sign::V1(SECRET));
    assert!(st == 200 && r["ok"] == false && r["error"].as_str().unwrap().contains("имя файла"), "{r}");
    let (st, r) = exec(&a, "download", json!({"source": "https://example.com/model.gguf", "dest_subdir": "../x"}), Sign::V1(SECRET));
    assert!(st == 200 && r["ok"] == false && r["error"].as_str().unwrap().contains("подкаталог"), "{r}");
    let r = Req::new("POST", "/download").json(&json!({"source": "url:https://example.com/..%2Fescaped.gguf"})).sign(Sign::V1(SECRET)).send(&a);
    assert!(r.status == 400 && r.json()["error"].is_string());
    assert!(a.node.downloads.list().is_empty(), "задача даже не создана");
}

// ------------------------------------------------------------------ ограничения владельца и остановка

#[test]
fn owner_policy_restricts_and_is_logged() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("agent.json"), br#"{"restrict": ["shell"]}"#).unwrap();
    let cfg = bf_agent::hubnode::Config::test(dir.path(), SECRET);
    let host = std::sync::Arc::new(FakeNodeHost::new());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s2 = seen.clone();
    let n = bf_agent::hubnode::HubNode::start_with(cfg, host.clone(), Some(Box::new(move |m: &str| s2.lock().unwrap().push(m.to_string())))).unwrap();
    let a = Agent { node: n, host, dir };
    let (_, r) = exec(&a, "shell", json!({"command": "echo x", "password": "p@ss"}), Sign::V1(SECRET));
    assert!(r["ok"] == false && r["error"] == "restricted_on_node" && r["restricted"] == "shell", "{r}");
    assert!(a.host.calls().is_empty());
    let log = std::fs::read_to_string(a.dir.path().join("actions.log")).unwrap();
    assert!(log.contains("restricted_on_node") && !log.contains("p@ss"), "{log}");
    // разрешённое действие проходит и попадает в журнал профиля (audit.log) через приёмник
    let (_, r) = exec(&a, "keep_awake", json!({"mode": "status"}), Sign::V1(SECRET));
    assert_eq!(r["ok"], true);
    let (_, r) = exec(&a, "llama_server_stop", json!({"pid": 1}), Sign::V1(SECRET));
    assert_eq!(r["ok"], false);
    assert!(seen.lock().unwrap().iter().any(|m| m.starts_with("hub-node ")), "{:?}", seen.lock().unwrap());
}
