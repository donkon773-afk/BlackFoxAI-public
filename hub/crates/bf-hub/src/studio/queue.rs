//! Очередь поручений Студии (studio_queue.TurnQueue): квитанции команд, попытки, внешние эффекты, события с курсором.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use bf_db::{ikey, Read, Tx};
use serde_json::{json, Map, Value};
use sha2::Digest;

use super::store::{i, k2, k3, s, txe, Store};
use super::{SErr, SResult};
use crate::util::now;

pub const ACTIVE: [&str; 3] = ["starting", "running", "stopping"];
pub const BLOCKED: [&str; 4] = ["unknown", "changed", "reauth", "awaiting_plan"];

pub fn open_state(st: &str) -> bool {
    st == "queued" || ACTIVE.contains(&st) || BLOCKED.contains(&st)
}

/// `encode`: JSON с сортировкой ключей, как json.dumps(sort_keys=True, ensure_ascii=False, separators=(",",":")).
pub fn encode(v: &Value) -> String {
    fn sorted(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                let mut out = Map::new();
                for k in keys {
                    out.insert(k.clone(), sorted(&m[k]));
                }
                Value::Object(out)
            }
            Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
            o => o.clone(),
        }
    }
    serde_json::to_string(&sorted(v)).unwrap_or_default()
}

pub fn digest(v: &Value) -> String {
    hex::encode(sha2::Sha256::digest(encode(v).as_bytes()))
}

pub fn actor(ctx: &Value) -> String {
    let a = s(ctx.get("account_actor").unwrap_or(&Value::Null), "account");
    if a.is_empty() {
        s(ctx, "owner")
    } else {
        a
    }
}

pub fn configuration(chat: &Value) -> String {
    let mut m = Map::new();
    for k in [
        "project_id",
        "participants",
        "room",
        "links",
        "run",
        "orch",
        "mode",
        "pinned_files",
        "computer_node",
        "disabled_servers",
        "no_memory",
        "always_allow",
    ] {
        m.insert(k.into(), chat.get(k).cloned().unwrap_or(Value::Null));
    }
    digest(&Value::Object(m))
}

pub fn job_by_id(r: &impl Read, jid: &str) -> bf_db::Result<Option<Value>> {
    match r.get("job_ix", jid)?.and_then(|v| v.as_i64()) {
        Some(seq) => r.get("turn_jobs", &ikey(seq)),
        None => Ok(None),
    }
}

pub fn put_job(w: &mut Tx<'_>, job: &Value) -> bf_db::Result<()> {
    w.put("turn_jobs", &ikey(i(job, "seq")), job)
}

pub fn chat_jobs(r: &impl Read, cid: &str) -> bf_db::Result<Vec<Value>> {
    Ok(r.scan("turn_jobs")?
        .into_iter()
        .map(|(_, v)| v)
        .filter(|v| s(v, "chat") == cid)
        .collect())
}

pub fn paused(r: &impl Read, cid: &str) -> bf_db::Result<bool> {
    Ok(r.get("turn_pauses", cid)?.is_some())
}

pub fn head_cursor(r: &impl Read, cid: &str, owner: Option<&str>) -> bf_db::Result<i64> {
    Ok(r.scan("turn_events")?
        .iter()
        .filter(|(_, v)| s(v, "chat") == cid && owner.is_none_or(|o| s(v, "owner") == o))
        .map(|(_, v)| i(v, "cursor"))
        .max()
        .unwrap_or(0))
}

pub struct TurnQueue {
    pub store: Arc<Store>,
    pub gen: Mutex<u64>,
    pub cond: Condvar,
}

