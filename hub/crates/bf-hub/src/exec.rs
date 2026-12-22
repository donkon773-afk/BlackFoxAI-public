//! Исполнение на узлах (hub_parts/16_nodes.py: классы исполнения, danger_gate, событие danger_exec, node_exec,
//! run_node_shell; 13_plans.py: запрет установщика; 18_post_handlers.py: /api/admin/exec, /api/tools/exec,
//! /api/admin/whitelist; 22_terminal.py: /api/terminal/exec и ручные команды Терминала).
//!
//! Узел хаба (telemetry.type=local) Python исполнял в своём процессе модулем агента. В Rust-хабе в процессе хаба
//! перенесено только действие shell (та же оболочка, тот же таймаут и склейка вывода); остальные действия узла хаба
//! отвечают понятной ошибкой — для них на машину хаба ставится агент узла.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::api::Ctx;
use crate::app::{is_super_admin_role, spawn_bg, App};
use crate::http::Resp;
use crate::util::{clip, now, now_iso, truthy};

const AGENT: &str = include_str!("../../../defaults/agent.json");

fn agent_defaults() -> &'static Value {
    use std::sync::OnceLock;
    static V: OnceLock<Value> = OnceLock::new();
    V.get_or_init(|| {
        let v: Value =
            serde_json::from_str(AGENT).expect("вшитые действия агента — корректный JSON");
        v["value"].clone()
    })
}

/// `agentlib.ACTIONS`: {имя: описание} в порядке агента.
pub fn agent_actions() -> &'static Map<String, Value> {
    agent_defaults()["actions"]
        .as_object()
        .expect("actions — объект")
}

pub fn agent_terminal_limit(k: &str) -> usize {
    terminal_limit(k)
}

fn terminal_limit(k: &str) -> usize {
    agent_defaults()["terminal_limits"][k]
        .as_u64()
        .unwrap_or(8000) as usize
}

pub const HALT_TEXT: &str = "⛔ Исполнение остановлено kill-switch";
// net_speed — опасное и в Python (hub_parts/31_toolbox.py: DANGER_ACTIONS + ('net_speed',))
const DANGER_ACTIONS: [&str; 9] = [
    "net_speed",
    "shell",
    "self_update",
    "delete_model",
    "ollama_delete",
    "engine_install",
    "runtime_plan",
    "runtime_start",
    "runtime_stop",
];
pub const NL_CUSTOM_PREFIX: &str = "custom:";
const NL_DANGER: [&str; 3] = ["shell", "self_update", "delete_model"];
const NL_CUSTOM_MAX: usize = 50;
const SHELL_TIMEOUT_MAX: i64 = 600;
const SHELL_NAMES: [&str; 3] = ["powershell", "cmd", "bash"];
const SHELL_MAX_OUTPUT: usize = 60000;
const HUMAN_CHANNELS: [&str; 8] = [
    "toolbox",
    "admin_exec",
    "terminal",
    "tools_exec",
    "agent_pc",
    "gui",
    "code_ui",
    "synapse_lab",
];

// ---- классы исполнения -----------------------------------------------------------------------------------------

fn is_w(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `[\w\-][\w.\-]*` (first_dash: можно ли начинать с «-»; dot_tail: точки в хвосте).
fn seg(s: &str, first_dash: bool, dot_tail: bool) -> bool {
    let mut it = s.chars();
    match it.next() {
        Some(c) if is_w(c) || (first_dash && c == '-') => {}
        _ => return false,
    }
    it.all(|c| is_w(c) || c == '-' || (dot_tail && c == '.'))
}

/// `SAFE_DOWNLOAD_RE` (без регулярных выражений, re.I).
fn safe_download_source(src: &str) -> bool {
    let low = src.to_lowercase();
    if low.starts_with("lms:")
        || low.starts_with("url:https://huggingface.co/")
        || low.starts_with("url:https://hf.co/")
    {
        return true;
    }
    if let Some(rest) = low.strip_prefix("hf:").map(|_| &src[3..]) {
        let (repo, rev) = match rest.split_once('@') {
            Some((a, b)) => (a, Some(b)),
            None => (rest, None),
        };
        let Some((a, b)) = repo.split_once('/') else {
            return false;
        };
        return seg(a, true, true) && seg(b, true, true) && rev.is_none_or(|r| seg(r, true, true));
    }
    if low.starts_with("ollama:") {
        let rest = &src[7..];
        let (body, tag) = match rest.split_once(':') {
            Some((a, b)) => (a, Some(b)),
            None => (rest, None),
        };
        if let Some(t) = tag {
            if t.is_empty() || !t.chars().all(|c| is_w(c) || c == '.' || c == '-') {
                return false;
            }
        }
        if body.len() > 6 && body[..6].eq_ignore_ascii_case("hf.co/") {
            if let Some((a, b)) = body[6..].split_once('/') {
                if seg(a, false, true) && seg(b, false, true) {
                    return true;
                }
            }
        }
        return match body.split_once('/') {
            Some((ns, name)) => seg(ns, false, false) && seg(name, false, true),
            None => seg(body, false, true),
        };
    }
    false
}

/// `exec_class(action, args)` -> "safe" | "danger".
pub fn exec_class(action: &str, args: &Value) -> &'static str {
    let a = action;
    let sv = |k: &str| crate::util::str_or_empty(args.get(k));
    if DANGER_ACTIONS.contains(&a) || a.starts_with("gui_") || a.starts_with(NL_CUSTOM_PREFIX) {
        return "danger";
    }
    if a == "download" {
        return if safe_download_source(sv("source").trim()) && !sv("dest_subdir").contains("..") {
            "safe"
        } else {
            "danger"
        };
    }
    if a == "llama_server_start" {
        let mp = sv("model_path");
        let b = mp.as_bytes();
        let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
        let own = !mp.is_empty()
            && !mp.starts_with('/')
            && !mp.starts_with('\\')
            && !drive
            && !mp.split(['/', '\\']).any(|p| p == "..");
        let host = match args.get("host") {
            None | Some(Value::Null) => "127.0.0.1".to_string(),
            Some(v) if !truthy(Some(v)) => "127.0.0.1".to_string(),
            Some(v) => crate::util::py_str(v),
        };
        return if !truthy(args.get("exe")) && (host == "127.0.0.1" || host == "localhost") && own {
            "safe"
        } else {
            "danger"
        };
    }
    if a == "toolbox_catalog" {
        return "safe";
    }
    if a == "toolbox_run" {
        // уровни system и change — опасное исполнение; неизвестный инструмент — по худшему, как в Python
        let risk = crate::toolbox::action_risk(args);
        return if risk == "system" || risk == "change" {
            "danger"
        } else {
            "safe"
        };
    }
    if agent_actions().contains_key(a) {
        "safe"
    } else {
        "danger"
    }
}

