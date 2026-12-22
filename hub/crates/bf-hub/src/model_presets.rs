//! Пресеты загрузчика моделей (model_presets.py `node_spec_for`, `catalog_for_node`, `runtime_profiles_for_node`,
//! `CHAT_PRESETS`) и проверка профиля загрузчика агента узла (node_agent.py `tiered_profile`, `check_extra`).
//!
//! Каталог — чистая функция от аппаратного профиля узла и набора моделей; все восемь достижимых сочетаний сняты с
//! Python генератором `tools/rust_model_presets.py` в `defaults/model_presets.json` (вместе с правилами проверки
//! профиля: поля и умолчания, движки и их параметры, типы кэша, шаблоны параметров extra).

use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Map, Value};

const PRESETS_JSON: &str = include_str!("../../../defaults/model_presets.json");

fn table() -> &'static Value {
    static T: OnceLock<Value> = OnceLock::new();
    T.get_or_init(|| serde_json::from_str(PRESETS_JSON).expect("defaults/model_presets.json"))
}

/// Шаблон Python `re` → Rust: `$` в Python совпадает и перед последним переводом строки.
fn py_rx(pat: &str) -> Regex {
    Regex::new(&pat.replace('$', r"(?:\n?\z)")).expect("model_presets regex")
}

fn rx(i: usize) -> &'static Regex {
    static R: OnceLock<[Regex; 3]> = OnceLock::new();
    &R.get_or_init(|| {
        let a = &table()["agent"];
        [
            py_rx(a["extra_flag"].as_str().unwrap_or("^$")),
            py_rx(a["deny_flag"].as_str().unwrap_or("^$")),
            py_rx(a["extra_value"].as_str().unwrap_or("^$")),
        ]
    })[i]
}

/// `node_spec_for(node_key, node_cfg)` -> ключ аппаратного профиля.
pub fn node_spec_for(node_key: &str, node_cfg: &Value) -> String {
    let t = table();
    if t["spec_keys"]
        .as_array()
        .is_some_and(|a| a.iter().any(|k| k == node_key))
    {
        return node_key.to_string();
    }
    let hw = node_cfg
        .get("hardware")
        .filter(|v| crate::util::truthy(Some(v)))
        .map(crate::util::py_str)
        .unwrap_or_default()
        .to_lowercase();
    if hw.contains("apple") || hw.contains("mlx") || hw.contains("mac") {
        "macbook".into()
    } else if hw.contains("3070") || hw.contains("8gb") {
        "laptop_3070".into()
    } else if hw.contains("1650") || hw.contains("4gb") {
        "pc_1650ti".into()
    } else {
        t["default_spec"].as_str().unwrap_or("").to_string()
    }
}

pub fn chat_presets() -> Value {
    table()["chat_presets"].clone()
}

/// `catalog_for_node(node_key, node_cfg)`: карточки моделей с пресетами всех движков и чат-пресеты.
pub fn catalog_for_node(node_key: &str, node_cfg: &Value) -> Value {
    let t = table();
    let spec = node_spec_for(node_key, node_cfg);
    let models = if t["model_keys"]
        .as_array()
        .is_some_and(|a| a.iter().any(|k| k == node_key))
    {
        node_key
    } else {
        "__default__"
    };
    let cat = &t["catalogs"][format!("{spec}|{models}")];
    let mut out = Map::new();
    out.insert("node_key".into(), json!(node_key));
    for (k, v) in cat.as_object().into_iter().flatten() {
        out.insert(k.clone(), v.clone());
    }
    out.insert("chat_presets".into(), chat_presets());
    Value::Object(out)
}

/// `runtime_profiles_for_node(node_key, node_cfg, validate_fn=tiered_profile)`: плоский словарь профилей загрузчика
/// (`<id> @ <движок>` и `<id>` — рекомендуемый движок или первый загрузчик).
pub fn runtime_profiles_for_node(
    node_key: &str,
    node_cfg: &Value,
) -> Result<Map<String, Value>, String> {
    let loaders = &table()["loader_engines"];
    let cat = catalog_for_node(node_key, node_cfg);
    let mut out = Map::new();
    for item in cat["items"].as_array().into_iter().flatten() {
        let rec = item.get("recommended").cloned().unwrap_or(Value::Null);
        let id = crate::util::py_str(&item["id"]);
        let mut first: Option<Value> = None;
        for (eng, prof) in item["engines"].as_object().into_iter().flatten() {
            if !loaders
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == eng))
            {
                continue;
            }
            let clean = tiered_profile(prof, None)?;
            if first.is_none() || rec == json!(eng) {
                first = Some(clean.clone());
            }
            out.insert(format!("{id} @ {eng}"), clean);
        }
        if let Some(f) = first {
            out.insert(id, f);
        }
    }
    Ok(out)
}

