//! Запрос к модели узла (hub_parts/10_llm.py `_query_llm`): OpenAI-совместимый /v1/chat/completions, поток SSE.
//!
//! Перенесено: поток и ответ целиком, usage, повтор без stream_options, правило языка, <think>. Память хаба
//! (BFCTL), Легион, управляемые инструменты и учёт использования — следующие части этапа D.

use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::app::App;
use crate::outbound;
use crate::util::truthy;

/// `detect_language`.
pub fn detect_language(t: &str) -> (&'static str, &'static str) {
    let cyr = t
        .chars()
        .filter(|c| matches!(c, 'А'..='я' | 'Ё' | 'ё'))
        .count();
    let lat = t.chars().filter(|c| c.is_ascii_alphabetic()).count();
    if cyr > 0 && t.chars().any(|c| "ІіЇїЄєҐґ".contains(c)) {
        return ("uk", "украинский");
    }
    if cyr > lat {
        return ("ru", "русский");
    }
    let any = |lo: char, hi: char| t.chars().any(|c| (lo..=hi).contains(&c));
    if any('\u{4e00}', '\u{9fff}') {
        return ("zh", "китайский");
    }
    if any('\u{3040}', '\u{30ff}') {
        return ("ja", "японский");
    }
    if any('\u{ac00}', '\u{d7af}') {
        return ("ko", "корейский");
    }
    if any('\u{0600}', '\u{06ff}') {
        return ("ar", "арабский");
    }
    if lat > 0 {
        return ("en", "English (or another Latin-script language)");
    }
    ("", "")
}

pub fn language_rule(prompt: &str) -> String {
    let (code, name) = detect_language(prompt);
    if code == "ru" || code == "uk" {
        return format!("ПРАВИЛО ЯЗЫКА: отвечай строго на языке сообщения пользователя — {name}. Не переключайся на английский или другой язык ни в тексте, ни в заголовках, даже если код, термины или предыдущие сообщения на другом языке. Код и имена оставляй как есть.");
    }
    if !code.is_empty() {
        return format!("LANGUAGE RULE: always answer in the same language as the user's message (detected: {name}). Never switch to another language in prose or headings, even if the context contains other languages. Keep code and identifiers as they are.");
    }
    "LANGUAGE RULE: answer in the same language as the user's message.".into()
}

fn find_ci(hay: &str, needle: &str, from: usize) -> Option<usize> {
    hay.get(from..)?
        .to_ascii_lowercase()
        .find(needle)
        .map(|i| i + from)
}

/// `strip_think`: <think>…</think> в начале ответа — рассуждения. -> (текст, рассуждения).
pub fn strip_think(text: &str) -> (String, String) {
    if text.is_empty() {
        return (String::new(), String::new());
    }
    if let Some(o) = find_ci(text, "<think>", 0) {
        if text[..o].trim().is_empty() {
            let after = o + "<think>".len();
            return match find_ci(text, "</think>", after) {
                Some(c) => (
                    format!(
                        "{}{}",
                        &text[..o],
                        text[c + "</think>".len()..].trim_start()
                    )
                    .trim()
                    .to_string(),
                    text[after..c].trim().to_string(),
                ),
                None => (String::new(), text[after..].trim().to_string()),
            };
        }
    }
    (text.trim().to_string(), String::new())
}

fn answer(raw_content: &str, raw_reasoning: &str) -> (String, String) {
    let raw_content = crate::util::heal_surrogates(raw_content);
    let raw_reasoning = crate::util::heal_surrogates(raw_reasoning);
    let (raw_content, raw_reasoning) = (raw_content.as_ref(), raw_reasoning.as_ref());
    let (content, inner) = strip_think(raw_content);
    let r = if inner.is_empty() {
        raw_reasoning.to_string()
    } else {
        format!("{raw_reasoning}\n{inner}")
    };
    (content, r.trim().to_string())
}

fn f64_of(v: Option<&Value>, d: f64) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(d),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(d),
        _ => d,
    }
}

fn i64_of(v: Option<&Value>, d: i64) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(d),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(d),
        _ => d,
    }
}

/// `query_llm`: ответ модели узла. on_progress — (ответ, рассуждения) по ходу потока.
/// Ход потока: (ответ, рассуждения).
pub type Progress<'a> = Option<&'a mut dyn FnMut(&str, &str)>;

pub fn query(
    app: &App,
    key: &str,
    messages: &[Value],
    opts: &Value,
    on_progress: Progress<'_>,
) -> Value {
    query_c(app, key, messages, opts, on_progress, None)
}

