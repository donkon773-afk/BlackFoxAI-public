//! Действия Студии (`act_*` studio_core.py и studio_queue.py): проекты, чаты, схема моделей, ход, очередь, артефакты,
//! настройки, свои модели, реестр скиллов.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use bf_db::Read;
use regex::Regex;
use serde_json::{json, Map, Value};

use super::queue::{actor, configuration, digest, encode, TurnQueue, ACTIVE, BLOCKED};
use super::store::{i, k2, s, txe};
use super::turn::{self, Turn, EFFORTS};
use super::{is_super, obj, sv, text_field, turn_risky, SCtx, SErr, SResult, Studio};
use crate::app::App;
use crate::util::{py_str, truthy};

pub const FILE_MODE: &str = "parallelFiles";
const MODES: [&str; 6] = [
    "plan",
    "default",
    "acceptEdits",
    "bypass",
    "chat",
    FILE_MODE,
];
const MAX_TEXT: usize = 500_000;
const MAX_FILES: usize = 20;
const MAX_PINNED: usize = 20;
const MAX_RUNNING: usize = 6;
pub const MAX_ADDONS: usize = 4;
const ADMIN_RUNNING: usize = 4;
const MAX_SEATS: usize = 8;
const MAX_ROUNDS: i64 = 10;
const MAX_RUNS: i64 = 40;
const MAX_FLOWS: usize = 30;
const MAX_OFF_SKILLS: usize = 500;
const SEAT_WHEN: [&str; 4] = ["every", "first", "later", "last"];
const SEAT_SEES: [&str; 3] = ["all", "turn", "answers"];
const FLOW_FIELDS: [&str; 6] = ["participants", "links", "loops", "branches", "run", "orch"];
const DUTIES: [&str; 4] = ["lead", "worker", "heavy", "auditor"];
const MAX_PARTS: i64 = 6;

/// Шаблоны с \\w{1,N} в Unicode-режиме (как в Python) компилируются в крупный автомат: лимит размера поднят.
fn re(p: &str) -> Regex {
    regex::RegexBuilder::new(p)
        .size_limit(1 << 28)
        .build()
        .unwrap()
}

/// Python `[\w<extra>]{1,max}` полным совпадением (\w — буквы, цифры и `_` Unicode).
fn word_chars(s: &str, max: usize, extra: &str) -> bool {
    let n = s.chars().count();
    (1..=max).contains(&n)
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || extra.contains(c))
}

fn engine_ok(e: &str) -> bool {
    if e == "cli:claude" || e == "cli:codex" {
        return true;
    }
    match e.split_once(':') {
        Some(("node" | "sky" | "own", name)) => word_chars(name, 80, ".-"),
        _ => false,
    }
}

fn model_ok(m: &str) -> bool {
    word_chars(m, 100, ".-:[]/")
}

fn server_ok(m: &str) -> bool {
    word_chars(m, 120, ".:-")
}

fn skill_ok(m: &str) -> bool {
    word_chars(m, 130, ".:-")
}

fn branch_ok(m: &str) -> bool {
    !m.is_empty()
        && m.len() <= 12
        && m.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn bad(msg: &str) -> SErr {
    SErr::bad(msg)
}

fn err(msg: &str, status: u16) -> SErr {
    SErr::new(msg, status)
}

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn has(body: &Value, k: &str) -> bool {
    body.get(k).is_some()
}

pub fn str_of_pub(body: &Value, k: &str) -> String {
    str_of(body, k)
}

fn str_of(body: &Value, k: &str) -> String {
    match body.get(k) {
        None | Some(Value::Null) => String::new(),
        Some(v) if !truthy(Some(v)) => String::new(),
        Some(v) => py_str(v),
    }
}

/// Целое без bool (Python: isinstance(x, int) and not isinstance(x, bool)).
fn int_of(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    }
}

fn num_of(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    }
}

// ---- проверки входа -----------------------------------------------------------------------------------------------

pub fn default_settings() -> Value {
    json!({"effort_default": "", "effort_engine": {}, "effort_model": {}, "mode": "default", "team": null, "flows": [],
        "voice": {"rate": 1.0, "name": "", "auto_read": false, "lang": "ru-RU"}, "connectors": [], "browser": true, "compact_auto": true})
}

pub fn settings_of(studio: &Studio, owner: &str) -> SResult<Value> {
    let mut out = default_settings();
    for (k, v) in studio.store.settings(owner)? {
        out[k] = v;
    }
    Ok(out)
}

fn clean_level(v: Option<&Value>, name: &str) -> SResult<String> {
    match v {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(x)) if x.is_empty() || EFFORTS.contains(&x.as_str()) => Ok(x.clone()),
        _ => Err(bad(&format!("{name}: неизвестный уровень усилия"))),
    }
}

fn clean_settings(body: &Value, current: &Map<String, Value>) -> SResult<Value> {
    let mut out = default_settings();
    for (k, v) in current {
        out[k] = v.clone();
    }
    if has(body, "effort_default") {
        out["effort_default"] = json!(clean_level(body.get("effort_default"), "effort")?);
    }
    for (key, model) in [("effort_engine", false), ("effort_model", true)] {
        if let Some(raw) = body.get(key) {
            let Some(m) = raw.as_object().filter(|m| m.len() <= 300) else {
                return Err(bad(&format!("{key}: объект до 300 записей")));
            };
            let mut o = Map::new();
            for (k, v) in m {
                if truthy(Some(v))
                    && (if model {
                        word_chars(k, 120, ".-:[]/")
                    } else {
                        engine_ok(k)
                    })
                {
                    o.insert(k.clone(), json!(clean_level(Some(v), "effort")?));
                }
            }
            out[key] = Value::Object(o);
        }
    }
    if let Some(m) = body.get("mode") {
        if !m.as_str().is_some_and(|m| MODES.contains(&m)) {
            return Err(bad("Неизвестный режим"));
        }
        out["mode"] = m.clone();
    }
    if let Some(v) = body.get("voice") {
        let v = if v.is_object() { v.clone() } else { json!({}) };
        let rate = match v.get("rate") {
            None => Some(1.0),
            Some(x) => num_of(Some(x)),
        };
        let Some(rate) = rate.filter(|r| (0.5..=2.0).contains(r)) else {
            return Err(bad("Скорость голоса: 0.5–2"));
        };
        let lang = str_of(&v, "lang");
        out["voice"] = json!({"rate": rate, "name": str_of(&v, "name").chars().take(120).collect::<String>(),
            "auto_read": v.get("auto_read") == Some(&json!(true)),
            "lang": if lang.is_empty() { "ru-RU".to_string() } else { lang.chars().take(12).collect() }});
    }
    if let Some(c) = body.get("connectors") {
        out["connectors"] = json!(clean_connectors(c)?);
    }
    if let Some(v) = body.get("compact_auto") {
        out["compact_auto"] = json!(v == &json!(true));
    }
    if let Some(v) = body.get("browser") {
        out["browser"] = json!(v == &json!(true));
    }
    Ok(out)
}

fn clean_connectors(rows: &Value) -> SResult<Vec<Value>> {
    let Some(rows) = rows.as_array().filter(|r| r.len() <= 30) else {
        return Err(bad("Коннекторы: список до 30 записей"));
    };
    let name_re = re(r"^[A-Za-z0-9_\-]{1,40}$");
    let mut out = vec![];
    for row in rows {
        let row = if row.is_object() {
            row.clone()
        } else {
            json!({})
        };
        let name = str_of(&row, "name");
        if !name_re.is_match(&name) {
            return Err(bad("Имя коннектора: латиница, цифры, _ и -"));
        }
        let kind = row.get("type").cloned().unwrap_or(Value::Null);
        let mut rec = json!({"name": name, "type": kind, "enabled": row.get("enabled") != Some(&json!(false))});
        match kind.as_str() {
            Some("http") => {
                let url = str_of(&row, "url");
                let rest = url
                    .strip_prefix("https://")
                    .or_else(|| url.strip_prefix("http://"))
                    .unwrap_or("");
                let n = rest.chars().count();
                if !(3..=300).contains(&n)
                    || rest
                        .chars()
                        .any(|c| c.is_whitespace() || "\"'<>".contains(c))
                {
                    return Err(bad("Адрес коннектора: http(s)://…"));
                }
                rec["url"] = json!(url);
            }
            Some("stdio") => {
                let command = str_of(&row, "command");
                let args = if truthy(row.get("args")) {
                    row["args"].clone()
                } else {
                    json!([])
                };
                let ok_args = args.as_array().is_some_and(|a| {
                    a.len() <= 30
                        && a.iter()
                            .all(|x| x.as_str().is_some_and(|x| x.chars().count() <= 300))
                });
                if command.is_empty() || command.chars().count() > 300 || !ok_args {
                    return Err(bad("Команда коннектора: строка и список аргументов"));
                }
                rec["command"] = json!(command);
                rec["args"] = args;
            }
            _ => return Err(bad("Тип коннектора: http или stdio")),
        }
        out.push(rec);
    }
    Ok(out)
}

fn is_link(link: &Value, ids: &HashSet<String>) -> bool {
    let Some(a) = link.as_array().filter(|a| a.len() == 2) else {
        return false;
    };
    let (Some(x), Some(y)) = (a[0].as_str(), a[1].as_str()) else {
        return false;
    };
    ids.contains(x) && ids.contains(y) && x != y
}

fn pair(link: &Value) -> (String, String) {
    (py_str(&link[0]), py_str(&link[1]))
}

type Allowed<'a> = Box<dyn Fn(&str) -> bool + 'a>;

fn clean_kit(
    raw: Option<&Value>,
    allowed: &Allowed<'_>,
    own_engine: &str,
) -> SResult<Option<Value>> {
    let raw = match raw {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(x)) if x.is_empty() => return Ok(None),
        Some(Value::Object(m)) if m.is_empty() => return Ok(None),
        Some(Value::Object(_)) => raw.unwrap(),
        _ => return Err(bad("Набор модели: объект")),
    };
    let mut out = Map::new();
    for (key, limit) in [("skills", 100usize), ("connectors", 30)] {
        if let Some(rows) = raw.get(key).filter(|v| !v.is_null()) {
            let ok = rows.as_array().is_some_and(|a| {
                a.len() <= limit
                    && a.iter().all(|x| {
                        x.as_str().is_some_and(|x| {
                            if key == "skills" {
                                word_chars(x, 80, ".-:")
                            } else {
                                server_ok(x)
                            }
                        })
                    })
            });
            if !ok {
                return Err(bad(&format!("Набор модели: некорректный список {key}")));
            }
            let mut seen = vec![];
            for x in rows.as_array().unwrap() {
                if !seen.contains(x) {
                    seen.push(x.clone());
                }
            }
            out.insert(key.into(), json!(seen));
        }
    }
    let agents = if truthy(raw.get("agents")) {
        raw["agents"].clone()
    } else {
        json!([])
    };
    let Some(agents) = agents.as_array().filter(|a| a.len() <= 4) else {
        return Err(bad("Внешних агентов у модели — до 4"));
    };
    let mut clean = vec![];
    for a in agents {
        let a = if a.is_object() {
            a.clone()
        } else {
            json!({"engine": a})
        };
        let (engine, model) = (str_of(&a, "engine"), str_of(&a, "model"));
        if !engine_ok(&engine)
            || (!model.is_empty() && !model_ok(&model))
            || (engine == own_engine && model.is_empty())
        {
            return Err(bad("Некорректный внешний агент"));
        }
        if !allowed(&engine) {
            return Err(err(
                &format!(
                    "Этот агент вам недоступен: {}",
                    engine.chars().take(80).collect::<String>()
                ),
                403,
            ));
        }
        let name = if truthy(a.get("name")) {
            a["name"].clone()
        } else {
            json!(engine)
        };
        clean.push(json!({"engine": engine, "model": model, "name": text_field(&name, "name", 80, false)?}));
    }
    if !clean.is_empty() {
        out.insert("agents".into(), json!(clean));
    }
    Ok(if out.is_empty() {
        None
    } else {
        Some(Value::Object(out))
    })
}

fn clean_graph(
    rows: &Value,
    links: &Value,
    allowed: &Allowed<'_>,
) -> SResult<(Vec<Value>, Vec<Value>)> {
    let Some(rows) = rows.as_array().filter(|r| r.len() <= MAX_SEATS) else {
        return Err(bad(&format!("В схеме до {MAX_SEATS} моделей")));
    };
    let pid_re = re(r"^[a-z0-9]{1,12}$");
    let (mut seats, mut ids) = (vec![], HashSet::new());
    for row in rows {
        let row = if row.is_object() {
            row.clone()
        } else {
            json!({})
        };
        let (pid, engine, model) = (
            str_of(&row, "id"),
            str_of(&row, "engine"),
            str_of(&row, "model"),
        );
        if !pid_re.is_match(&pid) || ids.contains(&pid) {
            return Err(bad("Некорректный идентификатор нейрона"));
        }
        if !engine_ok(&engine) {
            return Err(bad("Неизвестный поставщик модели"));
        }
        if !allowed(&engine) {
            return Err(err(
                &format!(
                    "Эта модель вам недоступна: {}",
                    engine.chars().take(90).collect::<String>()
                ),
                403,
            ));
        }
        if !model.is_empty() && !model_ok(&model) {
            return Err(bad("Некорректное имя модели"));
        }
        let place: Vec<Option<f64>> = ["x", "y"]
            .iter()
            .map(|k| {
                if row.get(*k).is_none() {
                    Some(0.5)
                } else {
                    num_of(row.get(*k))
                }
            })
            .collect();
        if place
            .iter()
            .any(|v| !v.is_some_and(|v| (0.0..=1.0).contains(&v)))
        {
            return Err(bad("Положение нейрона: от 0 до 1"));
        }
        ids.insert(pid.clone());
        let name = if truthy(row.get("name")) {
            row["name"].clone()
        } else {
            json!(engine)
        };
        let mut rec = json!({"id": pid, "engine": engine, "model": model, "effort": clean_level(row.get("effort"), "effort")?,
            "name": text_field(&name, "name", 80, false)?, "role": text_field(row.get("role").unwrap_or(&Value::Null), "role", 2000, true)?,
            "x": row.get("x").cloned().unwrap_or(json!(0.5)), "y": row.get("y").cloned().unwrap_or(json!(0.5))});
        let when = if truthy(row.get("when")) {
            row["when"].clone()
        } else {
            json!("every")
        };
        let sees = if truthy(row.get("sees")) {
            row["sees"].clone()
        } else {
            json!("all")
        };
        let home = if truthy(row.get("branch")) {
            row["branch"].clone()
        } else {
            json!("")
        };
        if !when.as_str().is_some_and(|w| SEAT_WHEN.contains(&w))
            || !sees.as_str().is_some_and(|w| SEAT_SEES.contains(&w))
        {
            return Err(bad("Неизвестная настройка нейрона"));
        }
        if home != json!("") && !home.as_str().is_some_and(branch_ok) {
            return Err(bad("Некорректная ветка нейрона"));
        }
        let duty = match row.get("duty") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(x)) if x.is_empty() => String::new(),
            Some(Value::String(x)) if DUTIES.contains(&x.as_str()) => x.clone(),
            _ => return Err(bad("Обязанность модели: lead, worker, heavy или auditor")),
        };
        for (k, v, base) in [
            ("branch", home, json!("")),
            ("when", when, json!("every")),
            ("sees", sees, json!("all")),
            ("duty", json!(duty), json!("")),
        ] {
            if v != base {
                rec[k] = v;
            }
        }
        if let Some(kit) = clean_kit(row.get("kit"), allowed, &sv(&rec, "engine"))? {
            rec["kit"] = kit;
        }
        seats.push(rec);
    }
    if !links.is_null() && !links.is_array() {
        return Err(bad("Некорректная связь схемы"));
    }
    let mut pairs: Vec<Value> = vec![];
    for link in links.as_array().into_iter().flatten() {
        if !is_link(link, &ids) {
            return Err(bad("Некорректная связь схемы"));
        }
        if !pairs.contains(link) {
            pairs.push(link.clone());
        }
    }
    let (mut done, mut rest): (HashSet<String>, HashSet<String>) = (HashSet::new(), ids.clone());
    while !rest.is_empty() {
        let ready: HashSet<String> = rest
            .iter()
            .filter(|x| {
                pairs
                    .iter()
                    .map(pair)
                    .all(|(src, dst)| &dst != *x || done.contains(&src))
            })
            .cloned()
            .collect();
        if ready.is_empty() {
            return Err(bad("Связи образуют цикл"));
        }
        done.extend(ready.iter().cloned());
        rest.retain(|x| !ready.contains(x));
    }
    Ok((seats, pairs))
}

