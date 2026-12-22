//! Функциональная сеть в хабе (cognitive/hub_api.py; ADR §16) — маршруты `/api/cognitive/*`
//! (hub_parts/18_post_handlers.py) и проверка раздела `settings.cognitive`.
//!
//! Режим выключен по умолчанию и доступен только администратору. Допуски исполнителей задаёт администратор:
//! settings.cognitive.executors (узел → операции) или profiles (шаблон имени модели → операции). Пользователь
//! выбирает шаблон (kv_fit), а не произвольный граф; входы шаблона проверяются. Один фоновый цикл на процесс;
//! вызовы узлов — параллельно, через транспорт хаба. Данные — `data/cognitive/cognitive.redb` (bf-db) и файлы
//! артефактов `data/cognitive/artifacts`; прежняя `cognitive.db` Python переносится при первом открытии.

pub mod adapters;
pub mod calibrate;
pub mod contracts;
pub mod registry;
pub mod scheduler;
pub mod store;
pub mod templates;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::App;
use crate::http::Resp;
use contracts::{CResult, CogError};
use registry::{NodeSpec, Registry};
use scheduler::{now_ms, s, Core, Dispatch, Executor};

pub const MAX_INPUT_VALUE: i64 = 1_000_000_000_000_000;

pub fn defaults() -> Value {
    json!({"enabled": false, "executors": {}, "profiles": [], "jit_nodes": [], "sync_s": 20, "budget_calls": 20,
           "llm_tokens": 8000, "require_measured_checkers": false,
           "max_false_accept": calibrate::DEFAULT_MAX_FALSE_ACCEPT,
           "max_false_reject": calibrate::DEFAULT_MAX_FALSE_REJECT})
}

fn allowed_ops() -> BTreeSet<&'static str> {
    let mut s: BTreeSet<&str> = templates::LLM_OPERATIONS.iter().copied().collect();
    s.insert("check:*");
    s
}

fn int_in(v: &Value, lo: i64, hi: i64) -> Option<i64> {
    crate::util::as_int(Some(v)).filter(|x| (lo..=hi).contains(x))
}

/// `normalize_settings(body, current)`: проверка раздела settings.cognitive.
pub fn normalize_settings(body: &Value, current: Option<&Value>) -> Result<Value, String> {
    let mut cur = defaults();
    if let Some(Value::Object(c)) = current {
        for (k, v) in c {
            cur[k] = v.clone();
        }
    }
    let empty = Map::new();
    let b = body.as_object().unwrap_or(&empty);
    if let Some(v) = b.get("enabled") {
        cur["enabled"] = json!(crate::util::truthy(Some(v)));
    }
    if let Some(v) = b.get("budget_calls") {
        cur["budget_calls"] = json!(int_in(v, 1, 200).ok_or("cognitive.budget_calls: 1..200")?);
    }
    if let Some(v) = b.get("llm_tokens") {
        cur["llm_tokens"] = json!(int_in(v, 100, 32768).ok_or("cognitive.llm_tokens: 100..32768")?);
    }
    let ops = allowed_ops();
    if let Some(ex) = b.get("executors") {
        let Some(ex) = ex.as_object() else {
            return Err("cognitive.executors: {узел: [операции]}".into());
        };
        let mut clean = Map::new();
        for (node, list) in ex {
            let ok = list.as_array().is_some_and(|l| {
                l.iter()
                    .all(|o| o.as_str().is_some_and(|o| ops.contains(o)))
            });
            if !ok {
                return Err(format!(
                    "cognitive.executors.{node}: допустимые операции {}",
                    registry::py_list(ops.iter().copied())
                ));
            }
            let set: BTreeSet<&str> = list
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if !set.is_empty() {
                clean.insert(node.clone(), json!(set.into_iter().collect::<Vec<_>>()));
            }
        }
        cur["executors"] = Value::Object(clean);
    }
    if let Some(p) = b.get("profiles") {
        cur["profiles"] = registry::normalize_profiles(p, &ops)?;
    }
    if let Some(v) = b.get("jit_nodes") {
        let ok = v.as_array().is_some_and(|l| {
            l.len() <= 64
                && l.iter().all(|x| {
                    x.as_str()
                        .is_some_and(|x| (1..=128).contains(&x.chars().count()))
                })
        });
        if !ok {
            return Err("cognitive.jit_nodes: список ключей узлов, которым разрешена загрузка модели по требованию".into());
        }
        let set: BTreeSet<&str> = v
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        cur["jit_nodes"] = json!(set.into_iter().collect::<Vec<_>>());
    }
    if let Some(v) = b.get("sync_s") {
        cur["sync_s"] = json!(int_in(v, 5, 600).ok_or("cognitive.sync_s: 5..600")?);
    }
    if let Some(v) = b.get("require_measured_checkers") {
        cur["require_measured_checkers"] = json!(crate::util::truthy(Some(v)));
    }
    for k in ["max_false_accept", "max_false_reject"] {
        if let Some(v) = b.get(k) {
            let f = crate::util::as_num(Some(v)).filter(|f| (0.0..=1.0).contains(f));
            cur[k] = json!(f.ok_or(format!("cognitive.{k}: 0..1"))?);
        }
    }
    Ok(cur)
}

