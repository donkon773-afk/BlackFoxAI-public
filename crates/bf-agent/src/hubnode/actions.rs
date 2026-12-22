//! Белый список действий хаба (`/exec`): `run_action`, `_run_action` (node_agent.py стр. ~4778–5060),
//! `run_shell` (~2677), `keep_awake` (~4662), `net_speed_start` (~4570), `llama_server_*`, `lms_*`,
//! `delete_model`, `models_dir_listing`, `_llama_no_shell_check` (~3034).
//!
//! Сначала — остановка исполнения (halt) и ограничения человека на узле, затем действие; исполняющие и
//! меняющие действия пишутся в `actions.log` и в журнал аудита узла bf-agent.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Value, json};

use super::engines;
use super::state::{self, HALT_ACTIONS};
use super::{HubNode, py_int, py_str, truthy};

pub const NO_SHELL_ERROR: &str = "выполнение команд на этом узле выключено (BLACKFOX_NO_SHELL)";
pub const SHELL_MAX_OUTPUT: usize = 60_000;
const ENGINE_ACTIONS: [&str; 9] = [
    "runtime_start", "runtime_stop", "lms_load", "lms_unload", "lms_server", "llama_server_start",
    "llama_server_stop", "ollama_load", "ollama_unload",
];

fn err(msg: impl Into<String>) -> Value {
    json!({"ok": false, "error": msg.into()})
}

fn arg_str(args: &Value, k: &str) -> String {
    py_str(args.get(k).unwrap_or(&Value::Null))
}

/// `int(args[k])` для необязательного аргумента: нет или пусто — None, не число — ошибка.
fn arg_int(args: &Value, k: &str) -> Result<Option<i64>, String> {
    match args.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) if !truthy(v) => Ok(None),
        Some(v) => py_int(v)
            .map(Some)
            .ok_or_else(|| format!("invalid literal for int() with base 10: '{}'", py_str(v))),
    }
}

/// Исполнить одно действие от хаба (`run_action`, по сети всегда `local=False`; узел машины хаба — `HubNode::local`).
pub fn run_action(node: &Arc<HubNode>, action: &str, args: &Value, peer: Option<IpAddr>) -> Value {
    let args = if args.is_object() { args.clone() } else { json!({}) };
    if node.cfg.local {
        // `local=True`: вызов из процесса хаба на его же машине — без остановки исполнения, ограничений и журнала
        return dispatch(node, action, &args, None);
    }
    let log = node.actions_log.as_deref();
    {
        let mut h = node.halt.lock().unwrap();
        h.refresh();
        if h.active && state::halt_blocks(action) {
            let res = json!({"ok": false, "error": "halted", "halted": true, "since": h.since, "reason": h.reason});
            drop(h);
            state::actions_log(log, action, &args, &res);
            return res;
        }
    }
    let item = state::policy_item(action);
    if !item.is_empty() && node.policy.lock().unwrap().restrict().iter().any(|i| i == item) {
        let res = json!({"ok": false, "error": "restricted_on_node", "restricted": item,
                         "message": format!("на этом узле возможность «{item}» выключена его владельцем")});
        state::actions_log(log, action, &args, &res);
        return res;
    }
    let res = dispatch(node, action, &args, peer);
    if !item.is_empty() || HALT_ACTIONS.contains(&action) {
        state::actions_log(log, action, &args, &res);
        node.audit(&format!(
            "hub-node {action}: {}",
            if res.get("ok").is_some_and(truthy) { "ok".to_string() } else { py_str(res.get("error").unwrap_or(&Value::Null)).chars().take(120).collect() }
        ));
    }
    res
}

fn dispatch(node: &Arc<HubNode>, action: &str, args: &Value, peer: Option<IpAddr>) -> Value {
    if ENGINE_ACTIONS.contains(&action) {
        node.hello_later(&[3, 20, 60]);
    }
    match run(node, action, args, peer) {
        Ok(v) => v,
        Err(e) => err(e),
    }
}

