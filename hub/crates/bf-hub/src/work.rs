//! Очередь задач (hub_work.py `WorkStore`/`WorkRunner` + `r_work` из hub_parts/23_devenv.py) на bf-db.
//!
//! Задачи, запуски, попытки, события и артефакты владельца; повтор запроса по `request_key` возвращает прежний
//! ответ. Начатая работа после перезапуска хаба не повторяется (запуск становится `interrupted`).
//! Файл: `data/work.redb` (прежний Python — `data/work.sqlite3`, переносится при первом открытии).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use bf_db::{Db, DbError, Read, Tx};
use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::App;
use crate::http::Resp;
use crate::util::{now, py_str, truthy, uuid_hex};

pub const TASK_STATES: [&str; 6] = [
    "backlog",
    "in_progress",
    "testing",
    "review",
    "done",
    "closed",
];
const ACTIVE: [&str; 3] = ["queued", "running", "cancelling"];
const EVENTS_KEEP_DAYS: f64 = 90.0;

// ---- общее для разделов на bf-db ------------------------------------------------------------------------------

/// Открыть базу раздела `<имя>.redb`; если её нет, а прежний файл Python есть — перенести его строки одной
/// транзакцией (`import`) атомарно (`bf_db::migrate`: сбой посреди переноса не оставляет пустую базу, следующее
/// открытие переносит заново). Ошибка переноса — понятный текст, новая база не остаётся (старый файл не меняется).
pub(crate) fn open_section(
    redb: &Path,
    legacy: &Path,
    import: impl FnOnce(&mut Tx<'_>, BTreeMap<String, bf_db::sqlite::Rows>) -> bf_db::Result<()>,
) -> Result<Db, String> {
    bf_db::migrate::import_once(redb, legacy, |db| {
        let rows = bf_db::sqlite::read_all(legacy)?;
        db.write(|w| import(w, rows))
    })
    .map_err(|e| {
        let name = legacy
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!("Не удалось перенести прежнюю базу {name}: {e}")
    })?;
    Db::open(redb).map_err(|e| e.to_string())
}

/// `json.dumps(v, ensure_ascii=False, sort_keys=True, separators=(',', ':'))`.
pub(crate) fn compact(v: &Value) -> String {
    bf_proto::pyjson::to_canonical(v).unwrap_or_else(|_| "null".into())
}

pub(crate) fn sha_hex(s: &str) -> String {
    bf_proto::util::sha256_hex(s.as_bytes())
}

/// `type(v) is int`.
pub(crate) fn py_int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    }
}

pub(crate) fn parse(text: Option<&Value>) -> Value {
    text.and_then(Value::as_str)
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null)
}

