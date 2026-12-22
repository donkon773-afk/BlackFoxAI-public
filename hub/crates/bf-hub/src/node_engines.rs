//! Все движки узла и переключение между ними (hub_parts/20_enroll.py `_clean_engines`, `node_engines`,
//! `node_port_loading`, `node_engine_failover`, `_hello_failover`; 08_node_identity.py `ping_node`).
//!
//! Узел сообщает в hello каждый найденный LLM-сервер (LM Studio, llama.cpp, загрузчик BlackFox, Ollama, MLX, vLLM…).
//! Если порт из настройки узла замолчал (владелец сменил движок), хаб переводит узел на живой движок из последнего
//! hello, а не объявляет его недоступным. Узел с пометкой `engine_pin` не переключается.
//!
//! Узел на самой машине хаба (телеметрия «local»): Python ищет его движки локально (`agentlib.detect_llm`), Rust-хаб
//! локальных движков не ищет — для такого узла список пуст и переключения нет.

use std::sync::Mutex;

use serde_json::{json, Value};

use crate::app::App;
use crate::util::{now, truthy};

/// hello раз в минуту: три пропуска — сведения о движках устарели.
pub const NODE_SEEN_FRESH_S: f64 = 180.0;

static FAILOVER: Mutex<()> = Mutex::new(());

fn engine_prio(kind: &str) -> i64 {
    match kind {
        "blackfox" => 0,
        "llamacpp" | "ik_llama" => 1,
        "mlx" => 2,
        "lmstudio" => 3,
        "vllm" | "sglang" => 4,
        "ollama" => 5,
        _ => 9,
    }
}

/// `int(x)` Python для порта: целое, дробное (отбрасывается), строка с целым, bool.
fn py_int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(f64::trunc).map(|f| f as i64)),
        Value::String(s) => s.trim().replace('_', "").parse().ok(),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

/// `_clean_engines(llm)`: только понятные строки — порт 1..65535, вид без лишних знаков, до 50 моделей.
pub fn clean_engines(llm: Option<&Value>) -> Vec<Value> {
    let mut out = Vec::new();
    for e in llm.and_then(Value::as_array).into_iter().flatten() {
        let Some(m) = e.as_object() else { continue };
        let Some(port) = py_int(m.get("port")) else {
            continue;
        };
        if !(1..=65535).contains(&port) {
            continue;
        }
        let models: Vec<Value> = m
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .take(50)
            .map(|s| json!(s.chars().take(160).collect::<String>()))
            .collect();
        let kind: String = crate::util::str_or_empty(m.get("kind"))
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'))
            .take(20)
            .collect();
        let mut row = json!({"port": port, "kind": kind, "models": models});
        if m.get("loading") == Some(&Value::Bool(true)) {
            row["loading"] = json!(true);
        }
        out.push(row);
    }
    out
}

/// `node_engines(node)`: движки из последнего hello; устаревшие сведения — пусто.
pub fn node_engines(node: &str) -> Vec<Value> {
    let seen = crate::shield_enroll::node_seen()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(node)
        .cloned()
        .unwrap_or(Value::Null);
    let at = seen.get("at").and_then(Value::as_f64).unwrap_or(0.0);
    if now() - at > NODE_SEEN_FRESH_S {
        return vec![];
    }
    clean_engines(seen.get("llm"))
}

/// Части адреса как у `urllib.parse.urlparse`: схема, хост (как в адресе), порт (если указан), путь.
struct Url {
    scheme: String,
    host: String,
    port: Option<i64>,
    path: String,
}

