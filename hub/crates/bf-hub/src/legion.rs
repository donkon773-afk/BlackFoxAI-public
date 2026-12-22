//! Legion (hub_parts/28_legion.py `r_legion`, `legion_startup_check`; legion_jobs.py `Jobs`/`prepare`) на bf-db:
//! каталог моделей узлов, проверка задания, очередь запусков владельца и исполнитель графа (legion_runtime.rs).
//! Файл истории: `data/legion/runs.redb` (прежний Python — `data/legion/runs.sqlite3`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bf_db::{Db, Read};
use serde_json::{json, Map, Value};

use crate::api::Ctx;
use crate::app::App;
use crate::http::Resp;
use crate::legion_runtime::{self as engine, LegionContext};
use crate::legion_tools as tools;
use crate::util::{now, truthy};
use crate::work::{open_section, sha_hex, sv};

pub const ROLES: [&str; 6] = [
    "extract",
    "reason",
    "code",
    "vision",
    "review",
    "synthesize",
];
const ACTIVE: [&str; 2] = ["queued", "running"];
const MONITOR_INTERVAL: Duration = Duration::from_millis(250);
const ACTIVE_PER_OWNER: usize = 2;
const ACTIVE_TOTAL: usize = 6;
/// Наблюдатели ресурсов во время вызовов (`sensor_slots`).
static SENSOR_SLOTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn limits() -> Value {
    json!({"max_calls": 12, "max_stages": 6, "max_models": 128, "active_per_owner": 2, "active_total": 6})
}

#[derive(Debug)]
pub struct JobError(pub u16, pub String);

fn je(m: impl Into<String>) -> JobError {
    JobError(400, m.into())
}

type R<T> = Result<T, JobError>;

/// Вызов модели: (задание, карточка, сообщения, параметры, флаг остановки) -> ответ.
pub type InvokeFn =
    dyn Fn(&Value, &Value, &[Value], &Value, &Arc<AtomicBool>) -> Value + Send + Sync;
/// Повторная проверка права запуска (вход, роль, kill-switch) во время исполнения.
pub type AuthorizedFn = dyn Fn() -> bool + Send + Sync;

// ---- история и очередь запусков ---------------------------------------------------------------------------------------

pub struct Jobs {
    db: Db,
    live: Mutex<HashMap<String, (String, Arc<AtomicBool>)>>,
    context: Arc<LegionContext>,
}

const T_RUNS: &str = "runs";

fn body_of(rec: &Value) -> Value {
    crate::work::parse(rec.get("body"))
}

fn by_updated_desc(a: &Value, b: &Value) -> std::cmp::Ordering {
    crate::work::fv(b, "updated")
        .partial_cmp(&crate::work::fv(a, "updated"))
        .unwrap_or(std::cmp::Ordering::Equal)
}

