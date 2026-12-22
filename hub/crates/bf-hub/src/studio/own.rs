//! Свои модели Студии по адресу (studio_runtime.OwnModels): llama.cpp, LM Studio, Ollama, vLLM, OpenCode —
//! всё с API /v1/chat/completions. `models.json` и ключи `models.secrets.json` (права 0600); ключ клиенту не отдаётся.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::{sv, SErr, SResult};

pub const USER_AGENT: &str = "BlackFox-Studio/1.0";
pub const GO_URL: &str = "https://opencode.ai/inference/go/openai/v1";
pub const PAID_URL: &str = "https://opencode.ai/inference/openai/v1";
const GO_MAX_TOKENS: i64 = 32000;

pub fn opencode_plan(url: &str) -> &'static str {
    match url {
        GO_URL => "go",
        PAID_URL => "paid",
        _ => "",
    }
}

fn go_hidden(model: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"(?i)(?:^|-)(?:free|contributor)(?:-|$)").unwrap())
        .is_match(model)
}

pub fn model_re(m: &str) -> bool {
    !m.is_empty()
        && m.chars().count() <= 100
        && m.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || ".-:[]/".contains(c))
}

pub fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        crate::tls_out::agent_config()
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .user_agent(USER_AGENT)
            .build()
            .new_agent()
    })
}

pub struct OwnModels {
    path: PathBuf,
    secrets: PathBuf,
    inner: Mutex<(Vec<Value>, Map<String, Value>, bool)>,
}

fn load(path: &Path) -> (Option<Value>, bool) {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, true),
        Err(_) => (None, false),
        Ok(t) => match serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')) {
            Ok(v) => (Some(v), true),
            Err(_) => {
                let bad = path.with_extension(format!("bad-{}.json", crate::util::now() as i64));
                (None, std::fs::copy(path, bad).is_ok())
            }
        },
    }
}

/// Адрес сервера модели: http(s)://хост:порт/v1, без логина, пароля и параметров.
pub fn clean_url(url: &Value) -> SResult<String> {
    let url = crate::util::str_or_empty(Some(url))
        .trim()
        .trim_end_matches('/')
        .to_string();
    let bad = || SErr::bad("Адрес: http(s)://хост:порт/v1");
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or_else(bad)?;
    let n = rest.chars().count();
    if !(3..=300).contains(&n)
        || rest
            .chars()
            .any(|c| c.is_whitespace() || "\"'<>".contains(c))
    {
        return Err(bad());
    }
    let netloc = rest.split('/').next().unwrap_or("");
    let host = netloc.rsplit_once(':').map(|x| x.0).unwrap_or(netloc);
    if let Some((_, port)) = netloc.rsplit_once(':').filter(|_| !netloc.starts_with('[')) {
        if port.parse::<u16>().is_err() && !port.is_empty() {
            return Err(bad());
        }
    }
    if host.is_empty() || netloc.contains('@') || url.contains('?') || url.contains('#') {
        return Err(SErr::bad(
            "Адрес без логина, пароля и параметров: ключ задаётся отдельным полем",
        ));
    }
    Ok(url
        .strip_suffix("/chat/completions")
        .map(String::from)
        .unwrap_or(url))
}

const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Проверка маршрута карточки перед отправкой (управляемый доступ).
pub type RouteCheck<'a> = dyn Fn(&Value) -> Result<(), String> + 'a;

impl OwnModels {
    pub fn open(root: &Path) -> OwnModels {
        let (path, secrets) = (root.join("models.json"), root.join("models.secrets.json"));
        let (rows, ok1) = load(&path);
        let (keys, ok2) = load(&secrets);
        OwnModels {
            path,
            secrets,
            inner: Mutex::new((
                rows.and_then(|v| v.as_array().cloned()).unwrap_or_default(),
                keys.and_then(|v| v.as_object().cloned())
                    .unwrap_or_default(),
                ok1 && ok2,
            )),
        }
    }