fn parse(endpoint: &str) -> Url {
    let e = endpoint.trim();
    let (scheme, rest) = match e.find("://") {
        Some(i) => (e[..i].to_ascii_lowercase(), &e[i + 3..]),
        None => (String::new(), e.strip_prefix("//").unwrap_or("")),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let netloc = &rest[..end];
    let tail = &rest[end..];
    let path = tail.split(['?', '#']).next().unwrap_or("").to_string();
    let hostport = netloc.rsplit('@').next().unwrap_or("");
    let (host, port) = if let Some(r) = hostport.strip_prefix('[') {
        let (h, after) = r.split_once(']').unwrap_or((r, ""));
        (h.to_string(), after.strip_prefix(':'))
    } else {
        match hostport.split_once(':') {
            Some((h, p)) => (h.to_string(), Some(p)),
            None => (hostport.to_string(), None),
        }
    };
    let port = port
        .filter(|p| !p.is_empty())
        .and_then(|p| p.parse::<i64>().ok())
        .filter(|p| (0..=65535).contains(p));
    Url {
        scheme,
        host: host.to_lowercase(),
        port,
        path,
    }
}

fn node_cfg(app: &App, node: &str) -> Option<Value> {
    app.cfg().nodes.get(node).cloned()
}

fn is_local(app: &App, cfg: &Value) -> bool {
    let settings = app.settings();
    crate::nodes::resolve_telemetry(cfg, &settings)
        .get("type")
        .and_then(Value::as_str)
        == Some("local")
}

fn endpoint_of(cfg: &Value) -> String {
    crate::util::str_or_empty(cfg.get("endpoint")).to_string()
}

/// `node_port_loading(node)`: на порту из настройки узла грузится модель (смена движка) — узел не пропал.
pub fn node_port_loading(app: &App, node: &str) -> bool {
    let Some(cfg) = node_cfg(app, node) else {
        return false;
    };
    let Some(port) = parse(&endpoint_of(&cfg)).port.filter(|p| *p != 0) else {
        return false;
    };
    if is_local(app, &cfg) {
        return false;
    }
    node_engines(node)
        .iter()
        .any(|e| e.get("loading") == Some(&json!(true)) && e["port"].as_i64() == Some(port))
}

fn model_key(name: &str) -> String {
    let lower = name.to_lowercase();
    let base = lower.rsplit('/').next().unwrap_or("").replace(".gguf", "");
    base.chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

/// `_pick_model(want, models)` -> (модель, ранг): 0 — та же, 1 — то же имя без формата, 2 — первая попавшаяся.
fn pick_model(want: &str, models: &[String]) -> (String, i64) {
    if models.iter().any(|m| m == want) {
        return (want.to_string(), 0);
    }
    let wk = model_key(want);
    if !wk.is_empty() {
        if let Some(m) = models.iter().find(|m| model_key(m) == wk) {
            return (m.clone(), 1);
        }
    }
    (models[0].clone(), 2)
}

fn port_alive(e: &Value, port: Option<i64>) -> bool {
    e["port"].as_i64() == port
        && (e["models"].as_array().is_some_and(|m| !m.is_empty())
            || e.get("loading") == Some(&json!(true)))
}

/// `node_engine_failover(node, why)`: основной порт молчит — перевести узел на другой живой движок того же узла.
/// Предпочтение — движку с выбранной моделью. -> `{"endpoint","model","kind","from"}` или None.
pub fn failover(app: &App, node: &str, why: &str) -> Option<Value> {
    let cfg = node_cfg(app, node)?;
    if truthy(cfg.get("auto")) || truthy(cfg.get("engine_pin")) || !truthy(cfg.get("endpoint")) {
        return None;
    }
    let _guard = FAILOVER.try_lock().ok()?;
    let old = endpoint_of(&cfg);
    let cur = parse(&old);
    if cur.host.is_empty() {
        return None;
    }
    let want = crate::util::str_or_empty(cfg.get("model")).to_string();
    let engines = node_engines(node);
    if engines.iter().any(|e| port_alive(e, cur.port)) {
        return None; // узел сам видит этот движок живым или грузит на нём модель: сбой временный — не прыгаем
    }
    let mut cands: Vec<(i64, i64, i64, String, String)> = Vec::new();
    for e in &engines {
        let models: Vec<String> = e["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        let port = e["port"].as_i64().unwrap_or(0);
        if Some(port) == cur.port || models.is_empty() {
            continue;
        }
        let kind = crate::util::str_or_empty(e.get("kind")).to_string();
        let (model, rank) = pick_model(&want, &models);
        cands.push((rank, engine_prio(&kind), port, kind, model));
    }
    cands.sort();
    let hh = if cur.host.contains(':') {
        format!("[{}]", cur.host)
    } else {
        cur.host.clone()
    };
    let scheme = if cur.scheme.is_empty() {
        "http"
    } else {
        &cur.scheme
    };
    let path = if cur.path.is_empty() {
        "/v1/chat/completions"
    } else {
        &cur.path
    };
    for (_rank, _prio, port, kind, model) in cands {
        let endpoint = format!("{scheme}://{hh}:{port}{path}");
        let probe = crate::outbound::node_base_url(&endpoint) + "/v1/models";
        if crate::outbound::get_json(app, &probe, 5.0, vec![]).is_err() {
            continue;
        }
        {
            let mut c = app.cfg();
            let n = c.nodes.get_mut(node).and_then(Value::as_object_mut)?;
            if n.get("endpoint").and_then(Value::as_str) != Some(old.as_str()) {
                return None; // узел перенастроили, пока шла проверка
            }
            n.insert("endpoint".into(), json!(endpoint));
            n.insert("model".into(), json!(model));
            n.insert("status".into(), json!("online"));
            n.insert("last_error".into(), json!(""));
            n.shift_remove("kind"); // вид сервера определится заново
            let _ = c.save();
        }
        crate::admin_models::forget_node_models(node);
        let tail = if why.is_empty() {
            String::new()
        } else {
            format!(": {}", why.chars().take(80).collect::<String>())
        };
        let shown_kind = if kind.is_empty() { "?" } else { &kind };
        app.audit(
            "node_engine_switch",
            "",
            &format!("{node}: {old} -> {endpoint} ({shown_kind}, {model}){tail}"),
            "",
        );
        return Some(json!({"endpoint": endpoint, "model": model, "kind": kind, "from": old}));
    }
    None
}

/// `_hello_failover(node)`: по hello порт из настройки больше не числится среди движков — переключить сразу.
pub fn hello_failover(app: &App, node: &str) {
    let Some(cfg) = node_cfg(app, node) else {
        return;
    };
    if !truthy(cfg.get("enabled"))
        || truthy(cfg.get("auto"))
        || truthy(cfg.get("engine_pin"))
        || is_local(app, &cfg)
    {
        return;
    }
    let engines = node_engines(node);
    if engines.is_empty() {
        return;
    }
    let port = parse(&endpoint_of(&cfg)).port;
    if engines.iter().any(|e| port_alive(e, port)) {
        return;
    }
    let shown = port.map_or("None".to_string(), |p| p.to_string());
    failover(app, node, &format!("порт {shown} пропал из hello"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_and_pick() {
        let llm = json!([
            {"port": "8080", "kind": "llama<cpp>", "models": ["a.gguf", "", 5]},
            {"port": 0, "models": ["x"]},
            {"port": 1234.7, "kind": "lmstudio", "models": [], "loading": true},
            "junk",
            {"port": true}
        ]);
        let e = clean_engines(Some(&llm));
        assert_eq!(
            Value::Array(e),
            json!([
                {"port": 8080, "kind": "llamacpp", "models": ["a.gguf"]},
                {"port": 1234, "kind": "lmstudio", "models": [], "loading": true},
                {"port": 1, "kind": "", "models": []}
            ])
        );
        let models = vec!["org/Qwen3-8B-Q4.gguf".to_string(), "other".to_string()];
        assert_eq!(pick_model("other", &models), ("other".into(), 0));
        assert_eq!(pick_model("qwen3-8b-q4", &models).1, 1);
        assert_eq!(
            pick_model("zzz", &models),
            ("org/Qwen3-8B-Q4.gguf".into(), 2)
        );
    }

    #[test]
    fn url_parts() {
        let u = parse("http://[fe80::1]:1234/v1/chat/completions?x=1");
        assert_eq!(
            (u.host.as_str(), u.port, u.path.as_str()),
            ("fe80::1", Some(1234), "/v1/chat/completions")
        );
        let u = parse("https://Box.local/v1");
        assert_eq!(
            (u.scheme.as_str(), u.host.as_str(), u.port),
            ("https", "box.local", None)
        );
    }
}
