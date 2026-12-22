//! BFCTL/1 — управление памятью (memory_control.py `ControlPlane`): профили, привязки сессий, снимки, исполнения,
//! протокол переключения с эпохами, барьеры истории, журнал действий инструментов, отчёты сжатия.
//!
//! Живёт в той же базе bf-db, что и память ([`crate::memory_store`]): проверка эпохи (`memory_guard`) и запись
//! памяти — одна транзакция. Таблицы `bfctl_*` повторяют колонки SQLite Python (JSON-колонки — строки).
//!
//! Замки: `state` (зеркало эпох, идущие исполнения) можно держать, начиная транзакцию bf-db; внутри замыкания
//! транзакции `state` не берётся. Поля исполнения — под его собственным замком (лист, без вложенных замков).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bf_db::{ikey, Db, DbError, Read, Tx};
use serde_json::{json, Map, Value};

use crate::memory_store::{gf, gi, gs, rk, txw, MemoryStore, T_TOMB};
use crate::util::{now, py_str, token_hex};

pub const WILDCARD: &str = "*";
pub const LEGACY_PROFILE: &str = "builtin:legacy";
const SCHEMA_VERSION: i64 = 1;
pub const PROFILE_KINDS: [&str; 7] = [
    "project",
    "private",
    "shared",
    "shared_readonly",
    "mixed",
    "temporary",
    "none",
];
pub const COMPRESSION_POLICIES: [&str; 5] = [
    "quality_first",
    "strict_budget",
    "preserve_full_context",
    "prefer_speed",
    "off",
];
pub const TERMINAL_SWITCH: [&str; 3] = ["ACTIVE", "FAILED_PRECOMMIT", "PAUSED_POSTCOMMIT"];

const T_META: &str = "bfctl_meta";
const T_PROF: &str = "bfctl_profiles";
const T_HIST: &str = "bfctl_profile_history";
const T_BIND: &str = "bfctl_bindings";
const T_NDEF: &str = "bfctl_node_defaults";
const T_SNAP: &str = "bfctl_snapshots";
const T_EXEC: &str = "bfctl_executions";
const T_TOOL: &str = "bfctl_tool_ops";
const T_SW: &str = "bfctl_switch_ops";
const T_EV: &str = "bfctl_events";
const T_REP: &str = "bfctl_compression_reports";

pub fn defaults() -> Value {
    json!({"enabled": false, "quiesce_timeout_s": 120, "switch_wait_s": 30, "offline_lease_s": 900,
        "default_compression": "quality_first", "research_enabled": false})
}

/// Типизированная ошибка BFCTL: `code` из ERROR_CODES, текст можно показывать (без текста памяти).
#[derive(Debug, Clone)]
pub struct ControlError {
    pub code: String,
    pub message: String,
    pub detail: Map<String, Value>,
}

impl ControlError {
    pub fn new(code: &str, message: &str) -> Self {
        ControlError {
            code: code.into(),
            message: message.into(),
            detail: Map::new(),
        }
    }

    pub fn with(mut self, k: &str, v: Value) -> Self {
        self.detail.insert(k.into(), v);
        self
    }

    pub fn as_dict(&self) -> Value {
        let mut m = Map::new();
        m.insert("error".into(), json!(self.message));
        m.insert("error_code".into(), json!(self.code));
        if !self.detail.is_empty() {
            m.insert("detail".into(), Value::Object(self.detail.clone()));
        }
        Value::Object(m)
    }

    /// Код HTTP ответа (memory_api.py `_err`).
    pub fn status(&self) -> u16 {
        match self.code.as_str() {
            "ACCESS_DENIED" => 403,
            "NOT_FOUND" => 404,
            "STALE_EPOCH" | "SWITCH_IN_PROGRESS" | "NEEDS_RECONCILIATION" => 409,
            "SWITCH_PAUSED" => 423,
            "UNSUPPORTED_CAPABILITY" => 501,
            "INSUFFICIENT_MEMORY" => 507,
            "CONTEXT_LIMIT_EXCEEDED" => 413,
            "NODE_UNAVAILABLE" => 503,
            "STORAGE" => 500,
            _ => 400,
        }
    }
}

impl From<DbError> for ControlError {
    fn from(e: DbError) -> Self {
        ControlError::new(
            "STORAGE",
            &format!("Сбой хранилища управления памятью: {e}"),
        )
    }
}

fn ce(code: &str, msg: &str) -> ControlError {
    ControlError::new(code, msg)
}

type CResult<T> = Result<T, ControlError>;

/// `canonical`: JSON с упорядоченными ключами, без пробелов.
pub fn canonical(v: &Value) -> String {
    fn sort(v: &Value) -> Value {
        match v {
            Value::Object(o) => {
                let mut keys: Vec<&String> = o.keys().collect();
                keys.sort();
                let mut m = Map::new();
                for k in keys {
                    m.insert(k.clone(), sort(&o[k]));
                }
                Value::Object(m)
            }
            Value::Array(a) => Value::Array(a.iter().map(sort).collect()),
            x => x.clone(),
        }
    }
    serde_json::to_string(&sort(v)).unwrap_or_default()
}

/// `digest`: sha256 строки или канонического JSON.
pub fn digest(v: &Value) -> String {
    match v {
        Value::String(s) => crate::memory_compact::digest(s),
        x => crate::memory_compact::digest(&canonical(x)),
    }
}

pub type Key = (String, String, String);
/// (scope, project) — пространство памяти.
pub type Ns = (String, String);

fn kstr(k: &Key) -> String {
    format!("{}\u{1}{}\u{1}{}", k.0, k.1, k.2)
}

/// Непрозрачный id привязки (сырой ключ может содержать id клиента участника).
pub fn binding_ref(k: &Key) -> String {
    format!(
        "b_{}",
        &digest(&json!(format!("{}/{}/{}", k.0, k.1, k.2)))[..16]
    )
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn uid(prefix: &str, n: usize) -> String {
    format!("{prefix}{}", &token_hex(16)[..n])
}

/// Пространство в профиле: {'scope': 'user'|'hub', 'project': имя|'*'}.
fn ns(item: &Value) -> CResult<Value> {
    let Some(o) = item.as_object() else {
        return Err(ce("INVALID_REQUEST", "Неверное пространство памяти"));
    };
    if o.keys().any(|k| k != "scope" && k != "project") {
        return Err(ce("INVALID_REQUEST", "Неверное пространство памяти"));
    }
    let scope = o.get("scope").and_then(Value::as_str).unwrap_or("");
    if scope != "user" && scope != "hub" {
        return Err(ce("INVALID_REQUEST", "scope: user или hub"));
    }
    let project = match o.get("project") {
        None => WILDCARD.to_string(),
        Some(Value::String(p))
            if !p.is_empty() && p.chars().count() <= 120 && !p.contains('\0') =>
        {
            p.clone()
        }
        _ => return Err(ce("INVALID_REQUEST", "Неверный проект пространства")),
    };
    Ok(json!({"scope": scope, "project": project}))
}

/// `preset`: читаемые пространства и пространство записи для вида профиля.
pub fn preset(
    kind: &str,
    project: &str,
    readable: Option<&Value>,
    writable: Option<&Value>,
) -> CResult<(Vec<Value>, Option<Value>)> {
    let nsv = |s: &str, p: &str| json!({"scope": s, "project": p});
    Ok(match kind {
        "project" => (
            vec![nsv("user", project), nsv("hub", project)],
            Some(nsv("user", project)),
        ),
        "private" => (vec![nsv("user", WILDCARD)], Some(nsv("user", project))),
        "shared" => (vec![nsv("hub", WILDCARD)], Some(nsv("hub", project))),
        "shared_readonly" => (vec![nsv("hub", WILDCARD)], None),
        "none" => (vec![], None),
        "temporary" => {
            let t = nsv("user", &format!("tmp:{project}"));
            (vec![t.clone()], Some(t))
        }
        "mixed" => {
            let list = match readable.and_then(Value::as_array) {
                Some(a) if !a.is_empty() && a.len() <= 32 => a,
                _ => {
                    return Err(ce(
                        "INVALID_REQUEST",
                        "mixed: перечислите источники чтения (1–32)",
                    ))
                }
            };
            let target = match writable {
                Some(w) if !w.is_null() => Some(ns(w)?),
                _ => None,
            };
            if target
                .as_ref()
                .is_some_and(|t| t["project"] == json!(WILDCARD))
            {
                return Err(ce(
                    "INVALID_REQUEST",
                    "Пространство записи должно указывать конкретный проект",
                ));
            }
            (list.iter().map(ns).collect::<CResult<Vec<_>>>()?, target)
        }
        _ => return Err(ce("INVALID_REQUEST", "Неизвестный вид профиля")),
    })
}

fn builtin(pid: &str) -> Option<Value> {
    let rw = |r: Value, w: Value| (r, w);
    let (kind, name, (readable, writable), policy) = match pid {
        LEGACY_PROFILE => (
            "mixed",
            "Как раньше (личная и общая память)",
            rw(
                json!([{"scope": "user", "project": "*"}, {"scope": "hub", "project": "*"}]),
                json!({"scope": "user", "project": "legacy"}),
            ),
            Some("off"),
        ),
        "builtin:none" => (
            "none",
            "Без памяти",
            rw(json!([]), Value::Null),
            Some("off"),
        ),
        "builtin:shared_readonly" => (
            "shared_readonly",
            "Только общая, без записи",
            rw(json!([{"scope": "hub", "project": "*"}]), Value::Null),
            None,
        ),
        "builtin:private" => (
            "private",
            "Только личная",
            rw(
                json!([{"scope": "user", "project": "*"}]),
                json!({"scope": "user", "project": "legacy"}),
            ),
            None,
        ),
        _ => return None,
    };
    Some(
        json!({"kind": kind, "name": name, "readable": readable, "writable": writable, "policy": policy}),
    )
}

const BUILTIN_IDS: [&str; 4] = [
    LEGACY_PROFILE,
    "builtin:none",
    "builtin:shared_readonly",
    "builtin:private",
];

/// `resolve_namespaces`: пары (scope, project), доступные владельцу сейчас, и пространство записи.
pub fn resolve_namespaces(
    owner: &str,
    readable: &Value,
    writable: &Value,
    allow_shared: bool,
) -> (Vec<Ns>, Option<Ns>) {
    let mut out: Vec<(String, String)> = vec![];
    for item in readable.as_array().into_iter().flatten() {
        let scope = if gs(item, "scope") == "user" {
            format!("user:{owner}")
        } else {
            "hub".into()
        };
        let allowed = scope == "hub" || (!owner.is_empty() && scope == format!("user:{owner}"));
        let pair = (scope, gs(item, "project").to_string());
        if allowed && !out.contains(&pair) {
            out.push(pair);
        }
    }
    let mut target = None;
    if writable.is_object() {
        let scope = if gs(writable, "scope") == "user" {
            format!("user:{owner}")
        } else {
            "hub".into()
        };
        if (scope.starts_with("user:") && !owner.is_empty()) || (scope == "hub" && allow_shared) {
            target = Some((scope, gs(writable, "project").to_string()));
        }
    }
    (out, target)
}

// ---- исполнения ------------------------------------------------------------------------------------------------

#[derive(Debug)]
pub struct ExState {
    pub status: String,
    pub sequence: i64,
    pub boundary: i64,
    pub lease_until: Option<f64>,
    pub reason: String,
}

/// Одно исполнение (вызов модели) под эпохой привязки.
pub struct Execution {
    pub id: String,
    pub owner: String,
    pub epoch: i64,
    pub snapshot_id: Option<String>,
    pub record_ids: Vec<String>,
    /// собственный флаг отмены: ставится при ограждении (fencing); вызывающий проверяет его вместе со своим
    pub cancel: Arc<AtomicBool>,
    pub binding_key: Key,
    pub target: Option<(String, String)>,
    pub profile_id: String,
    pub node: Option<String>,
    pub created: f64,
    pub st: Mutex<ExState>,
}

impl Execution {
    pub fn s(&self) -> MutexGuard<'_, ExState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn public(&self) -> Value {
        let s = self.s();
        let k = &self.binding_key;
        json!({"execution_id": self.id, "epoch": self.epoch, "sequence": s.sequence, "status": s.status,
            "snapshot_id": self.snapshot_id, "binding": [k.0, k.1, k.2], "binding_ref": binding_ref(k)})
    }
}

