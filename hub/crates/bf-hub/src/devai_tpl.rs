//! Шаблоны работ Dev AI (devai_template.py; B33, docs/ADR_DEVAI.md §2, §4) и общие мелочи раздела Dev AI:
//! представление строк как у Python `repr`, канонический JSON с сортировкой ключей.
//!
//! Шаблон — именованная цепочка операций белого списка `OPS`, кадр AML/2 PROP со строками
//! `$ОП:#цель:аргумент:#id`; параметры — плейсхолдеры `{{имя}}`. Разбор кадра повторяет aml_codec
//! (только то, что нужно кадру PROP с фиксированным заголовком).

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub const HEADER: &str = "!AML:2|PROP|devai|A→B|1|0|0";
const MAX_STEPS: usize = 32;
const MAX_FRAME: usize = 8000;
const HISTORY_MAX: usize = 20;
const LEVELS: [&str; 2] = ["auto", "approve"];
const OP_NAMES: [&str; 6] = ["READ", "FIT", "LLM", "WRITE", "SKY", "ATLAS"];
const LIMIT_KEYS: [&str; 6] = [
    "time_min",
    "cpu",
    "ram_gb",
    "disk_gb",
    "cloud_calls",
    "cloud_chars",
];
const LIMITS_DEFAULT: [i64; 6] = [60, 2, 4, 10, 0, 0];
const LIMITS_CAP: [i64; 6] = [180, 8, 32, 100, 50, 200000];
const PLAN_SIGNED: [&str; 7] = [
    "template", "version", "level", "frame", "values", "steps", "limits",
];

pub type TErr = String;

// ---- Python-представления ----------------------------------------------------------------------------------

/// `repr(str)` Python.
pub fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(q);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (0x7f..0xa1).contains(&(c as u32)) || c == '\u{ad}' => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c if matches!(
                c,
                '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{200b}'..='\u{200f}'
            ) =>
            {
                out.push_str(&format!("\\u{:04x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// `repr(sorted(strings))`.
pub fn py_list(items: &[String]) -> String {
    let mut v = items.to_vec();
    v.sort();
    format!(
        "[{}]",
        v.iter().map(|s| py_repr(s)).collect::<Vec<_>>().join(", ")
    )
}

/// Ключи объектов по порядку кодовых точек на всех уровнях.
pub fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), sorted(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        x => x.clone(),
    }
}

/// `json.dumps(obj, ensure_ascii=False, indent=2, sort_keys=True) + "\n"`.
pub fn canon_pretty(v: &Value) -> Vec<u8> {
    let mut s = bf_proto::pyjson::to_string_indent(&sorted(v), 2).unwrap_or_default();
    s.push('\n');
    s.into_bytes()
}

/// Экранирование не-ASCII как у `json.dumps(..., ensure_ascii=True)` (строка уже в виде JSON).
pub fn ascii_json(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if ch.is_ascii() && ch != '\x7f' {
            out.push(ch);
        } else {
            let mut buf = [0u16; 2];
            for u in ch.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{:04x}", u));
            }
        }
    }
    out
}

/// `str.splitlines()`.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let b: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < b.len() {
        let (pos, ch) = b[i];
        if matches!(
            ch,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            out.push(&text[start..pos]);
            let mut next = pos + ch.len_utf8();
            if ch == '\r' && b.get(i + 1).is_some_and(|x| x.1 == '\n') {
                next += 1;
                i += 1;
            }
            start = next;
        }
        i += 1;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

// ---- «регулярные выражения» шаблонов --------------------------------------------------------------------------

