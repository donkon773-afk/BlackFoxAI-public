//! Консоль вкладки «Модели» и загрузчик моделей узла (hub_parts/18_post_handlers.py `r_models_console`,
//! `_console_runtime_target`, `_runtime_endpoint_for`, `_runtime_run_matches_model`; 10_llm.py `LiveRuns`;
//! 23_devenv.py `r_model_runtime`, `_activate_runtime_run`, `_watch_runtime_activate`).
//!
//! Ход запроса консоли (спидометр) хранится только числами — без текста промпта и ответа — по ключу
//! (владелец, id из браузера): чужой ход не прочитать.
//!
//! Действия загрузчика `profiles` и `save` — пресеты движков и проверка профиля агента (model_presets.rs).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::{is_admin_role, App};
use crate::exec::DangerCtx;
use crate::http::Resp;
use crate::util::truthy;

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/models/console" => r_models_console,
        "/api/models/runtime" => r_model_runtime,
        _ => return None,
    })
}

fn err(code: u16, msg: &str) -> Resp {
    Resp::json(code, &json!({"error": msg}))
}

// ---- ход запросов консоли (LiveRuns) ---------------------------------------------------------------------------

const KEEP_DONE_S: f64 = 120.0;
const KEEP_S: f64 = 3600.0;
const LIMIT: usize = 200;

#[derive(Clone)]
struct Run {
    at: f64,
    first_at: Option<f64>,
    done_at: Option<f64>,
    tokens: i64,
    error: String,
    prompt_tokens: Value,
    cache_tokens: Value,
    read_tps: Option<f64>,
    read_done: Value,
    read_total: Value,
    gen_tps: Value,
}

#[derive(Default)]
struct Live {
    runs: HashMap<u64, Run>,
    keys: HashMap<(String, String), u64>,
}

fn live() -> &'static Mutex<Live> {
    static L: OnceLock<Mutex<Live>> = OnceLock::new();
    L.get_or_init(Default::default)
}