fn run(node: &Arc<HubNode>, action: &str, args: &Value, peer: Option<IpAddr>) -> Result<Value, String> {
    // подписанный канал или сам хаб на своей машине (`local=True`)
    let creds = node.has_creds() || node.cfg.local;
    if action == "net_speed" {
        let Some(peer) = peer.filter(|_| creds) else {
            return Ok(err("Для измерения нужна подписанная команда удалённого хаба"));
        };
        return Ok(json!({"ok": true, "output": net_speed_start(node, args, peer)?}));
    }
    if action.starts_with("runtime_") {
        if !creds {
            return Ok(err("runtime requires a signed hub command"));
        }
        return Ok(match action {
            "runtime_status" => json!({"ok": true, "output": super::runtime::status(node)}),
            "runtime_plan" => json!({"ok": true, "output": super::runtime::plan(node, args)?}),
            "runtime_start" => {
                let r = super::runtime::start(node, args)?;
                let port = r.get("port").and_then(py_int).or_else(|| args.get("port").and_then(py_int)).unwrap_or(1237);
                node.llm_ports.lock().unwrap().insert(port as u16);
                json!({"ok": true, "output": r})
            }
            "runtime_stop" => json!({"ok": true, "output": super::runtime::stop(node, args.get("port"))?}),
            _ => err("unknown runtime action"),
        });
    }
    if action.starts_with("custom:") {
        return Ok(err(if node.no_shell() { NO_SHELL_ERROR } else { "custom:* исполняет хаб через действие shell" }));
    }
    let known = super::actions_list().as_object().is_some_and(|a| a.contains_key(action));
    if !known {
        let names: Vec<&String> = super::actions_list().as_object().map(|a| a.keys().collect()).unwrap_or_default();
        return Ok(json!({"ok": false, "error": format!("неизвестное действие: {action}"), "actions": names}));
    }
    if action.starts_with("gui_") {
        if node.no_shell() {
            return Ok(err(NO_SHELL_ERROR));
        }
        if !creds {
            return Ok(err("Dev Mode доступен только по подписанному каналу хаба (узел не спарен / нет секрета кластера)"));
        }
        return Ok(node.host.gui(action, args));
    }
    match action {
        "shell" => {
            if node.no_shell() {
                return Ok(err(NO_SHELL_ERROR));
            }
            if !creds {
                return Ok(err("выполнение команд доступно только по подписанному каналу (узел не спарен / нет секрета кластера)"));
            }
            let timeout = args.get("timeout").filter(|t| truthy(t)).map(|t| py_int(t).ok_or("timeout — число")).transpose()?;
            Ok(run_shell(node, &arg_str(args, "shell"), &arg_str(args, "command"), timeout.unwrap_or(120)))
        }
        "self_update" => {
            if node.no_shell() {
                return Ok(err(format!("{NO_SHELL_ERROR}: самообновление ставит любой код — обновите агента вручную на узле")));
            }
            if node.cfg.local || !creds {
                return Ok(err("самообновление — только по подписанному каналу хаба"));
            }
            let Ok(_g) = node.update_lock.try_lock() else {
                return Ok(err("обновление уже идёт"));
            };
            Ok(super::update::self_update(node, args, peer))
        }
        "enroll_v2" => {
            if node.secret().is_empty() {
                return Ok(err("перевод на v2 — только подписанной командой хаба"));
            }
            Ok(super::enroll::enroll_v2(node, args, peer))
        }
        "finalize_v2" => {
            if node.creds().is_none() {
                return Ok(err("финализация — только командой хаба узлу с личностью"));
            }
            Ok(super::enroll::finalize_v2(node))
        }
        "sysinfo" => Ok(json!({"ok": true, "output": super::info::sysinfo(node, false)})),
        "lms_ls" | "lms_ps" => {
            let (sub, t) = if action == "lms_ls" { ("ls", 40) } else { ("ps", 20) };
            let (data, e) = engines::lms_json(node, &[sub], t);
            Ok(json!({"ok": !data.is_null(), "output": data, "error": e}))
        }
        "lms_load" => lms_load(node, args),
        "lms_estimate" => {
            let model = arg_str(args, "model").trim().to_string();
            if !engines::lms_arg_ok(&model) {
                return Ok(err("model required (не может начинаться с '-')"));
            }
            let why = engines::lms_model_problem(node, &model);
            if !why.is_empty() {
                return Ok(err(why));
            }
            let mut cmd = vec!["load".to_string(), model, "--estimate-only".into()];
            if let Some(c) = arg_int(args, "ctx")? {
                cmd.extend(["--context-length".into(), c.to_string()]);
            }
            Ok(lms_result(node, &cmd, 60))
        }
        "lms_unload" => {
            let all = args.get("all").is_some_and(truthy);
            let ident = Regex::new(r"[^\w.\-@/:+]").unwrap().replace_all(&arg_str(args, "identifier"), "").to_string();
            if !all && !engines::lms_arg_ok(&ident) {
                return Ok(err("identifier or all required (identifier не может начинаться с '-')"));
            }
            let cmd: Vec<String> = if all { vec!["unload".into(), "--all".into()] } else { vec!["unload".into(), ident] };
            let r = lms_result(node, &cmd, 60);
            node.uncache("lms_ps");
            Ok(r)
        }
        "lms_server" => {
            let sub = Some(arg_str(args, "cmd")).filter(|s| !s.is_empty()).unwrap_or("status".into());
            if !["status", "start", "stop"].contains(&sub.as_str()) {
                return Ok(err("cmd must be status|start|stop"));
            }
            let mut cmd = vec!["server".to_string(), sub.clone()];
            if sub == "start"
                && let Some(p) = arg_int(args, "port")?
            {
                cmd.extend(["--port".into(), p.to_string()]);
            }
            let (rc, out, e) = engines::lms(node, &cmd, 60);
            Ok(json!({"ok": rc == 0, "output": engines::clean(&format!("{out}\n{e}"))}))
        }
        "nvidia_smi" => {
            let o = node.host.run(&["nvidia-smi".into()], Duration::from_secs(8), None, None, None);
            let out = o.out();
            Ok(json!({"ok": o.code == 0, "output": if out.is_empty() { o.err() } else { out }}))
        }
        "tailscale_status" => Ok(json!({"ok": true, "output": super::info::tailscale(node)})),
        "keep_awake" => Ok(keep_awake(node, args)),
        "disk_usage" => Ok(json!({"ok": true, "output": super::info::disks(node)})),
        "list_models_dir" => Ok(json!({"ok": true, "output": {"dir": node.models_dir().to_string_lossy(), "files": models_dir_listing(node, 400)}})),
        "delete_model" => {
            let rel = arg_str(args, "path");
            let base = node.models_dir().canonicalize().unwrap_or_else(|_| node.models_dir().to_path_buf());
            let target = node.models_dir().join(&rel).canonicalize().ok();
            match target {
                Some(t) if !rel.is_empty() && t.starts_with(&base) && t != base && t.is_file() => {
                    std::fs::remove_file(&t).map_err(|e| e.to_string())?;
                    node.uncache("lms_ls");
                    Ok(json!({"ok": true, "output": format!("deleted {rel}")}))
                }
                _ => Ok(err("path must be a file inside the models dir")),
            }
        }
        "processes" => Ok(json!({"ok": true, "output": engines::llama_processes(node)})),
        "llama_server_start" => llama_start(node, args),
        "llama_server_stop" => llama_stop(node, args),
        "engines" => Ok(json!({"ok": true, "output": engines::status(node)})),
        a if a.starts_with("ollama_") => Ok(engines::ollama(node, &a[7..], args)),
        "engine_options" => {
            let engine = arg_str(args, "engine");
            let opts = engines::options(node, &engine, None)?;
            Ok(json!({"ok": true, "output": {"engine": engine, "options": opts}}))
        }
        "engine_install" => {
            if node.no_shell() {
                return Ok(err(format!("{NO_SHELL_ERROR}: установка движка запускает программы")));
            }
            let job = node.downloads.start(node, &format!("engine:{}", arg_str(args, "engine")), "", "");
            Ok(json!({"ok": !job.get("error").is_some_and(truthy), "output": job, "error": job.get("error").cloned().unwrap_or(json!(""))}))
        }
        "download" => {
            let job = node.downloads.start(node, &arg_str(args, "source"), &arg_str(args, "dest_subdir"), &arg_str(args, "sha256"));
            Ok(json!({"ok": !job.get("error").is_some_and(truthy), "output": job, "error": job.get("error").cloned().unwrap_or(json!(""))}))
        }
        "download_cancel" => Ok(json!({"ok": node.downloads.cancel(&arg_str(args, "id")), "output": "cancel requested"})),
        "toolbox_run" => Ok(super::toolbox::run(node, args)),
        "toolbox_catalog" => Ok(super::toolbox::list(args)),
        _ => Ok(err("unhandled")),
    }
}

