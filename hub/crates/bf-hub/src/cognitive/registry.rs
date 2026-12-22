//! Реестр узлов функциональной сети (cognitive/registry.py): обнаружение моделей, допуски, синхронизация.
//!
//! Узел — OpenAI-совместимый сервер. Опрос строит желаемый набор исполнителей «узел × модель» и приводит к нему
//! диспетчер: новые — регистрирует, пропавшие — после miss_limit промахов выключает, вернувшиеся — включает,
//! лишённые допуска — выключает сразу. Допуск даёт администратор: pinned (узел → операции) или profiles
//! (шаблон имени модели → операции). Запросы к узлам — транспортом хаба (подпись, контур shield).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use serde_json::{json, Value};

use super::adapters::{fingerprint_for, model_family, reachable, LlmNode};
use super::scheduler::{s, Core, Executor};

const MAX_PROFILES: usize = 32;
static GLOB_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.:/@*?\[\]-]{1,100}$").unwrap());

fn jit_default(backend: &str) -> bool {
    backend == "ollama"
}

pub fn base_url(endpoint: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(https?://[^/]+)").unwrap());
    let e = endpoint.trim();
    match RE.captures(e) {
        Some(c) => c[1].to_string(),
        None => endpoint.trim_end_matches('/').to_string(),
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct NodeSpec {
    pub name: String,
    pub endpoint: String,
    pub model: String,
    pub group: String,
    pub allow_jit: Option<bool>,
    pub enabled: bool,
    pub reasoning: String,
}

fn model(id: &str, loaded: Value, mtype: &str, quant: &str, ctx: Value) -> Value {
    json!({"id": id, "loaded": loaded, "type": mtype, "quant": quant, "ctx": ctx})
}

fn get_json(url: &str, timeout: f64) -> Result<Value, &'static str> {
    let app = crate::app::global().ok_or("URLError")?;
    let r = crate::outbound::node_request(
        &app,
        "GET",
        url,
        None,
        vec![("User-Agent".into(), "BlackFoxCognitive/1".into())],
        Duration::from_secs_f64(timeout),
        false,
    )
    .map_err(|e| {
        if e.starts_with("HTTP Error") {
            "HTTPError"
        } else {
            "URLError"
        }
    })?;
    serde_json::from_slice(&r.body).map_err(|_| "JSONDecodeError")
}

fn txt(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(x)) => x.clone(),
        Some(x) if crate::util::truthy(Some(x)) => crate::util::py_str(x),
        _ => String::new(),
    }
}

/// -> {"reachable", "backend", "models", "error"}. Ошибка опроса — данные.
pub fn probe(endpoint: &str, timeout: f64) -> Value {
    let base = base_url(endpoint);
    if let Some(why) = reachable(&base) {
        return json!({"reachable": false, "backend": null, "models": [],
                      "error": crate::util::clip(&format!("unreachable: {why}"), 200)});
    }
    let mut errors = vec![];
    match get_json(&format!("{base}/api/v0/models"), timeout) {
        Ok(v0) => {
            if let Some(rows) = v0.get("data").and_then(Value::as_array) {
                if rows
                    .iter()
                    .all(|m| m.as_object().is_some_and(|o| o.contains_key("state")))
                {
                    let models: Vec<Value> = rows
                        .iter()
                        .filter(|m| crate::util::truthy(m.get("id")))
                        .map(|m| {
                            model(
                                &txt(m.get("id")),
                                json!(m.get("state").and_then(Value::as_str) == Some("loaded")),
                                &txt(m.get("type")),
                                &txt(m.get("quantization")),
                                m.get("max_context_length").cloned().unwrap_or(Value::Null),
                            )
                        })
                        .collect();
                    return json!({"reachable": true, "backend": "lmstudio", "error": "", "models": models});
                }
            }
        }
        Err(e) => errors.push(format!("v0: {e}")),
    }
    match get_json(&format!("{base}/api/tags"), timeout) {
        Ok(tags) => {
            if let Some(list) = tags.get("models").and_then(Value::as_array) {
                let ps: BTreeSet<String> = get_json(&format!("{base}/api/ps"), timeout)
                    .ok()
                    .and_then(|p| p.get("models").and_then(Value::as_array).cloned())
                    .unwrap_or_default()
                    .iter()
                    .map(|m| txt(m.get("name")))
                    .collect();
                let models: Vec<Value> = list
                    .iter()
                    .filter(|m| crate::util::truthy(m.get("name")))
                    .map(|m| {
                        let n = txt(m.get("name"));
                        model(
                            &n,
                            json!(ps.contains(&n)),
                            "",
                            &txt(m.get("details").and_then(|d| d.get("quantization_level"))),
                            Value::Null,
                        )
                    })
                    .collect();
                return json!({"reachable": true, "backend": "ollama", "error": "", "models": models});
            }
        }
        Err(e) => errors.push(format!("tags: {e}")),
    }
    match get_json(&format!("{base}/v1/models"), timeout) {
        Ok(data) => {
            if let Some(rows) = data.get("data").and_then(Value::as_array) {
                let llamacpp = rows.iter().any(|m| crate::util::truthy(m.get("meta")));
                let models: Vec<Value> = rows
                    .iter()
                    .filter(|m| crate::util::truthy(m.get("id")))
                    .map(|m| {
                        model(
                            &txt(m.get("id")),
                            if llamacpp { json!(true) } else { Value::Null },
                            "",
                            "",
                            m.get("meta")
                                .and_then(|x| x.get("n_ctx"))
                                .cloned()
                                .unwrap_or(Value::Null),
                        )
                    })
                    .collect();
                return json!({"reachable": true, "backend": if llamacpp { "llamacpp" } else { "openai" },
                              "error": "", "models": models});
            }
        }
        Err(e) => errors.push(format!("v1: {e}")),
    }
    json!({"reachable": true, "backend": null, "models": [],
           "error": crate::util::clip(&format!("no model listing: {}", errors.join(", ")), 200)})
}

