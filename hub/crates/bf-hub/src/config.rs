//! Настройки и узлы хаба (`hub_parts/02_config.py`, ConfigStore). Файл `data/config.json` того же вида,
//! что пишет Python: откат на Python-хаб читает его без переделки.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::util::{deep_merge, now_iso};

const DEFAULT_SETTINGS: &str = include_str!("../../../defaults/settings.json");
const DEFAULT_NODES: &str = include_str!("../../../defaults/nodes.json");
const RUNTIME: [&str; 4] = ["status", "latency_ms", "last_error", "kind"];

fn embedded(text: &str) -> Value {
    let v: Value = serde_json::from_str(text).expect("вшитые умолчания — корректный JSON");
    v.get("value")
        .cloned()
        .expect("вшитые умолчания: поле value")
}

pub fn default_settings() -> Value {
    embedded(DEFAULT_SETTINGS)
}

pub fn default_nodes() -> Map<String, Value> {
    match embedded(DEFAULT_NODES) {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

pub struct Config {
    path: PathBuf,
    pub nodes: Map<String, Value>,
    pub settings: Value,
    pub foreign: Map<String, Value>,
    pub peer_filter_migrated: bool,
    defaults: Value,
    default_nodes: Map<String, Value>,
}

fn same_shape(a: &Value, b: &Value) -> bool {
    matches!(
        (a, b),
        (Value::Object(_), Value::Object(_)) | (Value::Array(_), Value::Array(_))
    )
}

fn type_name(v: &Value) -> &'static str {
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

/// `merge_saved` (hub_parts/01_defaults.py): значение чужой формы не заменяет словарь или список умолчаний.
pub fn merge_saved(
    base: &Value,
    saved: &Map<String, Value>,
    path: &str,
    foreign: &mut Map<String, Value>,
) -> Value {
    let mut out = base.clone();
    let Some(o) = out.as_object_mut() else {
        return out;
    };
    for (k, v) in saved {
        let wher = format!("{path}.{k}");
        match o.get(k) {
            Some(cur @ Value::Object(_)) if v.is_object() => {
                let m = merge_saved(cur, v.as_object().unwrap(), &wher, foreign);
                o.insert(k.clone(), m);
            }
            Some(cur) if (cur.is_object() || cur.is_array()) && !same_shape(cur, v) => {
                println!(
                    "[!] config.json: {} чужой формы ({}), взято значение по умолчанию",
                    ascii(&wher),
                    type_name(v)
                );
                foreign.insert(wher, v.clone());
            }
            _ => {
                o.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

/// `ascii(s)` Python: repr в кавычках с \u-экранированием не-ASCII.
pub fn ascii(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (' '..='~').contains(&c) => out.push(c),
            c if (c as u32) < 0x100 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if (c as u32) < 0x10000 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out.push('\'');
    out
}

impl Config {
    pub fn load(data_dir: &Path) -> Result<Self, String> {
        let defaults = default_settings();
        let default_nodes = default_nodes();
        let mut cfg = Config {
            path: data_dir.join("config.json"),
            nodes: default_nodes.clone(),
            settings: defaults.clone(),
            foreign: Map::new(),
            peer_filter_migrated: false,
            defaults,
            default_nodes,
        };
        cfg.read()?;
        for node in cfg.nodes.values_mut() {
            if let Some(n) = node.as_object_mut() {
                n.entry("status").or_insert_with(|| "unknown".into());
                n.entry("latency_ms").or_insert_with(|| 0.into());
                n.entry("last_error").or_insert_with(|| "".into());
                n.entry("kind").or_insert_with(|| "".into());
                n.entry("telemetry")
                    .or_insert_with(|| serde_json::json!({"type": "auto"}));
            }
        }
        Ok(cfg)
    }

    fn read(&mut self) -> Result<(), String> {
        let data = match bf_store::read_json(&self.path) {
            Ok(None) => return Ok(()),
            Ok(Some(Value::Object(m))) => m,
            _ => {
                return Err(
                    "config.json unreadable; restore a verified backup before starting the hub"
                        .into(),
                )
            }
        };
        self.foreign = match data.get("foreign") {
            Some(Value::Object(m)) => m.clone(),
            _ => Map::new(),
        };
        match data.get("nodes") {
            Some(Value::Object(saved)) => {
                let mut merged = Map::new();
                for (k, v) in saved {
                    let ok = v.as_object().is_some_and(|o| {
                        o.get("name").is_none_or(Value::is_string)
                            && o.get("endpoint").is_none_or(Value::is_string)
                    });
                    if !ok {
                        println!(
                            "[!] config.json: узел {} чужой формы ({}), не поднят",
                            ascii(k),
                            type_name(v)
                        );
                        self.foreign.insert(format!("nodes.{k}"), v.clone());
                        continue;
                    }
                    let base = self.default_nodes.get(k).cloned().unwrap_or_else(|| {
                        serde_json::json!({"telemetry": {"type": "auto"}, "system_prompt": "", "color": "#64748b", "avatar": "💻",
                                           "enabled": true, "name": k, "endpoint": ""})
                    });
                    merged.insert(
                        k.clone(),
                        merge_saved(
                            &base,
                            v.as_object().unwrap(),
                            &format!("nodes.{k}"),
                            &mut self.foreign,
                        ),
                    );
                }
                self.nodes = merged;
            }
            Some(Value::Null) | None => {}
            Some(other) => {
                self.foreign.insert("nodes".into(), other.clone());
            }
        }
        let s = match data.get("settings") {
            Some(Value::Object(m)) => m.clone(),
            Some(Value::Null) | None => Map::new(),
            Some(other) => {
                self.foreign.insert("settings".into(), other.clone());
                Map::new()
            }
        };
        self.settings = merge_saved(&self.settings, &s, "settings", &mut self.foreign);
        let sky = self.settings.get("sky").cloned().unwrap_or(Value::Null);
        self.settings["sky"] = crate::sky::normalize_settings(&sky, None);
        let has_pf = s
            .get("security")
            .and_then(|x| x.get("network"))
            .and_then(Value::as_object)
            .is_some_and(|n| n.contains_key("peer_filter"));
        if !has_pf {
            // существующий data/ (ADR §2.11, §6.1): фильтр пиров начинает с наблюдения, а не с отказа
            if let Some(n) = self
                .settings
                .pointer_mut("/security/network")
                .and_then(Value::as_object_mut)
            {
                n.insert("peer_filter".into(), "audit".into());
            }
            self.peer_filter_migrated = true;
        }
        if let Some(Value::Array(items)) = s.get("pipeline") {
            let kept = self.records("settings.pipeline", items, |p| p.is_object());
            self.settings["pipeline"] = Value::Array(kept);
        }
        if let Some(Value::Array(items)) = s.get("skills") {
            let kept = self.records("settings.skills", items, |x| {
                x.get("id").is_some_and(Value::is_string) && x.is_object()
            });
            self.settings["skills"] = Value::Array(self.merge_skills(&kept));
        }
        if let Some(o) = self.settings.as_object_mut() {
            o.remove("presets");
        }
        Ok(())
    }

    fn records(
        &mut self,
        path: &str,
        items: &[Value],
        fits: impl Fn(&Value) -> bool,
    ) -> Vec<Value> {
        let odd: Vec<Value> = items.iter().filter(|x| !fits(x)).cloned().collect();
        if !odd.is_empty() {
            println!(
                "[!] config.json: {} записей {} чужой формы",
                odd.len(),
                path
            );
            self.foreign.insert(path.into(), Value::Array(odd));
        }
        items.iter().filter(|x| fits(x)).cloned().collect()
    }

    /// Встроенные навыки (правка параметров разрешена) и свои.
    pub fn merge_skills(&self, saved: &[Value]) -> Vec<Value> {
        let builtin = self
            .defaults
            .get("skills")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let id = |v: &Value| {
            v.get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let mut out = Vec::new();
        for b in &builtin {
            let mut s = b.clone();
            if let Some(found) = saved.iter().rev().find(|x| id(x) == id(b)) {
                for f in [
                    "params",
                    "addendum",
                    "web",
                    "web_results",
                    "web_pages",
                    "name",
                    "desc",
                    "icon",
                    "hidden",
                ] {
                    if let Some(v) = found.get(f) {
                        s[f] = v.clone();
                    }
                }
            }
            out.push(s);
        }
        let ids: Vec<String> = builtin.iter().map(id).collect();
        for s in saved {
            let sid = id(s);
            if !sid.is_empty() && !crate::util::truthy(s.get("builtin")) && !ids.contains(&sid) {
                out.push(s.clone());
            }
        }
        out
    }

    pub fn save(&mut self) -> Result<(), String> {
        if let Some(sec) = self
            .settings
            .get_mut("security")
            .and_then(Value::as_object_mut)
        {
            for k in [
                "agent_secret_set",
                "admin_password_set",
                "user_password_set",
            ] {
                sec.remove(k);
            }
        }
        let mut nodes_out = Map::new();
        for (k, cfg) in &self.nodes {
            let mut c = cfg.clone();
            if let Some(o) = c.as_object_mut() {
                for r in RUNTIME {
                    o.remove(r);
                }
            }
            nodes_out.insert(k.clone(), c);
        }
        let mut payload = Map::new();
        payload.insert("nodes".into(), Value::Object(nodes_out));
        payload.insert(
            "node_order".into(),
            Value::Array(
                self.nodes
                    .keys()
                    .map(|k| Value::String(k.clone()))
                    .collect(),
            ),
        );
        payload.insert("settings".into(), self.settings.clone());
        payload.insert("saved_at".into(), now_iso().into());
        if !self.foreign.is_empty() {
            payload.insert("foreign".into(), Value::Object(self.foreign.clone()));
        }
        let text = bf_proto::pyjson::to_string_indent(&Value::Object(payload), 2)
            .map_err(|e| e.to_string())?;
        bf_store::write_atomic(&self.path, text.as_bytes(), false).map_err(|e| e.to_string())
    }

    /// `update_settings` для разделов-словарей (deep_merge) и списков pipeline/skills.
    pub fn update_settings(&mut self, body: &Value) -> Result<(), String> {
        let Some(b) = body.as_object() else {
            return Ok(());
        };
        if let Some(c) = b.get("chat_limits") {
            crate::threads::validate_limits(c)?;
        }
        let mut body = body.clone();
        if let Some(h) = body.pointer("/llm/history_turns").cloned() {
            body["llm"]["history_turns"] = Value::from(crate::threads::history_limit(&h)?);
        }
        let b = body.as_object().unwrap();
        if let Some(Value::Object(t)) = b.get("tools") {
            if let Some(g) = t.get("gui_approve") {
                if g != "auto" && g != "confirm" {
                    return Err("Одобрения GUI: auto или confirm".into());
                }
            }
        }
        for section in [
            "llm",
            "telemetry",
            "connection",
            "admin",
            "council",
            "security",
            "synapse",
            "tools",
            "files",
            "memory",
            "hub_context",
            "runtime",
            "chat_limits",
            "memory_control",
        ] {
            if let Some(v @ Value::Object(_)) = b.get(section) {
                let cur = self
                    .settings
                    .get(section)
                    .filter(|x| x.is_object())
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                self.settings[section] = deep_merge(&cur, v);
            }
        }
        if let Some(Value::Array(p)) = b.get("pipeline") {
            let out: Vec<Value> = p
                .iter()
                .filter(|s| crate::util::truthy(s.get("node")))
                .map(|s| {
                    serde_json::json!({"node": s.get("node").cloned().unwrap_or("".into()), "label": s.get("label").cloned().unwrap_or("".into()),
                                       "prompt": s.get("prompt").cloned().unwrap_or("".into())})
                })
                .collect();
            self.settings["pipeline"] = Value::Array(out);
        }
        if let Some(Value::Array(list)) = b.get("skills") {
            let num = |v: Option<&Value>, d: i64| match v {
                Some(x) if crate::util::truthy(Some(x)) => x
                    .as_i64()
                    .or_else(|| x.as_f64().map(|f| f.trunc() as i64))
                    .or_else(|| {
                        x.as_str()
                            .and_then(|s| crate::security::py_strip(s).parse().ok())
                    })
                    .unwrap_or(d),
                _ => d,
            };
            let cleaned: Vec<Value> = list.iter().filter(|s| s.is_object()).map(|s| {
                let id = match s.get("id") {
                    Some(v) if crate::util::truthy(Some(v)) => v.clone(),
                    _ => Value::from(format!("s_{}", hex::encode(crate::util::random_bytes(3)))),
                };
                let g = |k: &str, d: Value| s.get(k).cloned().unwrap_or(d);
                let t = |k: &str| Value::Bool(crate::util::truthy(s.get(k)));
                serde_json::json!({"id": id, "icon": g("icon", "✨".into()), "name": g("name", "".into()), "desc": g("desc", "".into()),
                    "builtin": t("builtin"), "params": if crate::util::truthy(s.get("params")) { s["params"].clone() } else { serde_json::json!({}) },
                    "addendum": g("addendum", "".into()), "web": t("web"), "web_results": num(s.get("web_results"), 5),
                    "web_pages": num(s.get("web_pages"), 3), "hidden": t("hidden")})
            }).collect();
            self.settings["skills"] = Value::Array(self.merge_skills(&cleaned));
        }
        if let Some(Value::Object(sky)) = b.get("sky") {
            let cur = self
                .settings
                .get("sky")
                .cloned()
                .unwrap_or(Value::Object(Map::new()));
            self.settings["sky"] =
                crate::sky::normalize_settings(&Value::Object(sky.clone()), Some(&cur));
        }
        if let Some(c @ Value::Object(_)) = b.get("cognitive") {
            self.settings["cognitive"] =
                crate::cognitive::normalize_settings(c, self.settings.get("cognitive"))?;
        }
        self.save()
    }

    /// `update_node`: правка полей узла из формы.
    pub fn update_node(&mut self, key: &str, body: &Value) -> Result<(), String> {
        const EDITABLE: [&str; 17] = [
            "name",
            "tag",
            "role",
            "hardware",
            "location",
            "endpoint",
            "model",
            "enabled",
            "color",
            "avatar",
            "system_prompt",
            "timeout_s",
            "exec_enabled",
            "gui_enabled",
            "vision",
            "keep_awake",
            "engine_pin",
        ];
        const FLAGS: [&str; 6] = [
            "enabled",
            "exec_enabled",
            "gui_enabled",
            "vision",
            "keep_awake",
            "engine_pin",
        ];
        let Some(cfg) = self.nodes.get_mut(key).and_then(Value::as_object_mut) else {
            return Ok(());
        };
        for f in EDITABLE {
            let Some(v) = body.get(f) else { continue };
            let mut val = match v {
                Value::String(s) => Value::String(crate::security::py_strip(s).to_string()),
                other => other.clone(),
            };
            if FLAGS.contains(&f) {
                val = Value::Bool(crate::util::truthy(Some(v)));
            }
            if f == "timeout_s" {
                val = match v {
                    Value::Null => Value::Null,
                    Value::String(s) if s.is_empty() => Value::Null,
                    Value::Number(n) => n
                        .as_i64()
                        .map(Value::from)
                        .or_else(|| n.as_f64().map(|x| Value::from(x.trunc() as i64)))
                        .unwrap_or(Value::Null),
                    Value::Bool(b) => Value::from(*b as i64),
                    Value::String(s) => crate::security::py_strip(s)
                        .parse::<i64>()
                        .map(Value::from)
                        .unwrap_or(Value::Null),
                    _ => Value::Null,
                };
            }
            cfg.insert(f.into(), val);
        }
        if let Some(Value::Object(t)) = body.get("telemetry") {
            let sv = |k: &str| {
                t.get(k)
                    .and_then(Value::as_str)
                    .map(|s| crate::security::py_strip(s).to_string())
                    .unwrap_or_default()
            };
            let ty = match t.get("type") {
                None => "auto".to_string(),
                Some(v) if !crate::util::truthy(Some(v)) => "auto".to_string(),
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
            };
            cfg.insert(
                "telemetry".into(),
                serde_json::json!({"type": ty, "url": sv("url"), "gpu_match": sv("gpu_match")}),
            );
        }
        if let Some(Value::Object(l)) = body.get("launch") {
            let mut out = Map::new();
            for k in [
                "model_path",
                "port",
                "ctx",
                "ngl",
                "device",
                "alias",
                "parallel",
            ] {
                if let Some(v) = l.get(k) {
                    out.insert(k.into(), v.clone());
                }
            }
            cfg.insert("launch".into(), Value::Object(out));
        }
        self.save()
    }

    /// `add_node`: новый узел, ключ из key/name.
    pub fn add_node(&mut self, body: &Value, default_prompt: &str) -> Result<String, String> {
        let src = [body.get("key"), body.get("name")]
            .into_iter()
            .flatten()
            .find(|v| crate::util::truthy(Some(v)))
            .and_then(Value::as_str)
            .unwrap_or("node")
            .to_lowercase();
        let mut base = String::new();
        let mut gap = false;
        for c in src.chars() {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
                if gap {
                    base.push('_');
                }
                gap = false;
                base.push(c);
            } else {
                gap = true;
            }
        }
        if gap {
            base.push('_');
        }
        let base = base.trim_matches('_').to_string();
        let base = if base.is_empty() {
            "node".to_string()
        } else {
            base
        };
        let mut key = base.clone();
        let mut i = 2;
        while self.nodes.contains_key(&key) {
            key = format!("{base}_{i}");
            i += 1;
        }
        let or = |k: &str, d: Value| match body.get(k) {
            Some(v) if crate::util::truthy(Some(v)) => v.clone(),
            _ => d,
        };
        let strip = |k: &str| {
            body.get(k)
                .and_then(Value::as_str)
                .map(|s| crate::security::py_strip(s).to_string())
                .unwrap_or_default()
        };
        let tag: String = key.to_uppercase().chars().take(10).collect();
        let cfg = serde_json::json!({"name": or("name", key.clone().into()), "tag": or("tag", tag.into()), "role": or("role", "Универсальный ассистент".into()),
            "hardware": or("hardware", "".into()), "location": or("location", "".into()), "endpoint": strip("endpoint"),
            "model": strip("model"), "enabled": true, "color": or("color", "#a78bfa".into()), "avatar": or("avatar", "🖥️".into()),
            "telemetry": or("telemetry", serde_json::json!({"type": "auto"})), "system_prompt": or("system_prompt", default_prompt.into()),
            "status": "unknown", "latency_ms": 0, "last_error": "", "kind": ""});
        self.nodes.insert(key.clone(), cfg);
        self.save()?;
        Ok(key)
    }

    /// `delete_node`: последний узел не удаляется.
    pub fn delete_node(&mut self, key: &str) -> Result<bool, String> {
        if !self.nodes.contains_key(key) || self.nodes.len() <= 1 {
            return Ok(false);
        }
        self.nodes.shift_remove(key);
        if let Some(Value::Array(p)) = self.settings.get_mut("pipeline") {
            p.retain(|s| s.get("node").and_then(Value::as_str) != Some(key));
        }
        self.save()?;
        Ok(true)
    }

    pub fn reset_node_prompt(&mut self, key: &str) -> Result<(), String> {
        let Some(d) = self.default_nodes.get(key).cloned() else {
            return Ok(());
        };
        if let Some(cfg) = self.nodes.get_mut(key).and_then(Value::as_object_mut) {
            for f in ["system_prompt", "role", "tag"] {
                cfg.insert(f.into(), d.get(f).cloned().unwrap_or(Value::Null));
            }
        }
        self.save()
    }

    pub fn sec(&self) -> &Map<String, Value> {
        crate::util::obj(self.settings.get("security"))
    }

    pub fn port(&self) -> u16 {
        self.settings
            .pointer("/connection/port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(8765)
    }

    pub fn tunnel_host(&self) -> String {
        self.settings
            .pointer("/connection/tunnel_host")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    pub fn defaults(&self) -> &Value {
        &self.defaults
    }
}
