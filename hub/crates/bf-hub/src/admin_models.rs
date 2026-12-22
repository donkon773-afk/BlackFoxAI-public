//! Модели и администрирование узлов: каталог моделей узла, загрузки, поиск на Hugging Face, оценка памяти,
//! спидометр (hub_parts/17_http.py, 18_post_handlers.py `r_models_estimate`, 08_node_identity.py `list_node_models`,
//! `probe_models`), обзор и карточка узла, предложение действия от модели, адреса подключения и устройства
//! тейлнета (hub_parts/16_nodes.py `admin_overview`, `admin_ask`; 19_auth_security.py `connect_info`,
//! `discover_devices`).
//!
//! Сюда же подключены маршруты Терминала (term_console.rs) и учёта (usage_credits.rs).
//!
//! Консоль и загрузчик моделей (`/api/models/console`, `/api/models/runtime`) — в models_console.rs.
//! Сведения о машине самого хаба (узел с телеметрией «local») даёт `telemetry::host_sysinfo`: без GPU,
//! датчиков и публичного IP (см. там).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::{is_admin_role, App};
use crate::http::Resp;
use crate::util::{now, truthy};

pub fn post_handler(path: &str) -> Option<Handler> {
    use crate::term_console as tc;
    use crate::usage_credits as uc;
    Some(match path {
        "/api/console/ask" => tc::r_console_ask,
        "/api/console/cancel" => tc::r_console_cancel,
        "/api/usage/snapshot" => uc::r_usage_snapshot,
        "/api/usage/snapshot_delete" => uc::r_usage_snapshot_delete,
        "/api/credits/set" => uc::r_credits_set,
        "/api/models/estimate" => r_models_estimate,
        "/api/admin/ask" => r_admin_ask,
        "/api/admin/connect" => r_admin_connect,
        "/api/admin/discover" => r_admin_discover,
        _ => return None,
    })
}

pub fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    use crate::term_console as tc;
    use crate::usage_credits as uc;
    Some(match path {
        "/api/terminal" => tc::get_terminal,
        "/api/console/jobs" => tc::get_console_jobs,
        "/api/usage" => uc::get_usage,
        "/api/credits" => uc::get_credits,
        "/api/requests" => uc::get_requests,
        "/api/hublog" => uc::get_hublog,
        "/api/models/catalog" => get_models_catalog,
        "/api/models/live" => get_models_live,
        "/api/models/downloads" => get_models_downloads,
        "/api/models/hf_search" => get_hf_search,
        "/api/models/hf_files" => get_hf_files,
        "/api/admin/overview" => get_admin_overview,
        "/api/admin/node" => get_admin_node,
        _ => return None,
    })
}

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

fn err(code: u16, msg: &str) -> Resp {
    Resp::json(code, &json!({"error": msg}))
}

fn node_cfg(app: &App, key: &str) -> Option<(Value, Value)> {
    let c = app.cfg();
    c.nodes.get(key).map(|n| (n.clone(), c.settings.clone()))
}

fn is_local(cfg: &Value, settings: &Value) -> bool {
    crate::nodes::resolve_telemetry(cfg, settings)
        .get("type")
        .and_then(Value::as_str)
        == Some("local")
}

fn node_public(app: &App, key: &str) -> Value {
    let c = app.cfg();
    c.nodes
        .get(key)
        .map(|n| crate::nodes::node_public(key, n, &c.settings))
        .unwrap_or(Value::Null)
}

/// `node_telemetry.hardware_for(key)` (telemetry.rs).
fn hardware_for(key: &str) -> Value {
    crate::telemetry::hardware_for(key)
}

/// `probe_models(endpoint)` для POST /api/node/probe (telemetry.rs).
pub(crate) fn probe_models_pub(app: &App, endpoint: &str) -> Result<(Vec<Value>, String), String> {
    probe_models(app, endpoint)
}

/// `tailscale_peer_for_ip(ip)` для POST /api/node/probe (telemetry.rs).
pub(crate) fn tailscale_peer_pub(ip: &str) -> Value {
    tailscale_peer_for_ip(ip)
}

// ---- агент узла: sysinfo, загрузки -------------------------------------------------------------------------------

fn agent_get(app: &App, key: &str, path: &str, query: &str, timeout: f64) -> Result<Value, String> {
    let (cfg, settings) = node_cfg(app, key).ok_or("unknown node")?;
    let url = crate::nodes::agent_url_for(&cfg, &settings);
    if url.is_empty() {
        return Err(String::new());
    }
    let headers = crate::outbound::agent_headers(app, "GET", path, b"");
    crate::outbound::get_json(
        app,
        &format!("{}{path}{query}", url.trim_end_matches('/')),
        timeout,
        headers,
    )
}

/// `node_sysinfo(key, light)`.
pub fn node_sysinfo(app: &App, key: &str, light: bool) -> Value {
    let Some((cfg, settings)) = node_cfg(app, key) else {
        return json!({"error": "unknown node"});
    };
    if is_local(&cfg, &settings) {
        return crate::telemetry::host_sysinfo(app, light);
    }
    if crate::nodes::agent_url_for(&cfg, &settings).is_empty() {
        return json!({"error": "нет агента"});
    }
    match agent_get(
        app,
        key,
        "/sysinfo",
        if light { "?light=1" } else { "" },
        8.0,
    ) {
        Ok(Value::Object(m)) => Value::Object(m),
        Ok(_) => json!({"error": "агент недоступен: ответ не объект"}),
        Err(e) => json!({"error": format!("агент недоступен: {e}")}),
    }
}

type SysinfoCache = Mutex<HashMap<(String, bool), (f64, Value)>>;

static SYSINFO_CACHE: OnceLock<SysinfoCache> = OnceLock::new();