fn is_chat_model(m: &Value) -> bool {
    let t = s(m, "type");
    t != "embeddings" && t != "embedding" && !s(m, "id").to_lowercase().contains("embed")
}

fn usable(m: &Value, backend: &str, allow_jit: Option<bool>) -> bool {
    if !is_chat_model(m) {
        return false;
    }
    match m.get("loaded") {
        None | Some(Value::Null) | Some(Value::Bool(true)) => true,
        _ => allow_jit.unwrap_or_else(|| jit_default(backend)),
    }
}

/// `fnmatch.fnmatchcase`.
pub fn fnmatch(name: &str, pat: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let mut re = String::from("^(?s:");
    let mut i = 0;
    while i < p.len() {
        let c = p[i];
        i += 1;
        match c {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            '[' => {
                let mut j = i;
                if j < p.len() && p[j] == '!' {
                    j += 1;
                }
                if j < p.len() && p[j] == ']' {
                    j += 1;
                }
                while j < p.len() && p[j] != ']' {
                    j += 1;
                }
                if j >= p.len() {
                    re.push_str("\\[");
                } else {
                    let mut stuff: String = p[i..j].iter().collect();
                    i = j + 1;
                    stuff = stuff.replace('\\', "\\\\").replace('[', "\\[");
                    if let Some(rest) = stuff.strip_prefix('!') {
                        stuff = format!("^{rest}");
                    } else if stuff.starts_with('^') {
                        stuff = format!("\\{stuff}");
                    }
                    re.push('[');
                    re.push_str(&stuff);
                    re.push(']');
                }
            }
            other => re.push_str(&regex::escape(&other.to_string())),
        }
    }
    re.push_str(")$");
    Regex::new(&re).is_ok_and(|r| r.is_match(name))
}

