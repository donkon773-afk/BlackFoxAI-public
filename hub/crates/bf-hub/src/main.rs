//! Хаб BlackFox на Rust — копия Python-хаба (`hub_server.py`) с теми же файлами данных и API.
//!
//!     bf-hub [порт]              запуск, данные — BLACKFOX_DATA или `data\` рядом с EXE; интерфейс — BLACKFOX_WEB,
//!                                `web\` рядом с EXE или вшитый (hub/web, build.rs); `web\` папки Python-хаба —
//!                                не наш интерфейс (см. [`web_dir`])
//!     bf-hub --audit-verify      проверка цепочки журнала безопасности
//!     bf-hub --reset-auth        сброс паролей (восстановление доступа на машине хаба)
//!     bf-hub --runtimes | --add-runtime <платформа> <архив>               среды Python для узлов (cli.rs)
//!     bf-hub --releases | --release-keygen | --release-publish | --release-revoke <№>   релизы агента (release.rs)
//!     bf-hub --node-identities | --issue-node-creds | --rotate-node-creds | --revoke-node |
//!            --confirm-node-device <узел>                                   личности узлов (cli.rs)

#![allow(dead_code)] // часть общих помощников понадобится этапам C–F

mod account_activity;
mod accounting;
mod admin_models;
mod agent_update;
mod agents;
mod aml;
mod aml_codec;
mod api;
mod app;
mod archive_worker;
mod archives;
mod arma3;
mod boot;
mod browser;
mod builder;
mod chats;
mod cli;
mod clients;
mod code;
mod code_agent;
mod code_apps;
mod code_gitea;
mod code_mgr;
mod code_ws;
mod cognitive;
mod config;
mod context_budget;
mod context_compression;
mod control;
mod delegates;
mod embedded;
mod desktop_updates;
mod devai;
mod devai_tpl;
mod exec;
mod extra;
mod files;
mod files_extract;
mod gateway;
mod graphics;
mod graphics_jobs;
mod graphics_scene;
mod graphics_xml;
mod handler;
mod http;
mod hub_dev;
mod hub_live;
mod hub_net;
mod inference;
mod inspector;
mod knowledge;
mod lab;
mod lab_tasks;
mod legion;
mod legion_calc;
mod legion_runtime;
mod legion_tools;
mod llm;
mod local_agent;
mod logs_api;
mod maps;
mod maps_build;
mod maps_osm;
mod mcp;
mod memory_api;
mod memory_compact;
mod memory_store;
mod memory_tokens;
mod model_presets;
mod models_console;
mod net;
mod node_engines;
mod node_ops;
mod nodes;
mod nodes_api;
mod nodes_life;
mod outbound;
mod pc_apps;
mod peer;
mod procs;
mod program_tools;
mod py_ast;
mod radio;
mod redact;
mod release;
mod resources;
mod routes;
mod runner;
mod security;
mod security_api;
mod security_tls;
mod server;
mod settings_extra;
mod shield;
mod shield_api;
mod shield_enroll;
mod shield_net;
mod shield_route;
mod sky;
mod startup;
mod statics;
mod studio;
mod supervisor;
mod synapse;
mod telemetry;
mod term_console;
mod threads;
mod tls_out;
mod toolbox;
mod usage_credits;
mod users;
mod util;
mod websearch;
mod work;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

/// Папка bf-hub.exe.
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
}

