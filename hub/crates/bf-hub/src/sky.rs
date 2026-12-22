//! Sky Support — локальный кластер зовёт на помощь облачных агентов (sky_support.py, hub_parts/21_sky.py,
//! 16_nodes.py `_sky_cli_gate`/`_sky_exec_gate`, 03_endpoints.py `sky_allowed`/`sky_public`).
//!
//! Транспорты: anthropic / openai / gemini / vertex (ключ API) / openai_compat — HTTP API по ключу (ureq, без
//! перенаправлений); cli — клиент командной строки на машине хаба (задача в stdin, kill-switch и событие danger_exec
//! через danger_gate); desk — почтовый ящик (файлы data/sky/desk и /api/sky/desk/*); neurolab — задача на доске
//! площадки NeuroLaB подписью синапса (`crate::lab::Lab`), ответ — комментарий исполнителя при переводе в review.
//!
//! Ключи API и токены ящика живут только в data/sky/keys.json (права владельца, токены — хэшами), не в config.json:
//! настройки уходят в интерфейс, ключи — никогда. Текст для облака проходит вычистку секретов (`text::redact`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use serde_json::{json, Map, Value};

use crate::app::App;
use crate::util::{py_str, truthy};

pub mod api;
pub mod net;
pub mod store;
pub mod text;
pub mod triage;
pub mod vertex;

pub use text::{
    defuse, local_system_prompt, parse_calls, parse_plan, plan_prompt, redact, result_text,
};

const SKY_JSON: &str = include_str!("../../../defaults/sky.json");

pub const KINDS_ORDER: [&str; 4] = ["solve", "research", "recall", "review"];
pub const TRIAGE_KEY_ID: &str = "typesafe";
pub const TRIAGE_ENV: &str = "TYPESAFE_API_KEY";
pub const EXEC_TRANSPORTS: [&str; 2] = ["cli", "neurolab"];
const EFFORTS: [&str; 6] = ["", "low", "medium", "high", "xhigh", "max"];

/// `_vertex_adc`: карточка Vertex без ключа работает через вход gcloud на машине хаба (ADC).
pub fn vertex_adc(a: &Value) -> bool {
    s(a, "provider") == "vertex" && vertex::adc_available()
}

/// Таблицы Python (tools/rust_defaults.py → defaults/sky.json).
pub fn table() -> &'static Value {
    static T: OnceLock<Value> = OnceLock::new();
    T.get_or_init(|| {
        let v: Value = serde_json::from_str(SKY_JSON).expect("defaults/sky.json");
        v["value"].clone()
    })
}

pub fn table_str(k: &str) -> &'static str {
    table()[k].as_str().unwrap_or("")
}

pub fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

pub fn kind_name(k: &str) -> String {
    s(&table()["kinds"][k], "name").to_string()
}

fn kind_system(k: &str) -> String {
    s(&table()["kinds"][k], "system").to_string()
}

pub fn provider(p: &str) -> Option<&'static Value> {
    table()["providers"].get(p)
}

pub fn transport(p: &str) -> &'static str {
    provider(p).map(|x| s(x, "transport")).unwrap_or("")
}

pub fn provider_env(p: &str) -> &'static str {
    provider(p).map(|x| s(x, "env")).unwrap_or("")
}

#[derive(Debug, Clone)]
pub struct SkyError {
    pub msg: String,
    pub usage: Option<(i64, i64)>,
    pub finish_reason: Option<String>,
}

impl SkyError {
    pub fn new(msg: impl Into<String>) -> Self {
        SkyError {
            msg: msg.into(),
            usage: None,
            finish_reason: None,
        }
    }
}

// ---- нормализация настроек ---------------------------------------------------------------------------------------

/// `_int(v, default, lo, hi)`: int(v) в границах; не число — default (без границ).
fn py_int(v: Option<&Value>, default: i64, lo: i64, hi: i64) -> i64 {
    let n = match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.trunc() as i64)
        }),
        Some(Value::Bool(b)) => Some(i64::from(*b)),
        Some(Value::String(x)) => crate::security::py_strip(x).replace('_', "").parse().ok(),
        _ => None,
    };
    match n {
        Some(n) => n.clamp(lo, hi),
        None => default,
    }
}

/// `a.get(k, base.get(k, d))`.
fn get2(a: &Value, base: &Value, k: &str, d: Value) -> Value {
    a.get(k)
        .cloned()
        .unwrap_or_else(|| base.get(k).cloned().unwrap_or(d))
}

/// `a.get(k) or base.get(k) or d`.
fn or2(a: &Value, base: &Value, k: &str, d: Value) -> Value {
    for v in [a.get(k), base.get(k)].into_iter().flatten() {
        if truthy(Some(v)) {
            return v.clone();
        }
    }
    d
}

fn clip(t: &str, n: usize) -> String {
    t.chars().take(n).collect()
}

fn lab_id(v: &Value) -> String {
    let t = crate::util::str_or_empty(Some(v));
    clip(
        &t.chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'))
            .collect::<String>(),
        64,
    )
}

fn str_list(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().map(py_str).collect(),
        Value::Object(m) => m.keys().cloned().collect(),
        Value::String(x) => x.chars().map(String::from).collect(),
        _ => vec![],
    }
}