fn mono() -> f64 {
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// `resource_metrics.number`: конечное неотрицательное число (не bool) или None.
fn number(v: Option<&Value>) -> Option<Value> {
    match v {
        Some(Value::Number(n)) if n.as_f64().is_some_and(|f| f.is_finite() && f >= 0.0) => {
            Some(Value::Number(n.clone()))
        }
        _ => None,
    }
}

fn f(v: &Option<Value>) -> f64 {
    v.as_ref().and_then(Value::as_f64).unwrap_or(0.0)
}

fn live_start(owner: &str, rid: &str) -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let now = mono();
    let mut l = live().lock().unwrap_or_else(|e| e.into_inner());
    let stale: Vec<u64> = l
        .runs
        .iter()
        .filter(|(_, r)| now - r.at > KEEP_S || r.done_at.is_some_and(|d| now - d > KEEP_DONE_S))
        .map(|(k, _)| *k)
        .collect();
    for k in stale {
        l.runs.remove(&k);
    }
    while l.runs.len() >= LIMIT {
        let Some(old) = l
            .runs
            .iter()
            .min_by(|a, b| {
                a.1.at
                    .partial_cmp(&b.1.at)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(k, _)| *k)
        else {
            break;
        };
        l.runs.remove(&old);
    }
    let live_ids: std::collections::HashSet<u64> = l.runs.keys().copied().collect();
    l.keys.retain(|_, v| live_ids.contains(v));
    l.runs.insert(
        id,
        Run {
            at: now,
            first_at: None,
            done_at: None,
            tokens: 0,
            error: String::new(),
            prompt_tokens: Value::Null,
            cache_tokens: Value::Null,
            read_tps: None,
            read_done: Value::Null,
            read_total: Value::Null,
            gen_tps: Value::Null,
        },
    );
    l.keys.insert((owner.to_string(), rid.to_string()), id);
    id
}

/// `LiveRuns.update`: один кусок потока (из llm.rs). timings и prompt_progress присылают движки семейства llama.cpp.
pub fn live_update(id: u64, obj: &Value, tokens: i64, first_token_ms: Option<i64>) {
    let mut l = live().lock().unwrap_or_else(|e| e.into_inner());
    let Some(run) = l.runs.get_mut(&id) else {
        return;
    };
    run.tokens = run.tokens.max(tokens);
    if let (Some(ms), None) = (first_token_ms, run.first_at) {
        run.first_at = Some(run.at + ms as f64 / 1000.0);
    }
    if let Some(p) = obj
        .pointer("/usage/prompt_tokens")
        .filter(|v| v.is_i64() || v.is_u64())
    {
        run.prompt_tokens = p.clone();
    }
    if let Some(p) = obj.get("prompt_progress").filter(|p| p.is_object()) {
        let total = number(p.get("total"));
        let cache = number(p.get("cache"));
        let done = number(p.get("processed"));
        let ms = number(p.get("time_ms"));
        if f(&total) != 0.0 {
            run.read_total = total.clone().unwrap_or(Value::Null);
            run.read_done = done.clone().unwrap_or(Value::Null);
            run.cache_tokens = cache.clone().unwrap_or(Value::Null);
        }
        if f(&ms) != 0.0 && done.is_some() && f(&done) > f(&cache) {
            run.read_tps = Some((f(&done) - f(&cache)) / f(&ms) * 1000.0);
        }
    }
    if let Some(t) = obj.get("timings").filter(|t| t.is_object()) {
        let g = |k: &str| number(t.get(k));
        if f(&g("prompt_n")) != 0.0 && f(&g("prompt_ms")) != 0.0 {
            run.read_tps = Some(f(&g("prompt_n")) / f(&g("prompt_ms")) * 1000.0);
            if let Some(c) = g("cache_n") {
                run.cache_tokens = c;
            }
        }
        if f(&g("predicted_n")) >= 2.0 && f(&g("predicted_ms")) >= 20.0 {
            run.gen_tps = g("predicted_per_second").unwrap_or(Value::Null);
            run.tokens = run.tokens.max(f(&g("predicted_n")) as i64);
        }
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn view(r: &Run) -> Value {
    let now = r.done_at.unwrap_or_else(mono);
    let ttft = r.first_at.map(|fa| fa - r.at);
    let mut read = r.read_tps;
    let pt = r.prompt_tokens.as_f64().unwrap_or(0.0);
    if read.is_none() && pt != 0.0 {
        if let Some(t) = ttft.filter(|t| *t > 0.05) {
            read = Some(pt / t);
        }
    }
    let mut gen = r.gen_tps.as_f64();
    if gen.is_none() {
        if let Some(fa) = r.first_at {
            if r.tokens > 1 && now - fa >= 0.3 {
                gen = Some((r.tokens - 1) as f64 / (now - fa));
            }
        }
    }
    let phase = if r.done_at.is_some() {
        "done"
    } else if r.first_at.is_some() {
        "generating"
    } else {
        "reading"
    };
    json!({"phase": phase, "elapsed_s": round1(now - r.at), "ttft_ms": ttft.map(|t| (t * 1000.0) as i64),
           "tokens": r.tokens, "read_tps": read.map(round1), "read_exact": r.read_tps.is_some(),
           "read_done": r.read_done, "read_total": r.read_total, "cache_tokens": r.cache_tokens,
           "prompt_tokens": r.prompt_tokens, "gen_tps": gen.map(round1), "gen_exact": !r.gen_tps.is_null(),
           "error": r.error})
}

fn live_finish(id: u64, error: &str) -> Value {
    let mut l = live().lock().unwrap_or_else(|e| e.into_inner());
    match l.runs.get_mut(&id) {
        Some(r) => {
            r.done_at = Some(mono());
            r.error = error.chars().take(300).collect();
            view(r)
        }
        None => Value::Null,
    }
}

/// `live_runs.get(owner, rid)`: ход запроса или null.
pub fn live_get(owner: &str, rid: &str) -> Value {
    let l = live().lock().unwrap_or_else(|e| e.into_inner());
    l.keys
        .get(&(owner.to_string(), rid.to_string()))
        .and_then(|id| l.runs.get(id))
        .map(view)
        .unwrap_or(Value::Null)
}

// ---- загрузчик BlackFox на узле: адрес запущенного движка ------------------------------------------------------

fn node_is_local(app: &App, cfg: &Value) -> bool {
    let s = app.settings();
    crate::nodes::resolve_telemetry(cfg, &s)
        .get("type")
        .and_then(Value::as_str)
        == Some("local")
}

fn url_port(url: &str) -> Option<i64> {
    let rest = url.split_once("://").map(|x| x.1).unwrap_or(url);
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    let netloc = netloc.rsplit('@').next().unwrap_or("");
    let hostport = if let Some(i) = netloc.rfind(']') {
        &netloc[i + 1..]
    } else {
        netloc
    };
    hostport
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<i64>().ok())
}

/// `_runtime_run_matches_model`: запущенный движок обслуживает эту модель.
fn run_matches_model(run: &Value, model: &str) -> bool {
    let q = model.trim().to_lowercase();
    if q.is_empty() {
        return false;
    }
    let served = crate::util::str_or_empty(run.get("model"))
        .trim()
        .to_lowercase();
    if !served.is_empty() && q == served {
        return true;
    }
    let mp = crate::util::str_or_empty(run.pointer("/plan/profile/model_path"))
        .replace('\\', "/")
        .trim_matches('/')
        .to_string();
    if mp.is_empty() {
        return false;
    }
    let mp_low = mp.to_lowercase();
    if q == mp_low || mp_low.ends_with(&format!("/{q}")) {
        return true;
    }
    let parts: Vec<&str> = mp_low.split('/').collect();
    let last = parts[parts.len() - 1];
    let stem = last.strip_suffix(".gguf").unwrap_or(last).to_string();
    let mut cands = vec![stem.clone()];
    if parts.len() >= 2 {
        let p2 = parts[parts.len() - 2];
        cands.push(p2.strip_suffix("-gguf").unwrap_or(p2).to_string());
        cands.push(p2.to_string());
    }
    if parts.len() >= 3 {
        let p2 = parts[parts.len() - 2];
        cands.push(format!(
            "{}/{}",
            parts[parts.len() - 3],
            p2.strip_suffix("-gguf").unwrap_or(p2)
        ));
    }
    if let Some((q_name, q_quant)) = q.split_once('@') {
        if !q_quant.is_empty() && !stem.replace('-', "_").contains(&q_quant.replace('-', "_")) {
            return false;
        }
        return (!served.is_empty() && q_name == served) || cands.iter().any(|c| c == q_name);
    }
    cands.contains(&q)
}

/// `_runtime_endpoint_for`: проверенный адрес /v1/chat/completions движка загрузчика на узле.
fn runtime_endpoint_for(app: &App, cfg: &Value, port: i64) -> Result<String, String> {
    let local = node_is_local(app, cfg);
    let name = match cfg.get("name").and_then(Value::as_str) {
        Some(n) if !n.is_empty() => n.to_string(),
        _ => "узел".to_string(),
    };
    if !local {
        if !app.shield_on() {
            return Err("Удалённая модель слушает loopback (127.0.0.1): включите защищённый контур shield для inference".into());
        }
        if !truthy(cfg.pointer("/shield/identity")) {
            return Err(format!("Узел «{name}» не подключён к защищённому контуру shield: движки загрузчика слушают только 127.0.0.1 и недоступны хабу без контура. Переведите узел на контур (Безопасность → Личности узлов / Подключение)."));
        }
    }
    let host = if local {
        "127.0.0.1".to_string()
    } else {
        crate::nodes::endpoint_host(&crate::util::str_or_empty(cfg.get("endpoint")))
    };
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host
    };
    let endpoint = format!("http://{host}:{port}/v1/chat/completions");
    if !local && crate::shield_net::route(app, &endpoint).is_none() {
        return Err(format!(
            "Для узла «{name}» не найден маршрут через защищённый контур shield к порту {port}"
        ));
    }
    Ok(endpoint)
}

type Target = (Option<String>, String, Option<(u16, Value)>);

/// `_console_runtime_target`: активный движок загрузчика для запроса консоли.
fn console_runtime_target(
    app: &App,
    key: &str,
    cfg: &Value,
    model: &str,
    runtime_port: Option<i64>,
) -> Target {
    let mut runs: Vec<Value> = vec![];
    if node_is_local(app, cfg) {
        // `agentlib.tiered_status()`: загрузчик машины хаба — агент узла в процессе хаба (local_agent.rs); не
        // ответил — запусков нет, как `except Exception: runs = []`
        let res = crate::local_agent::run_action(app, "runtime_status", &json!({}), 8.0);
        if truthy(res.get("ok")) {
            runs = res
                .pointer("/output/runs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
        }
    } else if runtime_port.is_some() {
        let res = crate::exec::node_exec(
            app,
            key,
            "runtime_status",
            &json!({}),
            8.0,
            DangerCtx::default(),
        );
        if !truthy(res.get("ok")) {
            let e = match res.get("error") {
                Some(v) if truthy(Some(v)) => v.clone(),
                _ => json!("Загрузчик узла недоступен"),
            };
            return (None, model.into(), Some((502, json!({"error": e}))));
        }
        runs = res
            .pointer("/output/runs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
    }
    let active: Vec<&Value> = runs
        .iter()
        .filter(|r| {
            matches!(
                r.get("state").and_then(Value::as_str),
                Some("ready" | "loading")
            )
        })
        .collect();
    let run = match runtime_port {
        Some(p) => match active
            .iter()
            .find(|r| crate::util::as_int(r.get("port")).unwrap_or(0) == p)
        {
            Some(r) => (*r).clone(),
            None => {
                return (
                    None,
                    model.into(),
                    Some((
                        409,
                        json!({"error": format!("Движок загрузчика на порту {p} не запущен. Обновите список моделей.")}),
                    )),
                )
            }
        },
        None => match active.iter().find(|r| run_matches_model(r, model)) {
            Some(r) => (*r).clone(),
            None => return (None, model.into(), None),
        },
    };
    let rmodel = match run.get("model").and_then(Value::as_str) {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => model.to_string(),
    };
    if run.get("state").and_then(Value::as_str) == Some("loading") {
        let eng = match run.get("engine").and_then(Value::as_str) {
            Some(e) if !e.is_empty() => e.to_string(),
            _ => "загрузчике".into(),
        };
        let port = crate::util::py_str(run.get("port").unwrap_or(&Value::Null));
        return (
            None,
            model.into(),
            Some((
                409,
                json!({"error": format!("Модель «{rmodel}» ещё загружается в {eng} (порт {port}) — дождитесь готовности.")}),
            )),
        );
    }
    let port = crate::util::as_int(run.get("port")).unwrap_or(0);
    match runtime_endpoint_for(app, cfg, port) {
        Ok(ep) => (Some(ep), rmodel, None),
        Err(e) => (None, model.into(), Some((400, json!({"error": e})))),
    }
}

// ---- POST /api/models/console ----------------------------------------------------------------------------------

/// `int(x)` Python для чисел, bool и строк с целым.
fn py_int(v: &Value) -> Result<i64, ()> {
    match v {
        Value::Bool(b) => Ok(*b as i64),
        Value::Number(n) => n
            .as_i64()
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite() && f.abs() < 9.2e18)
                    .map(|f| f.trunc() as i64)
            })
            .ok_or(()),
        Value::String(s) => s.trim().replace('_', "").parse::<i64>().map_err(|_| ()),
        _ => Err(()),
    }
}

