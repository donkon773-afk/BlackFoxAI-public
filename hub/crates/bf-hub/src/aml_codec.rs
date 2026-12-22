//! Кодек кадров AML/2 (aml_codec.py `AMLCodec`): сборка `encode`, разбор `decode` и проверка, что кадр
//! переносит сообщение без потерь (`_preserved`). Сообщение — JSON-объект конверта NAM (v, id, session,
//! sender, recipient, seq, sent_ms, ttl_ms, kind, body). Тексты ошибок — как в Python.
//! `apply_delta` хабу не нужен и не перенесён.

use serde_json::{json, Map, Value};

type R<T> = Result<T, String>;

const ACTION_MAP: [(&str, &str); 23] = [
    ("ADV", "ADVANCE"),
    ("ATK", "ASSAULT"),
    ("HLD", "HOLD"),
    ("RET", "RETREAT"),
    ("REC", "RECON"),
    ("FIRE", "REQUEST_FIRE"),
    ("BRD", "BOARD"),
    ("DIS", "DISEMBARK"),
    ("REP", "REPAIR"),
    ("ROE", "SET_ROE"),
    ("SEC", "SET_SECTOR"),
    ("RPT", "REPORT"),
    ("CAN", "CANCEL"),
    ("SUPP", "REQUEST_SUPPORT"),
    ("INTEL", "SHARE_INTEL"),
    ("NEG", "NEGOTIATE"),
    ("DES", "DESIGNATE"),
    ("AUTO", "AUTONOMY"),
    ("RSG", "REASSIGN"),
    ("PAU", "PAUSE"),
    ("RSM", "RESUME"),
    ("RTN", "RETURN"),
    ("APV", "APPROVE"),
];
const KIND_MAP: [(&str, &str); 4] = [
    ("grp", "group"),
    ("unt", "unit"),
    ("veh", "vehicle"),
    ("cnt", "contact"),
];
const ROLE_MAP: [(&str, &str); 5] = [
    ("INF", "INFANTRY"),
    ("REC", "RECON"),
    ("MEC", "MECHANIZED"),
    ("ARM", "ARMORED"),
    ("UNK", "UNKNOWN"),
];
const CLUSTER_SCHEMA: i64 = 2;
const CLUSTER_KINDS: [&str; 2] = ["task", "agent"];
const CLUSTER_ACTIONS: [&str; 5] = ["REASSIGN", "PAUSE", "RESUME", "RETURN", "APPROVE"];
const TASK_STATUS_MAP: [(&str, &str); 6] = [
    ("BKL", "backlog"),
    ("INP", "in_progress"),
    ("REV", "review"),
    ("APR", "approval"),
    ("DON", "done"),
    ("CLS", "closed"),
];
const AGENT_STATE_MAP: [(&str, &str); 4] = [
    ("ACT", "active"),
    ("STL", "stale"),
    ("WAT", "watching"),
    ("OFF", "offline"),
];

fn fwd(map: &[(&'static str, &'static str)], k: &str) -> Option<&'static str> {
    map.iter().find(|(a, _)| *a == k).map(|(_, b)| *b)
}

fn rev(map: &[(&'static str, &'static str)], k: &str) -> Option<&'static str> {
    map.iter().find(|(_, b)| *b == k).map(|(a, _)| *a)
}

fn req(ok: bool, msg: impl Into<String>) -> R<()> {
    if ok {
        Ok(())
    } else {
        Err(msg.into())
    }
}

/// `str(x)` / f-строка Python для значения JSON.
fn fs(v: &Value) -> String {
    crate::util::py_str(v)
}

/// Python `repr(str)` (упрощённо: одинарные кавычки).
fn repr(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Python `str.splitlines()` (без концов строк).
pub fn py_splitlines(s: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let brk = matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if brk {
            out.push(&s[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' {
                if let Some(&(_, '\n')) = it.peek() {
                    it.next();
                    end += 1;
                }
            }
            start = end;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn strip(s: &str) -> &str {
    crate::security::py_strip(s)
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Python `int(str)`: ошибка — текст ValueError.
fn py_int(text: &str) -> R<i64> {
    let bad = || format!("invalid literal for int() with base 10: {}", repr(text));
    let t = strip(text);
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.chars().all(|c| c.is_ascii_digit() || c == '_')
    {
        return Err(bad());
    }
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    let v: i64 = clean.parse().map_err(|_| bad())?;
    Ok(if neg { -v } else { v })
}

fn int_of_value(v: &Value) -> R<i64> {
    match v {
        Value::String(s) => py_int(s),
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .ok_or_else(|| "invalid number".to_string()),
        Value::Bool(b) => Ok(*b as i64),
        _ => Err(format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            py_type(v)
        )),
    }
}

fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn is_num(v: &Value) -> bool {
    v.is_number()
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

fn get<'a>(m: &'a Value, k: &str) -> R<&'a Value> {
    m.get(k).ok_or_else(|| repr(k))
}

fn opt<'a>(m: &'a Value, k: &str) -> Option<&'a Value> {
    m.get(k)
}

fn list<'a>(m: &'a Value, k: &str) -> Vec<&'a Value> {
    match m.get(k) {
        Some(Value::Array(a)) => a.iter().collect(),
        _ => vec![],
    }
}

/// Python round() — к ближайшему чётному.
fn py_round(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 {
        2.0 * (x / 2.0).round()
    } else {
        r
    }
}

pub fn pack_metric(v: Option<&Value>) -> R<String> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok("-".into());
    };
    req(
        is_num(v) && num(v).is_finite() && (0.0..=1.0).contains(&num(v)),
        "Invalid metric",
    )?;
    let val = num(v);
    let percent = py_round(val * 100.0);
    req(
        (val - percent / 100.0).abs() <= 1e-12,
        "Metric precision loss; use NAM JSON",
    )?;
    Ok(format!("{}", percent as i64))
}

fn unpack_metric(s: &str) -> R<Value> {
    if s == "-" {
        return Ok(Value::Null);
    }
    let ok = is_ascii_digits(s) && s.parse::<u64>().is_ok_and(|v| v <= 100);
    req(ok, "Invalid metric")?;
    let v: i64 = s.parse().unwrap();
    Ok(json!(v as f64 / 100.0))
}