fn match_profile(profiles: &[Value], model_id: &str) -> Vec<String> {
    let mid = model_id.to_lowercase();
    let fam = model_family(model_id);
    for p in profiles {
        let pat = s(p, "match").to_lowercase();
        if fnmatch(&mid, &pat) || fnmatch(&fam, &pat) {
            let ops: BTreeSet<String> = p["operations"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            return ops.into_iter().collect();
        }
    }
    vec![]
}

pub type Gate = Box<dyn Fn(&str) -> bool + Send>;

fn gate_ops(ops: Vec<String>, fp: &str, gate: Option<&Gate>) -> (Vec<String>, Vec<String>) {
    match gate {
        Some(g) if !g(fp) => {
            let held: Vec<String> = ops
                .iter()
                .filter(|o| o.starts_with("check:"))
                .cloned()
                .collect();
            (
                ops.into_iter().filter(|o| !held.contains(o)).collect(),
                held,
            )
        }
        _ => (ops, vec![]),
    }
}

pub fn executor_name(node: &str, model_id: &str) -> String {
    let fp = fingerprint_for(model_id);
    let name = format!("{node}.{fp}");
    if name.chars().count() > 64 {
        let h = &super::contracts::sha256_hex(name.as_bytes())[..8];
        let n24: String = node.chars().take(24).collect();
        let f30: String = fp.chars().take(30).collect();
        return format!("{n24}.{}.{h}", f30.trim_end_matches(['_', '.', '-']));
    }
    name
}

/// Проверка settings.cognitive.profiles.
pub fn normalize_profiles(value: &Value, allowed: &BTreeSet<&str>) -> Result<Value, String> {
    let Some(list) = value.as_array().filter(|l| l.len() <= MAX_PROFILES) else {
        return Err(format!(
            "cognitive.profiles: список до {MAX_PROFILES} записей"
        ));
    };
    let mut out = vec![];
    for p in list {
        let ok = p.as_object().is_some_and(|o| {
            o.len() == 2 && o.contains_key("match") && o.contains_key("operations")
        });
        if !ok {
            return Err(
                r#"cognitive.profiles: запись {"match": "...", "operations": [...]}"#.into(),
            );
        }
        if !p["match"].as_str().is_some_and(|m| GLOB_RE.is_match(m)) {
            return Err(
                "cognitive.profiles.match: шаблон имени модели (буквы, цифры, _ . : / @ - * ? [ ])"
                    .into(),
            );
        }
        let ops = p["operations"].as_array();
        let ok = ops.is_some_and(|o| {
            !o.is_empty()
                && o.iter()
                    .all(|x| x.as_str().is_some_and(|x| allowed.contains(x)))
        });
        if !ok {
            return Err(format!(
                "cognitive.profiles.operations: непустой список из {}",
                py_list(allowed.iter().copied())
            ));
        }
        let set: BTreeSet<&str> = ops.unwrap().iter().filter_map(Value::as_str).collect();
        out.push(json!({"match": p["match"], "operations": set.into_iter().collect::<Vec<_>>()}));
    }
    Ok(Value::Array(out))
}

/// Список строк в записи Python: ['a', 'b'].
pub fn py_list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let v: Vec<String> = items.map(|x| format!("'{x}'")).collect();
    format!("[{}]", v.join(", "))
}

pub struct Registry {
    pub miss_limit: i64,
    pub probe_timeout_s: f64,
    pub managed: BTreeMap<String, Value>,
    /// имя исполнителя -> адаптер, в порядке добавления; заменяется целиком
    pub adapters: Arc<Vec<(String, Arc<LlmNode>)>>,
    pub misses: BTreeMap<String, i64>,
    pub probes: BTreeMap<String, Value>,
    pub synced_ms: Option<i64>,
}

impl Default for Registry {
    fn default() -> Self {
        Registry {
            miss_limit: 2,
            probe_timeout_s: 4.0,
            managed: BTreeMap::new(),
            adapters: Arc::new(vec![]),
            misses: BTreeMap::new(),
            probes: BTreeMap::new(),
            synced_ms: None,
        }
    }
}

/// Опрос узлов параллельно (только включённые с адресом).
pub fn probe_all(specs: &[NodeSpec], timeout: f64) -> BTreeMap<String, Value> {
    let live: Vec<&NodeSpec> = specs
        .iter()
        .filter(|s| s.enabled && !s.endpoint.is_empty())
        .collect();
    std::thread::scope(|sc| {
        let hs: Vec<_> = live
            .iter()
            .map(|sp| {
                (
                    sp.name.clone(),
                    sc.spawn(move || probe(&sp.endpoint, timeout)),
                )
            })
            .collect();
        hs.into_iter()
            .map(|(n, h)| (n, h.join().unwrap_or(json!({"reachable": false, "backend": null, "models": [], "error": "probe crashed"}))))
            .collect()
    })
}

/// (desired [(имя, запись)], visible {(узел, модель)}).
pub type Plan = (Vec<(String, Value)>, BTreeSet<(String, String)>);