impl Jobs {
    pub fn open(root: &std::path::Path) -> Result<Jobs, String> {
        std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
        let db = open_section(
            &root.join("runs.redb"),
            &root.join("runs.sqlite3"),
            |w, rows| crate::work::import_rows(w, &rows, T_RUNS, |v| sv(v, "id").into()),
        )?;
        // начатые до перезапуска запуски не повторяются
        db.write(|w| {
            for (k, mut rec) in w.scan(T_RUNS)? {
                let mut row = body_of(&rec);
                if ACTIVE.contains(&sv(&row, "status")) {
                    let t = now();
                    row["status"] = json!("interrupted");
                    row["error"] = json!("Хаб был перезапущен");
                    row["updated"] = json!(t);
                    rec["updated"] = json!(t);
                    rec["body"] = json!(crate::util::dumps(&row));
                    w.put(T_RUNS, &k, &rec)?;
                }
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        Ok(Jobs {
            db,
            live: Mutex::new(HashMap::new()),
            context: Arc::new(LegionContext::new()),
        })
    }

    fn live(&self) -> std::sync::MutexGuard<'_, HashMap<String, (String, Arc<AtomicBool>)>> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, row: &Value) {
        let key = sv(row, "id").to_string();
        let _ = self.db.write(|w| {
            if let Some(mut rec) = w.get(T_RUNS, &key)? {
                rec["updated"] = row["updated"].clone();
                rec["body"] = json!(crate::util::dumps(row));
                w.put(T_RUNS, &key, &rec)?;
            }
            Ok(())
        });
    }

    pub fn list(&self, owner: &str) -> R<Vec<Value>> {
        let mut rows = self
            .db
            .read(|r| {
                Ok(r.scan(T_RUNS)?
                    .into_iter()
                    .map(|(_, v)| v)
                    .filter(|v| sv(v, "owner") == owner)
                    .collect::<Vec<_>>())
            })
            .map_err(|_| JobError(503, "История запусков временно недоступна".into()))?;
        rows.sort_by(by_updated_desc);
        let mut out = vec![];
        for rec in rows.iter().take(40) {
            let b = body_of(rec);
            let mut s = json!({"id": rec["id"], "task": b.get("task").and_then(Value::as_str).map(|t| crate::work::take(t, 220)),
                "mode": b.get("mode").cloned().unwrap_or(Value::Null), "status": b.get("status").cloned().unwrap_or(Value::Null),
                "created": b.get("created").cloned().unwrap_or(Value::Null), "updated": rec["updated"]});
            if ACTIVE.contains(&sv(&s, "status")) && !self.live().contains_key(sv(rec, "id")) {
                let cur = self.get(owner, sv(rec, "id"))?;
                s["status"] = cur["status"].clone();
                s["updated"] = cur["updated"].clone();
            }
            out.push(s);
        }
        out.sort_by(by_updated_desc);
        Ok(out)
    }

    pub fn get(&self, owner: &str, key: &str) -> R<Value> {
        let rec = self
            .db
            .read(|r| r.get(T_RUNS, key))
            .map_err(|e| JobError(500, e.to_string()))?
            .filter(|r| sv(r, "owner") == owner);
        let Some(mut rec) = rec else {
            return Err(JobError(404, "Запуск не найден".into()));
        };
        let mut row = body_of(&rec);
        if ACTIVE.contains(&sv(&row, "status")) {
            let live = self.live().get(key).map(|(_, e)| e.load(Ordering::SeqCst));
            match live {
                Some(flag) => row["cancel_requested"] = json!(flag),
                None => {
                    let t = now();
                    row["status"] = json!("interrupted");
                    row["error"] = json!("Исполнитель запуска завершился");
                    row["updated"] = json!(t);
                    rec["updated"] = json!(t);
                    rec["body"] = json!(crate::util::dumps(&row));
                    let _ = self.db.write(|w| w.put(T_RUNS, key, &rec));
                }
            }
        }
        Ok(row)
    }

    pub fn start(
        &'static self,
        owner: &str,
        body: &Value,
        catalog: &[Value],
        invoke: Arc<InvokeFn>,
        authorized: Arc<AuthorizedFn>,
    ) -> R<Value> {
        let (mut req, selected) = prepare(body, catalog, owner)?;
        let t = now();
        let key = crate::util::uuid_hex();
        req["run_id"] = json!(key);
        let row = json!({"id": key, "task": req["prompt"], "mode": req["pool"], "exchange_format": req["exchange_format"], "created": t, "updated": t,
            "status": "queued", "max_calls": req["max_calls"], "events": [], "steps": [], "metrics": {}, "resources": [], "answer": "", "error": ""});
        let event = Arc::new(AtomicBool::new(false));
        {
            let mut live = self.live();
            if live.values().filter(|(w, _)| w == owner).count() >= ACTIVE_PER_OWNER
                || live.len() >= ACTIVE_TOTAL
            {
                return Err(JobError(
                    429,
                    "Достигнут предел одновременных запусков".into(),
                ));
            }
            self.db
                .write(|w| {
                    // хранятся 100 последних завершённых запусков владельца
                    let mut done: Vec<Value> = w
                        .scan(T_RUNS)?
                        .into_iter()
                        .map(|(_, v)| v)
                        .filter(|v| sv(v, "owner") == owner && !ACTIVE.contains(&sv(&body_of(v), "status")))
                        .collect();
                    done.sort_by(by_updated_desc);
                    for old in done.iter().skip(99) {
                        w.del(T_RUNS, sv(old, "id"))?;
                    }
                    w.put(T_RUNS, &key, &json!({"id": key, "owner": owner, "updated": t, "body": crate::util::dumps(&row)}))
                })
                .map_err(|e| JobError(503, e.to_string()))?;
            live.insert(key.clone(), (owner.to_string(), event.clone()));
        }
        let k2 = key.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("legion-{}", &key[..8]))
            .spawn(move || self.work(row, req, selected, invoke, authorized, event));
        if spawned.is_err() {
            self.live().remove(&k2);
            let mut r = self.get(owner, &k2)?;
            r["status"] = json!("error");
            r["error"] = json!("Не удалось запустить рабочий поток");
            r["updated"] = json!(now());
            self.save(&r);
            return Err(JobError(503, "Не удалось запустить рабочий поток".into()));
        }
        self.get(owner, &k2)
    }

    fn work(
        &'static self,
        row: Value,
        req: Value,
        selected: Vec<Value>,
        invoke: Arc<InvokeFn>,
        authorized: Arc<AuthorizedFn>,
        cancel: Arc<AtomicBool>,
    ) {
        let row = Arc::new(Mutex::new(row));
        let closed = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let jobs: &'static Jobs = self;
        let update = {
            let (row, closed) = (row.clone(), closed.clone());
            move |fields: Value| {
                let mut r = row.lock().unwrap_or_else(|e| e.into_inner());
                if closed.load(Ordering::SeqCst) {
                    return;
                }
                for (k, v) in fields.as_object().into_iter().flatten() {
                    r[k.as_str()] = v.clone();
                }
                r["updated"] = json!(now());
                jobs.save(&r);
            }
        };
        let update = Arc::new(update);
        let latest: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(vec![]));
        let max_calls = req["max_calls"].clone();
        let emit: Arc<engine::Emit> = {
            let (latest, update, row) = (latest.clone(), update.clone(), row.clone());
            Arc::new(move |item: Value| {
                let mut l = latest.lock().unwrap_or_else(|e| e.into_inner());
                let id = sv(&item, "id").to_string();
                match l.iter_mut().find(|(k, _)| *k == id) {
                    Some(e) => e.1 = item.clone(),
                    None => l.push((id, item.clone())),
                }
                let steps: Vec<Value> = l.iter().map(|(_, v)| v.clone()).collect();
                let attempts: Vec<&Value> = steps
                    .iter()
                    .filter(|s| sv(s, "status") != "skipped")
                    .collect();
                let mut metrics = json!({"calls": attempts.len(), "max_calls": max_calls, "elapsed_ms": started.elapsed().as_millis() as i64});
                for field in ["prompt_tokens", "completion_tokens", "cached_prompt_tokens"] {
                    let known: Vec<i64> = attempts
                        .iter()
                        .filter_map(|s| s.get(field).filter(|v| v.is_i64()).and_then(Value::as_i64))
                        .collect();
                    let sum: i64 = known.iter().sum();
                    metrics[field] = if known.len() == attempts.len() {
                        json!(sum)
                    } else {
                        Value::Null
                    };
                    metrics[format!("known_{field}").as_str()] = json!(sum);
                }
                metrics["provider_cache_reports"] = json!(attempts
                    .iter()
                    .filter(|s| s.get("cached_prompt_tokens").is_some_and(Value::is_i64))
                    .count());
                let mut event = item.clone();
                if let Some(o) = event.as_object_mut() {
                    o.shift_remove("output");
                    o.shift_remove("evidence");
                    o.insert("at".into(), json!(now()));
                }
                let mut events = row.lock().unwrap_or_else(|e| e.into_inner())["events"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                events.push(event);
                let skip = events.len().saturating_sub(120);
                let events: Vec<Value> = events.into_iter().skip(skip).collect();
                drop(l);
                update(json!({"events": events, "steps": steps, "metrics": metrics}));
            })
        };
        let allowed = {
            let a = authorized.clone();
            move || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| a())).unwrap_or(false)
        };
        let allowed = Arc::new(allowed);
        // замеры ресурсов кандидата: последний замер и пики по каждому кандидату (`measure` в legion_jobs.work)
        let readings: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(vec![]));
        let measure = {
            let (readings, update, closed) = (readings.clone(), update.clone(), closed.clone());
            Arc::new(move |candidate: &Value| {
                let mut data = sample(candidate);
                if data.as_object().is_none_or(|m| m.is_empty()) || closed.load(Ordering::SeqCst) {
                    return;
                }
                let id = sv(candidate, "id").to_string();
                let mut r = readings.lock().unwrap_or_else(|e| e.into_inner());
                let prior = r
                    .iter()
                    .find(|(k, _)| *k == id)
                    .map(|(_, v)| v.clone())
                    .unwrap_or(json!({}));
                if prior.as_object().is_some_and(|m| !m.is_empty())
                    && data.get("observed_at") == prior.get("observed_at")
                {
                    return;
                }
                for field in ["vram_used_mb", "gpu_pct", "cpu_pct", "ram_used_mb"] {
                    let peak = prior
                        .get(format!("peak_{field}").as_str())
                        .filter(|v| !v.is_null());
                    let value = data.get(field).filter(|v| !v.is_null());
                    let out = match (peak, value) {
                        (Some(p), Some(v)) => {
                            if v.as_f64().unwrap_or(f64::MIN) > p.as_f64().unwrap_or(f64::MIN) {
                                v.clone()
                            } else {
                                p.clone()
                            }
                        }
                        (None, v) => v.cloned().unwrap_or(Value::Null),
                        (Some(p), None) => p.clone(),
                    };
                    data[format!("peak_{field}").as_str()] = out;
                }
                match r.iter_mut().find(|(k, _)| *k == id) {
                    Some(e) => e.1 = data,
                    None => r.push((id, data)),
                }
                let list: Vec<Value> = r.iter().map(|(_, v)| v.clone()).collect();
                drop(r);
                update(json!({"resources": list}));
            })
        };
        let dispatch: Arc<engine::Invoke> = {
            let (cancel, req, invoke, allowed, measure, closed) = (
                cancel.clone(),
                req.clone(),
                invoke.clone(),
                allowed.clone(),
                measure.clone(),
                closed.clone(),
            );
            Arc::new(
                move |candidate: &Value,
                      messages: &[Value],
                      opts: &Value,
                      token: &Arc<AtomicBool>| {
                    if cancel.load(Ordering::SeqCst) || !allowed() {
                        cancel.store(true, Ordering::SeqCst);
                        return json!({"error": "Запуск отменён или доступ отозван"});
                    }
                    let finished = Arc::new(AtomicBool::new(false));
                    {
                        let (finished, cancel, token, allowed) = (
                            finished.clone(),
                            cancel.clone(),
                            token.clone(),
                            allowed.clone(),
                        );
                        let _ = std::thread::Builder::new()
                            .name("legion-auth".into())
                            .spawn(move || loop {
                                std::thread::sleep(MONITOR_INTERVAL);
                                if finished.load(Ordering::SeqCst) {
                                    return;
                                }
                                if cancel.load(Ordering::SeqCst) || !allowed() {
                                    token.store(true, Ordering::SeqCst);
                                    cancel.store(true, Ordering::SeqCst);
                                    return;
                                }
                            });
                    }
                    // замеры ресурсов узла, пока идёт вызов: не больше ACTIVE_TOTAL наблюдателей на хаб
                    // занять место наблюдателя (вместо устаревшего fetch_update; try_update — новее MSRV 1.89)
                    let took = {
                        let mut n = SENSOR_SLOTS.load(Ordering::SeqCst);
                        loop {
                            if n >= ACTIVE_TOTAL {
                                break false;
                            }
                            match SENSOR_SLOTS.compare_exchange_weak(
                                n,
                                n + 1,
                                Ordering::SeqCst,
                                Ordering::SeqCst,
                            ) {
                                Ok(_) => break true,
                                Err(cur) => n = cur,
                            }
                        }
                    };
                    if took {
                        let (finished, closed, measure, candidate) = (
                            finished.clone(),
                            closed.clone(),
                            measure.clone(),
                            candidate.clone(),
                        );
                        let spawned = std::thread::Builder::new()
                            .name("legion-resource".into())
                            .spawn(move || {
                                'watch: while !finished.load(Ordering::SeqCst)
                                    && !closed.load(Ordering::SeqCst)
                                {
                                    measure(&candidate);
                                    for _ in 0..8 {
                                        if finished.load(Ordering::SeqCst) {
                                            break 'watch;
                                        }
                                        std::thread::sleep(MONITOR_INTERVAL);
                                    }
                                }
                                SENSOR_SLOTS.fetch_sub(1, Ordering::SeqCst);
                            });
                        if spawned.is_err() {
                            SENSOR_SLOTS.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    let response = invoke(&req, candidate, messages, opts, token);
                    let out = if !allowed() {
                        token.store(true, Ordering::SeqCst);
                        cancel.store(true, Ordering::SeqCst);
                        json!({"cancelled": true})
                    } else {
                        response
                    };
                    finished.store(true, Ordering::SeqCst);
                    out
                },
            )
        };
        update(json!({"status": "running"}));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            engine::run(
                &req,
                selected,
                dispatch,
                emit,
                cancel.clone(),
                self.context.clone(),
            )
        }));
        let mut fin = match result {
            Ok(Ok(r)) => {
                let mut f = json!({"status": r["status"], "answer": crate::work::take(sv(&r, "answer"), 48000),
                    "error": crate::work::take(&crate::util::py_str(&r["error"]), 800), "metrics": r.get("metrics").cloned().unwrap_or(json!({})),
                    "steps": r["steps"].as_array().map(|a| a.iter().take(100).cloned().collect::<Vec<_>>()).unwrap_or_default(),
                    "warnings": r["warnings"].as_array().map(|a| a.iter().take(12).cloned().collect::<Vec<_>>()).unwrap_or_default()});
                if let Some(v) = r.get("verification") {
                    f["verification"] = v.clone();
                }
                f
            }
            Ok(Err(kind)) => {
                json!({"status": "error", "answer": "", "error": format!("Ошибка выполнения: {kind}")})
            }
            Err(_) => {
                json!({"status": "error", "answer": "", "error": "Ошибка выполнения: Exception"})
            }
        };
        let mut r = row.lock().unwrap_or_else(|e| e.into_inner());
        closed.store(true, Ordering::SeqCst);
        if cancel.load(Ordering::SeqCst) {
            fin["status"] = json!("cancelled");
            fin["answer"] = json!("");
            fin["cancel_requested"] = json!(true);
            if fin.get("verification").is_some() {
                fin["verification"] = json!({"status": "not_checked", "reason": "cancelled"});
            }
        }
        for (k, v) in fin.as_object().into_iter().flatten() {
            r[k.as_str()] = v.clone();
        }
        r["updated"] = json!(now());
        self.save(&r);
        self.live().remove(sv(&r, "id"));
    }

    pub fn halt(&self) -> usize {
        let live = self.live();
        for (_, e) in live.values() {
            e.store(true, Ordering::SeqCst);
        }
        live.len()
    }

    pub fn cancel(&self, owner: &str, key: &str) -> R<Value> {
        let accepted = {
            let live = self.live();
            match live.get(key) {
                Some((w, e)) if w == owner => {
                    e.store(true, Ordering::SeqCst);
                    true
                }
                _ => false,
            }
        };
        let mut row = self.get(owner, key)?;
        row["cancel_accepted"] = json!(accepted);
        Ok(row)
    }
}

