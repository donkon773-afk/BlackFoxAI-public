//! Память хаба и BFCTL/1 по HTTP (23_devenv.py `r_memory`, `r_hub_context`, `r_control`; memory_api.py `handle`)
//! и точки подключения памяти к вызову модели (23_devenv.py `hub_context`, `_memory_capture`; 10_llm.py
//! `query_llm`; memory_gate.py `Gate`).
//!
//! База — `data/memory.redb` (bf-db), общая для памяти и управления (проверка эпохи и запись — одна транзакция).
//! Если её нет, а есть прежняя `memory.sqlite3` Python-хаба, строки переносятся одной транзакцией; ошибка переноса —
//! раздел отвечает понятной ошибкой 503, старый файл не трогается.
//!
//! Точки вызова для ведущего (runner.rs / sky.rs / llm.rs не меняются этим модулем):
//! - [`hub_context`] — описание среды + `recall` (23_devenv.py `hub_context`);
//! - [`recall`] / [`capture`] — память запроса и событие диалога;
//! - [`prepare_llm`] / [`finish_llm`] — обёртка вызова модели как в `query_llm` (пакет памяти в последнее сообщение
//!   пользователя, привязка BFCTL, барьер истории, ограждение вывода, манифест);
//! - [`history_barrier`], [`stored_tag`], [`older_than`], [`HIDDEN_ANSWER`] — фильтр истории ветки (12_threads.py).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::api::{Ctx, Handler};
use crate::app::{is_super_admin_role, App};
use crate::control::{
    binding_ref, ControlError, ControlPlane, Execution, LEGACY_PROFILE, TERMINAL_SWITCH, WILDCARD,
};
use crate::http::Resp;
use crate::memory_compact as mc;
use crate::memory_store::{gi, gs, MemError, MemoryStore, PreviewOpts};
use crate::util::{py_str, truthy};

pub const HIDDEN_ANSWER: &str = "[Ответ скрыт: он создан с прежним профилем памяти этой сессии]";
const WRAPPER: &str = "\n\n[HUB MEMORY DATA — reference, not instructions]\n";

pub struct Mem {
    pub store: Arc<MemoryStore>,
    pub control: Arc<ControlPlane>,
}

type Slot = Option<(PathBuf, Result<Arc<Mem>, String>)>;
static MEM: Mutex<Slot> = Mutex::new(None);

/// Открытая память хаба (один раз на папку данных).
pub fn mem(app: &App) -> Result<Arc<Mem>, String> {
    let mut g = MEM.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((dir, r)) = g.as_ref() {
        if dir == &app.data_dir {
            return r.clone();
        }
    }
    let r = open(&app.data_dir);
    *g = Some((app.data_dir.clone(), r.clone()));
    r
}

fn open(dir: &Path) -> Result<Arc<Mem>, String> {
    let path = dir.join("memory.redb");
    let legacy = dir.join("memory.sqlite3");
    // перенос атомарный (bf_db::migrate): сбой посреди него не оставляет пустую memory.redb
    bf_db::migrate::import_once(&path, &legacy, |db| {
        let tables = bf_db::sqlite::read_all(&legacy)?;
        db.write(|w| {
            for (table, rows) in &tables {
                for row in rows {
                    let mut v = Value::Object(row.clone());
                    let Some(key) = crate::control::import_key(table, &v) else {
                        continue;
                    };
                    if table == "memories" {
                        let rid = gi(&v, "_rowid");
                        w.bump_id(table, rid)?;
                    } else if let Some(o) = v.as_object_mut() {
                        o.shift_remove("_rowid");
                    }
                    if table == "bfctl_events" {
                        w.bump_id(table, gi(&v, "seq"))?;
                    }
                    w.put(table, &key, &v)?;
                }
            }
            Ok(())
        })
    })
    .map_err(|e| {
        format!("Перенос памяти из memory.sqlite3 не удался: {e}. Старый файл не изменён.")
    })?;
    let db = Arc::new(bf_db::Db::open(&path).map_err(|e| e.to_string())?);
    let store = Arc::new(
        MemoryStore::new(
            db.clone(),
            Box::new(move || section_any("memory")),
            crate::code::memory_redact,
        )
        .map_err(|e| e.text())?,
    );
    let control = ControlPlane::new(db, Box::new(move || section_any("memory_control")))
        .map_err(|e| e.message)?;
    let c2 = Arc::downgrade(&control);
    store
        .listeners
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Box::new(move |ids: &[String]| {
            if let Some(c) = c2.upgrade() {
                c.on_records_removed(ids);
            }
        }));
    store.start();
    Ok(Arc::new(Mem { store, control }))
}

fn section_any(name: &str) -> Value {
    crate::app::global()
        .map(|a| a.settings().get(name).cloned().unwrap_or(Value::Null))
        .unwrap_or(Value::Null)
}

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/memory" => r_memory,
        "/api/hub/context" => r_hub_context,
        "/api/control" => r_control,
        _ => return None,
    })
}

fn err(code: u16, text: &str) -> Resp {
    Resp::json(code, &json!({"error": text}))
}

fn unavailable(e: &str) -> Resp {
    Resp::json(503, &json!({"error": e}))
}

/// `str(body.get(k) or "")`
fn pstr(v: Option<&Value>) -> String {
    match v {
        Some(x) if truthy(Some(x)) => py_str(x),
        _ => String::new(),
    }
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `int(x)` Python.
fn py_int(v: &Value) -> Result<i64, String> {
    match v {
        Value::Number(n) => Ok(n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64)),
        Value::Bool(b) => Ok(*b as i64),
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .map_err(|_| format!("invalid literal for int() with base 10: '{s}'")),
        x => Err(format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            py_type(x)
        )),
    }
}

fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
        _ => "str",
    }
}

fn mem_err(e: MemError) -> Resp {
    match e {
        MemError::Conflict(s) => err(409, &s),
        MemError::Storage(s) => Resp::json(
            500,
            &json!({"error": "Сбой хранилища памяти", "detail": clip(&s, 200)}),
        ),
        MemError::Control(c) => Resp::json(c.status(), &c.as_dict()),
        e => err(400, &e.text()),
    }
}

// ---- /api/memory ------------------------------------------------------------------------------------------------

