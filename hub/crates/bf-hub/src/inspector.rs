//! Инспектор LLM BFINSPECT/1 (inspector.py) и расширение BFCTL `inspector.*` (23_devenv.py `_ext_inspector`).
//!
//! Два строго раздельных режима:
//! * обычный (`status`) собирает вид только из снимков, которые уже держат другие подсистемы: записи ресурсов
//!   запросов (`resources::snapshot`), статус управления памятью, /props /slots /metrics llama-server узла. Текст
//!   запросов, байты KV и активации сюда не попадают, ничего не пишется;
//! * исследовательский (только супер-админ, `memory_control.research_enabled`, только локальный llama-server) —
//!   ограниченные пробы logit/top-k через публичный HTTP API. Результаты — в небольшом LRU в памяти процесса.
//!
//! Каждое значение помечено источником: measured | backend_reported | estimated | unavailable.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::app::App;
use crate::control::{ControlError, ControlPlane, WILDCARD};
use crate::inference::{url_hostname, LlamaClient, Via, LOOPBACK};
use crate::util::{clip, py_str, truthy};

const SCHEMA: &str = "bfinspect/1";
const TRACE_SCHEMA: &str = "bfinspect.trace/1";
const SOURCES: [&str; 4] = ["measured", "backend_reported", "estimated", "unavailable"];
const CAVEATS: [&str; 5] = [
    "Внимание (attention) не является полным причинным объяснением поведения модели.",
    "Logit lens — диагностическая проекция промежуточных слоёв, а не прямое чтение «мыслей» модели.",
    "Самообъяснение модели — сгенерированный текст, а не отчёт о её внутренних вычислениях.",
    "Вероятность токена не равна истинности утверждения.",
    "Один эксперимент с patching не объясняет всю модель.",
];
const RESEARCH_EXTRA: [&str; 4] = [
    "Вероятности получены на этой GGUF-квантовке в llama.cpp; другая квантовка или HF-модель даст другие числа.",
    "Кандидат оценивается по одной токенизации; другие написания (с пробелом, словами) не учтены.",
    "Запросы идут в указанный llama-server и вытесняют его кэш префикса; для изоляции нужен отдельный экземпляр.",
    "Перенос активаций между прогонами (activation patching) через llama.cpp недоступен: измерено только изменение вероятности ответа.",
];
const ACTIVATIONS_EN: &str = "llama-server HTTP API exposes no activation hooks; activation patching needs an in-process PyTorch model (TransformerLens/NNsight), which is not installed on this hub";
/// Разрешённые счётчики prometheus llama-server → (имя показателя, единица).
const PROMETHEUS: [(&str, &str, &str); 13] = [
    (
        "llamacpp:prompt_tokens_total",
        "backend.prompt_tokens_total",
        "tokens",
    ),
    (
        "llamacpp:prompt_tokens_cached_total",
        "cache.hit_tokens_total",
        "tokens",
    ),
    (
        "llamacpp:tokens_predicted_total",
        "backend.predicted_tokens_total",
        "tokens",
    ),
    (
        "llamacpp:prompt_seconds_total",
        "backend.prompt_seconds_total",
        "s",
    ),
    (
        "llamacpp:tokens_predicted_seconds_total",
        "backend.predicted_seconds_total",
        "s",
    ),
    (
        "llamacpp:prompt_tokens_seconds",
        "throughput.prefill_tok_s_avg",
        "tok/s",
    ),
    (
        "llamacpp:predicted_tokens_seconds",
        "throughput.decode_tok_s_avg",
        "tok/s",
    ),
    ("llamacpp:n_tokens_max", "backend.n_tokens_max", "tokens"),
    (
        "llamacpp:n_decode_total",
        "backend.decode_calls_total",
        "calls",
    ),
    (
        "llamacpp:requests_processing",
        "sequences.processing",
        "requests",
    ),
    (
        "llamacpp:requests_deferred",
        "sequences.deferred",
        "requests",
    ),
    ("llamacpp:kv_cache_usage_ratio", "kv.usage_ratio", "ratio"),
    ("llamacpp:kv_cache_tokens", "kv.cache_tokens", "tokens"),
];
const EVENT_KINDS: [&str; 9] = [
    "load",
    "unload",
    "evict",
    "recompute",
    "save",
    "restore",
    "truncation",
    "compression",
    "output_budget_capped",
];

/// `_clean`: в вывод попадают только короткие скаляры и списки id.
fn cleanv(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Bool(b)) => json!(b),
        Some(Value::Number(n)) => {
            if n.as_f64().is_some_and(f64::is_finite) {
                Value::Number(n.clone())
            } else {
                Value::Null
            }
        }
        Some(Value::String(s)) if !s.is_empty() => json!(clip(s, 200)),
        Some(Value::Array(a)) => json!(a
            .iter()
            .take(200)
            .map(|x| clip(&py_str(x), 200))
            .collect::<Vec<_>>()),
        _ => Value::Null,
    }
}

/// `resource_metrics.number`: неотрицательное конечное число (bool — не число).
fn number(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Number(n)) if n.as_f64().is_some_and(|f| f.is_finite() && f >= 0.0) => {
            Value::Number(n.clone())
        }
        _ => Value::Null,
    }
}

#[allow(clippy::too_many_arguments)]
fn metric(
    name: &str,
    value: Option<&Value>,
    unit: Value,
    source: &str,
    at: &Value,
    detail: &str,
    node: &Value,
    model: &Value,
) -> Value {
    let value = cleanv(value);
    let source = if value.is_null() {
        "unavailable"
    } else {
        source
    };
    json!({"name": name, "value": value, "unit": unit, "source": source, "observed_at": at, "detail": detail,
        "node": node, "model": model})
}

/// `classify(item)`: показатель resource_metrics → метка источника.
fn classify(item: &Value) -> &'static str {
    if !item.is_object() || cleanv(item.get("value")).is_null() {
        return "unavailable";
    }
    let src = src_of(item);
    match item.get("quality").and_then(Value::as_str) {
        Some("measured") if src.starts_with("runtime") => "backend_reported",
        Some("measured") => "measured",
        Some("estimated") => "estimated",
        _ => "unavailable",
    }
}

fn src_of(item: &Value) -> String {
    for k in ["source", "method"] {
        if let Some(v) = item.get(k).filter(|v| truthy(Some(v))) {
            return py_str(v);
        }
    }
    String::new()
}

fn basename(v: Option<&Value>) -> Value {
    match v {
        Some(Value::String(s)) => json!(s.rsplit(['/', '\\']).next().unwrap_or("")),
        _ => Value::Null,
    }
}

struct Out {
    metrics: Vec<Value>,
    events: Vec<Value>,
    capabilities: Map<String, Value>,
    notes: Vec<Value>,
}

impl Out {
    fn event(
        &mut self,
        kind: &str,
        at: &Value,
        reason: &str,
        node: &Value,
        model: &Value,
        source: &str,
    ) {
        if EVENT_KINDS.contains(&kind) {
            self.events
                .push(json!({"kind": kind, "at": at, "node": node, "model": model,
                "reason": clip(reason, 300), "source": source}));
        }
    }
}