    fn g(&self) -> std::sync::MutexGuard<'_, (Vec<Value>, Map<String, Value>, bool)> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, rows: &[Value], keys: &Map<String, Value>, writable: bool) -> SResult<()> {
        if !writable {
            return Err(SErr::new("Ошибка диска: OSError", 500));
        }
        let io = |_| SErr::new("Ошибка диска: OSError", 500);
        for (path, data, secret) in [
            (&self.path, json!(rows), false),
            (&self.secrets, Value::Object(keys.clone()), true),
        ] {
            let tmp = path.with_extension("tmp");
            std::fs::write(&tmp, b"").map_err(io)?;
            if secret {
                let _ = crate::shield::restrict(&tmp);
            }
            std::fs::write(&tmp, serde_json::to_vec(&data).unwrap_or_default()).map_err(io)?;
            std::fs::rename(&tmp, path).map_err(io)?;
        }
        Ok(())
    }

    pub fn public(&self) -> Vec<Value> {
        let g = self.g();
        g.0.iter()
            .map(|r| {
                let mut r = r.clone();
                let plan = opencode_plan(&sv(&r, "url"));
                r["has_key"] = json!(g
                    .1
                    .get(&sv(&r, "id"))
                    .is_some_and(|k| crate::util::truthy(Some(k))));
                r["go"] = json!(!plan.is_empty());
                r["plan"] = json!(plan);
                r
            })
            .collect()
    }

    pub fn get(&self, mid: &str) -> Option<Value> {
        self.g().0.iter().find(|r| sv(r, "id") == mid).cloned()
    }

    fn key(&self, mid: &str) -> String {
        sv(&Value::Object(self.g().1.clone()), mid)
    }

    pub fn save_row(&self, body: &Value) -> SResult<Value> {
        let mid = sv(body, "id");
        let name = sv(body, "name").trim().to_string();
        let model = sv(body, "model").trim().to_string();
        if name.is_empty() || name.chars().count() > 80 {
            return Err(SErr::bad("Название модели: до 80 символов"));
        }
        if !model.is_empty() && !model_re(&model) {
            return Err(SErr::bad("Некорректное имя модели на сервере"));
        }
        let key = body.get("key").cloned().unwrap_or(Value::Null);
        if crate::util::truthy(Some(&key)) && !key.as_str().is_some_and(|k| k.is_ascii()) {
            return Err(SErr::bad("Ключ: только латиница, цифры и знаки"));
        }
        let efforts: Vec<Value> = match body.get("efforts").and_then(Value::as_array) {
            Some(a) => a.clone(),
            None => vec![json!("low"), json!("medium"), json!("high")],
        };
        let efforts: Vec<Value> = efforts
            .into_iter()
            .filter(|e| e.as_str().is_some_and(|x| EFFORTS.contains(&x)))
            .collect();
        let id = if mid.is_empty() {
            crate::util::uuid_hex()[..8].to_string()
        } else {
            mid.clone()
        };
        let row = json!({"id": id, "name": name, "url": clean_url(body.get("url").unwrap_or(&Value::Null))?, "model": model,
            "vision": body.get("vision") == Some(&json!(true)), "efforts": efforts,
            "color": sv(body, "color").chars().take(16).collect::<String>()});
        if !opencode_plan(&sv(&row, "url")).is_empty() && (model.is_empty() || go_hidden(&model)) {
            return Err(SErr::bad("Эта модель OpenCode не подключается: бесплатные работают только в самом OpenCode, а на запросах contributor поставщик обучается"));
        }
        let mut g = self.g();
        let old = g.0.iter().find(|r| sv(r, "id") == mid).cloned();
        if !mid.is_empty() && old.is_none() {
            return Err(SErr::new("Модель не найдена", 404));
        }
        if mid.is_empty() && g.0.len() >= 50 {
            return Err(SErr::bad("Не больше 50 своих моделей"));
        }
        let mut rows = g.0.clone();
        if mid.is_empty() {
            rows.push(row.clone());
        } else {
            for r in rows.iter_mut() {
                if sv(r, "id") == id {
                    *r = row.clone();
                }
            }
        }
        let mut keys = g.1.clone();
        if let Some(k) = key.as_str().filter(|k| !k.is_empty()) {
            keys.insert(id.clone(), json!(k.chars().take(500).collect::<String>()));
        } else if crate::util::truthy(body.get("clear_key"))
            || old.is_some_and(|o| sv(&o, "url") != sv(&row, "url"))
        {
            keys.remove(&id);
        }
        self.save(&rows, &keys, g.2)?;
        g.0 = rows;
        g.1 = keys;
        Ok(row)
    }

    pub fn delete(&self, mid: &str) -> SResult<()> {
        let mut g = self.g();
        let rows: Vec<Value> = g.0.iter().filter(|r| sv(r, "id") != mid).cloned().collect();
        let mut keys = g.1.clone();
        keys.remove(mid);
        self.save(&rows, &keys, g.2)?;
        g.0 = rows;
        g.1 = keys;
        Ok(())
    }

    pub fn server_models(url: &str, key: &str) -> Result<Vec<Value>, String> {
        let mut req = agent()
            .get(format!("{url}/models"))
            .config()
            .timeout_global(Some(Duration::from_secs(8)))
            .build();
        if !key.is_empty() {
            req = req.header("Authorization", &format!("Bearer {key}"));
        }
        let mut resp = req.call().map_err(|_| "URLError".to_string())?;
        let status = resp.status().as_u16();
        if status >= 300 {
            return Err(format!("HTTP {status}"));
        }
        let data: Value = resp
            .body_mut()
            .with_config()
            .limit(2_000_000)
            .read_json()
            .map_err(|_| "ValueError".to_string())?;
        Ok(data
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    pub fn probe(&self, url: &Value, key: &str, mid: &str) -> SResult<Value> {
        let url = clean_url(url)?;
        let mut key = key.to_string();
        if key.is_empty() && self.get(mid).is_some_and(|r| sv(&r, "url") == url) {
            key = self.key(mid);
        }
        let t0 = Instant::now();
        Ok(match Self::server_models(&url, &key) {
            Err(e) if e.starts_with("HTTP") => json!({"ok": false, "error": e}),
            Err(e) => json!({"ok": false, "error": format!("Нет связи: {e}")}),
            Ok(rows) => {
                let names: Vec<String> = rows
                    .iter()
                    .filter(|x| x.is_object() && crate::util::truthy(x.get("id")))
                    .map(|x| crate::util::py_str(&x["id"]))
                    .take(200)
                    .collect();
                json!({"ok": true, "models": names, "latency_ms": t0.elapsed().as_millis() as i64})
            }
        })
    }

    /// Каталог тарифа OpenCode (открытый, ключ не нужен).
    pub fn go_catalog(&self, plan: &str) -> SResult<Vec<Value>> {
        let url = match plan {
            "go" => GO_URL,
            "paid" => PAID_URL,
            _ => return Err(SErr::bad("Неизвестный тариф OpenCode")),
        };
        let rows = Self::server_models(url, "")
            .map_err(|e| SErr::new(&format!("Каталог OpenCode недоступен: {e}"), 502))?;
        Ok(rows.iter().filter_map(go_entry).collect())
    }

    pub fn go_connect(&self, key: &str, picks: &Value, plan: &str) -> SResult<Vec<Value>> {
        let url = match plan {
            "go" => GO_URL,
            "paid" => PAID_URL,
            _ => return Err(SErr::bad("Неизвестный тариф OpenCode")),
        };
        let key = key.trim().to_string();
        if !key.is_empty()
            && !(8..=500).contains(&key.len())
            && key.bytes().all(|b| (0x21..=0x7e).contains(&b))
            || key.bytes().any(|b| !(0x21..=0x7e).contains(&b))
        {
            return Err(SErr::bad(
                "Ключ: только латиница, цифры и знаки, без пробелов",
            ));
        }
        let Some(picks) = picks
            .as_array()
            .filter(|a| a.len() <= 200 && a.iter().all(Value::is_string))
        else {
            return Err(SErr::bad("Некорректный список моделей"));
        };
        let mut uniq: Vec<String> = vec![];
        for p in picks.iter().filter_map(Value::as_str) {
            if !uniq.iter().any(|x| x == p) {
                uniq.push(p.to_string());
            }
        }
        let catalog = self.go_catalog(plan)?;
        let find = |id: &str| catalog.iter().find(|m| sv(m, "id") == id).cloned();
        if let Some(bad) = uniq.iter().find(|x| find(x).is_none()) {
            return Err(SErr::bad(&format!(
                "Модель недоступна для подключения: {}",
                bad.chars().take(80).collect::<String>()
            )));
        }
        let mut g = self.g();
        let others: Vec<Value> =
            g.0.iter()
                .filter(|r| sv(r, "url") != url)
                .cloned()
                .collect();
        let old: Vec<Value> =
            g.0.iter()
                .filter(|r| sv(r, "url") == url)
                .cloned()
                .collect();
        let mut key = key;
        if key.is_empty() {
            key = old
                .iter()
                .chain(
                    others
                        .iter()
                        .filter(|r| !opencode_plan(&sv(r, "url")).is_empty()),
                )
                .map(|r| sv(&Value::Object(g.1.clone()), &sv(r, "id")))
                .find(|k| !k.is_empty())
                .unwrap_or_default();
        }
        if !uniq.is_empty() && key.is_empty() {
            return Err(SErr::bad("Укажите ключ OpenCode"));
        }
        if others.len() + uniq.len() > 50 {
            return Err(SErr::bad("Не больше 50 своих моделей"));
        }
        let fresh: Vec<Value> = uniq
            .iter()
            .map(|x| {
                let m = find(x).unwrap_or(json!({}));
                let id = old
                    .iter()
                    .find(|r| sv(r, "model") == *x)
                    .map(|r| sv(r, "id"))
                    .unwrap_or_else(|| crate::util::uuid_hex()[..8].to_string());
                json!({"id": id, "name": m["name"], "url": url, "model": x, "vision": m["vision"], "efforts": m["efforts"], "color": ""})
            })
            .collect();
        let mut keys = g.1.clone();
        for r in &old {
            keys.remove(&sv(r, "id"));
        }
        for r in &fresh {
            keys.insert(sv(r, "id"), json!(key));
        }
        let rows: Vec<Value> = others.into_iter().chain(fresh.iter().cloned()).collect();
        self.save(&rows, &keys, g.2)?;
        g.0 = rows;
        g.1 = keys;
        Ok(fresh)
    }

    /// Запрос модели потоком. url — адрес начала хода: при его смене запрос не уходит.
    #[allow(clippy::too_many_arguments)]
    pub fn complete(
        &self,
        mid: &str,
        messages: &[Value],
        effort: &str,
        progress: &mut dyn FnMut(&str, &str),
        cancel: &AtomicBool,
        url: Option<&str>,
        session: &str,
        max_tokens: Option<i64>,
    ) -> Value {
        self.complete_verified(
            mid, messages, effort, progress, cancel, url, session, max_tokens, None,
        )
    }

    /// `complete(..., verify_route=)`: проверка маршрута по карточке, с которой уйдёт запрос (управляемый доступ).
    #[allow(clippy::too_many_arguments)]
    pub fn complete_verified(
        &self,
        mid: &str,
        messages: &[Value],
        effort: &str,
        progress: &mut dyn FnMut(&str, &str),
        cancel: &AtomicBool,
        url: Option<&str>,
        session: &str,
        max_tokens: Option<i64>,
        verify: Option<&RouteCheck<'_>>,
    ) -> Value {
        let Some(row) = self.get(mid) else {
            return json!({"error": "Модель удалена"});
        };
        let key = self.key(mid);
        let rurl = sv(&row, "url");
        if url.is_some_and(|u| u != rurl) {
            return json!({"error": "адрес модели изменился, запрос не отправлен"});
        }
        if let Some(check) = verify {
            if let Err(e) = check(&row) {
                return json!({"error": e});
            }
        }
        let model = sv(&row, "model");
        let plan = opencode_plan(&rurl);
        if !plan.is_empty() && (key.is_empty() || model.is_empty() || go_hidden(&model)) {
            return json!({"error": "Эта модель OpenCode недоступна или ключ больше не настроен"});
        }
        let mut body = json!({"messages": messages, "stream": true});
        if !model.is_empty() {
            body["model"] = json!(model);
        }
        if !effort.is_empty() {
            body["reasoning_effort"] = json!(effort);
        }
        let mut req = agent()
            .post(format!("{rurl}/chat/completions"))
            .config()
            .timeout_global(Some(Duration::from_secs(300)))
            .build()
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream");
        if !key.is_empty() {
            req = req.header("Authorization", &format!("Bearer {key}"));
        }
        if !plan.is_empty() {
            body["max_tokens"] = json!(GO_MAX_TOKENS);
            body["stream_options"] = json!({"include_usage": true});
            req = req.header("x-opencode-session", session);
        }
        if let Some(m) = max_tokens {
            let cur = body.get("max_tokens").and_then(Value::as_i64).unwrap_or(m);
            body["max_tokens"] = json!(cur.min(m.max(1)));
        }
        let name = row["name"].clone();
        if cancel.load(Ordering::Relaxed) {
            return json!({"cancelled": true, "model": name});
        }
        let mut resp = match req.send(serde_json::to_vec(&body).unwrap_or_default()) {
            Ok(r) => r,
            Err(_) => {
                return json!({"content": "", "reasoning": "", "error": "Сервер модели недоступен: ConnectionError", "model": name, "offline": true})
            }
        };
        let status = resp.status().as_u16();
        if status != 200 {
            let raw = resp
                .body_mut()
                .with_config()
                .limit(8000)
                .read_to_vec()
                .unwrap_or_default();
            let why = serde_json::from_slice::<Value>(&raw)
                .ok()
                .and_then(|d| d.get("error").cloned())
                .filter(|e| crate::util::truthy(Some(e)))
                .map(|e| format!(" — {}", error_text(&e)))
                .unwrap_or_default();
            return json!({"error": format!("Сервер модели: HTTP {status}{why}")});
        }
        read_stream(resp.into_body().into_reader(), &row, progress, cancel)
    }
}

pub fn error_text(e: &Value) -> String {
    let t = match e {
        Value::Object(m) => m.get("message").cloned().unwrap_or(Value::Null),
        o => o.clone(),
    };
    let t = if crate::util::truthy(Some(&t)) {
        crate::util::py_str(&t)
    } else {
        "ошибка сервера".into()
    };
    t.chars().take(500).collect()
}

fn go_entry(raw: &Value) -> Option<Value> {
    let mid = raw.get("id")?.as_str()?.to_string();
    let cost = raw.pointer("/cost/text")?;
    let pin = cost.pointer("/input/price")?.as_f64()?;
    let pout = cost.pointer("/output/price")?.clone();
    let inputs = raw
        .pointer("/modalities/input")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let efforts: Vec<Value> = raw
        .pointer("/capabilities/reasoning/effort")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.as_str().is_some_and(|x| EFFORTS.contains(&x)))
        .collect();
    if !model_re(&mid) || go_hidden(&mid) || pin <= 0.0 {
        return None;
    }
    let name = match raw.get("name") {
        Some(n) if crate::util::truthy(Some(n)) => crate::util::py_str(n),
        _ => mid.clone(),
    };
    Some(
        json!({"id": mid, "name": name.chars().take(80).collect::<String>(),
        "vision": inputs.iter().any(|x| crate::util::py_str(x).starts_with("image")), "efforts": efforts, "price_in": pin, "price_out": pout}),
    )
}