/// `manual_block_reason`: ручной запуск установщика агента запрещён.
pub fn manual_block_reason(command: &str) -> String {
    let low = command.to_lowercase();
    if low.contains("install-agent.ps1")
        || low.contains("install-agent.sh")
        || low.contains("x-install-token")
        || low.contains("/api/node/pair")
    {
        return "Установщик агента командой не запускается: ключ установки одноразовый и выпускается для конкретной машины. \
                Нажмите «📡 Установить агент» в карточке узла и выполните показанную команду на самой машине узла."
            .into();
    }
    String::new()
}

/// `tool_block_reason`: то, что «Агент ПК» не выполняет даже с подтверждением.
pub fn tool_block_reason(command: &str) -> String {
    let low = command.to_lowercase();
    if !manual_block_reason(command).is_empty()
        || low.contains("blackfoxagent\\node_agent.py")
        || low.contains("blackfoxagent/node_agent.py")
    {
        return "Установка и переустановка агента BlackFox через «Агент ПК» запрещена: ключ установки одноразовый, а команда \
                выполнилась бы не на той машине (25.09 так на хаб встал второй агент). Скажи пользователю: нажать «📡 Установить агент» \
                в карточке узла и выполнить показанную команду в PowerShell на самой машине узла."
            .into();
    }
    String::new()
}

/// `exec_policy_reason`: политика ручного опасного действия.
pub fn exec_policy_reason(action: &str, args: &Value) -> String {
    if action == "shell" || action.starts_with(NL_CUSTOM_PREFIX) {
        return manual_block_reason(&crate::util::str_or_empty(args.get("command")));
    }
    String::new()
}

// ---- danger_gate и событие danger_exec -------------------------------------------------------------------------

#[derive(Clone, Default)]
pub struct DangerCtx {
    pub channel: String,
    pub node: String,
    pub action: String,
    pub args: Value,
    pub who: String,
    /// None — роль не зафиксирована (автономный канал)
    pub role: Option<String>,
    pub ip: String,
    pub task_id: String,
    /// событие пишет node_exec после исполнения (с итогом)
    pub defer: bool,
    /// false — разрешённое пишет другой слой
    pub no_event: bool,
}

fn danger_kind(ch: &str) -> &str {
    match ch {
        "admin_exec" | "terminal" | "tools_exec" | "code_ui" | "models" | "agent_update"
        | "route" | "toolbox" => "человек",
        "agent_pc" | "gui" => "план",
        "mcp_code" => "MCP-токен",
        "code" => "Код",
        "hub_dev" => "разработчик хаба",
        "synapse" => "синапс",
        "synapse_lab" => "человек (площадка)",
        "sky_cli" => "Sky CLI",
        "sky_lab" => "Sky NeuroLaB",
        "autoupdate" => "автообновление",
        "internal" => "хаб",
        other => other,
    }
}

type GroupKey = (String, String, String, String, String);

struct DangerFeed {
    seq: u64,
    items: VecDeque<(Value, GroupKey, f64)>,
}

static DANGER: Mutex<DangerFeed> = Mutex::new(DangerFeed {
    seq: 0,
    items: VecDeque::new(),
});
const DANGER_GROUP_S: f64 = 30.0;

fn sort_keys(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|k| (k.clone(), sort_keys(&m[k])))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(sort_keys).collect()),
        o => o.clone(),
    }
}

/// `danger_fingerprint`: sha256[:12] и длина команды — текст не пишется.
pub fn danger_fingerprint(args: &Value) -> (String, usize) {
    let val = match (args.get("command"), args.get("text")) {
        (Some(Value::String(s)), _) => s.clone(),
        (_, Some(Value::String(s))) => s.clone(),
        _ => crate::util::dumps(&sort_keys(args)),
    };
    (
        bf_proto::util::sha256_hex(val.as_bytes())[..12].to_string(),
        val.chars().count(),
    )
}

/// `danger_event`: журнал безопасности + очередь тостов.
pub fn danger_event(app: &App, ctx: &DangerCtx, result: &str) {
    let ch = if ctx.channel.is_empty() {
        "internal"
    } else {
        &ctx.channel
    };
    let (sha, n) = danger_fingerprint(&ctx.args);
    let role = ctx.role.clone().unwrap_or_default();
    let kind = danger_kind(ch).to_string();
    let who: String = ctx.who.chars().take(60).collect();
    let action: String = ctx.action.chars().take(60).collect();
    let result: String = result.chars().take(80).collect();
    let mut parts: Vec<(&str, String)> = vec![
        ("channel", ch.to_string()),
        ("kind", kind.clone()),
        ("role", role.clone()),
        ("who", who.clone()),
        ("node", ctx.node.clone()),
        ("action", action.clone()),
        ("sha", sha.clone()),
        ("len", n.to_string()),
        ("result", result.clone()),
    ];
    if !ctx.task_id.is_empty() {
        parts.push(("task", ctx.task_id.clone()));
    }
    let detail = parts
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ");
    app.audit(
        "danger_exec",
        &ctx.ip,
        &detail,
        if role.is_empty() { &kind } else { &role },
    );
    let t = now();
    let key = (
        ch.to_string(),
        who.clone(),
        ctx.node.clone(),
        action.clone(),
        result.clone(),
    );
    let mut f = DANGER.lock().unwrap_or_else(|e| e.into_inner());
    f.seq += 1;
    let seq = f.seq;
    if let Some(last) = f.items.iter_mut().rev().find(|x| x.1 == key) {
        if t - last.2 <= DANGER_GROUP_S {
            let count = last.0["count"].as_u64().unwrap_or(1) + 1;
            let m = last.0.as_object_mut().unwrap();
            m.insert("count".into(), count.into());
            m.insert("sha".into(), sha.into());
            m.insert("len".into(), n.into());
            m.insert("ts".into(), now_iso().into());
            m.insert("seq".into(), seq.into());
            last.2 = t;
            return;
        }
    }
    let mut ev = json!({"channel": ch, "kind": kind, "role": role, "who": who, "node": ctx.node, "action": action,
        "sha": sha, "len": n, "result": result, "id": format!("d{seq}"), "seq": seq, "count": 1, "ts": now_iso()});
    if !ctx.task_id.is_empty() {
        ev["task"] = ctx.task_id.clone().into();
    }
    f.items.push_back((ev, key, t));
    while f.items.len() > 100 {
        f.items.pop_front();
    }
}

/// `danger_feed_after`: {"cursor", "items"} для тостов; after=None — только курсор.
pub fn danger_feed_after(after: Option<u64>) -> Value {
    let f = DANGER.lock().unwrap_or_else(|e| e.into_inner());
    let mut items: Vec<Value> = match after {
        None => vec![],
        Some(a) => f
            .items
            .iter()
            .filter(|x| x.0["seq"].as_u64().unwrap_or(0) > a)
            .map(|x| x.0.clone())
            .collect(),
    };
    items.sort_by_key(|x| x["seq"].as_u64().unwrap_or(0));
    json!({"cursor": f.seq, "items": items})
}

pub fn halted(app: &App) -> bool {
    truthy(crate::api::killswitch(&app.settings()).get("active"))
}