pub fn owner_id(user_id: &str) -> String {
    static BAD: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[^A-Za-z0-9_.-]+").unwrap());
    let o = BAD.replace_all(user_id, "_");
    let o: String = o
        .trim_matches(|c| c == '_' || c == '.' || c == '-')
        .chars()
        .take(64)
        .collect();
    if o.is_empty() {
        "anon".into()
    } else {
        o
    }
}

/// Входы шаблона kv_fit: умолчания ADR §14, поля можно заменить положительными целыми.
pub fn kv_inputs(overrides: Option<&Value>) -> CResult<Map<String, Value>> {
    let mut p = templates::kv_input();
    match overrides {
        None | Some(Value::Null) => {}
        Some(Value::Object(o)) => {
            for (k, v) in o {
                if !p.contains_key(k) {
                    return contracts::cerr(format!("unknown input field {k}"));
                }
                if crate::util::as_int(Some(v)).is_none_or(|x| !(1..=MAX_INPUT_VALUE).contains(&x))
                {
                    return contracts::cerr(format!("{k} must be a positive integer"));
                }
                p.insert(k.clone(), v.clone());
            }
        }
        Some(v) if !crate::util::truthy(Some(v)) => {}
        Some(_) => return Err(CogError::Other("'inputs' must be an object".into())),
    }
    let mut out = Map::new();
    out.insert("P1".into(), Value::Object(p));
    Ok(out)
}

struct Inner {
    core: Core,
    reg: Registry,
    last_sync: f64,
    last_sig: String,
}

pub struct Service {
    inner: Mutex<Inner>,
    /// фоновый цикл запущен (`_thread is not None`); под этим замком решается выход из цикла
    looping: Mutex<bool>,
    calc: Executor,
    calc_seq: AtomicI64,
    measures: PathBuf,
    calib: Mutex<Vec<((String, String), Value)>>,
}

fn settings(app: &App) -> Value {
    app.cfg()
        .settings
        .get("cognitive")
        .cloned()
        .unwrap_or(json!({}))
}

/// Конфигурация хаба -> (узлы, pinned, profiles) для реестра.
fn inputs(app: &App) -> (Vec<NodeSpec>, BTreeMap<String, Vec<String>>, Vec<Value>) {
    let (nodes, cfg) = {
        let c = app.cfg();
        (
            c.nodes.clone(),
            c.settings.get("cognitive").cloned().unwrap_or(json!({})),
        )
    };
    let jit: BTreeSet<String> = cfg["jit_nodes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let specs = nodes
        .iter()
        .map(|(k, n)| NodeSpec {
            name: owner_id(k),
            endpoint: crate::util::str_or_empty(n.get("endpoint")),
            model: crate::util::str_or_empty(n.get("model")),
            group: owner_id(k),
            allow_jit: jit.contains(k).then_some(true),
            enabled: n
                .get("enabled")
                .is_none_or(|e| crate::util::truthy(Some(e))),
            reasoning: String::new(),
        })
        .collect();
    let pinned = cfg["executors"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, ops)| {
                    let ops = ops
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    (owner_id(k), ops)
                })
                .collect()
        })
        .unwrap_or_default();
    let profiles = cfg["profiles"].as_array().cloned().unwrap_or_default();
    (specs, pinned, profiles)
}