/// Разбор потока SSE (или целого JSON, если сервер проигнорировал stream).
fn read_stream(
    reader: impl std::io::Read,
    row: &Value,
    progress: &mut dyn FnMut(&str, &str),
    cancel: &AtomicBool,
) -> Value {
    let mut r = BufReader::new(reader);
    let (mut text, mut reasoning) = (String::new(), String::new());
    let mut usage = json!({});
    let mut finish = Value::Null;
    let (mut ended, mut sse) = (false, false);
    let mut plain: Vec<String> = vec![];
    let mut served = String::new();
    let mut last = Instant::now() - Duration::from_secs(1);
    let answer = |text: &str, reasoning: &str, usage: &Value, finish: &Value, served: &str| {
        let (content, thought) = crate::llm::strip_think(text);
        let full: Vec<&str> = [reasoning, thought.as_str()]
            .into_iter()
            .filter(|x| !x.is_empty())
            .collect();
        let mut a = json!({"content": content, "reasoning": full.join("\n"), "prompt_tokens": usage.get("prompt_tokens").cloned().unwrap_or(Value::Null),
            "tokens": usage.get("completion_tokens").cloned().unwrap_or(Value::Null), "model": row["name"], "served_model": served,
            "finish_reason": finish, "truncated": finish == &json!("length")});
        crate::accounting::money_into(&mut a, row, usage);
        a
    };
    let mut line = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            let mut a = answer(&text, &reasoning, &usage, &finish, &served);
            a["cancelled"] = json!(true);
            return a;
        }
        line.clear();
        match r.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => {
                let mut a = answer(&text, &reasoning, &usage, &finish, &served);
                a["error"] = json!("Сервер модели недоступен: OSError");
                a["offline"] = json!(true);
                return a;
            }
        }
        let l = String::from_utf8_lossy(&line).trim().to_string();
        let Some(data) = l.strip_prefix("data:") else {
            if !l.is_empty() && !sse {
                plain.push(l);
            }
            continue;
        };
        sse = true;
        let data = data.trim();
        if data == "[DONE]" {
            ended = true;
            break;
        }
        let Ok(obj) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if !obj.is_object() {
            continue;
        }
        if let Some(m) = obj
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
        {
            served = m.to_string();
        }
        if let Some(e) = obj.get("error").filter(|e| crate::util::truthy(Some(e))) {
            let mut a = answer(&text, &reasoning, &usage, &finish, &served);
            a["error"] = json!(format!("Сервер модели: {}", error_text(e)));
            return a;
        }
        if obj.get("usage").is_some_and(Value::is_object) {
            usage = obj["usage"].clone();
        }
        let choice = obj
            .pointer("/choices/0")
            .filter(|c| c.is_object())
            .cloned()
            .unwrap_or(json!({}));
        if crate::util::truthy(choice.get("finish_reason")) {
            finish = choice["finish_reason"].clone();
        }
        let delta = choice.get("delta").cloned().unwrap_or(json!({}));
        let piece = delta.get("content").and_then(Value::as_str).unwrap_or("");
        let thought = delta
            .get("reasoning_content")
            .and_then(Value::as_str)
            .filter(|x| !x.is_empty())
            .or_else(|| delta.get("reasoning").and_then(Value::as_str))
            .unwrap_or("");
        text.push_str(piece);
        reasoning.push_str(thought);
        if (!piece.is_empty() || !thought.is_empty())
            && (text.len() < 4000 || last.elapsed() > Duration::from_millis(250))
        {
            last = Instant::now();
            let shown = answer(&text, &reasoning, &usage, &finish, &served);
            if !cancel.load(Ordering::Relaxed) {
                progress(&sv(&shown, "content"), &sv(&shown, "reasoning"));
            }
        }
    }
    if !plain.is_empty() && !sse {
        return read_whole(&plain.join("\n"), row);
    }
    if !ended && finish.is_null() {
        let mut a = answer(&text, &reasoning, &usage, &finish, &served);
        a["error"] = json!(
            "Сервер модели: поток оборвался до завершения ответа. Команды из него не выполнялись"
        );
        return a;
    }
    answer(&text, &reasoning, &usage, &finish, &served)
}

