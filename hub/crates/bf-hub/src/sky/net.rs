//! Транспорты Sky Support (sky_support.py `_post_json`, `call_anthropic/openai/gemini/vertex`, `list_models`,
//! `call_cli`). HTTPS — ureq 3 на rustls без перенаправлений (`_NoRedirect`): ключ API не уходит чужому хосту.
//! Поток SSE не нужен: в чате хаба ответ облака приходит целиком, как в Python без потребителя потока.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{s, SkyError};
use crate::util::truthy;

const UA: &str = "BlackFoxHub/1";

fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        crate::tls_out::agent_config()
            .http_status_as_error(false)
            .max_redirects(0)
            .user_agent(UA)
            .build()
            .new_agent()
    })
}

/// Хост:порт адреса (для текста отказа при перенаправлении).
fn netloc(url: &str) -> String {
    let rest = url.split_once("://").map(|x| x.1).unwrap_or(url);
    rest.split(['/', '?', '#']).next().unwrap_or("").to_string()
}

/// Один запрос: -> (код, тело до limit байт) | текст ошибки. Перенаправления не выполняются.
pub(crate) fn exchange(
    method: &str,
    url: &str,
    body: Option<Vec<u8>>,
    headers: Vec<(String, String)>,
    timeout: Duration,
    limit: u64,
) -> Result<(u16, Vec<u8>, String), String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("адрес API должен начинаться с http:// или https://".into());
    }
    let mut b = ureq::http::Request::builder().method(method).uri(url);
    for (k, v) in &headers {
        b = b.header(k.as_str(), v.as_str());
    }
    let req = b
        .body(body.unwrap_or_default())
        .map_err(|e| e.to_string())?;
    let a = agent();
    let req = a
        .configure_request(req)
        .timeout_global(Some(timeout))
        .build();
    let resp = a.run(req).map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let loc = resp
        .headers()
        .get("location")
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_default();
    let mut out = vec![];
    if !(300..400).contains(&status) {
        resp.into_body()
            .into_reader()
            .take(limit)
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())?;
    }
    Ok((status, out, loc))
}

/// Запрос в отдельном потоке: остановка задачи не ждёт, пока облако допишет ответ.
fn exchange_c(
    method: &'static str,
    url: &str,
    body: Option<Vec<u8>>,
    headers: Vec<(String, String)>,
    timeout: Duration,
    limit: u64,
    cancel: Option<&AtomicBool>,
) -> Result<(u16, Vec<u8>, String), SkyError> {
    let (tx, rx) = std::sync::mpsc::channel();
    let url_owned = url.to_string();
    std::thread::Builder::new()
        .name("sky-request".into())
        .spawn(move || {
            let _ = tx.send(exchange(method, &url_owned, body, headers, timeout, limit));
        })
        .map_err(|e| SkyError::new(e.to_string()))?;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(r) => return r.map_err(|e| SkyError::new(crate::util::clip(&e, 300))),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err(SkyError::new("задача остановлена"));
                }
            }
            Err(_) => return Err(SkyError::new("сбой потока запроса")),
        }
    }
}

fn parse_json(raw: &[u8]) -> Result<Value, SkyError> {
    let text = String::from_utf8_lossy(raw);
    serde_json::from_str(&crate::util::py_json_compat(&text, false))
        .map_err(|e| SkyError::new(crate::util::clip(&e.to_string(), 300)))
}

/// `_post_json` / `_request`: POST JSON, ответ JSON. Код 3xx — отказ без перехода, 4xx/5xx — «HTTP N: тело».
pub fn post_json(
    url: &str,
    body: &Value,
    headers: &[(&str, String)],
    timeout_s: f64,
    cancel: Option<&AtomicBool>,
) -> Result<Value, SkyError> {
    let mut hs = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept-Encoding".to_string(), "identity".to_string()),
    ];
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("accept"))
    {
        hs.push(("Accept".into(), "application/json".into()));
    }
    for (k, v) in headers {
        hs.push((k.to_string(), v.clone()));
    }
    let raw = serde_json::to_vec(body).unwrap_or_default();
    let (status, out, loc) = exchange_c(
        "POST",
        url,
        Some(raw),
        hs,
        Duration::from_secs_f64(timeout_s.max(1.0)),
        64 << 20,
        cancel,
    )?;
    if (300..400).contains(&status) {
        let target = netloc(&loc);
        return Err(SkyError::new(format!(
            "HTTP {status}: перенаправление на {} не выполняется",
            if target.is_empty() { loc } else { target }
        )));
    }
    if status >= 400 {
        let detail: String = String::from_utf8_lossy(&out).chars().take(500).collect();
        return Err(SkyError::new(format!(
            "HTTP {status}: {}",
            if detail.is_empty() {
                crate::http::reason(status).0.to_string()
            } else {
                detail
            }
        )));
    }
    parse_json(&out)
}

