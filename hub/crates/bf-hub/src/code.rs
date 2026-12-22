//! Вкладка «Код» — POST /api/code (hub_parts/23_devenv.py `r_code`, обёртка hub_parts/31_toolbox.py `r_code20`).
//!
//! Права как у Python: admin — только чтение и остановка (CODE_READ); остальное — супер-админ с повторным паролем
//! (кроме approve — без него); workspace_add/remove и merge — только супер-админ; ветки Студии — только супер-админ;
//! запись и запуск (CODE_WRITE) проходят danger_gate (channel `code_ui`; при kill-switch — 423), каждая команда
//! в worktree — RUN_GATE (danger_gate, channel `code`). Действия «Код 2.0» — `crate::knowledge::r_code20`
//! (знания) и code_apps.rs (Gitea, редактор в Мастерской, сервис эмбеддингов, `git`, `code_status`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use base64::Engine;
use regex::Regex;
use serde_json::{json, Value};

use crate::api::{Ctx, Handler};
use crate::app::{is_admin_role, is_super_admin_role, App};
use crate::code_agent::{CodeAgent, Llm};
use crate::code_mgr::{fingerprint, manager, release_files, release_load, release_prepare};
use crate::code_ws::{cerr, CResult, CodeError, RunGate, Session};
use crate::exec::{danger_gate, DangerCtx};
use crate::http::Resp;
use crate::util::{clip, py_str, str_or_empty, truthy};

const CODE_SUPER: [&str; 3] = ["workspace_add", "workspace_remove", "merge"];
const CODE_READ: [&str; 9] = [
    "state", "status", "diff", "tree", "read", "open", "search", "events", "stop",
];
const CODE_WRITE: [&str; 10] = [
    "workspace_add",
    "workspace_remove",
    "session_create",
    "discard",
    "merge",
    "commit",
    "agent",
    "save_file",
    "verify",
    "release",
];
/// Действия «Код 2.0» (hub_parts/31_toolbox.py `_CODE_ACTIONS`): знания, Gitea, редактор.
const CODE20_ACTIONS: [&str; 13] = [
    "knowledge_search",
    "knowledge_status",
    "knowledge_reindex",
    "knowledge_config",
    "code_status",
    "gitea_start",
    "gitea_stop",
    "embeddings_start",
    "embeddings_stop",
    "code_install",
    "code_start",
    "code_stop",
    "git",
];
const CODE20_HALT_FREE: [&str; 6] = [
    "knowledge_search",
    "knowledge_status",
    "code_status",
    "gitea_stop",
    "embeddings_stop",
    "code_stop",
];

pub fn post_handler(path: &str) -> Option<Handler> {
    match path {
        "/api/code" => Some(r_code20),
        _ => None,
    }
}

pub fn get_handler(_path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    None
}

/// `halt_blocks('/api/code', body)`: что kill-switch закрывает на этом маршруте.
pub fn halt_blocks(body: &Value) -> bool {
    if let Some(Value::String(a)) = body.get("action") {
        if CODE20_ACTIONS.contains(&a.as_str()) {
            return !CODE20_HALT_FREE.contains(&a.as_str());
        }
    }
    let act = str_or_empty(body.get("action"));
    let act = if act.is_empty() {
        "state".to_string()
    } else {
        act
    };
    CODE_WRITE.contains(&act.as_str())
}

/// `code_workspace.RUN_GATE`: команда в worktree на машине хаба проходит danger_gate (kill-switch, событие danger_exec).
pub fn run_gate() -> Arc<RunGate> {
    Arc::new(|_s: &Session, command: &str| {
        let app = crate::app::global()?;
        let ctx = DangerCtx {
            channel: "code".into(),
            node: "hub".into(),
            action: "code_run".into(),
            args: json!({"command": command}),
            ..Default::default()
        };
        danger_gate(&app, &ctx).map(|(_, r)| {
            let m = str_or_empty(r.get("message"));
            if m.is_empty() {
                str_or_empty(r.get("error"))
            } else {
                m
            }
        })
    })
}

