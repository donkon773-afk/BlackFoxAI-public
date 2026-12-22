//! Программный диспетчер функциональной сети (cognitive/scheduler.py, policies.py, program_exec.py,
//! receiver.py; ADR §8, §9, §13, §21.6).
//!
//! LLM предлагает кандидатов; программа владеет DAG, допусками, арендами, бюджетом и переходами состояний:
//! blocked → ready → leased → candidate → checking → accepted; ветви unknown, failed, cancelled.
//! Только accepted разблокирует преемника. Проверяющий обязан отличаться от автора по отпечатку модели.
//!
//! Ответы исполнителей приходят сообщением [`Reply`] (проекция кадров AML-Cognitive/1 HANDOFF/ERR: исполнители
//! — потоки самого хаба, текст кадра наружу не уходит). Приём сохраняет порядок проверок Python: источник,
//! адресат, срок, сессия, ключ доставки с хэшем, ссылка и артефакт, attempt/epoch, транзакционная запись.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

use super::contracts::*;
use super::store::{k2, Store};

pub const MAX_TASKS: usize = 12;
pub const MAX_RETRIES: i64 = 2;
const MAX_TASK_ID: usize = 40;
pub const DEFAULT_REQUEST_TIMEOUT_MS: i64 = 10 * 60 * 1000;
pub const INPUT_SCHEMA: &str = "cognitive-input/1";
const FINAL: [&str; 4] = ["accepted", "unknown", "failed", "cancelled"];
pub const HUB: &str = "hub";
const MAX_FUTURE_SKEW_MS: i64 = 5000;
pub const DEFAULT_TTL_MS: i64 = 60_000;
const PROGRAM_POLICIES: [&str; 3] = ["kv_cache_bytes", "kv_expression", "budget_fit"];

pub fn now_ms() -> i64 {
    (crate::util::now() * 1000.0) as i64
}

#[derive(Clone, Debug)]
pub struct Executor {
    pub name: String,
    pub fingerprint: String,
    pub operations: BTreeSet<String>,
    pub resource_group: String,
    pub healthy: bool,
}

impl Executor {
    pub fn new(
        name: &str,
        fingerprint: &str,
        operations: impl IntoIterator<Item = String>,
        group: &str,
    ) -> CResult<Executor> {
        check_id_str(name, "executor name")?;
        if name == HUB {
            return cerr("executor cannot be named hub");
        }
        check_id_str(fingerprint, "fingerprint")?;
        check_id_str(group, "resource_group")?;
        Ok(Executor {
            name: name.into(),
            fingerprint: fingerprint.into(),
            operations: operations.into_iter().collect(),
            resource_group: group.into(),
            healthy: true,
        })
    }

    pub fn admits(&self, kind: &str, operation: &str) -> bool {
        if kind == "solve" {
            return self.operations.contains(operation);
        }
        self.operations.contains(&format!("check:{operation}"))
            || self.operations.contains("check:*")
    }
}

#[derive(Clone, Debug)]
pub struct Dispatch {
    pub request_id: String,
    pub attempt_id: String,
    pub executor: String,
    pub contract: Value,
    pub contract_alias: String,
    pub contract_path: String,
    pub contract_sha256: String,
    /// alias -> payload (адаптер разрешил ссылки), в порядке ссылок
    pub inputs: Map<String, Value>,
}

/// Ответ исполнителя (HANDOFF COMPLETE с одним артефактом или ERR).
#[derive(Clone, Debug)]
pub enum Body {
    Handoff {
        task: String,
        status: String,
        artifacts: Vec<(String, String)>,
        checks: Vec<(String, String)>,
    },
    Error {
        code: String,
        related: String,
    },
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub session: String,
    pub sender: String,
    pub recipient: String,
    pub seq: i64,
    pub sent_ms: i64,
    pub ttl_ms: i64,
    pub body: Body,
    pub attachments: BTreeMap<String, Vec<u8>>,
}

impl Reply {
    fn kind(&self) -> &'static str {
        match self.body {
            Body::Handoff { .. } => "handoff",
            Body::Error { .. } => "error",
        }
    }

    /// Нормализованный вид сообщения для хэша ключа доставки.
    fn wire(&self) -> Value {
        let body = match &self.body {
            Body::Handoff {
                task,
                status,
                artifacts,
                checks,
            } => json!({"task": task, "status": status,
                "artifacts": artifacts.iter().map(|(p, s)| json!({"path": p, "sha256": s})).collect::<Vec<_>>(),
                "checks": checks.iter().map(|(n, r)| json!({"name": n, "result": r})).collect::<Vec<_>>()}),
            Body::Error { code, related } => json!({"code": code, "related": related}),
        };
        json!({"v": "NAM/1", "id": format!("m{}", self.seq), "session": self.session, "sender": self.sender,
               "recipient": self.recipient, "seq": self.seq, "sent_ms": self.sent_ms, "ttl_ms": self.ttl_ms,
               "kind": self.kind(), "body": body})
    }

    pub fn error(sender: &str, rid: &str, seq: i64, sent: i64, code: &str, related: &str) -> Reply {
        Reply {
            session: format!("cog-{rid}"),
            sender: sender.into(),
            recipient: HUB.into(),
            seq,
            sent_ms: sent,
            ttl_ms: DEFAULT_TTL_MS,
            body: Body::Error {
                code: code.into(),
                related: related.into(),
            },
            attachments: BTreeMap::new(),
        }
    }

    /// HANDOFF COMPLETE с артефактом кандидата/проверки.
    pub fn artifact(sender: &str, c: &Value, seq: i64, sent: i64, obj: &Value) -> CResult<Reply> {
        let rid = s(c, "request_id");
        let attempt = s(c, "attempt_id");
        let solve = s(c, "kind") == "solve";
        let alias = format!("{}{attempt}", if solve { "C-" } else { "V-" });
        let data = canonical_bytes(obj)?;
        let path = artifact_path(&rid, &alias)?;
        let checks = if solve {
            vec![]
        } else {
            vec![(alias.clone(), s(obj, "verdict").to_uppercase())]
        };
        Ok(Reply {
            session: format!("cog-{rid}"),
            sender: sender.into(),
            recipient: HUB.into(),
            seq,
            sent_ms: sent,
            ttl_ms: DEFAULT_TTL_MS,
            body: Body::Handoff {
                task: attempt,
                status: "COMPLETE".into(),
                artifacts: vec![(path.clone(), sha256_hex(&data))],
                checks,
            },
            attachments: [(path, data)].into(),
        })
    }
}