fn halted_value(app: &App) -> (u16, Value) {
    let ks = crate::api::killswitch(&app.settings());
    let why = crate::util::str_or_empty(ks.get("reason"));
    let why = why.trim();
    (
        423,
        json!({"error": "halted", "message": format!("{HALT_TEXT}{}. Снять — «Безопасность» → «Снять» (супер-админ с паролем)",
            if why.is_empty() { String::new() } else { format!(" ({why})") }), "since": ks.get("since").cloned().unwrap_or("".into())}),
    )
}

/// `danger_gate(ctx)`: единая точка перед каждым опасным исполнением. None — исполнять.
pub fn danger_gate(app: &App, ctx: &DangerCtx) -> Option<(u16, Value)> {
    let r = danger_check(app, ctx);
    if let Some((code, _)) = &r {
        danger_event(
            app,
            ctx,
            &format!(
                "отказ {code}{}",
                if *code == 423 { " (kill-switch)" } else { "" }
            ),
        );
    } else if !ctx.no_event && !ctx.defer {
        danger_event(app, ctx, "запущено");
    }
    r
}

fn danger_check(app: &App, ctx: &DangerCtx) -> Option<(u16, Value)> {
    if HUMAN_CHANNELS.contains(&ctx.channel.as_str()) {
        if let Some(role) = &ctx.role {
            if !is_super_admin_role(Some(role)) {
                app.audit(
                    "denied_danger",
                    &ctx.ip,
                    &format!("{} {} {}", ctx.channel, ctx.node, ctx.action),
                    role,
                );
                return Some((
                    403,
                    json!({"error": "опасное исполнение доступно только супер-админу"}),
                ));
            }
        }
    }
    if halted(app) {
        return Some(halted_value(app));
    }
    None
}

// ---- node_exec -------------------------------------------------------------------------------------------------

fn node_cfg(app: &App, key: &str) -> Option<(Value, Value)> {
    let c = app.cfg();
    c.nodes.get(key).cloned().map(|n| (n, c.settings.clone()))
}

/// `agent_http_error`: отказ агента → понятный текст с действием.
pub(crate) fn agent_http_error(code: u16, body: &[u8]) -> String {
    let d: Value = serde_json::from_slice(&body[..body.len().min(4096)]).unwrap_or(json!({}));
    let err = crate::util::str_or_empty(d.get("error"));
    let why = crate::util::str_or_empty(d.get("reason"));
    if err == "not_enrolled" {
        return "узел не зачислен: у агента нет секрета кластера — переустановите агент кнопкой «📡 Установить агент» в карточке узла".into();
    }
    if code == 421 {
        return "агент не узнал имя узла в адресе (защита от DNS-rebinding): задайте адрес агента IP-адресом \
                или добавьте это имя в BLACKFOX_ALLOWED_HOSTS на узле"
            .into();
    }
    if code == 403 && !why.is_empty() {
        let hint = if why.contains("подпис") || why.contains("метка времени") {
            " — проверьте часы узла и секрет кластера (Безопасность → проверка агентов)"
        } else {
            ""
        };
        return format!("агент отказал: {why}{hint}");
    }
    let w = if why.is_empty() { err } else { why };
    format!(
        "agent HTTP {code}{}",
        if w.is_empty() {
            String::new()
        } else {
            clip(&format!(": {w}"), 200)
        }
    )
}

fn node_exec_raw(
    app: &App,
    cfg: &Value,
    settings: &Value,
    action: &str,
    args: &Value,
    timeout: f64,
) -> Value {
    let tel = crate::nodes::resolve_telemetry(cfg, settings);
    if tel.get("type").and_then(Value::as_str) == Some("local") {
        return local_action(app, action, args, timeout);
    }
    let url = crate::nodes::agent_url_for(cfg, settings);
    if url.is_empty() {
        return json!({"ok": false, "error": "у узла нет агента (задайте URL агента в настройках узла)"});
    }
    let payload =
        json!({"action": action, "args": if args.is_object() { args.clone() } else { json!({}) }});
    let raw = crate::util::dumps(&payload).into_bytes();
    let mut headers = crate::outbound::agent_headers(app, "POST", "/exec", &raw);
    headers.insert(0, ("Content-Type".into(), "application/json".into()));
    match crate::outbound::node_request_any(
        app,
        "POST",
        &format!("{}/exec", url.trim_end_matches('/')),
        Some(&raw),
        headers,
        Duration::from_secs_f64(timeout.max(1.0)),
        true,
    ) {
        Ok(r) if r.status >= 400 => {
            json!({"ok": false, "error": agent_http_error(r.status, &r.body), "http_code": r.status})
        }
        Ok(r) => r
            .json()
            .unwrap_or_else(|e| json!({"ok": false, "error": format!("агент недоступен: {e}")})),
        Err(e) => json!({"ok": false, "error": format!("агент недоступен: {e}")}),
    }
}

/// `node_exec(node_key, action, args, timeout, ctx)`.
pub fn node_exec(
    app: &App,
    key: &str,
    action: &str,
    args: &Value,
    timeout: f64,
    ctx: DangerCtx,
) -> Value {
    let Some((cfg, settings)) = node_cfg(app, key) else {
        return json!({"ok": false, "error": "unknown node"});
    };
    let mut gctx = None;
    if exec_class(action, args) == "danger" {
        let mut g = ctx;
        if g.channel.is_empty() {
            g.channel = "internal".into();
        }
        g.node = key.into();
        g.action = action.into();
        g.args = if args.is_object() {
            args.clone()
        } else {
            json!({})
        };
        g.defer = true;
        if let Some((code, body)) = danger_gate(app, &g) {
            return json!({"ok": false, "error": body.get("error").cloned().unwrap_or("отказано".into()), "denied": true, "code": code});
        }
        gctx = Some(g);
    }
    let res = node_exec_raw(app, &cfg, &settings, action, args, timeout);
    if let Some(g) = gctx {
        danger_event(
            app,
            &g,
            if truthy(res.get("ok")) {
                "ok"
            } else {
                "ошибка"
            },
        );
    }
    res
}

// ---- узел хаба: исполнение в процессе хаба ---------------------------------------------------------------------

fn local_action(app: &App, action: &str, args: &Value, timeout: f64) -> Value {
    if action.starts_with(NL_CUSTOM_PREFIX) {
        return json!({"ok": false, "error": "custom:* исполняет хаб через действие shell"});
    }
    if !agent_actions().contains_key(action) {
        return json!({"ok": false, "error": format!("неизвестное действие: {action}"),
            "actions": agent_actions().keys().cloned().collect::<Vec<_>>()});
    }
    if action == "shell" {
        if std::env::var("BLACKFOX_NO_SHELL").is_ok_and(|v| v == "1") {
            return json!({"ok": false, "error": "выполнение команд выключено на этом узле (BLACKFOX_NO_SHELL=1)"});
        }
        let to = crate::util::as_int(args.get("timeout")).unwrap_or(120);
        return run_shell(
            &crate::util::str_or_empty(args.get("shell")),
            &crate::util::str_or_empty(args.get("command")),
            if to == 0 { 120 } else { to },
        );
    }
    crate::local_agent::run_action(app, action, args, timeout)
}