/// `InspectorService.status(owner, node)`.
pub fn status(app: &App, cp: Option<&ControlPlane>, owner: &str, node: Option<&str>) -> Value {
    let at = json!(crate::util::now());
    let node_v = node.map(|n| json!(n)).unwrap_or(Value::Null);
    let mut out = Out {
        metrics: vec![],
        events: vec![],
        capabilities: Map::new(),
        notes: vec![],
    };
    let finish = |out: Out, sources: Option<Map<String, Value>>| {
        let mut v = json!({"schema": SCHEMA, "mode": "normal", "observed_at": at, "node": node_v,
            "metrics": out.metrics, "events": out.events, "capabilities": out.capabilities, "notes": out.notes,
            "caveats": CAVEATS});
        if let Some(s) = sources {
            v["sources"] = Value::Object(s);
        }
        v
    };
    if owner.is_empty() {
        out.notes
            .push(json!("Нет владельца запроса: показатели не выдаются."));
        return finish(out, None);
    }
    let resources = crate::resources::snapshot(owner);
    let mut records: Vec<Value> = resources
        .get("records")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|r| r.is_object() && node.is_none_or(|n| r.get("node") == Some(&json!(n))))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let at_of = |r: &Value| {
        r.get("observed_at")
            .filter(|v| truthy(Some(v)))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    records.sort_by(|a, b| at_of(b).total_cmp(&at_of(a)));
    if let Some(t) = resources.get("kv_transfer").and_then(Value::as_object) {
        let reason = t
            .get("reason")
            .filter(|v| truthy(Some(v)))
            .map(py_str)
            .unwrap_or_default();
        out.capabilities.insert(
            "kv_transfer".into(),
            json!({"supported": t.get("supported") == Some(&json!(true)), "reason": clip(&reason, 300)}),
        );
    }
    for row in records.iter().take(20) {
        record(row, &mut out);
    }
    if let Some(cp) = cp {
        match cp.status(owner) {
            Ok(ctl) => control(&ctl, &node_v, &at, &mut out),
            Err(_) => out
                .notes
                .push(json!("Профиль памяти: источник недоступен (ControlError).")),
        }
    }
    let st = crate::inference::inspector_backend(app, node);
    backend(&st, &node_v, &at, &mut out);
    if out.metrics.is_empty() {
        out.notes.push(json!(
            "Наблюдений пока нет: нет записей о запросах этого владельца."
        ));
    }
    let mut sources = Map::new();
    for m in &out.metrics {
        let k = py_str(&m["source"]);
        let n = sources.get(&k).and_then(Value::as_i64).unwrap_or(0);
        sources.insert(k, json!(n + 1));
    }
    finish(out, Some(sources))
}

fn record(row: &Value, out: &mut Out) {
    let node = cleanv(row.get("node"));
    let model = cleanv(row.get("model"));
    let at = row.get("observed_at").cloned().unwrap_or(Value::Null);
    let add = |out: &mut Out,
               name: &str,
               value: Option<&Value>,
               unit: Value,
               source: &str,
               detail: &str| {
        out.metrics.push(metric(
            name, value, unit, source, &at, detail, &node, &model,
        ));
    };
    let from_item = |out: &mut Out, name: &str, item: Option<&Value>, detail: &str| {
        let empty = json!({});
        let item = item.filter(|i| i.is_object()).unwrap_or(&empty);
        let src = src_of(item);
        let d = if src.is_empty() {
            detail.to_string()
        } else {
            format!("{detail}; источник: {}", clip(&src, 120))
        };
        let unit = match item.as_object().and_then(|o| o.get("unit")) {
            Some(u) => u.clone(),
            None => json!("tokens"),
        };
        add(out, name, item.get("value"), unit, classify(item), &d);
    };
    add(
        out,
        "model.identity",
        Some(&model),
        Value::Null,
        "measured",
        "имя модели, записанное хабом при запросе (из ответа рантайма или настройки узла)",
    );
    let empty = json!({});
    let ctx = row
        .get("context")
        .filter(|v| truthy(Some(v)))
        .unwrap_or(&empty);
    from_item(
        out,
        "context.assembled_tokens",
        ctx.get("prompt"),
        "длина фактически собранного контекста запроса",
    );
    from_item(
        out,
        "context.completion_tokens",
        ctx.get("completion"),
        "длина ответа",
    );
    from_item(
        out,
        "context.output_reserve",
        ctx.get("response_reserve"),
        "резерв вывода: запрошенная граница, не замер",
    );
    from_item(
        out,
        "context.limit",
        ctx.get("limit"),
        "предел контекста рантайма",
    );
    from_item(
        out,
        "cache.hit_tokens",
        ctx.get("cached_prefix"),
        "префикс промпта из кэша",
    );
    from_item(
        out,
        "context.sent_chars",
        ctx.get("sent_chars"),
        "символов отправлено (сам текст не хранится)",
    );
    let prompt = ctx
        .get("prompt")
        .filter(|v| truthy(Some(v)))
        .unwrap_or(&empty);
    let cached = ctx
        .get("cached_prefix")
        .filter(|v| truthy(Some(v)))
        .unwrap_or(&empty);
    if classify(prompt) == "backend_reported" && classify(cached) == "backend_reported" {
        let (p, c) = (&prompt["value"], &cached["value"]);
        if p.as_f64() >= c.as_f64() {
            let diff = match (p.as_i64(), c.as_i64()) {
                (Some(a), Some(b)) => json!(a - b),
                _ => json!(p.as_f64().unwrap_or(0.0) - c.as_f64().unwrap_or(0.0)),
            };
            add(
                out,
                "cache.miss_tokens",
                Some(&diff),
                json!("tokens"),
                "backend_reported",
                "разность двух значений рантайма: промпт − кэшированный префикс",
            );
        }
    }
    add(
        out,
        "latency.ttft_ms",
        Some(&number(row.get("ttft_ms"))),
        json!("ms"),
        "measured",
        "замер хаба: от отправки до первого фрагмента ответа",
    );
    add(
        out,
        "latency.total_ms",
        Some(&number(row.get("latency_ms"))),
        json!("ms"),
        "measured",
        "замер хаба: полное время запроса",
    );
    if let Some(kv) = row.get("kv").and_then(Value::as_object) {
        let mut keys: Vec<&String> = kv.keys().collect();
        keys.sort();
        for k in keys {
            from_item(
                out,
                &format!("kv.{k}_bytes"),
                kv.get(k),
                "размер KV по данным рантайма (обычный путь его не сообщает)",
            );
        }
    }
    let mem = row
        .get("memory")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if !mem.is_empty() {
        let tokens = mem.get("tokens");
        let before = mem.get("before_tokens");
        from_item(
            out,
            "memory.packet_tokens",
            tokens,
            "токены пакета памяти в запросе",
        );
        from_item(
            out,
            "memory.before_compression_tokens",
            before,
            "токены тех же записей до сжатия",
        );
        add(
            out,
            "memory.omitted_records",
            Some(&number(mem.get("omitted_count"))),
            json!("records"),
            "measured",
            "записи памяти, не вошедшие в бюджет",
        );
        add(
            out,
            "context.preflight_tokens",
            Some(&number(mem.get("prompt_preflight"))),
            json!("tokens"),
            "backend_reported",
            "предварительный подсчёт токенизатором рантайма до отправки",
        );
        let pv = |v: Option<&Value>| py_str(v.unwrap_or(&Value::Null));
        if mem.get("complete") == Some(&json!(false)) {
            out.event(
                "truncation",
                &at,
                &format!(
                    "память: не вошло записей — {}; причина: бюджет контекста",
                    pv(mem.get("omitted_count"))
                ),
                &node,
                &model,
                "measured",
            );
        }
        let t = tokens
            .filter(|v| v.is_object())
            .map(|v| number(v.get("value")))
            .unwrap_or(Value::Null);
        let b = before
            .filter(|v| v.is_object())
            .map(|v| number(v.get("value")))
            .unwrap_or(Value::Null);
        if let (Some(tf), Some(bf)) = (t.as_f64(), b.as_f64()) {
            if bf > tf {
                out.event(
                    "compression",
                    &at,
                    &format!("пакет памяти сжат: {} → {} токенов", py_str(&b), py_str(&t)),
                    &node,
                    &model,
                    "measured",
                );
            }
        }
        if truthy(mem.get("output_budget_capped")) {
            out.event(
                "output_budget_capped",
                &at,
                &format!(
                    "резерв вывода уменьшен с {} до {} токенов, чтобы запрос поместился в контекст",
                    pv(mem.get("requested_max_tokens")),
                    pv(mem.get("effective_max_tokens"))
                ),
                &node,
                &model,
                "measured",
            );
        }
        if let Some(prov) = mem.get("provenance").and_then(Value::as_array) {
            let ids: Vec<String> = prov
                .iter()
                .filter(|p| p.is_object() && truthy(p.get("id")))
                .map(|p| format!("{}@{}", pv(p.get("id")), pv(p.get("rev"))))
                .collect();
            add(
                out,
                "memory.provenance",
                Some(&json!(ids)),
                json!("records"),
                "measured",
                "id@rev фрагментов памяти, вошедших в запрос (без текста)",
            );
        }
    }
    if truthy(row.get("stale")) {
        out.notes.push(json!(format!(
            "Запись {}/{} устарела: значения скрыты.",
            py_str(&node),
            py_str(&model)
        )));
    }
}

