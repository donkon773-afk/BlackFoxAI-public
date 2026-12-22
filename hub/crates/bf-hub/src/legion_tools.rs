//! Программные страховки и проверки Легиона: legion_guard.py, legion_ledger.py, legion_exact.py, legion_result.py,
//! legion_image.py, legion_network.py и кадры aml_llm.py (E1/M1). Ни одного вызова модели здесь нет.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use base64::Engine as _;
use num_bigint::BigInt;
use num_traits::{Signed, Zero};
use regex::Regex;
use serde_json::{json, Map, Value};

fn rx(p: &str) -> Regex {
    Regex::new(p).expect("legion regex")
}

/// `str.isprintable()` с запасом (как desktop_updates): управляющие, пробельные кроме пробела, форматные — нет.
pub fn printable(c: char) -> bool {
    let u = c as u32;
    !(c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(u, 0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x180E | 0x200B..=0x200F
            | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0xE000..=0xF8FF
            | 0xF0000..)
        || (u & 0xFFFE) == 0xFFFE)
}

// ---- legion_guard ---------------------------------------------------------------------------------------------------

const MIN_RATIO_BYTES: usize = 600;
const MAX_RATIO: f64 = 4.0;

struct GuardState {
    thinkers: HashMap<String, u64>,
    ratios: HashMap<String, (f64, u64)>,
}

fn guard_state() -> &'static Mutex<GuardState> {
    static S: OnceLock<Mutex<GuardState>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(GuardState {
            thinkers: HashMap::new(),
            ratios: HashMap::new(),
        })
    })
}

fn think_preamble() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        rx(r"(?i)^\s*(?:<think>|<\|channel\|>analysis|thinking process\s*:|thought process\s*:|reasoning\s*:|(?:okay|ok|alright|hmm),?\s+(?:so\s+)?(?:let me|let's|i need to|the user)|ход рассуждений\s*:|размышления\s*:)")
    })
}

/// Модель потратила вывод на рассуждения.
pub fn thinks_in_text(response: &Value) -> bool {
    if response
        .get("reasoning")
        .and_then(Value::as_str)
        .is_some_and(|r| !r.trim().is_empty())
    {
        return true;
    }
    response
        .get("content")
        .and_then(Value::as_str)
        .is_some_and(|c| think_preamble().is_match(c))
}

pub fn note_thinker(executor: &str) {
    let mut g = guard_state().lock().unwrap_or_else(|e| e.into_inner());
    *g.thinkers.entry(executor.to_string()).or_insert(0) += 1;
}

pub fn is_thinker(executor: &str) -> bool {
    guard_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .thinkers
        .get(executor)
        .copied()
        .unwrap_or(0)
        > 0
}

fn model_key(name: &str) -> String {
    let s = name.trim().to_lowercase().replace('\\', "/");
    let s = s.rsplit('/').next().unwrap_or("").to_string();
    static R: OnceLock<[Regex; 2]> = OnceLock::new();
    let r = R.get_or_init(|| [rx(r"\.gguf$"), rx(r"[@:](?:q\d\w*|f16|bf16|latest)$")]);
    let s = r[0].replace(&s, "").into_owned();
    let s = r[1].replace(&s, "").into_owned();
    s.chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

/// True, если движок ответил явно другой моделью.
pub fn served_mismatch(expected: &str, served: &str) -> bool {
    let (a, b) = (model_key(expected), model_key(served));
    let generic = ["default", "auto", "x", "model"];
    if a.is_empty()
        || b.is_empty()
        || generic.contains(&a.as_str())
        || generic.contains(&b.as_str())
    {
        return false;
    }
    !a.contains(&b) && !b.contains(&a)
}

/// `code_parses`: `ast.parse` единственного блока Python — интерпретатором Python машины хаба (`crate::py_ast`);
/// Python нет — «проверять нечего» (None), и арбитраж по коду не применяется. Код не исполняется.
pub fn code_parses(text: &str) -> Option<bool> {
    crate::py_ast::code_parses(text)
}

pub fn note_ratio(executor: &str, request_bytes: usize, prompt_tokens: Option<i64>) {
    let Some(pt) = prompt_tokens.filter(|p| *p > 0) else {
        return;
    };
    if request_bytes < MIN_RATIO_BYTES {
        return;
    }
    let ratio = request_bytes as f64 / pt as f64;
    let mut g = guard_state().lock().unwrap_or_else(|e| e.into_inner());
    let cur = g.ratios.get(executor).copied();
    g.ratios.insert(
        executor.to_string(),
        (
            cur.map_or(ratio, |c| c.0.min(ratio)),
            cur.map_or(0, |c| c.1) + 1,
        ),
    );
}

pub fn text_ratio(text: &str) -> f64 {
    let n = text.chars().count();
    if n == 0 {
        return 1.0;
    }
    (text.len() as f64 / n as f64 * 0.9).clamp(1.0, 1.8)
}

pub fn bytes_per_token(executor: &str, default: f64) -> f64 {
    let cur = guard_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ratios
        .get(executor)
        .copied();
    match cur {
        None => default.max(1.0),
        Some((r, _)) => (r * 0.85).clamp(1.0, MAX_RATIO),
    }
}

fn nums_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"\d+(?:[.,]\d+)?"))
}