/// -> [`Plan`].
pub fn plan(
    specs: &[NodeSpec],
    probes: &BTreeMap<String, Value>,
    pinned: &BTreeMap<String, Vec<String>>,
    profiles: &[Value],
    gate: Option<&Gate>,
) -> Plan {
    let mut desired: Vec<(String, Value)> = vec![];
    let mut put = |name: String, v: Value| match desired.iter_mut().find(|(n, _)| *n == name) {
        Some(x) => x.1 = v,
        None => desired.push((name, v)),
    };
    let mut visible = BTreeSet::new();
    for sp in specs {
        let Some(pr) = probes.get(&sp.name).filter(|_| sp.enabled) else {
            continue;
        };
        let group = if sp.group.is_empty() {
            sp.name.clone()
        } else {
            sp.group.clone()
        };
        let backend = s(pr, "backend");
        let models: Vec<Value> = pr["models"].as_array().cloned().unwrap_or_default();
        for m in &models {
            if usable(m, &backend, sp.allow_jit) {
                visible.insert((sp.name.clone(), s(m, "id")));
            }
        }
        if let Some(ops) = pinned.get(&sp.name) {
            if sp.model.is_empty() {
                continue;
            }
            let fam = model_family(&sp.model);
            let listed: Vec<&Value> = models
                .iter()
                .filter(|m| s(m, "id") == sp.model || model_family(&s(m, "id")) == fam)
                .collect();
            let ok = pr["reachable"] == true
                && (models.is_empty() || listed.iter().any(|m| usable(m, &backend, sp.allow_jit)));
            if ok {
                visible.insert((sp.name.clone(), sp.model.clone()));
            }
            let fp = fingerprint_for(&sp.model);
            let set: BTreeSet<String> = ops.iter().cloned().collect();
            let (ops, held) = gate_ops(set.into_iter().collect(), &fp, gate);
            if !ops.is_empty() {
                put(
                    sp.name.clone(),
                    json!({"node": sp.name, "model": sp.model, "endpoint": sp.endpoint,
                    "group": group, "fingerprint": fp, "operations": ops, "gated": held, "kind": "pinned",
                    "up": ok, "reasoning": sp.reasoning}),
                );
            }
            continue;
        }
        for m in &models {
            let id = s(m, "id");
            let fp = fingerprint_for(&id);
            let (ops, held) = gate_ops(match_profile(profiles, &id), &fp, gate);
            if ops.is_empty() || !usable(m, &backend, sp.allow_jit) {
                continue;
            }
            put(
                executor_name(&sp.name, &id),
                json!({"node": sp.name, "model": id, "endpoint": sp.endpoint,
                "group": group, "fingerprint": fp, "operations": ops, "gated": held, "kind": "discovered",
                "up": true, "reasoning": sp.reasoning}),
            );
        }
    }
    (desired, visible)
}