static REDACT: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_\-]{16,}", "<ключ API скрыт>"),
        (r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}|\bgithub_pat_[A-Za-z0-9_]{20,}", "<токен GitHub скрыт>"),
        (r"\bAKIA[0-9A-Z]{16}\b", "<ключ AWS скрыт>"),
        (r"\bAIza[0-9A-Za-z_\-]{35}\b", "<ключ Google скрыт>"),
        (r"\bxox[abprs]-[A-Za-z0-9\-]{10,}", "<токен Slack скрыт>"),
        (r"\beyJ[A-Za-z0-9_\-]{7,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}", "<JWT скрыт>"),
        (r"(?i)\b(bearer|basic)(\s+)([A-Za-z0-9._~+/\-]{16,}=*)", "${1}${2}<скрыто>"),
        (r#"(?i)\b(password|passwd|pwd|пароль|secret|секрет|token|токен|api[_-]?key|authorization)("?\s*[:=]\s*"?)([^\s"',;]{4,})"#, "${1}${2}<скрыто>"),
        (r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----", "<закрытый ключ скрыт>"),
    ]
    .into_iter()
    .map(|(p, r)| (Regex::new(p).unwrap(), r))
    .collect()
});

/// `memory_redact` (без точных значений секретов хаба): ключи, токены, пароли и закрытые ключи в тексте.
pub fn memory_redact(text: &str) -> String {
    let mut t = text.to_string();
    for (rx, rep) in REDACT.iter() {
        t = rx.replace_all(&t, *rep).into_owned();
    }
    t
}

const CODE_OPS: [(&str, &str); 9] = [
    ("tree", "list_dir"),
    ("read", "read_file"),
    ("search", "search"),
    ("find", "find_files"),
    ("edit", "edit_file"),
    ("write", "write_file"),
    ("delete", "delete_file"),
    ("diff", "git_diff"),
    ("run", "run_command"),
];

/// `code_op`: операция над кодом сессии через тот же слой, что у агента (журнал, подтверждение команд, аудит записей).
/// Для MCP-шлюза (scope code), когда он будет перенесён. -> {"ok", "text", "meta"}.
pub fn code_op(
    app: &App,
    sid: &str,
    op: &str,
    args: &Value,
    who: &str,
    origin: &str,
    approval_timeout: Option<f64>,
) -> CResult<Value> {
    let Some((_, tool)) = CODE_OPS.iter().find(|(o, _)| *o == op) else {
        return cerr(format!("неизвестная операция: {}", clip(op, 40)));
    };
    let s = manager(app).session(sid)?;
    let mut agent = CodeAgent::new(s.clone(), None, origin);
    agent.approval_timeout = approval_timeout;
    let args = crate::code_agent::tool_args(tool, args);
    let (text, ok, meta) = agent.call(tool, &args, 0);
    if matches!(op, "edit" | "write" | "delete" | "run") {
        let what = match args.get("path").filter(|p| truthy(Some(p))) {
            Some(p) => py_str(p),
            None => clip(&str_or_empty(args.get("command")), 120),
        };
        app.audit(
            &format!("code_{op}"),
            "",
            &format!("{} {who}: {what}", s.id()),
            "code",
        );
    }
    Ok(json!({"ok": ok, "text": text, "meta": meta}))
}

/// `r_code20`: смешанный маршрут (R_USER): «Код 2.0» и прежний редактор рабочих веток.
pub fn r_code20(c: &mut Ctx<'_>, body: &Value) -> Resp {
    if !body.is_object() {
        return Resp::json(
            400,
            &json!({"ok": false, "error": "Ожидается объект запроса"}),
        );
    }
    let action = match body.get("action") {
        None => "state".to_string(),
        Some(Value::String(a)) => a.clone(),
        Some(_) => {
            return Resp::json(
                400,
                &json!({"ok": false, "error": "Укажите действие строкой"}),
            )
        }
    };
    if CODE20_ACTIONS.contains(&action.as_str()) {
        return crate::knowledge::r_code20(c, body, &action);
    }
    if !is_admin_role(Some(&c.role)) {
        return Resp::json(
            403,
            &json!({"ok": false, "error": "Редактор рабочих веток доступен администратору"}),
        );
    }
    r_code(c, body)
}

fn err400(e: CodeError) -> Resp {
    Resp::json(400, &json!({"error": e.0}))
}