fn slot() -> &'static Mutex<Option<(PathBuf, &'static Jobs)>> {
    static S: OnceLock<Mutex<Option<(PathBuf, &'static Jobs)>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

fn service_static() -> Option<&'static Jobs> {
    slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(_, j)| *j)
}

/// Kill-switch: остановить все живые запуски Легиона.
pub fn halt() -> usize {
    service_static().map_or(0, Jobs::halt)
}

fn service(app: &App) -> Result<&'static Jobs, String> {
    let mut g = slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((d, j)) = g.as_ref() {
        if *d == app.data_dir {
            return Ok(j);
        }
    }
    let j: &'static Jobs = Box::leak(Box::new(Jobs::open(&app.data_dir.join("legion"))?));
    *g = Some((app.data_dir.clone(), j));
    Ok(j)
}

/// `_legion_check_required`: адрес узла, которому положен закреплённый контур, достижим только по нему.
pub(crate) fn check_required(
    app: &App,
    url: &str,
    route: Option<&(String, String)>,
) -> Result<(), String> {
    let Some((host, port, _, _)) = crate::outbound::host_port(url) else {
        return Ok(());
    };
    for cfg in app.cfg().nodes.values() {
        let shield = cfg.get("shield").cloned().unwrap_or(json!({}));
        if !truthy(shield.get("required")) {
            continue;
        }
        let addrs = [
            sv(cfg, "endpoint").to_string(),
            cfg.pointer("/telemetry/url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ];
        for a in addrs {
            let Some((h, p, _, _)) = crate::outbound::host_port(&a) else {
                continue;
            };
            if h != host || p != port {
                continue;
            }
            let ident = shield
                .get("identity")
                .filter(|v| truthy(Some(v)))
                .map(crate::util::py_str);
            if route.is_none() || ident.is_none() || route.map(|r| &r.1) != ident.as_ref() {
                return Err("Для узла Легиона требуется закреплённый защищённый контур".into());
            }
        }
    }
    Ok(())
}

// ---- каталог --------------------------------------------------------------------------------------------------------

pub(crate) fn profiles() -> &'static Vec<(regex::Regex, Value)> {
    static P: OnceLock<Vec<(regex::Regex, Value)>> = OnceLock::new();
    P.get_or_init(|| {
        let v: Value = serde_json::from_str(include_str!("../../../defaults/models_info.json"))
            .unwrap_or(Value::Null);
        v["value"]["profiles"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                regex::Regex::new(sv(p, "match"))
                    .ok()
                    .map(|r| (r, p.clone()))
            })
            .collect()
    })
}

/// `models_info.profile(engine, model, label)`.
fn profile(engine: &str, model: &str, label: &str) -> Value {
    let hay = format!(
        "{}|{}|{}||",
        engine.to_lowercase(),
        model.to_lowercase(),
        label.to_lowercase()
    );
    profiles()
        .iter()
        .find(|(rx, _)| rx.is_match(&hay))
        .map(|(_, p)| p.clone())
        .unwrap_or(json!({}))
}