/// `query_llm` целиком: привязка памяти BFCTL и барьер истории, описание среды в системном сообщении, пакет
/// памяти (memory_api::prepare_llm), затем запрос узлу; куски потока старой эпохи отбрасываются, итог исполнения —
/// в `res.execution` (finish_llm).
pub fn query_c(
    app: &App,
    key: &str,
    messages: &[Value],
    opts: &Value,
    mut on_progress: Progress<'_>,
    cancel: Option<&AtomicBool>,
) -> Value {
    let mut msgs = messages.to_vec();
    let mut o = opts.clone();
    let (model, endpoint) = app
        .cfg()
        .nodes
        .get(key)
        .map(|n| {
            let g = |k: &str| n.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            (g("model"), g("endpoint"))
        })
        .unwrap_or_default();
    if let Some((limit, at)) = crate::resources::context_limit(key, &model, &endpoint) {
        o["_context_limit"] = json!(limit);
        o["_context_limit_at"] = json!(at);
    }
    let gate = match crate::memory_api::prepare_llm(app, key, &mut msgs, &mut o) {
        Ok(g) => g,
        Err(res) => return finished(app, key, &model, &msgs, &o, res),
    };
    let fence = gate
        .as_ref()
        .and_then(|g| g.ex.as_ref().map(|e| e.cancel.clone()));
    let res = match (&gate, &fence) {
        (Some(g), Some(f)) => {
            let mut prog = |c: &str, r: &str| {
                if g.admit(c, r) {
                    if let Some(p) = on_progress.as_mut() {
                        p(c, r);
                    }
                }
            };
            query_raw(app, key, &msgs, &o, Some(&mut prog), cancel, Some(f))
        }
        _ => query_raw(app, key, &msgs, &o, on_progress, cancel, None),
    };
    let res = crate::memory_api::finish_llm(gate, res);
    finished(app, key, &model, &msgs, &o, res)
}

/// Конец `query_llm`: ресурсы запроса и `_usage_local` — лента запросов и счётчик моделей на каждом пути через
/// query_llm (accounting::local_call).
fn finished(app: &App, key: &str, model: &str, msgs: &[Value], o: &Value, res: Value) -> Value {
    let res = with_resources(key, model, msgs, o, res);
    crate::accounting::local_call(app, key, msgs, o, &res);
    res
}

/// `_query_llm` напрямую (консоль моделей, перевод узлом): без описания среды, памяти и учёта.
pub fn query_unmetered(app: &App, key: &str, messages: &[Value], opts: &Value) -> Value {
    query_raw(app, key, messages, opts, None, None, None)
}

/// Наблюдение ресурсов запроса в `res.resources` (манифест контекста BFCTL сохраняется) и в журнал владельца.
fn with_resources(key: &str, model: &str, msgs: &[Value], o: &Value, mut res: Value) -> Value {
    if !res.is_object() {
        return res;
    }
    let m = match res.get("model").and_then(Value::as_str) {
        Some(x) if !x.is_empty() => x.to_string(),
        _ => model.to_string(),
    };
    let mut r = crate::resources::request_resources(key, &m, msgs, o, &res);
    if res.get("context_manifest").is_some_and(|v| truthy(Some(v))) {
        r["manifest"] = res["context_manifest"].clone();
        r["execution"] = res.get("execution").cloned().unwrap_or(Value::Null);
    }
    crate::resources::add(
        o.get("_memory_owner").and_then(Value::as_str).unwrap_or(""),
        &r,
    );
    res["resources"] = r;
    res
}