impl TurnQueue {
    pub fn new(store: Arc<Store>) -> SResult<TurnQueue> {
        let q = TurnQueue {
            store,
            gen: Mutex::new(0),
            cond: Condvar::new(),
        };
        // Хаб перезапущен: идущие попытки завершаются, чат ставится на паузу.
        q.store.write(|w| {
            for (_, job) in w.scan("turn_jobs")? {
                if !ACTIVE.contains(&s(&job, "state").as_str()) {
                    continue;
                }
                let jid = s(&job, "id");
                let mut unresolved = false;
                for (k, mut e) in w.scan("turn_effects")? {
                    if s(&e, "job") == jid && matches!(s(&e, "state").as_str(), "dispatching" | "unknown") {
                        unresolved = true;
                        if s(&e, "state") == "dispatching" {
                            e["state"] = json!("unknown");
                            w.put("turn_effects", &k, &e)?;
                        }
                    }
                }
                if unresolved {
                    q.set_state(w, &job, "unknown", "Хаб перезапустился во время внешнего действия. Сверьте результат.")?;
                } else {
                    q.set_state(w, &job, "interrupted", "Хаб перезапустился. Предыдущая попытка завершена, повтор — отдельным поручением.")?;
                }
                w.put("turn_pauses", &s(&job, "chat"), &json!(true))?;
            }
            Ok(())
        })?;
        Ok(q)
    }

    pub fn check_key(key: &Value) -> SResult<String> {
        let ok = key.as_str().filter(|k| {
            (8..=100).contains(&k.len())
                && k.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        });
        ok.map(String::from)
            .ok_or_else(|| SErr::new("Нужен корректный command_id", 400))
    }

    pub fn receipt(row: &Value) -> Value {
        json!({"job_id": row["id"], "chat_id": row["chat"], "command_id": row["command"], "attempt_id": row["attempt"],
            "seq": row["seq"], "state": row["state"], "note": row["note"]})
    }

    pub fn actor_scope(ctx: &Value) -> String {
        digest(&json!([
            "studio-queue-outbox-v1",
            s(ctx, "owner"),
            actor(ctx)
        ]))
    }

    pub fn bump(&self) {
        let mut g = self.gen.lock().unwrap_or_else(|e| e.into_inner());
        *g += 1;
        self.cond.notify_all();
    }

    pub fn event(
        &self,
        w: &mut Tx<'_>,
        job: &Value,
        kind: &str,
        detail: &str,
        by: &str,
    ) -> bf_db::Result<()> {
        let cursor = w.next_id("turn_events")?;
        let by = if by.is_empty() {
            s(job, "actor")
        } else {
            by.to_string()
        };
        w.put(
            "turn_events",
            &ikey(cursor),
            &json!({"cursor": cursor, "owner": job["owner"], "chat": job["chat"], "job": job["id"], "attempt": job["attempt"],
                "type": kind, "actor": by, "detail": crate::util::clip(detail, 400), "at": now()}),
        )?;
        self.bump();
        Ok(())
    }

    pub fn set_state(
        &self,
        w: &mut Tx<'_>,
        job: &Value,
        state: &str,
        note: &str,
    ) -> bf_db::Result<()> {
        let mut row = job_by_id(w, &s(job, "id"))?.unwrap_or_else(|| job.clone());
        row["state"] = json!(state);
        row["note"] = json!(crate::util::clip(note, 400));
        if job.get("attempt").is_some() {
            row["attempt"] = job["attempt"].clone();
        }
        put_job(w, &row)?;
        let att = s(&row, "attempt");
        if !att.is_empty() {
            if let Some(mut a) = w.get("turn_attempts", &att)? {
                a["state"] = json!(state);
                a["finished"] = if ACTIVE.contains(&state) {
                    Value::Null
                } else {
                    json!(now())
                };
                w.put("turn_attempts", &att, &a)?;
            }
        }
        self.event(w, &row, state, note, "")
    }

    pub fn pause(
        &self,
        w: &mut Tx<'_>,
        job: &Value,
        state: &str,
        reason: &str,
    ) -> bf_db::Result<()> {
        w.put("turn_pauses", &s(job, "chat"), &json!(true))?;
        self.set_state(w, job, state, reason)
    }