fn which(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or(".EXE;.CMD;.BAT".into())
            .split(';')
            .map(|s| s.to_string())
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for e in &exts {
            let p = dir.join(format!("{name}{e}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn tail_chars(s: &str, n: usize) -> String {
    let c = s.chars().count();
    if c <= n {
        s.to_string()
    } else {
        s.chars().skip(c - n).collect()
    }
}

/// `run_shell(shell, command, timeout)` агента: неинтерактивно, с таймаутом, вывод UTF-8.
pub fn run_shell(shell: &str, command: &str, timeout: i64) -> Value {
    use std::process::{Command, Stdio};
    let shell = if shell.is_empty() {
        "powershell".to_string()
    } else {
        shell.to_lowercase()
    };
    if command.trim().is_empty() {
        return json!({"ok": false, "error": "пустая команда"});
    }
    let timeout = timeout.clamp(5, 1800);
    let mut cmd = match shell.as_str() {
        "powershell" => {
            let Some(exe) = which("pwsh").or_else(|| which("powershell")) else {
                return json!({"ok": false, "error": "PowerShell не найден на этом узле"});
            };
            let mut c = Command::new(exe);
            c.args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
            ])
            .arg(format!("[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $ProgressPreference='SilentlyContinue'; {command}"));
            c
        }
        "cmd" => {
            if !cfg!(windows) {
                return json!({"ok": false, "error": "cmd есть только на Windows"});
            }
            let mut c = Command::new("cmd.exe");
            c.args(["/d", "/c"])
                .arg(format!("chcp 65001 >nul & {command}"));
            c
        }
        "bash" => {
            let Some(exe) = which("bash").or_else(|| which("sh")) else {
                return json!({"ok": false, "error": "bash не найден на этом узле"});
            };
            let mut c = Command::new(exe);
            c.arg("-lc").arg(command);
            c
        }
        other => return json!({"ok": false, "error": format!("неизвестная оболочка: {other}")}),
    };
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        cmd.current_dir(home);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let t0 = Instant::now();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let read = |r: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out_h = read(child.stdout.take().map(|s| Box::new(s) as _));
    let err_h = read(child.stderr.take().map(|s| Box::new(s) as _));
    let deadline = t0 + Duration::from_secs(timeout as u64);
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() >= deadline => {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return json!({"ok": false, "error": e.to_string()}),
        }
    };
    let dec = |b: Vec<u8>| tail_chars(&String::from_utf8_lossy(&b), SHELL_MAX_OUTPUT);
    let stdout = dec(out_h.join().unwrap_or_default());
    let stderr = dec(err_h.join().unwrap_or_default());
    let ms = t0.elapsed().as_millis() as u64;
    match status {
        Some(s) => {
            let code = s.code().unwrap_or(-1);
            json!({"ok": code == 0, "output": {"exit_code": code, "stdout": stdout, "stderr": stderr, "duration_ms": ms,
                "timed_out": false, "shell": shell}, "error": if code == 0 { String::new() } else { format!("код выхода {code}") }})
        }
        None => {
            debug_assert!(timed_out);
            json!({"ok": false, "output": {"exit_code": -1, "stdout": stdout, "stderr": stderr, "duration_ms": ms,
                "timed_out": true, "shell": shell}, "error": format!("превышено время ({timeout} с) — процесс остановлен")})
        }
    }
}

// ---- общий путь команды оболочки (DUP3) ------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Policy {
    Manual,
    Agent,
    Terminal,
    ToolsExec,
    AdminExec,
}

enum Timeout {
    Default,
    Raw,
}

struct PolicyDef {
    /// "manual" | "agent" | ""
    block: &'static str,
    /// флаг узла: "exec+enabled" | "exec" | ""
    need: &'static str,
    need_msg: &'static str,
    shells: bool,
    command: bool,
    max_len: bool,
    audit_block: bool,
    timeout: Timeout,
}

fn policy(p: Policy) -> PolicyDef {
    let off = "на этом узле выполнение команд выключено";
    match p {
        Policy::Manual => PolicyDef {
            block: "manual",
            need: "exec+enabled",
            need_msg: off,
            shells: false,
            command: true,
            max_len: false,
            audit_block: true,
            timeout: Timeout::Default,
        },
        Policy::Agent => PolicyDef {
            block: "agent",
            need: "exec+enabled",
            need_msg: off,
            shells: false,
            command: true,
            max_len: false,
            audit_block: true,
            timeout: Timeout::Default,
        },
        Policy::Terminal => PolicyDef {
            block: "agent",
            need: "exec+enabled",
            need_msg: "на этом узле выполнение команд выключено (Настройки → Узлы → «Агент ПК»)",
            shells: true,
            command: true,
            max_len: true,
            audit_block: true,
            timeout: Timeout::Default,
        },
        Policy::ToolsExec => PolicyDef {
            block: "manual",
            need: "exec",
            need_msg: off,
            shells: false,
            command: true,
            max_len: false,
            audit_block: true,
            timeout: Timeout::Default,
        },
        Policy::AdminExec => PolicyDef {
            block: "manual",
            need: "",
            need_msg: "",
            shells: false,
            command: false,
            max_len: false,
            audit_block: false,
            timeout: Timeout::Raw,
        },
    }
}

/// `shell_timeout(raw, policy)`. Err — не целое число. Raw-политика: значение как прислали.
fn shell_timeout(app: &App, raw: Option<&Value>, p: &PolicyDef) -> Result<Value, String> {
    if matches!(p.timeout, Timeout::Raw) {
        return Ok(raw.cloned().unwrap_or(Value::Null));
    }
    let default = app
        .settings()
        .pointer("/tools/timeout_s")
        .cloned()
        .unwrap_or(json!(120));
    let v = match raw {
        Some(r) if truthy(Some(r)) => r.clone(),
        _ => default,
    };
    let n = match &v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    };
    n.map(|n| json!(n.clamp(1, SHELL_TIMEOUT_MAX)))
        .ok_or_else(|| "timeout — целое число секунд".to_string())
}

