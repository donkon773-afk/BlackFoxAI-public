//! Контракты функциональной сети (cognitive/contracts.py; ADR_COGNITIVE_NETWORK §7, §21.4).
//!
//! JSON — каноническая форма: байты артефакта — `json.dumps(ensure_ascii=False, sort_keys=True,
//! separators=(",", ":"))`. Валидная структура не означает верное содержание: смысловую приёмку делает диспетчер.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const TASK_SCHEMA: &str = "cognitive-task/1";
pub const CANDIDATE_SCHEMA: &str = "cognitive-candidate/1";
pub const CHECK_SCHEMA: &str = "cognitive-check/1";

pub const CANDIDATE_STATUSES: [&str; 3] = ["candidate", "insufficient_data", "cannot_solve"];
pub const VERDICTS: [&str; 3] = ["pass", "fail", "unknown"];

pub const MAX_ARTIFACT_BYTES: usize = 256 * 1024;
pub const MAX_INSTRUCTION_CHARS: usize = 4000;
const MAX_LIST: usize = 64;

static ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$").unwrap());
static SHA_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
static SEGMENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_.-]{0,79}$").unwrap());
pub static POLICY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(independent-check|program:[a-z0-9_]{1,40})$").unwrap());

/// `ContractError` / `PermissionError` / прочие сбои Python.
#[derive(Debug, Clone, PartialEq)]
pub enum CogError {
    Contract(String),
    Permission(String),
    Other(String),
}

impl std::fmt::Display for CogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CogError::Contract(s) | CogError::Permission(s) | CogError::Other(s) => f.write_str(s),
        }
    }
}

pub type CResult<T> = Result<T, CogError>;

pub fn cerr<T>(msg: impl Into<String>) -> CResult<T> {
    Err(CogError::Contract(msg.into()))
}

fn require(cond: bool, msg: &str) -> CResult<()> {
    if cond {
        Ok(())
    } else {
        cerr(msg)
    }
}

/// Канонические байты JSON-артефакта.
pub fn canonical_bytes(v: &Value) -> CResult<Vec<u8>> {
    bf_proto::pyjson::to_canonical(v)
        .map(String::into_bytes)
        .map_err(|e| CogError::Contract(format!("not canonical JSON: {e}")))
}

/// `json.dumps(v, ensure_ascii=False, sort_keys=True)` — разделители по умолчанию (", ", ": ").
pub fn dumps_sorted(v: &Value) -> String {
    let mut v = v.clone();
    sort_keys(&mut v);
    bf_proto::pyjson::to_string(&v).unwrap_or_default()
}

pub fn sort_keys(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.sort_keys();
            m.values_mut().for_each(sort_keys);
        }
        Value::Array(a) => a.iter_mut().for_each(sort_keys),
        _ => {}
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Целое JSON (не bool, не дробное).
pub fn int_of(v: Option<&Value>) -> Option<i128> {
    match v {
        Some(Value::Number(n)) if n.is_i64() => n.as_i64().map(i128::from),
        Some(Value::Number(n)) if n.is_u64() => n.as_u64().map(i128::from),
        _ => None,
    }
}

pub fn check_id(v: Option<&Value>, name: &str) -> CResult<String> {
    match v {
        Some(Value::String(s)) if ID_RE.is_match(s) => Ok(s.clone()),
        _ => cerr(format!("bad {name}")),
    }
}

pub fn check_id_str(s: &str, name: &str) -> CResult<String> {
    check_id(Some(&Value::String(s.into())), name)
}

fn check_sha(v: Option<&Value>, name: &str) -> CResult<()> {
    match v {
        Some(Value::String(s)) if SHA_RE.is_match(s) => Ok(()),
        _ => cerr(format!("bad {name}")),
    }
}

/// ART.path — логическое имя `requests/<request_id>/<имя>`, не путь к диску (§21.4).
pub fn check_logical_path(path: &str) -> CResult<String> {
    let n = path.chars().count();
    require(n > 0 && n <= 200, "bad artifact path")?;
    require(
        !path.chars().any(|c| ":\\\r\n\t ".contains(c)) && !path.starts_with('/'),
        "bad artifact path",
    )?;
    let parts: Vec<&str> = path.split('/').collect();
    require(
        parts.len() == 3 && parts[0] == "requests",
        "artifact path must be requests/<request>/<name>",
    )?;
    for seg in &parts[1..] {
        require(
            SEGMENT_RE.is_match(seg) && *seg != "." && *seg != "..",
            "bad artifact path segment",
        )?;
    }
    check_id_str(parts[1], "request id in path")?;
    Ok(path.to_string())
}

pub fn artifact_path(request_id: &str, alias: &str) -> CResult<String> {
    check_logical_path(&format!("requests/{request_id}/{alias}.json"))
}