    pub fn submit(
        &self,
        ctx: &Value,
        cid: &str,
        key: &str,
        data: &Value,
        chat: &Value,
        managed: Option<&Value>,
    ) -> SResult<Value> {
        let checksum = digest(&json!(["send", data]));
        let owner = s(ctx, "owner");
        let who = actor(ctx);
        self.store.write(|w| {
            if w.get("chats", cid)?.filter(|v| s(v, "owner") == owner).is_none() {
                return Err(txe("Чат не найден", 404));
            }
            let jobs = chat_jobs(w, cid)?;
            if let Some(old) = jobs.iter().find(|j| s(j, "owner") == owner && s(j, "command") == key) {
                if s(old, "digest") != checksum || s(old, "actor") != who {
                    return Err(txe("Ключ уже принят с другим содержимым или автором", 409));
                }
                return Ok(Self::receipt(old));
            }
            if w.get("turn_receipts", &k3(&owner, cid, key))?.is_some() {
                return Err(txe("Ключ использован другой командой", 409));
            }
            if jobs.iter().filter(|j| open_state(&s(j, "state"))).count() >= 11 {
                return Err(txe("В очереди уже десять ожидающих поручений", 429));
            }
            let mine = w
                .scan("turn_jobs")?
                .iter()
                .filter(|(_, j)| s(j, "owner") == owner && open_state(&s(j, "state")))
                .count();
            if mine >= 64 {
                return Err(txe("Слишком много незавершённых поручений", 429));
            }
            let jid = crate::util::uuid_hex();
            let seq = w.next_id("turn_jobs")?;
            let mut input = data.clone();
            if let Some(m) = managed.filter(|m| crate::util::truthy(Some(m))) {
                input["_managed_snapshot"] = m.clone();
            }
            let summary: String = s(data, "text").chars().take(150).collect();
            let row = json!({"seq": seq, "id": jid, "chat": cid, "owner": owner, "actor": who, "command": key, "digest": checksum,
                "input": encode(&input), "config": configuration(chat), "state": "queued", "attempt": "", "note": "",
                "created": now(), "summary": summary});
            put_job(w, &row)?;
            w.put("job_ix", &jid, &json!(seq))?;
            self.event(w, &row, "queued", "", "")?;
            Ok(Self::receipt(&row))
        })
    }

    pub fn waiting(&self, cid: &str) -> SResult<Option<Value>> {
        self.store.read(|r| {
            if paused(r, cid)? {
                return Ok(None);
            }
            Ok(chat_jobs(r, cid)?
                .into_iter()
                .find(|j| s(j, "state") == "queued"))
        })
    }

    pub fn claim(&self, jid: &str) -> SResult<Option<String>> {
        let attempt = crate::util::uuid_hex();
        self.store.write(|w| {
            let Some(row) = job_by_id(w, jid)?.filter(|j| s(j, "state") == "queued") else {
                return Ok(None);
            };
            if paused(w, &s(&row, "chat"))? {
                return Ok(None);
            }
            w.put(
                "turn_attempts",
                &attempt,
                &json!({"id": attempt, "job": jid, "state": "starting", "started": now(), "finished": null}),
            )?;
            let mut row = row;
            row["attempt"] = json!(attempt);
            self.set_state(w, &row, "starting", "")?;
            Ok(Some(attempt.clone()))
        })
    }

    pub fn target(r: &impl Read, owner: &str, cid: &str, jid: &str) -> bf_db::Result<Value> {
        job_by_id(r, jid)?
            .filter(|j| s(j, "owner") == owner && s(j, "chat") == cid)
            .ok_or_else(|| txe("Поручение не найдено", 404))
    }

    fn unresolved(r: &impl Read, jid: &str, attempt: Option<&str>) -> bf_db::Result<bool> {
        Ok(r.scan("turn_effects")?.iter().any(|(_, e)| {
            s(e, "job") == jid
                && attempt.is_none_or(|a| s(e, "attempt") == a)
                && matches!(s(e, "state").as_str(), "dispatching" | "unknown")
        }))
    }

