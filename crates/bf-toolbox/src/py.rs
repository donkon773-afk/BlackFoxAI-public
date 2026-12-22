//! Мелочи Python, от которых зависит вид ответов: str(), истинность, срез строки по символам.

use serde_json::Value;

/// Истинность по правилам Python: None, False, 0, "", [] и {} — ложь.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `str(x)` для простых значений JSON (как Python напечатал бы их через str()).
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(f) = n.as_f64().filter(|_| n.is_f64()) {
                bf_proto::pyjson::py_float_repr(f)
            } else {
                n.to_string()
            }
        }
        other => bf_proto::pyjson::to_string(other).unwrap_or_default(),
    }
}

/// `x or ""` → строка для строки, "" для ложного, str(x) для прочего.
pub fn str_or_empty(v: Option<&Value>) -> String {
    if !truthy(v) {
        return String::new();
    }
    py_str(v.unwrap())
}

/// Срез строки по символам (как Python `s[:n]`).
pub fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