/// `r_code`: вкладка «Код» (администратор): папки, сессии, дифф, подтверждения, агент на локальной LLM.
pub fn r_code(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let act = {
        let a = str_or_empty(body.get("action"));
        if a.is_empty() {
            "state".to_string()
        } else {
            a
        }
    };
    let mgr = manager(c.app);
    let role = c.role.clone();
    let sup = is_super_admin_role(Some(&role));
    if CODE_SUPER.contains(&act.as_str()) && !sup {
        return Resp::json(403, &json!({"error": "Доступно только супер-админу"}));
    }
    let sid = str_or_empty(body.get("id"));
    if let Some(owned) = mgr.get(&sid) {
        if truthy(owned.rec.get("studio")) && !sup {
            return Resp::json(403, &json!({"error": "Доступно только супер-админу"}));
        }
    }
    if !CODE_READ.contains(&act.as_str()) {
        if let Some(r) =
            c.app
                .require_super(c.req, act != "approve", &format!("Код: {}", clip(&act, 40)))
        {
            return r;
        }
    }
    let ip = c.ip().to_string();
    let (_, who) = c.app.request_identity(c.req, Some(&c.client));
    let who = if who.is_empty() { ip.clone() } else { who };
    if CODE_WRITE.contains(&act.as_str()) {
        let ctx = DangerCtx {
            channel: "code_ui".into(),
            node: "hub".into(),
            action: format!("code_{act}"),
            args: json!({"id": clip(&sid, 40)}),
            role: Some(role.clone()),
            who: who.clone(),
            ip: ip.clone(),
            ..Default::default()
        };
        if let Some((code, r)) = danger_gate(c.app, &ctx) {
            return Resp::json(code, &r);
        }
    }
    match code_action(c, body, &act, &sid, &role) {
        Ok(r) => r,
        Err(e) => err400(e),
    }
}