/// `(?<![\d.,])N(?![\d]|[.,]\d)` в строке s.
fn has_number(s: &str, n: &str) -> bool {
    let c: Vec<char> = s.chars().collect();
    let nc: Vec<char> = n.chars().collect();
    if nc.is_empty() || nc.len() > c.len() {
        return false;
    }
    for i in 0..=c.len() - nc.len() {
        if c[i..i + nc.len()] != nc[..] {
            continue;
        }
        if i > 0 && (c[i - 1].is_ascii_digit() || matches!(c[i - 1], '.' | ',')) {
            continue;
        }
        let e = i + nc.len();
        if c.get(e).is_some_and(|x| x.is_ascii_digit())
            || (matches!(c.get(e), Some('.' | ','))
                && c.get(e + 1).is_some_and(|x| x.is_ascii_digit()))
        {
            continue;
        }
        return true;
    }
    false
}

/// Оставить в выписке только то, что есть в исходной части: (текст, оставлено, отброшено).
pub fn ground_extract(note: &str, part: &str, limit: usize) -> (String, usize, usize) {
    let source: Vec<String> = part
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let flat = part.split_whitespace().collect::<Vec<_>>().join(" ");
    static NONE: OnceLock<Regex> = OnceLock::new();
    let none = NONE.get_or_init(|| rx(r"(?i)\A\W*(?:нет|none|no)\W*\z"));
    let (mut kept, mut dropped): (Vec<String>, usize) = (vec![], 0);
    for line in note.lines() {
        let line = line
            .trim()
            .trim_matches(['-', '*', '•', '>', '`', '"', '«', '»'])
            .trim();
        if line.is_empty() || none.is_match(line) {
            continue;
        }
        if line.chars().count() >= 8
            && flat.contains(&line.split_whitespace().collect::<Vec<_>>().join(" "))
        {
            kept.push(line.to_string());
            continue;
        }
        let nums: Vec<&str> = nums_re()
            .find_iter(line)
            .map(|m| m.as_str())
            .filter(|n| n.chars().count() >= 2)
            .collect();
        if !nums.is_empty() {
            let hits: Vec<&String> = source
                .iter()
                .filter(|s| nums.iter().all(|n| has_number(s, n)))
                .collect();
            if (1..=3).contains(&hits.len()) {
                for h in hits {
                    if !kept.contains(h) {
                        kept.push(h.clone());
                    }
                }
                continue;
            }
        }
        dropped += 1;
    }
    let mut seen = HashSet::new();
    let kept: Vec<String> = kept
        .into_iter()
        .filter(|k| seen.insert(k.clone()))
        .take(limit)
        .collect();
    let n = kept.len();
    (kept.join("\n"), n, dropped)
}