fn clean_branches(rows: &Value) -> SResult<Vec<Value>> {
    let Some(rows) = rows.as_array().filter(|r| r.len() <= MAX_SEATS) else {
        return Err(bad(&format!("В схеме до {MAX_SEATS} веток")));
    };
    let (mut out, mut ids) = (vec![], HashSet::new());
    for row in rows {
        let row = if row.is_object() {
            row.clone()
        } else {
            json!({})
        };
        let bid = row
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !branch_ok(&bid) || ids.contains(&bid) {
            return Err(bad("Некорректный идентификатор ветки"));
        }
        let rounds = if row.get("rounds").is_none() {
            Some(1)
        } else {
            int_of(row.get("rounds"))
        };
        let Some(rounds) = rounds.filter(|r| (1..=MAX_ROUNDS).contains(r)) else {
            return Err(bad(&format!("Кругов в ветке: от 1 до {MAX_ROUNDS}")));
        };
        let carry = if truthy(row.get("carry")) {
            row["carry"].clone()
        } else {
            json!("all")
        };
        if carry != "all" && carry != "links" {
            return Err(bad("Неизвестный способ передачи ответов между кругами"));
        }
        ids.insert(bid.clone());
        let name = if truthy(row.get("name")) {
            row["name"].clone()
        } else {
            json!("Ветка")
        };
        out.push(json!({"id": bid, "name": text_field(&name, "name", 60, false)?, "rounds": rounds, "carry": carry,
            "stop": text_field(row.get("stop").unwrap_or(&Value::Null), "stop", 80, true)?,
            "note": text_field(row.get("note").unwrap_or(&Value::Null), "note", 1000, true)?}));
    }
    Ok(out)
}

pub fn clean_orch_pub(raw: Option<&Value>) -> SResult<Value> {
    clean_orch(raw)
}

fn clean_orch(raw: Option<&Value>) -> SResult<Value> {
    let raw = match raw {
        None | Some(Value::Null) => return Ok(Value::Null),
        Some(Value::String(x)) if x.is_empty() => return Ok(Value::Null),
        Some(Value::Object(m)) if m.is_empty() => return Ok(Value::Null),
        Some(v) => v,
    };
    if !raw.is_object()
        || !matches!(
            raw.get("mode").and_then(Value::as_str),
            Some("solo" | "coop")
        )
    {
        return Err(bad("Режим оркестратора: solo или coop"));
    }
    let parts = if raw.get("parts").is_none() {
        Some(4)
    } else {
        int_of(raw.get("parts"))
    };
    let Some(parts) = parts.filter(|p| (2..=MAX_PARTS).contains(p)) else {
        return Err(bad(&format!("Частей в кооперации: от 2 до {MAX_PARTS}")));
    };
    Ok(
        json!({"mode": raw["mode"], "audit": raw.get("audit") == Some(&json!(true)), "revise": raw.get("revise") == Some(&json!(true)), "parts": parts}),
    )
}

fn runs_needed(orch: &Value) -> i64 {
    if orch.is_null() {
        return 0;
    }
    let audit = if orch["audit"] == json!(true) && orch["revise"] == json!(true) {
        2
    } else if orch["audit"] == json!(true) {
        1
    } else {
        0
    };
    if orch["mode"] == "solo" {
        2 + audit
    } else {
        2 + orch["parts"].as_i64().unwrap_or(4) * 2 + audit
    }
}

/// Режим работы целиком: схема, ветки и обратные связи. Ветки не соприкасаются.
fn clean_flow(body: &Value, current: &Value, allowed: &Allowed<'_>) -> SResult<Value> {
    let pick = |k: &str| {
        body.get(k)
            .cloned()
            .unwrap_or_else(|| current.get(k).cloned().unwrap_or(Value::Null))
    };
    let (mut seats, links) = clean_graph(&pick("participants"), &pick("links"), allowed)?;
    let ids: HashSet<String> = seats.iter().map(|s| sv(s, "id")).collect();
    let branches_raw = if has(body, "branches") {
        body["branches"].clone()
    } else if truthy(current.get("branches")) {
        current["branches"].clone()
    } else {
        json!([])
    };
    let branches = clean_branches(&branches_raw)?;
    let run = match body.get("run") {
        Some(v) => v.clone(),
        None if truthy(current.get("run")) => current["run"].clone(),
        None => json!("together"),
    };
    if run != "together" && run != "queue" {
        return Err(bad("Порядок веток: вместе или по очереди"));
    }
    let known: Vec<String> = branches.iter().map(|b| sv(b, "id")).collect();
    for seat in seats.iter_mut() {
        if known.is_empty() {
            seat.as_object_mut().unwrap().remove("branch");
        } else {
            let b = sv(seat, "branch");
            seat["branch"] = json!(if known.contains(&b) {
                b
            } else {
                known[0].clone()
            });
        }
    }
    let home: HashMap<String, String> = seats
        .iter()
        .map(|s| (sv(s, "id"), sv(s, "branch")))
        .collect();
    if links.iter().map(pair).any(|(a, b)| home[&a] != home[&b]) {
        return Err(bad("Ветки не соприкасаются: связь между ними невозможна"));
    }
    let rows: Vec<Value> = if has(body, "loops") {
        match body["loops"].as_array() {
            Some(a) => a.clone(),
            None => return Err(bad("Некорректные обратные связи")),
        }
    } else {
        current["loops"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|x| {
                let (a, b) = pair(x);
                ids.contains(&a) && ids.contains(&b) && home[&a] == home[&b] && !links.contains(x)
            })
            .cloned()
            .collect()
    };
    let mut loops: Vec<Value> = vec![];
    for link in rows {
        if !is_link(&link, &ids) || links.contains(&link) {
            return Err(bad("Некорректная обратная связь"));
        }
        let (a, b) = pair(&link);
        if home[&a] != home[&b] {
            return Err(bad("Ветки не соприкасаются: связь между ними невозможна"));
        }
        if !loops.contains(&link) {
            loops.push(link);
        }
    }
    let orch = clean_orch(if has(body, "orch") {
        body.get("orch")
    } else {
        current.get("orch")
    })?;
    let mut runs: i64 = if branches.is_empty() {
        seats.len() as i64
    } else {
        branches
            .iter()
            .map(|b| {
                b["rounds"].as_i64().unwrap_or(1)
                    * seats
                        .iter()
                        .filter(|s| sv(s, "branch") == sv(b, "id"))
                        .count() as i64
            })
            .sum()
    };
    runs = runs.max(runs_needed(&orch));
    if !orch.is_null() && seats.is_empty() {
        return Err(bad("Для оркестратора нужна хотя бы одна модель"));
    }
    if runs > MAX_RUNS {
        return Err(bad(&format!("Не больше {MAX_RUNS} запусков моделей на сообщение, в схеме {runs}: уменьшите число кругов")));
    }
    Ok(
        json!({"participants": seats, "links": links, "loops": loops, "branches": branches, "run": run, "orch": orch}),
    )
}

// ---- модели и режимы ----------------------------------------------------------------------------------------------

pub fn effort_levels(provider: &str) -> Vec<&'static str> {
    match provider {
        "anthropic" | "gemini" | "vertex" | "openai" => {
            vec!["low", "medium", "high", "xhigh", "max"]
        }
        _ => vec![],
    }
}

/// `studio_sky_allowed`: облако в Студии и клиенте /app (роль ниже админа — при sky.app_users).
pub fn sky_allowed(app: &App, role: &str) -> bool {
    let s = crate::sky::settings(app);
    crate::sky::allowed(app, Some(role))
        || (truthy(s.get("enabled")) && s.get("app_users") == Some(&json!(true)))
}

/// `_studio_sky_agents`: API-карточки Sky для этой роли. Варианты моделей поставщика (список у API) не запрашиваются.
fn sky_agents(app: &App, role: &str) -> Vec<Value> {
    let s = crate::sky::settings(app);
    if !sky_allowed(app, role) || !truthy(s.get("enabled")) {
        return vec![];
    }
    let sky = crate::sky::of(app);
    let mut out = vec![];
    for agent in s["agents"].as_array().into_iter().flatten() {
        let provider = sv(agent, "provider");
        if truthy(agent.get("enabled")) && crate::sky::transport(&provider) == "api" {
            let (ready, why) = sky.readiness(app, agent);
            let vision = agent
                .get("vision")
                .cloned()
                .unwrap_or(json!(provider != "openai_compat"))
                != json!(false);
            out.push(json!({"id": agent["id"], "name": agent.get("name").cloned().unwrap_or(Value::Null), "model": sv(agent, "model"),
                "ready": ready, "why": if ready { String::new() } else { why }, "efforts": effort_levels(&provider), "provider": provider,
                "variants": [], "vision": vision}));
        }
    }
    out
}

pub fn mode_list(ctx: &SCtx) -> Vec<Value> {
    let mut out =
        vec![json!({"id": "chat", "name": "Разговор", "hint": "Только ответ, без инструментов"})];
    if is_super(&ctx.role()) {
        out[0]["hint"] = json!("Только ответ. Из инструментов модель может лишь загрузить скилл");
        out.push(json!({"id": "plan", "name": "Только чтение", "hint": "Читает файлы и планирует, ничего не меняет"}));
        out.push(json!({"id": "default", "name": "Спрашивать", "hint": "Правки и команды — после подтверждения"}));
        out.push(json!({"id": "acceptEdits", "name": "Принимать правки", "hint": "Файлы правит сам, команды подтверждаете"}));
        out.push(json!({"id": FILE_MODE, "name": "Параллельная работа", "hint": "Свои задачи, файловый доступ и ход работы для каждой модели"}));
    }
    if ctx.role() == "dev_admin" {
        out.push(json!({"id": "bypass", "name": "Без подтверждений", "hint": "Всё сразу, роль DevAdmin"}));
    }
    out
}

fn mode_ids(ctx: &SCtx) -> Vec<String> {
    mode_list(ctx).iter().map(|m| sv(m, "id")).collect()
}

/// Все модели хаба на равных: узлы кластера, свои по адресу, облако, клиенты CLI (для главного администратора).
pub fn model_list(studio: &Studio, app: &App, ctx: &SCtx) -> Vec<Value> {
    let mut out = vec![];
    let sup = is_super(&ctx.role());
    let nodes = app.cfg().nodes.clone();
    for (key, cfg) in &nodes {
        if cfg.get("enabled").is_none_or(|v| truthy(Some(v))) {
            let name = if truthy(cfg.get("name")) {
                py_str(&cfg["name"])
            } else {
                key.clone()
            };
            let label = if truthy(cfg.get("model")) {
                py_str(&cfg["model"])
            } else {
                "Модель узла".into()
            };
            out.push(json!({"engine": format!("node:{key}"), "name": name, "side": "local", "model": "", "label": label,
                "ready": cfg.get("status").and_then(Value::as_str).unwrap_or("online") != "offline", "efforts": ["low", "medium", "high"],
                "vision": true, "color": cfg.get("color").cloned().unwrap_or(json!("")), "avatar": cfg.get("avatar").cloned().unwrap_or(json!(""))}));
        }
    }
    if !ctx.flag("restricted") {
        for row in studio.own.public() {
            if truthy(row.get("go")) && !sup {
                continue;
            }
            let plan = sv(&row, "plan");
            let label = if truthy(row.get("model")) {
                sv(&row, "model")
            } else {
                "Модель сервера".into()
            };
            out.push(json!({"engine": format!("own:{}", sv(&row, "id")), "name": row["name"], "side": if plan.is_empty() { "own".into() } else { plan },
                "model": "", "label": label, "ready": true, "efforts": row.get("efforts").cloned().unwrap_or(json!([])),
                "vision": row.get("vision").cloned().unwrap_or(json!(false)), "color": row.get("color").cloned().unwrap_or(json!("")), "avatar": ""}));
        }
    }
    for agent in sky_agents(app, &ctx.role()) {
        let name = if truthy(agent.get("name")) {
            sv(&agent, "name")
        } else {
            sv(&agent, "id")
        };
        let label = if truthy(agent.get("model")) {
            sv(&agent, "model")
        } else {
            "Модель карточки".into()
        };
        out.push(json!({"engine": format!("sky:{}", sv(&agent, "id")), "name": name, "side": "cloud", "model": "", "label": label,
            "ready": agent["ready"], "why": agent["why"], "efforts": agent["efforts"], "vision": agent["vision"], "color": "", "avatar": ""}));
    }
    out.extend(super::cli::model_list(studio, sup, true));
    out
}

/// Модель, доступная этой роли.
fn allowed_engine<'a>(studio: &'a Studio, app: &'a App, ctx: &'a SCtx) -> Allowed<'a> {
    Box::new(move |engine: &str| {
        let (kind, name) = engine.split_once(':').unwrap_or((engine, ""));
        match kind {
            "cli" => is_super(&ctx.role()),
            "sky" => sky_agents(app, &ctx.role())
                .iter()
                .any(|a| sv(a, "id") == name),
            "own" => {
                !ctx.flag("restricted")
                    && studio.own.public().iter().any(|r| {
                        sv(r, "id") == name && (is_super(&ctx.role()) || !truthy(r.get("go")))
                    })
            }
            _ => true,
        }
    })
}

/// Уровень выше поддерживаемого опускается до ближайшего допустимого.
pub fn fit_effort(studio: &Studio, engine: &str, model: &str, level: &str) -> String {
    let Some(app) = crate::app::global() else {
        return level.to_string();
    };
    let ctx = SCtx::new(json!({"role": "super_admin"}));
    let rows: Vec<Value> = model_list(studio, &app, &ctx)
        .into_iter()
        .filter(|m| sv(m, "engine") == engine)
        .collect();
    if rows.is_empty() {
        return level.to_string();
    }
    let list = |m: &Value| -> Vec<String> {
        m["efforts"]
            .as_array()
            .map(|a| a.iter().map(py_str).collect())
            .unwrap_or_default()
    };
    let allowed: Vec<String> = match rows.iter().find(|m| sv(m, "model") == model) {
        Some(exact) => list(exact),
        None => EFFORTS
            .iter()
            .filter(|e| rows.iter().any(|m| list(m).contains(&e.to_string())))
            .map(|e| e.to_string())
            .collect(),
    };
    if allowed.is_empty() {
        return String::new();
    }
    if allowed.iter().any(|a| a == level) {
        return level.to_string();
    }
    let idx = EFFORTS.iter().position(|e| *e == level).unwrap_or(0);
    EFFORTS[..idx]
        .iter()
        .rev()
        .find(|x| allowed.iter().any(|a| a == *x))
        .map(|x| x.to_string())
        .unwrap_or_else(|| allowed[0].clone())
}

pub fn scratch(studio: &Studio, cid: &str) -> PathBuf {
    let p = studio.root.join("scratch").join(cid);
    let _ = std::fs::create_dir_all(&p);
    p
}

/// `_studio_files`: вложения, которые автор хода может видеть.
pub(super) fn resolve_files(app: &App, values: &Value, ctx: &SCtx) -> SResult<Vec<Value>> {
    let Some(values) = values.as_array() else {
        return Err(bad("files: список"));
    };
    let store = crate::files::store(app).map_err(|e| err(&e, 503))?;
    let mut out = vec![];
    for value in values.iter().take(MAX_FILES + 1) {
        let fid = if value.is_object() {
            value.get("id").cloned().unwrap_or(Value::Null)
        } else {
            value.clone()
        };
        let meta = fid.as_str().and_then(|f| store.get(f));
        if !crate::files::can_view_file(app, meta.as_ref(), &ctx.role(), &ctx.get("client_id")) {
            return Err(err("Нет доступа к приложенному файлу", 403));
        }
        out.push(crate::files::FileStore::public(meta.as_ref().unwrap()));
    }
    Ok(out)
}

fn pinned(app: &App, chat: &Value, ctx: &SCtx) -> Vec<Value> {
    let mut out = vec![];
    for row in chat["pinned_files"].as_array().into_iter().flatten() {
        if let Ok(m) = resolve_files(
            app,
            &json!([row.get("id").cloned().unwrap_or(Value::Null)]),
            ctx,
        ) {
            out.extend(m);
        }
    }
    out
}

