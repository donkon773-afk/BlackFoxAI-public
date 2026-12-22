//! Проверки проекта, история версий скиллов и диагностика клиентов CLI (studio_extensions.py).
//!
//! Таблицы — по именам SQL-таблиц Python (`project_checks`, `check_runs`, `skill_history`); перенос из `studio.sqlite3` —
//! в [`super::store::Store::import`]. Удаление проекта и чата чистит свои строки (триггеры drop_project_checks,
//! drop_chat_check_runs).

use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use bf_db::Read;
use serde_json::{json, Value};

use super::actions::gate_pub;
use super::store::{k2, s};
use super::turn::Turn;
use super::{is_super, sv, SCtx, SErr, SResult, Studio};
use crate::app::App;
use crate::util::{now, py_str, truthy};

const MAX_CHECKS: usize = 12;
const MAX_CHECKED_FILE: u64 = 16 * 1024 * 1024;
const SKILL_KEEP: usize = 32;
const MAX_SKILL: usize = 200_000;

static DOCTOR: Mutex<()> = Mutex::new(());

fn err(msg: &str, status: u16) -> SErr {
    SErr::new(msg, status)
}

fn owner_only(ctx: &SCtx) -> bool {
    !is_super(&ctx.role()) || ctx.flag("agent_panel")
}

// ---- проверки проекта ---------------------------------------------------------------------------------------------

fn checks_of(studio: &Studio, owner: &str, project: &str) -> SResult<Vec<Value>> {
    let mut rows: Vec<Value> = studio
        .store
        .read(|r| r.scan("project_checks"))?
        .into_iter()
        .map(|(_, v)| v)
        .filter(|v| s(v, "owner") == owner && s(v, "project") == project)
        .collect();
    rows.sort_by_key(|a| s(a, "name"));
    Ok(rows)
}

fn list(studio: &Studio, owner: &str, cid: &str, pid: &str) -> SResult<Value> {
    let checks: Vec<Value> = checks_of(studio, owner, pid)?
        .iter()
        .map(|r| json!({"id": r["id"], "name": r["name"], "phase": r["phase"], "path": r["path"], "digest": r["digest"]}))
        .collect();
    let mut runs: Vec<Value> = studio
        .store
        .read(|r| r.scan("check_runs"))?
        .into_iter()
        .map(|(_, v)| v)
        .filter(|v| s(v, "owner") == owner && s(v, "chat") == cid)
        .collect();
    runs.sort_by(|a, b| {
        let at = |v: &Value| v.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        at(b).total_cmp(&at(a))
    });
    let results: Vec<Value> = runs
        .iter()
        .take(40)
        .map(|r| json!({"id": r["id"], "turn": r["turn"], "check_id": r["check_id"], "name": r["name"], "state": r["state"],
            "message": r["message"], "at": r["at"]}))
        .collect();
    Ok(json!({"checks": checks, "results": results}))
}