/// `_sysinfo_cache.clear()`: после загрузки, выгрузки или скачивания модели сведения узлов запрашиваются заново.
pub fn forget_sysinfo() {
    if let Some(c) = SYSINFO_CACHE.get() {
        c.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

fn sysinfo_cached(app: &App, key: &str, ttl: f64, light: bool) -> Value {
    let cache = SYSINFO_CACHE.get_or_init(Default::default);
    if let Some((t, v)) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(key.to_string(), light))
    {
        if now() - t < ttl {
            return v.clone();
        }
    }
    let v = node_sysinfo(app, key, light);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((key.to_string(), light), (now(), v.clone()));
    v
}

/// `node_downloads(key)`: загрузки моделей на узле.
fn node_downloads(app: &App, key: &str) -> Value {
    let Some((cfg, settings)) = node_cfg(app, key) else {
        return json!([]);
    };
    if is_local(&cfg, &settings) {
        return json!([]);
    }
    match agent_get(app, key, "/downloads", "", 3.0) {
        Ok(v) => v.get("downloads").cloned().unwrap_or(json!([])),
        Err(_) => json!([]),
    }
}

// ---- модели узла (probe_models, list_node_models) ---------------------------------------------------------------

fn digit(c: Option<&char>) -> bool {
    c.is_some_and(|c| c.is_ascii_digit())
}

/// `parse_params_b(model_id)`: размер модели в миллиардах параметров по имени.
pub fn parse_params_b(id: &str) -> Option<f64> {
    let t: Vec<char> = id.chars().collect();
    let tail_ok = |j: usize| !t.get(j).is_some_and(|c| c.is_ascii_alphanumeric());
    for i in 0..t.len() {
        if !t[i].is_ascii_digit() || (i > 0 && (t[i - 1].is_ascii_digit() || t[i - 1] == '.')) {
            continue;
        }
        let mut j = i;
        while j < t.len() && t[j].is_ascii_digit() {
            j += 1;
        }
        if j - i > 3 {
            continue;
        }
        let mut num: String = t[i..j].iter().collect();
        if t.get(j) == Some(&'.') && digit(t.get(j + 1)) {
            let mut k = j + 1;
            while k < t.len() && t[k].is_ascii_digit() {
                k += 1;
            }
            num += &t[j..k].iter().collect::<String>();
            j = k;
        }
        while j < t.len() && t[j].is_whitespace() {
            j += 1;
        }
        if matches!(t.get(j), Some('b' | 'B')) && tail_ok(j + 1) {
            let v: f64 = num.parse().ok()?;
            return (0.1..=2000.0).contains(&v).then_some(v);
        }
    }
    for i in 0..t.len() {
        if !t[i].is_ascii_digit() || (i > 0 && (t[i - 1].is_ascii_digit() || t[i - 1] == '.')) {
            continue;
        }
        let mut j = i;
        while j < t.len() && t[j].is_ascii_digit() {
            j += 1;
        }
        if !(3..=4).contains(&(j - i)) {
            continue;
        }
        let num: String = t[i..j].iter().collect();
        while j < t.len() && t[j].is_whitespace() {
            j += 1;
        }
        if matches!(t.get(j), Some('m' | 'M')) && tail_ok(j + 1) {
            let v: f64 = num.parse().ok()?;
            return Some((v / 1000.0 * 100.0).round() / 100.0);
        }
    }
    None
}

/// `parse_quant(s)`: квантование по имени файла или модели.
pub fn parse_quant(s: &str) -> String {
    let t: Vec<char> = s.to_lowercase().chars().collect();
    let at = |i: usize, p: &str| {
        let pc: Vec<char> = p.chars().collect();
        t.len() >= i + pc.len() && t[i..i + pc.len()] == pc[..]
    };
    let d = |i: usize| digit(t.get(i));
    for i in 0..t.len() {
        if at(i, "iq") && d(i + 2) && t.get(i + 3) == Some(&'_') {
            let mut j = i + 4;
            while j < t.len() && t[j].is_ascii_lowercase() {
                j += 1;
            }
            if j > i + 4 {
                return t[i..j].iter().collect::<String>().to_uppercase();
            }
        }
        if t[i] == 'q' && d(i + 1) {
            if at(i + 2, "_k_") && matches!(t.get(i + 5), Some('s' | 'm' | 'l')) {
                return t[i..i + 6].iter().collect::<String>().to_uppercase();
            }
            if at(i + 2, "_k") {
                return t[i..i + 4].iter().collect::<String>().to_uppercase();
            }
            if t.get(i + 2) == Some(&'_') && d(i + 3) {
                return t[i..i + 4].iter().collect::<String>().to_uppercase();
            }
        }
        for w in ["mxfp4", "bf16", "f16", "f32"] {
            if at(i, w) {
                return w.to_uppercase();
            }
        }
        if t[i].is_ascii_digit() && !(i > 0 && t[i - 1].is_ascii_digit()) {
            let mut j = i;
            while j < t.len() && t[j].is_ascii_digit() {
                j += 1;
            }
            if at(j, "bit") {
                return t[i..j + 3].iter().collect::<String>().to_uppercase();
            }
        }
    }
    String::new()
}

fn table_lookup(table: &str, needle: &str, default: f64) -> f64 {
    let d = crate::term_console::defaults();
    for pair in d[table].as_array().into_iter().flatten() {
        let k = pair[0].as_str().unwrap_or("");
        if needle.contains(k) {
            return pair[1].as_f64().unwrap_or(default);
        }
    }
    default
}

/// `quant_bpw(q)`.
pub fn quant_bpw(q: &str) -> f64 {
    table_lookup("quant_bpw", &q.to_lowercase().replace('-', "_"), 4.85)
}

/// `gpu_bandwidth(name)`.
pub fn gpu_bandwidth(name: &str) -> f64 {
    let n = name.to_lowercase();
    table_lookup("gpu_bandwidth", &n, if n.is_empty() { 60.0 } else { 300.0 })
}

fn round_to(x: f64, n: i32) -> f64 {
    let p = 10f64.powi(n);
    (x * p).round() / p
}

/// `estimate_model`: грубая оценка памяти и скорости модели на заданном железе.
#[allow(clippy::too_many_arguments)]
pub fn estimate_model(
    params_b: f64,
    bpw: f64,
    ctx: f64,
    vram_gb: f64,
    ram_gb: f64,
    bandwidth: f64,
    unified: bool,
    size_bytes: Option<f64>,
) -> Value {
    if params_b == 0.0 {
        return Value::Null;
    }
    let weights = match size_bytes.filter(|s| *s != 0.0) {
        Some(s) => s / 1024f64.powi(3),
        None => params_b * bpw / 8.0,
    };
    let kv = 0.012 * params_b * (ctx / 1000.0);
    let total = weights + kv + 0.6;
    let budget = if unified { ram_gb * 0.75 } else { vram_gb };
    let fit = if total <= budget * 0.9 {
        "ok"
    } else if total <= budget {
        "tight"
    } else if total <= budget + ram_gb * 0.8 {
        "offload"
    } else {
        "no"
    };
    let tok_s = match fit {
        "ok" | "tight" => bandwidth / (weights + kv * 0.3).max(0.5) * 0.7,
        "offload" => {
            let f = (budget * 0.9 / total).clamp(0.05, 0.95);
            let eff = 1.0 / (f / bandwidth + (1.0 - f) / 45.0);
            eff / weights.max(0.5) * 0.7
        }
        _ => 0.0,
    };
    let k = if bpw < 3.6 {
        0.65
    } else if bpw < 4.4 {
        0.8
    } else if bpw < 5.4 {
        0.9
    } else if bpw < 7.0 {
        0.96
    } else {
        1.0
    };
    json!({"weights_gb": round_to(weights, 2), "kv_gb": round_to(kv, 2), "total_gb": round_to(total, 2),
        "budget_gb": round_to(budget, 1), "fit": fit, "est_tok_s": round_to(tok_s, 1), "quality": round_to(params_b * k, 1)})
}

fn model_entry(id: &str) -> Map<String, Value> {
    json!({"id": id, "loaded": null, "type": "", "quant": "", "ctx": null, "arch": "", "size_bytes": null, "params_b": null})
        .as_object()
        .cloned()
        .unwrap_or_default()
}

/// `probe_models(endpoint)` -> (модели, вид сервера).
fn probe_models(app: &App, endpoint: &str) -> Result<(Vec<Value>, String), String> {
    let base = crate::outbound::node_base_url(endpoint);
    let data = crate::outbound::get_json(app, &format!("{base}/v1/models"), 5.0, vec![])?;
    let mut models: Vec<Map<String, Value>> = vec![];
    let mut kind = "openai".to_string();
    for m in data
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(mid) = m
            .get("id")
            .filter(|v| truthy(Some(v)))
            .map(crate::util::py_str)
        else {
            continue;
        };
        let mut e = model_entry(&mid);
        if let Some(meta) = m.get("meta").filter(|v| truthy(Some(v))) {
            kind = "llamacpp".into();
            e.insert(
                "ctx".into(),
                meta.get("n_ctx").cloned().unwrap_or(Value::Null),
            );
            e.insert(
                "quant".into(),
                meta.get("ftype")
                    .filter(|v| truthy(Some(v)))
                    .cloned()
                    .unwrap_or(json!("")),
            );
            e.insert("loaded".into(), json!(true));
            e.insert(
                "size_bytes".into(),
                meta.get("size").cloned().unwrap_or(Value::Null),
            );
            let np = meta
                .get("n_params")
                .and_then(Value::as_f64)
                .filter(|x| *x != 0.0);
            e.insert(
                "params_b".into(),
                np.map_or(Value::Null, |n| json!(round_to(n / 1e9, 2))),
            );
        }
        match models.iter_mut().find(|x| x["id"] == json!(mid)) {
            Some(x) => *x = e,
            None => models.push(e),
        }
    }
    if let Ok(v0) = crate::outbound::get_json(app, &format!("{base}/api/v0/models"), 5.0, vec![]) {
        kind = "lmstudio".into();
        for m in v0
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(mid) = m
                .get("id")
                .filter(|v| truthy(Some(v)))
                .map(crate::util::py_str)
            else {
                continue;
            };
            let i = match models.iter().position(|x| x["id"] == json!(mid)) {
                Some(i) => i,
                None => {
                    models.push(model_entry(&mid));
                    models.len() - 1
                }
            };
            let e = &mut models[i];
            e.insert(
                "loaded".into(),
                json!(m.get("state").and_then(Value::as_str) == Some("loaded")),
            );
            e.insert("type".into(), m.get("type").cloned().unwrap_or(json!("")));
            e.insert(
                "quant".into(),
                m.get("quantization")
                    .filter(|v| truthy(Some(v)))
                    .cloned()
                    .unwrap_or(json!("")),
            );
            e.insert(
                "ctx".into(),
                m.get("max_context_length").cloned().unwrap_or(Value::Null),
            );
            e.insert("arch".into(), m.get("arch").cloned().unwrap_or(json!("")));
        }
    }
    for e in models.iter_mut() {
        let id = e["id"].as_str().unwrap_or("").to_string();
        if e["params_b"].is_null() {
            e.insert(
                "params_b".into(),
                parse_params_b(&id).map_or(Value::Null, |v| json!(v)),
            );
        }
        if !truthy(e.get("quant")) {
            e.insert("quant".into(), json!(parse_quant(&id)));
        }
    }
    models.sort_by(|a, b| {
        let key = |e: &Map<String, Value>| {
            (
                e["type"] == json!("embeddings"),
                !truthy(e.get("loaded")),
                e["id"].as_str().unwrap_or("").to_string(),
            )
        };
        key(a).cmp(&key(b))
    });
    Ok((models.into_iter().map(Value::Object).collect(), kind))
}

