//! Быстрый режим «☁ Sky»: TypeSafe (Jev, System One) решает, нужна ли задаче облачная модель (sky_triage.py).
//! Решение принимает таблица `decide` — код, а не модель. Ошибка API — ошибка, а не ответ «не нужно».

use std::sync::atomic::AtomicBool;

use serde_json::{json, Map, Value};

use super::{kind_name, table, KINDS_ORDER};

pub const DEFAULT_URL: &str = "https://api.typesafe.ai";
pub const DEFAULT_MODEL: &str = "jev-1.14.0";
pub const YES: f64 = 0.7;
pub const NO: f64 = 0.3;

fn noul(answers: &Map<String, Value>, qid: &str) -> Result<f64, String> {
    let bad = || format!("ответ не по схеме: {qid}");
    let a = answers
        .get(qid)
        .and_then(Value::as_object)
        .ok_or_else(bad)?;
    let v = match a.get("noul") {
        Some(Value::Number(n)) => n.as_f64().ok_or_else(bad)?,
        _ => return Err(bad()),
    };
    if a.get("type").and_then(Value::as_str) != Some("noul") || !(0.0..=1.0).contains(&v) {
        return Err(bad());
    }
    Ok(v)
}

/// Счётчики поставщика, в том числе ноль; нет числа — неизвестно (null).
fn usage(data: &Value) -> [(&'static str, Value); 2] {
    let one = |field: &str| -> Value {
        match data.get("usage").and_then(|u| u.get(field)) {
            Some(Value::Number(n)) if n.is_u64() => json!(n.as_u64()),
            Some(Value::String(x)) => {
                let t = crate::security::py_strip(x);
                if !t.is_empty() && t.len() <= 20 && t.bytes().all(|b| b.is_ascii_digit()) {
                    t.parse::<u64>().map(|n| json!(n)).unwrap_or(Value::Null)
                } else {
                    Value::Null
                }
            }
            _ => Value::Null,
        }
    };
    [
        ("input_tokens", one("input_tokens")),
        ("output_tokens", one("output_tokens")),
    ]
}

/// `parse`: суждения Jev и счётчики System One.
pub fn parse(data: &Value) -> Result<Value, String> {
    let answers = data
        .get("answers")
        .and_then(Value::as_object)
        .ok_or("ответ не по схеме: нет answers")?;
    let wk = answers.get("work_kind").cloned().unwrap_or(json!({}));
    let kind = wk.get("choice").and_then(Value::as_str).unwrap_or("");
    let criteria = table()
        .pointer("/triage_questions/work_kind/criteria")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if !criteria.contains_key(kind) || !KINDS_ORDER.contains(&kind) {
        return Err("ответ не по схеме: work_kind".into());
    }
    let kind_p = match wk.pointer(&format!("/probabilities/{kind}")) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(x)) => x.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    };
    let mut r = json!({"fresh": noul(answers, "needs_fresh_facts")?, "deep": noul(answers, "needs_deep_reasoning")?,
        "kind": kind, "kind_p": kind_p, "model": crate::util::str_or_empty(data.get("model")).chars().take(40).collect::<String>()});
    for (k, v) in usage(data) {
        r[k] = v;
    }
    Ok(r)
}

/// Таблица решения: суждения Jev -> маршрут.
pub fn decide(mut r: Value) -> Value {
    let fresh = r["fresh"].as_f64().unwrap_or(0.0);
    let deep = r["deep"].as_f64().unwrap_or(0.0);
    let (to, why) = if r["kind"] == "recall" {
        ("sky", "нужна память облачного агента".to_string())
    } else if fresh <= NO && deep <= NO {
        ("local", "облако не нужно".to_string())
    } else if fresh >= YES || deep >= YES {
        let words: Vec<&str> = [
            ("свежие факты", fresh >= YES),
            ("долгое рассуждение", deep >= YES),
        ]
        .iter()
        .filter(|x| x.1)
        .map(|x| x.0)
        .collect();
        ("sky", format!("нужны {}", words.join(" и ")))
    } else {
        ("sky", "не решено — как без триажа".to_string())
    };
    let kind = if to == "sky" {
        r["kind"].as_str().unwrap_or("solve").to_string()
    } else {
        "solve".into()
    };
    let note = format!(
        "TypeSafe: {} ({why}; факты {fresh:.2}, рассуждение {deep:.2})",
        if to == "local" {
            "локально".to_string()
        } else {
            format!("облако · {}", kind_name(&kind).to_lowercase())
        }
    );
    r["to"] = json!(to);
    r["kind"] = json!(kind);
    r["why"] = json!(why);
    r["note"] = json!(note);
    r
}