/// `project_check`: список, добавление, удаление и повтор проверки файла рабочей копии проекта.
pub fn check_action(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    if owner_only(ctx) {
        return Err(err("Проверки проекта доступны владельцу", 403));
    }
    let owner = ctx.owner();
    let cid = super::actions::str_of_pub(body, "chat_id");
    let op = body.get("op").cloned().unwrap_or(json!("list"));
    let chat = studio.store.chat(&owner, &cid)?;
    let pid = sv(&chat, "project_id");
    if op == "list" {
        return list(studio, &owner, &cid, &pid);
    }
    if ctx.need() != "stepup" {
        return Err(err("stepup_required", 403));
    }
    if pid.is_empty() || sv(&studio.store.project(&owner, &pid)?, "ws_id").is_empty() {
        return Err(SErr::bad(
            "Выберите чат проекта с изолированной рабочей копией",
        ));
    }
    gate_pub(
        app,
        ctx,
        "studio_project_check",
        json!({"chat": cid, "op": op}),
    )?;
    match op.as_str() {
        Some("add") => {
            let (name, phase, path) = (body.get("name"), body.get("phase"), body.get("path"));
            let name = name.and_then(Value::as_str).unwrap_or("");
            let phase_ok = matches!(phase.and_then(Value::as_str), Some("before" | "after"));
            let Some(path) = path
                .and_then(Value::as_str)
                .filter(|_| !name.trim().is_empty() && name.chars().count() <= 80 && phase_ok)
            else {
                return Err(SErr::bad("Укажите имя, событие и относительный путь"));
            };
            let rel = crate::code_ws::clean_rel(Some(&json!(path)), false)
                .map_err(|e| SErr::bad(&e.0))?;
            if rel.is_empty()
                || path.chars().count() > 400
                || rel.iter().any(|p| crate::code_ws::is_secret_name(p))
            {
                return Err(SErr::bad("Этот путь нельзя проверять"));
            }
            let digest = body
                .get("digest")
                .filter(|v| truthy(Some(v)))
                .map(py_str)
                .unwrap_or_default()
                .to_lowercase();
            if !digest.is_empty()
                && !(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(SErr::bad("Укажите полный SHA-256"));
            }
            let row = json!({"id": crate::util::uuid_hex(), "owner": owner, "project": pid, "name": name.trim(),
                "phase": phase.cloned().unwrap_or(Value::Null), "path": rel.join("/"), "digest": digest});
            studio.store.write(|w| {
                let n = w
                    .scan("project_checks")?
                    .iter()
                    .filter(|(_, v)| s(v, "owner") == owner && s(v, "project") == pid)
                    .count();
                if n >= MAX_CHECKS {
                    return Err(super::store::txe("В проекте уже двенадцать проверок", 400));
                }
                w.put("project_checks", &s(&row, "id"), &row)
            })?;
        }
        Some("remove") => {
            let id = body.get("id").map(py_str).unwrap_or_default();
            studio.store.write(|w| {
                if w.get("project_checks", &id)?
                    .is_some_and(|v| s(&v, "owner") == owner && s(&v, "project") == pid)
                {
                    w.del("project_checks", &id)?;
                }
                Ok(())
            })?;
        }
        Some("retry") => {
            let id = body.get("id").map(py_str).unwrap_or_default();
            let previous = studio
                .store
                .read(|r| r.get("check_runs", &id))?
                .filter(|v| s(v, "owner") == owner && s(v, "chat") == cid);
            let rule = match &previous {
                Some(p) => studio
                    .store
                    .read(|r| r.get("project_checks", &s(p, "check_id")))?
                    .filter(|v| s(v, "owner") == owner && s(v, "project") == pid),
                None => None,
            };
            let (Some(previous), Some(rule)) = (previous, rule) else {
                return Err(err("Проверка недоступна", 404));
            };
            let ws = sv(&studio.store.project(&owner, &pid)?, "ws_id");
            let session = crate::code_mgr::manager(app)
                .get(&s(&previous, "session"))
                .filter(|x| x.r("ws_id") == ws);
            let Some(session) = session else {
                return Err(err("Рабочая копия недоступна", 409));
            };
            perform(studio, &rule, &cid, &s(&previous, "turn"), &session)?;
        }
        _ => return Err(SErr::bad("Неизвестное действие проверки")),
    }
    list(studio, &owner, &cid, &pid)
}

