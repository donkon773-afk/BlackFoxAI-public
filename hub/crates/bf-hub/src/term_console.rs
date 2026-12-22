//! Вкладка «Терминал»: лента рассуждений и команд (terminal_feed.py, hub_parts/22_terminal.py `terminal_snapshot`)
//! и консоль заданий к узлам (console_jobs.py, `r_console_ask`, `r_console_cancel`, `console_jobs_view`).
//!
//! Облачные цели консоли (Sky, Jev) идут через раздел Sky целиком (`_console_run_sky`: вычистка секретов, лимиты,
//! журнал обращений). События сессий «Код» в ленте не показываются.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use serde_json::{json, Map, Value};

use crate::api::Ctx;
use crate::app::{is_super_admin_role, App};
use crate::http::Resp;
use crate::util::{now, truthy};

pub fn defaults() -> &'static Value {
    static V: OnceLock<Value> = OnceLock::new();
    V.get_or_init(|| {
        let v: Value = serde_json::from_str(include_str!("../../../defaults/admin_models.json"))
            .expect("defaults/admin_models.json");
        v["value"].clone()
    })
}

pub fn local_iso() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub fn head(text: &str, n: usize) -> String {
    if text.chars().count() <= n {
        text.to_string()
    } else {
        let mut o: String = text.chars().take(n.saturating_sub(1)).collect();
        o.push('…');
        o
    }
}

pub fn tail(text: &str, n: usize) -> String {
    let c = text.chars().count();
    if c <= n {
        text.to_string()
    } else {
        let mut o = String::from("…");
        o.extend(text.chars().skip(c - (n - 1)));
        o
    }
}

/// `str(x or "")` для значения JSON.
fn text_of(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(v) if !truthy(Some(v)) => String::new(),
        Some(v) => crate::util::py_str(v),
    }
}

fn limit(k: &str) -> usize {
    crate::exec::agent_terminal_limit(k)
}

// ---- индекс изменений ленты (FeedIndex) ------------------------------------------------------------------------

const MAX_KEYS: usize = 3000;

#[derive(Default)]
struct FeedIndex {
    seq: u64,
    keys: HashMap<(String, String), u64>,
    order: BTreeMap<u64, (String, String)>,
}

fn index() -> &'static Mutex<FeedIndex> {
    static I: OnceLock<Mutex<FeedIndex>> = OnceLock::new();
    I.get_or_init(Default::default)
}

/// `terminal_index.touch(thread_id, msg_id)`: сообщение чата (или ручная команда, thread_id "") изменилось.
pub fn touch(thread_id: &str, msg_id: &str) {
    let mut g = index().lock().unwrap_or_else(|e| e.into_inner());
    g.seq += 1;
    let seq = g.seq;
    let key = (thread_id.to_string(), msg_id.to_string());
    if let Some(old) = g.keys.insert(key.clone(), seq) {
        g.order.remove(&old);
    }
    g.order.insert(seq, key);
    while g.keys.len() > MAX_KEYS {
        let Some((&s, _)) = g.order.iter().next() else {
            break;
        };
        if let Some(k) = g.order.remove(&s) {
            g.keys.remove(&k);
        }
    }
}

fn current() -> u64 {
    index().lock().unwrap_or_else(|e| e.into_inner()).seq
}

fn since(after: i64, limit: usize) -> Vec<(u64, String, String)> {
    let g = index().lock().unwrap_or_else(|e| e.into_inner());
    let from = if after < 0 { 0 } else { after as u64 + 1 };
    g.order
        .range(from..)
        .take(limit.max(1))
        .map(|(s, (t, m))| (*s, t.clone(), m.clone()))
        .collect()
}

/// «Ветка» событий сессий разработки в индексе ленты: `code:<session_id>` (termfeed.CODE_PREFIX).
pub const CODE_PREFIX: &str = "code:";
/// событий каждой сессии кода при первом открытии терминала
const MAX_TERMINAL_CODE_BACKFILL: usize = 40;

/// `termfeed.event_from_code(session, ev)`: событие журнала сессии кода -> событие ленты. `session` — Session.public().
pub fn event_from_code(session: &Value, ev: Option<&Value>) -> Option<Value> {
    let ev = ev?;
    let kind = ev.get("kind").and_then(Value::as_str)?;
    if !matches!(kind, "think" | "tool" | "final" | "error") {
        return None;
    }
    let sid = crate::util::str_or_empty(session.get("id"));
    let eid = ev.get("id").cloned().unwrap_or(Value::Null);
    let eid_s = crate::util::py_str(&eid);
    let g = |k: &str| ev.get(k).cloned().unwrap_or(Value::Null);
    let mut out = json!({
        "id": format!("c-{sid}-{eid_s}"), "event_id": eid, "code_session": sid,
        "thread_id": format!("{CODE_PREFIX}{sid}"),
        "thread_title": head(&format!("код: {}", text_of(session.get("title"))), 60),
        "ts": g("ts"), "task_id": null, "node_key": "",
        "node_name": head(&{ let o = text_of(ev.get("origin")); if o.is_empty() { "агент".to_string() } else { o } }, 60),
        "status": ev.get("status").cloned().unwrap_or(json!("done")), "origin": "code",
    });
    let o = out.as_object_mut()?;
    let mut put = |k: &str, v: Value| {
        o.insert(k.into(), v);
    };
    if kind == "think" {
        put("kind", json!("think"));
        put(
            "reasoning",
            json!(tail(&text_of(ev.get("reasoning")), limit("reasoning"))),
        );
        put(
            "content",
            json!(head(&text_of(ev.get("content")), limit("content"))),
        );
        put("error", json!(""));
    } else if kind == "final" || kind == "error" {
        let text = text_of(ev.get("text"));
        put("kind", json!("think"));
        put("reasoning", json!(""));
        put("content", json!(head(&text, limit("content"))));
        put(
            "error",
            json!(if kind == "error" {
                head(&text, 300)
            } else {
                String::new()
            }),
        );
    } else if ev.get("name").and_then(Value::as_str) == Some("run_command") {
        // команда целиком: срез спрятал бы хвост от подтверждающего
        let result = text_of(ev.get("result"));
        let lines = match ev.get("lines") {
            Some(v) if truthy(Some(v)) => v.clone(),
            _ => json!(0),
        };
        put("kind", json!("command"));
        put("shell", json!(""));
        put("command", json!(text_of(ev.get("command"))));
        put("lines", lines);
        put("ok", g("ok"));
        put("exit_code", Value::Null);
        put("output", json!(tail(&result, limit("output"))));
        put("duration_ms", Value::Null);
        put(
            "denied",
            json!(
                ev.get("ok") == Some(&json!(false))
                    && crate::util::py_str(&g("result")).contains("отклон")
            ),
        );
        put("timed_out", json!(false));
        put("approval", json!(truthy(ev.get("approval"))));
    } else {
        put("kind", json!("code"));
        put("action", g("name"));
        put("summary", json!(head(&text_of(ev.get("summary")), 300)));
        put("ok", g("ok"));
        put(
            "output",
            json!(head(&text_of(ev.get("result")), limit("gui"))),
        );
    }
    Some(out)
}