fn ask(
    body: &Value,
    key: &str,
    url: &str,
    timeout_s: f64,
    cancel: Option<&AtomicBool>,
) -> Result<Value, String> {
    if key.is_empty() {
        return Err("нет ключа TypeSafe".into());
    }
    if body
        .pointer("/state/task")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .is_empty()
    {
        return Err("пустая задача".into());
    }
    super::net::post_json(
        &format!("{}/v1/systemone", url.trim_end_matches('/')),
        body,
        &[
            ("Authorization", format!("Bearer {key}")),
            ("Accept", "application/json".into()),
        ],
        timeout_s,
        cancel,
    )
    .map_err(|e| {
        // тело ошибки (422) может повторять вход — в заметку и аудит идёт только код
        let m = &e.msg;
        if m.len() >= 8
            && m.starts_with("HTTP ")
            && m.as_bytes()[5..8].iter().all(u8::is_ascii_digit)
        {
            m[..8].to_string()
        } else {
            crate::util::clip(m, 200)
        }
    })
}

/// `ask_noul`: проверить один вопрос о предоставленном материале. -> {probability, model, input_tokens, output_tokens}.
pub fn ask_noul(
    task: &str,
    question: &str,
    key: &str,
    model: &str,
    url: &str,
    timeout_s: f64,
    cancel: Option<&AtomicBool>,
) -> Result<Value, String> {
    if question.trim().is_empty() {
        return Err("пустой вопрос Jev".into());
    }
    let body = json!({"model": model, "state": {"task": task}, "questions": {
        "check": {"type": "noul", "instructions": question}}});
    let data = ask(&body, key, url, timeout_s, cancel)?;
    let Some(answers) = data.get("answers").and_then(Value::as_object) else {
        return Err("ответ не по схеме: нет answers".into());
    };
    let p = noul(answers, "check")?;
    let m = match data.get("model") {
        Some(v) if crate::util::truthy(Some(v)) => crate::util::py_str(v),
        _ => model.to_string(),
    };
    let mut r = json!({"probability": p, "model": m.chars().take(40).collect::<String>()});
    for (k, v) in usage(&data) {
        r[k] = v;
    }
    Ok(r)
}

/// `triage`: один запрос для всех вопросов триажа.
pub fn triage(
    task: &str,
    key: &str,
    model: &str,
    url: &str,
    timeout_s: f64,
    cancel: Option<&AtomicBool>,
) -> Result<Value, String> {
    let body =
        json!({"model": model, "state": {"task": task}, "questions": table()["triage_questions"]});
    let data = ask(&body, key, url, timeout_s, cancel)?;
    Ok(decide(parse(&data)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answers(fresh: f64, deep: f64, kind: &str) -> Value {
        json!({"model": "jev-1.14.0", "usage": {"input_tokens": 50}, "answers": {
            "needs_fresh_facts": {"type": "noul", "noul": fresh}, "needs_deep_reasoning": {"type": "noul", "noul": deep},
            "work_kind": {"type": "choice", "choice": kind, "probabilities": {kind: 0.9}}}})
    }

    #[test]
    fn table_of_decisions() {
        for (f, d, k, to, want) in [
            (0.05, 0.1, "research", "local", "solve"),
            (0.9, 0.1, "research", "sky", "research"),
            (0.1, 0.85, "solve", "sky", "solve"),
            (0.5, 0.2, "review", "sky", "review"),
            (0.3, 0.3, "solve", "local", "solve"),
            (0.2, 0.04, "recall", "sky", "recall"),
        ] {
            let r = decide(parse(&answers(f, d, k)).unwrap());
            assert_eq!(
                (r["to"].as_str().unwrap(), r["kind"].as_str().unwrap()),
                (to, want)
            );
        }
        let r = parse(&answers(0.05, 0.1, "research")).unwrap();
        assert_eq!(r["input_tokens"], 50);
        assert!(r["output_tokens"].is_null());
        assert!(parse(&json!({"answers": {}})).is_err());
    }
}