/// `hub_busy_nodes`: узлы, занятые обычными задачами хаба (ADR §9).
fn busy_groups(app: &App) -> BTreeSet<String> {
    let mut busy = BTreeSet::new();
    let active = app.runner.active_info();
    if active.is_empty() {
        return busy;
    }
    let enabled: Vec<String> = app
        .cfg()
        .nodes
        .iter()
        .filter(|(_, n)| {
            n.get("enabled")
                .is_none_or(|e| crate::util::truthy(Some(e)))
        })
        .map(|(k, _)| k.clone())
        .collect();
    for a in active {
        let target = crate::util::str_or_empty(a.get("target_node"));
        if s(&a, "mode") == "single" && !target.is_empty() {
            busy.insert(target);
        } else {
            busy.extend(enabled.iter().cloned());
        }
    }
    busy.iter().map(|k| owner_id(k)).collect()
}

type Probed = (
    Vec<NodeSpec>,
    BTreeMap<String, Vec<String>>,
    Vec<Value>,
    BTreeMap<String, Value>,
);

impl Service {
    fn open(app: &App) -> Result<Arc<Service>, String> {
        let dir = app.data_dir.join("cognitive");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let st = store::Store::open(&dir, &dir.join("artifacts"))?;
        let mut core = Core::new(st);
        let calc = Executor::new(
            "calc",
            "program-calc-v1",
            scheduler::PROGRAM_OPERATIONS.iter().map(|x| x.to_string()),
            "cpu-hub",
        )
        .map_err(|e| e.to_string())?;
        core.register(calc.clone());
        let svc = Arc::new(Service {
            inner: Mutex::new(Inner {
                core,
                reg: Registry::default(),
                last_sync: 0.0,
                last_sig: String::new(),
            }),
            looping: Mutex::new(false),
            calc,
            calc_seq: AtomicI64::new(0),
            measures: dir.join("profiles.json"),
            calib: Mutex::new(vec![]),
        });
        svc.sync(app);
        if svc.lock().core.running() {
            svc.ensure_loop(); // после перезапуска хаба граф продолжается из базы
        }
        Ok(svc)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn thresholds(cfg: &Value) -> (f64, f64) {
        (
            cfg["max_false_accept"].as_f64().unwrap_or(0.1),
            cfg["max_false_reject"].as_f64().unwrap_or(0.34),
        )
    }

    fn gate(&self, cfg: &Value) -> Option<registry::Gate> {
        if !crate::util::truthy(cfg.get("require_measured_checkers")) {
            return None;
        }
        let measured = calibrate::load_profiles(&self.measures);
        let (fa, fr) = Self::thresholds(cfg);
        Some(Box::new(move |fp: &str| {
            calibrate::admitted(measured.get(fp), fa, fr)
        }))
    }

    fn signature(
        &self,
        app: &App,
        specs: &[NodeSpec],
        pinned: &BTreeMap<String, Vec<String>>,
        profiles: &[Value],
    ) -> String {
        let cfg = settings(app);
        let mtime = std::fs::metadata(&self.measures)
            .and_then(|m| m.modified())
            .map(|t| format!("{t:?}"))
            .unwrap_or_default();
        serde_json::to_string(&json!([
            specs,
            pinned,
            profiles,
            [
                cfg.get("require_measured_checkers"),
                cfg.get("max_false_accept"),
                cfg.get("max_false_reject"),
                mtime
            ]
        ]))
        .unwrap_or_default()
    }

    /// Пора опрашивать: прошёл sync_s или администратор изменил узлы/допуски.
    fn stale(&self, app: &App) -> bool {
        let sync_s = settings(app)["sync_s"].as_f64().unwrap_or(20.0);
        let (last, sig) = {
            let g = self.lock();
            (g.last_sync, g.last_sig.clone())
        };
        if crate::util::now() - last > sync_s {
            return true;
        }
        let (a, b, c) = inputs(app);
        self.signature(app, &a, &b, &c) != sig
    }

    fn probe(app: &App) -> Probed {
        let (specs, pinned, profiles) = inputs(app);
        let probes = registry::probe_all(&specs, 4.0);
        (specs, pinned, profiles, probes)
    }

    fn applied(&self, app: &App, p: Probed) {
        let (specs, pinned, profiles, probes) = p;
        let gate = self.gate(&settings(app));
        let sig = self.signature(app, &specs, &pinned, &profiles);
        let (desired, visible) = registry::plan(&specs, &probes, &pinned, &profiles, gate.as_ref());
        let mut g = self.lock();
        let inner = &mut *g;
        inner.reg.probes = probes;
        inner
            .reg
            .apply(&mut inner.core, desired, &visible, now_ms());
        let _ = inner.core.store.flush();
        inner.last_sync = crate::util::now();
        inner.last_sig = sig;
    }

    /// Синхронный опрос узлов — только пока фоновый цикл не идёт.
    fn sync(&self, app: &App) -> bool {
        let l = self.looping.lock().unwrap_or_else(|e| e.into_inner());
        if *l {
            return false;
        }
        let p = Self::probe(app);
        self.applied(app, p);
        drop(l);
        true
    }

    fn nodes_view(&self, app: &App, refresh: bool) -> Value {
        if refresh || self.stale(app) {
            self.sync(app);
        }
        let mut out = {
            let g = self.lock();
            g.reg.snapshot(&g.core)
        };
        let (fa, fr) = Self::thresholds(&settings(app));
        let mut measures = Map::new();
        for (fp, p) in calibrate::load_profiles(&self.measures) {
            let mut q = p.clone();
            if let Some(o) = q.as_object_mut() {
                o.remove("rows");
            }
            q["admitted"] = json!(calibrate::admitted(Some(&p), fa, fr));
            measures.insert(fp, q);
        }
        out["measures"] = Value::Object(measures);
        out["calibrations"] = Value::Array(
            self.calib
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|((n, m), v)| {
                    let mut v = v.clone();
                    v["node"] = json!(n);
                    v["model"] = json!(m);
                    v
                })
                .collect(),
        );
        out
    }