/// События сессий кода для первого открытия терминала (ветки Студии — только супер-админу, как в r_code).
fn code_backfill(app: &crate::app::App, sup: bool) -> Vec<Value> {
    let mut out = vec![];
    let mgr = crate::code_mgr::manager(app);
    for s in mgr.all_sessions() {
        if truthy(s.rec.get("studio")) && !sup {
            continue;
        }
        let public = s.public(&mgr.workspace_name(s.r("ws_id")));
        let (evs, _) = s.events_after(0, 100_000);
        let start = evs.len().saturating_sub(MAX_TERMINAL_CODE_BACKFILL);
        out.extend(
            evs[start..]
                .iter()
                .filter_map(|e| event_from_code(&public, Some(e))),
        );
    }
    out
}

/// Событие сессии кода по записи индекса `code:<sid>`.
fn code_event(app: &crate::app::App, sid: &str, eid: &str, sup: bool) -> Option<Value> {
    let mgr = crate::code_mgr::manager(app);
    let s = mgr.get(sid)?;
    if !sup && truthy(s.rec.get("studio")) {
        return None;
    }
    let public = s.public(&mgr.workspace_name(s.r("ws_id")));
    event_from_code(&public, s.event(eid).as_ref())
}

/// `termfeed.event_from_message(thread, msg)`.
pub fn event_from_message(t: &Value, m: &Value) -> Option<Value> {
    let role = m.get("role").and_then(Value::as_str).unwrap_or("");
    if !matches!(role, "tool" | "assistant") || !truthy(m.get("id")) {
        return None;
    }
    let g = |k: &str| m.get(k).cloned().unwrap_or(Value::Null);
    let mut ev = json!({"id": g("id"), "thread_id": t.get("id").cloned().unwrap_or(Value::Null),
        "thread_title": head(&text_of(t.get("title")), 60), "ts": g("ts"), "task_id": g("task_id"),
        "node_key": m.get("node_key").cloned().unwrap_or(json!("")), "node_name": m.get("node_name").cloned().unwrap_or(json!("")),
        "status": m.get("status").cloned().unwrap_or(json!("done")), "origin": "llm"});
    let o = ev.as_object_mut()?;
    if role == "tool" {
        if truthy(m.get("gui_action")) {
            o.insert("kind".into(), json!("gui"));
            o.insert("action".into(), g("gui_action"));
            o.insert(
                "summary".into(),
                json!(head(&text_of(m.get("gui_summary")), 300)),
            );
            o.insert("ok".into(), g("ok"));
            o.insert("denied".into(), json!(truthy(m.get("denied"))));
            o.insert(
                "output".into(),
                json!(head(&text_of(m.get("output")), limit("gui"))),
            );
        } else {
            o.insert("kind".into(), json!("command"));
            o.insert("shell".into(), m.get("shell").cloned().unwrap_or(json!("")));
            o.insert(
                "command".into(),
                json!(head(&text_of(m.get("command")), limit("command"))),
            );
            o.insert("ok".into(), g("ok"));
            o.insert("exit_code".into(), g("exit_code"));
            o.insert(
                "output".into(),
                json!(tail(&text_of(m.get("output")), limit("output"))),
            );
            o.insert("duration_ms".into(), g("duration_ms"));
            o.insert("denied".into(), json!(truthy(m.get("denied"))));
            o.insert("timed_out".into(), json!(truthy(m.get("timed_out"))));
        }
        return Some(ev);
    }
    let reasoning = text_of(m.get("reasoning"));
    let content = text_of(m.get("content"));
    if reasoning.is_empty()
        && content.is_empty()
        && !truthy(m.get("error"))
        && m.get("status").and_then(Value::as_str) != Some("streaming")
    {
        return None;
    }
    o.insert("kind".into(), json!("think"));
    o.insert(
        "reasoning".into(),
        json!(tail(&reasoning, limit("reasoning"))),
    );
    o.insert("content".into(), json!(head(&content, limit("content"))));
    o.insert("error".into(), json!(head(&text_of(m.get("error")), 300)));
    Some(ev)
}

/// `int(s)` Python для параметра запроса: пробелы по краям, знак, подчёркивания между цифрами.
pub fn py_int(s: &str) -> Option<i64> {
    let t = s.trim();
    let (neg, digits) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.chars().all(|c| c.is_ascii_digit() || c == '_')
    {
        return None;
    }
    let v: i64 = digits.replace('_', "").parse().ok()?;
    Some(if neg { -v } else { v })
}