    pub fn state(
        &self,
        jid: &str,
        attempt: &str,
        state: &str,
        note: &str,
        pause: bool,
    ) -> SResult<()> {
        self.store.write(|w| {
            let Some(row) = job_by_id(w, jid)?.filter(|j| s(j, "attempt") == attempt) else {
                return Ok(());
            };
            let cur = s(&row, "state");
            if !ACTIVE.contains(&cur.as_str()) && !(cur == "queued" && attempt.is_empty()) {
                return Ok(());
            }
            let (mut state, mut note, mut pause) = (state.to_string(), note.to_string(), pause);
            if !ACTIVE.contains(&state.as_str()) {
                if Self::unresolved(w, jid, Some(attempt))? {
                    state = "unknown".into();
                    note =
                        "Исход внешнего действия требует сверки. Автоматический повтор остановлен."
                            .into();
                    pause = true;
                }
                let missed = w.scan("turn_notes")?.iter().any(|(_, n)| {
                    s(n, "job") == jid && s(n, "attempt") == attempt && i(n, "delivered") == 0
                });
                if missed {
                    self.event(
                        w,
                        &row,
                        "clarification_undelivered",
                        "Уточнение не доставлено. Его можно отправить новым сообщением.",
                        "",
                    )?;
                }
            }
            if pause {
                self.pause(w, &row, &state, &note)
            } else {
                self.set_state(w, &row, &state, &note)
            }
        })
    }

    /// Ход очереди завершён. plan_text — последний ответ хода в режиме «Только чтение» с одной моделью: план ждёт решения.
    pub fn finish(
        &self,
        owner: &str,
        cid: &str,
        jid: &str,
        attempt: &str,
        state: &str,
        plan: Option<(String, String)>,
    ) -> SResult<()> {
        if let (Some((item, text)), "completed") = (plan, state) {
            let done = self.store.write(|w| {
                let row = Self::target(w, owner, cid, jid)?;
                if s(&row, "attempt") != attempt || s(&row, "state") != "running" {
                    return Ok(true);
                }
                if Self::unresolved(w, jid, None)? {
                    return Ok(false);
                }
                w.put("turn_plans", jid, &json!({"job": jid, "attempt": attempt, "item": item, "version": digest(&json!(text)), "decision": "pending"}))?;
                self.pause(w, &row, "awaiting_plan", "План готов. Просмотрите его и примите решение.")?;
                Ok(true)
            })?;
            if done {
                return Ok(());
            }
        }
        self.state(jid, attempt, state, "", false)
    }

    pub fn begin_effect(
        &self,
        t: &super::turn::Turn,
        kind: &str,
        seat: &str,
        target: &str,
        allowance: Option<(i64, i64)>,
    ) -> SResult<String> {
        if !t.guard_ok() {
            return Err(SErr::new(
                "Отправка остановлена: права сессии изменились.",
                403,
            ));
        }
        let ident = crate::util::uuid_hex();
        let day = chrono::Local::now().format("%Y-%m-%d").to_string();
        let stopped = t.stopped();
        self.store.write(|w| {
            let row = Self::target(w, &t.owner, &t.cid, &t.job_id())?;
            if s(&row, "attempt") != t.id() || s(&row, "state") != "running" || stopped {
                return Err(txe("Попытка остановлена", 409));
            }
            if let Some((limit, used)) = allowance {
                let pending = w
                    .scan("turn_effects")?
                    .iter()
                    .filter(|(_, e)| {
                        s(e, "actor") == s(&row, "actor")
                            && s(e, "day") == day
                            && s(e, "kind") == "model"
                            && s(e, "target").starts_with("sky:")
                            && matches!(s(e, "state").as_str(), "dispatching" | "unknown")
                    })
                    .count() as i64;
                if limit > 0 && used + pending >= limit {
                    return Err(txe("Исчерпан дневной лимит обращений к облаку", 429));
                }
            }
            w.put(
                "turn_effects",
                &ident,
                &json!({"id": ident, "job": t.job_id(), "attempt": t.id(), "kind": kind, "seat": seat, "target": target,
                    "actor": row["actor"], "day": day, "state": "dispatching"}),
            )?;
            self.event(w, &row, "dispatching", target, "")?;
            Ok(ident.clone())
        })
    }