#[derive(Default)]
struct State {
    mirror: HashMap<Key, (i64, String)>,
    running: Vec<Arc<Execution>>,
    recent: Vec<Arc<Execution>>,
}

pub struct ControlPlane {
    pub db: Arc<Db>,
    settings: Box<dyn Fn() -> Value + Send + Sync>,
    state: Mutex<State>,
    changed: Condvar,
}

impl ControlPlane {
    pub fn new(db: Arc<Db>, settings: Box<dyn Fn() -> Value + Send + Sync>) -> CResult<Arc<Self>> {
        let me = Arc::new(ControlPlane {
            db,
            settings,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        });
        me.w(|w| {
            if let Some(r) = w.get(T_META, "schema")? {
                if gs(&r, "value").parse::<i64>().unwrap_or(0) > SCHEMA_VERSION {
                    return Err(ce(
                        "STORAGE",
                        "Схема управления памятью создана более новой версией хаба",
                    ));
                }
            } else {
                w.put(
                    T_META,
                    "schema",
                    &json!({"key": "schema", "value": SCHEMA_VERSION.to_string()}),
                )?;
            }
            if w.get(T_META, "permission_revision")?.is_none() {
                w.put(
                    T_META,
                    "permission_revision",
                    &json!({"key": "permission_revision", "value": "1"}),
                )?;
            }
            Ok(())
        })?;
        me.recover();
        Ok(me)
    }