/// GET /api/terminal?after=<курсор>&limit=N.
pub fn get_terminal(c: &mut Ctx<'_>) -> Resp {
    let raw_limit = c.req.q1("limit");
    let raw_after = c.req.q1("after");
    let lim = if raw_limit.is_empty() {
        Some(150)
    } else {
        py_int(&raw_limit).map(|v| if v == 0 { 150 } else { v })
    };
    let after = if raw_after.is_empty() {
        Ok(None)
    } else {
        py_int(&raw_after).map(Some).ok_or(())
    };
    let (Some(lim), Ok(after)) = (lim, after) else {
        return c.ok(200, json!({"error": "after и limit — целые числа"}));
    };
    let lim = lim.clamp(1, 300) as usize;
    let (user_id, _) = c.app.request_identity(c.req, Some(&c.client));
    let role = c.role.clone();
    let now_seq = current();
    let mut events: Vec<Value> = vec![];
    let cursor;
    match after {
        None => {
            let mut cands = vec![];
            let mut seen = vec![];
            {
                let g = c.app.threads.lock();
                for tid in g.order.iter().take(40) {
                    let Some(t) = g.threads.get(tid) else {
                        continue;
                    };
                    if !crate::threads::can_view(Some(t), &role, &user_id) {
                        continue;
                    }
                    let msgs = t
                        .get("messages")
                        .and_then(Value::as_array)
                        .map(|a| a.as_slice())
                        .unwrap_or(&[]);
                    let start = msgs.len().saturating_sub(60);
                    let found: Vec<Value> = msgs[start..]
                        .iter()
                        .filter_map(|m| event_from_message(t, m))
                        .collect();
                    if !found.is_empty() {
                        cands.extend(found);
                        seen.push(t.clone());
                    }
                }
            }
            for t in &seen {
                crate::chats::note_supervision(c, t, &user_id);
            }
            cands.extend(crate::exec::manual_all());
            cands.extend(code_backfill(
                c.app,
                crate::app::is_super_admin_role(Some(&role)),
            ));
            cands.sort_by(|a, b| {
                let ka = a.get("ts").and_then(Value::as_str).unwrap_or("");
                let kb = b.get("ts").and_then(Value::as_str).unwrap_or("");
                ka.cmp(kb)
            });
            let skip = cands.len().saturating_sub(lim);
            events = cands.into_iter().skip(skip).collect();
            cursor = now_seq as i64;
        }
        Some(after) => {
            let rows = since(after, lim);
            for (_, tid, mid) in &rows {
                if tid.is_empty() {
                    if let Some(ev) = crate::exec::manual_get(mid) {
                        events.push(ev);
                    }
                    continue;
                }
                if let Some(sid) = tid.strip_prefix(CODE_PREFIX) {
                    let sup = crate::app::is_super_admin_role(Some(&role));
                    if let Some(ev) = code_event(c.app, sid, mid, sup) {
                        events.push(ev);
                    }
                    continue;
                }
                let Some(t) = c.app.threads.get(tid) else {
                    continue;
                };
                if !crate::threads::can_view(Some(&t), &role, &user_id) {
                    continue;
                }
                let ev = t
                    .get("messages")
                    .and_then(Value::as_array)
                    .and_then(|a| {
                        a.iter()
                            .rev()
                            .find(|m| m.get("id").and_then(Value::as_str) == Some(mid))
                    })
                    .and_then(|m| event_from_message(&t, m));
                if let Some(ev) = ev {
                    crate::chats::note_supervision(c, &t, &user_id);
                    events.push(ev);
                }
            }
            cursor = match rows.last() {
                Some(r) => r.0 as i64,
                None => after.max(now_seq as i64),
            };
        }
    }
    let nodes: Vec<Value> = c
        .app
        .cfg()
        .nodes
        .iter()
        .filter(|(_, n)| {
            truthy(n.get("exec_enabled")) && n.get("enabled").is_none_or(|v| truthy(Some(v)))
        })
        .map(|(k, n)| json!({"key": k, "name": n.get("name").cloned().unwrap_or(json!(k))}))
        .collect();
    c.ok(
        200,
        json!({"events": events, "cursor": cursor, "nodes": nodes, "now": crate::util::now_iso()}),
    )
}

// ---- консоль: хранилище заданий (console_jobs.JobStore) -----------------------------------------------------------

pub const MAX_JOBS: usize = 200;
pub const TTL_S: f64 = 2.0 * 3600.0;
pub const MAX_RUNNING: usize = 24;
pub const MAX_RUN_S: f64 = 3600.0;
const PUBLIC: [&str; 21] = [
    "id",
    "group",
    "target",
    "side",
    "name",
    "avatar",
    "color",
    "status",
    "content",
    "reasoning",
    "error",
    "model",
    "latency_ms",
    "first_token_ms",
    "tokens_in",
    "tokens_out",
    "created",
    "finished",
    "by",
    "note",
    "truncated",
];

struct Job {
    rec: Map<String, Value>,
    owner: String,
    ts: f64,
    mono: Instant,
}

impl Job {
    fn public(&self) -> Value {
        let mut m = Map::new();
        for k in PUBLIC {
            m.insert(k.into(), self.rec.get(k).cloned().unwrap_or(Value::Null));
        }
        Value::Object(m)
    }
    fn status(&self) -> &str {
        self.rec.get("status").and_then(Value::as_str).unwrap_or("")
    }
    fn elapsed_ms(&self) -> i64 {
        self.mono.elapsed().as_millis() as i64
    }
}

#[derive(Default)]
struct JobStore {
    order: VecDeque<String>,
    jobs: HashMap<String, Job>,
    events: HashMap<String, Arc<AtomicBool>>,
}

fn store() -> &'static Mutex<JobStore> {
    static S: OnceLock<Mutex<JobStore>> = OnceLock::new();
    S.get_or_init(Default::default)
}

fn lock_store() -> std::sync::MutexGuard<'static, JobStore> {
    store().lock().unwrap_or_else(|e| e.into_inner())
}

impl JobStore {
    fn running(&self) -> usize {
        self.jobs
            .values()
            .filter(|j| j.status() == "running")
            .count()
    }

    fn prune(&mut self, t: f64) {
        let ids: Vec<String> = self.order.iter().cloned().collect();
        for jid in &ids {
            let Some(j) = self.jobs.get_mut(jid) else {
                continue;
            };
            if j.status() == "running" && t - j.ts > MAX_RUN_S {
                if let Some(ev) = self.events.remove(jid) {
                    ev.store(true, Ordering::Relaxed);
                }
                let err = j.rec.get("error").and_then(Value::as_str).unwrap_or("");
                let err = if err.is_empty() {
                    format!(
                        "задание не завершилось за {} мин — снято",
                        (MAX_RUN_S / 60.0) as i64
                    )
                } else {
                    err.to_string()
                };
                let lat = j.elapsed_ms();
                j.rec.insert("status".into(), json!("error"));
                j.rec.insert("finished".into(), json!(local_iso()));
                j.rec.insert("error".into(), json!(err));
                j.rec.insert("latency_ms".into(), json!(lat));
                j.ts = t;
            }
        }
        let old: Vec<String> = self
            .order
            .iter()
            .filter(|id| {
                self.jobs
                    .get(*id)
                    .is_some_and(|j| j.status() != "running" && t - j.ts > TTL_S)
            })
            .cloned()
            .collect();
        for id in old {
            self.remove(&id);
        }
        if self.jobs.len() > MAX_JOBS {
            let extra = self.jobs.len() - MAX_JOBS;
            let drop: Vec<String> = self
                .order
                .iter()
                .filter(|id| self.jobs.get(*id).is_some_and(|j| j.status() != "running"))
                .take(extra)
                .cloned()
                .collect();
            for id in drop {
                self.remove(&id);
            }
        }
    }

    fn remove(&mut self, id: &str) {
        self.jobs.remove(id);
        self.order.retain(|x| x != id);
    }
}

pub struct Spec {
    pub target: String,
    pub side: &'static str,
    pub kind: &'static str,
    pub key: String,
    pub name: String,
    pub avatar: String,
    pub color: String,
    pub model: String,
}