    pub fn end_effect(
        &self,
        t: &super::turn::Turn,
        effect: &str,
        known: bool,
        not_sent: bool,
    ) -> SResult<()> {
        let cancel = self.store.write(|w| {
            let row = Self::target(w, &t.owner, &t.cid, &t.job_id())?;
            if s(&row, "attempt") != t.id() || !ACTIVE.contains(&s(&row, "state").as_str()) {
                return Err(txe("Попытка завершена", 409));
            }
            let state = if not_sent {
                "not_sent"
            } else if known {
                "confirmed"
            } else {
                "unknown"
            };
            let Some(mut e) = w.get("turn_effects", effect)?.filter(|e| {
                s(e, "job") == t.job_id()
                    && s(e, "attempt") == t.id()
                    && s(e, "state") == "dispatching"
            }) else {
                return Ok(false);
            };
            e["state"] = json!(state);
            w.put("turn_effects", effect, &e)?;
            self.event(w, &row, &format!("effect_{state}"), "", "")?;
            Ok(!known && !not_sent)
        })?;
        if cancel {
            t.cancel();
        }
        Ok(())
    }

    pub fn prompt_notes(&self, jid: &str, attempt: &str) -> SResult<Vec<Value>> {
        let mut rows: Vec<Value> = self
            .store
            .read(|r| r.scan("turn_notes"))?
            .into_iter()
            .map(|(_, v)| v)
            .filter(|n| s(n, "job") == jid && s(n, "attempt") == attempt)
            .collect();
        rows.sort_by_key(|n| i(n, "rowid"));
        Ok(rows
            .into_iter()
            .map(|n| json!({"command": n["command"], "text": n["text"]}))
            .collect())
    }

    pub fn confirm_notes(&self, t: &super::turn::Turn, notes: &[Value]) -> SResult<()> {
        self.store.write(|w| {
            let row = Self::target(w, &t.owner, &t.cid, &t.job_id())?;
            if s(&row, "attempt") != t.id() || !ACTIVE.contains(&s(&row, "state").as_str()) {
                return Ok(());
            }
            let mut changed = false;
            for n in notes {
                let key = k2(&t.job_id(), &s(n, "command"));
                if let Some(mut v) = w.get("turn_notes", &key)? {
                    if s(&v, "attempt") == t.id() && i(&v, "delivered") == 0 {
                        v["delivered"] = json!(1);
                        w.put("turn_notes", &key, &v)?;
                        changed = true;
                    }
                }
            }
            if changed {
                self.event(w, &row, "clarification_delivered", "", "")?;
            }
            Ok(())
        })
    }

    pub fn snapshot(&self, owner: &str, cid: &str, after: &Value) -> SResult<Value> {
        let after = match after {
            Value::Null => 0,
            Value::Bool(b) => *b as i64,
            Value::Number(n) => n
                .as_i64()
                .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
                .ok_or_else(|| SErr::new("Некорректный курсор", 400))?,
            Value::String(x) => x
                .trim()
                .parse::<i64>()
                .map_err(|_| SErr::new("Некорректный курсор", 400))?,
            _ => return Err(SErr::new("Некорректный курсор", 400)),
        }
        .max(0);
        self.store.read(|r| {
            let head = head_cursor(r, cid, Some(owner))?;
            let reset = after > head;
            let after = if reset { 0 } else { after };
            let mut jobs: Vec<Value> = chat_jobs(r, cid)?
                .into_iter()
                .filter(|j| s(j, "owner") == owner)
                .collect();
            jobs.sort_by_key(|j| i(j, "seq"));
            let start = jobs.len().saturating_sub(30);
            let jobs = &jobs[start..];
            let mut out_jobs = vec![];
            for j in jobs {
                let plan = r
                    .get("turn_plans", &s(j, "id"))?
                    .filter(|p| s(p, "decision") == "pending");
                let mut rec = Self::receipt(j);
                rec["text"] = j["summary"].clone();
                rec["plan"] = plan.unwrap_or(Value::Null);
                out_jobs.push(rec);
            }
            let events: Vec<Value> = r
                .scan("turn_events")?
                .into_iter()
                .map(|(_, e)| e)
                .filter(|e| s(e, "owner") == owner && s(e, "chat") == cid && i(e, "cursor") > after)
                .take(128)
                .map(|e| json!({"cursor": e["cursor"], "job": e["job"], "attempt": e["attempt"], "type": e["type"], "detail": e["detail"], "at": e["at"]}))
                .collect();
            let cursor = events.last().map(|e| i(e, "cursor")).unwrap_or(after);
            Ok(json!({"jobs": out_jobs, "paused": paused(r, cid)?, "events": events, "cursor": cursor, "head": head, "reset": reset}))
        })
    }