/// `float(x)` Python.
fn py_float(v: &Value) -> Result<f64, ()> {
    match v {
        Value::Bool(b) => Ok(*b as i64 as f64),
        Value::Number(n) => n.as_f64().ok_or(()),
        Value::String(s) => {
            let t = s.trim().to_lowercase();
            match t.as_str() {
                "nan" | "+nan" | "-nan" => Ok(f64::NAN),
                "inf" | "+inf" | "infinity" | "+infinity" => Ok(f64::INFINITY),
                "-inf" | "-infinity" => Ok(f64::NEG_INFINITY),
                _ => t.parse::<f64>().map_err(|_| ()),
            }
        }
        _ => Err(()),
    }
}

fn empty(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null)) || v == Some(&json!(""))
}

fn r_models_console(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let key = crate::util::str_or_empty(body.get("node_key")).to_string();
    let Some(cfg) = app.cfg().nodes.get(&key).cloned() else {
        return err(404, "Unknown node");
    };
    let model = match body.get("model") {
        Some(v) if truthy(Some(v)) => {
            crate::security::py_strip(&crate::util::py_str(v)).to_string()
        }
        _ => String::new(),
    };
    if model.is_empty() {
        return err(400, "model required");
    }
    let role = app.client_role(c.req);
    let admin = is_admin_role(role.as_deref());
    let active_model = match cfg.get("model").and_then(Value::as_str) {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => "default".into(),
    };
    if !admin && model != active_model {
        return err(403, "Другую модель узла может выбрать администратор");
    }
    let mut runtime_port = None;
    if !empty(body.get("runtime_port")) {
        match py_int(&body["runtime_port"]) {
            Ok(p) if (1024..=65535).contains(&p) => runtime_port = Some(p),
            _ => return err(400, "runtime_port: порт от 1024 до 65535"),
        }
        let cur = url_port(&crate::util::str_or_empty(cfg.get("endpoint")));
        if !admin && runtime_port != cur {
            return err(403, "Выбор движка доступен только администратору");
        }
    }
    let (rt_endpoint, effective_model, rt_err) =
        console_runtime_target(app, &key, &cfg, &model, runtime_port);
    if let Some((code, v)) = rt_err {
        return Resp::json(code, &v);
    }
    let system = match body.get("system") {
        Some(v) if truthy(Some(v)) => {
            crate::security::py_strip(&crate::util::py_str(v)).to_string()
        }
        _ => String::new(),
    };
    let msgs = match body.get("messages") {
        Some(Value::Array(a)) if !a.is_empty() => a.clone(),
        _ => {
            let p = match body.get("prompt") {
                Some(v) if truthy(Some(v)) => crate::util::py_str(v),
                _ => String::new(),
            };
            vec![json!({"role": "user", "content": p})]
        }
    };
    let mut messages: Vec<Value> = vec![];
    if !system.is_empty() {
        messages.push(json!({"role": "system", "content": system}));
    }
    for m in &msgs {
        let r = m.get("role").and_then(Value::as_str).unwrap_or("");
        if ["user", "assistant", "system"].contains(&r)
            && !matches!(m.get("content"), None | Some(Value::Null))
        {
            messages.push(json!({"role": r, "content": crate::util::py_str(&m["content"])}));
        }
    }
    if messages.last().and_then(|m| m["role"].as_str()) != Some("user") {
        return err(400, "нужно последнее сообщение с ролью user");
    }
    let (user_id, _) = app.request_identity(c.req, Some(&c.client));
    if let Some((code, v)) = crate::threads::message_refusal(
        app,
        "",
        role.as_deref().unwrap_or(""),
        &user_id,
        c.ip(),
        crate::threads::size_of(&Value::Array(messages.clone())),
    ) {
        return Resp::json(code, &v);
    }
    let bad = || err(400, "плохие числовые параметры");
    let mut sampling = Map::new();
    type Num = (&'static str, f64, f64, bool);
    let specs: [Num; 6] = [
        ("top_k", 0.0, 1000.0, true),
        ("min_p", 0.0, 1.0, false),
        ("repeat_penalty", 0.5, 2.0, false),
        ("presence_penalty", -2.0, 2.0, false),
        ("frequency_penalty", -2.0, 2.0, false),
        ("seed", 0.0, 4294967295.0, true),
    ];
    for (name, lo, hi, int) in specs {
        if empty(body.get(name)) {
            continue;
        }
        if int {
            let Ok(v) = py_int(&body[name]) else {
                return bad();
            };
            sampling.insert(name.into(), json!(v.clamp(lo as i64, hi as i64)));
        } else {
            let Ok(v) = py_float(&body[name]) else {
                return bad();
            };
            if v.is_nan() {
                return bad();
            }
            let v = v.clamp(lo, hi);
            sampling.insert(name.into(), json!(v));
        }
    }
    if let Some(Value::Array(st)) = body.get("stop") {
        let stop: Vec<Value> = st
            .iter()
            .map(crate::util::py_str)
            .filter(|s| !s.is_empty())
            .map(|s| json!(s.chars().take(100).collect::<String>()))
            .take(8)
            .collect();
        if !stop.is_empty() {
            sampling.insert("stop".into(), Value::Array(stop));
        }
    }
    let temp_raw = body.get("temperature").cloned().unwrap_or(json!(0.7));
    let Ok(temp) = py_float(&temp_raw) else {
        return bad();
    };
    let mt_raw = body.get("max_tokens").cloned().unwrap_or(json!(2048));
    let Ok(mt) = py_int(&mt_raw) else {
        return bad();
    };
    if temp.is_nan() {
        return bad();
    }
    let temperature = temp.clamp(0.0, 2.0);
    let max_tokens = mt.clamp(16, if admin { 32768 } else { 4096 });
    let mut opts = json!({"stream": false, "_console_model": effective_model, "_sampling": sampling,
                          "temperature": temperature, "max_tokens": max_tokens});
    if let Some(ep) = &rt_endpoint {
        opts["_console_endpoint"] = json!(ep);
    }
    let mut top_p_v = 0.0;
    if !empty(body.get("top_p")) {
        let Ok(tp) = py_float(&body["top_p"]) else {
            return bad();
        };
        if !tp.is_finite() {
            return bad();
        }
        top_p_v = tp;
        opts["top_p"] = json!(tp.clamp(0.0, 1.0));
    } else if let Some(v) = body.get("top_p").filter(|v| truthy(Some(v))) {
        top_p_v = py_float(v).unwrap_or(0.0);
    }
    if truthy(body.get("timeout_s")) {
        let Ok(t) = py_int(&body["timeout_s"]) else {
            return bad();
        };
        opts["_request_timeout_s"] = json!(t.clamp(5, 600));
    }
    if !temp.is_finite() || !top_p_v.is_finite() {
        return bad();
    }
    let live_id = match body.get("live_id") {
        Some(v) if truthy(Some(v)) => crate::util::py_str(v),
        _ => String::new(),
    };
    let mut run = None;
    if (8..=64).contains(&live_id.len())
        && live_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        let id = live_start(&user_id, &live_id);
        opts["stream"] = json!(true);
        opts["_include_usage"] = json!(true);
        opts["_live"] = json!(id);
        run = Some(id);
    }
    let mut res = crate::llm::query_unmetered(app, &key, &messages, &opts);
    if let Some(id) = run {
        let e = crate::util::str_or_empty(res.get("error")).to_string();
        let speed = live_finish(id, &e);
        if truthy(speed.get("gen_exact")) {
            res["tok_per_s"] = speed["gen_tps"].clone();
        }
        res["speed"] = speed;
    }
    let effective_ep = rt_endpoint
        .clone()
        .unwrap_or_else(|| crate::util::str_or_empty(cfg.get("endpoint")).to_string());
    let mut request = Map::new();
    if admin {
        request.insert("endpoint".into(), json!(effective_ep));
    }
    request.insert("model".into(), opts["_console_model"].clone());
    request.insert("messages".into(), Value::Array(messages));
    request.insert("temperature".into(), json!(temperature));
    request.insert("max_tokens".into(), json!(max_tokens));
    request.insert("stream".into(), json!(false));
    if let Some(tp) = opts.get("top_p") {
        request.insert("top_p".into(), tp.clone());
    }
    for (k, v) in sampling {
        request.insert(k, v);
    }
    res["request"] = Value::Object(request);
    c.ok(200, res)
}

