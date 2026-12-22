//! Шаблоны оркестратора (studio_templates.py, studio_templates_builtin.py, models_info.recommend).
//!
//! Шаблон — роли (слоты) с обязанностью оркестратора (duty), нужной способностью (need), усилием и текстом роли.
//! Готовые шаблоны неизменны: правка хранится поверх них в `settings.orch_templates.overrides`, свои шаблоны —
//! `settings.orch_templates.custom` (те же поля настроек, что пишет Python-хаб).

use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use super::{sv, SErr, SResult};
use crate::util::{py_str, truthy};

pub const NEEDS: [&str; 7] = [
    "code", "reason", "review", "research", "write", "fast", "longctx",
];
const MAX_CUSTOM: usize = 30;
const MAX_SLOTS: usize = 8;
const EFFORTS: [&str; 7] = ["", "low", "medium", "high", "xhigh", "max", "ultra"];
const DUTIES: [&str; 4] = ["lead", "worker", "heavy", "auditor"];
pub const AS_OF: &str = "2026-11-17";

pub fn need_names() -> Value {
    json!({"code": "Код", "reason": "Рассуждения", "review": "Проверка и аудит", "research": "Поиск и исследование",
        "write": "Тексты", "fast": "Скорость и цена", "longctx": "Длинный контекст"})
}

pub fn duty_names() -> Value {
    json!({"lead": "Ведущая", "worker": "Исполнитель", "heavy": "Тяжёлая", "auditor": "Аудитор"})
}

fn bad(msg: &str) -> SErr {
    SErr::bad(msg)
}

/// Готовые шаблоны (снимок studio_templates_builtin.TEMPLATES).
pub fn builtin() -> &'static Vec<Value> {
    static T: OnceLock<Vec<Value>> = OnceLock::new();
    T.get_or_init(|| {
        let v: Value =
            serde_json::from_str(include_str!("templates_builtin.json")).unwrap_or(Value::Null);
        v["value"].as_array().cloned().unwrap_or_default()
    })
}

fn is_builtin(tid: &str) -> bool {
    builtin().iter().any(|t| sv(t, "id") == tid)
}

fn rx(p: &str) -> Regex {
    // \w{1,N} в Unicode-режиме (как в Python) — крупный автомат: лимит размера поднят, как в actions.rs
    regex::RegexBuilder::new(p)
        .size_limit(1 << 28)
        .build()
        .expect("шаблон")
}

fn engine_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        rx(r"\A(cli:claude|cli:codex|node:[\w.\-]{1,80}|sky:[\w.\-]{1,80}|own:[\w.\-]{1,80})\z")
    })
}

fn model_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"\A[\w.\-:\[\]/]{0,100}\z"))
}

fn id_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| rx(r"\A[a-z0-9_\-]{1,40}\z"))
}

/// `_text(value, name, limit, empty)`: строка до limit символов, пустая — только если можно; без пробелов по краям.
fn text(value: Option<&Value>, name: &str, limit: usize, empty: bool) -> SResult<String> {
    let v = match value {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err(bad(&format!("{name}: строка до {limit} символов"))),
    };
    if v.chars().count() > limit || (v.trim().is_empty() && !empty) {
        return Err(bad(&format!("{name}: строка до {limit} символов")));
    }
    Ok(v.trim().to_string())
}

/// `value or default` Python.
fn or<'a>(v: Option<&'a Value>, d: &'a Value) -> &'a Value {
    match v {
        Some(x) if truthy(Some(x)) => x,
        _ => d,
    }
}