fn lms_result(node: &HubNode, cmd: &[String], timeout: u64) -> Value {
    let (rc, out, e) = engines::lms(node, cmd, timeout);
    json!({"ok": rc == 0, "output": engines::clean(&out), "error": if rc != 0 { engines::clean(&e) } else { String::new() }})
}

fn lms_load(node: &HubNode, args: &Value) -> Result<Value, String> {
    let model = arg_str(args, "model").trim().to_string();
    if !engines::lms_arg_ok(&model) || !Regex::new(r"^[\w.\-/@:+ ]+$").unwrap().is_match(&model) {
        return Ok(err("model required (не может начинаться с '-')"));
    }
    let why = engines::lms_model_problem(node, &model);
    if !why.is_empty() {
        return Ok(err(why));
    }
    let mut cmd = vec!["load".to_string(), model, "-y".into()];
    if let Some(c) = arg_int(args, "ctx")? {
        cmd.extend(["--context-length".into(), c.to_string()]);
    }
    if let Some(g) = args.get("gpu").filter(|g| !g.is_null() && **g != json!("")) {
        let g = py_str(g);
        if g != "max" && g != "off" && !Regex::new(r"^(0(\.\d+)?|1(\.0+)?)$").unwrap().is_match(&g) {
            return Ok(err("gpu must be max|off|0..1"));
        }
        cmd.extend(["--gpu".into(), g]);
    }
    if args.get("identifier").is_some_and(truthy) {
        let ident = Regex::new(r"[^\w.\-@]").unwrap().replace_all(&arg_str(args, "identifier"), "").to_string();
        if !engines::lms_arg_ok(&ident) {
            return Ok(err("identifier не может начинаться с '-'"));
        }
        cmd.extend(["--identifier".into(), ident]);
    }
    for (k, flag) in [("ttl", "--ttl"), ("parallel", "--parallel")] {
        if let Some(v) = arg_int(args, k)? {
            cmd.extend([flag.into(), v.to_string()]);
        }
    }
    if args.get("auto").is_some_and(truthy) {
        cmd.push("--auto".into());
    }
    if args.get("mtp").is_some_and(truthy) {
        cmd.push("--speculative-draft-mtp".into());
    }
    if let Some(v) = arg_int(args, "draft_max")? {
        cmd.extend(["--speculative-draft-max-tokens".into(), v.to_string()]);
    }
    let r = lms_result(node, &cmd, 600);
    node.uncache("lms_ps");
    Ok(r)
}