fn code_action(c: &mut Ctx<'_>, body: &Value, act: &str, sid: &str, role: &str) -> CResult<Resp> {
    let mgr = manager(c.app);
    let ip = c.ip().to_string();
    let ok = |v: Value| -> CResult<Resp> { Ok(Resp::json(200, &v)) };
    if matches!(act, "discard" | "merge" | "commit") {
        let active = mgr.session(sid)?;
        let st = active.state();
        if st.agent_running || st.manual_running {
            return Ok(Resp::json(
                409,
                &json!({"error": "Сначала остановите выполняющуюся работу"}),
            ));
        }
    }
    match act {
        "state" => {
            let nodes: Vec<Value> = c
                .app
                .cfg()
                .nodes
                .iter()
                .filter(|(_, n)| n.get("enabled").is_none_or(|v| truthy(Some(v))))
                .map(|(k, n)| json!({"key": k, "name": n.get("name").cloned().unwrap_or(json!(k))}))
                .collect();
            return ok(
                json!({"workspaces": mgr.workspaces(), "sessions": mgr.list_sessions(is_super_admin_role(Some(role))), "nodes": nodes}),
            );
        }
        "workspace_add" => {
            let ws = mgr.add_workspace(body.get("path"), body.get("name"))?;
            c.app.audit(
                "code_workspace_add",
                &ip,
                ws["path"].as_str().unwrap_or(""),
                role,
            );
            return ok(json!({"workspace": ws}));
        }
        "workspace_remove" => {
            mgr.remove_workspace(&str_or_empty(body.get("ws_id")))?;
            return ok(json!({"status": "ok"}));
        }
        "session_create" => {
            let s = mgr.create_session(
                &str_or_empty(body.get("ws_id")),
                body.get("title"),
                &str_or_empty(body.get("base_ref")),
            )?;
            return ok(json!({"session": s.public(&mgr.workspace_name(s.r("ws_id")))}));
        }
        "discard" => {
            mgr.discard(sid)?;
            c.app.audit("code_discard", &ip, sid, role);
            return ok(json!({"status": "ok"}));
        }
        "merge" => {
            let r = mgr.merge(sid, &str_or_empty(body.get("message")))?;
            c.app.audit(
                "code_merge",
                &ip,
                &format!(
                    "{sid} -> {} {}",
                    r["merged_into"].as_str().unwrap_or(""),
                    r["commit"].as_str().unwrap_or("")
                ),
                role,
            );
            return ok(r);
        }
        _ => {}
    }
    let s = mgr.session(sid)?;
    match act {
        "open" => {
            let path = s.resolve(body.get("path"), false, false)?;
            let raw = {
                let _g = s.lock_io();
                let size = std::fs::metadata(&path)
                    .map(|m| m.len())
                    .unwrap_or(u64::MAX);
                if !path.is_file() || size > crate::code_ws::MAX_FILE_WRITE as u64 {
                    return cerr("Редактор принимает текстовые файлы до 1 MiB");
                }
                std::fs::read(&path)
                    .map_err(|_| CodeError("Редактор принимает текстовые файлы до 1 MiB".into()))?
            };
            if raw.contains(&0) {
                return cerr("Бинарный файл");
            }
            let content = String::from_utf8(raw.clone())
                .map_err(|_| CodeError("Редактор поддерживает текст UTF-8".into()))?;
            let has_crlf = content.contains("\r\n");
            let normalized = content.replace("\r\n", "");
            let mixed = (has_crlf && (normalized.contains('\n') || normalized.contains('\r')))
                || normalized.contains('\r');
            ok(
                json!({"path": body.get("path").cloned().unwrap_or(Value::Null), "text": content, "sha256": crate::code_ws::sha_hex(&raw),
                "crlf": has_crlf && !mixed, "mixed_newlines": mixed}),
            )
        }
        "save_file" => {
            let Some(content @ Value::String(_)) = body.get("content") else {
                return cerr("content: текст");
            };
            let r = crate::code_agent::write_if_unchanged(
                &s,
                body.get("path"),
                body.get("sha256"),
                || {
                    let r = s.write_locked(body.get("path"), Some(content));
                    s.state().verification = Value::Null;
                    r
                },
            );
            let result = match r {
                Err(_) => {
                    return Ok(Resp::json(
                        409,
                        &json!({"error": "Файл изменился. Откройте актуальную версию перед сохранением."}),
                    ));
                }
                Ok(r) => r?,
            };
            s.emit(
                &s.new_id(),
                json!({"kind": "tool", "status": "ok", "tool": "save_file", "text": format!("Сохранён {}", py_str(body.get("path").unwrap_or(&Value::Null))), "origin": "user"}),
            );
            ok(result)
        }
        "search" => ok(s.search(body.get("pattern"), body.get("glob"), false)?),
        "verify" => {
            if role != "dev_admin" && body.get("confirmed") != Some(&json!(true)) {
                return Ok(Resp::json(
                    400,
                    &json!({"error": "Подтвердите выполнение команды проверки"}),
                ));
            }
            let command = {
                let c = str_or_empty(body.get("command"));
                if c.is_empty() {
                    "python -m pytest -q".to_string()
                } else {
                    c
                }
            };
            if command.trim().is_empty() || command.chars().count() > 4000 {
                return cerr("Команда: 1–4000 символов");
            }
            let before = {
                let _g = s.lock_io();
                {
                    let st = s.state();
                    if st.agent_running || st.manual_running {
                        return Ok(Resp::json(
                            409,
                            &json!({"error": "В этой сессии уже выполняется работа"}),
                        ));
                    }
                    if st.closed {
                        return Ok(Resp::json(409, &json!({"error": "Сессия удалена"})));
                    }
                }
                let before = fingerprint(&release_files(&s)?);
                let mut st = s.state();
                st.manual_running = true;
                s.cancel.store(false, Ordering::Relaxed);
                st.verification = Value::Null;
                before
            };
            let event_id = s.new_id();
            s.emit(&event_id, json!({"kind": "tool", "tool": "verification", "status": "running", "text": memory_redact(&command), "origin": "user"}));
            let (s2, eid) = (s.clone(), event_id.clone());
            let spawned = std::thread::Builder::new().name("code-verification".into()).spawn(move || {
                let s = s2;
                let res = (|| -> CResult<()> {
                    let r = s.run(&command, Some(&json!(600)), Some(&s.cancel))?;
                    let after = fingerprint(&release_files(&s)?);
                    let passed = r["exit_code"] == json!(0) && r["timed_out"] != json!(true) && r["cancelled"] != json!(true) && before == after;
                    let ver = json!({"passed": passed, "fingerprint": after, "command": memory_redact(&command), "at": crate::util::now(),
                        "exit_code": r["exit_code"], "duration_ms": r["duration_ms"]});
                    s.state().verification = ver.clone();
                    let mut text = memory_redact(r["output"].as_str().unwrap_or(""));
                    if before != after {
                        text.push_str("\nИсходники изменились во время проверки.");
                    }
                    s.emit(&eid, json!({"status": if passed {"ok"} else {"error"}, "text": text, "verification": ver}));
                    Ok(())
                })();
                if let Err(e) = res {
                    s.emit(&eid, json!({"status": "error", "text": clip(&memory_redact(&e.0), 1000)}));
                }
                s.state().manual_running = false;
            });
            if spawned.is_err() {
                s.state().manual_running = false;
                return cerr("проверка не запустилась");
            }
            ok(json!({"status": "started", "event_id": event_id}))
        }
        "release" => {
            let result = {
                let _g = s.lock_io();
                let ver = {
                    let st = s.state();
                    if st.agent_running || st.manual_running {
                        return Ok(Resp::json(
                            409,
                            &json!({"error": "Дождитесь завершения работы сессии"}),
                        ));
                    }
                    st.verification.clone()
                };
                release_prepare(&s, &ver)?
            };
            c.app.audit(
                "code_release",
                &ip,
                &format!(
                    "{} {}",
                    result["id"].as_str().unwrap_or(""),
                    result["sha256"].as_str().unwrap_or("")
                ),
                role,
            );
            ok(json!({"release": result}))
        }
        "release_download" => {
            let (record, raw) = release_load(&s, body.get("release_id"))?;
            let id = record["id"].as_str().unwrap_or("").to_string();
            ok(
                json!({"release": record, "filename": format!("BlackFox-{id}.zip"), "base64": base64::engine::general_purpose::STANDARD.encode(raw)}),
            )
        }
        "commit" => {
            let m = str_or_empty(body.get("message"));
            ok(s.commit(if m.is_empty() { s.r("title") } else { &m })?)
        }
        "status" => ok(json!({"files": s.status()?})),
        "diff" => ok(s.diff(body.get("path"))?),
        "tree" => ok(s.tree(body.get("path"))?),
        "read" => {
            let limit = body.get("limit").cloned().unwrap_or(json!(2000));
            ok(s.read(body.get("path"), body.get("offset"), Some(&limit))?)
        }
        "events" => {
            let after = crate::code_ws::py_int(body.get("after"), 0)?;
            let (evs, cur) = s.events_after(after, 200);
            let st = s.state();
            let pending: Vec<&String> = st.pending.iter().map(|(id, _)| id).collect();
            ok(
                json!({"events": evs, "cursor": cur, "agent_running": st.agent_running, "manual_running": st.manual_running,
                "pending": pending, "verification": st.verification}),
            )
        }
        "approve" => {
            let eid = str_or_empty(body.get("event_id"));
            let approve = truthy(body.get("approve"));
            let done = CodeAgent::decide(&s, &eid, approve, None);
            c.app.audit(
                if approve { "code_approve" } else { "code_deny" },
                &ip,
                &format!(
                    "{sid} {}",
                    py_str(body.get("event_id").unwrap_or(&Value::Null))
                ),
                role,
            );
            if done == Some(true) {
                ok(json!({"status": "ok"}))
            } else {
                Ok(Resp::json(404, &json!({"error": "нет ожидающей команды"})))
            }
        }
        "stop" => {
            s.cancel.store(true, Ordering::Relaxed);
            ok(json!({"status": "ok"}))
        }
        "agent" => start_agent(c, body, s, sid, role),
        _ => Ok(Resp::json(400, &json!({"error": "неизвестное действие"}))),
    }
}