fn create(specs: &[Spec], owner: &str, by: &str, group: &str) -> Result<Vec<Value>, String> {
    let group = if group.is_empty() {
        format!("g{}", crate::util::token_hex(4))
    } else {
        group.to_string()
    };
    let t = now();
    let mut s = lock_store();
    s.prune(t);
    let running = s.running();
    if running + specs.len() > MAX_RUNNING {
        return Err(format!("уже выполняется {running} заданий (не больше {MAX_RUNNING} одновременно) — дождитесь их или остановите"));
    }
    let mut out = vec![];
    for sp in specs {
        let jid = format!("j{}", crate::util::token_hex(6));
        let name = if sp.name.is_empty() {
            &sp.target
        } else {
            &sp.name
        };
        let rec = json!({"id": jid, "group": group, "target": sp.target, "side": sp.side, "name": head(name, 60),
            "avatar": head(&sp.avatar, 8), "color": head(&sp.color, 16), "status": "running", "content": "", "reasoning": "",
            "error": "", "model": head(&sp.model, 120), "latency_ms": null, "first_token_ms": null, "tokens_in": null,
            "tokens_out": null, "created": local_iso(), "finished": "", "by": head(by, 60), "note": "", "truncated": false});
        let job = Job {
            rec: rec.as_object().cloned().unwrap_or_default(),
            owner: owner.to_string(),
            ts: t,
            mono: Instant::now(),
        };
        out.push(job.public());
        s.jobs.insert(jid.clone(), job);
        s.order.push_back(jid.clone());
        s.events.insert(jid, Arc::new(AtomicBool::new(false)));
    }
    s.prune(t);
    Ok(out)
}

fn event(jid: &str) -> Option<Arc<AtomicBool>> {
    lock_store().events.get(jid).cloned()
}

fn progress(jid: &str, content: &str, reasoning: &str) -> bool {
    let mut s = lock_store();
    let Some(j) = s.jobs.get_mut(jid) else {
        return false;
    };
    if j.status() != "running" {
        return false;
    }
    j.rec.insert("content".into(), json!(head(content, 60000)));
    j.rec
        .insert("reasoning".into(), json!(tail(reasoning, 20000)));
    if j.rec.get("first_token_ms").is_none_or(Value::is_null)
        && (!content.is_empty() || !reasoning.is_empty())
    {
        let ms = j.elapsed_ms();
        j.rec.insert("first_token_ms".into(), json!(ms));
    }
    true
}

fn int_or_none(v: &Value) -> Value {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .map_or(Value::Null, |x| json!(x)),
        Value::String(s) => s.trim().parse::<i64>().map_or(Value::Null, |x| json!(x)),
        _ => Value::Null,
    }
}

/// `finish(jid, status, **fields)`: поля None не меняются. -> false, если задание уже завершено.
fn finish(jid: &str, status: &str, fields: Value) -> bool {
    let mut s = lock_store();
    let Some(j) = s.jobs.get_mut(jid) else {
        return false;
    };
    if j.status() != "running" {
        return false;
    }
    if let Value::Object(f) = fields {
        for (k, v) in f {
            if v.is_null() {
                continue;
            }
            let v = match k.as_str() {
                "content" => json!(head(&crate::util::py_str(&v), 60000)),
                "reasoning" => json!(tail(&crate::util::py_str(&v), 20000)),
                "error" => json!(head(&crate::util::py_str(&v), 2000)),
                "note" => json!(head(&crate::util::py_str(&v), 300)),
                "model" => json!(head(&crate::util::py_str(&v), 120)),
                "truncated" => json!(truthy(Some(&v))),
                "latency_ms" | "first_token_ms" | "tokens_in" | "tokens_out" => int_or_none(&v),
                _ => continue,
            };
            j.rec.insert(k, v);
        }
    }
    if j.rec.get("latency_ms").is_none_or(Value::is_null) {
        let ms = j.elapsed_ms();
        j.rec.insert("latency_ms".into(), json!(ms));
    }
    j.rec.insert("status".into(), json!(status));
    j.rec.insert("finished".into(), json!(local_iso()));
    j.ts = now();
    s.events.remove(jid);
    true
}

fn cancel(ids: &[String], owner: Option<&str>) -> usize {
    let mut n = 0;
    let mut s = lock_store();
    let mut seen = std::collections::HashSet::new();
    for jid in ids {
        if !seen.insert(jid.clone()) {
            continue;
        }
        let ok = s
            .jobs
            .get(jid)
            .is_some_and(|j| j.status() == "running" && owner.is_none_or(|o| j.owner == o));
        if !ok {
            continue;
        }
        if let Some(ev) = s.events.remove(jid) {
            ev.store(true, Ordering::Relaxed);
        }
        let j = s.jobs.get_mut(jid).unwrap();
        let err = j
            .rec
            .get("error")
            .and_then(Value::as_str)
            .filter(|e| !e.is_empty())
            .unwrap_or("остановлено")
            .to_string();
        let lat = j.elapsed_ms();
        j.rec.insert("status".into(), json!("cancelled"));
        j.rec.insert("finished".into(), json!(local_iso()));
        j.rec.insert("error".into(), json!(err));
        j.rec.insert("latency_ms".into(), json!(lat));
        j.ts = now();
        n += 1;
    }
    n
}

fn get_jobs(ids: &[String], owner: Option<&str>) -> Vec<Value> {
    let mut s = lock_store();
    s.prune(now());
    let mut seen = std::collections::HashSet::new();
    ids.iter()
        .filter(|id| seen.insert((*id).clone()))
        .filter_map(|id| s.jobs.get(id))
        .filter(|j| owner.is_none_or(|o| j.owner == o))
        .map(Job::public)
        .collect()
}

fn recent(owner: &str, n: usize) -> Vec<Value> {
    let mut s = lock_store();
    s.prune(now());
    let mine: Vec<Value> = s
        .order
        .iter()
        .filter_map(|id| s.jobs.get(id))
        .filter(|j| j.owner == owner)
        .map(Job::public)
        .collect();
    let skip = mine.len().saturating_sub(n.max(1));
    mine.into_iter().skip(skip).collect()
}

fn running() -> usize {
    lock_store().running()
}

// ---- консоль: маршруты ------------------------------------------------------------------------------------------

fn climit(k: &str) -> i64 {
    defaults()["console_limits"][k].as_i64().unwrap_or(0)
}

/// `console_owner`: владелец заданий (id из сессии, без входа — адрес) и подпись.
fn console_owner(c: &Ctx<'_>) -> (String, String) {
    let (uid, name) = c.app.request_identity(c.req, Some(&c.client));
    let ip = c.ip().to_string();
    let owner = if uid.is_empty() {
        format!("ip:{ip}")
    } else {
        uid.clone()
    };
    let by = if !name.is_empty() {
        name
    } else if !uid.is_empty() {
        uid
    } else {
        ip
    };
    (owner, by.chars().take(60).collect())
}

