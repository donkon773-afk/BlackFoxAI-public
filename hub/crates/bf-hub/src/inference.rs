//! Адаптеры движков вывода (inference_adapters.py, llamacpp_client.py) и расширения BFCTL `inference.*`,
//! `context.plan` (23_devenv.py `_node_adapter`, `_ext_inference`, `_ext_context`).
//!
//! Честность как в Python: возможность «supported» только после того, как движок её показал; необязательное —
//! типизированный `unsupported` с причиной; каждое число помечено measured / backend_reported / estimated /
//! unavailable. Запросы к узлам идут по правилам кластера (`outbound::node_request_any`, как `node_urlopen`);
//! исследовательский инспектор ходит только к локальному llama-server напрямую.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::app::App;
use crate::context_budget as cb;
use crate::control::ControlError;
use crate::util::{clip, py_str, truthy};

pub const LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "::1"];
const TIMING_KEYS: [&str; 7] = [
    "cache_n",
    "prompt_n",
    "prompt_ms",
    "prompt_per_second",
    "predicted_n",
    "predicted_ms",
    "predicted_per_second",
];
const PROBE_TEXT_HEAD: &str = "BlackFox capability probe. The quick brown fox jumps";
pub const KV_BLOCK_API: &str = "llama-server отдаёт только состояние слота целиком (/slots save/restore): это обмен чекпоинтами, а не блоками KV";

fn ce(code: &str, msg: &str) -> ControlError {
    ControlError::new(code, msg)
}

/// `now_iso()` inference_adapters: UTC с суффиксом Z.
fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// `unsupported(feature, reason)`.
pub fn unsupported(feature: &str, reason: &str) -> Value {
    json!({"ok": false, "unsupported": true, "error_code": "UNSUPPORTED_CAPABILITY", "feature": feature, "reason": reason})
}

/// `metric(value, source, **extra)`: None всегда становится 'unavailable'.
fn metric(value: Value, source: &str, extra: &[(&str, Value)]) -> Value {
    let src = if value.is_null() {
        "unavailable"
    } else {
        source
    };
    let mut m = Map::new();
    m.insert("value".into(), value);
    m.insert("source".into(), json!(src));
    for (k, v) in extra {
        if !v.is_null() {
            m.insert(k.to_string(), v.clone());
        }
    }
    Value::Object(m)
}

fn is_num(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Number(_)))
}

/// `parse_timings(obj)`.
pub fn parse_timings(obj: &Value) -> Value {
    let Some(t) = obj.get("timings").and_then(Value::as_object) else {
        return json!({"source": "unavailable", "reason": "В ответе нет timings"});
    };
    let mut out = Map::new();
    for k in TIMING_KEYS {
        let v = t.get(k).filter(|v| is_num(Some(v))).cloned();
        out.insert(k.into(), v.unwrap_or(Value::Null));
    }
    out.insert("source".into(), json!("backend_reported"));
    Value::Object(out)
}

// ---- клиент llama-server ------------------------------------------------------------------------------------

/// `LlamaError(reason, status)`.
#[derive(Debug, Clone)]
pub struct LlamaError {
    pub reason: String,
    pub status: Option<u16>,
}

fn lerr(reason: &str) -> LlamaError {
    LlamaError {
        reason: reason.into(),
        status: None,
    }
}

/// Разбор адреса как `urllib.parse.urlsplit`: (схема, netloc, путь).
fn split_url(url: &str) -> Option<(String, String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let netloc = &rest[..end];
    let tail = &rest[end..];
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    Some((
        scheme.to_ascii_lowercase(),
        netloc.to_string(),
        tail[..path_end].to_string(),
    ))
}

/// `urlsplit(url).hostname`: без логина и порта, строчными, IPv6 без скобок.
pub fn url_hostname(url: &str) -> Option<String> {
    let (_, netloc, _) = split_url(url)?;
    let host = netloc.rsplit_once('@').map(|x| x.1).unwrap_or(&netloc);
    let h = if let Some(r) = host.strip_prefix('[') {
        r.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    (!h.is_empty()).then(|| h.to_ascii_lowercase())
}

/// Куда идут запросы: к узлу по правилам кластера или напрямую (только локальный llama-server).
#[derive(Clone, Copy)]
pub enum Via<'a> {
    Node(&'a App),
    Direct,
}

/// `LlamaClient(base_url, open_url, timeout)`.
#[derive(Clone)]
pub struct LlamaClient {
    pub base: String,
    pub timeout: f64,
}

impl LlamaClient {
    pub fn new(base_url: &str, timeout: f64) -> Result<Self, LlamaError> {
        let (scheme, netloc, path) =
            split_url(base_url).ok_or_else(|| lerr("unsupported_endpoint"))?;
        if !matches!(scheme.as_str(), "http" | "https") || netloc.contains('@') {
            return Err(lerr("unsupported_endpoint"));
        }
        let mut path = path.trim_end_matches('/').to_string();
        if path.ends_with("/v1") {
            path.truncate(path.len() - 3);
        }
        Ok(LlamaClient {
            base: format!("{scheme}://{netloc}{path}"),
            timeout,
        })
    }

    /// `call(path, body, method, timeout, raw)` -> (JSON или текст, мс).
    pub fn call(
        &self,
        via: Via<'_>,
        path: &str,
        body: Option<&Value>,
        timeout: Option<f64>,
        raw: bool,
    ) -> Result<(Value, f64), LlamaError> {
        let data = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
        let method = if data.is_some() { "POST" } else { "GET" };
        let url = format!("{}{}", self.base, path);
        let headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        let t = Duration::from_secs_f64(timeout.unwrap_or(self.timeout).max(0.001));
        let started = Instant::now();
        let reply = match via {
            Via::Node(app) => crate::outbound::node_request_any(
                app,
                method,
                &url,
                data.as_deref(),
                headers,
                t,
                false,
            )
            .map(|r| (r.status, r.body)),
            Via::Direct => crate::outbound::open(method, &url, data.as_deref(), &headers, t)
                .and_then(|o| {
                    let mut out = vec![];
                    o.body
                        .take(64 << 20)
                        .read_to_end(&mut out)
                        .map_err(|e| e.to_string())?;
                    Ok((o.status, out))
                }),
        };
        let (status, payload) = reply.map_err(|e| {
            let low = e.to_ascii_lowercase();
            let kind = if low.contains("timed out") || low.contains("timeout") {
                "TimeoutError"
            } else {
                "URLError"
            };
            lerr(&format!("unreachable: {kind}"))
        })?;
        if status >= 400 {
            let parsed: Value =
                serde_json::from_slice(if payload.is_empty() { b"{}" } else { &payload })
                    .unwrap_or(Value::Null);
            let detail = match parsed.get("error") {
                Some(Value::Object(o)) => o.get("message").map(py_str).unwrap_or_default(),
                Some(v) => py_str(v),
                None => String::new(),
            };
            return Err(LlamaError {
                reason: clip(&format!("http_{status} {detail}"), 300),
                status: Some(status),
            });
        }
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        let text = String::from_utf8_lossy(&payload);
        if raw {
            return Ok((json!(text), elapsed));
        }
        let fixed = crate::util::py_json_compat(&text, false);
        serde_json::from_str(&fixed)
            .map(|v| (v, elapsed))
            .map_err(|_| lerr("invalid_json"))
    }

    pub fn props(&self, via: Via<'_>) -> Result<Value, LlamaError> {
        Ok(self.call(via, "/props", None, Some(10.0), false)?.0)
    }

    pub fn slots(&self, via: Via<'_>) -> Result<Value, LlamaError> {
        Ok(self.call(via, "/slots", None, Some(10.0), false)?.0)
    }

    fn health(&self, via: Via<'_>) -> Result<Value, LlamaError> {
        Ok(self.call(via, "/health", None, Some(5.0), false)?.0)
    }

    /// Prometheus → {имя: значение}; нужен --metrics.
    pub fn metrics(&self, via: Via<'_>) -> Result<Map<String, Value>, LlamaError> {
        let (text, _) = self.call(via, "/metrics", None, Some(10.0), true)?;
        let mut out = Map::new();
        for line in text.as_str().unwrap_or("").lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (name, value) = line.split_once(' ').unwrap_or((line, ""));
            if let Ok(v) = value.trim().parse::<f64>() {
                out.insert(name.split('{').next().unwrap_or("").to_string(), json!(v));
            }
        }
        Ok(out)
    }
}