fn control(ctl: &Value, node: &Value, at: &Value, out: &mut Out) {
    let add = |out: &mut Out, name: &str, value: &Value, unit: Value, detail: &str| {
        out.metrics.push(metric(
            name,
            Some(value),
            unit,
            "measured",
            at,
            detail,
            node,
            &Value::Null,
        ));
    };
    let on_node =
        |n: Option<&Value>| node.is_null() || n == Some(node) || n == Some(&json!(WILDCARD));
    let bindings: Vec<&Value> = ctl
        .get("bindings")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|b| b.is_object() && on_node(b.get("node_id")))
                .collect()
        })
        .unwrap_or_default();
    if !bindings.is_empty() {
        // статус упорядочен по последнему обновлению; точная привязка узла важнее '*'
        let b = bindings
            .iter()
            .find(|b| b.get("node_id").unwrap_or(&Value::Null) == node)
            .unwrap_or(&bindings[0]);
        let pv = |k: &str| py_str(b.get(k).unwrap_or(&Value::Null));
        add(
            out,
            "memory.profile",
            &json!(format!("{}@{}", pv("profile_id"), pv("profile_revision"))),
            Value::Null,
            "профиль памяти привязки (последняя обновлённая)",
        );
        add(
            out,
            "memory.epoch",
            &number(b.get("epoch")),
            json!("epoch"),
            "эпоха привязки",
        );
        add(
            out,
            "memory.binding_state",
            b.get("state").unwrap_or(&Value::Null),
            Value::Null,
            "состояние привязки",
        );
    } else {
        add(
            out,
            "memory.profile",
            &Value::Null,
            Value::Null,
            "привязок с профилем памяти нет",
        );
    }
    if let Some(running) = ctl.get("running") {
        let n = running
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|r| {
                        r.is_object()
                            && on_node(Some(
                                r.get("binding")
                                    .and_then(Value::as_array)
                                    .and_then(|b| b.first())
                                    .unwrap_or(&Value::Null),
                            ))
                    })
                    .count()
            })
            .unwrap_or(0);
        add(
            out,
            "sequences.active_executions",
            &json!(n),
            json!("executions"),
            "исполнения в шлюзе хаба сейчас",
        );
    }
    if ctl.get("tools_needing_reconciliation").is_some() {
        add(
            out,
            "tools.needing_reconciliation",
            &number(ctl.get("tools_needing_reconciliation")),
            json!("operations"),
            "действия инструментов, требующие сверки",
        );
    }
}

fn backend(st: &Map<String, Value>, node: &Value, at: &Value, out: &mut Out) {
    let empty = Map::new();
    let props = st.get("props").and_then(Value::as_object).unwrap_or(&empty);
    let model = basename(props.get("model_path"));
    let add =
        |out: &mut Out, name: &str, value: &Value, unit: Value, source: &str, detail: &str| {
            out.metrics.push(metric(
                name,
                Some(value),
                unit,
                source,
                at,
                detail,
                node,
                &model,
            ));
        };
    let pg = |k: &str| props.get(k).cloned().unwrap_or(Value::Null);
    if !props.is_empty() {
        add(
            out,
            "backend.build",
            &pg("build_info"),
            Value::Null,
            "backend_reported",
            "llama-server /props build_info",
        );
        add(
            out,
            "backend.model",
            &model,
            Value::Null,
            "backend_reported",
            "llama-server /props model_path (только имя файла)",
        );
        add(
            out,
            "backend.total_slots",
            &number(props.get("total_slots")),
            json!("slots"),
            "backend_reported",
            "/props total_slots",
        );
    }
    let mut n_ctx = number(
        props
            .get("default_generation_settings")
            .and_then(|g| g.get("n_ctx")),
    );
    if let Some(slots) = st.get("slots").and_then(Value::as_array) {
        let slots: Vec<&Value> = slots.iter().filter(|s| s.is_object()).collect();
        if let Some(s0) = slots.first() {
            n_ctx = number(s0.get("n_ctx"));
        }
        let active = slots
            .iter()
            .filter(|s| s.get("is_processing") == Some(&json!(true)))
            .count();
        add(
            out,
            "sequences.active",
            &json!(active),
            json!("sequences"),
            "backend_reported",
            "/slots is_processing",
        );
    }
    add(
        out,
        "backend.n_ctx",
        &n_ctx,
        json!("tokens"),
        "backend_reported",
        "контекст слота llama-server (/slots или /props)",
    );
    match st.get("metrics") {
        Some(Value::Object(prom)) => {
            for (key, name, unit) in PROMETHEUS {
                if let Some(v) = prom.get(key) {
                    add(
                        out,
                        name,
                        &number(Some(v)),
                        json!(unit),
                        "backend_reported",
                        &format!("llama-server /metrics {key}"),
                    );
                }
            }
        }
        Some(_) => out.notes.push(json!(
            "Метрики llama-server недоступны (сервер запущен без --metrics?)."
        )),
        None => {}
    }
}

// ---- исследовательский режим ------------------------------------------------------------------------------------

const L_PROMPT_CHARS: usize = 8000;
const L_PROMPT_TOKENS: usize = 2048;
const L_CANDIDATES: usize = 8;
const L_CANDIDATE_CHARS: usize = 64;
const L_CONTROLS: usize = 8;
const L_PREFIX_CHARS: usize = 400;
const L_REQUESTS: usize = 128;
const L_RESULTS: usize = 20;
const SPEC_KEYS: [&str; 12] = [
    "prompt_base",
    "prompt_changed",
    "candidates",
    "controls",
    "top_k",
    "n_predict",
    "timeout_s",
    "max_candidate_tokens",
    "chat_template",
    "answer_prefix",
    "serving_model",
    "cache_prompt",
];

fn limits() -> Value {
    json!({"prompt_chars": 8000, "prompt_tokens": 2048, "top_k": [1, 20], "n_predict": [1, 8], "candidates": 8,
        "candidate_chars": 64, "candidate_tokens": [1, 16], "controls": 8, "timeout_s": [1, 120],
        "answer_prefix_chars": 400, "requests": 128})
}

fn research_caveats() -> Vec<&'static str> {
    CAVEATS
        .iter()
        .chain(RESEARCH_EXTRA.iter())
        .copied()
        .collect()
}