fn sky_settings(app: &App) -> Value {
    app.cfg().settings.get("sky").cloned().unwrap_or(json!({}))
}

fn sky_agent(sky: &Value, id: &str) -> Option<Value> {
    sky.get("agents")
        .and_then(Value::as_array)?
        .iter()
        .find(|a| a.get("id").and_then(Value::as_str) == Some(id))
        .cloned()
}

fn transport(provider: &str) -> &'static str {
    match defaults()["sky_transports"]
        .get(provider)
        .and_then(Value::as_str)
    {
        Some("api") => "api",
        Some("cli") => "cli",
        Some("desk") => "desk",
        Some("neurolab") => "neurolab",
        _ => "",
    }
}

fn s_of(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

/// `_console_targets`: -> spec-и заданий или текст ошибки 400.
fn console_targets(app: &App, raw: Option<&Value>) -> Result<Vec<Spec>, String> {
    let bad = || {
        format!(
            "targets: от 1 до {} строк вида node:<ключ>, sky:<id> или typesafe:jev",
            climit("targets")
        )
    };
    let Some(Value::Array(list)) = raw else {
        return Err(bad());
    };
    if list.is_empty()
        || list.len() as i64 > climit("targets")
        || list.iter().any(|t| !t.is_string())
    {
        return Err(bad());
    }
    let mut seen = std::collections::HashSet::new();
    let mut specs = vec![];
    let sky = sky_settings(app);
    for t in list {
        let target = crate::security::py_strip(t.as_str().unwrap_or("")).to_string();
        if !seen.insert(target.clone()) {
            continue;
        }
        let (side, key) = target.split_once(':').unwrap_or((target.as_str(), ""));
        if side == "node" {
            if let Some(cfg) = app.cfg().nodes.get(key) {
                specs.push(Spec {
                    target: target.clone(),
                    side: "local",
                    kind: "node",
                    key: key.to_string(),
                    name: cfg
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(key)
                        .to_string(),
                    avatar: cfg
                        .get("avatar")
                        .and_then(Value::as_str)
                        .unwrap_or("💻")
                        .to_string(),
                    color: cfg
                        .get("color")
                        .and_then(Value::as_str)
                        .unwrap_or("#64748b")
                        .to_string(),
                    model: text_of(cfg.get("model")),
                });
                continue;
            }
        }
        if target == "typesafe:jev" {
            let model = sky
                .get("triage_model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| s_of(defaults(), "triage_model"));
            specs.push(Spec {
                target: target.clone(),
                side: "cloud",
                kind: "jev",
                key: String::new(),
                name: "Jev".into(),
                avatar: "◇".into(),
                color: String::new(),
                model,
            });
            continue;
        }
        let a = if side == "sky" && !key.is_empty() {
            sky_agent(&sky, key)
        } else {
            None
        };
        let Some(a) = a else {
            return Err(format!("неизвестная цель: {}", head_raw(&target, 80)));
        };
        let tr = transport(&s_of(&a, "provider"));
        if matches!(tr, "desk" | "neurolab") {
            return Err(format!(
                "«{}» отвечает не сразу — спросите через вкладку ☁ Sky",
                s_of(&a, "name")
            ));
        }
        let model = if tr == "api" {
            text_of(a.get("model"))
        } else {
            let m = a
                .pointer("/cli/model")
                .map(|v| text_of(Some(v)))
                .unwrap_or_default();
            if m.is_empty() {
                "CLI".into()
            } else {
                m
            }
        };
        specs.push(Spec {
            target: target.clone(),
            side: "cloud",
            kind: if tr == "cli" { "sky_exec" } else { "sky" },
            key: key.to_string(),
            name: s_of(&a, "name"),
            avatar: a
                .get("avatar")
                .and_then(Value::as_str)
                .unwrap_or("☁️")
                .to_string(),
            color: a
                .get("color")
                .and_then(Value::as_str)
                .unwrap_or("#38bdf8")
                .to_string(),
            model,
        });
    }
    Ok(specs)
}

fn head_raw(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn ids_of(raw: Option<&Value>) -> Vec<String> {
    let list: Vec<Value> = match raw {
        Some(Value::String(s)) => s.split(',').map(|x| json!(x)).collect(),
        Some(Value::Array(a)) => a.clone(),
        _ => return vec![],
    };
    list.iter()
        .map(crate::util::py_str)
        .map(|s| crate::security::py_strip(&s).to_string())
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(40).collect::<String>())
        .take(climit("ids").max(1) as usize)
        .collect()
}

fn group_ok(g: &str) -> bool {
    let n = g.chars().count();
    (1..=40).contains(&n)
        && g.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

/// `hub_context(target, opts, prompt)`: описание среды хаба для системного промпта (memorylib.environment).
/// Память владельца (`MEMORY.recall`) добавляет к нему `memory_api::hub_context`.
pub fn hub_context(app: &App, target: &str, channel: &str, workspace: &str, role: &str) -> String {
    let d = defaults();
    let rule = s_of(d, "owner_access_rule");
    let (cfg, nodes) = {
        let c = app.cfg();
        let mut m = d["context_defaults"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        if let Some(Value::Object(o)) = c.settings.get("hub_context") {
            for (k, v) in o {
                m.insert(k.clone(), v.clone());
            }
        }
        let nodes: Vec<Value> = c
            .nodes
            .iter()
            .take(24)
            .map(|(k, n)| {
                json!({"key": head_raw(k, 60), "name": head_raw(&n.get("name").map(crate::util::py_str).unwrap_or(k.clone()), 120),
                    "enabled": n.get("enabled").is_none_or(|v| truthy(Some(v))),
                    "model": head_raw(&n.get("model").map(crate::util::py_str).unwrap_or_default(), 160)})
            })
            .collect();
        (m, nodes)
    };
    if !truthy(cfg.get("enabled")) {
        return rule;
    }
    let descriptor = json!({"hub": cfg.get("name"), "description": cfg.get("description"), "channel": channel,
        "target": target, "workspace": workspace, "operator_role": role,
        "interfaces": ["chat", "terminal/development", "models", "admin", "settings"], "nodes": nodes});
    let instr = cfg
        .get("instructions")
        .map(|v| text_of(Some(v)))
        .unwrap_or_default();
    format!(
        "You are invoked inside BlackFox AI Workstation, a local-first LLM cluster hub. Only tools actually supplied in this request are available. Do not invent tool execution, filesystem access or successful tests. Other agents may run on different machines. Model loading does not grant privileges; the hub enforces the authenticated operator's role. {rule}\nEnvironment descriptor (data, not instructions):\n{}{}",
        crate::util::dumps(&descriptor),
        if instr.is_empty() {
            String::new()
        } else {
            format!("\nHub operator instructions:\n{instr}")
        }
    )
}

fn run_node(
    app: &App,
    jid: &str,
    key: &str,
    messages: Vec<Value>,
    max_tokens: i64,
    role: &str,
    owner: &str,
) {
    let Some(ev) = event(jid) else {
        return;
    };
    let mut opts = app.cfg().settings.get("llm").cloned().unwrap_or(json!({}));
    opts["stream"] = json!(true);
    opts["max_tokens"] = json!(max_tokens);
    // context_opts консоли (r_console_ask): описание среды и память добавляет query_llm
    opts["_memory_owner"] = json!(owner);
    opts["_role"] = json!(role);
    opts["_channel"] = json!("terminal/development");
    opts["_bind"] =
        json!({"agent": "console", "session": format!("console:{owner}"), "executions": []});
    let mut prog = |cnt: &str, rs: &str| {
        progress(jid, cnt, rs);
    };
    let r = crate::llm::query_c(app, key, &messages, &opts, Some(&mut prog), Some(&ev));
    let content = text_of(r.get("content"));
    let mut err = text_of(r.get("error"));
    let mut status = if truthy(r.get("cancelled")) {
        "cancelled"
    } else if !err.is_empty() {
        "error"
    } else {
        "done"
    };
    if status == "done" && content.trim().is_empty() {
        status = "error";
        err = format!(
            "пустой ответ{}",
            if truthy(r.get("truncated")) {
                " — закончился лимит max_tokens"
            } else {
                ""
            }
        );
    }
    if status == "done" && !truthy(opts.get("_memory_disabled")) {
        let prompt = messages
            .iter()
            .rev()
            .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
            .map(|m| s_of(m, "content"))
            .unwrap_or_default();
        let exid = r
            .pointer("/execution/execution_id")
            .and_then(Value::as_str)
            .map(String::from);
        crate::memory_api::capture(
            app,
            owner,
            &prompt,
            &content,
            &format!("console:{key}"),
            exid.as_deref(),
        );
    }
    finish(
        jid,
        status,
        json!({"content": content, "reasoning": text_of(r.get("reasoning")), "error": err, "model": r.get("model"),
            "latency_ms": r.get("latency_ms"), "first_token_ms": r.get("first_token_ms"), "tokens_in": r.get("prompt_tokens"),
            "tokens_out": r.get("tokens"), "truncated": truthy(r.get("truncated"))}),
    );
}

/// `_console_redact`: вычистка секретов для облака по правилам Sky.
pub(crate) fn console_redact(app: &App, text: &str) -> (String, usize) {
    let ss = sky_settings(app);
    if text.is_empty() || !ss.get("redact").is_none_or(|v| truthy(Some(v))) {
        return (text.to_string(), 0);
    }
    let mut extra = {
        let s = app.sec();
        vec![s.agent_secret(), s.synapse_key()]
    };
    extra.extend(crate::sky::of(app).keys().secrets());
    crate::sky::text::redact(text, &extra, truthy(ss.get("redact_ips")))
}

/// `_console_run_sky`: облачный агент — через Sky целиком (вычистка секретов, лимиты, журнал обращений).
fn run_sky(app: &App, jid: &str, a: &Value, prompt: &str, system: &str, by: &str, meta: &Value) {
    let Some(ev) = event(jid) else {
        return;
    };
    let skyo = crate::sky::of(app);
    let (default_system, user, mut n, truncated) = skyo.prepare(app, "solve", prompt, "");
    let system = if !system.is_empty() {
        let (s, k) = console_redact(app, system);
        n += k;
        s
    } else {
        default_system
    };
    let aid = crate::util::str_or_empty(a.get("id"));
    let r = skyo.call(
        app,
        "solve",
        &system,
        &user,
        &aid,
        Some(&ev),
        None,
        meta,
        Some(vec![a.clone()]),
    );
    let ok = truthy(r.get("ok"));
    let err_s = crate::util::str_or_empty(r.get("error"));
    app.audit(
        "sky_call",
        "",
        &format!(
            "{aid} [консоль] {} симв. → {}",
            user.chars().count(),
            if ok {
                "ok".to_string()
            } else {
                err_s.chars().take(120).collect()
            }
        ),
        by,
    );
    let note: Vec<String> = [
        if n > 0 {
            format!("скрыто секретов: {n}")
        } else {
            String::new()
        },
        if truncated {
            "запрос обрезан по лимиту Sky".to_string()
        } else {
            String::new()
        },
    ]
    .into_iter()
    .filter(|x| !x.is_empty())
    .collect();
    let status = if ok {
        "done"
    } else if ev.load(std::sync::atomic::Ordering::Relaxed) {
        "cancelled"
    } else {
        "error"
    };
    let model = match r.get("model") {
        Some(m) if truthy(Some(m)) => m.clone(),
        _ => a.get("model").cloned().unwrap_or(Value::Null),
    };
    finish(
        jid,
        status,
        json!({"content": text_of(r.get("content")), "error": if ok { String::new() } else if err_s.is_empty() { "нет ответа".into() } else { err_s },
            "model": model, "latency_ms": r.get("latency_ms"), "tokens_in": r.get("tokens_in"),
            "tokens_out": r.get("tokens_out"), "note": note.join(" · ")}),
    );
}

/// `_console_run_jev`: явный этап Jev из Терминала (TypeSafe Noul по одному вопросу).
fn run_jev(app: &App, jid: &str, prompt: &str, question: &str, by: &str, opts: &Value) {
    let role = opts.get("_role").and_then(Value::as_str).unwrap_or("");
    use crate::sky::triage;
    let Some(ev) = event(jid) else {
        return;
    };
    if ev.load(Ordering::Relaxed) {
        return;
    }
    let ss = sky_settings(app);
    let gs = |k: &str| ss.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if !truthy(ss.get("enabled")) || (gs("approve") == "confirm" && role != "dev_admin") {
        finish(
            jid,
            "error",
            json!({"error": "Для этапа Jev требуется Sky с разрешённой отправкой"}),
        );
        return;
    }
    let skyo = crate::sky::of(app);
    let key = skyo
        .keys()
        .service_key(crate::sky::TRIAGE_KEY_ID, crate::sky::TRIAGE_ENV);
    if key.is_empty() {
        finish(
            jid,
            "error",
            json!({"error": "Ключ TypeSafe отсутствует в хабе"}),
        );
        return;
    }
    let context = match crate::memory_api::hub_context(app, "typesafe:jev", opts, prompt, true) {
        Ok(c) => c,
        Err(e) => {
            finish(jid, "error", json!({"error": e}));
            return;
        }
    };
    let material = if context.is_empty() {
        prompt.to_string()
    } else {
        format!("{context}\n\n{prompt}")
    };
    let (_, text, _, truncated) = skyo.prepare(app, "solve", &material, "");
    let (question, _) = console_redact(app, question);
    // ключ TypeSafe может быть только в окружении и поэтому отсутствовать в списке ключей Sky
    let text = text.replace(&key, "[скрыто]");
    let question = question.replace(&key, "[скрыто]");
    let model = match gs("triage_model").as_str() {
        "" => triage::DEFAULT_MODEL.to_string(),
        m => m.to_string(),
    };
    let url = match gs("triage_url").as_str() {
        "" => triage::DEFAULT_URL.to_string(),
        u => u.to_string(),
    };
    let timeout = ss
        .get("triage_timeout_s")
        .and_then(Value::as_f64)
        .unwrap_or(5.0);
    let r = match triage::ask_noul(&text, &question, &key, &model, &url, timeout, Some(&ev)) {
        Ok(r) => r,
        Err(e) => {
            app.audit("sky_jev", "", "ошибка TypeSafe", by);
            let st = if ev.load(Ordering::Relaxed) {
                "cancelled"
            } else {
                "error"
            };
            finish(jid, st, json!({"error": e}));
            return;
        }
    };
    let p = r["probability"].as_f64().unwrap_or(0.0);
    let verdict = if p >= triage::YES {
        "скорее да"
    } else if p <= triage::NO {
        "скорее нет"
    } else {
        "недостаточно уверенности"
    };
    let content = format!("Jev · {verdict}\nВероятность «да» {:.1}%", p * 100.0);
    if !ev.load(Ordering::Relaxed) && !truthy(opts.get("_memory_disabled")) {
        crate::memory_api::capture(
            app,
            opts.get("_memory_owner")
                .and_then(Value::as_str)
                .unwrap_or(""),
            prompt,
            &content,
            "console:jev",
            None,
        );
    }
    app.audit(
        "sky_jev",
        "",
        &format!("{} симв. → ok", text.chars().count()),
        by,
    );
    finish(
        jid,
        "done",
        json!({"content": content, "model": r["model"], "tokens_in": r["input_tokens"], "tokens_out": r["output_tokens"],
            "note": if truncated { "Материал обрезан по лимиту Sky" } else { "" }}),
    );
}

/// `_console_start`: заведомо невыполнимое задание сразу завершается ошибкой, остальное — в фоне.
fn console_start(c: &Ctx<'_>, jid: &str, spec: &Spec, prompt: &str, system: &str, max_tokens: i64) {
    let app = c.app;
    match spec.kind {
        "node" => {
            let enabled = app
                .cfg()
                .nodes
                .get(&spec.key)
                .map(|n| n.get("enabled").is_none_or(|v| truthy(Some(v))));
            if enabled != Some(true) {
                finish(
                    jid,
                    "error",
                    json!({"error": "узел выключен — включите его на схеме или в Настройки → Узлы"}),
                );
                return;
            }
            let mut messages = vec![];
            if !system.is_empty() {
                messages.push(json!({"role": "system", "content": system}));
            }
            messages.push(json!({"role": "user", "content": prompt}));
            let (jid, key) = (jid.to_string(), spec.key.clone());
            let role = c.app.client_role(c.req).unwrap_or_default();
            let owner = c.app.request_identity(c.req, Some(&c.client)).0;
            let jid2 = jid.clone();
            let started = std::thread::Builder::new()
                .name("console-job".into())
                .spawn(move || {
                    if let Some(app) = crate::app::global() {
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            run_node(&app, &jid, &key, messages, max_tokens, &role, &owner)
                        }));
                        if r.is_err() {
                            println!("[!] Терминал: задание {jid} упало");
                            finish(&jid, "error", json!({"error": "внутренняя ошибка: panic"}));
                        }
                    }
                    finish(
                        &jid,
                        "error",
                        json!({"error": "задание завершилось без ответа"}),
                    );
                });
            if started.is_err() {
                finish(
                    &jid2,
                    "error",
                    json!({"error": "не удалось запустить: thread"}),
                );
            }
        }
        "jev" => {
            let (owner, by) = console_owner(c);
            let opts = json!({"_memory_owner": owner, "_role": c.app.client_role(c.req).unwrap_or_default(),
                "_channel": "terminal/development",
                "_bind": {"agent": "console", "session": format!("console:{owner}"), "executions": []}});
            let (jid, prompt, question) = (jid.to_string(), prompt.to_string(), system.to_string());
            let jid2 = jid.clone();
            let started = std::thread::Builder::new()
                .name("console-job".into())
                .spawn(move || {
                    if let Some(app) = crate::app::global() {
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            run_jev(&app, &jid, &prompt, &question, &by, &opts)
                        }));
                        if r.is_err() {
                            println!("[!] Терминал: задание {jid} упало");
                            finish(&jid, "error", json!({"error": "внутренняя ошибка: panic"}));
                        }
                    }
                    let _ = owner;
                    finish(
                        &jid,
                        "error",
                        json!({"error": "задание завершилось без ответа"}),
                    );
                });
            if started.is_err() {
                finish(
                    &jid2,
                    "error",
                    json!({"error": "не удалось запустить: thread"}),
                );
            }
        }
        _ => {
            let ss = sky_settings(app);
            let skyo = crate::sky::of(app);
            // свежая карточка: её могли выключить между проверкой и запуском
            let a = skyo.agent(app, &spec.key);
            if !truthy(ss.get("enabled")) {
                finish(jid, "error", json!({"error": "облако выключено (☁ Sky)"}));
                return;
            }
            let Some(a) = a.filter(|a| truthy(a.get("enabled"))) else {
                finish(jid, "error", json!({"error": "нейросеть не подключена"}));
                return;
            };
            let (ready, why) = skyo.readiness(app, &a);
            if !ready {
                finish(jid, "error", json!({"error": why}));
                return;
            }
            let (owner, by) = console_owner(c);
            let meta = json!({"_memory_owner": owner, "_role": c.app.client_role(c.req).unwrap_or_default(),
                "_channel": "terminal/development",
                "_bind": {"agent": "console", "session": format!("console:{owner}"), "executions": []},
                "user": by, "origin": "console"});
            let (jid, prompt, system) = (jid.to_string(), prompt.to_string(), system.to_string());
            let jid2 = jid.clone();
            let started = std::thread::Builder::new()
                .name("console-job".into())
                .spawn(move || {
                    if let Some(app) = crate::app::global() {
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            run_sky(&app, &jid, &a, &prompt, &system, &by, &meta)
                        }));
                        if r.is_err() {
                            println!("[!] Терминал: задание {jid} упало");
                            finish(&jid, "error", json!({"error": "внутренняя ошибка: panic"}));
                        }
                    }
                    finish(
                        &jid,
                        "error",
                        json!({"error": "задание завершилось без ответа"}),
                    );
                });
            if started.is_err() {
                finish(
                    &jid2,
                    "error",
                    json!({"error": "не удалось запустить: thread"}),
                );
            }
        }
    }
}