/// `clean_template(raw, tid)`.
pub fn clean_template(raw: &Value, tid: &str) -> SResult<Value> {
    let Some(r) = raw.as_object() else {
        return Err(bad("Шаблон: объект"));
    };
    let mode = super::actions::clean_orch_pub(r.get("orch"))?;
    if mode.is_null() {
        return Err(bad("Шаблону нужен режим: оркестратор или кооперация"));
    }
    let slots = match r.get("slots") {
        Some(Value::Array(a)) if (1..=MAX_SLOTS).contains(&a.len()) => a,
        _ => return Err(bad(&format!("В шаблоне от 1 до {MAX_SLOTS} ролей"))),
    };
    let empty = json!({});
    let mut out = vec![];
    for s in slots {
        let s = if s.is_object() { s } else { &empty };
        let duty = match s.get("duty") {
            None | Some(Value::Null) => "worker".to_string(),
            Some(Value::String(d)) if d.is_empty() => "worker".to_string(),
            Some(Value::String(d)) if DUTIES.contains(&d.as_str()) => d.clone(),
            _ => return Err(bad("Обязанность модели: lead, worker, heavy или auditor")),
        };
        let reason = json!("reason");
        let need = or(s.get("need"), &reason);
        if !need.as_str().is_some_and(|n| NEEDS.contains(&n)) {
            return Err(bad(&format!("Способность роли: {}", NEEDS.join(", "))));
        }
        let blank = json!("");
        let effort = or(s.get("effort"), &blank);
        if !effort.as_str().is_some_and(|e| EFFORTS.contains(&e)) {
            return Err(bad("Неизвестный уровень усилия"));
        }
        let engine = py_str(or(s.get("engine"), &blank));
        let model = py_str(or(s.get("model"), &blank));
        if (!engine.is_empty() && !engine_re().is_match(&engine)) || !model_re().is_match(&model) {
            return Err(bad("Некорректная модель роли"));
        }
        let prefer = or(s.get("prefer"), &blank);
        if !prefer
            .as_str()
            .is_some_and(|p| matches!(p, "" | "local" | "cloud"))
        {
            return Err(bad("Где искать модель роли: local, cloud или пусто"));
        }
        let duty_v = json!(duty);
        out.push(json!({"duty": duty, "need": need, "effort": effort,
            "role": text(s.get("role"), "Роль", 2000, true)?,
            "title": text(Some(or(s.get("title"), &duty_v)), "Название роли", 60, false)?,
            "engine": engine, "model": if engine.is_empty() { String::new() } else { model }, "prefer": prefer}));
    }
    if out.iter().filter(|s| s["duty"] == "lead").count() != 1 {
        return Err(bad("В шаблоне ровно одна ведущая модель (lead)"));
    }
    if mode["audit"] == json!(true) && !out.iter().any(|s| s["duty"] == "auditor") {
        return Err(bad("Аудит включён, но в шаблоне нет аудитора"));
    }
    let id = if !tid.is_empty() {
        json!(tid)
    } else {
        or(r.get("id"), &json!("")).clone()
    };
    let diamond = json!("◆");
    Ok(
        json!({"id": id, "name": text(r.get("name"), "Название", 80, false)?,
        "icon": text(Some(or(r.get("icon"), &diamond)), "Значок", 8, false)?,
        "task": text(r.get("task"), "Для каких задач", 300, true)?,
        "about": text(r.get("about"), "Как работает", 1500, true)?,
        "orch": mode, "slots": out}),
    )
}