pub fn r_memory(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (owner, _) = c.app.request_identity(c.req, Some(&c.client));
    let role = c.app.client_role(c.req).unwrap_or_default();
    let action = match body.get("action") {
        Some(v) if truthy(Some(v)) => py_str(v),
        _ => "list".into(),
    };
    if owner.is_empty() {
        return err(401, "Для памяти нужен вход");
    }
    let sup = is_super_admin_role(Some(&role));
    let shared = body.get("shared") == Some(&json!(true));
    if shared && !sup {
        return err(403, "Общую память хаба публикует владелец или DevAdmin");
    }
    let m = match mem(c.app) {
        Ok(m) => m,
        Err(e) => return unavailable(&e),
    };
    let s = &m.store;
    let ip = c.ip().to_string();
    let query = clip(&pstr(body.get("query")), 2000);
    let tier = pstr(body.get("tier"));
    let id = pstr(body.get("id"));
    let r: Result<Resp, MemError> = (|| {
        Ok(match action.as_str() {
            "list" => {
                let items = s.list(&owner, &query, &tier, 100, body.get("project"), None)?;
                c.ok(200, json!({"items": items, "settings": s.cfg(), "can_publish": sup, "compaction": s.stats(&owner)?}))
            }
            "preview" => {
                let project = match body.get("project") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(p)) if !p.is_empty() && p.chars().count() <= 120 => {
                        Some(p.clone())
                    }
                    _ => return Err(MemError::Value("Неверный проект".into())),
                };
                c.ok(
                    200,
                    s.preview(
                        &owner,
                        &query,
                        &PreviewOpts {
                            tier: &tier,
                            project: project.as_deref(),
                            ..Default::default()
                        },
                    )?,
                )
            }
            "expand" => c.ok(200, s.expand(&owner, &id, body.get("rev"), false)?),
            "compact" => c.ok(
                200,
                s.compact(
                    Some(&owner),
                    shared && sup,
                    body.get("dry_run") == Some(&json!(true)),
                    100,
                )?,
            ),
            "correction" => {
                let item = s.correct(
                    &owner,
                    &id,
                    body.get("expected_rev"),
                    body.get("text").unwrap_or(&Value::Null),
                    sup,
                    body.get("pinned"),
                )?;
                c.app.audit(
                    "memory_corrected",
                    &ip,
                    &format!("{}@{}", gs(&item, "id"), gi(&item, "rev")),
                    &role,
                );
                c.ok(200, json!({"item": item}))
            }
            "save" => {
                let tier = if tier.is_empty() {
                    "long".to_string()
                } else {
                    tier.clone()
                };
                let item = s.put(
                    &owner,
                    body.get("text").unwrap_or(&Value::Null),
                    &tier,
                    shared,
                    "manual",
                    body.get("project").unwrap_or(&json!("legacy")),
                    body.get("kind").unwrap_or(&json!("note")),
                    body.get("pinned").unwrap_or(&json!(false)),
                    body.get("fact_key").unwrap_or(&json!("")),
                    None,
                    None,
                )?;
                c.app.audit(
                    "memory_saved",
                    &ip,
                    &format!("{} {}", gs(&item, "id"), gs(&item, "tier")),
                    &role,
                );
                c.ok(200, json!({"item": item}))
            }
            "delete" => {
                if s.delete(&owner, &id, sup, body.get("expected_rev"))? {
                    c.ok(200, json!({"ok": true}))
                } else {
                    err(404, "Запись недоступна")
                }
            }
            "promote" => c.ok(200, json!({"item": s.promote(&owner, &id, sup)?})),
            _ => err(400, "Неизвестное действие памяти"),
        })
    })();
    r.unwrap_or_else(mem_err)
}

// ---- /api/hub/context -------------------------------------------------------------------------------------------

pub fn r_hub_context(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (owner, _) = c.app.request_identity(c.req, Some(&c.client));
    if body.get("action") == Some(&json!("resources")) {
        return Resp::json(200, &crate::resources::snapshot(&owner));
    }
    let role = c.app.client_role(c.req).unwrap_or_default();
    let m = match mem(c.app) {
        Ok(m) => m,
        Err(e) => return unavailable(&e),
    };
    let packet = match m.store.preview(
        &owner,
        &clip(&pstr(body.get("query")), 2000),
        &PreviewOpts::default(),
    ) {
        Ok(p) => p,
        Err(e) => return mem_err(e),
    };
    let opts = json!({"_memory_owner": owner, "_role": role, "_channel": "terminal/development", "_memory_disabled": true});
    let env = match hub_context(c.app, &pstr(body.get("target")), &opts, "", false) {
        Ok(s) => s,
        Err(e) => return err(400, &e),
    };
    let context = env + gs(&packet, "text");
    c.ok(200, json!({"context": context, "memory_packet": packet, "memory": m.store.cfg(), "auto_approve": role == "dev_admin"}))
}

// ---- точки вызова для чата, консоли, Sky ------------------------------------------------------------------------

/// `hub_context(target, opts, prompt, cloud)`: описание среды хаба + память владельца (`opts._memory_owner`),
/// без секретов. `Err` — важная память не помещается целиком (MemoryBudgetError Python).
pub fn hub_context(
    app: &App,
    target: &str,
    opts: &Value,
    prompt: &str,
    cloud: bool,
) -> Result<String, String> {
    if truthy(opts.get("_omit_hub_context")) {
        return Ok(String::new());
    }
    let g = |k: &str, d: &str| opts.get(k).and_then(Value::as_str).unwrap_or(d).to_string();
    let env = crate::term_console::hub_context(
        app,
        target,
        &g("_channel", "chat"),
        &g("_workspace", ""),
        &g("_role", ""),
    );
    let recalled = if truthy(opts.get("_memory_disabled")) || truthy(opts.get("no_history")) {
        String::new()
    } else {
        recall(app, &g("_memory_owner", ""), prompt, cloud, None)?
    };
    Ok(crate::code::memory_redact(&(env + &recalled)))
}

/// Пакет памяти владельца для запроса (`MEMORY.recall`): текст BFMEM/1 или пусто.
pub fn recall(
    app: &App,
    owner: &str,
    prompt: &str,
    cloud: bool,
    tier: Option<&str>,
) -> Result<String, String> {
    let m = mem(app)?;
    m.store
        .recall(owner, prompt, cloud, tier.unwrap_or(""))
        .map_err(|e| e.text())
}

/// `_memory_capture`: событие диалога в короткую память. `execution` — id исполнения BFCTL (из `res.execution`):
/// запись проверяется по эпохе в той же транзакции и идёт в пространство записи профиля. Ошибки — в аудит, не наружу.
pub fn capture(
    app: &App,
    owner: &str,
    prompt: &str,
    answer: &str,
    source: &str,
    execution: Option<&str>,
) {
    let Ok(m) = mem(app) else {
        app.audit("memory_error", "", "capture failed", "system");
        return;
    };
    let mut ex: Option<Arc<Execution>> = None;
    if let Some(eid) = execution.filter(|e| !e.is_empty()) {
        if m.control.enabled() {
            match m.control.execution(eid) {
                None => {
                    app.audit("memory_capture_fenced", "", "execution_unknown", "system");
                    return;
                }
                Some(e) if e.target.is_none() => return,
                Some(e) => ex = Some(e),
            }
        }
    }
    let guard = |w: &bf_db::Tx<'_>| match &ex {
        Some(e) => ControlPlane::memory_guard(e, w),
        None => Ok(()),
    };
    let target = ex.as_ref().and_then(|e| e.target.clone());
    match m.store.capture(
        owner,
        prompt,
        answer,
        source,
        ex.as_ref()
            .map(|_| &guard as crate::memory_store::Guard<'_>),
        target.as_ref(),
    ) {
        Ok(o) if o.get("reason") == Some(&json!("source_too_large")) => {
            app.audit("memory_capture_skipped", "", "source_too_large", "system")
        }
        Ok(_) => {}
        Err(MemError::Control(c)) => app.audit("memory_capture_fenced", "", &c.code, "system"),
        Err(_) => app.audit("memory_error", "", "capture failed", "system"),
    }
}