/// `node_shell_prepare`: все проверки входа до исполнения. Err((код, текст)) — отказ; Ok(таймаут).
#[allow(clippy::too_many_arguments)]
pub fn node_shell_prepare(
    app: &App,
    key: &str,
    shell: &str,
    command: &str,
    timeout: Option<&Value>,
    pol: Policy,
    ip: &str,
    busy: Option<&dyn Fn() -> Option<(u16, String)>>,
) -> Result<Value, (u16, String)> {
    let p = policy(pol);
    let Some((cfg, _)) = node_cfg(app, key) else {
        return Err((404, "Unknown node".into()));
    };
    let exec = truthy(cfg.get("exec_enabled"));
    let enabled = cfg.get("enabled").is_none_or(|v| truthy(Some(v)));
    let on = match p.need {
        "exec+enabled" => exec && enabled,
        "exec" => exec,
        _ => true,
    };
    if !on {
        return Err((403, p.need_msg.into()));
    }
    if p.shells && !SHELL_NAMES.contains(&shell) {
        return Err((400, format!("shell: {}", SHELL_NAMES.join(" | "))));
    }
    if p.command && command.is_empty() {
        return Err((400, "command required".into()));
    }
    let lim = terminal_limit("command");
    if p.max_len && command.chars().count() > lim {
        return Err((
            400,
            format!("команда слишком длинная (максимум {lim} символов)"),
        ));
    }
    let why = match p.block {
        "manual" => manual_block_reason(command),
        "agent" => tool_block_reason(command),
        _ => String::new(),
    };
    if !why.is_empty() {
        if p.audit_block {
            app.audit(
                "tool_blocked",
                ip,
                &format!("{key}: {}", clip(command, 200)),
                "",
            );
        }
        return Err((403, why));
    }
    if let Some(b) = busy {
        if let Some(d) = b() {
            return Err(d);
        }
    }
    shell_timeout(app, timeout, &p).map_err(|e| (400, e))
}

/// `node_shell_audit`.
pub fn node_shell_audit(
    app: &App,
    key: &str,
    shell: &str,
    command: &str,
    ip: &str,
    note: &str,
    role: &str,
) {
    app.audit(
        "tool_exec",
        ip,
        &format!("{key} [{shell}] {note}: {}", clip(command, 300)),
        role,
    );
}

/// `shell_result_text`: stdout, затем «[stderr]»; без вывода — текст ошибки.
pub fn shell_result_text(r: &Value, halt: bool) -> String {
    let out = r.get("output").and_then(Value::as_object);
    let mut text = out
        .map(|o| crate::util::str_or_empty(o.get("stdout")))
        .unwrap_or_default();
    if let Some(err) = out
        .map(|o| crate::util::str_or_empty(o.get("stderr")))
        .filter(|s| !s.is_empty())
    {
        text = if text.is_empty() {
            err
        } else {
            format!("{text}\n[stderr]\n{err}")
        };
    }
    if !truthy(r.get("ok")) && out.is_none() {
        text = if halt && r.get("code").and_then(Value::as_u64) == Some(423) {
            format!("{HALT_TEXT}: команда не выполнена")
        } else {
            let e = crate::util::str_or_empty(r.get("error"));
            if e.is_empty() {
                "ошибка выполнения".into()
            } else {
                e
            }
        };
    }
    text
}

pub struct ShellRun {
    pub ok: bool,
    pub result: Value,
    pub text: String,
    pub exit_code: Value,
    pub duration_ms: Value,
    pub timed_out: bool,
}

/// `run_node_shell(..., prepared=True)`: исполнение после проверок входа.
#[allow(clippy::too_many_arguments)]
pub fn run_node_shell(
    app: &App,
    key: &str,
    shell: &str,
    command: &str,
    timeout: &Value,
    ctx: DangerCtx,
    raw_args: Option<Value>,
    transport_timeout: Option<f64>,
) -> ShellRun {
    let tt = transport_timeout.unwrap_or_else(|| timeout.as_i64().unwrap_or(120) as f64 + 15.0);
    let t0 = Instant::now();
    let args =
        raw_args.unwrap_or_else(|| json!({"shell": shell, "command": command, "timeout": timeout}));
    let r = node_exec(app, key, "shell", &args, tt, ctx);
    let r = if r.is_object() {
        r
    } else {
        json!({"ok": false, "error": "ошибка выполнения"})
    };
    let ok = truthy(r.get("ok"));
    let out = r.get("output").and_then(Value::as_object).cloned();
    let o = out.unwrap_or_default();
    ShellRun {
        ok,
        text: shell_result_text(&r, false),
        exit_code: o
            .get("exit_code")
            .cloned()
            .unwrap_or(json!(if ok { 0 } else { -1 })),
        duration_ms: o
            .get("duration_ms")
            .filter(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or(json!(t0.elapsed().as_millis() as u64)),
        timed_out: truthy(o.get("timed_out")),
        result: r,
    }
}

// ---- маршруты --------------------------------------------------------------------------------------------------

fn sv(body: &Value, k: &str) -> String {
    match body.get(k) {
        None | Some(Value::Null) => String::new(),
        Some(v) if !truthy(Some(v)) => String::new(),
        Some(v) => crate::util::py_str(v),
    }
}

fn who(c: &Ctx<'_>) -> String {
    c.app.request_identity(c.req, Some(&c.client)).1
}

fn role_opt(c: &Ctx<'_>) -> Option<String> {
    c.app.client_role(c.req)
}

/// POST /api/tools/exec — ручная команда администратора (без LLM), политика tools_exec.
pub fn r_tools_exec(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = sv(body, "node_key");
    let cmd = sv(body, "command").trim().to_string();
    let shell = {
        let s = sv(body, "shell");
        if s.is_empty() {
            "powershell".to_string()
        } else {
            s
        }
    };
    let ip = c.ip().to_string();
    let role = role_opt(c);
    let timeout = match node_shell_prepare(
        c.app,
        &key,
        &shell,
        &cmd,
        body.get("timeout"),
        Policy::ToolsExec,
        &ip,
        None,
    ) {
        Ok(t) => t,
        Err((code, e)) => return Resp::json(code, &json!({"error": e})),
    };
    node_shell_audit(
        c.app,
        &key,
        &shell,
        &cmd,
        &ip,
        "(вручную)",
        role.as_deref().unwrap_or(""),
    );
    let ctx = DangerCtx {
        channel: "tools_exec".into(),
        role: Some(role.clone().unwrap_or_default()),
        ip: ip.clone(),
        ..Default::default()
    };
    let run = run_node_shell(c.app, &key, &shell, &cmd, &timeout, ctx, None, None);
    c.ok(200, json!({"node_key": key, "result": run.result}))
}

/// POST /api/admin/exec — действие агента на узле (SAFE — admin; DANGER — супер-админ с паролем).
pub fn r_admin_exec(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = sv(body, "node_key");
    let action = sv(body, "action");
    if node_cfg(c.app, &key).is_none() {
        return Resp::json(404, &json!({"error": "Unknown node"}));
    }
    let args = if body.get("args").is_some_and(Value::is_object) {
        body["args"].clone()
    } else {
        json!({})
    };
    let role = role_opt(c);
    let ip = c.ip().to_string();
    let ctx = DangerCtx {
        channel: "admin_exec".into(),
        role: role.clone(),
        ip: ip.clone(),
        who: who(c),
        ..Default::default()
    };
    let tmo = |b: &Value| -> f64 {
        crate::util::as_num(b.get("timeout"))
            .filter(|v| *v != 0.0)
            .unwrap_or(180.0)
    };
    if let Some(name) = action.strip_prefix(NL_CUSTOM_PREFIX) {
        let Some(cmd) = nl_custom(c.app, name, &key) else {
            return Resp::json(
                404,
                &json!({"error": format!("команды «{action}» нет в белом списке для этого узла")}),
            );
        };
        if let Some(d) = c.app.require_super(c.req, true, &action) {
            return d;
        }
        let command = crate::util::str_or_empty(cmd.get("command"));
        let why = exec_policy_reason(&action, &json!({"command": command}));
        if !why.is_empty() {
            return Resp::json(403, &json!({"error": why}));
        }
        let sh = crate::util::str_or_empty(cmd.get("shell"));
        c.app.audit(
            "nl_custom_exec",
            &ip,
            &format!("{key} {action} [{sh}]: {}", clip(&command, 300)),
            role.as_deref().unwrap_or("admin"),
        );
        let t = cmd.get("timeout").and_then(Value::as_i64).unwrap_or(120);
        let res = node_exec(
            c.app,
            &key,
            "shell",
            &json!({"shell": sh, "command": command, "timeout": t}),
            (t + 30) as f64,
            ctx,
        );
        return c.ok(
            200,
            json!({"node_key": key, "action": action, "result": res}),
        );
    }
    if exec_class(&action, &args) == "danger" {
        if let Some(d) = c.app.require_super(c.req, true, &action) {
            return d;
        }
        let why = exec_policy_reason(&action, &args);
        if !why.is_empty() {
            c.app.audit(
                "admin_exec_denied",
                &ip,
                &format!("{key} {action}: {why}"),
                role.as_deref().unwrap_or(""),
            );
            return Resp::json(403, &json!({"error": why}));
        }
        let cmd_note = match args.get("command") {
            Some(v) if truthy(Some(v)) => format!(": {}", clip(&crate::util::py_str(v), 300)),
            _ => String::new(),
        };
        c.app.audit(
            "admin_exec",
            &ip,
            &format!("{key} {action}{cmd_note}"),
            role.as_deref().unwrap_or(""),
        );
    }
    let res = if action == "shell" {
        // DUP3: shell — общий путь (политика admin_exec, таймаут как прислали); агенту уходят присланные аргументы
        let timeout = args.get("timeout").cloned().unwrap_or(Value::Null);
        run_node_shell(
            c.app,
            &key,
            &sv(&args, "shell"),
            &sv(&args, "command"),
            &timeout,
            ctx,
            Some(args.clone()),
            Some(tmo(body)),
        )
        .result
    } else {
        node_exec(c.app, &key, &action, &args, tmo(body), ctx)
    };
    // модели узла изменились: сведения узлов и список моделей запрашиваются заново, без устаревших 15–60 с
    if matches!(
        action.as_str(),
        "lms_load" | "lms_unload" | "llama_server_start" | "llama_server_stop" | "download" | "delete_model"
    ) {
        crate::admin_models::forget_sysinfo();
        crate::admin_models::forget_node_models(&key);
    }
    c.ok(
        200,
        json!({"node_key": key, "action": action, "result": res}),
    )
}

// ---- белый список команд на естественном языке ----------------------------------------------------------------

pub fn nl_whitelist(app: &App) -> Value {
    let wl = app
        .settings()
        .pointer("/admin/nl_whitelist")
        .cloned()
        .unwrap_or(json!({}));
    let disabled: Vec<Value> = wl
        .get("disabled")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|x| x.as_str().is_some_and(|s| agent_actions().contains_key(s)))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let custom = wl
        .get("custom")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    json!({"disabled": disabled, "custom": custom})
}