pub fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn i(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn strs(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Отказ приёма: состояние не меняется.
pub struct Rejected(pub String);

fn rej<T>(code: &str) -> Result<T, Rejected> {
    Err(Rejected(code.into()))
}

fn toposort(tasks: &[Value]) -> CResult<Vec<String>> {
    let deps: Vec<(String, Vec<String>)> = tasks
        .iter()
        .map(|t| (s(t, "task_id"), strs(t, "depends_on")))
        .collect();
    let mut indeg: BTreeMap<String, usize> =
        deps.iter().map(|(k, v)| (k.clone(), v.len())).collect();
    let mut order: Vec<String> = deps
        .iter()
        .filter(|(_, v)| v.is_empty())
        .map(|(k, _)| k.clone())
        .collect();
    let mut idx = 0;
    while idx < order.len() {
        let k = order[idx].clone();
        idx += 1;
        for (other, d) in &deps {
            if d.contains(&k) {
                let n = indeg.get_mut(other).unwrap();
                *n -= 1;
                if *n == 0 {
                    order.push(other.clone());
                }
            }
        }
    }
    if order.len() != tasks.len() {
        return cerr("task graph has a cycle");
    }
    Ok(order)
}

pub struct Core {
    pub store: Store,
    /// Исполнители в порядке регистрации (как dict Python).
    pub executors: Vec<Executor>,
    pub request_timeout_ms: i64,
}

impl Core {
    pub fn new(store: Store) -> Core {
        Core {
            store,
            executors: vec![],
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
        }
    }

    pub fn executor(&self, name: &str) -> Option<&Executor> {
        self.executors.iter().find(|e| e.name == name)
    }

    pub fn register(&mut self, ex: Executor) {
        match self.executors.iter_mut().find(|e| e.name == ex.name) {
            Some(e) => *e = ex,
            None => self.executors.push(ex),
        }
    }

    pub fn running(&self) -> bool {
        self.store
            .rows("requests")
            .any(|r| r.get("status").and_then(Value::as_str) == Some("running"))
    }

    fn attempts_where(&self, f: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut v: Vec<Value> = self
            .store
            .rows("attempts")
            .filter(|a| f(a))
            .cloned()
            .collect();
        v.sort_by_key(|a| i(a, "_n"));
        v
    }

    /// Отключение узла: активные аренды исполнителя отзываются сразу, задачи уходят на повтор.
    pub fn set_health(&mut self, name: &str, healthy: bool, now: i64) {
        if let Some(e) = self.executors.iter_mut().find(|e| e.name == name) {
            e.healthy = healthy;
        }
        if !healthy {
            for att in
                self.attempts_where(|a| s(a, "executor") == name && s(a, "state") == "leased")
            {
                self.end_attempt(
                    &att,
                    "expired",
                    now,
                    json!({"reason": "executor_unhealthy"}),
                );
                self.after_lost_attempt(&att, "executor_unhealthy");
            }
        }
    }

    // ---- submit
    pub fn submit(
        &mut self,
        owner: &str,
        tasks: &[Value],
        inputs: &Map<String, Value>,
        budget_calls: i64,
        now: i64,
    ) -> CResult<String> {
        check_id_str(owner, "owner")?;
        if !(1..=MAX_TASKS).contains(&tasks.len()) {
            return cerr(format!("request needs 1..{MAX_TASKS} tasks"));
        }
        let mut ids = vec![];
        for t in tasks {
            ids.push(check_id(t.get("task_id"), "task_id")?);
        }
        if ids.iter().any(|x| x.len() > MAX_TASK_ID) {
            return cerr(format!("task_id longer than {MAX_TASK_ID}"));
        }
        if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
            return cerr("duplicate task_id");
        }
        for alias in inputs.keys() {
            check_id_str(alias, "input alias")?;
            if ids.contains(alias)
                || alias.starts_with("D-")
                || alias.starts_with("C-")
                || alias.starts_with("V-")
            {
                return cerr("input alias collides with task or artifact names");
            }
        }
        for t in tasks {
            for d in strs(t, "depends_on") {
                if !ids.contains(&d) || d == s(t, "task_id") {
                    return cerr(format!("unknown dependency {d}"));
                }
            }
            for r in strs(t, "input_refs") {
                if !inputs.contains_key(&r) {
                    return cerr(format!("unknown input {r}"));
                }
            }
            check_id(t.get("operation"), "operation")?;
            check_id(t.get("output_type"), "output_type")?;
            let policy = t
                .get("acceptance_policy")
                .and_then(Value::as_str)
                .unwrap_or("independent-check");
            if !POLICY_RE.is_match(policy) {
                return cerr("bad acceptance_policy");
            }
            if let Some(p) = policy.strip_prefix("program:") {
                if !PROGRAM_POLICIES.contains(&p) {
                    return cerr(format!("unknown program policy {policy}"));
                }
            }
            let instr = t.get("instruction").and_then(Value::as_str).map(str::trim);
            if !instr.is_some_and(|x| !x.is_empty() && x.chars().count() <= MAX_INSTRUCTION_CHARS) {
                return cerr(format!(
                    "instruction required, up to {MAX_INSTRUCTION_CHARS} chars"
                ));
            }
            let lim = t.get("limits").cloned().unwrap_or(json!({}));
            let ok = lim.as_object().is_some_and(|l| {
                l.keys()
                    .all(|k| k == "max_output_tokens" || k == "timeout_s")
                    && l.values().all(|v| int_of(Some(v)).is_some())
                    && (1..=32768).contains(&int_of(l.get("max_output_tokens")).unwrap_or(600))
                    && (1..=3600).contains(&int_of(l.get("timeout_s")).unwrap_or(45))
            });
            if !ok {
                return cerr("bad limits");
            }
        }
        let order = toposort(tasks)?;
        let rid = format!("Q{}", &crate::util::uuid_hex()[..12]);
        let mut files = vec![];
        for (alias, obj) in inputs {
            let path = artifact_path(&rid, alias)?;
            let data = canonical_bytes(obj)?;
            self.store.write_artifact_file(&path, &data)?;
            files.push((alias.clone(), path, data));
        }
        self.store.begin();
        let r = self.submit_rows(owner, tasks, &order, &rid, budget_calls, files, now);
        match r {
            Ok(()) => self.store.commit(),
            Err(e) => {
                self.store.rollback();
                return Err(e);
            }
        }
        Ok(rid)
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_rows(
        &mut self,
        owner: &str,
        tasks: &[Value],
        order: &[String],
        rid: &str,
        budget: i64,
        files: Vec<(String, String, Vec<u8>)>,
        now: i64,
    ) -> CResult<()> {
        let n = self.store.next_n();
        self.store.put(
            "requests",
            rid,
            json!({"request_id": rid, "owner": owner, "status": "running", "reason": "", "graph_version": 1,
                   "budget_calls": budget, "used_calls": 0, "session": format!("cog-{rid}"), "out_seq": 0,
                   "created_ms": now, "finished_ms": null, "_n": n}),
        );
        for (alias, path, data) in files {
            self.store.register_artifact(
                rid,
                &alias,
                &path,
                &data,
                INPUT_SCHEMA,
                now,
                None,
                None,
                None,
            )?;
        }
        for (ord, tid) in order.iter().enumerate() {
            let t = tasks.iter().find(|t| s(t, "task_id") == *tid).unwrap();
            let mut limits = json!({"max_output_tokens": 600, "timeout_s": 45});
            if let Some(Value::Object(l)) = t.get("limits") {
                for (k, v) in l {
                    limits[k] = v.clone();
                }
            }
            crate::cognitive::contracts::sort_keys(&mut limits);
            let deps = strs(t, "depends_on");
            self.store.put(
                "tasks",
                &k2(rid, tid),
                json!({"request_id": rid, "task_id": tid, "ord": ord, "operation": s(t, "operation"),
                       "output_type": s(t, "output_type"), "depends_on": deps,
                       "requirement_ids": strs(t, "requirement_ids"), "input_refs": strs(t, "input_refs"),
                       "instruction": s(t, "instruction").trim(),
                       "acceptance_policy": t.get("acceptance_policy").and_then(Value::as_str).unwrap_or("independent-check"),
                       "limits": limits, "state": if deps.is_empty() { "ready" } else { "blocked" }, "reason": "",
                       "n_solve": 0, "n_check": 0, "candidate_alias": null, "author_fingerprint": null,
                       "accepted_alias": null}),
            );
        }
        self.store.log(
            Some(rid),
            now,
            "submitted",
            json!({"owner": owner, "tasks": order, "budget_calls": budget}),
        );
        Ok(())
    }

    // ---- helpers
    fn task(&self, rid: &str, tid: &str) -> Option<Value> {
        self.store.get("tasks", &k2(rid, tid)).cloned()
    }

    fn tasks_of(&self, rid: &str) -> Vec<Value> {
        let mut v: Vec<Value> = self
            .store
            .prefix("tasks", rid)
            .into_iter()
            .cloned()
            .collect();
        v.sort_by_key(|t| i(t, "ord"));
        v
    }

    fn set_task(&mut self, rid: &str, tid: &str, kw: &[(&str, Value)]) {
        self.store.set("tasks", &k2(rid, tid), kw);
    }

    fn end_attempt(&mut self, att: &Value, state: &str, now: i64, detail: Value) {
        let rid = s(att, "request_id");
        let aid = s(att, "attempt_id");
        self.store.set(
            "attempts",
            &k2(&rid, &aid),
            &[("state", json!(state)), ("finished_ms", json!(now))],
        );
        let g = s(att, "resource_group");
        if let Some(l) = self.store.get("resource_leases", &g) {
            if s(l, "attempt_id") == aid && s(l, "request_id") == rid {
                self.store.del("resource_leases", &g);
            }
        }
        let mut d = json!({"attempt": aid, "executor": s(att, "executor")});
        if let Value::Object(m) = detail {
            for (k, v) in m {
                d[k] = v;
            }
        }
        self.store
            .log(Some(&rid), now, &format!("attempt_{state}"), d);
    }

    /// Попытка истекла/упала/отозвана: ограниченный повтор на другом совместимом узле.
    fn after_lost_attempt(&mut self, att: &Value, reason: &str) {
        let (rid, tid) = (s(att, "request_id"), s(att, "task_id"));
        let Some(task) = self.task(&rid, &tid) else {
            return;
        };
        let st = s(&task, "state");
        if s(att, "kind") == "solve" && st == "leased" {
            if i(&task, "n_solve") <= MAX_RETRIES {
                self.set_task(
                    &rid,
                    &tid,
                    &[("state", json!("ready")), ("reason", json!(reason))],
                );
            } else {
                self.set_task(
                    &rid,
                    &tid,
                    &[
                        ("state", json!("failed")),
                        ("reason", json!(format!("retries_exhausted:{reason}"))),
                    ],
                );
            }
        } else if s(att, "kind") == "check" && st == "checking" {
            if i(&task, "n_check") <= MAX_RETRIES {
                self.set_task(
                    &rid,
                    &tid,
                    &[("state", json!("candidate")), ("reason", json!(reason))],
                );
            } else {
                self.set_task(
                    &rid,
                    &tid,
                    &[
                        ("state", json!("unknown")),
                        ("reason", json!(format!("check_unavailable:{reason}"))),
                    ],
                );
            }
        }
    }

    /// Доверенный адаптер разрешает ссылки до вызова модели (§21.2).
    pub fn resolve_inputs(&self, rid: &str, aliases: &[String]) -> CResult<Map<String, Value>> {
        let mut out = Map::new();
        for a in aliases {
            let row = self
                .store
                .artifact(rid, a)
                .ok_or_else(|| CogError::Other(format!("KeyError: '{a}'")))?;
            let obj: Value = serde_json::from_slice(&self.store.artifact_bytes(rid, a)?)
                .map_err(|e| CogError::Other(e.to_string()))?;
            let v = if s(row, "schema") == INPUT_SCHEMA {
                obj
            } else {
                obj.get("payload").cloned().unwrap_or(Value::Null)
            };
            out.insert(a.clone(), v);
        }
        Ok(out)
    }

    fn input_refs(&self, rid: &str, task: &Value) -> CResult<Vec<String>> {
        let mut refs = strs(task, "input_refs");
        for dep in strs(task, "depends_on") {
            let a = self
                .task(rid, &dep)
                .and_then(|t| {
                    t.get("accepted_alias")
                        .and_then(Value::as_str)
                        .map(String::from)
                })
                .ok_or_else(|| {
                    CogError::Other(format!("dependency {dep} has no accepted artifact"))
                })?;
            refs.push(a);
        }
        Ok(refs)
    }

    // ---- цикл назначения
    /// Один шаг: истечение аренд, разблокировка, назначение готовых задач, завершение запросов.
    /// busy — resource_group, занятые обычными задачами хаба (None — источник недоступен: не назначаем).
    pub fn tick(&mut self, now: i64, busy: Option<&BTreeSet<String>>) -> Vec<Dispatch> {
        let mut out = vec![];
        for att in self.attempts_where(|a| s(a, "state") == "leased" && i(a, "deadline_ms") < now) {
            self.end_attempt(&att, "expired", now, json!({}));
            self.after_lost_attempt(&att, "lease_expired");
        }
        let mut reqs: Vec<Value> = self
            .store
            .rows("requests")
            .filter(|r| s(r, "status") == "running")
            .cloned()
            .collect();
        reqs.sort_by_key(|r| (i(r, "created_ms"), i(r, "_n")));
        for req in reqs {
            let rid = s(&req, "request_id");
            if now > i(&req, "created_ms") + self.request_timeout_ms {
                self.close_open_tasks(&rid, now, "request_timeout");
            }
            for task in self.tasks_of(&rid) {
                if s(&task, "state") == "blocked" {
                    let states: Vec<String> = strs(&task, "depends_on")
                        .iter()
                        .map(|d| {
                            self.task(&rid, d)
                                .map(|t| s(&t, "state"))
                                .unwrap_or_default()
                        })
                        .collect();
                    let tid = s(&task, "task_id");
                    if states.iter().all(|x| x == "accepted") {
                        self.set_task(&rid, &tid, &[("state", json!("ready"))]);
                    } else if states
                        .iter()
                        .any(|x| x == "unknown" || x == "failed" || x == "cancelled")
                    {
                        self.set_task(
                            &rid,
                            &tid,
                            &[
                                ("state", json!("unknown")),
                                ("reason", json!("dependency_not_accepted")),
                            ],
                        );
                    }
                }
            }
            let ready: Vec<Value> = self
                .tasks_of(&rid)
                .into_iter()
                .filter(|t| matches!(s(t, "state").as_str(), "ready" | "candidate"))
                .collect();
            for task in ready {
                let kind = if s(&task, "state") == "ready" {
                    "solve"
                } else {
                    "check"
                };
                if kind == "check" && s(&task, "acceptance_policy") != "independent-check" {
                    continue;
                }
                self.store.begin();
                let req = self
                    .store
                    .get("requests", &rid)
                    .cloned()
                    .unwrap_or(Value::Null);
                match self.lease(&req, &task, kind, now, busy) {
                    Ok(d) => {
                        self.store.commit();
                        if let Some(d) = d {
                            out.push(d);
                        }
                    }
                    Err(e) => {
                        self.store.rollback();
                        let tid = s(&task, "task_id");
                        self.set_task(
                            &rid,
                            &tid,
                            &[
                                ("state", json!("failed")),
                                ("reason", json!("dispatch_error")),
                            ],
                        );
                        self.store.log(
                            Some(&rid),
                            now,
                            "dispatch_error",
                            json!({"task": tid, "error": crate::util::clip(&e.to_string(), 200)}),
                        );
                    }
                }
            }
            self.maybe_finish(&rid, now);
        }
        out
    }

    fn lease(
        &mut self,
        req: &Value,
        task: &Value,
        kind: &str,
        now: i64,
        busy_ext: Option<&BTreeSet<String>>,
    ) -> CResult<Option<Dispatch>> {
        let rid = s(req, "request_id");
        let tid = s(task, "task_id");
        let op = s(task, "operation");
        let author = task.get("author_fingerprint").and_then(Value::as_str);
        let admitted: Vec<Executor> = self
            .executors
            .iter()
            .filter(|e| {
                e.admits(kind, &op) && (kind == "solve" || Some(e.fingerprint.as_str()) != author)
            })
            .cloned()
            .collect();
        if admitted.is_empty() {
            let reason = if kind == "solve" {
                "no_admitted_executor"
            } else {
                "no_independent_checker"
            };
            self.set_task(
                &rid,
                &tid,
                &[("state", json!("unknown")), ("reason", json!(reason))],
            );
            self.store.log(
                Some(&rid),
                now,
                "task_unknown",
                json!({"task": tid, "reason": reason}),
            );
            return Ok(None);
        }
        if i(req, "used_calls") >= i(req, "budget_calls") {
            return Ok(None);
        }
        let mut busy: BTreeSet<String> = self
            .store
            .rows("resource_leases")
            .map(|r| s(r, "resource_group"))
            .collect();
        match busy_ext {
            Some(b) => busy.extend(b.iter().cloned()),
            None => return Ok(None),
        }
        let previous: BTreeSet<String> = self
            .store
            .prefix("attempts", &rid)
            .into_iter()
            .filter(|a| s(a, "task_id") == tid && s(a, "kind") == kind)
            .map(|a| s(a, "executor"))
            .collect();
        let mut free: Vec<Executor> = admitted
            .into_iter()
            .filter(|e| e.healthy && !busy.contains(&e.resource_group))
            .collect();
        if free.is_empty() {
            return Ok(None);
        }
        free.sort_by_key(|e| previous.contains(&e.name));
        let ex = free.remove(0);
        let n = i(
            task,
            if kind == "solve" {
                "n_solve"
            } else {
                "n_check"
            },
        ) + 1;
        let attempt_id = format!("{tid}.{}{n}", if kind == "solve" { 'a' } else { 'c' });
        let limits = task.get("limits").cloned().unwrap_or(json!({}));
        let deadline = now + i(&limits, "timeout_s") * 1000;
        let mut refs = self.input_refs(&rid, task)?;
        let cand = task
            .get("candidate_alias")
            .and_then(Value::as_str)
            .map(String::from);
        if kind == "check" {
            refs.push(cand.clone().unwrap_or_default());
        }
        let mut shas = Map::new();
        for a in &refs {
            let sha = self
                .store
                .artifact(&rid, a)
                .map(|r| s(r, "sha256"))
                .ok_or_else(|| CogError::Other(format!("KeyError: '{a}'")))?;
            shas.insert(a.clone(), json!(sha));
        }
        let mut contract = json!({
            "schema_version": TASK_SCHEMA, "request_id": rid, "task_id": tid, "attempt_id": attempt_id,
            "lease_epoch": n, "graph_version": i(req, "graph_version"), "kind": kind, "operation": op,
            "output_type": if kind == "solve" { s(task, "output_type") } else { "CheckResult".into() },
            "requirement_ids": strs(task, "requirement_ids"), "depends_on": strs(task, "depends_on"),
            "input_refs": refs, "input_sha256": shas, "instruction": s(task, "instruction"),
            "acceptance_policy": s(task, "acceptance_policy"), "limits": limits, "deadline_ms": deadline,
            "executor": ex.name, "permissions": no_permissions(),
        });
        if kind == "check" {
            let c = cand.unwrap_or_default();
            let sha = self
                .store
                .artifact(&rid, &c)
                .map(|r| s(r, "sha256"))
                .unwrap_or_default();
            contract["target_artifact"] = json!(c);
            contract["target_sha256"] = json!(sha);
        }
        validate_task(&contract)?;
        let inputs = self.resolve_inputs(&rid, &refs)?;
        let alias = format!("D-{attempt_id}");
        let path = artifact_path(&rid, &alias)?;
        let data = canonical_bytes(&contract)?;
        self.store.write_artifact_file(&path, &data)?;
        let sha = self.store.register_artifact(
            &rid,
            &alias,
            &path,
            &data,
            TASK_SCHEMA,
            now,
            Some(&tid),
            Some(&attempt_id),
            None,
        )?;
        let an = self.store.next_n();
        self.store.put(
            "attempts",
            &k2(&rid, &attempt_id),
            json!({"request_id": rid, "attempt_id": attempt_id, "task_id": tid, "kind": kind, "epoch": n,
                   "executor": ex.name, "fingerprint": ex.fingerprint, "resource_group": ex.resource_group,
                   "state": "leased", "deadline_ms": deadline, "created_ms": now, "finished_ms": null,
                   "target_alias": contract.get("target_artifact").cloned().unwrap_or(Value::Null),
                   "contract_alias": alias, "_n": an}),
        );
        self.store.put(
            "resource_leases",
            &ex.resource_group,
            json!({"resource_group": ex.resource_group, "request_id": rid, "attempt_id": attempt_id,
                   "deadline_ms": deadline}),
        );
        self.store.set(
            "requests",
            &rid,
            &[("used_calls", json!(i(req, "used_calls") + 1))],
        );
        if kind == "solve" {
            self.set_task(
                &rid,
                &tid,
                &[
                    ("state", json!("leased")),
                    ("n_solve", json!(n)),
                    ("candidate_alias", Value::Null),
                    ("author_fingerprint", Value::Null),
                    ("reason", json!("")),
                ],
            );
        } else {
            self.set_task(
                &rid,
                &tid,
                &[("state", json!("checking")), ("n_check", json!(n))],
            );
        }
        self.store.log(
            Some(&rid),
            now,
            "leased",
            json!({"task": tid, "attempt": attempt_id, "kind": kind,
            "executor": ex.name, "deadline_ms": deadline}),
        );
        Ok(Some(Dispatch {
            request_id: rid,
            attempt_id,
            executor: ex.name.clone(),
            contract,
            contract_alias: alias,
            contract_path: path,
            contract_sha256: sha,
            inputs,
        }))
    }

    fn close_open_tasks(&mut self, rid: &str, now: i64, reason: &str) {
        for att in self.attempts_where(|a| s(a, "request_id") == rid && s(a, "state") == "leased") {
            self.end_attempt(&att, "revoked", now, json!({}));
        }
        for t in self.tasks_of(rid) {
            if !FINAL.contains(&s(&t, "state").as_str()) {
                self.set_task(
                    rid,
                    &s(&t, "task_id"),
                    &[("state", json!("unknown")), ("reason", json!(reason))],
                );
            }
        }
    }

    pub fn maybe_finish(&mut self, rid: &str, now: i64) {
        let Some(req) = self.store.get("requests", rid).cloned() else {
            return;
        };
        if s(&req, "status") != "running" {
            return;
        }
        let mut states: Vec<String> = self.tasks_of(rid).iter().map(|t| s(t, "state")).collect();
        let active = self
            .store
            .prefix("attempts", rid)
            .iter()
            .any(|a| s(a, "state") == "leased");
        if i(&req, "used_calls") >= i(&req, "budget_calls")
            && !active
            && states.iter().any(|x| !FINAL.contains(&x.as_str()))
        {
            self.close_open_tasks(rid, now, "budget_exhausted");
            states = self.tasks_of(rid).iter().map(|t| s(t, "state")).collect();
        }
        if states.iter().any(|x| !FINAL.contains(&x.as_str())) {
            return;
        }
        let status = if states.iter().all(|x| x == "accepted") {
            "completed"
        } else if states.iter().any(|x| x == "accepted") {
            "partial"
        } else {
            "insufficient_evidence"
        };
        self.store.set(
            "requests",
            rid,
            &[("status", json!(status)), ("finished_ms", json!(now))],
        );
        self.store
            .log(Some(rid), now, "finished", json!({"status": status}));
    }

    // ---- приём ответов
    fn current_attempt(
        &self,
        rid: &str,
        attempt_id: &str,
        sender: &str,
        kind: &str,
        obj: &Value,
        now: i64,
    ) -> Result<(Value, bool), Rejected> {
        let Some(att) = self.store.get("attempts", &k2(rid, attempt_id)).cloned() else {
            return rej("unknown_attempt");
        };
        if s(&att, "executor") != sender {
            return rej("not_assigned_executor");
        }
        if s(&att, "kind") != kind {
            return rej("wrong_message_for_attempt");
        }
        if s(obj, "task_id") != s(&att, "task_id")
            || obj.get("lease_epoch") != att.get("epoch")
            || s(obj, "request_id") != rid
        {
            return rej("contract_mismatch");
        }
        if s(obj, "model_fingerprint") != s(&att, "fingerprint") {
            return rej("fingerprint_mismatch");
        }
        let running = self
            .store
            .get("requests", rid)
            .is_some_and(|r| s(r, "status") == "running");
        let current = running && s(&att, "state") == "leased" && now <= i(&att, "deadline_ms");
        Ok((att, current))
    }

    fn on_candidate(
        &mut self,
        rid: &str,
        attempt_id: &str,
        sender: &str,
        cand: &Value,
        alias: &str,
        now: i64,
    ) -> Result<String, Rejected> {
        let (att, current) = self.current_attempt(rid, attempt_id, sender, "solve", cand, now)?;
        let task = self.task(rid, &s(&att, "task_id")).unwrap_or(Value::Null);
        if s(cand, "output_type") != s(&task, "output_type") {
            return rej("output_type_mismatch");
        }
        if !current {
            self.store.log(
                Some(rid),
                now,
                "late_candidate",
                json!({"attempt": attempt_id, "alias": alias,
                "attempt_state": s(&att, "state")}),
            );
            return Ok("late".into());
        }
        self.end_attempt(&att, "done", now, json!({}));
        let tid = s(&task, "task_id");
        self.set_task(
            rid,
            &tid,
            &[
                ("candidate_alias", json!(alias)),
                ("author_fingerprint", json!(s(cand, "model_fingerprint"))),
            ],
        );
        let status = s(cand, "status");
        if status != "candidate" {
            self.set_task(
                rid,
                &tid,
                &[("state", json!("unknown")), ("reason", json!(status))],
            );
            return Ok("unknown".into());
        }
        let policy = s(&task, "acceptance_policy");
        if let Some(name) = policy.strip_prefix("program:") {
            let verdict = match self
                .input_refs(rid, &task)
                .and_then(|r| self.resolve_inputs(rid, &r))
                .and_then(|inputs| program_policy(name, &cand["payload"], &inputs))
            {
                Ok(v) => v,
                Err(e) => {
                    self.store.log(
                        Some(rid),
                        now,
                        "program_check_error",
                        json!({"task": tid, "error": crate::util::clip(&e.to_string(), 200)}),
                    );
                    "unknown"
                }
            };
            let sha = self
                .store
                .artifact(rid, alias)
                .map(|r| s(r, "sha256"))
                .unwrap_or_default();
            let ca = format!("P-{attempt_id}");
            self.store.put(
                "checks",
                &k2(rid, &ca),
                json!({"request_id": rid, "check_alias": ca, "task_id": tid,
                "target_alias": alias, "target_sha256": sha, "verdict": verdict, "checker": policy,
                "checker_fingerprint": policy, "method": "program", "created_ms": now}),
            );
            return Ok(self.apply_verdict(rid, &tid, verdict, alias, now));
        }
        self.set_task(
            rid,
            &tid,
            &[("state", json!("candidate")), ("reason", json!(""))],
        );
        Ok("candidate".into())
    }

    fn on_check(
        &mut self,
        rid: &str,
        attempt_id: &str,
        sender: &str,
        chk: &Value,
        alias: &str,
        now: i64,
    ) -> Result<String, Rejected> {
        let (att, current) = self.current_attempt(rid, attempt_id, sender, "check", chk, now)?;
        let task = self.task(rid, &s(&att, "task_id")).unwrap_or(Value::Null);
        let target_alias = s(&att, "target_alias");
        let target = self.store.artifact(rid, &target_alias).cloned();
        if s(chk, "target_artifact") != target_alias
            || target.is_none()
            || s(chk, "target_sha256") != s(target.as_ref().unwrap(), "sha256")
        {
            return rej("wrong_check_target");
        }
        if chk.get("model_fingerprint") == task.get("author_fingerprint") {
            return rej("checker_not_independent");
        }
        if !current {
            self.store.log(
                Some(rid),
                now,
                "late_check",
                json!({"attempt": attempt_id, "alias": alias,
                "attempt_state": s(&att, "state")}),
            );
            return Ok("late".into());
        }
        self.end_attempt(&att, "done", now, json!({}));
        let tid = s(&task, "task_id");
        self.store.put("checks", &k2(rid, alias), json!({"request_id": rid, "check_alias": alias, "task_id": tid,
            "target_alias": target_alias, "target_sha256": s(chk, "target_sha256"), "verdict": s(chk, "verdict"),
            "checker": sender, "checker_fingerprint": s(chk, "model_fingerprint"), "method": s(chk, "method"),
            "created_ms": now}));
        Ok(self.apply_verdict(rid, &tid, &s(chk, "verdict"), &target_alias, now))
    }

    fn apply_verdict(
        &mut self,
        rid: &str,
        tid: &str,
        verdict: &str,
        alias: &str,
        now: i64,
    ) -> String {
        let task = self.task(rid, tid).unwrap_or(Value::Null);
        let outcome = match verdict {
            "pass" => {
                self.set_task(
                    rid,
                    tid,
                    &[
                        ("state", json!("accepted")),
                        ("accepted_alias", json!(alias)),
                        ("reason", json!("")),
                    ],
                );
                "accepted"
            }
            "fail" if i(&task, "n_solve") <= MAX_RETRIES => {
                self.set_task(
                    rid,
                    tid,
                    &[("state", json!("ready")), ("reason", json!("rejected"))],
                );
                "rejected_retry"
            }
            "fail" => {
                self.set_task(
                    rid,
                    tid,
                    &[("state", json!("failed")), ("reason", json!("rejected"))],
                );
                "failed"
            }
            _ => {
                self.set_task(
                    rid,
                    tid,
                    &[
                        ("state", json!("unknown")),
                        ("reason", json!("check_unknown")),
                    ],
                );
                "unknown"
            }
        };
        self.store.log(
            Some(rid),
            now,
            "verdict",
            json!({"task": tid, "verdict": verdict, "outcome": outcome,
            "artifact": alias}),
        );
        outcome.into()
    }

    /// ERR / RES FAIL от исполнителя: попытка неудачна, ограниченный повтор.
    fn on_failure(
        &mut self,
        rid: &str,
        attempt_id: &str,
        sender: &str,
        code: &str,
        now: i64,
    ) -> Result<String, Rejected> {
        let Some(att) = self.store.get("attempts", &k2(rid, attempt_id)).cloned() else {
            return rej("unknown_attempt");
        };
        if s(&att, "executor") != sender {
            return rej("not_assigned_executor");
        }
        if s(&att, "state") != "leased" {
            self.store.log(
                Some(rid),
                now,
                "late_failure",
                json!({"attempt": attempt_id, "code": code}),
            );
            return Ok("late".into());
        }
        self.end_attempt(&att, "failed", now, json!({"code": code}));
        self.after_lost_attempt(&att, &format!("executor_error:{code}"));
        if code == "UNREACHABLE" && self.executor(sender).is_some_and(|e| e.healthy) {
            self.set_health(sender, false, now);
            self.store.log(
                Some(rid),
                now,
                "executor_marked_unhealthy",
                json!({"executor": sender, "code": code}),
            );
        }
        Ok("failed".into())
    }

    /// Долговечный приём ответа исполнителя (receiver.py). authenticated — имя исполнителя из канала хаба.
    pub fn receive(&mut self, msg: &Reply, authenticated: &str, now: i64) -> Value {
        match self.receive_inner(msg, authenticated, now) {
            Ok(v) => v,
            Err(Rejected(code)) => {
                self.store.log(
                    None,
                    now,
                    "frame_rejected",
                    json!({"code": code, "sender": crate::util::clip(authenticated, 64)}),
                );
                json!({"ok": false, "outcome": code})
            }
        }
    }

    fn receive_inner(&mut self, msg: &Reply, sender: &str, now: i64) -> Result<Value, Rejected> {
        if msg.sender != sender {
            return rej("sender_not_authenticated");
        }
        if msg.recipient != HUB {
            return rej("wrong_recipient");
        }
        if now > msg.sent_ms + msg.ttl_ms {
            return rej("expired");
        }
        if msg.sent_ms > now + MAX_FUTURE_SKEW_MS {
            return rej("from_future");
        }
        let Some(rid) = self
            .store
            .rows("requests")
            .find(|r| s(r, "session") == msg.session)
            .map(|r| s(r, "request_id"))
        else {
            return rej("unknown_session");
        };
        let wire_sha = sha256_hex(&canonical_bytes(&msg.wire()).unwrap_or_default());
        let key = format!(
            "{}\u{1}{}\u{1}{}\u{1}{}",
            msg.session,
            msg.sender,
            msg.recipient,
            bf_db::ikey(msg.seq)
        );
        if let Some(seen) = self.store.get("inbox", &key) {
            if s(seen, "wire_sha256") != wire_sha {
                return rej("seq_conflict");
            }
            return Ok(json!({"ok": true, "outcome": "duplicate",
                "key": [msg.session, msg.sender, msg.recipient, msg.seq], "wire_sha256": wire_sha}));
        }
        self.store.begin();
        let outcome = match self.apply(&rid, msg, now) {
            Ok(o) => o,
            Err(r) => {
                self.store.rollback();
                return Err(r);
            }
        };
        self.store.put(
            "inbox",
            &key,
            json!({"session": msg.session, "sender": msg.sender,
            "recipient": msg.recipient, "seq": msg.seq, "wire_sha256": wire_sha, "received_ms": now,
            "outcome": outcome}),
        );
        self.store.log(
            Some(&rid),
            now,
            "frame_applied",
            json!({"kind": msg.kind(), "sender": msg.sender,
            "seq": msg.seq, "outcome": outcome}),
        );
        self.maybe_finish(&rid, now);
        self.store.commit();
        Ok(
            json!({"ok": true, "outcome": outcome, "key": [msg.session, msg.sender, msg.recipient, msg.seq],
                  "wire_sha256": wire_sha}),
        )
    }

    fn apply(&mut self, rid: &str, msg: &Reply, now: i64) -> Result<String, Rejected> {
        let (task, status, artifacts, checks) = match &msg.body {
            Body::Error { code, related } => {
                return self.on_failure(rid, related, &msg.sender, code, now);
            }
            Body::Handoff {
                task,
                status,
                artifacts,
                checks,
            } => (task, status, artifacts, checks),
        };
        if status != "COMPLETE" {
            return rej("unexpected_handoff_status");
        }
        let Some(att) = self.store.get("attempts", &k2(rid, task)).cloned() else {
            return rej("unknown_attempt");
        };
        let solve = s(&att, "kind") == "solve";
        let alias = format!("{}{task}", if solve { "C-" } else { "V-" });
        let path =
            artifact_path(rid, &alias).map_err(|_| Rejected("unexpected_artifact_path".into()))?;
        if artifacts.len() != 1 || artifacts[0].0 != path {
            return rej("unexpected_artifact_path");
        }
        let Some(data) = msg.attachments.get(&path) else {
            return rej("artifact_missing");
        };
        if sha256_hex(data) != artifacts[0].1 {
            return rej("sha256_mismatch");
        }
        let schema = if solve {
            CANDIDATE_SCHEMA
        } else {
            CHECK_SCHEMA
        };
        let obj = parse_artifact(data, schema).map_err(|_| Rejected("invalid_artifact".into()))?;
        if s(&obj, "attempt_id") != *task {
            return rej("contract_mismatch");
        }
        if !solve {
            for (name, result) in checks {
                if *name != alias || *result != s(&obj, "verdict").to_uppercase() {
                    return rej("chk_projection_mismatch");
                }
            }
        } else if !checks.is_empty() {
            return rej("unexpected_chk");
        }
        self.store
            .write_artifact_file(&path, data)
            .map_err(|_| Rejected("artifact_conflict".into()))?;
        self.store
            .register_artifact(
                rid,
                &alias,
                &path,
                data,
                schema,
                now,
                Some(&s(&obj, "task_id")),
                Some(task),
                Some(&s(&obj, "model_fingerprint")),
            )
            .map_err(|_| Rejected("artifact_conflict".into()))?;
        if solve {
            self.on_candidate(rid, task, &msg.sender, &obj, &alias, now)
        } else {
            self.on_check(rid, task, &msg.sender, &obj, &alias, now)
        }
    }

    // ---- управление
    /// Авторизованная отмена: аренды отзываются, поздний ответ по отозванному epoch не примется.
    pub fn cancel(&mut self, rid: &str, owner: &str, now: i64) -> CResult<String> {
        let Some(req) = self.store.get("requests", rid).cloned() else {
            return Err(CogError::Permission(
                "only the request owner can cancel".into(),
            ));
        };
        if s(&req, "owner") != owner {
            return Err(CogError::Permission(
                "only the request owner can cancel".into(),
            ));
        }
        if s(&req, "status") != "running" {
            return Ok(s(&req, "status"));
        }
        for att in self.attempts_where(|a| s(a, "request_id") == rid && s(a, "state") == "leased") {
            self.end_attempt(&att, "revoked", now, json!({}));
        }
        for t in self.tasks_of(rid) {
            if !FINAL.contains(&s(&t, "state").as_str()) {
                self.set_task(
                    rid,
                    &s(&t, "task_id"),
                    &[
                        ("state", json!("cancelled")),
                        ("reason", json!("request_cancelled")),
                    ],
                );
            }
        }
        self.store.set(
            "requests",
            rid,
            &[("status", json!("cancelled")), ("finished_ms", json!(now))],
        );
        self.store
            .log(Some(rid), now, "cancelled", json!({"by": owner}));
        Ok("cancelled".into())
    }

    pub fn summary(&self, rid: &str, owner: &str) -> CResult<Value> {
        let req = self.store.get("requests", rid);
        let Some(req) = req.filter(|r| s(r, "owner") == owner) else {
            return Err(CogError::Permission(
                "request belongs to another owner".into(),
            ));
        };
        let pick = |v: &Value, cols: &[&str]| -> Value {
            let mut m = Map::new();
            for c in cols {
                m.insert((*c).into(), v.get(*c).cloned().unwrap_or(Value::Null));
            }
            Value::Object(m)
        };
        let tasks: Vec<Value> = self
            .tasks_of(rid)
            .iter()
            .map(|t| {
                pick(
                    t,
                    &[
                        "task_id",
                        "state",
                        "reason",
                        "n_solve",
                        "n_check",
                        "accepted_alias",
                    ],
                )
            })
            .collect();
        let mut atts: Vec<Value> = self
            .store
            .prefix("attempts", rid)
            .into_iter()
            .cloned()
            .collect();
        atts.sort_by_key(|a| (i(a, "created_ms"), i(a, "_n")));
        let atts: Vec<Value> = atts
            .iter()
            .map(|a| {
                pick(
                    a,
                    &[
                        "attempt_id",
                        "kind",
                        "executor",
                        "state",
                        "created_ms",
                        "finished_ms",
                    ],
                )
            })
            .collect();
        let lat: Vec<i64> = atts
            .iter()
            .filter(|a| s(a, "state") == "done" && a["finished_ms"].is_i64())
            .map(|a| i(a, "finished_ms") - i(a, "created_ms"))
            .collect();
        let mut results = Map::new();
        for t in &tasks {
            if s(t, "state") == "accepted" {
                let art = self
                    .store
                    .read_artifact(rid, &s(t, "accepted_alias"), owner)?;
                results.insert(
                    s(t, "task_id"),
                    art.get("payload").cloned().unwrap_or(Value::Null),
                );
            }
        }
        let wall = if req["finished_ms"].is_i64() {
            json!(i(req, "finished_ms") - i(req, "created_ms"))
        } else {
            Value::Null
        };
        Ok(
            json!({"request_id": rid, "status": s(req, "status"), "used_calls": req["used_calls"],
            "budget_calls": req["budget_calls"], "tasks": tasks, "attempts": atts, "results": results,
            "metrics": {"attempts": atts.len(), "done": lat.len(),
                        "latency_ms_max": lat.iter().max(), "latency_ms_sum": lat.iter().sum::<i64>(),
                        "wall_ms": wall}}),
        )
    }
}

// ---- детерминированные политики приёмки (policies.py)

const KV_FIELDS: [&str; 6] = [
    "layers",
    "kv_heads",
    "head_dim",
    "context",
    "batch",
    "bytes_per_elem",
];

fn pos_int(v: Option<&Value>) -> Option<i128> {
    int_of(v).filter(|x| *x > 0)
}

/// Python `==` для чисел и bool (True == 1).
fn py_num(v: Option<&Value>) -> Option<i128> {
    match v {
        Some(Value::Bool(b)) => Some(*b as i128),
        Some(Value::Number(n)) if n.is_f64() => {
            let f = n.as_f64()?;
            (f.fract() == 0.0 && f.abs() < 1e30).then_some(f as i128)
        }
        other => int_of(other),
    }
}

pub fn program_policy(
    name: &str,
    payload: &Value,
    inputs: &Map<String, Value>,
) -> CResult<&'static str> {
    Ok(match name {
        "kv_cache_bytes" => {
            let params = inputs.values().find(|v| {
                v.as_object()
                    .is_some_and(|o| KV_FIELDS.iter().all(|k| o.contains_key(*k)))
            });
            let Some(p) = params.filter(|p| KV_FIELDS.iter().all(|k| pos_int(p.get(*k)).is_some()))
            else {
                return Ok("unknown");
            };
            let Some(got) = payload.as_object().and_then(|o| pos_int(o.get("kv_bytes"))) else {
                return Ok("fail");
            };
            let mut expected: Option<i128> = Some(2);
            for k in KV_FIELDS {
                expected = expected.and_then(|e| e.checked_mul(pos_int(p.get(k)).unwrap()));
            }
            if expected == Some(got) {
                "pass"
            } else {
                "fail"
            }
        }
        "kv_expression" => {
            let Some(Value::Array(factors)) = payload.get("factors") else {
                return Ok("fail");
            };
            if !payload.is_object() {
                return Ok("fail");
            }
            // (ключ сортировки str(f), значение): строки из цифр — целые
            let mut fs: Vec<(String, bool)> = vec![];
            for f in factors {
                match f {
                    Value::String(x) if !x.is_empty() && x.chars().all(|c| c.is_ascii_digit()) => {
                        let t = x.trim_start_matches('0');
                        fs.push((if t.is_empty() { "0".into() } else { t.into() }, true));
                    }
                    Value::String(x) if !x.is_empty() => fs.push((x.clone(), false)),
                    Value::Number(n) if !n.is_f64() => fs.push((n.to_string(), true)),
                    _ => return Ok("fail"),
                }
            }
            fs.sort_by(|a, b| a.0.cmp(&b.0));
            let mut want: Vec<(String, bool)> =
                KV_FIELDS.iter().map(|k| (k.to_string(), false)).collect();
            want.push(("2".into(), true));
            want.sort_by(|a, b| a.0.cmp(&b.0));
            if fs == want {
                "pass"
            } else {
                "fail"
            }
        }
        "budget_fit" => {
            let params = inputs.values().find(|v| {
                v.as_object()
                    .is_some_and(|o| o.contains_key("budget_bytes"))
            });
            let kv = inputs
                .values()
                .find(|v| v.as_object().is_some_and(|o| o.contains_key("kv_bytes")));
            let (Some(p), Some(kv)) = (params, kv) else {
                return Ok("unknown");
            };
            let need = ["weights_bytes", "other_bytes", "budget_bytes"];
            if !need.iter().all(|k| pos_int(p.get(*k)).is_some())
                || pos_int(kv.get("kv_bytes")).is_none()
            {
                return Ok("unknown");
            }
            let g = |k: &str| pos_int(p.get(k)).unwrap();
            let total =
                g("weights_bytes") + pos_int(kv.get("kv_bytes")).unwrap() + g("other_bytes");
            let fits = (total <= g("budget_bytes")) as i128;
            let head = g("budget_bytes") - total;
            let Some(o) = payload.as_object() else {
                return Ok("fail");
            };
            let ok = py_num(o.get("total_bytes")) == Some(total)
                && py_num(o.get("fits")) == Some(fits)
                && py_num(o.get("headroom_bytes")) == Some(head);
            if ok {
                "pass"
            } else {
                "fail"
            }
        }
        _ => return cerr(format!("unknown program policy {name}")),
    })
}

// ---- программный исполнитель (program_exec.py)

pub const PROGRAM_OPERATIONS: [&str; 2] = ["calc_product", "calc_budget"];
const MAX_FACTORS: usize = 16;
const MAX_VALUE: i128 = 1_000_000_000_000_000_000;

fn bounded(v: Option<&Value>) -> Result<i128, ()> {
    int_of(v).filter(|x| *x > 0 && *x <= MAX_VALUE).ok_or(())
}

fn find<'a>(inputs: &'a Map<String, Value>, key: &str) -> Result<&'a Map<String, Value>, ()> {
    inputs
        .values()
        .filter_map(Value::as_object)
        .find(|o| o.contains_key(key))
        .ok_or(())
}