static MODELS_CACHE: OnceLock<Mutex<HashMap<String, (f64, Value)>>> = OnceLock::new();

/// `_models_cache.pop(node)`: после смены движка узла список моделей запрашивается заново.
pub fn forget_node_models(key: &str) {
    if let Some(c) = MODELS_CACHE.get() {
        c.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
    }
}

/// `list_node_models(key, force)`: кэш 15 с.
pub fn list_node_models(app: &App, key: &str, force: bool) -> Value {
    let cache = MODELS_CACHE.get_or_init(Default::default);
    let Some((cfg, _)) = node_cfg(app, key) else {
        return json!({"models": [], "error": "Unknown node"});
    };
    let current = cfg.get("model").cloned().unwrap_or(Value::Null);
    if !force {
        if let Some((t, d)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(key) {
            if now() - t < 15.0 {
                let mut d = d.clone();
                d["current"] = current;
                return d;
            }
        }
    }
    let endpoint = cfg
        .get("endpoint")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut result = json!({"models": [], "current": current, "kind": cfg.get("kind").cloned().unwrap_or(json!(""))});
    match probe_models(app, &endpoint) {
        Ok((models, kind)) => {
            result["models"] = json!(models);
            result["kind"] = json!(kind);
            if let Some(n) = app.cfg().nodes.get_mut(key) {
                n["kind"] = json!(kind);
                n["status"] = json!("online");
            }
        }
        Err(e) => {
            result["error"] = json!(e);
            if let Some(n) = app.cfg().nodes.get_mut(key) {
                n["status"] = json!("offline");
                n["last_error"] = json!(e.chars().take(200).collect::<String>());
            }
        }
    }
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(
        key.to_string(),
        (now(), json!({"models": result["models"], "error": result.get("error"), "kind": result["kind"]})),
    );
    result
}

fn known_node(c: &Ctx<'_>) -> Option<String> {
    let key = c.req.q1("node_key");
    c.app.cfg().nodes.contains_key(&key).then_some(key)
}

/// GET /api/models/catalog?node_key=&force=.
pub fn get_models_catalog(c: &mut Ctx<'_>) -> Resp {
    let Some(key) = known_node(c) else {
        return err(404, "Unknown node");
    };
    let admin = is_admin_role(Some(&c.role));
    let api = list_node_models(c.app, &key, !c.req.q1("force").is_empty());
    let hw = hardware_for(&key);
    let gpu = hw["gpus"]
        .as_array()
        .and_then(|g| {
            g.iter()
                .max_by_key(|x| x.get("mem_total_mb").and_then(Value::as_i64).unwrap_or(0))
        })
        .and_then(|g| g.get("name"))
        .map(|n| crate::util::str_or_empty(Some(n)))
        .filter(|n| !n.is_empty())
        .or_else(|| {
            hw.pointer("/cpu/name")
                .map(|n| crate::util::str_or_empty(Some(n)))
        })
        .unwrap_or_default();
    let kind = c
        .app
        .cfg()
        .nodes
        .get(&key)
        .and_then(|n| n.get("kind"))
        .cloned()
        .unwrap_or(json!(""));
    let mut out = json!({"node": node_public(c.app, &key), "api_models": api.get("models").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!([])),
        "api_error": api.get("error"), "kind": kind, "hardware": hw, "bandwidth_gbs": gpu_bandwidth(&gpu), "lms": null,
        "downloads": if admin { node_downloads(c.app, &key) } else { json!([]) }, "is_admin": admin});
    if admin {
        let si = sysinfo_cached(c.app, &key, 20.0, false);
        if si.get("error").is_none_or(|e| !truthy(Some(e))) {
            out["lms"] = si.get("lms").cloned().unwrap_or(Value::Null);
            out["disks"] = si.get("disks").cloned().unwrap_or(Value::Null);
            out["processes"] = si.get("processes").cloned().unwrap_or(Value::Null);
        } else {
            out["sysinfo_error"] = si["error"].clone();
        }
    }
    c.ok(200, out)
}