fn read_whole(text: &str, row: &Value) -> Value {
    let Some(data) = serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object)
    else {
        return json!({"error": "Сервер модели вернул не JSON"});
    };
    if let Some(e) = data.get("error").filter(|e| crate::util::truthy(Some(e))) {
        return json!({"error": format!("Сервер модели: {}", error_text(e))});
    }
    let choice = data.pointer("/choices/0").cloned().unwrap_or(json!({}));
    let msg = choice.get("message").cloned().unwrap_or(json!({}));
    let (content, thought) = crate::llm::strip_think(&sv(&msg, "content"));
    let r1 = {
        let a = sv(&msg, "reasoning_content");
        if a.is_empty() {
            sv(&msg, "reasoning")
        } else {
            a
        }
    };
    let full: Vec<&str> = [r1.as_str(), thought.as_str()]
        .into_iter()
        .filter(|x| !x.is_empty())
        .collect();
    let usage = data.get("usage").cloned().unwrap_or(json!({}));
    let mut a = json!({"content": content, "reasoning": full.join("\n"), "model": row["name"], "served_model": sv(&data, "model"),
        "prompt_tokens": usage.get("prompt_tokens").cloned().unwrap_or(Value::Null), "tokens": usage.get("completion_tokens").cloned().unwrap_or(Value::Null),
        "finish_reason": choice.get("finish_reason").cloned().unwrap_or(Value::Null), "truncated": choice.get("finish_reason") == Some(&json!("length"))});
    crate::accounting::money_into(&mut a, row, &usage);
    a
}

/// Адрес остаётся внутри своей сети (studio_runtime.local_url).
pub fn local_url(url: &str, trusted: &dyn Fn(&str) -> bool) -> bool {
    let rest = url.split_once("://").map(|x| x.1).unwrap_or("");
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    let netloc = netloc.rsplit_once('@').map(|x| x.1).unwrap_or(netloc);
    let host = if let Some(h) = netloc.strip_prefix('[') {
        h.split(']').next().unwrap_or("").to_string()
    } else {
        netloc
            .rsplit_once(':')
            .map(|x| x.0)
            .unwrap_or(netloc)
            .to_string()
    };
    let host = host.to_lowercase().trim_end_matches('.').to_string();
    if host.ends_with(".ts.net") {
        return trusted(&host);
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".lan")
        || (!host.is_empty() && !host.contains('.') && !host.contains(':'))
    {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || (ip.octets()[0] == 100 && (ip.octets()[1] & 0xC0) == 64)
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}