/// `_query_llm_cancellable`: сам запрос узлу. `fence` — ограждение исполнения BFCTL (как второй флаг остановки).
fn query_raw(
    app: &App,
    key: &str,
    messages: &[Value],
    opts: &Value,
    mut on_progress: Progress<'_>,
    cancel: Option<&AtomicBool>,
    fence: Option<&AtomicBool>,
) -> Value {
    let cfg = match app.cfg().nodes.get(key) {
        Some(c) => c.clone(),
        None => return json!({"error": format!("Unknown node: {key}"), "node_key": key}),
    };
    let name = cfg.get("name").cloned().unwrap_or(json!(key));
    if !cfg.get("enabled").is_none_or(|v| truthy(Some(v))) {
        return json!({"error": format!("Узел {} отключён", name.as_str().unwrap_or(key)), "node_key": key, "node_name": name});
    }
    let primary_endpoint = cfg
        .get("endpoint")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // консоль вкладки «Модели»: явный адрес движка загрузчика и явная модель без смены активной
    let endpoint = opts
        .get("_console_endpoint")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| primary_endpoint.clone());
    let is_primary = endpoint == primary_endpoint;
    // Легион: адрес и модель закреплены при выборе карточки; смена до отправки — отказ без запроса
    let legion = opts.get("_legion_endpoint").is_some();
    if legion && opts.get("_legion_endpoint").and_then(Value::as_str) != Some(endpoint.as_str()) {
        return json!({"error": "Адрес узла изменился до отправки"});
    }
    let configured_model = cfg
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string();
    let instance = opts
        .get("_legion_instance")
        .and_then(Value::as_str)
        .filter(|s| legion && !s.is_empty());
    if legion
        && instance.is_none()
        && opts.get("_legion_model").and_then(Value::as_str) != Some(configured_model.as_str())
    {
        return json!({"error": "Модель узла изменилась до отправки"});
    }
    let model = opts
        .get("_console_model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(instance)
        .unwrap_or(configured_model.as_str())
        .to_string();
    let live = opts.get("_live").and_then(Value::as_u64);
    let managed_ops: Vec<String> = opts
        .get("_managed_ops")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if !managed_ops.is_empty() && opts.get("_managed_route") != Some(&json!([endpoint, model])) {
        return json!({"error": "Адрес или модель узла изменились. Данные не отправлены."});
    }
    let stream = opts.get("stream").is_none_or(|v| truthy(Some(v)));
    let timeout = {
        let t = i64_of(cfg.get("timeout_s"), 0);
        let t = if t > 0 {
            t
        } else {
            i64_of(opts.get("timeout_s"), 180).max(1)
        };
        if truthy(opts.get("_request_timeout_s")) {
            t.min(i64_of(opts.get("_request_timeout_s"), t).max(1))
        } else {
            t
        }
    };
    let mut payload = json!({"model": model, "messages": messages, "temperature": f64_of(opts.get("temperature"), 0.3),
        "max_tokens": i64_of(opts.get("max_tokens"), 2048), "stream": stream});
    if !managed_ops.is_empty() && !stream {
        payload["tools"] = crate::studio::managed::native_tools(&managed_ops);
    }
    if legion && truthy(opts.get("_legion_result_schema")) {
        payload["response_format"] = json!({"type": "json_schema", "json_schema": {
            "name": "legion_result", "strict": true, "schema": opts["_legion_result_schema"]}});
    }
    if stream && opts.get("_include_usage").is_none_or(|v| truthy(Some(v))) {
        payload["stream_options"] = json!({"include_usage": true});
    }
    if !matches!(opts.get("top_p"), None | Some(Value::Null))
        && opts.get("top_p") != Some(&json!(""))
    {
        payload["top_p"] = json!(f64_of(opts.get("top_p"), 1.0));
    }
    if let Some(Value::Object(sm)) = opts.get("_sampling") {
        for (k, v) in sm {
            payload[k.as_str()] = v.clone();
        }
    }
    if live.is_some() && stream {
        payload["return_progress"] = json!(true);
        payload["timings_per_token"] = json!(true);
    }
    let re_eff = opts
        .get("reasoning_effort")
        .cloned()
        .unwrap_or(json!("none"));
    if truthy(Some(&re_eff)) && re_eff != json!("off") {
        payload["reasoning_effort"] = re_eff;
    }
    let mut meta = Map::new();
    for (k, v) in [
        ("model", json!(model)),
        ("node_key", json!(key)),
        ("node_name", name.clone()),
        ("node_tag", cfg.get("tag").cloned().unwrap_or(json!(""))),
        ("node_role", cfg.get("role").cloned().unwrap_or(json!(""))),
        (
            "node_color",
            cfg.get("color").cloned().unwrap_or(json!("#64748b")),
        ),
        (
            "node_avatar",
            cfg.get("avatar").cloned().unwrap_or(json!("💻")),
        ),
        (
            "node_hardware",
            cfg.get("hardware").cloned().unwrap_or(json!("")),
        ),
    ] {
        meta.insert(k.into(), v);
    }
    if legion {
        let current = app.cfg().nodes.get(key).cloned().unwrap_or(json!({}));
        if !current.get("enabled").is_none_or(|v| truthy(Some(v)))
            || current.get("endpoint").and_then(Value::as_str) != Some(endpoint.as_str())
        {
            return json!({"error": "Адрес узла изменился или узел отключён до отправки"});
        }
        let now_model = current
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");
        if instance.is_none() && now_model != model {
            return json!({"error": "Модель узла изменилась до отправки"});
        }
    }
    let t0 = Instant::now();
    let ms = |t: Instant| std::cmp::max(1, t.elapsed().as_millis() as i64);
    let cancelled = || {
        cancel.is_some_and(|c| c.load(Ordering::Relaxed))
            || fence.is_some_and(|c| c.load(Ordering::Relaxed))
    };
    let (mut raw_content, mut raw_reasoning) = (String::new(), String::new());
    let mut first_token_ms: Option<i64> = None;
    let (mut tokens, mut reported) = (0i64, false);
    let mut prompt_tokens = Value::Null;
    let mut cached_prompt = Value::Null;
    let mut runtime_timings = Value::Null;
    let mut finish = Value::Null;
    let mut done = false;
    let gui_step = truthy(opts.get("_gui_step"));
    let mut protocol_error = false;
    let mut last_push = Instant::now() - Duration::from_secs(1);

    let result: Result<(), (String, bool)> = (|| {
        if !legion {
            if let Some(e) = outbound::tcp_reachable_node(app, &endpoint, 3.0) {
                return Err((format!("узел недоступен: {e}"), true));
            }
        }
        let headers = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            (
                "Accept".to_string(),
                if stream {
                    "text/event-stream"
                } else {
                    "application/json"
                }
                .to_string(),
            ),
        ];
        let mut resp = None;
        for _ in 0..2 {
            let body = serde_json::to_vec(&payload).unwrap_or_default();
            let o = if legion {
                outbound::legion_open(
                    app,
                    &endpoint,
                    &body,
                    headers.clone(),
                    Duration::from_secs(timeout as u64),
                )
            } else {
                outbound::node_open(
                    app,
                    &endpoint,
                    &body,
                    headers.clone(),
                    Duration::from_secs(timeout as u64),
                )
            }
            .map_err(|e| (e, true))?;
            if o.status >= 400 {
                let mut text = vec![];
                let _ =
                    std::io::Read::read_to_end(&mut std::io::Read::take(o.body, 1200), &mut text);
                let text = String::from_utf8_lossy(&text).to_string();
                if payload.get("return_progress").is_some() && matches!(o.status, 400 | 422) {
                    // строгий сервер: повтор без добавок спидометра
                    let p = payload.as_object_mut().unwrap();
                    for extra in ["return_progress", "timings_per_token", "stream_options"] {
                        p.shift_remove(extra);
                    }
                    continue;
                }
                if payload.get("stream_options").is_some()
                    && matches!(o.status, 400 | 422)
                    && (text.contains("stream_options") || text.contains("include_usage"))
                {
                    payload
                        .as_object_mut()
                        .unwrap()
                        .shift_remove("stream_options");
                    continue;
                }
                return Err((
                    format!(
                        "HTTP {}: {}",
                        o.status,
                        text.chars().take(400).collect::<String>()
                    ),
                    false,
                ));
            }
            resp = Some(o);
            break;
        }
        let Some(o) = resp else {
            return Err(("HTTP 400".into(), false));
        };
        if cancelled() {
            return Ok(());
        }
        if stream {
            let mut reader = BufReader::new(o.body);
            let mut line = Vec::new();
            loop {
                if cancelled() {
                    break;
                }
                line.clear();
                let n = reader
                    .read_until(b'\n', &mut line)
                    .map_err(|e| (e.to_string(), false))?;
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&line);
                let text = text.trim();
                let Some(data) = text.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data == "[DONE]" {
                    done = true;
                    break;
                }
                let Ok(obj) =
                    serde_json::from_str::<Value>(&crate::util::py_json_compat(data, true))
                else {
                    continue;
                };
                if let Some(m) = obj
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    meta.insert("served_model".into(), json!(m));
                }
                if obj.get("timings").is_some_and(Value::is_object) {
                    runtime_timings = crate::resources::llama_timings(&obj["timings"]);
                }
                cached_prompt = crate::resources::cached_tokens(
                    obj.get("usage"),
                    std::mem::take(&mut cached_prompt),
                );
                if let Some(u) = obj.get("usage").filter(|u| u.is_object()) {
                    if u.get("prompt_tokens").is_some_and(Value::is_i64) {
                        prompt_tokens = u["prompt_tokens"].clone();
                    }
                    if let Some(c) = u.get("completion_tokens").and_then(Value::as_i64) {
                        tokens = c;
                        reported = true;
                    }
                }
                if let Some(id) = live {
                    let d = obj
                        .pointer("/choices/0/delta")
                        .cloned()
                        .unwrap_or(json!({}));
                    let got = ["content", "reasoning_content", "reasoning"]
                        .iter()
                        .any(|k| {
                            d.get(*k)
                                .and_then(Value::as_str)
                                .is_some_and(|s| !s.is_empty())
                        });
                    let ftm = if first_token_ms.is_some() || !got {
                        first_token_ms
                    } else {
                        Some(t0.elapsed().as_millis() as i64)
                    };
                    crate::models_console::live_update(id, &obj, tokens + got as i64, ftm);
                }
                let Some(ch) = obj
                    .get("choices")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                else {
                    continue;
                };
                if ch.get("finish_reason").is_some_and(|f| !f.is_null()) {
                    finish = ch["finish_reason"].clone();
                }
                let delta = ch.get("delta").cloned().unwrap_or(json!({}));
                let piece = delta.get("content").and_then(Value::as_str).unwrap_or("");
                let rpiece = delta
                    .get("reasoning_content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| delta.get("reasoning").and_then(Value::as_str))
                    .unwrap_or("");
                if !piece.is_empty() || !rpiece.is_empty() {
                    if first_token_ms.is_none() {
                        first_token_ms = Some(t0.elapsed().as_millis() as i64);
                    }
                    if !reported {
                        tokens += 1;
                    }
                    raw_content.push_str(piece);
                    raw_reasoning.push_str(rpiece);
                    if gui_step
                        && piece.contains('`')
                        && crate::runner::gui_action_batch(&raw_content)
                    {
                        protocol_error = true;
                        break; // пакет действий отбрасывается, пока не разросся в выдуманный протокол
                    }
                    if let Some(cb) = on_progress.as_mut() {
                        if raw_content.len() + raw_reasoning.len() < 2000
                            || last_push.elapsed() > Duration::from_millis(150)
                        {
                            last_push = Instant::now();
                            let (c, r) = answer(&raw_content, &raw_reasoning);
                            cb(&c, &r);
                        }
                    }
                }
            }
        } else {
            let mut buf = vec![];
            std::io::Read::read_to_end(&mut std::io::Read::take(o.body, 64 << 20), &mut buf)
                .map_err(|e| (e.to_string(), false))?;
            let data: Value = serde_json::from_str(&crate::util::py_json_compat(
                &String::from_utf8_lossy(&buf),
                false,
            ))
            .map_err(|e| (e.to_string(), false))?;
            if let Some(m) = data
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                meta.insert("served_model".into(), json!(m));
            }
            let ch = data
                .pointer("/choices/0")
                .ok_or(("'choices'".to_string(), false))?;
            finish = ch.get("finish_reason").cloned().unwrap_or(Value::Null);
            let msg = ch.get("message").cloned().unwrap_or(json!({}));
            if !managed_ops.is_empty() {
                if let Some(native) = msg.get("tool_calls").filter(|v| truthy(Some(v))) {
                    let call =
                        crate::studio::managed::native_call(native).map_err(|e| (e, false))?;
                    meta.insert("managed_call".into(), call);
                }
            }
            raw_content = msg
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            raw_reasoning = msg
                .get("reasoning_content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| msg.get("reasoning").and_then(Value::as_str))
                .unwrap_or("")
                .to_string();
            if data.get("timings").is_some_and(Value::is_object) {
                runtime_timings = crate::resources::llama_timings(&data["timings"]);
            }
            cached_prompt = crate::resources::cached_tokens(data.get("usage"), Value::Null);
            if let Some(u) = data.get("usage") {
                if u.get("prompt_tokens").is_some_and(Value::is_i64) {
                    prompt_tokens = u["prompt_tokens"].clone();
                }
                if let Some(c) = u.get("completion_tokens").and_then(Value::as_i64) {
                    tokens = c;
                    reported = true;
                }
            }
        }
        protocol_error =
            protocol_error || (gui_step && crate::runner::gui_action_batch(&raw_content));
        if stream && !done && finish.is_null() && !protocol_error && !cancelled() {
            return Err(("Поток ответа оборвался до подтверждения завершения. Неполные команды не выполнялись.".into(), false));
        }
        Ok(())
    })();

    let lat = ms(t0);
    let (content, reasoning) = answer(&raw_content, &raw_reasoning);
    let mut out = meta;
    match result {
        Ok(()) => {
            if cancelled() && content.is_empty() && raw_reasoning.is_empty() && !done {
                out.insert("cancelled".into(), json!(true));
                out.insert("content".into(), json!(""));
                out.insert("latency_ms".into(), json!(lat));
                return Value::Object(out);
            }
            if is_primary {
                set_status(app, key, "online", Some(lat), "");
            }
            let gen = lat - first_token_ms.unwrap_or(0);
            let tps = if tokens > 0 {
                ((tokens as f64 / (gen.max(1) as f64 / 1000.0)) * 10.0).round() / 10.0
            } else {
                0.0
            };
            for (k, v) in [
                ("content", json!(content)),
                ("reasoning", json!(reasoning)),
                ("latency_ms", json!(lat)),
                ("first_token_ms", json!(first_token_ms)),
                ("tokens", json!(tokens)),
                ("prompt_tokens", prompt_tokens),
                ("cached_prompt_tokens", cached_prompt),
                ("completion_tokens_reported", json!(reported)),
                ("runtime_timings", runtime_timings),
                ("truncated", json!(finish == json!("length"))),
                ("finish_reason", finish),
                ("tok_per_s", json!(tps)),
                ("cancelled", json!(cancelled())),
            ] {
                out.insert(k.into(), v);
            }
            if protocol_error {
                out.insert("protocol_error".into(), json!(true));
                out.insert("error".into(), json!("Модель выдала пакет действий вместо одного шага GUI. Действия из этого ответа не выполнялись."));
            }
        }
        Err((err, unreachable)) => {
            if cancelled() {
                out.insert("cancelled".into(), json!(true));
                out.insert("content".into(), json!(content));
                out.insert("latency_ms".into(), json!(lat));
                return Value::Object(out);
            }
            if is_primary
                && app
                    .cfg()
                    .nodes
                    .get(key)
                    .and_then(|c| c.get("status"))
                    .and_then(Value::as_str)
                    != Some("loading")
            {
                set_status(
                    app,
                    key,
                    "offline",
                    None,
                    &err.chars().take(200).collect::<String>(),
                );
            }
            out.insert("error".into(), json!(err));
            out.insert("latency_ms".into(), json!(lat));
            out.insert("content".into(), json!(content));
            out.insert("unreachable".into(), json!(unreachable));
        }
    }
    Value::Object(out)
}

