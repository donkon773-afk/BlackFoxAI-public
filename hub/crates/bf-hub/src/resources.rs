//! Наблюдения за контекстом и KV по запросам (resource_metrics.py): только числа, текст запроса не хранится.
//! Записи разделены по владельцу, узлу и модели; живут в памяти процесса, как в Python.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::{json, Value};

const LIMIT: usize = 1000;
const TTL: f64 = 3600.0;

/// `number`: неотрицательное конечное число (bool — не число).
fn number(v: Option<&Value>) -> Option<f64> {
    v.filter(|x| x.is_number())
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite() && *x >= 0.0)
}

fn num_json(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 9e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// `metric(value, quality, source, unit, scope, at)`.
fn metric(value: Option<f64>, quality: &str, source: &str, unit: &str, at: f64) -> Value {
    json!({"value": value.map(num_json), "quality": if value.is_some() { quality } else { "unavailable" },
        "source": source, "unit": unit, "scope": "request", "observed_at": at})
}

fn chars(s: &str) -> f64 {
    s.chars().count() as f64
}

/// `request_resources(node, model, messages, options, result)`.
pub fn request_resources(
    node: &str,
    model: &str,
    messages: &[Value],
    options: &Value,
    result: &Value,
) -> Value {
    let at = crate::util::now();
    let (mut n, mut images) = (0f64, false);
    for m in messages {
        match m.get("content") {
            Some(Value::String(s)) => n += chars(s),
            Some(Value::Array(parts)) => {
                for p in parts.iter().filter(|p| p.is_object()) {
                    if let Some(t) = p.get("text").and_then(Value::as_str) {
                        n += chars(t);
                    }
                    images |= matches!(
                        p.get("type").and_then(Value::as_str),
                        Some("image" | "image_url" | "input_image")
                    );
                }
            }
            _ => {}
        }
    }
    let mut prompt = number(result.get("prompt_tokens"));
    let completion = if crate::util::truthy(result.get("completion_tokens_reported")) {
        number(result.get("tokens"))
    } else {
        None
    };
    let mut cached = number(result.get("cached_prompt_tokens"));
    let empty = json!({});
    let timings = result
        .get("runtime_timings")
        .filter(|v| v.is_object())
        .unwrap_or(&empty);
    let mut prompt_source = "runtime.usage.prompt_tokens";
    let mut cached_source = "runtime.usage.prompt_tokens_details.cached_tokens";
    if cached.is_none() {
        if let Some(cn) = number(timings.get("cache_n")) {
            cached = Some(cn);
            cached_source = "runtime.timings.cache_n (llama.cpp)";
            if prompt.is_none() {
                if let Some(pn) = number(timings.get("prompt_n")) {
                    prompt = Some(cn + pn);
                    prompt_source = "runtime.timings.cache_n+prompt_n (llama.cpp)";
                }
            }
        }
    }
    if cached.is_some_and(|c| prompt.is_none_or(|p| c > p)) {
        cached = None;
    }
    let tok = |v: Option<f64>, q: &str, s: &str| metric(v, q, s, "tokens", at);
    let prompt_metric = match prompt {
        Some(p) => tok(Some(p), "measured", prompt_source),
        None => tok(
            if images { None } else { Some((n / 3.0).ceil()) },
            "estimated",
            "text characters / 3; excludes template overhead",
        ),
    };
    let output_metric = match completion {
        Some(c) => tok(Some(c), "measured", "runtime.usage.completion_tokens"),
        None => {
            let text = chars(result.get("content").and_then(Value::as_str).unwrap_or(""))
                + chars(
                    result
                        .get("reasoning")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
            tok(
                Some((text / 3.0).ceil()),
                "estimated",
                "output characters / 3",
            )
        }
    };
    let reserve = tok(
        number(options.get("max_tokens")),
        "estimated",
        "request.max_tokens",
    );
    let mut limit = tok(
        number(options.get("_context_limit")),
        "estimated",
        "configured runtime context",
    );
    if !limit["value"].is_null() {
        if let Some(t) = options.get("_context_limit_at").filter(|v| !v.is_null()) {
            limit["observed_at"] = t.clone();
            limit["source"] =
                json!("activated llama.cpp plan context; configured, not allocator telemetry");
        }
    }
    let kv = json!({"used": metric(None, "", "", "bytes", at), "reserved": metric(None, "", "", "bytes", at),
        "capacity": metric(None, "", "", "bytes", at), "peak": metric(None, "", "", "bytes", at)});
    let tm =
        |k: &str, src: &str, unit: &str| metric(number(timings.get(k)), "measured", src, unit, at);
    json!({"schema": 1, "request_id": crate::util::uuid_hex(), "node": node, "model": model, "observed_at": at,
        "scope": "request", "context": {
            "prompt": prompt_metric, "completion": output_metric, "response_reserve": reserve, "limit": limit,
            "cached_prefix": tok(cached, "measured", cached_source),
            "sent_chars": metric(Some(n), "measured", "serialized message content", "characters", at)},
        "memory": options.get("_memory_metrics").cloned().unwrap_or(Value::Null),
        "throughput": {
            "prefill_tokens_per_s": tm("prompt_per_second", "runtime.timings.prompt_per_second", "tokens/s"),
            "decode_tokens_per_s": tm("predicted_per_second", "runtime.timings.predicted_per_second", "tokens/s"),
            "prefill_ms": tm("prompt_ms", "runtime.timings.prompt_ms", "ms"),
            "evaluated_prompt_tokens": tm("prompt_n", "runtime.timings.prompt_n", "tokens")},
        "kv": kv, "ttft_ms": number(result.get("first_token_ms")).map(num_json),
        "latency_ms": number(result.get("latency_ms")).map(num_json),
        "note": "KV allocation is unavailable unless the runtime reports it; total VRAM is not KV."})
}

/// `cached_tokens(usage, previous)`: usage.prompt_tokens_details.cached_tokens или прежнее значение.
pub fn cached_tokens(usage: Option<&Value>, previous: Value) -> Value {
    match usage
        .and_then(|u| u.get("prompt_tokens_details"))
        .filter(|d| d.is_object())
    {
        Some(d) => number(d.get("cached_tokens"))
            .map(num_json)
            .unwrap_or(Value::Null),
        None => previous,
    }
}

/// `llama_timings(raw)`: только числа из `timings` llama.cpp; пусто — Null.
pub fn llama_timings(raw: &Value) -> Value {
    let keys = [
        "cache_n",
        "prompt_n",
        "prompt_ms",
        "prompt_per_second",
        "predicted_n",
        "predicted_ms",
        "predicted_per_second",
    ];
    let out: serde_json::Map<String, Value> = keys
        .iter()
        .filter(|k| number(raw.get(**k)).is_some())
        .map(|k| (k.to_string(), raw[*k].clone()))
        .collect();
    if out.is_empty() {
        Value::Null
    } else {
        Value::Object(out)
    }
}

type Key = (String, String, String);

struct Store {
    records: VecDeque<(Key, Value)>,
    limits: VecDeque<(Key, f64, f64)>,
}

static STORE: Mutex<Store> = Mutex::new(Store {
    records: VecDeque::new(),
    limits: VecDeque::new(),
});

fn store() -> std::sync::MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

/// `ResourceStore.set_context_limit(node, model, endpoint, tokens)`.
pub fn set_context_limit(node: &str, model: &str, endpoint: &str, tokens: Option<&Value>) {
    let Some(t) = number(tokens).filter(|t| *t >= 1.0) else {
        return;
    };
    let key = (node.to_string(), model.to_string(), endpoint.to_string());
    let mut g = store();
    g.limits.retain(|(k, _, _)| k != &key);
    g.limits.push_back((key, t, crate::util::now()));
    while g.limits.len() > LIMIT {
        g.limits.pop_front();
    }
}

/// `ResourceStore.context_limit`: (токены, когда) не старше минуты.
pub fn context_limit(node: &str, model: &str, endpoint: &str) -> Option<(f64, f64)> {
    let g = store();
    g.limits
        .iter()
        .find(|(k, _, _)| k.0 == node && k.1 == model && k.2 == endpoint)
        .map(|(_, t, at)| (*t, *at))
        .filter(|(_, at)| crate::util::now() - at <= 60.0)
}

/// `ResourceStore.add(owner, record)`.
pub fn add(owner: &str, record: &Value) {
    if owner.is_empty() {
        return;
    }
    let s = |k: &str| {
        record
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let key = (owner.to_string(), s("node"), s("model"));
    let mut g = store();
    g.records.retain(|(k, _)| k != &key);
    g.records.push_back((key, record.clone()));
    while g.records.len() > LIMIT {
        g.records.pop_front();
    }
}

/// `ResourceStore.snapshot(owner)`: устаревшие записи без значений.
pub fn snapshot(owner: &str) -> Value {
    let now = crate::util::now();
    let mut records: Vec<Value> = store()
        .records
        .iter()
        .filter(|(k, _)| k.0 == owner)
        .map(|(_, v)| v.clone())
        .collect();
    for row in records.iter_mut() {
        let age = (now - row["observed_at"].as_f64().unwrap_or(0.0)).max(0.0);
        let stale = age > TTL;
        row["age_s"] = json!((age * 10.0).round() / 10.0);
        row["stale"] = json!(stale);
        if stale {
            for group in ["context", "kv"] {
                if let Some(o) = row.get_mut(group).and_then(Value::as_object_mut) {
                    for item in o.values_mut() {
                        item["value"] = Value::Null;
                        item["quality"] = json!("unavailable");
                        item["stale"] = json!(true);
                    }
                }
            }
        }
    }
    json!({"schema": 1, "observed_at": now, "ttl_s": TTL as i64, "records": records,
        "kv_transfer": {"supported": false, "reason": "No verified KV export/import capability in registered runtime adapters."}})
}
