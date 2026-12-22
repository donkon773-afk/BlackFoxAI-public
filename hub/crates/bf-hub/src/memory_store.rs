//! Личная и общая память хаба (hub_memory.py `MemoryStore`) на bf-db: версии записей, исходники, сжатие BFMEM/1,
//! уровни HOT/WARM/COLD, эпохи пространств, надгробия удалённых записей.
//!
//! Таблицы повторяют SQLite-схему Python построчно (те же колонки и их порядок; JSON-колонки — строки), поэтому
//! перенос старой базы `memory.sqlite3` — копирование строк. Ключи: `memories` — id; `memory_sources`,
//! `memory_summaries`, `memory_jobs` — `id \x01 ikey(rev)`; `memory_scopes` — пространство; `memory_tombstones` — id.
//! Внешние ключи с каскадным удалением (исходники → сводки и задания) повторены явно в [`remove_row`].

use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use bf_db::{ikey, Db, DbError, Read, Tx};
use serde_json::{json, Map, Value};

use crate::control::ControlError;
use crate::memory_compact as mc;
use crate::util::{now, uuid_hex};

pub const T_MEM: &str = "memories";
pub const T_SRC: &str = "memory_sources";
pub const T_SUM: &str = "memory_summaries";
pub const T_JOB: &str = "memory_jobs";
pub const T_SCOPE: &str = "memory_scopes";
pub const T_TOMB: &str = "memory_tombstones";

pub fn defaults() -> Value {
    json!({"enabled": true, "capture_short": true, "short_hours": 24, "short_limit": 100, "long_limit": 500,
        "context_chars": 4000, "share_with_cloud": false, "auto_compact": true, "compression_mode": "read",
        "memory_tokens": 768, "strict_tokens": false, "long_quota": 10000, "promote_hits": 3, "cold_days": 60})
}

#[derive(Debug)]
pub enum MemError {
    /// ValueError Python -> 400
    Value(String),
    /// MemoryConflict -> 409
    Conflict(String),
    /// MemoryBudgetError
    Budget(String),
    /// ошибка BFCTL из проверки (guard) внутри транзакции
    Control(ControlError),
    /// сбой хранилища
    Storage(String),
}

impl MemError {
    pub fn text(&self) -> String {
        match self {
            MemError::Value(s)
            | MemError::Conflict(s)
            | MemError::Budget(s)
            | MemError::Storage(s) => s.clone(),
            MemError::Control(c) => c.message.clone(),
        }
    }
}

impl From<DbError> for MemError {
    fn from(e: DbError) -> Self {
        MemError::Storage(e.to_string())
    }
}

fn val(s: &str) -> MemError {
    MemError::Value(s.into())
}

/// Транзакция записи с ошибкой раздела: `Err` — откат, ошибка возвращается как есть.
pub fn txw<R, E: From<DbError>>(
    db: &Db,
    f: impl FnOnce(&mut Tx<'_>) -> Result<R, E>,
) -> Result<R, E> {
    let mut held: Option<E> = None;
    let r = db.write(|w| match f(w) {
        Ok(r) => Ok(r),
        Err(e) => {
            held = Some(e);
            Err(DbError::msg("rollback"))
        }
    });
    match r {
        Ok(r) => Ok(r),
        Err(e) => Err(held.take().unwrap_or_else(|| E::from(e))),
    }
}

pub fn rk(id: &str, rev: i64) -> String {
    format!("{id}\u{1}{}", ikey(rev))
}

pub fn gs<'a>(r: &'a Value, k: &str) -> &'a str {
    r.get(k).and_then(Value::as_str).unwrap_or("")
}

pub fn gi(r: &Value, k: &str) -> i64 {
    match r.get(k) {
        Some(Value::Number(n)) => n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64),
        Some(Value::Bool(b)) => *b as i64,
        _ => 0,
    }
}

pub fn gf(r: &Value, k: &str) -> Option<f64> {
    r.get(k).and_then(Value::as_f64)
}

fn live(r: &Value, t: f64) -> bool {
    gf(r, "expires").is_none_or(|e| e > t)
}

/// Проверка внутри транзакции записи (BFCTL `memory_guard`): ошибка отменяет запись.
pub type Guard<'g> = &'g dyn Fn(&Tx<'_>) -> Result<(), ControlError>;

pub type Listener = Box<dyn Fn(&[String]) + Send + Sync>;

pub struct MemoryStore {
    pub db: Arc<Db>,
    settings: Box<dyn Fn() -> Value + Send + Sync>,
    redact: fn(&str) -> String,
    /// слушатели удаления записей (BFCTL `on_records_removed`) — зовутся после фиксации транзакции
    pub listeners: Mutex<Vec<Listener>>,
    wake: Mutex<Option<mpsc::Sender<()>>>,
    lock: Mutex<()>,
}

#[derive(Default)]
pub struct PreviewOpts<'a> {
    pub cloud: bool,
    pub tier: &'a str,
    pub project: Option<&'a str>,
    pub counter: Option<mc::Counter<'a>>,
    pub token_budget: Option<i64>,
    pub namespaces: Option<&'a [(String, String)]>,
}

impl MemoryStore {
    pub fn new(
        db: Arc<Db>,
        settings: Box<dyn Fn() -> Value + Send + Sync>,
        redact: fn(&str) -> String,
    ) -> Result<Self, MemError> {
        let s = MemoryStore {
            db,
            settings,
            redact,
            listeners: Mutex::new(vec![]),
            wake: Mutex::new(None),
            lock: Mutex::new(()),
        };
        // строки без исходника (перенос из старой схемы) получают исходник и задание сжатия
        txw(&s.db, |w| -> Result<(), MemError> {
            for (_, row) in w.scan(T_MEM)? {
                let (id, rev) = (gs(&row, "id").to_string(), gi(&row, "rev"));
                if w.get(T_SRC, &rk(&id, rev))?.is_none() {
                    source(w, &row)?;
                }
            }
            Ok(())
        })?;
        Ok(s)
    }

    pub fn cfg(&self) -> Value {
        let mut d = defaults();
        if let (Some(o), Value::Object(s)) = (d.as_object_mut(), (self.settings)()) {
            for (k, v) in s {
                o.insert(k, v);
            }
        }
        d
    }

    fn ci(&self, cfg: &Value, k: &str) -> i64 {
        gi(cfg, k)
    }

    fn rd(&self, s: &str) -> String {
        (self.redact)(s)
    }

    pub fn scopes(owner: &str) -> Vec<String> {
        let mut v = vec!["hub".to_string()];
        if !owner.is_empty() {
            v.push(format!("user:{owner}"));
        }
        v
    }