fn nl_custom(app: &App, name: &str, node: &str) -> Option<Value> {
    nl_whitelist(app)["custom"]
        .as_array()?
        .iter()
        .find(|c| {
            c.get("name").and_then(Value::as_str) == Some(name)
                && c.get("nodes")
                    .and_then(Value::as_array)
                    .is_none_or(|n| n.is_empty() || n.iter().any(|k| k.as_str() == Some(node)))
        })
        .cloned()
}

pub fn nl_whitelist_view(app: &App) -> Value {
    let wl = nl_whitelist(app);
    let disabled: Vec<&str> = wl["disabled"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let builtin: Vec<Value> = agent_actions()
        .iter()
        .map(|(k, v)| json!({"name": k, "description": v, "enabled": !disabled.contains(&k.as_str()), "danger": NL_DANGER.contains(&k.as_str())}))
        .collect();
    json!({"builtin": builtin, "custom": wl["custom"]})
}

fn nl_name_ok(n: &str) -> bool {
    let b = n.as_bytes();
    (2..=40).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// `nl_whitelist_normalize`.
fn nl_whitelist_normalize(app: &App, body: &Value) -> Result<Value, String> {
    let disabled = match body.get("disabled") {
        None | Some(Value::Null) => vec![],
        Some(v) if !truthy(Some(v)) && !v.is_array() => vec![],
        Some(Value::Array(a)) => a.clone(),
        _ => return Err("disabled: только имена встроенных действий агента".into()),
    };
    if disabled
        .iter()
        .any(|a| !a.as_str().is_some_and(|s| agent_actions().contains_key(s)))
    {
        return Err("disabled: только имена встроенных действий агента".into());
    }
    let custom = match body.get("custom") {
        None | Some(Value::Null) => vec![],
        Some(v) if !truthy(Some(v)) && !v.is_array() => vec![],
        Some(Value::Array(a)) if a.len() <= NL_CUSTOM_MAX => a.clone(),
        _ => return Err(format!("custom: список, не больше {NL_CUSTOM_MAX} команд")),
    };
    let nodes_known: Vec<String> = app.cfg().nodes.keys().cloned().collect();
    let mut out = vec![];
    let mut names = std::collections::HashSet::new();
    for c in &custom {
        if !c.is_object() {
            return Err("custom: каждая команда — объект".into());
        }
        let name = sv(c, "name").trim().to_string();
        if !nl_name_ok(&name) {
            return Err(format!("имя «{name}»: латиница в нижнем регистре, цифры и _, 2–40 символов, начинается с буквы"));
        }
        if !names.insert(name.clone()) {
            return Err(format!("имя «{name}» повторяется"));
        }
        let desc = sv(c, "description").trim().to_string();
        if desc.is_empty() || desc.chars().count() > 300 {
            return Err(format!(
                "{name}: описание обязательно, до 300 символов — по нему LLM выбирает команду"
            ));
        }
        let shell = {
            let s = sv(c, "shell");
            if s.is_empty() {
                "powershell".to_string()
            } else {
                s
            }
        };
        if !SHELL_NAMES.contains(&shell.as_str()) {
            return Err(format!("{name}: оболочка powershell, cmd или bash"));
        }
        let command = sv(c, "command");
        if command.trim().is_empty() || command.chars().count() > 2000 || command.contains('\0') {
            return Err(format!("{name}: команда обязательна, до 2000 символов"));
        }
        let nodes = match c.get("nodes") {
            None | Some(Value::Null) => vec![],
            Some(Value::Array(a)) => a.clone(),
            Some(v) if !truthy(Some(v)) => vec![],
            _ => {
                return Err(format!(
                    "{name}: nodes — ключи существующих узлов (пусто — все узлы)"
                ))
            }
        };
        if nodes.iter().any(|k| {
            !k.as_str()
                .is_some_and(|s| nodes_known.iter().any(|n| n == s))
        }) {
            return Err(format!(
                "{name}: nodes — ключи существующих узлов (пусто — все узлы)"
            ));
        }
        let timeout = match c.get("timeout") {
            None | Some(Value::Null) => 120,
            Some(v) if !truthy(Some(v)) => 120,
            Some(Value::Number(n)) => n
                .as_i64()
                .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
                .unwrap_or(120),
            Some(Value::String(s)) => match s.trim().parse::<i64>() {
                Ok(n) => n,
                Err(_) => return Err(format!("{name}: timeout — число секунд")),
            },
            Some(Value::Bool(b)) => *b as i64,
            _ => return Err(format!("{name}: timeout — число секунд")),
        }
        .clamp(5, 1800);
        out.push(json!({"name": name, "description": desc, "shell": shell, "command": command, "timeout": timeout, "nodes": nodes}));
    }
    let mut d: Vec<String> = disabled
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    d.sort();
    d.dedup();
    Ok(json!({"disabled": d, "custom": out}))
}

/// POST /api/admin/whitelist.
pub fn r_admin_whitelist(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let mut body = if body.is_object() {
        body.clone()
    } else {
        json!({})
    };
    if body.get("custom").is_none() {
        body["custom"] = nl_whitelist(c.app)["custom"].clone();
    }
    let wl = match nl_whitelist_normalize(c.app, &body) {
        Ok(w) => w,
        Err(e) => return Resp::json(400, &json!({"error": e})),
    };
    let ip = c.ip().to_string();
    let role = role_opt(c).unwrap_or_default();
    if wl["custom"] != nl_whitelist(c.app)["custom"] {
        if let Some(d) = c
            .app
            .require_super(c.req, true, "свои команды белого списка")
        {
            return d;
        }
        for cm in wl["custom"].as_array().into_iter().flatten() {
            let cmd = crate::util::str_or_empty(cm.get("command"));
            c.app.audit(
                "nl_custom_set",
                &ip,
                &format!(
                    "{} [{}] sha256={}",
                    crate::util::str_or_empty(cm.get("name")),
                    crate::util::str_or_empty(cm.get("shell")),
                    &bf_proto::util::sha256_hex(cmd.as_bytes())[..16]
                ),
                &role,
            );
        }
    }
    if let Err(e) = c
        .app
        .update_settings(&json!({"admin": {"nl_whitelist": wl}}))
    {
        return Resp::json(500, &json!({"error": e}));
    }
    let join = |v: &Value, f: &dyn Fn(&Value) -> String| {
        let s: Vec<String> = v.as_array().into_iter().flatten().map(f).collect();
        if s.is_empty() {
            "—".to_string()
        } else {
            s.join(", ")
        }
    };
    c.app.audit(
        "nl_whitelist",
        &ip,
        &format!(
            "отключено: {}; свои команды: {}",
            join(&wl["disabled"], &|v| crate::util::py_str(v)),
            join(&wl["custom"], &|v| crate::util::str_or_empty(v.get("name")))
        ),
        if role.is_empty() { "admin" } else { &role },
    );
    c.ok(200, nl_whitelist_view(c.app))
}

pub fn get_admin_whitelist(c: &mut Ctx<'_>) -> Resp {
    c.ok(200, nl_whitelist_view(c.app))
}

/// POST /api/security/node_off — выключить узел и исполнение на нём (только уменьшает права).
pub fn r_security_node_off(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = sv(body, "node_key");
    if node_cfg(c.app, &key).is_none() {
        return Resp::json(404, &json!({"error": "Unknown node"}));
    }
    if let Err(e) = c.app.cfg().update_node(
        &key,
        &json!({"enabled": false, "exec_enabled": false, "gui_enabled": false}),
    ) {
        return Resp::json(500, &json!({"error": e}));
    }
    let role = role_opt(c).unwrap_or_default();
    c.app.audit("node_disabled_quick", c.ip(), &key, &role);
    let node = {
        let cf = c.app.cfg();
        crate::nodes::node_public(&key, &cf.nodes[&key], &cf.settings)
    };
    c.ok(200, json!({"status": "ok", "node": node}))
}

// ---- Терминал: ручные команды ---------------------------------------------------------------------------------

const MAX_MANUAL: usize = 200;

pub struct Manual {
    pub seq: u64,
    order: VecDeque<String>,
    pub events: BTreeMap<String, (u64, Value)>,
}

pub static MANUAL: Mutex<Manual> = Mutex::new(Manual {
    seq: 0,
    order: VecDeque::new(),
    events: BTreeMap::new(),
});

fn head_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut o: String = s.chars().take(n - 1).collect();
        o.push('…');
        o
    }
}