/// Корень хаба: BLACKFOX_BASE; рабочая копия Python-хаба (текущая папка с web/ и hub_server.py — разработка и
/// сверка); иначе папка bf-hub.exe — EXE работает, лёжа в пустой папке: данные — `data\` рядом с ним,
/// интерфейс — вшитый, пока рядом нет `web\`.
fn base_dir() -> PathBuf {
    if let Ok(b) = std::env::var("BLACKFOX_BASE") {
        if !b.is_empty() {
            return PathBuf::from(b);
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if cwd.join("web").is_dir() && cwd.join("hub_server.py").exists() {
        return cwd;
    }
    exe_dir().unwrap_or(cwd)
}

/// Папка Python-хаба (`hub_server.py` рядом): её `web\` — интерфейс Python-хаба.
fn python_hub_dir(dir: &Path) -> bool {
    dir.join("hub_server.py").is_file()
}

/// Интерфейс с диска (важнее вшитого): `BLACKFOX_WEB` (явно, для разработки); иначе `web\` в корне хаба, если
/// корень — не папка Python-хаба. После переключения BLACKFOX_BASE указывает на папку Python-хаба (её
/// hub_toolbox, agent_systems, node_agent.py), а её `web\` — интерфейс Python-хаба (`WEB_DIR` hub_server.py),
/// старше вшитого в этот EXE: тогда с диска — только `web\` рядом с bf-hub.exe, обычно его нет — вшитый.
fn web_dir(base: &Path, exe: Option<&Path>) -> PathBuf {
    choose_web(std::env::var_os("BLACKFOX_WEB"), base, exe)
}

fn choose_web(env: Option<std::ffi::OsString>, base: &Path, exe: Option<&Path>) -> PathBuf {
    if let Some(w) = env.filter(|v| !v.is_empty()) {
        return PathBuf::from(w);
    }
    match exe {
        Some(e) if python_hub_dir(base) && !python_hub_dir(e) => e.join("web"),
        _ => base.join("web"),
    }
}

fn env_path(name: &str, default: PathBuf) -> PathBuf {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or(default)
}

fn stop_flag(data: &Path, port: u16) -> PathBuf {
    data.join(format!("hub.stop.{port}"))
}

/// Свои stdin/stdout/stderr — не наследуемые. На Windows std::process::Command создаёт процессы с
/// bInheritHandles=TRUE, и потомок получает все наследуемые дескрипторы хаба, даже если его вывод идёт в
/// другой файл. Сценарий запуска открывает data\hub.log перенаправлением cmd (`>> hub.log`) — наследуемым:
/// без этого NeuroLaB и другие долгие процессы держат hub.log открытым на запись и после остановки хаба,
/// и следующий запуск через cmd не может открыть журнал и не стартует. Потомкам с Stdio::inherit std
/// передаёт свою наследуемую копию дескриптора, так что их вывод не меняется (как close_fds у Python).
#[cfg(windows)]
fn std_handles_not_inheritable() {
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: только чтение своего стандартного дескриптора и смена его флага наследования
        unsafe {
            let h = GetStdHandle(id);
            if !h.is_null() && h != INVALID_HANDLE_VALUE {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

fn main() {
    #[cfg(windows)]
    std_handles_not_inheritable();
    // скрытый режим: ограниченный процесс разбора архива (archive_worker), без данных и сети
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().map(String::as_str) == Some(archive_worker::FLAG) {
        std::process::exit(archive_worker::worker_main(&raw[1..]));
    }
    // то же для инструментов пакета «Инструменты»: запрос из stdin, ответ в stdout
    if raw.first().map(String::as_str) == Some(bf_toolbox::FLAG) {
        std::process::exit(bf_toolbox::worker_main());
    }
    // исходящий TLS (ureq) и сервер — на одном криптопровайдере ring, без C-библиотек
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let base = base_dir();
    let data = env_path("BLACKFOX_DATA", base.join("data"));
    let web = web_dir(&base, exe_dir().as_deref());
    if std::env::var_os("BLACKFOX_WEB").is_some_and(|v| !v.is_empty()) && !web.is_dir() {
        eprintln!(
            "[!] BLACKFOX_WEB={}: папки нет — раздаю вшитый интерфейс",
            web.display()
        );
    }
    if let Err(e) = std::fs::create_dir_all(&data) {
        eprintln!("[!] папка данных {}: {e}", data.display());
        std::process::exit(2);
    }
    // команды владельца в порядке hub_server.py: среды Python, журнал, релизы, личности узлов, сброс паролей
    let has = |flags: &[&str]| args.iter().any(|a| flags.contains(&a.as_str()));
    let cli_app = || match app::App::new(base.clone(), web.clone(), data.clone(), 8765) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("[!] {e}");
            std::process::exit(1);
        }
    };
    if has(&["--add-runtime", "--runtimes"]) {
        std::process::exit(cli::runtime_cli(&cli_app(), &args));
    }
    if args.iter().any(|a| a == "--audit-verify") {
        std::process::exit(cli_audit_verify(&data));
    }
    if has(&["--release-keygen", "--release-publish", "--release-revoke", "--releases"]) {
        let read_phrase = || {
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            line.trim_end_matches(['\r', '\n']).to_string()
        };
        std::process::exit(release::cli(&cli_app(), &args, read_phrase));
    }
    if has(&cli::NODE_FLAGS) {
        std::process::exit(cli::node_identity_cli(&cli_app(), &args));
    }
    if args.iter().any(|a| a == "--reset-auth") {
        std::process::exit(cli_reset_auth(&data));
    }
    let port = match args.iter().find(|a| !a.starts_with("--")) {
        None => 8765,
        Some(p) => match p.parse::<u16>() {
            Ok(p) => p,
            Err(_) => {
                eprintln!("usage: bf-hub [-h] [--check-local-legion] [port]\nbf-hub: error: argument port: invalid int value: '{p}'");
                std::process::exit(2);
            }
        },
    };
    let app = match app::App::new(base, web, data.clone(), port) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("[!] {e}");
            std::process::exit(1);
        }
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(256)
        .build()
        .expect("tokio");
    std::process::exit(rt.block_on(start(app, data, port)));
}

async fn start(mut app: app::App, data: PathBuf, port: u16) -> i32 {
    let settings = app.settings();
    let bind = startup::resolve_bind(
        &app,
        settings
            .pointer("/security/bind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("0.0.0.0"),
    );
    startup::ensure_tunnel_host(&app); // H11: пустой tunnel_host — имя машины в тейлнете
    let tls_cfg = settings
        .pointer("/security/tls")
        .cloned()
        .unwrap_or(json!({}));
    let mut acceptor = None;
    let mut scheme = "http";
    if util::truthy(tls_cfg.get("enabled")) {
        let cert = util::str_or_empty(tls_cfg.get("cert"));
        let key = util::str_or_empty(tls_cfg.get("key"));
        if cert.is_empty() || key.is_empty() {
            eprintln!("[!] TLS startup failed; refusing plaintext fallback: TLS certificate and key are required");
            return 1;
        }
        match startup::tls_acceptor(&cert, &key) {
            Ok(a) => {
                acceptor = Some(a);
                scheme = "https";
                app.tls = true;
            }
            Err(e) => {
                eprintln!("[!] TLS startup failed; refusing plaintext fallback: {e}");
                return 1;
            }
        }
    }
    let listener = match tokio::net::TcpListener::bind((bind.as_str(), port)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[!] порт {port} ({bind}): {e}");
            return 1;
        }
    };
    let app = Arc::new(app);
    app::set_global(app.clone());
    let (tx, rx) = tokio::sync::watch::channel(false);
    let listen = startup::Listen {
        rt: tokio::runtime::Handle::current(),
        port,
        tls: acceptor.clone(),
        stop: rx.clone(),
    };
    mcp::mark_started();
    arma3::boot();
    synapse::on_start(&app);
    toolbox::vm::workshop::boot(&app);
    if std::env::args().any(|a| a == "--check-local-legion") {
        app::spawn_bg("legion-startup-check", legion::startup_check);
    }
    let host = app.cfg().tunnel_host();
    let nodes: Vec<String> = app.cfg().nodes.keys().cloned().collect();
    println!("[*] BlackFox AI Workstation v3 (Rust) on {scheme}://127.0.0.1:{port} (bind {bind})");
    println!("[*] Tunnel access: {scheme}://{host}:{port}");
    println!(
        "[*] Data dir: {}; nodes: {}",
        data.display(),
        nodes.join(", ")
    );
    if embedded::web_on_disk(&app.web_dir) {
        println!("[*] Интерфейс: {}", app.web_dir.display());
        if std::env::var_os("BLACKFOX_WEB").is_none_or(|v| v.is_empty())
            && app.web_dir.parent().is_some_and(python_hub_dir)
        {
            println!("[!] Это web\\ папки Python-хаба (bf-hub.exe лежит в ней): он старше вшитого. Положите bf-hub.exe в свою папку");
        }
    } else {
        println!(
            "[*] Интерфейс: вшитый в EXE ({} файлов){}",
            embedded::WEB.len(),
            if python_hub_dir(&app.base) {
                "; web\\ папки Python-хаба не раздаётся (свой с диска — BLACKFOX_WEB)"
            } else {
                ""
            }
        );
    }
    app.ensure_login_enforce();
    if app.setup_pending() {
        if bind != "0.0.0.0" && bind != "127.0.0.1" {
            startup::open_setup_loopback(&app, &listen); // bind=tailscale: иначе loopback недостижим
        }
        app.issue_setup_code("старт хаба");
    } else {
        let s = app.sec_settings();
        let enf = app.login_enforce_info();
        let signed = !app.sec().agent_secret().is_empty()
            && s.get("sign_agents")
                .map(|v| util::truthy(Some(v)))
                .unwrap_or(true);
        println!(
            "[*] Вход по паролю: {}; сеть: {}; подпись команд узлам: {}",
            if util::truthy(s.get("enabled")) {
                "включён".to_string()
            } else {
                format!(
                    "ВЫКЛЮЧЕН до {}, потом включится сам",
                    enf.get("at")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("?")
                )
            },
            if s.get("restrict_network")
                .map(|v| util::truthy(Some(v)))
                .unwrap_or(true)
            {
                "только приватная"
            } else {
                "любая"
            },
            if signed { "да" } else { "нет" }
        );
    }
    app.audit("hub_start", "", &format!("{scheme}://{bind}:{port}"), "");
    account_activity::start(&app); // перенос журнала из SQLite — в фоне при старте, не на первом запросе
    startup::spawn_background(&app, &listen);
    let _ = std::fs::remove_file(stop_flag(&data, port));
    let srv = tokio::spawn(server::run(app.clone(), listener, acceptor, rx));
    // контур Shield: второй слушатель на том же адресе (`start_shield_server`)
    shield_net::init(tokio::runtime::Handle::current(), &bind);
    {
        let app = app.clone();
        let _ = tokio::task::spawn_blocking(move || shield_api::on_start(&app)).await;
    }
    {
        let app = app.clone();
        std::thread::Builder::new()
            .name("threads-flush".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(2));
                app.threads.flush_if_dirty();
            })
            .expect("поток записи чатов");
    }
    telemetry::start(app.clone());
    let flag = stop_flag(&data, port);
    let (why, grace) = wait_stop(&flag).await;
    if grace {
        // R3: идущим ответам — до 20 с, оставшиеся отменяются (`graceful_shutdown`)
        println!(
            "[*] Штатная остановка хаба ({why}): ждём идущие ответы до {} с",
            startup::STOP_GRACE_S
        );
    } else {
        println!("[*] Штатная остановка хаба ({why})");
    }
    app.audit("hub_stop", "", &util::clip(&why, 200), "");
    if grace {
        let a = app.clone();
        let _ = tokio::task::spawn_blocking(move || {
            startup::drain(&a, Duration::from_secs(startup::STOP_GRACE_S))
        })
        .await;
    }
    app.threads.flush_if_dirty();
    let _ = tx.send(true);
    shield_net::stop();
    hub_live::close_all(&app);
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
    app.threads.flush_if_dirty();
    accounting::flush(&app);
    0
}