/// Проверить файл правила в рабочей копии сессии и записать результат. -> (состояние, сообщение).
fn perform(
    studio: &Studio,
    rule: &Value,
    cid: &str,
    turn: &str,
    session: &crate::code_ws::Session,
) -> SResult<(String, String)> {
    let (state, msg) = {
        let _io = session.lock_io();
        let wt = session.wt();
        let trusted = crate::code_ws::realpath(&wt);
        let checked = (|| -> Result<(&str, &str), ()> {
            let scope = crate::code_ws::Session::scoped(&wt.to_string_lossy(), &[], Some(&trusted))
                .map_err(|_| ())?;
            let target = scope
                .resolve(Some(&json!(s(rule, "path"))), false, true)
                .map_err(|_| ())?;
            if !target.is_file() {
                return Ok(("failed", "Файл отсутствует"));
            }
            let digest = s(rule, "digest");
            if digest.is_empty() {
                return Ok(("passed", "Файл найден"));
            }
            let size = std::fs::metadata(&target).map_err(|_| ())?.len();
            if size > MAX_CHECKED_FILE {
                return Ok(("failed", "Файл больше 16 МиБ"));
            }
            let mut data = vec![];
            std::fs::File::open(&target)
                .map_err(|_| ())?
                .take(MAX_CHECKED_FILE + 1)
                .read_to_end(&mut data)
                .map_err(|_| ())?;
            use sha2::Digest;
            let same = data.len() as u64 <= MAX_CHECKED_FILE
                && hex::encode(sha2::Sha256::digest(&data)) == digest;
            Ok(if same {
                ("passed", "SHA-256 совпал")
            } else {
                ("failed", "SHA-256 отличается")
            })
        })();
        let (a, b) = checked.unwrap_or(("failed", "Файл недоступен в разрешённой рабочей копии"));
        (a.to_string(), b.to_string())
    };
    let run = json!({"id": crate::util::uuid_hex(), "owner": rule["owner"], "chat": cid, "turn": turn, "check_id": rule["id"],
        "name": rule["name"], "state": state, "message": msg, "session": session.id(), "at": now()});
    studio
        .store
        .write(|w| w.put("check_runs", &s(&run, "id"), &run))?;
    Ok((state, msg))
}

/// `on_turn(t, phase)`: проверки проекта до и после хода в изолированной рабочей копии.
pub fn on_turn(studio: &Studio, t: &Turn, phase: &str) {
    let Some(session) = t.session.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return;
    };
    on_turn_in(studio, t, &t.id(), &session, phase);
}

/// `on_turn(capture, phase)`: то же для шага команды — своя ветка шага и свой id попытки.
pub fn on_turn_in(
    studio: &Studio,
    t: &Turn,
    tid: &str,
    session: &Arc<crate::code_ws::Session>,
    phase: &str,
) {
    let ws = sv(&t.project, "ws_id");
    if ws.is_empty() || !is_super(&t.role) || session.r("ws_id") != ws {
        return;
    }
    let pid = sv(&t.chat(), "project_id");
    let rules = match checks_of(studio, &t.owner, &pid) {
        Ok(r) => r,
        Err(_) => {
            t.notice("Проверка проекта недоступна");
            return;
        }
    };
    for rule in rules.iter().filter(|r| s(r, "phase") == phase) {
        match perform(studio, rule, &t.cid, tid, session) {
            Ok((_, msg)) => t.notice(&format!("Проверка «{}» · {msg}", s(rule, "name"))),
            Err(_) => {
                t.notice("Проверка проекта недоступна");
                return;
            }
        }
    }
}

/// Строки проверок проекта и запусков чата при удалении (триггеры Python).
pub fn drop_project(w: &mut bf_db::Tx<'_>, owner: &str, pid: &str) -> bf_db::Result<()> {
    w.del_where("project_checks", |_, v| {
        s(v, "owner") == owner && s(v, "project") == pid
    })?;
    Ok(())
}

pub fn drop_chat(w: &mut bf_db::Tx<'_>, owner: &str, cid: &str) -> bf_db::Result<()> {
    w.del_where("check_runs", |_, v| {
        s(v, "owner") == owner && s(v, "chat") == cid
    })?;
    Ok(())
}

// ---- история скиллов ----------------------------------------------------------------------------------------------