// ---- POST /api/models/runtime ----------------------------------------------------------------------------------

type CancelMap = HashMap<(String, i64), Arc<AtomicBool>>;

fn activate_cancels() -> &'static Mutex<CancelMap> {
    static M: OnceLock<Mutex<CancelMap>> = OnceLock::new();
    M.get_or_init(Default::default)
}

fn prev_endpoints() -> &'static Mutex<HashMap<String, String>> {
    static M: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

fn cancel_runtime_activate(key: &str, port: Option<i64>) {
    let mut m = activate_cancels().lock().unwrap_or_else(|e| e.into_inner());
    let ks: Vec<(String, i64)> = m
        .keys()
        .filter(|k| k.0 == key && port.is_none_or(|p| k.1 == p))
        .cloned()
        .collect();
    for k in ks {
        if let Some(ev) = m.remove(&k) {
            ev.store(true, Ordering::Relaxed);
        }
    }
}

fn save_prev_endpoint(app: &App, key: &str, ep: &str) {
    prev_endpoints()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.into(), ep.into());
    let mut c = app.cfg();
    let rt = c.settings.get("runtime").cloned().unwrap_or(json!({}));
    let mut prevs = rt
        .get("prev_endpoints")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if prevs.get(key).and_then(Value::as_str) != Some(ep) {
        prevs.insert(key.into(), json!(ep));
        if !c.settings.get("runtime").is_some_and(Value::is_object) {
            c.settings["runtime"] = json!({});
        }
        c.settings["runtime"]["prev_endpoints"] = Value::Object(prevs);
        let _ = c.save();
    }
}