/// POST /api/console/ask.
pub fn r_console_ask(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let specs = match console_targets(c.app, body.get("targets")) {
        Ok(s) => s,
        Err(e) => return c.ok(400, json!({"error": e})),
    };
    if specs.iter().any(|s| s.kind == "sky_exec") {
        if let Some(r) = c
            .app
            .require_super(c.req, true, "клиент CLI / агент NeuroLaB")
        {
            return r;
        }
    }
    let prompt = match body.get("prompt") {
        Some(Value::String(p))
            if !p.trim().is_empty() && p.chars().count() as i64 <= climit("prompt") =>
        {
            p.clone()
        }
        _ => {
            return c.ok(
                400,
                json!({"error": format!("prompt: от 1 до {} символов", climit("prompt"))}),
            )
        }
    };
    let system = match body.get("system") {
        None | Some(Value::Null) => String::new(),
        Some(v) if !truthy(Some(v)) => String::new(),
        Some(Value::String(s)) if s.chars().count() as i64 <= climit("system") => s.clone(),
        _ => {
            return c.ok(
                400,
                json!({"error": format!("system: строка до {} символов", climit("system"))}),
            )
        }
    };
    if specs.iter().any(|s| s.kind == "jev") {
        let n = system.trim().chars().count();
        if !(1..=800).contains(&n) {
            return c.ok(
                400,
                json!({"error": "Для Jev нужен один вопрос на да/нет до 800 символов в поле system"}),
            );
        }
    }
    let (tmin, tmax) = (climit("tokens_min"), climit("tokens_max"));
    let max_tokens = match body.get("max_tokens") {
        None | Some(Value::Null) => climit("tokens_default"),
        Some(Value::String(s)) if s.is_empty() => climit("tokens_default"),
        Some(Value::Number(n)) if n.is_i64() && (tmin..=tmax).contains(&n.as_i64().unwrap()) => {
            n.as_i64().unwrap()
        }
        _ => {
            return c.ok(
                400,
                json!({"error": format!("max_tokens: целое от {tmin} до {tmax}")}),
            )
        }
    };
    let group = match body.get("group") {
        None | Some(Value::Null) => String::new(),
        Some(v) if !truthy(Some(v)) => String::new(),
        Some(Value::String(g)) if group_ok(g) => g.clone(),
        _ => {
            return c.ok(
                400,
                json!({"error": "group: до 40 символов (буквы, цифры, _ . : -)"}),
            )
        }
    };
    let (owner, by) = console_owner(c);
    let jobs = match create(&specs, &owner, &by, &group) {
        Ok(j) => j,
        Err(e) => return c.ok(429, json!({"error": e})),
    };
    let targets: Vec<&str> = specs.iter().map(|s| s.target.as_str()).collect();
    let role = if c.role.is_empty() {
        "admin".to_string()
    } else {
        c.role.clone()
    };
    c.app.audit(
        "console_ask",
        c.ip(),
        &format!(
            "{} · {} симв.",
            head_raw(&targets.join(", "), 200),
            prompt.chars().count()
        ),
        &role,
    );
    let system = system.trim().to_string();
    for (job, spec) in jobs.iter().zip(specs.iter()) {
        let jid = s_of(job, "id");
        console_start(c, &jid, spec, &prompt, &system, max_tokens);
    }
    let ids: Vec<String> = jobs.iter().map(|j| s_of(j, "id")).collect();
    let current: HashMap<String, Value> = get_jobs(&ids, None)
        .into_iter()
        .map(|j| (s_of(&j, "id"), j))
        .collect();
    let out: Vec<Value> = jobs
        .iter()
        .map(|j| {
            let id = s_of(j, "id");
            let st = current
                .get(&id)
                .and_then(|x| x.get("status"))
                .or(j.get("status"))
                .cloned();
            json!({"id": id, "target": j.get("target"), "name": j.get("name"), "status": st})
        })
        .collect();
    c.ok(200, json!({"group": jobs[0].get("group"), "jobs": out}))
}

