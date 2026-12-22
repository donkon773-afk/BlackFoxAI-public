//! Мелочи, общие для всего хаба: время как у Python, «истинность» значений JSON, доступ по пути.

use serde_json::{Map, Value};

/// `datetime.now().isoformat(timespec="seconds")` — местное время без пояса.
pub fn now_iso() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// Местное время по epoch, как `datetime.fromtimestamp(t).isoformat(timespec="seconds")`.
pub fn iso_from_ts(ts: f64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts.floor() as i64, 0) {
        chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) => {
            t.format("%Y-%m-%dT%H:%M:%S").to_string()
        }
        chrono::LocalResult::None => String::new(),
    }
}

/// `datetime.fromisoformat(s).timestamp()` для вида без пояса (местное время). None — не разобрать.
pub fn ts_from_iso(s: &str) -> Option<f64> {
    use chrono::TimeZone;
    let s = s.trim();
    let fmts = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ];
    for f in fmts {
        if let Ok(t) = chrono::NaiveDateTime::parse_from_str(s, f) {
            return match chrono::Local.from_local_datetime(&t) {
                chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) => {
                    Some(t.timestamp_millis() as f64 / 1000.0)
                }
                chrono::LocalResult::None => None,
            };
        }
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return ts_from_iso(&format!("{d}T00:00:00"));
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(t.timestamp_millis() as f64 / 1000.0);
    }
    None
}

pub fn now() -> f64 {
    bf_proto::util::unix_now()
}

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

/// Значение по пути ключей объекта (`a.b.c`): None, если по дороге не объект.
pub fn at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for k in path {
        cur = cur.as_object()?.get(*k)?;
    }
    Some(cur)
}

/// Объект по ключу или пустой (как `(x.get(k) or {})`).
pub fn obj(v: Option<&Value>) -> &Map<String, Value> {
    static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    match v {
        Some(Value::Object(m)) => m,
        _ => EMPTY.get_or_init(Map::new),
    }
}

/// Строка по ключу ("" — нет или не строка).
pub fn s<'a>(m: &'a Map<String, Value>, k: &str) -> &'a str {
    m.get(k).and_then(Value::as_str).unwrap_or("")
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

/// Целое число JSON, но не bool (Python: `isinstance(v, int) and not isinstance(v, bool)`).
pub fn as_int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.as_i64(),
        _ => None,
    }
}

/// Число (int или float), но не bool.
pub fn as_num(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    }
}

/// `float(x or 0)` — мягкий разбор числа (строка тоже).
pub fn float_or0(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0.0),
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        _ => 0.0,
    }
}

/// `deep_merge(base, override)` из hub_parts/01_defaults.py.
pub fn deep_merge(base: &Value, over: &Value) -> Value {
    let mut out = base.clone();
    if let (Some(o), Some(ov)) = (out.as_object_mut(), over.as_object()) {
        for (k, v) in ov {
            match (o.get(k), v) {
                (Some(Value::Object(_)), Value::Object(_)) => {
                    let merged = deep_merge(&o[k], v);
                    o.insert(k.clone(), merged);
                }
                _ => {
                    o.insert(k.clone(), v.clone());
                }
            }
        }
    }
    out
}

/// sha256 hex строки (`token_hash`).
pub fn token_hash(s: &str) -> String {
    bf_proto::token::token_hash(s)
}

/// Случайный токен base64url без «=» (`new_token(n)`).
pub fn new_token(n: usize) -> String {
    bf_proto::token::new_token_n(n).expect("системный генератор случайных чисел")
}

/// Случайные байты.
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("системный генератор случайных чисел");
    b
}

/// Случайное число в [0, n).
pub fn rand_below(n: usize) -> usize {
    loop {
        let b = random_bytes(4);
        let x = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
        let lim = (u32::MAX as usize / n) * n;
        if x < lim {
            return x % n;
        }
    }
}

/// `"".join(secrets.choice(alphabet) for _ in range(n))`.
pub fn random_choice(alphabet: &str, n: usize) -> String {
    let chars: Vec<char> = alphabet.chars().collect();
    (0..n).map(|_| chars[rand_below(chars.len())]).collect()
}

/// `secrets.token_hex(n)`.
pub fn token_hex(n: usize) -> String {
    hex::encode(random_bytes(n))
}