impl Registry {
    /// Привести диспетчер к желаемому набору. -> изменения (они же — в журнал событий).
    pub fn apply(
        &mut self,
        core: &mut Core,
        desired: Vec<(String, Value)>,
        visible: &BTreeSet<(String, String)>,
        now: i64,
    ) -> Vec<Value> {
        let mut changes: Vec<Value> = vec![];
        let mut adapters: Vec<(String, Arc<LlmNode>)> = (*self.adapters).clone();
        let names: BTreeSet<String> = desired.iter().map(|(n, _)| n.clone()).collect();
        for (name, d) in &desired {
            let cur = self.managed.get(name).cloned();
            let same = cur.as_ref().is_some_and(|c| {
                [
                    "model",
                    "endpoint",
                    "group",
                    "fingerprint",
                    "operations",
                    "reasoning",
                ]
                .iter()
                .all(|k| c.get(*k) == d.get(*k))
            });
            if !same {
                if core.executor(name).is_some() && !self.managed.contains_key(name) {
                    changes.push(
                        json!({"event": "node_name_conflict", "executor": name, "node": d["node"]}),
                    );
                    continue;
                }
                let ops: Vec<String> = d["operations"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let ex = match Executor::new(name, &s(d, "fingerprint"), ops, &s(d, "group")) {
                    Ok(e) => e,
                    Err(e) => {
                        changes.push(json!({"event": "registry_error", "executor": name, "error": e.to_string()}));
                        continue;
                    }
                };
                core.register(ex.clone());
                let node = Arc::new(LlmNode::new(
                    ex,
                    &s(d, "endpoint"),
                    &s(d, "model"),
                    &s(d, "reasoning"),
                ));
                match adapters.iter_mut().find(|(n, _)| n == name) {
                    Some(x) => x.1 = node,
                    None => adapters.push((name.clone(), node)),
                }
                self.managed.insert(name.clone(), d.clone());
                self.misses.insert(name.clone(), 0);
                if d["up"] != true {
                    core.set_health(name, false, now);
                }
                changes.push(json!({"event": if cur.is_none() { "node_added" } else { "node_updated" },
                    "executor": name, "node": d["node"], "model": d["model"], "operations": d["operations"],
                    "up": d["up"]}));
                continue;
            }
            self.managed.insert(name.clone(), d.clone());
            if d["up"] == true {
                self.misses.insert(name.clone(), 0);
                if core.executor(name).is_some_and(|e| !e.healthy) {
                    core.set_health(name, true, now);
                    changes.push(
                        json!({"event": "node_restored", "executor": name, "node": d["node"]}),
                    );
                }
            } else {
                self.miss(core, name, &mut changes, "unavailable", now);
            }
        }
        let gone: Vec<String> = self
            .managed
            .keys()
            .filter(|n| !names.contains(*n))
            .cloned()
            .collect();
        for name in gone {
            let d = self.managed[&name].clone();
            if visible.contains(&(s(&d, "node"), s(&d, "model"))) {
                if core.executor(&name).is_some_and(|e| e.healthy) {
                    core.set_health(&name, false, now);
                    changes.push(
                        json!({"event": "node_revoked", "executor": name, "node": d["node"]}),
                    );
                }
                let mut nd = d.clone();
                nd["operations"] = json!([]);
                nd["up"] = json!(false);
                self.managed.insert(name, nd);
            } else {
                self.miss(core, &name, &mut changes, "gone", now);
            }
        }
        self.adapters = Arc::new(adapters);
        self.synced_ms = Some(now);
        for c in &changes {
            let mut c = c.clone();
            let ev = c
                .as_object_mut()
                .and_then(|o| o.remove("event"))
                .unwrap_or_default();
            core.store.log(None, now, ev.as_str().unwrap_or(""), c);
        }
        changes
    }

    fn miss(
        &mut self,
        core: &mut Core,
        name: &str,
        changes: &mut Vec<Value>,
        reason: &str,
        now: i64,
    ) {
        let m = self.misses.entry(name.into()).or_insert(0);
        *m += 1;
        let m = *m;
        if m >= self.miss_limit && core.executor(name).is_some_and(|e| e.healthy) {
            core.set_health(name, false, now);
            changes.push(
                json!({"event": "node_lost", "executor": name, "node": self.managed[name]["node"],
                                "reason": reason, "misses": m}),
            );
        }
    }

    /// Состояние для оператора: узлы, модели, исполнители. Без адресов узлов.
    pub fn snapshot(&self, core: &Core) -> Value {
        let by_model: BTreeMap<(String, String), String> = self
            .managed
            .iter()
            .map(|(n, d)| ((s(d, "node"), s(d, "model")), n.clone()))
            .collect();
        let nodes: Vec<Value> = self
            .probes
            .iter()
            .map(|(node, pr)| {
                let models: Vec<Value> = pr["models"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|mut m| {
                        let id = s(&m, "id");
                        m["family"] = json!(model_family(&id));
                        m["fingerprint"] = json!(fingerprint_for(&id));
                        m["executor"] = json!(by_model.get(&(node.clone(), id)));
                        m
                    })
                    .collect();
                json!({"node": node, "reachable": pr["reachable"], "backend": pr["backend"], "error": pr["error"],
                       "models": models})
            })
            .collect();
        let execs: Vec<Value> = self
            .managed
            .iter()
            .map(|(n, d)| {
                json!({"executor": n, "node": d["node"], "model": d["model"], "fingerprint": d["fingerprint"],
                       "operations": d["operations"], "gated": d.get("gated").cloned().unwrap_or(json!([])),
                       "kind": d["kind"], "healthy": core.executor(n).is_some_and(|e| e.healthy),
                       "misses": self.misses.get(n).copied().unwrap_or(0)})
            })
            .collect();
        json!({"synced_ms": self.synced_ms, "nodes": nodes, "executors": execs})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_and_names() {
        assert!(fnmatch("qwen3.5-2b", "qwen3.5*"));
        assert!(fnmatch("abc", "a[!x]c"));
        assert!(!fnmatch("axc", "a[!x]c"));
        assert!(fnmatch("a[", "a["));
        assert_eq!(
            executor_name("mac", "qwen/qwen3.5-2b@q8_0"),
            "mac.qwen3.5-2b"
        );
        assert_eq!(base_url("http://h:1/v1/chat"), "http://h:1");
    }
}