/// `_client(base_url, open_url, timeout)`.
fn client(base_url: &str, timeout: f64) -> Result<LlamaClient, ControlError> {
    LlamaClient::new(base_url, timeout).map_err(|_| {
        ce(
            "INVALID_REQUEST",
            "Неверный адрес backend (нужен http/https без логина в URL)",
        )
    })
}

// ---- адаптеры -------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Llama,
    OpenAI,
    LMStudio,
}

pub struct Adapter {
    kind: Kind,
    client: LlamaClient,
    hardware: String,
    model: Value,
    pub detection: Value,
    info: Option<Value>,
    gguf: Option<Value>,
    gguf_cache: Option<((String, u64, u128), Value)>,
}

fn reason_of(kind: Kind, feature: &str) -> &'static str {
    match (kind, feature) {
        (Kind::Llama, "kv_block_api") => KV_BLOCK_API,
        (Kind::Llama, "activation_hooks") => "Через HTTP API llama-server хуков активаций нет",
        (Kind::LMStudio, "kv_block_api") => "REST API LM Studio не даёт доступа к KV-кэшу",
        (Kind::LMStudio, "slot_checkpoint") => {
            "REST API LM Studio не сохраняет и не восстанавливает состояние контекста"
        }
        (Kind::LMStudio, "activation_hooks") => "У REST API LM Studio нет хуков активаций",
        (Kind::LMStudio, "kv_quantization") => "Тип KV задаётся в настройках загрузки модели LM Studio; через REST не виден и не меняется",
        (_, "kv_block_api") => {
            "OpenAI-совместимый API передаёт только текстовый контекст: доступа к KV нет"
        }
        (_, "slot_checkpoint") => "API не сохраняет и не восстанавливает состояние контекста",
        (_, "activation_hooks") => "Хуков активаций у провайдера нет",
        (_, "kv_quantization") => "Тип KV у провайдера не виден и не управляется через API",
        _ => "",
    }
}

fn basename(path: &str) -> &str {
    if cfg!(windows) {
        path.rsplit(['/', '\\']).next().unwrap_or("")
    } else {
        path.rsplit('/').next().unwrap_or("")
    }
}

impl Adapter {
    fn new(
        kind: Kind,
        endpoint: &str,
        hardware: &str,
        model: Value,
        timeout: f64,
    ) -> Result<Self, ControlError> {
        Ok(Adapter {
            kind,
            client: client(endpoint, timeout)?,
            hardware: hardware.into(),
            model,
            detection: Value::Null,
            info: None,
            gguf: None,
            gguf_cache: None,
        })
    }

    pub fn is_llama(&self) -> bool {
        self.kind == Kind::Llama
    }