/// `normalize_agent(a, base)`: очистка карточки агента из интерфейса. Неизвестные поля отбрасываются.
pub fn normalize_agent(a: &Value, base: &Value) -> Value {
    let empty = json!({});
    let a = if a.is_object() { a } else { &empty };
    let base = if base.is_object() { base } else { &empty };
    let raw = crate::util::str_or_empty(Some(&or2(a, base, "id", json!(""))));
    let low = raw.trim().to_lowercase();
    let mut aid = String::new();
    let mut gap = false;
    for c in low.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            aid.push(c);
            gap = false;
        } else if !gap {
            aid.push('_');
            gap = true;
        }
    }
    let mut aid = clip(aid.trim_matches('_'), 32);
    if aid.is_empty() || aid == TRIAGE_KEY_ID {
        aid = format!("agent_{}", clip(&crate::util::uuid_hex(), 6));
    }
    let prov = match a.get("provider").and_then(Value::as_str) {
        Some(p) if provider(p).is_some() => p.to_string(),
        _ => {
            let b = s(base, "provider");
            if provider(b).is_some() {
                b
            } else {
                "openai_compat"
            }
            .to_string()
        }
    };
    let p = provider(&prov).cloned().unwrap_or(json!({}));
    let st = |k: &str, d: Value, n: usize| clip(&py_str(&or2(a, base, k, d)), n);
    let kinds: Vec<String> = str_list(&or2(a, base, "kinds", json!(KINDS_ORDER)))
        .into_iter()
        .filter(|k| KINDS_ORDER.contains(&k.as_str()))
        .collect();
    let mut out = json!({
        "id": aid,
        "name": st("name", json!(aid), 60),
        "avatar": st("avatar", json!("☁️"), 8),
        "color": st("color", json!("#38bdf8"), 16),
        "provider": prov,
        "enabled": truthy(Some(&get2(a, base, "enabled", json!(false)))),
        "kinds": if kinds.is_empty() { vec!["solve".to_string()] } else { kinds },
        "priority": py_int(Some(&get2(a, base, "priority", json!(5))), 5, 0, 99),
        "description": clip(&py_str(&get2(a, base, "description", json!(""))), 400),
        "daily_limit": py_int(Some(&get2(a, base, "daily_limit", json!(0))), 0, 0, 100000),
        "timeout_s": py_int(Some(&get2(a, base, "timeout_s", json!(300))), 300, 10, 7200),
        "max_tokens": py_int(Some(&get2(a, base, "max_tokens", json!(16000))), 16000, 64, 128000),
    });
    match s(&p, "transport") {
        "api" => {
            out["model"] = json!(clip(
                py_str(&or2(a, base, "model", p["model"].clone())).trim(),
                120
            ));
            let url = py_str(&or2(a, base, "base_url", p["base_url"].clone()));
            let url = url.trim().trim_end_matches('/').to_string();
            out["base_url"] = if url.starts_with("http://") || url.starts_with("https://") {
                json!(url)
            } else {
                p["base_url"].clone()
            };
            out["stream"] = json!(truthy(Some(&get2(a, base, "stream", json!(true)))));
            out["vision"] = json!(truthy(Some(&get2(
                a,
                base,
                "vision",
                json!(prov != "openai_compat")
            ))));
            if matches!(prov.as_str(), "anthropic" | "openai" | "gemini" | "vertex")
                || net::is_mistral(&out)
            {
                let dflt = if prov == "anthropic" { "high" } else { "" };
                let eff = get2(a, base, "effort", json!(dflt));
                out["effort"] = match eff.as_str() {
                    Some(e) if EFFORTS.contains(&e) => json!(e),
                    _ => json!(dflt),
                };
            }
            if prov == "anthropic" {
                out["fallbacks"] = json!(truthy(Some(&get2(a, base, "fallbacks", json!(true)))));
            }
        }
        "cli" => {
            let mut cli = base
                .get("cli")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(m) = a.get("cli").and_then(Value::as_object) {
                cli.extend(m.clone());
            }
            let preset = table()["cli_presets"]["claude"].clone();
            let argv = match cli.get("argv") {
                Some(v) if truthy(Some(v)) => v.clone(),
                _ => preset.clone(),
            };
            let argv: Vec<String> = match &argv {
                Value::String(x) => x.split_whitespace().map(String::from).collect(),
                Value::Array(x) => x
                    .iter()
                    .map(py_str)
                    .filter(|x| !x.trim().is_empty())
                    .take(40)
                    .collect(),
                _ => vec![],
            };
            let effort = cli
                .get("effort")
                .and_then(Value::as_str)
                .filter(|e| EFFORTS[1..].contains(e))
                .unwrap_or("");
            out["cli"] = json!({"argv": if argv.is_empty() { preset } else { json!(argv) },
                "cwd": crate::util::str_or_empty(cli.get("cwd")).trim(),
                "model": clip(crate::util::str_or_empty(cli.get("model")).trim(), 120),
                "effort": effort});
        }
        "neurolab" => {
            let mut n = base
                .get("neurolab")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(m) = a.get("neurolab").and_then(Value::as_object) {
                n.extend(m.clone());
            }
            out["neurolab"] = json!({"agent": lab_id(n.get("agent").unwrap_or(&Value::Null)),
                "branch": lab_id(n.get("branch").unwrap_or(&Value::Null)),
                "wait_min": py_int(Some(n.get("wait_min").unwrap_or(&json!(60))), 60, 1, 1440)});
        }
        _ => {
            let mut d = base
                .get("desk")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(m) = a.get("desk").and_then(Value::as_object) {
                d.extend(m.clone());
            }
            out["desk"] = json!({"wait_min": py_int(Some(d.get("wait_min").unwrap_or(&json!(30))), 30, 1, 1440)});
        }
    }
    out
}