/// `run_shell`: неинтерактивная команда с таймаутом 5..1800 с, вывод — хвост 60 000 знаков, папка — домашняя.
pub fn run_shell(node: &HubNode, shell: &str, command: &str, timeout: i64) -> Value {
    let shell = if shell.is_empty() { "powershell".to_string() } else { shell.to_lowercase() };
    if command.trim().is_empty() {
        return err("пустая команда");
    }
    let timeout = timeout.clamp(5, 1800) as u64;
    let argv: Vec<String> = match shell.as_str() {
        "powershell" => {
            let Some(exe) = node.host.which("pwsh").or_else(|| node.host.which("powershell")) else {
                return err("PowerShell не найден на этом узле");
            };
            let prelude = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $ProgressPreference='SilentlyContinue'; ";
            vec![exe.to_string_lossy().into_owned(), "-NoProfile".into(), "-NonInteractive".into(), "-ExecutionPolicy".into(),
                 "Bypass".into(), "-Command".into(), format!("{prelude}{command}")]
        }
        "cmd" => {
            if !cfg!(windows) {
                return err("cmd есть только на Windows");
            }
            vec!["cmd.exe".into(), "/d".into(), "/c".into(), format!("chcp 65001 >nul & {command}")]
        }
        "bash" => {
            let Some(exe) = node.host.which("bash").or_else(|| node.host.which("sh")) else {
                return err("bash не найден на этом узле");
            };
            vec![exe.to_string_lossy().into_owned(), "-lc".into(), command.into()]
        }
        other => return err(format!("неизвестная оболочка: {other}")),
    };
    let t0 = Instant::now();
    let o = node.host.run(&argv, Duration::from_secs(timeout), Some(&super::home()), None, None);
    let tail = |s: String| {
        let n = s.chars().count();
        s.chars().skip(n.saturating_sub(SHELL_MAX_OUTPUT)).collect::<String>()
    };
    let ms = t0.elapsed().as_millis() as u64;
    if o.timed_out {
        return json!({"ok": false, "output": {"exit_code": -1, "stdout": tail(o.out()), "stderr": "", "duration_ms": ms,
                       "timed_out": true, "shell": shell}, "error": format!("превышено время ({timeout} с) — процесс остановлен")});
    }
    if o.code == 127 && o.stdout.is_empty() {
        return err(o.err());
    }
    json!({"ok": o.code == 0, "output": {"exit_code": o.code, "stdout": tail(o.out()), "stderr": tail(o.err()),
            "duration_ms": ms, "timed_out": false, "shell": shell},
           "error": if o.code == 0 { String::new() } else { format!("код выхода {}", o.code) }})
}