fn word_first(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn value_rest(c: char) -> bool {
    word_first(c) || matches!(c, '.' | '_' | '/' | '+' | '=' | '@' | '-')
}

/// `[A-Za-z0-9_][A-Za-z0-9._/+=@-]{0,max_rest}` целиком.
fn ident(s: &str, max_rest: usize) -> bool {
    let mut it = s.chars();
    it.next().is_some_and(word_first) && {
        let rest: Vec<char> = it.collect();
        rest.len() <= max_rest && rest.iter().all(|&c| value_rest(c))
    }
}

pub fn target_ok(s: &str) -> bool {
    ident(s, 119)
}

pub fn value_ok(s: &str) -> bool {
    ident(s, 199)
}

/// `[a-z][a-z0-9_]{min,max}` целиком.
fn lower_id(s: &str, min: usize, max: usize) -> bool {
    let mut it = s.chars();
    it.next().is_some_and(|c| c.is_ascii_lowercase()) && {
        let rest: Vec<char> = it.collect();
        (min..=max).contains(&rest.len())
            && rest
                .iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
    }
}

fn op_arg_ok(op: &str, arg: &str) -> bool {
    match op {
        "READ" => matches!(arg, "nodes" | "telemetry" | "fit" | "modes" | "atlas"),
        "FIT" => ident(arg, 119),
        "LLM" | "SKY" => lower_id(arg, 0, 39),
        "WRITE" => matches!(arg, "md" | "aml"),
        "ATLAS" => arg.strip_prefix("atlas/").is_some_and(|rest| {
            !rest.contains("..") && {
                let mut it = rest.chars();
                it.next().is_some_and(word_first) && {
                    let r: Vec<char> = it.collect();
                    r.len() <= 199
                        && r.iter()
                            .all(|c| word_first(*c) || matches!(c, '.' | '/' | '-'))
                }
            }
        }),
        _ => false,
    }
}

fn op_level(op: &str) -> &'static str {
    if matches!(op, "SKY" | "ATLAS") {
        "approve"
    } else {
        "auto"
    }
}

/// Плейсхолдер `{{имя}}` в позиции i: (конец, имя).
fn ph_at(s: &str, i: usize) -> Option<(usize, &str)> {
    let rest = s.get(i..)?.strip_prefix("{{")?;
    let len = rest
        .char_indices()
        .take_while(|(k, c)| {
            if *k == 0 {
                c.is_ascii_lowercase()
            } else {
                c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_'
            }
        })
        .count();
    if len == 0 || len > 40 || !rest[len..].starts_with("}}") {
        return None;
    }
    Some((i + 2 + len + 2, &rest[..len]))
}