/// Модель доступна роли (`is_allowed_engine(ctx)(engine)`).
pub fn engine_allowed(studio: &Studio, app: &App, ctx: &SCtx, engine: &str) -> bool {
    allowed_engine(studio, app, ctx)(engine)
}

pub fn gate_pub(app: &App, ctx: &SCtx, action: &str, args: Value) -> SResult<()> {
    gate(app, ctx, action, args)
}

/// Ворота опасного исполнения хаба (kill-switch, событие danger_exec).
fn gate(app: &App, ctx: &SCtx, action: &str, args: Value) -> SResult<()> {
    let d = crate::exec::DangerCtx {
        channel: "code_ui".into(),
        node: "hub".into(),
        action: action.into(),
        args,
        who: ctx.get("who"),
        role: Some(ctx.role()),
        ip: ctx.get("ip"),
        ..Default::default()
    };
    if let Some((code, body)) = crate::exec::danger_gate(app, &d) {
        let msg = [sv(&body, "message"), sv(&body, "error")]
            .into_iter()
            .find(|x| !x.is_empty())
            .unwrap_or_else(|| "Исполнение запрещено".into());
        return Err(err(&msg, code));
    }
    Ok(())
}

fn require_stepup(chat: &Value, ctx: &SCtx) -> SResult<()> {
    if turn_risky(chat) && ctx.need() != "stepup" {
        return Err(err("stepup_required", 403));
    }
    Ok(())
}

/// `act_registry_import`: папка хаба, архив из вложений или источник машины (`sources`).
fn registry_import(s: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let kind = str_of(body, "id");
    let raw = |k: &str| body.get(k).map(py_str).unwrap_or_else(|| "None".into());
    let clip = |t: String, n: usize| t.chars().take(n).collect::<String>();
    let mut mark = clip(raw("id"), 80);
    let result = match kind.as_str() {
        "folder" => {
            mark = format!("folder {}", clip(raw("path"), 200));
            s.registry
                .import_folder(&crate::util::str_or_empty(body.get("path")))
        }
        "archive" => {
            let fid = str_of(body, "file_id");
            let meta = resolve_files(app, &json!([fid]), ctx)?.remove(0); // чужое вложение: отказ здесь
            let path = crate::files::store(app)
                .map_err(|e| err(&e, 503))?
                .path(&fid)
                .unwrap_or_default();
            let title = crate::util::str_or_empty(meta.get("name"));
            let title = if title.is_empty() {
                "архив".to_string()
            } else {
                title
            };
            mark = format!("archive {}", clip(fid.clone(), 40));
            s.registry.import_archive(&path, &title)
        }
        _ => s
            .registry
            .import_source(&kind, &s.store.projects(&ctx.owner())?),
    }
    .map_err(super::registry_import::Fail::into_serr)?;
    let copied = result["copied"].as_u64().unwrap_or(0);
    app.audit(
        "studio_import",
        &ctx.get("ip"),
        &format!("{mark}: {copied} файлов"),
        &ctx.role(),
    );
    let mut out = result;
    out["registry"] = s.registry.public(false);
    Ok(out)
}

// ---- диспетчер ----------------------------------------------------------------------------------------------------

/// `evidence.required(body)`.
pub fn evidence_required(body: &Value) -> &'static str {
    let op = body.get("op").and_then(Value::as_str).unwrap_or("list");
    if matches!(
        op,
        "list" | "get" | "artifact" | "fork" | "for_item" | "preview_restore"
    ) {
        "admin"
    } else {
        "stepup"
    }
}

pub fn dispatch(
    studio: &Arc<Studio>,
    app: &App,
    action: &str,
    body: &Value,
    ctx: &SCtx,
) -> Option<SResult<Value>> {
    let s = studio.as_ref();
    Some(match action {
        "bootstrap" => bootstrap(s, app, ctx),
        "models" => Ok(json!({"models": model_list(s, app, ctx)})),
        "models_refresh" => gate(app, ctx, "studio_models", json!({})).map(|_| {
            // опрос запускает клиентов CLI
            super::cli::catalog(s).refresh();
            json!({"models": model_list(s, app, ctx)})
        }),
        "agent_capabilities" => agent_capabilities(s, app, ctx),
        "project_create" => project_create(s, app, body, ctx),
        "project_update" => project_update(s, app, body, ctx),
        "project_delete" => project_delete(s, body, ctx),
        "chat_create" => chat_create(s, app, body, ctx),
        "room_member" => room_member(s, app, body, ctx),
        "chat_update" => chat_update(s, app, body, ctx),
        "team_save" => team_save(s, app, body, ctx),
        "flow_save" => flow_save(s, app, body, ctx),
        "flow_delete" => flow_delete(s, body, ctx),
        "chat_delete" => chat_delete(s, body, ctx),
        "rewind" => rewind(s, body, ctx),
        "compact" => compact(studio, app, body, ctx),
        "poll" => poll(studio, app, body, ctx),
        "send" => send(studio, app, body, ctx),
        "stop" => stop(s, body, ctx),
        "approve" => approve(s, app, body, ctx),
        "queue_control" => queue_control(studio, app, body, ctx),
        "queue_events" => queue_events(s, body, ctx),
        "artifact_list" => s
            .store
            .artifacts(
                &ctx.owner(),
                &str_of(body, "chat_id"),
                &str_of(body, "project_id"),
            )
            .map(|a| json!({"artifacts": a})),
        "artifact_get" => artifact_get(s, body, ctx),
        "artifact_save" => artifact_save(s, body, ctx),
        "artifact_delete" => s
            .store
            .artifact_delete(&ctx.owner(), &str_of(body, "id"))
            .map(|_| json!({"status": "ok"})),
        "settings_save" => settings_save(s, body, ctx),
        "connectors_save" => connectors_save(s, app, body, ctx),
        "own_save" => own_save(s, app, body, ctx),
        "own_delete" => s
            .own
            .delete(&str_of(body, "id"))
            .map(|_| json!({"own_models": s.own.public(), "models": model_list(s, app, ctx)})),
        "own_probe" => s.own.probe(
            body.get("url").unwrap_or(&Value::Null),
            &str_of(body, "key"),
            &str_of(body, "id"),
        ),
        "go_catalog" => go_catalog(s, body),
        "go_connect" => go_connect(s, app, body, ctx),
        "registry_toggle" => s
            .registry
            .toggle(
                &str_of(body, "key"),
                body.get("enable") == Some(&json!(true)),
            )
            .map(|_| json!({"registry": s.registry.public(false)})),
        "skill_read" => s.registry.view(&str_of(body, "name"), body.get("path")),
        "skill_save" => {
            // act_skill_save: история версий — снимок до правки и после, под замком истории
            let v = |k: &str| body.get(k).cloned().unwrap_or(Value::Null);
            let name = py_str(&v("name"));
            let _g = s.registry.lock();
            super::extensions::keep_skill(s, &name).and_then(|_| {
                s.registry
                    .save_skill(&v("name"), &v("description"), &v("body"))?;
                super::extensions::keep_skill(s, &name)?;
                Ok(json!({"registry": s.registry.public(false)}))
            })
        }
        "command_save" => {
            let v = |k: &str| body.get(k).cloned().unwrap_or(Value::Null);
            s.registry
                .save_command(&v("name"), &v("description"), &v("body"))
                .map(|_| json!({"registry": s.registry.public(false)}))
        }
        "registry_delete" => s
            .registry
            .delete(&str_of(body, "kind"), &str_of(body, "name"))
            .map(|_| json!({"registry": s.registry.public(false)})),
        "registry_sources" => s
            .store
            .projects(&ctx.owner())
            .map(|p| json!({"sources": s.registry.sources(&p)})),
        "registry_import" => registry_import(s, app, body, ctx),
        "memory_digest" => s
            .store
            .user_lines(&ctx.owner(), 60, 40_000)
            .map(|(text, n)| json!({"text": text, "chats": n})),
        "search" => search(s, body, ctx),
        "file_text" => file_text(app, body, ctx),
        "browser_last" => super::computer::act_browser_last(s, app, body, ctx),
        "orch_catalog" => orch_catalog(s, app, ctx),
        "orch_template_save" => orch_store(s, ctx, |st| {
            super::templates::save(st, body.get("template").unwrap_or(&Value::Null))
        }),
        "orch_template_reset" => orch_store(s, ctx, |st| {
            super::templates::reset(st, &str_of(body, "id")).map(|v| (v, Value::Null))
        }),
        "orch_template_delete" => orch_store(s, ctx, |st| {
            super::templates::delete(st, &str_of(body, "id")).map(|v| (v, Value::Null))
        }),
        "orch_apply" => orch_apply(s, app, body, ctx),
        "managed_access" => super::access::api(s, app, body, ctx),
        "evidence" => super::evidence::handle(s, body, ctx),
        "team_start" => super::team::start(studio, app, body, ctx),
        "team_status" => super::team::state(s, ctx, &str_of(body, "chat_id"), None),
        "team_resume" => super::team::resume(studio, app, body, ctx),
        "cli_diagnostics" => super::extensions::diagnostics(app, body, ctx),
        "skill_versions" => super::extensions::skills(s, app, body, ctx),
        "project_check" => super::extensions::check_action(s, app, body, ctx),
        "parallel_pair" => parallel_pair(s, body, ctx),
        "parallel_inbox" => parallel_inbox(s, body, ctx),
        "connector_probe" => connector_probe(app, body, ctx),
        "files_tree" => files_tree(s, app, body, ctx),
        "files_read" => files_read(s, app, body, ctx),
        "changes" => changes(s, app, body, ctx),
        "shell" => shell(s, app, body, ctx),
        "computer" => super::computer::act_computer(s, app, body, ctx),
        "computer_shot" => super::computer::act_shot(s, app, body, ctx),
        "computer_last" => super::computer::act_last(s, body, ctx),
        "browser" => super::computer::act_browser(s, app, body, ctx),
        _ => return None,
    })
}

// ---- начальная загрузка -------------------------------------------------------------------------------------------

fn running_of(studio: &Studio, owner: &str) -> Map<String, Value> {
    studio
        .running()
        .iter()
        .filter(|(_, t)| t.owner == owner)
        .map(|(cid, t)| (cid.clone(), json!(t.status())))
        .collect()
}

fn bootstrap(studio: &Studio, app: &App, ctx: &SCtx) -> SResult<Value> {
    let owner = ctx.owner();
    let settings = settings_of(studio, &owner)?;
    let sup = is_super(&ctx.role());
    let running = running_of(studio, &owner);
    let computer_nodes: Vec<Value> = if sup {
        super::computer::computer_nodes(app)
    } else {
        vec![]
    };
    let browser = crate::browser::service(app).is_some();
    Ok(
        json!({"projects": studio.store.projects(&owner)?, "chats": studio.store.chats(&owner, 300)?, "settings": settings, "running": running,
        "models": model_list(studio, app, ctx), "modes": mode_list(ctx), "registry": studio.registry.public(!sup),
        "own_models": if sup { studio.own.public() } else { vec![] }, "computer_nodes": computer_nodes, "role": ctx.role(),
        "browser": browser, "restricted": ctx.flag("restricted"), "queue_version": 1, "queue_actor": TurnQueue::actor_scope(&ctx.v),
        "queue_private_drafts": ctx.flag("queue_private_drafts"), "queue_notifications": studio.queue.notifications(&owner)?,
        "team_notifications": super::team::notifications(studio, ctx)?}),
    )
}

fn agent_capabilities(studio: &Studio, app: &App, ctx: &SCtx) -> SResult<Value> {
    if ctx.flag("agent_panel") {
        return Err(err("Откройте Чат ИИ", 403));
    }
    let names = [
        ("node", "Узел кластера"),
        ("own", "Сервер модели"),
        ("sky", "Sky"),
        ("cli", "Нативный CLI"),
    ];
    let sup = is_super(&ctx.role());
    let browser = crate::browser::service(app).is_some();
    let rows: Vec<Value> = model_list(studio, app, ctx)
        .iter()
        .map(|row| {
            let engine = sv(row, "engine");
            let family = engine.split(':').next().unwrap_or("").to_string();
            let transport = names.iter().find(|(k, _)| *k == family).map(|x| x.1.to_string()).unwrap_or(family.clone());
            json!({"engine": engine, "model": row["model"], "name": row["name"], "transport": transport, "ready": row["ready"],
                "detail": row.get("why").cloned().unwrap_or(json!("")), "attachments": "extracted_text", "images": truthy(row.get("vision")),
                "attachment_pages": ["text", "hex"], "browser": browser && !truthy(row.get("text_only")), "tools": sup && !truthy(row.get("text_only")), "scoped_files": sup,
                "native_session": if family == "cli" { "isolated_request" } else { "hub_history" }, "clarify": "next_request",
                "efforts": row.get("efforts").cloned().unwrap_or(json!([]))})
        })
        .collect();
    Ok(json!({"models": rows}))
}

// ---- проекты ------------------------------------------------------------------------------------------------------

fn clean_project(
    studio: &Studio,
    app: &App,
    body: &Value,
    ctx: &SCtx,
    current: &Value,
) -> SResult<Value> {
    let cur = |k: &str, d: Value| {
        current
            .get(k)
            .filter(|v| truthy(Some(v)))
            .cloned()
            .unwrap_or(d)
    };
    let pick = |k: &str, d: &str| {
        body.get(k)
            .cloned()
            .unwrap_or_else(|| current.get(k).cloned().unwrap_or(json!(d)))
    };
    let mut out = json!({
        "name": text_field(&pick("name", ""), "name", 120, false)?,
        "description": text_field(&pick("description", ""), "description", 2000, true)?,
        "instructions": text_field(&pick("instructions", ""), "instructions", 20000, true)?,
        "participants": cur("participants", json!([])), "links": cur("links", json!([])), "loops": cur("loops", json!([])),
        "branches": cur("branches", json!([])), "run": cur("run", json!("together")),
        "mode": current.get("mode").cloned().unwrap_or(json!("")), "path": current.get("path").cloned().unwrap_or(json!("")),
        "ws_id": current.get("ws_id").cloned().unwrap_or(json!("")), "isolation": current.get("isolation").cloned().unwrap_or(json!("worktree")),
        "disabled_skills": cur("disabled_skills", json!([]))});
    if let Some(rows) = body.get("disabled_skills") {
        let ok = rows.as_array().is_some_and(|a| {
            a.len() <= MAX_OFF_SKILLS && a.iter().all(|x| x.as_str().is_some_and(skill_ok))
        });
        if !ok {
            return Err(bad("Некорректный список выключенных скиллов"));
        }
        let mut set: Vec<String> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(py_str)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        set.sort();
        out["disabled_skills"] = json!(set);
    }
    if FLOW_FIELDS.iter().any(|k| has(body, k)) {
        let flow = clean_flow(body, &out, &allowed_engine(studio, app, ctx))?;
        for (k, v) in obj(&flow) {
            out[k] = v;
        }
    }
    if let Some(m) = body.get("mode") {
        if truthy(Some(m)) && !m.as_str().is_some_and(|m| MODES.contains(&m)) {
            return Err(bad("Неизвестный режим"));
        }
        out["mode"] = if truthy(Some(m)) {
            m.clone()
        } else {
            json!("")
        };
    }
    if let Some(iso) = body.get("isolation") {
        if iso != "worktree" && iso != "direct" {
            return Err(bad("Изоляция: worktree или direct"));
        }
        out["isolation"] = iso.clone();
    }
    if out["isolation"] == "direct" && !is_super(&ctx.role()) {
        return Err(err(
            "Работа прямо в папке доступна только супер-админу",
            403,
        ));
    }
    if truthy(body.get("new_repo")) || truthy(body.get("path")) {
        let p = if truthy(body.get("path")) {
            str_of(body, "path")
        } else {
            str_of(body, "parent")
        };
        gate(app, ctx, "studio_project_repo", json!({"path": p}))?;
    }
    if truthy(body.get("new_repo")) {
        let ws = new_repo(app, &sv(&out, "name"), &str_of(body, "parent"))?;
        out["path"] = ws["path"].clone();
        out["ws_id"] = ws["id"].clone();
    } else if truthy(body.get("path")) {
        let ws = attach_repo(app, &str_of(body, "path"))?;
        out["path"] = ws["path"].clone();
        out["ws_id"] = ws["id"].clone();
    }
    if out["isolation"] == "direct" && truthy(out.get("path")) {
        let same =
            std::fs::canonicalize(sv(&out, "path")).ok() == std::fs::canonicalize(&app.base).ok();
        if same {
            return Err(bad(
                "Репозиторий самого хаба меняется только через отдельную рабочую копию (AGENTS.md)",
            ));
        }
    }
    Ok(out)
}

