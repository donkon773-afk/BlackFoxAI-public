//! Точный счёт токенов для памяти (memory_tokens.py): llama.cpp — `/tokenize` и `/apply-template` узла,
//! LM Studio — помощник `tools/memory_tokenize_lmstudio.py` (SDK есть только у Python).
//!
//! Одна короткая сессия на запрос, без общего кэша текстов между владельцами. Сбой токенизатора узла — пауза
//! 30 с для этого (адрес, модель, вид движка), как в Python: следующие запросы идут с оценкой и не ждут узел.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::app::App;

static FAILURES: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

fn backoff_key(node: &Value) -> String {
    let s = |k: &str| node.get(k).map(|v| v.to_string()).unwrap_or_default();
    format!("{}|{}|{}", s("endpoint"), s("model"), s("kind"))
}

fn in_backoff(key: &str) -> bool {
    let g = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref()
        .and_then(|m| m.get(key))
        .is_some_and(|t| Instant::now() < *t)
}

fn fail(key: &str) {
    let mut g = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > 100 {
        m.clear();
    }
    m.insert(key.to_string(), Instant::now() + Duration::from_secs(30));
}

fn kind_of(node: &Value) -> &str {
    node.get("kind").and_then(Value::as_str).unwrap_or("")
}

/// Сообщения, которые шаблон чата узла может посчитать: только role/content, роли system/user/assistant, текст.
fn plain_chat(messages: &[Value]) -> bool {
    messages.iter().all(|m| {
        m.as_object().is_some_and(|o| {
            o.keys().all(|k| k == "role" || k == "content")
                && matches!(
                    o.get("role").and_then(Value::as_str),
                    Some("system" | "user" | "assistant")
                )
                && o.get("content").is_some_and(Value::is_string)
        })
    })
}

/// `urlsplit(endpoint)` -> (схема, netloc) без пользователя и пароля; None — адрес не подходит.
fn split(endpoint: &str) -> Option<(String, String)> {
    let (scheme, rest) = endpoint.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    if netloc.is_empty() || netloc.contains('@') {
        return None;
    }
    Some((scheme, netloc.to_string()))
}

fn tokens_len(v: &Value) -> Result<i64, String> {
    v.get("tokens")
        .and_then(Value::as_array)
        .map(|a| a.len() as i64)
        .ok_or_else(|| "KeyError: tokens".to_string())
}

/// `measure(node, texts, messages)`: {"available", "counts", "prompt_tokens", "context_limit"} или
/// {"available": false, "reason"}.
pub fn measure(app: &App, node: &Value, texts: &[String], messages: Option<&[Value]>) -> Value {
    let endpoint = node.get("endpoint").and_then(Value::as_str).unwrap_or("");
    let kind = kind_of(node);
    let key = backoff_key(node);
    if !matches!(kind, "lmstudio" | "llamacpp" | "llama.cpp") {
        return json!({"available": false, "reason": "unsupported_runtime"});
    }
    if in_backoff(&key) {
        return json!({"available": false, "reason": "tokenizer_backoff"});
    }
    if messages.is_some_and(|m| !plain_chat(m)) {
        return json!({"available": false, "reason": "unsupported_chat_content"});
    }
    let Some((scheme, netloc)) = split(endpoint).filter(|(s, _)| s == "http" || s == "https")
    else {
        return json!({"available": false, "reason": "unsupported_endpoint"});
    };
    let result: Result<Value, String> = if kind == "lmstudio" {
        if scheme != "http" {
            return json!({"available": false, "reason": "sdk_tls_unconfigured"});
        }
        lmstudio(
            app,
            &json!({"host": netloc, "model": node.get("model"), "texts": texts,
                               "messages": messages}),
        )
    } else {
        let base = format!("{scheme}://{netloc}");
        let call = |path: &str, body: Value| -> Result<Value, String> {
            let raw = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
            crate::outbound::node_request(
                app,
                "POST",
                &format!("{base}{path}"),
                Some(&raw),
                vec![("Content-Type".into(), "application/json".into())],
                Duration::from_secs(3),
                false,
            )?
            .json()
        };
        (|| {
            let mut counts = vec![];
            for t in texts {
                let r = call(
                    "/tokenize",
                    json!({"content": t, "add_special": false, "parse_special": false}),
                )?;
                counts.push(tokens_len(&r)?);
            }
            let mut total = Value::Null;
            if let Some(m) = messages {
                let r = call(
                    "/apply-template",
                    json!({"messages": m, "add_generation_prompt": true}),
                )?;
                let prompt = r
                    .get("prompt")
                    .and_then(Value::as_str)
                    .ok_or("KeyError: prompt")?;
                let r = call(
                    "/tokenize",
                    json!({"content": prompt, "add_special": true, "parse_special": true}),
                )?;
                total = json!(tokens_len(&r)?);
            }
            Ok(
                json!({"available": true, "counts": counts, "prompt_tokens": total,
                      "context_limit": null, "model": node.get("model")}),
            )
        })()
    };
    let data = match result.and_then(|d| validate(d, texts.len(), messages.is_some())) {
        Ok(d) => d,
        Err(_) => {
            fail(&key);
            return json!({"available": false, "reason": "tokenizer_unavailable"});
        }
    };
    if data.get("available") != Some(&json!(true)) {
        fail(&key);
    }
    data
}