fn i64v(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64),
        Some(Value::String(x)) => x.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Ответ API: текст, токены, модель, причина остановки, токены из кэша.
pub struct Reply {
    pub text: String,
    pub tin: i64,
    pub tout: i64,
    pub model: String,
    pub finish: Option<String>,
    pub cached: i64,
}

fn finish_of(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(|x| x.chars().take(40).collect())
}

const CACHE_MIN_CHARS: usize = 3000;

/// Реплики запроса (`_turns`): список [{"role","content"}] из Студии, иначе одна реплика пользователя.
fn turns(a: &Value, user: &str) -> Vec<(String, String)> {
    match a.get("_turns").and_then(Value::as_array) {
        Some(list) if !list.is_empty() => list
            .iter()
            .map(|m| {
                let role = if s(m, "role") == "assistant" {
                    "assistant"
                } else {
                    "user"
                };
                (role.to_string(), s(m, "content").to_string())
            })
            .collect(),
        _ => vec![("user".into(), user.to_string())],
    }
}

pub fn call_anthropic(
    a: &Value,
    key: &str,
    system: &str,
    user: &str,
    cancel: Option<&AtomicBool>,
) -> Result<Reply, SkyError> {
    let system_field = if system.chars().count() >= CACHE_MIN_CHARS {
        json!([{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}])
    } else {
        json!(system)
    };
    let mut body = json!({"model": a["model"], "max_tokens": a["max_tokens"], "system": system_field,
        "messages": turns(a, user).iter().map(|(r, c)| json!({"role": r, "content": c})).collect::<Vec<_>>()});
    if truthy(a.get("effort")) {
        body["output_config"] = json!({"effort": a["effort"]});
    }
    let mut headers = vec![
        ("x-api-key", key.to_string()),
        ("anthropic-version", "2023-06-01".to_string()),
    ];
    if truthy(a.get("fallbacks")) {
        body["fallbacks"] = json!("default");
        headers.push(("anthropic-beta", "server-side-fallback-2026-07-01".into()));
    }
    let d = post_json(
        &format!("{}/v1/messages", s(a, "base_url")),
        &body,
        &headers,
        timeout(a),
        cancel,
    )?;
    let u = d.get("usage").cloned().unwrap_or(json!({}));
    let tin = i64v(u.get("input_tokens"))
        + i64v(u.get("cache_read_input_tokens"))
        + i64v(u.get("cache_creation_input_tokens"));
    let tout = i64v(u.get("output_tokens"));
    if s(&d, "stop_reason") == "refusal" {
        let cat = d
            .pointer("/stop_details/category")
            .filter(|v| truthy(Some(v)));
        let mut e = SkyError::new(format!(
            "модель отказалась отвечать{}",
            cat.map(|c| format!(" ({})", crate::util::py_str(c)))
                .unwrap_or_default()
        ));
        e.usage = Some((tin, tout));
        return Err(e);
    }
    let text: String = d
        .get("content")
        .and_then(Value::as_array)
        .map(|bs| {
            bs.iter()
                .filter(|b| s(b, "type") == "text")
                .map(|b| s(b, "text"))
                .collect()
        })
        .unwrap_or_default();
    let model = match d.get("model") {
        Some(m) if truthy(Some(m)) => crate::util::py_str(m),
        _ if truthy(a.get("_require_reported_model")) => String::new(),
        _ => s(a, "model").to_string(),
    };
    Ok(Reply {
        text,
        tin,
        tout,
        model,
        finish: finish_of(d.get("stop_reason")),
        cached: 0,
    })
}

fn timeout(a: &Value) -> f64 {
    a.get("timeout_s").and_then(Value::as_f64).unwrap_or(300.0)
}

pub fn is_mistral(a: &Value) -> bool {
    s(a, "base_url").contains("api.mistral.ai")
}