fn pack_coords(pos: &Value) -> R<String> {
    let arr = pos.as_array().filter(|a| a.len() == 3);
    req(arr.is_some(), "Expected three coordinates")?;
    let arr = arr.unwrap();
    req(
        arr.iter().all(|x| {
            is_num(x) && num(x).is_finite() && num(x) == num(x).trunc() && num(x).abs() <= 100000.0
        }),
        "Coordinate precision/range unsupported; use NAM JSON",
    )?;
    let c: Vec<i64> = arr.iter().map(|x| num(x) as i64).collect();
    Ok(if c[2] != 0 {
        format!("@{},{},{}", c[0], c[1], c[2])
    } else {
        format!("@{},{}", c[0], c[1])
    })
}

fn unpack_coords(s: &str) -> R<Value> {
    req(
        s.starts_with('@'),
        format!("Invalid coordinate format: {s}"),
    )?;
    let parts: Vec<&str> = s[1..].split(',').collect();
    let ok = matches!(parts.len(), 2 | 3)
        && parts
            .iter()
            .all(|p| is_ascii_digits(p.strip_prefix('-').unwrap_or(p)));
    req(ok, format!("Malformed coordinates: {s}"))?;
    let mut c = vec![];
    for p in parts {
        c.push(
            p.parse::<i64>()
                .map_err(|_| format!("Non-numeric coordinates: {s}"))?,
        );
    }
    if c.len() == 2 {
        c.push(0);
    }
    Ok(json!(c))
}

fn pack_metrics(hp: Option<&Value>, ammo: Option<&Value>, supp: Option<&Value>) -> R<String> {
    Ok(format!(
        "%H{}A{}S{}",
        pack_metric(hp)?,
        pack_metric(ammo)?,
        pack_metric(supp)?
    ))
}

/// `^%H(-|\d+)A(-|\d+)S(-|\d+)$`
fn unpack_metrics(s: &str) -> R<Map<String, Value>> {
    let bad = || "Invalid metrics".to_string();
    let rest = s.strip_prefix("%H").ok_or_else(bad)?;
    let take = |t: &str| -> Option<(String, usize)> {
        if let Some(stripped) = t.strip_prefix('-') {
            let _ = stripped;
            return Some(("-".into(), 1));
        }
        let n: String = t.chars().take_while(|c| c.is_numeric()).collect();
        if n.is_empty() {
            None
        } else {
            let l = n.len();
            Some((n, l))
        }
    };
    let (h, n1) = take(rest).ok_or_else(bad)?;
    let rest = rest[n1..].strip_prefix('A').ok_or_else(bad)?;
    let (a, n2) = take(rest).ok_or_else(bad)?;
    let rest = rest[n2..].strip_prefix('S').ok_or_else(bad)?;
    let (sv, n3) = take(rest).ok_or_else(bad)?;
    let tail = &rest[n3..];
    req(tail.is_empty() || tail == "\n", "Invalid metrics")?;
    let mut m = Map::new();
    m.insert("hp".into(), unpack_metric(&h)?);
    m.insert("ammo".into(), unpack_metric(&a)?);
    m.insert("suppression".into(), unpack_metric(&sv)?);
    Ok(m)
}

fn pack_observed(v: Option<&Value>) -> R<String> {
    let v = v.filter(|v| !v.is_null());
    req(v.is_some(), "Entity is missing required 'observed_ms'")?;
    let v = v.unwrap();
    let ok = v
        .as_i64()
        .is_some_and(|x| (0..=9007199254740991).contains(&x))
        && !v.is_f64();
    req(ok, "Invalid observation time")?;
    Ok(format!("t{}", v.as_i64().unwrap()))
}

fn unpack_observed(token: &str) -> R<i64> {
    let ok = token.starts_with('t') && {
        let d = token[1..].trim_start_matches('-');
        !d.is_empty() && d.chars().all(|c| c.is_numeric())
    };
    req(
        ok,
        format!(
            "Missing/invalid observation timestamp token: {}",
            repr(token)
        ),
    )?;
    py_int(&token[1..])
}

fn pack_limit(v: Option<&Value>) -> R<String> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok("-".into());
    };
    let ok = v.as_i64().is_some_and(|x| (0..=100).contains(&x)) && !v.is_f64();
    req(ok, "Invalid limit percent")?;
    Ok(v.as_i64().unwrap().to_string())
}

fn unpack_limit(s: &str) -> R<Value> {
    if s == "-" {
        return Ok(Value::Null);
    }
    let ok = is_ascii_digits(s) && s.parse::<u64>().is_ok_and(|v| v <= 100);
    req(ok, "Invalid limit percent")?;
    Ok(json!(s.parse::<i64>().unwrap()))
}

fn encode_cluster_row(ent: &Value, prefix: &str) -> R<String> {
    let observed = pack_observed(ent.get("observed_ms"))?;
    if ent.get("kind") == Some(&json!("task")) {
        let st = ent
            .get("status")
            .and_then(Value::as_str)
            .and_then(|s| rev(&TASK_STATUS_MAP, s));
        req(st.is_some(), "Invalid task status")?;
        let pr = ent.get("priority");
        req(
            pr.is_some_and(|p| !p.is_f64() && p.as_i64().is_some_and(|x| (0..=99).contains(&x))),
            "Invalid task priority",
        )?;
        let mut row = format!(
            "{prefix}{}:task:{}:{}:{}:P{}:{observed}",
            fs(get(ent, "id")?),
            st.unwrap(),
            fs(get(ent, "assignee")?),
            fs(get(ent, "critic")?),
            pr.unwrap().as_i64().unwrap()
        );
        if crate::util::truthy(ent.get("depends")) {
            let deps: Vec<String> = list(ent, "depends")
                .iter()
                .map(|d| format!("#{}", fs(d)))
                .collect();
            row += &format!(":dep:{}", deps.join(","));
        }
        return Ok(row);
    }
    let st = ent
        .get("state")
        .and_then(Value::as_str)
        .and_then(|s| rev(&AGENT_STATE_MAP, s));
    req(st.is_some(), "Invalid agent state")?;
    let mut row = format!(
        "{prefix}{}:agent:{}:L{}:W{}:{observed}",
        fs(get(ent, "id")?),
        st.unwrap(),
        pack_limit(ent.get("limit"))?,
        pack_limit(ent.get("weekly"))?
    );
    if crate::util::truthy(ent.get("task")) {
        row += &format!(":tsk:#{}", fs(&ent["task"]));
    }
    Ok(row)
}