/// Причина остановки и штатная ли она (`install_stop_signals`: файл-запрос, SIGTERM и Ctrl+Break на Windows — с
/// ожиданием идущих ответов; Ctrl+C — сразу, как KeyboardInterrupt у Python).
async fn wait_stop(flag: &Path) -> (String, bool) {
    #[cfg(unix)]
    let mut term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM");
    #[cfg(windows)]
    let mut brk = tokio::signal::windows::ctrl_break().ok();
    loop {
        #[cfg(unix)]
        let (sig, signum) = (async { term.recv().await }, 15);
        #[cfg(windows)]
        let (sig, signum) = (
            async {
                match brk.as_mut() {
                    Some(b) => b.recv().await,
                    None => std::future::pending().await,
                }
            },
            21, // SIGBREAK
        );
        #[cfg(not(any(unix, windows)))]
        let (sig, signum) = (std::future::pending::<Option<()>>(), 15);
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                if flag.exists() {
                    let _ = std::fs::remove_file(flag);
                    return ("запрос stop_hub".into(), true);
                }
            }
            _ = tokio::signal::ctrl_c() => return ("Ctrl+C".into(), false),
            _ = sig => return (format!("сигнал {signum}"), true),
        }
    }
}

fn cli_audit_verify(data: &Path) -> i32 {
    let mut sec = match security::Security::load(data) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[!] {e}");
            return 2;
        }
    };
    let res = sec.audit_verify(200);
    let v = serde_json::to_value(&res).unwrap_or(json!({}));
    println!(
        "[*] журнал: строк {}, в цепочке {}, прежних без подписи {}, частей {}",
        v["lines"],
        v["chained"],
        v["legacy"],
        v["files"].as_array().map_or(0, Vec::len)
    );
    if let Some(a) = v.get("anchor").filter(|a| !a.is_null()) {
        println!(
            "    начало цепочки вытеснено ротацией: первая строка {} принята без проверки",
            a["file"].as_str().unwrap_or("")
        );
    }
    for r in v["restarts"].as_array().cloned().unwrap_or_default() {
        println!(
            "    цепочка начата заново: {}, строка {}",
            r["file"].as_str().unwrap_or(""),
            r["line"]
        );
    }
    for b in v["broken"].as_array().cloned().unwrap_or_default() {
        println!(
            "[!] {}, строка {}: {}",
            b["file"].as_str().unwrap_or(""),
            b["line"],
            b["why"].as_str().unwrap_or("")
        );
    }
    let ok = v["ok"].as_bool().unwrap_or(false);
    println!(
        "{}",
        if ok {
            "[*] цепочка цела"
        } else {
            "[!] цепочка нарушена"
        }
    );
    if ok {
        0
    } else {
        1
    }
}