/// Загрузка машины хаба для узла с телеметрией «local» (`load_for`): ОЗУ по /proc/meminfo, где он есть.
fn host_ram() -> Value {
    let Ok(text) = std::fs::read_to_string("/proc/meminfo") else {
        return json!({"percent": null, "used_gb": null, "total_gb": null});
    };
    let kb = |name: &str| -> Option<f64> {
        text.lines()
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse().ok())
    };
    match (kb("MemTotal:"), kb("MemAvailable:")) {
        (Some(t), Some(a)) if t > 0.0 => {
            let gb = 1024.0 * 1024.0;
            json!({"percent": round_to((t - a) / t * 100.0, 1), "used_gb": round_to((t - a) / gb, 1), "total_gb": round_to(t / gb, 1)})
        }
        _ => json!({"percent": null, "used_gb": null, "total_gb": null}),
    }
}

/// GET /api/models/live?node_key=&id=: ход запроса консоли (models_console.rs) и загрузка узла.
pub fn get_models_live(c: &mut Ctx<'_>) -> Resp {
    let Some(key) = known_node(c) else {
        return err(404, "Unknown node");
    };
    let rid = c.req.q1("id");
    let run = if rid.is_empty() {
        Value::Null
    } else {
        let owner = c.app.request_identity(c.req, Some(&c.client)).0;
        crate::models_console::live_get(&owner, &rid)
    };
    c.ok(
        200,
        json!({"run": run, "load": crate::telemetry::load_for(c.app, &key)}),
    )
}

/// GET /api/models/downloads: загрузки на всех узлах.
pub fn get_models_downloads(c: &mut Ctx<'_>) -> Resp {
    let keys: Vec<String> = c.app.cfg().nodes.keys().cloned().collect();
    let mut m = Map::new();
    for k in keys {
        let d = node_downloads(c.app, &k);
        m.insert(k, d);
    }
    c.ok(200, json!({"downloads": m}))
}

/// `urllib.parse.quote(s)` (safe="/").
fn quote(s: &str) -> String {
    const SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'_')
        .remove(b'.')
        .remove(b'-')
        .remove(b'~')
        .remove(b'/');
    percent_encoding::utf8_percent_encode(s, SET).to_string()
}

fn http_get(url: &str, timeout: f64, limit: u64) -> Result<Vec<u8>, String> {
    let r = crate::outbound::raw(
        "GET",
        url,
        None,
        &[("User-Agent".into(), UA.into())],
        Duration::from_secs_f64(timeout),
        limit,
    )?;
    if r.status >= 400 {
        return Err(format!(
            "HTTP Error {}: {}",
            r.status,
            crate::http::reason(r.status).0
        ));
    }
    Ok(r.body)
}

fn http_get_json(url: &str, timeout: f64) -> Result<Value, String> {
    let b = http_get(url, timeout, 32 << 20)?;
    serde_json::from_slice(&b).map_err(|e| e.to_string())
}

