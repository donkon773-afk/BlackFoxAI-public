//! Sky Support в ходе чата (hub_parts/13_plans.py `_sky_take_budget`, `_sky_meta`, `_await_approval`,
//! `_run_sky_call`, `_sky_worker`): узел зовёт облако блоками ```sky```, режим «☁ Sky» — план делегирования.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::{finish_message, obj, s, system_for, system_parts_raw, tool_msg, Pending, FINAL_ASK};
use crate::app::App;
use crate::sky::{self as skylib, of};
use crate::util::{py_str, truthy};

/// Остаток обращений к облаку на задачу (`llm_opts["_sky_left"]`).
fn budgets() -> &'static Mutex<HashMap<i64, i64>> {
    static B: OnceLock<Mutex<HashMap<i64, i64>>> = OnceLock::new();
    B.get_or_init(Default::default)
}

pub(super) fn init_budget(task_id: i64, max_calls: i64) {
    budgets()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(task_id, max_calls);
}

pub(super) fn forget(task_id: i64) {
    budgets()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&task_id);
}

fn take_budget(task_id: i64) -> bool {
    let mut g = budgets().lock().unwrap_or_else(|e| e.into_inner());
    match g.get_mut(&task_id) {
        Some(left) if *left > 0 => {
            *left -= 1;
            true
        }
        _ => false,
    }
}

/// `_sky_meta`: _exec/_role — для EXEC_GATE (агенты cli/neurolab из чата — только супер-админ с паролем).
fn meta(opts: &Value, tid: &str, origin: &str) -> Value {
    json!({"origin": origin, "thread": tid, "user": s(opts, "_sky_who"), "_exec": truthy(opts.get("_sky_exec")),
        "_role": opts.get("_sky_role").cloned().unwrap_or(Value::Null),
        "_memory_owner": s(opts, "_memory_owner"), "_memory_disabled": truthy(opts.get("_memory_disabled"))})
}

fn audit_call(app: &App, r: &Value, kind: &str, chars: usize, opts: &Value) {
    let tail = if truthy(r.get("ok")) {
        "ok".to_string()
    } else {
        s(r, "error").chars().take(120).collect()
    };
    app.audit(
        "sky_call",
        "",
        &format!(
            "{} [{kind}] {chars} симв. → {tail}",
            py_str(r.get("agent_id").unwrap_or(&Value::Null))
        ),
        s(opts, "_sky_who"),
    );
}

/// `_await_approval`: решение администратора (/api/tools/approve с call_id=key) или отмена задачи.
fn await_approval(
    app: &App,
    key: &str,
    task_id: i64,
    status: &str,
    ev: &AtomicBool,
) -> (Option<bool>, String) {
    if app.runner.task_role(task_id).as_deref() == Some("dev_admin") {
        return (Some(!ev.load(Ordering::Relaxed)), "dev_admin".into());
    }
    app.runner
        .lock()
        .pending
        .insert(key.to_string(), Pending::default());
    app.runner.set_status(task_id, status, &[]);
    while !ev.load(Ordering::Relaxed) && app.runner.lock().pending.get(key).is_some_and(|p| !p.set)
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    let p = app.runner.lock().pending.remove(key).unwrap_or_default();
    (p.decision, p.by)
}

fn node_name(app: &App, nk: &str) -> String {
    app.cfg()
        .nodes
        .get(nk)
        .map(|n| s(n, "name").to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| nk.to_string())
}