    fn w<R>(&self, f: impl FnOnce(&mut Tx<'_>) -> CResult<R>) -> CResult<R> {
        txw(&self.db, f)
    }

    fn r<R>(&self, f: impl FnOnce(&bf_db::RTx<'_>) -> bf_db::Result<R>) -> CResult<R> {
        Ok(self.db.read(f)?)
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cfg(&self) -> Value {
        let mut d = defaults();
        if let (Some(o), Value::Object(s)) = (d.as_object_mut(), (self.settings)()) {
            for (k, v) in s {
                o.insert(k, v);
            }
        }
        d
    }

    pub fn enabled(&self) -> bool {
        crate::util::truthy(self.cfg().get("enabled"))
    }

    fn event(w: &mut Tx<'_>, kind: &str, r: &str, data: Value) -> Result<(), DbError> {
        let seq = w.next_id(T_EV)?;
        w.put_id(
            T_EV,
            seq,
            &json!({"seq": seq, "at": now(), "kind": kind, "ref": r, "data": canonical(&data)}),
        )
    }

    pub fn permission_revision(&self) -> i64 {
        self.r(|r| r.get(T_META, "permission_revision"))
            .ok()
            .flatten()
            .map(|v| gs(&v, "value").parse().unwrap_or(1))
            .unwrap_or(1)
    }

    fn perm_in(w: &impl Read) -> Result<i64, DbError> {
        Ok(w.get(T_META, "permission_revision")?
            .map(|v| gs(&v, "value").parse().unwrap_or(1))
            .unwrap_or(1))
    }

    fn bump_permission(w: &mut Tx<'_>, reason: &str) -> Result<(), DbError> {
        let n = Self::perm_in(w)? + 1;
        w.put(
            T_META,
            "permission_revision",
            &json!({"key": "permission_revision", "value": n.to_string()}),
        )?;
        Self::event(w, "permission_revision", "", json!({"reason": reason}))
    }

    // ---- профили ------------------------------------------------------------------------------------------------

    fn profile_row(&self, r: &impl Read, pid: &str) -> Result<Option<Value>, DbError> {
        if let Some(b) = builtin(pid) {
            let policy = b["policy"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| gs(&self.cfg(), "default_compression").to_string());
            return Ok(Some(
                json!({"id": pid, "owner_scope": "hub", "revision": 1, "kind": b["kind"], "name": b["name"],
                "readable": b["readable"], "writable": b["writable"], "context_budget": null, "compression_policy": policy,
                "egress_policy": "hub_default", "retention_policy": "store_default", "inheritance_policy": "none",
                "parent_id": null, "builtin": true, "archived": false}),
            ));
        }
        let Some(mut p) = r.get(T_PROF, pid)? else {
            return Ok(None);
        };
        p["readable"] = serde_json::from_str(gs(&p, "readable")).unwrap_or(json!([]));
        p["writable"] = match p.get("writable").and_then(Value::as_str) {
            Some(s) if !s.is_empty() => serde_json::from_str(s).unwrap_or(Value::Null),
            _ => Value::Null,
        };
        let archived = gi(&p, "archived") != 0;
        p["builtin"] = json!(false);
        p["archived"] = json!(archived);
        Ok(Some(p))
    }

    fn can_use(owner: &str, p: Option<&Value>) -> bool {
        p.is_some_and(|p| {
            let os = gs(p, "owner_scope");
            (os == "hub" || os == format!("user:{owner}")) && p["archived"] != json!(true)
        })
    }

    pub fn get_profile(&self, owner: &str, pid: &str) -> CResult<Value> {
        let p = self.r(|r| self.profile_row(r, pid))?;
        if !Self::can_use(owner, p.as_ref()) {
            return Err(ce("NOT_FOUND", "Профиль недоступен"));
        }
        Ok(p.unwrap_or_default())
    }

    pub fn list_profiles(&self, owner: &str) -> CResult<Vec<Value>> {
        let us = format!("user:{owner}");
        self.r(|r| {
            let mut out = vec![];
            for b in BUILTIN_IDS {
                out.extend(self.profile_row(r, b)?);
            }
            let mut rows: Vec<Value> = r
                .scan(T_PROF)?
                .into_iter()
                .map(|(_, v)| v)
                .filter(|p| {
                    (gs(p, "owner_scope") == "hub" || gs(p, "owner_scope") == us)
                        && gi(p, "archived") == 0
                })
                .collect();
            rows.sort_by(|a, b| {
                gf(b, "updated")
                    .unwrap_or(0.0)
                    .total_cmp(&gf(a, "updated").unwrap_or(0.0))
            });
            for p in rows {
                out.extend(self.profile_row(r, gs(&p, "id"))?);
            }
            Ok(out)
        })
    }

    fn history(&self, w: &mut Tx<'_>, pid: &str) -> CResult<()> {
        let p = self.profile_row(w, pid)?.unwrap_or_default();
        let mut body = Map::new();
        for k in [
            "kind",
            "readable",
            "writable",
            "compression_policy",
            "egress_policy",
            "context_budget",
        ] {
            body.insert(k.into(), p.get(k).cloned().unwrap_or(Value::Null));
        }
        let rev = gi(&p, "revision");
        w.put(T_HIST, &format!("{pid}\u{1}{}", ikey(rev)), &json!({"id": pid, "revision": rev, "body": canonical(&Value::Object(body)), "created": now()}))?;
        Ok(())
    }

    pub fn create_profile(&self, owner: &str, body: &Value, allow_shared: bool) -> CResult<Value> {
        if owner.is_empty() {
            return Err(ce("ACCESS_DENIED", "Для профиля нужен вход"));
        }
        if !body.is_object() {
            return Err(ce("INVALID_REQUEST", "Неверный профиль"));
        }
        let kind = body.get("kind").cloned().unwrap_or(Value::Null);
        let name = match body.get("name") {
            Some(v) if crate::util::truthy(Some(v)) => v.clone(),
            _ => kind.clone(),
        };
        let name = match name.as_str() {
            Some(n) if n.chars().count() <= 120 => n.to_string(),
            _ => return Err(ce("INVALID_REQUEST", "Неверное имя профиля")),
        };
        let project = match body.get("project") {
            None => "legacy".to_string(),
            Some(Value::String(p))
                if !p.is_empty() && p.chars().count() <= 100 && p != WILDCARD =>
            {
                p.clone()
            }
            _ => return Err(ce("INVALID_REQUEST", "Неверный проект")),
        };
        let kind = kind.as_str().unwrap_or("").to_string();
        let (mut readable, mut writable) =
            preset(&kind, &project, body.get("readable"), body.get("writable"))?;
        let shared = body.get("shared") == Some(&json!(true));
        if shared && !allow_shared {
            return Err(ce(
                "ACCESS_DENIED",
                "Общий профиль создаёт только администратор",
            ));
        }
        if writable
            .as_ref()
            .is_some_and(|w| w["scope"] == json!("hub"))
            && !allow_shared
        {
            return Err(ce(
                "ACCESS_DENIED",
                "Запись в общую память разрешена только администратору",
            ));
        }
        let policy = body
            .get("compression_policy")
            .cloned()
            .unwrap_or_else(|| self.cfg()["default_compression"].clone());
        if !policy
            .as_str()
            .is_some_and(|p| COMPRESSION_POLICIES.contains(&p))
        {
            return Err(ce("INVALID_REQUEST", "Неизвестная политика сжатия"));
        }
        let budget = body.get("context_budget").cloned().unwrap_or(Value::Null);
        if !budget.is_null()
            && !(budget.is_i64() && (0..=1_000_000).contains(&budget.as_i64().unwrap_or(-1)))
        {
            return Err(ce("INVALID_REQUEST", "context_budget: целое 0..1000000"));
        }
        let egress = body
            .get("egress_policy")
            .cloned()
            .unwrap_or(json!("hub_default"));
        if !egress
            .as_str()
            .is_some_and(|e| ["hub_default", "local_only", "cloud_allowed"].contains(&e))
        {
            return Err(ce(
                "INVALID_REQUEST",
                "egress_policy: hub_default, local_only или cloud_allowed",
            ));
        }
        let pid = uid("p_", 16);
        if kind == "temporary" {
            (readable, writable) = preset("temporary", &pid, None, None)?;
        }
        let t = now();
        let owner_scope = if shared {
            "hub".to_string()
        } else {
            format!("user:{owner}")
        };
        self.w(|w| {
            w.put(T_PROF, &pid, &json!({"id": pid, "owner_scope": owner_scope, "revision": 1, "kind": kind, "name": name,
                "readable": canonical(&json!(readable)), "writable": writable.as_ref().map(canonical),
                "context_budget": budget, "compression_policy": policy, "egress_policy": egress,
                "retention_policy": if kind == "temporary" { "temporary" } else { "store_default" },
                "inheritance_policy": "none", "parent_id": body.get("parent_id").cloned().unwrap_or(Value::Null),
                "created": t, "updated": t, "archived": 0}))?;
            self.history(w, &pid)?;
            Self::event(w, "profile_created", &pid, json!({"kind": kind}))?;
            Ok(self.profile_row(w, &pid)?.unwrap_or_default())
        })
    }

    pub fn update_profile(
        &self,
        owner: &str,
        pid: &str,
        expected: &Value,
        patch: &Value,
    ) -> CResult<Value> {
        self.update_profile_as(owner, pid, expected, patch, false)
    }

    pub fn update_profile_as(
        &self,
        owner: &str,
        pid: &str,
        expected: &Value,
        patch: &Value,
        allow_shared: bool,
    ) -> CResult<Value> {
        if builtin(pid).is_some() {
            return Err(ce("ACCESS_DENIED", "Встроенный профиль не изменяется"));
        }
        let allowed = [
            "name",
            "readable",
            "writable",
            "compression_policy",
            "context_budget",
            "egress_policy",
            "archived",
        ];
        let Some(po) = patch
            .as_object()
            .filter(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
        else {
            return Err(ce("INVALID_REQUEST", "Неверные поля профиля"));
        };
        let (out, detached) = self.w(|w| {
            let p = self.profile_row(w, pid)?;
            let Some(p) = p.filter(|p| {
                gs(p, "owner_scope") == format!("user:{owner}")
                    || (allow_shared && gs(p, "owner_scope") == "hub")
            }) else {
                return Err(ce("NOT_FOUND", "Профиль недоступен"));
            };
            if Some(gi(&p, "revision")) != expected.as_i64() || !expected.is_i64() {
                return Err(ce("STALE_EPOCH", "Профиль уже изменён")
                    .with("current_revision", p["revision"].clone()));
            }
            let mut new = p.clone();
            if let Some(r) = po.get("readable") {
                if gs(&p, "kind") != "mixed" {
                    return Err(ce(
                        "INVALID_REQUEST",
                        "Источники меняются только у профиля mixed",
                    ));
                }
                new["readable"] =
                    json!(preset("mixed", "legacy", Some(r), Some(&p["writable"]))?.0);
            }
            if let Some(wv) = po.get("writable") {
                if gs(&p, "kind") != "mixed" {
                    return Err(ce(
                        "INVALID_REQUEST",
                        "Пространство записи меняется только у профиля mixed",
                    ));
                }
                let wns = if wv.is_null() { None } else { Some(ns(wv)?) };
                if wns.as_ref().is_some_and(|x| {
                    x["project"] == json!(WILDCARD) || (x["scope"] == json!("hub") && !allow_shared)
                }) {
                    return Err(ce("ACCESS_DENIED", "Недопустимое пространство записи"));
                }
                new["writable"] = wns.unwrap_or(Value::Null);
            }
            for k in [
                "name",
                "compression_policy",
                "context_budget",
                "egress_policy",
            ] {
                if let Some(v) = po.get(k) {
                    new[k] = v.clone();
                }
            }
            if !new["compression_policy"]
                .as_str()
                .is_some_and(|x| COMPRESSION_POLICIES.contains(&x))
            {
                return Err(ce("INVALID_REQUEST", "Неизвестная политика сжатия"));
            }
            if !new["egress_policy"]
                .as_str()
                .is_some_and(|e| ["hub_default", "local_only", "cloud_allowed"].contains(&e))
            {
                return Err(ce("INVALID_REQUEST", "Неизвестная политика передачи"));
            }
            let archived = po.get("archived").unwrap_or(&p["archived"]) == &json!(true);
            let mut row = w.get(T_PROF, pid)?.unwrap_or_default();
            row["revision"] = json!(gi(&row, "revision") + 1);
            row["name"] = json!(clip(&py_str(&new["name"]), 120));
            row["readable"] = json!(canonical(&new["readable"]));
            row["writable"] = if new["writable"].is_null() {
                Value::Null
            } else {
                json!(canonical(&new["writable"]))
            };
            row["compression_policy"] = new["compression_policy"].clone();
            row["context_budget"] = new["context_budget"].clone();
            row["egress_policy"] = new["egress_policy"].clone();
            row["archived"] = json!(archived as i64);
            row["updated"] = json!(now());
            w.put(T_PROF, pid, &row)?;
            let empty = vec![];
            let removed = p["readable"]
                .as_array()
                .unwrap_or(&empty)
                .iter()
                .filter(|x| !new["readable"].as_array().unwrap_or(&empty).contains(x))
                .count();
            if removed > 0 || archived || new["writable"] != p["writable"] {
                Self::bump_permission(w, &format!("profile_detach:{pid}"))?;
            }
            self.history(w, pid)?;
            Self::event(w, "profile_updated", pid, json!({"removed": removed}))?;
            Ok((
                self.profile_row(w, pid)?.unwrap_or_default(),
                removed > 0 || archived,
            ))
        })?;
        if detached {
            self.fence_profile(pid, "profile_sources_detached");
        }
        Ok(out)
    }

    // ---- привязки -----------------------------------------------------------------------------------------------

    fn binding(r: &impl Read, k: &Key) -> Result<Option<Value>, DbError> {
        r.get(T_BIND, &kstr(k))
    }

    pub fn key(node: &str, agent: &str, session: &str) -> CResult<Key> {
        let k = (
            clip(if node.is_empty() { WILDCARD } else { node }, 120),
            clip(if agent.is_empty() { WILDCARD } else { agent }, 120),
            clip(
                if session.is_empty() {
                    WILDCARD
                } else {
                    session
                },
                200,
            ),
        );
        if k.2 == WILDCARD {
            return Err(ce("INVALID_REQUEST", "Нужен идентификатор сессии"));
        }
        Ok(k)
    }

    fn bkey(b: &Value) -> Key {
        (
            gs(b, "node_id").into(),
            gs(b, "agent_id").into(),
            gs(b, "session_id").into(),
        )
    }

    fn new_binding(k: &Key, owner_scope: &str, pid: &str, prev: i64) -> Value {
        json!({"node_id": k.0, "agent_id": k.1, "session_id": k.2, "owner_scope": owner_scope, "profile_id": pid,
            "profile_revision": prev, "epoch": 1, "state": "active", "revision": 1, "updated": now(),
            "quiesced_by": null, "prior_state": null, "history_barrier": 0, "barrier_at": 0})
    }

    /// Самая точная привязка: (узел, агент, сессия) → (*, агент, сессия) → (*, *, сессия); нет — создаётся
    /// (*, агент, сессия) из умолчания узла или «как раньше».
    pub fn resolve_binding(
        &self,
        owner: &str,
        node: &str,
        agent: &str,
        session: &str,
        create: bool,
        exact_only: bool,
    ) -> CResult<Option<Value>> {
        let exact = Self::key(node, agent, session)?;
        let mut cands = vec![exact.clone()];
        if !exact_only {
            for k in [
                (WILDCARD.to_string(), exact.1.clone(), exact.2.clone()),
                (WILDCARD.into(), WILDCARD.into(), exact.2.clone()),
            ] {
                if !cands.contains(&k) {
                    cands.push(k);
                }
            }
        }
        let create_key = if exact_only {
            exact.clone()
        } else {
            (WILDCARD.into(), exact.1.clone(), exact.2.clone())
        };
        let us = format!("user:{owner}");
        let mut st = self.st();
        let found = self.r(|r| {
            for k in &cands {
                if let Some(b) = Self::binding(r, k)? {
                    return Ok(Some((k.clone(), b)));
                }
            }
            Ok(None)
        })?;
        if let Some((k, b)) = found {
            if gs(&b, "owner_scope") != us {
                return Err(ce(
                    "ACCESS_DENIED",
                    "Сессия принадлежит другому пользователю",
                ));
            }
            st.mirror
                .entry(k)
                .or_insert((gi(&b, "epoch"), gs(&b, "state").into()));
            return Ok(Some(b));
        }
        if !create {
            return Ok(None);
        }
        let b = self.w(|w| {
            if let Some(b) = Self::binding(w, &create_key)? {
                return Ok(b);
            }
            let def = w.get(T_NDEF, &format!("{}\u{1}{us}", exact.0))?;
            let mut pid = def
                .map(|d| gs(&d, "profile_id").to_string())
                .unwrap_or(LEGACY_PROFILE.into());
            let mut p = self.profile_row(w, &pid)?;
            if !Self::can_use(owner, p.as_ref()) {
                pid = LEGACY_PROFILE.into();
                p = self.profile_row(w, &pid)?;
            }
            let b = Self::new_binding(
                &create_key,
                &us,
                &pid,
                gi(&p.unwrap_or_default(), "revision"),
            );
            w.put(T_BIND, &kstr(&create_key), &b)?;
            Self::event(
                w,
                "binding_created",
                &format!("{}/{}/{}", create_key.0, create_key.1, create_key.2),
                json!({"profile": pid}),
            )?;
            Ok(b)
        })?;
        st.mirror
            .insert(create_key, (gi(&b, "epoch"), gs(&b, "state").into()));
        Ok(Some(b))
    }

    /// Ждать, пока привязка активна (не дольше switch_wait_s).
    fn wait_state(&self, k: &Key) -> CResult<Value> {
        let deadline =
            Instant::now() + Duration::from_secs(gi(&self.cfg(), "switch_wait_s").max(0) as u64);
        let mut st = self.st();
        loop {
            let Some(b) = self.r(|r| Self::binding(r, k))? else {
                return Err(ce("NOT_FOUND", "Привязка не найдена"));
            };
            st.mirror
                .insert(k.clone(), (gi(&b, "epoch"), gs(&b, "state").into()));
            match gs(&b, "state") {
                "paused" => return Err(ce("SWITCH_PAUSED", "Сессия приостановлена после неудачного переключения памяти; выберите профиль заново")),
                "active" => return Ok(b),
                _ => {}
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ce(
                    "SWITCH_IN_PROGRESS",
                    "Идёт переключение памяти; повторите запрос",
                ));
            }
            st = self
                .changed
                .wait_timeout(st, left.min(Duration::from_millis(500)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub fn wait_active(&self, b: &Value) -> CResult<Value> {
        self.wait_state(&Self::bkey(b))
    }

    /// Последний барьер строгой замены сессии: производные ходы старых эпох в новый промпт не попадают.
    pub fn history_barrier(
        &self,
        session: &str,
        agent: Option<&str>,
        owner_scope: Option<&str>,
    ) -> CResult<Value> {
        let sid = clip(session, 200);
        let rows = self.r(|r| r.scan(T_BIND))?;
        let mut bindings = Map::new();
        let (mut epoch, mut at) = (0i64, 0f64);
        for (_, b) in rows {
            if gs(&b, "session_id") != sid
                || agent.is_some_and(|a| gs(&b, "agent_id") != a && gs(&b, "agent_id") != WILDCARD)
                || owner_scope.is_some_and(|o| gs(&b, "owner_scope") != o)
            {
                continue;
            }
            let hb = gi(&b, "history_barrier");
            if hb == 0 {
                continue;
            }
            let bat = gf(&b, "barrier_at").unwrap_or(0.0);
            epoch = epoch.max(hb);
            at = at.max(bat);
            bindings.insert(
                binding_ref(&Self::bkey(&b)),
                json!({"epoch": hb, "at": b["barrier_at"]}),
            );
        }
        Ok(
            json!({"epoch": epoch, "at": if bindings.is_empty() { json!(0) } else { json!(at) }, "bindings": bindings}),
        )
    }

    pub fn get_binding(
        &self,
        owner: &str,
        node: &str,
        agent: &str,
        session: &str,
    ) -> CResult<Option<Value>> {
        let Some(mut b) = self.resolve_binding(owner, node, agent, session, false, false)? else {
            return Ok(None);
        };
        b["profile"] = self
            .r(|r| self.profile_row(r, gs(&b, "profile_id")))?
            .unwrap_or(Value::Null);
        Ok(Some(b))
    }

    pub fn set_node_default(&self, owner: &str, node: &Value, profile: &Value) -> CResult<Value> {
        let node_s = match node {
            Value::Null => String::new(),
            v => py_str(v),
        };
        if owner.is_empty() || !crate::util::truthy(Some(node)) || node_s == WILDCARD {
            return Err(ce("INVALID_REQUEST", "Нужны вход и узел"));
        }
        let nk = clip(&node_s, 120);
        let us = format!("user:{owner}");
        let key = format!("{nk}\u{1}{us}");
        self.w(|w| {
            if profile.is_null() {
                w.del(T_NDEF, &key)?;
                return Ok(json!({"node_id": node, "profile_id": null}));
            }
            let pid = py_str(profile);
            if !Self::can_use(owner, self.profile_row(w, &pid)?.as_ref()) {
                return Err(ce("NOT_FOUND", "Профиль недоступен"));
            }
            w.put(
                T_NDEF,
                &key,
                &json!({"node_id": nk, "owner_scope": us, "profile_id": profile, "updated": now()}),
            )?;
            Self::event(w, "node_default", &nk, json!({"profile": profile}))?;
            Ok(json!({"node_id": node, "profile_id": profile, "applies_to": "new_sessions_only"}))
        })
    }

    pub fn node_defaults(&self, owner: &str) -> CResult<Vec<Value>> {
        let us = format!("user:{owner}");
        let rows = self.r(|r| r.scan(T_NDEF))?;
        let mut v: Vec<Value> = rows
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| gs(r, "owner_scope") == us)
            .map(|r| json!({"node_id": r["node_id"], "profile_id": r["profile_id"], "updated": r["updated"]}))
            .collect();
        v.sort_by(|a, b| gs(a, "node_id").cmp(gs(b, "node_id")));
        Ok(v)
    }

    /// Профиль, читаемые пары и пространство записи привязки.
    pub fn effective(
        &self,
        owner: &str,
        b: &Value,
        allow_shared: bool,
    ) -> CResult<(Value, Vec<Ns>, Option<Ns>)> {
        let p = self.r(|r| self.profile_row(r, gs(b, "profile_id")))?;
        if !Self::can_use(owner, p.as_ref()) {
            return Err(ce("ACCESS_DENIED", "Профиль привязки больше недоступен")
                .with("binding", b["profile_id"].clone()));
        }
        let mut p = p.unwrap_or_default();
        if gi(&p, "revision") != gi(b, "profile_revision") {
            let hist = self.r(|r| {
                r.get(
                    T_HIST,
                    &format!("{}\u{1}{}", gs(&p, "id"), ikey(gi(b, "profile_revision"))),
                )
            })?;
            if let Some(h) = hist {
                let old: Value = serde_json::from_str(gs(&h, "body")).unwrap_or(json!({}));
                let cur = p["readable"].as_array().cloned().unwrap_or_default();
                let kept: Vec<Value> = old["readable"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|x| cur.contains(x))
                    .collect();
                p["readable"] = json!(kept);
                p["writable"] = if old["writable"] == p["writable"] {
                    old["writable"].clone()
                } else {
                    Value::Null
                };
            }
        }
        let (readable, target) =
            resolve_namespaces(owner, &p["readable"], &p["writable"], allow_shared);
        Ok((p, readable, target))
    }

    // ---- снимки -------------------------------------------------------------------------------------------------

    pub fn snapshot(
        &self,
        owner: &str,
        items: &[Value],
        packet_text: &str,
        profile: &Value,
    ) -> CResult<Value> {
        let items: Vec<&Value> = items
            .iter()
            .filter(|i| i.get("id").is_some_and(|v| crate::util::truthy(Some(v))))
            .collect();
        let ordered: Vec<Value> = items.iter().map(|i| i["id"].clone()).collect();
        let mut revs = Map::new();
        for i in &items {
            revs.insert(
                py_str(&i["id"]),
                i.get("rev").cloned().unwrap_or(Value::Null),
            );
        }
        let sid = uid("s_", 20);
        let h = crate::memory_compact::digest(packet_text);
        let perm = self.w(|w| {
            let perm = Self::perm_in(w)?;
            w.put(T_SNAP, &sid, &json!({"id": sid, "profile_id": profile["id"], "profile_revision": profile["revision"],
                "owner_scope": format!("user:{owner}"), "source_revisions": canonical(&Value::Object(revs.clone())),
                "ordered_record_ids": canonical(&json!(ordered)), "content_hash": h, "permission_revision": perm, "created_at": now()}))?;
            Ok(perm)
        })?;
        Ok(
            json!({"id": sid, "profile_id": profile["id"], "profile_revision": profile["revision"], "source_revisions": revs,
            "ordered_record_ids": ordered, "content_hash": h, "permission_revision": perm}),
        )
    }

    pub fn get_snapshot(&self, owner: &str, sid: &str) -> CResult<Value> {
        let row = self
            .r(|r| r.get(T_SNAP, sid))?
            .filter(|r| gs(r, "owner_scope") == format!("user:{owner}"));
        let Some(mut row) = row else {
            return Err(ce("NOT_FOUND", "Снимок недоступен"));
        };
        row["source_revisions"] =
            serde_json::from_str(gs(&row, "source_revisions")).unwrap_or(json!({}));
        row["ordered_record_ids"] =
            serde_json::from_str(gs(&row, "ordered_record_ids")).unwrap_or(json!([]));
        if let Some(o) = row.as_object_mut() {
            o.shift_remove("owner_scope");
        }
        Ok(row)
    }

    // ---- исполнения ---------------------------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        &self,
        owner: &str,
        binding: &Value,
        snapshot: Option<&Value>,
        target: Option<(String, String)>,
        node: Option<&str>,
        expected_epoch: Option<i64>,
    ) -> CResult<Arc<Execution>> {
        let key = Self::bkey(binding);
        let b = self.wait_state(&key)?;
        if expected_epoch.is_some_and(|e| e != gi(&b, "epoch")) {
            return Err(ce(
                "STALE_EPOCH",
                "Память сессии переключилась во время подготовки; повторите запрос",
            ));
        }
        if let Some(s) = snapshot {
            if s["profile_id"] != b["profile_id"] || s["profile_revision"] != b["profile_revision"]
            {
                return Err(ce(
                    "STALE_EPOCH",
                    "Профиль сессии изменился во время подготовки; повторите запрос",
                ));
            }
        }
        let eid = uid("x_", 20);
        let t = now();
        let ex = Arc::new(Execution {
            id: eid.clone(),
            owner: owner.into(),
            epoch: gi(&b, "epoch"),
            snapshot_id: snapshot
                .and_then(|s| s.get("id"))
                .and_then(Value::as_str)
                .map(String::from),
            record_ids: snapshot
                .and_then(|s| s.get("ordered_record_ids"))
                .and_then(Value::as_array)
                .map(|a| a.iter().map(py_str).collect())
                .unwrap_or_default(),
            cancel: Arc::new(AtomicBool::new(false)),
            binding_key: key.clone(),
            target,
            profile_id: gs(&b, "profile_id").into(),
            node: node.map(String::from),
            created: t,
            st: Mutex::new(ExState {
                status: "running".into(),
                sequence: 0,
                boundary: 0,
                lease_until: None,
                reason: String::new(),
            }),
        });
        let mut st = self.st();
        self.w(|w| {
            w.put(T_EXEC, &eid, &json!({"id": eid, "node_id": key.0, "agent_id": key.1, "session_id": key.2,
                "owner_scope": format!("user:{owner}"), "epoch": ex.epoch, "snapshot_id": ex.snapshot_id,
                "execution_profile_id": "", "model_fingerprint": "", "status": "running", "output_sequence": 0,
                "committed_output_boundary": 0, "created": t, "updated": t, "error": "", "lease_until": null, "completed_in_epoch": 0}))?;
            Ok(())
        })?;
        st.running.push(ex.clone());
        Ok(ex)
    }

    pub fn execution(&self, eid: &str) -> Option<Arc<Execution>> {
        let st = self.st();
        st.running
            .iter()
            .chain(st.recent.iter())
            .find(|e| e.id == eid)
            .cloned()
    }

    /// Быстрая проверка куска вывода по зеркалу эпох: метаданные потока или `None` (кусок отбрасывается).
    pub fn admit_output(&self, ex: &Execution) -> Option<Value> {
        let st = self.st();
        let m = st.mirror.get(&ex.binding_key);
        let mut s = ex.s();
        if s.status != "running"
            || m.is_none_or(|(e, state)| {
                *e != ex.epoch || (state != "active" && state != "quiescing_tools")
            })
        {
            return None;
        }
        if s.lease_until.is_some_and(|l| now() > l) {
            s.status = "fenced".into();
            s.reason = "lease_expired".into();
            return None;
        }
        s.sequence += 1;
        Some(json!({"execution_id": ex.id, "epoch": ex.epoch, "sequence": s.sequence}))
    }

    /// Проверка внутри транзакции записи памяти (`MemoryStore::put(guard=...)`).
    pub fn memory_guard(ex: &Execution, w: &Tx<'_>) -> CResult<()> {
        let Some(e) = w.get(T_EXEC, &ex.id)? else {
            return Err(ce(
                "STALE_EPOCH",
                "Запись памяти от неизвестного исполнения отклонена",
            ));
        };
        let Some(b) = w.get(
            T_BIND,
            &format!(
                "{}\u{1}{}\u{1}{}",
                gs(&e, "node_id"),
                gs(&e, "agent_id"),
                gs(&e, "session_id")
            ),
        )?
        else {
            return Err(ce(
                "STALE_EPOCH",
                "Запись памяти от неизвестного исполнения отклонена",
            ));
        };
        let status = ex.s().status.clone();
        let ok = |x: &str| x == "running" || x == "completed";
        if !ok(gs(&e, "status")) || !ok(&status) {
            return Err(ce(
                "EXECUTION_FENCED",
                "Исполнение остановлено; запись отклонена",
            ));
        }
        if gi(&b, "epoch") != ex.epoch
            && !(gs(&e, "status") == "completed" && gi(&e, "completed_in_epoch") != 0)
        {
            return Err(ce(
                "STALE_EPOCH",
                "Запись памяти от устаревшей эпохи отклонена",
            ));
        }
        if gi(&b, "epoch") == ex.epoch && gs(&b, "state") == "paused" {
            return Err(ce(
                "SWITCH_PAUSED",
                "Сессия приостановлена; запись отклонена",
            ));
        }
        if gf(&e, "lease_until").is_some_and(|l| now() > l) {
            return Err(ce("LEASE_EXPIRED", "Срок допуска истёк; запись отклонена"));
        }
        if !ex.record_ids.is_empty()
            && crate::memory_store::tombstoned_since(w, &ex.record_ids, ex.created)? > 0
        {
            return Err(ce(
                "EXECUTION_FENCED",
                "Источник снимка удалён после начала ответа; запись отклонена",
            ));
        }
        Ok(())
    }

    pub fn finish(&self, ex: &Arc<Execution>, status: &str, boundary: Option<i64>, error: &str) {
        let mut st = self.st();
        let (fin, seq, bound, reason) = {
            let mut s = ex.s();
            if let Some(b) = boundary {
                s.boundary = b.max(0);
            }
            if s.status == "running" {
                s.status = status.into();
            }
            (s.status.clone(), s.sequence, s.boundary, s.reason.clone())
        };
        let in_epoch = fin == "completed"
            && st
                .mirror
                .get(&ex.binding_key)
                .is_some_and(|(e, _)| *e == ex.epoch);
        let err = clip(if error.is_empty() { &reason } else { error }, 300);
        let _ = self.w(|w| {
            if let Some(mut r) = w.get(T_EXEC, &ex.id)? {
                r["status"] = json!(fin);
                r["output_sequence"] = json!(seq);
                r["committed_output_boundary"] = json!(bound);
                r["updated"] = json!(now());
                r["error"] = json!(err);
                r["completed_in_epoch"] = json!(in_epoch as i64);
                w.put(T_EXEC, &ex.id, &r)?;
            }
            Ok(())
        });
        st.running.retain(|e| e.id != ex.id);
        st.recent.retain(|e| e.id != ex.id);
        st.recent.push(ex.clone());
        if st.recent.len() > 500 {
            let n = st.recent.len() - 500;
            st.recent.drain(..n);
        }
        self.changed.notify_all();
    }

    fn fence(&self, ex: &Execution, reason: &str) {
        {
            let mut s = ex.s();
            if s.status == "running" {
                s.status = "fenced".into();
                s.reason = reason.into();
                ex.cancel.store(true, Ordering::SeqCst);
            }
        }
        let _ = self.w(|w| {
            if let Some(mut r) = w.get(T_EXEC, &ex.id)? {
                if gs(&r, "status") == "running" {
                    r["status"] = json!("fenced");
                    r["error"] = json!(reason);
                    r["updated"] = json!(now());
                    w.put(T_EXEC, &ex.id, &r)?;
                    Self::event(w, "execution_fenced", &ex.id, json!({"reason": reason}))?;
                }
            }
            Ok(())
        });
    }

    /// Слушатель памяти: исполнения, чей снимок использовал удалённый источник, останавливаются.
    pub fn on_records_removed(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let victims: Vec<Arc<Execution>> = self
            .st()
            .running
            .iter()
            .filter(|e| e.record_ids.iter().any(|r| ids.contains(r)))
            .cloned()
            .collect();
        if victims.is_empty() && !self.enabled() {
            return;
        }
        let _ = self.w(|w| Ok(Self::bump_permission(w, "source_removed")?));
        for ex in victims {
            self.fence(&ex, "source_removed");
        }
    }

    fn fence_profile(&self, pid: &str, reason: &str) {
        let keys: Vec<Key> = self
            .r(|r| r.scan(T_BIND))
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, b)| gs(b, "profile_id") == pid)
            .map(|(_, b)| Self::bkey(&b))
            .collect();
        let running: Vec<Arc<Execution>> = self.st().running.clone();
        for ex in running {
            if keys.contains(&ex.binding_key) {
                self.fence(&ex, reason);
            }
        }
    }

    // ---- журнал действий ----------------------------------------------------------------------------------------

    fn tool_find(r: &impl Read, owner_scope: &str, lid: &str) -> Result<Option<Value>, DbError> {
        Ok(r.scan(T_TOOL)?
            .into_iter()
            .map(|(_, v)| v)
            .find(|o| gs(o, "owner_scope") == owner_scope && gs(o, "logical_action_id") == lid))
    }

    /// Журнал отправки действия вместе с проверкой эпохи → ("dispatch", op) или ("replay", op).
    pub fn tool_begin(
        &self,
        ex: &Execution,
        lid: &str,
        tool: &str,
    ) -> CResult<(&'static str, Value)> {
        if lid.is_empty() || lid.chars().count() > 200 {
            return Err(ce("INVALID_REQUEST", "Нужен logical_action_id"));
        }
        let us = format!("user:{}", ex.owner);
        let idem = digest(&json!(["bfctl.tool", ex.owner, lid]));
        let (exst, lease) = {
            let s = ex.s();
            (s.status.clone(), s.lease_until)
        };
        self.w(|w| {
            let existing = Self::tool_find(w, &us, lid)?;
            if let Some(op) = &existing {
                if gs(op, "status") == "succeeded" {
                    return Ok(("replay", op.clone()));
                }
                if ["unknown", "needs_reconciliation"].contains(&gs(op, "status")) || gs(op, "reconciliation_status") == "needed" {
                    return Err(ce("NEEDS_RECONCILIATION", "Результат прошлого действия неизвестен; нужна сверка, повтор запрещён").with("operation", op["id"].clone()));
                }
                if gs(op, "status") == "dispatched" {
                    return Err(ce("NEEDS_RECONCILIATION", "Действие уже выполняется").with("operation", op["id"].clone()));
                }
            }
            let row = w.get(T_EXEC, &ex.id)?;
            let ok = |x: &str| x == "running" || x == "completed";
            if !ok(&exst) || !row.as_ref().is_some_and(|r| ok(gs(r, "status"))) {
                return Err(ce("EXECUTION_FENCED", "Исполнение остановлено: новые действия не запускаются"));
            }
            if lease.is_some_and(|l| now() > l) {
                return Err(ce("LEASE_EXPIRED", "Срок допуска истёк; действие не запускается"));
            }
            let b = Self::binding(w, &ex.binding_key)?.unwrap_or_default();
            if gi(&b, "epoch") != ex.epoch {
                return Err(ce("STALE_EPOCH", "Действие от устаревшей эпохи отклонено"));
            }
            if let Some(node) = &ex.node {
                if ex.binding_key.0 == WILDCARD && Self::binding(w, &(node.clone(), ex.binding_key.1.clone(), ex.binding_key.2.clone()))?.is_some() {
                    return Err(ce("STALE_EPOCH", "Для этого узла сессия переключена отдельно; действие отклонено"));
                }
            }
            if gs(&b, "state") != "active" {
                return Err(ce("SWITCH_IN_PROGRESS", "Идёт переключение памяти: новые действия не запускаются"));
            }
            let t = now();
            let op_id = if let Some(mut op) = existing {
                op["status"] = json!("dispatched");
                op["origin_execution_id"] = json!(ex.id);
                op["origin_epoch"] = json!(ex.epoch);
                op["attempts"] = json!(gi(&op, "attempts") + 1);
                op["updated"] = json!(t);
                let id = gs(&op, "id").to_string();
                w.put(T_TOOL, &id, &op)?;
                id
            } else {
                let id = uid("t_", 20);
                w.put(T_TOOL, &id, &json!({"id": id, "logical_action_id": lid, "idempotency_key": idem, "origin_execution_id": ex.id,
                    "origin_epoch": ex.epoch, "owner_scope": us, "tool": clip(tool, 120), "status": "dispatched", "receipt": null,
                    "reconciliation_status": "not_needed", "attempts": 1, "created": t, "updated": t}))?;
                id
            };
            Self::event(w, "tool_dispatched", &op_id, json!({"epoch": ex.epoch}))?;
            Ok(("dispatch", w.get(T_TOOL, &op_id)?.unwrap_or_default()))
        })
    }

    pub fn tool_complete(
        &self,
        op_id: &str,
        outcome: &str,
        receipt: Option<&Value>,
    ) -> CResult<Value> {
        if !["succeeded", "failed", "unknown"].contains(&outcome) {
            return Err(ce(
                "INVALID_REQUEST",
                "outcome: succeeded, failed или unknown",
            ));
        }
        self.w(|w| {
            let Some(mut op) = w.get(T_TOOL, op_id)? else {
                return Err(ce("NOT_FOUND", "Операция не найдена"));
            };
            let status = if outcome == "unknown" {
                "needs_reconciliation"
            } else {
                outcome
            };
            op["status"] = json!(status);
            op["receipt"] = receipt.map(|r| json!(canonical(r))).unwrap_or(Value::Null);
            op["reconciliation_status"] = json!(if outcome == "unknown" {
                "needed"
            } else {
                "not_needed"
            });
            op["updated"] = json!(now());
            w.put(T_TOOL, op_id, &op)?;
            let cur = match w.get(T_EXEC, gs(&op, "origin_execution_id"))? {
                Some(e) => w
                    .get(
                        T_BIND,
                        &format!(
                            "{}\u{1}{}\u{1}{}",
                            gs(&e, "node_id"),
                            gs(&e, "agent_id"),
                            gs(&e, "session_id")
                        ),
                    )?
                    .map(|b| gi(&b, "epoch")),
                None => None,
            };
            let late = cur.is_some_and(|e| e != gi(&op, "origin_epoch"));
            Self::event(w, &format!("tool_{status}"), op_id, json!({"late": late}))?;
            op["late_result"] = json!(late);
            Ok(op)
        })
    }

    pub fn tool_reconcile(
        &self,
        owner: &str,
        op_id: &str,
        outcome: &Value,
        receipt: Option<&Value>,
    ) -> CResult<Value> {
        let outcome = outcome
            .as_str()
            .filter(|o| *o == "succeeded" || *o == "failed")
            .ok_or_else(|| ce("INVALID_REQUEST", "Сверка: succeeded или failed"))?;
        self.w(|w| {
            let Some(mut op) = w
                .get(T_TOOL, op_id)?
                .filter(|o| gs(o, "owner_scope") == format!("user:{owner}"))
            else {
                return Err(ce("NOT_FOUND", "Операция не найдена"));
            };
            if gs(&op, "status") != "needs_reconciliation" {
                return Err(ce("INVALID_REQUEST", "Сверка не требуется"));
            }
            op["status"] = json!(outcome);
            if let Some(r) = receipt.filter(|r| !r.is_null()) {
                op["receipt"] = json!(canonical(r));
            }
            op["reconciliation_status"] = json!("reconciled");
            op["updated"] = json!(now());
            w.put(T_TOOL, op_id, &op)?;
            Self::event(w, "tool_reconciled", op_id, json!({"outcome": outcome}))?;
            Ok(op)
        })
    }

    pub fn tool_ops(&self, owner: &str, status: &Value, limit: i64) -> CResult<Vec<Value>> {
        let us = format!("user:{owner}");
        let status = if crate::util::truthy(Some(status)) {
            Some(py_str(status))
        } else {
            None
        };
        let mut v: Vec<Value> = self
            .r(|r| r.scan(T_TOOL))?
            .into_iter()
            .map(|(_, o)| o)
            .filter(|o| {
                gs(o, "owner_scope") == us && status.as_ref().is_none_or(|s| gs(o, "status") == s)
            })
            .collect();
        v.sort_by(|a, b| {
            gf(b, "updated")
                .unwrap_or(0.0)
                .total_cmp(&gf(a, "updated").unwrap_or(0.0))
        });
        v.truncate(limit.clamp(1, 500) as usize);
        Ok(v)
    }

    // ---- переключение -------------------------------------------------------------------------------------------

    fn sw_find(r: &impl Read, us: &str, rid: &str) -> Result<Option<Value>, DbError> {
        Ok(r.scan(T_SW)?
            .into_iter()
            .map(|(_, v)| v)
            .find(|o| gs(o, "owner_scope") == us && gs(o, "request_id") == rid))
    }

    /// Регистрация по request_id (идемпотентно): новая операция в состоянии REQUESTED или прежняя.
    pub fn request_switch(&self, owner: &str, req: &Value, allow_shared: bool) -> CResult<Value> {
        if owner.is_empty() {
            return Err(ce("ACCESS_DENIED", "Нужен вход"));
        }
        if !req.is_object() {
            return Err(ce("INVALID_REQUEST", "Неверный запрос"));
        }
        let rid = match req.get("request_id").and_then(Value::as_str) {
            Some(r) if !r.is_empty() && r.chars().count() <= 120 => r.to_string(),
            _ => return Err(ce("INVALID_REQUEST", "Нужен request_id")),
        };
        let us = format!("user:{owner}");
        if let Some(old) = self.r(|r| Self::sw_find(r, &us, &rid))? {
            return Ok(Self::op_public(&old, true));
        }
        let s = |k: &str| {
            req.get(k)
                .filter(|v| crate::util::truthy(Some(v)))
                .map(py_str)
                .unwrap_or_default()
        };
        let key = Self::key(&s("node_id"), &s("agent_id"), &s("session_id"))?;
        let expected = match req.get("expected_epoch") {
            Some(v) if v.is_i64() && v.as_i64().unwrap_or(0) >= 1 => v.as_i64().unwrap_or(1),
            _ => return Err(ce("INVALID_REQUEST", "Нужна expected_epoch")),
        };
        let target = match req.get("target_profile") {
            Some(v) if crate::util::truthy(Some(v)) => v.clone(),
            _ => json!({}),
        };
        let Some(tid) = target
            .get("id")
            .and_then(Value::as_str)
            .filter(|_| target.is_object())
        else {
            return Err(ce("INVALID_REQUEST", "Нужен target_profile.id"));
        };
        let trev = target.get("revision").cloned().unwrap_or(Value::Null);
        if !trev.is_null() && !(trev.is_i64() && trev.as_i64().unwrap_or(0) >= 1) {
            return Err(ce("INVALID_REQUEST", "Неверная ревизия профиля"));
        }
        let scope = req.get("scope").cloned().unwrap_or(json!("session"));
        let scope = scope.as_str().unwrap_or("");
        if !(scope == "session" || scope == "node") || (scope == "node" && key.0 == WILDCARD) {
            return Err(ce(
                "INVALID_REQUEST",
                "scope: session или node (для node нужен node_id)",
            ));
        }
        let operation = req.get("operation").cloned().unwrap_or(json!("replace"));
        let apply = req.get("apply").cloned().unwrap_or(json!("after_step"));
        let carry = match req.get("carry_over") {
            Some(v) if crate::util::truthy(Some(v)) => v.clone(),
            _ => json!({"mode": "none"}),
        };
        if !operation
            .as_str()
            .is_some_and(|o| ["replace", "attach", "detach"].contains(&o))
            || !apply
                .as_str()
                .is_some_and(|a| ["after_step", "interrupt_restart"].contains(&a))
        {
            return Err(ce(
                "INVALID_REQUEST",
                "operation: replace/attach/detach; apply: after_step/interrupt_restart",
            ));
        }
        let co = carry.as_object();
        if !co.is_some_and(|o| {
            o.get("mode")
                .and_then(Value::as_str)
                .is_some_and(|m| m == "none" || m == "allowlist")
                && o.keys()
                    .all(|k| ["mode", "sources", "history"].contains(&k.as_str()))
        }) {
            return Err(ce("INVALID_REQUEST", "carry_over.mode: none или allowlist"));
        }
        let mut carry = carry;
        if carry["mode"] == json!("none") && crate::util::truthy(carry.get("history")) {
            return Err(ce(
                "INVALID_REQUEST",
                "Перенос истории возможен только в режиме allowlist",
            ));
        }
        if carry["mode"] == json!("allowlist") {
            let sources = match carry.get("sources") {
                Some(v) if crate::util::truthy(Some(v)) => v.clone(),
                _ => json!([]),
            };
            let list = sources.as_array();
            if !list.is_some_and(|l| l.len() <= 32)
                || (list.is_some_and(|l| l.is_empty())
                    && carry.get("history") != Some(&json!(true)))
            {
                return Err(ce(
                    "INVALID_REQUEST",
                    "allowlist: перечислите источники (до 32) и/или history: true",
                ));
            }
            if carry.get("history").is_some_and(|h| !h.is_boolean()) {
                return Err(ce("INVALID_REQUEST", "history: нужен boolean"));
            }
            let srcs = list
                .into_iter()
                .flatten()
                .map(ns)
                .collect::<CResult<Vec<_>>>()?;
            carry = json!({"mode": "allowlist", "sources": srcs, "history": carry.get("history") == Some(&json!(true))});
        }
        let mut created = false;
        let b = self.resolve_binding(
            owner,
            &key.0,
            &key.1,
            &key.2,
            scope == "session",
            scope == "node",
        )?;
        let b = match b {
            Some(b) => b,
            None => {
                let base = self
                    .resolve_binding(owner, &key.0, &key.1, &key.2, true, false)?
                    .unwrap_or_default();
                self.w(|w| {
                    if Self::binding(w, &key)?.is_none() {
                        let nb = Self::new_binding(
                            &key,
                            &us,
                            gs(&base, "profile_id"),
                            gi(&base, "profile_revision"),
                        );
                        w.put(T_BIND, &kstr(&key), &nb)?;
                        Self::event(
                            w,
                            "binding_created",
                            &binding_ref(&key),
                            json!({"profile": base["profile_id"], "scope": "node"}),
                        )?;
                        created = true;
                    }
                    Ok(Self::binding(w, &key)?.unwrap_or_default())
                })?
            }
        };
        let key = Self::bkey(&b);
        let oid = uid("w_", 20);
        self.w(|w| {
            if let Some(race) = Self::sw_find(w, &us, &rid)? {
                return Ok(Self::op_public(&race, true));
            }
            let t = now();
            w.put(T_SW, &oid, &json!({"id": oid, "request_id": rid, "owner_scope": us, "node_id": key.0, "agent_id": key.1,
                "session_id": key.2, "expected_epoch": expected, "target_profile_id": tid, "target_profile_revision": trev,
                "operation": operation, "apply_mode": apply, "carry_over": canonical(&carry), "state": "REQUESTED", "error": "",
                "committed_epoch": null, "allow_shared": allow_shared as i64, "created": t, "updated": t,
                "detail": canonical(&json!({"created_binding": created}))}))?;
            Self::event(w, "switch_requested", &oid, json!({"binding": format!("{}/{}/{}", key.0, key.1, key.2)}))?;
            Ok(Self::op_public(&w.get(T_SW, &oid)?.unwrap_or_default(), false))
        })
    }

    fn op_public(op: &Value, repeated: bool) -> Value {
        let mut op = op.clone();
        if let Some(s) = op.get("carry_over").and_then(Value::as_str) {
            op["carry_over"] = serde_json::from_str(s).unwrap_or(Value::Null);
        }
        op["detail"] = match op.get("detail").and_then(Value::as_str) {
            Some(s) if !s.is_empty() => serde_json::from_str(s).unwrap_or(json!({})),
            _ => json!({}),
        };
        if let Some(o) = op.as_object_mut() {
            o.shift_remove("owner_scope");
            o.shift_remove("allow_shared");
        }
        let stage = match gs(&op, "state") {
            "COMMITTED" | "ACTIVATING" => "committed",
            "ACTIVE" => "active",
            "FAILED_PRECOMMIT" => "failed",
            "PAUSED_POSTCOMMIT" => "paused",
            _ => "accepted",
        };
        op["stage"] = json!(stage);
        op["accepted"] = json!(true);
        op["committed"] = json!(["committed", "active", "paused"].contains(&stage));
        op["active"] = json!(stage == "active");
        if repeated {
            op["repeated_request"] = json!(true);
        }
        op
    }

    pub fn get_switch(&self, owner: &str, oid: &str) -> CResult<Value> {
        let row = self
            .r(|r| r.get(T_SW, oid))?
            .filter(|o| gs(o, "owner_scope") == format!("user:{owner}"));
        row.map(|r| Self::op_public(&r, false))
            .ok_or_else(|| ce("NOT_FOUND", "Операция не найдена"))
    }

    fn set_op(
        w: &mut Tx<'_>,
        oid: &str,
        state: &str,
        error: &str,
        detail: Value,
    ) -> Result<(), DbError> {
        if let Some(mut op) = w.get(T_SW, oid)? {
            let mut merged: Value = serde_json::from_str(gs(&op, "detail")).unwrap_or(json!({}));
            if let (Some(m), Some(d)) = (merged.as_object_mut(), detail.as_object()) {
                for (k, v) in d {
                    m.insert(k.clone(), v.clone());
                }
            }
            op["state"] = json!(state);
            op["error"] = json!(clip(error, 300));
            op["detail"] = json!(canonical(&merged));
            op["updated"] = json!(now());
            w.put(T_SW, oid, &op)?;
        }
        Self::event(
            w,
            &format!("switch_{}", state.to_lowercase()),
            oid,
            json!({"error": clip(error, 120)}),
        )
    }

    fn fail_precommit(
        &self,
        oid: &str,
        key: Option<&Key>,
        code: &str,
        message: &str,
    ) -> CResult<Value> {
        let mut st = self.st();
        let (owner, b) = self.w(|w| {
            let op = w.get(T_SW, oid)?.unwrap_or_default();
            if let Some(k) = key {
                if let Some(mut b) = Self::binding(w, k)? {
                    if ["quiescing", "quiescing_tools"].contains(&gs(&b, "state"))
                        && gi(&b, "epoch") == gi(&op, "expected_epoch")
                        && gs(&b, "quiesced_by") == oid
                    {
                        let prior = b
                            .get("prior_state")
                            .and_then(Value::as_str)
                            .unwrap_or("active")
                            .to_string();
                        b["state"] = json!(prior);
                        b["quiesced_by"] = Value::Null;
                        w.put(T_BIND, &kstr(k), &b)?;
                    }
                }
            }
            let detail: Value = serde_json::from_str(gs(&op, "detail")).unwrap_or(json!({}));
            if detail.get("created_binding") == Some(&json!(true)) && gi(&op, "expected_epoch") == 1
            {
                let ok = Self::bkey(&op);
                if let Some(b) = Self::binding(w, &ok)? {
                    if gi(&b, "epoch") == 1 && gs(&b, "state") == "active" {
                        w.del(T_BIND, &kstr(&ok))?;
                    }
                }
            }
            Self::set_op(
                w,
                oid,
                "FAILED_PRECOMMIT",
                &format!("{code}: {message}"),
                json!({"code": code}),
            )?;
            let b = match key {
                Some(k) => Self::binding(w, k)?,
                None => None,
            };
            Ok((
                gs(&op, "owner_scope")
                    .trim_start_matches("user:")
                    .to_string(),
                (b, Self::bkey(&op), detail),
            ))
        })?;
        let (bv, okey, detail) = b;
        if detail.get("created_binding") == Some(&json!(true)) {
            st.mirror.remove(&okey);
        }
        if let (Some(k), Some(bv)) = (key, bv) {
            st.mirror
                .insert(k.clone(), (gi(&bv, "epoch"), gs(&bv, "state").into()));
        }
        self.changed.notify_all();
        drop(st);
        self.get_switch(&owner, oid)
    }

    /// Довести операцию до конечного состояния. Можно звать повторно после сбоя.
    pub fn process_switch(&self, oid: &str) -> CResult<Value> {
        let Some(op) = self.r(|r| r.get(T_SW, oid))? else {
            return Err(ce("NOT_FOUND", "Операция не найдена"));
        };
        let owner = gs(&op, "owner_scope")
            .trim_start_matches("user:")
            .to_string();
        let key = Self::bkey(&op);
        let state = gs(&op, "state");
        if TERMINAL_SWITCH.contains(&state) {
            return Ok(Self::op_public(&op, false));
        }
        if state == "COMMITTED" || state == "ACTIVATING" {
            return self.activate(&op, &owner, &key);
        }
        let cfg = self.cfg();
        let (b, target) = self.w(|w| {
            Self::set_op(w, oid, "PREPARING", "", json!({}))?;
            Ok((
                Self::binding(w, &key)?,
                self.profile_row(w, gs(&op, "target_profile_id"))?,
            ))
        })?;
        let expected = gi(&op, "expected_epoch");
        let Some(b) = b else {
            return self.fail_precommit(oid, None, "NOT_FOUND", "Привязка сессии не найдена");
        };
        if gs(&b, "owner_scope") != gs(&op, "owner_scope") {
            return self.fail_precommit(
                oid,
                None,
                "ACCESS_DENIED",
                "Сессия принадлежит другому пользователю",
            );
        }
        if gi(&b, "epoch") != expected {
            return self.fail_precommit(
                oid,
                None,
                "STALE_EPOCH",
                &format!("Ожидаемая эпоха {}, текущая {}", expected, gi(&b, "epoch")),
            );
        }
        if !Self::can_use(&owner, target.as_ref()) {
            return self.fail_precommit(oid, None, "ACCESS_DENIED", "Целевой профиль недоступен");
        }
        let target = target.unwrap_or_default();
        if !op["target_profile_revision"].is_null()
            && gi(&target, "revision") != gi(&op, "target_profile_revision")
        {
            return self.fail_precommit(oid, None, "STALE_EPOCH", "Ревизия профиля изменилась");
        }
        let (readable, _) = resolve_namespaces(
            &owner,
            &target["readable"],
            &target["writable"],
            gi(&op, "allow_shared") != 0,
        );
        let carry: Value =
            serde_json::from_str(gs(&op, "carry_over")).unwrap_or(json!({"mode": "none"}));
        if carry["mode"] == json!("allowlist")
            && carry["sources"].as_array().is_some_and(|a| !a.is_empty())
        {
            let (allowed, _) = resolve_namespaces(&owner, &carry["sources"], &Value::Null, false);
            let n = carry["sources"].as_array().map_or(0, Vec::len);
            if allowed.len() != n
                || allowed.iter().any(|x| {
                    !readable.contains(x) && !readable.contains(&(x.0.clone(), WILDCARD.into()))
                })
            {
                return self.fail_precommit(
                    oid,
                    None,
                    "ACCESS_DENIED",
                    "Перенос разрешён только из источников целевого профиля",
                );
            }
        }
        let after = gs(&op, "apply_mode") == "after_step";
        let qstate = if after {
            "quiescing_tools"
        } else {
            "quiescing"
        };
        {
            let mut st = self.st();
            let n = self.w(|w| {
                let Some(mut b) = Self::binding(w, &key)? else {
                    return Ok(false);
                };
                if gi(&b, "epoch") != expected || !["active", "paused"].contains(&gs(&b, "state")) {
                    return Ok(false);
                }
                b["prior_state"] = b["state"].clone();
                b["state"] = json!(qstate);
                b["quiesced_by"] = json!(oid);
                w.put(T_BIND, &kstr(&key), &b)?;
                Self::set_op(w, oid, "QUIESCING", "", json!({"prepared": false}))?;
                Ok(true)
            })?;
            if !n {
                drop(st);
                let cur = self.r(|r| Self::binding(r, &key))?;
                let code = match &cur {
                    Some(c) if gi(c, "epoch") != expected => "STALE_EPOCH",
                    Some(c) if gs(c, "state") == "paused" => "SWITCH_PAUSED",
                    _ => "SWITCH_IN_PROGRESS",
                };
                return self.fail_precommit(
                    oid,
                    Some(&key),
                    code,
                    "Привязка уже переключается или изменилась",
                );
            }
            st.mirror.insert(key.clone(), (expected, qstate.into()));
            self.changed.notify_all();
        }
        let old: Vec<Arc<Execution>> = self
            .st()
            .running
            .iter()
            .filter(|ex| {
                (ex.binding_key == key && ex.epoch == expected)
                    || (key.0 != WILDCARD
                        && ex.node.as_deref() == Some(key.0.as_str())
                        && ex.binding_key != key
                        && ex.binding_key.2 == key.2
                        && (ex.binding_key.1 == key.1 || ex.binding_key.1 == WILDCARD))
            })
            .cloned()
            .collect();
        match self.quiesce_and_commit(oid, &op, &owner, &key, &cfg, &target, &carry, &old) {
            Ok(v) => Ok(v),
            Err(e) if e.code == "STORAGE" => self.fail_precommit(
                oid,
                Some(&key),
                "NODE_UNAVAILABLE",
                "Сбой переключения: storage",
            ),
            Err(e) => Err(e),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn quiesce_and_commit(
        &self,
        oid: &str,
        op: &Value,
        owner: &str,
        key: &Key,
        cfg: &Value,
        target: &Value,
        carry: &Value,
        old: &[Arc<Execution>],
    ) -> CResult<Value> {
        let running = |o: &[Arc<Execution>]| o.iter().any(|e| e.s().status == "running");
        if gs(op, "apply_mode") == "after_step" && !old.is_empty() {
            let deadline =
                Instant::now() + Duration::from_secs(gi(cfg, "quiesce_timeout_s").max(0) as u64);
            let mut st = self.st();
            while running(old) {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                st = self
                    .changed
                    .wait_timeout(st, left.min(Duration::from_millis(500)))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            drop(st);
            if running(old) {
                return self.fail_precommit(
                    oid,
                    Some(key),
                    "SWITCH_IN_PROGRESS",
                    "Текущий шаг не завершился за отведённое время",
                );
            }
        }
        let old_ids: Vec<String> = old.iter().map(|e| e.id.clone()).collect();
        let inflight: Vec<Value> = self
            .r(|r| r.scan(T_TOOL))?
            .into_iter()
            .map(|(_, v)| v)
            .filter(|o| {
                gs(o, "status") == "dispatched"
                    && old_ids.iter().any(|i| i == gs(o, "origin_execution_id"))
            })
            .map(|o| o["id"].clone())
            .collect();
        let strict = ["replace", "detach"].contains(&gs(op, "operation"))
            && carry.get("history") != Some(&json!(true));
        let expected = gi(op, "expected_epoch");
        let mut st = self.st();
        let ok = self.w(|w| {
            let Some(mut b) = Self::binding(w, key)? else {
                return Ok(false);
            };
            if gi(&b, "epoch") != expected || gs(&b, "quiesced_by") != oid {
                return Ok(false);
            }
            let t = now();
            b["epoch"] = json!(expected + 1);
            b["profile_id"] = target["id"].clone();
            b["profile_revision"] = target["revision"].clone();
            b["state"] = json!("activating");
            b["revision"] = json!(gi(&b, "revision") + 1);
            b["updated"] = json!(t);
            b["quiesced_by"] = Value::Null;
            if strict {
                b["history_barrier"] = json!(expected + 1);
                b["barrier_at"] = json!(t);
            }
            w.put(T_BIND, &kstr(key), &b)?;
            if let Some(mut o) = w.get(T_SW, oid)? {
                o["state"] = json!("COMMITTED");
                o["committed_epoch"] = json!(expected + 1);
                o["updated"] = json!(t);
                w.put(T_SW, oid, &o)?;
            }
            Self::set_op(
                w,
                oid,
                "COMMITTED",
                "",
                json!({"in_flight_tools": inflight, "carry_over": carry["mode"]}),
            )?;
            Ok(true)
        })?;
        if !ok {
            drop(st);
            return self.fail_precommit(
                oid,
                Some(key),
                "STALE_EPOCH",
                "Конкурирующее переключение уже выполнено",
            );
        }
        st.mirror
            .insert(key.clone(), (expected + 1, "activating".into()));
        drop(st);
        for ex in old {
            if ex.s().status == "running"
                && (gs(op, "apply_mode") == "interrupt_restart" || &ex.binding_key == key)
            {
                self.fence(ex, &format!("switched:{oid}"));
            }
        }
        self.changed.notify_all();
        let op = self.r(|r| r.get(T_SW, oid))?.unwrap_or_default();
        self.activate(&op, owner, key)
    }

    fn activate(&self, op: &Value, owner: &str, key: &Key) -> CResult<Value> {
        let oid = gs(op, "id").to_string();
        self.w(|w| Ok(Self::set_op(w, &oid, "ACTIVATING", "", json!({}))?))?;
        // хуков подготовки/активации у хаба нет (как в Python: hooks = None)
        let committed = gi(op, "committed_epoch");
        let mut st = self.st();
        let b = self.w(|w| {
            if let Some(mut b) = Self::binding(w, key)? {
                if gi(&b, "epoch") == committed && gs(&b, "state") == "activating" {
                    b["state"] = json!("active");
                    b["updated"] = json!(now());
                    w.put(T_BIND, &kstr(key), &b)?;
                }
            }
            Self::set_op(w, &oid, "ACTIVE", "", json!({}))?;
            Ok(Self::binding(w, key)?)
        })?;
        if let Some(b) = b {
            st.mirror
                .insert(key.clone(), (gi(&b, "epoch"), gs(&b, "state").into()));
        }
        self.changed.notify_all();
        drop(st);
        self.get_switch(owner, &oid)
    }

    /// Перечисленные сессии; результат по каждой, без общей атомарности.
    pub fn switch_many(
        self: &Arc<Self>,
        owner: &str,
        reqs: &Value,
        allow_shared: bool,
    ) -> CResult<Value> {
        let list = match reqs.as_array() {
            Some(a) if !a.is_empty() && a.len() <= 50 => a,
            _ => return Err(ce("INVALID_REQUEST", "Перечислите от 1 до 50 сессий")),
        };
        let mut out = vec![];
        for req in list {
            let rid = req.get("request_id").cloned().unwrap_or(Value::Null);
            match self.request_switch(owner, req, allow_shared) {
                Ok(mut op) => {
                    if op.get("repeated_request").is_none()
                        && !TERMINAL_SWITCH.contains(&gs(&op, "state"))
                    {
                        self.spawn_process(gs(&op, "id"));
                        op = self.get_switch(owner, gs(&op, "id"))?;
                    }
                    out.push(json!({"request_id": rid, "ok": gs(&op, "state") != "FAILED_PRECOMMIT", "operation": op}));
                }
                Err(e) => {
                    let mut m = json!({"request_id": if req.is_object() { rid } else { Value::Null }, "ok": false});
                    if let (Some(o), Value::Object(d)) = (m.as_object_mut(), e.as_dict()) {
                        o.extend(d);
                    }
                    out.push(m);
                }
            }
        }
        Ok(json!({"atomic": false, "results": out}))
    }

    pub fn spawn_process(self: &Arc<Self>, oid: &str) {
        let me = self.clone();
        let oid = oid.to_string();
        let _ = std::thread::Builder::new()
            .name("bfctl-switch".into())
            .spawn(move || {
                let _ = me.process_switch(&oid);
            });
    }

    // ---- ветки профилей -----------------------------------------------------------------------------------------

    pub fn fork_profile(&self, owner: &str, pid: &str) -> CResult<Value> {
        let parent = self.get_profile(owner, pid)?;
        let branch = format!("fork:{}", &token_hex(16)[..12]);
        let mut readable = parent["readable"].as_array().cloned().unwrap_or_default();
        readable.push(json!({"scope": "user", "project": branch}));
        let mut p = self.create_profile(
            owner,
            &json!({"kind": "mixed", "name": clip(&format!("Ветка: {}", gs(&parent, "name")), 120),
            "readable": readable, "writable": {"scope": "user", "project": branch},
            "compression_policy": parent["compression_policy"], "parent_id": parent["id"]}),
            false,
        )?;
        p["branch_project"] = json!(branch);
        Ok(p)
    }

    pub fn merge_fork(
        &self,
        owner: &str,
        fork_pid: &str,
        target_project: &Value,
        store: &MemoryStore,
        dry_run: bool,
    ) -> CResult<Value> {
        let fork = self.get_profile(owner, fork_pid)?;
        if !crate::util::truthy(fork.get("parent_id"))
            || !fork["writable"].is_object()
            || !gs(&fork["writable"], "project").starts_with("fork:")
        {
            return Err(ce("INVALID_REQUEST", "Это не ветка профиля"));
        }
        let tp = match target_project.as_str() {
            Some(t) if !t.is_empty() && t != WILDCARD && t.chars().count() <= 100 => t.to_string(),
            _ => return Err(ce("INVALID_REQUEST", "Неверный целевой проект")),
        };
        let branch = gs(&fork["writable"], "project").to_string();
        let me = |e: crate::memory_store::MemError| ce("INVALID_REQUEST", &e.text());
        let rows: Vec<Value> = store
            .list(owner, "", "", 500, Some(&json!(branch)), None)
            .map_err(me)?
            .into_iter()
            .filter(|r| r["shared"] != json!(true))
            .collect();
        let tgt: Vec<Value> = store
            .list(owner, "", "", 500, Some(&json!(tp)), None)
            .map_err(me)?
            .into_iter()
            .filter(|r| r["shared"] != json!(true))
            .collect();
        let present: std::collections::HashSet<(String, String)> = tgt
            .iter()
            .map(|r| (gs(r, "fact_key").into(), gs(r, "text").into()))
            .collect();
        let mut keys: HashMap<String, std::collections::HashSet<String>> = HashMap::new();
        for r in &tgt {
            if !gs(r, "fact_key").is_empty() {
                keys.entry(gs(r, "fact_key").into())
                    .or_default()
                    .insert(gs(r, "text").into());
            }
        }
        let (mut merged, mut conflicts, mut skipped) = (vec![], vec![], vec![]);
        for r in rows {
            let (fk, tx) = (gs(&r, "fact_key").to_string(), gs(&r, "text").to_string());
            if present.contains(&(fk.clone(), tx.clone())) {
                skipped.push(json!({"id": r["id"], "reason": "already_present"}));
                continue;
            }
            if !fk.is_empty()
                && keys
                    .get(&fk)
                    .is_some_and(|s| !s.is_empty() && !s.contains(&tx))
            {
                conflicts.push(json!({"id": r["id"], "rev": r["rev"], "fact_key": fk}));
                continue;
            }
            if !dry_run {
                let src = clip(
                    &format!("merge:{branch}@{}#{}", gs(&r, "id"), gi(&r, "rev")),
                    100,
                );
                let item = store
                    .put(
                        owner,
                        &r["text"],
                        "long",
                        false,
                        &src,
                        &json!(tp),
                        &r["kind"],
                        &json!(false),
                        &r["fact_key"],
                        None,
                        Some(gs(&r, "evidence")),
                    )
                    .map_err(me)?;
                merged.push(json!({"from": r["id"], "to": item["id"]}));
            } else {
                merged.push(json!({"from": r["id"]}));
            }
        }
        if !dry_run {
            let (m, c) = (merged.len(), conflicts.len());
            self.w(|w| {
                Ok(Self::event(
                    w,
                    "fork_merged",
                    fork_pid,
                    json!({"merged": m, "conflicts": c}),
                )?)
            })?;
        }
        Ok(
            json!({"dry_run": dry_run, "merged": merged, "conflicts": conflicts, "skipped": skipped,
            "note": "Конфликтующие записи не переносятся; разрешите их исправлением в целевом проекте."}),
        )
    }

    /// После перезапуска: идущие исполнения прерваны, операции до коммита отменены, после коммита — доводятся.
    pub fn recover(&self) -> Value {
        let r = self.w(|w| {
            let t = now();
            let mut n = 0;
            for (k, mut e) in w.scan(T_EXEC)? {
                if gs(&e, "status") == "running" {
                    e["status"] = json!("interrupted");
                    e["error"] = json!("hub_restart");
                    e["updated"] = json!(t);
                    w.put(T_EXEC, &k, &e)?;
                    n += 1;
                }
            }
            let ops: Vec<Value> = w.scan(T_SW)?.into_iter().map(|(_, v)| v).collect();
            let mut pre = 0;
            let mut post = vec![];
            for op in &ops {
                let st = gs(op, "state");
                if ["REQUESTED", "PREPARING", "QUIESCING"].contains(&st) {
                    let k = Self::bkey(op);
                    if let Some(mut b) = Self::binding(w, &k)? {
                        if gi(&b, "epoch") == gi(op, "expected_epoch") && ["quiescing", "quiescing_tools"].contains(&gs(&b, "state")) && gs(&b, "quiesced_by") == gs(op, "id") {
                            b["state"] = json!(b.get("prior_state").and_then(Value::as_str).unwrap_or("active"));
                            b["quiesced_by"] = Value::Null;
                            w.put(T_BIND, &kstr(&k), &b)?;
                        }
                    }
                    Self::set_op(w, gs(op, "id"), "FAILED_PRECOMMIT", "hub_restart: повторите с новым request_id", json!({"code": "NODE_UNAVAILABLE"}))?;
                    pre += 1;
                } else if st == "COMMITTED" || st == "ACTIVATING" {
                    post.push(gs(op, "id").to_string());
                }
            }
            let mut unknown = 0;
            for (k, mut o) in w.scan(T_TOOL)? {
                if gs(&o, "status") == "dispatched" {
                    o["status"] = json!("needs_reconciliation");
                    o["reconciliation_status"] = json!("needed");
                    o["updated"] = json!(t);
                    w.put(T_TOOL, &k, &o)?;
                    unknown += 1;
                }
            }
            if n > 0 || pre > 0 || unknown > 0 {
                Self::event(w, "recovered", "", json!({"interrupted": n, "precommit_failed": pre, "postcommit": post.len(), "tools_unknown": unknown}))?;
            }
            Ok((n, pre, post, unknown))
        });
        let Ok((n, pre, post, unknown)) = r else {
            return json!({});
        };
        {
            let mut st = self.st();
            st.mirror.clear();
            st.running.clear();
        }
        for oid in &post {
            let _ = self.process_switch(oid);
        }
        json!({"interrupted": n, "precommit_failed": pre, "postcommit_resumed": post.len(), "tools_unknown": unknown})
    }

    // ---- отчёты -------------------------------------------------------------------------------------------------

    pub fn record_compression(&self, owner: &str, report: &Value) -> CResult<Value> {
        let rid = uid("c_", 20);
        let fields = [
            "source_snapshot_id",
            "tokenizer_fingerprint",
            "baseline_tokens",
            "compressed_tokens",
            "rehydrated_tokens",
            "compression_ratio",
            "method",
            "protected_fields_result",
            "quality_result",
            "accepted",
            "rejection_reason",
            "compressor_version",
        ];
        let mut row = Map::new();
        for f in fields {
            row.insert(f.into(), report.get(f).cloned().unwrap_or(Value::Null));
        }
        if let Some(pf) = row
            .get("protected_fields_result")
            .and_then(Value::as_object)
            .cloned()
        {
            let opaque = |items: &Value| -> Value {
                json!(items.as_array().into_iter().flatten().filter(|m| m.is_object()).map(|m| {
                    let item = m.get("item").map(py_str).unwrap_or_default();
                    json!({"ref": m.get("ref"), "kind": m.get("kind"), "sha": &crate::memory_compact::digest(&item)[..12], "chars": item.chars().count()})
                }).collect::<Vec<_>>())
            };
            let mut n: Map<String, Value> = pf
                .iter()
                .filter(|(k, _)| *k != "missing" && *k != "missing_before_rehydration")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            n.insert(
                "missing".into(),
                opaque(pf.get("missing").unwrap_or(&json!([]))),
            );
            let mbr = pf
                .get("missing_before_rehydration")
                .cloned()
                .unwrap_or(Value::Null);
            n.insert(
                "missing_before_rehydration".into(),
                if mbr.is_array() { opaque(&mbr) } else { mbr },
            );
            row.insert("protected_fields_result".into(), Value::Object(n));
        }
        if let Some(q) = row
            .get("quality_result")
            .and_then(Value::as_object)
            .cloned()
        {
            row.insert(
                "quality_result".into(),
                Value::Object(
                    q.into_iter()
                        .filter(|(_, v)| !v.as_str().is_some_and(|s| s.chars().count() > 80))
                        .collect(),
                ),
            );
        }
        let us = format!("user:{owner}");
        let mut stored = Map::new();
        stored.insert("id".into(), json!(rid));
        stored.insert("owner_scope".into(), json!(us));
        for (k, v) in &row {
            let v = if v.is_object() || v.is_array() {
                json!(canonical(v))
            } else if v.is_boolean() {
                json!(v.as_bool().unwrap_or(false) as i64)
            } else {
                v.clone()
            };
            stored.insert(k.clone(), v);
        }
        stored.insert("created_at".into(), json!(now()));
        self.w(|w| {
            w.put(T_REP, &rid, &Value::Object(stored))?;
            let mut mine: Vec<(String, f64)> = w
                .scan(T_REP)?
                .into_iter()
                .filter(|(_, v)| gs(v, "owner_scope") == us)
                .map(|(k, v)| (k, gf(&v, "created_at").unwrap_or(0.0)))
                .collect();
            mine.sort_by(|a, b| b.1.total_cmp(&a.1));
            for (k, _) in mine.iter().skip(500) {
                w.del(T_REP, k)?;
            }
            Ok(())
        })?;
        row.insert("id".into(), json!(rid));
        Ok(Value::Object(row))
    }

    pub fn compression_reports(&self, owner: &str, limit: i64) -> CResult<Vec<Value>> {
        let us = format!("user:{owner}");
        let mut rows: Vec<Value> = self
            .r(|r| r.scan(T_REP))?
            .into_iter()
            .map(|(_, v)| v)
            .filter(|v| gs(v, "owner_scope") == us)
            .collect();
        rows.sort_by(|a, b| {
            gf(b, "created_at")
                .unwrap_or(0.0)
                .total_cmp(&gf(a, "created_at").unwrap_or(0.0))
        });
        rows.truncate(limit.clamp(1, 500) as usize);
        Ok(rows
            .into_iter()
            .map(|mut d| {
                if let Some(o) = d.as_object_mut() {
                    o.shift_remove("owner_scope");
                }
                for k in ["protected_fields_result", "quality_result"] {
                    if let Some(s) = d.get(k).and_then(Value::as_str) {
                        if s.starts_with('{') || s.starts_with('[') {
                            d[k] = serde_json::from_str(s).unwrap_or(Value::Null);
                        }
                    }
                }
                d["accepted"] = json!(crate::util::truthy(d.get("accepted")));
                d
            })
            .collect())
    }

    pub fn status(&self, owner: &str) -> CResult<Value> {
        let us = format!("user:{owner}");
        let (mut bindings, mut ops, pending) = self.r(|r| {
            let b: Vec<Value> = r
                .scan(T_BIND)?
                .into_iter()
                .map(|(_, v)| v)
                .filter(|v| gs(v, "owner_scope") == us)
                .collect();
            let o: Vec<Value> = r
                .scan(T_SW)?
                .into_iter()
                .map(|(_, v)| v)
                .filter(|v| gs(v, "owner_scope") == us)
                .collect();
            let p = r
                .scan(T_TOOL)?
                .into_iter()
                .filter(|(_, v)| {
                    gs(v, "owner_scope") == us && gs(v, "status") == "needs_reconciliation"
                })
                .count();
            Ok((b, o, p))
        })?;
        let by_upd = |a: &Value, b: &Value| {
            gf(b, "updated")
                .unwrap_or(0.0)
                .total_cmp(&gf(a, "updated").unwrap_or(0.0))
        };
        bindings.sort_by(by_upd);
        bindings.truncate(50);
        ops.sort_by(by_upd);
        ops.truncate(20);
        for b in bindings.iter_mut() {
            if let Some(o) = b.as_object_mut() {
                for k in ["owner_scope", "quiesced_by", "prior_state"] {
                    o.shift_remove(k);
                }
            }
        }
        let running: Vec<Value> = self
            .st()
            .running
            .iter()
            .filter(|e| e.owner == owner)
            .map(|e| e.public())
            .collect();
        Ok(
            json!({"schema": "bfctl.status/1", "enabled": self.enabled(), "bindings": bindings,
            "switches": ops.iter().map(|o| Self::op_public(o, false)).collect::<Vec<_>>(), "running": running,
            "tools_needing_reconciliation": pending, "permission_revision": self.permission_revision()}),
        )
    }
}

/// Ключ таблицы для строки, перенесённой из SQLite (`memory.sqlite3`): та же схема ключей, что у новых строк.
pub fn import_key(table: &str, row: &Value) -> Option<String> {
    Some(match table {
        "memories"
        | "memory_tombstones"
        | "bfctl_profiles"
        | "bfctl_snapshots"
        | "bfctl_executions"
        | "bfctl_tool_ops"
        | "bfctl_switch_ops"
        | "bfctl_compression_reports" => gs(row, "id").to_string(),
        "memory_sources" | "memory_summaries" | "memory_jobs" => {
            rk(gs(row, "memory_id"), gi(row, "rev"))
        }
        "memory_scopes" => gs(row, "scope").to_string(),
        "bfctl_meta" => gs(row, "key").to_string(),
        "bfctl_profile_history" => format!("{}\u{1}{}", gs(row, "id"), ikey(gi(row, "revision"))),
        "bfctl_bindings" => format!(
            "{}\u{1}{}\u{1}{}",
            gs(row, "node_id"),
            gs(row, "agent_id"),
            gs(row, "session_id")
        ),
        "bfctl_node_defaults" => format!("{}\u{1}{}", gs(row, "node_id"), gs(row, "owner_scope")),
        "bfctl_events" => ikey(gi(row, "seq")),
        _ => return None,
    })
}

pub const T_TOMBSTONES: &str = T_TOMB;

#[cfg(test)]
mod tests {
    use super::*;

    fn cp() -> (tempfile::TempDir, Arc<ControlPlane>) {
        let d = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(d.path().join("m.redb")).unwrap());
        let c = ControlPlane::new(db, Box::new(|| json!({"enabled": true}))).unwrap();
        (d, c)
    }

    #[test]
    fn binding_switch_and_barrier() {
        let (_d, c) = cp();
        let b = c
            .resolve_binding("alice", "*", "chat", "t1", true, false)
            .unwrap()
            .unwrap();
        assert_eq!(gs(&b, "profile_id"), LEGACY_PROFILE);
        assert!(c
            .resolve_binding("bob", "*", "chat", "t1", false, false)
            .is_err());
        let op = c
            .request_switch("alice", &json!({"request_id": "r1", "node_id": "*", "agent_id": "chat", "session_id": "t1", "expected_epoch": 1,
                "target_profile": {"id": "builtin:none"}}), false)
            .unwrap();
        assert_eq!(op["stage"], json!("accepted"));
        let done = c.process_switch(gs(&op, "id")).unwrap();
        assert_eq!(done["state"], json!("ACTIVE"));
        assert_eq!(done["committed_epoch"], json!(2));
        let again = c
            .request_switch("alice", &json!({"request_id": "r1"}), false)
            .unwrap();
        assert_eq!(again["repeated_request"], json!(true));
        let hb = c
            .history_barrier("t1", Some("chat"), Some("user:alice"))
            .unwrap();
        assert_eq!(hb["epoch"], json!(2));
        let b = c
            .resolve_binding("alice", "*", "chat", "t1", false, false)
            .unwrap()
            .unwrap();
        let (p, readable, target) = c.effective("alice", &b, false).unwrap();
        assert_eq!(p["kind"], json!("none"));
        assert!(readable.is_empty() && target.is_none());
    }

    #[test]
    fn profiles_and_executions() {
        let (_d, c) = cp();
        let p = c
            .create_profile("alice", &json!({"kind": "project", "project": "x"}), false)
            .unwrap();
        assert!(c.get_profile("bob", gs(&p, "id")).is_err());
        assert_eq!(
            c.create_profile("alice", &json!({"kind": "shared"}), false)
                .unwrap_err()
                .code,
            "ACCESS_DENIED"
        );
        let u = c
            .update_profile("alice", gs(&p, "id"), &json!(1), &json!({"archived": true}))
            .unwrap();
        assert_eq!(u["archived"], json!(true));
        let b = c
            .resolve_binding("alice", "n1", "chat", "s", true, false)
            .unwrap()
            .unwrap();
        let ex = c
            .begin("alice", &b, None, None, Some("n1"), Some(1))
            .unwrap();
        assert!(c.admit_output(&ex).is_some());
        let (kind, op) = c.tool_begin(&ex, "act-1", "shell").unwrap();
        assert_eq!(kind, "dispatch");
        c.tool_complete(gs(&op, "id"), "unknown", None).unwrap();
        assert_eq!(
            c.tool_begin(&ex, "act-1", "shell").unwrap_err().code,
            "NEEDS_RECONCILIATION"
        );
        c.finish(&ex, "completed", Some(3), "");
        assert!(c.execution(&ex.id).is_some());
        let st = c.status("alice").unwrap();
        assert_eq!(st["tools_needing_reconciliation"], json!(1));
    }
}
