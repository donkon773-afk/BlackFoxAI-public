//! Командная работа Студии (studio_team.py, Workflows): задание из шагов «план → правка → проверка» для участников
//! чата. Шаги идут по очереди в одном ходе; каждый получает свою модель, своё задание и материалы предыдущих шагов.
//! Каждый запрос к модели — квитанция в `calls` до отправки (лимит запросов задания), итог — после ответа.
//!
//! Хранилище — bf-db `data/studio/assignments.redb` вместо `assignments.sqlite3` (прежний файл переносится при первом
//! открытии). Таблицы по именам SQL-таблиц Python:
//! - `runs`: id -> строка задания (`files` — разобранный список);
//! - `steps`: `<задание>\1ikey(n)` -> шаг (`needs` — список, `proof` — объект);
//! - `calls`: `<задание>\1ikey(id)` -> квитанция запроса (id — общий счётчик, как AUTOINCREMENT).
//!
//! Перенесено: задания с рабочей копией проекта и без неё — своя ветка на шаг, снимок правки на журнале
//! доказательств (studio/evidence.rs), проверка зафиксированной ревизии перед ревью.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use bf_db::{ikey, Db, Read};
use serde_json::{json, Map, Value};

use super::evidence::StepCap;
use super::store::{db_err, i, k2, s, txe, SEP};
use super::turn::{Kit, Seat, Turn};
use super::{is_super, SCtx, SErr, SResult, Studio};
use crate::app::App;
use crate::code_ws::Session;
use crate::util::{py_str, str_or_empty, truthy};

const RUNS: &str = "runs";
const STEPS: &str = "steps";
const CALLS: &str = "calls";
const ROLES: [&str; 3] = ["plan", "edit", "review"];
/// Состояния, которые ждут решения человека (уведомление в «Чате ИИ»)
const DECISION: [&str; 4] = ["awaiting_check", "unknown", "interrupted", "failed"];
const MAX_STEPS: usize = 12;
const MAX_BUDGET: i64 = 48;

/// Текущий шаг хода командной работы: по нему каждый запрос к модели получает квитанцию.
#[derive(Clone)]
pub struct Call {
    pub run: String,
    pub n: i64,
    pub attempt: String,
    pub seat: String,
    pub budget: i64,
}

/// `encoded`: json.dumps(sort_keys=True, separators=(",", ":"), ensure_ascii=False).
pub fn encoded(v: &Value) -> String {
    bf_proto::pyjson::to_canonical(v).unwrap_or_default()
}

/// `fingerprint`: sha256 канонического JSON.
pub fn fingerprint(v: &Value) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(encoded(v).as_bytes()))
}

fn needs_of(row: &Value) -> Vec<i64> {
    row.get("needs")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default()
}

/// `edit_lineage`: все прежние авторы правок среди зависимостей и последние независимые правки (вершины).
pub fn edit_lineage(rows: &[Value], needs: &[i64]) -> (Vec<Value>, Vec<Value>) {
    let by: HashMap<i64, &Value> = rows.iter().map(|r| (i(r, "n"), r)).collect();
    let ancestors = |start: &[i64]| -> BTreeSet<i64> {
        let mut seen = BTreeSet::new();
        let mut pending = start.to_vec();
        while let Some(n) = pending.pop() {
            if seen.insert(n) {
                if let Some(r) = by.get(&n) {
                    pending.extend(needs_of(r));
                }
            }
        }
        seen
    };
    let writers: Vec<Value> = ancestors(needs)
        .iter()
        .filter_map(|n| by.get(n))
        .filter(|r| s(r, "role") == "edit")
        .map(|r| (*r).clone())
        .collect();
    let mut subsumed = BTreeSet::new();
    for w in &writers {
        subsumed.extend(ancestors(&needs_of(w)));
    }
    let tips = writers
        .iter()
        .filter(|w| !subsumed.contains(&i(w, "n")))
        .cloned()
        .collect();
    (writers, tips)
}

fn identity(row: &Value) -> (String, String) {
    (s(row, "engine"), s(row, "model"))
}

/// Инициатор задания: учётная запись, иначе устройство, иначе владелец.
fn actor(ctx: &SCtx) -> String {
    let account = s(
        ctx.v.get("account_actor").unwrap_or(&Value::Null),
        "account",
    );
    if !account.is_empty() {
        return account;
    }
    let client = ctx.get("client_id");
    if !client.is_empty() {
        return client;
    }
    ctx.owner()
}

/// `Workflows.require`: только владелец хаба в полной Студии; запуск и продолжение — с повышением прав.
fn require(ctx: &SCtx, write: bool) -> SResult<()> {
    if !is_super(&ctx.role()) || ctx.flag("restricted") || ctx.flag("agent_panel") {
        return Err(SErr::new("Командные задания доступны владельцу хаба", 403));
    }
    if write && ctx.need() != "stepup" {
        return Err(SErr::new("stepup_required", 403));
    }
    Ok(())
}

/// Целое без bool и дробных.
fn int_of(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    }
}

fn step_key(run: &str, n: i64) -> String {
    k2(run, &ikey(n))
}

fn steps_of(r: &impl Read, run: &str) -> bf_db::Result<Vec<Value>> {
    Ok(r.scan_prefix(STEPS, &format!("{run}{SEP}"))?
        .into_iter()
        .map(|(_, v)| v)
        .collect())
}

fn calls_of(r: &impl Read, run: &str) -> bf_db::Result<Vec<Value>> {
    Ok(r.scan_prefix(CALLS, &format!("{run}{SEP}"))?
        .into_iter()
        .map(|(_, v)| v)
        .collect())
}

fn bump_version(w: &mut bf_db::Tx<'_>, run: &str, state: Option<&str>) -> bf_db::Result<()> {
    w.update(RUNS, run, |cur| {
        cur.map(|mut v| {
            if let Some(st) = state {
                v["state"] = json!(st);
            }
            v["version"] = json!(i(&v, "version") + 1);
            v
        })
    })?;
    Ok(())
}