fn encode_entity_row(ent: &Value, prefix: &str) -> R<String> {
    if ent
        .get("kind")
        .and_then(Value::as_str)
        .is_some_and(|k| CLUSTER_KINDS.contains(&k))
    {
        return encode_cluster_row(ent, prefix);
    }
    let eid = fs(get(ent, "id")?);
    let kind_raw = ent.get("kind").map(fs).unwrap_or_else(|| "grp".into());
    let ekind = rev(&KIND_MAP, &kind_raw)
        .map(String::from)
        .unwrap_or(kind_raw);
    let role_raw = ent.get("role").map(fs).unwrap_or_else(|| "UNK".into());
    let role = rev(&ROLE_MAP, &role_raw)
        .map(String::from)
        .unwrap_or(role_raw);
    let count = ent.get("count").map(fs).unwrap_or_else(|| "1".into());
    let coords = pack_coords(ent.get("pos").unwrap_or(&json!([0, 0])))?;
    let metrics = pack_metrics(ent.get("hp"), ent.get("ammo"), ent.get("suppression"))?;
    let observed = pack_observed(ent.get("observed_ms"))?;
    let mut row = format!("{prefix}{eid}:{ekind}:{role}:{count}:{coords}:{metrics}:{observed}");
    if crate::util::truthy(ent.get("callsign")) {
        row += &format!(":C\"{}\"", fs(&ent["callsign"]).replace('"', "\"\""));
    }
    if crate::util::truthy(ent.get("source")) {
        row += &format!(":src:{}", fs(&ent["source"]));
    }
    Ok(row)
}