fn same_file(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
    n(a) == n(b)
}

/// `_llama_no_shell_check`: при BLACKFOX_NO_SHELL — только найденный движок, только 127.0.0.1, модель — из
/// каталога моделей. -> текст ошибки или "".
pub fn no_shell_check(node: &HubNode, exe: &Path, host: &str, model: &Path, engine: &str) -> String {
    let found = engines::find_engine(node, engine);
    match &found {
        Some(f) if same_file(exe, f) => {}
        _ => {
            return format!(
                "{NO_SHELL_ERROR}: llama-server — только найденный на узле ({})",
                found.map(|f| f.to_string_lossy().into_owned()).unwrap_or("не найден".into())
            );
        }
    }
    if host != "127.0.0.1" {
        return format!("{NO_SHELL_ERROR}: llama-server слушает только 127.0.0.1");
    }
    let base = node.models_dir().canonicalize().unwrap_or_else(|_| node.models_dir().to_path_buf());
    let m = model.canonicalize().unwrap_or_else(|_| model.to_path_buf());
    if !m.starts_with(&base) {
        return format!("{NO_SHELL_ERROR}: модель — только из каталога моделей");
    }
    String::new()
}

fn llama_start(node: &Arc<HubNode>, args: &Value) -> Result<Value, String> {
    let exe = Some(arg_str(args, "exe"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| engines::find_llama_server(node));
    let Some(exe) = exe.filter(|e| e.exists()) else {
        return Ok(err("llama-server executable not found"));
    };
    let mp = arg_str(args, "model_path");
    let model = if Path::new(&mp).is_absolute() {
        PathBuf::from(&mp)
    } else {
        let p = node.models_dir().join(&mp);
        p.canonicalize().unwrap_or(p)
    };
    let host = Some(arg_str(args, "host")).filter(|s| !s.is_empty()).unwrap_or("127.0.0.1".into());
    if node.no_shell() {
        let why = no_shell_check(node, &exe, &host, &model, "llamacpp");
        if !why.is_empty() {
            return Ok(err(why));
        }
    }
    if !model.is_file() {
        return Ok(err(format!("model file not found: {}", model.display())));
    }
    let port = arg_int(args, "port")?.unwrap_or(1235);
    let ngl = match args.get("ngl") {
        None | Some(Value::Null) => 99,
        Some(v) => py_int(v).ok_or("ngl — число")?,
    };
    let mut cmd: Vec<String> = vec![
        exe.to_string_lossy().into_owned(), "-m".into(), model.to_string_lossy().into_owned(), "--port".into(), port.to_string(),
        "--host".into(), host, "-c".into(), arg_int(args, "ctx")?.unwrap_or(8192).to_string(), "-ngl".into(), ngl.to_string(),
        "-np".into(), arg_int(args, "parallel")?.unwrap_or(1).to_string(), "--jinja".into(),
    ];
    if args.get("device").is_some_and(truthy) {
        cmd.extend(["--device".into(), Regex::new(r"[^\w,]").unwrap().replace_all(&arg_str(args, "device"), "").into()]);
    }
    if args.get("alias").is_some_and(truthy) {
        cmd.extend(["--alias".into(), Regex::new(r"[^\w.\-@]").unwrap().replace_all(&arg_str(args, "alias"), "").into()]);
    }
    if args.get("reasoning_off").map(truthy).unwrap_or(true) {
        cmd.extend(["--reasoning".into(), "off".into(), "--reasoning-format".into(), "none".into()]);
    }
    let _ = std::fs::create_dir_all(&node.cfg.lmstudio_dir);
    let log = node.cfg.lmstudio_dir.join(format!("llama-server-{port}.log"));
    let pid = node.host.spawn(&cmd, None, &log, None).map_err(|e| e.to_string())?;
    node.started.lock().unwrap().insert(pid, cmd.clone());
    node.uncache("procs");
    node.llm_ports.lock().unwrap().insert(port as u16);
    Ok(json!({"ok": true, "output": {"pid": pid, "cmd": cmd.join(" ")}}))
}

/// pid живых серверов этого агента (завершившиеся выкидываются: их pid ОС может отдать чужому процессу).
fn started_pids(node: &HubNode) -> Vec<(u32, Vec<String>)> {
    let mut g = node.started.lock().unwrap();
    g.retain(|pid, _| node.host.alive(*pid));
    g.iter().map(|(p, c)| (*p, c.clone())).collect()
}

fn llama_stop(node: &HubNode, args: &Value) -> Result<Value, String> {
    let mut pid: Option<i64> = None;
    if let Some(v) = args.get("pid").filter(|v| truthy(v)) {
        let Some(p) = py_int(v) else {
            return Ok(err("pid — число"));
        };
        let own = started_pids(node).iter().any(|(x, _)| *x as i64 == p);
        let llm = engines::llama_processes(node)
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["pid"].as_i64() == Some(p)));
        if !own && !llm {
            return Ok(err(format!("процесс {p} — не llama-server (останавливаются только LLM-серверы узла)")));
        }
        pid = Some(p);
    }
    if pid.is_none()
        && let Some(port) = arg_int(args, "port")?
    {
        let re = Regex::new(&format!(r"--port[ =]{port}(?:\D|$)")).unwrap();
        let mut cands: Vec<(i64, String)> = started_pids(node).into_iter().map(|(p, c)| (p as i64, c.join(" "))).collect();
        cands.extend(engines::llama_processes(node).as_array().into_iter().flatten().map(|x| {
            (x["pid"].as_i64().unwrap_or(0), x["cmd"].as_str().unwrap_or("").to_string())
        }));
        pid = cands.into_iter().find(|(_, c)| re.is_match(c)).map(|x| x.0);
    }
    let Some(pid) = pid else {
        return Ok(err("no matching llama-server process"));
    };
    let o = node.host.run(
        &["taskkill".into(), "/F".into(), "/PID".into(), pid.to_string()],
        Duration::from_secs(10),
        None,
        None,
        None,
    );
    node.started.lock().unwrap().remove(&(pid as u32));
    node.uncache("procs");
    Ok(json!({"ok": o.code == 0, "output": o.out(), "error": if o.code != 0 { o.err() } else { String::new() }}))
}