fn bad(m: &str) -> ControlError {
    ControlError::new("INVALID_REQUEST", m)
}

fn text(
    v: Option<&Value>,
    field: &str,
    limit: usize,
    allow_empty: bool,
) -> Result<String, ControlError> {
    let s = match v {
        Some(Value::String(s)) if !s.contains('\0') && (allow_empty || !s.trim().is_empty()) => s,
        _ => return Err(bad(&format!("{field}: нужен непустой текст"))),
    };
    if s.chars().count() > limit {
        return Err(bad(&format!("{field}: длиннее {limit} символов")).with("limit", json!(limit)));
    }
    Ok(s.clone())
}

fn spec_int(
    spec: &Map<String, Value>,
    field: &str,
    default: i64,
    lo: i64,
    hi: i64,
) -> Result<i64, ControlError> {
    let v = spec.get(field).cloned().unwrap_or(json!(default));
    match crate::util::as_int(Some(&v)) {
        Some(x) if lo <= x && x <= hi => Ok(x),
        _ => Err(bad(&format!("{field}: целое от {lo} до {hi}"))),
    }
}

/// Проверенная спецификация трассы `compare_fact_change`.
#[derive(Clone, Debug)]
struct Spec {
    prompt_base: String,
    prompt_changed: String,
    candidates: Vec<String>,
    controls: Vec<(String, String, String)>,
    top_k: i64,
    n_predict: i64,
    max_candidate_tokens: i64,
    timeout_s: f64,
    chat_template: bool,
    cache_prompt: bool,
    answer_prefix: String,
    serving_model: Option<String>,
}

/// `validate_spec(spec)`: жёсткие бюджеты; больше — INVALID_REQUEST (никогда не обрезается молча).
fn validate_spec(spec: &Value) -> Result<Spec, ControlError> {
    let Some(spec) = spec.as_object() else {
        return Err(bad("Трасса: нужен объект"));
    };
    let mut extra: Vec<&String> = spec
        .keys()
        .filter(|k| !SPEC_KEYS.contains(&k.as_str()))
        .collect();
    if !extra.is_empty() {
        extra.sort();
        extra.truncate(10);
        return Err(bad("Трасса: неизвестные поля").with("fields", json!(extra)));
    }
    let prompt_base = text(
        spec.get("prompt_base"),
        "prompt_base",
        L_PROMPT_CHARS,
        false,
    )?;
    let prompt_changed = text(
        spec.get("prompt_changed"),
        "prompt_changed",
        L_PROMPT_CHARS,
        false,
    )?;
    if prompt_base == prompt_changed {
        return Err(bad(
            "prompt_changed должен отличаться от prompt_base одним изменённым фактом",
        ));
    }
    let cands = match spec.get("candidates") {
        Some(Value::Array(a)) if (1..=L_CANDIDATES).contains(&a.len()) => a,
        _ => {
            return Err(bad(&format!(
                "candidates: от 1 до {L_CANDIDATES} вариантов ответа"
            )))
        }
    };
    let candidates: Vec<String> = cands
        .iter()
        .map(|c| text(Some(c), "candidates", L_CANDIDATE_CHARS, false))
        .collect::<Result<_, _>>()?;
    let mut uniq = candidates.clone();
    uniq.sort();
    uniq.dedup();
    if uniq.len() != candidates.len() {
        return Err(bad("candidates: варианты повторяются"));
    }
    let empty = json!([]);
    let controls_v = match spec.get("controls").unwrap_or(&empty) {
        Value::Array(a) if a.len() <= L_CONTROLS => a,
        _ => {
            return Err(bad(&format!(
                "controls: не больше {L_CONTROLS} контрольных примеров"
            )))
        }
    };
    let mut controls = vec![];
    for c in controls_v {
        let ok = c.as_object().is_some_and(|o| {
            o.keys()
                .all(|k| matches!(k.as_str(), "prompt" | "expect" | "answer_prefix"))
        });
        if !ok {
            return Err(bad("controls: нужен объект {prompt, expect}"));
        }
        controls.push((
            text(c.get("prompt"), "controls.prompt", L_PROMPT_CHARS, false)?,
            text(c.get("expect"), "controls.expect", L_CANDIDATE_CHARS, false)?,
            text(
                Some(c.get("answer_prefix").unwrap_or(&json!(""))),
                "controls.answer_prefix",
                L_PREFIX_CHARS,
                true,
            )?,
        ));
    }
    let top_k = spec_int(spec, "top_k", 10, 1, 20)?;
    let n_predict = spec_int(spec, "n_predict", 4, 1, 8)?;
    let max_candidate_tokens = spec_int(spec, "max_candidate_tokens", 8, 1, 16)?;
    let timeout_s = match spec.get("timeout_s").cloned().unwrap_or(json!(60)) {
        Value::Number(n) if n.as_f64().is_some_and(|t| (1.0..=120.0).contains(&t)) => {
            n.as_f64().unwrap_or(60.0)
        }
        _ => return Err(bad("timeout_s: от 1 до 120 секунд")),
    };
    let flag = |k: &str| match spec.get(k).cloned().unwrap_or(json!(false)) {
        Value::Bool(b) => Ok(b),
        _ => Err(bad(&format!("{k}: нужен boolean"))),
    };
    let chat_template = flag("chat_template")?;
    let cache_prompt = flag("cache_prompt")?;
    let answer_prefix = text(
        Some(spec.get("answer_prefix").unwrap_or(&json!(""))),
        "answer_prefix",
        L_PREFIX_CHARS,
        true,
    )?;
    let serving_model = match spec.get("serving_model") {
        None | Some(Value::Null) => None,
        v => Some(text(v, "serving_model", 300, false)?),
    };
    Ok(Spec {
        prompt_base,
        prompt_changed,
        candidates,
        controls,
        top_k,
        n_predict,
        max_candidate_tokens,
        timeout_s,
        chat_template,
        cache_prompt,
        answer_prefix,
        serving_model,
    })
}

fn changed_span(a: &str, b: &str) -> Value {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let m = a.len().min(b.len());
    let mut p = 0;
    while p < m && a[p] == b[p] {
        p += 1;
    }
    let mut s = 0;
    while s < m - p && a[a.len() - 1 - s] == b[b.len() - 1 - s] {
        s += 1;
    }
    json!({"base": a.len() - p - s, "changed": b.len() - p - s})
}

fn model_desc(model: &str) -> (String, String, String) {
    let name = model
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_lowercase();
    let format = if name.ends_with(".gguf") {
        "gguf"
    } else if model.contains('/') {
        "hf"
    } else {
        ""
    };
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"(iq\d_[a-z]+|q\d_k_[sml]|q\d_k|q\d_\d|bf16|f16|f32)").expect("regex")
    });
    let q = re
        .find(&name)
        .map(|m| m.as_str().to_string())
        .unwrap_or_default();
    (format.into(), q, name)
}