/// `split_row`: поля строки по «:», двоеточие внутри кавычек не делит.
pub fn split_row(row: &str) -> Vec<String> {
    let chars: Vec<char> = row.chars().collect();
    let (mut parts, mut cur, mut inq, mut i) = (vec![], String::new(), false, 0);
    while i < chars.len() {
        let ch = chars[i];
        if ch == '"' {
            if inq && i + 1 < chars.len() && chars[i + 1] == '"' {
                cur.push('"');
                i += 1;
            } else {
                inq = !inq;
                cur.push(ch);
            }
        } else if ch == ':' && !inq {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
        i += 1;
    }
    parts.push(cur);
    parts
}

fn preserved(source: &Value, decoded: &Value, path: &str) -> R<()> {
    match source {
        Value::Object(m) => {
            req(
                decoded.is_object(),
                format!("Cannot preserve {path}; use NAM JSON"),
            )?;
            for (k, v) in m {
                let p = format!("{path}.{k}");
                let d = decoded.get(k);
                req(
                    d.is_some(),
                    format!("Cannot preserve {p}; use NAM JSON/full upsert"),
                )?;
                let mut v = v.clone();
                if k == "role" {
                    if let Some(full) = v.as_str().and_then(|s| fwd(&ROLE_MAP, s)) {
                        v = json!(full);
                    }
                }
                preserved(&v, d.unwrap(), &p)?;
            }
            Ok(())
        }
        Value::Array(a) => {
            let ok = decoded.as_array().is_some_and(|d| d.len() == a.len());
            req(ok, format!("Cannot preserve {path}"))?;
            for (i, v) in a.iter().enumerate() {
                preserved(v, &decoded[i], &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        Value::Number(_) if decoded.is_number() => req(
            num(source).is_finite() && (num(source) - num(decoded)).abs() <= 1e-12,
            format!("Precision loss at {path}; use NAM JSON"),
        ),
        _ => req(
            py_type(source) == py_type(decoded) && source == decoded,
            format!("Cannot preserve {path}; use NAM JSON"),
        ),
    }
}

fn check_profile(msg: &Value) -> R<()> {
    let body = msg.get("body").cloned().unwrap_or(json!({}));
    let mut rows = list(&body, "entities");
    rows.extend(list(&body, "upsert"));
    let acts = if msg.get("kind") == Some(&json!("proposal")) {
        list(&body, "actions")
    } else {
        vec![]
    };
    let in_kinds = |v: &Value, k: &str, set: &[&str]| {
        v.get(k)
            .and_then(Value::as_str)
            .is_some_and(|x| set.contains(&x))
    };
    let cluster = rows
        .iter()
        .filter(|r| in_kinds(r, "kind", &CLUSTER_KINDS))
        .count()
        + acts
            .iter()
            .filter(|a| in_kinds(a, "type", &CLUSTER_ACTIONS))
            .count();
    if msg.get("schema") == Some(&json!(CLUSTER_SCHEMA)) {
        req(
            cluster == rows.len() + acts.len(),
            "Cluster profile (s:2) admits only task/agent rows and cluster actions",
        )?;
        req(
            !crate::util::truthy(body.get("updates")),
            "Cluster profile uses full '+' upserts, not partial updates",
        )
    } else {
        req(
            cluster == 0,
            "task/agent rows and cluster actions require payload schema s:2",
        )
    }
}

/// `AMLCodec.encode`: сообщение NAM → проводной кадр; кадр сразу разбирается и сверяется с исходным.
pub fn encode(msg: &Value) -> R<String> {
    let keys = [
        "v",
        "id",
        "session",
        "sender",
        "recipient",
        "seq",
        "sent_ms",
        "ttl_ms",
        "kind",
        "body",
    ];
    req(
        msg.as_object()
            .is_some_and(|m| keys.iter().all(|k| m.contains_key(*k))),
        "Complete NAM envelope required; timestamps are never invented",
    )?;
    encode_inner(msg).map_err(|e| {
        if e.starts_with('\'') {
            format!("Invalid or unsupported AML input: {e}")
        } else {
            e
        }
    })
}

fn encode_inner(msg: &Value) -> R<String> {
    let kind = msg["kind"]
        .as_str()
        .map(str::to_uppercase)
        .unwrap_or_default();
    let (session, sender, recipient) = (
        fs(&msg["session"]),
        fs(&msg["sender"]),
        fs(&msg["recipient"]),
    );
    let (seq, sent, ttl) = (fs(&msg["seq"]), fs(&msg["sent_ms"]), fs(&msg["ttl_ms"]));
    let body = msg["body"].clone();
    req(body.is_object(), "Message body must be a dictionary")?;
    let mut extra: Vec<String> = vec![];
    if let Some(s) = msg.get("schema") {
        extra.push(format!("s:{}", fs(s)));
    }
    if let Some(t) = msg.get("trace_id") {
        extra.push(format!("tr:{}", fs(t)));
    }
    let head = |k: &str, extra: &[String]| {
        let mut h = format!("!AML:2|{k}|{session}|{sender}→{recipient}|{seq}|{sent}|{ttl}");
        if !extra.is_empty() {
            h += &format!("|{}", extra.join("|"));
        }
        h
    };
    let mut lines: Vec<String> = vec![];
    match kind.as_str() {
        "STATE" => {
            for k in ["world:w", "rev:r"] {
                let (f, t) = k.split_once(':').unwrap();
                if let Some(v) = body.get(f) {
                    extra.push(format!("{t}:{}", fs(v)));
                }
            }
            lines.push(head("STATE", &extra));
            for ent in list(&body, "entities") {
                lines.push(encode_entity_row(ent, "#")?);
            }
        }
        "DELTA" => {
            for k in ["world:w", "base:b", "rev:r"] {
                let (f, t) = k.split_once(':').unwrap();
                if let Some(v) = body.get(f) {
                    extra.push(format!("{t}:{}", fs(v)));
                }
            }
            lines.push(head("DELTA", &extra));
            for ent in list(&body, "upsert") {
                lines.push(encode_entity_row(ent, "+#")?);
            }
            for upd in list(&body, "updates") {
                let mut row = format!("~#{}", fs(get(upd, "id")?));
                if let Some(p) = upd.get("pos") {
                    row += &format!(":{}", pack_coords(p)?);
                }
                if ["hp", "ammo", "suppression"]
                    .iter()
                    .any(|k| upd.get(*k).is_some())
                {
                    row += &format!(
                        ":{}",
                        pack_metrics(upd.get("hp"), upd.get("ammo"), upd.get("suppression"))?
                    );
                }
                if let Some(r) = upd.get("role") {
                    let r = fs(r);
                    row += &format!(
                        ":role:{}",
                        rev(&ROLE_MAP, &r).map(String::from).unwrap_or(r)
                    );
                }
                if let Some(c) = upd.get("count") {
                    row += &format!(":cnt:{}", fs(c));
                }
                lines.push(row);
            }
            for r in list(&body, "remove") {
                lines.push(format!("-#{}", fs(r)));
            }
        }
        "PROP" | "PROPOSAL" => {
            for k in ["world:w", "rev:r", "state_sender:by"] {
                let (f, t) = k.split_once(':').unwrap();
                if let Some(v) = body.get(f) {
                    extra.push(format!("{t}:{}", fs(v)));
                }
            }
            if let Some(r) = body.get("reason") {
                let code = r.get("code").map(fs).unwrap_or_else(|| "UNKNOWN".into());
                let ev = list(r, "evidence");
                let ev = if ev.is_empty() {
                    String::new()
                } else {
                    format!(
                        "[{}]",
                        ev.iter()
                            .map(|e| format!("#{}", fs(e)))
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                };
                extra.push(format!("rs:{code}{ev}"));
            }
            lines.push(head("PROP", &extra));
            for act in list(&body, "actions") {
                req(
                    crate::util::truthy(act.get("op")),
                    "Proposal action must include 'op' (NAM/1 requires it; AML must not synthesize IDs on decode)",
                )?;
                let t = act.get("type").map(fs).unwrap_or_else(|| "None".into());
                let atype = rev(&ACTION_MAP, &t).map(String::from).unwrap_or(t);
                let target = act.get("target").map(fs).unwrap_or_else(|| "ALL".into());
                let mut row = format!("${atype}:#{target}");
                if crate::util::truthy(act.get("position")) {
                    row += &format!(":{}", pack_coords(&act["position"])?);
                }
                let arg = ["argument", "to", "roe", "support"]
                    .iter()
                    .find_map(|k| act.get(*k).filter(|v| crate::util::truthy(Some(v))));
                if let Some(a) = arg {
                    row += &format!(":{}", fs(a));
                }
                row += &format!(":#{}", fs(&act["op"]));
                lines.push(row);
            }
        }
        "QUERY" => {
            let rel = || body.get("related").map(fs).unwrap_or_else(|| "ALL".into());
            match body.get("request").and_then(Value::as_str) {
                Some("KEYFRAME") => extra.push("?KEYFRAME".into()),
                Some("STATUS") => extra.push(format!("?STATUS:#{}", rel())),
                Some("EXPLAIN") => {
                    req(
                        !crate::util::truthy(body.get("topic")),
                        "topic is not in NAM schema; use related only",
                    )?;
                    extra.push(format!("?WHY:#{}", rel()));
                }
                _ => {}
            }
            lines.push(head("QUERY", &extra));
        }
        "RES" | "RESULT" => {
            let codes = [
                ("ACCEPTED", "ACC"),
                ("EXECUTED", "EXEC"),
                ("REJECTED", "REJ"),
                ("FAILED", "FAIL"),
            ];
            let code = body
                .get("status")
                .and_then(Value::as_str)
                .and_then(|s| codes.iter().find(|(a, _)| *a == s).map(|(_, b)| *b));
            req(
                code.is_some() && crate::util::truthy(body.get("related")),
                "Result needs supported status and related",
            )?;
            extra.push(format!("rel:{}", fs(&body["related"])));
            let ops: Vec<String> = list(&body, "operations")
                .iter()
                .map(|o| format!("#{}", fs(o)))
                .collect();
            extra.push(format!("*{}:{}", code.unwrap(), ops.join(",")));
            if let Some(r) = body.get("reason") {
                let ev = list(r, "evidence");
                let ev = if ev.is_empty() {
                    String::new()
                } else {
                    format!(
                        "[{}]",
                        ev.iter()
                            .map(|x| format!("#{}", fs(x)))
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                };
                extra.push(format!("rs:{}{ev}", fs(get(r, "code")?)));
            }
            lines.push(format!(
                "!AML:2|RES|{session}|{sender}→{recipient}|{seq}|{sent}|{ttl}|{}",
                extra.join("|")
            ));
        }
        "ERR" | "ERROR" => {
            extra.push(format!(
                "err:{}",
                body.get("code").map(fs).unwrap_or_else(|| "INVALID".into())
            ));
            if let Some(r) = body.get("related") {
                extra.push(format!("rel:{}", fs(r)));
            }
            lines.push(head("ERR", &extra));
        }
        "HANDOFF" => {
            extra.push(format!(
                "tsk:{}",
                body.get("task").map(fs).unwrap_or_else(|| "TASK".into())
            ));
            extra.push(format!(
                "st:{}",
                body.get("status")
                    .map(fs)
                    .unwrap_or_else(|| "IN_PROGRESS".into())
            ));
            lines.push(head("HANDOFF", &extra));
            if crate::util::truthy(body.get("summary")) {
                lines.push(format!(
                    "SUM:\"{}\"",
                    fs(&body["summary"]).replace('"', "\"\"")
                ));
            }
            for art in list(&body, "artifacts") {
                lines.push(format!(
                    "ART:{}:{}",
                    fs(get(art, "path")?),
                    fs(get(art, "sha256")?)
                ));
            }
            for chk in list(&body, "checks") {
                let ev = chk
                    .get("evidence")
                    .map(fs)
                    .unwrap_or_default()
                    .replace('"', "\"\"");
                lines.push(format!(
                    "CHK:{}:{}:\"{ev}\"",
                    fs(get(chk, "name")?),
                    fs(get(chk, "result")?)
                ));
            }
            if crate::util::truthy(body.get("next")) {
                lines.push(format!(
                    "NXT:\"{}\"",
                    fs(&body["next"]).replace('"', "\"\"")
                ));
            }
        }
        _ => return Err(format!("Unsupported message kind: {kind}")),
    }
    let wire = lines.join("\n");
    let decoded = decode(&wire)?;
    preserved(msg, &decoded, "message")?;
    Ok(wire)
}

fn int_wrap(r: R<i64>) -> R<i64> {
    r.map_err(|e| format!("Invalid AML text: {e}"))
}

/// `AMLCodec.decode`: проводной кадр → сообщение NAM. Ошибка — текст AMLError.
pub fn decode(raw: &str) -> R<Value> {
    req(!strip(raw).is_empty(), "Input must be non-empty string")?;
    req(raw.len() <= 65536, "Message too large")?;
    let lines: Vec<&str> = py_splitlines(raw)
        .into_iter()
        .map(strip)
        .filter(|l| !l.is_empty())
        .collect();
    req(!lines.is_empty(), "No lines in payload")?;
    let header = lines[0];
    req(
        header.starts_with("!AML:2|"),
        "Invalid header or version mismatch",
    )?;
    let parts: Vec<&str> = header[7..].split('|').collect();
    req(parts.len() >= 6, "Malformed AML envelope")?;
    let kind = parts[0].to_uppercase();
    req(
        ["STATE", "DELTA", "PROP", "QUERY", "RES", "ERR", "HANDOFF"].contains(&kind.as_str()),
        "Unsupported kind",
    )?;
    let route: Vec<&str> = parts[2].split('→').collect();
    req(route.len() == 2, "Malformed sender→recipient routing")?;
    req(
        parts[3..6].iter().all(|p| is_ascii_digits(p)),
        "Invalid envelope number",
    )?;
    let n = |p: &str| {
        p.parse::<i64>()
            .map_err(|_| "Invalid AML text: int too large to convert".to_string())
    };
    let (seq, sent, ttl) = (n(parts[3])?, n(parts[4])?, n(parts[5])?);
    let mut ex: Map<String, Value> = Map::new();
    for p in &parts[6..] {
        if let Some(q) = p.strip_prefix('?') {
            ex.insert("QUERY".into(), json!(q));
        } else if let Some(r) = p.strip_prefix('*') {
            ex.insert("RESULT".into(), json!(r));
        } else if let Some((k, v)) = p.split_once(':') {
            ex.insert(k.into(), json!(v));
        }
    }
    let exs = |k: &str| ex.get(k).and_then(Value::as_str).map(String::from);
    let body_lines = &lines[1..];
    let std_kind = match kind.as_str() {
        "PROP" => "proposal".to_string(),
        "RES" => "result".into(),
        "ERR" => "error".into(),
        k => k.to_lowercase(),
    };
    let mut msg = json!({
        "v": if ex.contains_key("s") || ex.contains_key("tr") { "NAM/2" } else { "NAM/1" },
        "id": format!("m{seq}"), "session": parts[1], "sender": route[0], "recipient": route[1],
        "seq": seq, "sent_ms": sent, "ttl_ms": ttl, "kind": std_kind, "body": {}});
    if let Some(s) = exs("s") {
        msg["schema"] = json!(int_wrap(py_int(&s))?);
    }
    if let Some(t) = exs("tr") {
        msg["trace_id"] = json!(t);
    }
    let int_or = |k: &str, d: i64| -> R<i64> {
        match exs(k) {
            Some(v) => int_wrap(py_int(&v)),
            None => Ok(d),
        }
    };
    match kind.as_str() {
        "STATE" => {
            let mut ents = vec![];
            for l in body_lines {
                if l.starts_with('#') {
                    ents.push(parse_entity(l)?);
                }
            }
            msg["body"] = json!({"world": exs("w").unwrap_or("world".into()), "rev": int_or("r", 1)?, "entities": ents});
        }
        "DELTA" => {
            let (mut up, mut upd, mut rem) = (vec![], vec![], vec![]);
            for l in body_lines {
                if let Some(x) = l.strip_prefix('+') {
                    if x.starts_with('#') {
                        up.push(parse_entity(x)?);
                        continue;
                    }
                }
                if let Some(x) = l.strip_prefix("-#") {
                    rem.push(json!(x));
                } else if l.starts_with("~#") {
                    upd.push(parse_delta_update(l)?);
                }
            }
            msg["body"] = json!({"world": exs("w").unwrap_or("world".into()), "base": int_or("b", 0)?, "rev": int_or("r", 1)?,
                "upsert": up, "updates": upd, "remove": rem});
        }
        "PROP" => {
            let (mut code, mut evidence) = ("UNKNOWN".to_string(), Vec::<String>::new());
            if let Some(rs) = exs("rs") {
                let name: String = rs
                    .chars()
                    .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                    .collect();
                let rest = &rs[name.len()..];
                let tail_ok = rest.is_empty()
                    || (rest.starts_with('[') && rest.ends_with(']') && rest.len() >= 2);
                if !name.is_empty() && tail_ok {
                    code = name;
                    if rest.len() > 2 {
                        evidence = rest[1..rest.len() - 1]
                            .split(',')
                            .filter(|e| !strip(e).is_empty())
                            .map(|e| strip(&e.replace('#', "")).to_string())
                            .collect();
                    }
                }
            }
            let mut acts = vec![];
            for l in body_lines {
                if l.starts_with('$') {
                    acts.push(parse_action(l)?);
                }
            }
            msg["body"] = json!({"world": exs("w").unwrap_or("world".into()), "rev": int_or("r", 1)?,
                "state_sender": exs("by").unwrap_or("observer".into()), "reason": {"code": code, "evidence": evidence}, "actions": acts});
        }
        "QUERY" => {
            let q = exs("QUERY").unwrap_or_default();
            if q.starts_with("KEYFRAME") {
                msg["body"] = json!({"request": "KEYFRAME", "related": "ALL"});
            } else if q.starts_with("STATUS") {
                let rel = q.replace("STATUS:#", "").replace("STATUS:", "");
                msg["body"] = json!({"request": "STATUS", "related": if rel.is_empty() { "ALL".to_string() } else { rel }});
            } else if q.starts_with("WHY") {
                let sub: Vec<&str> = q.get(4..).unwrap_or("").split(':').collect();
                req(sub.len() == 1, "topic is not in NAM schema")?;
                msg["body"] = json!({"request": "EXPLAIN", "related": sub[0].replace('#', "")});
            }
        }
        "RES" => {
            let res = exs("RESULT").unwrap_or_default();
            let parsed = ["ACC", "EXEC", "REJ", "FAIL"].iter().find_map(|c| {
                res.strip_prefix(c)
                    .and_then(|r| r.strip_prefix(':'))
                    .map(|ops| (*c, ops.to_string()))
            });
            req(
                parsed.is_some() && exs("rel").is_some_and(|r| !r.is_empty()),
                "Result needs supported status and related",
            )?;
            let (code, ops) = parsed.unwrap();
            req(ops.is_empty() || id_list(&ops), "Invalid operations")?;
            let status = match code {
                "ACC" => "ACCEPTED",
                "EXEC" => "EXECUTED",
                "REJ" => "REJECTED",
                _ => "FAILED",
            };
            let ops: Vec<String> = if ops.is_empty() {
                vec![]
            } else {
                ops.split(',').map(|x| x[1..].to_string()).collect()
            };
            msg["body"] = json!({"related": exs("rel"), "status": status, "operations": ops});
            if let Some(rs) = exs("rs") {
                let name: String = rs
                    .chars()
                    .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                    .collect();
                let rest = &rs[name.len()..];
                let ev_ok = rest.is_empty()
                    || (rest.starts_with('[')
                        && rest.ends_with(']')
                        && id_list(&rest[1..rest.len() - 1]));
                req(!name.is_empty() && ev_ok, "Invalid reason")?;
                let ev: Vec<String> = if rest.is_empty() {
                    vec![]
                } else {
                    rest[1..rest.len() - 1]
                        .split(',')
                        .map(|x| x[1..].to_string())
                        .collect()
                };
                msg["body"]["reason"] = json!({"code": name, "evidence": ev});
            }
        }
        "ERR" => {
            msg["body"] = json!({"code": exs("err").unwrap_or("INVALID".into()), "related": exs("rel").unwrap_or("m0".into())});
        }
        _ => {
            let (mut summary, mut next) = (String::new(), String::new());
            let (mut arts, mut checks) = (vec![], vec![]);
            for l in body_lines {
                if l.starts_with("SUM:\"") && l.ends_with('"') && l.len() >= 6 {
                    summary = l[5..l.len() - 1].replace("\"\"", "\"");
                } else if let Some(a) = l.strip_prefix("ART:") {
                    let p: Vec<&str> = a.split(':').collect();
                    req(p.len() >= 2, "Invalid AML text: list index out of range")?;
                    arts.push(json!({"path": p[0], "sha256": p[1]}));
                } else if let Some(c) = l.strip_prefix("CHK:") {
                    // ^([^:]+):([^:]+):"(.*)"$
                    let mut it = c.splitn(3, ':');
                    let (a, b, rest) = (it.next().unwrap_or(""), it.next(), it.next());
                    if let (Some(b), Some(rest)) = (b, rest) {
                        if !a.is_empty()
                            && !b.is_empty()
                            && rest.len() >= 2
                            && rest.starts_with('"')
                            && rest.ends_with('"')
                        {
                            checks.push(json!({"name": a, "result": b, "evidence": rest[1..rest.len() - 1].replace("\"\"", "\"")}));
                        }
                    }
                } else if l.starts_with("NXT:\"") && l.ends_with('"') && l.len() >= 6 {
                    next = l[5..l.len() - 1].replace("\"\"", "\"");
                }
            }
            msg["body"] = json!({"task": exs("tsk").unwrap_or("TASK".into()), "status": exs("st").unwrap_or("IN_PROGRESS".into()),
                "summary": summary, "artifacts": arts, "checks": checks, "next": next});
        }
    }
    check_profile(&msg)?;
    Ok(msg)
}

/// `#[A-Za-z0-9_.-]+(?:,#[A-Za-z0-9_.-]+)*`
fn id_list(s: &str) -> bool {
    s.split(',').all(|x| {
        x.strip_prefix('#').is_some_and(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
        })
    })
}

fn parse_entity(line: &str) -> R<Value> {
    let parts = split_row(&line[1..]);
    if parts.len() > 1 && CLUSTER_KINDS.contains(&parts[1].as_str()) {
        return parse_cluster_entity(&parts, line);
    }
    req(
        parts.len() >= 7,
        format!(
            "Entity row missing required fields (incl. observation time): {}",
            repr(line)
        ),
    )?;
    let ekind = fwd(&KIND_MAP, &parts[1])
        .map(String::from)
        .unwrap_or(parts[1].clone());
    let role = fwd(&ROLE_MAP, &parts[2])
        .map(String::from)
        .unwrap_or(parts[2].clone());
    let count = int_wrap(py_int(&parts[3]))?;
    let pos = unpack_coords(&parts[4])?;
    let m = unpack_metrics(&parts[5])?;
    let observed = unpack_observed(&parts[6]).map_err(|e| {
        if e.starts_with("invalid literal") {
            format!("Invalid AML text: {e}")
        } else {
            e
        }
    })?;
    let mut ent = json!({"id": parts[0], "kind": ekind, "role": role, "count": count, "pos": pos,
        "hp": m["hp"], "ammo": m["ammo"], "suppression": m["suppression"], "observed_ms": observed});
    let mut i = 7;
    while i < parts.len() {
        let p = &parts[i];
        if p.starts_with("C\"") && p.ends_with('"') && p.len() >= 3 {
            ent["callsign"] = json!(p[2..p.len() - 1].replace("\"\"", "\""));
        } else if p == "src" && i + 1 < parts.len() {
            ent["source"] = json!(parts[i + 1]);
            i += 1;
        } else if let Some(s) = p.strip_prefix("src:") {
            ent["source"] = json!(s);
        }
        i += 1;
    }
    Ok(ent)
}

fn parse_cluster_entity(parts: &[String], line: &str) -> R<Value> {
    if parts[1] == "task" {
        req(
            matches!(parts.len(), 7 | 9),
            format!(
                "Task row needs status, assignee, critic, priority, time: {}",
                repr(line)
            ),
        )?;
        let st = fwd(&TASK_STATUS_MAP, &parts[2]);
        req(st.is_some(), "Invalid task status")?;
        let p = &parts[5];
        req(
            p.starts_with('P') && (2..=3).contains(&p.len()) && is_ascii_digits(&p[1..]),
            "Invalid task priority",
        )?;
        let mut ent = json!({"id": parts[0], "kind": "task", "status": st.unwrap(), "assignee": parts[3], "critic": parts[4],
            "priority": p[1..].parse::<i64>().unwrap(), "observed_ms": unpack_observed(&parts[6])?, "depends": []});
        if parts.len() == 9 {
            req(
                parts[7] == "dep" && id_list(&parts[8]),
                "Invalid task dependencies",
            )?;
            ent["depends"] = json!(parts[8].split(',').map(|d| &d[1..]).collect::<Vec<_>>());
        }
        return Ok(ent);
    }
    req(
        matches!(parts.len(), 6 | 8),
        format!("Agent row needs state, limit, weekly, time: {}", repr(line)),
    )?;
    let st = fwd(&AGENT_STATE_MAP, &parts[2]);
    req(st.is_some(), "Invalid agent state")?;
    req(
        parts[3].starts_with('L') && parts[4].starts_with('W'),
        "Invalid agent limits",
    )?;
    let mut ent = json!({"id": parts[0], "kind": "agent", "state": st.unwrap(), "limit": unpack_limit(&parts[3][1..])?,
        "weekly": unpack_limit(&parts[4][1..])?, "observed_ms": unpack_observed(&parts[5])?});
    if parts.len() == 8 {
        req(
            parts[6] == "tsk" && id_list(&parts[7]) && !parts[7].contains(','),
            "Invalid agent task",
        )?;
        ent["task"] = json!(&parts[7][1..]);
    }
    Ok(ent)
}

fn parse_delta_update(line: &str) -> R<Value> {
    let parts: Vec<&str> = line[2..].split(':').collect();
    let mut upd = Map::new();
    upd.insert("id".into(), json!(parts[0]));
    let mut i = 1;
    while i < parts.len() {
        let p = parts[i];
        if p.starts_with('@') {
            req(!upd.contains_key("pos"), "Duplicate update field")?;
            upd.insert("pos".into(), unpack_coords(p)?);
        } else if p.starts_with('%') {
            for (k, v) in unpack_metrics(p)? {
                if !v.is_null() {
                    req(!upd.contains_key(&k), "Duplicate update field")?;
                    upd.insert(k, v);
                }
            }
        } else if p == "role" || p == "cnt" {
            req(i + 1 < parts.len(), "Missing update value")?;
            let key = if p == "role" { "role" } else { "count" };
            req(!upd.contains_key(key), "Duplicate update field")?;
            i += 1;
            req(p == "role" || is_ascii_digits(parts[i]), "Invalid count")?;
            let v = if p == "role" {
                json!(fwd(&ROLE_MAP, parts[i]).unwrap_or(parts[i]))
            } else {
                json!(int_wrap(py_int(parts[i]))?)
            };
            upd.insert(key.into(), v);
        } else {
            return Err("Unknown update token".into());
        }
        i += 1;
    }
    req(upd.len() > 1, "Empty partial update")?;
    Ok(Value::Object(upd))
}

fn parse_action(line: &str) -> R<Value> {
    let parts: Vec<&str> = line[1..].split(':').collect();
    let atype = fwd(&ACTION_MAP, parts[0]).unwrap_or(parts[0]).to_string();
    let target = parts
        .get(1)
        .map(|t| t.replace('#', ""))
        .unwrap_or("ALL".into());
    let mut act = json!({"type": atype, "target": target});
    for p in parts.iter().skip(2) {
        if p.starts_with('@') {
            act["position"] = unpack_coords(p)?;
        } else if let Some(op) = p.strip_prefix('#') {
            act["op"] = json!(op);
        } else if ["HOLD_FIRE", "RETURN_FIRE", "OPEN_FIRE"].contains(p) {
            act["roe"] = json!(p);
        } else if ["MORTAR", "ARTILLERY", "CAS"].contains(p) {
            act["support"] = json!(p);
        } else if atype == "REASSIGN" {
            act["to"] = json!(p);
        } else {
            act["argument"] = json!(p);
        }
    }
    req(
        act.get("op").is_some(),
        format!(
            "Action row is missing required '#op' operation id: {}",
            repr(line)
        ),
    )?;
    Ok(act)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(kind: &str, body: Value) -> Value {
        json!({"v": "NAM/1", "id": "m1", "session": "s", "sender": "a", "recipient": "b", "seq": 1,
            "sent_ms": 1790000000000i64, "ttl_ms": 60000, "kind": kind, "body": body})
    }

    #[test]
    fn result_roundtrip() {
        let m = env(
            "result",
            json!({"related": "D2", "status": "REJECTED", "operations": ["D2"], "reason": {"code": "FACT", "evidence": []}}),
        );
        let w = encode(&m).unwrap();
        assert_eq!(
            w,
            "!AML:2|RES|s|a→b|1|1790000000000|60000|rel:D2|*REJ:#D2|rs:FACT"
        );
        let d = decode(&w).unwrap();
        assert_eq!(d["body"], m["body"]);
        assert_eq!(d["kind"], "result");
    }

    #[test]
    fn handoff_quotes_and_lines() {
        let m = env(
            "handoff",
            json!({"task": "CRIT", "status": "COMPLETE", "summary": "D3 путает \"версии\"", "artifacts": [], "checks": [], "next": "основа D2"}),
        );
        let w = encode(&m).unwrap();
        assert!(w.contains("SUM:\"D3 путает \"\"версии\"\"\""));
        assert_eq!(
            decode(&w).unwrap()["body"]["summary"],
            "D3 путает \"версии\""
        );
        // перевод строки в сводке кадр не переносит
        let bad = env(
            "handoff",
            json!({"task": "T", "status": "COMPLETE", "summary": "a\nb", "artifacts": [], "checks": [], "next": ""}),
        );
        assert!(encode(&bad)
            .unwrap_err()
            .contains("Cannot preserve message.body.summary"));
        let bad = env(
            "handoff",
            json!({"task": "T", "status": "COMPLETE", "summary": "a\u{2028}b", "artifacts": [], "checks": [], "next": ""}),
        );
        assert!(encode(&bad).is_err());
    }

    #[test]
    fn envelope_required_and_decode_errors() {
        assert!(encode(&json!({"kind": "result"}))
            .unwrap_err()
            .starts_with("Complete NAM envelope"));
        assert_eq!(decode("  ").unwrap_err(), "Input must be non-empty string");
        assert_eq!(
            decode("!AML:1|RES").unwrap_err(),
            "Invalid header or version mismatch"
        );
        assert_eq!(
            decode("!AML:2|RES|s|a→b|x|1|1").unwrap_err(),
            "Invalid envelope number"
        );
        assert_eq!(
            decode("!AML:2|RES|s|a→b|1|1|1|*OK:#x|rel:x").unwrap_err(),
            "Result needs supported status and related"
        );
    }

    #[test]
    fn state_cluster_and_delta() {
        let m = json!({"v": "NAM/2", "id": "m3", "session": "s", "sender": "a", "recipient": "b", "seq": 3, "sent_ms": 5, "ttl_ms": 6,
            "kind": "state", "schema": 2, "body": {"world": "w1", "rev": 4, "entities": [
                {"id": "T1", "kind": "task", "status": "in_progress", "assignee": "x", "critic": "y", "priority": 1, "observed_ms": 7, "depends": ["T2"]},
                {"id": "codex", "kind": "agent", "state": "active", "limit": 72, "weekly": null, "observed_ms": 8}]}});
        let w = encode(&m).unwrap();
        assert!(w.contains("#T1:task:INP:x:y:P1:t7:dep:#T2"), "{w}");
        assert!(w.contains("#codex:agent:ACT:L72:W-:t8"), "{w}");
        let f = json!({"v": "NAM/1", "id": "m2", "session": "s", "sender": "a", "recipient": "b", "seq": 2, "sent_ms": 5, "ttl_ms": 6,
            "kind": "state", "body": {"world": "w", "rev": 1, "entities": [
                {"id": "g1", "kind": "group", "role": "INF", "count": 4, "pos": [1, 2, 0], "hp": 0.5, "ammo": null, "suppression": 1, "observed_ms": 9, "callsign": "A \"b\""}]}});
        let w = encode(&f).unwrap();
        assert!(
            w.contains("#g1:grp:INF:4:@1,2:%H50A-S100:t9:C\"A \"\"b\"\"\""),
            "{w}"
        );
        let d = decode("!AML:2|DELTA|s|a→b|2|1|1|b:1|r:2\n~#g1:@3,4:cnt:5\n-#g2").unwrap();
        assert_eq!(
            d["body"]["updates"][0],
            json!({"id": "g1", "pos": [3, 4, 0], "count": 5})
        );
        assert_eq!(d["body"]["remove"], json!(["g2"]));
    }

    #[test]
    fn splitlines_like_python() {
        assert_eq!(py_splitlines("a\r\nb\rc\n"), vec!["a", "b", "c"]);
        assert_eq!(py_splitlines("a\u{2028}b"), vec!["a", "b"]);
        assert_eq!(py_splitlines(""), Vec::<&str>::new());
    }
}