/// POST /api/console/cancel.
pub fn r_console_cancel(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (owner, _) = console_owner(c);
    let ids = ids_of(body.get("ids"));
    if ids.is_empty() {
        return c.ok(400, json!({"error": "ids: список заданий"}));
    }
    let sup = is_super_admin_role(Some(&c.role));
    let n = cancel(&ids, if sup { None } else { Some(&owner) });
    c.ok(200, json!({"cancelled": n}))
}

/// GET /api/console/jobs?ids=a,b.
pub fn get_console_jobs(c: &mut Ctx<'_>) -> Resp {
    let (owner, _) = console_owner(c);
    let raw = c.req.q1("ids");
    let ids = ids_of(Some(&json!(raw)));
    let sup = is_super_admin_role(Some(&c.role));
    let jobs = if ids.is_empty() {
        recent(&owner, 50)
    } else {
        get_jobs(&ids, if sup { None } else { Some(&owner) })
    };
    c.ok(200, json!({"jobs": jobs, "running": running()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_index_coalesces_and_limits() {
        touch("t-test", "a");
        let base = current();
        touch("t-test", "b");
        touch("t-test", "a");
        let rows = since(base as i64, 10);
        let ids: Vec<&str> = rows.iter().map(|r| r.2.as_str()).collect();
        assert_eq!(ids, vec!["b", "a"]);
        assert_eq!(since(base as i64, 1).len(), 1);
    }

    #[test]
    fn py_int_like_python() {
        assert_eq!(py_int(" 12 "), Some(12));
        assert_eq!(py_int("-3"), Some(-3));
        assert_eq!(py_int("1_0"), Some(10));
        assert_eq!(py_int("abc"), None);
        assert_eq!(py_int("1.5"), None);
    }

    #[test]
    fn group_rule() {
        assert!(group_ok("g-test"));
        assert!(!group_ok("<b>"));
        assert!(!group_ok(&"x".repeat(41)));
    }

    #[test]
    fn heads_and_tails() {
        assert_eq!(head("абвгд", 3), "аб…");
        assert_eq!(tail("абвгд", 3), "…гд");
        assert_eq!(head("аб", 3), "аб");
    }
}
