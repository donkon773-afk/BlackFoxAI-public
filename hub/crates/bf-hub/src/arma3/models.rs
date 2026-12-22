//! Нейросети модуля «Arma 3 AI» (arma3_ai.py `list_models`, `_all_models`, `_sky_agents`, `_vertex_*`, `uses_cli`,
//! `call_model`): модели Студии, агенты Sky (API и клиенты CLI на машине хаба), Gemini на Vertex AI напрямую и узлы.
//!
//! Настройки читаются с диска при каждом вызове, как в Python: `config.json`, `studio/models.json`,
//! `studio/models.secrets.json`, ключи Sky — общим хранилищем `sky::of(app)`.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

use crate::app::App;
use crate::sky;
use crate::util::{clip, now, py_str, truthy};

/// Ошибка вызова: имя класса исключения Python (оно попадает в журнал и в ответ `story`) и текст.
#[derive(Debug, Clone)]
pub struct ModelErr {
    pub etype: String,
    pub msg: String,
}

impl ModelErr {
    pub fn new(etype: &str, msg: impl Into<String>) -> Self {
        ModelErr {
            etype: etype.into(),
            msg: msg.into(),
        }
    }

    pub fn value(msg: impl Into<String>) -> Self {
        Self::new("ValueError", msg)
    }

    /// `type(e).__name__ + ": " + str(e)[:200]`.
    pub fn brief(&self) -> String {
        format!("{}: {}", self.etype, clip(&self.msg, 200))
    }
}

impl From<sky::SkyError> for ModelErr {
    fn from(e: sky::SkyError) -> Self {
        ModelErr::new("SkyError", e.msg)
    }
}

/// `ALLOWED_WAR_MODELS`: белый список вкладки — только эти шесть, в этом порядке и с этими подписями.
pub const ALLOWED_WAR_MODELS: [(&str, &str); 6] = [
    ("sky:claude_code", "Claude Code (CLI)"),
    ("sky:codex_cli", "ChatGPT Codex (CLI)"),
    ("sky:claude_api", "Claude (API)"),
    ("sky:gpt_api", "GPT (API)"),
    ("sky:mistral_vibe", "Mistral Vibe (CLI)"),
    ("sky:deepseek", "DeepSeek (API)"),
];

/// `sky_support.CLI_PRESETS["vibe"]`: Mistral Vibe без инструментов, один ход, ответ текстом в stdout.
const VIBE_ARGV: [&str; 9] = [
    "vibe",
    "-p",
    "--output",
    "text",
    "--max-turns",
    "1",
    "--trust",
    "--enabled-tools",
    "__none__",
];

const VERTEX_FALLBACK: [&str; 4] = [
    "gemini-4-carbon",
    "gemini-3.8-flash",
    "gemini-2.5-pro",
    "gemini-2.5-flash",
];
const VERTEX_TTL: f64 = 3600.0;
const VERTEX_FAIL_TTL: f64 = 600.0;
const VERTEX_LIST_URL: &str =
    "https://aiplatform.googleapis.com/v1beta1/publishers/google/models?pageSize=300";
/// `CUT_REASONS`: ответ оборван лимитом токенов.
const CUT_REASONS: [&str; 3] = ["max_tokens", "length", "max_output_tokens"];

/// Файл JSON в кодировке utf-8-sig (`open(..., encoding="utf-8-sig")` + `json.load`).
fn read_json(path: &Path) -> Option<Value> {
    let raw = std::fs::read(path).ok()?;
    let text = String::from_utf8(raw).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    serde_json::from_str(&crate::util::py_json_compat(text, false)).ok()
}

fn sv<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Строки и ключи моделей Студии: (rows, keys).
fn studio_rows(data: &Path) -> Option<(Vec<Value>, Value)> {
    let rows = read_json(&data.join("studio").join("models.json"))?;
    let rows = match rows {
        Value::Object(m) => {
            let pick = ["rows", "models"]
                .iter()
                .find_map(|k| m.get(*k).filter(|v| truthy(Some(v))).cloned());
            pick.unwrap_or(json!([]))
        }
        other => other,
    };
    let keys = read_json(&data.join("studio").join("models.secrets.json"))
        .map(|k| match k.get("keys") {
            Some(inner) if k.is_object() => inner.clone(),
            _ => k,
        })
        .unwrap_or(json!({}));
    Some((rows.as_array().cloned().unwrap_or_default(), keys))
}