/// `model_mismatch(serving, research)`: та ли модель исследуется, что обслуживает запросы.
fn model_mismatch(serving: &Value, research: &Value) -> Value {
    let (s, r) = (
        serving.as_str().unwrap_or(""),
        research.as_str().unwrap_or(""),
    );
    if !truthy(Some(serving)) || !truthy(Some(research)) {
        return json!({"mismatch": null, "serving": serving, "research": research,
            "detail": "рабочая или исследовательская модель не указана; совпадение не проверено"});
    }
    let (sd, rd) = (model_desc(s), model_desc(r));
    let pairs = [
        ("format", &sd.0, &rd.0),
        ("quantization", &sd.1, &rd.1),
        ("name", &sd.2, &rd.2),
    ];
    let diffs: Vec<&str> = pairs
        .iter()
        .filter(|(_, a, b)| !a.is_empty() && !b.is_empty() && a != b)
        .map(|(k, _, _)| *k)
        .collect();
    if diffs.is_empty() && !sd.2.is_empty() && sd.2 == rd.2 {
        return json!({"mismatch": false, "serving": serving, "research": research, "differences": [],
            "detail": "трасса снята на той же модели, что обслуживает запросы"});
    }
    if diffs.is_empty() {
        return json!({"mismatch": null, "serving": serving, "research": research, "differences": [],
            "detail": "не хватает данных, чтобы сравнить модели"});
    }
    json!({"mismatch": true, "serving": serving, "research": research, "differences": diffs,
        "detail": format!("исследовательская модель отличается от рабочей ({}): трасса одной не является измерением другой", diffs.join(", "))})
}

/// `research_capabilities(backend_configured)`. PyTorch в Rust-хабе нет: адаптер активаций недоступен.
fn research_capabilities(backend_configured: bool) -> Value {
    let hf_status = "unsupported";
    let hf = "нужна модель PyTorch в процессе исследования; torch/transformers на этом хабе не установлены";
    json!({"schema": "bfinspect.research_caps/1", "capabilities": {
        "logits_topk": {"supported": backend_configured, "status": if backend_configured { "available" } else { "unavailable" },
            "via": "llama.cpp /completion n_probs (top-k ≤ 20)",
            "reason": if backend_configured { "" } else { "исследовательский llama-server не указан" }},
        "logit_lens": {"supported": false, "status": hf_status, "reason": format!("llama-server не отдаёт скрытые состояния промежуточных слоёв; {hf}")},
        "attention": {"supported": false, "status": hf_status, "reason": format!("HTTP API llama-server не отдаёт веса внимания; {hf}")},
        "activation_patching": {"supported": false, "status": hf_status, "reason": format!("HTTP API llama-server не даёт доступа к активациям; {hf}")},
        "activation_ablation": {"supported": false, "status": hf_status, "reason": format!("HTTP API llama-server не даёт доступа к активациям; {hf}")},
        "moe_routing": {"supported": false, "status": "unsupported", "reason": "llama-server не сообщает маршрутизацию экспертов MoE"}},
        "torch": {"torch": false, "transformers": false, "status": "blocked",
            "reason": "требуется pip install torch transformers (загрузка, нужно разрешение владельца)"},
        "model_mismatch": model_mismatch(&Value::Null, &Value::Null), "caveats": research_caveats()})
}

fn activations_unsupported() -> Value {
    let caps = research_capabilities(true);
    json!({"supported": false, "error_code": "UNSUPPORTED_CAPABILITY", "capability": "activations", "backend": "llama.cpp",
        "reason": caps["capabilities"]["activation_patching"]["reason"], "reason_en": ACTIVATIONS_EN,
        "requires": caps["torch"]["reason"]})
}

/// Остановка трассы: отмена или исчерпан timeout_s.
enum Stop {
    Cancelled,
    Timeout,
    Err(ControlError),
}

impl From<ControlError> for Stop {
    fn from(e: ControlError) -> Self {
        Stop::Err(e)
    }
}

#[derive(Default)]
struct Store {
    /// (trace_id, владелец, запись) — от старых к новым; только память процесса.
    results: Vec<(String, String, Value)>,
    running: HashMap<String, Arc<AtomicBool>>,
}

fn store() -> std::sync::MutexGuard<'static, Store> {
    static S: std::sync::OnceLock<Mutex<Store>> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn require(enabled: bool) -> Result<(), ControlError> {
    if !enabled {
        return Err(ControlError::new(
            "ACCESS_DENIED",
            "Исследовательский инспектор выключен: это локальный режим, владелец включает его явно",
        ));
    }
    Ok(())
}

fn research_client(base_url: &str) -> Result<LlamaClient, ControlError> {
    let host = url_hostname(base_url);
    let scheme_ok = base_url
        .split_once("://")
        .is_some_and(|(s, _)| matches!(s.to_ascii_lowercase().as_str(), "http" | "https"));
    let Some(host) = host.filter(|_| scheme_ok) else {
        return Err(bad("Нужен адрес llama-server вида http://127.0.0.1:PORT"));
    };
    if !LOOPBACK.contains(&host.as_str()) {
        return Err(ControlError::new(
            "ACCESS_DENIED",
            "Исследование разрешено только с локального llama-server",
        ));
    }
    LlamaClient::new(base_url, 120.0)
        .map_err(|_| bad("Нужен адрес llama-server вида http://127.0.0.1:PORT"))
}

/// `_call`: запрос с учётом срока трассы.
fn rcall(
    c: &LlamaClient,
    path: &str,
    body: Option<&Value>,
    deadline: Instant,
) -> Result<Map<String, Value>, Stop> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Stop::Timeout);
    }
    let t = remaining.as_secs_f64().max(0.5);
    let data = match c.call(Via::Direct, path, body, Some(t), false) {
        Ok((d, _)) => d,
        Err(e) => {
            if Instant::now() >= deadline {
                return Err(Stop::Timeout);
            }
            return Err(Stop::Err(ControlError::new(
                "NODE_UNAVAILABLE",
                &format!("llama-server не ответил: {}", clip(&e.reason, 200)),
            )));
        }
    };
    match data {
        Value::Object(o) => Ok(o),
        _ => Err(Stop::Err(ControlError::new(
            "UNSUPPORTED_CAPABILITY",
            &format!("llama-server {path} вернул не объект JSON"),
        ))),
    }
}

struct Prepared {
    backend: Value,
    budget: Map<String, Value>,
    prompts: Value,
    prompt_tokens: [Vec<i64>; 2],
    candidate_tokens: Vec<(String, Vec<i64>)>,
    controls: Vec<(String, String, Vec<i64>)>,
}

fn bump(budget: &mut Map<String, Value>, k: &str, by: f64) {
    let cur = &budget[k];
    let v = match (cur.as_i64(), by.fract() == 0.0) {
        (Some(i), true) => json!(i + by as i64),
        _ => json!(cur.as_f64().unwrap_or(0.0) + by),
    };
    budget.insert(k.into(), v);
}