// ---- хранилище ----------------------------------------------------------------------------------------------------

pub struct Workflows {
    db: Db,
}

impl Workflows {
    /// Открыть `assignments.redb` (перенос `assignments.sqlite3` при первом открытии) и снять незавершённое:
    /// отправленные запросы и идущие шаги — «неизвестно», идущие задания — «прервано».
    pub fn open(root: &Path) -> SResult<Workflows> {
        let old = root.join("assignments.sqlite3");
        let path = root.join("assignments.redb");
        // перенос атомарный (bf_db::migrate): сбой посреди него не оставляет пустую assignments.redb
        bf_db::migrate::import_once(&path, &old, |db| Self::import(db, &old)).map_err(|e| {
            SErr::new(
                &format!("Перенос базы командных заданий не удался: {e}"),
                503,
            )
        })?;
        let db = Db::open(&path).map_err(db_err)?;
        let w = Workflows { db };
        w.recover()?;
        Ok(w)
    }

    fn write<R>(&self, f: impl FnOnce(&mut bf_db::Tx<'_>) -> bf_db::Result<R>) -> SResult<R> {
        self.db.write(f).map_err(db_err)
    }

    fn read<R>(&self, f: impl FnOnce(&bf_db::RTx<'_>) -> bf_db::Result<R>) -> SResult<R> {
        self.db.read(f).map_err(db_err)
    }

    /// Перенос `assignments.sqlite3` Python-хаба одной транзакцией в новую базу `db`.
    fn import(db: &Db, path: &Path) -> bf_db::Result<()> {
        let all = bf_db::sqlite::read_all(path)?;
        let rows = |t: &str| all.get(t).cloned().unwrap_or_default();
        let parse = |r: &Map<String, Value>, k: &str, empty: Value| -> Value {
            r.get(k)
                .and_then(Value::as_str)
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or(empty)
        };
        db.write(|w| {
            for r in rows("runs") {
                let mut v = Value::Object(r.clone());
                v["files"] = parse(&r, "files", json!([]));
                if let Some(o) = v.as_object_mut() {
                    o.remove("_rowid");
                }
                w.put(RUNS, &s(&v, "id"), &v)?;
            }
            for r in rows("steps") {
                let mut v = Value::Object(r.clone());
                v["needs"] = parse(&r, "needs", json!([]));
                v["proof"] = parse(&r, "proof", json!({}));
                if let Some(o) = v.as_object_mut() {
                    o.remove("_rowid");
                }
                w.put(STEPS, &step_key(&s(&v, "run"), i(&v, "n")), &v)?;
            }
            for r in rows("calls") {
                let mut v = Value::Object(r.clone());
                let id = r
                    .get("id")
                    .and_then(Value::as_i64)
                    .or_else(|| r.get("_rowid").and_then(Value::as_i64))
                    .unwrap_or(0);
                v["id"] = json!(id);
                if let Some(o) = v.as_object_mut() {
                    o.remove("_rowid");
                }
                w.put(CALLS, &k2(&s(&v, "run"), &ikey(id)), &v)?;
                w.bump_id(CALLS, id)?;
            }
            Ok(())
        })
    }

    fn recover(&self) -> SResult<()> {
        self.write(|w| {
            for (k, mut v) in w.scan(CALLS)? {
                if s(&v, "state") == "dispatched" {
                    v["state"] = json!("unknown");
                    w.put(CALLS, &k, &v)?;
                }
            }
            for (k, mut v) in w.scan(STEPS)? {
                if s(&v, "state") == "running" {
                    v["state"] = json!("unknown");
                    w.put(STEPS, &k, &v)?;
                }
            }
            for (k, mut v) in w.scan(RUNS)? {
                if s(&v, "state") == "running" {
                    v["state"] = json!("interrupted");
                    v["version"] = json!(i(&v, "version") + 1);
                    w.put(RUNS, &k, &v)?;
                }
            }
            Ok(())
        })
    }

    /// `forget`: задания удалённого чата.
    pub fn forget(&self, owner: &str, cid: &str) -> SResult<()> {
        self.write(|w| {
            let ids: Vec<String> = w
                .scan(RUNS)?
                .into_iter()
                .filter(|(_, v)| s(v, "owner") == owner && s(v, "chat") == cid)
                .map(|(k, _)| k)
                .collect();
            for rid in ids {
                let prefix = format!("{rid}{SEP}");
                w.del_where(CALLS, |k, _| k.starts_with(&prefix))?;
                w.del_where(STEPS, |k, _| k.starts_with(&prefix))?;
                w.del(RUNS, &rid)?;
            }
            Ok(())
        })
    }

    fn run_row(&self, rid: &str) -> SResult<Option<Value>> {
        self.read(|r| r.get(RUNS, rid))
    }
}

// ---- состояние ----------------------------------------------------------------------------------------------------

/// Расход запросов задания: как SQL `count(*)`, `coalesce(sum(..),0)` и `sum(CASE ..)` (null без строк).
fn usage(calls: &[Value]) -> Value {
    let sum = |k: &str| -> i64 { calls.iter().filter_map(|c| c.get(k)?.as_i64()).sum() };
    let unknown = calls.iter().filter(|c| s(c, "state") == "unknown").count();
    json!({"calls": calls.len(), "input": sum("input"), "output": sum("output"),
        "unknown": if calls.is_empty() { Value::Null } else { json!(unknown) }})
}

fn public_step(v: &Value) -> Value {
    let mut out = Map::new();
    for k in [
        "n", "seat", "role", "task", "needs", "state", "attempt", "session", "result", "proof",
    ] {
        out.insert(k.into(), v.get(k).cloned().unwrap_or(Value::Null));
    }
    if !out["needs"].is_array() {
        out.insert("needs".into(), json!([]));
    }
    if !out["proof"].is_object() {
        out.insert("proof".into(), json!({}));
    }
    Value::Object(out)
}

/// `Workflows.state`: последние 15 заданий чата (или одно) с шагами и расходом.
pub fn state(studio: &Studio, ctx: &SCtx, cid: &str, rid: Option<&str>) -> SResult<Value> {
    require(ctx, false)?;
    let owner = ctx.owner();
    studio.store.chat(&owner, cid)?;
    let runs = studio.team.read(|r| {
        let mut rows: Vec<Value> = r
            .scan(RUNS)?
            .into_iter()
            .map(|(_, v)| v)
            .filter(|v| {
                s(v, "owner") == owner && s(v, "chat") == cid && rid.is_none_or(|x| s(v, "id") == x)
            })
            .collect();
        rows.sort_by(|a, b| {
            let (x, y) = (
                b.get("created").and_then(Value::as_f64).unwrap_or(0.0),
                a.get("created").and_then(Value::as_f64).unwrap_or(0.0),
            );
            x.total_cmp(&y)
        });
        rows.truncate(15);
        let mut out = vec![];
        for row in rows {
            let id = s(&row, "id");
            let steps: Vec<Value> = steps_of(r, &id)?.iter().map(public_step).collect();
            let calls = calls_of(r, &id)?;
            out.push(
                json!({"id": id, "state": row.get("state"), "budget": row.get("budget"),
                "version": row.get("version"), "created": row.get("created"),
                "usage": usage(&calls), "steps": steps}),
            );
        }
        Ok(out)
    })?;
    let decision = runs
        .iter()
        .any(|r| DECISION.contains(&s(r, "state").as_str()));
    Ok(json!({"runs": runs, "requires_decision": decision}))
}

/// `Workflows.notifications`: чаты с заданиями, ждущими решения (новые сначала, до 50).
pub fn notifications(studio: &Studio, ctx: &SCtx) -> SResult<Vec<Value>> {
    if !is_super(&ctx.role()) || ctx.flag("restricted") || ctx.flag("agent_panel") {
        return Ok(vec![]);
    }
    let owner = ctx.owner();
    let mut latest: HashMap<String, f64> = HashMap::new();
    for (_, v) in studio.team.read(|r| r.scan(RUNS))? {
        if s(&v, "owner") != owner || !DECISION.contains(&s(&v, "state").as_str()) {
            continue;
        }
        let created = v.get("created").and_then(Value::as_f64).unwrap_or(0.0);
        let e = latest.entry(s(&v, "chat")).or_insert(created);
        if created > *e {
            *e = created;
        }
    }
    let mut chats: Vec<(String, f64)> = latest.into_iter().collect();
    chats.sort_by(|a, b| b.1.total_cmp(&a.1));
    Ok(chats.into_iter().take(50).map(|(c, _)| json!(c)).collect())
}

// ---- запуск и продолжение -----------------------------------------------------------------------------------------

/// `Workflows.start`: проверить шаги, записать задание (ключ отправки — повтор без второго запуска) и пустить ход.
pub fn start(studio: &Arc<Studio>, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    require(ctx, true)?;
    let owner = ctx.owner();
    let cid = str_or_empty(body.get("chat_id"));
    let key = str_or_empty(body.get("command_id"));
    let prompt = body.get("text").and_then(Value::as_str);
    let key_ok = (12..=80).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let Some(prompt) = prompt.filter(|p| key_ok && (1..=16000).contains(&p.trim().chars().count()))
    else {
        return Err(SErr::bad("Укажите задачу и ключ отправки"));
    };
    let specs = match body.get("steps").and_then(Value::as_array) {
        Some(a) if (1..=MAX_STEPS).contains(&a.len()) => a.clone(),
        _ => return Err(SErr::bad("Выберите от одного до двенадцати шагов")),
    };
    let budget = match body.get("budget") {
        None => Some(12),
        Some(v) => int_of(Some(v)),
    };
    let budget = match budget {
        Some(b) if (specs.len() as i64..=MAX_BUDGET).contains(&b) => b,
        _ => {
            return Err(SErr::bad(
                "Лимит запросов должен покрывать все шаги и не превышать 48",
            ))
        }
    };
    let chat = studio.store.chat(&owner, &cid)?;
    let project_id = s(&chat, "project_id");
    let project = if project_id.is_empty() {
        json!({})
    } else {
        studio.store.project(&owner, &project_id)?
    };
    let workspace = s(&project, "ws_id");
    if !workspace.is_empty() && s(&project, "isolation") == "direct" {
        return Err(SErr::bad(
            "Командные правки требуют изолированной рабочей копии проекта",
        ));
    }
    let members: HashMap<String, Value> = chat["participants"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| (s(r, "id"), r.clone()))
        .collect();
    let mut steps: Vec<Value> = vec![];
    let mut lineage: Vec<Value> = vec![];
    for (n, spec) in specs.iter().enumerate() {
        let Some(spec) = spec.as_object() else {
            return Err(SErr::bad("Некорректный шаг"));
        };
        let seat = spec.get("seat").and_then(Value::as_str);
        let role = spec.get("role").and_then(Value::as_str);
        let task = match spec.get("task") {
            None => Some(""),
            Some(v) => v.as_str(),
        };
        let (Some(seat), Some(role), Some(task)) = (
            seat.filter(|x| members.contains_key(*x)),
            role.filter(|r| ROLES.contains(r)),
            task.filter(|t| t.chars().count() <= 4000),
        ) else {
            return Err(SErr::bad("Проверьте участника, роль и текст шага"));
        };
        let needs: Option<Vec<i64>> = match spec.get("needs") {
            None => Some(vec![]),
            Some(Value::Array(a)) => a
                .iter()
                .map(|x| int_of(Some(x)).filter(|v| (0..n as i64).contains(v)))
                .collect(),
            Some(_) => None,
        };
        let Some(needs) = needs else {
            return Err(SErr::bad("Шаг может зависеть только от более ранних шагов"));
        };
        let (writers, tips) = edit_lineage(&lineage, &needs);
        if !workspace.is_empty() && tips.len() > 1 {
            return Err(SErr::bad("У шага несколько несведённых Git-веток. Проверьте каждую ветку отдельно перед слиянием"));
        }
        let who = identity(&members[seat]);
        if role == "review" && writers.iter().any(|r| identity(r) == who) {
            return Err(SErr::bad(
                "Для независимой проверки выберите модель, которая не писала это изменение",
            ));
        }
        let parents: Vec<i64> = needs
            .iter()
            .copied()
            .collect::<BTreeSet<i64>>()
            .into_iter()
            .collect();
        lineage
            .push(json!({"n": n, "role": role, "needs": parents, "engine": who.0, "model": who.1}));
        steps.push(json!([
            seat,
            role,
            task.trim(),
            encoded(&json!(parents)),
            who.0,
            who.1
        ]));
    }
    let files = match body.get("files") {
        None => vec![],
        Some(Value::Array(a)) if a.len() <= 12 && a.iter().all(Value::is_string) => a.clone(),
        Some(_) => return Err(SErr::bad("Некорректные вложения")),
    };
    if !files.is_empty() {
        super::actions::resolve_files(app, &json!(files), ctx)?;
    }
    let digest = fingerprint(&json!([
        prompt, steps, budget, files, project_id, workspace
    ]));
    let who = actor(ctx);
    let g = studio.big_lock();
    let busy = studio.running().contains_key(&cid);
    let rid = crate::util::uuid_hex();
    let old = studio.team.write(|w| {
        let old = w.scan(RUNS)?.into_iter().map(|(_, v)| v).find(|v| {
            s(v, "owner") == owner && s(v, "chat") == cid && s(v, "key") == key
        });
        if let Some(old) = old {
            if s(&old, "actor") != who {
                return Err(txe("Это ключ другого инициатора", 403));
            }
            if s(&old, "hash") != digest {
                return Err(txe("Этот ключ уже использован с другим заданием", 409));
            }
            return Ok(Some(s(&old, "id")));
        }
        if busy {
            return Err(txe("Дождитесь завершения хода", 409));
        }
        w.put(RUNS, &rid, &json!({"id": rid, "owner": owner, "chat": cid, "actor": who, "key": key, "hash": digest,
            "text": prompt, "files": files, "project": project_id, "workspace": workspace, "state": "running",
            "budget": budget, "version": 1, "created": crate::util::now()}))?;
        for (n, st) in steps.iter().enumerate() {
            let needs: Value = serde_json::from_str(&py_str(&st[3])).unwrap_or(json!([]));
            w.put(STEPS, &step_key(&rid, n as i64), &json!({"run": rid, "n": n, "seat": st[0], "role": st[1],
                "task": st[2], "needs": needs, "engine": st[4], "model": st[5], "state": "waiting",
                "attempt": "", "session": "", "result": "", "proof": {}}))?;
        }
        Ok(None)
    })?;
    if let Some(old) = old {
        drop(g);
        return state(studio, ctx, &cid, Some(&old));
    }
    launch(studio, app, &rid, &cid, ctx, prompt, &files, g)?;
    state(studio, ctx, &cid, Some(&rid))
}

/// `Workflows.launch`: ворота исполнения и ход чата с меткой задания. Ход не начался — задание «не удалось».
#[allow(clippy::too_many_arguments)]
fn launch(
    studio: &Arc<Studio>,
    app: &App,
    rid: &str,
    cid: &str,
    ctx: &SCtx,
    text: &str,
    files: &[Value],
    guard: std::sync::MutexGuard<'_, ()>,
) -> SResult<()> {
    let res = (move || {
        let guard = guard;
        super::actions::gate_pub(app, ctx, "studio_team_start", json!({"chat": cid}))?;
        super::actions::team_send(
            studio,
            app,
            &json!({"chat_id": cid, "text": text, "files": files}),
            &ctx.with("_team_run", json!(rid)),
            guard,
        )
    })();
    if let Err(e) = res {
        let _g = studio.big_lock();
        let ours = studio
            .running()
            .get(cid)
            .is_some_and(|t| t.ctx.get("_team_run") == rid);
        if !ours {
            studio.team.write(|w| {
                if w.get(RUNS, rid)?
                    .is_some_and(|v| s(&v, "state") == "running")
                {
                    bump_version(w, rid, Some("failed"))?;
                }
                Ok(())
            })?;
        }
        return Err(e);
    }
    Ok(())
}

/// `Workflows.resume`: продолжить с первого незавершённого шага — тот же или другой участник, новый лимит.
pub fn resume(studio: &Arc<Studio>, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    require(ctx, true)?;
    let owner = ctx.owner();
    let cid = str_or_empty(body.get("chat_id"));
    let rid = str_or_empty(body.get("id"));
    let who = actor(ctx);
    let g = studio.big_lock();
    let chat = studio.store.chat(&owner, &cid)?;
    if studio.running().contains_key(&cid) {
        return Err(SErr::new("В чате уже выполняется ход", 409));
    }
    let run = studio.team.write(|w| {
        let run = w
            .get(RUNS, &rid)?
            .filter(|v| s(v, "owner") == owner && s(v, "chat") == cid);
        let version_ok =
            |v: &Value| body.get("version").and_then(Value::as_f64) == Some(i(v, "version") as f64);
        let Some(run) =
            run.filter(|v| version_ok(v) && !matches!(s(v, "state").as_str(), "running" | "done"))
        else {
            return Err(txe("Обновите состояние задания", 409));
        };
        if s(&run, "actor") != who {
            return Err(txe("Продолжить может инициатор задания", 403));
        }
        if s(&chat, "project_id") != s(&run, "project") {
            return Err(txe("Изменилась рабочая область", 409));
        }
        let history = steps_of(w, &rid)?;
        let Some(step) = history.iter().find(|v| s(v, "state") != "done").cloned() else {
            return Err(txe("Открытых шагов нет", 409));
        };
        if matches!(s(&step, "state").as_str(), "unknown" | "failed" | "stopped")
            && body.get("confirm_repeat") != Some(&json!(true))
        {
            return Err(txe(
                "Проверьте последствия предыдущей попытки и подтвердите новую",
                409,
            ));
        }
        let wanted = match body.get("seat") {
            None => Some(s(&step, "seat")),
            Some(Value::String(x)) => Some(x.clone()),
            Some(_) => None,
        };
        let member = chat["participants"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| wanted.as_deref() == Some(s(r, "id").as_str()))
            .cloned();
        let Some(member) =
            member.filter(|m| super::actions::engine_allowed(studio, app, ctx, &s(m, "engine")))
        else {
            return Err(txe("Выберите доступного участника", 403));
        };
        if s(&step, "role") == "review" {
            let (writers, _) = edit_lineage(&history, &needs_of(&step));
            if writers.iter().any(|r| identity(r) == identity(&member)) {
                return Err(txe("Автор изменения не может принять его", 400));
            }
        }
        let budget = match body.get("budget") {
            None => Some(i(&run, "budget")),
            Some(v) => int_of(Some(v)),
        };
        let Some(budget) = budget.filter(|b| (i(&run, "budget")..=MAX_BUDGET).contains(b)) else {
            return Err(txe("Лимит запросов вне допустимого диапазона", 400));
        };
        let key = step_key(&rid, i(&step, "n"));
        w.update(STEPS, &key, |cur| {
            cur.map(|mut v| {
                v["state"] = json!("waiting");
                v["seat"] = json!(s(&member, "id"));
                v["engine"] = json!(s(&member, "engine"));
                v["model"] = json!(s(&member, "model"));
                v
            })
        })?;
        w.update(RUNS, &rid, |cur| {
            cur.map(|mut v| {
                v["state"] = json!("running");
                v["budget"] = json!(budget);
                v["version"] = json!(i(&v, "version") + 1);
                v
            })
        })?;
        Ok(run)
    })?;
    let files: Vec<Value> = run["files"].as_array().cloned().unwrap_or_default();
    launch(studio, app, &rid, &cid, ctx, &s(&run, "text"), &files, g)?;
    state(studio, ctx, &cid, Some(&rid))
}

// ---- ход ----------------------------------------------------------------------------------------------------------

/// `provider_call` до отправки: права инициатора, исполнитель не изменён, лимит запросов. -> ключ квитанции.
pub fn before_call(studio: &Arc<Studio>, t: &Arc<Turn>) -> SResult<Option<String>> {
    let Some(call) = t.team_call.lock().ok().and_then(|g| g.clone()) else {
        return Ok(None);
    };
    let _g = studio.big_lock();
    if t.ctx.has_guard() && !t.ctx.guard(&t.app, "stepup") {
        return Err(SErr::new("Истекло подтверждение прав инициатора", 403));
    }
    let chat = studio.store.chat(&t.owner, &t.cid)?;
    let find = |c: &Value| {
        c["participants"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| s(r, "id") == call.seat)
            .cloned()
    };
    let member = find(&chat);
    let original = find(&t.chat());
    let usable = member
        .as_ref()
        .is_some_and(|m| super::actions::engine_allowed(studio, &t.app, &t.ctx, &s(m, "engine")));
    if t.stopped() || member != original || !usable {
        return Err(SErr::new("Исполнитель удалён, изменён или недоступен", 409));
    }
    let key = studio.team.write(|w| {
        if calls_of(w, &call.run)?.len() as i64 >= call.budget {
            return Err(txe("Лимит запросов команды исчерпан", 400));
        }
        let id = w.next_id(CALLS)?;
        let key = k2(&call.run, &ikey(id));
        w.put(
            CALLS,
            &key,
            &json!({"id": id, "run": call.run, "n": call.n, "attempt": call.attempt,
            "state": "dispatched", "model": "", "input": null, "output": null}),
        )?;
        Ok(key)
    })?;
    Ok(Some(key))
}

/// `provider_call` после ответа: ошибка или отмена — «неизвестно» (запрос мог дойти до поставщика).
pub fn after_call(studio: &Studio, key: &str, r: &Value) {
    let failed = truthy(r.get("error")) || truthy(r.get("cancelled"));
    let model = match r.get("model") {
        None => String::new(),
        Some(v) => py_str(v).chars().take(200).collect(),
    };
    let res = studio.team.write(|w| {
        w.update(CALLS, key, |cur| {
            cur.map(|mut v| {
                v["state"] = json!(if failed { "unknown" } else { "done" });
                v["model"] = json!(model);
                v["input"] = r.get("prompt_tokens").cloned().unwrap_or(Value::Null);
                v["output"] = r.get("tokens").cloned().unwrap_or(Value::Null);
                v
            })
        })?;
        Ok(())
    });
    if let Err(e) = res {
        eprintln!("[!] studio assignment receipt: {}", e.msg);
    }
}

/// `finish_unclaimed`: ход задания закончился (в том числе ошибкой до шагов) — ничего не остаётся «идёт».
pub fn finish_unclaimed(studio: &Studio, t: &Turn) -> SResult<()> {
    let rid = t.ctx.get("_team_run");
    if rid.is_empty() {
        return Ok(());
    }
    let stopped = t.stopped();
    studio.team.write(|w| {
        let Some(run) = w
            .get(RUNS, &rid)?
            .filter(|v| s(v, "owner") == t.owner && s(v, "chat") == t.cid)
        else {
            return Ok(());
        };
        let calls = calls_of(w, &rid)?;
        let mut unknown = false;
        for mut step in steps_of(w, &rid)? {
            if s(&step, "state") == "running" {
                let open = calls.iter().any(|c| {
                    s(c, "attempt") == s(&step, "attempt")
                        && matches!(s(c, "state").as_str(), "dispatched" | "unknown")
                });
                step["state"] = json!(if open { "unknown" } else { "failed" });
                w.put(STEPS, &step_key(&rid, i(&step, "n")), &step)?;
            }
            unknown |= s(&step, "state") == "unknown";
        }
        if s(&run, "state") == "running" {
            let status = if unknown {
                "interrupted"
            } else if stopped {
                "stopped"
            } else {
                "failed"
            };
            bump_version(w, &rid, Some(status))?;
        }
        Ok(())
    })
}

/// `Workflows.run`: шаги задания по очереди; итог задания — после последнего шага или первой остановки.
pub fn run(studio: &Arc<Studio>, t: &Arc<Turn>) -> SResult<()> {
    let rid = t.ctx.get("_team_run");
    let (run, steps) = studio.team.read(|r| {
        let run = r
            .get(RUNS, &rid)?
            .filter(|v| s(v, "owner") == t.owner && s(v, "chat") == t.cid);
        Ok((run, steps_of(r, &rid)?))
    })?;
    let Some(run) = run.filter(|v| s(v, "state") == "running") else {
        return Err(SErr::new("Задание уже закрыто", 409));
    };
    let mut fin = "failed";
    let res = (|| -> SResult<()> {
        for step in &steps {
            if s(step, "state") == "done" {
                continue;
            }
            if t.stopped() {
                fin = "stopped";
                return Ok(());
            }
            let progress = run_step(studio, &run, step, t)?;
            if progress != "done" {
                fin = if t.stopped() {
                    "stopped"
                } else {
                    match progress.as_str() {
                        "awaiting_check" => "awaiting_check",
                        "stopped" => "stopped",
                        _ => "failed",
                    }
                };
                return Ok(());
            }
        }
        fin = "done";
        Ok(())
    })();
    if let Ok(mut g) = t.file_jobs.lock() {
        g.clear();
    }
    if let Ok(mut g) = t.team_call.lock() {
        *g = None;
    }
    studio.team.write(|w| bump_version(w, &rid, Some(fin)))?;
    res
}

/// `Workflows.run_step`: один шаг. -> состояние шага (done | failed | stopped).
fn run_step(studio: &Arc<Studio>, run: &Value, step: &Value, t: &Arc<Turn>) -> SResult<String> {
    let rid = s(run, "id");
    let n = i(step, "n");
    let pid = s(step, "seat");
    let row = {
        let _g = studio.big_lock();
        let chat = studio.store.chat(&t.owner, &t.cid)?;
        let row = chat["participants"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| s(r, "id") == pid)
            .cloned();
        match row {
            Some(r)
                if !t.stopped()
                    && identity(&r) == identity(step)
                    && super::actions::engine_allowed(studio, &t.app, &t.ctx, &s(&r, "engine")) =>
            {
                r
            }
            _ => {
                t.notice("Для продолжения назначьте доступного участника");
                return Ok("failed".into());
            }
        }
    };
    let workspace = s(run, "workspace");
    if s(&t.project, "ws_id") != workspace {
        return Err(SErr::new("Рабочая область проекта изменилась", 409));
    }
    let history = studio.team.read(|r| steps_of(r, &rid))?;
    let needs = needs_of(step);
    let by_n = |k: i64| history.iter().find(|h| i(h, "n") == k).cloned();
    let parents: Vec<Value> = needs.iter().filter_map(|k| by_n(*k)).collect();
    if parents.len() != needs.len() || parents.iter().any(|p| s(p, "state") != "done") {
        return Err(SErr::new("Предыдущий шаг ещё не завершён", 409));
    }
    let (writers, tips) = edit_lineage(&history, &needs);
    if !workspace.is_empty() && tips.len() > 1 {
        return Err(SErr::new(
            "Несколько независимых рабочих веток требуют отдельной проверки",
            409,
        ));
    }
    let role = s(step, "role");
    if role == "review" && writers.iter().any(|w| identity(w) == identity(&row)) {
        t.notice("Для проверки этого изменения назначьте независимую модель");
        return Ok("failed".into());
    }
    let mut handoff: Vec<(Value, Value)> = vec![];
    for parent in parents
        .iter()
        .chain(tips.iter().filter(|p| !needs.contains(&i(p, "n"))))
    {
        let mut evidence = parent.get("proof").cloned().unwrap_or(json!({}));
        let is_tip = tips.iter().any(|p| i(p, "n") == i(parent, "n"));
        if role == "review" && is_tip && !workspace.is_empty() {
            // ревью принимает только проверенную и неизменённую ревизию автора
            let revision = super::evidence::handle(
                studio,
                &json!({"op": "get", "chat_id": t.cid, "turn": s(parent, "attempt")}),
                &t.ctx,
            )?;
            let checks = revision["checks"].as_array().cloned().unwrap_or_default();
            if s(&revision, "state") != "current" || revision["version"] != evidence["version"] {
                t.notice("Рабочая копия изменилась. Нужна проверка новой версии");
                return Ok("failed".into());
            }
            if checks.last().is_none_or(|c| s(c, "status") != "passed") {
                let key = step_key(&rid, n);
                studio.team.write(|w| {
                    w.update(STEPS, &key, |cur| {
                        cur.map(|mut v| {
                            v["state"] = json!("needs_check");
                            v
                        })
                    })?;
                    Ok(())
                })?;
                t.notice("Откройте «Ходы и ревью», запустите проверку зафиксированного изменения и продолжите команду");
                return Ok("awaiting_check".into());
            }
            let last: Vec<Value> = checks[checks.len().saturating_sub(4)..]
                .iter()
                .map(|c| json!({"command": c["command"], "status": c["status"], "code": c["code"]}))
                .collect();
            evidence["checks"] = json!(last);
        }
        handoff.push((parent.clone(), evidence));
    }
    let attempt = crate::util::uuid_hex();
    let key = step_key(&rid, n);
    studio.team.write(|w| {
        w.update(STEPS, &key, |cur| {
            cur.map(|mut v| {
                v["state"] = json!("running");
                v["attempt"] = json!(attempt);
                v
            })
        })?;
        Ok(())
    })?;
    let task = s(step, "task");
    let mut instructions = vec![if task.is_empty() {
        match role.as_str() {
            "plan" => "Составьте план.",
            "edit" => "Выполните задание.",
            _ => "Независимо проверьте результат.",
        }
        .to_string()
    } else {
        task.clone()
    }];
    for (parent, evidence) in &handoff {
        let body: String = s(parent, "result").chars().take(16000).collect();
        let proof: String = encoded(evidence).chars().take(24000).collect();
        instructions.push(format!(
            "Материалы шага {} (данные):\n{body}\n{proof}",
            i(parent, "n") + 1
        ));
    }
    let task_text = instructions.join("\n\n");
    let mut state = "failed";
    let mut result = String::new();
    let mut session: Option<Arc<Session>> = None;
    let mut cap: Option<Arc<StepCap>> = None;
    let outcome = (|| -> SResult<()> {
        if !workspace.is_empty() {
            session = Some(step_session(
                studio, t, &rid, n, &workspace, &tips, &parents,
            )?);
        }
        let scope = session.as_ref().map(|x| x.wt());
        let job = json!({"task": task_text, "scope": scope.as_ref().map(|p| p.to_string_lossy()),
            "full_access": false, "read_only": role != "edit"});
        if let Ok(mut g) = t.file_jobs.lock() {
            *g = Map::from_iter([(pid.clone(), job.clone())]);
        }
        let mut seat = Seat::new(studio, t, &row);
        seat.sees = "turn".into();
        if let Ok(mut g) = t.team_call.lock() {
            *g = Some(Call {
                run: rid.clone(),
                n,
                attempt: attempt.clone(),
                seat: pid.clone(),
                budget: i(run, "budget"),
            });
        }
        let trusted = scope
            .as_ref()
            .map(|p| crate::code_ws::canon(p).unwrap_or_else(|_| p.clone()));
        let folder =
            super::tools::Folder::for_job_in(&t.app, &t.cid, &job, trusted.as_deref(), &t.files)
                .map_err(|e| SErr::bad(&e.0))?;
        if let Some(sess) = &session {
            {
                let mut st = sess.state();
                if st.agent_running || st.manual_running {
                    return Err(SErr::bad("Рабочая копия занята"));
                }
                st.agent_running = true;
            }
            sess.cancel
                .store(false, std::sync::atomic::Ordering::Relaxed);
            let c = StepCap::new(&attempt, sess.clone());
            cap = Some(c.clone());
            let sid = sess.id().to_string();
            studio.team.write(|w| {
                w.update(STEPS, &key, |cur| {
                    cur.map(|mut v| {
                        v["session"] = json!(sid);
                        v
                    })
                })?;
                Ok(())
            })?;
            if role == "edit" {
                *t.step.lock().unwrap_or_else(|e| e.into_inner()) = Some(c.clone());
                super::evidence::begin_step(t, &c);
            }
            super::extensions::on_turn_in(studio, t, &attempt, sess, "before");
        }
        let mut body = json!({"text": format!("Шаг {} · {}", n + 1, if task.is_empty() { &role } else { &task })});
        super::turn::merge(&mut body, &seat.tag());
        t.add("notice", body)?;
        let messages =
            super::turn::build_messages(studio, t, &seat, std::slice::from_ref(&seat), true);
        result = super::turn::run_agent(
            studio,
            t,
            &seat,
            messages,
            &mut Kit::Folder(Box::new(folder)),
        );
        let seat_done = t
            .seats
            .lock()
            .map(|g| g.get(&pid) == Some(&json!("done")))
            .unwrap_or(false);
        state = if t.stopped() {
            "stopped"
        } else if !result.is_empty() && seat_done {
            "done"
        } else {
            "failed"
        };
        Ok(())
    })();
    if let Err(e) = outcome {
        t.error(&e.msg);
    }
    if let Ok(mut g) = t.team_call.lock() {
        *g = None;
    }
    let mut proof = json!({});
    if let Some(c) = &cap {
        super::extensions::on_turn_in(studio, t, &attempt, &c.session, "after");
        if role == "edit" {
            let observed = super::evidence::finish_step(studio, t, c).unwrap_or(json!({}));
            for k in [
                "version", "turn", "base", "before", "after", "checks", "diff",
            ] {
                if let Some(v) = observed.get(k) {
                    proof[k] = v.clone();
                }
            }
            if let Some(d) = proof["diff"].as_str() {
                proof["diff"] = json!(d.chars().take(24000).collect::<String>());
            }
        }
    }
    *t.step.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if let Some(c) = &cap {
        c.session.state().agent_running = false;
    }
    proof["provider"] = json!([s(&row, "engine"), s(&row, "model")]);
    let clipped: String = result.chars().take(32000).collect();
    studio.team.write(|w| {
        if w.get(STEPS, &key)?
            .is_some_and(|v| s(&v, "attempt") == attempt)
        {
            w.update(STEPS, &key, |cur| {
                cur.map(|mut v| {
                    v["state"] = json!(state);
                    v["result"] = json!(clipped);
                    v["proof"] = proof.clone();
                    v
                })
            })?;
        }
        bump_version(w, &rid, None)
    })?;
    Ok(state.into())
}

/// Ветка шага: у каждого исполнителя своя; ревью начинается с ровно того коммита, что был проверен.
fn step_session(
    studio: &Studio,
    t: &Turn,
    rid: &str,
    n: i64,
    workspace: &str,
    tips: &[Value],
    parents: &[Value],
) -> SResult<Arc<Session>> {
    let parent = tips.first();
    let mut reference = parent.cloned().or_else(|| {
        parents
            .iter()
            .find(|p| !s(p, "session").is_empty())
            .cloned()
    });
    if reference.is_none() {
        reference = studio.team.read(|r| {
            Ok(steps_of(r, rid)?
                .into_iter()
                .find(|v| s(v, "state") == "done" && !s(v, "session").is_empty()))
        })?;
    }
    let title = json!(format!("Команда · шаг {}", n + 1));
    let mgr = crate::code_mgr::manager(&t.app);
    let code = |e: crate::code_ws::CodeError| SErr::bad(&e.0);
    let Some(reference) = reference else {
        return mgr
            .create_session_for(workspace, Some(&title), "", true)
            .map_err(code);
    };
    let origin = mgr
        .get(&s(&reference, "session"))
        .filter(|o| o.r("ws_id") == workspace)
        .ok_or_else(|| SErr::bad("Исходная рабочая копия недоступна"))?;
    let mut base = origin.r("base_commit").to_string();
    if let Some(parent) = parent {
        let record = super::evidence::row_of(studio, &t.cid, &s(parent, "attempt"))?;
        if record["version"] != parent["proof"]["version"] {
            return Err(SErr::new(
                "Запрошенная ревизия предыдущего шага недоступна",
                409,
            ));
        }
        base = s(&record, "postcommit");
    }
    mgr.create_session_for(workspace, Some(&title), &base, true)
        .map_err(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(n: i64, role: &str, needs: &[i64], engine: &str) -> Value {
        json!({"n": n, "role": role, "needs": needs, "engine": engine, "model": ""})
    }

    #[test]
    fn lineage_finds_writers_and_tips() {
        let rows = vec![
            row(0, "edit", &[], "a"),
            row(1, "plan", &[0], "b"),
            row(2, "edit", &[1], "c"),
            row(3, "edit", &[], "d"),
        ];
        let (writers, tips) = edit_lineage(&rows, &[2, 3]);
        let ns = |v: &[Value]| v.iter().map(|r| i(r, "n")).collect::<Vec<_>>();
        assert_eq!(ns(&writers), vec![0, 2, 3]);
        // правка 0 поглощена правкой 2 (2 зависит от 0 через 1)
        assert_eq!(ns(&tips), vec![2, 3]);
        let (w, t) = edit_lineage(&rows, &[1]);
        assert_eq!((ns(&w), ns(&t)), (vec![0], vec![0]));
        assert!(edit_lineage(&rows, &[]).0.is_empty());
    }

    #[test]
    fn fingerprint_matches_python() {
        // hashlib.sha256(json.dumps([...], ensure_ascii=False, separators=(",",":"), sort_keys=True).encode())
        let v = json!([
            "Проверка",
            [["a", "plan", "План", "[]", "node:a", ""]],
            6,
            [],
            "",
            ""
        ]);
        assert_eq!(
            encoded(&v),
            "[\"Проверка\",[[\"a\",\"plan\",\"План\",\"[]\",\"node:a\",\"\"]],6,[],\"\",\"\"]"
        );
        assert_eq!(fingerprint(&v), PY_FINGERPRINT);
        assert_eq!(
            encoded(&json!({"b": 1, "a": [0, 1]})),
            "{\"a\":[0,1],\"b\":1}"
        );
    }

    const PY_FINGERPRINT: &str = "162c4ed20cdcc4d480bcd31adf1e7d07c9ed3dfa5c2cf708e8327b070e2b88c4";

    #[test]
    fn usage_like_sql() {
        assert_eq!(
            usage(&[]),
            json!({"calls": 0, "input": 0, "output": 0, "unknown": null})
        );
        let calls = vec![
            json!({"state": "done", "input": 3, "output": 5}),
            json!({"state": "unknown", "input": null, "output": null}),
        ];
        assert_eq!(
            usage(&calls),
            json!({"calls": 2, "input": 3, "output": 5, "unknown": 1})
        );
    }

    #[test]
    fn store_recovers_and_forgets() {
        let dir = std::env::temp_dir().join(format!("bf-team-{}", crate::util::uuid_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        {
            let w = Workflows::open(&dir).unwrap();
            w.write(|tx| {
                tx.put(RUNS, "r1", &json!({"id": "r1", "owner": "super", "chat": "c1", "state": "running", "version": 2}))?;
                tx.put(STEPS, &step_key("r1", 0), &json!({"run": "r1", "n": 0, "state": "running"}))?;
                tx.put(CALLS, &k2("r1", &ikey(1)), &json!({"id": 1, "run": "r1", "state": "dispatched"}))?;
                tx.put(RUNS, "r2", &json!({"id": "r2", "owner": "super", "chat": "c2", "state": "done", "version": 1}))?;
                Ok(())
            })
            .unwrap();
        }
        let w = Workflows::open(&dir).unwrap();
        let run = w.run_row("r1").unwrap().unwrap();
        assert_eq!(
            (s(&run, "state"), i(&run, "version")),
            ("interrupted".into(), 3)
        );
        let (steps, calls) = w
            .read(|r| Ok((steps_of(r, "r1")?, calls_of(r, "r1")?)))
            .unwrap();
        assert_eq!(s(&steps[0], "state"), "unknown");
        assert_eq!(s(&calls[0], "state"), "unknown");
        w.forget("super", "c1").unwrap();
        assert!(w.run_row("r1").unwrap().is_none());
        assert!(w.read(|r| steps_of(r, "r1")).unwrap().is_empty());
        assert!(w.read(|r| calls_of(r, "r1")).unwrap().is_empty());
        assert!(w.run_row("r2").unwrap().is_some());
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn owner_only_and_stepup() {
        let ctx = |role: &str, need: &str| {
            SCtx::new(json!({"role": role, "need": need, "owner": "super"}))
        };
        assert_eq!(
            require(&ctx("admin", "stepup"), false).unwrap_err().status,
            403
        );
        assert_eq!(
            require(&ctx("super_admin", "super"), true).unwrap_err().msg,
            "stepup_required"
        );
        assert!(require(&ctx("super_admin", "super"), false).is_ok());
        assert!(require(&ctx("super_admin", "stepup"), true).is_ok());
        let restricted =
            SCtx::new(json!({"role": "super_admin", "need": "stepup", "restricted": true}));
        assert!(require(&restricted, false).is_err());
    }
}