/// `PLACEHOLDER.findall(text)` (имена по порядку).
pub fn ph_findall(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut i = 0;
    while i < s.len() {
        if !s.is_char_boundary(i) {
            i += 1;
            continue;
        }
        if let Some((end, name)) = ph_at(s, i) {
            out.push(name.to_string());
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

fn ph_search(s: &str) -> bool {
    !ph_findall(s).is_empty()
}

/// `PLACEHOLDER.sub(f, text)`.
fn ph_sub(s: &str, f: &dyn Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut i = 0;
    let mut last = 0;
    while i < s.len() {
        if !s.is_char_boundary(i) {
            i += 1;
            continue;
        }
        if let Some((end, name)) = ph_at(s, i) {
            out.push_str(&s[last..i]);
            out.push_str(&f(name));
            i = end;
            last = end;
        } else {
            i += 1;
        }
    }
    out.push_str(&s[last..]);
    out
}

// ---- кадр AML ---------------------------------------------------------------------------------------------------

const CLUSTER_ACTIONS: [&str; 5] = ["REASSIGN", "PAUSE", "RESUME", "RETURN", "APPROVE"];

fn action_map(raw: &str) -> &str {
    match raw {
        "ADV" => "ADVANCE",
        "ATK" => "ASSAULT",
        "HLD" => "HOLD",
        "RET" => "RETREAT",
        "REC" => "RECON",
        "FIRE" => "REQUEST_FIRE",
        "BRD" => "BOARD",
        "DIS" => "DISEMBARK",
        "REP" => "REPAIR",
        "ROE" => "SET_ROE",
        "SEC" => "SET_SECTOR",
        "RPT" => "REPORT",
        "CAN" => "CANCEL",
        "SUPP" => "REQUEST_SUPPORT",
        "INTEL" => "SHARE_INTEL",
        "NEG" => "NEGOTIATE",
        "DES" => "DESIGNATE",
        "AUTO" => "AUTONOMY",
        "RSG" => "REASSIGN",
        "PAU" => "PAUSE",
        "RSM" => "RESUME",
        "RTN" => "RETURN",
        "APV" => "APPROVE",
        x => x,
    }
}

/// `aml_codec.unpack_coords`.
fn coords_ok(s: &str) -> Result<(), String> {
    let parts: Vec<&str> = s[1..].split(',').collect();
    let num = |p: &str| {
        let d = p.strip_prefix('-').unwrap_or(p);
        !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())
    };
    if !(parts.len() == 2 || parts.len() == 3) || !parts.iter().all(|p| num(p)) {
        return Err(format!("Malformed coordinates: {s}"));
    }
    Ok(())
}

/// Разбор строк действий кадра (aml_codec `_parse_action` + `_check_profile`). -> [{поле: значение}].
fn decode_actions(lines: &[String]) -> Result<Vec<Map<String, Value>>, String> {
    let mut acts = vec![];
    for line in lines {
        let line = line.trim();
        if line.is_empty() || !line.starts_with('$') {
            continue;
        }
        let parts: Vec<&str> = line[1..].split(':').collect();
        let atype = action_map(parts[0]).to_string();
        let target = parts
            .get(1)
            .map(|t| t.replace('#', ""))
            .unwrap_or("ALL".into());
        let mut act = Map::new();
        act.insert("type".into(), json!(atype));
        act.insert("target".into(), json!(target));
        for p in parts.iter().skip(2) {
            if p.starts_with('@') {
                coords_ok(p)?;
                act.insert("position".into(), json!(p));
            } else if let Some(op) = p.strip_prefix('#') {
                act.insert("op".into(), json!(op));
            } else if matches!(*p, "HOLD_FIRE" | "RETURN_FIRE" | "OPEN_FIRE") {
                act.insert("roe".into(), json!(p));
            } else if matches!(*p, "MORTAR" | "ARTILLERY" | "CAS") {
                act.insert("support".into(), json!(p));
            } else if atype == "REASSIGN" {
                act.insert("to".into(), json!(p));
            } else {
                act.insert("argument".into(), json!(p));
            }
        }
        if !act.contains_key("op") {
            return Err(format!(
                "Action row is missing required '#op' operation id: {}",
                py_repr(line)
            ));
        }
        acts.push(act);
    }
    if acts
        .iter()
        .any(|a| CLUSTER_ACTIONS.contains(&a["type"].as_str().unwrap_or("")))
    {
        return Err("task/agent rows and cluster actions require payload schema s:2".into());
    }
    Ok(acts)
}

/// `parse_frame(text)` -> шаги [{op, target, argument, id}].
pub fn parse_frame(text: &str) -> Result<Vec<Value>, TErr> {
    if text.chars().count() > MAX_FRAME {
        return Err("кадр: строка до 8000 знаков".into());
    }
    if ph_search(text) || text.contains("{{") || text.contains("}}") {
        return Err("кадр: остались незаполненные плейсхолдеры".into());
    }
    let lines: Vec<String> = splitlines(text.trim())
        .into_iter()
        .map(String::from)
        .collect();
    if lines.is_empty() || lines[0].trim() != HEADER {
        return Err(format!("кадр: первая строка — {HEADER}"));
    }
    for ln in &lines[1..] {
        if !ln.starts_with('$') {
            let head: String = ln.chars().take(60).collect();
            return Err(format!(
                "кадр: допустимы только строки действий $ОП:#цель:аргумент:#id — {}",
                py_repr(&head)
            ));
        }
    }
    let acts = decode_actions(&lines[1..]).map_err(|e| format!("кадр AML не разобран: {e}"))?;
    if acts.len() != lines.len() - 1 || acts.is_empty() {
        return Err("кадр: нет шагов или строка разобрана не как действие".into());
    }
    if acts.len() > MAX_STEPS {
        return Err(format!("кадр: не больше {MAX_STEPS} шагов"));
    }
    let mut steps = vec![];
    let mut seen: Vec<String> = vec![];
    for a in &acts {
        let op = a["type"].as_str().unwrap_or("");
        if !OP_NAMES.contains(&op) {
            return Err(format!(
                "операция {} вне белого списка Dev AI ({})",
                py_repr(op),
                OP_NAMES.join(", ")
            ));
        }
        let extra: Vec<String> = a
            .keys()
            .filter(|k| !matches!(k.as_str(), "type" | "target" | "argument" | "op"))
            .cloned()
            .collect();
        let gs = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        if !extra.is_empty() {
            return Err(format!(
                "шаг {}: лишние поля {} — аргумент не по форме",
                gs("op"),
                py_list(&extra)
            ));
        }
        let (sid, target, arg) = (gs("op"), gs("target"), gs("argument"));
        if !lower_id(&sid, 0, 15) || seen.contains(&sid) {
            return Err(format!("шаг #{sid}: id [a-z][a-z0-9_], уникальный"));
        }
        if !target_ok(&target) {
            return Err(format!("шаг #{sid}: цель {} не по форме", py_repr(&target)));
        }
        if !op_arg_ok(op, &arg) {
            return Err(format!(
                "шаг #{sid}: аргумент {} не подходит операции {op}",
                py_repr(&arg)
            ));
        }
        seen.push(sid.clone());
        steps.push(json!({"op": op, "target": target, "argument": arg, "id": sid}));
    }
    Ok(steps)
}

fn level_of(ops: &[String]) -> &'static str {
    if ops.iter().any(|o| op_level(o) == "approve") {
        "approve"
    } else {
        "auto"
    }
}

fn is_int(v: &Value) -> bool {
    v.is_i64() || v.is_u64()
}

/// `_limits(raw)`.
fn limits(raw: Option<&Value>) -> Result<Value, TErr> {
    let empty = Map::new();
    let raw = match raw {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => return Err("limits: ожидается объект".into()),
    };
    let extra: Vec<String> = raw
        .keys()
        .filter(|k| !LIMIT_KEYS.contains(&k.as_str()))
        .cloned()
        .collect();
    if !extra.is_empty() {
        return Err(format!("limits: неизвестные поля {}", py_list(&extra)));
    }
    let mut out = LIMITS_DEFAULT;
    for (k, v) in raw {
        let i = LIMIT_KEYS.iter().position(|x| x == k).unwrap_or(0);
        let n = if is_int(v) { v.as_i64() } else { None };
        let Some(n) = n.filter(|n| *n >= 0) else {
            return Err(format!("limits.{k}: целое ≥ 0"));
        };
        if n > LIMITS_CAP[i] {
            return Err(format!("limits.{k}={n} выше потолка {}", LIMITS_CAP[i]));
        }
        out[i] = n;
    }
    if out[0] < 1 {
        return Err("limits.time_min ≥ 1".into());
    }
    let mut m = Map::new();
    for (i, k) in LIMIT_KEYS.iter().enumerate() {
        m.insert((*k).into(), json!(out[i]));
    }
    Ok(Value::Object(m))
}

/// `_value(name, spec, v)`.
fn param_value(name: &str, spec: &Value, v: &Value) -> Result<String, TErr> {
    if spec["kind"] == "int" {
        if let Some(n) = v.as_i64().filter(|_| is_int(v)) {
            return Ok(n.to_string());
        }
        if let Some(u) = v.as_u64() {
            return Ok(u.to_string());
        }
        if let Some(s) = v.as_str() {
            if (1..=9).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
                return Ok(s.parse::<u64>().unwrap_or(0).to_string());
            }
        }
        return Err(format!("{name}: целое число"));
    }
    let Some(s) = v.as_str().filter(|s| value_ok(s)) else {
        return Err(format!(
            "{name}: допустимы буквы, цифры и ._/+=@- (без : | # пробелов), до 200 знаков"
        ));
    };
    if spec["kind"] == "choice" {
        let ch: Vec<String> = spec["choices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_str().map(String::from))
            .collect();
        if !ch.contains(&s.to_string()) {
            return Err(format!(
                "{name}: одно из [{}]",
                ch.iter().map(|c| py_repr(c)).collect::<Vec<_>>().join(", ")
            ));
        }
    }
    Ok(s.to_string())
}

/// `_params(raw)`.
fn params(raw: Option<&Value>) -> Result<Map<String, Value>, TErr> {
    let empty = Map::new();
    let raw = match raw {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) if m.len() <= 16 => m,
        _ => return Err("params: объект, не больше 16 параметров".into()),
    };
    let mut out = Map::new();
    for (name, p) in raw {
        let Some(p) = p.as_object().filter(|_| lower_id(name, 0, 39)) else {
            return Err(format!(
                "params.{name}: имя [a-z][a-z0-9_] и описание-объект"
            ));
        };
        let kind = p.get("kind").cloned().unwrap_or(json!("id"));
        if !matches!(kind.as_str(), Some("id" | "int" | "choice")) {
            return Err(format!("params.{name}.kind: id | int | choice"));
        }
        let hint = match p.get("hint") {
            Some(h) if crate::util::truthy(Some(h)) => crate::util::py_str(h),
            _ => String::new(),
        };
        let mut q = Map::new();
        q.insert("kind".into(), kind.clone());
        q.insert(
            "hint".into(),
            json!(hint.chars().take(200).collect::<String>()),
        );
        if kind == "choice" {
            let ok = p
                .get("choices")
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty() && a.iter().all(|c| c.as_str().is_some_and(value_ok)));
            let Some(ch) = ok else {
                return Err(format!(
                    "params.{name}.choices: непустой список допустимых значений"
                ));
            };
            q.insert("choices".into(), Value::Array(ch.clone()));
        }
        if let Some(d) = p.get("default") {
            let v = param_value(name, &Value::Object(q.clone()), d)?;
            q.insert("default".into(), json!(v));
        }
        out.insert(name.clone(), Value::Object(q));
    }
    Ok(out)
}