/// `uuid.uuid4().hex`.
pub fn uuid_hex() -> String {
    let mut b = random_bytes(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    hex::encode(b)
}

/// JSON ответа: `json.dumps(data, ensure_ascii=False)`.
pub fn dumps(v: &Value) -> String {
    bf_proto::pyjson::to_string(v).unwrap_or_else(|_| "{}".into())
}

#[macro_export]
macro_rules! jobj {
    ($($t:tt)*) => { serde_json::json!({ $($t)* }) };
}

/// Как `json.loads` Python, а не строгий JSON: одиночные половинки суррогатной пары в `\uXXXX` и литералы
/// NaN / Infinity / -Infinity. Половинка без пары → U+FFFD (`placeholder=false`) или временный знак
/// U+10F000+(код−D800) (`placeholder=true`, для потока модели: пара, разорванная между кусками, склеивается
/// `heal_surrogates`). NaN → null, ±Infinity → ±1.7976931348623157e308 (ответы хаба остаются строгим JSON).
pub fn py_json_compat(text: &str, placeholder: bool) -> std::borrow::Cow<'_, str> {
    if !text.contains("\\u") && !text.contains("NaN") && !text.contains("Infinity") {
        return std::borrow::Cow::Borrowed(text);
    }
    let b = text.as_bytes();
    let hex = |i: usize| -> Option<u32> {
        let h = text.get(i..i + 4)?;
        if h.bytes().all(|c| c.is_ascii_hexdigit()) {
            u32::from_str_radix(h, 16).ok()
        } else {
            None
        }
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_str = false;
    let mut last = 0;
    while i < b.len() {
        let c = b[i];
        if in_str {
            if c == b'\\' {
                if b.get(i + 1) == Some(&b'u') {
                    if let Some(u) = hex(i + 2) {
                        if (0xD800..0xDC00).contains(&u) {
                            let low = (b.get(i + 6) == Some(&b'\\') && b.get(i + 7) == Some(&b'u'))
                                .then(|| hex(i + 8))
                                .flatten()
                                .filter(|l| (0xDC00..0xE000).contains(l));
                            if low.is_some() {
                                i += 12;
                                continue;
                            }
                        }
                        if (0xD800..0xE000).contains(&u) {
                            out.push_str(&text[last..i]);
                            out.push(if placeholder {
                                char::from_u32(0x10F000 + (u - 0xD800)).unwrap()
                            } else {
                                '\u{FFFD}'
                            });
                            i += 6;
                            last = i;
                            continue;
                        }
                    }
                }
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        let mut matched = false;
        for (tok, rep) in [
            ("-Infinity", "-1.7976931348623157e308"),
            ("Infinity", "1.7976931348623157e308"),
            ("NaN", "null"),
        ] {
            if b[i..].starts_with(tok.as_bytes()) {
                out.push_str(&text[last..i]);
                out.push_str(rep);
                i += tok.len();
                last = i;
                matched = true;
                break;
            }
        }
        if !matched {
            i += 1;
        }
    }
    out.push_str(&text[last..]);
    std::borrow::Cow::Owned(out)
}

/// Временные знаки половинок (`py_json_compat(…, true)`): пара старшей и младшей — исходный символ, одиночная — U+FFFD.
pub fn heal_surrogates(s: &str) -> std::borrow::Cow<'_, str> {
    let is_ph = |c: char| (0x10F000..0x10F800).contains(&(c as u32));
    if !s.chars().any(is_ph) {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if !is_ph(c) {
            out.push(c);
            continue;
        }
        let u = c as u32 - 0x10F000 + 0xD800;
        if (0xD800..0xDC00).contains(&u) {
            if let Some(&n) = it.peek() {
                let l = n as u32;
                if is_ph(n) && (0xDC00..0xE000).contains(&(l - 0x10F000 + 0xD800)) {
                    it.next();
                    let cp = 0x10000 + ((u - 0xD800) << 10) + (l - 0x10F000 + 0xD800 - 0xDC00);
                    out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                    continue;
                }
            }
        }
        out.push('\u{FFFD}');
    }
    std::borrow::Cow::Owned(out)
}

#[cfg(test)]
mod compat_tests {
    use super::*;

    #[test]
    fn lenient_json() {
        let v: Value = serde_json::from_str(&py_json_compat(
            r#"{"a":"x\ud83dy","b":NaN,"c":-Infinity,"d":"😀","e":"\\ud83d"}"#,
            false,
        ))
        .unwrap();
        assert_eq!(v["a"], "x\u{FFFD}y");
        assert!(v["b"].is_null());
        assert!(v["c"].as_f64().unwrap() < -1e300);
        assert_eq!(v["d"], "😀");
        assert_eq!(v["e"], "\\ud83d");
        let a: Value = serde_json::from_str(&py_json_compat(r#""пара \ud83d""#, true)).unwrap();
        let b: Value = serde_json::from_str(&py_json_compat(r#""\ude00 цела""#, true)).unwrap();
        let joined = format!("{}{}", a.as_str().unwrap(), b.as_str().unwrap());
        assert_eq!(heal_surrogates(&joined), "пара 😀 цела");
        assert_eq!(heal_surrogates(a.as_str().unwrap()), "пара \u{FFFD}");
    }
}