fn calc(op: &str, inputs: &Map<String, Value>) -> Result<Value, ()> {
    match op {
        "calc_product" => {
            let Some(Value::Array(factors)) = find(inputs, "factors")?.get("factors") else {
                return Err(());
            };
            let empty = Map::new();
            let params = inputs
                .values()
                .filter_map(Value::as_object)
                .find(|o| !o.contains_key("factors"))
                .unwrap_or(&empty);
            if !(1..=MAX_FACTORS).contains(&factors.len()) {
                return Err(());
            }
            let mut out: i128 = 1;
            for f in factors {
                let v = match f {
                    Value::String(x) if !x.is_empty() && x.chars().all(|c| c.is_ascii_digit()) => {
                        let n: i128 = x.parse().map_err(|_| ())?;
                        if n <= 0 || n > MAX_VALUE {
                            return Err(());
                        }
                        n
                    }
                    Value::String(x) => bounded(Some(params.get(x).ok_or(())?))?,
                    other => bounded(Some(other))?,
                };
                out = out.checked_mul(v).ok_or(())?;
                if out > MAX_VALUE {
                    return Err(());
                }
            }
            Ok(json!({"kv_bytes": out as i64}))
        }
        "calc_budget" => {
            let p = find(inputs, "budget_bytes")?;
            let kv = bounded(find(inputs, "kv_bytes")?.get("kv_bytes"))?;
            let total = bounded(p.get("weights_bytes"))? + kv + bounded(p.get("other_bytes"))?;
            let budget = bounded(p.get("budget_bytes"))?;
            let head = int_of(p.get("budget_bytes")).ok_or(())? - total;
            Ok(
                json!({"total_bytes": total as i64, "fits": total <= budget, "headroom_bytes": head as i64}),
            )
        }
        _ => Err(()),
    }
}