/// `check_extra(extra)`: форма пользовательских параметров движка.
fn check_extra(extra: &Value) -> Result<Value, String> {
    let Some(m) = extra.as_object().filter(|m| m.len() <= 60) else {
        return Err("extra: не более 60 параметров".into());
    };
    for (flag, value) in m {
        if !rx(0).is_match(flag) || rx(1).is_match(flag) {
            let f: String = flag.chars().take(60).collect();
            return Err(format!("параметр {f} задавать нельзя"));
        }
        if value == &Value::Bool(true) {
            continue;
        }
        let ok = value
            .as_str()
            .is_some_and(|v| rx(2).is_match(v) && !v.starts_with("--"));
        if !ok {
            return Err(format!(
                "{flag}: в значении только буквы, цифры и знаки . , : + = % | - (без путей и адресов)"
            ));
        }
    }
    Ok(extra.clone())
}

fn is_int(v: &Value) -> bool {
    v.is_i64() || v.is_u64()
}

/// `tiered_profile(raw)`: профиль загрузчика со всеми полями; ошибка — текст ValueError Python.
/// `cpus` — число процессоров для умолчания `threads` (None — этой машины, как `os.cpu_count()`).
pub fn tiered_profile(raw: &Value, cpus: Option<usize>) -> Result<Value, String> {
    let Some(raw) = raw.as_object() else {
        return Err("Профиль должен быть объектом".into());
    };
    let agent = &table()["agent"];
    let cpus = cpus.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
    });
    let mut p = Map::new();
    for (k, v) in [
        ("model_path", json!("")),
        ("exe", json!("")),
        ("port", json!(1237)),
        ("context", json!(4096)),
        ("gpu_layers", json!(-1)),
        ("gpu_gib", json!(8.0)),
        ("ram_gib", json!(16.0)),
        ("disk_offload", json!(true)),
        ("cpu_experts", json!(false)),
        ("moe_cache_mib", json!(0)),
        ("threads", json!(1.max(cpus / 2))),
        ("alias", json!("blackfox-local")),
    ] {
        p.insert(k.into(), v);
    }
    let extra_defaults = agent["profile_extra"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    if raw
        .keys()
        .any(|k| !p.contains_key(k) && !extra_defaults.contains_key(k))
    {
        return Err("Неизвестные поля профиля".into());
    }
    for (k, v) in &extra_defaults {
        p.insert(k.clone(), v.clone());
    }
    for (k, v) in raw {
        p.insert(k.clone(), v.clone());
    }
    let ex = check_extra(&p["extra"])?;
    p.insert("extra".into(), ex);
    for (key, low, high) in [
        ("port", 1024i64, 65535i64),
        ("context", 512, 262144),
        ("gpu_layers", -1, 1024),
        ("threads", 1, 256),
        ("moe_cache_mib", 0, 1048576),
        ("batch", 0, 65536),
        ("ubatch", 0, 65536),
        ("parallel", 1, 64),
        ("main_gpu", -1, 15),
        ("seed", -1, (1i64 << 32) - 1),
        ("draft_tokens", 0, 64),
        ("cache_ram_mib", -1, 1048576),
        ("vram_margin_mib", 0, 65536),
        ("idle_ttl_s", 0, 86400),
    ] {
        let ok = is_int(&p[key]) && p[key].as_i64().is_some_and(|x| (low..=high).contains(&x));
        if !ok {
            return Err(format!("{key}: целое вне диапазона"));
        }
    }
    for key in ["gpu_gib", "ram_gib"] {
        let ok = p[key]
            .as_f64()
            .is_some_and(|x| x.is_finite() && (0.0..=4096.0).contains(&x));
        if !ok {
            return Err(format!("{key}: некорректный бюджет GiB"));
        }
    }
    for key in ["disk_offload", "cpu_experts", "mlock", "mtp"] {
        if !p[key].is_boolean() {
            return Err(format!("{key}: нужен boolean"));
        }
    }
    for key in [
        "model_path",
        "exe",
        "alias",
        "mmproj",
        "draft_model",
        "tensor_split",
    ] {
        let ok = p[key]
            .as_str()
            .is_some_and(|s| s.chars().count() <= 2000 && !s.contains('\0'));
        if !ok {
            return Err(format!("{key}: неверная строка"));
        }
    }
    static ALIAS: OnceLock<Regex> = OnceLock::new();
    let alias_rx = ALIAS.get_or_init(|| Regex::new(r"^[\w.\-]{1,80}$").expect("alias"));
    if !alias_rx.is_match(p["alias"].as_str().unwrap_or("")) {
        return Err("alias: 1–80 букв, цифр, точек, дефисов".into());
    }
    let engines = agent["engines"].as_object().cloned().unwrap_or_default();
    let cache_types: Vec<&str> = agent["cache_types"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let eng_ids: Vec<&str> = engines.keys().map(String::as_str).collect();
    let checks: [(&str, Vec<&str>); 7] = [
        ("engine", eng_ids),
        ("flash_attn", vec!["", "on", "off", "auto"]),
        ("cache_type_k", cache_types.clone()),
        ("cache_type_v", cache_types),
        (
            "split_mode",
            vec!["", "none", "layer", "row", "tensor", "graph"],
        ),
        ("reasoning", vec!["", "on", "off", "auto"]),
        ("experts", vec!["", "ram", "ssd", "auto"]),
    ];
    for (key, allowed) in &checks {
        if !p[*key].as_str().is_some_and(|v| allowed.contains(&v)) {
            return Err(format!("{key}: недопустимое значение"));
        }
    }
    static SPLIT: OnceLock<Regex> = OnceLock::new();
    let split_rx = SPLIT
        .get_or_init(|| Regex::new(r"^\d+(\.\d+)?(,\d+(\.\d+)?){0,15}$").expect("tensor_split"));
    let ts = p["tensor_split"].as_str().unwrap_or("");
    if !ts.is_empty() && !split_rx.is_match(ts) {
        return Err("tensor_split: доли через запятую, например 70,30".into());
    }
    let engine = p["engine"].as_str().unwrap_or("").to_string();
    let spec = &engines[&engine];
    let params: Vec<&str> = spec["params"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut unsupported: Vec<String> = extra_defaults
        .iter()
        .filter(|(k, d)| {
            !matches!(k.as_str(), "engine" | "extra")
                && !py_eq(&p[k.as_str()], d)
                && !params.contains(&k.as_str())
        })
        .map(|(k, _)| k.clone())
        .collect();
    if engine != "llamacpp" && engine != "ik_llama" {
        for k in ["cpu_experts", "moe_cache_mib"] {
            if crate::util::truthy(p.get(k)) {
                unsupported.push(k.into());
            }
        }
    }
    if !unsupported.is_empty() {
        return Err(format!(
            "{} не поддерживает: {}",
            crate::util::py_str(&spec["title"]),
            unsupported.join(", ")
        ));
    }
    Ok(Value::Object(p))
}

/// Равенство значений как `==` в Python (1 == 1.0, False == 0).
fn py_eq(a: &Value, b: &Value) -> bool {
    let num = |v: &Value| match v {
        Value::Bool(x) => Some(f64::from(u8::from(*x))),
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    match (num(a), num(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_and_catalog() {
        assert_eq!(node_spec_for("macbook", &json!({})), "macbook");
        assert_eq!(
            node_spec_for("x", &json!({"hardware": "RTX 3070 8GB"})),
            "laptop_3070"
        );
        assert_eq!(node_spec_for("x", &json!({})), "pc_3060");
        let c = catalog_for_node("x", &json!({"hardware": "GTX 1650"}));
        assert_eq!(c["node_key"], "x");
        assert_eq!(c["items"].as_array().map(Vec::len), Some(3));
        let p = runtime_profiles_for_node("pc_3060", &json!({})).unwrap();
        assert!(p.len() > 3);
    }

    #[test]
    fn profile_checks() {
        let ok = tiered_profile(&json!({"engine": "llamacpp", "context": 8192}), Some(8)).unwrap();
        assert_eq!(ok["threads"], 4);
        assert_eq!(ok["context"], 8192);
        let e = |v: Value| tiered_profile(&v, Some(8)).unwrap_err();
        assert_eq!(e(json!([])), "Профиль должен быть объектом");
        assert_eq!(e(json!({"bogus": 1})), "Неизвестные поля профиля");
        assert_eq!(e(json!({"context": 100})), "context: целое вне диапазона");
        assert_eq!(
            e(json!({"context": 4096.0})),
            "context: целое вне диапазона"
        );
        assert_eq!(
            e(json!({"extra": {"--host": "x"}})),
            "параметр --host задавать нельзя"
        );
        assert_eq!(
            e(json!({"extra": {"--temp": "a/b"}})),
            "--temp: в значении только буквы, цифры и знаки . , : + = % | - (без путей и адресов)"
        );
        assert_eq!(
            e(json!({"engine": "questwend", "threads": 4, "cache_type_k": "q8_0"})),
            "QuestWend не поддерживает: cache_type_k"
        );
        assert_eq!(
            e(json!({"engine": "rustingstrata", "cpu_experts": true})),
            "RustingStrata не поддерживает: cpu_experts"
        );
    }
}