fn check_json_value(v: &Value, depth: usize) -> CResult<()> {
    require(depth <= 16, "payload nested too deeply")?;
    match v {
        Value::Object(m) => m.values().try_for_each(|x| check_json_value(x, depth + 1)),
        Value::Array(a) => a.iter().try_for_each(|x| check_json_value(x, depth + 1)),
        _ => Ok(()),
    }
}

fn id_list<'a>(o: &'a Map<String, Value>, key: &str) -> CResult<&'a Vec<Value>> {
    let Some(Value::Array(v)) = o.get(key) else {
        return cerr(format!("{key} must be a list"));
    };
    require(v.len() <= MAX_LIST, &format!("{key} must be a list"))?;
    for x in v {
        check_id(Some(x), key)?;
    }
    Ok(v)
}

fn str_list(o: &Map<String, Value>, key: &str) -> CResult<()> {
    let Some(Value::Array(v)) = o.get(key) else {
        return cerr(format!("{key} must be a list"));
    };
    require(v.len() <= MAX_LIST, &format!("{key} must be a list"))?;
    require(
        v.iter()
            .all(|x| x.as_str().is_some_and(|s| s.chars().count() <= 1000)),
        &format!("bad {key}"),
    )
}

fn exact_keys<'a>(
    obj: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> CResult<&'a Map<String, Value>> {
    let Some(o) = obj.as_object() else {
        return cerr("contract must be an object");
    };
    let missing: Vec<&str> = required
        .iter()
        .filter(|k| !o.contains_key(**k))
        .copied()
        .collect();
    require(
        missing.is_empty(),
        &format!("missing fields: {}", missing.join(", ")),
    )?;
    let extra: Vec<&str> = o
        .keys()
        .filter(|k| !required.contains(&k.as_str()) && !optional.contains(&k.as_str()))
        .map(String::as_str)
        .collect();
    require(
        extra.is_empty(),
        &format!("unknown fields: {}", extra.join(", ")),
    )?;
    Ok(o)
}

fn common(o: &Map<String, Value>, schema: &str) -> CResult<()> {
    require(
        o.get("schema_version").and_then(Value::as_str) == Some(schema),
        &format!("schema_version must be {schema}"),
    )?;
    check_id(o.get("request_id"), "request_id")?;
    check_id(o.get("task_id"), "task_id")?;
    check_id(o.get("attempt_id"), "attempt_id")?;
    require(
        int_of(o.get("lease_epoch")).is_some_and(|e| e >= 1),
        "lease_epoch must be int >= 1",
    )
}

const TASK_FIELDS: [&str; 19] = [
    "schema_version",
    "request_id",
    "task_id",
    "attempt_id",
    "lease_epoch",
    "graph_version",
    "kind",
    "operation",
    "output_type",
    "requirement_ids",
    "depends_on",
    "input_refs",
    "input_sha256",
    "instruction",
    "acceptance_policy",
    "limits",
    "deadline_ms",
    "executor",
    "permissions",
];
const CHECK_TASK_FIELDS: [&str; 2] = ["target_artifact", "target_sha256"];

pub fn no_permissions() -> Value {
    serde_json::json!({"tools": [], "network": false, "write": false})
}

/// TaskDispatch (§7, §21.4). Полномочий у исполнителя в v1 нет.
pub fn validate_task(obj: &Value) -> CResult<()> {
    let o = exact_keys(obj, &TASK_FIELDS, &CHECK_TASK_FIELDS)?;
    common(o, TASK_SCHEMA)?;
    let kind = o.get("kind").and_then(Value::as_str).unwrap_or("");
    require(kind == "solve" || kind == "check", "bad kind")?;
    require(
        int_of(o.get("graph_version")).is_some_and(|g| g >= 1),
        "bad graph_version",
    )?;
    check_id(o.get("operation"), "operation")?;
    check_id(o.get("output_type"), "output_type")?;
    check_id(o.get("executor"), "executor")?;
    id_list(o, "requirement_ids")?;
    id_list(o, "depends_on")?;
    let refs = id_list(o, "input_refs")?;
    let shas = o.get("input_sha256").and_then(Value::as_object);
    let ok = shas.is_some_and(|m| {
        let a: std::collections::BTreeSet<&str> = m.keys().map(String::as_str).collect();
        let b: std::collections::BTreeSet<&str> = refs.iter().filter_map(Value::as_str).collect();
        a == b
    });
    require(ok, "input_sha256 must cover input_refs exactly")?;
    for v in shas.unwrap().values() {
        check_sha(Some(v), "input sha256")?;
    }
    require(
        o.get("instruction")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty() && s.chars().count() <= MAX_INSTRUCTION_CHARS),
        "bad instruction",
    )?;
    require(
        o.get("acceptance_policy")
            .and_then(Value::as_str)
            .is_some_and(|s| POLICY_RE.is_match(s)),
        "bad acceptance_policy",
    )?;
    let lim = o.get("limits").and_then(Value::as_object);
    require(
        lim.is_some_and(|l| {
            l.len() == 2 && l.contains_key("max_output_tokens") && l.contains_key("timeout_s")
        }),
        "limits need max_output_tokens and timeout_s",
    )?;
    let lim = lim.unwrap();
    require(
        int_of(lim.get("max_output_tokens")).is_some_and(|v| (1..=32768).contains(&v)),
        "bad max_output_tokens",
    )?;
    require(
        int_of(lim.get("timeout_s")).is_some_and(|v| (1..=3600).contains(&v)),
        "bad timeout_s",
    )?;
    require(
        int_of(o.get("deadline_ms")).is_some_and(|v| v > 0),
        "bad deadline_ms",
    )?;
    require(
        o.get("permissions") == Some(&no_permissions()),
        "v1 executors get no tools, network or write access",
    )?;
    if kind == "check" {
        require(
            CHECK_TASK_FIELDS.iter().all(|k| o.contains_key(*k)),
            "check task needs target_artifact and target_sha256",
        )?;
        check_id(o.get("target_artifact"), "target_artifact")?;
        check_sha(o.get("target_sha256"), "target_sha256")?;
    } else {
        require(
            !CHECK_TASK_FIELDS.iter().any(|k| o.contains_key(*k)),
            "solve task must not name a check target",
        )?;
    }
    Ok(())
}