fn utf8_prefix(s: &str, size: usize) -> &str {
    let mut end = size.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Разрезать текст на части не больше size байт по строкам; None — частей нужно больше limit.
pub fn split_text(text: &str, size: usize, limit: usize) -> Option<Vec<String>> {
    if size == 0 {
        return None;
    }
    if text.len() <= size {
        return Some(vec![text.to_string()]);
    }
    let (mut parts, mut cur) = (vec![], String::new());
    for piece in text.split_inclusive('\n') {
        let mut piece = piece.to_string();
        while piece.len() > size {
            let mut cut = utf8_prefix(&piece, size).to_string();
            if cut.is_empty() {
                cut = piece.chars().next().map(String::from).unwrap_or_default();
            }
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
            piece = piece[cut.len()..].to_string();
            parts.push(cut);
        }
        if cur.len() + piece.len() > size {
            parts.push(std::mem::replace(&mut cur, piece));
        } else {
            cur.push_str(&piece);
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    let parts: Vec<String> = parts.into_iter().filter(|p| !p.trim().is_empty()).collect();
    (parts.len() <= limit).then_some(parts)
}

// ---- JSON без повторных полей ---------------------------------------------------------------------------------------

/// `json.loads(text, object_pairs_hook=_unique_fields)`: None — неверный JSON или повтор имени поля.
pub fn unique_json(text: &str) -> Option<Value> {
    let fixed = crate::util::py_json_compat(text, false).into_owned();
    if crate::delegates::duplicate_keys(&fixed).unwrap_or(true) {
        return None;
    }
    serde_json::from_str(&fixed).ok()
}

// ---- legion_result --------------------------------------------------------------------------------------------------

const RESULT_TYPES: [&str; 4] = ["string", "boolean", "integer", "number"];

fn identifier(name: &str) -> bool {
    name.chars().count() <= 32
        && name
            .chars()
            .next()
            .is_some_and(|c| c == '_' || c.is_alphabetic())
        && name.chars().all(|c| c == '_' || c.is_alphanumeric())
}

/// `legion_result.schema`: JSON-схема строгого ответа.
pub fn result_schema(fields: &Value) -> Result<Value, String> {
    let Some(f) = fields.as_object().filter(|f| (1..=12).contains(&f.len())) else {
        return Err("Укажите от 1 до 12 полей результата".into());
    };
    let mut props = Map::new();
    for (name, kind) in f {
        if !identifier(name) {
            return Err("Имя поля должно быть идентификатором до 32 знаков".into());
        }
        if !kind.as_str().is_some_and(|k| RESULT_TYPES.contains(&k)) {
            return Err("Тип поля должен быть string, integer, number или boolean".into());
        }
        props.insert(name.clone(), json!({"type": kind}));
    }
    Ok(
        json!({"type": "object", "properties": props, "required": f.keys().collect::<Vec<_>>(), "additionalProperties": false}),
    )
}

/// `legion_result.matches`.
pub fn result_matches(text: &str, fields: &Value) -> bool {
    let (Some(v), Some(f)) = (unique_json(text), fields.as_object()) else {
        return false;
    };
    let Some(o) = v.as_object() else {
        return false;
    };
    if o.len() != f.len() || !f.keys().all(|k| o.contains_key(k)) {
        return false;
    }
    f.iter().all(|(k, kind)| {
        let x = &o[k];
        match kind.as_str().unwrap_or("") {
            "string" => x.is_string(),
            "boolean" => x.is_boolean(),
            "integer" => x.is_i64() || x.is_u64(),
            "number" => x.is_number() && x.as_f64().is_some_and(f64::is_finite),
            _ => false,
        }
    })
}

// ---- legion_ledger --------------------------------------------------------------------------------------------------

const SCALE: u32 = 12;

fn scale() -> BigInt {
    BigInt::from(10u32).pow(SCALE)
}

/// Десятичное число как целое в единицах 10^-12.
fn dec_parse(s: &str) -> Option<BigInt> {
    let (neg, body) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (ip, fp) = body.split_once('.').unwrap_or((body, ""));
    if ip.is_empty() || fp.len() > SCALE as usize {
        return None;
    }
    let v: BigInt = format!("{ip}{fp:0<12}").parse().ok()?;
    Some(if neg { -v } else { v })
}

fn render_decimal(total: &BigInt) -> String {
    if total.is_zero() {
        return "0".into();
    }
    let a = total.abs();
    let (ip, fp) = (&a / scale(), &a % scale());
    let frac = format!("{:0>12}", fp.to_string());
    let frac = frac.trim_end_matches('0');
    let sign = if total.is_negative() { "-" } else { "" };
    if frac.is_empty() {
        format!("{sign}{ip}")
    } else {
        format!("{sign}{ip}.{frac}")
    }
}

fn label(v: &Value, limit: usize) -> bool {
    v.as_str().is_some_and(|s| {
        (1..=limit).contains(&s.chars().count())
            && !s.trim().is_empty()
            && s.len() <= limit
            && s.chars().all(printable)
    })
}

fn mapping(v: Option<&Value>, default: &Value) -> Option<Map<String, Value>> {
    let m = v.cloned().unwrap_or_else(|| default.clone());
    let m = m.as_object()?.clone();
    let d = default.as_object()?;
    let vals: HashSet<String> = m.values().map(crate::util::py_str).collect();
    (m.len() == d.len()
        && d.keys().all(|k| m.contains_key(k))
        && m.values().all(|v| label(v, 48))
        && vals.len() == m.len())
    .then_some(m)
}

fn amount(raw: &Value, numeric: &str) -> Option<BigInt> {
    match raw {
        Value::Number(n) if n.is_i64() || n.is_u64() => {
            let lim: i128 = if numeric == "integer" {
                999_999_999_999
            } else {
                (1i128 << 53) - 1
            };
            let x = n
                .as_i64()
                .map(i128::from)
                .or_else(|| n.as_u64().map(i128::from))?;
            (x.abs() <= lim).then(|| BigInt::from(x) * scale())
        }
        Value::String(s) => {
            static R: OnceLock<[Regex; 2]> = OnceLock::new();
            let r = R.get_or_init(|| {
                [
                    rx(r"\A[+-]?[0-9]{1,12}\z"),
                    rx(r"\A[+-]?[0-9]{1,30}(?:\.[0-9]{1,12})?\z"),
                ]
            });
            let re = if numeric == "integer" { &r[0] } else { &r[1] };
            (s.chars().count() <= 44 && re.is_match(s))
                .then(|| dec_parse(s))
                .flatten()
        }
        _ => None,
    }
}

fn parse_answer(answer: &Value, numeric: &str) -> Option<Value> {
    let parsed;
    let a = match answer {
        Value::String(s) => {
            if s.chars().count() > 1024 || s.len() > 1024 {
                return None;
            }
            let t = s.trim();
            static F: OnceLock<Regex> = OnceLock::new();
            let f = F.get_or_init(|| rx(r"(?is)\A```(?:json)?[ \t]*\r?\n(.*?)\r?\n```\z"));
            let inner = f
                .captures(t)
                .map(|c| c[1].to_string())
                .unwrap_or_else(|| t.to_string());
            parsed = unique_json(&inner)?;
            &parsed
        }
        v => v,
    };
    let o = a.as_object()?;
    if o.len() != 2 || !o.contains_key("net") || !o.contains_key("used") {
        return None;
    }
    let max = (1i64 << 53) - 1;
    let used = o["used"]
        .as_i64()
        .filter(|u| (0..=max).contains(u) && !o["used"].is_f64())?;
    let net = if numeric == "integer" {
        let n = o["net"]
            .as_i64()
            .filter(|n| n.abs() <= max && !o["net"].is_f64())?;
        json!(n)
    } else {
        let s = o["net"].as_str()?;
        static D: OnceLock<Regex> = OnceLock::new();
        let d = D.get_or_init(|| rx(r"\A[+-]?[0-9]{1,34}(?:\.[0-9]{1,12})?\z"));
        if s.chars().count() > 48 || !d.is_match(s) {
            return None;
        }
        json!(render_decimal(&dec_parse(s)?))
    };
    Some(json!({"net": net, "used": used}))
}

/// `legion_ledger.evaluate(contract[, answer])`.
pub fn ledger_evaluate(
    contract: &Value,
    answer: Option<&Value>,
    cancelled: &dyn Fn() -> bool,
) -> Value {
    let mode = if answer.is_none() {
        "compute"
    } else {
        "compare"
    };
    let report = |status: &str, reason: &str, value: Value, details: Value| {
        let mut r = json!({"status": status, "reason": reason, "mode": mode, "value": value});
        if let Some(d) = details.as_object() {
            for (k, v) in d {
                r[k.as_str()] = v.clone();
            }
        }
        r
    };
    if cancelled() {
        return report("cancelled", "cancelled", Value::Null, Value::Null);
    }
    let Some(c) = contract.as_object().filter(|c| c.contains_key("kind")) else {
        return report("invalid", "contract_shape", Value::Null, Value::Null);
    };
    if c["kind"] != json!("ledger.v1") {
        return report("unsupported", "kind", Value::Null, Value::Null);
    }
    let options = [
        "kind",
        "rows",
        "columns",
        "status_filter",
        "numeric",
        "dedup",
    ];
    if c.keys().any(|k| !options.contains(&k.as_str())) {
        return report("unsupported", "option", Value::Null, Value::Null);
    }
    let numeric = c.get("numeric").cloned().unwrap_or(json!("integer"));
    let Some(numeric) = numeric
        .as_str()
        .filter(|n| ["integer", "decimal"].contains(n))
        .map(String::from)
    else {
        return report("unsupported", "numeric", Value::Null, Value::Null);
    };
    if c.get("dedup").is_some_and(|d| d != "id") {
        return report("unsupported", "dedup", Value::Null, Value::Null);
    }
    let Some(columns) = mapping(
        c.get("columns"),
        &json!({"id": "id", "delta": "delta", "status": "status"}),
    ) else {
        return report("invalid", "columns", Value::Null, Value::Null);
    };
    let Some(statuses) = mapping(
        c.get("status_filter"),
        &json!({"apply": "ok", "void": "void"}),
    ) else {
        return report("invalid", "status_filter", Value::Null, Value::Null);
    };
    let Some(rows) = c.get("rows").and_then(Value::as_array) else {
        return report("invalid", "rows", Value::Null, Value::Null);
    };
    if rows.len() > 1024 {
        return report("invalid", "row_limit", Value::Null, Value::Null);
    }
    let required: HashSet<&str> = columns.values().filter_map(Value::as_str).collect();
    let mut applied: HashMap<String, (BigInt, usize)> = HashMap::new();
    let (mut voids, mut duplicates) = (0, 0);
    let mut total = BigInt::zero();
    for (i, row) in rows.iter().enumerate() {
        let n = i + 1;
        if cancelled() {
            return report("cancelled", "cancelled", Value::Null, Value::Null);
        }
        let Some(r) = row.as_object().filter(|r| {
            r.len() == required.len() && r.keys().all(|k| required.contains(k.as_str()))
        }) else {
            return report("invalid", "row_shape", Value::Null, json!({"row": n}));
        };
        let get = |k: &str| {
            r.get(columns[k].as_str().unwrap_or(""))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let (key, amt, status) = (get("id"), get("delta"), get("status"));
        if !label(&key, 128) {
            return report("invalid", "id", Value::Null, json!({"row": n}));
        }
        if status != statuses["apply"] && status != statuses["void"] {
            return report("invalid", "status", Value::Null, json!({"row": n}));
        }
        let Some(delta) = amount(&amt, &numeric) else {
            return report("invalid", "delta", Value::Null, json!({"row": n}));
        };
        if status == statuses["void"] {
            voids += 1;
            continue;
        }
        let k = key.as_str().unwrap_or("").to_string();
        if let Some((prev, first)) = applied.get(&k) {
            if *prev != delta {
                return report(
                    "invalid",
                    "duplicate_conflict",
                    Value::Null,
                    json!({"row": n, "first_row": first}),
                );
            }
            duplicates += 1;
            continue;
        }
        total += &delta;
        applied.insert(k, (delta, n));
    }
    let net = if numeric == "integer" {
        let v = &total / scale();
        serde_json::from_str::<Value>(&v.to_string()).unwrap_or(Value::Null)
    } else {
        json!(render_decimal(&total))
    };
    let value = json!({"net": net, "used": applied.len()});
    let counts = json!({"counts": {"rows": rows.len(), "duplicates": duplicates, "void": voids}});
    let parsed = answer.and_then(|a| parse_answer(a, &numeric));
    if cancelled() {
        return report("cancelled", "cancelled", Value::Null, Value::Null);
    }
    match answer {
        None => report("verified", "computed", value, counts),
        Some(_) => match parsed {
            None => report("invalid", "answer_shape", value, counts),
            Some(p) if p != value => report("mismatch", "different", value, counts),
            Some(_) => report("verified", "matched", value, counts),
        },
    }
}

// ---- legion_exact ---------------------------------------------------------------------------------------------------

/// `reconcile_ledger(task, answer)`: точная проверка узко заданного реестра.
pub fn reconcile_ledger(task: &str, answer: &str) -> Option<Value> {
    static R: OnceLock<[Regex; 3]> = OnceLock::new();
    let r = R.get_or_init(|| {
        [
            rx(r"(?i)\A\s*(?:(?:Synthetic internal batch|Batch) [A-Za-z0-9_-]{1,80}\.\s*)?Ledger entries as ID\|signed delta\|status:\s*(?P<records>[^.\n]+)\.\s*Ignore void entries, apply each listed ID only once\.\s*Report the net change and number of applied entries\.\s*Return exactly one JSON object with integer fields net and used\.\s*\z"),
            rx(r"(?i)\A\s*([A-Za-z0-9_-]{1,80})\|([+-]?[0-9]{1,12})\|(ok|void)\s*\z"),
            rx(r"(?is)\A```(?:json)?[ \t]*\r?\n(.*?)\r?\n```\z"),
        ]
    });
    let m = r[0].captures(task)?;
    let parts: Vec<&str> = m["records"].split(';').collect();
    if !(1..=1024).contains(&parts.len()) {
        return None;
    }
    let mut unique: Vec<(String, i64)> = vec![];
    for p in parts {
        let row = r[1].captures(p)?;
        if row[3].to_lowercase() == "void" {
            continue;
        }
        let value: i64 = row[2].parse().ok()?;
        match unique.iter().find(|(k, _)| k == &row[1]) {
            Some((_, v)) if *v != value => return None,
            Some(_) => {}
            None => unique.push((row[1].to_string(), value)),
        }
    }
    let stripped = answer.trim();
    let inner = r[2]
        .captures(stripped)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| stripped.to_string());
    let parsed = unique_json(&inner)?;
    let o = parsed.as_object()?;
    if o.len() != 2 || !o.contains_key("net") || !o.contains_key("used") {
        return None;
    }
    if !o.values().all(|v| v.is_i64() || v.is_u64()) {
        return None;
    }
    // aggregate sum по полю amount (hub_program_tools) для целых записей — точная сумма
    let net: i64 = unique.iter().map(|(_, v)| v).sum();
    let value = json!({"net": net, "used": unique.len()});
    Some(json!({"verified": value, "mismatch": parsed != value}))
}

// ---- legion_image ---------------------------------------------------------------------------------------------------

const MAX_SIDE: u64 = 4096;
const MAX_PIXELS: u64 = 4_000_000;

fn invalid<T>() -> Result<T, String> {
    Err("Некорректный заголовок или структура изображения".into())
}

fn dims(w: u64, h: u64) -> Result<(u64, u64), String> {
    if w == 0 || h == 0 {
        return invalid();
    }
    if w.max(h) > MAX_SIDE || w * h > MAX_PIXELS {
        return Err(
            "Изображение должно быть до 4096 пикселей по стороне и до 4 мегапикселей".into(),
        );
    }
    Ok((w, h))
}

fn animation_pixels(canvas: Option<(u64, u64)>, count: u64) -> Result<(), String> {
    let Some(c) = canvas else {
        return invalid();
    };
    if count < 1 {
        return invalid();
    }
    if c.0 * c.1 * count > MAX_PIXELS {
        return Err("Суммарный размер кадров анимации превышает 4 мегапикселя".into());
    }
    Ok(())
}

fn be32(d: &[u8], p: usize) -> u64 {
    u32::from_be_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]) as u64
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(data);
    c.sum()
}

fn png(data: &[u8]) -> Result<(u64, u64), String> {
    if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return invalid();
    }
    let (mut pos, mut canvas, mut has_pixels) = (8usize, None, false);
    let (mut declared, mut frame_count): (Option<u64>, u64) = (None, 0);
    while pos + 12 <= data.len() {
        let size = be32(data, pos) as usize;
        let tag = &data[pos + 4..pos + 8];
        let end = pos + 8 + size;
        if end + 4 > data.len() || crc32(&data[pos + 4..end]) as u64 != be32(data, end) {
            return invalid();
        }
        let body = &data[pos + 8..end];
        if tag == b"IHDR" {
            if pos != 8 || size != 13 {
                return invalid();
            }
            let (w, h, depth, color) = (be32(body, 0), be32(body, 4), body[8], body[9]);
            let (compression, filtering, interlace) = (body[10], body[11], body[12]);
            let ok: &[u8] = match color {
                0 => &[1, 2, 4, 8, 16],
                2 | 4 | 6 => &[8, 16],
                3 => &[1, 2, 4, 8],
                _ => &[],
            };
            if !ok.contains(&depth) || compression != 0 || filtering != 0 || interlace > 1 {
                return invalid();
            }
            canvas = Some(dims(w, h)?);
        } else if canvas.is_none() {
            return invalid();
        } else if tag == b"acTL" {
            if declared.is_some() || has_pixels || size != 8 {
                return invalid();
            }
            let n = be32(body, 0);
            declared = Some(n);
            animation_pixels(canvas, n)?;
        } else if tag == b"fcTL" {
            if size != 26 || declared.is_none_or(|d| frame_count >= d) {
                return invalid();
            }
            if frame_count == 0 && has_pixels {
                animation_pixels(canvas, declared.unwrap_or(0) + 1)?;
            }
            frame_count += 1;
            let (w, h, x, y) = (be32(body, 4), be32(body, 8), be32(body, 12), be32(body, 16));
            dims(w, h)?;
            let c = canvas.unwrap_or((0, 0));
            if x + w > c.0 || y + h > c.1 {
                return invalid();
            }
        } else if tag == b"IDAT" {
            has_pixels |= size > 0;
        } else if tag == b"fdAT" && (frame_count == 0 || size <= 4) {
            return invalid();
        } else if tag == b"IEND" {
            if size != 0
                || !has_pixels
                || end + 4 != data.len()
                || declared.is_some_and(|d| frame_count != d)
            {
                return invalid();
            }
            return canvas.map_or_else(invalid, Ok);
        }
        pos = end + 4;
    }
    invalid()
}