fn pop_prev_endpoint(app: &App, key: &str) -> Option<String> {
    let prev = prev_endpoints()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(key);
    let mut saved = None;
    let mut c = app.cfg();
    if let Some(p) = c
        .settings
        .pointer_mut("/runtime/prev_endpoints")
        .and_then(Value::as_object_mut)
    {
        if let Some(v) = p.shift_remove(key) {
            saved = v.as_str().map(String::from);
            let _ = c.save();
        }
    }
    prev.or(saved).filter(|s| !s.is_empty())
}

/// `_activate_runtime_run`: узел переходит на готовый движок загрузчика.
fn activate_runtime_run(
    app: &App,
    key: &str,
    run: &Value,
    runs: &[Value],
) -> Result<String, String> {
    let cfg = app.cfg().nodes.get(key).cloned().ok_or("Узел не найден")?;
    let port = crate::util::as_int(run.get("port")).unwrap_or(0);
    let endpoint = runtime_endpoint_for(app, &cfg, port)?;
    let old_ep = crate::util::str_or_empty(cfg.get("endpoint")).to_string();
    let old_port = url_port(&old_ep);
    let mut rt_ports: Vec<i64> = runs
        .iter()
        .filter_map(|r| crate::util::as_int(r.get("port")).filter(|p| *p != 0))
        .collect();
    rt_ports.push(port);
    if !old_ep.is_empty() && old_ep != endpoint && !old_port.is_some_and(|p| rt_ports.contains(&p))
    {
        save_prev_endpoint(app, key, &old_ep);
    }
    app.cfg().update_node(
        key,
        &json!({"endpoint": endpoint, "model": run.get("model").cloned().unwrap_or(Value::Null), "kind": "llamacpp"}),
    )?;
    crate::admin_models::forget_node_models(key);
    crate::resources::set_context_limit(
        key,
        crate::util::str_or_empty(run.get("model")).as_str(),
        &endpoint,
        run.pointer("/plan/profile/context"),
    );
    Ok(endpoint)
}