/// `_studio_new_repo`: новая папка проекта с README и первым коммитом, сразу рабочая папка Кода.
fn new_repo(app: &App, name: &str, parent: &str) -> SResult<Value> {
    static SLUG: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"[^\w\-]+").unwrap());
    let slug: String = SLUG
        .replace_all(name, "-")
        .trim_matches('-')
        .chars()
        .take(60)
        .collect();
    let slug = if slug.is_empty() {
        "project".to_string()
    } else {
        slug
    };
    let base = if parent.is_empty() {
        match std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
            Some(h) => PathBuf::from(h).join("BlackFoxProjects"),
            None => return Err(bad("Папка проекта: нужен абсолютный путь")),
        }
    } else {
        PathBuf::from(parent)
    };
    if !base.is_absolute() {
        return Err(bad("Папка проекта: нужен абсолютный путь"));
    }
    let target = base.join(&slug);
    if target.exists() {
        return Err(bad(
            "Папка уже существует: выберите её как существующий репозиторий",
        ));
    }
    let mgr = crate::code_mgr::manager(app);
    repo_place(&target, mgr.workspaces().len())?;
    if let Err(e) = std::fs::create_dir_all(&target) {
        return Err(bad(&format!(
            "Папку проекта создать нельзя: {}",
            io_kind(&e)
        )));
    }
    let made = (|| -> SResult<Value> {
        std::fs::write(target.join("README.md"), format!("# {name}\n"))
            .map_err(|e| bad(&format!("Папку проекта создать нельзя: {}", io_kind(&e))))?;
        let g = |args: &[&str]| mgr.git.run(&target, args).map_err(|e| bad(&e.0));
        g(&["init", "-q", "-b", "main"])?;
        g(&["add", "-A"])?;
        g(&[
            "-c",
            "user.name=BlackFox",
            "-c",
            "user.email=studio@blackfox.local",
            "commit",
            "-qm",
            "Начало проекта",
        ])?;
        mgr.add_workspace(Some(&json!(target.to_string_lossy())), Some(&json!(name)))
            .map_err(|e| bad(&e.0))
    })();
    if made.is_err() {
        remove_tree(&target);
    }
    made
}

fn io_kind(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => "PermissionError",
        std::io::ErrorKind::AlreadyExists => "FileExistsError",
        std::io::ErrorKind::NotFound => "FileNotFoundError",
        _ => "OSError",
    }
}

/// `_studio_repo_place`: правила validate_root до создания папки — отказ не оставит репозиторий в запрещённом месте.
fn repo_place(target: &std::path::Path, workspaces: usize) -> SResult<()> {
    // как Path.resolve(strict=False): существующая часть пути раскрывается, остальное дописывается
    let mut real = target.to_path_buf();
    let mut tail = vec![];
    while !real.exists() {
        match (real.file_name().map(|n| n.to_os_string()), real.parent()) {
            (Some(n), Some(p)) => {
                tail.push(n);
                real = p.to_path_buf();
            }
            _ => break,
        }
    }
    let mut real = crate::code_ws::canon(&real).unwrap_or(real);
    for n in tail.into_iter().rev() {
        real.push(n);
    }
    let names: Vec<String> = real
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(n.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .map(|h| crate::code_ws::canon(&h).unwrap_or(h));
    let home_hit = home
        .as_ref()
        .is_some_and(|h| real == *h || (h.starts_with(&real) && *h != real));
    if names.len() < 2
        || names
            .first()
            .is_some_and(|n| crate::code_ws::FORBIDDEN_ROOTS.contains(&n.as_str()))
        || home_hit
        || names
            .iter()
            .any(|n| matches!(n.as_str(), ".ssh" | ".gnupg" | "appdata"))
    {
        return Err(bad(
            "Папка слишком широкая или системная: выберите папку проектов",
        ));
    }
    if workspaces >= 20 {
        return Err(bad("Слишком много рабочих папок (максимум 20)"));
    }
    Ok(())
}

/// Объекты git на Windows только для чтения: снять атрибут перед удалением.
fn remove_tree(path: &std::path::Path) {
    fn writable(p: &std::path::Path) {
        if let Ok(rd) = std::fs::read_dir(p) {
            for e in rd.flatten() {
                let ep = e.path();
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    writable(&ep);
                } else if let Ok(m) = std::fs::metadata(&ep) {
                    let mut perm = m.permissions();
                    #[allow(clippy::permissions_set_readonly_false)]
                    perm.set_readonly(false);
                    let _ = std::fs::set_permissions(&ep, perm);
                }
            }
        }
    }
    writable(path);
    let _ = std::fs::remove_dir_all(path);
}

fn attach_repo(app: &App, path: &str) -> SResult<Value> {
    let mgr = crate::code_mgr::manager(app);
    let wanted = PathBuf::from(path.trim().trim_matches('"'));
    if wanted.is_absolute() && wanted.exists() {
        let real = std::fs::canonicalize(&wanted).ok();
        for ws in mgr.workspaces() {
            if std::fs::canonicalize(sv(&ws, "path")).ok() == real {
                return Ok(ws);
            }
        }
    }
    mgr.add_workspace(Some(&json!(path)), None)
        .map_err(|e| bad(&e.to_string()))
}

fn require_idle_project(studio: &Studio, owner: &str, pid: &str) -> SResult<()> {
    if studio
        .running()
        .values()
        .any(|t| t.owner == owner && sv(&t.chat(), "project_id") == pid)
    {
        return Err(err("В проекте идёт работа: сначала остановите её", 409));
    }
    Ok(())
}

fn project_create(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let clean = clean_project(studio, app, body, ctx, &json!({}))?;
    Ok(json!({"project": studio.store.project_save(&ctx.owner(), "", &clean, false)?}))
}

fn project_update(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, pid) = (ctx.owner(), str_of(body, "id"));
    let current = studio.store.project(&owner, &pid)?;
    if body.get("isolation") == Some(&json!("direct"))
        && sv(&current, "isolation") != "direct"
        && ctx.need() != "stepup"
    {
        return Err(err("stepup_required", 403));
    }
    {
        let _g = studio.big_lock();
        require_idle_project(studio, &owner, &pid)?;
    }
    let clean = clean_project(studio, app, body, ctx, &current)?;
    let _g = studio.big_lock();
    require_idle_project(studio, &owner, &pid)?;
    let before = studio.store.project(&owner, &pid)?;
    let moved = ["isolation", "path", "ws_id"]
        .iter()
        .any(|k| clean.get(*k) != before.get(*k));
    Ok(json!({"project": studio.store.project_save(&owner, &pid, &clean, moved)?}))
}

fn project_delete(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, pid) = (ctx.owner(), str_of(body, "id"));
    let _g = studio.big_lock();
    require_idle_project(studio, &owner, &pid)?;
    studio.store.project_delete(&owner, &pid)?;
    Ok(json!({"status": "ok"}))
}

// ---- чаты ---------------------------------------------------------------------------------------------------------

fn default_team(studio: &Studio, app: &App, ctx: &SCtx, settings: &Value) -> Value {
    if truthy(settings.get("team")) {
        return settings["team"].clone();
    }
    let ready: Vec<Value> = model_list(studio, app, ctx)
        .into_iter()
        .filter(|m| truthy(m.get("ready")))
        .collect();
    let Some(first) = ready.first() else {
        return json!({"participants": [], "links": []});
    };
    json!({"participants": [{"id": &crate::util::uuid_hex()[..8], "engine": first["engine"], "model": first["model"], "name": first["name"],
        "effort": "", "role": "", "x": 0.5, "y": 0.4}], "links": []})
}

fn room_flow(studio: &Studio, app: &App, seats: &[Value], ctx: &SCtx) -> SResult<Value> {
    let ids: Vec<String> = seats.iter().map(|s| sv(s, "id")).collect();
    let mut links = vec![];
    for (n, src) in ids.iter().enumerate() {
        for dst in &ids[n + 1..] {
            links.push(json!([src, dst]));
        }
    }
    let loops: Vec<Value> = links.iter().map(|l| json!([l[1], l[0]])).collect();
    let plan = json!({"id": "room", "name": "Комната", "rounds": 2, "carry": "links",
        "note": "Ответь участникам общей беседы. Учитывай их реплики и добавь свою мысль."});
    clean_flow(
        &json!({"participants": seats, "links": links, "loops": loops, "branches": [plan]}),
        &json!({}),
        &allowed_engine(studio, app, ctx),
    )
}

fn chat_create(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, pid) = (ctx.owner(), str_of(body, "project_id"));
    if body.get("room") == Some(&json!(true)) {
        let mut chat = room_flow(studio, app, &[], ctx)?;
        chat["room"] = json!(true);
        chat["mode"] = json!("chat");
        return Ok(json!({"chat": studio.store.chat_create(&owner, "", "Групповой чат", &chat)?}));
    }
    let settings = settings_of(studio, &owner)?;
    let project = if pid.is_empty() {
        json!({})
    } else {
        studio.store.project(&owner, &pid)?
    };
    let mut flow = if truthy(project.get("participants")) {
        project.clone()
    } else {
        default_team(studio, app, ctx, &settings)
    };
    if truthy(body.get("participants")) {
        let mut b = body.clone();
        b["links"] = if truthy(body.get("links")) {
            body["links"].clone()
        } else {
            json!([])
        };
        flow = clean_flow(&b, &json!({}), &allowed_engine(studio, app, ctx))?;
    }
    let modes = mode_ids(ctx);
    let mode = if truthy(project.get("mode")) {
        sv(&project, "mode")
    } else {
        sv(&settings, "mode")
    };
    let mut chat = json!({});
    for k in FLOW_FIELDS {
        if let Some(v) = flow.get(k) {
            chat[k] = v.clone();
        }
    }
    chat["mode"] = json!(if modes.contains(&mode) {
        mode
    } else {
        "chat".into()
    });
    chat["computer_node"] = json!("");
    chat["session_id"] = json!("");
    chat["always_allow"] = json!([]);
    chat["disabled_servers"] = json!([]);
    let title = if truthy(body.get("title")) {
        body["title"].clone()
    } else {
        json!("Новый чат")
    };
    Ok(
        json!({"chat": studio.store.chat_create(&owner, &pid, &text_field(&title, "title", 200, false)?, &chat)?}),
    )
}

fn signal_stop(t: &Turn) {
    t.cancel();
    t.set_status("останавливается");
}

fn room_member(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, cid) = (ctx.owner(), str_of(body, "chat_id"));
    let _g = studio.big_lock();
    let mut chat = studio.store.chat(&owner, &cid)?;
    if !truthy(chat.get("room")) {
        return Err(bad("Выберите групповой чат"));
    }
    let before: Vec<Value> = chat["participants"].as_array().cloned().unwrap_or_default();
    let mut seats = before.clone();
    if let Some(r) = body.get("remove") {
        seats.retain(|s| s.get("id") != Some(r));
    } else {
        let key = (
            body.get("engine").cloned().unwrap_or(Value::Null),
            json!(str_of(body, "model")),
        );
        let model = model_list(studio, app, ctx)
            .into_iter()
            .find(|m| (m["engine"].clone(), m["model"].clone()) == key && truthy(m.get("ready")));
        let Some(model) = model else {
            return Err(err("Модель недоступна", 403));
        };
        if !seats
            .iter()
            .any(|s| (s["engine"].clone(), s["model"].clone()) == key)
        {
            if seats.len() >= 6 {
                return Err(bad("В комнате может быть до шести моделей"));
            }
            seats.push(
                json!({"id": &crate::util::uuid_hex()[..12], "engine": key.0, "model": key.1,
                "name": sv(&model, "name").chars().take(80).collect::<String>()}),
            );
        }
    }
    if seats != before {
        let flow = room_flow(studio, app, &seats, ctx)?;
        if let Some(t) = studio.running().get(&cid).cloned() {
            let job = t.job_id();
            if !job.is_empty() {
                let _ =
                    studio
                        .queue
                        .state(&job, &t.id(), "stopping", "Состав комнаты изменён", true);
            }
            signal_stop(&t);
        }
        chat = studio
            .store
            .chat_update(&owner, &cid, None, None, &obj(&flow))?;
        studio.store.write(|w| {
            for job in super::queue::chat_jobs(w, &cid)? {
                if s(&job, "state") == "queued" {
                    studio.queue.pause(
                        w,
                        &job,
                        "changed",
                        "Состав комнаты изменился. Проверьте участников.",
                    )?;
                }
            }
            Ok(())
        })?;
        studio.queue.bump();
    }
    Ok(json!({"chat": chat}))
}