#[allow(clippy::too_many_arguments)]
fn card(
    engine: &str,
    label: &str,
    model: &str,
    pool: &str,
    ready: bool,
    vision: bool,
    group: &str,
    window: Value,
    resource: Value,
    params: &str,
    private: Value,
) -> Value {
    let prof = profile(engine, model, label);
    let scores = prof.get("scores").cloned().unwrap_or(json!({}));
    let mut caps = vec!["text", "extract"];
    for role in ["code", "reason", "review", "fast"] {
        if scores.get(role).and_then(Value::as_f64).unwrap_or(0.0) >= 7.0 {
            caps.push(role);
        }
    }
    if model.to_lowercase().contains("coder") && !caps.contains(&"code") {
        caps.push("code");
    }
    let re = regex::Regex::new(r"(?i)\A(\d+(?:\.\d+)?)\s*B\z").unwrap();
    let mini = re
        .captures(params)
        .and_then(|c| c[1].parse::<f64>().ok())
        .is_some_and(|s| s <= 4.0);
    if mini && !caps.contains(&"fast") {
        caps.push("fast");
    }
    if vision {
        caps.push("vision");
    }
    if caps.contains(&"reason") {
        caps.push("synthesize");
    }
    let resource = if resource.is_null() {
        json!({})
    } else {
        resource
    };
    let load = resource
        .get("gpu_pct")
        .and_then(Value::as_f64)
        .map(|u| json!(u / 100.0))
        .unwrap_or(Value::Null);
    let mut out = json!({"id": engine, "label": label, "model": model, "pool": pool, "ready": ready, "capabilities": caps,
        "resource_group": group, "resource": resource, "load": load, "context_tokens": window, "mini": mini, "scores": scores});
    if let (Some(o), Some(p)) = (out.as_object_mut(), private.as_object()) {
        for (k, v) in p {
            o.insert(k.clone(), v.clone());
        }
    }
    out
}

fn local_group(endpoint: &str) -> String {
    let host = if crate::nodes::is_local_endpoint(endpoint) {
        "localhost".to_string()
    } else {
        crate::nodes::endpoint_host(endpoint)
    };
    format!("node:{}", &sha_hex(&host)[..12])
}

/// `_legion_native_url`: адрес каталога загруженных моделей (LM Studio `/api/v1/models`) рядом с адресом узла.
fn native_url(endpoint: &str) -> String {
    let e = endpoint.trim();
    let (scheme, rest) = e.split_once("://").unwrap_or(("", e));
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let netloc = &rest[..end];
    let mut path = rest[end..]
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_string();
    for suffix in [
        "/v1/chat/completions/",
        "/v1/chat/completions",
        "/v1/",
        "/v1",
    ] {
        if let Some(p) = path.strip_suffix(suffix) {
            path = p.to_string();
            break;
        }
    }
    let prefix = path.trim_end_matches('/');
    let scheme = if scheme.is_empty() {
        String::new()
    } else {
        format!("{scheme}://")
    };
    format!("{scheme}{netloc}{prefix}/api/v1/models")
}

type Instances = Option<Vec<(Value, Value)>>;

/// `_legion_instances`: None — обнаружение не поддерживается, пустой список — узел не отвечает.
fn instances(app: &App, url: &str) -> Instances {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, Instances)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((t, rows)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(url) {
        if t.elapsed() < Duration::from_secs(12) {
            return rows.clone();
        }
    }
    let rows: Instances = match crate::outbound::legion_request_any(
        app,
        "GET",
        url,
        None,
        vec![],
        Duration::from_millis(1500),
        512 * 1024 + 1,
    ) {
        Err(_) => Some(vec![]),
        Ok(r) if r.status >= 300 => {
            if [400, 401, 403, 404, 405, 501].contains(&r.status) {
                None
            } else {
                Some(vec![])
            }
        }
        Ok(r) if r.body.len() > 512 * 1024 => None,
        Ok(r) => match serde_json::from_slice::<Value>(&r.body) {
            Ok(data) if data.get("models").is_some_and(Value::is_array) => Some(
                data["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(256)
                    .filter(|m| m.is_object() && m.get("type") == Some(&json!("llm")))
                    .flat_map(|m| {
                        m.get("loaded_instances")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .take(32)
                            .filter(|i| {
                                i.get("id")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| (1..=200).contains(&s.chars().count()))
                            })
                            .map(|i| (m.clone(), i))
                            .collect::<Vec<_>>()
                    })
                    .collect(),
            ),
            _ => None,
        },
    };
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= 128 {
        g.clear();
    }
    g.insert(url.to_string(), (Instant::now(), rows.clone()));
    rows
}

/// `_legion_resource(key, snapshot)`: загрузка узла по последнему кругу телеметрии.
fn node_resource(app: &App, key: &str) -> Value {
    resource_of(app, key, &crate::telemetry::snapshot())
}

fn resource_of(app: &App, key: &str, snap: &Value) -> Value {
    let data = snap
        .pointer(&format!(
            "/nodes/{}",
            key.replace('~', "~0").replace('/', "~1")
        ))
        .cloned()
        .unwrap_or(json!({}));
    let endpoint = app
        .cfg()
        .nodes
        .get(key)
        .map(|c| sv(c, "endpoint").to_string())
        .unwrap_or_default();
    resource_from(&data, &endpoint)
}