/// Запомнить текущую инструкцию скилла. -> ревизия (sha256) или "" — скилла нет.
pub fn keep_skill(studio: &Studio, name: &str) -> SResult<String> {
    let Some(row) = studio.registry.find(name) else {
        return Ok(String::new());
    };
    let path = PathBuf::from(sv(&row, "path"));
    let cap = (4 * MAX_SKILL + 65_536) as u64;
    let mut raw = vec![];
    std::fs::File::open(&path)
        .and_then(|f| f.take(cap + 1).read_to_end(&mut raw))
        .map_err(|e| err(&format!("Ошибка диска: {:?}", e.kind()), 500))?;
    if raw.len() as u64 > cap {
        return Err(SErr::bad("Инструкция слишком велика для истории версий"));
    }
    let Ok(text) = String::from_utf8(raw) else {
        return Err(SErr::bad("Инструкция скилла должна быть в UTF-8"));
    };
    let instruction = text.replace("\r\n", "\n");
    use sha2::Digest;
    let revision = hex::encode(sha2::Sha256::digest(instruction.as_bytes()));
    let at = now();
    studio.store.write(|w| {
        let key = k2(name, &revision);
        if w.get("skill_history", &key)?.is_none() {
            w.put(
                "skill_history",
                &key,
                &json!({"name": name, "revision": revision, "instruction": instruction, "at": at}),
            )?;
        }
        let mut rows: Vec<(String, f64)> = w
            .scan_prefix("skill_history", &format!("{name}{}", super::store::SEP))?
            .into_iter()
            .map(|(k, v)| (k, v.get("at").and_then(Value::as_f64).unwrap_or(0.0)))
            .collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (k, _) in rows.iter().skip(SKILL_KEEP) {
            w.del("skill_history", k)?;
        }
        Ok(())
    })?;
    Ok(revision)
}

fn history(studio: &Studio, name: &str) -> SResult<Vec<Value>> {
    let mut rows: Vec<Value> = studio
        .store
        .read(|r| r.scan_prefix("skill_history", &format!("{name}{}", super::store::SEP)))?
        .into_iter()
        .map(|(_, v)| v)
        .filter(|v| s(v, "name") == name)
        .collect();
    rows.sort_by(|a, b| {
        let at = |v: &Value| v.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        at(b).total_cmp(&at(a))
    });
    Ok(rows
        .iter()
        .map(|r| json!({"revision": r["revision"], "at": r["at"]}))
        .collect())
}

/// Запись инструкции целиком через временный файл (registry._write; на Windows — переводы строк ОС, как write_text).
fn write_skill(studio: &Studio, path: &Path, text: &str) -> SResult<()> {
    let tmp = studio
        .registry
        .root
        .join(format!(".import-{}", &crate::util::uuid_hex()[..8]));
    let body = if cfg!(windows) {
        text.replace('\n', "\r\n")
    } else {
        text.to_string()
    };
    let io = |e: std::io::Error| err(&format!("Ошибка диска: {:?}", e.kind()), 500);
    std::fs::write(&tmp, body.as_bytes()).map_err(io)?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io(e)
    })
}

/// `skill_versions`: история инструкции скилла и возврат прежней версии.
pub fn skills(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    if owner_only(ctx) {
        return Err(err("История скилла доступна владельцу", 403));
    }
    let name = super::actions::str_of_pub(body, "name");
    let _g = studio.registry.lock();
    let mut current = keep_skill(studio, &name)?;
    if current.is_empty() {
        return Err(err("Скилл недоступен", 404));
    }
    let rows = history(studio, &name)?;
    if truthy(body.get("restore")) {
        if ctx.need() != "stepup" {
            return Err(err("stepup_required", 403));
        }
        if body.get("expected") != Some(&json!(current)) {
            return Err(err("Инструкция скилла уже изменилась", 409));
        }
        let info = studio.registry.find(&name).unwrap_or(json!({}));
        if info.get("editable") != Some(&json!(true)) {
            return Err(err("Эта инструкция обновляется из источника", 403));
        }
        let revision = py_str(&body["restore"]);
        let historical = studio
            .store
            .read(|r| r.get("skill_history", &k2(&name, &revision)))?;
        let Some(historical) = historical else {
            return Err(err("Версия недоступна", 404));
        };
        gate_pub(app, ctx, "studio_skill_restore", json!({"skill": name}))?;
        write_skill(
            studio,
            Path::new(&sv(&info, "path")),
            &s(&historical, "instruction"),
        )?;
        current = keep_skill(studio, &name)?;
    }
    let editable = studio
        .registry
        .find(&name)
        .is_some_and(|r| r.get("editable") == Some(&json!(true)));
    Ok(json!({"current": current, "versions": rows, "editable": editable}))
}