pub(crate) fn sv<'a>(row: &'a Value, k: &str) -> &'a str {
    row.get(k).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn fv(row: &Value, k: &str) -> f64 {
    row.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

/// Порядок вставки строки (как rowid SQLite: выборка без ORDER BY).
pub(crate) fn rowid(row: &Value) -> i64 {
    row.get("_rowid").and_then(Value::as_i64).unwrap_or(0)
}

/// Вставка строки с порядковым номером `_rowid`.
pub(crate) fn insert_row(
    w: &mut Tx<'_>,
    table: &str,
    key: &str,
    mut row: Value,
) -> bf_db::Result<()> {
    let id = w.next_id(table)?;
    row["_rowid"] = json!(id);
    w.put(table, key, &row)
}

/// Перенос строк SQLite в таблицу: ключ — из колонок, `_rowid` сохраняется, счётчик поднимается.
pub(crate) fn import_rows(
    w: &mut Tx<'_>,
    rows: &BTreeMap<String, bf_db::sqlite::Rows>,
    table: &str,
    key: impl Fn(&Value) -> String,
) -> bf_db::Result<()> {
    for r in rows.get(table).into_iter().flatten() {
        let v = Value::Object(r.clone());
        let id = rowid(&v);
        w.bump_id(table, id)?;
        w.put(table, &key(&v), &v)?;
    }
    Ok(())
}

pub(crate) fn k2(a: &str, b: &str) -> String {
    format!("{a}\u{1}{b}")
}

pub(crate) fn k3(a: &str, b: &str, c: &str) -> String {
    format!("{a}\u{1}{b}\u{1}{c}")
}

/// `str(value)[:n]` по символам.
pub(crate) fn take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ---- ошибки -----------------------------------------------------------------------------------------------------

#[derive(Debug)]
pub struct WorkError(pub u16, pub String);

impl WorkError {
    fn new(m: impl Into<String>) -> Self {
        WorkError(400, m.into())
    }
    fn st(code: u16, m: impl Into<String>) -> Self {
        WorkError(code, m.into())
    }
}

impl From<DbError> for WorkError {
    fn from(e: DbError) -> Self {
        WorkError(500, format!("storage: {e}"))
    }
}

type R<T> = Result<T, WorkError>;

fn text(v: Option<&Value>, name: &str, limit: usize, empty: bool) -> R<String> {
    match v {
        Some(Value::String(s)) if s.chars().count() <= limit && (empty || !s.trim().is_empty()) => {
            Ok(s.trim().to_string())
        }
        _ => Err(WorkError::new(format!(
            "{name}: строка {}–{limit} символов",
            if empty { 0 } else { 1 }
        ))),
    }
}

// ---- хранилище ---------------------------------------------------------------------------------------------------

pub struct WorkStore {
    db: Db,
}

const T_BRANCHES: &str = "branches";
const T_TASKS: &str = "tasks";
const T_RUNS: &str = "runs";
const T_ATTEMPTS: &str = "attempts";
const T_EVENTS: &str = "events";
const T_ARTIFACTS: &str = "artifacts";
const T_REQUESTS: &str = "requests";
const T_IMPORTS: &str = "imports";
const T_LEGACY: &str = "legacy_runs";
const T_VERSIONS: &str = "source_versions";

fn filter(r: &impl Read, table: &str, f: impl Fn(&Value) -> bool) -> bf_db::Result<Vec<Value>> {
    let mut v: Vec<Value> = r
        .scan(table)?
        .into_iter()
        .map(|(_, v)| v)
        .filter(|v| f(v))
        .collect();
    v.sort_by_key(rowid);
    Ok(v)
}

fn task_public(row: &Value) -> Value {
    let mut out = match parse(row.get("body")) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    for k in ["id", "revision", "branch_id", "created", "updated"] {
        out.insert(k.into(), row.get(k).cloned().unwrap_or(Value::Null));
    }
    Value::Object(out)
}

fn run_public(row: &Value, internal: bool) -> Value {
    let mut out = Map::new();
    for k in [
        "id",
        "task_id",
        "state",
        "created",
        "updated",
        "cancel_requested",
    ] {
        out.insert(k.into(), row.get(k).cloned().unwrap_or(Value::Null));
    }
    let mut snap = parse(row.get("snapshot"));
    if !internal {
        if let Some(o) = snap.get_mut("options").and_then(Value::as_object_mut) {
            o.shift_remove("_auth_session_key");
        }
    }
    out.insert("snapshot".into(), snap);
    let result = match row.get("result") {
        Some(Value::String(s)) if !s.is_empty() => serde_json::from_str(s).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    out.insert("result".into(), result);
    Value::Object(out)
}

fn active(row: &Value) -> bool {
    ACTIVE.contains(&sv(row, "state"))
}

impl WorkStore {
    pub fn open(dir: &Path) -> Result<WorkStore, String> {
        let db = open_section(
            &dir.join("work.redb"),
            &dir.join("work.sqlite3"),
            |w, rows| {
                import_rows(w, &rows, T_BRANCHES, |v| sv(v, "id").into())?;
                import_rows(w, &rows, T_TASKS, |v| sv(v, "id").into())?;
                import_rows(w, &rows, T_RUNS, |v| sv(v, "id").into())?;
                import_rows(w, &rows, T_ATTEMPTS, |v| sv(v, "id").into())?;
                for r in rows.get(T_EVENTS).into_iter().flatten() {
                    let v = Value::Object(r.clone());
                    let seq = v.get("seq").and_then(Value::as_i64).unwrap_or(0);
                    w.bump_id(T_EVENTS, seq)?;
                    w.put_id(T_EVENTS, seq, &v)?;
                }
                import_rows(w, &rows, T_ARTIFACTS, |v| sv(v, "id").into())?;
                import_rows(w, &rows, T_REQUESTS, |v| {
                    k3(sv(v, "owner"), sv(v, "operation"), sv(v, "key"))
                })?;
                import_rows(w, &rows, T_IMPORTS, |v| k2(sv(v, "digest"), sv(v, "owner")))?;
                import_rows(w, &rows, T_LEGACY, |v| sv(v, "id").into())?;
                import_rows(w, &rows, T_VERSIONS, |v| {
                    format!(
                        "{}\u{1}{}",
                        k3(sv(v, "owner"), sv(v, "kind"), sv(v, "native_id")),
                        sv(v, "digest")
                    )
                })
            },
        )?;
        let store = WorkStore { db };
        // R17: журнал событий завершённых запусков старше EVENTS_KEEP_DAYS не хранится
        let cutoff = now() - EVENTS_KEEP_DAYS * 86400.0;
        store
            .db
            .write(|w| {
                let live: HashSet<String> = filter(w, T_RUNS, active)?
                    .iter()
                    .map(|r| sv(r, "id").to_string())
                    .collect();
                w.del_where(T_EVENTS, |_, e| {
                    fv(e, "at") < cutoff && !live.contains(sv(e, "run_id"))
                })?;
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        Ok(store)
    }

    /// Транзакция записи; ошибка раздела откатывает всё сделанное в ней.
    fn tx<T>(&self, f: impl FnOnce(&mut Tx<'_>) -> R<T>) -> R<T> {
        let mut err = None;
        let r = self.db.write(|w| match f(w) {
            Ok(v) => Ok(v),
            Err(e) => {
                err = Some(e);
                Err(DbError::msg("rollback"))
            }
        });
        match r {
            Ok(v) => Ok(v),
            Err(e) => Err(err.unwrap_or_else(|| e.into())),
        }
    }

    fn event(w: &mut Tx<'_>, owner: &str, rid: &str, kind: &str, body: Value) -> bf_db::Result<()> {
        let body = if body.is_null() { json!({}) } else { body };
        let seq = w.next_id(T_EVENTS)?;
        w.put_id(
            T_EVENTS,
            seq,
            &json!({"seq": seq, "owner": owner, "run_id": rid, "kind": kind, "body": compact(&body), "at": now()}),
        )
    }

    fn replay(
        w: &Tx<'_>,
        owner: &str,
        op: &str,
        key: Option<&Value>,
        body: &Value,
    ) -> R<(String, String, Option<Value>)> {
        let k = text(key, "request_key", 120, false)?;
        let raw = key.and_then(Value::as_str).unwrap_or("");
        if k != raw {
            return Err(WorkError::new(
                "request_key не должен содержать пробелы по краям",
            ));
        }
        let digest = sha_hex(&compact(body));
        if let Some(row) = w.get(T_REQUESTS, &k3(owner, op, raw))? {
            if sv(&row, "digest") != digest {
                return Err(WorkError::st(
                    409,
                    "Ключ запроса уже использован с другим содержимым",
                ));
            }
            return Ok((raw.into(), digest, Some(parse(row.get("response")))));
        }
        Ok((raw.into(), digest, None))
    }

    fn remember(
        w: &mut Tx<'_>,
        owner: &str,
        op: &str,
        key: &str,
        digest: &str,
        response: &Value,
    ) -> bf_db::Result<()> {
        insert_row(
            w,
            T_REQUESTS,
            &k3(owner, op, key),
            json!({"owner": owner, "operation": op, "key": key, "digest": digest, "response": compact(response)}),
        )
    }

    /// Начало внешней операции с ключом запроса (повтор возвращает прежний итог).
    pub fn begin_external(
        &self,
        owner: &str,
        op: &str,
        key: &Value,
        body: &Value,
    ) -> R<Option<Value>> {
        if owner.is_empty() {
            return Err(WorkError::st(403, "Нужен идентификатор пользователя"));
        }
        self.tx(|w| {
            let (key, digest, previous) = Self::replay(w, owner, op, Some(key), body)?;
            if let Some(p) = previous {
                if truthy(p.get("pending")) {
                    return Err(WorkError::st(409, "Результат предыдущей отправки пока неизвестен. Обновите историю; автоматического повтора не будет."));
                }
                return Ok(Some(p));
            }
            Self::remember(w, owner, op, &key, &digest, &json!({"pending": true}))?;
            Ok(None)
        })
    }

    pub fn end_external(
        &self,
        owner: &str,
        op: &str,
        key: &str,
        status: u16,
        response: &Value,
    ) -> R<()> {
        self.tx(|w| {
            let k = k3(owner, op, key);
            if (400..500).contains(&status) {
                w.del(T_REQUESTS, &k)?;
            } else if status == 200 {
                if let Some(mut row) = w.get(T_REQUESTS, &k)? {
                    row["response"] =
                        json!(compact(&json!({"status": status, "response": response})));
                    w.put(T_REQUESTS, &k, &row)?;
                }
            }
            Ok(())
        })
    }

    fn task_row(w: &impl Read, owner: &str, tid: &str) -> R<Value> {
        match w.get(T_TASKS, tid)? {
            Some(r) if sv(&r, "owner") == owner => Ok(r),
            _ => Err(WorkError::st(404, "Задача не найдена")),
        }
    }

    pub fn create(&self, owner: &str, body: &Value, key: Option<&Value>) -> R<Value> {
        let mut payload = Map::new();
        payload.insert(
            "title".into(),
            json!(text(body.get("title"), "title", 200, false)?),
        );
        payload.insert(
            "prompt".into(),
            json!(text(body.get("prompt"), "prompt", 20000, false)?),
        );
        payload.insert(
            "node".into(),
            json!(text(body.get("node"), "node", 80, false)?),
        );
        payload.insert("status".into(), json!("backlog"));
        let personal = json!("personal");
        let branch = text(
            Some(body.get("branch_id").unwrap_or(&personal)),
            "branch_id",
            160,
            false,
        )?;
        let payload = Value::Object(payload);
        self.tx(|w| {
            let mut ident = payload.clone();
            ident["branch_id"] = json!(branch);
            let (key, digest, replay) = Self::replay(w, owner, "create", key, &ident)?;
            if let Some(r) = replay {
                return Ok(r);
            }
            if branch != "personal"
                && !w.get(T_BRANCHES, &branch)?.is_some_and(|b| sv(&b, "owner") == owner)
            {
                return Err(WorkError::st(404, "Ветка не найдена"));
            }
            let (tid, t) = (uuid_hex(), now());
            insert_row(
                w,
                T_TASKS,
                &tid,
                json!({"id": tid, "owner": owner, "branch_id": branch, "revision": 1, "body": compact(&payload),
                    "created": t, "updated": t}),
            )?;
            let response = json!({"task": task_public(&Self::task_row(w, owner, &tid)?)});
            Self::remember(w, owner, "create", &key, &digest, &response)?;
            Ok(response)
        })
    }

    pub fn update(
        &self,
        owner: &str,
        tid: &str,
        revision: Option<&Value>,
        patch: &Map<String, Value>,
    ) -> R<Value> {
        if patch
            .keys()
            .any(|k| !["title", "prompt", "node", "status"].contains(&k.as_str()))
        {
            return Err(WorkError::new("Неизвестные поля задачи"));
        }
        self.tx(|w| {
            let mut row = Self::task_row(w, owner, tid)?;
            let cur = row.get("revision").and_then(Value::as_i64);
            if py_int(revision).is_none() || py_int(revision) != cur {
                return Err(WorkError::st(409, "Задача изменилась: обновите страницу"));
            }
            let mut body = parse(row.get("body"));
            if !body.is_object() {
                body = json!({});
            }
            for (k, v) in patch {
                let limit = match k.as_str() {
                    "title" => 200,
                    "prompt" => 20000,
                    "node" => 80,
                    _ => 30,
                };
                body[k] = json!(text(Some(v), k, limit, false)?);
            }
            if patch.contains_key("status") && !TASK_STATES.contains(&sv(&body, "status")) {
                return Err(WorkError::new("Неизвестный статус задачи"));
            }
            row["body"] = json!(compact(&body));
            row["revision"] = json!(cur.unwrap_or(0) + 1);
            row["updated"] = json!(now());
            w.put(T_TASKS, tid, &row)?;
            Ok(json!({"task": task_public(&row)}))
        })
    }

    pub fn list(&self, owner: &str, branch: &str, limit: i64, offset: Option<&Value>) -> R<Value> {
        let off = py_int(offset);
        let Some(offset) = off.filter(|o| *o >= 0) else {
            return Err(WorkError::new("Неверная страница задач"));
        };
        if !(1..=200).contains(&limit) {
            return Err(WorkError::new("Неверная страница задач"));
        }
        Ok(self.db.read(|r| {
            let mut tasks = filter(r, T_TASKS, |t| {
                sv(t, "owner") == owner && (branch.is_empty() || sv(t, "branch_id") == branch)
            })?;
            let total = tasks.len();
            tasks.sort_by(|a, b| {
                fv(b, "updated")
                    .partial_cmp(&fv(a, "updated"))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| sv(a, "id").cmp(sv(b, "id")))
            });
            let page: Vec<&Value> = tasks
                .iter()
                .skip(offset as usize)
                .take(limit as usize + 1)
                .collect();
            let more = page.len() as i64 > limit;
            let branches: Vec<Value> = filter(r, T_BRANCHES, |b| sv(b, "owner") == owner)?
                .iter()
                .map(|b| {
                    let mut m = match parse(b.get("body")) {
                        Value::Object(m) => m,
                        _ => Map::new(),
                    };
                    m.insert("id".into(), b["id"].clone());
                    Value::Object(m)
                })
                .collect();
            let mut runs = filter(r, T_RUNS, |x| sv(x, "owner") == owner)?;
            runs.sort_by(|a, b| {
                fv(b, "created")
                    .partial_cmp(&fv(a, "created"))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            Ok(json!({
                "tasks": page.iter().take(limit as usize).map(|t| task_public(t)).collect::<Vec<_>>(),
                "has_more": more, "offset": offset,
                "next_offset": if more { json!(offset + limit) } else { Value::Null },
                "total": total, "branches": branches,
                "runs": runs.iter().take(100).map(|x| run_public(x, false)).collect::<Vec<_>>(),
            }))
        })?)
    }

    pub fn enqueue(
        &self,
        owner: &str,
        tid: &str,
        revision: Option<&Value>,
        key: Option<&Value>,
        options: Value,
    ) -> R<Value> {
        let options = if options.is_null() {
            json!({})
        } else {
            options
        };
        self.tx(|w| {
            let ident = json!({"task_id": tid, "revision": revision.cloned().unwrap_or(Value::Null)});
            let (key, digest, replay) = Self::replay(w, owner, "run", key, &ident)?;
            if let Some(r) = replay {
                return Ok(r);
            }
            let row = Self::task_row(w, owner, tid)?;
            if py_int(revision).is_none() || py_int(revision) != row.get("revision").and_then(Value::as_i64) {
                return Err(WorkError::st(409, "Ревизия задачи изменилась"));
            }
            let open = filter(w, T_RUNS, active)?;
            if open.iter().any(|r| sv(r, "task_id") == tid) {
                return Err(WorkError::st(409, "У задачи уже есть незавершённый запуск"));
            }
            if open.len() >= 100 {
                return Err(WorkError::st(429, "Очередь заполнена"));
            }
            if open.iter().filter(|r| sv(r, "owner") == owner).count() >= 20 {
                return Err(WorkError::st(429, "Для одного пользователя разрешено до 20 незавершённых запусков"));
            }
            let task = task_public(&row);
            if !truthy(task.get("node")) || !truthy(task.get("prompt")) {
                return Err(WorkError::new("Задайте модель и текст перед запуском импортированной задачи"));
            }
            let snapshot = json!({"task": task, "options": options, "schema": 1});
            let (rid, t) = (uuid_hex(), now());
            let run = json!({"id": rid, "owner": owner, "task_id": tid, "state": "queued", "snapshot": compact(&snapshot),
                "created": t, "updated": t, "cancel_requested": 0, "result": null});
            insert_row(w, T_RUNS, &rid, run.clone())?;
            Self::event(w, owner, &rid, "queued", Value::Null)?;
            let response = json!({"run": run_public(&run, false)});
            Self::remember(w, owner, "run", &key, &digest, &response)?;
            Ok(response)
        })
    }

    pub fn claim(&self) -> R<Option<Value>> {
        self.tx(|w| {
            let runs = filter(w, T_RUNS, |_| true)?;
            let by_id: HashMap<&str, &Value> = runs.iter().map(|r| (sv(r, "id"), r)).collect();
            let attempts = filter(w, T_ATTEMPTS, |_| true)?;
            let last_owner = attempts
                .iter()
                .filter(|a| by_id.contains_key(sv(a, "run_id")))
                .max_by(|a, b| {
                    fv(a, "started")
                        .partial_cmp(&fv(b, "started"))
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| sv(a, "id").cmp(sv(b, "id")))
                })
                .map(|a| sv(by_id[sv(a, "run_id")], "owner").to_string())
                .unwrap_or_default();
            let mut queued: Vec<&Value> = runs.iter().filter(|r| sv(r, "state") == "queued").collect();
            queued.sort_by(|a, b| {
                (sv(a, "owner") == last_owner)
                    .cmp(&(sv(b, "owner") == last_owner))
                    .then_with(|| {
                        fv(a, "created")
                            .partial_cmp(&fv(b, "created"))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .then_with(|| sv(a, "id").cmp(sv(b, "id")))
            });
            let Some(row) = queued.first().map(|r| (*r).clone()) else {
                return Ok(None);
            };
            let (t, aid) = (now(), uuid_hex());
            let rid = sv(&row, "id").to_string();
            let owner = sv(&row, "owner").to_string();
            let mut upd = row.clone();
            upd["state"] = json!("running");
            upd["updated"] = json!(t);
            w.put(T_RUNS, &rid, &upd)?;
            insert_row(
                w,
                T_ATTEMPTS,
                &aid,
                json!({"id": aid, "run_id": rid, "state": "running", "started": t, "finished": null}),
            )?;
            Self::event(w, &owner, &rid, "running", json!({"attempt_id": aid}))?;
            let mut out = run_public(&row, true);
            out["owner"] = json!(owner);
            out["attempt_id"] = json!(aid);
            Ok(Some(out))
        })
    }

    pub fn finish(&self, rid: &str, aid: &str, result: &Value, state: &str) -> R<()> {
        if !["completed", "failed", "cancelled", "interrupted"].contains(&state) {
            return Err(WorkError::new("Некорректное завершение"));
        }
        self.tx(|w| {
            let Some(mut row) = w.get(T_RUNS, rid)? else {
                return Ok(());
            };
            if !["running", "cancelling"].contains(&sv(&row, "state")) {
                return Ok(());
            }
            let t = now();
            let owner = sv(&row, "owner").to_string();
            row["state"] = json!(state);
            row["result"] = json!(compact(result));
            row["updated"] = json!(t);
            w.put(T_RUNS, rid, &row)?;
            if let Some(mut a) = w.get(T_ATTEMPTS, aid)? {
                if sv(&a, "run_id") == rid {
                    a["state"] = json!(state);
                    a["finished"] = json!(t);
                    w.put(T_ATTEMPTS, aid, &a)?;
                }
            }
            let content = match result.get("content") {
                None | Some(Value::Null) => String::new(),
                Some(v) if !truthy(Some(v)) => String::new(),
                Some(v) => take(&py_str(v), 200000),
            };
            if !content.is_empty() {
                let art = uuid_hex();
                insert_row(
                    w,
                    T_ARTIFACTS,
                    &art,
                    json!({"id": art, "owner": owner, "run_id": rid, "name": "answer.txt", "content": content,
                        "sha256": sha_hex(&content), "at": t}),
                )?;
            }
            Self::event(w, &owner, rid, state, json!({"attempt_id": aid}))?;
            Ok(())
        })
    }

    pub fn cancel(&self, owner: &str, rid: &str) -> R<Value> {
        self.tx(|w| {
            let mut row = match w.get(T_RUNS, rid)? {
                Some(r) if sv(&r, "owner") == owner => r,
                _ => return Err(WorkError::st(404, "Запуск не найден")),
            };
            let st = sv(&row, "state").to_string();
            if st == "queued" || st == "running" {
                let state = if st == "queued" {
                    "cancelled"
                } else {
                    "cancelling"
                };
                row["state"] = json!(state);
                row["cancel_requested"] = json!(1);
                row["updated"] = json!(now());
                w.put(T_RUNS, rid, &row)?;
                Self::event(
                    w,
                    owner,
                    rid,
                    "cancel_requested",
                    json!({"stopped": state == "cancelled"}),
                )?;
            }
            Ok(json!({"run": run_public(&row, false)}))
        })
    }

    pub fn detail(&self, owner: &str, rid: &str, after: Option<&Value>) -> R<Value> {
        let Some(after) = py_int(after).filter(|a| *a >= 0) else {
            return Err(WorkError::new("after: неотрицательное целое"));
        };
        self.db.read(|r| {
            let row = match r.get(T_RUNS, rid)? {
                Some(x) if sv(&x, "owner") == owner => x,
                _ => return Ok(Err(WorkError::st(404, "Запуск не найден"))),
            };
            let events: Vec<Value> = r
                .range(T_EVENTS, Some(&bf_db::ikey(after + 1)), None)?
                .into_iter()
                .map(|(_, e)| e)
                .filter(|e| sv(e, "owner") == owner && sv(e, "run_id") == rid)
                .take(200)
                .map(|e| json!({"seq": e["seq"], "kind": e["kind"], "body": parse(e.get("body")), "at": e["at"]}))
                .collect();
            let cursor = events.last().map(|e| e["seq"].clone()).unwrap_or(json!(after));
            let attempts: Vec<Value> = filter(r, T_ATTEMPTS, |a| sv(a, "run_id") == rid)?
                .iter()
                .map(|a| json!({"id": a["id"], "state": a["state"], "started": a["started"], "finished": a["finished"]}))
                .collect();
            let artifacts: Vec<Value> = filter(r, T_ARTIFACTS, |a| sv(a, "run_id") == rid && sv(a, "owner") == owner)?
                .iter()
                .map(|a| json!({"id": a["id"], "name": a["name"], "sha256": a["sha256"], "content": a["content"], "at": a["at"]}))
                .collect();
            Ok(Ok(json!({"run": run_public(&row, false), "events": events, "cursor": cursor,
                "attempts": attempts, "artifacts": artifacts})))
        })?
    }

    pub fn recover(&self) -> R<usize> {
        self.tx(|w| {
            let rows = filter(w, T_RUNS, |r| {
                ["running", "cancelling"].contains(&sv(r, "state"))
            })?;
            for row in &rows {
                let rid = sv(row, "id").to_string();
                let mut r = row.clone();
                r["state"] = json!("interrupted");
                r["updated"] = json!(now());
                w.put(T_RUNS, &rid, &r)?;
                for mut a in filter(w, T_ATTEMPTS, |a| {
                    sv(a, "run_id") == rid && sv(a, "state") == "running"
                })? {
                    a["state"] = json!("interrupted");
                    a["finished"] = json!(now());
                    let aid = sv(&a, "id").to_string();
                    w.put(T_ATTEMPTS, &aid, &a)?;
                }
                Self::event(
                    w,
                    sv(row, "owner"),
                    &rid,
                    "interrupted",
                    json!({"reason": "Hub restarted; execution was not replayed."}),
                )?;
            }
            Ok(rows.len())
        })
    }

    /// Незавершённые запуски (owner, id) — для kill-switch.
    fn open_runs(&self) -> R<Vec<(String, String)>> {
        Ok(self.db.read(|r| {
            Ok(filter(r, T_RUNS, active)?
                .iter()
                .map(|x| (sv(x, "owner").to_string(), sv(x, "id").to_string()))
                .collect())
        })?)
    }

    pub fn import_neurolab(&self, owner: &str, payload: Option<&Value>, dry_run: bool) -> R<Value> {
        let schema_ok = |v: Option<&Value>| match v {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_f64() == Some(1.0),
            _ => false,
        };
        let Some(payload) = payload.filter(|p| p.is_object()) else {
            return Err(WorkError::new("Нужны владелец и экспорт NeuroLaB версии 1"));
        };
        if owner.is_empty() || !schema_ok(payload.get("schema")) {
            return Err(WorkError::new("Нужны владелец и экспорт NeuroLaB версии 1"));
        }
        let empty = json!([]);
        let group = |k: &str| payload.get(k).unwrap_or(&empty);
        let (branches, tasks, runs) = (group("branches"), group("tasks"), group("runs"));
        let (Some(branches), Some(tasks), Some(runs)) =
            (branches.as_array(), tasks.as_array(), runs.as_array())
        else {
            return Err(WorkError::new("Некорректный размер экспорта"));
        };
        if tasks.len() > 50000 || branches.len() > 2000 || runs.len() > 50000 {
            return Err(WorkError::new("Некорректный размер экспорта"));
        }
        let raw = compact(payload);
        if raw.len() > 64 * 1024 * 1024 {
            return Err(WorkError::new("Экспорт больше 64 MiB"));
        }
        let digest = sha_hex(&raw);
        let namespace = format!("nl-{}-", &sha_hex(owner)[..12]);
        let mut ids: Vec<Vec<String>> = vec![];
        for g in [branches, tasks, runs] {
            let mut list = vec![];
            for r in g {
                list.push(if r.is_object() {
                    text(r.get("id"), "source id", 100, false)?
                } else {
                    String::new()
                });
            }
            let uniq: HashSet<&String> = list.iter().collect();
            if list.iter().any(String::is_empty) || uniq.len() != list.len() {
                return Err(WorkError::new(
                    "Пустой или повторяющийся идентификатор в экспорте",
                ));
            }
            ids.push(list);
        }
        let sets: Vec<HashSet<String>> = ids.iter().map(|l| l.iter().cloned().collect()).collect();
        let raw_id = |v: &Value| py_str(v.get("id").unwrap_or(&Value::Null));
        for t in tasks {
            if truthy(t.get("branch_id")) && !sets[0].contains(&py_str(&t["branch_id"])) {
                return Err(WorkError::new(format!(
                    "Задача ссылается на отсутствующую ветку: {}",
                    raw_id(t)
                )));
            }
        }
        let unresolved = runs
            .iter()
            .filter(|r| truthy(r.get("task_id")) && !sets[1].contains(&py_str(&r["task_id"])))
            .count();
        let mut report = json!({"sha256": digest, "branches": branches.len(), "tasks": tasks.len(), "runs": runs.len(),
            "dry_run": dry_run, "automatic_runs": 0, "ownership": "importing_user", "unresolved_run_links": unresolved});
        self.tx(|w| {
            if let Some(old) = w.get(T_IMPORTS, &k2(&digest, owner))? {
                let mut r = parse(old.get("report"));
                r["already_imported"] = json!(true);
                return Ok(r);
            }
            let mut new_records = 0;
            for (table, set) in [(T_BRANCHES, &sets[0]), (T_TASKS, &sets[1]), (T_LEGACY, &sets[2])] {
                for i in set {
                    if !w
                        .get(table, &format!("{namespace}{i}"))?
                        .is_some_and(|r| sv(&r, "owner") == owner)
                    {
                        new_records += 1;
                    }
                }
            }
            report["new_records"] = json!(new_records);
            report["update_policy"] = json!("append_source_history_preserve_native_edits");
            if dry_run {
                return Ok(report.clone());
            }
            let t = now();
            for (kind, group) in [(T_BRANCHES, branches), (T_TASKS, tasks), (T_LEGACY, runs)] {
                for source in group {
                    let native_id = format!("{namespace}{}", raw_id(source));
                    let previous = w
                        .get(kind, &native_id)?
                        .filter(|r| sv(r, "owner") == owner);
                    let mut versions = vec![source.clone()];
                    if let Some(p) = previous {
                        let original = parse(p.get("body"));
                        versions.insert(
                            0,
                            if kind == T_LEGACY {
                                original
                            } else {
                                original.get("legacy").cloned().unwrap_or(json!({}))
                            },
                        );
                    }
                    for v in versions {
                        let content = compact(&v);
                        let sha = sha_hex(&content);
                        let key = format!("{}\u{1}{sha}", k3(owner, kind, &native_id));
                        if w.get(T_VERSIONS, &key)?.is_none() {
                            insert_row(
                                w,
                                T_VERSIONS,
                                &key,
                                json!({"owner": owner, "kind": kind, "native_id": native_id, "digest": sha, "body": content, "at": t}),
                            )?;
                        }
                    }
                }
            }
            for b in branches {
                let id = format!("{namespace}{}", raw_id(b));
                if w.get(T_BRANCHES, &id)?.is_none() {
                    let title = [b.get("title"), b.get("name")]
                        .into_iter()
                        .flatten()
                        .find(|v| truthy(Some(v)))
                        .cloned()
                        .unwrap_or_else(|| b["id"].clone());
                    let body = json!({"title": title, "legacy": b, "source_id": b["id"]});
                    insert_row(w, T_BRANCHES, &id, json!({"id": id, "owner": owner, "body": compact(&body)}))?;
                }
            }
            for tk in tasks {
                let id = format!("{namespace}{}", raw_id(tk));
                if w.get(T_TASKS, &id)?.is_some() {
                    continue;
                }
                let title = match tk.get("title") {
                    Some(v) if truthy(Some(v)) => py_str(v),
                    _ => raw_id(tk),
                };
                let prompt = [tk.get("description"), tk.get("title")]
                    .into_iter()
                    .flatten()
                    .find(|v| truthy(Some(v)))
                    .map(py_str)
                    .unwrap_or_default();
                let status = tk
                    .get("status")
                    .and_then(Value::as_str)
                    .filter(|s| TASK_STATES.contains(s))
                    .unwrap_or("backlog");
                let body = json!({"title": take(&title, 200), "prompt": take(&prompt, 20000), "node": "",
                    "status": status, "legacy": tk, "source_id": tk["id"]});
                let branch = if truthy(tk.get("branch_id")) {
                    format!("{namespace}{}", py_str(&tk["branch_id"]))
                } else {
                    "personal".into()
                };
                insert_row(
                    w,
                    T_TASKS,
                    &id,
                    json!({"id": id, "owner": owner, "branch_id": branch, "revision": 1, "body": compact(&body),
                        "created": t, "updated": t}),
                )?;
            }
            for r in runs {
                let id = format!("{namespace}{}", raw_id(r));
                if w.get(T_LEGACY, &id)?.is_some() {
                    continue;
                }
                let task_id = match r.get("task_id") {
                    Some(v) if sets[1].contains(&py_str(v)) && v.is_string() => json!(format!("{namespace}{}", py_str(v))),
                    _ => Value::Null,
                };
                insert_row(
                    w,
                    T_LEGACY,
                    &id,
                    json!({"id": id, "owner": owner, "task_id": task_id, "body": compact(r), "source_digest": digest}),
                )?;
            }
            insert_row(
                w,
                T_IMPORTS,
                &k2(&digest, owner),
                json!({"digest": digest, "owner": owner, "report": compact(&report)}),
            )?;
            Ok(report.clone())
        })
    }

    pub fn legacy_history(&self, owner: &str, tid: &str, before: Option<&Value>) -> R<Value> {
        let before = match before {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.chars().count() <= 80 => Some(s.clone()),
            _ => return Err(WorkError::new("Некорректный курсор запусков")),
        };
        self.db.read(|r| {
            let row = match Self::task_row(r, owner, tid) {
                Ok(x) => x,
                Err(e) => return Ok(Err(e)),
            };
            let cursor = match before.as_deref().filter(|b| !b.is_empty()) {
                Some(b) => match r.get(T_RUNS, b)? {
                    Some(c) if sv(&c, "owner") == owner && sv(&c, "task_id") == tid => Some(c),
                    _ => return Ok(Err(WorkError::st(404, "Курсор запуска не найден"))),
                },
                None => None,
            };
            let (cc, cid) = cursor
                .as_ref()
                .map(|c| (fv(c, "created"), sv(c, "id").to_string()))
                .unwrap_or((1e30, String::new()));
            let mut native = filter(r, T_RUNS, |x| {
                sv(x, "task_id") == tid
                    && sv(x, "owner") == owner
                    && (fv(x, "created") < cc || (fv(x, "created") == cc && sv(x, "id") < cid.as_str()))
            })?;
            native.sort_by(|a, b| {
                fv(b, "created")
                    .partial_cmp(&fv(a, "created"))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| sv(b, "id").cmp(sv(a, "id")))
            });
            native.truncate(51);
            let legacy: Vec<Value> = filter(r, T_LEGACY, |x| sv(x, "task_id") == tid && sv(x, "owner") == owner)?
                .iter()
                .map(|x| parse(x.get("body")))
                .collect();
            let mut versions = filter(r, T_VERSIONS, |x| {
                sv(x, "native_id") == tid && sv(x, "owner") == owner && sv(x, "kind") == "tasks"
            })?;
            versions.sort_by(|a, b| {
                fv(b, "at")
                    .partial_cmp(&fv(a, "at"))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            Ok(Ok(json!({
                "task": task_public(&row), "runs": legacy,
                "source_versions": versions.iter().map(|x| json!({"sha256": x["digest"], "data": parse(x.get("body")), "imported_at": x["at"]})).collect::<Vec<_>>(),
                "native_runs": native.iter().take(50).map(|x| run_public(x, false)).collect::<Vec<_>>(),
                "next_run_cursor": if native.len() > 50 { native[49]["id"].clone() } else { Value::Null },
            })))
        })?
    }
}

// ---- исполнитель очереди -------------------------------------------------------------------------------------------

pub struct WorkService {
    pub store: WorkStore,
    current: Mutex<HashMap<String, Arc<AtomicBool>>>,
    wake: (Mutex<bool>, Condvar),
}

impl WorkService {
    fn wakeup(&self) {
        let (m, c) = &self.wake;
        *m.lock().unwrap_or_else(|e| e.into_inner()) = true;
        c.notify_all();
    }

    fn wait(&self, d: Duration) {
        let (m, c) = &self.wake;
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        if !*g {
            g = c.wait_timeout(g, d).unwrap_or_else(|e| e.into_inner()).0;
        }
        *g = false;
    }

    pub fn cancel(&self, owner: &str, rid: &str) -> R<Value> {
        let r = self.store.cancel(owner, rid)?;
        if let Some(f) = self
            .current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(rid)
        {
            f.store(true, Ordering::SeqCst);
        }
        Ok(r)
    }

    /// Kill-switch: отменить все незавершённые запуски. -> сколько.
    pub fn halt(&self) -> usize {
        let jobs = self.store.open_runs().unwrap_or_default();
        for (owner, id) in &jobs {
            let _ = self.cancel(owner, id);
        }
        jobs.len()
    }

    fn run_loop(self: Arc<Self>, app: Arc<App>) {
        let mut last_error: Option<String> = None;
        let mut storage_error = |e: &WorkError| {
            let kind = e.1.split(':').next().unwrap_or("").to_string();
            if last_error.as_deref() != Some(kind.as_str()) {
                eprintln!("[work] Task queue storage unavailable: {kind}");
            }
            last_error = Some(kind);
        };
        loop {
            if app.stopping.load(Ordering::Relaxed) {
                return;
            }
            let flag = Arc::new(AtomicBool::new(false));
            let job = {
                let mut cur = self.current.lock().unwrap_or_else(|e| e.into_inner());
                match self.store.claim() {
                    Ok(Some(j)) => {
                        cur.insert(sv(&j, "id").to_string(), flag.clone());
                        Some(j)
                    }
                    Ok(None) => None,
                    Err(e) => {
                        drop(cur);
                        storage_error(&e);
                        std::thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                }
            };
            let Some(job) = job else {
                self.wait(Duration::from_secs(1));
                continue;
            };
            let rid = sv(&job, "id").to_string();
            let owner = sv(&job, "owner").to_string();
            if self
                .store
                .detail(&owner, &rid, Some(&json!(0)))
                .is_ok_and(|d| truthy(d["run"].get("cancel_requested")))
            {
                flag.store(true, Ordering::SeqCst);
            }
            let result = if flag.load(Ordering::SeqCst) {
                json!({"cancelled": true})
            } else {
                execute(&app, &job, &flag)
            };
            let state = if app.stopping.load(Ordering::Relaxed) {
                "interrupted"
            } else if truthy(result.get("cancelled")) {
                "cancelled"
            } else if truthy(result.get("error")) {
                "failed"
            } else {
                "completed"
            };
            loop {
                match self
                    .store
                    .finish(&rid, sv(&job, "attempt_id"), &result, state)
                {
                    Ok(()) => break,
                    Err(e) => {
                        // повторяется только локальная запись, не исполнитель
                        storage_error(&e);
                        if app.stopping.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
            self.current
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&rid);
        }
    }
}

/// `_work_execute`: один запуск задачи на узле. Итог — частный артефакт, в журнал аудита не пишется.
fn execute(app: &App, job: &Value, cancel: &AtomicBool) -> Value {
    let snapshot = &job["snapshot"];
    let task = &snapshot["task"];
    let key = sv(task, "node").to_string();
    let owner = sv(job, "owner").to_string();
    if app.is_banned(&owner, None) {
        return json!({"error": "Доступ владельца задачи отозван"});
    }
    let mut options = snapshot
        .get("options")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let session_key = options.shift_remove("_auth_session_key");
    if let Some(sk) = session_key.filter(|v| truthy(Some(v))) {
        let sessions = app.sec().sessions_list();
        let session = sessions.into_iter().find(|s| s.get("key") == Some(&sk));
        match session {
            Some(s) if !app.is_banned(&owner, s.get("ip").and_then(Value::as_str)) => {
                options.insert("_role".into(), s["role"].clone());
            }
            _ => {
                return json!({"error": "Сессия запуска истекла или отозвана. Войдите снова и создайте новый запуск."})
            }
        }
    }
    let enabled = app
        .cfg()
        .nodes
        .get(&key)
        .map(|n| n.get("enabled").is_none_or(|v| truthy(Some(v))));
    if enabled != Some(true) {
        return json!({"error": "Выбранный узел отсутствует или выключен"});
    }
    let ctx = crate::exec::DangerCtx {
        channel: "work".into(),
        node: key.clone(),
        action: "inference".into(),
        who: owner.clone(),
        ..Default::default()
    };
    if let Some((_, v)) = crate::exec::danger_gate(app, &ctx) {
        let e = crate::util::str_or_empty(v.get("error"));
        return json!({"error": if e.is_empty() { "Запуск остановлен политикой хаба".to_string() } else { e }});
    }
    options.insert("_memory_owner".into(), json!(owner));
    options.insert("_channel".into(), json!("tasks"));
    let prompt = sv(task, "prompt").to_string();
    let result = crate::llm::query_c(
        app,
        &key,
        &[json!({"role": "user", "content": prompt})],
        &Value::Object(options),
        None,
        Some(cancel),
    );
    if !cancel.load(Ordering::SeqCst) && !truthy(result.get("error")) {
        memory_capture(
            app,
            &owner,
            &prompt,
            sv(&result, "content"),
            &format!("work:{}", sv(job, "id")),
        );
    }
    let mut out = Map::new();
    if let Some(m) = result.as_object() {
        for (k, v) in m {
            out.insert(
                k.clone(),
                match v {
                    Value::String(s) => json!(memory_redact(app, s)),
                    _ => v.clone(),
                },
            );
        }
    }
    Value::Object(out)
}

/// `_memory_capture`: запись ответа в память владельца.
fn memory_capture(app: &App, owner: &str, prompt: &str, answer: &str, source: &str) {
    crate::memory_api::capture(app, owner, prompt, answer, source, None);
}

/// `memory_redact`: секреты хаба и ключи Sky вычищаются из итога (без скрытия IP).
pub(crate) fn memory_redact(app: &App, text: &str) -> String {
    let mut extra = {
        let s = app.sec();
        vec![s.agent_secret(), s.synapse_key()]
    };
    extra.extend(crate::sky::of(app).keys().secrets());
    crate::sky::text::redact(text, &extra, false).0
}

type Slot = Mutex<Option<(PathBuf, Arc<WorkService>)>>;

fn slot() -> &'static Slot {
    static S: OnceLock<Slot> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

/// `work_service()`: очередь открывается при первом обращении; начатые до перезапуска запуски — interrupted.
/// `r_execute` с `request_key` (hub_parts/18_post_handlers.py): повторная отправка чата возвращает прежний итог,
/// а не запускает модель второй раз. `once` — обработчик одной отправки (`_r_execute_once`).
pub fn execute_with_key(
    c: &mut Ctx<'_>,
    body: &Value,
    once: fn(&mut Ctx<'_>, &Value) -> Resp,
) -> Resp {
    let Some(key) = body.get("request_key").filter(|v| !v.is_null()).cloned() else {
        return once(c, body);
    };
    let (owner, _) = c.app.request_identity(c.req, Some(&c.client));
    if owner.is_empty() {
        return Resp::json(
            403,
            &json!({"error": "Для повторной отправки нужен идентификатор пользователя"}),
        );
    }
    let mut payload = body.clone();
    if let Some(m) = payload.as_object_mut() {
        m.shift_remove("request_key");
    }
    let store = match service(c.app) {
        Ok(s) => s,
        Err(e) => {
            return Resp::json(
                503,
                &json!({"error": format!("Журнал работ недоступен: {e}")}),
            )
        }
    };
    let r: R<Resp> = (|| {
        if let Some(prev) = store.store.begin_external(&owner, "chat", &key, &payload)? {
            let code = prev.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
            return Ok(Resp::json(
                code,
                prev.get("response").unwrap_or(&Value::Null),
            ));
        }
        let resp = once(c, &payload);
        let parsed: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        store.store.end_external(
            &owner,
            "chat",
            &crate::util::py_str(&key),
            resp.status,
            &parsed,
        )?;
        Ok(resp)
    })();
    match r {
        Ok(resp) => resp,
        Err(e) => Resp::json(e.0, &json!({"error": e.1})),
    }
}

pub fn service(app: &App) -> Result<Arc<WorkService>, String> {
    let mut g = slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((dir, s)) = g.as_ref() {
        if *dir == app.data_dir {
            return Ok(s.clone());
        }
    }
    let store = WorkStore::open(&app.data_dir)?;
    store.recover().map_err(|e| e.1)?;
    let svc = Arc::new(WorkService {
        store,
        current: Mutex::new(HashMap::new()),
        wake: (Mutex::new(false), Condvar::new()),
    });
    if let Some(app_arc) = crate::app::global() {
        let s = svc.clone();
        std::thread::Builder::new()
            .name("hub-work-queue".into())
            .spawn(move || s.run_loop(app_arc))
            .map_err(|e| e.to_string())?;
    }
    *g = Some((app.data_dir.clone(), svc.clone()));
    Ok(svc)
}

/// Kill-switch (halt_running): запуски очереди задач и Legion. -> сколько остановлено.
pub fn halt_running() -> usize {
    let mut n = 0;
    if let Some((_, s)) = slot().lock().unwrap_or_else(|e| e.into_inner()).clone() {
        n += s.halt();
    }
    n + crate::legion::halt()
}

// ---- маршрут /api/work ---------------------------------------------------------------------------------------------

pub fn post_handler(path: &str) -> Option<Handler> {
    match path {
        "/api/work" => Some(r_work),
        "/api/legion" => Some(crate::legion::r_legion),
        "/api/builder/edit" | "/api/builder/run" => Some(crate::builder::r_builder),
        _ => None,
    }
}

pub fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    match path {
        "/api/legion" => Some(crate::legion::get_legion),
        "/api/builder" => Some(crate::builder::get_builder),
        _ => None,
    }
}

fn err(code: u16, m: &str) -> Resp {
    Resp::json(code, &json!({"error": m}))
}

fn werr(c: &Ctx<'_>, e: WorkError) -> Resp {
    if e.0 == 500 {
        return Resp::json(500, &c.app.internal_error(c.req, &e.1, "r_work"));
    }
    err(e.0, &e.1)
}

fn known_node(app: &App, v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|k| app.cfg().nodes.contains_key(k))
}

pub fn r_work(c: &mut Ctx<'_>, body: &Value) -> Resp {
    match work_call(c, body) {
        Ok(v) => Resp::json(200, &v),
        Err(Ok(resp)) => resp,
        Err(Err(e)) => werr(c, e),
    }
}

/// Тело `r_work`: Ok — 200; Err(Ok) — готовый ответ (отказ danger_gate, step-up); Err(Err) — WorkError.
pub(crate) fn work_call(c: &mut Ctx<'_>, body: &Value) -> Result<Value, Result<Resp, WorkError>> {
    let (owner, _) = c.app.request_identity(c.req, Some(&c.client));
    if owner.is_empty() {
        return Err(Ok(err(
            403,
            "Для задач нужен идентификатор авторизованного пользователя",
        )));
    }
    let svc = match service(c.app) {
        Ok(s) => s,
        Err(e) => return Err(Ok(err(503, &format!("Очередь задач недоступна: {e}")))),
    };
    let s = &svc.store;
    let act = body
        .get("action")
        .map(|v| v.as_str().unwrap_or("\u{0}"))
        .unwrap_or("list");
    let id = || {
        body.get("id")
            .filter(|v| truthy(Some(v)))
            .map(py_str)
            .unwrap_or_default()
    };
    let run_id = || {
        body.get("run_id")
            .filter(|v| truthy(Some(v)))
            .map(py_str)
            .unwrap_or_default()
    };
    let zero = json!(0);
    let r: R<Value> = match act {
        "list" => {
            let branch = body
                .get("branch_id")
                .filter(|v| truthy(Some(v)))
                .map(py_str)
                .unwrap_or_default();
            s.list(
                &owner,
                &branch,
                200,
                Some(body.get("offset").unwrap_or(&zero)),
            )
        }
        "create" => {
            if !known_node(c.app, body.get("node")) {
                Err(WorkError::new("Выберите существующий узел"))
            } else {
                s.create(&owner, body, body.get("request_key"))
            }
        }
        "update" => match body.get("patch").and_then(Value::as_object) {
            None => Err(WorkError::new("patch: объект")),
            Some(p) if p.contains_key("node") && !known_node(c.app, p.get("node")) => {
                Err(WorkError::new("Выберите существующий узел"))
            }
            Some(p) => s.update(&owner, &id(), body.get("revision"), p),
        },
        "run" => {
            let ctx = crate::exec::DangerCtx {
                channel: "work".into(),
                node: "hub".into(),
                action: "enqueue".into(),
                who: owner.clone(),
                ..Default::default()
            };
            if let Some((code, v)) = crate::exec::danger_gate(c.app, &ctx) {
                return Err(Ok(Resp::json(code, &v)));
            }
            let llm = c.app.settings().get("llm").cloned().unwrap_or(json!({}));
            let mut options = Map::new();
            if let Some(m) = llm.as_object() {
                for (k, v) in m {
                    if [
                        "temperature",
                        "max_tokens",
                        "stream",
                        "timeout_s",
                        "top_p",
                        "reasoning_effort",
                    ]
                    .contains(&k.as_str())
                    {
                        options.insert(k.clone(), v.clone());
                    }
                }
            }
            options.insert("_role".into(), json!(c.app.client_role(c.req)));
            if let Some(sess) = c.app.request_session(c.req, false) {
                options.insert("_auth_session_key".into(), sess["key"].clone());
            }
            let r = s.enqueue(
                &owner,
                &id(),
                body.get("revision"),
                body.get("request_key"),
                Value::Object(options),
            );
            svc.wakeup();
            r
        }
        "cancel" => svc.cancel(&owner, &run_id()),
        "run_detail" => s.detail(&owner, &run_id(), Some(body.get("after").unwrap_or(&zero))),
        "task_detail" => s.legacy_history(&owner, &id(), body.get("before")),
        "import_preview" | "import_apply" => {
            let apply = act == "import_apply";
            if let Some(d) = c.app.require_super(c.req, apply, "Перенос задач NeuroLaB")
            {
                return Err(Ok(d));
            }
            if apply {
                let ctx = crate::exec::DangerCtx {
                    channel: "work".into(),
                    node: "hub".into(),
                    action: "import".into(),
                    who: owner.clone(),
                    ..Default::default()
                };
                if let Some((code, v)) = crate::exec::danger_gate(c.app, &ctx) {
                    return Err(Ok(Resp::json(code, &v)));
                }
            }
            s.import_neurolab(&owner, body.get("payload"), !apply)
                .inspect(|r| {
                    let role = c.app.client_role(c.req).unwrap_or_default();
                    c.app.audit(
                        &format!("work_{act}"),
                        c.ip(),
                        &format!(
                            "branches={} tasks={} hash={}",
                            r["branches"],
                            r["tasks"],
                            sv(r, "sha256")
                        ),
                        &role,
                    );
                })
        }
        _ => Err(WorkError::new("Неизвестное действие")),
    };
    r.map_err(Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, WorkStore) {
        let d = tempfile::tempdir().unwrap();
        let s = WorkStore::open(d.path()).unwrap();
        (d, s)
    }

    fn task(s: &WorkStore, owner: &str, key: &str) -> Value {
        s.create(
            owner,
            &json!({"title": "Task", "prompt": "Return a result", "node": "test"}),
            Some(&json!(key)),
        )
        .unwrap()["task"]
            .clone()
    }

    #[test]
    fn idempotency_and_conflict_are_owner_scoped() {
        let (_d, s) = store();
        let a = task(&s, "alice", "create");
        assert_eq!(task(&s, "alice", "create")["id"], a["id"]);
        let b = task(&s, "bob", "create");
        assert_ne!(a["id"], b["id"]);
        let e = s
            .create(
                "alice",
                &json!({"title": "Different", "prompt": "x", "node": "test"}),
                Some(&json!("create")),
            )
            .unwrap_err();
        assert_eq!(e.0, 409);
        let e = s
            .enqueue(
                "bob",
                sv(&a, "id"),
                Some(&json!(1)),
                Some(&json!("run")),
                Value::Null,
            )
            .unwrap_err();
        assert_eq!(e.0, 404);
    }

    #[test]
    fn revision_snapshot_replay_and_history_cursor() {
        let (_d, s) = store();
        let a = task(&s, "alice", "create");
        let tid = sv(&a, "id").to_string();
        let run = s
            .enqueue(
                "alice",
                &tid,
                Some(&json!(1)),
                Some(&json!("run")),
                Value::Null,
            )
            .unwrap()["run"]
            .clone();
        assert_eq!(
            s.enqueue(
                "alice",
                &tid,
                Some(&json!(1)),
                Some(&json!("run")),
                Value::Null
            )
            .unwrap()["run"]["id"],
            run["id"]
        );
        s.update(
            "alice",
            &tid,
            Some(&json!(1)),
            json!({"prompt": "new"}).as_object().unwrap(),
        )
        .unwrap();
        let claim = s.claim().unwrap().unwrap();
        assert_eq!(claim["snapshot"]["task"]["prompt"], "Return a result");
        assert!(s.claim().unwrap().is_none());
        s.finish(
            sv(&run, "id"),
            sv(&claim, "attempt_id"),
            &json!({"content": "result"}),
            "completed",
        )
        .unwrap();
        let d = s.detail("alice", sv(&run, "id"), Some(&json!(0))).unwrap();
        assert_eq!(d["attempts"].as_array().unwrap().len(), 1);
        assert_eq!(d["artifacts"][0]["content"], "result");
        assert!(s
            .detail("alice", sv(&run, "id"), Some(&d["cursor"]))
            .unwrap()["events"]
            .as_array()
            .unwrap()
            .is_empty());
        let mut ids = vec![];
        for i in 0..53 {
            let r = s
                .enqueue(
                    "alice",
                    &tid,
                    Some(&json!(2)),
                    Some(&json!(format!("k{i}"))),
                    Value::Null,
                )
                .unwrap()["run"]
                .clone();
            let c = s.claim().unwrap().unwrap();
            s.finish(sv(&r, "id"), sv(&c, "attempt_id"), &json!({}), "completed")
                .unwrap();
            ids.push(sv(&r, "id").to_string());
        }
        let first = s.legacy_history("alice", &tid, None).unwrap();
        let second = s
            .legacy_history("alice", &tid, Some(&first["next_run_cursor"]))
            .unwrap();
        let n = first["native_runs"].as_array().unwrap().len()
            + second["native_runs"].as_array().unwrap().len();
        assert_eq!(n, 54);
        assert!(s
            .legacy_history("bob", &tid, Some(&first["next_run_cursor"]))
            .is_err());
    }

    #[test]
    fn migration_import_and_restart() {
        let d = tempfile::tempdir().unwrap();
        let s = WorkStore::open(d.path()).unwrap();
        let payload = json!({"schema": 1, "branches": [{"id": "branch-blackfox", "title": "BlackFox"}, {"id": "other", "title": "Other"}],
            "tasks": [{"id": "B1", "title": "One", "branch_id": "branch-blackfox", "assignee": "claude"},
                      {"id": "X1", "title": "Two", "branch_id": "other", "status": "review"}],
            "runs": [{"id": "R-1", "task_id": "B1", "status": "running", "summary": "legacy result"}]});
        assert_eq!(
            s.import_neurolab("owner", Some(&payload), true).unwrap()["tasks"],
            2
        );
        s.import_neurolab("owner", Some(&payload), false).unwrap();
        let list = s.list("owner", "", 200, Some(&json!(0))).unwrap();
        assert_eq!(list["branches"].as_array().unwrap().len(), 2);
        assert!(
            s.import_neurolab("owner", Some(&payload), false).unwrap()["already_imported"]
                == json!(true)
        );
        let a = list["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["source_id"] == "B1")
            .unwrap()
            .clone();
        let h = s.legacy_history("owner", sv(&a, "id"), None).unwrap();
        assert_eq!(h["runs"][0]["summary"], "legacy result");
        let t = task(&s, "alice", "c");
        s.enqueue(
            "alice",
            sv(&t, "id"),
            Some(&json!(1)),
            Some(&json!("r")),
            Value::Null,
        )
        .unwrap();
        s.claim().unwrap();
        drop(s);
        let s = WorkStore::open(d.path()).unwrap();
        assert_eq!(s.recover().unwrap(), 1);
    }

    /// Перенос разделов на копии настоящих данных (BF_REHEARSAL_COPY — папка-КОПИЯ с work.sqlite3, builder.sqlite3,
    /// delegates/, legion/, cognitive/, studio/ Python-хаба; `.redb` в ней создаются): все разделы открываются
    /// (атомарный перенос), печатается число строк в каждой таблице каждой новой базы — для сверки со счётом SQLite.
    #[test]
    #[ignore]
    fn migrate_rehearsal_copy() {
        let Ok(dir) = std::env::var("BF_REHEARSAL_COPY") else {
            return;
        };
        let dir = PathBuf::from(dir);
        WorkStore::open(&dir).unwrap();
        crate::builder::Builder::open(&dir).unwrap();
        crate::delegates::Delegates::open(&dir.join("delegates")).unwrap();
        crate::legion::Jobs::open(&dir.join("legion")).unwrap();
        crate::cognitive::store::Store::open(
            &dir.join("cognitive"),
            &dir.join("cognitive").join("artifacts"),
        )
        .unwrap();
        crate::studio::store::Store::open(&dir.join("studio").join("studio.sqlite3")).unwrap();
        crate::studio::team::Workflows::open(&dir.join("studio")).unwrap();
        for rel in [
            "work.redb",
            "builder.redb",
            "delegates/delegates.redb",
            "legion/runs.redb",
            "cognitive/cognitive.redb",
            "studio/studio.redb",
            "studio/assignments.redb",
        ] {
            let p = dir.join(rel);
            assert!(!bf_db::migrate::part_path(&p).exists());
            let db = Db::open(&p).unwrap();
            let counts: BTreeMap<String, u64> = db
                .read(|r| {
                    r.tables()?
                        .into_iter()
                        .map(|t| Ok((t.clone(), r.count(&t)?)))
                        .collect()
                })
                .unwrap();
            println!("[copy] {rel}: {}", json!(counts));
        }
    }

    /// Импорт настоящих баз, созданных Python-модулями: `BF_IMPORT_DIR=<папка> BF_IMPORT_IDS='{"work":..,"delegate":..,"legion":..}'
    /// cargo test -- --ignored import_python_databases --nocapture`.
    #[test]
    #[ignore]
    fn import_python_databases() {
        let dir = std::path::PathBuf::from(std::env::var("BF_IMPORT_DIR").unwrap());
        let ids: Value = serde_json::from_str(&std::env::var("BF_IMPORT_IDS").unwrap()).unwrap();
        let w = WorkStore::open(&dir).unwrap();
        let list = w.list("alice", "", 200, Some(&json!(0))).unwrap();
        assert_eq!(list["tasks"].as_array().unwrap().len(), 2, "{list}");
        let d = w
            .detail("alice", sv(&ids, "work"), Some(&json!(0)))
            .unwrap();
        assert_eq!(d["run"]["state"], "completed");
        assert_eq!(d["artifacts"][0]["content"], "результат", "{d}");
        println!("work: {list}\n{d}");
        let b = crate::builder::Builder::open(&dir).unwrap();
        let apps = b.list("maker", true).unwrap();
        assert_eq!(apps[0]["published_revision"], 1);
        println!(
            "builder: {apps:?} {}",
            b.get("maker", "app", false, true).unwrap()
        );
        let del = crate::delegates::Delegates::open(&dir.join("delegates")).unwrap();
        let row = del.get("owner", sv(&ids, "delegate")).unwrap();
        assert_eq!(row["status"], "done");
        assert_eq!(
            del.artifact("owner", sv(&ids, "delegate"), &json!("e.txt"))
                .unwrap()["text"],
            "ok"
        );
        println!("delegate: {row}");
        let j = crate::legion::Jobs::open(&dir.join("legion")).unwrap();
        let runs = j.list("alice").unwrap();
        assert_eq!(runs[0]["status"], "done");
        assert_eq!(j.get("alice", sv(&ids, "legion")).unwrap()["answer"], "4");
        println!("legion: {runs:?}");
    }
}