fn resource_from(data: &Value, endpoint: &str) -> Value {
    if !truthy(data.get("online")) {
        return json!({});
    }
    let gpus: Vec<Value> = data
        .get("gpus")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let num = |v: Option<&Value>| v.filter(|x| x.is_number()).and_then(Value::as_f64);
    let total = |field: &str| -> Value {
        let vals: Vec<Option<f64>> = gpus.iter().map(|g| num(g.get(field))).collect();
        if !vals.is_empty() && vals.iter().all(Option::is_some) {
            let all_int = gpus.iter().all(|g| g[field].is_i64() || g[field].is_u64());
            let sum: f64 = vals.iter().flatten().sum();
            if all_int {
                json!(sum as i64)
            } else {
                json!(sum)
            }
        } else {
            Value::Null
        }
    };
    let util = gpus
        .iter()
        .filter_map(|g| g.get("util_percent").filter(|v| v.is_number()))
        .max_by(|a, b| {
            a.as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&b.as_f64().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .cloned()
        .unwrap_or(Value::Null);
    let ram = num(data.pointer("/ram/used_gb"));
    json!({"scope": "node", "network": crate::legion_tools::observation(data, endpoint),
        "observed_at": data.get("updated_at").cloned().unwrap_or(Value::Null),
        "cpu_pct": data.pointer("/cpu/percent").cloned().unwrap_or(Value::Null),
        "ram_used_mb": ram.map(|r| json!((r * 1024.0).round_ties_even() as i64)).unwrap_or(Value::Null),
        "gpu_pct": util, "vram_used_mb": total("mem_used_mb"), "vram_total_mb": total("mem_total_mb")})
}

/// `sample(candidate)` в r_legion: замер ресурсов узла кандидата во время вызова (или датчика модели Студии).
fn sample(candidate: &Value) -> Value {
    let Some(app) = crate::app::global() else {
        return json!({});
    };
    let key = if sv(candidate, "_kind") == "node" {
        sv(candidate, "_key")
    } else {
        sv(candidate, "_sensor")
    };
    if key.is_empty() {
        return json!({});
    }
    let mut data = node_resource(&app, key);
    if data.as_object().is_some_and(|m| !m.is_empty()) {
        data["model"] = candidate.get("id").cloned().unwrap_or(Value::Null);
        data
    } else {
        json!({})
    }
}

/// `_studio_context_limit("node:<key>")`: окно модели узла по последнему наблюдению llama.cpp.
fn context_limit(app: &App, key: &str) -> Value {
    let cfg = app.cfg().nodes.get(key).cloned().unwrap_or(json!({}));
    match crate::resources::context_limit(key, sv(&cfg, "model"), sv(&cfg, "endpoint")) {
        Some((t, _)) if t.fract() == 0.0 => json!(t as i64),
        Some((t, _)) => json!(t),
        None => Value::Null,
    }
}

/// связь: Студия — свои модели, агенты Sky, клиенты CLI и классификатор TypeSafe в каталоге Legion.
/// Студия переносится отдельно; до слияния каталог состоит из узлов кластера.
fn studio_cards(_app: &App, _role: &str) -> Vec<Value> {
    vec![]
}

/// `_legion_cloud_node_reason`: публичный узел годится для облачного контура только по HTTPS или защищённому маршруту.
fn cloud_node_reason(app: &App, cfg: &Value) -> String {
    let endpoint = sv(cfg, "endpoint");
    let (scheme, rest) = endpoint.split_once("://").unwrap_or(("", ""));
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    if crate::nodes::endpoint_host(endpoint).is_empty()
        || netloc.contains('@')
        || endpoint.contains('?')
        || endpoint.contains('#')
    {
        return "Проверьте адрес узла".into();
    }
    let route = crate::shield_net::route(app, endpoint);
    if check_required(app, endpoint, route.as_ref()).is_err() {
        return "Защищённый маршрут узла недоступен".into();
    }
    let scheme = scheme.to_lowercase();
    if scheme != "https"
        && !(scheme == "http" && route.is_some() && truthy(cfg.pointer("/shield/required")))
    {
        return "Для публичного узла требуется HTTPS или защищённый маршрут".into();
    }
    if sv(cfg, "status") == "online" {
        String::new()
    } else {
        "Узел не подтвердил доступность".into()
    }
}

pub fn catalog(app: &App, role: &str, local_only: bool) -> Vec<Value> {
    let mut nodes: Vec<(String, Value)> = app
        .cfg()
        .nodes
        .iter()
        .filter(|(_, v)| {
            v.get("enabled").is_none_or(|e| truthy(Some(e))) && truthy(v.get("endpoint"))
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let local_keys: Vec<String> = nodes
        .iter()
        .filter(|(_, c)| crate::builder::local_url(app, sv(c, "endpoint")))
        .map(|(k, _)| k.clone())
        .collect();
    if local_only {
        nodes.retain(|(k, _)| local_keys.contains(k));
    }
    let local: Vec<&String> = local_keys.iter().collect();
    let mut endpoints: Vec<String> = nodes
        .iter()
        .filter(|(k, c)| {
            local.contains(&k)
                && (sv(c, "status") != "offline"
                    || crate::nodes::is_local_endpoint(sv(c, "endpoint")))
        })
        .map(|(_, c)| native_url(sv(c, "endpoint")))
        .collect();
    endpoints.sort();
    endpoints.dedup();
    let probes: HashMap<String, Instances> = std::thread::scope(|s| {
        let hs: Vec<_> = endpoints
            .iter()
            .map(|u| (u.clone(), s.spawn(move || instances(app, u))))
            .collect();
        hs.into_iter()
            .map(|(u, h)| (u, h.join().unwrap_or(Some(vec![]))))
            .collect()
    });
    let mut out = vec![];
    for (key, cfg) in &nodes {
        let endpoint = sv(cfg, "endpoint");
        let group = local_group(endpoint);
        let res = node_resource(app, key);
        let name = cfg
            .get("name")
            .filter(|v| truthy(Some(v)))
            .and_then(Value::as_str)
            .unwrap_or(key);
        let vision = cfg.get("vision") == Some(&json!(true));
        if !local.contains(&key) {
            let reason = cloud_node_reason(app, cfg);
            out.push(card(
                &format!("node:{key}"),
                name,
                cfg.get("model").filter(|v| truthy(Some(v))).and_then(Value::as_str).unwrap_or("default"),
                "cloud",
                reason.is_empty(),
                vision,
                &group,
                context_limit(app, key),
                res,
                "",
                json!({"_kind": "node", "_key": key, "_url": endpoint, "_instance": "", "provider": "Узел", "reason": reason, "readiness": "configured"}),
            ));
            continue;
        }
        let inst = probes.get(&native_url(endpoint)).cloned().flatten();
        let probed_none =
            !probes.contains_key(&native_url(endpoint)) || probes[&native_url(endpoint)].is_none();
        match inst.filter(|i| !i.is_empty()) {
            Some(list) => {
                let label_base = cfg.get("name").and_then(Value::as_str).unwrap_or(key);
                for (meta, instance) in list {
                    let model = sv(&instance, "id").to_string();
                    out.push(card(
                        &format!("node:{key}/{}", &sha_hex(&model)[..16]),
                        &format!("{label_base} · {model}"),
                        &model,
                        "local",
                        true,
                        meta.get("capabilities").and_then(|c| c.get("vision")) == Some(&json!(true)),
                        &group,
                        instance.get("config").and_then(|c| c.get("context_length")).cloned().unwrap_or(Value::Null),
                        res.clone(),
                        meta.get("params_string").and_then(Value::as_str).unwrap_or(""),
                        json!({"_kind": "node", "_key": key, "_url": endpoint, "_instance": model, "_executor": [group, model],
                            "model_max_context": meta.get("max_context_length").cloned().unwrap_or(Value::Null), "provider": "Узел"}),
                    ));
                }
            }
            None => {
                let model = cfg
                    .get("model")
                    .filter(|v| truthy(Some(v)))
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                out.push(card(
                    &format!("node:{key}"),
                    name,
                    model,
                    "local",
                    probed_none && sv(cfg, "status") == "online",
                    vision,
                    &group,
                    context_limit(app, key),
                    res,
                    "",
                    json!({"_kind": "node", "_key": key, "_url": endpoint, "_instance": "", "provider": "Узел"}),
                ));
            }
        }
    }
    if !local_only {
        out.extend(studio_cards(app, role));
    }
    out
}

// ---- проверка задания (legion_jobs.prepare) ---------------------------------------------------------------------------

/// `prepare(body, catalog, owner)` -> (запрос исполнителю, выбранные карточки).
pub fn prepare(body: &Value, catalog: &[Value], owner: &str) -> R<(Value, Vec<Value>)> {
    let task = body.get("task");
    let pool = body.get("mode").cloned().unwrap_or(json!("local"));
    let pool = pool
        .as_str()
        .filter(|p| ["local", "cloud", "hybrid"].contains(p))
        .unwrap_or("")
        .to_string();
    let task_ok = task
        .and_then(Value::as_str)
        .is_some_and(|t| (1..=20000).contains(&t.trim().chars().count()));
    if !task_ok || pool.is_empty() {
        return Err(je(
            "Укажите задачу до 20000 символов и контур local, cloud или hybrid",
        ));
    }
    let task = task.and_then(Value::as_str).unwrap_or("");
    if pool != "local" && body.get("cloud_confirmed") != Some(&json!(true)) {
        return Err(je("Подтвердите отправку задания в облачный контур"));
    }
    let fmt = body
        .get("exchange_format")
        .cloned()
        .unwrap_or(json!("json"));
    let Some(fmt) = fmt
        .as_str()
        .filter(|f| ["json", "aml", "text", "aml-compact"].contains(f))
        .map(String::from)
    else {
        return Err(je("Неизвестный формат обмена"));
    };
    let mut ledger = body.get("ledger_contract").cloned().unwrap_or(Value::Null);
    if !ledger.is_null() {
        if let Value::String(s) = &ledger {
            if s.len() > 256 * 1024 {
                return Err(je("Некорректные данные реестра"));
            }
            ledger = tools::unique_json(s).ok_or_else(|| je("Некорректные данные реестра"))?;
        }
        if serde_json::to_string(&ledger)
            .map(|s| s.len())
            .unwrap_or(usize::MAX)
            > 256 * 1024
        {
            return Err(je("Размер реестра превышает 256 КиБ"));
        }
        let checked = tools::ledger_evaluate(&ledger, None, &|| false);
        if checked["status"] != "verified" {
            return Err(je(format!(
                "Не удалось проверить реестр: {}",
                sv(&checked, "reason")
            )));
        }
    }
    let result_fields = body.get("result_fields").cloned().unwrap_or(Value::Null);
    if !result_fields.is_null() {
        if !ledger.is_null() {
            let net = if ledger
                .get("numeric")
                .and_then(Value::as_str)
                .unwrap_or("integer")
                == "decimal"
            {
                "string"
            } else {
                "integer"
            };
            if result_fields != json!({"net": net, "used": "integer"}) {
                return Err(je(
                    "Для реестра поля результата должны быть net и used с соответствующими типами",
                ));
            }
        }
        if fmt != "aml-compact" {
            return Err(je(
                "Контракт результата доступен для компактного профиля AML",
            ));
        }
        tools::result_schema(&result_fields).map_err(je)?;
    }
    let budget = match body.get("max_calls") {
        None => Some(6),
        Some(v) if v.is_i64() || v.is_u64() => v.as_i64(),
        _ => None,
    };
    let Some(budget) = budget.filter(|b| (1..=12).contains(b)) else {
        return Err(je("Бюджет должен быть от 1 до 12 вызовов"));
    };
    let empty = json!([]);
    let Some(models) = body
        .get("models")
        .unwrap_or(&empty)
        .as_array()
        .filter(|m| m.len() <= 128 && m.iter().all(Value::is_string))
    else {
        return Err(je("Некорректный список моделей"));
    };
    let models: Vec<&str> = models.iter().filter_map(Value::as_str).collect();
    let primary = if pool == "hybrid" {
        "local"
    } else {
        pool.as_str()
    };
    let mut available: Vec<&Value> = vec![];
    for c in catalog.iter().filter(|c| sv(c, "pool") == primary) {
        // как dict по id: последняя карточка с тем же id заменяет прежнюю на её месте
        match available.iter().position(|a| a["id"] == c["id"]) {
            Some(i) => available[i] = c,
            None => available.push(c),
        }
    }
    if models
        .iter()
        .any(|m| !available.iter().any(|c| sv(c, "id") == *m))
    {
        return Err(je("Модель недоступна в выбранном контуре"));
    }
    let mut selected: Vec<Value> = available
        .iter()
        .filter(|c| models.is_empty() || models.contains(&sv(c, "id")))
        .map(|c| (*c).clone())
        .collect();
    let chosen: Vec<String> = selected
        .iter()
        .filter(|c| c.get("ready") == Some(&json!(true)) || truthy(c.get("ready")))
        .map(|c| sv(c, "id").to_string())
        .collect();
    if chosen.is_empty() {
        return Err(JobError(
            409,
            "Нет готовых моделей в выбранном контуре".into(),
        ));
    }
    let Some(stages) = body
        .get("stages")
        .unwrap_or(&empty)
        .as_array()
        .filter(|s| s.len() as i64 <= budget.min(6))
    else {
        return Err(je("Число этапов превышает бюджет или предел графа"));
    };
    let mut plan = vec![];
    for st in stages {
        let Some(role) = st
            .get("role")
            .and_then(Value::as_str)
            .filter(|r| ROLES.contains(r) && st.is_object())
        else {
            return Err(je("Неизвестная роль этапа"));
        };
        let model = st.get("model").cloned().unwrap_or(json!("auto"));
        let Some(model) = model
            .as_str()
            .filter(|m| *m == "auto" || chosen.iter().any(|c| c == m))
        else {
            return Err(JobError(409, "Закреплённая модель недоступна".into()));
        };
        plan.push(json!({"role": role, "model": model}));
    }
    let project = body.get("project").cloned().unwrap_or(json!("default"));
    let Some(project) = project.as_str().filter(|p| {
        !p.trim().is_empty() && p.chars().all(tools::printable) && p.chars().count() <= 128
    }) else {
        return Err(je("Некорректное имя проекта"));
    };
    let images = tools::image_block(body.get("image")).map_err(je)?;
    if plan.iter().any(|s| s["role"] == "vision") && images.is_empty() {
        return Err(je("Для этапа зрения приложите изображение"));
    }
    let has = |c: &Value, cap: &str| {
        c.get("capabilities")
            .and_then(Value::as_array)
            .is_some_and(|a| a.contains(&json!(cap)))
    };
    if !images.is_empty()
        && !selected
            .iter()
            .any(|c| truthy(c.get("ready")) && has(c, "vision"))
    {
        return Err(JobError(409, "Нет готовой модели со зрением".into()));
    }
    let mut assistance = Map::new();
    let use_triage = body.get("use_typesafe").cloned().unwrap_or(json!(false));
    if !use_triage.is_boolean() || (use_triage == json!(true) && pool == "local") {
        return Err(je(
            "Для внешнего классификатора выберите облачный или смешанный режим",
        ));
    }
    let use_triage = use_triage == json!(true);
    if pool == "hybrid" || use_triage {
        let brief = body
            .get("public_brief")
            .and_then(Value::as_str)
            .filter(|b| (1..=2000).contains(&b.trim().chars().count()));
        let Some(brief) = brief else {
            return Err(je(
                "Введите отдельное задание для внешнего участника (до 2000 знаков)",
            ));
        };
        assistance.insert("public_brief".into(), json!(brief.trim()));
        assistance.insert("cloud_confirmed".into(), json!(true));
        assistance.insert("use_typesafe".into(), json!(use_triage));
    }
    if use_triage {
        let Some(service) = catalog.iter().find(|c| {
            sv(c, "id") == "service:typesafe"
                && sv(c, "pool") == "service"
                && truthy(c.get("ready"))
        }) else {
            return Err(JobError(409, "Классификатор TypeSafe недоступен".into()));
        };
        selected.push(service.clone());
    }
    if pool == "hybrid" {
        let helper = body.get("cloud_helper").cloned().unwrap_or(Value::Null);
        let helper = if helper == json!("service:typesafe") && use_triage {
            String::new()
        } else {
            let Some(c) = catalog.iter().find(|c| {
                sv(c, "pool") == "cloud" && c.get("id") == Some(&helper) && truthy(c.get("ready"))
            }) else {
                return Err(JobError(
                    409,
                    "Выберите доступного облачного помощника".into(),
                ));
            };
            selected.push(c.clone());
            sv(c, "id").to_string()
        };
        let sharing = body.get("share_draft").cloned().unwrap_or(json!(false));
        if !sharing.is_boolean() || (sharing == json!(true) && helper.is_empty()) {
            return Err(je("Передача выдержки разрешается только выбранной модели"));
        }
        let reserved = i64::from(use_triage) + 2 * i64::from(!helper.is_empty());
        assistance.insert("cloud_helper".into(), json!(helper));
        assistance.insert("share_draft".into(), sharing);
        if budget < (plan.len() as i64).max(1) + reserved {
            return Err(je(
                "Увеличьте бюджет для локального этапа, внешней помощи и синтеза",
            ));
        }
    } else if use_triage && budget <= (plan.len() as i64).max(1) {
        return Err(je("Оставьте отдельный вызов для TypeSafe"));
    }
    let mut req = Value::Object(assistance);
    for (k, v) in [
        ("result_fields", result_fields),
        ("ledger_contract", ledger),
        ("prompt", json!(task.trim())),
        ("pool", json!(pool)),
        ("project", json!(format!("{pool}/{project}"))),
        ("owner", json!(owner)),
        ("max_calls", json!(budget)),
        ("exchange_format", json!(fmt)),
        ("stages", json!(plan)),
        ("images", json!(images)),
    ] {
        req[k] = v;
    }
    Ok((req, selected))
}

// ---- вызов модели (`_legion_invoke`) ----------------------------------------------------------------------------------

/// Контекст запроса Легиона: владелец, роль и (для проверки во время исполнения) учётные данные сессии в памяти.
#[derive(Clone)]
pub struct LegionCtx {
    pub owner: String,
    pub role: String,
    pub startup_check: bool,
}

fn cloud_messages(app: &App, messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .map(|m| {
            let mut m = m.clone();
            match m.get("content").cloned() {
                Some(Value::Array(parts)) => {
                    m["content"] = Value::Array(
                        parts
                            .into_iter()
                            .map(|mut p| {
                                if p.get("type") == Some(&json!("text")) {
                                    let t = sv(&p, "text").to_string();
                                    p["text"] =
                                        json!(crate::term_console::console_redact(app, &t).0);
                                }
                                p
                            })
                            .collect(),
                    )
                }
                Some(Value::String(s)) => {
                    m["content"] = json!(crate::term_console::console_redact(app, &s).0)
                }
                _ => {}
            }
            m
        })
        .collect()
}

pub fn invoke(
    app: &App,
    ctx: &LegionCtx,
    task: &Value,
    candidate: &Value,
    messages: &[Value],
    options: &Value,
    cancel: &Arc<AtomicBool>,
) -> Value {
    let (kind, key) = (sv(candidate, "_kind"), sv(candidate, "_key"));
    if kind != "node" {
        // связь: Студия — свои модели, Sky, CLI и TypeSafe появятся вместе со Студией
        return json!({"error": "Неизвестный транспорт модели"});
    }
    let url = sv(candidate, "_url");
    let pool = sv(candidate, "pool");
    if pool == "local" && !crate::builder::local_url(app, url) {
        return json!({"error": "Узел больше не относится к локальному контуру"});
    }
    let mut opts = json!({"_legion_endpoint": url, "_legion_instance": sv(candidate, "_instance"),
        "_legion_model": candidate["model"], "stream": false, "_include_usage": true, "_memory_disabled": true,
        "_memory_owner": ctx.owner, "_role": ctx.role, "_channel": "legion",
        "_request_timeout_s": options.get("timeout_s").cloned().unwrap_or(json!(90)),
        "max_tokens": options.get("max_tokens").cloned().unwrap_or(json!(512)), "temperature": 0.2, "reasoning_effort": "none"});
    if ctx.startup_check {
        opts["_omit_hub_context"] = json!(true);
    }
    if truthy(options.get("no_think")) && pool == "local" {
        opts["_sampling"] = json!({"chat_template_kwargs": {"enable_thinking": false}});
    }
    let mut msgs = messages.to_vec();
    if pool == "cloud" {
        let cfg = app.cfg().nodes.get(key).cloned().unwrap_or(json!({}));
        let tp = sv(task, "pool");
        if !(tp == "cloud" || tp == "hybrid")
            || (tp == "hybrid" && task.get("cloud_helper") != candidate.get("id"))
        {
            return json!({"error": "Этот узел не выбран для облачного вызова"});
        }
        if sv(&cfg, "endpoint") != url || !cloud_node_reason(app, &cfg).is_empty() {
            return json!({"error": "Облачный узел недоступен или его маршрут изменился"});
        }
        msgs = cloud_messages(app, &msgs);
        opts["_omit_hub_context"] = json!(true);
    }
    if truthy(options.get("result_schema")) && !sv(candidate, "_instance").is_empty() {
        opts["_legion_result_schema"] = options["result_schema"].clone();
    }
    let mut result = crate::llm::query_c(app, key, &msgs, &opts, None, Some(cancel));
    if !result.is_object() {
        result = json!({});
    }
    if !truthy(result.get("completion_tokens_reported")) {
        result["tokens"] = Value::Null;
    }
    result
}

// ---- маршрут ------------------------------------------------------------------------------------------------------

fn public(c: &Value) -> Value {
    let mut m = Map::new();
    for (k, v) in c.as_object().into_iter().flatten() {
        if !k.starts_with('_') {
            m.insert(k.clone(), v.clone());
        }
    }
    Value::Object(m)
}

/// `queue_guard("admin")` из `_studio_ctx`: та же сессия, та же роль, учётная запись не отключена; без сессии —
/// только при выключенном входе по паролю. Токен сессии остаётся только в памяти процесса.
fn session_guard(
    app: &App,
    token: String,
    role: String,
    uid: String,
) -> impl Fn() -> bool + Send + Sync {
    let app_ptr = app as *const App as usize;
    move || {
        // App живёт до конца процесса (глобальный Arc); указатель берётся из app::global
        let Some(app) = crate::app::global() else {
            return false;
        };
        let _ = app_ptr;
        if token.is_empty() {
            return !app.login_enabled();
        }
        let Some(s) = app.sec().session(&token, false) else {
            return false;
        };
        if sv(&s, "role") != role || sv(&s, "user_id") != uid {
            return false;
        }
        if !uid.is_empty() {
            let Some(u) = app.sec().user_get(&uid) else {
                return false;
            };
            if truthy(u.get("disabled")) || truthy(u.get("pending")) || sv(&u, "role") != role {
                return false;
            }
        }
        true
    }
}

fn legion(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let svc = match service(c.app) {
        Ok(s) => s,
        Err(e) => {
            return Resp::json(
                503,
                &json!({"error": format!("История Legion недоступна: {e}")}),
            )
        }
    };
    let owner = crate::builder::request_owner(c);
    let role = if c.role.is_empty() {
        c.app.client_role(c.req).unwrap_or_default()
    } else {
        c.role.clone()
    };
    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    let r: R<(u16, Value)> = (|| {
        if action == "list" {
            let cat = catalog(c.app, &role, false);
            let classifier = cat
                .iter()
                .find(|x| sv(x, "pool") == "service")
                .cloned()
                .unwrap_or(json!({}));
            return Ok((
                200,
                json!({
                "catalog": cat.iter().filter(|x| sv(x, "pool") != "service").map(public).collect::<Vec<_>>(),
                "modes": ["local", "cloud", "hybrid"], "exchange_formats": ["json", "text", "aml", "aml-compact"],
                "ledger_contracts": ["ledger.v1"],
                "services": {"typesafe": {"ready": classifier.as_object().is_some_and(|m| !m.is_empty()), "model": classifier.get("model")}},
                "runs": svc.list(&owner)?, "limits": limits(), "roles": ROLES}),
            ));
        }
        let key = body.get("id");
        if action == "get" || action == "cancel" {
            let Some(k) = key
                .and_then(Value::as_str)
                .filter(|k| k.chars().count() <= 64)
            else {
                return Err(je("Некорректный идентификатор"));
            };
            let run = if action == "cancel" {
                svc.cancel(&owner, k)?
            } else {
                svc.get(&owner, k)?
            };
            return Ok((200, json!({"run": run})));
        }
        if action != "start" {
            return Err(je("Неизвестное действие"));
        }
        if body.get("ledger_contract").is_some_and(|l| !l.is_string()) {
            return Err(je(
                "Реестр передаётся строкой JSON для проверки повторных полей",
            ));
        }
        if crate::exec::halted(c.app) {
            return Ok((0, Value::Null));
        }
        let cat = catalog(c.app, &role, false);
        let token = crate::app::App::session_token(c.req).0;
        let uid = if token.is_empty() {
            String::new()
        } else {
            c.app
                .sec()
                .session(&token, false)
                .map(|s| sv(&s, "user_id").to_string())
                .unwrap_or_default()
        };
        let guard = session_guard(c.app, token, role.clone(), uid);
        let authorized: Arc<AuthorizedFn> = Arc::new(move || {
            guard() && crate::app::global().is_some_and(|a| !crate::exec::halted(&a))
        });
        let ctx = LegionCtx {
            owner: owner.clone(),
            role: role.clone(),
            startup_check: false,
        };
        let inv: Arc<InvokeFn> =
            Arc::new(
                move |req, cand, msgs, opts, cancel| match crate::app::global() {
                    Some(a) => invoke(&a, &ctx, req, cand, msgs, opts, cancel),
                    None => json!({"error": "Хаб останавливается"}),
                },
            );
        let run = svc.start(&owner, body, &cat, inv, authorized)?;
        Ok((202, json!({"run": run})))
    })();
    match r {
        Ok((0, _)) => crate::extra::halted_reply(&c.app.settings()),
        Ok((code, v)) => Resp::json(code, &v),
        Err(JobError(500, m)) => Resp::json(500, &c.app.internal_error(c.req, &m, "r_legion")),
        Err(JobError(code, m)) => Resp::json(code, &json!({"error": m})),
    }
}

pub fn r_legion(c: &mut Ctx<'_>, body: &Value) -> Resp {
    legion(c, body)
}

/// GET /api/legion: каталог и история (`?id=` — один запуск).
pub fn get_legion(c: &mut Ctx<'_>) -> Resp {
    let key = c.req.q1("id");
    let body = if key.is_empty() {
        json!({"action": "list", "id": key})
    } else {
        json!({"action": "get", "id": key})
    };
    legion(c, &body)
}

// ---- проверка при запуске хаба (`legion_startup_check`) -----------------------------------------------------------------

fn write_atomic(path: &std::path::Path, value: &Value) {
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, crate::util::dumps(value)).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// Разовая проверка локального исполнителя (флаг `--check-local-legion`). Никакой HTTP-запрос, токен или сессия
/// её не запускают; облако, Студия и обнаружение вне локальных узлов не используются.
pub fn startup_check(app: &App) {
    let owner = "service:startup-check";
    let folder = app.data_dir.join("legion");
    let _ = std::fs::create_dir_all(&folder);
    let path = folder.join("startup-check.json");
    let mut receipt = json!({"id": null, "model": null, "started_at": now(), "finished_at": null, "status": "checking", "correct": null});
    write_atomic(&path, &receipt);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || -> Result<(), &'static str> {
            if crate::exec::halted(app) {
                receipt["status"] = json!("cancelled");
                return Ok(());
            }
            let mut cards: Vec<Value> = catalog(app, "service", true)
                .into_iter()
                .filter(|c| {
                    sv(c, "_kind") == "node"
                        && sv(c, "pool") == "local"
                        && c.get("ready") == Some(&json!(true))
                })
                .collect();
            if cards.is_empty() {
                receipt["status"] = json!("no_local_model");
                return Ok(());
            }
            cards.sort_by_key(|c| {
                (
                    sv(c, "model").to_lowercase() != "qwen3.5-2b",
                    !crate::nodes::is_local_endpoint(sv(c, "_url")),
                    sv(c, "id").to_string(),
                )
            });
            let card = cards.remove(0);
            let service = service(app).map_err(|_| "error")?;
            let body = json!({"mode": "local", "task": "17 + 25 = ? Ответь только одним числом.", "max_calls": 1, "models": [card["id"]], "project": "startup-check"});
            let (nkey, url) = (sv(&card, "_key").to_string(), sv(&card, "_url").to_string());
            let authorized: Arc<AuthorizedFn> = Arc::new(move || {
                let Some(a) = crate::app::global() else {
                    return false;
                };
                let cur = a.cfg().nodes.get(&nkey).cloned().unwrap_or(json!({}));
                !crate::exec::halted(&a)
                    && cur.get("enabled").is_none_or(|v| truthy(Some(v)))
                    && sv(&cur, "endpoint") == url
                    && crate::builder::local_url(&a, &url)
            });
            let ctx = LegionCtx {
                owner: owner.into(),
                role: "service".into(),
                startup_check: true,
            };
            let inv: Arc<InvokeFn> =
                Arc::new(
                    move |req, cand, msgs, opts, cancel| match crate::app::global() {
                        Some(a) => invoke(&a, &ctx, req, cand, msgs, opts, cancel),
                        None => json!({"error": "Хаб останавливается"}),
                    },
                );
            let mut row = service
                .start(owner, &body, std::slice::from_ref(&card), inv, authorized)
                .map_err(|_| "error")?;
            receipt["id"] = row["id"].clone();
            receipt["model"] = card["model"].clone();
            receipt["status"] = row["status"].clone();
            write_atomic(&path, &receipt);
            let deadline = Instant::now() + Duration::from_secs(120);
            while ACTIVE.contains(&sv(&row, "status")) {
                if Instant::now() >= deadline {
                    let _ = service.cancel(owner, sv(&row, "id"));
                    receipt["status"] = json!("timeout");
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(200));
                row = service.get(owner, sv(&row, "id")).map_err(|_| "error")?;
            }
            receipt["status"] = row["status"].clone();
            receipt["correct"] =
                json!(sv(&row, "status") == "done" && sv(&row, "answer").trim() == "42");
            Ok(())
        },
    ));
    if !matches!(outcome, Ok(Ok(()))) {
        receipt["status"] = json!("error");
    }
    receipt["finished_at"] = json!(now());
    if receipt["correct"].is_null() {
        receipt["correct"] = json!(false);
    }
    write_atomic(&path, &receipt);
}

#[cfg(test)]
mod tests {
    #[test]
    fn resource_from_telemetry() {
        let stamp = crate::util::now_iso();
        let data = json!({"online": true, "updated_at": stamp, "cpu": {"percent": 12.5}, "ram": {"used_gb": 1.5},
            "gpus": [{"util_percent": 40, "mem_used_mb": 1000, "mem_total_mb": 8000},
                     {"util_percent": 70, "mem_used_mb": 500, "mem_total_mb": 4000}],
            "net": {"agent_url": "http://fake.test:9090", "agent_latency_ms": 20, "up_mbps": 8, "down_mbps": 80, "speed_ts": stamp}});
        let r = resource_from(&data, "http://fake.test:8080/v1");
        assert_eq!(
            crate::legion_tools::ingress_ms(r.get("network"), 10000.0, crate::util::now()),
            Some(30.0)
        );
        assert!(!crate::util::dumps(&r).contains("fake.test"));
        assert_eq!(
            (
                &r["cpu_pct"],
                &r["ram_used_mb"],
                &r["gpu_pct"],
                &r["vram_used_mb"],
                &r["vram_total_mb"]
            ),
            (
                &json!(12.5),
                &json!(1536),
                &json!(70),
                &json!(1500),
                &json!(12000)
            )
        );
        assert_eq!(
            resource_from(&json!({"online": false}), "http://x"),
            json!({})
        );
        let other = resource_from(
            &json!({"online": true, "net": {"agent_url": "http://other"}}),
            "http://edge",
        );
        assert_eq!(other["network"], json!({}));
    }

    use super::*;

    fn local() -> Value {
        json!({"id": "local-one", "label": "local", "pool": "local", "capabilities": ["text", "extract"], "ready": true})
    }

    #[test]
    fn validation_prevents_cross_pool() {
        let mut cloud = local();
        cloud["id"] = json!("cloud-one");
        cloud["pool"] = json!("cloud");
        let cat = vec![local(), cloud.clone()];
        let base = json!({"task": "Count two plus two", "mode": "local", "max_calls": 1});
        for (k, v) in [
            ("project", json!("line\nbreak")),
            ("project", json!(" ")),
            ("exchange_format", json!("unknown")),
            ("models", json!(["cloud-one"])),
            ("stages", json!([{"role": "extract", "model": "cloud-one"}])),
            ("mode", json!("cloud")),
            ("image", json!("https://remote/image")),
            ("stages", json!([{"role": "vision", "model": "auto"}])),
        ] {
            let mut b = base.clone();
            b[k] = v;
            assert!(prepare(&b, &cat, "alice").is_err(), "{k}");
        }
        let mut b = base.clone();
        b["mode"] = json!("cloud");
        b["cloud_confirmed"] = json!(true);
        let (req, items) = prepare(&b, &cat, "alice").unwrap();
        assert_eq!(req["project"], "cloud/default");
        assert_eq!(items, vec![cloud]);
        assert_eq!(
            native_url("http://h:1/v1/chat/completions"),
            "http://h:1/api/v1/models"
        );
    }
}