/// `models_dir_listing`: файлы моделей, новые первыми (у GGUF — архитектура).
pub fn models_dir_listing(node: &HubNode, max: usize) -> Vec<Value> {
    let md = node.models_dir().to_path_buf();
    let mut items: Vec<Value> = vec![];
    if !md.exists() {
        return items;
    }
    let mut stop = false;
    engines::walk(&md, 12, &mut |p| {
        if stop {
            return;
        }
        let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let in_mlx = p.parent().is_some_and(|d| d.to_string_lossy().to_lowercase().contains("mlx"));
        if [".gguf", ".safetensors", ".bin", ".mlx"].iter().any(|e| name.ends_with(e)) || in_mlx {
            let Ok(m) = std::fs::metadata(p) else { return };
            let rel = p.strip_prefix(&md).unwrap_or(p).to_string_lossy().replace('\\', "/");
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mut it = json!({"path": rel, "size_gb": (m.len() as f64 / 1024f64.powi(3) * 100.0).round() / 100.0, "mtime": mtime});
            if name.ends_with(".gguf") {
                let arch = super::runtime::gguf_metadata(p)
                    .ok()
                    .and_then(|v| v.get("general.architecture").and_then(Value::as_str).map(|s| s.chars().take(60).collect::<String>()))
                    .unwrap_or_default();
                it["arch"] = json!(arch);
            }
            items.push(it);
            if items.len() >= max {
                stop = true;
            }
        }
    });
    if !stop {
        items.sort_by_key(|x| -(x["mtime"].as_i64().unwrap_or(0)));
    }
    items
}