fn cli_reset_auth(data: &Path) -> i32 {
    let (mut sec, mut cfg) = match (security::Security::load(data), config::Config::load(data)) {
        (Ok(s), Ok(c)) => (s, c),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("[!] {e}");
            return 2;
        }
    };
    sec.sessions_mut().clear();
    sec.data.insert("passwords".into(), json!({}));
    if let Err(e) = sec.save() {
        eprintln!("[!] secrets.json: {e}");
        return 1;
    }
    if let Err(e) = cfg.update_settings(&json!({"security": {"enabled": false}})) {
        eprintln!("[!] config.json: {e}");
        return 1;
    }
    sec.audit("auth_reset_cli", "local", "", "");
    println!("[*] Пароли сброшены, вход отключён. Запустите хаб: он напечатает код первичной настройки BFS-…, с ним задайте пароль владельца на этой машине.");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Интерфейс с диска: BLACKFOX_WEB; `web\` своей папки; для папки Python-хаба — только `web\` рядом с EXE
    /// (её `web\` — интерфейс Python-хаба), а без него — вшитый.
    #[test]
    fn web_dir_skips_python_hub_folder() {
        let d = tempfile::tempdir().unwrap();
        let py = d.path().join("py");
        let rust = d.path().join("rust");
        for p in [py.join("web"), rust.clone()] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(py.join("hub_server.py"), "").unwrap();
        // BLACKFOX_BASE = папка Python-хаба, EXE — в своей папке без web\: вшитый
        let w = choose_web(None, &py, Some(&rust));
        assert_eq!(w, rust.join("web"));
        assert!(!embedded::web_on_disk(&w));
        // web\ рядом с EXE — важнее вшитого
        std::fs::create_dir_all(rust.join("web")).unwrap();
        assert!(embedded::web_on_disk(&choose_web(None, &py, Some(&rust))));
        // явная папка — всегда она
        let own = d.path().join("dev-web");
        assert_eq!(
            choose_web(Some(own.clone().into_os_string()), &py, Some(&rust)),
            own
        );
        assert_eq!(
            choose_web(Some("".into()), &py, Some(&rust)),
            rust.join("web")
        );
        // корень — не папка Python-хаба (EXE в своей папке): её web\, как раньше
        assert_eq!(choose_web(None, &rust, Some(&rust)), rust.join("web"));
        // EXE положен в саму папку Python-хаба: как раньше (разработка)
        assert_eq!(choose_web(None, &py, Some(&py)), py.join("web"));
    }
}