fn clean_options(
    studio: &Studio,
    app: &App,
    body: &Value,
    ctx: &SCtx,
    current: &Value,
) -> SResult<Map<String, Value>> {
    let mut fields = Map::new();
    if truthy(current.get("room"))
        && FLOW_FIELDS
            .iter()
            .chain(["mode", "computer_node"].iter())
            .any(|k| has(body, k))
    {
        return Err(bad("Состав группового чата меняется на схеме комнаты"));
    }
    if FLOW_FIELDS.iter().any(|k| has(body, k)) {
        fields.extend(obj(&clean_flow(
            body,
            current,
            &allowed_engine(studio, app, ctx),
        )?));
    }
    if let Some(m) = body.get("mode") {
        if !m
            .as_str()
            .is_some_and(|m| mode_ids(ctx).iter().any(|x| x == m))
        {
            return Err(err("Этот режим недоступен вашей роли", 403));
        }
        fields.insert("mode".into(), m.clone());
    }
    if has(body, "computer_node") {
        let node = str_of(body, "computer_node");
        if !node.is_empty() && !is_super(&ctx.role()) {
            return Err(err(
                "Управление компьютером доступно только супер-админу",
                403,
            ));
        }
        if !node.is_empty() && !super::computer::node_enabled(app, &node) {
            return Err(bad("Управление компьютером на этом узле выключено"));
        }
        fields.insert("computer_node".into(), json!(node));
    }
    if let Some(name) = body.get("agent_skill") {
        let Some(name) = name.as_str().filter(|n| n.chars().count() <= 130) else {
            return Err(bad("Некорректное имя агента"));
        };
        if !name.is_empty() {
            if !is_super(&ctx.role()) {
                return Err(err("Агенты доступны только супер-админу", 403));
            }
            let off = project_off(studio, ctx, current)?;
            let row = studio.registry.find(name);
            if !row
                .as_ref()
                .is_some_and(|r| truthy(r.get("pin")) && truthy(r.get("enabled")))
                || off.iter().any(|x| x == name)
            {
                return Err(bad("Такого агента нет или он выключен"));
            }
        }
        fields.insert("agent_skill".into(), json!(name));
    }
    if let Some(rows) = body.get("addons") {
        let ok = rows.as_array().is_some_and(|a| {
            a.len() <= MAX_ADDONS
                && a.iter().all(|x| {
                    x.as_str()
                        .is_some_and(|x| !x.is_empty() && x.chars().count() <= 130)
                })
        });
        if !ok {
            return Err(bad(&format!("Дополнений к чату — до {MAX_ADDONS}")));
        }
        let mut list: Vec<String> = vec![];
        for x in rows.as_array().unwrap() {
            let x = py_str(x);
            if !list.contains(&x) {
                list.push(x);
            }
        }
        if !list.is_empty() {
            if !is_super(&ctx.role()) {
                return Err(err("Дополнения доступны только супер-админу", 403));
            }
            let off = project_off(studio, ctx, current)?;
            for name in &list {
                let row = studio.registry.find(name);
                let good = row.as_ref().is_some_and(|r| {
                    truthy(r.get("addon")) && !truthy(r.get("pin")) && truthy(r.get("enabled"))
                });
                if !good || off.contains(name) {
                    return Err(bad(&format!(
                        "Такого дополнения нет или оно выключено: {}",
                        name.chars().take(60).collect::<String>()
                    )));
                }
            }
        }
        fields.insert("addons".into(), json!(list));
    }
    if let Some(v) = body.get("no_memory") {
        fields.insert("no_memory".into(), json!(v == &json!(true)));
    }
    if let Some(rows) = body.get("pinned_files") {
        let Some(rows) = rows.as_array().filter(|a| a.len() <= MAX_PINNED) else {
            return Err(bad(&format!("Закрепить можно до {MAX_PINNED} файлов")));
        };
        let mut ids: Vec<String> = vec![];
        for x in rows {
            let id = if x.is_object() {
                py_str(x.get("id").unwrap_or(&Value::Null))
            } else {
                py_str(x)
            };
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let metas = if ids.is_empty() {
            vec![]
        } else {
            resolve_files(app, &json!(ids), ctx)?
        };
        let rows: Vec<Value> = metas
            .iter()
            .map(|m| json!({"id": m.get("id"), "name": m.get("name"), "size": m.get("size"), "kind": m.get("kind")}))
            .collect();
        fields.insert("pinned_files".into(), json!(rows));
    }
    if let Some(rows) = body.get("disabled_servers") {
        let ok = rows
            .as_array()
            .is_some_and(|a| a.len() <= 100 && a.iter().all(|x| x.as_str().is_some_and(server_ok)));
        if !ok {
            return Err(bad("Некорректный список коннекторов"));
        }
        fields.insert("disabled_servers".into(), rows.clone());
    }
    if let Some(rows) = body.get("always_allow") {
        let ok = rows.as_array().is_some_and(|a| {
            a.len() <= 50
                && a.iter()
                    .all(|x| x.as_str().is_some_and(|x| x.chars().count() <= 160))
        });
        if !ok {
            return Err(bad("Некорректный список разрешений"));
        }
        if super::widens_rules(Some(rows), current) && ctx.need() != "stepup" {
            return Err(err("stepup_required", 403));
        }
        fields.insert("always_allow".into(), rows.clone());
    }
    Ok(fields)
}

fn project_off(studio: &Studio, ctx: &SCtx, chat: &Value) -> SResult<Vec<String>> {
    let pid = sv(chat, "project_id");
    if pid.is_empty() {
        return Ok(vec![]);
    }
    let p = studio.store.project(&ctx.owner(), &pid)?;
    Ok(p["disabled_skills"]
        .as_array()
        .map(|a| a.iter().map(py_str).collect())
        .unwrap_or_default())
}

fn chat_update(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, cid) = (ctx.owner(), str_of(body, "id"));
    let title = match body.get("title") {
        Some(t) => Some(text_field(t, "title", 200, false)?),
        None => None,
    };
    let _g = studio.big_lock();
    let current = studio.store.chat(&owner, &cid)?;
    let mut project_id = None;
    if has(body, "project_id") {
        let pid = str_of(body, "project_id");
        if !pid.is_empty() {
            studio.store.project(&owner, &pid)?;
        }
        if pid != sv(&current, "project_id") {
            if studio.running().contains_key(&cid) {
                return Err(err("В этом чате идёт работа: сначала остановите её", 409));
            }
            if truthy(current.get("session_id")) {
                return Err(err(
                    "Чат уже работает в ветке своего проекта: создайте новый чат",
                    409,
                ));
            }
        }
        if studio.enters_direct(&owner, &current, body)? && ctx.need() != "stepup" {
            return Err(err("stepup_required", 403));
        }
        project_id = Some(pid);
    }
    let mut fields = clean_options(studio, app, body, ctx, &current)?;
    if project_id
        .as_ref()
        .is_some_and(|p| *p != sv(&current, "project_id"))
    {
        fields.insert("always_allow".into(), json!([]));
    }
    Ok(
        json!({"chat": studio.store.chat_update(&owner, &cid, title.as_deref(), project_id.as_deref(), &fields)?}),
    )
}

fn team_save(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let owner = ctx.owner();
    let team = clean_flow(body, &json!({}), &allowed_engine(studio, app, ctx))?;
    let _g = studio.big_lock();
    let mut settings = settings_of(studio, &owner)?;
    settings["team"] = team;
    Ok(json!({"settings": studio.store.settings_save(&owner, &settings)?}))
}

fn flow_save(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let owner = ctx.owner();
    let name = text_field(body.get("name").unwrap_or(&Value::Null), "name", 60, false)?;
    let flow = clean_flow(body, &json!({}), &allowed_engine(studio, app, ctx))?;
    let _g = studio.big_lock();
    let mut settings = settings_of(studio, &owner)?;
    let mut rows: Vec<Value> = settings["flows"].as_array().cloned().unwrap_or_default();
    let old = rows.iter().position(|x| sv(x, "name") == name);
    if old.is_none() && rows.len() >= MAX_FLOWS {
        return Err(bad(&format!("В библиотеке до {MAX_FLOWS} режимов")));
    }
    let mut row = flow;
    row["id"] = match old {
        Some(n) => rows[n]["id"].clone(),
        None => json!(&crate::util::uuid_hex()[..8]),
    };
    row["name"] = json!(name);
    match old {
        Some(n) => rows[n] = row,
        None => rows.push(row),
    }
    settings["flows"] = json!(rows);
    Ok(json!({"settings": studio.store.settings_save(&owner, &settings)?}))
}

fn flow_delete(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, fid) = (ctx.owner(), str_of(body, "id"));
    let _g = studio.big_lock();
    let mut settings = settings_of(studio, &owner)?;
    let rows: Vec<Value> = settings["flows"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|x| sv(x, "id") != fid)
        .collect();
    settings["flows"] = json!(rows);
    Ok(json!({"settings": studio.store.settings_save(&owner, &settings)?}))
}

fn chat_delete(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let cid = str_of(body, "id");
    let chat = {
        let _g = studio.big_lock();
        let chat = studio.store.chat(&ctx.owner(), &cid)?;
        if studio.running().contains_key(&cid) {
            return Err(err("Сначала остановите работу чата", 409));
        }
        studio.store.chat_delete(&ctx.owner(), &cid)?;
        studio.team.forget(&ctx.owner(), &cid)?;
        if let Some(app) = crate::app::global() {
            super::evidence::cleanup(studio, &app, false);
        }
        chat
    };
    studio.queue.bump();
    if !cid.is_empty() && !cid.contains(['/', '\\', '.']) {
        for folder in ["attachments", "scratch"] {
            let _ = std::fs::remove_dir_all(studio.root.join(folder).join(&cid));
        }
    }
    lk(&studio.screens).remove(&cid);
    lk(&studio.last).remove(&cid);
    Ok(json!({"status": "ok", "session_id": sv(&chat, "session_id")}))
}

fn rewind(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, cid, iid) = (
        ctx.owner(),
        str_of(body, "chat_id"),
        str_of(body, "item_id"),
    );
    let item = {
        let _g = studio.big_lock();
        if studio.running().contains_key(&cid) {
            return Err(err("Сначала остановите работу чата", 409));
        }
        let item = studio.store.rewind(&owner, &cid, &iid)?;
        lk(&studio.last).remove(&cid);
        let mut fields = Map::new();
        fields.insert("todo".into(), json!([]));
        let compact = studio
            .store
            .chat(&owner, &cid)?
            .get("compact")
            .cloned()
            .unwrap_or(Value::Null);
        if compact.is_object() && compact["upto"].as_i64().unwrap_or(0) >= i(&item, "seq") {
            fields.insert("compact".into(), Value::Null);
        }
        studio
            .store
            .chat_update(&owner, &cid, None, None, &fields)?;
        item
    };
    Ok(
        json!({"text": item.get("text").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!("")),
        "files": item.get("files").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!([])), "removed": item["removed"],
        "chat": studio.store.chat(&owner, &cid)?}),
    )
}

/// Сжать контекст чата сейчас: старая часть разговора заменяется сводкой, свежий хвост остаётся дословно.
/// Идёт как ход без инструментов (виден в ленте, останавливается кнопкой Стоп). `off: true` — отменить сжатие.
fn compact(studio: &Arc<Studio>, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, cid) = (ctx.owner(), str_of(body, "chat_id"));
    let g = studio.big_lock();
    let chat = studio.store.chat(&owner, &cid)?;
    if studio.running().contains_key(&cid) {
        return Err(err("Сначала дождитесь конца работы или остановите её", 409));
    }
    if body.get("off") == Some(&json!(true)) {
        let mut f = Map::new();
        f.insert("compact".into(), Value::Null);
        return Ok(json!({"chat": studio.store.chat_update(&owner, &cid, None, None, &f)?}));
    }
    let rows = chat["participants"].as_array().cloned().unwrap_or_default();
    let Some(row) = rows.first().cloned() else {
        return Err(bad("В чате нет модели: сводку писать некому"));
    };
    let engine = sv(&row, "engine");
    if !allowed_engine(studio, app, ctx)(&engine) {
        return Err(err(
            &format!(
                "Эта модель вам недоступна: {}",
                engine.chars().take(90).collect::<String>()
            ),
            403,
        ));
    }
    if studio.running().len() >= MAX_RUNNING {
        return Err(err(
            &format!("Одновременно работает не больше {MAX_RUNNING} чатов"),
            429,
        ));
    }
    let project = if truthy(chat.get("project_id")) {
        studio.store.project(&owner, &sv(&chat, "project_id"))?
    } else {
        json!({})
    };
    let Some(app_arc) = crate::app::global() else {
        return Err(err("Хаб не готов", 503));
    };
    // Снимок в режиме «Разговор»: сводка не трогает рабочую папку, ветку и компьютер
    let mut snap = chat.clone();
    for (k, v) in [
        ("mode", json!("chat")),
        ("computer_node", json!("")),
        ("agent_skill", json!("")),
        ("addons", json!([])),
    ] {
        snap[k] = v;
    }
    let t = Arc::new(Turn::new(
        studio,
        app_arc,
        snap,
        project,
        ctx.clone(),
        "",
        vec![],
    ));
    studio.running().insert(cid.clone(), t.clone());
    drop(g);
    let (st, tt) = (studio.clone(), t.clone());
    std::thread::Builder::new()
        .name("studio-compact".into())
        .spawn(move || run_compact(st, tt, row))
        .map_err(|_| err("Не удалось запустить сжатие", 500))?;
    Ok(json!({"status": "started", "turn": t.id()}))
}

/// `run_compact`: сводка вручную (force) моделью первого участника.
fn run_compact(studio: Arc<Studio>, t: Arc<Turn>, row: Value) {
    let res = (|| -> SResult<()> {
        *lk(&t.settings) = settings_of(&studio, &t.owner)?;
        *lk(&t.cwd) = scratch(&studio, &t.cid).to_string_lossy().into_owned();
        t.set_status("сжимает контекст");
        let mut seat_row = row.clone();
        seat_row["sees"] = json!("all");
        let seat = turn::Seat::new(&studio, &t, &seat_row);
        let (budget, piece) = super::compact::history_budget(turn::limit_for(&t, &seat), 4000);
        let previous = super::compact::usable(&t.chat());
        let rows = t.store.transcript(
            &t.cid,
            &t.id(),
            previous.as_ref().map(super::compact::upto).unwrap_or(0),
        )?;
        let (tools, talk): (Vec<Value>, Vec<Value>) =
            rows.into_iter().partition(|r| sv(r, "kind") == "tool");
        let done = super::compact::compact_history(
            &studio,
            &t,
            &seat,
            &talk,
            &tools,
            budget,
            piece,
            previous.as_ref(),
            true,
        );
        if done.is_none() && !t.stopped() {
            t.notice(
                "Сжимать пока нечего: в несжатой части разговора меньше двух обменов репликами",
            );
        }
        Ok(())
    })();
    if let Err(e) = res {
        t.error(&e.msg);
    }
    t.finished.store(true, std::sync::atomic::Ordering::Relaxed);
    let _g = studio.big_lock();
    studio.running().remove(&t.cid);
    lk(&studio.last).insert(t.cid.clone(), json!({"seats": {}, "flows": {}}));
}

// ---- шаблоны оркестратора (studio_templates.py, models_info.py) ----

fn ready_models(studio: &Studio, app: &App, ctx: &SCtx) -> Vec<Value> {
    model_list(studio, app, ctx)
        .into_iter()
        .filter(|m| truthy(m.get("ready")))
        .collect()
}

fn orch_catalog(studio: &Studio, app: &App, ctx: &SCtx) -> SResult<Value> {
    let settings = Value::Object(studio.store.settings(&ctx.owner())?);
    let models = super::templates::describe(&ready_models(studio, app, ctx));
    let recommendations = super::templates::recommend(&models);
    Ok(
        json!({"templates": super::templates::catalog(&settings), "models": models, "recommendations": recommendations, "needs": super::templates::need_names(), "duties": super::templates::duty_names(),
        "as_of": super::templates::AS_OF}),
    )
}

/// Правка `settings.orch_templates` под локом Студии. -> {templates, template}.
fn orch_store(
    studio: &Studio,
    ctx: &SCtx,
    f: impl FnOnce(&Value) -> SResult<(Value, Value)>,
) -> SResult<Value> {
    let owner = ctx.owner();
    let _g = studio.big_lock();
    let mut settings = settings_of(studio, &owner)?;
    let (st, extra) = f(&settings)?;
    settings["orch_templates"] = st;
    let saved = studio.store.settings_save(&owner, &settings)?;
    Ok(json!({"templates": super::templates::catalog(&saved), "template": extra}))
}

/// Шаблон -> схема чата (participants с duty и orch) из доступных этой роли моделей.
fn orch_apply(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let tid = str_of(body, "id");
    let settings = Value::Object(studio.store.settings(&ctx.owner())?);
    let Some(tpl) = super::templates::catalog(&settings)
        .into_iter()
        .find(|t| sv(t, "id") == tid)
    else {
        return Err(err("Шаблон не найден", 404));
    };
    let (seats, mode, notes) = super::templates::resolve(&tpl, &ready_models(studio, app, ctx))?;
    // Схему в чат кладёт обычный chat_update/chat_create: там все проверки (идущий ход, права на модели, MAX_RUNS)
    Ok(
        json!({"participants": seats, "orch": mode, "notes": notes, "template": {"id": tpl["id"], "name": tpl["name"]}}),
    )
}

fn poll(studio: &Arc<Studio>, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, cid) = (ctx.owner(), str_of(body, "chat_id"));
    let (items, rev) =
        studio
            .store
            .items(&owner, &cid, body.get("after").unwrap_or(&json!(0)), 400)?;
    queue_kick(studio, app, &cid, Some(ctx));
    let (turn, others) = {
        let run = studio.running();
        let turn = run.get(&cid).cloned();
        let others: Vec<Value> = run
            .iter()
            .filter(|(_, t)| t.owner == owner)
            .map(|(k, t)| json!({"id": k, "status": t.status()}))
            .collect();
        (turn, others)
    };
    let state = match &turn {
        Some(t) => {
            json!({"seats": Value::Object(lk(&t.seats).clone()), "flows": Value::Object(lk(&t.flows).clone()), "rounds": Value::Object(lk(&t.rounds).clone())})
        }
        None => lk(&studio.last)
            .get(&cid)
            .cloned()
            .unwrap_or(json!({"seats": {}, "flows": {}})),
    };
    let screen_at = lk(&studio.screens)
        .get(&cid)
        .and_then(|x| x.get("at").cloned())
        .unwrap_or(json!(0));
    Ok(
        json!({"items": items, "rev": rev, "running": turn.is_some(), "status": turn.as_ref().map(|t| t.status()).unwrap_or_default(),
        "seats": state.get("seats").cloned().unwrap_or(json!({})), "flows": state.get("flows").cloned().unwrap_or(json!({})),
        "rounds": state.get("rounds").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({})), "running_chats": others,
        "chat": studio.store.chat(&owner, &cid)?, "screen_at": screen_at,
        "queue": studio.queue.snapshot(&owner, &cid, body.get("event_after").unwrap_or(&json!(0)))?, "browser_at": crate::browser::last_at(app, &cid)}),
    )
}

// ---- ход ----------------------------------------------------------------------------------------------------------

fn send(studio: &Arc<Studio>, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    if has(body, "command_id") {
        return queue_submit(studio, app, body, ctx);
    }
    let cid = str_of(body, "chat_id");
    studio.store.chat(&ctx.owner(), &cid)?;
    let queued = studio.store.read(|r| {
        Ok(super::queue::paused(r, &cid)?
            || super::queue::chat_jobs(r, &cid)?
                .iter()
                .any(|j| s(j, "state") == "queued"))
    })?;
    if queued {
        return Err(err(
            "В чате есть серверная очередь. Проверьте её в «Чате ИИ».",
            409,
        ));
    }
    start_send(studio, app, body, ctx, None, None)
}