// ---- диагностика клиентов CLI --------------------------------------------------------------------------------------

static SECRET_ENV: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)key|token|secret|passw|credential|auth").unwrap());
static ENV_KEEP: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)^(ANTHROPIC|CLAUDE|OPENAI|CODEX)_").unwrap());
const ENV_DROP: [&str; 4] = [
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SSE_PORT",
    "BLACKFOX_DATA",
];

/// `studio_env(cli_env)`: окружение клиента без секретов хаба (ключи самих клиентов остаются).
pub fn studio_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    for (k, v) in [("PYTHONIOENCODING", "utf-8"), ("PYTHONUTF8", "1")] {
        env.retain(|(x, _)| !x.eq_ignore_ascii_case(k));
        env.push((k.into(), v.into()));
    }
    env.retain(|(k, _)| {
        let up = k.to_uppercase();
        !(ENV_DROP.contains(&up.as_str()) || (SECRET_ENV.is_match(k) && !ENV_KEEP.is_match(k)))
    });
    env
}

/// `resolve_exe`: обёртка npm .cmd заменяется настоящим файлом.
pub fn resolve_exe(name: &str) -> SResult<Option<Vec<String>>> {
    let Some(exe) = crate::sky::net::resolve_cli(name) else {
        return Ok(None);
    };
    let low = exe.to_lowercase();
    if low.ends_with(".cmd") || low.ends_with(".bat") {
        let root = Path::new(&exe)
            .parent()
            .unwrap_or(Path::new(""))
            .join("node_modules");
        let native = root
            .join("@anthropic-ai")
            .join("claude-code")
            .join("bin")
            .join("claude.exe");
        let script = root
            .join("@openai")
            .join("codex")
            .join("bin")
            .join("codex.js");
        if name == "claude" && native.is_file() {
            return Ok(Some(vec![native.to_string_lossy().into_owned()]));
        }
        if name == "codex" && script.is_file() {
            return Ok(Some(vec![
                "node".into(),
                script.to_string_lossy().into_owned(),
            ]));
        }
        return Err(SErr::bad(&format!(
            "Клиент {name} найден только как обёртка .cmd"
        )));
    }
    Ok(Some(vec![exe]))
}

fn temp_dir(prefix: &str) -> SResult<PathBuf> {
    let p = std::env::temp_dir().join(format!("{prefix}{}", &crate::util::uuid_hex()[..12]));
    std::fs::create_dir_all(&p).map_err(|e| err(&format!("Ошибка диска: {:?}", e.kind()), 500))?;
    Ok(p)
}

fn command(argv: &[String], cwd: &Path) -> Command {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(cwd)
        .env_clear()
        .envs(studio_env())
        .env("NoDefaultCurrentDirectoryInExePath", "1");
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
    cmd
}

/// `claude --version` с пределом 8 с и 300 символов вывода (process_tree.run).
fn claude_version(exe: &[String]) -> SResult<Value> {
    let dir = temp_dir("bf-claude-doctor-")?;
    let mut argv = exe.to_vec();
    argv.push("--version".into());
    let res = (|| {
        let mut child = match command(&argv, &dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => return (127, format!("command not found: {}", argv[0])),
        };
        let mut readers = vec![];
        for pipe in [
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            readers.push(std::thread::spawn(move || {
                let mut buf = vec![];
                let _ = pipe.take(1_200).read_to_end(&mut buf);
                buf
            }));
        }
        let start = Instant::now();
        let code = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st.code().unwrap_or(-1),
                Ok(None) if start.elapsed() < Duration::from_secs(8) => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                _ => {
                    crate::toolbox::kill_tree(child.id());
                    let _ = child.wait();
                    break -1;
                }
            }
        };
        let mut out = vec![];
        for r in readers {
            out.extend(r.join().unwrap_or_default());
        }
        let text = String::from_utf8_lossy(&out).to_string();
        let n = text.chars().count();
        let text = if n > 300 {
            format!("…{}", text.chars().skip(n - 299).collect::<String>())
        } else {
            text
        };
        (code, text)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    let (code, output) = res;
    Ok(
        json!({"ok": code == 0, "transport": "Claude Code · stream-json", "version": output.chars().take(100).collect::<String>(),
        "bridge": "parallel_pair", "detail": "Версия установленной программы"}),
    )
}