const CANDIDATE_FIELDS: [&str; 11] = [
    "schema_version",
    "request_id",
    "task_id",
    "attempt_id",
    "lease_epoch",
    "status",
    "output_type",
    "model_fingerprint",
    "payload",
    "evidence_refs",
    "assumptions",
];

pub fn validate_candidate(obj: &Value) -> CResult<()> {
    let o = exact_keys(obj, &CANDIDATE_FIELDS, &[])?;
    common(o, CANDIDATE_SCHEMA)?;
    require(
        o.get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| CANDIDATE_STATUSES.contains(&s)),
        "bad candidate status",
    )?;
    check_id(o.get("output_type"), "output_type")?;
    check_id(o.get("model_fingerprint"), "model_fingerprint")?;
    check_json_value(&o["payload"], 0)?;
    id_list(o, "evidence_refs")?;
    str_list(o, "assumptions")
}

const CHECK_FIELDS: [&str; 12] = [
    "schema_version",
    "request_id",
    "task_id",
    "attempt_id",
    "lease_epoch",
    "target_artifact",
    "target_sha256",
    "verdict",
    "method",
    "mismatch",
    "model_fingerprint",
    "evidence_refs",
];

pub fn validate_check(obj: &Value) -> CResult<()> {
    let o = exact_keys(obj, &CHECK_FIELDS, &[])?;
    common(o, CHECK_SCHEMA)?;
    check_id(o.get("target_artifact"), "target_artifact")?;
    check_sha(o.get("target_sha256"), "target_sha256")?;
    require(
        o.get("verdict")
            .and_then(Value::as_str)
            .is_some_and(|s| VERDICTS.contains(&s)),
        "bad verdict",
    )?;
    check_id(o.get("method"), "method")?;
    require(
        match o.get("mismatch") {
            Some(Value::Null) => true,
            Some(Value::String(s)) => s.chars().count() <= 2000,
            _ => false,
        },
        "bad mismatch",
    )?;
    check_id(o.get("model_fingerprint"), "model_fingerprint")?;
    id_list(o, "evidence_refs")?;
    Ok(())
}

/// Байты → проверенный объект. Байты должны быть каноничными.
pub fn parse_artifact(data: &[u8], expected_schema: &str) -> CResult<Value> {
    require(
        !data.is_empty() && data.len() <= MAX_ARTIFACT_BYTES,
        "artifact size",
    )?;
    let obj: Value = serde_json::from_slice(data)
        .map_err(|e| CogError::Contract(format!("artifact is not JSON: {e}")))?;
    require(
        canonical_bytes(&obj)? == data,
        "artifact bytes are not canonical JSON",
    )?;
    require(
        obj.get("schema_version").and_then(Value::as_str) == Some(expected_schema),
        &format!("expected {expected_schema}"),
    )?;
    match expected_schema {
        CANDIDATE_SCHEMA => validate_candidate(&obj)?,
        CHECK_SCHEMA => validate_check(&obj)?,
        _ => validate_task(&obj)?,
    }
    Ok(obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_and_paths() {
        let v = serde_json::json!({"b": 1, "a": "я"});
        assert_eq!(
            canonical_bytes(&v).unwrap(),
            "{\"a\":\"я\",\"b\":1}".as_bytes()
        );
        assert_eq!(dumps_sorted(&v), "{\"a\": \"я\", \"b\": 1}");
        assert!(artifact_path("Q1", "D-S1.a1").is_ok());
        assert!(check_logical_path("requests/../x").is_err());
        assert!(check_logical_path("/requests/Q/x").is_err());
        assert!(check_id_str("hub-1", "x").is_ok());
        assert!(check_id_str("-x", "x").is_err());
    }
}