/// Исполнитель-программа: ответ на назначение (как SimNode с программой).
pub fn program_respond(ex: &Executor, d: &Dispatch, seq: i64, now: i64) -> Option<Reply> {
    let c = &d.contract;
    if s(c, "kind") != "solve" {
        return None;
    }
    let (status, payload) = match calc(&s(c, "operation"), &d.inputs) {
        Ok(p) => ("candidate", p),
        Err(()) => ("insufficient_data", json!({})),
    };
    let obj = json!({"schema_version": CANDIDATE_SCHEMA, "request_id": s(c, "request_id"),
        "task_id": s(c, "task_id"), "attempt_id": s(c, "attempt_id"), "lease_epoch": c["lease_epoch"],
        "status": status, "output_type": s(c, "output_type"), "model_fingerprint": ex.fingerprint,
        "payload": payload, "evidence_refs": c["input_refs"], "assumptions": []});
    Reply::artifact(&ex.name, c, seq, now, &obj).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv() -> Map<String, Value> {
        json!({"P1": {"layers": 32, "kv_heads": 8, "query_heads": 32, "head_dim": 128, "context": 4096, "batch": 1,
            "bytes_per_elem": 2, "weights_bytes": 5_i64 << 30, "other_bytes": 1_i64 << 30, "budget_bytes": 8_i64 << 30}})
        .as_object()
        .unwrap()
        .clone()
    }

    #[test]
    fn policies() {
        let good = json!({"factors": [2, "layers", "kv_heads", "head_dim", "context", "batch", "bytes_per_elem"]});
        assert_eq!(
            program_policy("kv_expression", &good, &kv()).unwrap(),
            "pass"
        );
        let s2 = json!({"factors": ["2", "layers", "kv_heads", "head_dim", "context", "batch", "bytes_per_elem"]});
        assert_eq!(program_policy("kv_expression", &s2, &kv()).unwrap(), "pass");
        let bad = json!({"factors": [2, "layers", "query_heads", "head_dim", "context", "batch", "bytes_per_elem"]});
        assert_eq!(
            program_policy("kv_expression", &bad, &kv()).unwrap(),
            "fail"
        );
        let mut i2 = kv();
        i2.insert("S1".into(), good.clone());
        let r = calc("calc_product", &i2).unwrap();
        assert_eq!(r, json!({"kv_bytes": 536870912}));
        assert_eq!(program_policy("kv_cache_bytes", &r, &kv()).unwrap(), "pass");
        let mut i3 = kv();
        i3.insert("C1".into(), r);
        let b = calc("calc_budget", &i3).unwrap();
        assert_eq!(b["fits"], true);
        assert_eq!(program_policy("budget_fit", &b, &i3).unwrap(), "pass");
    }

    /// Перенос настоящей базы Python: COG_IMPORT_DIR — папка с cognitive.db и artifacts/, созданная
    /// cognitive.Store/Dispatcher (запрос владельца admin1 доведён до completed). Копия — во временной папке.
    #[test]
    fn imports_python_db() {
        let Ok(src) = std::env::var("COG_IMPORT_DIR") else {
            return;
        };
        let d = tempfile::tempdir().unwrap();
        std::fs::copy(format!("{src}/cognitive.db"), d.path().join("cognitive.db")).unwrap();
        let st = Store::open(d.path(), std::path::Path::new(&format!("{src}/artifacts"))).unwrap();
        let core = Core::new(st);
        let rid = s(core.store.rows("requests").next().unwrap(), "request_id");
        let sm = core.summary(&rid, "admin1").unwrap();
        assert_eq!(sm["status"], "completed");
        assert_eq!(sm["results"]["C1"], json!({"kv_bytes": 536870912}));
        assert_eq!(sm["tasks"].as_array().unwrap().len(), 4);
        assert!(core.summary(&rid, "other").is_err());
        assert!(core.store.rows("events").count() > 10);
    }
}