/// `act_send` из командной работы: тот же ход, что у сообщения, под уже взятым self.lock.
pub(super) fn team_send(
    studio: &Arc<Studio>,
    app: &App,
    body: &Value,
    ctx: &SCtx,
    guard: MutexGuard<'_, ()>,
) -> SResult<Value> {
    let cid = str_of(body, "chat_id");
    studio.store.chat(&ctx.owner(), &cid)?;
    let queued = studio.store.read(|r| {
        Ok(super::queue::paused(r, &cid)?
            || super::queue::chat_jobs(r, &cid)?
                .iter()
                .any(|j| s(j, "state") == "queued"))
    })?;
    if queued {
        return Err(err(
            "В чате есть серверная очередь. Проверьте её в «Чате ИИ».",
            409,
        ));
    }
    start_send(studio, app, body, ctx, None, Some(guard))
}

/// `_start_send`. guard — уже взятый self.lock (вызов из queue_kick).
fn start_send(
    studio: &Arc<Studio>,
    app: &App,
    body: &Value,
    ctx: &SCtx,
    queued: Option<(String, String)>,
    guard: Option<MutexGuard<'_, ()>>,
) -> SResult<Value> {
    let (owner, cid) = (ctx.owner(), str_of(body, "chat_id"));
    let mut chat = studio.store.chat(&owner, &cid)?;
    if has(body, "always_allow") {
        return Err(bad(
            "Правила «разрешать всегда» меняются только через chat_update",
        ));
    }
    let panel = ctx.v.get("agent_panel").filter(|p| p.is_object()).cloned();
    let mut fields = clean_options(studio, app, body, ctx, &chat)?;
    if panel.is_some() {
        fields = obj(&json!({"mode": "chat", "computer_node": "", "no_memory": true}));
    }
    let mut wanted = chat.clone();
    for (k, v) in &fields {
        wanted[k] = v.clone();
    }
    require_stepup(&wanted, ctx)?;
    let file_mode = sv(&wanted, "mode") == FILE_MODE && !ctx.flag("_team_run");
    let text = text_field(
        body.get("text").unwrap_or(&Value::Null),
        "text",
        MAX_TEXT,
        file_mode || truthy(body.get("files")),
    )?;
    let jobs = if file_mode {
        file_jobs(studio, app, &wanted, body, ctx)?
    } else {
        Map::new()
    };
    // Панель агента: задание единственной модели с файловой областью панели (scope — проверенный путь или null)
    let mut paths: Vec<String> = vec![];
    if let Some(p) = &panel {
        let rows = wanted["participants"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if rows.len() != 1 || sv(&wanted, "agent_skill") != sv(p, "skill") {
            return Err(err("Чат не относится к агенту", 403));
        }
        if let Some(target) = p
            .get("scope")
            .and_then(Value::as_str)
            .filter(|x| !x.is_empty())
        {
            paths.push(target.to_string());
        }
    }
    if !file_mode && (has(body, "file_jobs") || has(body, "claude_code")) {
        return Err(bad(
            "Задания моделей доступны в режиме «Параллельная работа»",
        ));
    }
    // Разрешения связаны с проверенным снимком участников: параллельное обновление чата не меняет цели хода
    paths.extend(
        jobs.values()
            .filter_map(|j| j.get("scope").and_then(Value::as_str))
            .map(str::to_string),
    );
    if !fields.is_empty() {
        let saved = studio
            .store
            .chat_update(&owner, &cid, None, None, &fields)?;
        chat = saved;
        if file_mode {
            chat["mode"] = wanted["mode"].clone();
            chat["participants"] = wanted["participants"].clone();
        }
        require_stepup(&chat, ctx)?;
    }
    let rows: Vec<Value> = chat["participants"].as_array().cloned().unwrap_or_default();
    if truthy(chat.get("room")) && rows.len() < 2 {
        return Err(bad("Добавьте в комнату хотя бы две модели"));
    }
    if rows.is_empty() {
        return Err(bad("Добавьте в схему чата хотя бы одну модель"));
    }
    let allowed = allowed_engine(studio, app, ctx);
    if let Some(r) = rows.iter().map(|r| sv(r, "engine")).find(|e| !allowed(e)) {
        return Err(err(
            &format!(
                "Эта модель вам недоступна: {}",
                r.chars().take(90).collect::<String>()
            ),
            403,
        ));
    }
    if !mode_ids(ctx).contains(&sv(&chat, "mode")) {
        return Err(err("Этот режим недоступен вашей роли", 403));
    }
    let mut files = if panel.is_some() {
        vec![]
    } else {
        resolve_files(
            app,
            body.get("files")
                .filter(|v| truthy(Some(v)))
                .unwrap_or(&json!([])),
            ctx,
        )?
    };
    if files.len() > MAX_FILES {
        return Err(bad(&format!("Не больше {MAX_FILES} файлов в сообщении")));
    }
    let sent = files.clone();
    if panel.is_none() {
        let have: HashSet<String> = files.iter().map(|f| sv(f, "id")).collect();
        files.extend(
            pinned(app, &chat, ctx)
                .into_iter()
                .filter(|m| !have.contains(&sv(m, "id"))),
        );
    }
    let g = guard.unwrap_or_else(|| studio.big_lock());
    let fresh = studio.store.chat(&owner, &cid)?;
    if truthy(chat.get("room")) && fresh["participants"] != json!(rows) {
        return Err(err(
            "Состав комнаты изменился: отправьте сообщение ещё раз",
            409,
        ));
    }
    if fresh.get("project_id") != chat.get("project_id") {
        return Err(err(
            "Чат перенесён в другой проект: отправьте сообщение ещё раз",
            409,
        ));
    }
    chat["session_id"] = json!(sv(&fresh, "session_id"));
    if let Some(p) = &panel {
        if sv(&fresh, "agent_skill") != sv(p, "skill") {
            return Err(err("Чат не относится к агенту", 403));
        }
    }
    let project = if truthy(chat.get("project_id")) {
        studio.store.project(&owner, &sv(&chat, "project_id"))?
    } else {
        json!({})
    };
    {
        let run = studio.running();
        if run.contains_key(&cid) {
            return Err(err("В этом чате уже идёт работа", 409));
        }
        if run.len() >= MAX_RUNNING {
            return Err(err(
                &format!("Одновременно работает не больше {MAX_RUNNING} чатов"),
                429,
            ));
        }
        if !is_super(&ctx.role())
            && run.values().filter(|x| !is_super(&x.role)).count() >= ADMIN_RUNNING
        {
            return Err(err(
                &format!("Одновременно работает не больше {ADMIN_RUNNING} чатов обычных админов"),
                429,
            ));
        }
    }
    if turn_risky(&chat) || panel.is_some() {
        gate(app, ctx, "studio_turn", json!({"chat": cid}))?;
    }
    {
        let busy = lk(&studio.busy_paths);
        let taken = paths.iter().any(|p| {
            busy.iter()
                .any(|o| super::scope::overlaps(std::path::Path::new(p), std::path::Path::new(o)))
        });
        if taken {
            return Err(err("С этим путём уже работает другой чат", 409));
        }
    }
    let Some(app_arc) = crate::app::global() else {
        return Err(err("Хаб не готов", 503));
    };
    let mut turn_obj = Turn::new(
        studio,
        app_arc,
        chat.clone(),
        project,
        ctx.clone(),
        &text,
        files.clone(),
    );
    turn_obj.busy_paths = paths.clone();
    if file_mode {
        turn_obj.file_jobs = std::sync::Mutex::new(jobs.clone());
        if truthy(body.get("claude_code")) {
            let code = body["claude_code"].as_str().unwrap_or("");
            studio
                .bridge
                .start(code, &owner, &cid, &bridge_seats(&rows, Some(&jobs)))
                .map_err(|e| err(&e.0, 409))?;
            turn_obj.bridge_code = code.to_string();
        }
    }
    if let Some(p) = &panel {
        // Задание панели: текст сообщения и её область, запись уже разрешена владельцем (DevAdmin выбрал папку)
        let pid = wanted["participants"][0]["id"].clone();
        lk(&turn_obj.file_jobs).insert(
            crate::util::py_str(&pid),
            json!({"task": text, "scope": p.get("scope").cloned().unwrap_or(Value::Null), "full_access": true}),
        );
    }
    if queued.is_some() {
        turn_obj.managed_grants = body.get("_managed_snapshot").cloned().unwrap_or(json!({}));
    }
    let t = Arc::new(turn_obj);
    lk(&studio.busy_paths).extend(paths.iter().cloned());
    if let Some((job, attempt)) = &queued {
        t.set_queued(job, attempt);
    }
    studio.running().insert(cid.clone(), t.clone());
    drop(g);
    let summary = if text.is_empty() && file_mode {
        format!("Задания для {} моделей", jobs.len())
    } else {
        text.clone()
    };
    let started = (|| -> SResult<()> {
        let mut body_item = json!({"text": summary,
            "files": sent.iter().map(|f| json!({"id": f.get("id"), "name": f.get("name"), "size": f.get("size"), "kind": f.get("kind")})).collect::<Vec<_>>(),
            "voice": body.get("voice") == Some(&json!(true)), "pinned": files.len() - sent.len()});
        if truthy(chat.get("room")) {
            body_item["author_name"] = json!(if t.who.is_empty() {
                "Пользователь".to_string()
            } else {
                t.who.clone()
            });
        }
        t.add("user", body_item)?;
        let title = sv(&chat, "title");
        if (title == "Новый чат" || (truthy(chat.get("room")) && title == "Групповой чат"))
            && !summary.is_empty()
        {
            let short: String = summary
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(60)
                .collect();
            t.update_chat(json!({"title": short}))?;
        }
        if let Some((job, attempt)) = &queued {
            studio.queue.state(job, attempt, "running", "", false)?;
        }
        Ok(())
    })();
    if let Err(e) = started {
        let _g = studio.big_lock();
        studio.running().remove(&cid);
        let mut busy = lk(&studio.busy_paths);
        for p in &paths {
            busy.remove(p);
        }
        drop(busy);
        if !t.bridge_code.is_empty() {
            if let Err(e) = studio.bridge.finish(&t.bridge_code) {
                eprintln!("[!] studio bridge finish: {}", e.0);
            }
        }
        return Err(e);
    }
    let (s2, t2) = (studio.clone(), t.clone());
    std::thread::Builder::new()
        .name("studio-turn".into())
        .spawn(move || turn::run_turn(s2, t2))
        .map_err(|e| err(&format!("Ошибка диска: {:?}", e.kind()), 500))?;
    app.audit(
        "studio_turn",
        &ctx.get("ip"),
        &format!(
            "{cid}: {} моделей, {} симв.",
            if file_mode { jobs.len() } else { rows.len() },
            text.chars().count()
        ),
        &ctx.role(),
    );
    Ok(json!({"status": "started", "turn": t.id()}))
}

/// `file_jobs`: задания моделей «Параллельной работы» -> {pid: {task, scope: проверенный путь | null, full_access}}.
fn file_jobs(
    studio: &Studio,
    app: &App,
    chat: &Value,
    body: &Value,
    ctx: &SCtx,
) -> SResult<Map<String, Value>> {
    if !is_super(&ctx.role()) {
        return Err(err("Параллельные задания доступны владельцу хаба", 403));
    }
    let ids: HashSet<String> = chat["participants"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| py_str(&r["id"]))
        .collect();
    let jobs = body.get("file_jobs").and_then(Value::as_object);
    let Some(jobs) = jobs.filter(|j| !j.is_empty() && j.keys().all(|k| ids.contains(k))) else {
        return Err(bad("Укажите хотя бы одно задание для выбранных моделей"));
    };
    let mut protected = vec![app.base.clone(), app.web_dir.clone()];
    protected.push(
        studio
            .root
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| app.data_dir.clone()),
    );
    let mut clean = Map::new();
    for (key, job) in jobs {
        let fields_ok = job.as_object().is_some_and(|m| {
            m.keys()
                .all(|k| ["task", "path", "full_access"].contains(&k.as_str()))
        });
        if !fields_ok {
            return Err(bad("Некорректное задание модели"));
        }
        let task = text_field(
            job.get("task").unwrap_or(&Value::Null),
            "Задание модели",
            super::bridge::JOB_TEXT_LIMIT,
            false,
        )?;
        let path = job.get("path").cloned().unwrap_or(json!(""));
        let full = job.get("full_access").cloned().unwrap_or(json!(false));
        let (Some(path), Some(full)) = (path.as_str(), full.as_bool()) else {
            return Err(bad("Для полного доступа укажите путь к файлу или папке"));
        };
        if full && path.trim().is_empty() {
            return Err(bad("Для полного доступа укажите путь к файлу или папке"));
        }
        if full && ctx.role() != "dev_admin" {
            return Err(err(
                "Полный файловый доступ выдаёт владелец через вход DevAdmin",
                403,
            ));
        }
        let scope = if path.trim().is_empty() {
            Value::Null
        } else {
            let target = super::scope::file_scope(path, &protected, None).map_err(|e| bad(&e))?;
            json!(target.to_string_lossy())
        };
        clean.insert(
            key.clone(),
            json!({"task": task, "scope": scope, "full_access": full}),
        );
    }
    Ok(clean)
}

/// `bridge_seats`: места чата для обмена с Claude Code (с заданиями хода, если они есть).
fn bridge_seats(rows: &[Value], jobs: Option<&Map<String, Value>>) -> Value {
    Value::Array(
        rows.iter()
            .map(|r| {
                let id = py_str(&r["id"]);
                let name = if truthy(r.get("name")) {
                    r["name"].clone()
                } else {
                    r.get("engine").cloned().unwrap_or(Value::Null)
                };
                let mut seat = json!({"id": r["id"], "name": name});
                if let Some(job) = jobs.and_then(|j| j.get(&id)) {
                    seat["task"] = job["task"].clone();
                }
                seat
            })
            .collect(),
    )
}

/// `act_parallel_pair`: код связи чата с сессией Claude Code на 24 часа.
fn parallel_pair(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    if ctx.need() != "stepup" || !is_super(&ctx.role()) {
        return Err(err("Связь с Claude Code доступна владельцу", 403));
    }
    let cid = str_of(body, "chat_id");
    let _g = studio.big_lock();
    let chat = studio.store.chat(&ctx.owner(), &cid)?;
    if studio.running().contains_key(&cid) {
        return Err(err("Дождитесь окончания текущих заданий", 409));
    }
    let rows: Vec<Value> = chat["participants"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        return Err(bad("Выберите модели для этого чата"));
    }
    let code = studio
        .bridge
        .create(&ctx.owner(), &cid, &bridge_seats(&rows, None))
        .map_err(|e| err(&e.0, 503))?;
    Ok(json!({"code": code}))
}

/// `act_parallel_inbox`: задания, которые сессия Claude Code передала моделям чата.
fn parallel_inbox(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let cid = str_of(body, "chat_id");
    studio.store.chat(&ctx.owner(), &cid)?;
    let code = body.get("code").and_then(Value::as_str).unwrap_or("");
    studio
        .bridge
        .inbox(code, &ctx.owner(), &cid)
        .map_err(|e| err(&e.0, 404))
}

fn stop(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let cid = str_of(body, "chat_id");
    let mut turn = studio.running().get(&cid).cloned();
    if turn.as_ref().is_none_or(|t| t.owner != ctx.owner()) {
        turn = None;
        studio.store.chat(&ctx.owner(), &cid)?;
    }
    if let Some(t) = &turn {
        if !t.job_id().is_empty() {
            return Err(err("Обновите чат и остановите указанное поручение", 409));
        }
        signal_stop(t);
    }
    Ok(json!({"status": "ok", "running": turn.is_some()}))
}