/// `_run_sky_call`: блок ```sky``` узла → (подтверждение) → облако → сообщение role=sky. -> сообщение.
pub(super) fn run_call(
    app: &App,
    tid: &str,
    task_id: i64,
    call: &Value,
    origin_key: &str,
    opts: &Value,
    ev: &AtomicBool,
) -> Value {
    let ss = skylib::settings(app);
    let origin = node_name(app, origin_key);
    let sky = of(app);
    let (kind, asked) = (s(call, "kind"), s(call, "agent"));
    let (system, user, redacted, truncated) = sky.prepare(app, kind, s(call, "task"), "");
    let order = sky.route(app, kind, asked);
    let a = order
        .first()
        .cloned()
        .or_else(|| sky.agent(app, asked))
        .unwrap_or(json!({}));
    let or = |k: &str, d: &str| -> Value {
        let v = s(&a, k);
        json!(if !v.is_empty() {
            v
        } else if !asked.is_empty() && k != "avatar" && k != "color" {
            asked
        } else {
            d
        })
    };
    let msg = app.threads.add_message(
        tid,
        json!({"role": "sky", "status": "pending", "task_id": task_id, "kind": kind, "agent_id": or("id", ""),
            "agent_name": or("name", "облако"), "avatar": a.get("avatar").cloned().unwrap_or(json!("☁️")),
            "color": a.get("color").cloned().unwrap_or(json!("#38bdf8")), "asked": asked, "origin_key": origin_key,
            "origin_name": origin, "request": user, "redacted": redacted, "truncated": truncated}),
    );
    let mid = msg
        .as_ref()
        .map(|m| s(m, "id").to_string())
        .unwrap_or_default();
    let upd = |v: Value| app.threads.update_message(tid, &mid, obj(v));
    let fail = |err: String, denied: bool| {
        let mut v = json!({"status": "done", "ok": false, "error": err});
        if denied {
            v["denied"] = json!(true);
        }
        upd(v);
        tool_msg(app, tid, &mid)
    };
    if order.is_empty() {
        let why = if asked.is_empty() {
            String::new()
        } else {
            format!(": «{asked}» выключен или не настроен")
        };
        return fail(format!("нет готовых облачных агентов{why}"), false);
    }
    if !take_budget(task_id) {
        let mc = ss
            .get("max_calls")
            .map(py_str)
            .unwrap_or_else(|| "4".into());
        return fail(
            format!("исчерпан лимит обращений к облаку на одну задачу ({mc})"),
            false,
        );
    }
    if s(&ss, "approve") == "confirm" {
        upd(json!({"awaiting": true}));
        let (decision, by) = await_approval(
            app,
            &mid,
            task_id,
            &format!("Sky: ждёт подтверждения отправки «{}»", s(&a, "name")),
            ev,
        );
        upd(json!({"awaiting": false}));
        if decision != Some(true) {
            app.audit(
                "sky_denied",
                "",
                &format!("{} [{kind}] {} симв.", s(&a, "id"), user.chars().count()),
                &by,
            );
            let why = if decision == Some(false) {
                "отправка в облако отклонена администратором"
            } else {
                "задача остановлена"
            };
            return fail(why.into(), true);
        }
    }
    let on_status = |ag: &Value, state: &str, rid: &str| {
        upd(
            json!({"status": if state == "waiting" { "waiting" } else { "running" }, "agent_id": ag["id"], "agent_name": ag["name"],
            "avatar": ag["avatar"], "color": ag["color"], "desk_rid": if state == "waiting" { rid } else { "" },
            "lab_task": if state == "lab" { rid } else { "" }}),
        );
        let tail = match state {
            "waiting" => "ждём ответ клиента через почтовый ящик…".to_string(),
            "lab" => format!("ждём ответ на доске NeuroLaB ({rid})…"),
            _ => "запрос отправлен…".to_string(),
        };
        app.runner
            .set_status(task_id, &format!("Sky: {} — {tail}", s(ag, "name")), &[]);
    };
    let r = sky.call(
        app,
        kind,
        &system,
        &user,
        asked,
        Some(ev),
        Some(&on_status),
        &meta(opts, tid, &origin),
        None,
    );
    audit_call(app, &r, kind, user.chars().count(), opts);
    let ok = truthy(r.get("ok"));
    let mut v = json!({"status": "done", "ok": ok, "content": r.get("content").cloned().unwrap_or(json!("")),
        "error": if ok { json!("") } else { r.get("error").cloned().unwrap_or(json!("")) },
        "latency_ms": r.get("latency_ms"), "model": r.get("model").cloned().unwrap_or(json!("")), "tokens_in": r.get("tokens_in"),
        "tokens_out": r.get("tokens_out"), "attempts": r.get("attempts").cloned().unwrap_or(json!([])), "agent_id": r.get("agent_id"),
        "agent_name": r.get("agent_name")});
    if truthy(r.get("avatar")) {
        v["avatar"] = r["avatar"].clone();
        v["color"] = r.get("color").cloned().unwrap_or(Value::Null);
    }
    upd(v);
    tool_msg(app, tid, &mid)
}