    fn set_calib(&self, key: &(String, String), f: impl FnOnce(&mut Value)) {
        let mut c = self.calib.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, v)) = c.iter_mut().find(|(k, _)| k == key) {
            f(v);
        }
    }

    /// Замер модели как проверяющего (в фоне). Результат — в profiles.json.
    fn calibrate(
        self: &Arc<Self>,
        app: &App,
        node: &str,
        model: &str,
        variants: usize,
    ) -> CResult<String> {
        let (specs, _, _) = inputs(app);
        let pr = self.lock().reg.probes.get(node).cloned();
        let spec = specs.into_iter().find(|s| s.name == node);
        let found = pr.as_ref().is_some_and(|p| {
            p["reachable"] == true
                && p["models"]
                    .as_array()
                    .is_some_and(|m| m.iter().any(|x| s(x, "id") == model))
        });
        let (Some(spec), true) = (spec, found) else {
            return contracts::cerr("узел или модель не найдены в последнем опросе");
        };
        let key = (node.to_string(), model.to_string());
        {
            let mut c = self.calib.lock().unwrap_or_else(|e| e.into_inner());
            if c.iter().any(|(k, v)| *k == key && v["state"] == "running") {
                return Ok("running".into());
            }
            let st = json!({"state": "running", "started_ms": now_ms(), "done": 0, "total": variants * 6});
            match c.iter_mut().find(|(k, _)| *k == key) {
                Some(x) => x.1 = st,
                None => c.push((key.clone(), st)),
            }
        }
        let group = if spec.group.is_empty() {
            node.to_string()
        } else {
            spec.group.clone()
        };
        let ex = Executor::new(
            &registry::executor_name(node, model),
            &adapters::fingerprint_for(model),
            ["check:*".to_string()],
            &group,
        )?;
        let adapter = adapters::LlmNode::new(ex, &spec.endpoint, model, "");
        let me = self.clone();
        std::thread::Builder::new()
            .name("cognitive-calibrate".into())
            .spawn(move || {
                let k2 = key.clone();
                let prof = calibrate::measure(&adapter, variants, &|_| {
                    me.set_calib(&k2, |v| {
                        v["done"] = json!(v["done"].as_i64().unwrap_or(0) + 1)
                    });
                });
                match calibrate::save_profiles(&me.measures, &[prof]) {
                    Ok(()) => me.set_calib(&key, |v| {
                        v["state"] = json!("done");
                        v["finished_ms"] = json!(now_ms());
                    }),
                    Err(e) => me.set_calib(&key, |v| {
                        v["state"] = json!("error");
                        v["error"] = json!(crate::util::clip(&format!("{e:?}"), 200));
                    }),
                }
            })
            .map_err(|e| CogError::Other(e.to_string()))?;
        Ok("started".into())
    }

    fn start(
        self: &Arc<Self>,
        app: &App,
        user_id: &str,
        template: Option<&Value>,
        inputs: Option<&Value>,
    ) -> CResult<String> {
        let cfg = settings(app);
        if template.unwrap_or(&json!("kv_fit")) != "kv_fit" {
            return contracts::cerr("unknown template");
        }
        if self.stale(app) {
            self.sync(app);
        }
        let tasks = templates::kv_fit(cfg["llm_tokens"].as_i64().unwrap_or(8000), 300);
        let ins = kv_inputs(inputs)?;
        let rid = {
            let mut g = self.lock();
            let r = g.core.submit(
                &owner_id(user_id),
                &tasks,
                &ins,
                cfg["budget_calls"].as_i64().unwrap_or(20),
                now_ms(),
            );
            let _ = g.core.store.flush();
            r?
        };
        self.ensure_loop();
        Ok(rid)
    }

    fn ensure_loop(self: &Arc<Self>) {
        let mut l = self.looping.lock().unwrap_or_else(|e| e.into_inner());
        if *l {
            return;
        }
        let me = self.clone();
        if std::thread::Builder::new()
            .name("cognitive-loop".into())
            .spawn(move || me.run_loop())
            .is_ok()
        {
            *l = true;
        }
    }

    fn handle(&self, d: Dispatch) {
        let reply = if d.executor == self.calc.name {
            let seq = self.calc_seq.fetch_add(1, Ordering::SeqCst) + 1;
            scheduler::program_respond(&self.calc, &d, seq, now_ms())
        } else {
            let adapters = self.lock().reg.adapters.clone();
            // исполнитель исчез из реестра: аренда истечёт, будет повтор
            adapters
                .iter()
                .find(|(n, _)| *n == d.executor)
                .map(|(_, node)| node.respond(&d))
        };
        if let Some(r) = reply {
            let mut g = self.lock();
            g.core.receive(&r, &r.sender.clone(), now_ms());
            let _ = g.core.store.flush();
        }
    }

    fn log(&self, kind: &str, err: &str) {
        let mut g = self.lock();
        g.core.store.log(
            None,
            now_ms(),
            kind,
            json!({"error": crate::util::clip(err, 200)}),
        );
        let _ = g.core.store.flush();
    }

    /// Один цикл на процесс; вызовы узлов — параллельно.
    fn run_loop(self: Arc<Self>) {
        let Some(app) = crate::app::global() else {
            *self.looping.lock().unwrap_or_else(|e| e.into_inner()) = false;
            return;
        };
        let mut inflight: Vec<std::thread::JoinHandle<()>> = vec![];
        let mut probing: Option<std::thread::JoinHandle<Probed>> = None;
        loop {
            if probing.is_none() && self.stale(&app) {
                let a = app.clone();
                probing = std::thread::Builder::new()
                    .name("cognitive-probe".into())
                    .spawn(move || Service::probe(&a))
                    .ok();
                if probing.is_none() {
                    self.lock().last_sync = crate::util::now();
                }
            }
            if probing.as_ref().is_some_and(|h| h.is_finished()) {
                match probing.take().unwrap().join() {
                    Ok(p) => self.applied(&app, p),
                    Err(_) => {
                        self.lock().last_sync = crate::util::now();
                        self.log("registry_error", "probe panicked");
                    }
                }
            }
            let busy = busy_groups(&app);
            let ds = {
                let mut g = self.lock();
                let ds = g.core.tick(now_ms(), Some(&busy));
                let _ = g.core.store.flush();
                ds
            };
            for d in ds {
                let me = self.clone();
                if let Ok(h) = std::thread::Builder::new()
                    .name("cognitive-call".into())
                    .spawn(move || me.handle(d))
                {
                    inflight.push(h);
                }
            }
            let (done, rest): (Vec<_>, Vec<_>) =
                inflight.into_iter().partition(|h| h.is_finished());
            inflight = rest;
            for h in done {
                if h.join().is_err() {
                    self.log("adapter_crash", "adapter thread panicked");
                }
            }
            if inflight.is_empty() {
                let mut l = self.looping.lock().unwrap_or_else(|e| e.into_inner());
                if !self.lock().core.running() {
                    *l = false;
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(if inflight.is_empty() {
                200
            } else {
                50
            }));
        }
    }

    fn status(&self, rid: &str, user_id: &str) -> CResult<Value> {
        let g = self.lock();
        let mut out = g.core.summary(rid, &owner_id(user_id))?;
        let mut ev: Vec<Value> = g
            .core
            .store
            .rows("events")
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .filter(|e| e.get("request_id").and_then(Value::as_str) == Some(rid))
            .take(200)
            .map(|e| json!({"ts_ms": e["ts_ms"], "kind": e["kind"], "detail": e["detail"]}))
            .collect();
        ev.reverse();
        out["events"] = Value::Array(ev);
        let mut calls: Vec<Value> = vec![];
        for (_, n) in g.reg.adapters.iter() {
            calls.extend(
                n.calls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .filter(|c| c.get("request_id").and_then(Value::as_str) == Some(rid))
                    .cloned(),
            );
        }
        let skip = calls.len().saturating_sub(50);
        out["calls"] = Value::Array(calls.split_off(skip));
        Ok(out)
    }

    /// Последние запросы владельца (вкладка «Сеть»).
    fn recent(&self, user_id: &str, limit: usize) -> Value {
        let owner = owner_id(user_id);
        let g = self.lock();
        let mut rows: Vec<&Value> = g
            .core
            .store
            .rows("requests")
            .filter(|r| s(r, "owner") == owner)
            .collect();
        rows.sort_by_key(|r| {
            std::cmp::Reverse((
                r["created_ms"].as_i64().unwrap_or(0),
                r["_n"].as_i64().unwrap_or(0),
            ))
        });
        Value::Array(
            rows.into_iter()
                .take(limit)
                .map(|r| {
                    let mut m = Map::new();
                    for k in [
                        "request_id",
                        "status",
                        "reason",
                        "used_calls",
                        "budget_calls",
                        "created_ms",
                        "finished_ms",
                    ] {
                        m.insert(k.into(), r.get(k).cloned().unwrap_or(Value::Null));
                    }
                    Value::Object(m)
                })
                .collect(),
        )
    }

    fn cancel(&self, rid: &str, user_id: &str) -> CResult<String> {
        let mut g = self.lock();
        let r = g.core.cancel(rid, &owner_id(user_id), now_ms());
        let _ = g.core.store.flush();
        r
    }
}