    fn write_scopes(owner: &str, allow_shared: bool) -> Vec<String> {
        let mut v = vec![];
        if !owner.is_empty() {
            v.push(format!("user:{owner}"));
        }
        if allow_shared {
            v.push("hub".into());
        }
        v
    }

    fn wake(&self) {
        if let Some(tx) = self.wake.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(());
        }
    }

    fn notify(&self, ids: Vec<String>) {
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<String> = ids.into_iter().filter(|i| seen.insert(i.clone())).collect();
        if ids.is_empty() {
            return;
        }
        let ls = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
        for l in ls.iter() {
            l(&ids);
        }
    }

    /// Запись с удалениями: слушатели узнают об удалённых записях после фиксации.
    fn tx_rm<R>(
        &self,
        f: impl FnOnce(&mut Tx<'_>, &mut Vec<String>) -> Result<R, MemError>,
    ) -> Result<R, MemError> {
        let mut removed = vec![];
        let r = {
            let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            txw(&self.db, |w| f(w, &mut removed))
        };
        if r.is_ok() {
            self.notify(removed);
        }
        r
    }

    fn limits(
        &self,
        w: &mut Tx<'_>,
        scope: &str,
        removed: &mut Vec<String>,
    ) -> Result<(), MemError> {
        let cfg = self.cfg();
        let t = now();
        let rows: Vec<Value> = w
            .scan(T_MEM)?
            .into_iter()
            .map(|(_, v)| v)
            .filter(|r| gs(r, "scope") == scope)
            .collect();
        let mut short: Vec<&Value> = rows.iter().filter(|r| gs(r, "tier") == "short").collect();
        short.sort_by(|a, b| {
            gf(b, "updated")
                .unwrap_or(0.0)
                .total_cmp(&gf(a, "updated").unwrap_or(0.0))
                .then(gi(b, "_rowid").cmp(&gi(a, "_rowid")))
        });
        let cut = self.ci(&cfg, "short_limit").max(0) as usize;
        for r in short.iter().skip(cut) {
            remove_row(w, r, removed)?;
        }
        let mut long: Vec<Value> = w
            .scan(T_MEM)?
            .into_iter()
            .map(|(_, v)| v)
            .filter(|r| gs(r, "scope") == scope && gs(r, "tier") == "long")
            .collect();
        let hot = |r: &Value| gf(r, "last_hit").or(gf(r, "updated")).unwrap_or(0.0);
        long.sort_by(|a, b| {
            gi(b, "pinned")
                .cmp(&gi(a, "pinned"))
                .then(hot(b).total_cmp(&hot(a)))
                .then(gs(a, "id").cmp(gs(b, "id")))
        });
        let ll = self.ci(&cfg, "long_limit").max(0) as usize;
        let cold = self.ci(&cfg, "cold_days");
        for (i, r) in long.iter().enumerate() {
            let mut archived = i >= ll;
            if cold != 0 && gi(r, "pinned") == 0 && hot(r) < t - cold as f64 * 86400.0 {
                archived = true;
            }
            if gi(r, "archived") != archived as i64 {
                let mut n = r.clone();
                n["archived"] = json!(archived as i64);
                w.put(T_MEM, gs(r, "id"), &n)?;
            }
        }
        Ok(())
    }

    fn expire(&self, w: &mut Tx<'_>, removed: &mut Vec<String>) -> Result<(), MemError> {
        let t = now();
        for (_, r) in w.scan(T_MEM)? {
            if gf(&r, "expires").is_some_and(|e| e <= t) {
                remove_row(w, &r, removed)?;
            }
        }
        Ok(())
    }

    fn touch(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let t = now();
        let _ = txw(&self.db, |w| -> Result<(), MemError> {
            for id in ids {
                if let Some(mut r) = w.get(T_MEM, id)? {
                    r["hits"] = json!(gi(&r, "hits") + 1);
                    r["last_hit"] = json!(t);
                    w.put(T_MEM, id, &r)?;
                }
            }
            Ok(())
        });
    }

    /// F3: короткая -> долгая после promote_hits обращений; пересчёт горячего набора и архива.
    pub fn tiering(&self) -> Result<Value, MemError> {
        let cfg = self.cfg();
        self.tx_rm(|w, removed| {
            let mut scopes: Vec<String> = vec![];
            for (_, r) in w.scan(T_MEM)? {
                if gs(&r, "tier") == "long" && !scopes.contains(&gs(&r, "scope").to_string()) {
                    scopes.push(gs(&r, "scope").into());
                }
            }
            let mut promoted = 0;
            let ph = gi(&cfg, "promote_hits");
            if ph != 0 {
                let t = now();
                let cands: Vec<Value> = w
                    .scan(T_MEM)?
                    .into_iter()
                    .map(|(_, v)| v)
                    .filter(|r| gs(r, "tier") == "short" && gi(r, "hits") >= ph && live(r, t))
                    .collect();
                for row in cands {
                    let scope = gs(&row, "scope").to_string();
                    if long_count(w, &scope)? >= gi(&cfg, "long_quota") {
                        continue;
                    }
                    promote_in(w, &row)?;
                    bump(w, &scope)?;
                    if !scopes.contains(&scope) {
                        scopes.push(scope);
                    }
                    promoted += 1;
                }
            }
            for s in &scopes {
                self.limits(w, s, removed)?;
            }
            Ok(json!({"promoted": promoted, "scopes": scopes.len()}))
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn put(
        &self,
        owner: &str,
        text: &Value,
        tier: &str,
        shared: bool,
        source_: &str,
        project: &Value,
        kind: &Value,
        pinned: &Value,
        fact_key: &Value,
        guard: Option<Guard<'_>>,
        evidence: Option<&str>,
    ) -> Result<Value, MemError> {
        if tier != "short" && tier != "long" {
            return Err(val("tier: short или long"));
        }
        let text = match text.as_str() {
            Some(t) if !t.trim().is_empty() && t.chars().count() <= 12000 => t,
            _ => return Err(val("Запись: от 1 до 12000 символов")),
        };
        if !shared && owner.is_empty() {
            return Err(val("Для личной памяти нужен вход"));
        }
        let project = match project.as_str() {
            Some(p) if !p.is_empty() && p.chars().count() <= 120 => p,
            _ => return Err(val("Неверный проект")),
        };
        let kind = match kind.as_str() {
            Some(k)
                if [
                    "note",
                    "fact",
                    "decision",
                    "preference",
                    "constraint",
                    "hypothesis",
                    "question",
                ]
                .contains(&k) =>
            {
                k
            }
            _ => return Err(val("Неверный вид записи")),
        };
        let Some(pinned) = pinned.as_bool() else {
            return Err(val("pinned: нужен boolean"));
        };
        let fact_key = match fact_key.as_str() {
            Some(f) if f.chars().count() <= 120 => f,
            _ => return Err(val("Неверный ключ факта")),
        };
        let clean = self.rd(text).trim().to_string();
        if clean.is_empty() || clean.chars().count() > 24000 {
            return Err(val(
                "Пустая или слишком большая запись после удаления секретов",
            ));
        }
        let (project, mut fact_key) = (self.rd(project), self.rd(fact_key));
        let t = now();
        let cfg = self.cfg();
        let scope = if shared {
            "hub".to_string()
        } else {
            format!("user:{owner}")
        };
        let source_: String = self.rd(source_).chars().take(100).collect();
        if fact_key.is_empty() {
            static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
            let re =
                RE.get_or_init(|| regex::Regex::new(r"^([\w.-]{2,100})\s*=\s*\S+").expect("re"));
            fact_key = re
                .captures(&clean)
                .map(|c| c[1].to_lowercase())
                .unwrap_or_default();
        }
        let fp = mc::digest(&format!("{project}\0{source_}\0{clean}"));
        let expiry = if tier == "short" {
            json!(t + gi(&cfg, "short_hours") as f64 * 3600.0)
        } else {
            Value::Null
        };
        if let Some(e) = evidence {
            if e != "user_stated" && e != "assistant_claim" {
                return Err(val("Неверное происхождение записи"));
            }
        }
        let r = self.tx_rm(|w, removed| {
            if let Some(g) = guard {
                g(w).map_err(MemError::Control)?;
            }
            self.expire(w, removed)?;
            for (_, r) in w.scan(T_MEM)? {
                if gs(&r, "scope") == scope && gs(&r, "tier") == tier && gs(&r, "project") == project && gs(&r, "text") == clean && gs(&r, "source") == source_ {
                    return Ok((r, false));
                }
            }
            if tier == "long" && long_count(w, &scope)? >= gi(&cfg, "long_quota") {
                return Err(val("Квота долговременной памяти исчерпана; существующие записи сохранены"));
            }
            let mid = uuid_hex();
            let ev = evidence.map(String::from).unwrap_or_else(|| {
                if ["chat", "console:", "code:", "work:", "studio:"].iter().any(|p| source_.starts_with(p)) {
                    "assistant_claim".into()
                } else {
                    "user_stated".into()
                }
            });
            let rowid = w.next_id(T_MEM)?;
            let row = json!({"id": mid, "scope": scope, "tier": tier, "text": clean, "source": source_, "created": t,
                "updated": t, "expires": expiry, "fingerprint": fp, "rev": 1, "project": project, "archived": 0,
                "kind": kind, "evidence": ev, "pinned": pinned as i64, "status": "active", "fact_key": fact_key,
                "hits": 0, "last_hit": null, "_rowid": rowid});
            w.put(T_MEM, &mid, &row)?;
            self.limits(w, &scope, removed)?;
            let row = w.get(T_MEM, &mid)?.unwrap_or(row);
            source(w, &row)?;
            conflicts(w, &scope, &project, &fact_key)?;
            bump(w, &scope)?;
            Ok((w.get(T_MEM, &mid)?.unwrap_or(row), true))
        })?;
        if r.1 {
            self.wake();
        }
        Ok(self.public(&r.0))
    }

    pub fn public(&self, row: &Value) -> Value {
        let mut out = Map::new();
        if let Some(o) = row.as_object() {
            for (k, v) in o {
                match k.as_str() {
                    "fingerprint" | "scope" | "_rowid" => {}
                    "archived" | "pinned" => {
                        out.insert(k.clone(), json!(gi(row, k) != 0));
                    }
                    "text" | "source" | "project" | "fact_key" => {
                        out.insert(k.clone(), json!(self.rd(v.as_str().unwrap_or(""))));
                    }
                    _ => {
                        out.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        out.insert("shared".into(), json!(gs(row, "scope") == "hub"));
        Value::Object(out)
    }

    /// Строки (сырые) владельца по порядку `pinned DESC, updated DESC, id` с отбором по пространствам профиля.
    fn rows(
        &self,
        owner: &str,
        query: &str,
        tier: &str,
        project: Option<&str>,
        namespaces: Option<&[(String, String)]>,
    ) -> Result<Vec<Value>, MemError> {
        let mut scopes = Self::scopes(owner);
        let mut pairs: Vec<(String, String)> = vec![];
        if let Some(ns) = namespaces {
            pairs = ns
                .iter()
                .filter(|(s, _)| scopes.contains(s))
                .cloned()
                .collect();
            if pairs.is_empty() {
                return Ok(vec![]);
            }
            scopes = pairs.iter().map(|(s, _)| s.clone()).collect();
        }
        let t = now();
        let mut rows: Vec<Value> = self
            .db
            .read(|r| r.scan(T_MEM))?
            .into_iter()
            .map(|(_, v)| v)
            .filter(|r| {
                scopes.iter().any(|s| s == gs(r, "scope"))
                    && live(r, t)
                    && (tier.is_empty() || gs(r, "tier") == tier)
                    && project.is_none_or(|p| gs(r, "project") == p)
            })
            .collect();
        rows.sort_by(|a, b| {
            gi(b, "pinned")
                .cmp(&gi(a, "pinned"))
                .then(
                    gf(b, "updated")
                        .unwrap_or(0.0)
                        .total_cmp(&gf(a, "updated").unwrap_or(0.0)),
                )
                .then(gs(a, "id").cmp(gs(b, "id")))
        });
        if namespaces.is_some() {
            rows.retain(|r| {
                pairs
                    .iter()
                    .any(|(s, p)| gs(r, "scope") == s && (p == "*" || gs(r, "project") == p))
            });
        }
        if !mc::words(query).is_empty() {
            let mut scored: Vec<(i64, Value)> = rows
                .into_iter()
                .map(|r| (mc::relevance(query, gs(&r, "text")), r))
                .filter(|(s, r)| *s != 0 || gi(r, "pinned") != 0)
                .collect();
            // sorted(key=(pinned, relevance, updated), reverse=True) — устойчиво
            scored.sort_by(|(sa, a), (sb, b)| {
                gi(b, "pinned").cmp(&gi(a, "pinned")).then(sb.cmp(sa)).then(
                    gf(b, "updated")
                        .unwrap_or(0.0)
                        .total_cmp(&gf(a, "updated").unwrap_or(0.0)),
                )
            });
            rows = scored.into_iter().map(|(_, r)| r).collect();
        }
        Ok(rows)
    }

    pub fn list(
        &self,
        owner: &str,
        query: &str,
        tier: &str,
        limit: i64,
        project: Option<&Value>,
        namespaces: Option<&[(String, String)]>,
    ) -> Result<Vec<Value>, MemError> {
        let project = match project {
            None | Some(Value::Null) => None,
            Some(Value::String(p)) if !p.is_empty() && p.chars().count() <= 120 => Some(p.as_str()),
            _ => return Err(val("Неверный проект")),
        };
        let rows = self.rows(owner, query, tier, project, namespaces)?;
        let n = limit.clamp(1, 500) as usize;
        Ok(rows.iter().take(n).map(|r| self.public(r)).collect())
    }

    pub fn delete(
        &self,
        owner: &str,
        mid: &str,
        allow_shared: bool,
        expected_rev: Option<&Value>,
    ) -> Result<bool, MemError> {
        let scopes = Self::write_scopes(owner, allow_shared);
        if scopes.is_empty() {
            return Ok(false);
        }
        self.tx_rm(|w, removed| {
            let Some(row) = w
                .get(T_MEM, mid)?
                .filter(|r| scopes.iter().any(|s| s == gs(r, "scope")))
            else {
                return Ok(false);
            };
            if let Some(e) = expected_rev.filter(|v| !v.is_null()) {
                if e.as_i64() != Some(gi(&row, "rev")) || !e.is_i64() {
                    return Err(MemError::Conflict("Запись уже изменена".into()));
                }
            }
            remove_row(w, &row, removed)?;
            Ok(true)
        })
    }

    pub fn expand(
        &self,
        owner: &str,
        mid: &str,
        rev: Option<&Value>,
        cloud: bool,
    ) -> Result<Value, MemError> {
        let rev = match rev {
            None | Some(Value::Null) => None,
            Some(v) if v.is_i64() && v.as_i64().unwrap_or(0) >= 1 => v.as_i64(),
            _ => return Err(val("Неверная ревизия")),
        };
        if cloud && !crate::util::truthy(self.cfg().get("share_with_cloud")) {
            return Err(val("Запись недоступна"));
        }
        let scopes = Self::scopes(owner);
        let t = now();
        let (row, src) = self.db.read(|r| {
            let row = r
                .get(T_MEM, mid)?
                .filter(|x| scopes.iter().any(|s| s == gs(x, "scope")) && live(x, t));
            let src = match &row {
                Some(x) => r.get(T_SRC, &rk(mid, rev.unwrap_or(gi(x, "rev"))))?,
                None => None,
            };
            Ok((row, src))
        })?;
        let Some(row) = row else {
            return Err(val("Запись недоступна"));
        };
        let rev = rev.unwrap_or(gi(&row, "rev"));
        let Some(src) = src.filter(|s| live(s, t)) else {
            return Err(val("Запись недоступна"));
        };
        let mut meta: Value = serde_json::from_str(gs(&src, "metadata")).unwrap_or(json!({}));
        let raw = gs(&src, "body");
        let body = self.rd(raw);
        meta["source"] = json!(self.rd(gs(&meta, "source")));
        meta["fact_key"] = json!(self.rd(gs(&meta, "fact_key")));
        meta["project"] = json!(self.rd(gs(&src, "project")));
        let result = mc::compile_source(&body, gs(&meta, "evidence") == "assistant_claim");
        Ok(
            json!({"id": mid, "rev": rev, "text": body, "status": src["status"], "source_hash": mc::digest(&body),
            "source": meta["source"], "facts": result["facts"], "metadata": meta, "redacted_again": body != raw}),
        )
    }

    pub fn correct(
        &self,
        owner: &str,
        mid: &str,
        expected_rev: Option<&Value>,
        text: &Value,
        allow_shared: bool,
        pinned: Option<&Value>,
    ) -> Result<Value, MemError> {
        let exp = match expected_rev {
            Some(v) if v.is_i64() && v.as_i64().unwrap_or(0) >= 1 => v.as_i64().unwrap_or(0),
            _ => return Err(val("Нужна текущая ревизия")),
        };
        let text = match text.as_str() {
            Some(t) if !t.trim().is_empty() && t.chars().count() <= 12000 => t,
            _ => return Err(val("Запись: от 1 до 12000 символов")),
        };
        let pinned = match pinned {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            _ => return Err(val("pinned: нужен boolean")),
        };
        let clean = self.rd(text).trim().to_string();
        if clean.is_empty() || clean.chars().count() > 24000 {
            return Err(val("Неверная запись после удаления секретов"));
        }
        let scopes = Self::write_scopes(owner, allow_shared);
        let t = now();
        let new = self.tx_rm(|w, _| {
            let Some(row) = w
                .get(T_MEM, mid)?
                .filter(|x| scopes.iter().any(|s| s == gs(x, "scope")) && live(x, t))
            else {
                return Err(val("Запись недоступна"));
            };
            if gi(&row, "rev") != exp {
                return Err(MemError::Conflict(
                    "Запись уже изменена; перечитайте её".into(),
                ));
            }
            supersede(w, mid, gi(&row, "rev"))?;
            let mut n = row.clone();
            n["text"] = json!(clean);
            n["rev"] = json!(gi(&row, "rev") + 1);
            n["updated"] = json!(t);
            n["fingerprint"] = json!(mc::digest(&format!("{mid}\0{clean}")));
            n["evidence"] = json!("user_stated");
            n["pinned"] = json!(pinned.map(|p| p as i64).unwrap_or(gi(&row, "pinned")));
            w.put(T_MEM, mid, &n)?;
            source(w, &n)?;
            conflicts(
                w,
                gs(&row, "scope"),
                gs(&row, "project"),
                gs(&row, "fact_key"),
            )?;
            bump(w, gs(&row, "scope"))?;
            Ok(w.get(T_MEM, mid)?.unwrap_or(n))
        })?;
        self.wake();
        Ok(self.public(&new))
    }

    /// Сжатие исходников. `owner = None` — только внутренний фоновый обход, не HTTP.
    pub fn compact(
        &self,
        owner: Option<&str>,
        allow_shared: bool,
        dry_run: bool,
        limit: i64,
    ) -> Result<Value, MemError> {
        let cfg = self.cfg();
        if !crate::util::truthy(cfg.get("enabled")) || gs(&cfg, "compression_mode") == "off" {
            return Ok(json!({"processed": 0, "jobs": []}));
        }
        let scopes = owner.map(|o| Self::write_scopes(o, allow_shared));
        if scopes.as_ref().is_some_and(|s| s.is_empty()) {
            return Ok(json!({"processed": 0, "jobs": []}));
        }
        let srcs = self.tx_rm(|w, removed| {
            self.expire(w, removed)?;
            let t = now();
            for (k, mut j) in w.scan(T_JOB)? {
                if gs(&j, "state") == "running"
                    && gi(&j, "attempts") >= 2
                    && gf(&j, "lease_until").unwrap_or(0.0) <= t
                {
                    j["state"] = json!("failed");
                    j["error"] = json!("lease_expired");
                    j["lease"] = json!("");
                    w.put(T_JOB, &k, &j)?;
                }
            }
            let mut out: Vec<(f64, Value)> = vec![];
            for (k, j) in w.scan(T_JOB)? {
                let st = gs(&j, "state");
                let claimable = (st == "pending"
                    || st == "failed"
                    || (st == "running" && gf(&j, "lease_until").unwrap_or(0.0) <= t))
                    && gi(&j, "attempts") < 2;
                if !claimable {
                    continue;
                }
                let Some(s) = w.get(T_SRC, &k)? else { continue };
                if !live(&s, t) {
                    continue;
                }
                let Some(m) = w.get(T_MEM, gs(&s, "memory_id"))? else {
                    continue;
                };
                if gi(&m, "rev") != gi(&s, "rev") {
                    continue;
                }
                if let Some(sc) = &scopes {
                    if !sc.iter().any(|x| x == gs(&s, "scope")) {
                        continue;
                    }
                }
                out.push((gf(&j, "updated").unwrap_or(0.0), s));
            }
            out.sort_by(|a, b| a.0.total_cmp(&b.0));
            Ok(out
                .into_iter()
                .take(limit.clamp(1, 100) as usize)
                .map(|(_, s)| s)
                .collect::<Vec<Value>>())
        })?;
        let mut done = vec![];
        for src in srcs {
            let (mid, rev) = (gs(&src, "memory_id").to_string(), gi(&src, "rev"));
            let key = rk(&mid, rev);
            let lease = uuid_hex();
            if !dry_run {
                let claimed = self.tx_rm(|w, _| {
                    let t = now();
                    let Some(mut j) = w.get(T_JOB, &key)? else {
                        return Ok(false);
                    };
                    let st = gs(&j, "state");
                    let ok = gi(&j, "attempts") < 2
                        && (st == "pending"
                            || st == "failed"
                            || (st == "running" && gf(&j, "lease_until").unwrap_or(0.0) <= t));
                    if !ok {
                        return Ok(false);
                    }
                    j["state"] = json!("running");
                    j["attempts"] = json!(gi(&j, "attempts") + 1);
                    j["lease"] = json!(lease);
                    j["lease_until"] = json!(t + 30.0);
                    j["updated"] = json!(t);
                    w.put(T_JOB, &key, &j)?;
                    Ok(true)
                })?;
                if !claimed {
                    continue;
                }
            }
            let body = gs(&src, "body").to_string();
            let meta: Value = serde_json::from_str(gs(&src, "metadata")).unwrap_or(json!({}));
            let result = mc::compile_source(&body, gs(&meta, "evidence") == "assistant_claim");
            let valid = mc::validate_result(&body, &result);
            if valid && !dry_run {
                let committed = self.tx_rm(|w, _| {
                    let t = now();
                    let cur = w.get(T_MEM, &mid)?.filter(|m| gi(m, "rev") == rev && live(m, t));
                    let job = w.get(T_JOB, &key)?;
                    let (Some(cur), Some(mut job)) = (cur, job) else { return Ok(false) };
                    if gs(&job, "lease") != lease || gs(&job, "state") != "running" || mc::digest(gs(&cur, "text")) != gs(&src, "hash") {
                        return Ok(false);
                    }
                    w.put(T_SUM, &key, &json!({"memory_id": mid, "rev": rev, "version": mc::VERSION,
                        "result": serde_json::to_string(&result).unwrap_or_default(), "created": t}))?;
                    job["state"] = json!("done");
                    job["updated"] = json!(t);
                    job["error"] = json!("");
                    job["lease"] = json!("");
                    job["lease_until"] = json!(0);
                    w.put(T_JOB, &key, &job)?;
                    Ok(true)
                });
                match committed {
                    Ok(false) => continue,
                    Ok(true) => {}
                    Err(_) => {
                        self.fail_job(&key, &lease);
                        continue;
                    }
                }
            } else if !valid {
                self.fail_job(&key, &lease);
                continue;
            }
            done.push(json!({"id": mid, "rev": rev, "compressed": result["compressed"]}));
        }
        Ok(json!({"processed": done.len(), "jobs": done}))
    }

    fn fail_job(&self, key: &str, lease: &str) {
        let _ = self.tx_rm(|w, _| {
            if let Some(mut j) = w.get(T_JOB, key)? {
                if gs(&j, "lease") == lease {
                    j["state"] = json!("failed");
                    j["updated"] = json!(now());
                    j["error"] = json!("validation_or_storage_error");
                    w.put(T_JOB, key, &j)?;
                }
            }
            Ok(())
        });
    }

    /// Фоновый обход: истечение, сжатие, раз в пять минут — уровни памяти.
    pub fn start(self: &Arc<Self>) {
        let (tx, rx) = mpsc::channel::<()>();
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let me = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("memory-compaction".into())
            .spawn(move || {
                let mut tiered: Option<Instant> = None;
                loop {
                    let Some(s) = me.upgrade() else { return };
                    let _ = s.tx_rm(|w, removed| s.expire(w, removed));
                    if crate::util::truthy(s.cfg().get("auto_compact")) {
                        let _ = s.compact(None, false, false, 25);
                    }
                    if tiered.is_none_or(|t| t.elapsed() > Duration::from_secs(300)) {
                        tiered = Some(Instant::now());
                        let _ = s.tiering();
                    }
                    drop(s);
                    match rx.recv_timeout(Duration::from_secs(2)) {
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        _ => while rx.try_recv().is_ok() {},
                    }
                }
            });
    }

    pub fn stats(&self, owner: &str) -> Result<Value, MemError> {
        let scopes = Self::scopes(owner);
        let t = now();
        let jobs = self.db.read(|r| {
            let mut m = std::collections::BTreeMap::<String, i64>::new();
            for (_, j) in r.scan(T_JOB)? {
                if let Some(mem) = r.get(T_MEM, gs(&j, "memory_id"))? {
                    if gi(&mem, "rev") == gi(&j, "rev")
                        && scopes.iter().any(|s| s == gs(&mem, "scope"))
                        && live(&mem, t)
                    {
                        *m.entry(gs(&j, "state").to_string()).or_default() += 1;
                    }
                }
            }
            Ok(m)
        })?;
        Ok(json!({"version": mc::VERSION, "jobs": jobs}))
    }

    pub fn epoch(&self, owner: &str) -> Result<Value, MemError> {
        let scopes = Self::scopes(owner);
        Ok(self.db.read(|r| {
            let mut m = Map::new();
            for s in &scopes {
                if let Some(e) = r.get(T_SCOPE, s)? {
                    m.insert(s.clone(), json!(gi(&e, "epoch")));
                }
            }
            Ok(Value::Object(m))
        })?)
    }

    /// R9: записи пакета не изменились и не удалены.
    pub fn still_current(&self, owner: &str, items: &[Value]) -> Result<bool, MemError> {
        let items: Vec<&Value> = items
            .iter()
            .filter(|i| i.get("id").is_some_and(|v| crate::util::truthy(Some(v))))
            .collect();
        if items.is_empty() {
            return Ok(true);
        }
        let scopes = Self::scopes(owner);
        let t = now();
        Ok(self.db.read(|r| {
            for i in &items {
                let id = crate::util::py_str(&i["id"]);
                let ok = r
                    .get(T_MEM, &id)?
                    .filter(|m| scopes.iter().any(|s| s == gs(m, "scope")) && live(m, t))
                    .is_some_and(|m| Some(&m["rev"]) == i.get("rev"));
                if !ok {
                    return Ok(false);
                }
            }
            Ok(true)
        })?)
    }

    /// Пакет памяти для запроса; если записи пакета менялись при сборке — повтор (R9).
    pub fn preview(
        &self,
        owner: &str,
        query: &str,
        o: &PreviewOpts<'_>,
    ) -> Result<Value, MemError> {
        let mut last = Value::Null;
        for _ in 0..3 {
            last = self.preview_once(owner, query, o)?;
            if last.get("reason").and_then(Value::as_str) != Some("memory_changed_retry") {
                return Ok(last);
            }
        }
        Ok(last)
    }

    fn preview_once(
        &self,
        owner: &str,
        query: &str,
        o: &PreviewOpts<'_>,
    ) -> Result<Value, MemError> {
        let epoch = self.epoch(owner)?;
        let cfg = self.cfg();
        let cnt = |s: &str| mc::count_text(s, o.counter).map_err(MemError::Value);
        let mut empty = json!({"schema": "bfmem.packet/1", "text": "", "items": [], "omitted": [], "complete": true,
            "blocked": false, "tokens": cnt("")?, "compression": mc::VERSION});
        let set = |v: &mut Value, pairs: Vec<(&str, Value)>| {
            for (k, x) in pairs {
                v[k] = x;
            }
        };
        if !crate::util::truthy(cfg.get("enabled"))
            || (o.cloud && !crate::util::truthy(cfg.get("share_with_cloud")))
        {
            return Ok(empty);
        }
        let (chars_lim, tok_lim) = (gi(&cfg, "context_chars"), gi(&cfg, "memory_tokens"));
        if chars_lim == 0 || tok_lim == 0 {
            set(&mut empty, vec![("reason", json!("budget_disabled"))]);
            return Ok(empty);
        }
        let project = o.project.map(|p| json!(p));
        if crate::util::truthy(cfg.get("strict_tokens")) && o.counter.is_none() {
            let sel = self.list(owner, query, o.tier, 100, project.as_ref(), o.namespaces)?;
            let essential = sel
                .iter()
                .any(|r| r["pinned"] == json!(true) || mc::guarded(gs(r, "text")));
            set(
                &mut empty,
                vec![
                    ("blocked", json!(essential)),
                    ("complete", json!(false)),
                    ("reason", json!("tokenizer_unavailable")),
                ],
            );
            return Ok(empty);
        }
        let budget = match o.token_budget {
            None => tok_lim,
            Some(b) => tok_lim.min(b.max(0)),
        };
        let rows = self.list(owner, query, o.tier, 100, project.as_ref(), o.namespaces)?;
        let (mut out, mut originals, mut items, mut omitted, mut blocked) = (
            Vec::<String>::new(),
            Vec::<String>::new(),
            vec![],
            vec![],
            false,
        );
        let read_mode = gs(&cfg, "compression_mode") == "read";
        for row in &rows {
            let mut body = self.rd(gs(row, "text"));
            if read_mode {
                let saved = self
                    .db
                    .read(|r| r.get(T_SUM, &rk(gs(row, "id"), gi(row, "rev"))))?;
                if let Some(s) = saved.filter(|s| gs(s, "version") == mc::VERSION) {
                    if let Ok(result @ Value::Object(_)) =
                        serde_json::from_str::<Value>(gs(&s, "result"))
                    {
                        if mc::validate_result(gs(row, "text"), &result) {
                            body = self.rd(gs(&result, "text"));
                        }
                    }
                }
            }
            let mut info = Map::new();
            for k in [
                "id", "rev", "project", "tier", "source", "kind", "evidence", "status", "updated",
            ] {
                info.insert(k.into(), row.get(k).cloned().unwrap_or(Value::Null));
            }
            info.insert("text".into(), json!(body));
            let line = serde_json::to_string(&info).unwrap_or_default();
            let mut cand = out.clone();
            cand.push(line.clone());
            let candidate = format!("{}{}", mc::HEADER, cand.join("\n"));
            if candidate.chars().count() as i64 <= chars_lim
                && gi(&cnt(&candidate)?, "value") <= budget
            {
                out.push(line);
                let mut orig = info.clone();
                orig.insert("text".into(), row["text"].clone());
                originals.push(serde_json::to_string(&orig).unwrap_or_default());
                let mut it = info.clone();
                it.remove("text");
                it.insert("compressed".into(), json!(body != gs(row, "text")));
                items.push(Value::Object(it));
            } else {
                let essential = row["pinned"] == json!(true) || mc::guarded(&body);
                omitted.push(json!({"id": row["id"], "rev": row["rev"], "reason": "budget", "essential": essential, "pinned": row["pinned"] == json!(true)}));
                blocked |= essential;
            }
        }
        if !omitted.is_empty() {
            let refs: Vec<Value> = omitted
                .iter()
                .take(3)
                .map(|r| json!({"id": r["id"], "rev": r["rev"]}))
                .collect();
            let notice = serde_json::to_string(&json!({"omitted_count": omitted.len(), "omitted": refs,
                "details_unavailable": "Budget exceeded. Retained sources are available in the hub; no source-reading tool is promised in this call."}))
            .unwrap_or_default();
            let mut cand = out.clone();
            cand.push(notice.clone());
            let candidate = format!("{}{}", mc::HEADER, cand.join("\n"));
            if candidate.chars().count() as i64 <= chars_lim
                && gi(&cnt(&candidate)?, "value") <= budget
            {
                out.push(notice);
            } else {
                blocked = true;
            }
        }
        let text = if out.is_empty() {
            String::new()
        } else {
            format!("{}{}", mc::HEADER, out.join("\n"))
        };
        let mut epoch_now = epoch;
        if self.epoch(owner)? != epoch_now {
            if !self.still_current(owner, &items)? {
                set(
                    &mut empty,
                    vec![
                        ("blocked", json!(true)),
                        ("complete", json!(false)),
                        ("reason", json!("memory_changed_retry")),
                    ],
                );
                return Ok(empty);
            }
            epoch_now = self.epoch(owner)?;
        }
        let ids: Vec<String> = items
            .iter()
            .map(|i| gs(i, "id").to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self.touch(&ids);
        let before = if originals.is_empty() {
            String::new()
        } else {
            format!("{}{}", mc::HEADER, originals.join("\n"))
        };
        let reason = if blocked {
            "essential_memory_overflow"
        } else if !omitted.is_empty() {
            "budget"
        } else {
            ""
        };
        let complete = omitted.is_empty();
        set(
            &mut empty,
            vec![
                ("text", json!(text)),
                ("items", json!(items)),
                ("omitted", json!(omitted)),
                ("complete", json!(complete)),
                ("blocked", json!(blocked)),
                ("tokens", cnt(&text)?),
                ("token_budget", json!(budget)),
                ("before_tokens", cnt(&before)?),
                ("epoch", epoch_now),
                ("reason", json!(reason)),
            ],
        );
        Ok(empty)
    }

    pub fn recall(
        &self,
        owner: &str,
        query: &str,
        cloud: bool,
        tier: &str,
    ) -> Result<String, MemError> {
        let r = self.preview(
            owner,
            query,
            &PreviewOpts {
                cloud,
                tier,
                ..Default::default()
            },
        )?;
        if r["blocked"] == json!(true) {
            return Err(MemError::Budget("Важная память не помещается целиком. Увеличьте бюджет или уточните запрос; источники сохранены.".into()));
        }
        Ok(gs(&r, "text").to_string())
    }

    pub fn promote(&self, owner: &str, mid: &str, allow_shared: bool) -> Result<Value, MemError> {
        let scopes = Self::write_scopes(owner, allow_shared);
        let quota = gi(&self.cfg(), "long_quota");
        let t = now();
        let (row, changed) = self.tx_rm(|w, removed| {
            let Some(row) = w
                .get(T_MEM, mid)?
                .filter(|x| scopes.iter().any(|s| s == gs(x, "scope")) && live(x, t))
            else {
                return Err(val("Запись недоступна"));
            };
            if gs(&row, "tier") == "long" {
                return Ok((row, false));
            }
            let scope = gs(&row, "scope").to_string();
            if long_count(w, &scope)? >= quota {
                return Err(val("Квота долгой памяти исчерпана; исходник сохранён"));
            }
            let new = promote_in(w, &row)?;
            self.limits(w, &scope, removed)?;
            bump(w, &scope)?;
            Ok((new, true))
        })?;
        if changed {
            self.wake();
        }
        Ok(self.public(&row))
    }

    /// Событие диалога в короткую память. `target` — пространство записи профиля BFCTL (scope, project).
    pub fn capture(
        &self,
        owner: &str,
        prompt: &str,
        answer: &str,
        source_: &str,
        guard: Option<Guard<'_>>,
        target: Option<&(String, String)>,
    ) -> Result<Value, MemError> {
        let cfg = self.cfg();
        if !owner.is_empty()
            && crate::util::truthy(cfg.get("enabled"))
            && crate::util::truthy(cfg.get("capture_short"))
            && !answer.trim().is_empty()
        {
            let text = format!("User: {prompt}\nAssistant: {answer}");
            if text.chars().count() > 12000 {
                return Ok(json!({"saved": false, "reason": "source_too_large"}));
            }
            let (shared, project) = match target {
                Some((s, p)) => (s == "hub", p.clone()),
                None => (false, "legacy".to_string()),
            };
            let item = self.put(
                owner,
                &json!(text),
                "short",
                shared,
                source_,
                &json!(project),
                &json!("note"),
                &json!(false),
                &json!(""),
                guard,
                None,
            )?;
            return Ok(json!({"saved": true, "id": item["id"]}));
        }
        Ok(json!({"saved": false, "reason": "disabled_or_empty"}))
    }
}

fn long_count(w: &Tx<'_>, scope: &str) -> Result<i64, MemError> {
    Ok(w.scan(T_MEM)?
        .iter()
        .filter(|(_, r)| gs(r, "scope") == scope && gs(r, "tier") == "long")
        .count() as i64)
}

pub fn bump(w: &mut Tx<'_>, scope: &str) -> Result<(), DbError> {
    let e = w.get(T_SCOPE, scope)?.map(|v| gi(&v, "epoch")).unwrap_or(0);
    w.put(T_SCOPE, scope, &json!({"scope": scope, "epoch": e + 1}))
}

/// `_source`: исходник ревизии и задание сжатия (INSERT OR IGNORE).
fn source(w: &mut Tx<'_>, row: &Value) -> Result<(), DbError> {
    let (id, rev) = (gs(row, "id"), gi(row, "rev"));
    let key = rk(id, rev);
    if w.get(T_SRC, &key)?.is_none() {
        let mut meta = Map::new();
        for k in [
            "tier", "source", "created", "updated", "kind", "evidence", "pinned", "fact_key",
        ] {
            meta.insert(k.into(), row.get(k).cloned().unwrap_or(Value::Null));
        }
        w.put(T_SRC, &key, &json!({"memory_id": id, "rev": rev, "scope": row["scope"], "project": row["project"],
            "body": row["text"], "hash": mc::digest(gs(row, "text")), "expires": row["expires"], "status": row["status"],
            "metadata": serde_json::to_string(&meta).unwrap_or_default()}))?;
    }
    if w.get(T_JOB, &key)?.is_none() {
        w.put(T_JOB, &key, &json!({"memory_id": id, "rev": rev, "state": "pending", "attempts": 0, "updated": now(),
            "error": "", "lease": "", "lease_until": 0}))?;
    }
    Ok(())
}

fn supersede(w: &mut Tx<'_>, mid: &str, rev: i64) -> Result<(), DbError> {
    let key = rk(mid, rev);
    if let Some(mut s) = w.get(T_SRC, &key)? {
        s["status"] = json!("superseded");
        w.put(T_SRC, &key, &s)?;
    }
    for (k, mut j) in w.scan_prefix(T_JOB, &format!("{mid}\u{1}"))? {
        j["state"] = json!("cancelled");
        w.put(T_JOB, &k, &j)?;
    }
    Ok(())
}

fn promote_in(w: &mut Tx<'_>, row: &Value) -> Result<Value, DbError> {
    let id = gs(row, "id").to_string();
    supersede(w, &id, gi(row, "rev"))?;
    let mut n = row.clone();
    n["tier"] = json!("long");
    n["expires"] = Value::Null;
    n["rev"] = json!(gi(row, "rev") + 1);
    n["fingerprint"] = json!(mc::digest(&format!("{id} promoted")));
    w.put(T_MEM, &id, &n)?;
    source(w, &n)?;
    Ok(n)
}

fn conflicts(w: &mut Tx<'_>, scope: &str, project: &str, key: &str) -> Result<(), DbError> {
    if key.is_empty() {
        return Ok(());
    }
    let rows: Vec<Value> = w
        .scan(T_MEM)?
        .into_iter()
        .map(|(_, v)| v)
        .filter(|r| {
            gs(r, "scope") == scope && gs(r, "project") == project && gs(r, "fact_key") == key
        })
        .collect();
    let texts: std::collections::HashSet<&str> = rows.iter().map(|r| gs(r, "text")).collect();
    let status = if texts.len() > 1 {
        "disputed"
    } else {
        "active"
    };
    for r in &rows {
        let mut n = r.clone();
        n["status"] = json!(status);
        w.put(T_MEM, gs(r, "id"), &n)?;
        let k = rk(gs(r, "id"), gi(r, "rev"));
        if let Some(mut s) = w.get(T_SRC, &k)? {
            s["status"] = json!(status);
            w.put(T_SRC, &k, &s)?;
        }
    }
    Ok(())
}

/// `_remove`: надгробие, удаление записи с исходниками, сводками и заданиями (каскад), эпоха пространства.
fn remove_row(w: &mut Tx<'_>, row: &Value, removed: &mut Vec<String>) -> Result<(), DbError> {
    let id = gs(row, "id").to_string();
    let scope = gs(row, "scope").to_string();
    removed.push(id.clone());
    let old = w.get(T_MEM, &id)?;
    w.put(
        T_TOMB,
        &id,
        &json!({"id": id, "scope": scope, "deleted": now()}),
    )?;
    w.del(T_MEM, &id)?;
    let prefix = format!("{id}\u{1}");
    for t in [T_SRC, T_SUM, T_JOB] {
        for (k, _) in w.scan_prefix(t, &prefix)? {
            w.del(t, &k)?;
        }
    }
    bump(w, &scope)?;
    if let Some(o) = old {
        conflicts(w, gs(&o, "scope"), gs(&o, "project"), gs(&o, "fact_key"))?;
    }
    Ok(())
}

/// Тест-хелпер и миграция: все строки памяти пространства (без отбора по сроку).
pub fn tombstoned_since(r: &impl Read, ids: &[String], since: f64) -> Result<usize, DbError> {
    let mut n = 0;
    for id in ids {
        if let Some(t) = r.get(T_TOMB, id)? {
            if gf(&t, "deleted").unwrap_or(0.0) >= since {
                n += 1;
            }
        }
    }
    Ok(n)
}

/// `skipped_note`: пометка для модели вместо пакета, который не поместился.
pub fn skipped_note(count: usize) -> String {
    serde_json::to_string(&json!({"omitted_count": count, "details_unavailable": "Память хаба не поместилась в контекст модели и в этот запрос не передана."}))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(dir: &std::path::Path) -> MemoryStore {
        let db = Arc::new(Db::open(dir.join("memory.redb")).unwrap());
        MemoryStore::new(db, Box::new(|| json!({})), |s| {
            s.replace("hunter22", "[скрыто]")
        })
        .unwrap()
    }

    fn put(s: &MemoryStore, owner: &str, text: &str, tier: &str) -> Value {
        s.put(
            owner,
            &json!(text),
            tier,
            false,
            "manual",
            &json!("legacy"),
            &json!("note"),
            &json!(false),
            &json!(""),
            None,
            None,
        )
        .unwrap()
    }

    #[test]
    fn versions_compaction_and_privacy() {
        let d = tempfile::tempdir().unwrap();
        let s = store(d.path());
        let text = ["RULE: запускать только после одобрения."; 12].join("\n\n");
        let it = put(&s, "alice", &text, "long");
        let mid = gs(&it, "id").to_string();
        assert_eq!(it["shared"], json!(false));
        assert!(it.get("scope").is_none() && it.get("fingerprint").is_none());
        assert_eq!(
            s.compact(Some("alice"), false, false, 100).unwrap()["processed"],
            json!(1)
        );
        let p = s.preview("alice", "RULE", &PreviewOpts::default()).unwrap();
        assert_eq!(p["complete"], json!(true));
        assert!(gs(&p, "text").contains("[Повторено 12 раз подряд]"));
        assert_eq!(
            s.expand("alice", &mid, None, false).unwrap()["text"],
            json!(text)
        );
        assert!(s.expand("bob", &mid, None, false).is_err());
        let up = s
            .correct(
                "alice",
                &mid,
                Some(&json!(1)),
                &json!("RULE: порт 8082"),
                false,
                None,
            )
            .unwrap();
        assert_eq!(up["rev"], json!(2));
        assert!(matches!(
            s.correct("alice", &mid, Some(&json!(1)), &json!("x"), false, None),
            Err(MemError::Conflict(_))
        ));
        assert_eq!(
            s.expand("alice", &mid, Some(&json!(1)), false).unwrap()["status"],
            json!("superseded")
        );
        assert!(s
            .recall("alice", "порт", false, "")
            .unwrap()
            .contains("8082"));
        assert!(!s.delete("bob", &mid, false, None).unwrap());
        assert!(s.delete("alice", &mid, false, None).unwrap());
        assert!(s.list("alice", "", "", 100, None, None).unwrap().is_empty());
    }

    #[test]
    fn disputed_keys_redaction_and_promote() {
        let d = tempfile::tempdir().unwrap();
        let s = store(d.path());
        put(&s, "a", "port = 8081", "long");
        let b = put(&s, "a", "port = 8082 password hunter22", "short");
        assert!(gs(&b, "text").contains("[скрыто]"));
        let l = s.list("a", "", "", 100, None, None).unwrap();
        assert!(l.iter().all(|r| r["status"] == json!("disputed")));
        let p = s.promote("a", gs(&b, "id"), false).unwrap();
        assert_eq!(p["tier"], json!("long"));
        assert_eq!(p["expires"], Value::Null);
        let c = s.capture("a", "q", "ans", "chat", None, None).unwrap();
        assert_eq!(c["saved"], json!(true));
    }
}