fn approve(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    if truthy(body.get("job_id")) {
        return queue_approve(studio, body, ctx);
    }
    let cid = str_of(body, "chat_id");
    studio.store.chat(&ctx.owner(), &cid)?;
    let turn = studio.running().get(&cid).cloned();
    let rid = str_of(body, "request_id");
    if let Some(t) = turn.as_ref().filter(|t| t.ctx.flag("_team_run")) {
        // Подтверждение в командной работе — только инициатору задания с действующим повышением прав
        if ctx.need() != "stepup"
            || super::queue::actor(&ctx.v) != super::queue::actor(&t.ctx.v)
            || (t.ctx.has_guard() && !t.ctx.guard(app, "stepup"))
        {
            return Err(err(
                "Подтверждение доступно создателю задания с действующими правами",
                403,
            ));
        }
    }
    if turn.as_ref().is_some_and(|t| !t.job_id().is_empty()) {
        return Err(err(
            "Обновите карточку для подтверждения текущей попытки",
            409,
        ));
    }
    let allow = body.get("allow") == Some(&json!(true));
    let ok = turn.is_some_and(|t| {
        t.decide(&rid, allow, body.get("always") == Some(&json!(true)), None) == Some(true)
    });
    if !ok {
        return Err(err("Запрос уже не ожидает ответа", 404));
    }
    app.audit(
        if allow {
            "studio_approve"
        } else {
            "studio_deny"
        },
        &ctx.get("ip"),
        &format!("{cid} {rid}"),
        &ctx.role(),
    );
    Ok(json!({"status": "ok"}))
}

// ---- очередь ------------------------------------------------------------------------------------------------------

fn conflict(msg: &str) -> SErr {
    err(msg, 409)
}

fn queue_input(body: &Value, ctx: &SCtx, chat: &Value) -> SResult<Value> {
    let keys = [
        "action",
        "command_id",
        "chat_id",
        "text",
        "files",
        "voice",
        "file_jobs",
        "mode",
        "expected_actor",
    ];
    let extra = body
        .as_object()
        .is_some_and(|m| m.keys().any(|k| !keys.contains(&k.as_str())));
    if extra
        || body
            .get("mode")
            .is_some_and(|m| Some(m) != chat.get("mode"))
    {
        return Err(err(
            "Измените настройки чата перед постановкой поручения",
            400,
        ));
    }
    let text = if truthy(body.get("text")) {
        body["text"].clone()
    } else {
        json!("")
    };
    let Some(text) = text.as_str().filter(|t| t.chars().count() <= 500_000) else {
        return Err(err("Слишком длинный текст", 400));
    };
    let files = if truthy(body.get("files")) {
        body["files"].clone()
    } else {
        json!([])
    };
    let Some(files) = files.as_array().filter(|f| f.len() <= 20) else {
        return Err(err("Нужно передать список до 20 файлов", 400));
    };
    if text.trim().is_empty() && files.is_empty() && !truthy(body.get("file_jobs")) {
        return Err(err("Введите сообщение или добавьте файл", 400));
    }
    let ids: Vec<Value> = files
        .iter()
        .map(|v| {
            if v.is_object() {
                v.get("id").cloned().unwrap_or(Value::Null)
            } else {
                v.clone()
            }
        })
        .collect();
    if ids
        .iter()
        .any(|v| !v.as_str().is_some_and(|x| x.chars().count() <= 150))
    {
        return Err(err("Некорректная ссылка на вложение", 400));
    }
    let mut data = json!({"text": text.trim(), "files": ids, "voice": body.get("voice") == Some(&json!(true))});
    if has(body, "file_jobs") {
        if !is_super(&ctx.role()) || ctx.need() != "stepup" {
            return Err(err("stepup_required", 403));
        }
        data["file_jobs"] = body["file_jobs"].clone();
    }
    Ok(data)
}

fn queue_validate(
    studio: &Studio,
    app: &App,
    data: &Value,
    ctx: &SCtx,
    chat: &Value,
) -> SResult<()> {
    if has(data, "file_jobs") {
        if sv(chat, "mode") != FILE_MODE {
            return Err(err("Выберите режим «Параллельная работа»", 400));
        }
        file_jobs(studio, app, chat, data, ctx)?;
    }
    let allowed = allowed_engine(studio, app, ctx);
    let rows: Vec<Value> = chat["participants"].as_array().cloned().unwrap_or_default();
    if rows.is_empty() || (truthy(chat.get("room")) && rows.len() < 2) {
        return Err(err("Добавьте участников в чат", 400));
    }
    if rows.iter().any(|r| !allowed(&sv(r, "engine"))) {
        return Err(err("Модель недоступна по текущим правам", 403));
    }
    if !mode_ids(ctx).contains(&sv(chat, "mode")) {
        return Err(err("Режим недоступен для этой роли", 403));
    }
    resolve_files(app, &data["files"], ctx)?;
    pinned(app, chat, ctx);
    require_stepup(chat, ctx)
}

fn queue_submit(studio: &Arc<Studio>, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    if has(body, "expected_actor")
        && body["expected_actor"] != json!(TurnQueue::actor_scope(&ctx.v))
    {
        return Err(err(
            "Ожидающая отправка создана в другом сеансе пользователя",
            403,
        ));
    }
    let (owner, cid) = (ctx.owner(), str_of(body, "chat_id"));
    let receipt = {
        let _g = studio.big_lock();
        let chat = studio.store.chat(&owner, &cid)?;
        let data = queue_input(body, ctx, &chat)?;
        let key = TurnQueue::check_key(&body["command_id"])?;
        let existing = studio.store.read(|r| {
            Ok(super::queue::chat_jobs(r, &cid)?
                .iter()
                .any(|j| s(j, "owner") == owner && s(j, "command") == key))
        })?;
        if !existing {
            queue_validate(studio, app, &data, ctx, &chat)?;
        }
        let snapshot = if existing {
            None
        } else {
            Some(super::access::snapshot(studio, app, ctx, &chat))
        };
        let receipt = studio
            .queue
            .submit(&ctx.v, &cid, &key, &data, &chat, snapshot.as_ref())?;
        if s(&receipt, "state") == "queued" {
            lk(&studio.queue_ctx).insert(s(&receipt, "job_id"), ctx.clone());
        }
        studio.queue.bump();
        receipt
    };
    if s(&receipt, "state") == "queued" {
        queue_kick(studio, app, &cid, None);
    }
    let latest = studio.store.read(|r| {
        Ok(TurnQueue::receipt(&TurnQueue::target(
            r,
            &owner,
            &cid,
            &s(&receipt, "job_id"),
        )?))
    })?;
    let mut out = latest.clone();
    out["status"] = json!(if s(&latest, "state") == "running" {
        "started".into()
    } else {
        s(&latest, "state")
    });
    out["turn"] = latest["attempt_id"].clone();
    Ok(out)
}

/// Один запуск за раз. Без действующих прав инициатора поручение не стартует.
pub fn queue_kick(studio: &Arc<Studio>, app: &App, cid: &str, viewer: Option<&SCtx>) {
    let mut g = Some(studio.big_lock());
    if studio.running().contains_key(cid) {
        return;
    }
    let Ok(Some(row)) = studio.queue.waiting(cid) else {
        return;
    };
    let jid = s(&row, "id");
    let stored = lk(&studio.queue_ctx).get(&jid).cloned();
    let ctx = match stored {
        Some(c) => c,
        None => match viewer {
            Some(v) if actor(&v.v) == s(&row, "actor") && v.owner() == s(&row, "owner") => {
                v.clone()
            }
            _ => return,
        },
    };
    let mut body: Value = serde_json::from_str(&s(&row, "input")).unwrap_or(json!({}));
    body["chat_id"] = json!(cid);
    let need = match studio.required("send", &body, &s(&row, "owner")) {
        Ok(n) => n,
        Err(e) => {
            let _ = studio.queue.state(&jid, "", "failed", &e.msg, false);
            studio.queue.bump();
            return;
        }
    };
    let mut attempt = String::new();
    let res = (|| -> SResult<()> {
        if ctx.has_guard() && !ctx.guard(app, need) {
            studio.queue.state(
                &jid,
                "",
                "reauth",
                "Требуется действующая сессия инициатора и подтверждение прав.",
                true,
            )?;
            lk(&studio.queue_ctx).remove(&jid);
            return Ok(());
        }
        let ctx = if ctx.has_guard() {
            ctx.with("need", json!(need))
        } else {
            ctx.clone()
        };
        let chat = studio.store.chat(&s(&row, "owner"), cid)?;
        if s(&row, "config") != configuration(&chat) {
            studio.queue.state(
                &jid,
                "",
                "changed",
                "Состав, проект или настройки чата изменились. Проверьте новое назначение.",
                true,
            )?;
            lk(&studio.queue_ctx).remove(&jid);
            return Ok(());
        }
        queue_validate(studio, app, &body, &ctx, &chat)?;
        {
            let run = studio.running();
            if run.len() >= MAX_RUNNING
                || (!is_super(&ctx.role())
                    && run.values().filter(|t| !is_super(&t.role)).count() >= ADMIN_RUNNING)
            {
                return Ok(());
            }
        }
        let Some(a) = studio.queue.claim(&jid)? else {
            return Ok(());
        };
        attempt = a.clone();
        let input = body.clone();
        let mut b = json!({"chat_id": cid, "text": input["text"], "files": input["files"], "voice": input["voice"]});
        if has(&input, "file_jobs") {
            b["file_jobs"] = input["file_jobs"].clone();
        }
        if has(&input, "_managed_snapshot") {
            b["_managed_snapshot"] = input["_managed_snapshot"].clone();
        }
        start_send(studio, app, &b, &ctx, Some((jid.clone(), a)), g.take())?;
        Ok(())
    })();
    drop(g);
    if let Err(e) = res {
        let state = if e.status == 403 { "reauth" } else { "failed" };
        let _ = studio
            .queue
            .state(&jid, &attempt, state, &e.msg, state == "reauth");
    }
    if !attempt.is_empty() {
        lk(&studio.queue_ctx).remove(&jid);
    }
    studio.queue.bump();
}

fn check_attempt(row: &Value, body: &Value) -> bf_db::Result<()> {
    if str_of(body, "attempt_id") != s(row, "attempt") {
        return Err(txe("Показана предыдущая попытка. Обновите очередь.", 409));
    }
    Ok(())
}

fn head(w: &impl bf_db::Read, cid: &str) -> bf_db::Result<i64> {
    super::queue::head_cursor(w, cid, None)
}

fn chat_blocked(w: &impl bf_db::Read, cid: &str) -> bf_db::Result<bool> {
    Ok(super::queue::chat_jobs(w, cid)?.iter().any(|j| {
        matches!(
            s(j, "state").as_str(),
            "unknown" | "reauth" | "changed" | "stopping" | "awaiting_plan"
        )
    }))
}

fn queue_control(studio: &Arc<Studio>, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, cid) = (ctx.owner(), str_of(body, "chat_id"));
    let op = str_of(body, "operation");
    let (reply, fresh) = {
        let _g = studio.big_lock();
        let chat = studio.store.chat(&owner, &cid)?;
        let required = if matches!(op.as_str(), "confirm" | "retry") {
            studio.required("send", &json!({"chat_id": cid}), &owner)?
        } else {
            "admin"
        };
        let q = &studio.queue;
        let who = actor(&ctx.v);
        let guard_ok = |need: &str| !ctx.has_guard() || ctx.guard(app, need);
        let r = q.command(&ctx.v, &cid, body, |w| {
            let job = TurnQueue::target(w, &owner, &cid, &str_of(body, "job_id"))?;
            check_attempt(&job, body)?;
            let state = s(&job, "state");
            let jid = s(&job, "id");
            match op.as_str() {
                "stop" => {
                    if !super::queue::open_state(&state) || state == "unknown" || state == "awaiting_plan" {
                        return Err(txe("Это поручение уже завершено или требует сверки", 409));
                    }
                    let active = ACTIVE.contains(&state.as_str());
                    q.pause(w, &job, if active { "stopping" } else { "stopped" }, "Остановлено по запросу пользователя")?;
                }
                "clarify" => {
                    let text = body.get("text").and_then(Value::as_str).unwrap_or("");
                    if state != "running" || text.trim().is_empty() || text.chars().count() > 20000 {
                        return Err(txe("Уточнение принимает только выполняющаяся попытка (до 20 000 символов)", 409));
                    }
                    let n = w.scan_prefix("turn_notes", &format!("{jid}{}", super::store::SEP))?.len();
                    if n >= 10 {
                        return Err(txe("Достигнут предел в 10 уточнений на поручение", 429));
                    }
                    q.note_add(w, &job, &str_of(body, "command_id"), text.trim())?;
                    q.event(w, &job, "clarification_accepted", "Ожидает следующего обращения к модели", &who)?;
                }
                "approve_plan" | "reject_plan" => {
                    let plan = w.get("turn_plans", &jid)?.filter(|p| s(p, "attempt") == s(&job, "attempt"));
                    let Some(mut plan) = plan.filter(|p| Some(&p["item"]) == body.get("item_id") && Some(&p["version"]) == body.get("version")) else {
                        return Err(txe("Версия плана изменилась", 409));
                    };
                    if op == "approve_plan" {
                        let ix = w.get("item_ix", &k2(&cid, &s(&plan, "item")))?;
                        let item = match ix.and_then(|v| v.as_i64()) {
                            Some(seq) => w.get("items", &k2(&cid, &bf_db::ikey(seq)))?.filter(|it| s(it, "turn") == s(&plan, "attempt")),
                            None => None,
                        };
                        if !item.is_some_and(|it| digest(&json!(sv(&it["body"], "text"))) == s(&plan, "version")) {
                            return Err(txe("Текст плана изменился. Откройте актуальный результат.", 409));
                        }
                    }
                    let choice = if op == "approve_plan" { "approved" } else { "rejected" };
                    let decision = s(&plan, "decision");
                    if decision != "pending" && choice != decision {
                        return Err(txe("Для этой версии плана уже принято другое решение", 409));
                    }
                    if decision == "pending" {
                        if state != "awaiting_plan" {
                            return Err(txe("План больше не ожидает решения", 409));
                        }
                        plan["decision"] = json!(choice);
                        w.put("turn_plans", &jid, &plan)?;
                        let (st, note) = if op == "approve_plan" { ("completed", "План принят") } else { ("stopped", "План отклонён") };
                        q.set_state(w, &job, st, note)?;
                        q.event(w, &job, &format!("plan_{choice}"), "", &who)?;
                        if !chat_blocked(w, &cid)? {
                            w.del("turn_pauses", &cid)?;
                        }
                    }
                }
                "resume" | "confirm" | "reconcile" | "retry" => {
                    if op != "retry" && w.get("turn_pauses", &cid)?.is_none() {
                        return Err(txe("Очередь уже продолжена", 409));
                    }
                    let cursor = int_of(body.get("expected_cursor"));
                    if cursor != Some(head(w, &cid)?) {
                        return Err(txe("Состояние изменилось. Обновите очередь.", 409));
                    }
                    if op == "reconcile" {
                        let note = body.get("resolution").and_then(Value::as_str).unwrap_or("");
                        let n = note.trim().chars().count();
                        if state != "unknown" || !(1..=400).contains(&n) {
                            return Err(txe("Опишите результат сверки внешнего действия", 409));
                        }
                        q.set_state(w, &job, "reconciled", note.trim())?;
                    } else if op == "confirm" || op == "retry" {
                        if who != s(&job, "actor") {
                            return Err(txe("Это поручение должен подтвердить его инициатор", 409));
                        }
                        if op == "retry" {
                            let effects = w.scan("turn_effects")?.iter().any(|(_, e)| s(e, "job") == jid && s(e, "state") != "not_sent");
                            if !matches!(state.as_str(), "failed" | "interrupted" | "stopped") || effects {
                                return Err(txe("Предыдущая попытка могла иметь внешний эффект. Повтор поручения недоступен.", 409));
                            }
                        } else if state != "changed" && state != "reauth" {
                            return Err(txe("Указанное поручение не ждёт подтверждения", 409));
                        }
                        let input: Value = serde_json::from_str(&s(&job, "input")).unwrap_or(json!({}));
                        let needed = if has(&input, "file_jobs") { "stepup" } else { required };
                        if (ctx.has_guard() && !guard_ok(needed)) || (needed == "stepup" && ctx.need() != "stepup" && !ctx.has_guard()) {
                            return Err(txe("stepup_required", 403));
                        }
                        let mut j = job.clone();
                        j["config"] = json!(configuration(&chat));
                        j["attempt"] = json!("");
                        super::queue::put_job(w, &j)?;
                        q.set_state(w, &j, "queued", "")?;
                    } else if BLOCKED.contains(&state.as_str()) || ACTIVE.contains(&state.as_str()) {
                        return Err(txe("Сначала завершите остановку или разберите причину паузы", 409));
                    }
                    if !chat_blocked(w, &cid)? {
                        w.del("turn_pauses", &cid)?;
                        q.event(w, &job, "queue_resumed", "", &who)?;
                    } else {
                        q.event(w, &job, "queue_paused", "", &who)?;
                    }
                }
                _ => return Err(txe("Неизвестная команда очереди", 400)),
            }
            Ok(json!({"status": "ok", "job_id": jid, "attempt_id": job["attempt"], "operation": op}))
        })?;
        let turn = studio.running().get(&cid).cloned();
        let (reply, fresh) = &r;
        if *fresh && op == "stop" {
            if let Some(t) = turn.filter(|t| {
                json!(t.job_id()) == reply["job_id"] && json!(t.id()) == reply["attempt_id"]
            }) {
                signal_stop(&t);
            }
            lk(&studio.queue_ctx).remove(&s(reply, "job_id"));
        }
        if *fresh && (op == "confirm" || op == "retry") {
            lk(&studio.queue_ctx).insert(s(reply, "job_id"), ctx.clone());
        }
        r
    };
    studio.queue.bump();
    if fresh
        && matches!(
            op.as_str(),
            "resume" | "confirm" | "reconcile" | "retry" | "approve_plan" | "reject_plan"
        )
    {
        queue_kick(studio, app, &cid, Some(ctx));
    }
    Ok(reply)
}