/// Проверка ответа токенизатора (как `_ask`/`measure`): счёт — неотрицательные целые нужной длины.
fn validate(data: Value, n_texts: usize, chat: bool) -> Result<Value, String> {
    if data.get("available") != Some(&json!(true)) {
        return Ok(data);
    }
    let counts = data
        .get("counts")
        .and_then(Value::as_array)
        .ok_or("invalid_counts")?;
    if counts.len() != n_texts || counts.iter().any(|x| x.as_i64().is_none_or(|v| v < 0)) {
        return Err("invalid_counts".into());
    }
    if chat
        && data
            .get("prompt_tokens")
            .and_then(Value::as_i64)
            .is_none_or(|v| v < 0)
    {
        return Err("invalid_prompt_count".into());
    }
    match data.get("context_limit") {
        None | Some(Value::Null) => {}
        Some(v) if v.as_i64().is_some_and(|x| x >= 1) => {}
        Some(_) => return Err("invalid_context".into()),
    }
    Ok(data)
}

/// LM Studio: помощник на Python с SDK, один запрос — одна строка JSON на входе и на выходе (8 с).
fn lmstudio(app: &App, request: &Value) -> Result<Value, String> {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    let py = crate::toolbox::python().ok_or("python not found")?;
    let script = app.base.join("tools").join("memory_tokenize_lmstudio.py");
    let mut cmd = Command::new(py);
    cmd.arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        // ensure_ascii=True, как у Python: помощник читает stdin в кодировке консоли
        let text = ascii_json(request);
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timeout".into());
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let mut out = String::new();
    child
        .stdout
        .take()
        .ok_or("no stdout")?
        .read_to_string(&mut out)
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&out).map_err(|e| e.to_string())
}

/// `json.dumps(v, ensure_ascii=True)`: всё вне ASCII — `\uXXXX` (суррогатными парами); вне строк JSON
/// таких символов не бывает.
fn ascii_json(v: &Value) -> String {
    let mut out = String::new();
    for ch in v.to_string().chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            let mut buf = [0u16; 2];
            for u in ch.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

/// `TokenSession`: точный счёт на время одного запроса. `available` — токенизатор узла ответил.
pub struct TokenSession<'a> {
    app: &'a App,
    node: Value,
    pub available: bool,
    pub context_limit: Option<i64>,
    cache: RefCell<HashMap<String, i64>>,
}

impl<'a> TokenSession<'a> {
    pub fn new(app: &'a App, node: &Value) -> Self {
        let mut s = TokenSession {
            app,
            node: node.clone(),
            available: false,
            context_limit: None,
            cache: RefCell::new(HashMap::new()),
        };
        let key = backoff_key(node);
        if in_backoff(&key) || !matches!(kind_of(node), "lmstudio" | "llamacpp" | "llama.cpp") {
            return s;
        }
        if let Ok(d) = s.ask(&[String::new()], None) {
            s.available = true;
            s.context_limit = d.get("context_limit").and_then(Value::as_i64);
        }
        if !s.available {
            fail(&key);
        }
        s
    }

    fn ask(&self, texts: &[String], messages: Option<&[Value]>) -> Result<Value, String> {
        let d = measure(self.app, &self.node, texts, messages);
        if d.get("available") != Some(&json!(true)) {
            return Err("tokenizer_unavailable".into());
        }
        Ok(d)
    }

    /// Токены текста (без служебных); None — токенизатор не ответил (в Python — ValueError).
    pub fn count(&self, text: &str) -> Option<i64> {
        if let Some(v) = self.cache.borrow().get(text) {
            return Some(*v);
        }
        let n = self
            .ask(&[text.to_string()], None)
            .ok()?
            .get("counts")?
            .get(0)?
            .as_i64()?;
        self.cache.borrow_mut().insert(text.to_string(), n);
        Some(n)
    }

    /// Токены всего чата по шаблону модели; None — содержимое не текстовое или токенизатор не ответил.
    pub fn count_chat(&self, messages: &[Value]) -> Option<i64> {
        if !plain_chat(messages) {
            return None;
        }
        self.ask(&[], Some(messages))
            .ok()?
            .get("prompt_tokens")?
            .as_i64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_and_endpoint_rules() {
        assert!(plain_chat(&[
            json!({"role": "system", "content": "a"}),
            json!({"role": "user", "content": "b"})
        ]));
        assert!(!plain_chat(&[json!({"role": "tool", "content": "a"})]));
        assert!(!plain_chat(&[
            json!({"role": "user", "content": [{"type": "text", "text": "a"}]})
        ]));
        assert!(!plain_chat(&[
            json!({"role": "user", "content": "a", "name": "x"})
        ]));
        assert_eq!(
            split("http://127.0.0.1:8080/v1/chat/completions"),
            Some(("http".into(), "127.0.0.1:8080".into()))
        );
        assert_eq!(split("http://u:p@host/v1"), None);
        // кириллица и символ вне BMP (суррогатная пара); обратная косая — char 92
        let text: String = [0x44f_u32, 0x1f600]
            .iter()
            .filter_map(|c| char::from_u32(*c))
            .collect();
        let bs = char::from(92u8);
        assert_eq!(
            ascii_json(&json!({ "t": text })),
            format!("{{\"t\":\"{bs}u044f{bs}ud83d{bs}ude00\"}}")
        );
        assert!(validate(json!({"available": true, "counts": [1, -1]}), 2, false).is_err());
        assert!(validate(
            json!({"available": true, "counts": [3], "prompt_tokens": null}),
            1,
            true
        )
        .is_err());
        assert!(validate(
            json!({"available": true, "counts": [], "prompt_tokens": 5, "context_limit": 4096}),
            0,
            true
        )
        .is_ok());
    }
}