/// `_sky_agents(cfg)`: включённые агенты Sky, которых можно звать отсюда — облачные API с ключом (или входом gcloud
/// для Vertex) и клиенты CLI на машине хаба; плюс встроенный агент Mistral Vibe, если `vibe` установлен.
pub fn sky_agents(app: &App, cfg: &Value) -> Vec<Value> {
    let store = sky::of(app);
    let mut out = vec![];
    let empty = json!({});
    for raw in cfg
        .pointer("/settings/sky/agents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let prov = sv(raw, "provider");
        if !truthy(raw.get("enabled")) || sky::provider(prov).is_none() {
            continue;
        }
        let a = sky::normalize_agent(raw, &empty);
        match sky::transport(sv(&a, "provider")) {
            "api" => {
                if !store.keys().api_key(&a).is_empty() || sky::vertex_adc(&a) {
                    out.push(a);
                }
            }
            "cli" => {
                if cli_available(&a) {
                    out.push(a);
                }
            }
            _ => {}
        }
    }
    if !out.iter().any(|a| sv(a, "id") == "mistral_vibe") {
        let v = sky::normalize_agent(
            &json!({"id": "mistral_vibe", "name": "Mistral Vibe (CLI)", "provider": "cli", "enabled": true,
                "timeout_s": 300, "cli": {"argv": VIBE_ARGV, "cwd": ""}}),
            &empty,
        );
        if cli_available(&v) {
            out.push(v);
        }
    }
    out
}

/// `sky_support.cli_available(agent)`.
fn cli_available(a: &Value) -> bool {
    a.pointer("/cli/argv/0")
        .map(py_str)
        .is_some_and(|x| sky::net::resolve_cli(&x).is_some())
}

// ---- Gemini на Vertex AI напрямую (вход gcloud на машине хаба) -----------------------------------------------------

struct VertexCache {
    t: f64,
    ttl: f64,
    ids: Vec<String>,
}

static VERTEX_CACHE: Mutex<VertexCache> = Mutex::new(VertexCache {
    t: 0.0,
    ttl: 0.0,
    ids: vec![],
});

fn vertex_skip() -> &'static regex::Regex {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(tts|image|embedding|live|transcribe|translate|banana|audio|-exp-|-preview-\d)",
        )
        .expect("VERTEX_SKIP")
    })
}

/// `_vertex_version(mid)`: новее — раньше; при равной версии pro, обычная, lite.
fn vertex_version(mid: &str) -> (f64, u8, String) {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let r = R.get_or_init(|| regex::Regex::new(r"gemini-(?:omni-)?(\d+(?:\.\d+)?)").expect("re"));
    let ver = r
        .captures(mid)
        .and_then(|c| c[1].parse::<f64>().ok())
        .unwrap_or(0.0);
    let rank = if mid.contains("pro") {
        0
    } else if mid.contains("lite") {
        2
    } else {
        1
    };
    (-ver, rank, mid.to_string())
}