/// `_prepare`: личность движка, токенизация и бюджет запросов — до создания трассы.
fn prepare(c: &LlamaClient, spec: &Spec, deadline: Instant) -> Result<Prepared, ControlError> {
    let mut budget: Map<String, Value> =
        json!({"requests": 0, "tokenize_requests": 0, "prompt_tokens": 0,
        "evaluated_tokens": 0, "ms": 0})
        .as_object()
        .cloned()
        .unwrap_or_default();
    let props = match rcall(c, "/props", None, deadline) {
        Ok(p) => p,
        Err(Stop::Err(e)) => return Err(e),
        Err(_) => return Err(bad("timeout_s исчерпан до начала трассы")),
    };
    let n_ctx = number(
        props
            .get("default_generation_settings")
            .filter(|g| g.is_object())
            .and_then(|g| g.get("n_ctx")),
    );
    let backend = json!({"engine": "llama.cpp", "build": cleanv(props.get("build_info")),
        "model": basename(props.get("model_path")), "n_ctx": n_ctx, "source": "backend_reported"});
    let inner = |budget: &mut Map<String, Value>| -> Result<_, Stop> {
        let render = |budget: &mut Map<String, Value>,
                      prompt: &str,
                      prefix: &str|
         -> Result<String, Stop> {
            if !spec.chat_template {
                return Ok(format!("{prompt}{prefix}"));
            }
            bump(budget, "tokenize_requests", 1.0);
            let body = json!({"messages": [{"role": "user", "content": prompt}], "add_generation_prompt": true});
            let data = rcall(c, "/apply-template", Some(&body), deadline)?;
            match data.get("prompt").and_then(Value::as_str) {
                Some(p) => Ok(format!("{p}{prefix}")),
                None => Err(Stop::Err(ControlError::new(
                    "UNSUPPORTED_CAPABILITY",
                    "llama-server не применил шаблон чата (/apply-template)",
                ))),
            }
        };
        let tokens = |budget: &mut Map<String, Value>,
                      txt: &str,
                      special: bool,
                      field: &str|
         -> Result<Vec<i64>, Stop> {
            bump(budget, "tokenize_requests", 1.0);
            let body = json!({"content": txt, "add_special": special, "parse_special": special && spec.chat_template});
            let data = rcall(c, "/tokenize", Some(&body), deadline)?;
            let ids: Option<Vec<i64>> = data
                .get("tokens")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().map(|t| crate::util::as_int(Some(t))).collect());
            let Some(ids) = ids else {
                return Err(Stop::Err(ControlError::new(
                    "UNSUPPORTED_CAPABILITY",
                    "llama-server /tokenize вернул не список id токенов",
                )));
            };
            if special && ids.len() > L_PROMPT_TOKENS {
                return Err(Stop::Err(
                    bad(&format!("{field}: больше {L_PROMPT_TOKENS} токенов"))
                        .with("tokens", json!(ids.len())),
                ));
            }
            Ok(ids)
        };
        let base_r = render(budget, &spec.prompt_base, &spec.answer_prefix)?;
        let base = tokens(budget, &base_r, true, "prompt_base")?;
        let changed_r = render(budget, &spec.prompt_changed, &spec.answer_prefix)?;
        let changed = tokens(budget, &changed_r, true, "prompt_changed")?;
        let mut cands = vec![];
        for cand in &spec.candidates {
            let ids = tokens(budget, cand, false, "candidates")?;
            if ids.is_empty() || ids.len() as i64 > spec.max_candidate_tokens {
                return Err(Stop::Err(bad(&format!(
                    "candidates: «{cand}» занимает {} токенов, предел {}",
                    ids.len(),
                    spec.max_candidate_tokens
                ))));
            }
            cands.push((cand.clone(), ids));
        }
        let mut controls = vec![];
        for (prompt, expect, prefix) in &spec.controls {
            let r = render(budget, prompt, prefix)?;
            controls.push((
                prompt.clone(),
                expect.clone(),
                tokens(budget, &r, true, "controls.prompt")?,
            ));
        }
        Ok(([base, changed], cands, controls))
    };
    let (prompt_tokens, candidate_tokens, controls) = match inner(&mut budget) {
        Ok(x) => x,
        Err(Stop::Err(e)) => return Err(e),
        Err(_) => return Err(bad("timeout_s исчерпан при подготовке трассы")),
    };
    let mut prefixes: std::collections::HashSet<Vec<i64>> = Default::default();
    for (_, ids) in &candidate_tokens {
        for i in 0..ids.len() {
            prefixes.insert(ids[..i].to_vec());
        }
    }
    let need = 2 * prefixes.len() + controls.len();
    if need > L_REQUESTS {
        return Err(bad(&format!(
            "Трасса требует {need} запросов, предел {L_REQUESTS}"
        ))
        .with("requests", json!(need)));
    }
    let prompts = json!({"base": {"chars": spec.prompt_base.chars().count(), "tokens": prompt_tokens[0].len()},
        "changed": {"chars": spec.prompt_changed.chars().count(), "tokens": prompt_tokens[1].len()},
        "changed_span_chars": changed_span(&spec.prompt_base, &spec.prompt_changed),
        "chat_template": spec.chat_template, "planned_requests": need});
    Ok(Prepared {
        backend,
        budget,
        prompts,
        prompt_tokens,
        candidate_tokens,
        controls,
    })
}

fn store_record(s: &mut Store, owner: &str, rec: Value) {
    let id = py_str(&rec["trace_id"]);
    s.results.retain(|(k, _, _)| *k != id);
    s.results.push((id, owner.to_string(), rec));
    while s.results.len() > L_RESULTS {
        let Some(pos) = s
            .results
            .iter()
            .position(|(k, _, _)| !s.running.contains_key(k))
        else {
            break;
        };
        s.results.remove(pos);
    }
}

/// `ResearchInspector.get(trace_id, owner)`.
fn get(enabled: bool, id: &str, owner: &str) -> Result<Value, ControlError> {
    require(enabled)?;
    let mut s = store();
    let Some(pos) = s.results.iter().position(|(k, o, _)| k == id && o == owner) else {
        return Err(ControlError::new(
            "NOT_FOUND",
            &format!("Трасса не найдена: хранятся только последние {L_RESULTS}, в памяти процесса"),
        ));
    };
    let item = s.results.remove(pos);
    let rec = item.2.clone();
    s.results.push(item);
    Ok(rec)
}

/// `ResearchInspector.cancel(trace_id, owner)`: трасса останавливается перед следующим запросом к движку.
fn cancel(enabled: bool, id: &str, owner: &str) -> Result<Value, ControlError> {
    require(enabled)?;
    let s = store();
    let Some((_, _, rec)) = s.results.iter().find(|(k, o, _)| k == id && o == owner) else {
        return Err(ControlError::new("NOT_FOUND", "Трасса не найдена"));
    };
    let status = match s.running.get(id) {
        Some(ev) => {
            ev.store(true, Ordering::SeqCst);
            json!("cancelling")
        }
        None => rec["status"].clone(),
    };
    Ok(json!({"trace_id": id, "status": status}))
}

/// `ResearchInspector.compare_fact_change(base_url, spec, owner, background=True)`.
fn start(enabled: bool, base_url: &str, spec: &Value, owner: &str) -> Result<Value, ControlError> {
    require(enabled)?;
    let spec = validate_spec(spec)?;
    let client = research_client(base_url)?;
    let deadline = Instant::now() + Duration::from_secs_f64(spec.timeout_s);
    let started = Instant::now();
    let plan = prepare(&client, &spec, deadline)?;
    let trace_id = format!("t_{}", &crate::util::uuid_hex()[..16]);
    let serving = spec
        .serving_model
        .as_ref()
        .map(|s| json!(s))
        .unwrap_or(Value::Null);
    let record = json!({"schema": TRACE_SCHEMA, "trace_id": trace_id, "kind": "fact_change_logprob", "status": "running",
        "started_at": crate::util::now(), "finished_at": null, "storage": "memory_only", "error": "", "error_code": null,
        "backend": plan.backend, "model_mismatch": model_mismatch(&serving, &plan.backend["model"]),
        "prompts": plan.prompts, "caveats": research_caveats(), "activation_patching": activations_unsupported(),
        "budget_used": plan.budget, "limits": limits()});
    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut s = store();
        if !s.running.is_empty() {
            return Err(bad(
                "Уже идёт исследовательская трасса; дождитесь её или отмените",
            ));
        }
        s.running.insert(trace_id.clone(), cancel_flag.clone());
        store_record(&mut s, owner, record);
    }
    let id = trace_id.clone();
    std::thread::Builder::new()
        .name(format!("inspector-{id}"))
        .spawn(move || run(&id, &client, &spec, plan, &cancel_flag, deadline, started))
        .map_err(|e| ControlError::new("STORAGE", &e.to_string()))?;
    get(enabled, &trace_id, owner)
}