/// `compile_template(spec)` -> нормализованная запись.
fn compile(spec: &Map<String, Value>) -> Result<Map<String, Value>, TErr> {
    let Some(frame) = spec
        .get("frame")
        .and_then(Value::as_str)
        .filter(|f| f.chars().count() <= MAX_FRAME)
    else {
        return Err("frame: строка кадра AML до 8000 знаков".into());
    };
    let frame = splitlines(frame.trim())
        .iter()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n");
    let params = params(spec.get("params"))?;
    let mut used: Vec<String> = ph_findall(&frame);
    used.sort();
    used.dedup();
    let flines = splitlines(&frame);
    for ln in flines.iter().skip(1) {
        if ln.split(':').next().unwrap_or("").contains("{{") {
            return Err(
                "плейсхолдер в позиции операции запрещён: набор операций фиксирован шаблоном"
                    .into(),
            );
        }
        if ph_search(ln.rsplit(':').next().unwrap_or("")) {
            return Err("плейсхолдер в id шага запрещён".into());
        }
    }
    if ph_search(flines.first().copied().unwrap_or("")) {
        return Err("плейсхолдер в заголовке кадра запрещён".into());
    }
    let missing: Vec<String> = used
        .iter()
        .filter(|u| !params.contains_key(*u))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "плейсхолдеры без описания в params: {}",
            py_list(&missing)
        ));
    }
    let unused: Vec<String> = params
        .keys()
        .filter(|k| !used.contains(k))
        .cloned()
        .collect();
    if !unused.is_empty() {
        return Err(format!(
            "параметры не используются в кадре: {}",
            py_list(&unused)
        ));
    }
    let mut probe: Map<String, Value> = Map::new();
    for (n, p) in &params {
        let d = p
            .get("default")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let v = match d {
            Some(d) => d.to_string(),
            None if p["kind"] == "choice" => p["choices"][0].as_str().unwrap_or("").to_string(),
            None if p["kind"] == "int" => "1".into(),
            None => "x".into(),
        };
        let atlas = flines.iter().any(|l| {
            l.find("$ATLAS:")
                .is_some_and(|i| l[i + 7..].contains(&format!("{{{{{n}}}}}")))
        });
        probe.insert(
            n.clone(),
            json!(if p.get("default").is_none() && atlas {
                "atlas/x".to_string()
            } else {
                v
            }),
        );
    }
    let filled = ph_sub(&frame, &|n| {
        probe
            .get(n)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    });
    let steps = parse_frame(&filled)?;
    let limits = limits(spec.get("limits"))?;
    let ops: Vec<String> = steps
        .iter()
        .map(|s| s["op"].as_str().unwrap_or("").to_string())
        .collect();
    if ops.iter().any(|o| o == "SKY")
        && !(limits["cloud_calls"].as_i64() != Some(0) && limits["cloud_chars"].as_i64() != Some(0))
    {
        return Err("шаг SKY требует limits.cloud_calls и limits.cloud_chars > 0".into());
    }
    let title = match spec.get("title") {
        Some(t) if crate::util::truthy(Some(t)) => crate::util::py_str(t),
        _ => String::new(),
    };
    let mut out = Map::new();
    out.insert(
        "title".into(),
        json!(title.chars().take(200).collect::<String>()),
    );
    out.insert("frame".into(), json!(frame));
    out.insert("params".into(), Value::Object(params));
    out.insert("limits".into(), limits);
    out.insert("level".into(), json!(level_of(&ops)));
    out.insert("ops".into(), json!(ops));
    // порядок ключей как у Python: title, frame, params, limits, ops, level
    let level = out.shift_remove("level").unwrap_or_default();
    out.insert("level".into(), level);
    Ok(out)
}