/// Подзадача плана Sky (`e` в `_sky_worker`).
fn sub_entry(st: &Value, i: usize) -> Value {
    let mut e = json!({"node": "", "agent": "", "node_name": "", "agent_name": "", "avatar": null, "color": null, "note": "",
        "model": null, "redacted": 0, "attempts": [], "desk_rid": "", "lab_task": ""});
    if let Some(o) = st.as_object() {
        for (k, v) in o {
            e[k.as_str()] = v.clone();
        }
    }
    for (k, v) in [
        ("i", json!(i)),
        ("status", json!("queued")),
        ("content", json!("")),
        ("error", json!("")),
        ("latency_ms", Value::Null),
    ] {
        e[k] = v;
    }
    e
}

/// `_sky_worker`: узел-диспетчер делит задачу → подзадачи локально и в облаке параллельно → итог.
#[allow(clippy::too_many_arguments)]
pub(super) fn worker(
    app: &App,
    task_id: i64,
    tid: &str,
    planner: &str,
    prompt: &str,
    opts: &Value,
    skill: &Value,
    no_roles: bool,
    ev: &Arc<AtomicBool>,
) {
    let ss = skylib::settings(app);
    let pcfg = app.cfg().nodes.get(planner).cloned().unwrap_or(json!({}));
    let fast = ss
        .get("plan_mode")
        .and_then(Value::as_str)
        .unwrap_or("fast")
        == "fast";
    let answer_chars = ss
        .get("max_answer_chars")
        .and_then(Value::as_i64)
        .unwrap_or(12000)
        .max(0) as usize;
    let msg = app.threads.add_message(
        tid,
        json!({"role": "assistant", "content": "", "reasoning": "", "status": "streaming", "task_id": task_id, "sky_plan": true,
            "node_key": planner, "node_name": "Sky Support", "node_tag": "SKY", "node_role": format!("план и итог: {}", s(&pcfg, "name")),
            "node_color": "#38bdf8", "node_avatar": "☁️", "model": pcfg.get("model"), "subtasks": [], "phase": "plan"}),
    );
    let mid = msg
        .as_ref()
        .map(|m| s(m, "id").to_string())
        .unwrap_or_default();
    let subs: Mutex<Vec<Value>> = Mutex::new(vec![]);
    let responses: Mutex<Vec<Value>> = Mutex::new(vec![]);
    let push = |kw: Value| {
        let g = subs.lock().unwrap_or_else(|e| e.into_inner());
        let mut m = obj(kw);
        m.insert("subtasks".into(), json!(*g));
        app.threads.update_message(tid, &mid, m);
    };
    let cancelled = || ev.load(Ordering::Relaxed);
    let body = || -> Result<(), ()> {
        let question = format!("{prompt}{}", super::files_text(app, opts));
        let local_keys: Vec<String> = {
            let c = app.cfg();
            let order: Vec<String> = crate::nodes::nodes_public(&c.nodes, &c.settings)
                .as_object()
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            std::iter::once(planner.to_string())
                .chain(order.into_iter().filter(|k| {
                    k != planner
                        && c.nodes
                            .get(k)
                            .is_some_and(|n| super::enabled(n) && s(n, "status") == "online")
                }))
                .collect()
        };
        let locals: Vec<(String, String)> = local_keys
            .iter()
            .map(|k| (k.clone(), node_name(app, k)))
            .collect();
        let sky = of(app);
        let agents = sky.ready_agents(app, None);
        let max_sub = ss.get("max_subtasks").and_then(Value::as_i64).unwrap_or(5);
        let plan_started = Instant::now();
        let mut triage = Value::Null;
        let whole = |to: &str, kind: &str| json!([{"title": "Вся задача", "to": to, "node": "", "agent": "", "kind": kind, "task": question, "why": ""}]);
        let (plan, note) = if fast {
            app.runner.set_status(
                task_id,
                "Sky · выбираю исполнителя…",
                &[("stage", json!(1))],
            );
            let (mut to, mut kind) = (
                if agents.is_empty() { "local" } else { "sky" }.to_string(),
                "solve".to_string(),
            );
            let mut note = "быстрый режим: задача целиком одному исполнителю".to_string();
            if !agents.is_empty() {
                let role = opts.get("_sky_role").and_then(Value::as_str).unwrap_or("");
                triage =
                    skylib::run_triage(app, &question, &ss, s(opts, "_sky_who"), role, Some(ev));
                if truthy(triage.get("to")) {
                    to = s(&triage, "to").to_string();
                    kind = s(&triage, "kind").to_string();
                }
                if truthy(triage.get("note")) {
                    note += &format!(" · {}", s(&triage, "note"));
                }
            }
            (
                whole(&to, &kind).as_array().cloned().unwrap_or_default(),
                note,
            )
        } else {
            app.runner.set_status(
                task_id,
                &format!("Sky · план делегирования ({})…", s(&pcfg, "name")),
                &[("stage", json!(1))],
            );
            let mut popts = opts.clone();
            for (k, v) in [
                ("stream", json!(false)),
                ("temperature", json!(0.2)),
                ("max_tokens", json!((max_sub * 180).clamp(256, 1024))),
                ("reasoning_effort", json!("none")),
                ("_request_timeout_s", json!(20)),
            ] {
                popts[k] = v;
            }
            let msgs = [
                json!({"role": "system", "content": "Ты — диспетчер задач кластера. Отвечаешь кратко, строго JSON, без рассуждений."}),
                json!({"role": "user", "content": skylib::plan_prompt(&question, &locals, &agents, max_sub)}),
            ];
            let r = crate::llm::query_c(app, planner, &msgs, &popts, None, Some(ev));
            responses
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(r.clone());
            let mut plan = skylib::parse_plan(s(&r, "content"), max_sub);
            let mut note = String::new();
            if plan.is_empty() {
                let e = s(&r, "error");
                note = if e.is_empty() {
                    "план не разобран".to_string()
                } else {
                    format!(
                        "диспетчер недоступен ({})",
                        e.chars().take(120).collect::<String>()
                    )
                } + " — задача целиком ушла "
                    + if agents.is_empty() {
                        "локальному узлу"
                    } else {
                        "облаку"
                    };
                plan = whole(if agents.is_empty() { "local" } else { "sky" }, "solve")
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
            }
            (plan, note)
        };
        let mut kw = json!({"plan_ms": plan_started.elapsed().as_millis() as i64, "plan_mode": if fast { "fast" } else { "model" }});
        if triage.is_object() && triage.as_object().is_some_and(|o| !o.is_empty()) {
            let mut t = Map::new();
            for k in [
                "to",
                "kind",
                "fresh",
                "deep",
                "kind_p",
                "model",
                "input_tokens",
                "error",
            ] {
                if let Some(v) = triage.get(k) {
                    t.insert(k.into(), v.clone());
                }
            }
            kw["triage"] = Value::Object(t);
        }
        push(kw);
        let as_local = |e: &mut Value, why: &str| {
            e["to"] = json!("local");
            if !local_keys.iter().any(|k| k == s(e, "node")) {
                let i = e["i"].as_u64().unwrap_or(1) as usize;
                e["node"] = json!(local_keys[(i + local_keys.len() - 1) % local_keys.len()]);
            }
            let n = app
                .cfg()
                .nodes
                .get(s(e, "node"))
                .cloned()
                .unwrap_or(json!({}));
            e["node_name"] = n.get("name").cloned().unwrap_or(json!(""));
            e["avatar"] = n.get("avatar").cloned().unwrap_or(Value::Null);
            e["color"] = n.get("color").cloned().unwrap_or(Value::Null);
            if !why.is_empty() {
                e["note"] = json!(why);
            }
        };
        {
            let mut g = subs.lock().unwrap_or_else(|e| e.into_inner());
            for (i, st) in plan.iter().enumerate() {
                let mut e = sub_entry(st, i + 1);
                if s(&e, "to") == "sky" && agents.is_empty() {
                    as_local(&mut e, "нет готовых облачных агентов — выполнено локально");
                } else if s(&e, "to") == "local" {
                    as_local(&mut e, "");
                } else {
                    let want = s(&e, "agent");
                    let a = Some(want)
                        .filter(|w| !w.is_empty())
                        .and_then(|w| sky.agent(app, w))
                        .filter(|a| agents.contains(a))
                        .or_else(|| sky.route(app, s(&e, "kind"), "").into_iter().next())
                        .unwrap_or_else(|| agents[0].clone());
                    for (k, f) in [
                        ("agent", "id"),
                        ("agent_name", "name"),
                        ("avatar", "avatar"),
                        ("color", "color"),
                    ] {
                        e[k] = a.get(f).cloned().unwrap_or(Value::Null);
                    }
                }
                g.push(e);
            }
        }
        let mut synth_cloud = s(&ss, "synth") == "sky" && !agents.is_empty();
        let any_sky = || {
            subs.lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|e| s(e, "to") == "sky")
        };
        if s(&ss, "approve") == "confirm" && (synth_cloud || any_sky()) {
            let extra = if synth_cloud {
                " · итог соберёт облачный агент — в облако уйдут запрос и результаты подзадач"
            } else {
                ""
            };
            push(
                json!({"phase": "approve", "plan_note": format!("{note}{extra}"), "awaiting": true}),
            );
            let (decision, _) = await_approval(
                app,
                &mid,
                task_id,
                "Sky: ждёт подтверждения отправки в облако",
                ev,
            );
            if decision != Some(true) {
                synth_cloud = false;
                let mut g = subs.lock().unwrap_or_else(|e| e.into_inner());
                for e in g.iter_mut() {
                    if s(e, "to") == "sky" {
                        as_local(e, "отправка в облако отклонена — выполнено локально");
                    }
                }
            }
        }
        push(json!({"phase": "work", "plan_note": note, "awaiting": false}));
        if cancelled() {
            return Err(());
        }
        let (n_local, n_sky) = {
            let g = subs.lock().unwrap_or_else(|e| e.into_inner());
            let l = g.iter().filter(|e| s(e, "to") == "local").count();
            (l, g.len() - l)
        };
        app.runner.set_status(
            task_id,
            &format!("Sky · подзадачи: {n_local} локально, {n_sky} в облаке…"),
            &[("stage", json!(2))],
        );
        let get = |i: usize| subs.lock().unwrap_or_else(|e| e.into_inner())[i].clone();
        let set = |i: usize, kv: Value| {
            {
                let mut g = subs.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(o) = kv.as_object() {
                    for (k, v) in o {
                        g[i][k.as_str()] = v.clone();
                    }
                }
            }
            push(json!({}));
        };
        let run_local = |i: usize| -> Value {
            let e = get(i);
            let nk = s(&e, "node").to_string();
            let system = system_for(app, &nk, prompt, skill, no_roles);
            let user = if fast {
                s(&e, "task").to_string()
            } else {
                format!(
                    "{}\n\n(Это часть большей задачи пользователя: {})",
                    s(&e, "task"),
                    prompt.chars().take(800).collect::<String>()
                )
            };
            set(i, json!({"status": "running"}));
            let mut msgs: Vec<Value> = system
                .map(|x| vec![json!({"role": "system", "content": x})])
                .unwrap_or_default();
            msgs.push(json!({"role": "user", "content": user}));
            let mut last = Instant::now() - Duration::from_secs(1);
            let mut prog = |c: &str, _r: &str| {
                if last.elapsed() > Duration::from_millis(400) {
                    set(i, json!({"content": c}));
                    last = Instant::now();
                }
            };
            let rr = crate::llm::query_c(app, &nk, &msgs, opts, Some(&mut prog), Some(ev));
            let err = rr.get("error").is_some();
            set(
                i,
                json!({"status": if err { "error" } else { "done" }, "content": rr.get("content").cloned().filter(|v| !v.is_null()).unwrap_or(json!("")),
                    "error": rr.get("error").cloned().unwrap_or(json!("")), "latency_ms": rr.get("latency_ms"), "model": rr.get("model")}),
            );
            rr
        };
        let run_sky = |i: usize| -> Value {
            if !take_budget(task_id) {
                {
                    let mut g = subs.lock().unwrap_or_else(|e| e.into_inner());
                    as_local(
                        &mut g[i],
                        "лимит обращений к облаку исчерпан — выполнено локально",
                    );
                }
                return run_local(i);
            }
            let e = get(i);
            let kind = s(&e, "kind").to_string();
            let (mut system, user, redacted, _) = sky.prepare(app, &kind, s(&e, "task"), "");
            if fast {
                let add = s(skill, "addendum");
                if !add.is_empty() {
                    let (_, addendum, _, _) = sky.prepare(app, &kind, add, "");
                    system += &format!("\n\n{addendum}");
                }
                if app
                    .cfg()
                    .settings
                    .pointer("/llm/force_language")
                    .is_none_or(|v| truthy(Some(v)))
                {
                    system += &format!("\n\n{}", crate::llm::language_rule(prompt));
                }
            }
            set(i, json!({"status": "running", "redacted": redacted}));
            let on_status = |a: &Value, state: &str, rid: &str| {
                set(
                    i,
                    json!({"agent": a["id"], "agent_name": a["name"], "avatar": a["avatar"], "color": a["color"],
                        "status": if state == "waiting" { "waiting" } else { "running" }, "desk_rid": if state == "waiting" { rid } else { "" },
                        "lab_task": if state == "lab" { rid } else { "" }}),
                );
            };
            let title: String = s(&e, "title").chars().take(60).collect();
            let rr = sky.call(
                app,
                &kind,
                &system,
                &user,
                s(&e, "agent"),
                Some(ev),
                Some(&on_status),
                &meta(opts, tid, &format!("Sky: {title}")),
                None,
            );
            audit_call(app, &rr, &kind, user.chars().count(), opts);
            set(
                i,
                json!({"latency_ms": rr.get("latency_ms"), "model": rr.get("model").cloned().unwrap_or(json!("")),
                    "attempts": rr.get("attempts").cloned().unwrap_or(json!([]))}),
            );
            if truthy(rr.get("ok")) {
                set(i, json!({"status": "done", "content": rr["content"]}));
                return rr;
            }
            if cancelled() {
                set(i, json!({"status": "error", "error": "задача остановлена"}));
                return rr;
            }
            {
                let why: String = s(&rr, "error").chars().take(160).collect();
                let mut g = subs.lock().unwrap_or_else(|e| e.into_inner());
                as_local(
                    &mut g[i],
                    &format!("облако не ответило ({why}) — выполнено локально"),
                );
            }
            run_local(i)
        };
        let n = subs.lock().unwrap_or_else(|e| e.into_inner()).len();
        let results: Vec<Value> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..n)
                .map(|i| {
                    let to_sky = s(&get(i), "to") == "sky";
                    let (run_sky, run_local) = (&run_sky, &run_local);
                    sc.spawn(move || if to_sky { run_sky(i) } else { run_local(i) })
                })
                .collect();
            hs.into_iter()
                .map(|h| h.join().unwrap_or_else(|_| json!({"error": "сбой потока"})))
                .collect()
        });
        responses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(results);
        if cancelled() {
            return Err(());
        }
        let snapshot = subs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let who_of = |e: &Value| {
            if s(e, "to") == "sky" {
                py_str(e.get("agent_name").unwrap_or(&Value::Null))
            } else {
                py_str(e.get("node_name").unwrap_or(&Value::Null))
            }
        };
        if fast {
            // полный ответ на всю задачу не нужно пересказывать второй моделью
            let e = &snapshot[0];
            let content = if s(e, "to") == "sky" {
                skylib::defuse(s(e, "content"))
            } else {
                s(e, "content").to_string()
            };
            app.threads.update_message(
                tid,
                &mid,
                obj(json!({"status": if s(e, "status") == "done" { "done" } else { "error" }, "phase": "done", "content": content,
                    "error": s(e, "error"), "latency_ms": e.get("latency_ms"), "model": e.get("model"), "synth_by": who_of(e),
                    "direct_answer": true})),
            );
            return Ok(());
        }
        app.runner
            .set_status(task_id, "Sky · итоговый ответ…", &[("stage", json!(3))]);
        push(json!({"phase": "synthesis"}));
        let parts: Vec<String> = snapshot
            .iter()
            .map(|e| {
                let body = if truthy(e.get("content")) {
                    skylib::defuse(
                        &s(e, "content")
                            .chars()
                            .take(answer_chars)
                            .collect::<String>(),
                    )
                } else {
                    let err = s(e, "error");
                    format!(
                        "(нет результата: {})",
                        if err.is_empty() { "пусто" } else { err }
                    )
                };
                format!(
                    "--- Подзадача {}: {} · {} ---\n{body}",
                    py_str(&e["i"]),
                    s(e, "title"),
                    who_of(e)
                )
            })
            .collect();
        let sys_parts = system_parts_raw(
            app,
            planner,
            prompt,
            skill,
            no_roles,
            skylib::table_str("synth"),
        );
        let user = format!(
            "Задача пользователя:\n{question}\n\nРЕЗУЛЬТАТЫ ПОДЗАДАЧ:\n{}\n\n{FINAL_ASK}",
            parts.join("\n\n")
        );
        if synth_cloud && take_budget(task_id) {
            let (_, user_r, _, _) = sky.prepare(app, "solve", &user, "");
            let rest = sys_parts.get(1..).unwrap_or(&[]).join("\n\n");
            let rr = sky.call(
                app,
                "solve",
                &rest,
                &user_r,
                "",
                Some(ev),
                None,
                &meta(opts, tid, "Sky: итог"),
                None,
            );
            audit_call(app, &rr, "solve", user_r.chars().count(), opts);
            if truthy(rr.get("ok")) {
                app.threads.update_message(
                    tid,
                    &mid,
                    obj(json!({"status": "done", "content": rr["content"], "latency_ms": rr.get("latency_ms"), "phase": "done",
                        "model": format!("{} · {}", s(&rr, "agent_name"), s(&rr, "model")), "synth_by": rr.get("agent_name")})),
                );
                return Ok(());
            }
            let why: String = s(&rr, "error").chars().take(120).collect();
            app.threads.update_message(
                tid,
                &mid,
                obj(json!({"synth_note": format!("облачный итог не удался ({why}) — итог локальный")})),
            );
        }
        let msgs = [
            json!({"role": "system", "content": sys_parts.join("\n\n")}),
            json!({"role": "user", "content": user}),
        ];
        let mut last = Instant::now() - Duration::from_secs(1);
        let mut prog = |c: &str, r: &str| {
            if last.elapsed() > Duration::from_millis(150) {
                app.threads
                    .update_message(tid, &mid, obj(json!({"content": c, "reasoning": r})));
                last = Instant::now();
            }
        };
        let res = crate::llm::query_c(app, planner, &msgs, opts, Some(&mut prog), Some(ev));
        responses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(res.clone());
        finish_message(app, tid, &mid, &res);
        if res.get("error").is_none() {
            app.threads
                .update_message(tid, &mid, obj(json!({"synth_by": s(&pcfg, "name")})));
        }
        Ok(())
    };
    if body().is_err() {
        let snapshot = subs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        app.threads.update_message(
            tid,
            &mid,
            obj(json!({"status": "cancelled", "phase": "done", "subtasks": snapshot})),
        );
    }
    let rs = responses.into_inner().unwrap_or_else(|e| e.into_inner());
    let ok = rs.iter().any(|r| truthy(r.get("content")));
    app.runner.set_legacy(
        task_id,
        if ok { "completed" } else { "failed" },
        Some(json!(rs)),
    );
}

/// `max_answer_chars` раздела sky: сколько ответа облака видит локальная модель.
pub(super) fn answer_chars(app: &App) -> usize {
    skylib::settings(app)
        .get("max_answer_chars")
        .and_then(Value::as_i64)
        .unwrap_or(12000)
        .max(0) as usize
}

/// Узел с галочкой Sky: правила вызова облака в системный промпт. -> есть ли готовые агенты.
pub(super) fn with_prompt(app: &App, msgs: &mut Vec<Value>) -> bool {
    let agents = of(app).ready_agents(app, None);
    if agents.is_empty() {
        return false;
    }
    let sp = skylib::local_system_prompt(&agents);
    match msgs.first_mut() {
        Some(m) if s(m, "role") == "system" => {
            m["content"] = json!(format!("{}\n\n{sp}", s(m, "content")));
        }
        _ => msgs.insert(0, json!({"role": "system", "content": sp})),
    }
    true
}