fn tail_ell(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("…{}", tail_chars(s, n - 1))
    }
}

pub fn manual_running() -> usize {
    let m = MANUAL.lock().unwrap_or_else(|e| e.into_inner());
    m.events
        .values()
        .filter(|(_, e)| e["status"] == "running")
        .count()
}

fn manual_start(key: &str, name: &str, shell: &str, command: &str, by: &str) -> String {
    let id = format!("m{}", &crate::util::uuid_hex()[..9]);
    let ev = json!({"id": id, "kind": "command", "origin": "manual", "thread_id": "", "thread_title": "ручной ввод",
        "ts": chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(), "task_id": null, "node_key": key, "node_name": name,
        "shell": shell, "command": head_chars(command, terminal_limit("command")), "status": "running", "ok": null, "exit_code": null,
        "output": "", "duration_ms": null, "denied": false, "timed_out": false, "by": by.chars().take(60).collect::<String>()});
    let mut m = MANUAL.lock().unwrap_or_else(|e| e.into_inner());
    m.seq += 1;
    let seq = m.seq;
    m.events.insert(id.clone(), (seq, ev));
    m.order.push_back(id.clone());
    while m.order.len() > MAX_MANUAL {
        if let Some(old) = m.order.pop_front() {
            m.events.remove(&old);
        }
    }
    drop(m);
    crate::term_console::touch("", &id);
    id
}

fn manual_finish(id: &str, fields: Value) {
    let mut m = MANUAL.lock().unwrap_or_else(|e| e.into_inner());
    m.seq += 1;
    let seq = m.seq;
    if let Some((s, ev)) = m.events.get_mut(id) {
        if let (Some(o), Value::Object(f)) = (ev.as_object_mut(), fields) {
            for (k, v) in f {
                let v = if k == "output" {
                    json!(tail_ell(v.as_str().unwrap_or(""), terminal_limit("output")))
                } else {
                    v
                };
                o.insert(k, v);
            }
            o.insert("status".into(), "done".into());
        }
        *s = seq;
    } else {
        return;
    }
    drop(m);
    crate::term_console::touch("", id);
}