fn openai_effort(e: &str) -> Option<&'static str> {
    match e {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" | "xhigh" | "max" => Some("high"),
        _ => None,
    }
}

pub fn call_openai(
    a: &Value,
    key: &str,
    system: &str,
    user: &str,
    cancel: Option<&AtomicBool>,
) -> Result<Reply, SkyError> {
    let provider = s(a, "provider");
    let mut msgs = vec![json!({"role": "system", "content": system})];
    msgs.extend(
        turns(a, user)
            .iter()
            .map(|(r, c)| json!({"role": r, "content": c})),
    );
    let mut body = json!({"model": a["model"], "messages": msgs});
    body[if provider == "openai" {
        "max_completion_tokens"
    } else {
        "max_tokens"
    }] = a["max_tokens"].clone();
    if provider == "openai" {
        if let Some(e) = openai_effort(s(a, "effort")) {
            body["reasoning_effort"] = json!(e);
        }
    } else if is_mistral(a) {
        body["reasoning_effort"] = json!(openai_effort(s(a, "effort")).unwrap_or("low"));
    }
    let headers: Vec<(&str, String)> = if key.is_empty() {
        vec![]
    } else {
        vec![("Authorization", format!("Bearer {key}"))]
    };
    let url = format!("{}/chat/completions", s(a, "base_url"));
    let d = match post_json(&url, &body, &headers, timeout(a), cancel) {
        Ok(d) => d,
        Err(e) if e.msg.contains("reasoning_effort") && body.get("reasoning_effort").is_some() => {
            // совместимый сервер, который не знает reasoning_effort: один повтор без него
            body.as_object_mut()
                .map(|o| o.shift_remove("reasoning_effort"));
            post_json(&url, &body, &headers, timeout(a), cancel)?
        }
        Err(e) => return Err(e),
    };
    let choice = d.pointer("/choices/0").cloned().unwrap_or(json!({}));
    let content = match choice.pointer("/message/content") {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Array(bs)) => bs
            .iter()
            .filter(|b| {
                b.is_object() && matches!(b.get("type"), None | Some(Value::Null))
                    || s(b, "type") == "text"
            })
            .map(|b| crate::util::str_or_empty(b.get("text")))
            .collect(),
        _ => String::new(),
    };
    let u = d.get("usage").cloned().unwrap_or(json!({}));
    let tin = i64v(u.get("prompt_tokens"));
    let hit = match u.get("prompt_cache_hit_tokens") {
        Some(v) if !v.is_null() => i64v(Some(v)),
        _ => i64v(u.pointer("/prompt_tokens_details/cached_tokens")),
    };
    let model = match d.get("model") {
        Some(m) if truthy(Some(m)) => crate::util::py_str(m),
        _ if truthy(a.get("_require_reported_model")) => String::new(),
        _ => s(a, "model").to_string(),
    };
    Ok(Reply {
        text: content,
        tin,
        tout: i64v(u.get("completion_tokens")),
        model,
        finish: finish_of(choice.get("finish_reason")),
        cached: tin.min(hit.max(0)),
    })
}

