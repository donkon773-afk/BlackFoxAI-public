//! Вкладка «Агентные системы»: `/api/agents` (hub_parts/26_mcp.py `r_agents`, agent_systems/__init__.py).
//!
//! Каталог — `agent_systems/registry.json` (читается на каждый запрос, проверка формы как в `load_registry`).
//! Перенесён агент `hub-optimizer` (agent_systems/hub_optimizer.py + ядро hub_optimizer_agent.py 1.1.0):
//! чистые расчёты над очищенным снимком кластера, решения — только рекомендации.
//! Панели агентов-скиллов (`skill_agent`) работают через Студию (`studio::panel_call`) в области `agent:<учётная запись>`.
//! `mistral_dev`: хаб не передаёт модулю службу прямого доступа (ctx.dev), поэтому, как и в Python, он отвечает 403.

use crate::api::Ctx;
use crate::http::Resp;
use crate::util::{py_str, truthy};
use serde_json::{json, Map, Value};
use std::time::Instant;

const PUBLIC_FIELDS: &[&str] = &[
    "id", "type", "title", "subtitle", "about", "kind", "status", "author", "added", "accent",
    "tags", "page", "actions", "open", "source", "skill",
];
const MAX_ARGS_CHARS: usize = 20000;

#[derive(Debug)]
struct AgentErr(u16, String);

fn aerr(status: u16, msg: impl Into<String>) -> AgentErr {
    AgentErr(status, msg.into())
}

fn re_match(re: &str, s: &str) -> bool {
    regex::Regex::new(re).is_ok_and(|r| r.is_match(s))
}

/// `load_registry()`: записи каталога после проверки формы.
fn load_registry(path: &std::path::Path) -> Result<Vec<Map<String, Value>>, String> {
    // агентные системы — модули Python рядом с хабом (agent_systems/); у хаба из одного EXE их нет — каталог пуст
    let text = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        r => r.map_err(|e| format!("registry.json: {e}"))?,
    };
    let data: Value = serde_json::from_str(&text).map_err(|e| format!("registry.json: {e}"))?;
    let Some(agents) = data.get("agents").and_then(Value::as_array) else {
        return Err("registry.json: нет списка agents".into());
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = vec![];
    for a in agents {
        let aid = a.get("id").and_then(Value::as_str).unwrap_or("");
        if !re_match(r"^[a-z][a-z0-9-]{1,40}$", aid) || !seen.insert(aid.to_string()) {
            return Err(format!("registry.json: неверный или повторный id {aid:?}"));
        }
        let mut a = a.as_object().cloned().unwrap_or_default();
        if !a.contains_key("type") {
            a.insert("type".into(), json!("panel"));
        }
        let ty = a["type"].as_str().unwrap_or("");
        if ty == "link" {
            let tab = a
                .get("open")
                .and_then(|o| o.get("tab"))
                .and_then(Value::as_str);
            if !tab.is_some_and(|t| re_match(r"^[a-z]{2,20}$", t)) {
                return Err(format!(
                    "registry.json: {aid} — для ссылки нужна вкладка open.tab"
                ));
            }
            if ["module", "page", "actions"]
                .iter()
                .any(|k| a.contains_key(*k))
            {
                return Err(format!(
                    "registry.json: {aid} — у ссылки нет модуля, страницы и действий"
                ));
            }
            out.push(a);
            continue;
        }
        if ty != "panel" {
            return Err(format!("registry.json: {aid} — тип записи panel или link"));
        }
        if !a
            .get("module")
            .and_then(Value::as_str)
            .is_some_and(|m| re_match(r"^[a-z][a-z0-9_]{1,40}$", m))
        {
            return Err(format!("registry.json: {aid} — неверное имя модуля"));
        }
        if !a
            .get("page")
            .and_then(Value::as_str)
            .is_some_and(|p| re_match(r"^agents/[a-z0-9-]{1,40}/index\.html$", p))
        {
            return Err(format!(
                "registry.json: {aid} — страница должна лежать в agents/<id>/index.html"
            ));
        }
        let ok_actions = a.get("actions").and_then(Value::as_array).is_some_and(|l| {
            !l.is_empty()
                && l.iter().all(|x| {
                    x.as_str()
                        .is_some_and(|s| re_match(r"^[a-z][a-z0-9_]{0,30}$", s))
                })
        });
        if !ok_actions {
            return Err(format!("registry.json: {aid} — неверный список действий"));
        }
        if let Some(s) = a.get("skill") {
            if !s
                .as_str()
                .is_some_and(|s| re_match(r"^[a-z][a-z0-9.-]{1,60}$", s))
            {
                return Err(format!("registry.json: {aid} — неверное имя скилла"));
            }
        }
        out.push(a);
    }
    Ok(out)
}

/// `module_for(entry)`: действия, которые объявляет модуль, или причина недоступности.
fn module_actions(module: &str) -> Result<&'static [&'static str], (String, String)> {
    match module {
        "hub_optimizer" => Ok(&["plan", "simulate"]),
        "skill_agent" => Ok(skill_agent::ACTIONS),
        "mistral_dev" => Ok(&["state", "send", "poll", "stop", "reset"]),
        m => Err((
            "ModuleNotFoundError".into(),
            format!("No module named 'agent_systems.{m}'"),
        )),
    }
}