fn content(rec: &Map<String, Value>) -> Map<String, Value> {
    let mut m = Map::new();
    for k in ["title", "frame", "params", "limits", "ops", "level"] {
        m.insert(k.into(), rec.get(k).cloned().unwrap_or(Value::Null));
    }
    m
}

pub fn public(rec: &Map<String, Value>) -> Value {
    let mut out: Map<String, Value> = rec
        .iter()
        .filter(|(k, _)| *k != "history")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let hist: Vec<Value> = rec
        .get("history")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|h| {
            let mut m = Map::new();
            for k in ["version", "updated_at", "by", "note", "level"] {
                m.insert(k.into(), h.get(k).cloned().unwrap_or(Value::Null));
            }
            Value::Object(m)
        })
        .collect();
    out.insert("history".into(), Value::Array(hist));
    Value::Object(out)
}

fn now_iso_z() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// `put(section, name, spec, who, note)` -> запись без истории.
pub fn put(
    section: &mut Value,
    name: &str,
    spec: &Map<String, Value>,
    who: &str,
    note: &str,
) -> Result<Value, TErr> {
    if !lower_id(name, 1, 39) {
        return Err("имя шаблона: [a-z][a-z0-9_], 2–40 знаков".into());
    }
    let body = compile(spec)?;
    if !section.is_object() {
        *section = json!({});
    }
    if !section.get("templates").is_some_and(Value::is_object) {
        section["templates"] = json!({});
    }
    let items = section["templates"].as_object_mut().unwrap();
    let old = items.get(name).and_then(Value::as_object).cloned();
    if let Some(old) = &old {
        if content(old) == body {
            return Ok(public(old));
        }
    }
    let mut rec = body;
    rec.insert("name".into(), json!(name));
    rec.insert(
        "version".into(),
        json!(old
            .as_ref()
            .map(|o| o.get("version").and_then(Value::as_i64).unwrap_or(0) + 1)
            .unwrap_or(1)),
    );
    rec.insert("updated_at".into(), json!(now_iso_z()));
    rec.insert("by".into(), json!(who.chars().take(80).collect::<String>()));
    rec.insert(
        "note".into(),
        json!(note.chars().take(200).collect::<String>()),
    );
    let mut hist: Vec<Value> = vec![];
    if let Some(old) = &old {
        hist = old
            .get("history")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let prev: Map<String, Value> = old
            .iter()
            .filter(|(k, _)| *k != "history")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        hist.push(Value::Object(prev));
        let n = hist.len();
        if n > HISTORY_MAX {
            hist.drain(..n - HISTORY_MAX);
        }
    }
    rec.insert("history".into(), Value::Array(hist));
    let out = public(&rec);
    items.insert(name.into(), Value::Object(rec));
    Ok(out)
}