static SERVICE: Mutex<Option<Arc<Service>>> = Mutex::new(None);

/// Сервис создаётся при первом обращении; данные — data/cognitive. Ошибка переноса прежней базы — ответ 500.
fn service(app: &App) -> Result<Arc<Service>, Resp> {
    let mut g = SERVICE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = g.as_ref() {
        return Ok(s.clone());
    }
    match Service::open(app) {
        Ok(s) => {
            *g = Some(s.clone());
            Ok(s)
        }
        Err(e) => Err(Resp::json(
            500,
            &json!({"error": format!("Функциональная сеть недоступна: {e}")}),
        )),
    }
}

fn off(app: &App) -> Option<Resp> {
    if !crate::util::truthy(settings(app).get("enabled")) {
        return Some(Resp::json(
            403,
            &json!({"error": "Функциональная сеть выключена (settings.cognitive.enabled)"}),
        ));
    }
    None
}

fn user(c: &Ctx<'_>) -> String {
    c.app.request_identity(c.req, Some(&c.client)).0
}

fn rid_of(body: &Value) -> String {
    crate::util::str_or_empty(body.get("request_id"))
}

fn r_run(c: &mut Ctx<'_>, body: &Value) -> Resp {
    if let Some(r) = off(c.app) {
        return r;
    }
    let uid = user(c);
    let svc = match service(c.app) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match svc.start(c.app, &uid, body.get("template"), body.get("inputs")) {
        Ok(rid) => c.ok(200, json!({"status": "started", "request_id": rid})),
        Err(CogError::Contract(e)) => c.ok(400, json!({"error": e})),
        Err(e) => Resp::json(
            500,
            &c.app.internal_error(c.req, &e.to_string(), "cognitive run"),
        ),
    }
}