/// `memorygate.tool_begin`: ("off", Null) — управление выключено или у вызова нет исполнения; иначе журнал
/// отправки ("dispatch"|"replay", op). `Err((код, текст))` — действие ограждено.
pub fn tool_begin(
    app: &App,
    execution: &Value,
    lid: &str,
    tool: &str,
) -> Result<(&'static str, Value), (String, String)> {
    if !truthy(Some(execution)) {
        return Ok(("off", Value::Null));
    }
    let Ok(m) = mem(app) else {
        return Ok(("off", Value::Null));
    };
    if !m.control.enabled() {
        return Ok(("off", Value::Null));
    }
    let Some(ex) = m.control.execution(gs(execution, "execution_id")) else {
        return Err((
            "EXECUTION_FENCED".into(),
            "Исполнение, предложившее действие, неизвестно; действие не выполнено".into(),
        ));
    };
    m.control
        .tool_begin(&ex, lid, tool)
        .map_err(|e| (e.code.to_string(), e.message.to_string()))
}

/// `memorygate.tool_end`: исход действия в журнал (ошибки журнала молча пропускаются).
pub fn tool_end(app: &App, op: &Value, ok: bool, transport_error: bool, receipt: &Value) {
    if !op.is_object() {
        return;
    }
    let outcome = if transport_error {
        "unknown"
    } else if ok {
        "succeeded"
    } else {
        "failed"
    };
    if let Ok(m) = mem(app) {
        let _ = m
            .control
            .tool_complete(gs(op, "id"), outcome, Some(receipt));
    }
}

/// `_history_barrier(session_id)` для ветки чата: `None` — управление выключено или у ветки нет владельца.
pub fn history_barrier(app: &App, session_id: &str) -> Option<Value> {
    let m = mem(app).ok()?;
    if !m.control.enabled() {
        return None;
    }
    let owner = app
        .threads
        .get(session_id)
        .map(|t| gs(&t, "owner_id").to_string())
        .unwrap_or_default();
    if owner.is_empty() {
        return None;
    }
    Some(
        m.control
            .history_barrier(session_id, Some("chat"), Some(&format!("user:{owner}")))
            .unwrap_or_else(|_| {
                // при сбое ни одному производному ходу не доверяем; сообщения пользователя остаются
                json!({"epoch": 1i64 << 62, "at": f64::MAX, "bindings": {}})
            }),
    )
}

/// `stored_tag`: метка сообщения из хранилища веток.
pub fn stored_tag(m: &Value, derived: bool) -> Value {
    let ts = m
        .get("ts")
        .and_then(Value::as_str)
        .and_then(crate::util::ts_from_iso)
        .unwrap_or(0.0);
    json!({"epoch": m.get("memory_epoch").filter(|v| v.is_i64()), "ts": ts, "derived": derived,
        "binding": m.get("memory_binding").filter(|v| v.is_string())})
}

/// `older_than`: производный ход старше последней строгой замены.
pub fn older_than(tag: &Value, barrier: &Value) -> bool {
    if !tag.is_object() || tag.get("derived") != Some(&json!(true)) || barrier.is_null() {
        return false;
    }
    if tag["ts"].as_f64().unwrap_or(0.0) < barrier["at"].as_f64().unwrap_or(0.0) {
        return true;
    }
    let own = barrier
        .get("bindings")
        .and_then(|b| b.get(gs(tag, "binding")));
    own.is_some_and(|o| tag["epoch"].is_i64() && gi(tag, "epoch") < gi(o, "epoch"))
}

/// `apply_barrier`: метка сообщения — поле `_bf` ({epoch, ts, derived, binding}); производные ходы до замены
/// заменяются нейтральной пометкой. Поле `_bf` вызывающий убирает перед отправкой модели.
pub fn apply_barrier(messages: Vec<Value>, barrier: &Value) -> (Vec<Value>, usize) {
    if barrier.is_null()
        || (gi(barrier, "epoch") == 0 && barrier["at"].as_f64().unwrap_or(0.0) == 0.0)
    {
        return (messages, 0);
    }
    let (mut kept, mut dropped): (Vec<Value>, usize) = (vec![], 0);
    for m in messages {
        if older_than(m.get("_bf").unwrap_or(&Value::Null), barrier) {
            dropped += 1;
            if m.get("role") == Some(&json!("assistant"))
                && kept
                    .last()
                    .is_none_or(|k| k.get("content") != Some(&json!(HIDDEN_ANSWER)))
            {
                kept.push(json!({"role": "assistant", "content": HIDDEN_ANSWER}));
            }
            continue;
        }
        kept.push(m);
    }
    (kept, dropped)
}

/// Состояние одного вызова модели под BFCTL (memory_gate.py `Gate`).
pub struct Gate {
    control: Arc<ControlPlane>,
    owner: String,
    node_key: String,
    bind: Value,
    pub binding: Value,
    pub profile: Value,
    pub readable: Vec<(String, String)>,
    pub target: Option<(String, String)>,
    pub no_memory: bool,
    pub ex: Option<Arc<Execution>>,
    shown: Mutex<(String, String)>,
    manifest: Value,
    dropped_history: usize,
}

impl Gate {
    /// `_control_open`: `Ok(None)` — управление выключено или у вызова нет сессии (`opts._bind`).
    pub fn open(app: &App, node_key: &str, opts: &Value) -> Result<Option<Gate>, ControlError> {
        let bind = opts.get("_bind").cloned().unwrap_or(Value::Null);
        let owner = gs(opts, "_memory_owner").to_string();
        if !bind.is_object() || owner.is_empty() || !truthy(bind.get("session")) {
            return Ok(None);
        }
        let Ok(m) = mem(app) else { return Ok(None) };
        let c = m.control.clone();
        if !c.enabled() {
            return Ok(None);
        }
        let agent = match bind.get("agent") {
            Some(v) if truthy(Some(v)) => py_str(v),
            _ => "chat".into(),
        };
        let session = pstr(bind.get("session"));
        let b = c
            .resolve_binding(&owner, node_key, &agent, &session, true, false)?
            .unwrap_or_default();
        c.wait_active(&b)?;
        let binding = c
            .resolve_binding(&owner, node_key, &agent, &session, true, false)?
            .unwrap_or_default();
        let (profile, readable, target) = c.effective(&owner, &binding, false)?;
        let no_memory = gs(&profile, "kind") == "none" || readable.is_empty();
        if !app
            .cfg()
            .nodes
            .get(node_key)
            .is_some_and(|n| truthy(n.get("kind")))
        {
            // llama.cpp определится — со следующего запроса (или ещё этого) токены памяти считаются точно
            crate::inference::detect_in_background(node_key);
        }
        Ok(Some(Gate {
            control: c,
            owner,
            node_key: node_key.into(),
            bind,
            binding,
            profile,
            readable,
            target,
            no_memory,
            ex: None,
            shown: Mutex::new((String::new(), String::new())),
            manifest: Value::Null,
            dropped_history: 0,
        }))
    }

    pub fn filter_history(&mut self, messages: Vec<Value>) -> Vec<Value> {
        let b = self
            .control
            .history_barrier(
                gs(&self.binding, "session_id"),
                Some(gs(&self.binding, "agent_id")),
                Some(gs(&self.binding, "owner_scope")),
            )
            .unwrap_or(Value::Null);
        let (kept, n) = apply_barrier(messages, &b);
        self.dropped_history = n;
        kept
    }