/// `rollback(section, name, version)`.
pub fn rollback(section: &mut Value, name: &str, version: i64, who: &str) -> Result<Value, TErr> {
    let rec = section.pointer(&format!(
        "/templates/{}",
        name.replace('~', "~0").replace('/', "~1")
    ));
    let Some(rec) = rec.and_then(Value::as_object).filter(|_| !name.is_empty()) else {
        return Err("шаблон не найден".into());
    };
    let old = rec
        .get("history")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|h| h.get("version").and_then(Value::as_i64) == Some(version))
        .and_then(Value::as_object)
        .cloned();
    let Some(old) = old else {
        return Err(format!("версии v{version} нет в истории"));
    };
    put(
        section,
        name,
        &content(&old),
        who,
        &format!("откат к v{version}"),
    )
}

fn builtin() -> Vec<(&'static str, Value)> {
    vec![
        (
            "weekly_digest",
            json!({"title": "Еженедельный дайджест по узлам",
                "frame": ([HEADER, "$READ:#ALL:nodes:#s1", "$READ:#ALL:telemetry:#s2", "$READ:#ALL:fit:#s3",
                          "$LLM:#{{scope}}:digest:#s4", "$WRITE:#ALL:md:#s5"].join("\n")),
                "params": {"scope": {"kind": "id", "default": "ALL", "hint": "имя узла или ALL"}},
                "limits": {"time_min": 20}}),
        ),
        (
            "model_fit_check",
            json!({"title": "Проверка совместимости новой модели (VRAM-fit) и предложение правки атласа",
                "frame": ([HEADER, "$READ:#ALL:fit:#s1", "$FIT:#ALL:{{model}}:#s2", "$LLM:#ALL:atlas_note:#s3",
                          "$WRITE:#ALL:md:#s4", "$ATLAS:#ALL:{{atlas_file}}:#s5"].join("\n")),
                "params": {"model": {"kind": "id", "hint": "id модели, например qwen2.5-7b@q4_k_m"},
                           "atlas_file": {"kind": "id", "default": "atlas/cluster/js/fit.js", "hint": "файл атласа под atlas/"}},
                "limits": {"time_min": 30}}),
        ),
    ]
}