/// `codex_doctor`: initialize и model/list у App Server; ни потока, ни запроса к модели не создаётся.
fn codex_doctor(exe: &[String]) -> SResult<Value> {
    let dir = temp_dir("bf-codex-transport-")?;
    let mut argv = exe.to_vec();
    argv.extend(["app-server", "--listen", "stdio://"].map(String::from));
    let result = (|| -> SResult<Value> {
        let mut child = command(&argv, &dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| err("App Server закрыл канал диагностики", 503))?;
        let mut stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let (tx, rx) = mpsc::sync_channel::<Option<Value>>(16);
        let reader = std::thread::spawn(move || {
            if let Some(out) = stdout {
                let mut rd = BufReader::new(out);
                for _ in 0..64 {
                    let mut line = vec![];
                    match rd.by_ref().take(262_145).read_until(b'\n', &mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(n) if n > 262_144 => break,
                        Ok(_) => {}
                    }
                    let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                        break;
                    };
                    if v.is_object() && v.get("id").is_some() && tx.try_send(Some(v)).is_err() {
                        break;
                    }
                }
            }
            let _ = tx.try_send(None);
        });
        let send = |stdin: &mut Option<std::process::ChildStdin>, v: Value| {
            if let Some(w) = stdin.as_mut() {
                let _ = w
                    .write_all(format!("{v}\n").as_bytes())
                    .and_then(|_| w.flush());
            }
        };
        let deadline = Instant::now() + Duration::from_secs(12);
        let response = |stdin: &mut Option<std::process::ChildStdin>, key: i64| -> SResult<Value> {
            loop {
                let wait = deadline
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(10));
                let value = match rx.recv_timeout(wait) {
                    Ok(Some(v)) => v,
                    Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(err("App Server закрыл канал диагностики", 503))
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        return Err(err("App Server не ответил за 12 секунд", 504))
                    }
                };
                if truthy(value.get("method")) {
                    send(
                        stdin,
                        json!({"id": value["id"], "error": {"code": -32601, "message": "No tools during a diagnostics request"}}),
                    );
                } else if value.get("id") == Some(&json!(key)) {
                    return match value.get("result") {
                        Some(r) if r.is_object() => Ok(r.clone()),
                        _ => Err(err("App Server отклонил запрос диагностики", 503)),
                    };
                }
            }
        };
        let run = (|| -> SResult<Value> {
            send(
                &mut stdin,
                json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "blackfox_hub", "version": "1.1.0"}}}),
            );
            response(&mut stdin, 1)?;
            send(&mut stdin, json!({"method": "initialized", "params": {}}));
            send(
                &mut stdin,
                json!({"id": 2, "method": "model/list", "params": {"limit": 100}}),
            );
            let data = response(&mut stdin, 2)?;
            let models: Vec<String> = data
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|m| m.is_object())
                .map(|m| {
                    let v = m
                        .get("model")
                        .filter(|x| truthy(Some(x)))
                        .or_else(|| m.get("id"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    py_str(&v).chars().take(100).collect()
                })
                .take(100)
                .collect();
            Ok(
                json!({"ok": true, "transport": "Codex App Server · stdio", "operations": ["initialize", "model/list"], "models": models}),
            )
        })();
        drop(stdin.take());
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if start.elapsed() < Duration::from_secs(1) => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                _ => {
                    crate::toolbox::kill_tree(child.id());
                    let _ = child.wait();
                    break;
                }
            }
        }
        let _ = reader.join();
        run
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// `cli_diagnostics`: установлен ли клиент и отвечает ли его транспорт.
pub fn diagnostics(app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    if ctx.need() != "stepup" || owner_only(ctx) {
        return Err(err("Диагностика клиента доступна владельцу", 403));
    }
    let cli = match body.get("cli").and_then(Value::as_str) {
        Some(c @ ("codex" | "claude")) => c.to_string(),
        _ => return Err(SErr::bad("Неизвестный клиент")),
    };
    gate_pub(app, ctx, "studio_cli_diagnostics", json!({"client": cli}))?;
    let Some(exe) = resolve_exe(&cli)? else {
        return Ok(json!({"ok": false, "transport": cli, "detail": "Клиент не установлен"}));
    };
    let Ok(_g) = DOCTOR.try_lock() else {
        return Err(err("Диагностика уже идёт", 409));
    };
    if cli == "codex" {
        codex_doctor(&exe)
    } else {
        claude_version(&exe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_drops_hub_secrets_but_keeps_client_keys() {
        std::env::set_var("BF_TEST_SECRET_TOKEN", "x");
        std::env::set_var("ANTHROPIC_TEST_KEY", "y");
        std::env::set_var("BLACKFOX_DATA", "z");
        let env = studio_env();
        assert!(!env.iter().any(|(k, _)| k == "BF_TEST_SECRET_TOKEN"));
        assert!(env.iter().any(|(k, _)| k == "ANTHROPIC_TEST_KEY"));
        assert!(!env
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("BLACKFOX_DATA")));
        assert!(env.iter().any(|(k, v)| k == "PYTHONUTF8" && v == "1"));
        std::env::remove_var("BF_TEST_SECRET_TOKEN");
        std::env::remove_var("ANTHROPIC_TEST_KEY");
        std::env::remove_var("BLACKFOX_DATA");
    }

    fn studio() -> (Studio, PathBuf) {
        let dir = std::env::temp_dir().join(format!("bf-ext-{}", &crate::util::uuid_hex()[..8]));
        std::fs::create_dir_all(&dir).unwrap();
        (Studio::open(&dir.join("studio"), &dir).unwrap(), dir)
    }

    #[test]
    fn skill_history_keeps_revisions() {
        let (st, dir) = studio();
        let folder = st.registry.root.join("skills").join("demo");
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("SKILL.md");
        std::fs::write(&path, "---\nname: demo\ndescription: d\n---\nверсия 1\r\n").unwrap();
        let r1 = keep_skill(&st, "demo").unwrap();
        assert_eq!(r1.len(), 64);
        assert_eq!(keep_skill(&st, "demo").unwrap(), r1);
        std::fs::write(&path, "---\nname: demo\ndescription: d\n---\nверсия 2\n").unwrap();
        let r2 = keep_skill(&st, "demo").unwrap();
        assert_ne!(r1, r2);
        let h = history(&st, "demo").unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[0]["revision"], json!(r2));
        assert_eq!(keep_skill(&st, "нет").unwrap(), "");
        // переводы строк не меняют ревизию
        write_skill(
            &st,
            &path,
            "---\nname: demo\ndescription: d\n---\nверсия 1\n",
        )
        .unwrap();
        assert_eq!(keep_skill(&st, "demo").unwrap(), r1);
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_rows_drop_with_project_and_chat() {
        let (st, dir) = studio();
        st.store
            .write(|w| {
                w.put("project_checks", "a", &json!({"id": "a", "owner": "o", "project": "p", "name": "n", "phase": "after", "path": "x", "digest": ""}))?;
                w.put("check_runs", "r", &json!({"id": "r", "owner": "o", "chat": "c", "turn": "t", "check_id": "a", "name": "n", "state": "passed", "message": "", "session": "s", "at": 1.0}))?;
                drop_project(w, "o", "p")?;
                drop_chat(w, "o", "c")
            })
            .unwrap();
        assert!(checks_of(&st, "o", "p").unwrap().is_empty());
        assert_eq!(list(&st, "o", "c", "p").unwrap()["results"], json!([]));
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