/// `urllib.parse.quote(s, safe)`.
pub fn quote(text: &str, safe: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || "_.-~".contains(c) || safe.contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn gemini_thinking(model: &str, effort: &str) -> Value {
    if model.starts_with("gemini-2") {
        let budget = match effort {
            "low" => 512,
            "medium" => 2048,
            "high" => 8192,
            "xhigh" => 24576,
            _ => -1,
        };
        return json!({"thinkingBudget": budget});
    }
    let top = if model.contains("hydrogen") {
        "xhigh"
    } else {
        "high"
    };
    let level = match effort {
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        _ => top,
    };
    json!({"thinkingLevel": level})
}

pub fn call_gemini(
    a: &Value,
    key: &str,
    system: &str,
    user: &str,
    cancel: Option<&AtomicBool>,
    target: Option<super::vertex::Target>,
) -> Result<Reply, SkyError> {
    let mut body = json!({"systemInstruction": {"parts": [{"text": system}]}, "contents": turns(a, user).iter().map(|(r, c)| json!({"role": if r == "assistant" { "model" } else { "user" }, "parts": [{"text": c}]})).collect::<Vec<_>>(),
        "generationConfig": {"maxOutputTokens": a["max_tokens"]}});
    let effort = s(a, "effort");
    if matches!(effort, "low" | "medium" | "high" | "xhigh" | "max") {
        body["generationConfig"]["thinkingConfig"] = gemini_thinking(s(a, "model"), effort);
    }
    let (base, auth) = target.unwrap_or_else(|| {
        (
            format!("{}/models/{}", s(a, "base_url"), quote(s(a, "model"), "/")),
            vec![("x-goog-api-key", key.to_string())],
        )
    });
    let d = post_json(
        &format!("{base}:generateContent"),
        &body,
        &auth,
        timeout(a),
        cancel,
    )?;
    let cand = d.pointer("/candidates/0").cloned().unwrap_or(json!({}));
    let text: String = cand
        .pointer("/content/parts")
        .and_then(Value::as_array)
        .map(|ps| {
            ps.iter()
                .filter(|p| !truthy(p.get("thought")))
                .map(|p| s(p, "text"))
                .collect()
        })
        .unwrap_or_default();
    let u = d.get("usageMetadata").cloned().unwrap_or(json!({}));
    let tin = i64v(u.get("promptTokenCount"));
    let tout = i64v(u.get("candidatesTokenCount")) + i64v(u.get("thoughtsTokenCount"));
    let reason = finish_of(cand.get("finishReason"));
    if text.is_empty() && reason.as_deref().is_some_and(|r| r != "STOP") {
        let r = reason.clone().unwrap_or_default();
        let mut e = SkyError::new(format!("пустой ответ: {r}"));
        e.usage = Some((tin, tout));
        e.finish_reason = reason;
        return Err(e);
    }
    Ok(Reply {
        text,
        tin,
        tout,
        model: if truthy(a.get("_require_reported_model")) {
            s(&d, "modelVersion").to_string()
        } else {
            s(a, "model").to_string()
        },
        finish: reason,
        cached: tin.min(i64v(u.get("cachedContentTokenCount"))),
    })
}

/// Gemini на Vertex AI: тот же формат запроса, что у Gemini API, другой адрес и вход (sky/vertex.rs).
pub fn call_vertex(
    a: &Value,
    key: &str,
    system: &str,
    user: &str,
    cancel: Option<&AtomicBool>,
) -> Result<Reply, SkyError> {
    let target = super::vertex::target(s(a, "base_url"), s(a, "model"), key)?;
    call_gemini(a, key, system, user, cancel, Some(target))
}

fn models_skip(id: &str) -> bool {
    let low = id.to_lowercase();
    [
        "embed",
        "tts",
        "whisper",
        "audio",
        "image",
        "imagen",
        "veo",
        "moderation",
        "rerank",
        "transcri",
        "realtime",
        "dall-e",
        "aqa",
    ]
    .iter()
    .any(|w| low.contains(w))
}

/// `list_models`: имена моделей, которые провайдер отдаёт этому ключу.
pub fn list_models(a: &Value, key: &str) -> Result<Vec<String>, SkyError> {
    let base = s(a, "base_url").trim_end_matches('/').to_string();
    if base.is_empty() {
        return Err(SkyError::new("не задан адрес API"));
    }
    let prov = s(a, "provider");
    let (url, headers): (String, Vec<(String, String)>) = match prov {
        "anthropic" => (
            format!("{base}/v1/models?limit=1000"),
            vec![
                ("x-api-key".into(), key.into()),
                ("anthropic-version".into(), "2023-06-01".into()),
            ],
        ),
        "gemini" => (
            format!("{base}/models?pageSize=1000"),
            vec![("x-goog-api-key".into(), key.into())],
        ),
        "vertex" => {
            return Err(SkyError::new(
                "у Vertex AI список моделей здесь не запрашивается",
            ))
        }
        _ => (
            format!("{base}/models"),
            if key.is_empty() {
                vec![]
            } else {
                vec![("Authorization".into(), format!("Bearer {key}"))]
            },
        ),
    };
    let (status, raw, loc) = exchange("GET", &url, None, headers, Duration::from_secs(15), 4 << 20)
        .map_err(|e| SkyError::new(crate::util::clip(&e, 200)))?;
    if (300..400).contains(&status) {
        return Err(SkyError::new(format!(
            "HTTP {status}: перенаправление на {} не выполняется",
            netloc(&loc)
        )));
    }
    if status >= 400 {
        let detail: String = String::from_utf8_lossy(&raw).chars().take(200).collect();
        return Err(SkyError::new(format!(
            "HTTP {status}: {}",
            if detail.is_empty() {
                crate::http::reason(status).0.to_string()
            } else {
                detail
            }
        )));
    }
    let d = parse_json(&raw).map_err(|e| SkyError::new(crate::util::clip(&e.msg, 200)))?;
    let ids: Vec<String> = if prov == "gemini" {
        d.get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|m| {
                m.is_object()
                    && m.get("supportedGenerationMethods")
                        .and_then(Value::as_array)
                        .is_none_or(|x| x.is_empty() || x.contains(&json!("generateContent")))
            })
            .map(|m| {
                let n = crate::util::str_or_empty(m.get("name"));
                n.split_once('/').map(|x| x.1.to_string()).unwrap_or(n)
            })
            .collect()
    } else {
        let rows = if d.is_object() {
            d.get("data").cloned().unwrap_or(Value::Null)
        } else {
            d
        };
        rows.as_array()
            .into_iter()
            .flatten()
            .filter(|m| m.is_object())
            .map(|m| crate::util::str_or_empty(m.get("id")))
            .collect()
    };
    let mut ids: Vec<String> = ids
        .into_iter()
        .filter(|i| !i.is_empty() && i.chars().count() <= 160 && !models_skip(i))
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

// ---- клиент CLI на машине хаба ---------------------------------------------------------------------------------------

/// `resolve_cli`: `shutil.which` + ~/.local/bin для Mistral Vibe и нативной установки Claude Code.
pub fn resolve_cli(name: &str) -> Option<String> {
    let p = std::path::Path::new(name);
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or(".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .map(|x| x.to_lowercase())
            .collect()
    } else {
        vec![]
    };
    let runnable = |c: &std::path::Path| -> bool {
        if !c.is_file() {
            return false;
        }
        #[cfg(unix)]
        let ok = {
            use std::os::unix::fs::PermissionsExt;
            c.metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        };
        #[cfg(not(unix))]
        let ok = true;
        ok
    };
    let try_one = |c: std::path::PathBuf| -> Option<String> {
        if cfg!(windows) {
            let has_ext = c.extension().is_some_and(|e| {
                exts.contains(&format!(".{}", e.to_string_lossy().to_lowercase()))
            });
            if has_ext && runnable(&c) {
                return Some(c.to_string_lossy().into_owned());
            }
            for e in &exts {
                let x = std::path::PathBuf::from(format!("{}{e}", c.to_string_lossy()));
                if runnable(&x) {
                    return Some(x.to_string_lossy().into_owned());
                }
            }
            None
        } else {
            runnable(&c).then(|| c.to_string_lossy().into_owned())
        }
    };
    if p.components().count() > 1 || name.contains('/') || name.contains('\\') {
        return try_one(p.to_path_buf());
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if let Some(x) = try_one(dir.join(name)) {
                return Some(x);
            }
        }
    }
    // Mistral Vibe и нативный Claude Code ставятся в ~/.local/bin, которого у хаба в PATH может не быть
    let stem = match name {
        "vibe" | "vibe.exe" => "vibe",
        "claude" | "claude.exe" => "claude",
        _ => return None,
    };
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    let native = std::path::PathBuf::from(home)
        .join(".local")
        .join("bin")
        .join(if cfg!(windows) {
            format!("{stem}.exe")
        } else {
            stem.to_string()
        });
    native
        .is_file()
        .then(|| native.to_string_lossy().into_owned())
}