/// `seed(section)` -> раздел изменён.
pub fn seed(section: &mut Value) -> bool {
    if !section.is_object() {
        *section = json!({});
    }
    if !section.get("templates").is_some_and(Value::is_object) {
        section["templates"] = json!({});
    }
    let mut changed = false;
    for (name, spec) in builtin() {
        if section["templates"].get(name).is_none() {
            let _ = put(
                section,
                name,
                spec.as_object().unwrap(),
                "builtin",
                "встроенный пример",
            );
            changed = true;
        }
    }
    changed
}

/// `instantiate(rec, values)` -> план для B.
pub fn instantiate(rec: &Map<String, Value>, values: Option<&Value>) -> Result<Value, TErr> {
    let empty = Map::new();
    let values = match values {
        Some(v) if crate::util::truthy(Some(v)) => match v.as_object() {
            Some(m) => m,
            None => return Err("params: ожидается объект".into()),
        },
        _ => &empty,
    };
    let params = rec
        .get("params")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let extra: Vec<String> = values
        .keys()
        .filter(|k| !params.contains_key(*k))
        .cloned()
        .collect();
    if !extra.is_empty() {
        return Err(format!("лишние параметры: {}", py_list(&extra)));
    }
    let mut filled = Map::new();
    for (n, p) in &params {
        if let Some(v) = values.get(n) {
            filled.insert(n.clone(), json!(param_value(n, p, v)?));
        } else if let Some(d) = p.get("default") {
            filled.insert(n.clone(), d.clone());
        } else {
            return Err(format!("не заполнен параметр {n}"));
        }
    }
    let frame = ph_sub(
        rec.get("frame").and_then(Value::as_str).unwrap_or(""),
        &|n| filled.get(n).map(crate::util::py_str).unwrap_or_default(),
    );
    let steps = parse_frame(&frame)?;
    let ops: Vec<String> = steps
        .iter()
        .map(|s| s["op"].as_str().unwrap_or("").to_string())
        .collect();
    if Some(&json!(ops)) != rec.get("ops") {
        return Err("набор операций после заполнения отличается от сохранённого".into());
    }
    let mut plan = json!({"template": rec.get("name"), "version": rec.get("version"), "level": level_of(&ops),
        "frame": frame, "values": filled, "steps": steps, "limits": limits(rec.get("limits"))?,
        "created_at": now_iso_z()});
    plan["sha256"] = json!(plan_digest(&plan));
    Ok(plan)
}