// ---------------------------------------------------------------- keep_awake

/// `keep_awake`: status | on (hours 0.1..168) | off.
pub fn keep_awake(node: &Arc<HubNode>, args: &Value) -> Value {
    let mode = Some(arg_str(args, "mode")).filter(|s| !s.is_empty()).unwrap_or("status".into());
    if !["status", "on", "off"].contains(&mode.as_str()) {
        return err("mode must be status|on|off");
    }
    let method = if cfg!(windows) { "SetThreadExecutionState" } else { "" };
    let mut k = node.keep.lock().unwrap();
    let mut active_ok = true;
    if mode == "on" {
        if method.is_empty() {
            return err("на этой системе удержание от сна не поддерживается (нужен caffeinate / systemd-inhibit)");
        }
        let mut hours = 0.0;
        if let Some(h) = args.get("hours").filter(|h| !h.is_null() && **h != json!("") && **h != json!(0)) {
            let f = h.as_f64().or_else(|| h.as_str().and_then(|s| s.trim().parse().ok()));
            match f {
                Some(f) if (0.1..=168.0).contains(&f) => hours = f,
                _ => return err("hours: число от 0.1 до 168"),
            }
        }
        match node.host.keep_awake(true) {
            Ok(m) => {
                k.active = true;
                k.method = m.into();
                k.since = state::now_iso();
                k.epoch += 1;
                k.until = 0.0;
                if hours > 0.0 {
                    k.until = bf_proto::unix_now() + hours * 3600.0;
                    let (w, epoch) = (Arc::downgrade(node), k.epoch);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs_f64(hours * 3600.0));
                        if let Some(n) = w.upgrade()
                            && n.keep.lock().unwrap().epoch == epoch
                        {
                            keep_awake(&n, &json!({"mode": "off"}));
                        }
                    });
                }
                k.save(true);
            }
            Err(_) => active_ok = false,
        }
    } else if mode == "off" {
        let _ = node.host.keep_awake(false);
        k.active = false;
        k.method.clear();
        k.since.clear();
        k.until = 0.0;
        k.epoch += 1;
        k.save(false);
    }
    let out = json!({"active": k.active, "supported": !method.is_empty(),
                     "method": if k.method.is_empty() { method.to_string() } else { k.method.clone() },
                     "since": k.since, "until": if k.until > 0.0 { state::iso_local(k.until) } else { String::new() }});
    if mode == "on" && !(active_ok && k.active) {
        return json!({"ok": false, "output": out, "error": "удержание не запустилось"});
    }
    json!({"ok": true, "output": out})
}

/// `keep_awake_restore`: удержание было включено и срок не вышел — включить снова.
pub fn keep_awake_restore(node: &Arc<HubNode>) {
    let Some(path) = node.keep.lock().unwrap().path.clone() else { return };
    let Some(saved) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {
        return;
    };
    if !saved.get("on").is_some_and(truthy) {
        return;
    }
    let until = saved.get("until").and_then(Value::as_f64).unwrap_or(0.0);
    let now = bf_proto::unix_now();
    if until > 0.0 && until <= now {
        return;
    }
    let args = if until > 0.0 { json!({"mode": "on", "hours": ((until - now) / 3600.0).max(0.1)}) } else { json!({"mode": "on"}) };
    let r = keep_awake(node, &args);
    if r["ok"] == true {
        println!("[*] удержание от сна восстановлено");
    } else {
        println!("[!] удержание от сна не восстановилось: {}", py_str(&r["error"]));
    }
}

// ---------------------------------------------------------------- net_speed