/// Отбор и порядок моделей из ответа `publishers/google/models`: только текстовые Gemini.
pub fn vertex_pick(names: &[String]) -> Vec<String> {
    let mut ids: Vec<String> = names
        .iter()
        .map(|n| n.rsplit('/').next().unwrap_or("").to_string())
        .filter(|i| i.starts_with("gemini") && !vertex_skip().is_match(i))
        .collect();
    ids.sort_by(|a, b| {
        vertex_version(a)
            .partial_cmp(&vertex_version(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    ids.dedup();
    ids
}

/// `_vertex_ids(va, cred)`: текстовые модели Gemini проекта, кэш на час; при сбое — короткий запасной список.
fn vertex_ids(cred: &sky::vertex::Cred) -> Vec<String> {
    let t = now();
    {
        let c = VERTEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if !c.ids.is_empty() && t - c.t < c.ttl {
            return c.ids.clone();
        }
    }
    let fetch = || -> Result<Vec<String>, String> {
        let token = sky::vertex::access_token(cred).map_err(|e| e.msg)?;
        let mut headers = vec![("Authorization".to_string(), format!("Bearer {token}"))];
        let project = match cred {
            sky::vertex::Cred::Service { project, .. } | sky::vertex::Cred::User { project, .. } => {
                project.as_str()
            }
            sky::vertex::Cred::ApiKey(_) => "",
        };
        if !project.is_empty() {
            headers.push(("x-goog-user-project".into(), project.to_string()));
        }
        let r = crate::outbound::raw(
            "GET",
            VERTEX_LIST_URL,
            None,
            &headers,
            Duration::from_secs(10),
            16 << 20,
        )?;
        if r.status >= 400 {
            return Err(format!("HTTP Error {}", r.status));
        }
        let data = r.json()?;
        let names: Vec<String> = data
            .get("publisherModels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| m.get("name").and_then(Value::as_str).map(String::from))
            .filter(|n| !n.is_empty())
            .collect();
        Ok(vertex_pick(&names))
    };
    let fallback = || VERTEX_FALLBACK.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let (ttl, ids) = match fetch() {
        Ok(ids) if !ids.is_empty() => (VERTEX_TTL, ids),
        Ok(_) => (VERTEX_TTL, fallback()),
        Err(_) => (VERTEX_FAIL_TTL, fallback()),
    };
    let mut c = VERTEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.t = t;
    c.ttl = ttl;
    c.ids = ids.clone();
    ids
}

/// `_vertex_models()`: Gemini проекта Google Cloud, если на машине хаба есть вход gcloud (ADC).
fn vertex_models() -> Vec<Value> {
    let Some(cred) = sky::vertex::load_adc() else {
        return vec![];
    };
    vertex_ids(&cred)
        .into_iter()
        .map(|mid| json!({"id": format!("vertex:{mid}"), "name": format!("Gemini · Vertex: {mid}"), "model": mid, "kind": "vertex", "transport": "api"}))
        .collect()
}

// ---- список моделей ------------------------------------------------------------------------------------------------

/// `_all_models()`: все модели, которые находит `call_model` (и скрытые из выбора).
pub fn all_models(app: &App) -> Vec<Value> {
    let data = &app.data_dir;
    let mut models = vec![];
    if let Some((rows, keys)) = studio_rows(data) {
        for r in &rows {
            let id = sv(r, "id");
            if !r.is_object() || !keys.is_object() {
                break;
            }
            if truthy(keys.get(id)) {
                if id.is_empty() {
                    break;
                }
                models.push(json!({"id": format!("studio:{id}"), "name": r.get("name").cloned().unwrap_or(json!(id)),
                    "model": r.get("model").cloned().unwrap_or(json!("")), "kind": "studio"}));
            }
        }
    }
    if let Some(cfg) = read_json(&data.join("config.json")) {
        for a in sky_agents(app, &cfg) {
            let id = sv(&a, "id");
            let prov = sv(&a, "provider");
            let cli = a.get("cli").cloned().unwrap_or(json!({}));
            let model = [a.get("model"), cli.get("model")]
                .into_iter()
                .flatten()
                .find(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or_else(|| {
                    cli.get("argv")
                        .and_then(Value::as_array)
                        .and_then(|x| x.first())
                        .cloned()
                        .unwrap_or(json!(""))
                });
            models.push(json!({"id": format!("sky:{id}"), "name": a.get("name").cloned().unwrap_or(json!(id)),
                "kind": prov, "model": model, "transport": sky::transport(prov)}));
        }
        models.extend(vertex_models());
        for (key, n) in cfg.get("nodes").and_then(Value::as_object).into_iter().flatten() {
            if !n.is_object() {
                break;
            }
            if truthy(n.get("enabled")) && truthy(n.get("endpoint")) {
                models.push(json!({"id": format!("node:{key}"), "name": n.get("name").cloned().unwrap_or(json!(key)),
                    "model": n.get("model").cloned().unwrap_or(json!("")), "kind": "node", "endpoint": n["endpoint"]}));
            }
        }
    }
    models
}

/// `{m["id"]: m for m in _all_models()}.get(ref)`: при одинаковых id побеждает последняя.
fn find_model(models: &[Value], model_ref: &str) -> Option<Value> {
    models.iter().rev().find(|m| sv(m, "id") == model_ref).cloned()
}

/// `list_models()`: модели для выбора в интерфейсе — только белый список, в его порядке и с его подписями.
pub fn list_models(app: &App) -> Vec<Value> {
    let all = all_models(app);
    ALLOWED_WAR_MODELS
        .iter()
        .filter_map(|(mid, label)| {
            let mut m = find_model(&all, mid)?;
            m["name"] = json!(label);
            Some(m)
        })
        .collect()
}

/// `uses_cli(model_refs)`: есть ли среди моделей клиент CLI (исполняется на машине хаба — запуск только супер-админом
/// с паролем).
pub fn uses_cli(app: &App, refs: &[String]) -> bool {
    let refs: Vec<&String> = refs.iter().filter(|r| !r.is_empty()).collect();
    if refs.is_empty() {
        return false;
    }
    all_models(app).iter().any(|m| {
        sv(m, "transport") == "cli" && refs.iter().any(|r| r.as_str() == sv(m, "id"))
    })
}

// ---- вызов модели ------------------------------------------------------------------------------------------------

fn thinking(effort: &str) -> (&'static str, i64) {
    match effort {
        "medium" => ("MEDIUM", 2048),
        "high" => ("HIGH", 8192),
        _ => ("LOW", 128),
    }
}

/// POST JSON без правил узлов (как `urllib.request.urlopen`): -> разобранный ответ; код 4xx/5xx — (код, тело).
fn post(
    url: &str,
    body: &Value,
    headers: &[(String, String)],
    timeout: f64,
) -> Result<Result<Value, (u16, Vec<u8>)>, ModelErr> {
    let raw = crate::util::dumps(body).into_bytes();
    let r = crate::outbound::raw(
        "POST",
        url,
        Some(&raw),
        headers,
        Duration::from_secs_f64(timeout.max(1.0)),
        64 << 20,
    )
    .map_err(|e| ModelErr::new("URLError", format!("<urlopen error {e}>")))?;
    if r.status >= 400 {
        return Ok(Err((r.status, r.body)));
    }
    let text = String::from_utf8_lossy(&r.body);
    serde_json::from_str(&crate::util::py_json_compat(&text, false))
        .map(Ok)
        .map_err(|e| ModelErr::new("JSONDecodeError", e.to_string()))
}

/// `_call_vertex`: Gemini на Vertex AI напрямую. Размышление съело лимит (пустой текст, MAX_TOKENS) — один повтор с
/// удвоенным лимитом.
fn call_vertex(
    model: &str,
    system: &str,
    user: &str,
    max_tokens: i64,
    timeout: f64,
    effort: &str,
) -> Result<String, ModelErr> {
    let (base, auth) = sky::vertex::target("", model, "")
        .map_err(|e| ModelErr::new("VertexError", e.msg))?;
    vertex_generate(&base, &auth, model, system, user, max_tokens, timeout, effort)
}

#[allow(clippy::too_many_arguments)]
fn vertex_generate(
    base: &str,
    auth: &[(&'static str, String)],
    model: &str,
    system: &str,
    user: &str,
    max_tokens: i64,
    timeout: f64,
    effort: &str,
) -> Result<String, ModelErr> {
    static OLD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let old = OLD.get_or_init(|| regex::Regex::new(r"^gemini-[12]\.").expect("re"));
    let (level, budget) = thinking(effort);
    let mut limit = max_tokens.max(256);
    // 2.5 Pro думает всегда (бюджет токенов), Gemini 3+ — уровень вместо бюджета
    let think = if old.is_match(model) {
        json!({"thinkingBudget": budget})
    } else {
        json!({"thinkingLevel": level})
    };
    let mut headers: Vec<(String, String)> =
        auth.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    headers.push(("Content-Type".into(), "application/json".into()));
    for attempt in 1..=2 {
        let body = json!({"systemInstruction": {"parts": [{"text": system}]},
            "contents": [{"role": "user", "parts": [{"text": user}]}],
            "generationConfig": {"maxOutputTokens": limit, "temperature": 0.2, "thinkingConfig": think}});
        let d = match post(&format!("{base}:generateContent"), &body, &headers, timeout)? {
            Ok(d) => d,
            Err((code, _)) => {
                return Err(ModelErr::new(
                    "HTTPError",
                    format!("HTTP Error {code}: {}", crate::http::reason(code).0),
                ))
            }
        };
        let cand = d
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
            .cloned()
            .unwrap_or(json!({}));
        let text: String = cand
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|p| !truthy(p.get("thought")))
            .map(|p| sv(p, "text"))
            .collect();
        if !text.is_empty() || sv(&cand, "finishReason") != "MAX_TOKENS" || attempt == 2 {
            return Ok(text);
        }
        limit = (limit * 2).min(32768);
    }
    Ok(String::new())
}

/// `_call_sky`: агент Sky общим кодом Sky Support. Клиент CLI проходит ворота опасного исполнения (kill-switch и
/// событие danger_exec, `sky_support.CLI_GATE`). Пустой ответ, оборванный лимитом, повторяется с запасом токенов.
fn call_sky(
    app: &App,
    agent_id: &str,
    system: &str,
    user: &str,
    max_tokens: i64,
    timeout: f64,
) -> Result<String, ModelErr> {
    let cfg = read_json(&app.data_dir.join("config.json"))
        .ok_or_else(|| ModelErr::new("FileNotFoundError", "config.json"))?;
    let Some(mut a) = sky_agents(app, &cfg)
        .into_iter()
        .find(|x| sv(x, "id") == agent_id)
    else {
        return Err(ModelErr::value(format!(
            "агент Sky {agent_id} выключен или без ключа"
        )));
    };
    a["max_tokens"] = json!(max_tokens.max(64));
    a["timeout_s"] = json!((timeout as i64).max(10));
    a["stream"] = json!(false);
    let prov = sv(&a, "provider").to_string();
    if sky::transport(&prov) == "cli" {
        let ctx = crate::exec::DangerCtx {
            channel: "sky_cli".into(),
            node: "hub".into(),
            action: "sky_cli".into(),
            args: json!({"agent": a.get("id"), "argv": a.pointer("/cli/argv")}),
            ..Default::default()
        };
        if let Some((_, r)) = crate::exec::danger_gate(app, &ctx) {
            let why = ["message", "error"]
                .iter()
                .find_map(|k| r.get(*k).filter(|v| truthy(Some(v))).map(py_str))
                .unwrap_or_else(|| "None".into());
            return Err(ModelErr::new("SkyError", why));
        }
        let work = app.data_dir.join("sky").join("work");
        let _ = std::fs::create_dir_all(&work);
        return Ok(sky::net::call_cli(&a, &work, system, user, None)?.0);
    }
    let key = sky::of(app).keys().api_key(&a);
    let cut = |why: &Option<String>| {
        CUT_REASONS.contains(&why.as_deref().unwrap_or("").to_lowercase().as_str())
    };
    let mut text = String::new();
    for attempt in 1..=3 {
        let reply = match prov.as_str() {
            "anthropic" => sky::net::call_anthropic(&a, &key, system, user, None),
            "gemini" => sky::net::call_gemini(&a, &key, system, user, None, None),
            "vertex" => sky::net::call_vertex(&a, &key, system, user, None),
            _ => sky::net::call_openai(&a, &key, system, user, None),
        };
        let why = match reply {
            Ok(r) => {
                text = r.text;
                r.finish
            }
            Err(e) => {
                if !cut(&e.finish_reason) || attempt == 3 {
                    return Err(e.into());
                }
                text = String::new();
                e.finish_reason
            }
        };
        if !text.trim().is_empty() || !cut(&why) || attempt == 3 {
            return Ok(text);
        }
        let more = a["max_tokens"].as_i64().unwrap_or(64) * 4;
        a["max_tokens"] = json!(more.min(16000));
    }
    Ok(text)
}

/// `_go_session(model)`: постоянный идентификатор сессии OpenCode Go для модели Студии.
fn go_session(model: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"arma3\0");
    h.update(model.as_bytes());
    format!("ses_{}", &hex::encode(h.finalize())[..32])
}

/// Адрес `/v1/chat/completions` узла. Узел с адресом без пути — как в Python (`endpoint + "/v1/chat/completions"`).
/// Адрес, записанный целиком (`…/v1/chat/completions`), Python превращает в `…/v1/chat/v1/chat/completions` (срезает
/// только последний отрезок пути) и получает 404; здесь путь не удваивается.
pub fn node_chat_url(endpoint: &str) -> String {
    let base = endpoint
        .strip_suffix("/chat/completions")
        .unwrap_or(endpoint);
    if base.ends_with("/v1") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

/// `call_model(model_ref, system, user, max_tokens, timeout, effort)`. effort — уровень размышления
/// (low|medium|high); действует у моделей Vertex, остальные берут свою настройку Sky.
pub fn call_model(
    app: &App,
    model_ref: &str,
    system: &str,
    user: &str,
    max_tokens: i64,
    timeout: f64,
    effort: &str,
) -> Result<String, ModelErr> {
    let effort = if matches!(effort, "low" | "medium" | "high") {
        effort
    } else {
        "low"
    };
    let models = all_models(app); // и скрытые: старые партии с прежними моделями работают
    let Some(m) = find_model(&models, model_ref) else {
        return Err(ModelErr::value(format!("unknown model: {model_ref}")));
    };
    let tail = model_ref.split_once(':').map(|x| x.1).unwrap_or("");
    if model_ref.starts_with("vertex:") {
        return call_vertex(tail, system, user, max_tokens, timeout, effort);
    }
    if model_ref.starts_with("sky:") {
        return call_sky(app, tail, system, user, max_tokens, timeout);
    }
    let model = m.get("model").cloned().unwrap_or(json!(""));
    let body = json!({"model": model, "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        "max_tokens": max_tokens, "temperature": 0.2});
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    let url = if sv(&m, "kind") == "node" {
        headers.push(("User-Agent".into(), "Python-urllib/3.12".into()));
        node_chat_url(sv(&m, "endpoint"))
    } else {
        // модель Студии: адрес и ключ из её карточки
        let (rows, keys) = studio_rows(&app.data_dir)
            .ok_or_else(|| ModelErr::new("FileNotFoundError", "studio/models.json"))?;
        let Some(row) = rows.iter().find(|r| sv(r, "id") == tail) else {
            return Err(ModelErr::value("studio model not found"));
        };
        let key = keys.get(sv(row, "id")).map(py_str).unwrap_or_default();
        let mut base = sv(row, "url").trim_end_matches('/').to_string();
        if !base.ends_with("/v1") {
            base += "/v1";
        }
        headers.push(("Authorization".into(), format!("Bearer {key}")));
        headers.push(("User-Agent".into(), "BlackFox-Studio/1.0".into()));
        headers.push(("x-opencode-session".into(), go_session(&py_str(&model))));
        format!("{base}/chat/completions")
    };
    let d = match post(&url, &body, &headers, timeout)? {
        Ok(d) => d,
        Err((code, raw)) => {
            // тело ответа — единственное место, где провайдер пишет причину («модель снята», «нет баланса»)
            let text = String::from_utf8_lossy(&raw);
            let detail = clip(&text.split_whitespace().collect::<Vec<_>>().join(" "), 240);
            let detail = if detail.is_empty() {
                crate::http::reason(code).0.to_string()
            } else {
                detail
            };
            return Err(ModelErr::value(format!(
                "HTTP {code} от {model_ref} ({}): {detail}",
                py_str(&model)
            )));
        }
    };
    Ok(d.pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertex_list_keeps_text_models_newest_first() {
        // tests/test_arma3_models.py::test_vertex_models_listed_from_project
        let names: Vec<String> = [
            "gemini-2.5-pro",
            "gemini-4-carbon",
            "gemini-3.8-flash",
            "gemini-3.8-flash-tts",
            "gemini-embedding-2",
            "gemini-3.1-flash-image",
            "imagen-4",
            "gemini-2.5-flash-preview-04-17",
            "gemini-live-2.5-flash",
        ]
        .iter()
        .map(|n| format!("publishers/google/models/{n}"))
        .collect();
        assert_eq!(
            vertex_pick(&names),
            ["gemini-4-carbon", "gemini-3.8-flash", "gemini-2.5-pro"]
        );
    }

    #[test]
    fn vertex_order_pro_before_flash_before_lite() {
        let names: Vec<String> = ["gemini-3-flash-lite", "gemini-3-flash", "gemini-3-pro", "gemini-omni-5"]
            .iter()
            .map(|n| n.to_string())
            .collect();
        assert_eq!(
            vertex_pick(&names),
            ["gemini-omni-5", "gemini-3-pro", "gemini-3-flash", "gemini-3-flash-lite"]
        );
    }

    #[test]
    fn node_url_is_not_doubled() {
        assert_eq!(
            node_chat_url("http://127.0.0.1:8081"),
            "http://127.0.0.1:8081/v1/chat/completions"
        );
        assert_eq!(
            node_chat_url("http://127.0.0.1:1234/v1/chat/completions"),
            "http://127.0.0.1:1234/v1/chat/completions"
        );
    }

    #[test]
    fn go_session_is_stable() {
        let s = go_session("qwen");
        assert!(s.starts_with("ses_") && s.len() == 36);
        assert_eq!(s, go_session("qwen"));
        assert_ne!(s, go_session("qwen2"));
    }
}