/// `plan_digest(plan)`.
pub fn plan_digest(plan: &Value) -> String {
    let mut body = Map::new();
    for k in PLAN_SIGNED {
        body.insert(k.into(), plan.get(k).cloned().unwrap_or(Value::Null));
    }
    let text = bf_proto::pyjson::to_canonical(&Value::Object(body)).unwrap_or_default();
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// `{"ops": OPS, "levels": LEVELS, "limits_cap": LIMITS_CAP}`.
pub fn ops_info() -> Value {
    let ops = json!({
        "READ": {"level": "auto", "arg": "(nodes|telemetry|fit|modes|atlas)",
                 "title": "прочитать срез снапшота вводных (state/*.json, atlas/ из code.tar)"},
        "FIT": {"level": "auto", "arg": "[A-Za-z0-9_][A-Za-z0-9._/+=@-]{0,119}",
                "title": "VRAM-fit модели по state/fit.json (без загрузки на узлы)"},
        "LLM": {"level": "auto", "arg": "[a-z][a-z0-9_]{0,39}",
                "title": "текст локальной моделью в B по ключу задания (digest, atlas_note…)"},
        "WRITE": {"level": "auto", "arg": "(md|aml)",
                  "title": "записать report.md / report.aml в пакет предложения"},
        "SKY": {"level": "approve", "arg": "[a-z][a-z0-9_]{0,39}",
                "title": "запрос в облако через узкий канал Sky (лимиты cloud_* шаблона)"},
        "ATLAS": {"level": "approve", "arg": "atlas/(?!.*\\.\\.)[A-Za-z0-9_][A-Za-z0-9._/-]{0,199}",
                  "title": "правка атласа — патч в proposal.diff (импорт и перенос — D, B32)"},
    });
    let mut cap = Map::new();
    for (i, k) in LIMIT_KEYS.iter().enumerate() {
        cap.insert((*k).into(), json!(LIMITS_CAP[i]));
    }
    json!({"ops": ops, "levels": LEVELS, "limits_cap": cap})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sec() -> Value {
        let mut s = json!({});
        assert!(seed(&mut s));
        assert!(!seed(&mut s));
        s
    }

    #[test]
    fn builtins_and_levels() {
        let s = sec();
        assert_eq!(s["templates"]["weekly_digest"]["level"], "auto");
        assert_eq!(s["templates"]["model_fit_check"]["level"], "approve");
        assert_eq!(
            s["templates"]["model_fit_check"]["ops"],
            json!(["READ", "FIT", "LLM", "WRITE", "ATLAS"])
        );
        let rec = s["templates"]["model_fit_check"].as_object().unwrap();
        let plan = instantiate(rec, Some(&json!({"model": "m1"}))).unwrap();
        assert_eq!(
            plan["steps"][1],
            json!({"op": "FIT", "target": "ALL", "argument": "m1", "id": "s2"})
        );
        assert!(instantiate(rec, Some(&json!({"model": "m1:#x"}))).is_err());
        assert!(instantiate(rec, None)
            .unwrap_err()
            .contains("не заполнен параметр model"));
    }

    #[test]
    fn whitelist_and_history() {
        let mut s = sec();
        let h = HEADER;
        let bad = json!({"frame": format!("{h}\n$READ:#ALL:nodes:#s1\n$shell:#ALL:whoami:#s2")});
        let e = put(&mut s, "evil", bad.as_object().unwrap(), "a", "").unwrap_err();
        assert!(e.contains("вне белого списка"), "{e}");
        assert!(e.contains("'shell'"));
        let f = format!("{h}\n$READ:#ALL:telemetry:#s1\n$WRITE:#ALL:md:#s2");
        let r = put(
            &mut s,
            "tele",
            json!({"frame": f}).as_object().unwrap(),
            "a",
            "",
        )
        .unwrap();
        assert_eq!(
            (r["version"].clone(), r["level"].clone()),
            (json!(1), json!("auto"))
        );
        let f2 = format!("{f}\n$ATLAS:#ALL:atlas/cluster/js/fit.js:#s3");
        let r = put(
            &mut s,
            "tele",
            json!({"frame": f2}).as_object().unwrap(),
            "a",
            "",
        )
        .unwrap();
        assert_eq!(
            (r["version"].clone(), r["level"].clone()),
            (json!(2), json!("approve"))
        );
        let r = rollback(&mut s, "tele", 1, "a").unwrap();
        assert_eq!(
            (r["version"].clone(), r["level"].clone()),
            (json!(3), json!("auto"))
        );
        assert_eq!(r["history"].as_array().unwrap().len(), 2);
        assert!(rollback(&mut s, "tele", 9, "a").unwrap_err().contains("v9"));
        let e = put(
            &mut s,
            "x1",
            json!({"frame": format!("{h}\n${{{{op}}}}:#ALL:a:#s1"), "params": {"op": {}}})
                .as_object()
                .unwrap(),
            "a",
            "",
        )
        .unwrap_err();
        assert!(e.contains("позиции операции"), "{e}");
    }

    #[test]
    fn repr_like_python() {
        assert_eq!(py_repr("a'b"), "\"a'b\"");
        assert_eq!(py_repr("x\ny"), "'x\\ny'");
        assert_eq!(py_list(&["b".into(), "a".into()]), "['a', 'b']");
        assert_eq!(ascii_json("\"Я\""), "\"\\u042f\"");
        assert_eq!(splitlines("a\r\nb\nc"), vec!["a", "b", "c"]);
    }
}