/// `studio_core.kill_tree(proc)`: процесс клиента вместе с потомками — без taskkill/kill (`procs::kill_tree`:
/// Job Object на Windows, группа процессов на Unix — клиент запущен лидером своей группы).
fn kill_tree(pid: u32) {
    crate::procs::kill_tree(pid);
}

/// `call_cli`: задача уходит в stdin клиента, ответ — его stdout. -> (текст, модель).
pub fn call_cli(
    a: &Value,
    workdir: &std::path::Path,
    system: &str,
    user: &str,
    cancel: Option<&AtomicBool>,
) -> Result<(String, String), SkyError> {
    use std::process::{Command, Stdio};
    let cli = a.get("cli").cloned().unwrap_or(json!({}));
    let mut argv: Vec<String> = cli
        .get("argv")
        .and_then(Value::as_array)
        .map(|x| x.iter().map(crate::util::py_str).collect())
        .unwrap_or_default();
    if argv.is_empty() {
        return Err(SkyError::new("пустая команда клиента CLI"));
    }
    let exe = resolve_cli(&argv[0])
        .ok_or_else(|| SkyError::new(format!("команда «{}» не найдена на машине хаба", argv[0])))?;
    let cwd = match s(&cli, "cwd") {
        "" => workdir.to_string_lossy().into_owned(),
        c => c.to_string(),
    };
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(SkyError::new(format!("рабочая папка не существует: {cwd}")));
    }
    let prompt = format!("{system}\n\n---\n\n{user}\n");
    let kind = std::path::Path::new(&argv[0])
        .file_stem()
        .map(|x| x.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let model = s(&cli, "model").to_string();
    if !model.is_empty() {
        if !matches!(kind.as_str(), "claude" | "codex" | "gemini") {
            return Err(SkyError::new(
                "отдельная модель CLI поддерживается только для Claude, Codex и Gemini",
            ));
        }
        let mut clean = vec![argv[0].clone()];
        let mut skip = false;
        for arg in &argv[1..] {
            if skip {
                skip = false;
            } else if arg == "--model" || arg == "-m" {
                skip = true;
            } else if !(arg.starts_with("--model=") || arg.starts_with("-m=")) {
                clean.push(arg.clone());
            }
        }
        argv = clean;
        let at = if argv.last().map(String::as_str) == Some("-") {
            argv.len() - 1
        } else {
            argv.len()
        };
        argv.splice(at..at, ["--model".to_string(), model.clone()]);
    }
    let effort = s(&cli, "effort");
    if !effort.is_empty() {
        let at = if argv.last().map(String::as_str) == Some("-") {
            argv.len() - 1
        } else {
            argv.len()
        };
        if kind == "codex" {
            argv.splice(
                at..at,
                [
                    "-c".to_string(),
                    format!("model_reasoning_effort=\"{effort}\""),
                ],
            );
        } else if kind == "claude" {
            argv.splice(at..at, ["--effort".to_string(), effort.to_string()]);
        }
    }
    let mut cmd = Command::new(&exe);
    cmd.args(&argv[1..])
        .current_dir(&cwd)
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| SkyError::new(e.to_string()))?;
    let pid = child.id();
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(prompt.as_bytes());
        });
    }
    let reader = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = vec![];
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out_h = reader(child.stdout.take().map(|x| Box::new(x) as _));
    let err_h = reader(child.stderr.take().map(|x| Box::new(x) as _));
    let deadline = Instant::now()
        + Duration::from_secs(a.get("timeout_s").and_then(Value::as_u64).unwrap_or(300));
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                let stop = cancel.is_some_and(|c| c.load(Ordering::Relaxed));
                if stop || Instant::now() > deadline {
                    kill_tree(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(SkyError::new(if stop {
                        "задача остановлена"
                    } else {
                        "превышено время ответа клиента"
                    }));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(SkyError::new(e.to_string())),
        }
    };
    kill_tree(pid); // снимает и процессы, которые клиент оставил после себя
    let out = String::from_utf8_lossy(&out_h.join().unwrap_or_default())
        .trim()
        .to_string();
    let err = String::from_utf8_lossy(&err_h.join().unwrap_or_default())
        .trim()
        .to_string();
    if !status.success() {
        let src = if err.is_empty() { &out } else { &err };
        let chars: Vec<char> = src.chars().collect();
        let mut detail: String = chars[chars.len().saturating_sub(400)..].iter().collect();
        if kind == "codex" && src.contains("not supported") && src.contains("model") {
            detail += "\nМодель недоступна этому CLI/аккаунту. В карточке Sky задайте модель CLI из актуального каталога codex debug models; пустое поле использует ~/.codex/config.toml.";
        }
        return Err(SkyError::new(format!(
            "код выхода {}: {detail}",
            status.code().unwrap_or(-1)
        )));
    }
    if out.is_empty() {
        return Err(SkyError::new("клиент вернул пустой ответ"));
    }
    Ok((
        out,
        if model.is_empty() {
            argv[0].clone()
        } else {
            model
        },
    ))
}