    pub fn notifications(&self, owner: &str) -> SResult<Vec<Value>> {
        self.store.read(|r| {
            let mut out = vec![];
            for (_, j) in r.scan_rev("turn_jobs", usize::MAX)? {
                if s(&j, "owner") != owner {
                    continue;
                }
                let st = s(&j, "state");
                let hit = matches!(st.as_str(), "unknown" | "changed" | "reauth" | "interrupted" | "awaiting_plan")
                    || (st == "running"
                        && r.scan_prefix("items", &format!("{}{}", s(&j, "chat"), super::store::SEP))?
                            .iter()
                            .any(|(_, it)| {
                                s(it, "turn") == s(&j, "attempt")
                                    && s(it, "kind") == "approval"
                                    && s(&it["body"], "status") == "pending"
                            }));
                if hit {
                    out.push(json!({"chat": j["chat"], "job_id": j["id"], "state": st, "note": j["note"]}));
                    if out.len() >= 50 {
                        break;
                    }
                }
            }
            Ok(out)
        })
    }

    pub fn changes(&self, owner: &str, cid: &str, after: &Value, seconds: f64) -> SResult<Value> {
        let gen = *self.gen.lock().unwrap_or_else(|e| e.into_inner());
        let result = self.snapshot(owner, cid, after)?;
        let empty = result["events"].as_array().is_none_or(|a| a.is_empty());
        if seconds > 0.0 && empty {
            let g = self.gen.lock().unwrap_or_else(|e| e.into_inner());
            let _ = self
                .cond
                .wait_timeout_while(g, Duration::from_secs_f64(seconds), |g| *g == gen);
            return self.snapshot(owner, cid, after);
        }
        Ok(result)
    }

    /// Идемпотентная команда очереди: повтор с тем же ключом возвращает прежний ответ. -> (ответ, впервые ли).
    pub fn command(
        &self,
        ctx: &Value,
        cid: &str,
        body: &Value,
        apply: impl FnOnce(&mut Tx<'_>) -> bf_db::Result<Value>,
    ) -> SResult<(Value, bool)> {
        let key = Self::check_key(body.get("command_id").unwrap_or(&Value::Null))?;
        let mut clean = body.as_object().cloned().unwrap_or_default();
        clean.remove("action");
        let checksum = digest(&json!([actor(ctx), Value::Object(clean)]));
        let owner = s(ctx, "owner");
        self.store.write(|w| {
            if w.get("chats", cid)?.filter(|v| s(v, "owner") == owner).is_none() {
                return Err(txe("Чат не найден", 404));
            }
            let rk = k3(&owner, cid, &key);
            if let Some(row) = w.get("turn_receipts", &rk)? {
                if s(&row, "digest") != checksum {
                    return Err(txe("Этот ключ использован для другой команды", 409));
                }
                return Ok((serde_json::from_str(&s(&row, "result")).unwrap_or(json!({})), false));
            }
            if chat_jobs(w, cid)?
                .iter()
                .any(|j| s(j, "owner") == owner && s(j, "command") == key)
            {
                return Err(txe("Ключ уже использован для отправки", 409));
            }
            let reply = apply(w)?;
            w.put(
                "turn_receipts",
                &rk,
                &json!({"owner": owner, "chat": cid, "command": key, "digest": checksum, "result": encode(&reply)}),
            )?;
            Ok((reply, true))
        })
    }

    pub fn note_add(
        &self,
        w: &mut Tx<'_>,
        job: &Value,
        command: &str,
        text: &str,
    ) -> bf_db::Result<()> {
        let rowid = w.next_id("turn_notes")?;
        let jid = s(job, "id");
        w.put(
            "turn_notes",
            &k2(&jid, command),
            &json!({"job": jid, "attempt": job["attempt"], "command": command, "text": text, "delivered": 0, "rowid": rowid}),
        )
    }
}