fn defaults() -> &'static Value {
    &table()["defaults"]
}

/// `normalize_settings(body, current)`.
pub fn normalize_settings(body: &Value, current: Option<&Value>) -> Value {
    let cur = current
        .filter(|c| c.is_object() && truthy(Some(c)))
        .unwrap_or(defaults());
    let empty = json!({});
    let body = if body.is_object() { body } else { &empty };
    let pick = |k: &str, d: &str, allowed: &[&str]| -> Value {
        let v = get2(body, cur, k, json!(d));
        match v.as_str() {
            Some(x) if allowed.contains(&x) => v.clone(),
            _ => json!(if k == "plan_mode" { "fast" } else { allowed[0] }),
        }
    };
    let int =
        |k: &str, d: i64, lo: i64, hi: i64| py_int(Some(&get2(body, cur, k, json!(d))), d, lo, hi);
    let flag = |k: &str, d: bool| truthy(Some(&get2(body, cur, k, json!(d))));
    let mut out = json!({
        "enabled": flag("enabled", false),
        "who": pick("who", "", &["admin", "all"]),
        "trigger": pick("trigger", "", &["toggle", "always"]),
        "approve": pick("approve", "", &["auto", "confirm"]),
        "max_calls": int("max_calls", 4, 0, 50),
        "max_context_chars": int("max_context_chars", 16000, 500, 400000),
        "max_answer_chars": int("max_answer_chars", 12000, 500, 200000),
        "redact": flag("redact", true),
        "redact_ips": flag("redact_ips", false),
        "fallback": flag("fallback", true),
        "max_subtasks": int("max_subtasks", 5, 1, 12),
        "plan_mode": pick("plan_mode", "fast", &["fast", "model"]),
        "synth": pick("synth", "", &["local", "sky"]),
        "triage": pick("triage", "", &["off", "typesafe"]),
        "triage_timeout_s": int("triage_timeout_s", 5, 1, 30),
        "app_users": flag("app_users", false),
        "user_daily_calls": int("user_daily_calls", 50, 0, 100000),
    });
    let tm = crate::util::str_or_empty(Some(&get2(body, cur, "triage_model", Value::Null)));
    let tm_ok = (1..=40).contains(&tm.chars().count())
        && tm
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'));
    out["triage_model"] = if tm_ok {
        json!(tm)
    } else {
        defaults()["triage_model"].clone()
    };
    let tu = crate::util::str_or_empty(Some(&get2(body, cur, "triage_url", Value::Null)));
    let tu = tu.trim().trim_end_matches('/').to_string();
    out["triage_url"] = if tu.starts_with("http://") || tu.starts_with("https://") {
        json!(tu)
    } else {
        defaults()["triage_url"].clone()
    };
    let old: HashMap<String, Value> = cur
        .get("agents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|a| (s(a, "id").to_string(), a.clone()))
        .collect();
    let list = match body.get("agents") {
        Some(Value::Array(x)) => x.clone(),
        _ => cur
            .get("agents")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    };
    let mut agents = vec![];
    let mut seen = std::collections::HashSet::new();
    for a in &list {
        if !(a.is_object() || !truthy(Some(a))) {
            continue;
        }
        let id = crate::util::str_or_empty(a.get("id")).to_lowercase();
        let n = normalize_agent(a, old.get(&id).unwrap_or(&Value::Null));
        if seen.insert(s(&n, "id").to_string()) {
            agents.push(n);
        }
    }
    out["agents"] = json!(agents);
    out
}

/// Защищённые изменения раздела sky (M9/H4): адрес облака, адрес триажа, команда клиента CLI.
pub fn sensitive_changes(body: &Value, cur: &Value) -> Vec<String> {
    let new = normalize_settings(body, Some(cur));
    let mut out = vec![];
    if new.get("triage_url") != cur.get("triage_url") {
        out.push("triage_url".to_string());
    }
    let old: HashMap<&str, &Value> = cur
        .get("agents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|a| (s(a, "id"), a))
        .collect();
    let none = json!({});
    for a in new["agents"].as_array().into_iter().flatten() {
        let o = old.get(s(a, "id")).copied().unwrap_or(&none);
        if a.get("base_url").is_some() && a.get("base_url") != o.get("base_url") {
            out.push(format!("{}.base_url", s(a, "id")));
        }
        if a.get("cli").is_some() && a.get("cli") != o.get("cli") {
            out.push(format!("{}.cli", s(a, "id")));
        }
    }
    out
}

// ---- состояние -----------------------------------------------------------------------------------------------------

/// Кэш списка моделей агента: (время, ok, модели, ошибка).
type ModelsEntry = (f64, bool, Vec<String>, String);

pub struct Sky {
    pub root: PathBuf,
    keys: Mutex<store::KeyStore>,
    pub ledger: store::Ledger,
    pub desk: store::Desk,
    models_cache: Mutex<HashMap<String, ModelsEntry>>,
}

/// Sky Support хаба (data/sky). Один на каталог данных.
pub fn of(app: &App) -> Arc<Sky> {
    static ALL: OnceLock<Mutex<HashMap<PathBuf, Arc<Sky>>>> = OnceLock::new();
    let mut g = ALL
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    g.entry(app.data_dir.clone())
        .or_insert_with(|| {
            let root = app.data_dir.join("sky");
            Arc::new(Sky {
                keys: Mutex::new(store::KeyStore::open(root.join("keys.json"))),
                ledger: store::Ledger::open(root.join("ledger.jsonl")),
                desk: store::Desk::open(root.join("desk")),
                root,
                models_cache: Mutex::new(HashMap::new()),
            })
        })
        .clone()
}

/// Настройки Sky хаба (уже нормализованные при записи).
pub fn settings(app: &App) -> Value {
    match app.cfg().settings.get("sky") {
        Some(v) if v.is_object() => v.clone(),
        _ => defaults().clone(),
    }
}

/// `sky_allowed(role)`: Sky включён и роль может звать облако.
pub fn allowed(app: &App, role: Option<&str>) -> bool {
    let ss = settings(app);
    truthy(ss.get("enabled")) && (s(&ss, "who") == "all" || crate::app::is_admin_role(role))
}

/// `sky_exec_agents()`: включённые агенты, которые исполняют (клиент CLI, агент площадки).
pub fn exec_agents(app: &App) -> Vec<Value> {
    settings(app)["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| {
            truthy(a.get("enabled")) && EXEC_TRANSPORTS.contains(&transport(s(a, "provider")))
        })
        .cloned()
        .collect()
}

/// `sky_public(role)`: что видит композер.
pub fn public(app: &App, role: Option<&str>) -> Value {
    let ss = settings(app);
    let ok = allowed(app, role);
    let mut agents = vec![];
    let sky = of(app);
    if ok {
        for a in ss["agents"].as_array().into_iter().flatten() {
            if truthy(a.get("enabled")) {
                let (ready, why) = sky.readiness(app, a);
                agents.push(json!({"id": a["id"], "name": a["name"], "avatar": a["avatar"], "color": a["color"], "kinds": a["kinds"],
                    "ready": ready, "why": why, "transport": transport(s(a, "provider"))}));
            }
        }
    }
    let desk_open = if ok && crate::app::is_admin_role(role) {
        sky.desk.list(None, true).len()
    } else {
        0
    };
    json!({"enabled": truthy(ss.get("enabled")), "allowed": ok, "trigger": ss.get("trigger").cloned().unwrap_or(json!("toggle")),
        "approve": ss.get("approve").cloned().unwrap_or(json!("auto")), "agents": agents, "desk_open": desk_open})
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Результат вызова: поля по порядку, как у Python (`res`).
pub type CallResult = Value;

/// Состояние вызова для интерфейса: (агент, "sending"|"waiting"|"lab", rid).
pub type OnStatus<'a> = Option<&'a dyn Fn(&Value, &str, &str)>;

impl Sky {
    pub fn keys(&self) -> MutexGuard<'_, store::KeyStore> {
        lock(&self.keys)
    }

    pub fn agent(&self, app: &App, aid: &str) -> Option<Value> {
        settings(app)["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| s(a, "id") == aid)
            .cloned()
    }

    /// `readiness(a)` -> (готов, пояснение).
    pub fn readiness(&self, app: &App, a: &Value) -> (bool, String) {
        let prov = s(a, "provider");
        match transport(prov) {
            "api" => {
                if prov != "openai_compat" && self.keys().api_key(a).is_empty() && !vertex_adc(a) {
                    return (
                        false,
                        format!(
                            "нет ключа API{}",
                            if prov == "vertex" {
                                " (или входа gcloud на машине хаба)"
                            } else {
                                ""
                            }
                        ),
                    );
                }
                if !truthy(a.get("model")) || !truthy(a.get("base_url")) {
                    return (false, "не указаны модель или адрес".into());
                }
            }
            "cli" => {
                let argv0 = a
                    .pointer("/cli/argv/0")
                    .map(py_str)
                    .unwrap_or_else(|| "?".into());
                if net::resolve_cli(&argv0).is_none() {
                    return (false, format!("«{argv0}» не найден на машине хаба"));
                }
            }
            "neurolab" => {
                if crate::lab::Lab::of_app(app, None).conf().is_none() {
                    return (false, "лаборатория (синапс) выключена".into());
                }
                if !truthy(a.pointer("/neurolab/agent")) || !truthy(a.pointer("/neurolab/branch")) {
                    return (false, "не указаны агент или ветка площадки".into());
                }
            }
            _ => {}
        }
        let lim = a.get("daily_limit").and_then(Value::as_i64).unwrap_or(0);
        if lim > 0 && self.ledger.used_today(s(a, "id")) >= lim {
            return (false, format!("исчерпан дневной лимит ({lim})"));
        }
        let why = match transport(prov) {
            "desk" => "ждёт клиента через почтовый ящик",
            "neurolab" => "задача на доске NeuroLaB",
            _ => "готов",
        };
        (true, why.into())
    }

    pub fn ready_agents(&self, app: &App, kind: Option<&str>) -> Vec<Value> {
        let mut out: Vec<Value> = settings(app)["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| {
                truthy(a.get("enabled"))
                    && kind.is_none_or(|k| {
                        a["kinds"]
                            .as_array()
                            .is_some_and(|ks| ks.contains(&json!(k)))
                    })
                    && self.readiness(app, a).0
            })
            .cloned()
            .collect();
        out.sort_by_key(|a| a["priority"].as_i64().unwrap_or(5));
        out
    }

    /// `route(kind, prefer)`: названный узлом агент (если готов), затем остальные по приоритету.
    pub fn route(&self, app: &App, kind: &str, prefer: &str) -> Vec<Value> {
        let mut cands = self.ready_agents(app, Some(kind));
        if cands.is_empty() {
            cands = self.ready_agents(app, None);
        }
        if !prefer.is_empty() {
            if let Some(p) = self.agent(app, prefer) {
                if truthy(p.get("enabled")) && self.readiness(app, &p).0 {
                    cands.retain(|a| s(a, "id") != s(&p, "id"));
                    cands.insert(0, p);
                }
            }
        }
        if !settings(app)
            .get("fallback")
            .is_none_or(|v| truthy(Some(v)))
        {
            cands.truncate(1);
        }
        cands
    }

    pub fn status(&self, app: &App) -> Value {
        let mut out = vec![];
        for a in settings(app)["agents"].as_array().into_iter().flatten() {
            let (ok, why) = self.readiness(app, a);
            let id = s(a, "id");
            let mut item = json!({"id": id, "ready": ok, "why": why, "used_today": self.ledger.used_today(id)});
            match transport(s(a, "provider")) {
                "api" => item["key"] = json!(self.keys().key_source(a)),
                "desk" => {
                    item["desk_token"] = json!(self.keys().has_desk_token(id));
                    item["desk_path"] = json!(self.desk.root.join(id).to_string_lossy());
                    item["queue"] = json!(self.desk.list(Some(id), true).len());
                }
                "cli" => {
                    let argv0 = a
                        .pointer("/cli/argv/0")
                        .map(py_str)
                        .unwrap_or_else(|| "?".into());
                    item["cli_path"] = json!(net::resolve_cli(&argv0).unwrap_or_default());
                }
                _ => {}
            }
            out.push(item);
        }
        json!({"agents": out, "desk_root": self.desk.root.to_string_lossy(), "usage": self.ledger.summary(),
            "triage": {"key": self.keys().service_source(TRIAGE_KEY_ID, TRIAGE_ENV), "console_noul": true}})
    }

    /// Секреты, которые не уходят в облако: секреты хаба, ключи API, токены ящика.
    fn secrets(&self, app: &App) -> Vec<String> {
        let mut out = {
            let sec = app.sec();
            vec![sec.agent_secret(), sec.synapse_key()]
        };
        out.extend(self.keys().secrets());
        out
    }

    /// `prepare(kind, task, context)` -> (система, текст для облака, вычищено, обрезано).
    pub fn prepare(
        &self,
        app: &App,
        kind: &str,
        task: &str,
        context: &str,
    ) -> (String, String, usize, bool) {
        let ss = settings(app);
        let mut user = task.trim().to_string();
        if !context.is_empty() {
            user += &format!("\n\n=== КОНТЕКСТ ===\n{}", context.trim());
        }
        let limit = py_int(ss.get("max_context_chars"), 16000, 0, i64::MAX) as usize;
        let mut n = 0;
        if ss.get("redact").is_none_or(|v| truthy(Some(v))) {
            (user, n) = redact(&user, &self.secrets(app), truthy(ss.get("redact_ips")));
        }
        let cut = user.chars().count() > limit;
        if cut {
            user = clip(&user, limit) + "\n\n[…контекст обрезан хабом по лимиту Sky Support]";
        }
        (kind_system(kind), user, n, cut)
    }

    /// `EXEC_GATE`: агент cli/neurolab из чата — только супер-админ с повторным паролем.
    fn exec_gate(&self, app: &App, a: &Value, tr: &str, meta: &Value) -> Option<String> {
        if meta.get("_exec").is_some() && !truthy(meta.get("_exec")) {
            let role = meta.get("_role").and_then(Value::as_str);
            return Some(
                if crate::app::is_super_admin_role(role) {
                    "клиент CLI и агент NeuroLaB из чата — только супер-админу с повторным паролем"
                } else {
                    "клиент CLI и агент NeuroLaB запускает только супер-админ"
                }
                .into(),
            );
        }
        if tr == "neurolab" {
            let ctx = crate::exec::DangerCtx {
                channel: "sky_lab".into(),
                node: "hub".into(),
                action: "sky_neurolab".into(),
                role: Some(crate::util::str_or_empty(meta.get("_role"))),
                who: crate::util::str_or_empty(meta.get("user")),
                args: json!({"agent": a.get("id"), "lab_agent": a.pointer("/neurolab/agent")}),
                ..Default::default()
            };
            return gate_text(crate::exec::danger_gate(app, &ctx));
        }
        None
    }

    /// `call(kind, system, user, prefer, …)` -> {ok, content, agent_id, agent_name, model, latency_ms, tokens_in,
    /// tokens_out, error, attempts, desk_rid}.
    #[allow(clippy::too_many_arguments)]
    pub fn call(
        &self,
        app: &App,
        kind: &str,
        system: &str,
        user: &str,
        prefer: &str,
        cancel: Option<&AtomicBool>,
        on_status: OnStatus<'_>,
        meta: &Value,
        order: Option<Vec<Value>>,
    ) -> CallResult {
        // context_provider (_sky_hub_context): описание среды хаба перед системным промптом
        let with_ctx = match sky_hub_context(app, system, user, meta) {
            Ok(v) => v,
            Err(e) => {
                return json!({"ok": false, "content": "", "agent_id": prefer, "agent_name": prefer, "attempts": [],
                    "kind": kind, "error": e});
            }
        };
        let system = with_ctx.as_str();
        let kind = if KINDS_ORDER.contains(&kind) {
            kind
        } else {
            "solve"
        };
        let order = order.unwrap_or_else(|| self.route(app, kind, prefer));
        let stopped = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        let mut res = json!({"ok": false, "content": "", "agent_id": prefer, "agent_name": prefer, "attempts": [], "kind": kind,
            "error": "нет готовых облачных агентов (☁ Sky: включите агента и задайте ключ или клиент)"});
        let mut attempts: Vec<Value> = vec![];
        if !prefer.is_empty() && order.first().is_none_or(|a| s(a, "id") != prefer) {
            attempts.push(json!({"agent": prefer, "error": "агент недоступен — выбран другой"}));
        }
        let pick_meta = |r: &mut Vec<(&str, Value)>| {
            for k in ["user", "thread", "origin"] {
                if let Some(v) = meta.get(k) {
                    r.push((k, v.clone()));
                }
            }
        };
        let flat_len = user.chars().count();
        for a in &order {
            if stopped() {
                res["error"] = json!("задача остановлена");
                break;
            }
            let aid = s(a, "id");
            for k in ["avatar", "color", "provider"] {
                res[k] = a.get(k).cloned().unwrap_or(Value::Null);
            }
            res["agent_id"] = json!(aid);
            res["agent_name"] = a["name"].clone();
            let tr = transport(s(a, "provider"));
            if EXEC_TRANSPORTS.contains(&tr) {
                if let Some(why) = self.exec_gate(app, a, tr, meta) {
                    attempts.push(json!({"agent": aid, "ok": false, "error": clip(&why, 300)}));
                    res["error"] = json!(format!("{}: {why}", s(a, "name")));
                    continue;
                }
            }
            let lim = a.get("daily_limit").and_then(Value::as_i64).unwrap_or(0);
            if !self.ledger.reserve(aid, lim) {
                attempts
                    .push(json!({"agent": aid, "ok": false, "error": "исчерпан дневной лимит"}));
                res["error"] = json!(format!("{}: исчерпан дневной лимит ({lim})", s(a, "name")));
                continue;
            }
            let t0 = Instant::now();
            let ms = || t0.elapsed().as_millis() as i64;
            let r = self.call_one(
                app, a, tr, kind, system, user, cancel, on_status, meta, &mut res,
            );
            self.ledger.release(aid);
            match r {
                Ok(rep) if !rep.text.trim().is_empty() => {
                    let lat = ms();
                    let mut f = vec![
                        ("agent", json!(aid)),
                        ("kind", json!(kind)),
                        ("ok", json!(true)),
                        ("latency_ms", json!(lat)),
                        ("first_token_ms", Value::Null),
                        ("chars_out", json!(flat_len)),
                        ("chars_in", json!(rep.text.chars().count())),
                        ("tokens_in", json!(rep.tin)),
                        ("tokens_out", json!(rep.tout)),
                    ];
                    pick_meta(&mut f);
                    self.ledger.add(f);
                    let sent = system.chars().count() + flat_len;
                    crate::accounting::sky_ok(app, a, &rep, sent, meta);
                    for (k, v) in [
                        ("ok", json!(true)),
                        ("content", json!(rep.text.trim())),
                        ("model", json!(rep.model)),
                        ("latency_ms", json!(lat)),
                        ("first_token_ms", Value::Null),
                        ("tokens_in", json!(rep.tin)),
                        ("tokens_out", json!(rep.tout)),
                        ("finish_reason", json!(rep.finish)),
                        ("error", json!("")),
                    ] {
                        res[k] = v;
                    }
                    attempts.push(json!({"agent": aid, "ok": true, "latency_ms": lat}));
                    res["attempts"] = json!(attempts);
                    // memory_sink: ход консоли Sky — в память владельца (сбой записи не трогает оплаченный ответ)
                    if s(meta, "origin") == "console" && !truthy(meta.get("_memory_disabled")) {
                        crate::memory_api::capture(
                            app,
                            s(meta, "_memory_owner"),
                            user,
                            s(&res, "content"),
                            "console:sky",
                            None,
                        );
                    }
                    return res;
                }
                other => {
                    let mut model = String::new();
                    let e = match other {
                        Ok(rep) => {
                            let mut e = SkyError::new("пустой ответ");
                            e.usage = Some((rep.tin, rep.tout));
                            e.finish_reason = rep.finish;
                            model = rep.model;
                            e
                        }
                        Err(e) => e,
                    };
                    let lat = ms();
                    res["finish_reason"] = json!(e.finish_reason);
                    let (tin, tout) = e.usage.unwrap_or((0, 0));
                    if let Some((i, o)) = e.usage {
                        res["tokens_in"] = json!(i);
                        res["tokens_out"] = json!(o);
                    } else if let Some(o) = res.as_object_mut() {
                        o.shift_remove("tokens_in");
                        o.shift_remove("tokens_out");
                    }
                    let mut f = vec![
                        ("agent", json!(aid)),
                        ("kind", json!(kind)),
                        ("ok", json!(false)),
                        ("latency_ms", json!(lat)),
                        ("chars_out", json!(flat_len)),
                        ("error", json!(clip(&e.msg, 200))),
                        ("tokens_in", json!(tin)),
                        ("tokens_out", json!(tout)),
                    ];
                    pick_meta(&mut f);
                    self.ledger.add(f);
                    let sent = system.chars().count() + flat_len;
                    crate::accounting::sky_failed(app, a, tr, &e.msg, e.usage, &model, sent);
                    attempts.push(json!({"agent": aid, "ok": false, "error": clip(&e.msg, 300), "latency_ms": lat}));
                    res["error"] = json!(format!("{}: {}", s(a, "name"), e.msg));
                    if e.msg == "задача остановлена" {
                        break;
                    }
                }
            }
        }
        res["attempts"] = json!(attempts);
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn call_one(
        &self,
        app: &App,
        a: &Value,
        tr: &str,
        kind: &str,
        system: &str,
        user: &str,
        cancel: Option<&AtomicBool>,
        on_status: OnStatus<'_>,
        meta: &Value,
        res: &mut Value,
    ) -> Result<net::Reply, SkyError> {
        let t0 = crate::util::now();
        if let Some(f) = on_status {
            f(a, "sending", "");
        }
        let reply = |text: String, model: String| net::Reply {
            text,
            tin: 0,
            tout: 0,
            model,
            finish: None,
            cached: 0,
        };
        match tr {
            "desk" => {
                let rid = self.desk.create(a, kind, system, user, meta);
                res["desk_rid"] = json!(rid);
                if let Some(f) = on_status {
                    f(a, "waiting", &rid);
                }
                let stopped = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
                let r = self.desk.wait(&rid, &stopped);
                match r {
                    Some(r) if s(&r, "status") == "answered" => {
                        let by = s(&r, "by");
                        Ok(reply(
                            s(&r, "answer").to_string(),
                            format!(
                                "почтовый ящик · {}",
                                if by.is_empty() { "клиент" } else { by }
                            ),
                        ))
                    }
                    r => {
                        let err = r
                            .as_ref()
                            .map(|x| s(x, "error"))
                            .filter(|x| !x.is_empty())
                            .unwrap_or("нет ответа");
                        Err(SkyError::new(err))
                    }
                }
            }
            "neurolab" => {
                let lab = crate::lab::Lab::of_app(app, None);
                let wait_min = match a.pointer("/neurolab/wait_min").and_then(Value::as_f64) {
                    Some(w) if w != 0.0 => w.trunc(),
                    _ => 60.0,
                };
                let deadline = t0 + wait_min * 60.0;
                let task = lab.create(a, kind, system, user, meta)?;
                let tid = py_str(&task["id"]);
                res["lab_task"] = task["id"].clone();
                if let Some(f) = on_status {
                    f(a, "lab", &tid);
                }
                let text = lab.wait(&task, deadline, cancel)?;
                Ok(reply(
                    text,
                    format!(
                        "NeuroLaB · {} · {tid}",
                        a.pointer("/neurolab/agent")
                            .map(py_str)
                            .unwrap_or_else(|| "None".into())
                    ),
                ))
            }
            "cli" => {
                // CLI_GATE: kill-switch и событие danger_exec перед запуском клиента на машине хаба
                let ctx = crate::exec::DangerCtx {
                    channel: "sky_cli".into(),
                    node: "hub".into(),
                    action: "sky_cli".into(),
                    args: json!({"agent": a.get("id"), "argv": a.pointer("/cli/argv")}),
                    ..Default::default()
                };
                if let Some(why) = gate_text(crate::exec::danger_gate(app, &ctx)) {
                    return Err(SkyError::new(why));
                }
                let work = self.root.join("work");
                let _ = std::fs::create_dir_all(&work);
                net::call_cli(a, &work, system, user, cancel).map(|(t, m)| reply(t, m))
            }
            _ => {
                let key = self.keys().api_key(a);
                match s(a, "provider") {
                    "anthropic" => net::call_anthropic(a, &key, system, user, cancel),
                    "gemini" => net::call_gemini(a, &key, system, user, cancel, None),
                    "vertex" => net::call_vertex(a, &key, system, user, cancel),
                    _ => net::call_openai(a, &key, system, user, cancel),
                }
            }
        }
    }

    /// `test(aid)`: проверка связи одним коротким вызовом.
    pub fn test(&self, app: &App, aid: &str) -> Value {
        let Some(a) = self.agent(app, aid) else {
            return json!({"ok": false, "error": "нет такого агента"});
        };
        let tr = transport(s(&a, "provider"));
        if tr == "desk" {
            return json!({"ok": true, "content": format!("почтовый ящик не проверяется вызовом: {}", self.desk.root.join(aid).to_string_lossy())});
        }
        let (ok, why) = self.readiness(app, &a);
        if !ok {
            return json!({"ok": false, "error": why});
        }
        if tr == "neurolab" {
            // задачу на доске проверка не ставит: агент площадки работал бы ради «готов»
            return match crate::lab::Lab::of_app(app, None).check(&a) {
                Ok(c) => json!({"ok": true, "content": c}),
                Err(e) => json!({"ok": false, "error": e.msg}),
            };
        }
        let mut one = a.clone();
        one["max_tokens"] = json!(a["max_tokens"].as_i64().unwrap_or(16000).min(200));
        one["timeout_s"] = json!(a["timeout_s"].as_i64().unwrap_or(300).min(120));
        self.call(
            app,
            "solve",
            "Проверка связи от хаба BlackFox.",
            "Ответь одним словом: готов",
            aid,
            None,
            None,
            &json!({}),
            Some(vec![one]),
        )
    }

    /// `models(aid, refresh)`: список моделей провайдера; кэш 10 минут, при ошибке — минута.
    pub fn models(&self, app: &App, aid: &str, refresh: bool) -> Value {
        let Some(a) = self
            .agent(app, aid)
            .filter(|a| transport(s(a, "provider")) == "api")
        else {
            return json!({"ok": false, "models": [], "error": "нет такого агента с API", "age_s": 0});
        };
        let ck = format!("{aid}\u{0}{}\u{0}{}", s(&a, "provider"), s(&a, "base_url"));
        let now = crate::util::now();
        let hit = lock(&self.models_cache).get(&ck).cloned();
        if let Some((t, ok, models, error)) = &hit {
            let ttl = if *ok { 600.0 } else { 60.0 };
            if !refresh && now - t < ttl {
                return json!({"ok": ok, "models": models, "error": error, "age_s": (now - t) as i64});
            }
        }
        let key = self.keys().api_key(&a);
        let row = match net::list_models(&a, &key) {
            Ok(m) => (now, true, m, String::new()),
            Err(e) => (
                now,
                false,
                hit.map(|h| h.2).unwrap_or_default(),
                clip(&redact(&e.msg, &[key], false).0, 240),
            ),
        };
        lock(&self.models_cache).insert(ck, row.clone());
        json!({"ok": row.1, "models": row.2, "error": row.3, "age_s": 0})
    }
}

/// Текст отказа danger_gate: «⛔ … kill-switch», а не голое «halted».
fn gate_text(r: Option<(u16, Value)>) -> Option<String> {
    r.map(|(_, b)| {
        let m = crate::util::str_or_empty(b.get("message"));
        if m.is_empty() {
            crate::util::str_or_empty(b.get("error"))
        } else {
            m
        }
    })
}

/// `_sky_triage`: TypeSafe решает, нужно ли облако. -> {} (выключен) | {note, error} | решение.
pub fn run_triage(
    app: &App,
    question: &str,
    ss: &Value,
    who: &str,
    role: &str,
    cancel: Option<&AtomicBool>,
) -> Value {
    if s(ss, "triage") != "typesafe" {
        return json!({});
    }
    if s(ss, "approve") == "confirm" && role != "dev_admin" {
        return json!({"note": "TypeSafe не спрашивали: отправки в облако подтверждает администратор"});
    }
    let sky = of(app);
    let (_, text, _, _) = sky.prepare(app, "solve", question, "");
    let key = sky.keys().service_key(TRIAGE_KEY_ID, TRIAGE_ENV);
    let model = match s(ss, "triage_model") {
        "" => triage::DEFAULT_MODEL,
        m => m,
    };
    let url = match s(ss, "triage_url") {
        "" => triage::DEFAULT_URL,
        u => u,
    };
    let timeout = ss
        .get("triage_timeout_s")
        .and_then(Value::as_f64)
        .unwrap_or(5.0);
    let n = text.chars().count();
    match triage::triage(&text, &key, model, url, timeout, cancel) {
        Err(e) => {
            app.audit("sky_triage", "", &format!("{n} симв. → ошибка: {e}"), who);
            json!({"error": e, "note": format!("TypeSafe: ошибка ({e}) — маршрут без триажа")})
        }
        Ok(r) => {
            let usage = ["input_tokens", "output_tokens"]
                .iter()
                .map(|k| {
                    if r[*k].is_null() {
                        "?".to_string()
                    } else {
                        py_str(&r[*k])
                    }
                })
                .collect::<Vec<_>>()
                .join(" / ");
            app.audit(
                "sky_triage",
                "",
                &format!(
                    "{n} симв. → {}/{} · {} · вход / выход: {usage} ток.",
                    s(&r, "to"),
                    s(&r, "kind"),
                    s(&r, "model")
                ),
                who,
            );
            r
        }
    }
}

/// Объект настроек как Map (для update_message и т. п.).
pub fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// `_sky_hub_context(system, user, meta)`: описание среды хаба (hub_context("sky", meta, …, cloud=True)) перед
/// системным промптом. Память владельца (MEMORY.recall) подмешивает `memory_api::hub_context` — только при
/// `memory.share_with_cloud` (сверка: hub-rs/e2e/test_sky_recall.py).
fn sky_hub_context(app: &App, system: &str, user: &str, meta: &Value) -> Result<String, String> {
    let prompt = match meta.get("_context_prompt").and_then(Value::as_str) {
        Some(p) if !p.is_empty() => p,
        _ => user,
    };
    let ctx = crate::memory_api::hub_context(app, "sky", meta, prompt, true)?;
    Ok(if ctx.is_empty() {
        system.to_string()
    } else {
        format!("{ctx}\n\n{system}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rejects_junk() {
        let s = normalize_settings(
            &json!({"who": "everyone", "max_calls": 999, "agents": [
                {"id": "My Agent!", "provider": "nope", "base_url": "ftp://x", "kinds": ["bogus"], "priority": "7"},
                {"id": "typesafe", "provider": "cli", "cli": {"argv": "claude -p", "effort": "huge"}},
                {"id": "dup", "provider": "desk"}, {"id": "DUP", "provider": "desk", "desk": {"wait_min": 0}}]}),
            None,
        );
        assert_eq!(s["who"], "admin");
        assert_eq!(s["max_calls"], 50);
        let a = &s["agents"][0];
        assert_eq!(a["id"], "my_agent");
        assert_eq!(a["provider"], "openai_compat");
        assert_eq!(a["base_url"], "");
        assert_eq!(a["kinds"], json!(["solve"]));
        assert_eq!(a["priority"], 7);
        assert!(s["agents"][1]["id"].as_str().unwrap().starts_with("agent_"));
        assert_eq!(s["agents"][1]["cli"]["argv"], json!(["claude", "-p"]));
        assert_eq!(s["agents"][1]["cli"]["effort"], "");
        assert_eq!(s["agents"].as_array().unwrap().len(), 3);
        let d = normalize_settings(&json!({}), None);
        assert_eq!(d["agents"].as_array().unwrap().len(), 9);
        assert_eq!(d["agents"][0]["effort"], "high");
        assert_eq!(d["plan_mode"], "fast");
    }
}