fn not_found() -> Resp {
    Resp::json(404, &json!({"error": "Запрос не найден"}))
}

fn r_status(c: &mut Ctx<'_>, body: &Value) -> Resp {
    if let Some(r) = off(c.app) {
        return r;
    }
    let uid = user(c);
    let svc = match service(c.app) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match svc.status(&rid_of(body), &uid) {
        Ok(v) => c.ok(200, v),
        Err(CogError::Permission(_)) => not_found(), // чужой и несуществующий неотличимы
        Err(e) => Resp::json(
            500,
            &c.app
                .internal_error(c.req, &e.to_string(), "cognitive status"),
        ),
    }
}

fn r_cancel(c: &mut Ctx<'_>, body: &Value) -> Resp {
    if let Some(r) = off(c.app) {
        return r;
    }
    let uid = user(c);
    let svc = match service(c.app) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match svc.cancel(&rid_of(body), &uid) {
        Ok(st) => c.ok(200, json!({"status": st})),
        Err(CogError::Permission(_)) => not_found(),
        Err(e) => Resp::json(
            500,
            &c.app
                .internal_error(c.req, &e.to_string(), "cognitive cancel"),
        ),
    }
}

/// Вкладка «Сеть»: узлы, модели, исполнители и допуски (без адресов), настройки и свои последние запросы.
/// Работает и при выключенной сети — иначе её не включить из интерфейса.
fn r_nodes(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let uid = user(c);
    let svc = match service(c.app) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mut out = svc.nodes_view(c.app, crate::util::truthy(body.get("refresh")));
    let cur = settings(c.app);
    out["settings"] = normalize_settings(&json!({}), Some(&cur)).unwrap_or(cur);
    out["recent"] = svc.recent(&uid, 10);
    out["hub_nodes"] = Value::Array(
        c.app
            .cfg()
            .nodes
            .iter()
            .map(|(k, n)| {
                let name = crate::util::str_or_empty(n.get("name"));
                json!({"key": k, "name": if name.is_empty() { k.clone() } else { name }})
            })
            .collect(),
    );
    c.ok(200, out)
}