fn check_module(entry: &Map<String, Value>) -> Result<(), (String, String)> {
    let declared = module_actions(entry["module"].as_str().unwrap_or(""))?;
    let missing: Vec<&str> = entry["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|x| !declared.contains(x))
        .collect();
    if !missing.is_empty() {
        return Err((
            "ImportError".into(),
            format!(
                "{}: модуль не объявляет {}",
                py_str(&entry["id"]),
                missing.join(", ")
            ),
        ));
    }
    Ok(())
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn catalog(path: &std::path::Path) -> Result<Vec<Value>, String> {
    let mut out = vec![];
    for entry in load_registry(path)? {
        let mut item = Map::new();
        for k in PUBLIC_FIELDS {
            if let Some(v) = entry.get(*k) {
                item.insert((*k).into(), v.clone());
            }
        }
        if entry["type"] == "link" {
            item.insert("available".into(), json!(true));
        } else {
            match check_module(&entry) {
                Ok(()) => {
                    item.insert("available".into(), json!(true));
                }
                Err((kind, msg)) => {
                    item.insert("available".into(), json!(false));
                    item.insert(
                        "problem".into(),
                        json!(format!("{kind}: {}", clip(&msg, 160))),
                    );
                }
            }
        }
        out.push(Value::Object(item));
    }
    Ok(out)
}

/// `call(agent_id, action, args, ctx)`.
fn call(
    c: &mut Ctx<'_>,
    path: &std::path::Path,
    aid: &str,
    op: &str,
    args: &Value,
) -> Result<Value, AgentErr> {
    let reg = load_registry(path).map_err(|e| aerr(500, e))?;
    let entry = reg
        .into_iter()
        .find(|a| a["id"] == aid)
        .ok_or_else(|| aerr(404, "Неизвестный агент"))?;
    if entry["type"] == "link" {
        return Err(aerr(
            400,
            "У этого агента нет панели: он работает на своей вкладке хаба",
        ));
    }
    if !entry["actions"]
        .as_array()
        .is_some_and(|l| l.iter().any(|x| x == op))
    {
        return Err(aerr(400, "Неизвестное действие агента"));
    }
    if !args.is_object() {
        return Err(aerr(400, "args должен быть объектом"));
    }
    if crate::util::dumps(args).chars().count() > MAX_ARGS_CHARS {
        return Err(aerr(413, "Слишком большие аргументы"));
    }
    if let Err((_, msg)) = check_module(&entry) {
        return Err(aerr(503, format!("Агент недоступен: {}", clip(&msg, 160))));
    }
    match entry["module"].as_str().unwrap_or("") {
        "skill_agent" => return skill_agent::handle(c, op, args, &entry).map(|r| tag(r, aid, op)),
        "mistral_dev" => {
            return Err(aerr(
                403,
                "Агент разработки доступен только супер-администратору",
            ))
        }
        _ => {}
    }
    let app = c.app;
    let telemetry = crate::mcp::telemetry_view(None);
    let nodes = crate::mcp::nodes(app, false);
    let mut result = optimizer::handle(op, args, telemetry, nodes)?;
    if let Some(m) = result.as_object_mut() {
        m.insert("agent".into(), json!(aid));
        m.insert("action".into(), json!(op));
    }
    Ok(result)
}

fn tag(mut result: Value, aid: &str, op: &str) -> Value {
    if let Some(m) = result.as_object_mut() {
        m.insert("agent".into(), json!(aid));
        m.insert("action".into(), json!(op));
    }
    result
}

fn r_agents(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let act = match body.get("action") {
        Some(v) if truthy(Some(v)) => py_str(v),
        _ => "list".into(),
    };
    let path = c.app.base.join("agent_systems").join("registry.json");
    let admin = crate::app::is_admin_role(c.app.client_role(c.req).as_deref());
    let res = match act.as_str() {
        "list" => catalog(&path)
            .map(|agents| json!({"agents": agents, "read_only": !admin}))
            .map_err(|e| aerr(500, e)),
        "call" => {
            if !admin {
                return c.ok(403, json!({"error": "Выдано право на просмотр каталога"}));
            }
            let aid = clip(
                &body
                    .get("id")
                    .filter(|v| truthy(Some(v)))
                    .map(py_str)
                    .unwrap_or_default(),
                64,
            );
            let op = clip(
                &body
                    .get("op")
                    .filter(|v| truthy(Some(v)))
                    .map(py_str)
                    .unwrap_or_default(),
                40,
            );
            let args = match body.get("args") {
                None | Some(Value::Null) => json!({}),
                Some(v) => v.clone(),
            };
            call(c, &path, &aid, &op, &args)
        }
        _ => return c.ok(400, json!({"error": "action: list | call"})),
    };
    match res {
        Ok(v) => c.ok(200, v),
        Err(AgentErr(500, e)) => {
            eprintln!("[!] агенты: {}", clip(&e, 800));
            c.ok(
                500,
                json!({"error": "Внутренняя ошибка агента (ValueError)"}),
            )
        }
        Err(AgentErr(st, e)) => c.ok(st, json!({"error": e})),
    }
}

pub fn post_handler(path: &str) -> Option<crate::api::Handler> {
    match path {
        "/api/agents" => Some(r_agents),
        _ => None,
    }
}

/// hub-optimizer: адаптер (hub_optimizer.py) и ядро (hub_optimizer_agent.py 1.1.0).
mod optimizer {
    use super::{aerr, AgentErr};
    use crate::util::{py_str, truthy};
    use serde_json::{json, Map, Value};

    pub const AGENT_VERSION: &str = "1.1.0";
    const LATENCY_REF_MS: f64 = 200.0;
    const TEMP_WARN_C: f64 = 80.0;
    const TEMP_GOOD_C: f64 = 60.0;
    const GPU_MEM_WARN_PCT: f64 = 90.0;
    const RAM_WARN_PCT: f64 = 90.0;
    const MIN_NODES_COUNCIL: usize = 3;
    const MIN_NODES_PIPELINE: usize = 2;
    const MODEL_VRAM_GB: &[(&str, f64)] = &[
        ("gpt-oss-20b", 13.0),
        ("27b", 16.5),
        ("20b", 13.0),
        ("14b", 9.0),
        ("9b", 5.8),
        ("8b", 5.5),
        ("7b", 4.8),
        ("3b", 2.5),
    ];

    pub struct TaskClass {
        pub id: &'static str,
        pub desc: &'static str,
        pub requires: &'static [&'static str],
        pub prefer: &'static [&'static str],
        pub mode: &'static str,
    }

    pub const TASK_CLASSES: &[TaskClass] = &[
        TaskClass {
            id: "chat",
            desc: "Обычный диалог, быстрые вопросы",
            requires: &[],
            prefer: &[],
            mode: "single",
        },
        TaskClass {
            id: "code",
            desc: "Разработка и правки кода",
            requires: &[],
            prefer: &["exec_enabled", "coder_model"],
            mode: "single",
        },
        TaskClass {
            id: "redteam",
            desc: "Атаки/пентест, требуется исполнение команд на узле",
            requires: &["exec_enabled"],
            prefer: &[],
            mode: "single",
        },
        TaskClass {
            id: "vision",
            desc: "Работа с изображениями",
            requires: &["vision"],
            prefer: &[],
            mode: "single",
        },
        TaskClass {
            id: "review",
            desc: "Ревью/критика результата, консилиум",
            requires: &[],
            prefer: &[],
            mode: "council",
        },
        TaskClass {
            id: "analysis",
            desc: "Глубокий анализ, многоэтапная работа",
            requires: &[],
            prefer: &[],
            mode: "pipeline",
        },
    ];

    fn spec(id: &str) -> &'static TaskClass {
        TASK_CLASSES
            .iter()
            .find(|t| t.id == id)
            .unwrap_or(&TASK_CLASSES[0])
    }

    /// `round(x, n)` Python: верно округлённое десятичное представление.
    fn round(x: f64, n: usize) -> f64 {
        format!("{x:.n$}").parse().unwrap_or(x)
    }

    /// `_pct(x)`: число (не bool) или None.
    fn pct(v: Option<&Value>) -> Option<f64> {
        v.and_then(Value::as_f64)
    }

    fn clamp(v: f64) -> f64 {
        v.clamp(0.0, 1.0)
    }

    /// `str(x)` для f-строк: None → "None".
    fn s(v: Option<&Value>) -> String {
        match v {
            None | Some(Value::Null) => "None".into(),
            Some(Value::Bool(b)) => if *b { "True" } else { "False" }.into(),
            Some(Value::Number(n)) if n.is_f64() => {
                bf_proto::pyjson::py_float_repr(n.as_f64().unwrap_or(0.0))
            }
            Some(v) => py_str(v),
        }
    }

    fn obj(v: Option<&Value>) -> Map<String, Value> {
        v.and_then(Value::as_object).cloned().unwrap_or_default()
    }

    pub fn estimate_model_vram_gb(model: Option<&Value>) -> Option<f64> {
        let mid = model
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())?
            .to_lowercase();
        for (token, vram) in MODEL_VRAM_GB {
            if mid.contains(token) {
                return Some(*vram);
            }
        }
        let re = regex::Regex::new(r"(\d+(?:\.\d+)?)\s*b\b").ok()?;
        let m = re.captures(&mid)?;
        let x: f64 = m[1].parse().ok()?;
        Some(round(x * 0.55, 1))
    }

    struct NodeScore {
        key: String,
        name: Value,
        score: f64,
        online: bool,
        llm_online: bool,
        reasons: Vec<String>,
        warnings: Vec<String>,
    }

    struct Anomaly {
        level: &'static str,
        node: String,
        code: String,
        message: String,
        action: &'static str,
    }

    impl Anomaly {
        fn as_dict(&self) -> Value {
            json!({"level": self.level, "node": self.node, "code": self.code, "message": self.message, "action": self.action})
        }
    }

    struct Route {
        mode: &'static str,
        primary: Option<String>,
        fallback: Option<String>,
        candidates: Vec<String>,
        reasons: Vec<String>,
        warnings: Vec<String>,
    }

    pub struct HubOptimizer {
        t_nodes: Map<String, Value>,
        n_nodes: Map<String, Value>,
    }

    impl HubOptimizer {
        pub fn new(telemetry: &Value, nodes: &[Value]) -> Self {
            let mut t_nodes = Map::new();
            if let Some(m) = telemetry.get("nodes").and_then(Value::as_object) {
                for (k, v) in m {
                    if v.is_object() {
                        t_nodes.insert(k.clone(), v.clone());
                    }
                }
            }
            let mut n_nodes = Map::new();
            for n in nodes {
                if let Some(k) = n.get("key").filter(|k| truthy(Some(k))) {
                    n_nodes.insert(py_str(k), n.clone());
                }
            }
            HubOptimizer { t_nodes, n_nodes }
        }

        /// `_node(key)`: дескриптор узла + телеметрия.
        fn node(&self, key: &str) -> Map<String, Value> {
            let desc = obj(self.n_nodes.get(key));
            let tel = obj(self.t_nodes.get(key));
            let mut m = desc.clone();
            m.insert("key".into(), json!(key));
            if !m.contains_key("name") {
                let n = tel
                    .get("hostname")
                    .filter(|h| truthy(Some(h)))
                    .cloned()
                    .unwrap_or(json!(key));
                m.insert("name".into(), n);
            }
            let status = match desc.get("status") {
                Some(v) if truthy(Some(v)) => v.clone(),
                _ => json!(if truthy(tel.get("online")) {
                    "online"
                } else {
                    "offline"
                }),
            };
            m.insert("status".into(), status);
            m.insert("telemetry".into(), Value::Object(tel));
            m
        }

        fn all_keys(&self) -> Vec<String> {
            let mut k: Vec<String> = self
                .n_nodes
                .keys()
                .chain(self.t_nodes.keys())
                .cloned()
                .collect();
            k.sort();
            k.dedup();
            k
        }

        fn is_online(n: &Map<String, Value>) -> bool {
            n.get("status").and_then(Value::as_str) == Some("online")
                || truthy(n["telemetry"].get("online"))
        }

        fn is_llm_online(n: &Map<String, Value>) -> bool {
            let net = n["telemetry"].get("net").filter(|v| truthy(Some(v)));
            match net
                .and_then(|x| x.get("llm_status"))
                .and_then(Value::as_str)
            {
                Some(st) => matches!(
                    st.to_lowercase().as_str(),
                    "online" | "ok" | "ready" | "idle"
                ),
                None => Self::is_online(n),
            }
        }

        fn gpus(n: &Map<String, Value>) -> Vec<Value> {
            n["telemetry"]
                .get("gpus")
                .and_then(Value::as_array)
                .map(|l| l.iter().filter(|g| g.is_object()).cloned().collect())
                .unwrap_or_default()
        }

        pub fn node_view(&self, key: &str) -> Map<String, Value> {
            if self.n_nodes.contains_key(key) || self.t_nodes.contains_key(key) {
                self.node(key)
            } else {
                Map::new()
            }
        }

        fn tget<'a>(n: &'a Map<String, Value>, part: &str, field: &str) -> Option<&'a Value> {
            n["telemetry"].get(part).and_then(|p| p.get(field))
        }

        fn score_nodes(&self) -> Vec<NodeScore> {
            let mut scores = vec![];
            for key in self.all_keys() {
                let node = self.node(&key);
                let name = match node.get("name") {
                    Some(v) if truthy(Some(v)) => v.clone(),
                    _ => json!(key),
                };
                let mut ns = NodeScore {
                    key: key.clone(),
                    name,
                    score: 0.0,
                    online: Self::is_online(&node),
                    llm_online: Self::is_llm_online(&node),
                    reasons: vec![],
                    warnings: vec![],
                };
                if !ns.online {
                    let err = truthy(node["telemetry"].get("has_error"));
                    ns.reasons.push(format!(
                        "узел офлайн{}",
                        if err {
                            " (флаг ошибки у агента узла)"
                        } else {
                            ""
                        }
                    ));
                    scores.push(ns);
                    continue;
                }
                if ns.llm_online {
                    ns.score += 35.0;
                    ns.reasons.push("узел и LLM онлайн (+35)".into());
                } else {
                    ns.score += 10.0;
                    ns.warnings.push("узел онлайн, но LLM-сервер офлайн".into());
                }
                let latency = pct(Self::tget(&node, "net", "llm_latency_ms"))
                    .or_else(|| pct(node.get("latency_ms")));
                if let Some(lat) = latency {
                    let pts = 20.0 * clamp(1.0 - lat / LATENCY_REF_MS);
                    ns.score += pts;
                    ns.reasons.push(format!("задержка {lat:.0} мс (+{pts:.1})"));
                } else {
                    ns.score += 10.0;
                }
                let mut pts = 0.0;
                let gpus = Self::gpus(&node);
                if let Some(gpu) = gpus.first() {
                    if let Some(mem) = pct(gpu.get("mem_percent")) {
                        pts += 12.0 * clamp(1.0 - mem / 100.0);
                        if mem >= GPU_MEM_WARN_PCT {
                            ns.warnings
                                .push(format!("видеопамять загружена на {mem:.0}%"));
                        }
                    }
                    if let Some(util) = pct(gpu.get("util_percent")) {
                        pts += 8.0 * clamp(1.0 - util / 100.0);
                    }
                }
                if let Some(ram) = pct(Self::tget(&node, "ram", "percent")) {
                    pts += 5.0 * clamp(1.0 - ram / 100.0);
                    if ram >= RAM_WARN_PCT {
                        ns.warnings.push(format!("ОЗУ загружена на {ram:.0}%"));
                    }
                }
                ns.score += pts;
                ns.reasons.push(format!("ресурсы (+{pts:.1})"));
                if let Some(temp) = gpus.first().and_then(|g| pct(g.get("temp_c"))) {
                    if temp <= TEMP_GOOD_C {
                        ns.score += 10.0;
                    } else if temp < TEMP_WARN_C {
                        ns.score +=
                            10.0 * clamp(1.0 - (temp - TEMP_GOOD_C) / (TEMP_WARN_C - TEMP_GOOD_C));
                    } else {
                        ns.warnings.push(format!("перегрев GPU {temp:.0}°C"));
                    }
                }
                if truthy(node["telemetry"].get("has_error")) {
                    ns.score = (ns.score - 25.0).max(0.0);
                    ns.warnings.push("агент узла сообщил об ошибке".into());
                }
                ns.score = round(ns.score.min(100.0), 1);
                scores.push(ns);
            }
            scores.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            scores
        }

        fn detect_anomalies(&self) -> Vec<Anomaly> {
            let mut out = vec![];
            let an = |level, node: &str, code: String, message: String, action| Anomaly {
                level,
                node: node.to_string(),
                code,
                message,
                action,
            };
            for key in self.all_keys() {
                let node = self.node(&key);
                let name = match node.get("name") {
                    Some(v) if truthy(Some(v)) => s(Some(v)),
                    _ => key.clone(),
                };
                if !Self::is_online(&node) {
                    if node.get("enabled").is_none_or(|v| truthy(Some(v))) {
                        out.push(an(
                            "warn",
                            &key,
                            "node_offline".into(),
                            format!("Включённый узел «{name}» офлайн"),
                            "проверить машину и агент узла (agent_version, логи)",
                        ));
                    }
                    continue;
                }
                if !Self::is_llm_online(&node) {
                    out.push(an(
                        "warn",
                        &key,
                        "llm_offline".into(),
                        format!("Узел «{name}» онлайн, но LLM-сервер офлайн"),
                        "перезапустить LLM-сервер узла / проверить модель",
                    ));
                }
                let gpus = Self::gpus(&node);
                for gpu in &gpus {
                    let idx = s(Some(gpu.get("index").unwrap_or(&json!(0))));
                    if let Some(temp) = pct(gpu.get("temp_c")).filter(|t| *t >= TEMP_WARN_C) {
                        out.push(an(
                            "critical",
                            &key,
                            format!("gpu_overheat_{idx}"),
                            format!("GPU{idx} на «{name}»: {temp:.0}°C"),
                            "снизить нагрузку, проверить охлаждение",
                        ));
                    }
                    if let Some(mem) =
                        pct(gpu.get("mem_percent")).filter(|m| *m >= GPU_MEM_WARN_PCT)
                    {
                        out.push(an(
                            "warn",
                            &key,
                            format!("gpu_mem_pressure_{idx}"),
                            format!("GPU{idx} на «{name}»: видеопамять {mem:.0}%"),
                            "проверить утечки/лишние процессы на GPU",
                        ));
                    }
                }
                let model = s(node.get("model"));
                if let Some(need) = estimate_model_vram_gb(node.get("model")) {
                    let hw = node
                        .get("hardware")
                        .filter(|v| truthy(Some(v)))
                        .map(py_str)
                        .unwrap_or_default()
                        .to_lowercase();
                    if let Some(gpu) = gpus.first() {
                        if let Some(total) = pct(gpu.get("mem_total_mb")) {
                            let have = total / 1024.0;
                            if need > have {
                                out.push(an(
                                    "warn",
                                    &key,
                                    "model_vram_mismatch".into(),
                                    format!("Модель {model} требует ~{need:.1} ГБ, у «{name}» всего {have:.1} ГБ VRAM"),
                                    "выбрать меньшую модель или узел с большей VRAM",
                                ));
                            }
                        }
                    } else if !hw.contains("rtx") && !hw.contains("nvidia") {
                        out.push(an(
                            "info",
                            &key,
                            "model_size_check".into(),
                            format!("Модель {model} (~{need:.1} ГБ) на «{name}»: проверить свободную унифицированную память вручную"),
                            "проконтролировать объём свободной RAM при загрузке",
                        ));
                    }
                }
                if truthy(node["telemetry"].get("has_error")) {
                    out.push(an(
                        "warn",
                        &key,
                        "agent_error".into(),
                        format!("Агент узла «{name}» сообщил об ошибке"),
                        "посмотреть логи агента узла",
                    ));
                }
            }
            if !self
                .all_keys()
                .iter()
                .any(|k| Self::is_online(&self.node(k)))
            {
                out.push(an(
                    "critical",
                    "",
                    "cluster_offline".into(),
                    "Нет ни одного онлайн-узла в кластере".into(),
                    "поднять хотя бы один узел перед постановкой задач",
                ));
            }
            out
        }

        fn healthy_nodes(&self) -> Vec<String> {
            self.all_keys()
                .into_iter()
                .filter(|k| {
                    let n = self.node(k);
                    Self::is_online(&n) && Self::is_llm_online(&n)
                })
                .collect()
        }

        fn recommend_mode(&self, task_class: &str) -> &'static str {
            let sp = spec(task_class);
            let n = self.healthy_nodes().len();
            if n <= 1
                || (sp.mode == "council" && n < MIN_NODES_COUNCIL)
                || (sp.mode == "pipeline" && n < MIN_NODES_PIPELINE)
            {
                return "single";
            }
            sp.mode
        }

        fn route(&self, task_class: &str) -> Route {
            let sp = spec(task_class);
            let scores = self.score_nodes();
            let mut d = Route {
                mode: self.recommend_mode(task_class),
                primary: None,
                fallback: None,
                candidates: vec![],
                reasons: vec![],
                warnings: vec![],
            };
            let mut ranked: Vec<(f64, String, String)> = vec![];
            for key in self.all_keys() {
                let node = self.node(&key);
                let Some(sc) = scores.iter().find(|x| x.key == key) else {
                    continue;
                };
                if sc.score <= 0.0 {
                    continue;
                }
                let name = s(node.get("name"));
                let mut ok = true;
                if sp.requires.contains(&"exec_enabled") && !truthy(node.get("exec_enabled")) {
                    d.warnings
                        .push(format!("«{name}» отклонён: exec_enabled=false"));
                    ok = false;
                }
                if sp.requires.contains(&"vision") && !truthy(node.get("vision")) {
                    d.warnings.push(format!("«{name}» отклонён: нет vision"));
                    ok = false;
                }
                if !ok {
                    continue;
                }
                let mut bonus = sc.score;
                if sp.prefer.contains(&"exec_enabled") && truthy(node.get("exec_enabled")) {
                    bonus += 10.0;
                    d.reasons.push(format!("«{name}»: exec_enabled (+10)"));
                }
                let model = node
                    .get("model")
                    .filter(|v| truthy(Some(v)))
                    .map(py_str)
                    .unwrap_or_default()
                    .to_lowercase();
                if sp.prefer.contains(&"coder_model") && model.contains("coder") {
                    bonus += 10.0;
                    d.reasons.push(format!("«{name}»: кодерская модель (+10)"));
                }
                let gpus = Self::gpus(&node);
                if let (Some(need), Some(total)) = (
                    estimate_model_vram_gb(node.get("model")),
                    gpus.first()
                        .and_then(|g| pct(g.get("mem_total_mb")))
                        .filter(|t| *t != 0.0),
                ) {
                    let have = total / 1024.0;
                    if need > have {
                        bonus -= 30.0;
                        d.warnings.push(format!(
                            "«{name}»: модель ~{need:.1} ГБ > VRAM {have:.1} ГБ (−30)"
                        ));
                    }
                }
                let label = match node.get("name") {
                    Some(v) if truthy(Some(v)) => s(Some(v)),
                    _ => key.clone(),
                };
                ranked.push((bonus, key.clone(), label));
            }
            ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            d.candidates = ranked.iter().map(|r| r.1.clone()).collect();
            if let Some(first) = ranked.first() {
                d.primary = Some(first.1.clone());
                d.reasons.insert(
                    0,
                    format!("лучший узел: «{}» (скоринг {:.1})", first.2, first.0),
                );
                if let Some(second) = ranked.get(1) {
                    d.fallback = Some(second.1.clone());
                    d.reasons.push(format!("резерв: «{}»", second.2));
                }
            } else {
                d.warnings.insert(
                    0,
                    "нет ни одного узла, удовлетворяющего требованиям задачи".into(),
                );
            }
            d
        }

        pub fn plan(&self, task_class: &str) -> Value {
            let scores = self.score_nodes();
            let anomalies = self.detect_anomalies();
            let healthy = self.healthy_nodes();
            let sp = spec(task_class);
            let rd = self.route(task_class);
            let mut summary: Vec<String> = anomalies
                .iter()
                .map(|a| format!("[{}] {} → {}", a.level, a.message, a.action))
                .collect();
            if healthy.is_empty() {
                summary.insert(
                    0,
                    "КРИТИЧНО: в кластере нет работоспособных узлов с LLM.".into(),
                );
            }
            json!({
                "agent": "hub-optimizer",
                "version": AGENT_VERSION,
                "generated_at": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string(),
                "cluster": {"nodes_total": self.all_keys().len(),
                            "nodes_online": scores.iter().filter(|s| s.online).count(),
                            "llm_online": healthy.len()},
                "scores": scores.iter().map(|s| json!({"key": s.key, "name": s.name, "score": s.score, "online": s.online,
                    "llm_online": s.llm_online, "reasons": s.reasons, "warnings": s.warnings})).collect::<Vec<_>>(),
                "anomalies": anomalies.iter().map(Anomaly::as_dict).collect::<Vec<_>>(),
                "summary": summary,
                "routing": {"task_class": sp.id, "task_desc": sp.desc, "mode": rd.mode, "primary": rd.primary,
                            "fallback": rd.fallback, "candidates": rd.candidates, "reasons": rd.reasons,
                            "warnings": rd.warnings},
            })
        }
    }

    /// `PolicyEngine().decide(opt, report, tick=0)`: свежий движок, повтор (код, узел) в одном отчёте подавлен.
    fn decide(opt: &HubOptimizer, report: &Value) -> Vec<Value> {
        let mut seen = std::collections::HashSet::new();
        let mut out = vec![];
        for a in report["anomalies"].as_array().into_iter().flatten() {
            let code = a["code"].as_str().unwrap_or("").to_string();
            let node = a["node"].as_str().unwrap_or("").to_string();
            if seen.contains(&(code.clone(), node.clone())) {
                continue;
            }
            let msg = a["message"].as_str().unwrap_or("");
            let notify = || {
                json!({"action": "notify", "node": node, "args": {"code": code},
                       "reason": format!("{msg} → {}", a["action"].as_str().unwrap_or("")),
                       "level": a.get("level").cloned().unwrap_or(json!("warn"))})
            };
            let d = if code == "llm_offline" {
                Some(
                    json!({"action": "restart_llm", "node": node, "args": {"node": node}, "reason": msg, "level": "warn"}),
                )
            } else if code == "model_vram_mismatch" {
                let view = opt.node_view(&node);
                let mut args = json!({"node": node, "current_model": view.get("model").cloned().unwrap_or(Value::Null)});
                let total = view
                    .get("telemetry")
                    .and_then(|t| t.get("gpus"))
                    .and_then(Value::as_array)
                    .and_then(|g| g.first())
                    .and_then(|g| pct(g.get("mem_total_mb")))
                    .filter(|t| *t != 0.0);
                if let Some(t) = total {
                    args["suggested_max_gb"] = json!(round(t / 1024.0 * 0.9, 1));
                }
                Some(
                    json!({"action": "switch_model", "node": node, "args": args, "reason": msg, "level": "warn"}),
                )
            } else if code.starts_with("gpu_overheat")
                || matches!(
                    code.as_str(),
                    "cluster_offline" | "node_offline" | "gpu_mem_pressure" | "agent_error"
                )
            {
                Some(notify())
            } else {
                None
            };
            if let Some(d) = d {
                seen.insert((code, node));
                out.push(d);
            }
        }
        out
    }

    // ---------- тренды (StateHistory, окно 16 снимков, снимок не чаще раза в 20 с) ----------

    struct History {
        samples: Vec<Value>,
        last_push: Option<std::time::Instant>,
    }

    static HISTORY: std::sync::Mutex<History> = std::sync::Mutex::new(History {
        samples: vec![],
        last_push: None,
    });

    const TREND_METRICS: &[(&str, &str, &str, f64)] = &[
        ("gpu_temp_c", "gpu", "temp_c", 5.0),
        ("gpu_mem_pct", "gpu", "mem_percent", 15.0),
        ("llm_latency_ms", "net", "llm_latency_ms", 50.0),
        ("ram_pct", "ram", "percent", 15.0),
        ("cpu_pct", "cpu", "percent", 30.0),
    ];

    fn metric(tel: &Value, part: &str, field: &str) -> Option<f64> {
        if part == "gpu" {
            let g = tel
                .get("gpus")
                .and_then(Value::as_array)
                .and_then(|l| l.first())
                .filter(|g| g.is_object())?;
            return pct(g.get(field));
        }
        pct(tel
            .get(part)
            .filter(|p| truthy(Some(p)))
            .and_then(|p| p.get(field)))
    }

    fn trends(telemetry: &Value) -> Vec<Value> {
        let mut h = HISTORY.lock().unwrap_or_else(|p| p.into_inner());
        if h.last_push
            .is_none_or(|t| t.elapsed().as_secs_f64() >= 20.0)
        {
            h.samples.push(telemetry.clone());
            if h.samples.len() > 16 {
                h.samples.remove(0);
            }
            h.last_push = Some(super::Instant::now());
        }
        let mut out = vec![];
        for key in telemetry
            .get("nodes")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
        {
            for (name, part, field, threshold) in TREND_METRICS {
                let series: Vec<f64> = h
                    .samples
                    .iter()
                    .filter_map(|s| {
                        s.get("nodes")
                            .and_then(|n| n.get(&key))
                            .filter(|t| t.is_object())
                    })
                    .filter_map(|t| metric(t, part, field))
                    .collect();
                if series.len() >= 3 {
                    let delta = series[series.len() - 1] - series[0];
                    if delta.abs() >= *threshold {
                        out.push(json!({"node": key, "metric": name, "delta": round(delta, 1), "points": series.len(),
                                        "level": if delta > 0.0 { "warn" } else { "info" }}));
                    }
                }
            }
        }
        out
    }

    // ---------- адаптер hub_optimizer.py ----------

    /// `normalize(telemetry)`.
    fn normalize(mut telemetry: Value) -> Value {
        if let Some(m) = telemetry.get_mut("nodes").and_then(Value::as_object_mut) {
            for t in m.values_mut() {
                let Some(t) = t.as_object_mut() else { continue };
                for part in ["cpu", "ram", "net"] {
                    if !t.get(part).is_some_and(Value::is_object) {
                        t.insert(part.into(), json!({}));
                    }
                }
                let gpus: Vec<Value> = t
                    .get("gpus")
                    .and_then(Value::as_array)
                    .map(|l| l.iter().filter(|g| g.is_object()).cloned().collect())
                    .unwrap_or_default();
                t.insert("gpus".into(), json!(gpus));
            }
        }
        telemetry
    }

    fn task_class(args: &Value) -> Result<&'static str, AgentErr> {
        let tc = match args.get("task_class") {
            Some(v) if truthy(Some(v)) => v,
            _ => return Ok("chat"),
        };
        tc.as_str()
            .and_then(|t| TASK_CLASSES.iter().find(|c| c.id == t))
            .map(|c| c.id)
            .ok_or_else(|| aerr(400, "Неизвестный класс задачи"))
    }

    fn number(field: &str, v: &Value) -> Result<Value, AgentErr> {
        let (lo, hi) = match field {
            "gpu_temp_c" => (0.0, 120.0),
            "gpu_mem_percent" | "cpu_percent" | "ram_percent" => (0.0, 100.0),
            _ => (0.0, 60000.0),
        };
        match v.as_f64() {
            Some(x) if v.is_number() && (lo..=hi).contains(&x) => Ok(v.clone()),
            _ => Err(aerr(400, format!("{field}: число от {lo} до {hi}"))),
        }
    }

    /// `apply_overrides(telemetry, nodes, overrides)` — над копиями.
    fn apply_overrides(
        mut tel: Value,
        mut nodes: Vec<Value>,
        overrides: &Value,
    ) -> Result<(Value, Vec<Value>), AgentErr> {
        let ov = overrides
            .as_object()
            .filter(|m| m.len() <= 32)
            .ok_or_else(|| aerr(400, "overrides: ожидается объект {узел: {поле: значение}}"))?;
        if !tel.is_object() {
            tel = json!({});
        }
        if !tel.get("nodes").is_some_and(Value::is_object) {
            tel["nodes"] = json!({});
        }
        for (key, changes) in ov {
            let ni = nodes
                .iter()
                .position(|n| n.get("key").and_then(Value::as_str) == Some(key.as_str()));
            let tnodes = tel["nodes"].as_object_mut().expect("nodes");
            if ni.is_none() && !tnodes.contains_key(key) {
                return Err(aerr(400, "Неизвестный узел в песочнице"));
            }
            let Some(changes) = changes.as_object() else {
                return Err(aerr(400, "Изменения узла — объект {поле: значение}"));
            };
            let t = tnodes.entry(key.clone()).or_insert_with(
                || json!({"node_key": key, "online": false, "gpus": [], "net": {}}),
            );
            let net = t
                .get("net")
                .filter(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or(json!({}));
            t["net"] = net;
            for (field, value) in changes {
                match field.as_str() {
                    "online" | "llm_online" => {
                        let Some(b) = value.as_bool() else {
                            return Err(aerr(400, format!("{field}: true или false")));
                        };
                        if field == "online" {
                            t["online"] = json!(b);
                            if let Some(i) = ni {
                                nodes[i]["status"] = json!(if b { "online" } else { "offline" });
                            }
                        } else {
                            t["net"]["llm_status"] = json!(if b { "online" } else { "offline" });
                        }
                    }
                    "gpu_temp_c" | "gpu_mem_percent" => {
                        let ok = t
                            .get("gpus")
                            .and_then(Value::as_array)
                            .and_then(|l| l.first())
                            .is_some_and(Value::is_object);
                        if !ok {
                            return Err(aerr(400, "У узла нет данных GPU"));
                        }
                        let f = if field == "gpu_temp_c" {
                            "temp_c"
                        } else {
                            "mem_percent"
                        };
                        t["gpus"][0][f] = number(field, value)?;
                    }
                    "llm_latency_ms" => t["net"]["llm_latency_ms"] = number(field, value)?,
                    "cpu_percent" | "ram_percent" => {
                        let part = if field == "cpu_percent" { "cpu" } else { "ram" };
                        let mut p = t
                            .get(part)
                            .filter(|v| truthy(Some(v)))
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        p.insert("percent".into(), number(field, value)?);
                        t[part] = Value::Object(p);
                    }
                    _ => {
                        let f: String = field.chars().take(40).collect();
                        return Err(aerr(400, format!("Неизвестное поле песочницы: {f}")));
                    }
                }
            }
        }
        Ok((tel, nodes))
    }

    /// `_node_cards(telemetry, nodes)`.
    fn node_cards(telemetry: &Value, nodes: &[Value]) -> Vec<Value> {
        let tnodes = obj(telemetry.get("nodes"));
        let mut keys: Vec<String> = nodes
            .iter()
            .filter_map(|n| n.get("key").filter(|k| truthy(Some(k))).map(py_str))
            .collect();
        for k in tnodes.keys() {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
        let mut out = vec![];
        for key in keys {
            let n = nodes
                .iter()
                .find(|n| n.get("key").and_then(Value::as_str) == Some(key.as_str()))
                .cloned()
                .unwrap_or(json!({}));
            let t = tnodes
                .get(&key)
                .filter(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or(json!({}));
            let net = t
                .get("net")
                .filter(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or(json!({}));
            let g = t
                .get("gpus")
                .and_then(Value::as_array)
                .and_then(|l| l.first())
                .filter(|g| g.is_object())
                .cloned()
                .unwrap_or(json!({}));
            let f = |v: &Value, k: &str| v.get(k).cloned().unwrap_or(Value::Null);
            let name = [n.get("name"), t.get("hostname")]
                .into_iter()
                .flatten()
                .find(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or(json!(key));
            let sub = |p: &str| {
                t.get(p)
                    .filter(|v| truthy(Some(v)))
                    .and_then(|v| v.get("percent"))
                    .cloned()
                    .unwrap_or(Value::Null)
            };
            out.push(json!({"key": key, "name": name, "model": n.get("model").cloned().unwrap_or(json!("")),
                "hardware": n.get("hardware").cloned().unwrap_or(json!("")), "status": n.get("status").cloned().unwrap_or(json!("")),
                "vision": truthy(n.get("vision")), "exec_enabled": truthy(n.get("exec_enabled")), "online": truthy(t.get("online")),
                "llm_status": f(&net, "llm_status"), "latency_ms": f(&net, "llm_latency_ms"), "cpu": sub("cpu"), "ram": sub("ram"),
                "gpu": f(&g, "name"), "gpu_mem": f(&g, "mem_percent"), "gpu_mem_total_mb": f(&g, "mem_total_mb"),
                "gpu_temp": f(&g, "temp_c"), "has_gpu": truthy(Some(&g)), "updated_at": f(&t, "updated_at")}));
        }
        out
    }

    fn run(telemetry: &Value, nodes: &[Value], tc: &str, simulated: bool) -> Value {
        let opt = HubOptimizer::new(telemetry, nodes);
        let report = opt.plan(tc);
        let decisions = decide(&opt, &report);
        let classes: Vec<Value> = TASK_CLASSES
            .iter()
            .map(|c| json!({"id": c.id, "desc": c.desc, "mode": c.mode, "requires": c.requires}))
            .collect();
        json!({"simulated": simulated, "telemetry_ts": telemetry.get("ts").cloned().unwrap_or(Value::Null),
               "report": report, "decisions": decisions, "nodes": node_cards(telemetry, nodes),
               "agent_version": AGENT_VERSION, "task_classes": classes})
    }

    pub fn handle(
        action: &str,
        args: &Value,
        telemetry: Value,
        nodes: Vec<Value>,
    ) -> Result<Value, AgentErr> {
        let tc = task_class(args)?;
        let telemetry = normalize(telemetry);
        match action {
            "plan" => {
                let mut out = run(&telemetry, &nodes, tc, false);
                out["trends"] = json!(trends(&telemetry));
                Ok(out)
            }
            "simulate" => {
                let ov = match args.get("overrides") {
                    Some(v) if truthy(Some(v)) => v.clone(),
                    _ => json!({}),
                };
                let (tel, nds) = apply_overrides(telemetry, nodes, &ov)?;
                let mut out = run(&tel, &nds, tc, true);
                out["trends"] = json!([]);
                Ok(out)
            }
            _ => Err(aerr(400, "Неизвестное действие агента")),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn state() -> (Value, Vec<Value>) {
            let tel = json!({"ts": "t", "nodes": {
                "a": {"node_key": "a", "online": true, "cpu": {"percent": 10}, "ram": {"percent": 50},
                      "net": {"llm_status": "online", "llm_latency_ms": 50},
                      "gpus": [{"index": 0, "name": "RTX", "temp_c": 85, "mem_percent": 95, "util_percent": 0, "mem_total_mb": 8192}]},
                "b": {"node_key": "b", "online": false, "cpu": null, "ram": null, "net": {}, "gpus": []}}});
            let nodes = vec![
                json!({"key": "a", "name": "A", "model": "qwen-14b", "enabled": true, "status": "online", "hardware": "RTX 3070", "exec_enabled": true}),
                json!({"key": "b", "name": "B", "model": "", "enabled": true, "status": "offline"}),
            ];
            (tel, nodes)
        }

        #[test]
        fn plan_matches_python_shape() {
            let (tel, nodes) = state();
            let out = handle("plan", &json!({"task_class": "redteam"}), tel, nodes).unwrap();
            let r = &out["report"];
            assert_eq!(
                r["cluster"],
                json!({"nodes_total": 2, "nodes_online": 1, "llm_online": 1})
            );
            // 35 + 20*(1-50/200)=15 + ресурсы 12*0.05+8+5*0.5=11.1 + перегрев 0 = 61.1
            assert_eq!(r["scores"][0]["score"], json!(61.1));
            let codes: Vec<&str> = r["anomalies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a["code"].as_str().unwrap())
                .collect();
            assert_eq!(
                codes,
                [
                    "gpu_overheat_0",
                    "gpu_mem_pressure_0",
                    "model_vram_mismatch",
                    "node_offline"
                ]
            );
            assert_eq!(r["routing"]["primary"], json!("a"));
            assert_eq!(out["decisions"].as_array().unwrap().len(), 3);
            assert_eq!(out["decisions"][1]["args"]["suggested_max_gb"], json!(7.2));
            assert_eq!(
                estimate_model_vram_gb(Some(&json!("llama-70b"))),
                Some(38.5)
            );
        }

        #[test]
        fn sandbox_checks() {
            let (tel, nodes) = state();
            let bad = handle(
                "simulate",
                &json!({"overrides": {"zz": {"online": true}}}),
                tel.clone(),
                nodes.clone(),
            );
            assert!(matches!(bad, Err(AgentErr(400, _))));
            let bad = handle(
                "simulate",
                &json!({"overrides": {"a": {"gpu_temp_c": 500}}}),
                tel.clone(),
                nodes.clone(),
            );
            assert!(
                matches!(bad, Err(AgentErr(400, ref m)) if m == "gpu_temp_c: число от 0 до 120")
            );
            let out = handle(
                "simulate",
                &json!({"overrides": {"b": {"online": true, "llm_online": true}}}),
                tel,
                nodes,
            )
            .unwrap();
            assert_eq!(out["report"]["cluster"]["llm_online"], json!(2));
            assert!(handle("plan", &json!({"task_class": "mining"}), json!({}), vec![]).is_err());
        }
    }
}

/// Панель агента-скилла (agent_systems/skill_agent.py) и мост к Студии (`_skill_agent_ctx` hub_parts/26_mcp.py).
///
/// Супер-админ получает `studio(action, body)` — тот же обработчик Студии со всеми его проверками; модуль пропускает
/// к нему только действия чата и только над чатами своего агента. DevAdmin дополнительно настраивает файловую область.
mod skill_agent {
    use super::{aerr, AgentErr};
    use crate::api::Ctx;
    use crate::studio::scope::{checked_stat, file_scope};
    use crate::util::{py_str, token_hash, truthy};
    use serde_json::{json, Map, Value};
    use std::path::PathBuf;

    pub const ACTIONS: &[&str] = &[
        "state",
        "new",
        "open",
        "send",
        "poll",
        "stop",
        "approve",
        "settings",
        "delete",
        "workspace",
    ];
    const MAX_TEXT: usize = 500_000;
    const CHAT_LIST: usize = 60;

    struct Panel {
        aid: String,
        skill: String,
        principal: String,
        ip: String,
        role: String,
        can_write: bool,
    }

    fn sv(v: &Value, k: &str) -> String {
        v.get(k)
            .filter(|x| !x.is_null())
            .map(py_str)
            .unwrap_or_default()
    }

    fn clip(s: &str, n: usize) -> String {
        s.chars().take(n).collect()
    }

    /// `security.agent_workspace(principal, agent[, path])`.
    fn stored(c: &Ctx<'_>, p: &Panel) -> String {
        let key = format!("{}|{}", p.principal, p.aid);
        let sec = c.app.sec();
        sec.data
            .get("agent_workspaces")
            .and_then(|m| m.get(&key))
            .map(py_str)
            .unwrap_or_default()
    }

    fn store(c: &Ctx<'_>, p: &Panel, path: &str) -> Result<(), AgentErr> {
        let key = format!("{}|{}", p.principal, p.aid);
        let mut sec = c.app.sec();
        if !sec
            .data
            .get("agent_workspaces")
            .is_some_and(Value::is_object)
        {
            sec.data.insert("agent_workspaces".into(), json!({}));
        }
        let previous = sec.data["agent_workspaces"].get(&key).cloned();
        let set = |sec: &mut crate::security::Security, v: Option<Value>| {
            let m = sec
                .data
                .get_mut("agent_workspaces")
                .and_then(Value::as_object_mut)
                .unwrap();
            match v {
                Some(v) => {
                    m.insert(key.clone(), v);
                }
                None => {
                    m.remove(&key);
                }
            }
        };
        set(
            &mut sec,
            if path.is_empty() {
                None
            } else {
                Some(json!(path))
            },
        );
        if let Err(e) = sec.save() {
            set(&mut sec, previous);
            return Err(aerr(500, e));
        }
        Ok(())
    }

    fn root(c: &Ctx<'_>) -> PathBuf {
        std::path::absolute(c.app.data_dir.join("agent_workspaces"))
            .unwrap_or_else(|_| c.app.data_dir.join("agent_workspaces"))
    }

    fn default_workspace(c: &Ctx<'_>, p: &Panel, create: bool) -> Result<String, String> {
        let folder = root(c).join(&token_hash(&p.principal)[..20]).join(&p.aid);
        if create {
            // каждый существующий компонент проверяется до создания недостающих папок
            checked_stat(&folder)?;
            std::fs::create_dir_all(&folder)
                .map_err(|e| format!("Папку создать нельзя: {:?}", e.kind()))?;
        }
        Ok(folder.to_string_lossy().to_string())
    }

    fn path_scope(c: &Ctx<'_>, path: &str, scratch: bool) -> Result<PathBuf, String> {
        if scratch {
            file_scope(path, &[], Some(&root(c)))
        } else {
            file_scope(
                path,
                &[
                    c.app.base.clone(),
                    c.app.data_dir.clone(),
                    c.app.web_dir.clone(),
                ],
                None,
            )
        }
    }

    /// `ctx.studio(action, body)` -> ответ Студии или отказ с её кодом.
    fn studio(c: &mut Ctx<'_>, p: &Panel, action: &str, body: Value) -> Result<Value, AgentErr> {
        let mut body = if body.is_object() { body } else { json!({}) };
        body["action"] = json!(action);
        if crate::exec::halted(c.app)
            && crate::studio::halt_blocks("/api/studio", &body) == Some(true)
        {
            let r = crate::extra::halted_reply(&c.app.settings());
            let v: Value = serde_json::from_slice(&r.body).unwrap_or(json!({}));
            return Err(aerr(r.status, sv(&v, "error")));
        }
        let mut panel = json!({"id": p.aid, "skill": p.skill, "scope": null});
        if action == "send" && p.can_write {
            let configured = stored(c, p);
            let temporary = body
                .as_object_mut()
                .and_then(|m| m.remove("temporary_path"))
                .map(|v| py_str(&v))
                .unwrap_or_default();
            let chosen = (|| -> Result<PathBuf, String> {
                if !temporary.is_empty() {
                    path_scope(c, &temporary, false)
                } else if !configured.is_empty() {
                    path_scope(c, &configured, false)
                } else {
                    let d = default_workspace(c, p, true)?;
                    path_scope(c, &d, true)
                }
            })();
            match chosen {
                Ok(target) => panel["scope"] = json!(target.to_string_lossy()),
                Err(e) => return Err(aerr(400, e)),
            }
            if !temporary.is_empty() {
                c.app.audit("agent_workspace_once", &p.ip, &p.aid, &p.role);
            }
        }
        let (status, reply) = crate::studio::panel_call(c, &body, panel);
        if status != 200 {
            let msg = sv(&reply, "error");
            return Err(aerr(
                status,
                if msg.is_empty() {
                    format!("Студия ответила {status}")
                } else {
                    msg
                },
            ));
        }
        Ok(reply)
    }

    fn workspace(c: &Ctx<'_>, p: &Panel, path: Option<&Value>) -> Result<Value, AgentErr> {
        if !p.can_write {
            return Err(aerr(403, "Файловую область агента настраивает DevAdmin"));
        }
        if let Some(path) = path {
            if crate::exec::halted(c.app) {
                return Err(aerr(423, "Хаб остановлен"));
            }
            let Some(path) = path.as_str() else {
                return Err(aerr(400, "Укажите абсолютный путь"));
            };
            let dflt = default_workspace(c, p, false).map_err(|e| aerr(400, e))?;
            let clean = if !path.trim().is_empty() && path != dflt {
                path_scope(c, path, false)
                    .map_err(|e| aerr(400, e))?
                    .to_string_lossy()
                    .to_string()
            } else {
                String::new()
            };
            store(c, p, &clean)?;
            c.app
                .audit("agent_workspace_changed", &p.ip, &p.aid, &p.role);
        }
        let cur = stored(c, p);
        Ok(
            json!({"path": if cur.is_empty() { default_workspace(c, p, false).map_err(|e| aerr(400, e))? } else { cur }}),
        )
    }

    fn seat(model: Option<&Value>) -> Result<Value, AgentErr> {
        let Some(m) = model.filter(|m| {
            m.get("engine")
                .and_then(Value::as_str)
                .is_some_and(|e| !e.is_empty())
        }) else {
            return Err(aerr(400, "Выберите модель"));
        };
        let name = if truthy(m.get("name")) {
            sv(m, "name")
        } else {
            "Модель".into()
        };
        Ok(
            json!({"id": "s1", "engine": clip(&sv(m, "engine"), 200), "model": clip(&sv(m, "model"), 200),
            "name": clip(&name, 80), "effort": clip(&sv(m, "effort"), 20), "x": 0.5, "y": 0.5}),
        )
    }

    fn cid_of(args: &Value) -> Result<String, AgentErr> {
        match args.get("chat_id").and_then(Value::as_str) {
            Some(c) if !c.is_empty() && c.chars().count() <= 80 => Ok(c.to_string()),
            _ => Err(aerr(400, "Не указан чат")),
        }
    }

    fn chat_row(c: &Value) -> Value {
        let seat = c["participants"].get(0).cloned().unwrap_or(json!({}));
        let title = if truthy(c.get("title")) {
            sv(c, "title")
        } else {
            "Новый чат".into()
        };
        let updated = if truthy(c.get("updated")) {
            c["updated"].clone()
        } else {
            c.get("updated_at")
                .cloned()
                .filter(|v| truthy(Some(v)))
                .unwrap_or(json!(""))
        };
        let mode = if truthy(c.get("mode")) {
            sv(c, "mode")
        } else {
            "chat".into()
        };
        json!({"id": c.get("id"), "title": title, "updated": updated, "model": sv(&seat, "name"), "engine": sv(&seat, "engine"), "mode": mode})
    }

    pub fn handle(
        c: &mut Ctx<'_>,
        action: &str,
        args: &Value,
        entry: &Map<String, Value>,
    ) -> Result<Value, AgentErr> {
        let name = entry.get("skill").map(py_str).unwrap_or_default();
        let role = if c.role.is_empty() {
            c.app.client_role(c.req).unwrap_or_default()
        } else {
            c.role.clone()
        };
        let actor = crate::studio::account_actor(c.app, c);
        if actor.is_null() || !crate::app::is_super_admin_role(Some(&role)) {
            return Err(aerr(
                403,
                "Агенты для чата доступны супер-админу: войдите в хаб паролем владельца",
            ));
        }
        let p = Panel {
            aid: entry.get("id").map(py_str).unwrap_or_default(),
            skill: name.clone(),
            principal: sv(&actor, "account"),
            ip: sv(&actor, "ip"),
            can_write: role == "dev_admin",
            role,
        };
        let scoped = true;
        if action == "workspace" {
            let path = args.get("path").filter(|v| v.is_string());
            if !p.can_write || path.is_none() {
                return Err(aerr(403, "Изменение рабочей области доступно DevAdmin"));
            }
            return workspace(c, &p, path);
        }
        let own = |c: &mut Ctx<'_>, cid: &str| -> Result<Value, AgentErr> {
            let chat = studio(
                c,
                &p,
                "poll",
                json!({"chat_id": cid, "after": 1_000_000_000_000i64}),
            )?["chat"]
                .clone();
            if sv(&chat, "agent_skill") != name {
                return Err(aerr(403, "Этот чат не относится к агенту"));
            }
            Ok(chat)
        };
        match action {
            "state" => {
                let boot = studio(c, &p, "bootstrap", json!({}))?;
                let skill = boot["registry"]["skills"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|s| sv(s, "name") == name && truthy(s.get("pin")))
                    .cloned();
                let Some(skill) = skill else {
                    return Err(aerr(
                        404,
                        format!("Агент «{name}» не найден в реестре скиллов Студии"),
                    ));
                };
                let chats: Vec<Value> = boot["chats"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|ch| sv(ch, "agent_skill") == name)
                    .map(chat_row)
                    .take(CHAT_LIST)
                    .collect();
                let keys = [
                    "engine", "model", "name", "side", "ready", "why", "efforts", "vision",
                ];
                let models: Vec<Value> = boot["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|m| {
                        Value::Object(
                            keys.iter()
                                .filter_map(|k| m.get(*k).map(|v| ((*k).to_string(), v.clone())))
                                .collect(),
                        )
                    })
                    .collect();
                let info: Map<String, Value> = [
                    "name",
                    "title",
                    "icon",
                    "description",
                    "argument_hint",
                    "enabled",
                    "files",
                ]
                .iter()
                .map(|k| {
                    (
                        (*k).to_string(),
                        skill.get(*k).cloned().unwrap_or(Value::Null),
                    )
                })
                .collect();
                let running: Vec<Value> = match boot["running"].as_object() {
                    Some(m) => {
                        let mut ids: Vec<String> = m
                            .keys()
                            .filter(|k| chats.iter().any(|r| sv(r, "id") == **k))
                            .cloned()
                            .collect();
                        ids.sort();
                        ids.into_iter().map(Value::from).collect()
                    }
                    None => vec![],
                };
                let ws = if p.can_write {
                    workspace(c, &p, None)?
                } else {
                    Value::Null
                };
                Ok(
                    json!({"info": info, "chats": chats, "models": models, "workspace": ws, "scoped": scoped,
                    "modes": [{"id": "chat", "name": "По текущему заданию"}], "running": running}),
                )
            }
            "new" => {
                if !matches!(
                    args.get("mode"),
                    None | Some(Value::Null) | Some(Value::String(_))
                ) {
                    return Err(aerr(400, "Некорректный режим"));
                }
                let title = if truthy(args.get("title")) {
                    clip(&sv(args, "title"), 200)
                } else {
                    "Новый чат".into()
                };
                let chat = studio(c, &p, "chat_create", json!({"participants": [seat(args.get("model"))?], "links": [], "mode": "chat", "title": title}))?["chat"].clone();
                let fields = json!({"id": chat["id"], "agent_skill": name, "mode": "chat"});
                Ok(json!({"chat": studio(c, &p, "chat_update", fields)?["chat"]}))
            }
            "open" => {
                let cid = cid_of(args)?;
                own(c, &cid)?;
                studio(c, &p, "poll", json!({"chat_id": cid, "after": 0}))
            }
            "poll" => {
                let cid = cid_of(args)?;
                let after = args
                    .get("after")
                    .and_then(Value::as_i64)
                    .filter(|a| *a >= 0 && !args["after"].is_boolean())
                    .unwrap_or(0);
                let reply = studio(c, &p, "poll", json!({"chat_id": cid, "after": after}))?;
                if sv(&reply["chat"], "agent_skill") != name {
                    return Err(aerr(403, "Этот чат не относится к агенту"));
                }
                Ok(reply)
            }
            "send" => {
                let cid = cid_of(args)?;
                let text = args.get("text").and_then(Value::as_str).unwrap_or("");
                if text.trim().is_empty() || text.chars().count() > MAX_TEXT {
                    return Err(aerr(400, "Пустое или слишком длинное сообщение"));
                }
                own(c, &cid)?;
                let temporary = args.get("temporary_path");
                if let Some(t) = temporary.filter(|v| !v.is_null()) {
                    if !p.can_write || !t.as_str().is_some_and(|s| !s.trim().is_empty()) {
                        return Err(aerr(403, "Разовый доступ может выдать DevAdmin"));
                    }
                }
                let mut body = json!({"chat_id": cid, "text": text});
                if let Some(t) = temporary.filter(|v| truthy(Some(v))) {
                    body["temporary_path"] = t.clone();
                }
                studio(c, &p, "send", body)
            }
            "stop" => {
                let cid = cid_of(args)?;
                own(c, &cid)?;
                studio(c, &p, "stop", json!({"chat_id": cid}))
            }
            "approve" => {
                let cid = cid_of(args)?;
                own(c, &cid)?;
                studio(
                    c,
                    &p,
                    "approve",
                    json!({"chat_id": cid, "request_id": clip(&sv(args, "request_id"), 80),
                    "allow": args.get("allow") == Some(&json!(true)), "always": args.get("always") == Some(&json!(true))}),
                )
            }
            "settings" => {
                let cid = cid_of(args)?;
                own(c, &cid)?;
                let mut fields = json!({"id": cid});
                if args.get("model").is_some() {
                    fields["participants"] = json!([seat(args.get("model"))?]);
                    fields["links"] = json!([]);
                }
                if args.get("title").is_some() {
                    let t = if truthy(args.get("title")) {
                        sv(args, "title")
                    } else {
                        "Новый чат".into()
                    };
                    fields["title"] = json!(clip(&t, 200));
                }
                Ok(json!({"chat": studio(c, &p, "chat_update", fields)?["chat"]}))
            }
            "delete" => {
                let cid = cid_of(args)?;
                own(c, &cid)?;
                studio(c, &p, "chat_delete", json!({"id": cid}))
            }
            _ => Err(aerr(400, "Неизвестное действие агента")),
        }
    }
}