/// GET /api/models/hf_search?q=&format=&limit=.
pub fn get_hf_search(c: &mut Ctx<'_>) -> Resp {
    let query = crate::security::py_strip(&c.req.q1("q")).to_string();
    let fmt = {
        let f = c.req.q1("format");
        if f.is_empty() {
            "gguf".to_string()
        } else {
            f
        }
    };
    // q_int: пусто — 15; не целое — 400 «нужно целое число»; иначе в пределах 1–30
    let raw_limit = c.req.q1("limit");
    let raw_limit = raw_limit.trim();
    let digits = raw_limit.strip_prefix('-').unwrap_or(raw_limit);
    let limit = if raw_limit.is_empty() {
        15
    } else if (1..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        raw_limit.parse::<i64>().unwrap_or(15).clamp(1, 30)
    } else {
        return c.ok(400, json!({"error": "limit: нужно целое число"}));
    };
    if query.is_empty() {
        return c.ok(200, json!({"models": []}));
    }
    let mut url = format!(
        "https://huggingface.co/api/models?search={}&filter={}&limit={limit}&sort=downloads&direction=-1",
        quote(&query),
        quote(&fmt)
    );
    for f in [
        "gguf",
        "downloads",
        "likes",
        "tags",
        "pipeline_tag",
        "library_name",
        "createdAt",
        "author",
    ] {
        url += &format!("&expand%5B%5D={f}");
    }
    match http_get_json(&url, 12.0) {
        Ok(Value::Array(data)) => {
            let models: Vec<Value> = data
                .iter()
                .map(|m| {
                    let id = m
                        .get("id")
                        .filter(|v| truthy(Some(v)))
                        .or(m.get("modelId"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let ids = crate::util::str_or_empty(Some(&id));
                    let tags: Vec<Value> = m
                        .get("tags")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter(|t| matches!(t.as_str(), Some("gguf" | "mlx" | "safetensors")))
                        .take(3)
                        .cloned()
                        .collect();
                    let author = m
                        .get("author")
                        .filter(|v| truthy(Some(v)))
                        .cloned()
                        .unwrap_or_else(|| json!(ids.split_once('/').map(|x| x.0).unwrap_or("")));
                    let arch = m
                        .pointer("/gguf/architecture")
                        .filter(|v| truthy(Some(v)))
                        .map(crate::util::py_str)
                        .unwrap_or_default();
                    json!({"id": id, "downloads": m.get("downloads"), "likes": m.get("likes"), "tags": tags,
                        "pipeline": m.get("pipeline_tag"), "params_b": parse_params_b(&ids), "author": author,
                        "library": m.get("library_name"), "created": m.get("createdAt"), "arch": arch.chars().take(60).collect::<String>()})
                })
                .collect();
            c.ok(200, json!({"models": models}))
        }
        Ok(_) => c.ok(200, json!({"models": [], "error": "ответ не список"})),
        Err(e) => c.ok(200, json!({"models": [], "error": e})),
    }
}

/// `HF_REPO_RE`: автор/репозиторий.
fn hf_repo_ok(repo: &str) -> bool {
    let part = |p: &str| {
        let mut ch = p.chars();
        ch.next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            && ch.all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'))
    };
    match repo.split_once('/') {
        Some((a, b)) => part(a) && part(b),
        None => false,
    }
}

/// GET /api/models/hf_files?repo=автор/модель.
pub fn get_hf_files(c: &mut Ctx<'_>) -> Resp {
    let repo = crate::security::py_strip(&c.req.q1("repo")).to_string();
    if repo.contains('@') || !hf_repo_ok(&repo) {
        return c.ok(
            400,
            json!({"files": [], "error": "ожидается автор/репозиторий"}),
        );
    }
    let data = match http_get_json(
        &format!(
            "https://huggingface.co/api/models/{}?blobs=true",
            quote(&repo)
        ),
        12.0,
    ) {
        Ok(d) => d,
        Err(e) => return c.ok(200, json!({"files": [], "error": e})),
    };
    let mut files: Vec<Value> = vec![];
    for s in data
        .get("siblings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let f = crate::util::str_or_empty(s.get("rfilename"));
        let low = f.to_lowercase();
        if low.ends_with(".gguf")
            || low.ends_with(".safetensors")
            || low.contains("mlx")
            || f.ends_with("config.json")
        {
            files.push(
                json!({"file": f, "size_bytes": s.get("size"), "quant": parse_quant(&f),
                "url": format!("https://huggingface.co/{repo}/resolve/main/{}", quote(&f))}),
            );
        }
    }
    files.sort_by_key(|f| {
        let n = f["file"].as_str().unwrap_or("").to_string();
        (n.matches('/').count(), n)
    });
    let card = data.get("cardData").cloned().unwrap_or(json!({}));
    let gguf = data.get("gguf").cloned().unwrap_or(json!({}));
    let mut readme = String::new();
    for branch in ["main", "master"] {
        match http_get(
            &format!("https://huggingface.co/{repo}/raw/{branch}/README.md"),
            8.0,
            16000,
        ) {
            Ok(b) => {
                readme = String::from_utf8_lossy(&b).into_owned();
                if !readme.trim().is_empty() {
                    break;
                }
            }
            Err(_) => readme.clear(),
        }
    }
    let tags: Vec<Value> = data
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| a.iter().take(20).cloned().collect())
        .unwrap_or_default();
    c.ok(
        200,
        json!({"repo": repo, "files": files, "params_b": parse_params_b(&repo), "tags": tags,
            "card": {"license": card.get("license"), "base_model": card.get("base_model"), "quantized_by": card.get("quantized_by"), "pipeline_tag": card.get("pipeline_tag")},
            "gguf_meta": {"architecture": gguf.get("architecture"), "context_length": gguf.get("context_length"), "total_bytes": gguf.get("total")},
            "readme": readme.chars().take(12000).collect::<String>()}),
    )
}

/// `float(x or default)` Python: None/0/"" — по умолчанию; строка разбирается; мусор — ошибка.
fn num(body: &Value, k: &str, default: f64) -> Result<f64, ()> {
    match body.get(k) {
        None | Some(Value::Null) => Ok(default),
        Some(v) if !truthy(Some(v)) => Ok(default),
        Some(Value::Number(n)) => n.as_f64().ok_or(()),
        Some(Value::Bool(true)) => Ok(1.0),
        Some(Value::String(s)) => {
            let t = s.trim().replace('_', "");
            let l = t.to_ascii_lowercase();
            match l.trim_start_matches(['+', '-']) {
                "inf" | "infinity" => Ok(if l.starts_with('-') {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                }),
                "nan" => Ok(f64::NAN),
                _ => t.parse().map_err(|_| ()),
            }
        }
        _ => Err(()),
    }
}

/// POST /api/models/estimate.
pub fn r_models_estimate(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let quant = crate::util::str_or_empty(body.get("quant"));
    let parsed = (|| -> Result<Value, ()> {
        let ctx = num(body, "ctx", 8192.0)?.trunc();
        let size = match body.get("size_bytes") {
            None | Some(Value::Null) => None,
            Some(v) if !truthy(Some(v)) => None,
            Some(Value::Number(n)) => n.as_f64(),
            _ => return Err(()),
        };
        Ok(estimate_model(
            num(body, "params_b", 0.0)?,
            num(body, "bpw", quant_bpw(&quant))?,
            ctx,
            num(body, "vram_gb", 0.0)?,
            num(body, "ram_gb", 0.0)?,
            num(body, "bandwidth", 300.0)?,
            truthy(body.get("unified")),
            size,
        ))
    })();
    let Ok(est) = parsed else {
        return Resp::json(
            500,
            &c.app
                .internal_error(c.req, "ValueError", "r_models_estimate"),
        );
    };
    let mut out = json!({"estimate": est});
    let key = crate::util::str_or_empty(body.get("node_key"));
    if c.app.cfg().nodes.contains_key(&key)
        && truthy(body.get("model"))
        && is_admin_role(c.app.client_role(c.req).as_deref())
    {
        let args = json!({"model": body.get("model"), "ctx": body.get("ctx")});
        out["lms"] =
            crate::exec::node_exec(c.app, &key, "lms_estimate", &args, 60.0, Default::default());
    }
    c.ok(200, out)
}

// ---- администрирование узлов --------------------------------------------------------------------------------------

/// `tailscale_peer_for_ip(ip)`.
fn tailscale_peer_for_ip(ip: &str) -> Value {
    let ts = crate::net::tailscale_cached();
    if !truthy(ts.get("available")) {
        return Value::Null;
    }
    let mut all = vec![ts.get("self").cloned().unwrap_or(Value::Null)];
    all.extend(
        ts.get("peers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    );
    all.into_iter()
        .find(|p| {
            p.get("ips")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(ip)))
        })
        .unwrap_or(Value::Null)
}

/// `geo_lookup(ip)`: страна и провайдер внешнего адреса (ip-api.com, кэш час).
fn geo_lookup(app: &App, ip: &str) -> Value {
    static C: OnceLock<Mutex<HashMap<String, (f64, Value)>>> = OnceLock::new();
    if ip.is_empty()
        || crate::net::is_private(ip)
        || ip
            .parse::<std::net::IpAddr>()
            .is_ok_and(|a| a.is_loopback())
    {
        return Value::Null;
    }
    let cache = C.get_or_init(Default::default);
    if let Some((t, v)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(ip) {
        if now() - t < 3600.0 {
            return v.clone();
        }
    }
    let url = format!("http://ip-api.com/json/{ip}?fields=status,country,regionName,city,isp,org,as,lat,lon,timezone,query&lang=ru");
    let v = crate::outbound::get_json(app, &url, 5.0, vec![])
        .ok()
        .filter(|d| d.get("status").and_then(Value::as_str) == Some("success"))
        .unwrap_or(Value::Null);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(ip.to_string(), (now(), v.clone()));
    v
}

fn actions() -> Value {
    Value::Object(crate::exec::agent_actions().clone())
}

/// GET /api/admin/overview: все узлы, Tailscale, машина хаба.
pub fn get_admin_overview(c: &mut Ctx<'_>) -> Resp {
    let ts = crate::net::tailscale_cached();
    let keys: Vec<String> = c.app.cfg().nodes.keys().cloned().collect();
    let app = c.app;
    let results: Vec<(String, Value)> = std::thread::scope(|s| {
        let hs: Vec<_> = keys
            .chunks(keys.len().div_ceil(6).max(1))
            .map(|chunk| {
                s.spawn(move || {
                    chunk
                        .iter()
                        .map(|key| {
                            let si = sysinfo_cached(app, key, 30.0, true);
                            let endpoint = app
                                .cfg()
                                .nodes
                                .get(key)
                                .and_then(|n| n.get("endpoint"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let peer = tailscale_peer_for_ip(&crate::nodes::endpoint_host(&endpoint));
                            let pubip = si.pointer("/network/public_ip").map(|v| crate::util::str_or_empty(Some(v))).unwrap_or_default();
                            let has_err = si.get("error").is_some_and(|e| truthy(Some(e)));
                            let v = json!({"node": node_public(app, key), "sysinfo": if has_err { Value::Null } else { si.clone() },
                                "error": si.get("error"), "tailscale_peer": peer,
                                "geo": if pubip.is_empty() { Value::Null } else { geo_lookup(app, &pubip) }, "hardware": hardware_for(key)});
                            (key.clone(), v)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        hs.into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let mut nodes = Map::new();
    for (k, v) in results {
        nodes.insert(k, v);
    }
    c.ok(
        200,
        json!({"tailscale": ts, "host": {"sysinfo": crate::telemetry::host_sysinfo(c.app, true), "geo": null}, "nodes": nodes,
            "actions": actions(), "ts": crate::util::now_iso()}),
    )
}

/// GET /api/admin/node?node_key=.
pub fn get_admin_node(c: &mut Ctx<'_>) -> Resp {
    let Some(key) = known_node(c) else {
        return err(404, "Unknown node");
    };
    let si = node_sysinfo(c.app, &key, false);
    let pubip = si
        .pointer("/network/public_ip")
        .map(|v| crate::util::str_or_empty(Some(v)))
        .unwrap_or_default();
    let endpoint = c
        .app
        .cfg()
        .nodes
        .get(&key)
        .and_then(|n| n.get("endpoint"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let geo = if pubip.is_empty() {
        Value::Null
    } else {
        geo_lookup(c.app, &pubip)
    };
    c.ok(
        200,
        json!({"node": node_public(c.app, &key), "sysinfo": si, "tailscale_peer": tailscale_peer_for_ip(&crate::nodes::endpoint_host(&endpoint)),
            "geo": geo, "actions": actions(), "hardware": hardware_for(&key)}),
    )
}

/// `nl_actions_for(key)`: что модель может предложить для узла.
fn nl_actions_for(app: &App, key: &str) -> Map<String, Value> {
    let wl = crate::exec::nl_whitelist(app);
    let disabled: Vec<&str> = wl["disabled"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut acts: Map<String, Value> = crate::exec::agent_actions()
        .iter()
        .filter(|(k, _)| !disabled.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for c in wl["custom"].as_array().into_iter().flatten() {
        if custom_for(c, key) {
            acts.insert(
                format!("custom:{}", crate::util::str_or_empty(c.get("name"))),
                json!(format!(
                    "{} (команда администратора, без аргументов)",
                    crate::util::str_or_empty(c.get("description"))
                )),
            );
        }
    }
    acts
}

fn custom_for(c: &Value, key: &str) -> bool {
    c.get("nodes")
        .and_then(Value::as_array)
        .is_none_or(|n| n.is_empty() || n.iter().any(|k| k.as_str() == Some(key)))
}

/// `extract_json(text)`: первый объект или список JSON в ответе модели.
fn extract_json(text: &str) -> Option<Value> {
    if text.is_empty() {
        return None;
    }
    let t = text.replace("```json", "").replace("```", "");
    let t = t.trim();
    for (o, cl) in [('{', '}'), ('[', ']')] {
        let (Some(s), Some(e)) = (t.find(o), t.rfind(cl)) else {
            continue;
        };
        if e < s {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&t[s..=e]) {
            return Some(v);
        }
    }
    None
}

fn admin_ask(app: &App, key: &str, text: &str, via: Option<&Value>) -> Value {
    let Some((cfg, settings)) = node_cfg(app, key) else {
        return json!({"error": "unknown node"});
    };
    let allowed = nl_actions_for(app, key);
    if allowed.is_empty() {
        return json!({"error": "белый список пуст: все действия отключены — включите нужные в редакторе белого списка"});
    }
    let si = sysinfo_cached(app, key, 60.0, false);
    let ids = |p: &str| -> Vec<Value> {
        si.pointer(p)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|m| m.get("modelKey").cloned().unwrap_or(Value::Null))
                    .collect()
            })
            .unwrap_or_default()
    };
    let api_models: Vec<Value> = list_node_models(app, key, false)["models"]
        .as_array()
        .map(|a| a.iter().take(60).map(|m| m["id"].clone()).collect())
        .unwrap_or_default();
    let ctx = json!({"node": cfg.get("name"), "endpoint": cfg.get("endpoint"), "platform": si.get("platform"), "kind": cfg.get("kind"),
        "models": ids("/lms/models").into_iter().take(60).collect::<Vec<_>>(), "loaded": ids("/lms/loaded"),
        "api_models": api_models, "launch": cfg.get("launch").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}))});
    let actions_text: Vec<String> = allowed
        .iter()
        .map(|(k, v)| format!("- {k}: {}", crate::util::py_str(v)))
        .collect();
    let user = format!(
        "ДОСТУПНЫЕ ДЕЙСТВИЯ:\n{}\n\nКОНТЕКСТ УЗЛА:\n{}\n\nКОМАНДА АДМИНИСТРАТОРА:\n{text}",
        actions_text.join("\n"),
        crate::util::dumps(&ctx)
    );
    let nodes: Vec<(String, bool, Value)> = app
        .cfg()
        .nodes
        .iter()
        .map(|(k, n)| {
            (
                k.clone(),
                n.get("enabled").is_none_or(|v| truthy(Some(v))),
                n.get("timeout_s").cloned().unwrap_or(Value::Null),
            )
        })
        .collect();
    let has = |k: &str| nodes.iter().any(|n| n.0 == k);
    let via = via.and_then(Value::as_str).unwrap_or("");
    let mut executor = if has(via) {
        via.to_string()
    } else {
        settings
            .pointer("/admin/command_node")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(key)
            .to_string()
    };
    if !nodes.iter().any(|n| n.0 == executor && n.1) {
        executor = nodes
            .iter()
            .find(|n| n.1)
            .map(|n| n.0.clone())
            .unwrap_or(key.to_string());
    }
    let timeout = nodes
        .iter()
        .find(|n| n.0 == executor)
        .and_then(|n| crate::util::as_int(Some(&n.2)))
        .filter(|t| *t != 0)
        .or_else(|| crate::util::as_int(settings.pointer("/llm/timeout_s")).filter(|t| *t != 0))
        .unwrap_or(180);
    let mut opts = settings.get("llm").cloned().unwrap_or(json!({}));
    for (k, v) in [
        ("stream", json!(false)),
        ("max_tokens", json!(400)),
        ("temperature", json!(0.0)),
        ("timeout_s", json!(timeout)),
        ("reasoning_effort", json!("none")),
    ] {
        opts[k] = v;
    }
    let system = crate::term_console::defaults()["admin_ask_system"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let messages = vec![
        json!({"role": "system", "content": system}),
        json!({"role": "user", "content": user}),
    ];
    // описание среды хаба добавляет query_llm (llm::query_c)
    let r = crate::llm::query(app, &executor, &messages, &opts, None);
    if r.get("error").is_some() {
        return json!({"error": r["error"], "executor": executor});
    }
    let content = crate::util::str_or_empty(r.get("content"));
    let mut parsed = match extract_json(&content) {
        Some(Value::Object(m)) => Value::Object(m),
        _ => json!({}),
    };
    let mut action = parsed.get("action").cloned().unwrap_or(Value::Null);
    if truthy(Some(&action)) && !action.is_string() {
        action = json!(crate::util::dumps(&action));
    }
    let a = action.as_str().unwrap_or("").to_string();
    if truthy(Some(&action)) && !allowed.contains_key(&a) {
        let why = if crate::exec::agent_actions().contains_key(&a) {
            "отключённое в белом списке"
        } else {
            "неизвестное"
        };
        let prev = parsed
            .get("explanation")
            .map(crate::util::py_str)
            .unwrap_or_default();
        parsed["explanation"] = json!(format!("Модель предложила {why} действие «{a}»: {prev}"));
        parsed["action"] = Value::Null;
    } else if let Some(name) = a.strip_prefix("custom:") {
        let wl = crate::exec::nl_whitelist(app);
        if let Some(c) = wl["custom"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c.get("name").and_then(Value::as_str) == Some(name) && custom_for(c, key))
        {
            parsed["args"] = json!({});
            parsed["command"] = json!({"shell": c.get("shell"), "command": c.get("command"), "timeout": c.get("timeout")});
        }
    }
    json!({"proposal": parsed, "raw": content, "executor": executor, "latency_ms": r.get("latency_ms")})
}

/// POST /api/admin/ask: модель предлагает действие агента по команде на естественном языке (не исполняет).
pub fn r_admin_ask(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let key = match body.get("node_key") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    if !c.app.cfg().nodes.contains_key(&key) {
        return err(404, "Unknown node");
    }
    let text = crate::security::py_strip(&crate::util::str_or_empty(body.get("text"))).to_string();
    if text.is_empty() {
        return err(400, "text required");
    }
    let v = admin_ask(c.app, &key, &text, body.get("via_node"));
    c.ok(200, v)
}

fn scheme_is_https(settings: &Value) -> bool {
    let tls = settings
        .pointer("/security/tls")
        .cloned()
        .unwrap_or(json!({}));
    truthy(tls.get("enabled")) && truthy(tls.get("cert")) && truthy(tls.get("key"))
}

/// `cert_pins()`: отпечаток SHA-256 действующего сертификата (без openssl: по DER из PEM).
fn cert_pins(settings: &Value) -> Value {
    let path = settings
        .pointer("/security/tls/cert")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let p = std::path::Path::new(&path);
    if path.is_empty() || !p.is_file() {
        return json!({});
    }
    let mut out = json!({"cert": path, "self_signed": p.file_name().is_some_and(|n| n.to_string_lossy().contains("selfsigned"))});
    if let Ok(bytes) = std::fs::read(p) {
        let mut rd = std::io::BufReader::new(&bytes[..]);
        let first = rustls_pemfile::certs(&mut rd).next();
        if let Some(Ok(der)) = first {
            use sha2::Digest;
            out["sha256"] = json!(hex::encode_upper(sha2::Sha256::digest(der.as_ref())));
        }
    }
    out
}

/// POST /api/admin/connect: адреса, по которым к платформе подключаются люди и узлы.
pub fn r_admin_connect(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let settings = c.app.settings();
    let https = scheme_is_https(&settings);
    let port = settings
        .pointer("/connection/port")
        .cloned()
        .unwrap_or(json!(c.app.port));
    let port_s = crate::util::py_str(&port);
    let ts = crate::net::tailscale_cached();
    let self_ = ts.get("self").cloned().unwrap_or(json!({}));
    let dns = crate::util::str_or_empty(self_.get("dns_name"))
        .trim_end_matches('.')
        .to_string();
    let pins = if https {
        cert_pins(&settings)
    } else {
        json!({})
    };
    let scheme = if https { "https" } else { "http" };
    let self_signed = truthy(pins.get("self_signed"));
    let entry = |host: &str, kind: &str, note: &str| {
        json!({"url": format!("{scheme}://{host}:{port_s}"), "host": host, "kind": kind, "cert_ok": true,
            "self_signed": self_signed, "note": note})
    };
    let mut addrs = vec![];
    if !dns.is_empty() {
        addrs.push(entry(
            &dns,
            "tailscale_dns",
            "основной адрес: имя из сертификата, работает со всех устройств тейлнета",
        ));
    }
    for ip in self_
        .get("ips")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(ip) = ip.as_str().filter(|ip| !ip.contains(':')) {
            addrs.push(entry(ip, "tailscale_ip", ""));
        }
    }
    for ip in crate::nodes::local_ips() {
        if ip.starts_with("100.") || ip.starts_with("127.") || ip.contains(':') {
            continue;
        }
        addrs.push(entry(&ip, "lan", "только внутри локальной сети"));
    }
    let primary = addrs
        .first()
        .cloned()
        .unwrap_or_else(|| entry("127.0.0.1", "local", ""));
    let sec = settings.get("security").cloned().unwrap_or(json!({}));
    let (user_pw, admin_pw) = {
        let s = c.app.sec();
        (s.has_password("user"), s.has_password("admin"))
    };
    c.ok(
        200,
        json!({"primary": primary, "addresses": addrs, "tls": https, "self_signed": self_signed,
            "fingerprint": pins.get("sha256").cloned().unwrap_or(json!("")), "tailnet": ts.get("magic_dns").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!("")),
            "tailscale_ok": !dns.is_empty(), "auth_enabled": truthy(sec.get("enabled")), "user_password_set": user_pw,
            "admin_password_set": admin_pw, "restrict_network": sec.get("restrict_network").is_none_or(|v| truthy(Some(v))),
            "agent_port": settings.pointer("/telemetry/agent_port").cloned().unwrap_or(json!(8766)),
            "tailscale_account": crate::util::str_or_empty(self_.get("dns_name"))}),
    )
}

fn port_open(ip: &str, port: u16, timeout: f64) -> bool {
    let Ok(addr) = format!("{ip}:{port}").parse::<std::net::SocketAddr>() else {
        return false;
    };
    std::net::TcpStream::connect_timeout(&addr, Duration::from_secs_f64(timeout)).is_ok()
}

/// POST /api/admin/discover: устройства тейлнета — агент, открытые LLM-порты, добавлены ли как узлы.
pub fn r_admin_discover(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let ts = crate::net::tailscale_status();
    let settings = c.app.settings();
    let agent_port =
        crate::util::as_int(settings.pointer("/telemetry/agent_port")).unwrap_or(8766) as u16;
    let mut known: HashMap<String, Vec<String>> = HashMap::new();
    for (k, n) in c.app.cfg().nodes.iter() {
        let host =
            crate::nodes::endpoint_host(n.get("endpoint").and_then(Value::as_str).unwrap_or(""));
        known.entry(host).or_default().push(k.clone());
    }
    let self_ips: Vec<String> = ts
        .pointer("/self/ips")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let ports = crate::term_console::defaults()["llm_ports"].clone();
    let app = c.app;
    let peers: Vec<Value> = ts
        .get("peers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let probe = |peer: &Value| -> Value {
        let ip = peer
            .get("ips")
            .and_then(Value::as_array)
            .and_then(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .find(|i| !i.contains(':'))
            })
            .map(String::from);
        let ipv = ip.clone().map_or(Value::Null, Value::from);
        let mut out = json!({"hostname": peer.get("hostname"), "dns_name": peer.get("dns_name"), "os": peer.get("os"), "ip": ipv,
            "online": truthy(peer.get("online")), "last_seen": peer.get("last_seen"),
            "nodes": ip.as_ref().and_then(|i| known.get(i)).cloned().unwrap_or_default(), "agent": null, "llm_ports": [],
            "is_hub": ip.as_ref().is_some_and(|i| self_ips.contains(i))});
        let Some(ip) = ip.filter(|_| truthy(peer.get("online"))) else {
            return out;
        };
        if port_open(&ip, agent_port, 1.5) {
            out["agent"] = match http_get_json(&format!("http://{ip}:{agent_port}/telemetry"), 4.0)
            {
                Ok(t) => {
                    let gpus: Vec<Value> = t
                        .get("gpus")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|g| json!({"name": g.get("name"), "vram_gb": round_to(g.get("mem_total_mb").and_then(Value::as_f64).unwrap_or(0.0) / 1024.0, 1)}))
                        .collect();
                    json!({"ok": true, "version": t.get("version"), "platform": t.get("platform"), "hostname": t.get("hostname"),
                        "cpu": t.pointer("/cpu/name"), "ram_gb": t.pointer("/ram/total_gb"), "gpus": gpus})
                }
                Err(e) => json!({"ok": false, "error": e.chars().take(120).collect::<String>()}),
            };
        }
        let mut found = vec![];
        if let Some(m) = ports.as_object() {
            for (p, label) in m {
                let Ok(port) = p.parse::<u16>() else {
                    continue;
                };
                if !port_open(&ip, port, 1.2) {
                    continue;
                }
                let mut item = json!({"port": port, "label": label, "endpoint": format!("http://{ip}:{port}"), "models": []});
                match probe_models(app, &format!("http://{ip}:{port}/v1/chat/completions")) {
                    Ok((models, kind)) => {
                        item["models"] = json!(models
                            .iter()
                            .take(20)
                            .map(|m| m["id"].clone())
                            .collect::<Vec<_>>());
                        item["kind"] = json!(kind);
                    }
                    Err(e) => item["error"] = json!(e.chars().take(100).collect::<String>()),
                }
                found.push(item);
            }
        }
        out["llm_ports"] = json!(found);
        out
    };
    let mut devices: Vec<Value> = std::thread::scope(|s| {
        let hs: Vec<_> = peers.iter().map(|p| s.spawn(|| probe(p))).collect();
        hs.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    devices.sort_by_key(|d| {
        (
            !truthy(d.get("online")),
            !truthy(d.get("agent")),
            crate::util::str_or_empty(d.get("hostname")),
        )
    });
    c.ok(
        200,
        json!({"devices": devices, "agent_port": agent_port, "ts": crate::util::now_iso(), "tailscale_ok": ts.get("peers").is_some_and(|p| !p.is_null())}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_and_quant() {
        assert_eq!(parse_params_b("Qwen2.5-7B-Instruct"), Some(7.0));
        assert_eq!(parse_params_b("llama-3.1-70b"), Some(70.0));
        assert_eq!(parse_params_b("phi-1.5b"), Some(1.5));
        assert_eq!(parse_params_b("smol-360M"), Some(0.36));
        assert_eq!(parse_params_b("model-1234b"), None);
        assert_eq!(parse_params_b("x7bit"), None);
        assert_eq!(parse_quant("model.Q4_K_M.gguf"), "Q4_K_M");
        assert_eq!(parse_quant("model-IQ4_XS.gguf"), "IQ4_XS");
        assert_eq!(parse_quant("m-4bit"), "4BIT");
        assert_eq!(parse_quant("x-bf16"), "BF16");
        assert_eq!(parse_quant("plain"), "");
    }

    #[test]
    fn estimate_shape() {
        let e = estimate_model(7.0, 4.85, 8192.0, 12.0, 32.0, 360.0, false, None);
        assert_eq!(e["fit"], "ok");
        assert_eq!(e["weights_gb"], json!(4.24));
        assert!(estimate_model(0.0, 4.85, 8192.0, 0.0, 0.0, 300.0, false, None).is_null());
        assert_eq!(quant_bpw("Q8_0"), 8.5);
        assert_eq!(gpu_bandwidth("NVIDIA GeForce RTX 3070"), 448.0);
        assert_eq!(gpu_bandwidth(""), 60.0);
    }

    #[test]
    fn repo_and_json() {
        assert!(hf_repo_ok("bartowski/Qwen2.5-7B-GGUF"));
        assert!(!hf_repo_ok("../x"));
        assert!(!hf_repo_ok("a/b/c"));
        assert_eq!(
            extract_json("```json\n{\"action\": \"x\"}\n```").unwrap()["action"],
            "x"
        );
        assert_eq!(quote("a b/c"), "a%20b/c");
    }
}