fn r_calibrate(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let svc = match service(c.app) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let node = crate::util::str_or_empty(body.get("node"));
    let model = crate::util::str_or_empty(body.get("model"));
    match svc.calibrate(c.app, &node, &model, 2) {
        Ok(st) => c.ok(200, json!({"status": st})),
        Err(CogError::Contract(e)) => c.ok(400, json!({"error": e})),
        Err(e) => Resp::json(
            500,
            &c.app
                .internal_error(c.req, &e.to_string(), "cognitive calibrate"),
        ),
    }
}

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/cognitive/run" => r_run,
        "/api/cognitive/status" => r_status,
        "/api/cognitive/cancel" => r_cancel,
        "/api/cognitive/nodes" => r_nodes,
        "/api/cognitive/calibrate" => r_calibrate,
        _ => return None,
    })
}

pub fn get_handler(_path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_validation() {
        for bad in [
            json!({"executors": {"macbook": ["rm_rf"]}}),
            json!({"budget_calls": 0}),
            json!({"executors": []}),
            json!({"llm_tokens": true}),
            json!({"max_false_accept": 2}),
        ] {
            assert!(normalize_settings(&bad, None).is_err(), "{bad}");
        }
        let v = normalize_settings(
            &json!({"executors": {"m": ["compose", "kv_expression", "compose"], "x": []},
            "enabled": 1}),
            None,
        )
        .unwrap();
        assert_eq!(v["executors"], json!({"m": ["compose", "kv_expression"]}));
        assert_eq!(v["enabled"], true);
        let e = normalize_settings(&json!({"executors": {"m": ["x"]}}), None).unwrap_err();
        assert_eq!(
            e,
            "cognitive.executors.m: допустимые операции ['check:*', 'compose', 'kv_expression']"
        );
        assert_eq!(owner_id("dev admin/1"), "dev_admin_1");
        assert_eq!(owner_id("__"), "anon");
        assert!(kv_inputs(Some(&json!({"kv_heads": -1}))).is_err());
        assert!(kv_inputs(Some(&json!({"evil": 1}))).is_err());
    }
}