/// `store(settings)` -> (overrides, custom).
fn store_of(settings: &Value) -> (Map<String, Value>, Vec<Value>) {
    let raw = settings.get("orch_templates").filter(|v| v.is_object());
    let overrides = raw
        .and_then(|r| r.get("overrides"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let custom = raw
        .and_then(|r| r.get("custom"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    (overrides, custom)
}

fn pack(overrides: Map<String, Value>, custom: Vec<Value>) -> Value {
    json!({"overrides": overrides, "custom": custom})
}

/// Готовые (с правкой поверх) и свои шаблоны — в порядке показа.
pub fn catalog(settings: &Value) -> Vec<Value> {
    let (overrides, custom) = store_of(settings);
    let mut out = vec![];
    for base in builtin() {
        let id = sv(base, "id");
        let edited = overrides.get(&id).filter(|e| truthy(Some(e)));
        let mut row = edited.cloned().unwrap_or_else(|| base.clone());
        if !row.is_object() {
            row = json!({});
        }
        row["id"] = json!(id);
        row["builtin"] = json!(true);
        row["edited"] = json!(edited.is_some());
        out.push(row);
    }
    for row in custom {
        let mut row = if row.is_object() { row } else { json!({}) };
        row["builtin"] = json!(false);
        row["edited"] = json!(false);
        out.push(row);
    }
    out
}

/// -> (новое значение settings.orch_templates, сохранённый шаблон).
pub fn save(settings: &Value, raw: &Value) -> SResult<(Value, Value)> {
    let (mut overrides, custom) = store_of(settings);
    let tid = raw
        .get("id")
        .filter(|v| truthy(Some(v)))
        .map(py_str)
        .unwrap_or_default();
    if is_builtin(&tid) {
        let tpl = clean_template(raw, &tid)?;
        overrides.insert(tid, tpl.clone());
        return Ok((pack(overrides, custom), tpl));
    }
    if !tid.is_empty() && !id_re().is_match(&tid) {
        return Err(bad("Некорректный идентификатор шаблона"));
    }
    let tid = if custom.iter().any(|t| sv(t, "id") == tid) {
        tid
    } else {
        format!("my-{}", &crate::util::uuid_hex()[..8])
    };
    let tpl = clean_template(raw, &tid)?;
    let mut rows: Vec<Value> = custom
        .iter()
        .filter(|t| sv(t, "id") != tid)
        .cloned()
        .collect();
    if rows.len() >= MAX_CUSTOM {
        return Err(bad(&format!("Своих шаблонов не больше {MAX_CUSTOM}")));
    }
    let idx = custom
        .iter()
        .position(|t| sv(t, "id") == tid)
        .unwrap_or(rows.len());
    rows.insert(idx.min(rows.len()), tpl.clone());
    Ok((pack(overrides, rows), tpl))
}

pub fn reset(settings: &Value, tid: &str) -> SResult<Value> {
    let (mut overrides, custom) = store_of(settings);
    if !is_builtin(tid) {
        return Err(bad("Вернуть исходный можно только у готового шаблона"));
    }
    overrides.shift_remove(tid);
    Ok(pack(overrides, custom))
}

pub fn delete(settings: &Value, tid: &str) -> SResult<Value> {
    let (overrides, custom) = store_of(settings);
    if is_builtin(tid) {
        return Err(bad(
            "Готовый шаблон не удаляется: его можно изменить или вернуть к исходному",
        ));
    }
    let rows: Vec<Value> = custom
        .iter()
        .filter(|t| sv(t, "id") != tid)
        .cloned()
        .collect();
    if rows.len() == custom.len() {
        return Err(bad("Шаблон не найден"));
    }
    Ok(pack(overrides, rows))
}

// ---- способности моделей (models_info) --------------------------------------------------------------------------------

/// `models_info.profile(engine, model, label, name)` -> профиль или None.
pub fn profile(engine: &str, model: &str, label: &str, name: &str) -> Option<Value> {
    let hay = format!(
        "{}|{}|{}|{}|",
        engine.to_lowercase(),
        model.to_lowercase(),
        label.to_lowercase(),
        name.to_lowercase()
    );
    crate::legion::profiles()
        .iter()
        .find(|(r, _)| r.is_match(&hay))
        .map(|(_, p)| p.clone())
}

fn str_or(v: Option<&Value>, d: &str) -> String {
    if truthy(v) {
        py_str(v.unwrap())
    } else {
        d.to_string()
    }
}

/// Доступные модели с профилем способностей.
pub fn describe(models: &[Value]) -> Vec<Value> {
    models
        .iter()
        .map(|m| {
            let engine = sv(m, "engine");
            let prof = profile(
                &engine,
                &str_or(m.get("model"), ""),
                &str_or(m.get("label"), ""),
                &str_or(m.get("name"), ""),
            );
            let p = prof.clone().unwrap_or(json!({}));
            let efforts = m
                .get("efforts")
                .filter(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or(json!([]));
            json!({"engine": engine, "model": str_or(m.get("model"), ""), "name": str_or(m.get("name"), &engine),
                "side": m.get("side").cloned().unwrap_or(json!("")),
                "ready": m.get("ready").map(|r| truthy(Some(r))).unwrap_or(true),
                "profile": if prof.is_some() { p["key"].clone() } else { json!("") },
                "scores": p.get("scores").cloned().unwrap_or(json!({})),
                "summary": if prof.is_some() { p.get("summary").cloned().unwrap_or(json!("")) } else { json!("") },
                "best_for": p.get("best_for").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!([])),
                "efforts": efforts})
        })
        .collect()
}

fn num(v: Option<&Value>, d: f64) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(d)
}

fn scores(m: &Value) -> Option<&Map<String, Value>> {
    m.get("scores")
        .and_then(Value::as_object)
        .filter(|s| !s.is_empty())
}

fn score(m: &Value, need: &str) -> f64 {
    match scores(m) {
        None => 4.0,
        Some(s) => num(s.get(need), 5.0) + 0.15 * num(s.get("reason"), 5.0),
    }
}

/// Компания модели по профилю; без профиля — сама модель.
fn vendor(m: &Value) -> String {
    let p = sv(m, "profile");
    let first = p.split('-').next().unwrap_or("").to_string();
    if first.is_empty() {
        format!("{}|{}", sv(m, "engine"), sv(m, "model"))
    } else {
        first
    }
}

/// Python round(x, 3).
fn round3(x: f64) -> f64 {
    format!("{x:.3}").parse().unwrap_or(x)
}

/// Шаблон -> (participants, orch, заметки).
pub fn resolve(tpl: &Value, models: &[Value]) -> SResult<(Vec<Value>, Value, Vec<String>)> {
    let rows: Vec<Value> = describe(models)
        .into_iter()
        .filter(|m| m["ready"] == json!(true))
        .collect();
    if rows.is_empty() {
        return Err(bad(
            "Нет ни одной готовой модели: включите узлы кластера или облако",
        ));
    }
    let coop = tpl["orch"]["mode"] == "coop";
    let fast_weight = |duty: &str| match duty {
        "lead" => {
            if coop {
                0.5
            } else {
                0.8
            }
        }
        "worker" => 0.8,
        "heavy" => 0.0,
        _ => 0.2,
    };
    let slots: Vec<Value> = tpl["slots"].as_array().cloned().unwrap_or_default();
    let rank = |d: &str| match d {
        "heavy" => 0,
        "lead" => 1,
        "worker" => 2,
        _ => 3,
    };
    let mut order: Vec<usize> = (0..slots.len()).collect();
    order.sort_by_key(|i| rank(&sv(&slots[*i], "duty")));
    let mut used: Vec<((String, String), i64)> = vec![];
    let used_of = |used: &[((String, String), i64)], k: &(String, String)| {
        used.iter().find(|(x, _)| x == k).map(|x| x.1).unwrap_or(0)
    };
    let mut picked: Vec<Option<Value>> = vec![None; slots.len()];
    let mut notes = vec![];
    for i in order {
        let slot = &slots[i];
        let duty = sv(slot, "duty");
        let mut pick = None;
        if !sv(slot, "engine").is_empty() {
            pick = rows
                .iter()
                .find(|m| {
                    sv(m, "engine") == sv(slot, "engine") && sv(m, "model") == sv(slot, "model")
                })
                .cloned();
            if pick.is_none() {
                notes.push(format!(
                    "{}: закреплённая модель недоступна, подобрана другая",
                    sv(slot, "title")
                ));
            }
        }
        if pick.is_none() {
            let writers: Vec<String> = picked
                .iter()
                .enumerate()
                .filter_map(|(j, p)| p.as_ref().map(|p| (j, p)))
                .filter(|(j, _)| matches!(sv(&slots[*j], "duty").as_str(), "lead" | "heavy"))
                .map(|(_, p)| vendor(p))
                .collect();
            let need = sv(slot, "need");
            let key = |m: &Value| -> f64 {
                let s = scores(m);
                let mut value = score(m, &need)
                    + match s {
                        Some(s) => fast_weight(&duty) * num(s.get("fast"), 5.0),
                        None => 0.0,
                    };
                if duty == "heavy" {
                    if let Some(s) = s {
                        value += 0.4 * num(s.get("reason"), 5.0);
                    }
                }
                let k = (sv(m, "engine"), sv(m, "model"));
                value -= (if duty == "auditor" { 1.0 } else { 3.0 }) * used_of(&used, &k) as f64;
                if duty == "auditor" && writers.contains(&vendor(m)) {
                    value -= 2.0;
                }
                let local = m["side"] == "local";
                match sv(slot, "prefer").as_str() {
                    "local" => value += if local { 20.0 } else { 0.0 },
                    "cloud" => value += if !local { 20.0 } else { 0.0 },
                    _ => {}
                }
                value
            };
            let mut best: Option<(f64, &Value)> = None;
            for m in &rows {
                let v = key(m);
                if best.is_none_or(|(b, _)| v > b) {
                    best = Some((v, m));
                }
            }
            pick = best.map(|(_, m)| m.clone());
        }
        let pick = pick.expect("есть хотя бы одна модель");
        let k = (sv(&pick, "engine"), sv(&pick, "model"));
        match used.iter_mut().find(|(x, _)| *x == k) {
            Some(e) => e.1 += 1,
            None => used.push((k, 1)),
        }
        picked[i] = Some(pick);
    }
    let count = slots.len();
    let mut seats = vec![];
    for (i, slot) in slots.iter().enumerate() {
        let pick = picked[i].as_ref().unwrap();
        let name: String = format!("{} · {}", sv(slot, "title"), sv(pick, "name"))
            .chars()
            .take(80)
            .collect();
        let effort = sv(slot, "effort");
        let has = pick["efforts"]
            .as_array()
            .is_some_and(|a| a.iter().any(|e| e.as_str() == Some(effort.as_str())));
        let x = round3(0.15 + 0.7 * i as f64 / (count.saturating_sub(1).max(1)) as f64);
        seats.push(json!({"id": format!("t{}", i + 1), "engine": pick["engine"], "model": pick["model"], "name": name,
            "effort": if has { effort } else { String::new() }, "role": slot["role"], "duty": slot["duty"], "x": x, "y": 0.5}));
    }
    Ok((seats, tpl["orch"].clone(), notes))
}

fn warnings() -> &'static Vec<(Regex, &'static str)> {
    static W: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    W.get_or_init(|| {
        vec![
            (rx(r"gpt-6-luna|minimax-m3\.1"), "{name}: много галлюцинаций по данным Artificial Analysis — не ставьте её аудитором."),
            (rx(r"gemini-4-argon"), "{name}: стоит как Carbon, а по индексу AA слабее Hydrogen — выгоднее Hydrogen или Carbon."),
            (rx(r"gemini-2\.5"), "{name}: с 01.12.2026 Google перенаправляет 2.5 на 3.8/3.5 Flash — переключитесь на Gemini 4."),
            (rx(r"deepseek-chat"), "{name}: алиас deepseek-chat DeepSeek объявил устаревшим; если запросы начнут падать, задайте модель deepseek-flash."),
            (rx(r"glm-5\.2|gpt-6-sol\||gpt-5\.6|kimi-k3|qwen3\.8-max"), "{name}: Artificial Analysis помечает модель как устаревшую — есть более новая версия."),
        ]
    })
}

/// `models_info.recommend(models)`: лучшие по направлениям и предупреждения. models — [`describe`].
pub fn recommend(models: &[Value]) -> Value {
    let rows: Vec<&Value> = models.iter().filter(|m| scores(m).is_some()).collect();
    let mut by_need = vec![];
    let names = need_names();
    for (need, title) in names.as_object().unwrap() {
        let mut best = rows.clone();
        let sc = |m: &Value, k: &str| num(m["scores"].get(k), 0.0);
        best.sort_by(|a, b| {
            sc(b, need)
                .total_cmp(&sc(a, need))
                .then(sc(b, "reason").total_cmp(&sc(a, "reason")))
        });
        let list: Vec<Value> = best
            .iter()
            .take(3)
            .map(|m| json!({"engine": m["engine"], "model": m["model"], "name": m["name"],
                "score": m["scores"].get(need.as_str()).cloned().unwrap_or(json!(0)), "summary": m["summary"]}))
            .collect();
        by_need.push(json!({"need": need, "title": title, "models": list}));
    }
    let mut warns = vec![];
    let mut seen: Vec<(&str, String)> = vec![];
    for m in models {
        let hay = format!(
            "{}|{}|",
            ["engine", "model", "name"]
                .iter()
                .map(|k| str_or(m.get(*k), "").to_lowercase())
                .collect::<Vec<_>>()
                .join("|"),
            str_or(m.get("profile"), "")
        );
        for (r, text) in warnings() {
            let name = sv(m, "name");
            if r.is_match(&hay) && !seen.contains(&(*text, name.clone())) {
                seen.push((text, name.clone()));
                warns.push(text.replace("{name}", &name));
            }
        }
    }
    let unknown: Vec<Value> = models
        .iter()
        .filter(|m| scores(m).is_none())
        .map(|m| m["name"].clone())
        .collect();
    json!({"by_need": by_need, "warnings": warns, "unknown": unknown})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_templates_are_valid() {
        assert_eq!(builtin().len(), 7);
        for t in builtin() {
            let clean = clean_template(t, &sv(t, "id")).expect("готовый шаблон проходит проверку");
            assert_eq!(
                clean["slots"].as_array().unwrap().len(),
                t["slots"].as_array().unwrap().len()
            );
        }
    }

    #[test]
    fn all_profiles_compile() {
        let v: Value =
            serde_json::from_str(include_str!("../../../../defaults/models_info.json")).unwrap();
        assert_eq!(
            crate::legion::profiles().len(),
            v["value"]["profiles"].as_array().unwrap().len()
        );
        assert_eq!(
            sv(&profile("cli:claude", "default", "", "").unwrap(), "key"),
            "claude-opus-5-5"
        );
        assert!(profile("node:x", "", "fake", "pc").is_none());
    }

    #[test]
    fn save_reset_delete_cycle() {
        let settings = json!({});
        let tpl = json!({"name": "Мой", "orch": {"mode": "solo"}, "slots": [{"duty": "lead", "need": "code"}]});
        let (st, saved) = save(&settings, &tpl).unwrap();
        let id = sv(&saved, "id");
        assert!(id.starts_with("my-") && id.len() == 11);
        assert_eq!(saved["icon"], "◆");
        assert_eq!(saved["slots"][0]["title"], "lead");
        let s2 = json!({"orch_templates": st});
        let cat = catalog(&s2);
        assert_eq!(cat.len(), 8);
        assert_eq!(cat[7]["builtin"], false);
        // правка своего шаблона сохраняет его место
        let (st2, _) = save(&s2, &json!({"id": id, "name": "Мой 2", "orch": {"mode": "solo"}, "slots": [{"duty": "lead"}]})).unwrap();
        assert_eq!(st2["custom"].as_array().unwrap().len(), 1);
        assert_eq!(st2["custom"][0]["name"], "Мой 2");
        // правка готового — поверх
        let (st3, _) = save(&json!({"orch_templates": st2}), &json!({"id": "math", "name": "М", "orch": {"mode": "solo"}, "slots": [{"duty": "lead"}]})).unwrap();
        let s3 = json!({"orch_templates": st3});
        assert_eq!(catalog(&s3)[4]["edited"], true);
        assert_eq!(catalog(&s3)[4]["name"], "М");
        let st4 = reset(&s3, "math").unwrap();
        assert_eq!(
            catalog(&json!({"orch_templates": st4.clone()}))[4]["edited"],
            false
        );
        assert!(delete(&s3, "math").is_err());
        assert!(reset(&s3, &id).is_err());
        let st5 = delete(&json!({"orch_templates": st4}), &id).unwrap();
        assert!(st5["custom"].as_array().unwrap().is_empty());
    }

    #[test]
    fn clean_template_messages() {
        let e = |v: Value| clean_template(&v, "x").unwrap_err().msg;
        assert_eq!(e(json!([])), "Шаблон: объект");
        assert_eq!(
            e(json!({"slots": []})),
            "Шаблону нужен режим: оркестратор или кооперация"
        );
        assert_eq!(
            e(json!({"orch": {"mode": "solo"}, "slots": []})),
            "В шаблоне от 1 до 8 ролей"
        );
        assert_eq!(
            e(json!({"orch": {"mode": "solo"}, "slots": [{"duty": "worker"}]})),
            "В шаблоне ровно одна ведущая модель (lead)"
        );
        assert_eq!(
            e(
                json!({"orch": {"mode": "solo", "audit": true}, "slots": [{"duty": "lead"}], "name": "a"})
            ),
            "Аудит включён, но в шаблоне нет аудитора"
        );
        assert_eq!(
            e(
                json!({"orch": {"mode": "solo"}, "slots": [{"duty": "lead", "engine": "bad engine"}]})
            ),
            "Некорректная модель роли"
        );
    }

    #[test]
    fn resolve_prefers_local_and_spreads_models() {
        let models = vec![
            json!({"engine": "node:a", "model": "", "name": "A", "side": "local", "ready": true, "efforts": ["low", "medium", "high"], "label": "fake"}),
            json!({"engine": "sky:c", "model": "", "name": "C", "side": "cloud", "ready": true, "efforts": [], "label": "claude-opus-5-5"}),
        ];
        let tpl = builtin().iter().find(|t| t["id"] == "local-first").unwrap();
        let (seats, orch, notes) = resolve(tpl, &models).unwrap();
        assert_eq!(seats[0]["engine"], "node:a");
        assert_eq!(seats[0]["effort"], "medium");
        assert_eq!(seats[1]["engine"], "sky:c");
        assert_eq!(seats[1]["effort"], "");
        assert_eq!(seats[0]["x"], json!(0.15));
        assert_eq!(seats[1]["x"], json!(0.85));
        assert_eq!(orch["mode"], "solo");
        assert!(notes.is_empty());
        let rec = recommend(&describe(&models));
        assert_eq!(rec["unknown"], json!(["A"]));
        assert_eq!(rec["by_need"].as_array().unwrap().len(), 7);
    }

    /// Снимок studio_templates.resolve и models_info.recommend Python-хаба на наборе моделей разных компаний
    /// (templates_parity.json): подбор ролей и рекомендации совпадают.
    #[test]
    fn resolve_and_recommend_match_python_snapshot() {
        let snap: Value = serde_json::from_str(include_str!("templates_parity.json")).unwrap();
        let models = snap["models"].as_array().unwrap().clone();
        for tpl in catalog(&json!({})) {
            let id = sv(&tpl, "id");
            let (seats, orch, notes) = resolve(&tpl, &models).unwrap();
            assert_eq!(
                json!([seats, orch, notes]),
                snap["resolve"][&id],
                "шаблон {id}"
            );
        }
        assert_eq!(recommend(&describe(&models)), snap["recommend"]);
    }
}