fn with_record(id: &str, f: impl FnOnce(&mut Value)) {
    let mut s = store();
    if let Some((_, _, r)) = s.results.iter_mut().find(|(k, _, _)| k == id) {
        f(r);
    }
}

fn ms_since(started: Instant) -> Value {
    json!((started.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0)
}

/// Python `'%.Ng' % x`.
fn fmt_g(x: f64, prec: usize) -> String {
    if x == 0.0 {
        return "0".into();
    }
    if !x.is_finite() {
        return if x.is_nan() {
            "nan".into()
        } else if x > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let sci = format!("{:.*e}", prec.saturating_sub(1), x);
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let strip = |s: &str| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if exp < -4 || exp >= prec as i32 {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", strip(mant), exp.abs())
    } else {
        let decimals = (prec as i32 - 1 - exp).max(0) as usize;
        strip(&format!("{x:.decimals$}"))
    }
}

fn norm(t: &str) -> String {
    let t = t.trim_start_matches([' ', '\t', '\r', '\n', '"', '\'', '«', '“', ':', '—', '-']);
    t.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// `_run`: пробы top-k для каждого кандидата на обоих промптах, затем контрольные примеры.
fn run(
    id: &str,
    c: &LlamaClient,
    spec: &Spec,
    plan: Prepared,
    cancel: &AtomicBool,
    deadline: Instant,
    started: Instant,
) {
    let mut budget = plan.budget.clone();
    let mut res = Map::new();
    let step = |budget: &mut Map<String, Value>,
                tokens: &[i64],
                n_predict: i64,
                n_probs: i64|
     -> Result<Map<String, Value>, Stop> {
        if cancel.load(Ordering::SeqCst) {
            return Err(Stop::Cancelled);
        }
        let body = json!({"prompt": tokens, "n_predict": n_predict, "temperature": 0.0, "n_probs": n_probs, "seed": 1234,
            "cache_prompt": spec.cache_prompt, "post_sampling_probs": false});
        let data = rcall(c, "/completion", Some(&body), deadline)?;
        bump(budget, "requests", 1.0);
        bump(budget, "prompt_tokens", tokens.len() as f64);
        let pn = number(
            data.get("timings")
                .filter(|t| t.is_object())
                .and_then(|t| t.get("prompt_n")),
        );
        if let Some(v) = pn.as_f64().filter(|v| *v != 0.0) {
            bump(budget, "evaluated_tokens", v);
        }
        let mut b = budget.clone();
        b.insert("ms".into(), ms_since(started));
        with_record(id, |r| r["budget_used"] = Value::Object(b));
        Ok(data)
    };
    let top = |data: &Map<String, Value>| -> Result<Vec<(i64, String, f64)>, Stop> {
        let empty = json!({});
        let first = data
            .get("completion_probabilities")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .filter(|f| f.is_object())
            .unwrap_or(&empty);
        let Some(items) = first.get("top_logprobs").and_then(Value::as_array) else {
            return Err(Stop::Err(ControlError::new(
                "UNSUPPORTED_CAPABILITY",
                "llama-server не вернул completion_probabilities.top_logprobs с id токенов",
            )));
        };
        let out: Vec<(i64, String, f64)> = items
            .iter()
            .filter_map(|t| {
                let id = crate::util::as_int(t.get("id"))?;
                let lp = t
                    .get("logprob")
                    .filter(|v| v.is_number())
                    .and_then(Value::as_f64)
                    .filter(|f| f.is_finite())?;
                let tok = clip(&py_str(t.get("token").unwrap_or(&json!(""))), 64);
                Some((id, tok, lp))
            })
            .collect();
        if out.is_empty() {
            return Err(Stop::Err(ControlError::new(
                "UNSUPPORTED_CAPABILITY",
                "llama-server вернул пустой top-k",
            )));
        }
        Ok(out)
    };
    type Memo = HashMap<Vec<i64>, Vec<(i64, String, f64)>>;
    let mut body = || -> Result<(), Stop> {
        let mut tops = Map::new();
        for (side, idx) in [("baseline", 0usize), ("changed", 1)] {
            let mut memo: Memo = HashMap::new();
            res.insert(side.into(), json!({}));
            for (cand, ids) in &plan.candidate_tokens {
                let prompt = &plan.prompt_tokens[idx];
                let (mut total, mut bounded, mut parts) = (0f64, false, vec![]);
                for (i, tid) in ids.iter().enumerate() {
                    let key = ids[..i].to_vec();
                    if !memo.contains_key(&key) {
                        let mut p = prompt.clone();
                        p.extend(&key);
                        let d = step(&mut budget, &p, 1, spec.top_k)?;
                        memo.insert(key.clone(), top(&d)?);
                    }
                    let list = &memo[&key];
                    let lp = match list.iter().enumerate().find(|(_, t)| t.0 == *tid) {
                        Some((rank, t)) => {
                            parts.push(json!({"id": tid, "piece": t.1, "logp": t.2, "rank": rank + 1, "bounded": false}));
                            t.2
                        }
                        None => {
                            // вне top-k известна только верхняя граница
                            let lp = list.iter().map(|t| t.2).fold(f64::INFINITY, f64::min);
                            bounded = true;
                            parts.push(json!({"id": tid, "piece": null, "logp": lp, "rank": null, "bounded": true}));
                            lp
                        }
                    };
                    total += lp;
                }
                let p = total.exp();
                let p_text = if bounded {
                    format!("< {}", fmt_g(p, 3))
                } else {
                    fmt_g(p, 4)
                };
                res[side][cand.as_str()] = json!({"p": p, "logp": total, "bounded": bounded, "tokens": parts, "p_text": p_text});
            }
            let first: Vec<Value> = memo
                .get(&vec![])
                .map(|l| {
                    l.iter()
                        .take(5)
                        .map(|t| json!({"token": t.1, "logprob": t.2}))
                        .collect()
                })
                .unwrap_or_default();
            tops.insert(side.into(), json!(first));
        }
        res.insert("next_token_top".into(), Value::Object(tops));
        let mut delta = Map::new();
        for cand in &spec.candidates {
            let (b, c) = (
                &res["baseline"][cand.as_str()],
                &res["changed"][cand.as_str()],
            );
            let rel = match (b["bounded"].as_bool(), c["bounded"].as_bool()) {
                (Some(false), Some(false)) => Some("="),
                (Some(true), Some(false)) => Some(">"),
                (Some(false), Some(true)) => Some("<"),
                _ => None,
            };
            let d =
                rel.map(|_| c["logp"].as_f64().unwrap_or(0.0) - b["logp"].as_f64().unwrap_or(0.0));
            let detail = match rel {
                Some("=") => "точно",
                Some(">") => "нижняя граница: базовое значение вне top-k",
                Some("<") => "верхняя граница: изменённое значение вне top-k",
                _ => "не определено: оба вне top-k",
            };
            delta.insert(
                cand.clone(),
                json!({"dlogp": d, "relation": rel, "ratio": d.map(f64::exp), "detail": detail}),
            );
        }
        res.insert("delta".into(), Value::Object(delta));
        let argmax = |scores: &Value| -> (Value, &'static str) {
            let mut best: Option<(&str, f64)> = None;
            for cand in &spec.candidates {
                let lp = scores[cand.as_str()]["logp"]
                    .as_f64()
                    .unwrap_or(f64::NEG_INFINITY);
                if best.is_none_or(|(_, b)| lp > b) {
                    best = Some((cand, lp));
                }
            }
            let Some((name, lp)) = best else {
                return (Value::Null, "");
            };
            if scores[name]["bounded"] == json!(true) {
                return (
                    Value::Null,
                    "не определён: лучший кандидат вне top-k, известна только верхняя граница",
                );
            }
            let ties = spec
                .candidates
                .iter()
                .filter(|c| scores[c.as_str()]["logp"].as_f64() == Some(lp))
                .count();
            if ties > 1 {
                return (Value::Null, "ничья");
            }
            (json!(name), "")
        };
        let (ab, nb) = argmax(&res["baseline"]);
        let (ac, nc) = argmax(&res["changed"]);
        res.insert("argmax_base".into(), ab);
        res.insert("argmax_changed".into(), ac);
        res.insert("argmax_note".into(), json!({"base": nb, "changed": nc}));
        res.insert("controls".into(), json!([]));
        for (prompt, expect, tokens) in &plan.controls {
            let d = step(&mut budget, tokens, spec.n_predict, 0)?;
            let txt = d.get("content").and_then(Value::as_str).unwrap_or("");
            let pass = !txt.is_empty() && norm(txt).starts_with(&norm(expect));
            if let Some(a) = res.get_mut("controls").and_then(Value::as_array_mut) {
                a.push(json!({"prompt": prompt, "expect": expect, "top1": clip(txt, 200), "pass": pass}));
            }
        }
        let all = res["controls"]
            .as_array()
            .is_some_and(|a| a.iter().all(|c| c["pass"] == json!(true)));
        res.insert("controls_passed".into(), json!(all));
        Ok(())
    };
    let outcome = body();
    let (status, error, code) = match outcome {
        Ok(()) => ("completed".to_string(), String::new(), Value::Null),
        Err(Stop::Cancelled) => (
            "cancelled".into(),
            "Трасса отменена до завершения; результаты частичные".into(),
            Value::Null,
        ),
        Err(Stop::Timeout) => (
            "timeout".into(),
            "Трасса прервана по timeout_s до завершения; результаты частичные".into(),
            Value::Null,
        ),
        Err(Stop::Err(e)) => ("failed".into(), e.message, json!(e.code)),
    };
    let mut s = store();
    if let Some((_, _, r)) = s.results.iter_mut().find(|(k, _, _)| k == id) {
        if let Some(o) = r.as_object_mut() {
            for (k, v) in res {
                o.insert(k, v);
            }
            o.insert("status".into(), json!(status));
            o.insert("error".into(), json!(error));
            o.insert("error_code".into(), code);
            o.insert("finished_at".into(), json!(crate::util::now()));
            let mut b = budget;
            b.insert("ms".into(), ms_since(started));
            o.insert("budget_used".into(), Value::Object(b));
        }
    }
    s.running.remove(id);
}

/// `_ext_inspector(op, body, ctx)`.
pub fn ext_inspector(
    app: &App,
    cp: &ControlPlane,
    op: &str,
    body: &Value,
    owner: &str,
    sup: bool,
) -> (u16, Value) {
    let node = body
        .get("node_id")
        .and_then(Value::as_str)
        .filter(|n| app.cfg().nodes.contains_key(*n))
        .map(str::to_string);
    if op == "inspector.status" {
        return (200, status(app, Some(cp), owner, node.as_deref()));
    }
    if !sup {
        return (
            403,
            json!({"error": "Исследовательский режим — только супер-админ", "error_code": "ACCESS_DENIED"}),
        );
    }
    let enabled = cp.enabled()
        && app
            .cfg()
            .settings
            .pointer("/memory_control/research_enabled")
            == Some(&json!(true));
    let id = match body.get("id") {
        Some(v) if truthy(Some(v)) => py_str(v),
        _ => String::new(),
    };
    let r = match op {
        "inspector.trace.start" => {
            let endpoint = node
                .as_deref()
                .and_then(|n| {
                    app.cfg()
                        .nodes
                        .get(n)
                        .and_then(|c| c.get("endpoint"))
                        .cloned()
                })
                .filter(|v| truthy(Some(v)))
                .map(|v| py_str(&v))
                .unwrap_or_default();
            let base = endpoint.split("/v1/").next().unwrap_or("").to_string();
            let spec = body
                .get("spec")
                .filter(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or_else(|| json!({}));
            start(enabled, &base, &spec, owner)
        }
        "inspector.trace.get" => get(enabled, &id, owner),
        "inspector.trace.cancel" => cancel(enabled, &id, owner),
        "inspector.trace.capabilities" => Ok(research_capabilities(node.is_some())),
        _ => {
            return (
                400,
                json!({"error": "Неизвестная операция инспектора", "error_code": "INVALID_REQUEST"}),
            )
        }
    };
    match r {
        Ok(v) => (200, v),
        Err(e) => (e.status(), e.as_dict()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g_format_like_python() {
        assert_eq!(fmt_g(0.5, 4), "0.5");
        assert_eq!(fmt_g(0.123456, 4), "0.1235");
        assert_eq!(fmt_g(1.0, 4), "1");
        assert_eq!(fmt_g(1.234e-5, 3), "1.23e-05");
        assert_eq!(fmt_g(0.0001, 4), "0.0001");
        assert_eq!(fmt_g(12345.0, 4), "1.234e+04");
    }

    #[test]
    fn spec_validation() {
        let ok = json!({"prompt_base": "a", "prompt_changed": "b", "candidates": ["x"]});
        let s = validate_spec(&ok).unwrap();
        assert_eq!((s.top_k, s.n_predict, s.max_candidate_tokens), (10, 4, 8));
        let e = validate_spec(&json!({})).unwrap_err();
        assert_eq!(e.message, "prompt_base: нужен непустой текст");
        let e = validate_spec(&json!({"zzz": 1, "aaa": 2})).unwrap_err();
        assert_eq!(e.as_dict()["detail"]["fields"], json!(["aaa", "zzz"]));
        let e = validate_spec(&json!({"prompt_base": "a", "prompt_changed": "a"})).unwrap_err();
        assert!(e.message.starts_with("prompt_changed должен"));
        let e = validate_spec(
            &json!({"prompt_base": "a", "prompt_changed": "b", "candidates": ["x"], "top_k": true}),
        )
        .unwrap_err();
        assert_eq!(e.message, "top_k: целое от 1 до 20");
        assert!(validate_spec(&json!([])).is_err());
    }

    #[test]
    fn research_gates() {
        assert_eq!(
            start(false, "", &json!({}), "o").unwrap_err().code,
            "ACCESS_DENIED"
        );
        let spec = json!({"prompt_base": "a", "prompt_changed": "b", "candidates": ["x"]});
        assert_eq!(
            start(true, "", &spec, "o").unwrap_err().code,
            "INVALID_REQUEST"
        );
        assert_eq!(
            start(true, "http://10.0.0.5:8080", &spec, "o")
                .unwrap_err()
                .code,
            "ACCESS_DENIED"
        );
        assert_eq!(get(true, "t_x", "o").unwrap_err().code, "NOT_FOUND");
    }

    #[test]
    fn mismatch_and_span() {
        let m = model_mismatch(
            &json!("C:/m/qwen-7b-q4_k_m.gguf"),
            &json!("qwen-7b-q8_0.gguf"),
        );
        assert_eq!(m["mismatch"], json!(true));
        assert_eq!(m["differences"], json!(["quantization", "name"]));
        assert_eq!(
            model_mismatch(&json!("a.gguf"), &json!("a.gguf"))["mismatch"],
            json!(false)
        );
        assert_eq!(
            changed_span("abcXdef", "abcYYdef"),
            json!({"base": 1, "changed": 2})
        );
        assert_eq!(norm("  «Paris is"), "paris is");
    }
}