    fn backend(&self) -> &'static str {
        match self.kind {
            Kind::Llama => "llama.cpp",
            Kind::OpenAI => "openai_compatible",
            Kind::LMStudio => "lmstudio",
        }
    }

    fn paths(&self) -> (&'static str, &'static str) {
        match self.kind {
            Kind::LMStudio => ("/api/v0/chat/completions", "/api/v0/models"),
            _ => ("/v1/chat/completions", "/v1/models"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rec(
        &self,
        recs: &mut Vec<Value>,
        fp: &str,
        build: &str,
        feature: &str,
        status: &str,
        evidence: &str,
        limits: &[&str],
    ) {
        recs.push(json!({"feature": feature, "status": status, "model_fingerprint": fp, "backend_build": build,
            "hardware": self.hardware, "evidence": evidence, "checked_at": now_iso(), "limitations": limits}));
    }

    fn report(&self, recs: Vec<Value>, ev: Map<String, Value>, info: Option<&Value>) -> Value {
        let g = |k: &str| {
            info.and_then(|i| i.get(k))
                .cloned()
                .unwrap_or_else(|| json!(""))
        };
        json!({"backend": self.backend(), "base_url": self.client.base, "checked_at": now_iso(),
            "model_fingerprint": g("model_fingerprint"), "fingerprint_method": g("fingerprint_method"),
            "backend_build": g("backend_build"), "hardware": self.hardware, "detection": self.detection,
            "records": recs, "evidence": ev})
    }

    /// `inspect_model(refresh)`.
    pub fn inspect_model(&mut self, app: &App, refresh: bool) -> Result<Value, ControlError> {
        if let Some(i) = self.info.as_ref().filter(|_| !refresh) {
            return Ok(i.clone());
        }
        match self.kind {
            Kind::Llama => self.inspect_llama(app),
            _ => self.inspect_openai(app),
        }
    }

    fn local(&self) -> bool {
        url_hostname(&self.client.base).is_some_and(|h| LOOPBACK.contains(&h.as_str()))
    }

    fn inspect_llama(&mut self, app: &App) -> Result<Value, ControlError> {
        let props = self.client.props(Via::Node(app)).map_err(|e| {
            ce(
                "NODE_UNAVAILABLE",
                &format!("llama-server недоступен: {}", e.reason),
            )
        })?;
        if !props.is_object() {
            return Err(ce(
                "NODE_UNAVAILABLE",
                "llama-server: /props вернул не объект",
            ));
        }
        let gs = props
            .get("default_generation_settings")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let s_or = |k: &str, d: &str| match props.get(k) {
            Some(v) if truthy(Some(v)) => py_str(v),
            _ => d.to_string(),
        };
        let build = s_or("build_info", "unknown");
        let path = s_or("model_path", "");
        let mut gguf = None;
        let why;
        if !path.is_empty() && self.local() {
            match self.read_gguf(&path) {
                Ok(g) => {
                    gguf = Some(g);
                    why = String::new();
                }
                Err(e) => why = e.message,
            }
        } else {
            why = "Файл модели не на этом ПК (сервер не локальный): передайте gguf_path".into();
        }
        let (fingerprint, method, summary) = if let Some(g) = &gguf {
            let fp = cb::gguf_fingerprint(g);
            let m = &g["metadata"];
            let arch = py_str(&g["architecture"]);
            let mk = |k: &str| m.get(format!("{arch}.{k}")).cloned().unwrap_or(Value::Null);
            (
                py_str(&fp["fingerprint"]),
                py_str(&fp["method"]),
                json!({"available": true, "architecture": g["architecture"], "name": m.get("general.name"),
                    "file_type": m.get("general.file_type"), "context_length": cb::model_context_limit(Some(g)),
                    "block_count": mk("block_count"), "head_count": mk("attention.head_count"),
                    "head_count_kv": mk("attention.head_count_kv"), "file_bytes": g["file_bytes"],
                    "tensor_count": g["tensor_count"], "header_digest": g["header_digest"],
                    "weights_sample_digest": g["weights_sample_digest"]}),
            )
        } else {
            (
                crate::control::digest(&json!({"model_file": basename(&path), "build": build})),
                "path_only".to_string(),
                json!({"available": false, "reason": why}),
            )
        };
        self.gguf = gguf;
        let info = json!({"backend": self.backend(), "backend_build": build, "model_path": path,
            "model_fingerprint": fingerprint, "fingerprint_method": method, "fingerprint_strong": method != "path_only",
            "n_ctx": metric(gs.get("n_ctx").cloned().unwrap_or(Value::Null), "backend_reported", &[]),
            "total_slots": metric(props.get("total_slots").cloned().unwrap_or(Value::Null), "backend_reported", &[]),
            "modalities": props.get("modalities"), "chat_template_caps": props.get("chat_template_caps"),
            "gguf": summary});
        self.info = Some(info.clone());
        Ok(info)
    }

    /// Чтение заголовка с кэшем по (путь, размер, mtime).
    fn read_gguf(&mut self, source: &str) -> Result<Value, ControlError> {
        let md = std::fs::metadata(source).map_err(|e| {
            ce(
                "INVALID_REQUEST",
                &format!("GGUF: файл недоступен ({})", cb::os_error_name(&e)),
            )
        })?;
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let abs = std::path::absolute(source)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| source.to_string());
        let key = (abs, md.len(), mtime);
        if let Some((k, v)) = &self.gguf_cache {
            if *k == key {
                return Ok(v.clone());
            }
        }
        let info = cb::read_gguf_metadata(source)?;
        self.gguf_cache = Some((key, info.clone()));
        Ok(info)
    }

    /// `model_meta()`: метаданные GGUF, если их удалось прочесть.
    pub fn model_meta(&mut self, app: &App) -> Option<Value> {
        if self.kind != Kind::Llama {
            return None;
        }
        if self.info.is_none() && self.inspect_model(app, false).is_err() {
            return None;
        }
        self.gguf.clone()
    }

    fn list_models(
        &self,
        app: &App,
        ev: &mut Map<String, Value>,
    ) -> Result<Vec<Value>, LlamaError> {
        let (data, _) =
            self.client
                .call(Via::Node(app), self.paths().1, None, Some(10.0), false)?;
        let rows: Vec<Map<String, Value>> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_object)
                    .filter(|m| truthy(m.get("id")))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if self.kind == Kind::LMStudio {
            let keys = [
                "id",
                "type",
                "state",
                "arch",
                "quantization",
                "compatibility_type",
                "max_context_length",
                "loaded_context_length",
            ];
            ev.insert(
                "models".into(),
                Value::Array(
                    rows.iter()
                        .map(|m| {
                            Value::Object(
                                keys.iter()
                                    .filter_map(|k| m.get(*k).map(|v| (k.to_string(), v.clone())))
                                    .collect(),
                            )
                        })
                        .collect(),
                ),
            );
            let loaded: Vec<Value> = rows
                .iter()
                .filter(|m| {
                    m.get("state") == Some(&json!("loaded"))
                        && !matches!(
                            m.get("type").and_then(Value::as_str),
                            Some("embeddings" | "embedding")
                        )
                })
                .map(|m| m["id"].clone())
                .collect();
            let mut ids = loaded.clone();
            ids.extend(
                rows.iter()
                    .map(|m| m["id"].clone())
                    .filter(|id| !loaded.contains(id)),
            );
            return Ok(ids);
        }
        ev.insert(
            "models".into(),
            Value::Array(rows.iter().map(|m| json!({"id": m["id"]})).collect()),
        );
        Ok(rows.iter().map(|m| m["id"].clone()).collect())
    }

    fn inspect_openai(&mut self, app: &App) -> Result<Value, ControlError> {
        let mut ev = Map::new();
        let ids = self.list_models(app, &mut ev).map_err(|e| {
            ce(
                "NODE_UNAVAILABLE",
                &format!("{} недоступен: {}", self.backend(), e.reason),
            )
        })?;
        let model = if truthy(Some(&self.model)) {
            self.model.clone()
        } else {
            ids.first().cloned().unwrap_or(Value::Null)
        };
        let models = ev.remove("models").unwrap_or_else(|| json!([]));
        let mut info = json!({"backend": self.backend(), "model": model, "backend_build": "unknown",
            "model_fingerprint": crate::control::digest(&json!({"backend": self.backend(), "model": model})),
            "fingerprint_method": "model_id_only", "fingerprint_strong": false,
            "context_limit": metric(Value::Null, "unavailable", &[("reason", json!("API не сообщает предел контекста"))]),
            "models": models});
        if self.kind == Kind::LMStudio {
            let row = info["models"]
                .as_array()
                .and_then(|a| a.iter().find(|m| m.get("id") == Some(&info["model"])))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let loaded_len = row.get("loaded_context_length").filter(|v| truthy(Some(v)));
            let limit = loaded_len.or(row.get("max_context_length"));
            let lim = limit
                .filter(|v| crate::util::as_int(Some(v)).is_some())
                .cloned();
            info["context_limit"] = metric(
                lim.unwrap_or(Value::Null),
                "backend_reported",
                &[(
                    "field",
                    json!(if loaded_len.is_some() {
                        "loaded_context_length"
                    } else {
                        "max_context_length"
                    }),
                )],
            );
            info["loaded"] = json!(row.get("state") == Some(&json!("loaded")));
        }
        self.info = Some(info.clone());
        Ok(info)
    }

    /// `discover_capabilities(probe)`: probe — короткий настоящий запрос к узлу (только супер-админ).
    pub fn discover_capabilities(&mut self, app: &App, probe: bool) -> Value {
        match self.kind {
            Kind::Llama => self.discover_llama(app, probe),
            _ => self.discover_openai(app, probe),
        }
    }

    fn discover_llama(&mut self, app: &App, probe_logprobs: bool) -> Value {
        let via = Via::Node(app);
        let (mut ev, mut recs) = (Map::new(), vec![]);
        let health = self
            .client
            .health(via)
            .unwrap_or_else(|e| json!({"error": e.reason}));
        ev.insert("health".into(), health.clone());
        let healthy = health.get("status") == Some(&json!("ok"));
        let mut info = None;
        if healthy {
            match self.inspect_model(app, true) {
                Ok(i) => info = Some(i),
                Err(e) => {
                    ev.insert("props".into(), json!({"error": e.message}));
                }
            }
        }
        let (fp, build) = info
            .as_ref()
            .map(|i| (py_str(&i["model_fingerprint"]), py_str(&i["backend_build"])))
            .unwrap_or_default();
        let hstatus = if healthy { "supported" } else { "unsupported" };
        let hjson = crate::util::dumps(&health);
        self.rec(
            &mut recs,
            &fp,
            &build,
            "health",
            hstatus,
            &format!("GET /health → {}", clip(&hjson, 200)),
            &[],
        );
        let Some(info) = info else {
            for f in [
                "slots",
                "metrics",
                "tokenize",
                "text_generation",
                "logprobs",
                "prefix_cache",
                "slot_checkpoint",
                "kv_quantization",
            ] {
                self.rec(
                    &mut recs,
                    &fp,
                    &build,
                    f,
                    "unverified",
                    "Сервер не готов или /props недоступен: проверка не выполнялась",
                    &[],
                );
            }
            return self.report(recs, ev, None);
        };
        let mut props = info.clone();
        if let Some(o) = props.as_object_mut() {
            o.shift_remove("gguf");
        }
        ev.insert("props".into(), props);
        ev.insert("gguf".into(), info["gguf"].clone());
        let r = |s: &Self, recs: &mut Vec<Value>, f: &str, st: &str, e: &str, l: &[&str]| {
            s.rec(recs, &fp, &build, f, st, e, l)
        };
        match self.client.slots(via) {
            Ok(raw) => {
                let slots: Vec<Value> = raw
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter(|s| s.is_object())
                            .map(|s| json!({"id": s.get("id"), "n_ctx": s.get("n_ctx"), "is_processing": s.get("is_processing")}))
                            .collect()
                    })
                    .unwrap_or_default();
                let mut ctx: Vec<i64> = slots
                    .iter()
                    .filter_map(|s| crate::util::as_int(s.get("n_ctx")))
                    .collect();
                ctx.sort();
                ctx.dedup();
                let ev_s = format!(
                    "GET /slots → {} слот(ов), n_ctx={}",
                    slots.len(),
                    crate::util::dumps(&json!(ctx))
                );
                ev.insert("slots".into(), json!(slots));
                r(self, &mut recs, "slots", "supported", &ev_s, &[]);
            }
            Err(e) => {
                ev.insert("slots".into(), json!({"error": e.reason}));
                r(
                    self,
                    &mut recs,
                    "slots",
                    "unsupported",
                    &format!("GET /slots → {}", e.reason),
                    &["Без /slots нет n_ctx слота и проверки занятости"],
                );
            }
        }
        match self.client.metrics(via) {
            Ok(m) => {
                let mut names: Vec<&String> =
                    m.keys().filter(|k| k.starts_with("llamacpp:")).collect();
                names.sort();
                let st = if names.is_empty() {
                    "unsupported"
                } else {
                    "supported"
                };
                let e = format!("GET /metrics → {} показателей llamacpp:*", names.len());
                ev.insert("metrics_names".into(), json!(names));
                r(self, &mut recs, "metrics", st, &e, &[]);
            }
            Err(e) => r(
                self,
                &mut recs,
                "metrics",
                "unsupported",
                &format!("GET /metrics → {}", e.reason),
                &["Нужен запуск llama-server с --metrics"],
            ),
        }
        let tok = self.client.call(
            via,
            "/tokenize",
            Some(&json!({"content": clip(PROBE_TEXT_HEAD, 48), "add_special": false, "parse_special": false})),
            None,
            false,
        );
        match tok {
            Ok((data, _)) => match data.as_object().map(|o| o.get("tokens")) {
                Some(Some(tokens)) => {
                    let n = match tokens {
                        Value::Array(a) => a.len(),
                        Value::String(s) => s.chars().count(),
                        Value::Object(o) => o.len(),
                        _ => 0,
                    };
                    let ok = tokens.as_array().is_some_and(|a| !a.is_empty());
                    r(
                        self,
                        &mut recs,
                        "tokenize",
                        if ok { "supported" } else { "unsupported" },
                        &format!("POST /tokenize → {n} токенов"),
                        &[],
                    );
                }
                Some(None) => r(
                    self,
                    &mut recs,
                    "tokenize",
                    "unsupported",
                    "POST /tokenize → KeyError",
                    &[],
                ),
                None => r(
                    self,
                    &mut recs,
                    "tokenize",
                    "unsupported",
                    "POST /tokenize → TypeError",
                    &[],
                ),
            },
            Err(e) => r(
                self,
                &mut recs,
                "tokenize",
                "unsupported",
                &format!("POST /tokenize → {}", e.reason),
                &[],
            ),
        }
        if probe_logprobs {
            let body = json!({"prompt": "Hello", "n_predict": 1, "temperature": 0.0, "cache_prompt": false, "seed": 1234, "n_probs": 2});
            match self
                .client
                .call(via, "/completion", Some(&body), None, false)
            {
                Ok((data, _)) => {
                    let t = parse_timings(&data);
                    let e = format!(
                        "POST /completion n_predict=1 → predicted_n={} prompt_n={} prompt_ms={}",
                        py_str(t.get("predicted_n").unwrap_or(&Value::Null)),
                        py_str(t.get("prompt_n").unwrap_or(&Value::Null)),
                        py_str(t.get("prompt_ms").unwrap_or(&Value::Null))
                    );
                    r(self, &mut recs, "text_generation", "supported", &e, &[]);
                    let first = data
                        .get("completion_probabilities")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .filter(|f| f.is_object())
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let top = first
                        .get("top_logprobs")
                        .filter(|v| truthy(Some(v)))
                        .or_else(|| first.get("probs"));
                    match top.and_then(Value::as_array).filter(|a| !a.is_empty()) {
                        Some(a) => {
                            let e = format!(
                                "n_probs=2 → {} альтернатив(ы), logprob={}",
                                a.len(),
                                py_str(first.get("logprob").unwrap_or(&Value::Null))
                            );
                            r(self, &mut recs, "logprobs", "supported", &e, &[]);
                        }
                        None => r(
                            self,
                            &mut recs,
                            "logprobs",
                            "unsupported",
                            "n_probs=2 → в ответе нет completion_probabilities",
                            &[],
                        ),
                    }
                }
                Err(e) => {
                    r(
                        self,
                        &mut recs,
                        "text_generation",
                        "unverified",
                        &format!("POST /completion → {}", e.reason),
                        &[],
                    );
                    r(
                        self,
                        &mut recs,
                        "logprobs",
                        "unverified",
                        &format!("Генерация не прошла: {}", e.reason),
                        &[],
                    );
                }
            }
        } else {
            r(
                self,
                &mut recs,
                "text_generation",
                "unverified",
                "Проба генерации не запускалась",
                &[],
            );
            r(
                self,
                &mut recs,
                "logprobs",
                "unverified",
                "Проба n_probs не запускалась",
                &[],
            );
        }
        r(
            self,
            &mut recs,
            "prefix_cache",
            "unverified",
            "Повтор префикса не наблюдался: вызовите observe_prefix_cache()",
            &[],
        );
        r(
            self,
            &mut recs,
            "slot_checkpoint",
            "unverified",
            "Проба save/restore не запрашивалась (probe_checkpoint=True, нужен --slot-save-path)",
            &[],
        );
        r(
            self,
            &mut recs,
            "kv_quantization",
            "unverified",
            "Тип K/V задаётся флагами запуска -ctk/-ctv и через HTTP не сообщается",
            &[
                "Q4 KV экспериментальный до отчёта качества",
                "Квантованный V требует flash attention",
            ],
        );
        r(
            self,
            &mut recs,
            "kv_block_api",
            "unsupported",
            KV_BLOCK_API,
            &[],
        );
        r(
            self,
            &mut recs,
            "activation_hooks",
            "unsupported",
            reason_of(Kind::Llama, "activation_hooks"),
            &[],
        );
        self.report(recs, ev, Some(&info))
    }

    fn discover_openai(&mut self, app: &App, probe_generation: bool) -> Value {
        let (mut ev, mut recs) = (Map::new(), vec![]);
        let info = match self.inspect_model(app, true) {
            Ok(i) => {
                ev.insert("models".into(), i["models"].clone());
                Some(i)
            }
            Err(e) => {
                ev.insert("models".into(), json!({"error": e.message}));
                None
            }
        };
        let (fp, build) = info
            .as_ref()
            .map(|i| (py_str(&i["model_fingerprint"]), py_str(&i["backend_build"])))
            .unwrap_or_default();
        let (chat_path, models_path) = self.paths();
        let listing = match &info {
            Some(i) => clip(
                &i["models"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|m| py_str(&m["id"]))
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default(),
                200,
            ),
            None => py_str(&ev["models"]["error"]),
        };
        let st = if info.is_some() {
            "supported"
        } else {
            "unsupported"
        };
        self.rec(
            &mut recs,
            &fp,
            &build,
            "model_listing",
            st,
            &format!("GET {models_path} → {listing}"),
            &[],
        );
        let model = info
            .as_ref()
            .map(|i| i["model"].clone())
            .unwrap_or(Value::Null);
        if probe_generation && truthy(Some(&model)) {
            let run = self.chat_probe(app, &model);
            ev.insert(
                "generation".into(),
                json!({"status": run.get("status"), "usage": run.get("usage"), "ttft": run.get("ttft"), "reason": run.get("reason")}),
            );
            let ok = run.get("ok") == Some(&json!(true));
            let what = if ok {
                py_str(&run["status"])
            } else {
                py_str(run.get("reason").unwrap_or(&Value::Null))
            };
            self.rec(
                &mut recs,
                &fp,
                &build,
                "text_generation",
                if ok { "supported" } else { "unverified" },
                &format!("POST {chat_path} max_tokens=1 → {what}"),
                &[],
            );
            let seen: Vec<String> = run
                .get("usage")
                .and_then(Value::as_object)
                .map(|u| {
                    u.iter()
                        .filter(|(_, v)| v.get("source") == Some(&json!("backend_reported")))
                        .map(|(k, _)| k.clone())
                        .collect()
                })
                .unwrap_or_default();
            let st = if seen.is_empty() {
                "unverified"
            } else {
                "supported"
            };
            let list = if seen.is_empty() {
                "нет".to_string()
            } else {
                seen.join(", ")
            };
            self.rec(
                &mut recs,
                &fp,
                &build,
                "usage_metrics",
                st,
                &format!("usage в ответе: {list}"),
                &[],
            );
        } else {
            self.rec(
                &mut recs,
                &fp,
                &build,
                "text_generation",
                "unverified",
                "Проба генерации не запускалась (probe_generation=True)",
                &[],
            );
            self.rec(
                &mut recs,
                &fp,
                &build,
                "usage_metrics",
                "unverified",
                "Ответ с usage не наблюдался",
                &[],
            );
        }
        self.rec(
            &mut recs,
            &fp,
            &build,
            "logprobs",
            "unverified",
            "Не проверялось",
            &[],
        );
        self.rec(
            &mut recs,
            &fp,
            &build,
            "prefix_cache",
            "unverified",
            "Кэш префикса провайдера не наблюдался (нет cache_n/cached_tokens)",
            &[],
        );
        for f in [
            "slot_checkpoint",
            "kv_quantization",
            "kv_block_api",
            "activation_hooks",
        ] {
            self.rec(
                &mut recs,
                &fp,
                &build,
                f,
                "unsupported",
                reason_of(self.kind, f),
                &[],
            );
        }
        self.report(recs, ev, info.as_ref())
    }

    /// Проба генерации OpenAI-совместимого API: max_tokens=1 (`generate` → `_chat`).
    fn chat_probe(&self, app: &App, model: &Value) -> Value {
        let eid = format!("probe-{}", &crate::util::uuid_hex()[..8]);
        let body = json!({"model": model, "messages": [{"role": "user", "content": "Hi"}], "max_tokens": 1,
            "temperature": 0.0, "stream": false});
        let base = json!({"execution_id": eid, "epoch": 0});
        let finish = |status: &str, mut extra: Value| {
            let mut out = json!({"ok": status == "completed", "execution_id": base["execution_id"], "epoch": 0, "status": status});
            if let (Some(o), Some(e)) = (out.as_object_mut(), extra.as_object_mut()) {
                o.append(e);
            }
            out
        };
        let (data, elapsed) = match self.client.call(
            Via::Node(app),
            self.paths().0,
            Some(&body),
            None,
            false,
        ) {
            Ok(x) => x,
            Err(e) => {
                return finish(
                    "failed",
                    json!({"error_code": "NODE_UNAVAILABLE", "reason": format!("{}: {}", self.backend(), e.reason)}),
                )
            }
        };
        let choice = data
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .filter(|c| c.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let content = choice
            .pointer("/message/content")
            .filter(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or_else(|| json!(""));
        let usage_in = data
            .get("usage")
            .filter(|u| u.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let mut usage = Map::new();
        for k in ["prompt_tokens", "completion_tokens", "total_tokens"] {
            let v = usage_in
                .get(k)
                .filter(|v| crate::util::as_int(Some(v)).is_some())
                .cloned()
                .unwrap_or(Value::Null);
            usage.insert(k.into(), metric(v, "backend_reported", &[]));
        }
        if let Some(c) = usage_in
            .pointer("/prompt_tokens_details/cached_tokens")
            .filter(|v| crate::util::as_int(Some(v)).is_some())
        {
            usage.insert(
                "cached_tokens".into(),
                metric(c.clone(), "backend_reported", &[]),
            );
        }
        let stats = data
            .get("stats")
            .filter(|s| s.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let ttft = if self.kind == Kind::LMStudio {
            for k in ["tokens_per_second", "generation_time"] {
                if let Some(v) = stats.get(k).filter(|v| v.is_number()) {
                    usage.insert(k.into(), metric(v.clone(), "backend_reported", &[]));
                }
            }
            let v = stats
                .get("time_to_first_token")
                .and_then(Value::as_f64)
                .map(|x| json!((x * 1000.0 * 10.0).round() / 10.0))
                .unwrap_or(Value::Null);
            metric(v, "backend_reported", &[("unit", json!("ms"))])
        } else {
            metric(
                Value::Null,
                "unavailable",
                &[(
                    "reason",
                    json!("Нестриминговый вызов: время до первого токена не наблюдается"),
                )],
            )
        };
        finish(
            "completed",
            json!({"content": content, "usage": usage, "timings": parse_timings(&data), "ttft": ttft,
                "wall_ms": metric(json!((elapsed * 10.0).round() / 10.0), "measured", &[("note", json!("клиентское время"))]),
                "finish_reason": choice.get("finish_reason"), "model": data.get("model")}),
        )
    }
}

/// `detect_adapter(endpoint, ...)`: llama.cpp, если /props отдаёт build_info; LM Studio, если строки /api/v0/models
/// несут state; иначе OpenAI-совместимый.
pub fn detect_adapter(
    app: &App,
    endpoint: &str,
    hardware: &str,
    model: Value,
    timeout: f64,
) -> Result<Adapter, ControlError> {
    let probe = client(endpoint, 10.0)?;
    let via = Via::Node(app);
    let mut tried: Vec<String> = vec![];
    match probe.props(via) {
        Ok(props) if props.is_object() && truthy(props.get("build_info")) => {
            let mut a = Adapter::new(Kind::Llama, endpoint, hardware, model, timeout)?;
            a.detection = json!({"kind": "llama.cpp", "evidence": format!("GET /props → build_info={}", py_str(&props["build_info"])), "reachable": true});
            return Ok(a);
        }
        Ok(_) => tried.push("/props: нет build_info".into()),
        Err(e) => tried.push(format!("/props: {}", e.reason)),
    }
    match probe.call(via, "/api/v0/models", None, Some(10.0), false) {
        Ok((data, _)) => {
            let rows = data.get("data").and_then(Value::as_array);
            match rows {
                Some(r)
                    if !r.is_empty()
                        && r.iter()
                            .all(|m| m.as_object().is_some_and(|o| o.contains_key("state"))) =>
                {
                    let mut a = Adapter::new(Kind::LMStudio, endpoint, hardware, model, timeout)?;
                    a.detection = json!({"kind": "lmstudio", "evidence": format!("GET /api/v0/models → {} моделей с полем state", r.len()), "reachable": true});
                    return Ok(a);
                }
                _ => tried.push("/api/v0/models: нет поля state".into()),
            }
        }
        Err(e) => tried.push(format!("/api/v0/models: {}", e.reason)),
    }
    let mut a = Adapter::new(Kind::OpenAI, endpoint, hardware, model, timeout)?;
    let reachable = !tried.iter().all(|t| t.contains(": unreachable"));
    a.detection =
        json!({"kind": "openai_compatible", "evidence": tried.join("; "), "reachable": reachable});
    Ok(a)
}

type Shared = Arc<Mutex<Adapter>>;
type Cache = HashMap<String, (String, Shared, Instant)>;

fn adapters() -> std::sync::MutexGuard<'static, Cache> {
    static A: std::sync::OnceLock<Mutex<Cache>> = std::sync::OnceLock::new();
    A.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// `_control_open`: узел ещё без вида движка — определение в фоне (`_node_adapter` поставит `kind = llamacpp`),
/// и точный счёт токенов памяти начинается, как только оно закончится. Ход это не задерживает; одно на узел.
static DETECTING: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);

/// Дождаться идущего определения движка узла не дольше `max` (сразу — если его нет). Подготовка запроса у Rust
/// быстрее, чем у Python, и без этого первый ход после добавления узла всегда шёл с оценкой токенов.
pub fn await_detection(node: &str, max: Duration) {
    let deadline = Instant::now() + max;
    while Instant::now() < deadline {
        let busy = DETECTING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|s| s.contains(node));
        if !busy {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn detect_in_background(node: &str) {
    let lock = || DETECTING.lock().unwrap_or_else(|e| e.into_inner());
    if !lock()
        .get_or_insert_with(Default::default)
        .insert(node.to_string())
    {
        return;
    }
    let key = node.to_string();
    let done = key.clone();
    let spawned = std::thread::Builder::new()
        .name("bfctl-detect".into())
        .spawn(move || {
            if let Some(app) = crate::app::global() {
                let _ = node_adapter(&app, &key);
            }
            if let Some(s) = lock().as_mut() {
                s.remove(&key);
            }
        });
    if spawned.is_err() {
        if let Some(s) = lock().as_mut() {
            s.remove(&done);
        }
    }
}

/// `_node_adapter(node_key)`: определение по ответам самого адреса, кэш 5 минут (и неудач тоже).
fn node_adapter(app: &App, node: &str) -> Result<Shared, ControlError> {
    let (endpoint, hardware, model) = {
        let c = app.cfg();
        let cfg = c.nodes.get(node).cloned().unwrap_or_else(|| json!({}));
        let endpoint = cfg
            .get("endpoint")
            .filter(|v| truthy(Some(v)))
            .map(py_str)
            .unwrap_or_default();
        let hardware = cfg
            .get("name")
            .map(|v| clip(&py_str(v), 80))
            .unwrap_or_default();
        (
            endpoint,
            hardware,
            cfg.get("model").cloned().unwrap_or(Value::Null),
        )
    };
    if let Some((ep, a, at)) = adapters().get(node) {
        if *ep == endpoint && at.elapsed() < Duration::from_secs(300) {
            return Ok(a.clone());
        }
    }
    let base = endpoint.split("/v1/").next().unwrap_or("").to_string();
    let adapter = detect_adapter(app, &base, &hardware, model, 60.0)?;
    let llama = adapter.detection.get("kind") == Some(&json!("llama.cpp"));
    let shared = Arc::new(Mutex::new(adapter));
    adapters().insert(node.to_string(), (endpoint, shared.clone(), Instant::now()));
    if llama {
        let mut c = app.cfg();
        if let Some(cfg) = c.nodes.get_mut(node).and_then(Value::as_object_mut) {
            if !truthy(cfg.get("kind")) {
                cfg.insert("kind".into(), json!("llamacpp"));
            }
        }
    }
    Ok(shared)
}

fn lock(a: &Shared) -> std::sync::MutexGuard<'_, Adapter> {
    a.lock().unwrap_or_else(|e| e.into_inner())
}

/// `_needs_node(op)`: операция узла без узла — доступна и говорит, что ей нужно.
fn needs_node(app: &App, op: &str) -> (u16, Value) {
    let c = app.cfg();
    let nodes: Vec<&String> = c
        .nodes
        .iter()
        .filter(|(_, n)| n.get("enabled").is_none_or(|v| truthy(Some(v))))
        .map(|(k, _)| k)
        .take(50)
        .collect();
    (
        200,
        json!({"available": true, "op": op, "needs": "node_id", "nodes": nodes}),
    )
}

/// Узел из тела: None — не указан (needs_node), Some(false) — не найден.
fn node_of(app: &App, body: &Value) -> Option<Result<String, ()>> {
    let v = body.get("node_id").filter(|v| truthy(Some(v)))?;
    Some(match v.as_str() {
        Some(s) if app.cfg().nodes.contains_key(s) => Ok(s.to_string()),
        _ => Err(()),
    })
}

fn not_found() -> (u16, Value) {
    (
        404,
        json!({"error": "Узел не найден", "error_code": "NOT_FOUND"}),
    )
}

fn unknown_op() -> (u16, Value) {
    (
        400,
        json!({"error": "Неизвестная операция", "error_code": "INVALID_REQUEST"}),
    )
}

fn err(e: ControlError) -> (u16, Value) {
    (e.status(), e.as_dict())
}

/// `_ext_inference(op, body, ctx)`.
pub fn ext_inference(app: &App, op: &str, body: &Value, sup: bool) -> (u16, Value) {
    let node = match node_of(app, body) {
        None => return needs_node(app, op),
        Some(Err(())) => return not_found(),
        Some(Ok(n)) => n,
    };
    let adapter = match node_adapter(app, &node) {
        Ok(a) => a,
        Err(e) => return err(e),
    };
    let probe = body.get("probe") == Some(&json!(true)) && sup;
    let mut a = lock(&adapter);
    match op {
        "inference.capabilities.get" => {
            let report = a.discover_capabilities(app, probe);
            (200, json!({"detection": a.detection, "report": report}))
        }
        "inference.profiles.list" | "inference.profiles.probe" => {
            match a.inspect_model(app, op.ends_with("probe")) {
                Ok(m) => (200, json!({"detection": a.detection, "model": m})),
                Err(e) => err(e),
            }
        }
        _ => unknown_op(),
    }
}

/// `int(x or d)` Python.
fn int_or(v: Option<&Value>, d: i64) -> Result<i64, (u16, Value)> {
    let bad = |m: String| (400, json!({"error": m, "error_code": "INVALID_REQUEST"}));
    match v {
        Some(x) if truthy(Some(x)) => match x {
            Value::Number(n) => Ok(n
                .as_i64()
                .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64)),
            Value::Bool(b) => Ok(*b as i64),
            Value::String(s) => s.trim().parse::<i64>().map_err(|_| {
                bad(format!(
                    "invalid literal for int() with base 10: {}",
                    crate::devai_tpl::py_repr(s)
                ))
            }),
            _ => Err((500, json!({"error": "Внутренняя ошибка"}))),
        },
        _ => Ok(d),
    }
}

/// `_ext_context(op, body, ctx)`: `context.plan` — поместится ли окно на узел и что будет сделано. Не обрезает.
pub fn ext_context(app: &App, op: &str, body: &Value) -> (u16, Value) {
    if op != "context.plan" {
        return unknown_op();
    }
    let node = match node_of(app, body) {
        None => return needs_node(app, op),
        Some(Err(())) => return not_found(),
        Some(Ok(n)) => n,
    };
    let adapter = match node_adapter(app, &node) {
        Ok(a) => a,
        Err(e) => return err(e),
    };
    let mut a = lock(&adapter);
    if !a.is_llama() {
        let kind = py_str(a.detection.get("kind").unwrap_or(&Value::Null));
        return (
            501,
            unsupported(
                "context.plan",
                &format!("Планировщик опирается на GGUF и /props llama.cpp; узел — {kind}"),
            ),
        );
    }
    let info = match a.inspect_model(app, false) {
        Ok(i) => i,
        Err(e) => return err(e),
    };
    let meta = a.model_meta(app);
    drop(a);
    let n_ctx = info.pointer("/n_ctx/value").cloned().unwrap_or(Value::Null);
    let n_ctx_int = crate::util::as_int(Some(&n_ctx));
    let supported = meta.as_ref().and_then(|m| cb::model_context_limit(Some(m)));
    if supported.is_none() && !truthy(Some(&n_ctx)) {
        return (
            501,
            unsupported(
                "context.plan",
                "Нет ни GGUF модели на этом ПК, ни n_ctx от сервера",
            ),
        );
    }
    let kv = body
        .get("kv_format")
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or_else(|| json!({"k": "f16", "v": "f16"}));
    let reserve = match int_or(body.get("output_reserve"), 512) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let fp = info
        .get("model_fingerprint")
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or_else(|| json!("unknown"));
    let build = info
        .get("backend_build")
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or_else(|| json!("unknown"));
    let mut tested = n_ctx_int.map(|v| json!(v)).unwrap_or(Value::Null);
    if let (Some(n), Some(s)) = (n_ctx_int, supported) {
        tested = json!(n.min(s));
    }
    let profile = json!({"id": format!("live:{node}"), "node_id": node, "model_fingerprint": fp, "backend_build": build,
        "context_limit_supported": supported.map(|s| json!(s)).unwrap_or(n_ctx), "context_limit_tested": tested,
        "kv_format": kv, "output_token_reserve": reserve});
    let request_tokens = match int_or(body.get("request_tokens"), 0) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let policy = body
        .get("policy")
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or_else(|| json!("preserve_full_context"));
    let reserve_raw = body.get("output_reserve").cloned().unwrap_or(Value::Null);
    let plan = cb::plan_context(&cb::PlanIn {
        request_tokens,
        output_reserve: &reserve_raw,
        profile: profile.as_object().unwrap_or(&Map::new()),
        policy: &policy,
        free_vram: None,
        free_ram: None,
        alternatives: &[],
        model_meta: meta.as_ref(),
        swa_full: false,
    });
    match plan {
        Ok(decision) => (
            200,
            json!({"plan": decision, "profile": profile,
            "note": "Свободная VRAM не передана: бюджет памяти оценивается только по окну и формуле KV"}),
        ),
        Err(e) => err(e),
    }
}

/// `_ext_kv(op, body, ctx)`.
pub fn ext_kv(op: &str) -> (u16, Value) {
    if op == "kv.status" {
        return (
            200,
            json!({"checkpoint_sharing": "проверяется инструментом tools/kv_backend_gate.py на двух экземплярах llama-server",
            "block_sharing": KV_BLOCK_API,
            "hub_directory": "не подключён к узлам: llama-server узлов запускается без --slot-save-path в каталоге KV хаба"}),
        );
    }
    (
        501,
        unsupported(
            op,
            "Экспорт и импорт checkpoint через хаб требуют запуска llama-server с --slot-save-path в каталоге KV хаба; на узлах кластера это пока не настроено",
        ),
    )
}

/// `_inspector_backend(node_key)`: снимки llama-server узла (props/slots/metrics); {} для других движков и при ошибке.
pub fn inspector_backend(app: &App, node: Option<&str>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(node) = node else { return out };
    let endpoint = {
        let c = app.cfg();
        match c.nodes.get(node).and_then(|n| n.get("endpoint")) {
            Some(v) if truthy(Some(v)) => py_str(v),
            _ => return out,
        }
    };
    let Ok(client) = LlamaClient::new(endpoint.split("/v1/").next().unwrap_or(""), 10.0) else {
        return out;
    };
    let via = Via::Node(app);
    if let Ok(p) = client.props(via) {
        out.insert("props".into(), p);
    }
    if let Ok(s) = client.slots(via) {
        out.insert("slots".into(), s);
    }
    if let Ok(m) = client.metrics(via) {
        out.insert("metrics".into(), Value::Object(m));
    }
    if let Some(p) = out.get("props").and_then(Value::as_object) {
        let f: Map<String, Value> = ["build_info", "model_path", "total_slots", "modalities"]
            .iter()
            .map(|k| (k.to_string(), p.get(*k).cloned().unwrap_or(Value::Null)))
            .collect();
        out.insert("props".into(), Value::Object(f));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_base_and_hostname() {
        let c = LlamaClient::new("http://127.0.0.1:8080/v1/", 10.0).unwrap();
        assert_eq!(c.base, "http://127.0.0.1:8080");
        assert!(LlamaClient::new("ftp://x", 1.0).is_err());
        assert!(LlamaClient::new("http://u:p@x", 1.0).is_err());
        assert_eq!(url_hostname("http://[::1]:80/x").as_deref(), Some("::1"));
        assert_eq!(
            url_hostname("https://LocalHost:1").as_deref(),
            Some("localhost")
        );
        assert_eq!(url_hostname("http://"), None);
    }

    #[test]
    fn timings_and_metric() {
        let t = parse_timings(&json!({"timings": {"cache_n": 4, "prompt_ms": 1.5, "x": 1}}));
        assert_eq!(t["cache_n"], json!(4));
        assert_eq!(t["predicted_n"], Value::Null);
        assert_eq!(t["source"], json!("backend_reported"));
        assert_eq!(parse_timings(&json!({}))["source"], json!("unavailable"));
        assert_eq!(
            metric(Value::Null, "measured", &[])["source"],
            json!("unavailable")
        );
    }
}