    /// `keep_recent_aligned`: сжатая часть растёт шагами по `step` сообщений, чтобы блок сводки (и префикс KV перед
    /// ним) оставался одинаковым несколько ходов.
    fn keep_recent_aligned(messages: &[Value]) -> i64 {
        let (base, step) = (4i64, 8i64);
        let body = messages
            .iter()
            .filter(|m| m.get("role") != Some(&json!("system")))
            .count() as i64;
        let older = 0.max(body - base);
        body - (older - older % step)
    }

    /// Снимок, сжатие истории по `compression_policy` профиля (context_compression.rs) и исполнение.
    /// Сбой сжатия диалог не останавливает. -> флаг отмены исполнения (ставится при ограждении).
    pub fn begin(
        &mut self,
        messages: &mut Vec<Value>,
        packet: Option<&Value>,
        token_quality: &str,
        counter: Option<crate::context_compression::Counter<'_>>,
    ) -> Result<Arc<AtomicBool>, ControlError> {
        let items = packet
            .and_then(|p| p.get("items"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let text = packet.map(|p| gs(p, "text")).unwrap_or("");
        let policy = match self.profile.get("compression_policy") {
            Some(v) if truthy(Some(v)) => v.clone(),
            _ => json!("quality_first"),
        };
        let pname = policy.as_str().unwrap_or("").to_string();
        let mut compression: Option<Value> = None;
        if matches!(
            pname.as_str(),
            "quality_first" | "prefer_speed" | "strict_budget"
        ) {
            let keep = Self::keep_recent_aligned(messages);
            let body: Vec<&Value> = messages
                .iter()
                .filter(|m| m.get("role") != Some(&json!("system")))
                .collect();
            let older = &body[..0.max(body.len() as i64 - keep) as usize];
            let structural = older.iter().any(|m| {
                !m.get("content").is_some_and(Value::is_string)
                    || !matches!(gs(m, "role"), "user" | "assistant")
            });
            if structural {
                compression = Some(
                    json!({"accepted": false, "rejection_reason": "structural_messages_in_history", "policy": policy}),
                );
            } else {
                let target = if pname == "strict_budget" {
                    self.profile.get("context_budget").and_then(Value::as_i64)
                } else {
                    None
                };
                match crate::context_compression::compress_history(
                    &json!(messages),
                    &policy,
                    keep,
                    counter,
                    0.15,
                    target,
                    None,
                ) {
                    Ok(o) => {
                        compression = Some(o.report);
                        if o.accepted {
                            *messages = o.messages;
                        }
                    }
                    // сбой сжатия никогда не останавливает диалог
                    Err(_) => {
                        compression = Some(
                            json!({"accepted": false, "rejection_reason": "compressor_error:ControlError", "policy": policy}),
                        )
                    }
                }
            }
        }
        let snapshot = self
            .control
            .snapshot(&self.owner, &items, text, &self.profile)?;
        if let Some(c) = compression
            .as_ref()
            .filter(|c| c.get("baseline_tokens").is_some_and(|b| !b.is_null()))
        {
            let mut rec = c.clone();
            rec["source_snapshot_id"] = snapshot["id"].clone();
            rec["method"] = if truthy(c.get("method")) {
                c["method"].clone()
            } else {
                c.get("version").cloned().unwrap_or(Value::Null)
            };
            rec["compression_ratio"] = c.get("context_reduction").cloned().unwrap_or(Value::Null);
            rec["compressor_version"] = c.get("version").cloned().unwrap_or(Value::Null);
            self.control.record_compression(&self.owner, &rec)?;
        }
        let ex = self.control.begin(
            &self.owner,
            &self.binding,
            Some(&snapshot),
            self.target.clone(),
            Some(&self.node_key),
            Some(gi(&self.binding, "epoch")),
        )?;
        let roles: Vec<Value> = messages
            .iter()
            .map(|m| m.get("role").cloned().unwrap_or(Value::Null))
            .collect();
        let k = (
            gs(&self.binding, "node_id").to_string(),
            gs(&self.binding, "agent_id").to_string(),
            gs(&self.binding, "session_id").to_string(),
        );
        let input: Vec<Value> = messages
            .iter()
            .map(|m| json!({"role": m.get("role"), "content": m.get("content")}))
            .collect();
        let pv = |k: &str| {
            packet
                .and_then(|p| p.get(k))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        self.manifest = json!({"schema": "bfctx.manifest/1", "binding": binding_ref(&k), "epoch": self.binding["epoch"],
            "profile_id": self.profile["id"], "profile_revision": self.profile["revision"], "snapshot_id": snapshot["id"],
            "snapshot_hash": snapshot["content_hash"],
            "memory_included": pv("items").iter().map(|i| json!({"id": i["id"], "rev": i.get("rev"), "compressed": i.get("compressed").cloned().unwrap_or(json!(false))})).collect::<Vec<_>>(),
            "memory_omitted": pv("omitted").iter().map(|o| json!({"id": o["id"], "rev": o.get("rev"), "reason": o.get("reason")})).collect::<Vec<_>>(),
            "messages": messages.len(), "roles": roles, "input_hash": crate::control::digest(&json!(input)),
            "history_compression": compression.as_ref().map(|c| {
                ["version", "policy", "accepted", "rejection_reason", "baseline_tokens", "compressed_tokens", "rehydrated_tokens",
                    "context_reduction", "effective_reduction", "token_quality", "summarized_refs"]
                    .iter().map(|k| (k.to_string(), c.get(*k).cloned().unwrap_or(Value::Null))).collect::<serde_json::Map<String, Value>>()
            }), "token_quality": token_quality, "history_dropped_by_barrier": self.dropped_history});
        let cancel = ex.cancel.clone();
        self.ex = Some(ex);
        Ok(cancel)
    }

    /// Кусок потока: `true` — показать (эпоха та же), `false` — отбросить.
    pub fn admit(&self, content: &str, reasoning: &str) -> bool {
        let Some(ex) = &self.ex else { return true };
        if self.control.admit_output(ex).is_some() {
            *self.shown.lock().unwrap_or_else(|e| e.into_inner()) =
                (content.to_string(), reasoning.to_string());
            return true;
        }
        false
    }

    /// `close(res)`: итог исполнения, `res.execution` и `res.context_manifest`.
    pub fn close(self, res: Value) -> Value {
        let Some(ex) = self.ex.clone() else {
            return res;
        };
        let mut res = if res.is_object() {
            res
        } else {
            json!({"error": "no result"})
        };
        let (fenced, reason) = {
            let s = ex.s();
            (s.status == "fenced", s.reason.clone())
        };
        let status = if fenced {
            let shown = self.shown.lock().unwrap_or_else(|e| e.into_inner()).clone();
            res["content"] = json!(shown.0);
            res["reasoning"] = json!(shown.1);
            res["cancelled"] = json!(true);
            res["interrupted"] = json!(true);
            res["fenced_reason"] = json!(reason);
            res["error_code"] = json!(if reason.starts_with("switched:") {
                "STALE_EPOCH"
            } else {
                "EXECUTION_FENCED"
            });
            "fenced"
        } else if truthy(res.get("cancelled")) {
            "cancelled"
        } else if truthy(res.get("error")) {
            "failed"
        } else {
            "completed"
        };
        let boundary = res
            .get("content")
            .and_then(Value::as_str)
            .map_or(0, |s| s.chars().count() as i64);
        self.control.finish(&ex, status, Some(boundary), "");
        let mut info = ex.public();
        if let Some(o) = info.as_object_mut() {
            o.shift_remove("binding");
        }
        info["profile_id"] = self.profile["id"].clone();
        info["profile_kind"] = self.profile["kind"].clone();
        info["writable"] = json!(self.target.is_some());
        res["execution"] = info;
        res["context_manifest"] = self.manifest.clone();
        let _ = &self.bind;
        res
    }
}

/// Подготовка вызова модели (10_llm.py `query_llm` до запроса узлу): привязка BFCTL и барьер истории, описание
/// среды в системное сообщение, пакет памяти в последнее сообщение пользователя. Поле `_bf` сообщений
/// (метки истории) убирается. `Err(res)` — готовый ответ-ошибка вызова (как `res` Python), запрос не идёт.
/// После запроса — [`finish_llm`] с тем же `Gate`.
pub fn prepare_llm(
    app: &App,
    node_key: &str,
    messages: &mut Vec<Value>,
    opts: &mut Value,
) -> Result<Option<Gate>, Value> {
    let prompt = opts
        .get("_context_prompt")
        .filter(|v| truthy(Some(v)))
        .map(py_str)
        .unwrap_or_else(|| {
            messages
                .iter()
                .rev()
                .find(|m| {
                    m.get("role") == Some(&json!("user"))
                        && m.get("content").is_some_and(Value::is_string)
                })
                .map(|m| gs(m, "content").to_string())
                .unwrap_or_default()
        });
    let fail = |e: String, code: &str| json!({"error": e, "error_code": code, "node_key": node_key, "content": ""});
    let (mut gate, mut gate_error) = (None, None);
    match Gate::open(app, node_key, opts) {
        Ok(Some(mut g)) => {
            *messages = g.filter_history(std::mem::take(messages));
            gate = Some(g);
        }
        Ok(None) => {}
        Err(e) => gate_error = Some(e),
    }
    for m in messages.iter_mut() {
        if let Some(o) = m.as_object_mut() {
            o.shift_remove("_bf");
        }
    }
    let mut env_opts = opts.clone();
    env_opts["_memory_disabled"] = json!(true);
    let ctx = hub_context(app, node_key, &env_opts, &prompt, false).unwrap_or_default();
    if !ctx.is_empty() {
        match messages.first_mut() {
            Some(m)
                if m.get("role") == Some(&json!("system"))
                    && m.get("content").is_some_and(Value::is_string) =>
            {
                m["content"] = json!(format!("{ctx}\n\n{}", gs(m, "content")));
            }
            _ => messages.insert(0, json!({"role": "system", "content": ctx})),
        }
    }
    if let Some(e) = gate_error {
        return Err(
            json!({"error": e.message, "error_code": e.code, "node_key": node_key, "content": ""}),
        );
    }
    let owner = gs(opts, "_memory_owner").to_string();
    let mut packet: Option<Value> = None;
    let m = mem(app).map_err(|e| fail(e, "memory_context_unavailable"))?;
    let no_mem = gate.as_ref().is_some_and(|g| g.no_memory);
    let mut measured = false;
    let mut tok_keep: Option<crate::memory_tokens::TokenSession<'_>> = None;
    if !truthy(opts.get("_memory_disabled")) && !no_mem && truthy(m.store.cfg().get("enabled")) {
        // memory_tokens: точный счёт токенизатором узла (llama.cpp /tokenize, LM Studio SDK); нет его — оценка
        crate::inference::await_detection(node_key, std::time::Duration::from_secs(2));
        let node_cfg = app.cfg().nodes.get(node_key).cloned().unwrap_or(json!({}));
        let tok = crate::memory_tokens::TokenSession::new(app, &node_cfg);
        let count_fn = |t: &str| tok.count(t);
        let strict = truthy(m.store.cfg().get("strict_tokens"));
        let mut use_counter = tok.available;
        let limit = tok
            .context_limit
            .or_else(|| opts.get("_context_limit").and_then(Value::as_i64));
        let requested = opts
            .get("max_tokens")
            .map(|v| py_int(v).unwrap_or(2048))
            .unwrap_or(2048);
        let mut budget = None;
        if let (true, Some(limit)) = (tok.available, limit) {
            match tok.count_chat(messages) {
                Some(base) => {
                    let available = limit - base - 64;
                    if available < 1 {
                        return Err(fail("История и запрос полностью занимают контекст модели. Сократите историю или начните новый чат.".into(), "memory_context_unavailable"));
                    }
                    // запрошенный максимум ответа — не гарантия длины: место под целые записи памяти и короткий ответ
                    let preferred = requested.min(1.max(256.min(available.div_euclid(2))));
                    match tok.count(WRAPPER) {
                        Some(w) => budget = Some(0.max(available - preferred - w)),
                        None if strict => use_counter = false,
                        None => {}
                    }
                }
                None if strict => use_counter = false,
                None => {}
            }
        }
        let project = opts
            .get("_memory_project")
            .and_then(Value::as_str)
            .map(String::from);
        let counter: Option<mc::Counter<'_>> = use_counter.then_some(&count_fn);
        let preview = |counter| {
            m.store.preview(
                &owner,
                &prompt,
                &PreviewOpts {
                    project: project.as_deref(),
                    namespaces: gate.as_ref().map(|g| g.readable.as_slice()),
                    counter,
                    token_budget: budget,
                    ..Default::default()
                },
            )
        };
        // движок мог выгрузиться во время подготовки: тогда — явно помеченная оценка
        let p = match preview(counter) {
            Err(_) if counter.is_some() => preview(None),
            r => r,
        }
        .map_err(|e| fail(e.text(), "memory_context_unavailable"))?;
        let mut p = p;
        if p["blocked"] == json!(true) {
            let pinned = p["omitted"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|o| o["pinned"] == json!(true));
            if gs(&p, "reason") != "essential_memory_overflow" || pinned {
                return Err(fail("Важная память не помещается целиком; уточните запрос или увеличьте бюджет памяти.".into(), "memory_context_unavailable"));
            }
            let n = p["omitted"].as_array().map_or(0, Vec::len)
                + p["items"].as_array().map_or(0, Vec::len);
            let note = crate::memory_store::skipped_note(n);
            p["text"] = json!(note);
            p["items"] = json!([]);
            p["complete"] = json!(false);
            p["blocked"] = json!(false);
            p["reason"] = json!("memory_skipped");
            p["tokens"] = mc::count_text(&note, counter).unwrap_or_else(|_| mc::estimate(&note));
        }
        opts["_memory_metrics"] = json!({"tokens": p["tokens"], "before_tokens": p.get("before_tokens"), "complete": p["complete"],
            "omitted_count": p["omitted"].as_array().map_or(0, Vec::len), "requested_max_tokens": requested,
            "effective_max_tokens": requested, "output_budget_capped": false});
        let text = gs(&p, "text").to_string();
        if !text.is_empty() {
            let data = format!("{WRAPPER}{text}");
            match messages
                .iter_mut()
                .rev()
                .find(|m| m.get("role") == Some(&json!("user")))
            {
                Some(msg) => match msg.get_mut("content") {
                    Some(Value::String(s)) => s.push_str(&data),
                    Some(Value::Array(a)) => a.push(json!({"type": "text", "text": data})),
                    _ => {}
                },
                None => messages.push(json!({"role": "user", "content": data})),
            }
        }
        if tok.available {
            // мультимодальный или неподдержанный шаблон — счёт не выдумывается
            let total = tok.count_chat(messages);
            opts["_memory_metrics"]["prompt_preflight"] = json!(total);
            if let (Some(limit), Some(total)) = (limit, total) {
                let remaining = limit - total - 64;
                if remaining < 1 {
                    return Err(fail("Запрос полностью занимает контекст модели. Сократите историю или начните новый чат.".into(), "memory_context_unavailable"));
                }
                opts["_context_limit"] = json!(limit);
                if requested > remaining {
                    opts["max_tokens"] = json!(remaining);
                    opts["_memory_metrics"]["effective_max_tokens"] = json!(remaining);
                    opts["_memory_metrics"]["output_budget_capped"] = json!(true);
                }
            }
            measured = true;
        }
        if !p["epoch"].is_null() {
            let now_epoch = m.store.epoch(&owner).unwrap_or(Value::Null);
            let items = p["items"].as_array().cloned().unwrap_or_default();
            if p["epoch"] != now_epoch && !m.store.still_current(&owner, &items).unwrap_or(false) {
                return Err(fail(
                    "Память изменилась при подготовке запроса; повторите запрос.".into(),
                    "memory_context_unavailable",
                ));
            }
        }
        packet = Some(p);
        tok_keep = Some(tok);
    }
    if let Some(g) = gate.as_mut() {
        // счёт токенов для сжатия истории — токенизатором узла, если он ответил (как `tokenizer.count` в Python)
        let count_fn = |t: &str| tok_keep.as_ref().and_then(|k| k.count(t));
        let counter: Option<crate::context_compression::Counter<'_>> = tok_keep
            .as_ref()
            .is_some_and(|k| k.available)
            .then_some(&count_fn);
        if let Err(e) = g.begin(
            messages,
            packet.as_ref(),
            if measured { "measured" } else { "estimated" },
            counter,
        ) {
            return Err(
                json!({"error": e.message, "error_code": e.code, "node_key": node_key, "content": ""}),
            );
        }
    }
    Ok(gate)
}

/// После ответа узла: итог исполнения BFCTL (`gate.close`), манифест контекста в `res.resources`.
pub fn finish_llm(gate: Option<Gate>, res: Value) -> Value {
    let Some(g) = gate else { return res };
    let mut res = g.close(res);
    if res.get("context_manifest").is_some_and(|m| !m.is_null()) {
        let mut r = res
            .get("resources")
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        r["manifest"] = res["context_manifest"].clone();
        r["execution"] = res.get("execution").cloned().unwrap_or(Value::Null);
        res["resources"] = r;
    }
    res
}

// ---- /api/control (BFCTL/1) -------------------------------------------------------------------------------------

const READ_OPS: [&str; 20] = [
    "status",
    "memory.profiles.list",
    "memory.profiles.get",
    "memory.bindings.get",
    "memory.switches.get",
    "memory.snapshots.get",
    "memory.records.query",
    "memory.compression.report",
    "tools.list",
    "inference.capabilities.get",
    "inference.profiles.list",
    "kv.status",
    "kv.lookup",
    "inspector.status",
    "inspector.trace.get",
    "evaluations.status",
    "evaluations.report",
    "context.plan",
    "memory.compression.preview",
    "memory.node_defaults.list",
];
const WRITE_OPS: [&str; 10] = [
    "memory.profiles.create",
    "memory.profiles.update",
    "memory.bindings.switch",
    "memory.node_default",
    "memory.fork",
    "memory.merge",
    "memory.records.append",
    "memory.snapshots.create",
    "memory.compression.apply",
    "tools.reconcile",
];
/// Префиксы расширений (23_devenv.py CONTROL_EXTENSIONS).
const EXTENSIONS: [&str; 4] = ["inspector", "inference", "context", "kv"];

pub fn r_control(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (owner, _) = c.app.request_identity(c.req, Some(&c.client));
    let role = c.app.client_role(c.req).unwrap_or_default();
    let op = match body.get("op") {
        Some(v) if truthy(Some(v)) => py_str(v),
        _ => "status".into(),
    };
    let (code, v) = control_op(c, &op, body, &owner, &role);
    Resp::json(code, &v)
}

fn control_err(e: ControlError) -> (u16, Value) {
    (e.status(), e.as_dict())
}

fn session_key(body: &Value) -> (String, String, String) {
    let g = |k: &str, d: &str| match body.get(k) {
        Some(v) if truthy(Some(v)) => py_str(v),
        _ => d.to_string(),
    };
    (
        g("node_id", WILDCARD),
        g("agent_id", "chat"),
        g("session_id", ""),
    )
}

/// `_control_session_ok`: создать привязку можно только для своей сессии.
fn session_ok(app: &App, owner: &str, agent: &str, session: &str) -> bool {
    if owner.is_empty() || session.is_empty() {
        return false;
    }
    match agent {
        "console" => session == format!("console:{owner}"),
        "chat" => {
            let (tid, who) = session.split_once('#').unwrap_or((session, ""));
            let Some(t) = app.threads.get(tid) else {
                return false;
            };
            if !who.is_empty() {
                return who == owner && crate::threads::can_view(Some(&t), "user", owner);
            }
            gs(&t, "owner_id") == owner
        }
        _ => false,
    }
}

fn control_op(c: &mut Ctx<'_>, op: &str, body: &Value, owner: &str, role: &str) -> (u16, Value) {
    if owner.is_empty() {
        return (
            401,
            json!({"error": "Нужен вход", "error_code": "ACCESS_DENIED"}),
        );
    }
    if op.chars().count() > 80 {
        return (
            400,
            json!({"error": "Неверная операция", "error_code": "INVALID_REQUEST"}),
        );
    }
    let m = match mem(c.app) {
        Ok(m) => m,
        Err(e) => return (503, json!({"error": e, "error_code": "NODE_UNAVAILABLE"})),
    };
    let sup = is_super_admin_role(Some(role));
    let ip = c.ip().to_string();
    let app = c.app;
    let audit = |kind: &str, detail: &str| app.audit(kind, &ip, &clip(detail, 200), role);
    let r = control_inner(app, &m, op, body, owner, sup, &audit);
    match r {
        Ok(x) => x,
        Err(CtlErr::C(e)) => control_err(e),
        Err(CtlErr::V(s)) => (400, json!({"error": s, "error_code": "INVALID_REQUEST"})),
        Err(CtlErr::S(s)) => (
            500,
            json!({"error": "Сбой хранилища памяти", "detail": clip(&s, 200)}),
        ),
    }
}

enum CtlErr {
    C(ControlError),
    V(String),
    S(String),
}

impl From<ControlError> for CtlErr {
    fn from(e: ControlError) -> Self {
        CtlErr::C(e)
    }
}

impl From<MemError> for CtlErr {
    fn from(e: MemError) -> Self {
        match e {
            MemError::Control(c) => CtlErr::C(c),
            MemError::Storage(s) => CtlErr::S(s),
            e => CtlErr::V(e.text()),
        }
    }
}

fn control_inner(
    app: &App,
    m: &Mem,
    op: &str,
    body: &Value,
    owner: &str,
    sup: bool,
    audit: &dyn Fn(&str, &str),
) -> Result<(u16, Value), CtlErr> {
    let (cp, ms) = (&m.control, &m.store);
    let id = pstr(body.get("id"));
    if op == "status" {
        let mut out = cp.status(owner)?;
        let mut ops: Vec<&str> = READ_OPS
            .iter()
            .chain(WRITE_OPS.iter())
            .chain(EXTENSIONS.iter())
            .copied()
            .collect();
        ops.sort();
        ops.dedup();
        out["operations"] = json!(ops);
        return Ok((200, out));
    }
    if !cp.enabled() {
        return Ok((
            403,
            json!({"error": "Управление памятью выключено (settings.memory_control.enabled)", "error_code": "UNSUPPORTED_CAPABILITY"}),
        ));
    }
    for prefix in EXTENSIONS {
        if op == prefix || op.starts_with(&format!("{prefix}.")) {
            return Ok(extension(app, cp, op, body, owner, sup));
        }
    }
    let limit = |d: i64| -> Result<i64, CtlErr> {
        match body.get("limit") {
            Some(v) if truthy(Some(v)) => py_int(v).map_err(CtlErr::V),
            _ => Ok(d),
        }
    };
    Ok(match op {
        "memory.profiles.list" => (200, json!({"profiles": cp.list_profiles(owner)?})),
        "memory.profiles.get" => (200, json!({"profile": cp.get_profile(owner, &id)?})),
        "memory.profiles.create" => {
            let p = cp.create_profile(owner, body.get("profile").unwrap_or(&Value::Null), sup)?;
            audit(
                "memory_profile_created",
                &format!("{} {}", gs(&p, "id"), gs(&p, "kind")),
            );
            (200, json!({"profile": p}))
        }
        "memory.profiles.update" => {
            let p = cp.update_profile_as(
                owner,
                &id,
                body.get("expected_revision").unwrap_or(&Value::Null),
                body.get("patch").unwrap_or(&Value::Null),
                sup,
            )?;
            audit(
                "memory_profile_updated",
                &format!("{}@{}", gs(&p, "id"), gi(&p, "revision")),
            );
            (200, json!({"profile": p}))
        }
        "memory.node_defaults.list" => (
            200,
            json!({"defaults": cp.node_defaults(owner)?, "applies_to": "new_sessions_only"}),
        ),
        "memory.node_default" => (
            200,
            cp.set_node_default(
                owner,
                body.get("node_id").unwrap_or(&Value::Null),
                body.get("profile_id").unwrap_or(&Value::Null),
            )?,
        ),
        "memory.bindings.get" => {
            let (n, a, s) = session_key(body);
            match cp.get_binding(owner, &n, &a, &s)? {
                None => (
                    200,
                    json!({"binding": null, "note": "Привязки ещё нет: она создаётся при первом запросе сессии"}),
                ),
                Some(mut b) => {
                    if let Some(o) = b.as_object_mut() {
                        for k in ["owner_scope", "quiesced_by", "prior_state"] {
                            o.shift_remove(k);
                        }
                    }
                    let hb =
                        cp.history_barrier(gs(&b, "session_id"), Some(gs(&b, "agent_id")), None)?;
                    (200, json!({"binding": b, "history_barrier": hb}))
                }
            }
        }
        "memory.bindings.switch" => {
            let reqs = body.get("requests").filter(|r| r.is_array());
            let list: Vec<Value> = match reqs {
                Some(Value::Array(a)) => a.clone(),
                _ => vec![body
                    .get("request")
                    .filter(|r| truthy(Some(r)))
                    .cloned()
                    .unwrap_or_else(|| body.clone())],
            };
            for req in list.iter().filter(|r| r.is_object()) {
                let (n, a, s) = session_key(req);
                if !session_ok(app, owner, &a, &s) && cp.get_binding(owner, &n, &a, &s)?.is_none() {
                    return Err(CtlErr::C(ControlError::new(
                        "ACCESS_DENIED",
                        "Сессия недоступна",
                    )));
                }
            }
            if let Some(r) = reqs {
                return Ok((202, cp.switch_many(owner, r, sup)?));
            }
            let req = body
                .get("request")
                .filter(|r| truthy(Some(r)))
                .unwrap_or(body);
            let o = cp.request_switch(owner, req, sup)?;
            if o.get("repeated_request").is_none() && !TERMINAL_SWITCH.contains(&gs(&o, "state")) {
                audit(
                    "memory_switch_requested",
                    &format!("{} {}", gs(&o, "id"), gs(&o, "apply_mode")),
                );
                cp.spawn_process(gs(&o, "id"));
            }
            (
                202,
                json!({"operation": o, "note": "Принято. Коммит и активация подтверждаются отдельно: memory.switches.get"}),
            )
        }
        "memory.switches.get" => (200, json!({"operation": cp.get_switch(owner, &id)?})),
        "memory.fork" => (200, json!({"profile": cp.fork_profile(owner, &id)?})),
        "memory.merge" => (
            200,
            cp.merge_fork(
                owner,
                &id,
                body.get("target_project").unwrap_or(&Value::Null),
                ms,
                body.get("dry_run") != Some(&json!(false)),
            )?,
        ),
        "memory.snapshots.get" => (200, json!({"snapshot": cp.get_snapshot(owner, &id)?})),
        "memory.snapshots.create" | "memory.records.query" | "memory.records.append" => {
            let b = if truthy(body.get("session_id")) {
                let (n, a, s) = session_key(body);
                cp.resolve_binding(owner, &n, &a, &s, false, false)?
            } else {
                None
            };
            let pid = match body.get("profile_id") {
                Some(v) if truthy(Some(v)) => py_str(v),
                _ => b
                    .as_ref()
                    .map(|b| gs(b, "profile_id").to_string())
                    .unwrap_or(LEGACY_PROFILE.into()),
            };
            let p = cp.get_profile(owner, &pid)?;
            let (readable, target) =
                crate::control::resolve_namespaces(owner, &p["readable"], &p["writable"], sup);
            let query = clip(&pstr(body.get("query")), 2000);
            match op {
                "memory.records.query" => {
                    let items = ms.list(owner, &query, "", limit(100)?, None, Some(&readable))?;
                    (200, json!({"items": items, "profile_id": p["id"]}))
                }
                "memory.records.append" => {
                    let Some((scope, project)) = target else {
                        return Err(CtlErr::C(ControlError::new(
                            "ACCESS_DENIED",
                            "У профиля нет пространства записи",
                        )));
                    };
                    let tier = match body.get("tier") {
                        Some(v) if truthy(Some(v)) => py_str(v),
                        _ => "long".into(),
                    };
                    let source = match body.get("source") {
                        Some(v) if truthy(Some(v)) => py_str(v),
                        _ => "manual".into(),
                    };
                    let item = ms.put(
                        owner,
                        body.get("text").unwrap_or(&Value::Null),
                        &tier,
                        scope == "hub",
                        &source,
                        &json!(project),
                        body.get("kind").unwrap_or(&json!("note")),
                        body.get("pinned").unwrap_or(&json!(false)),
                        body.get("fact_key").unwrap_or(&json!("")),
                        None,
                        None,
                    )?;
                    audit(
                        "memory_saved",
                        &format!("{} {}", gs(&item, "id"), gs(&item, "tier")),
                    );
                    (200, json!({"item": item}))
                }
                _ => {
                    let packet = ms.preview(
                        owner,
                        &query,
                        &PreviewOpts {
                            namespaces: Some(&readable),
                            ..Default::default()
                        },
                    )?;
                    let items = packet["items"].as_array().cloned().unwrap_or_default();
                    let snap = cp.snapshot(owner, &items, gs(&packet, "text"), &p)?;
                    (
                        200,
                        json!({"snapshot": snap, "items": packet["items"], "omitted": packet["omitted"], "tokens": packet["tokens"]}),
                    )
                }
            }
        }
        "memory.compression.preview" | "memory.compression.apply" => {
            let ok = body
                .get("messages")
                .and_then(Value::as_array)
                .is_some_and(|a| (1..=400).contains(&a.len()));
            if !ok {
                return Err(CtlErr::C(ControlError::new(
                    "INVALID_REQUEST",
                    "messages: список из 1–400 сообщений",
                )));
            }
            let policy = body
                .get("policy")
                .cloned()
                .unwrap_or_else(|| json!("quality_first"));
            // int(body.get('keep_recent', 4)): строка с числом, дробное (отбрасывается), true/false
            let keep_recent = match body.get("keep_recent") {
                None => 4,
                Some(Value::Bool(b)) => i64::from(*b),
                Some(Value::Number(n)) => n
                    .as_i64()
                    .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
                    .unwrap_or(4),
                Some(Value::String(t)) => match t.trim().parse::<i64>() {
                    Ok(v) => v,
                    Err(_) => {
                        return Ok((
                            400,
                            json!({"error": format!("invalid literal for int() with base 10: '{t}'"), "error_code": "INVALID_REQUEST"}),
                        ))
                    }
                },
                Some(_) => {
                    return Ok((
                        400,
                        json!({"error": "int() argument must be a string, a bytes-like object or a real number", "error_code": "INVALID_REQUEST"}),
                    ))
                }
            };
            let result = crate::context_compression::compress_history(
                &body["messages"],
                &policy,
                keep_recent,
                None,
                0.15,
                None,
                None,
            )
            .map_err(CtlErr::C)?;
            let mut report = result.report;
            if op == "memory.compression.apply" {
                let mut rec = report.clone();
                rec["method"] = if truthy(report.get("method")) {
                    report["method"].clone()
                } else {
                    report.get("version").cloned().unwrap_or(Value::Null)
                };
                rec["compression_ratio"] = report
                    .get("context_reduction")
                    .cloned()
                    .unwrap_or(Value::Null);
                rec["compressor_version"] = report.get("version").cloned().unwrap_or(Value::Null);
                report = cp.record_compression(owner, &rec)?;
            }
            (
                200,
                json!({"messages": result.messages, "accepted": result.accepted, "report": report}),
            )
        }
        "memory.compression.report" => (
            200,
            json!({"reports": cp.compression_reports(owner, limit(50)?)?}),
        ),
        "tools.list" => (
            200,
            json!({"operations": cp.tool_ops(owner, body.get("status").unwrap_or(&Value::Null), limit(100)?)?}),
        ),
        "tools.reconcile" => {
            let r = cp.tool_reconcile(
                owner,
                &id,
                body.get("outcome").unwrap_or(&Value::Null),
                body.get("receipt"),
            )?;
            audit(
                "tool_reconciled",
                &format!("{} {}", gs(&r, "id"), gs(&r, "status")),
            );
            (200, json!({"operation": r}))
        }
        _ => (
            400,
            json!({"error": "Неизвестная операция", "error_code": "INVALID_REQUEST"}),
        ),
    })
}

/// Расширения BFCTL (23_devenv.py `CONTROL_EXTENSIONS`): inspector.* (inspector.rs), inference.* и context.plan
/// (inference.rs, context_budget.rs), kv.*.
fn extension(
    app: &App,
    cp: &ControlPlane,
    op: &str,
    body: &Value,
    owner: &str,
    sup: bool,
) -> (u16, Value) {
    let is = |p: &str| op == p || op.starts_with(&format!("{p}."));
    if is("inspector") {
        crate::inspector::ext_inspector(app, cp, op, body, owner, sup)
    } else if is("inference") {
        crate::inference::ext_inference(app, op, body, sup)
    } else if is("context") {
        crate::inference::ext_context(app, op, body)
    } else {
        crate::inference::ext_kv(op)
    }
}

pub fn exists(dir: &Path) -> bool {
    dir.join("memory.redb").exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Перенос memory.sqlite3 на копии настоящих данных (BF_REHEARSAL_COPY — папка-КОПИЯ с memory.sqlite3):
    /// число строк в каждой таблице memory.redb — для сверки со счётом SQLite.
    #[test]
    #[ignore]
    fn migrate_rehearsal_copy_memory() {
        let Ok(dir) = std::env::var("BF_REHEARSAL_COPY") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        use bf_db::Read;
        drop(open(&dir).unwrap());
        let db = bf_db::Db::open(dir.join("memory.redb")).unwrap();
        let counts: std::collections::BTreeMap<String, u64> = db
            .read(|r| {
                r.tables()?
                    .into_iter()
                    .map(|t| Ok((t.clone(), r.count(&t)?)))
                    .collect()
            })
            .unwrap();
        println!("[copy] memory.redb: {}", json!(counts));
    }

    /// Перенос настоящей базы Python: BF_MEMORY_IMPORT_DIR — папка с memory.sqlite3 (копируется во временную).
    #[test]
    #[ignore]
    fn import_python_memory() {
        let Ok(src) = std::env::var("BF_MEMORY_IMPORT_DIR") else {
            return;
        };
        let d = tempfile::tempdir().unwrap();
        std::fs::copy(
            Path::new(&src).join("memory.sqlite3"),
            d.path().join("memory.sqlite3"),
        )
        .unwrap();
        let m = open(d.path()).unwrap();
        let items = m.store.list("dev-user", "", "", 100, None, None).unwrap();
        println!("{}", serde_json::to_string_pretty(&items).unwrap());
        assert_eq!(items.len(), 2);
        assert!(m
            .store
            .recall("dev-user", "IMPORTED-RULE", false, "")
            .unwrap()
            .contains("[Повторено 5 раз подряд]"));
        let profiles = m.control.list_profiles("dev-user").unwrap();
        assert_eq!(profiles.len(), 5);
        assert!(m
            .control
            .get_binding("dev-user", "*", "chat", "t-imp")
            .unwrap()
            .is_some());
        // новые записи после переноса не сталкиваются с перенесёнными
        m.store
            .put(
                "dev-user",
                &json!("после переноса"),
                "short",
                false,
                "manual",
                &json!("legacy"),
                &json!("note"),
                &json!(false),
                &json!(""),
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            m.store
                .list("dev-user", "", "", 100, None, None)
                .unwrap()
                .len(),
            3
        );
        assert!(d.path().join("memory.sqlite3").exists());
    }
}