fn jpeg(data: &[u8]) -> Result<(u64, u64), String> {
    if !data.starts_with(b"\xff\xd8") {
        return invalid();
    }
    let (mut pos, mut canvas, mut has_scan): (usize, Option<(u64, u64)>, bool) = (2, None, false);
    const FRAMES: [u8; 13] = [
        0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF,
    ];
    while pos < data.len() {
        if data[pos] != 0xFF {
            return invalid();
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            return invalid();
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0xD9 {
            if !has_scan || pos != data.len() {
                return invalid();
            }
            return canvas.map_or_else(invalid, Ok);
        }
        if marker == 0 || marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || pos + 2 > data.len()
        {
            return invalid();
        }
        let size = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        let mut end = pos + size;
        if size < 2 || end > data.len() {
            return invalid();
        }
        if FRAMES.contains(&marker) {
            if size < 11 || canvas.is_some() {
                return invalid();
            }
            let depth = data[pos + 2];
            let h = u16::from_be_bytes([data[pos + 3], data[pos + 4]]) as u64;
            let w = u16::from_be_bytes([data[pos + 5], data[pos + 6]]) as u64;
            let channels = data[pos + 7] as usize;
            if !(1..=16).contains(&depth) || channels == 0 || size != 8 + 3 * channels {
                return invalid();
            }
            canvas = Some(dims(w, h)?);
        }
        if marker == 0xDC {
            let v = if end >= pos + 2 {
                data[pos + 2..end]
                    .iter()
                    .fold(0u64, |a, b| (a << 8) | *b as u64)
            } else {
                0
            };
            if size != 4 || canvas.is_none_or(|c| v != c.1) {
                return invalid();
            }
        }
        if marker == 0xDA {
            if canvas.is_none()
                || size < 8
                || data[pos + 2] == 0
                || size != 6 + 2 * data[pos + 2] as usize
            {
                return invalid();
            }
            let mut scan = end;
            loop {
                let Some(off) = data[scan.min(data.len())..].iter().position(|&b| b == 0xFF) else {
                    return invalid();
                };
                let next_marker = scan + off;
                scan = next_marker + 1;
                while scan < data.len() && data[scan] == 0xFF {
                    scan += 1;
                }
                if scan == data.len() {
                    return invalid();
                }
                let code = data[scan];
                if code != 0 && !(0xD0..=0xD7).contains(&code) {
                    if next_marker == end {
                        return invalid();
                    }
                    end = scan - 1;
                    break;
                }
                scan += 1;
            }
            has_scan = true;
        }
        pos = end;
    }
    invalid()
}

type Chunk<'a> = ([u8; 4], &'a [u8]);