fn code_llm(node: String, owner: String, role: String, workspace: String) -> Llm {
    Box::new(
        move |messages: &[Value], progress: &mut dyn FnMut(&str, &str), cancel: &AtomicBool| {
            let Some(app) = crate::app::global() else {
                return json!({"error": "хаб недоступен"});
            };
            let mut opts = app.cfg().settings.get("llm").cloned().unwrap_or(json!({}));
            let mt = crate::code_ws::py_int(opts.get("max_tokens"), 2048)
                .unwrap_or(2048)
                .max(2048);
            opts["stream"] = json!(true);
            opts["max_tokens"] = json!(mt);
            opts["_memory_owner"] = json!(owner);
            opts["_role"] = json!(role);
            opts["_workspace"] = json!(workspace);
            opts["_channel"] = json!("terminal/development");
            crate::llm::query_c(&app, &node, messages, &opts, Some(progress), Some(cancel))
        },
    )
}

fn start_agent(
    c: &mut Ctx<'_>,
    body: &Value,
    s: Arc<Session>,
    sid: &str,
    role: &str,
) -> CResult<Resp> {
    let node = str_or_empty(body.get("node_key"));
    let prompt = str_or_empty(body.get("prompt")).trim().to_string();
    let node_name = c.app.cfg().nodes.get(&node).map(|n| {
        n.get("name")
            .and_then(Value::as_str)
            .unwrap_or(&node)
            .to_string()
    });
    let Some(node_name) = node_name.filter(|_| !prompt.is_empty()) else {
        return Ok(Resp::json(400, &json!({"error": "нужны узел и задача"})));
    };
    let (owner, _) = c.app.request_identity(c.req, Some(&c.client));
    let wt = s.wt().to_string_lossy().to_string();
    let mut agent = CodeAgent::new(
        s.clone(),
        Some(code_llm(
            node.clone(),
            owner.clone(),
            role.to_string(),
            wt.clone(),
        )),
        &format!("agent:{node_name}"),
    );
    agent.auto_approve = role == "dev_admin";
    agent.context = format!("Workspace: {wt}");
    {
        let _g = s.lock_io();
        let mut st = s.state();
        if st.agent_running || st.manual_running {
            return Ok(Resp::json(
                409,
                &json!({"error": "агент уже работает в этой сессии"}),
            ));
        }
        if st.closed {
            return Ok(Resp::json(409, &json!({"error": "Сессия удалена"})));
        }
        st.agent_running = true;
    }
    let task = clip(&prompt, 20000);
    let (s2, sid2) = (s.clone(), sid.to_string());
    let spawned = std::thread::Builder::new()
        .name("code-agent".into())
        .spawn(move || {
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| agent.run(&task)));
            let (final_text, failed) = match &run {
                Ok(t) => (t.clone(), ""),
                Err(_) => (String::new(), "panic"),
            };
            let cancelled = s2.cancel.load(std::sync::atomic::Ordering::Relaxed);
            if let Some(app) = crate::app::global() {
                if !final_text.is_empty() && !cancelled {
                    crate::memory_api::capture(
                        &app,
                        &owner,
                        &task,
                        &final_text,
                        &format!("code:{sid2}"),
                        None,
                    );
                }
                // CODE_AGENT_HOOKS: мост NeuroLaB (lab_tasks) узнаёт итог хода
                crate::lab_tasks::on_code_done(&app, &sid2, &final_text, cancelled, failed);
            }
            if let Err(p) = run {
                std::panic::resume_unwind(p);
            }
        });
    if spawned.is_err() {
        s.state().agent_running = false;
        return cerr("агент не запустился");
    }
    let at = crate::runner::audit_text(c.app, &prompt, 120);
    c.app
        .audit("code_agent", c.ip(), &format!("{sid} {node}: {at}"), role);
    Ok(Resp::json(200, &json!({"status": "started"})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halt_rule() {
        assert!(halt_blocks(&json!({"action": "session_create"})));
        assert!(halt_blocks(&json!({"action": "agent"})));
        assert!(!halt_blocks(&json!({"action": "state"})));
        assert!(!halt_blocks(&json!({})));
        assert!(!halt_blocks(&json!({"action": []})));
        assert!(halt_blocks(&json!({"action": "knowledge_reindex"})));
        assert!(!halt_blocks(&json!({"action": "knowledge_search"})));
    }

    #[test]
    fn redaction() {
        assert_eq!(
            memory_redact("password=hunter22 ok"),
            "password=<скрыто> ok"
        );
        assert!(memory_redact("sk-abcdefghijklmnopqrstu").contains("<ключ API скрыт>"));
    }
}