fn queue_events(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let cid = str_of(body, "chat_id");
    studio.store.chat(&ctx.owner(), &cid)?;
    let wait = match body.get("wait") {
        None | Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => *b as i64 as f64,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(x)) if x.is_empty() => 0.0,
        Some(Value::String(x)) => x
            .trim()
            .parse::<f64>()
            .map_err(|_| err("Неверный интервал", 400))?,
        _ => return Err(err("Неверный интервал", 400)),
    };
    let wait = if wait.is_nan() {
        0.0
    } else {
        wait.clamp(0.0, 15.0)
    };
    studio.queue.changes(
        &ctx.owner(),
        &cid,
        body.get("after").unwrap_or(&json!(0)),
        wait,
    )
}

fn queue_approve(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let (owner, cid) = (ctx.owner(), str_of(body, "chat_id"));
    studio.store.chat(&owner, &cid)?;
    let _g = studio.big_lock();
    let turn = studio.running().get(&cid).cloned();
    let request = str_of(body, "request_id");
    let version = str_of(body, "version");
    let allow = body.get("allow") == Some(&json!(true));
    let always = body.get("always") == Some(&json!(true));
    let choice = encode(&json!([allow, always]));
    let who = actor(&ctx.v);
    let acct = crate::app::global().and_then(|a| super::access::account(&a, ctx).ok());
    let q = &studio.queue;
    let (reply, fresh) = q.command(&ctx.v, &cid, body, |w| {
        let job = TurnQueue::target(w, &owner, &cid, &str_of(body, "job_id"))?;
        check_attempt(&job, body)?;
        let dk = format!("{}{sep}{}{sep}{request}", s(&job, "id"), s(&job, "attempt"), sep = super::store::SEP);
        if let Some(existing) = w.get("turn_decisions", &dk)? {
            if s(&existing, "version") != version || s(&existing, "decision") != choice {
                return Err(txe("Уже принято другое решение", 409));
            }
        } else {
            let waiter = turn.as_ref().filter(|t| t.id() == s(&job, "attempt")).and_then(|t| t.pending.lock().unwrap_or_else(|e| e.into_inner()).get(&request).cloned());
            if let Some(wt) = &waiter {
                if !wt.owner_only.is_empty() && (acct.as_deref() != Some(wt.owner_only.as_str()) || always) {
                    return Err(txe("Требуется разовое решение владельца разрешения", 403));
                }
            }
            let stale = s(&job, "state") != "running" || waiter.as_ref().is_none_or(|wt| wt.sha != version || wt.decided() || wt.expired());
            if stale {
                return Err(txe("Подтверждение устарело", 409));
            }
            w.put("turn_decisions", &dk, &json!({"job": job["id"], "attempt": job["attempt"], "request": request, "version": version, "decision": choice}))?;
            q.event(w, &job, if allow { "approved" } else { "denied" }, "", &who)?;
        }
        Ok(json!({"status": "ok", "job_id": job["id"], "attempt_id": job["attempt"]}))
    })?;
    if fresh {
        if let Some(t) = turn.filter(|t| json!(t.id()) == reply["attempt_id"]) {
            t.decide(&request, allow, always, Some(&version));
        }
    }
    q.bump();
    Ok(reply)
}

// ---- артефакты, настройки, свои модели ----------------------------------------------------------------------------

fn artifact_get(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let version = body.get("version").cloned().unwrap_or(Value::Null);
    let empty = version.is_null() || version == json!("") || version == json!(0);
    if !empty && !int_of(Some(&version)).is_some_and(|v| v >= 1) {
        return Err(bad("version: положительное целое"));
    }
    Ok(json!({"artifact": studio.store.artifact_get(&ctx.owner(), &str_of(body, "id"), &version)?}))
}

fn artifact_save(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let cid = str_of(body, "chat_id");
    let chat = studio.store.chat(&ctx.owner(), &cid)?;
    let Some(content) = body.get("content").and_then(Value::as_str) else {
        return Err(bad("content: строка"));
    };
    let kind = if truthy(body.get("type")) {
        py_str(&body["type"])
    } else {
        "text".into()
    };
    let lang: String = str_of(body, "lang").chars().take(30).collect();
    let title = body.get("title").cloned().unwrap_or(Value::Null);
    Ok(
        json!({"artifact": studio.store.artifact_put(&ctx.owner(), &cid, &sv(&chat, "project_id"), &title, &kind, content, &lang)?}),
    )
}

fn settings_save(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    if has(body, "connectors") {
        return Err(bad("Коннекторы меняются отдельным действием"));
    }
    let _g = studio.big_lock();
    let clean = clean_settings(body, &studio.store.settings(&ctx.owner())?)?;
    Ok(json!({"settings": studio.store.settings_save(&ctx.owner(), &clean)?}))
}

// ---- файлы рабочей папки чата ----

/// `chat_folder`: ветка чата в своём репозитории или папка чата без ветки (те же проверки путей и секретов).
fn chat_folder(
    studio: &Studio,
    app: &App,
    ctx: &SCtx,
    cid: &str,
) -> SResult<Arc<crate::code_ws::Session>> {
    let owner = ctx.owner();
    let chat = studio.store.chat(&owner, cid)?;
    let pid = sv(&chat, "project_id");
    let project = if pid.is_empty() {
        json!({})
    } else {
        studio.store.project(&owner, &pid)?
    };
    let (folder, session) = turn::chat_place(studio, app, &chat, &project);
    Ok(session.unwrap_or_else(|| {
        Arc::new(super::tools::folder_session(
            app,
            cid,
            &folder.to_string_lossy(),
        ))
    }))
}

fn code_err(e: crate::code_ws::CodeError) -> SErr {
    SErr::bad(&e.0)
}

fn files_tree(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let session = chat_folder(studio, app, ctx, &str_of(body, "chat_id"))?;
    let path = body.get("path").cloned().unwrap_or(json!(""));
    let mut out = session.tree(Some(&path)).map_err(code_err)?;
    out["root"] = json!(session.wt().to_string_lossy());
    Ok(out)
}

fn files_read(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let session = chat_folder(studio, app, ctx, &str_of(body, "chat_id"))?;
    let offset = body.get("offset").cloned().unwrap_or(json!(1));
    let limit = body.get("limit").cloned().unwrap_or(json!(3000));
    session
        .read(body.get("path"), Some(&offset), Some(&limit))
        .map_err(code_err)
}

/// `act_changes`: изменения ветки чата; без ветки — «недоступно».
fn changes(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let session = chat_folder(studio, app, ctx, &str_of(body, "chat_id"))?;
    if session.r("branch").is_empty() {
        return Ok(json!({"available": false, "diff": ""}));
    }
    let mut out = session.diff(None).map_err(code_err)?;
    let files = session.status().map_err(code_err)?;
    out["available"] = json!(true);
    out["session_id"] = json!(session.r("id"));
    out["files"] = json!(files);
    out["branch"] = json!(session.r("branch"));
    Ok(out)
}

/// `act_shell`: команда человека в рабочей папке чата («Терминал» в «Чате ИИ»). Супер-админ с повторным паролем,
/// ворота исполнения и журнал; пока в чате идёт ход, папка занята моделью.
fn shell(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    if ctx.need() != "stepup" || !is_super(&ctx.role()) {
        return Err(err(
            "Команды в рабочей папке выполняет только супер-админ",
            403,
        ));
    }
    let cid = str_of(body, "chat_id");
    let command = text_field(
        body.get("command").unwrap_or(&Value::Null),
        "command",
        4000,
        true,
    )?
    .trim()
    .to_string();
    let timeout = body
        .get("timeout")
        .filter(|v| truthy(Some(v)))
        .and_then(|v| crate::util::as_int(Some(v)))
        .unwrap_or(60)
        .clamp(1, 120);
    {
        let _g = studio.big_lock();
        studio.store.chat(&ctx.owner(), &cid)?;
        if studio.running().contains_key(&cid) {
            return Err(err(
                "В чате работает модель: дождитесь конца хода или остановите его",
                409,
            ));
        }
    }
    let session = chat_folder(studio, app, ctx, &cid)?;
    gate(app, ctx, "studio_shell", json!({"chat": cid}))?;
    let iid = super::store::uid(12);
    let summary: String = command
        .split('\n')
        .next()
        .unwrap_or("")
        .chars()
        .take(300)
        .collect();
    let row = json!({"name": "run_command", "summary": summary, "input": command, "status": "running",
                     "author_name": "Вы", "by_user": true});
    studio.store.put_item(&cid, &iid, "", "tool", &row, "")?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let (status, text) = match session.run(&command, Some(&json!(timeout)), Some(&cancel)) {
        Ok(r) => (
            "ok",
            format!(
                "exit={}, {} мс\n{}",
                crate::util::py_str(&r["exit_code"]),
                crate::util::py_str(&r["duration_ms"]),
                sv(&r, "output")
            ),
        ),
        Err(e) => ("error", e.0),
    };
    let mut done = row.clone();
    done["status"] = json!(status);
    done["result"] = json!(super::clip(&text, 20000));
    studio.store.put_item(&cid, &iid, "", "tool", &done, "")?;
    app.audit(
        "studio_shell",
        &ctx.get("ip"),
        &format!("{cid}: {} симв.", command.chars().count()),
        &ctx.role(),
    );
    Ok(json!({"status": status, "result": text, "item": iid}))
}

/// `act_connector_probe`: запуск stdio — те же ворота, что у хода; в журнал — имя, вид и отпечаток команды.
fn connector_probe(app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let row = clean_connectors(&json!([body
        .get("connector")
        .cloned()
        .unwrap_or(Value::Null)]))?
    .remove(0);
    let command = if sv(&row, "type") == "stdio" {
        json!([row.get("command"), row.get("args")]).to_string()
    } else {
        String::new()
    };
    if !command.is_empty() {
        gate(
            app,
            ctx,
            "studio_connector_probe",
            json!({"command": command}),
        )?;
    }
    let mark = if command.is_empty() {
        String::new()
    } else {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(command.as_bytes()))[..12].to_string()
    };
    let detail = [sv(&row, "name"), sv(&row, "type"), mark]
        .into_iter()
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    app.audit(
        "studio_connector_probe",
        &ctx.get("ip"),
        &detail,
        &ctx.role(),
    );
    Ok(super::connectors::probe(&row))
}

fn connectors_save(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let owner = ctx.owner();
    let (saved, n) = {
        let _g = studio.big_lock();
        let settings = clean_settings(
            &json!({"connectors": body.get("connectors").cloned().unwrap_or(Value::Null)}),
            &studio.store.settings(&owner)?,
        )?;
        let n = settings["connectors"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0);
        (studio.store.settings_save(&owner, &settings)?, n)
    };
    app.audit(
        "studio_connectors",
        &ctx.get("ip"),
        &format!("{n} шт."),
        &ctx.role(),
    );
    Ok(json!({"settings": saved}))
}

fn own_save(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let row = studio.own.save_row(body)?;
    let url = sv(&row, "url");
    let rest = url.split_once("://").map(|x| x.1).unwrap_or(&url);
    let host = rest
        .split('/')
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("")
        .to_string();
    let host = host.split(':').next().unwrap_or("").to_string();
    app.audit(
        "studio_own_model",
        &ctx.get("ip"),
        &format!("{} {host}", sv(&row, "id")),
        &ctx.role(),
    );
    Ok(json!({"own_models": studio.own.public(), "models": model_list(studio, app, ctx)}))
}

fn go_catalog(studio: &Studio, body: &Value) -> SResult<Value> {
    let plan = if truthy(body.get("plan")) {
        str_of(body, "plan")
    } else {
        "go".into()
    };
    let connected: Vec<Value> = studio
        .own
        .public()
        .iter()
        .filter(|r| sv(r, "plan") == plan)
        .map(|r| r["model"].clone())
        .collect();
    Ok(json!({"catalog": studio.own.go_catalog(&plan)?, "connected": connected}))
}

fn go_connect(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let plan = if truthy(body.get("plan")) {
        str_of(body, "plan")
    } else {
        "go".into()
    };
    let key = body.get("key").and_then(Value::as_str).unwrap_or("");
    let rows = studio
        .own
        .go_connect(key, body.get("models").unwrap_or(&Value::Null), &plan)?;
    app.audit(
        "studio_go_connect",
        &ctx.get("ip"),
        &format!(
            "{} models: {}",
            plan.chars().take(8).collect::<String>(),
            rows.len()
        ),
        &ctx.role(),
    );
    Ok(json!({"own_models": studio.own.public(), "models": model_list(studio, app, ctx)}))
}

fn search(studio: &Studio, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let query = text_field(
        body.get("query").unwrap_or(&Value::Null),
        "query",
        200,
        true,
    )?;
    let results = if query.trim().is_empty() {
        vec![]
    } else {
        studio.store.search(&ctx.owner(), &query, 50)?
    };
    Ok(json!({"results": results}))
}

/// `FileStore.byte_view`: страница оригинала вложения (2048 байт) в виде шестнадцатеричного дампа.
fn byte_view(path: &std::path::Path, offset: u64) -> std::io::Result<Value> {
    use std::io::{Read as _, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let total = f.metadata()?.len();
    let offset = offset.min(total);
    f.seek(SeekFrom::Start(offset))?;
    let mut raw = vec![];
    f.take(2048).read_to_end(&mut raw)?;
    let rows: Vec<String> = raw
        .chunks(16)
        .enumerate()
        .map(|(n, chunk)| {
            let hex = chunk
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            let ascii: String = chunk
                .iter()
                .map(|&b| {
                    if (32..127).contains(&b) {
                        b as char
                    } else {
                        '.'
                    }
                })
                .collect();
            format!("{:08x}  {hex:47}  {ascii}", offset + n as u64 * 16)
        })
        .collect();
    let end = offset + raw.len() as u64;
    Ok(
        json!({"format": "hex", "text": rows.join("\n"), "offset": offset, "next_offset": end, "total": total, "more": end < total}),
    )
}

fn file_text(app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let fid = str_of(body, "id");
    let meta = resolve_files(app, &json!([fid]), ctx)?.remove(0);
    let offset = match body.get("offset") {
        Some(Value::Number(n)) => n.as_f64().map(|f| f as i64).unwrap_or(0),
        Some(Value::String(x)) => x.trim().parse::<i64>().unwrap_or(0),
        Some(Value::Bool(b)) => *b as i64,
        _ => 0,
    }
    .max(0) as usize;
    if body.get("format") == Some(&json!("hex")) {
        let path = crate::files::store(app).ok().and_then(|s| s.path(&fid));
        let page = path.and_then(|p| byte_view(&p, offset as u64).ok());
        let Some(mut page) = page else {
            return Err(err("Оригинал вложения недоступен", 404));
        };
        page["file"] = meta;
        return Ok(page);
    }
    let text = crate::files::store(app)
        .map(|s| s.text(&fid, None))
        .unwrap_or_default();
    let total = text.chars().count();
    let part: String = text.chars().skip(offset).take(200_000).collect();
    let n = part.chars().count();
    Ok(
        json!({"file": meta, "text": part, "offset": offset, "total": total, "more": total > offset + n}),
    )
}