fn riff_chunks(data: &[u8]) -> Result<Vec<Chunk<'_>>, String> {
    let (mut out, mut pos) = (vec![], 0usize);
    while pos < data.len() {
        if pos + 8 > data.len() {
            return invalid();
        }
        let tag = [data[pos], data[pos + 1], data[pos + 2], data[pos + 3]];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        let end = pos + 8 + size;
        let after = end + (size & 1);
        if after > data.len() || (after != end && data[end] != 0) {
            return invalid();
        }
        out.push((tag, &data[pos + 8..end]));
        pos = after;
    }
    Ok(out)
}

fn le(d: &[u8], p: usize, n: usize) -> u64 {
    (0..n).fold(0u64, |a, i| a | (d[p + i] as u64) << (8 * i))
}

fn webp_bitmap(tag: &[u8; 4], body: &[u8]) -> Result<(u64, u64), String> {
    if tag == b"VP8L" {
        if body.len() < 6 || body[0] != 0x2F {
            return invalid();
        }
        let bits = le(body, 1, 4);
        if bits >> 29 != 0 {
            return invalid();
        }
        return dims((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1);
    }
    if body.len() < 11 || body[0] & 1 != 0 || &body[3..6] != b"\x9d\x01\x2a" {
        return invalid();
    }
    dims(le(body, 6, 2) & 0x3FFF, le(body, 8, 2) & 0x3FFF)
}

fn webp(data: &[u8]) -> Result<(u64, u64), String> {
    if data.len() < 12
        || &data[..4] != b"RIFF"
        || &data[8..12] != b"WEBP"
        || le(data, 4, 4) as usize != data.len() - 8
    {
        return invalid();
    }
    let (mut canvas, mut bitmap, mut animation, mut header, mut frames) =
        (None, None, false, false, 0u64);
    for (i, (tag, body)) in riff_chunks(&data[12..])?.into_iter().enumerate() {
        match &tag {
            b"VP8X" => {
                if i != 0 || body.len() != 10 {
                    return invalid();
                }
                animation = body[0] & 2 != 0;
                canvas = Some(dims(le(body, 4, 3) + 1, le(body, 7, 3) + 1)?);
            }
            b"VP8 " | b"VP8L" => {
                if bitmap.is_some() || animation {
                    return invalid();
                }
                let b = webp_bitmap(&tag, body)?;
                if canvas.is_some_and(|c| c != b) {
                    return invalid();
                }
                bitmap = Some(b);
            }
            b"ANIM" => {
                if !animation || header || body.len() != 6 {
                    return invalid();
                }
                header = true;
            }
            b"ANMF" => {
                if !header || body.len() < 16 {
                    return invalid();
                }
                frames += 1;
                animation_pixels(canvas, frames)?;
                let (x, y, w, h) = (
                    le(body, 0, 3),
                    le(body, 3, 3),
                    le(body, 6, 3),
                    le(body, 9, 3),
                );
                let rect = dims(w + 1, h + 1)?;
                let c = canvas.unwrap_or((0, 0));
                if 2 * x + rect.0 > c.0 || 2 * y + rect.1 > c.1 {
                    return invalid();
                }
                let mut frame = None;
                for (inner, payload) in riff_chunks(&body[16..])? {
                    if &inner == b"VP8L" || &inner == b"VP8 " {
                        if frame.is_some() {
                            return invalid();
                        }
                        frame = Some(webp_bitmap(&inner, payload)?);
                    }
                }
                if frame != Some(rect) {
                    return invalid();
                }
            }
            _ if i == 0 => return invalid(),
            _ => {}
        }
    }
    if bitmap.is_none() && frames == 0 {
        return invalid();
    }
    canvas.or(bitmap).map_or_else(invalid, Ok)
}

/// `image_dimensions(raw, kind)`: проверенные размеры кадра без декодирования пикселей.
pub fn image_dimensions(raw: &[u8], kind: &str) -> Result<(u64, u64), String> {
    match kind {
        "png" => png(raw),
        "jpeg" => jpeg(raw),
        "webp" => webp(raw),
        _ => invalid(),
    }
}

/// `legion_jobs.image_block`.
pub fn image_block(v: Option<&Value>) -> Result<Vec<Value>, String> {
    let Some(v) = v.filter(|v| crate::util::truthy(Some(v))) else {
        return Ok(vec![]);
    };
    let Some(s) = v.as_str().filter(|s| s.chars().count() <= 700000) else {
        return Err("Изображение превышает 512 КиБ".into());
    };
    static R: OnceLock<Regex> = OnceLock::new();
    let re = R.get_or_init(|| rx(r"\Adata:image/(png|jpeg|webp);base64,([a-zA-Z0-9+/=]+)\z"));
    let Some(m) = re.captures(s) else {
        return Err("Ожидается PNG, JPEG или WebP в data URL".into());
    };
    let raw = base64::engine::general_purpose::STANDARD
        .decode(&m[2])
        .map_err(|_| "Некорректное изображение".to_string())?;
    let ok = match &m[1] {
        "png" => raw.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpeg" => raw.starts_with(b"\xff\xd8\xff"),
        _ => raw.starts_with(b"RIFF") && raw.get(8..12) == Some(b"WEBP"),
    };
    if !ok || raw.len() > 512 * 1024 {
        return Err("Формат или размер изображения не соответствует заголовку".into());
    }
    image_dimensions(&raw, &m[1])?;
    Ok(vec![json!({"type": "image_url", "image_url": {"url": s}})])
}

// ---- aml_llm: кадры E1 и M1 -----------------------------------------------------------------------------------------

const AML_MAX_BYTES: usize = 256 * 1024;
const MAX_RUNS: usize = 2048;
const E1_HEADER: &str = "E1 ref start end text ";

/// `_json`: компактный JSON без экранирования не-ASCII, с экранированием разрывов строк Unicode.
pub fn aml_json(v: &Value) -> String {
    serde_json::to_string(v)
        .unwrap_or_default()
        .replace('\u{85}', "\\u0085")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn bounded(t: &str) -> Result<(), String> {
    if t.len() > AML_MAX_BYTES {
        return Err("Expected a UTF-8 text frame up to 256 KiB".into());
    }
    Ok(())
}

/// Строка свидетельства: источник, начало, конец (в символах), выдержка.
pub type EvRow = (String, usize, usize, String);

/// `source_table(rows)`: источники в порядке первого появления.
pub fn source_table(rows: &[EvRow]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for r in rows {
        if !out.contains(&r.0) {
            out.push(r.0.clone());
        }
    }
    out
}

fn tag(names: &[String]) -> String {
    use sha2::Digest as _;
    let raw = aml_json(&json!(names));
    let mut h = sha2::Sha256::new();
    h.update(b"BlackFox E1 source table\0");
    h.update(raw.as_bytes());
    let d = h.finalize();
    format!(
        "@{}",
        base64::engine::general_purpose::URL_SAFE.encode(&d[..12])
    )
}

/// `encode_evidence(rows, source_ids)`.
pub fn encode_evidence(rows: &[EvRow], shared: Option<&[String]>) -> Result<String, String> {
    if rows.len() > 256 {
        return Err("Expected up to 256 evidence rows".into());
    }
    let names: Vec<String> = shared
        .map(|s| s.to_vec())
        .unwrap_or_else(|| source_table(rows));
    let head = format!(
        "{E1_HEADER}{}",
        if shared.is_some() {
            tag(&names)
        } else {
            aml_json(&json!(names))
        }
    );
    bounded(&head)?;
    let mut size = head.len();
    let mut lines = vec![head];
    for (name, start, end, excerpt) in rows {
        let ord = names
            .iter()
            .position(|n| n == name)
            .ok_or("Source is absent from the shared table")?
            + 1;
        let line = format!("{ord} {start} {end} {}", aml_json(&json!(excerpt)));
        size += 1 + line.len();
        if size > AML_MAX_BYTES {
            return Err("E1 frame exceeds 256 KiB".into());
        }
        lines.push(line);
    }
    Ok(lines.join("\n"))
}

/// `str.splitlines(keepends=True)`.
fn splitlines_keepends(s: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let brk = matches!(
            c,
            '\n' | '\r'
                | '\u{b}'
                | '\u{c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if brk {
            let mut end = i + c.len_utf8();
            if c == '\r' {
                if let Some(&(j, '\n')) = it.peek() {
                    end = j + 1;
                    it.next();
                }
            }
            out.push(&s[start..end]);
            start = end;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// `encode_message({"task": text})`: кадр M1 задачи (со сжатием повторов строк, если оно заметно).
pub fn encode_task(value: &str) -> Result<String, String> {
    let header = "M1 task";
    let plain = format!("{header}\n{}", aml_json(&json!(value)));
    bounded(&plain)?;
    if value.chars().count() < 32 {
        return Ok(plain);
    }
    let lines = splitlines_keepends(value);
    let (mut records, mut literals): (Vec<String>, String) = (vec![], String::new());
    let mut i = 0;
    while i < lines.len() {
        let mut j = i + 1;
        while j < lines.len() && lines[j] == lines[i] {
            j += 1;
        }
        let count = j - i;
        if count == 1 {
            literals.push_str(lines[i]);
        } else {
            if !literals.is_empty() {
                records.push(format!(
                    "1 {}",
                    aml_json(&json!(std::mem::take(&mut literals)))
                ));
            }
            records.push(format!("{count} {}", aml_json(&json!(lines[i]))));
        }
        if records.len() > MAX_RUNS {
            return Ok(plain);
        }
        i = j;
    }
    if records.is_empty() {
        return Ok(plain);
    }
    if !literals.is_empty() {
        records.push(format!("1 {}", aml_json(&json!(literals))));
    }
    if records.len() > MAX_RUNS {
        return Ok(plain);
    }
    let packed = format!("{header} rle\n{}", records.join("\n"));
    let saving = plain.len() as i64 - packed.len() as i64;
    Ok(if saving >= 16.max((plain.len() as i64 + 9) / 10) {
        packed
    } else {
        plain
    })
}

// ---- legion_network -------------------------------------------------------------------------------------------------

fn positive(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
        .filter(|x| x.is_finite() && *x > 0.0)
}

fn timestamp(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        Value::String(s) => {
            let s = s.replace('Z', "+00:00");
            if let Ok(d) = chrono::DateTime::parse_from_rfc3339(&s) {
                return Some(d.timestamp_millis() as f64 / 1000.0);
            }
            // метки хаба без пояса — местное время процесса (`datetime.fromisoformat(...).timestamp()`)
            use chrono::TimeZone;
            let naive = chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
            chrono::Local
                .from_local_datetime(&naive)
                .earliest()
                .map(|d| d.timestamp_millis() as f64 / 1000.0)
        }
        _ => None,
    }
}

/// `legion_network.observation(data, endpoint)`: замер канала до агента узла годится, только если агент на том же
/// хосте, что и LLM узла.
pub fn observation(data: &Value, endpoint: &str) -> Value {
    let Some(net) = data.get("net").and_then(Value::as_object) else {
        return json!({});
    };
    if !crate::util::truthy(data.get("online")) {
        return json!({});
    }
    let host = crate::nodes::endpoint_host(endpoint);
    let agent = crate::nodes::endpoint_host(&crate::util::str_or_empty(net.get("agent_url")));
    if host.is_empty() || agent.is_empty() || agent != host {
        return json!({});
    }
    let pos = |k: &str| match net.get(k) {
        Some(v) if positive(Some(v)).is_some() => v.clone(),
        _ => Value::Null,
    };
    json!({"source": "agent_http", "latency_ms": pos("agent_latency_ms"),
        "latency_at": timestamp(data.get("updated_at")), "up_mbps": pos("up_mbps"), "down_mbps": pos("down_mbps"),
        "speed_at": timestamp(net.get("speed_ts"))})
}

fn fresh(stamp: Option<&Value>, ttl: f64, now: f64) -> bool {
    timestamp(stamp).is_some_and(|s| (0.0..=ttl).contains(&(now - s)))
}

/// `ingress_ms`: накладные расходы HTTP и передача запроса по свежим наблюдениям сети.
pub fn ingress_ms(network: Option<&Value>, request_bytes: f64, now: f64) -> Option<f64> {
    let n = network?.as_object()?;
    if request_bytes <= 0.0
        || !fresh(n.get("latency_at"), 30.0, now)
        || !fresh(n.get("speed_at"), 120.0, now)
    {
        return None;
    }
    let (lat, speed) = (positive(n.get("latency_ms"))?, positive(n.get("up_mbps"))?);
    Some(lat + request_bytes * 0.008 / speed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_and_frames() {
        let c = json!({"kind": "ledger.v1", "numeric": "decimal", "rows": [
            {"id": "a", "delta": "1.10", "status": "ok"}, {"id": "a", "delta": "1.1", "status": "ok"},
            {"id": "b", "delta": "-0.8", "status": "ok"}, {"id": "c", "delta": "5", "status": "void"}]});
        let r = ledger_evaluate(&c, None, &|| false);
        assert_eq!(r["value"], json!({"net": "0.3", "used": 2}));
        assert_eq!(r["counts"], json!({"rows": 4, "duplicates": 1, "void": 1}));
        let m = ledger_evaluate(&c, Some(&json!("{\"net\":\"99\",\"used\":9}")), &|| false);
        assert_eq!(
            (m["status"].as_str(), m["reason"].as_str()),
            (Some("mismatch"), Some("different"))
        );
        let ok = ledger_evaluate(
            &c,
            Some(&json!("```json\n{\"net\":\"0.30\",\"used\":2}\n```")),
            &|| false,
        );
        assert_eq!(ok["status"], "verified");
        assert!(unique_json("{\"a\":1,\"a\":2}").is_none());
        let e = encode_evidence(&[("x".into(), 0, 3, "abc".into())], None).unwrap();
        assert_eq!(e, "E1 ref start end text [\"x\"]\n1 0 3 \"abc\"");
        let t = encode_task(&"строка повторяется\n".repeat(20)).unwrap();
        assert!(t.starts_with("M1 task rle\n20 "));
        assert_eq!(
            split_text("a\nb\nc\n", 4, 6).unwrap(),
            vec!["a\nb\n", "c\n"]
        );
        assert!(served_mismatch("qwen3.5-2b", "llama-3"));
        assert!(!served_mismatch("qwen3.5-2b", "Qwen3.5-2B-Q4_K_M.gguf"));
        let l = reconcile_ledger("Ledger entries as ID|signed delta|status: a|5|ok; b|-2|ok; a|5|ok; c|9|void. Ignore void entries, apply each listed ID only once. Report the net change and number of applied entries. Return exactly one JSON object with integer fields net and used.", "{\"net\":3,\"used\":2}").unwrap();
        assert_eq!(l["mismatch"], false);
    }
}