fn watch_runtime_activate(
    app: &App,
    key: &str,
    port: i64,
    started: Value,
    pid: Value,
    cancel: Arc<AtomicBool>,
) {
    let deadline = Instant::now() + Duration::from_secs(610);
    loop {
        std::thread::sleep(Duration::from_secs(1));
        if cancel.load(Ordering::Relaxed) || Instant::now() > deadline {
            return;
        }
        if crate::exec::halted(app) {
            return;
        }
        if !app.cfg().nodes.contains_key(key) {
            return;
        }
        let res = crate::exec::node_exec(
            app,
            key,
            "runtime_status",
            &json!({}),
            10.0,
            DangerCtx::default(),
        );
        if !truthy(res.get("ok")) {
            continue;
        }
        let runs = res
            .pointer("/output/runs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(run) = runs
            .iter()
            .find(|r| crate::util::as_int(r.get("port")).unwrap_or(0) == port)
        else {
            return;
        };
        if (truthy(Some(&started)) && run.get("started") != Some(&started))
            || (truthy(Some(&pid)) && run.get("pid") != Some(&pid))
        {
            return;
        }
        match run.get("state").and_then(Value::as_str) {
            Some("ready") => {
                if !cancel.load(Ordering::Relaxed) && !crate::exec::halted(app) {
                    let _ = activate_runtime_run(app, key, run, &runs);
                }
                return;
            }
            Some("stopped" | "error") => return,
            _ => {}
        }
    }
}

/// `save`: свой профиль загрузчика узла (проверка `tiered_profile`, не больше 200 на узел).
fn runtime_save(
    app: &App,
    key: &str,
    node_cfg: &Value,
    mut profiles: Value,
    body: &Value,
) -> Result<Value, String> {
    static NAME: OnceLock<regex::Regex> = OnceLock::new();
    let name = match body.get("name") {
        Some(v) if truthy(Some(v)) => crate::util::py_str(v),
        _ => "default".into(),
    };
    let name_rx = NAME.get_or_init(|| regex::Regex::new(r"^[\w .\-/@:+()]{1,200}$").expect("name"));
    if !name_rx.is_match(&name) {
        return Err("Название профиля: 1–200 букв, цифр и знаков . - / @ : + ( )".into());
    }
    let raw = match body.get("profile") {
        Some(v) if truthy(Some(v)) => v.clone(),
        _ => json!({}),
    };
    let profile = crate::model_presets::tiered_profile(&raw, None)?;
    if !profiles.is_object() {
        profiles = json!({});
    }
    if !profiles.get(key).is_some_and(Value::is_object) {
        profiles[key] = json!({});
    }
    let entries = profiles[key].as_object_mut().expect("object");
    if !entries.contains_key(&name) && entries.len() >= 200 {
        return Err("Не более 200 профилей на узел".into());
    }
    entries.insert(name, profile);
    let entries = entries.clone();
    app.update_settings(&json!({"runtime": {"profiles": profiles}}))?;
    let mut merged = crate::model_presets::runtime_profiles_for_node(key, node_cfg)?;
    for (k, v) in &entries {
        merged.insert(k.clone(), v.clone());
    }
    let mut keys: Vec<&String> = entries.keys().collect();
    keys.sort();
    Ok(json!({"profiles": merged, "saved_keys": keys}))
}

fn r_model_runtime(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let action = match body.get("action") {
        Some(v) if truthy(Some(v)) => crate::util::py_str(v),
        _ => "status".into(),
    };
    let key = match body.get("node_key") {
        Some(v) if truthy(Some(v)) => crate::util::py_str(v),
        _ => String::new(),
    };
    if !app.cfg().nodes.contains_key(&key) {
        return err(400, "Выберите узел");
    }
    let saved_all = app
        .cfg()
        .settings
        .pointer("/runtime/profiles")
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let node_cfg = app.cfg().nodes.get(&key).cloned().unwrap_or(Value::Null);
    if action == "profiles" {
        let defaults = match crate::model_presets::runtime_profiles_for_node(&key, &node_cfg) {
            Ok(d) => d,
            Err(e) => return err(500, &e),
        };
        let saved = saved_all
            .get(&key)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut merged = defaults;
        for (k, v) in &saved {
            merged.insert(k.clone(), v.clone());
        }
        let mut keys: Vec<&String> = saved.keys().collect();
        keys.sort();
        return Resp::json(
            200,
            &json!({"profiles": merged, "saved_keys": keys,
                "catalog": crate::model_presets::catalog_for_node(&key, &node_cfg),
                "chat_presets": crate::model_presets::chat_presets()}),
        );
    }
    if action != "status" {
        let stepup = matches!(action.as_str(), "start" | "save" | "activate");
        if let Some(r) = app.require_super(c.req, stepup, "Загрузчик моделей") {
            return r;
        }
    }
    if action == "save" {
        return match runtime_save(app, &key, &node_cfg, saved_all, body) {
            Ok(v) => Resp::json(200, &v),
            Err(e) => err(400, &e),
        };
    }
    if !["status", "plan", "start", "stop", "activate"].contains(&action.as_str()) {
        return err(400, "Неизвестное действие загрузчика");
    }
    let role = app.client_role(c.req);
    let want_auto = action == "start" && truthy(body.get("activate_when_ready"));
    if action == "activate" || want_auto {
        let g = DangerCtx {
            channel: "admin_exec".into(),
            role: role.clone(),
            action: "runtime_activate".into(),
            node: key.clone(),
            ..Default::default()
        };
        if let Some((code, v)) = crate::exec::danger_gate(app, &g) {
            return Resp::json(code, &v);
        }
    }
    let mut args = match body.get("profile") {
        Some(v) if truthy(Some(v)) => v.clone(),
        _ => json!({}),
    };
    if action == "stop" || action == "activate" {
        let p = match body.get("port") {
            Some(v) if truthy(Some(v)) => match py_int(v) {
                Ok(p) => p,
                Err(_) => {
                    return err(
                        400,
                        &format!(
                            "invalid literal for int() with base 10: {}",
                            crate::util::py_str(v)
                        ),
                    )
                }
            },
            _ => 1237,
        };
        args = json!({"port": p});
    }
    if action == "stop" {
        cancel_runtime_activate(&key, args["port"].as_i64());
    }
    let op = if action == "activate" {
        "status"
    } else {
        action.as_str()
    };
    let result = crate::exec::node_exec(
        app,
        &key,
        &format!("runtime_{op}"),
        &args,
        30.0,
        DangerCtx {
            channel: "admin_exec".into(),
            role: role.clone(),
            ip: c.ip().to_string(),
            ..Default::default()
        },
    );
    if !truthy(result.get("ok")) {
        let code = crate::util::as_int(result.get("code")).unwrap_or(400) as u16;
        let e = match result.get("error") {
            Some(v) if truthy(Some(v)) => v.clone(),
            _ => json!("Обновите агент узла: загрузчик недоступен"),
        };
        return Resp::json(code, &json!({"error": e}));
    }
    let output = result.get("output").cloned().unwrap_or(Value::Null);
    let runs = output
        .get("runs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if action == "activate" {
        let port = args["port"].as_i64().unwrap_or(0);
        let Some(run) = runs.iter().find(|r| {
            crate::util::as_int(r.get("port")) == Some(port)
                && r.get("state").and_then(Value::as_str) == Some("ready")
        }) else {
            return err(400, "Модель ещё не готова");
        };
        cancel_runtime_activate(&key, None);
        return match activate_runtime_run(app, &key, run, &runs) {
            Ok(ep) => c.ok(
                200,
                json!({"active": true, "model": run.get("model"), "endpoint": ep}),
            ),
            Err(e) => err(400, &e),
        };
    }
    if action == "stop" {
        let ep = app
            .cfg()
            .nodes
            .get(&key)
            .map(|n| crate::util::str_or_empty(n.get("endpoint")).to_string())
            .unwrap_or_default();
        if url_port(&ep) == args["port"].as_i64() {
            if let Some(prev) = pop_prev_endpoint(app, &key) {
                let _ = app.cfg().update_node(&key, &json!({"endpoint": prev}));
                crate::admin_models::forget_node_models(&key);
            }
        }
    }
    if want_auto {
        let mut out = output.clone();
        let port = out
            .get("port")
            .filter(|v| truthy(Some(v)))
            .and_then(|v| crate::util::as_int(Some(v)))
            .or_else(|| crate::util::as_int(args.get("port")).filter(|p| *p != 0))
            .unwrap_or(1237);
        let cfg = app.cfg().nodes.get(&key).cloned().unwrap_or(json!({}));
        if let Err(e) = runtime_endpoint_for(app, &cfg, port) {
            if out.is_object() {
                out["activate_warning"] = json!(e);
            }
            return c.ok(200, out);
        }
        let run = runs.iter().find(|r| {
            crate::util::as_int(r.get("port")).unwrap_or(0) == port
                && matches!(
                    r.get("state").and_then(Value::as_str),
                    Some("ready" | "loading")
                )
        });
        if let Some(run) = run {
            cancel_runtime_activate(&key, None);
            if run.get("state").and_then(Value::as_str) == Some("ready") {
                let _ = activate_runtime_run(app, &key, run, &runs);
            } else {
                let ev = Arc::new(AtomicBool::new(false));
                activate_cancels()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert((key.clone(), port), ev.clone());
                let (k, started, pid) = (
                    key.clone(),
                    run.get("started").cloned().unwrap_or(Value::Null),
                    run.get("pid").cloned().unwrap_or(Value::Null),
                );
                crate::app::spawn_bg("blackfox-runtime-activate", move |app| {
                    watch_runtime_activate(app, &k, port, started, pid, ev)
                });
            }
        }
        return c.ok(200, out);
    }
    if action == "status" {
        // 23_devenv.py: окно контекста запущенной модели узла — в учёт ресурсов
        let cfg = c.app.cfg().nodes.get(&key).cloned().unwrap_or(json!({}));
        let model = crate::util::str_or_empty(cfg.get("model"));
        let endpoint = crate::util::str_or_empty(cfg.get("endpoint"));
        for active in output
            .get("runs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if crate::util::str_or_empty(active.get("state")) == "ready"
                && crate::util::str_or_empty(active.get("model")) == model
                && url_port(&endpoint).is_some()
                && url_port(&endpoint) == crate::util::as_int(active.get("port"))
            {
                crate::resources::set_context_limit(
                    &key,
                    &model,
                    &endpoint,
                    active.pointer("/plan/profile/context"),
                );
            }
        }
    }
    c.ok(200, output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_model_variants() {
        let run = json!({"model": "Qwen3-8B", "plan": {"profile": {"model_path": "C:\\models\\unsloth\\Qwen3-8B-GGUF\\Qwen3-8B-Q4_K_M.gguf"}}});
        assert!(run_matches_model(&run, "qwen3-8b"));
        assert!(run_matches_model(&run, "unsloth/qwen3-8b"));
        assert!(run_matches_model(&run, "qwen3-8b@q4_k_m"));
        assert!(!run_matches_model(&run, "qwen3-8b@q8_0"));
        assert!(!run_matches_model(&run, "other"));
    }

    #[test]
    fn port_of_url() {
        assert_eq!(
            url_port("http://127.0.0.1:1237/v1/chat/completions"),
            Some(1237)
        );
        assert_eq!(url_port("http://[::1]:8080/x"), Some(8080));
        assert_eq!(url_port("http://host/x"), None);
    }
}