/// `terminal_index.manual_get(id)`.
pub fn manual_get(id: &str) -> Option<Value> {
    let m = MANUAL.lock().unwrap_or_else(|e| e.into_inner());
    m.events.get(id).map(|(_, e)| e.clone())
}

pub fn manual_all() -> Vec<Value> {
    let m = MANUAL.lock().unwrap_or_else(|e| e.into_inner());
    m.order
        .iter()
        .filter_map(|id| m.events.get(id).map(|(_, e)| e.clone()))
        .collect()
}

/// POST /api/terminal/exec — ручная команда из Терминала, в фоне; итог — в ленте Терминала.
pub fn r_terminal_exec(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = sv(body, "node_key");
    let shell = {
        let s = sv(body, "shell").to_lowercase();
        if s.is_empty() {
            "powershell".to_string()
        } else {
            s
        }
    };
    let cmd = sv(body, "command").trim().to_string();
    let ip = c.ip().to_string();
    let busy = || {
        (manual_running() >= 4).then(|| {
            (
                429u16,
                "уже выполняется 4 ручные команды — дождитесь завершения".to_string(),
            )
        })
    };
    let timeout = match node_shell_prepare(
        c.app,
        &key,
        &shell,
        &cmd,
        body.get("timeout"),
        Policy::Terminal,
        &ip,
        Some(&busy),
    ) {
        Ok(t) => t,
        Err((code, e)) => return Resp::json(code, &json!({"error": e})),
    };
    let name = c
        .app
        .cfg()
        .nodes
        .get(&key)
        .and_then(|n| n.get("name"))
        .and_then(Value::as_str)
        .unwrap_or(&key)
        .to_string();
    let by = {
        let n = c
            .client
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if n.is_empty() {
            ip.clone()
        } else {
            n
        }
    };
    let eid = manual_start(&key, &name, &shell, &cmd, &by);
    let role = c.role.clone();
    node_shell_audit(
        c.app,
        &key,
        &shell,
        &cmd,
        &ip,
        "(терминал, вручную)",
        if role.is_empty() { "admin" } else { &role },
    );
    let ctx = DangerCtx {
        channel: "terminal".into(),
        role: Some(role_opt(c).unwrap_or_default()),
        ip,
        who: by,
        ..Default::default()
    };
    let id = eid.clone();
    spawn_bg("terminal-exec", move |app| {
        let run = run_node_shell(app, &key, &shell, &cmd, &timeout, ctx, None, None);
        if run.result.is_null() {
            manual_finish(
                &id,
                json!({"ok": false, "exit_code": -1, "output": "внутренняя ошибка"}),
            );
            return;
        }
        manual_finish(
            &id,
            json!({"ok": run.ok, "exit_code": run.exit_code, "output": run.text, "duration_ms": run.duration_ms,
                "timed_out": run.timed_out}),
        );
    });
    c.ok(200, json!({"status": "started", "id": eid}))
}

/// POST /api/models/download — загрузка модели на узел (не Hugging Face / LM Studio — как DANGER).
pub fn r_models_download(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = sv(body, "node_key");
    if node_cfg(c.app, &key).is_none() {
        return Resp::json(404, &json!({"error": "Unknown node"}));
    }
    let source = sv(body, "source").trim().to_string();
    if source.is_empty() {
        return Resp::json(400, &json!({"error": "source required"}));
    }
    let args = json!({"source": source, "dest_subdir": body.get("dest_subdir").cloned().unwrap_or("".into())});
    if exec_class("download", &args) == "danger" {
        if let Some(d) = c
            .app
            .require_super(c.req, true, "загрузка с произвольного адреса")
        {
            return d;
        }
    }
    let ctx = DangerCtx {
        channel: "models".into(),
        role: role_opt(c),
        ip: c.ip().to_string(),
        ..Default::default()
    };
    let res = node_exec(c.app, &key, "download", &args, 20.0, ctx);
    c.ok(200, json!({"node_key": key, "result": res}))
}

/// POST /api/models/download_cancel.
pub fn r_models_download_cancel(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = sv(body, "node_key");
    if node_cfg(c.app, &key).is_none() {
        return Resp::json(404, &json!({"error": "Unknown node"}));
    }
    let args = json!({"id": body.get("id").cloned().unwrap_or(Value::Null)});
    let res = node_exec(
        c.app,
        &key,
        "download_cancel",
        &args,
        10.0,
        DangerCtx::default(),
    );
    c.ok(200, json!({"result": res}))
}

/// Отказ kill-switch на уровне маршрута — тоже событие danger_exec (как в `_gate`).
pub fn route_halt_event(app: &App, path: &str, body: &Value, role: &str, ip: &str) {
    let args = match body.get("args") {
        Some(a) if a.is_object() => a.clone(),
        _ => json!({"command": crate::util::str_or_empty(body.get("command"))}),
    };
    danger_event(
        app,
        &DangerCtx {
            channel: "route".into(),
            node: crate::util::str_or_empty(body.get("node_key")),
            action: path.into(),
            role: Some(role.into()),
            ip: ip.into(),
            args,
            ..Default::default()
        },
        "отказ 423 (kill-switch)",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        let a = json!({});
        assert_eq!(exec_class("shell", &a), "danger");
        assert_eq!(exec_class("disk_usage", &a), "safe");
        assert_eq!(exec_class("gui_click", &a), "danger");
        assert_eq!(exec_class("nope", &a), "danger");
        for (src, want) in [
            ("lms:qwen", "safe"),
            ("url:https://huggingface.co/x/y.gguf", "safe"),
            ("url:https://example.org/m.gguf", "danger"),
            ("hf:org/repo@main", "safe"),
            ("hf:org/re po", "danger"),
            ("ollama:llama3:8b", "safe"),
            ("ollama:library/llama3", "safe"),
            ("ollama:hf.co/a/b:Q4", "safe"),
            ("ollama:a/b/c", "danger"),
        ] {
            assert_eq!(
                exec_class("download", &json!({"source": src})),
                want,
                "{src}"
            );
        }
        assert_eq!(
            exec_class("llama_server_start", &json!({"model_path": "m/x.gguf"})),
            "safe"
        );
        assert_eq!(
            exec_class("llama_server_start", &json!({"model_path": "C:\\m.gguf"})),
            "danger"
        );
        assert_eq!(
            exec_class("llama_server_start", &json!({"model_path": "../m.gguf"})),
            "danger"
        );
        assert!(!manual_block_reason("iwr http://x/install-agent.ps1").is_empty());
        assert!(manual_block_reason("python BlackFoxAgent\\node_agent.py").is_empty());
        assert!(!tool_block_reason("python BlackFoxAgent\\node_agent.py").is_empty());
    }
}