fn set_status(app: &App, key: &str, status: &str, lat: Option<i64>, err: &str) {
    let mut c = app.cfg();
    if let Some(n) = c.nodes.get_mut(key).and_then(Value::as_object_mut) {
        n.insert("status".into(), json!(status));
        if let Some(l) = lat {
            n.insert("latency_ms".into(), json!(l));
        }
        n.insert("last_error".into(), json!(err));
    }
}

/// `quick_llm`: короткий запрос без потока (поисковые запросы, разбор команд).
pub fn quick_llm(
    app: &App,
    key: &str,
    system: &str,
    user: &str,
    max_tokens: i64,
    timeout_s: i64,
) -> Value {
    let mut opts = app.cfg().settings.get("llm").cloned().unwrap_or(json!({}));
    opts["stream"] = json!(false);
    opts["max_tokens"] = json!(max_tokens);
    opts["temperature"] = json!(0.0);
    opts["timeout_s"] = json!(timeout_s);
    opts["reasoning_effort"] = json!("none");
    query(
        app,
        key,
        &[
            json!({"role": "system", "content": system}),
            json!({"role": "user", "content": user}),
        ],
        &opts,
        None,
    )
}

/// `extract_json`: первый JSON-объект или массив в ответе модели (без ```json).
pub fn extract_json(text: &str) -> Option<Value> {
    if text.is_empty() {
        return None;
    }
    let t = text.replace("```json", "").replace("```", "");
    let t = t.trim();
    for (o, c) in [('{', '}'), ('[', ']')] {
        if let Some(start) = t.find(o) {
            let stop = t.rfind(c).map_or(0, |i| i + 1);
            if stop > start {
                if let Ok(v) = serde_json::from_str(&t[start..stop]) {
                    return Some(v);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_and_language() {
        assert_eq!(
            strip_think("<think>план</think>\n\nОтвет"),
            ("Ответ".into(), "план".into())
        );
        assert_eq!(strip_think("<think>идёт"), ("".into(), "идёт".into()));
        assert_eq!(strip_think("просто"), ("просто".into(), "".into()));
        assert_eq!(detect_language("Привет, world").0, "ru");
        assert_eq!(detect_language("Hello").0, "en");
        assert_eq!(detect_language("Їжак").0, "uk");
    }
}