/// `net_speed_start`: один TCP-поток только с адреса подписавшего хаба, пропуск — не дольше 15 с.
/// Протокол: токен (64 знака) → OK; PING → PING; `bytes` от хаба → UP; GO → `bytes` нулей хабу.
fn net_speed_start(node: &Arc<HubNode>, args: &Value, peer: IpAddr) -> Result<Value, String> {
    let count = args.get("bytes").cloned().unwrap_or(json!(16 * 1024 * 1024));
    let extra = args.as_object().is_some_and(|o| o.keys().any(|k| k != "bytes"));
    let count = match count.as_i64().filter(|_| count.is_i64() || count.is_u64()) {
        Some(c) if !extra && (65536..=16 * 1024 * 1024).contains(&c) => c as usize,
        _ => return Err("Объём теста: от 64 КиБ до 16 МиБ".into()),
    };
    let expected = super::guard::canon(peer);
    let private4 = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10"]
        .iter()
        .filter_map(|n| super::guard::Cidr::parse(n))
        .any(|n| n.contains(expected));
    if !(expected.is_loopback() || (expected.is_ipv4() && private4)) {
        return Err("Измерение доступно только хабу в частной сети".into());
    }
    {
        let mut busy = node.net_speed.lock().unwrap();
        if *busy {
            return Err("Измеритель скорости уже занят".into());
        }
        *busy = true;
    }
    let release = |n: &HubNode| *n.net_speed.lock().unwrap() = false;
    let bind = std::net::UdpSocket::bind(if expected.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })
        .and_then(|u| u.connect((expected, 9)).and_then(|_| u.local_addr()))
        .map(|a| a.ip());
    let listener = bind.and_then(|ip| std::net::TcpListener::bind((ip, 0)));
    let listener = match listener {
        Ok(l) => l,
        Err(e) => {
            release(node);
            return Err(e.to_string());
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let mut raw = [0u8; 32];
    let _ = getrandom::fill(&mut raw);
    let token = hex::encode(raw);
    let deadline = Instant::now() + Duration::from_secs(15);
    let (n2, tok) = (node.clone(), token.clone());
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let check = |n: &HubNode| -> Result<(), String> {
            if n.halt.lock().unwrap().active || Instant::now() >= deadline {
                return Err("Измерение остановлено или превысило 15 секунд".into());
            }
            Ok(())
        };
        let read = |n: &HubNode, s: &mut std::net::TcpStream, k: usize| -> Result<Vec<u8>, String> {
            let mut data = Vec::with_capacity(k.min(1 << 20));
            let mut buf = vec![0u8; 65536];
            while data.len() < k {
                check(n)?;
                let _ = s.set_read_timeout(Some(Duration::from_millis(250)));
                match s.read(&mut buf[..(k - data.len()).min(65536)]) {
                    Ok(0) => return Err("Поток прерван".into()),
                    Ok(m) => data.extend_from_slice(&buf[..m]),
                    Err(e) if super::http::timed_out(&e) => continue,
                    Err(e) => return Err(e.to_string()),
                }
            }
            Ok(data)
        };
        let send = |n: &HubNode, s: &mut std::net::TcpStream, d: &[u8]| -> Result<(), String> {
            for c in d.chunks(65536) {
                check(n)?;
                let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
                s.write_all(c).map_err(|e| e.to_string())?;
            }
            Ok(())
        };
        let _ = listener.set_nonblocking(true);
        let r = (|| -> Result<(), String> {
            loop {
                check(&n2)?;
                let (mut c, remote) = match listener.accept() {
                    Ok(x) => x,
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                };
                let _ = c.set_nonblocking(false);
                if super::guard::canon(remote.ip()) != expected {
                    continue;
                }
                let _ = c.set_nodelay(true);
                if !bf_proto::ct_eq(&read(&n2, &mut c, 64)?, tok.as_bytes()) {
                    continue;
                }
                send(&n2, &mut c, b"OK")?;
                if read(&n2, &mut c, 4)? != b"PING" {
                    return Err("Неверный запрос RTT".into());
                }
                send(&n2, &mut c, b"PING")?;
                read(&n2, &mut c, count)?;
                send(&n2, &mut c, b"UP")?;
                if read(&n2, &mut c, 2)? != b"GO" {
                    return Err("Неверное направление потока".into());
                }
                send(&n2, &mut c, &vec![0u8; count])?;
                return Ok(());
            }
        })();
        let log = n2.actions_log.as_deref();
        match r {
            Ok(()) => state::actions_log(log, "net_speed_done", &json!({"bytes_each": count}), &json!({"ok": true})),
            Err(_) => state::actions_log(log, "net_speed_stopped", &json!({}), &json!({"ok": false, "error": "Измерение остановлено"})),
        }
        *n2.net_speed.lock().unwrap() = false;
    });
    Ok(json!({"port": port, "token": token, "bytes": count, "expires_s": 15}))
}
