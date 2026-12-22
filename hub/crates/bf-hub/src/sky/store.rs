//! Хранилища Sky Support (sky_support.py): ключи API и токены почтового ящика (`KeyStore`, data/sky/keys.json —
//! только владельцу), журнал обращений (`Ledger`, data/sky/ledger.jsonl) и почтовый ящик клиентских агентов (`Desk`).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::util::{now, now_iso, truthy};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn sha256_hex(s: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(s.as_bytes()))
}

/// `state_files.read_json(path, dict)` -> (объект | None, можно ли писать).
fn read_state(path: &Path) -> (Option<Map<String, Value>>, bool) {
    match bf_store::read_json(path) {
        Ok(None) => (None, true),
        Ok(Some(Value::Object(m))) => (Some(m), true),
        Ok(Some(_)) | Err(_) => (None, crate::security::quarantine(path)),
    }
}

// ---- ключи ---------------------------------------------------------------------------------------------------------

pub struct KeyStore {
    path: PathBuf,
    api: Map<String, Value>,
    desk: Map<String, Value>,
    desk_exp: Map<String, Value>,
    writable: bool,
    /// токены, виденные этим запуском: только в памяти, для вычёркивания из текстов
    desk_plain: BTreeSet<String>,
}

impl KeyStore {
    pub fn open(path: PathBuf) -> Self {
        let (d, mut writable) = read_state(&path);
        let mut ks = KeyStore {
            path,
            api: Map::new(),
            desk: Map::new(),
            desk_exp: Map::new(),
            writable,
            desk_plain: BTreeSet::new(),
        };
        if let Some(d) = d {
            let sect = |k: &str| match d.get(k) {
                None | Some(Value::Null) => Some(Map::new()),
                Some(Value::Object(m)) => Some(m.clone()),
                Some(v) if !truthy(Some(v)) => Some(Map::new()),
                _ => None,
            };
            match (sect("api"), sect("desk"), sect("desk_exp")) {
                (Some(api), Some(desk), Some(exp)) if exp.values().all(|v| v.is_number()) => {
                    ks.api = api;
                    ks.desk = desk;
                    ks.desk_exp = exp;
                }
                _ => {
                    writable = crate::security::quarantine(&ks.path);
                    ks.writable = writable;
                }
            }
        }
        ks.hash_desk_tokens();
        ks
    }

    /// Bastion Э7: токены ящика открытым текстом (старый файл) заменяются хэшами; прежний файл — копией .pre-e7.
    fn hash_desk_tokens(&mut self) {
        let plain: Vec<String> = self
            .desk
            .keys()
            .filter(|t| t.starts_with("skd_"))
            .cloned()
            .collect();
        if plain.is_empty() || !self.writable {
            return;
        }
        let backup = self.path.with_file_name(format!(
            "{}.pre-e7",
            self.path.file_name().unwrap_or_default().to_string_lossy()
        ));
        if !backup.exists() {
            let Ok(raw) = std::fs::read(&self.path) else {
                return;
            };
            if bf_store::write_atomic(&backup, &raw, true).is_err() {
                return;
            }
        }
        let before = (self.desk.clone(), self.desk_plain.clone());
        self.desk_plain.extend(plain.iter().cloned());
        self.desk = self
            .desk
            .iter()
            .map(|(t, a)| {
                (
                    if plain.contains(t) {
                        sha256_hex(t)
                    } else {
                        t.clone()
                    },
                    a.clone(),
                )
            })
            .collect();
        if self.save().is_err() {
            (self.desk, self.desk_plain) = before;
        }
    }

    fn save(&self) -> Result<(), String> {
        if !self.writable {
            return Err("sky/keys.json не прочитался при запуске и не перезаписывается — проверьте файл и перезапустите хаб".into());
        }
        if let Some(d) = self.path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let v = json!({"api": self.api, "desk": self.desk, "desk_exp": self.desk_exp});
        bf_store::write_json(&self.path, &v, bf_store::Layout::Indent(2), true)
            .map_err(|e| e.to_string())
    }

    fn stored(&self, id: &str) -> String {
        match self.api.get(id) {
            Some(v) if truthy(Some(v)) => crate::util::py_str(v),
            _ => String::new(),
        }
    }

    pub fn api_key(&self, agent: &Value) -> String {
        let k = self.stored(super::s(agent, "id"));
        if !k.is_empty() {
            return k;
        }
        let env = super::provider_env(super::s(agent, "provider"));
        if env.is_empty() {
            return String::new();
        }
        std::env::var(env).unwrap_or_default()
    }

    pub fn key_source(&self, agent: &Value) -> &'static str {
        if !self.stored(super::s(agent, "id")).is_empty() {
            return "hub";
        }
        let env = super::provider_env(super::s(agent, "provider"));
        if !env.is_empty() && std::env::var(env).is_ok_and(|v| !v.is_empty()) {
            return "env";
        }
        if super::vertex_adc(agent) {
            "adc"
        } else {
            ""
        }
    }

    pub fn service_key(&self, sid: &str, env: &str) -> String {
        let k = self.stored(sid);
        if !k.is_empty() {
            return k;
        }
        std::env::var(env).unwrap_or_default()
    }

    pub fn service_source(&self, sid: &str, env: &str) -> &'static str {
        if !self.stored(sid).is_empty() {
            "hub"
        } else if std::env::var(env).is_ok_and(|v| !v.is_empty()) {
            "env"
        } else {
            ""
        }
    }

    pub fn set_api_key(&mut self, id: &str, key: &str) -> Result<(), String> {
        if key.is_empty() {
            self.api.remove(id);
        } else {
            self.api.insert(id.into(), json!(key));
        }
        self.save()
    }

    fn desk_drop(&mut self, agent_id: &str) {
        self.desk.retain(|_, a| a.as_str() != Some(agent_id));
        let desk = &self.desk;
        self.desk_exp.retain(|t, _| desk.contains_key(t));
    }

    /// Новый токен почтового ящика; в файле остаётся только его sha256.
    pub fn issue_desk_token(&mut self, agent_id: &str, ttl_days: f64) -> Result<String, String> {
        let tok = format!("skd_{}", crate::util::new_token(24));
        self.desk_drop(agent_id);
        let h = sha256_hex(&tok);
        self.desk.insert(h.clone(), json!(agent_id));
        if ttl_days > 0.0 {
            self.desk_exp.insert(h, json!(now() + ttl_days * 86400.0));
        }
        self.desk_plain.insert(tok.clone());
        self.save()?;
        Ok(tok)
    }

    pub fn revoke_desk_token(&mut self, agent_id: &str) -> Result<bool, String> {
        let n = self.desk.len();
        self.desk_drop(agent_id);
        self.save()?;
        Ok(n != self.desk.len())
    }

    pub fn desk_agent(&mut self, token: &str) -> Option<String> {
        if token.is_empty() || token.chars().count() > 200 {
            return None;
        }
        let h = sha256_hex(token);
        let mut found = None;
        for (t, a) in &self.desk {
            let hit = bf_proto::util::ct_eq(t.as_bytes(), h.as_bytes())
                | bf_proto::util::ct_eq(t.as_bytes(), token.as_bytes());
            if hit {
                found = Some((t.clone(), crate::util::py_str(a)));
            }
        }
        let (t, a) = found?;
        let exp = crate::util::float_or0(self.desk_exp.get(&t));
        if exp > 0.0 && exp < now() {
            return None; // срок токена вышел
        }
        self.desk_plain.insert(token.to_string());
        Some(a)
    }

    pub fn desk_expires(&self, agent_id: &str) -> f64 {
        self.desk
            .iter()
            .find(|(_, a)| a.as_str() == Some(agent_id))
            .map(|(t, _)| crate::util::float_or0(self.desk_exp.get(t)))
            .unwrap_or(0.0)
    }

    pub fn has_desk_token(&self, agent_id: &str) -> bool {
        self.desk.values().any(|a| a.as_str() == Some(agent_id))
    }

    pub fn secrets(&self) -> Vec<String> {
        self.api
            .values()
            .map(crate::util::py_str)
            .chain(self.desk_plain.iter().cloned())
            .collect()
    }
}

// ---- журнал обращений ----------------------------------------------------------------------------------------------

const LEDGER_MAX_BYTES: u64 = 8 * 1024 * 1024;
const COUNTERS: [&str; 4] = ["chars_out", "chars_in", "tokens_in", "tokens_out"];

#[derive(Default)]
struct LedgerInner {
    day: String,
    today: Map<String, Value>,
    users: HashMap<String, i64>,
    inflight: HashMap<String, i64>,
    user_inflight: HashMap<String, i64>,
}

pub struct Ledger {
    path: PathBuf,
    inner: Mutex<LedgerInner>,
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

impl LedgerInner {
    fn count(&mut self, r: &Value) {
        let agent = crate::util::str_or_empty(r.get("agent"));
        let c = self
            .today
            .entry(agent)
            .or_insert_with(|| json!({"calls": 0, "ok": 0, "chars_out": 0, "chars_in": 0, "tokens_in": 0, "tokens_out": 0}));
        let add = |c: &mut Value, k: &str, n: i64| {
            c[k] = json!(c[k].as_i64().unwrap_or(0) + n);
        };
        add(c, "calls", 1);
        add(c, "ok", i64::from(truthy(r.get("ok"))));
        for k in COUNTERS {
            let n = match r.get(k) {
                Some(Value::Number(n)) => n
                    .as_i64()
                    .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64),
                _ => 0,
            };
            add(c, k, n);
        }
        if let Some(u) = r.get("user").filter(|u| truthy(Some(u))) {
            *self.users.entry(crate::util::py_str(u)).or_default() += 1;
        }
    }

    fn used(&self, agent: &str) -> i64 {
        let done = if today() == self.day {
            self.today
                .get(agent)
                .and_then(|c| c["calls"].as_i64())
                .unwrap_or(0)
        } else {
            0
        };
        done + self.inflight.get(agent).copied().unwrap_or(0)
    }
}

impl Ledger {
    pub fn open(path: PathBuf) -> Self {
        let mut inner = LedgerInner {
            day: today(),
            ..Default::default()
        };
        let rotated = path.with_file_name(format!(
            "{}.1",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        for p in [&rotated, &path] {
            let Ok(raw) = std::fs::read(p) else { continue };
            for line in String::from_utf8_lossy(&raw).lines() {
                let Ok(r) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if crate::util::str_or_empty(r.get("ts")).starts_with(&inner.day) {
                    inner.count(&r);
                }
            }
        }
        Ledger {
            path,
            inner: Mutex::new(inner),
        }
    }

    /// Запись обращения: поля по порядку, как у Python (`ts` первым).
    pub fn add(&self, fields: Vec<(&str, Value)>) {
        let mut r = Map::new();
        r.insert("ts".into(), json!(now_iso()));
        for (k, v) in fields {
            r.insert(k.into(), v);
        }
        let r = Value::Object(r);
        let mut g = lock(&self.inner);
        let day: String = crate::util::str_or_empty(r.get("ts"))
            .chars()
            .take(10)
            .collect();
        if day != g.day {
            g.day = day;
            g.today.clear();
            g.users.clear();
        }
        g.count(&r);
        let written = (|| -> std::io::Result<()> {
            if let Some(d) = self.path.parent() {
                std::fs::create_dir_all(d)?;
            }
            crate::security::rotate(&self.path, LEDGER_MAX_BYTES, 2);
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            f.write_all((crate::util::dumps(&r) + "\n").as_bytes())
        })();
        if let Err(e) = written {
            println!("[!] Sky: журнал обращений не записан: {e}");
        }
    }

    pub fn used_today(&self, agent: &str) -> i64 {
        lock(&self.inner).used(agent)
    }

    pub fn used_by(&self, user: &str) -> i64 {
        let g = lock(&self.inner);
        if today() == g.day {
            g.users.get(user).copied().unwrap_or(0)
        } else {
            0
        }
    }

    /// Занять вызов под дневной лимит атомарно (0 — без лимита). -> false, если лимит исчерпан.
    pub fn reserve(&self, agent: &str, limit: i64) -> bool {
        let mut g = lock(&self.inner);
        if limit > 0 && g.used(agent) >= limit {
            return false;
        }
        *g.inflight.entry(agent.into()).or_default() += 1;
        true
    }

    pub fn release(&self, agent: &str) {
        let mut g = lock(&self.inner);
        let n = g.inflight.entry(agent.into()).or_default();
        *n = (*n - 1).max(0);
    }

    pub fn summary(&self) -> Value {
        let g = lock(&self.inner);
        json!({"day": g.day, "agents": g.today})
    }

    pub fn tail(&self, n: usize) -> Vec<Value> {
        crate::security::tail_lines(&self.path, n)
            .iter()
            .rev()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }
}

// ---- почтовый ящик --------------------------------------------------------------------------------------------------

#[derive(Default)]
struct DeskInner {
    reqs: HashMap<String, Value>,
    sizes: HashMap<String, u64>,
}

pub struct Desk {
    pub root: PathBuf,
    inner: Mutex<DeskInner>,
    cond: Condvar,
    scan_lock: Mutex<()>,
}

fn is_open(r: &Value) -> bool {
    matches!(r["status"].as_str(), Some("pending" | "claimed"))
}

fn created(r: &Value) -> String {
    crate::util::str_or_empty(r.get("created"))
}

impl Desk {
    pub fn open(root: PathBuf) -> Self {
        let mut inner = DeskInner::default();
        let (saved, _) = read_state(&root.join("requests.json"));
        if let Some(list) = saved
            .as_ref()
            .and_then(|m| m.get("requests"))
            .and_then(Value::as_array)
        {
            for r in list {
                let mut r = r.clone();
                let Some(rid) = r.get("rid").and_then(Value::as_str).map(String::from) else {
                    continue;
                };
                if is_open(&r) {
                    r["status"] = json!("expired"); // хаб перезапускался — ждать этот ответ уже некому
                    r["error"] = json!("хаб перезапущен до ответа");
                }
                inner.reqs.insert(rid, r);
            }
        }
        Desk {
            root,
            inner: Mutex::new(inner),
            cond: Condvar::new(),
            scan_lock: Mutex::new(()),
        }
    }

    fn save(&self, g: &mut DeskInner) {
        let mut keep: Vec<Value> = g.reqs.values().cloned().collect();
        keep.sort_by_key(created);
        let skip = keep.len().saturating_sub(300);
        let keep: Vec<Value> = keep.into_iter().skip(skip).collect();
        g.reqs = keep
            .iter()
            .map(|r| (crate::util::str_or_empty(r.get("rid")), r.clone()))
            .collect();
        let _ = std::fs::create_dir_all(&self.root);
        let _ = bf_store::write_json(
            &self.root.join("requests.json"),
            &json!({"requests": keep}),
            bf_store::Layout::Indent(1),
            false,
        );
    }

    fn dir(&self, agent: &str, sub: &str) -> PathBuf {
        let d = self.root.join(agent).join(sub);
        let _ = std::fs::create_dir_all(&d);
        d
    }

    pub fn create(
        &self,
        agent: &Value,
        kind: &str,
        system: &str,
        user: &str,
        meta: &Value,
    ) -> String {
        let rid = format!(
            "sky-{}-{}",
            chrono::Local::now().format("%Y%m%d-%H%M%S"),
            crate::util::token_hex(3)
        );
        let aid = super::s(agent, "id");
        let wait_min = agent
            .pointer("/desk/wait_min")
            .and_then(Value::as_i64)
            .unwrap_or(30);
        let mut r = json!({"rid": rid, "agent": aid, "agent_name": agent.get("name"), "kind": kind, "status": "pending",
            "created": now_iso(), "deadline": now() + (wait_min * 60) as f64, "system": system, "task": user,
            "answer": "", "by": "", "error": ""});
        if let Some(m) = meta.as_object() {
            for (k, v) in m {
                if !k.starts_with('_') {
                    r[k.as_str()] = v.clone();
                }
            }
        }
        let mut g = lock(&self.inner);
        let _ = std::fs::create_dir_all(&self.root);
        let readme = self.root.join("README.md");
        if !readme.exists() {
            let _ = std::fs::write(&readme, super::table_str("desk_readme"));
        }
        let origin = crate::util::str_or_empty(r.get("origin"));
        let text = format!(
            "# Задача {rid}\n\n- агент: {aid} ({})\n- вид: {kind} — {}\n- от: {}\n- создана: {}\n- ждём ответ: {wait_min} мин\n\
- ответ записать в: {aid}/done/{rid}.md\n\n## Роль\n\n{system}\n\n## Задача\n\n{user}\n",
            super::s(agent, "name"),
            super::kind_name(kind),
            if origin.is_empty() { "кластер" } else { &origin },
            created(&r)
        );
        let _ = std::fs::write(self.dir(aid, "pending").join(format!("{rid}.md")), text);
        self.dir(aid, "done");
        g.reqs.insert(rid.clone(), r);
        self.save(&mut g);
        rid
    }

    fn cleanup_files(&self, r: &Value) {
        let (rid, agent) = (super::s(r, "rid"), super::s(r, "agent"));
        for sub in ["pending", "done"] {
            for name in [format!("{rid}.md"), format!("{rid}.md.tmp")] {
                let _ = std::fs::remove_file(self.root.join(agent).join(sub).join(name));
            }
        }
    }

    fn change(&self, rid: &str, need: &[&str], f: impl FnOnce(&mut Value), cleanup: bool) -> bool {
        let mut g = lock(&self.inner);
        let Some(r) = g.reqs.get_mut(rid) else {
            return false;
        };
        if !need.contains(&super::s(r, "status")) {
            return false;
        }
        f(r);
        let r = r.clone();
        if cleanup {
            self.cleanup_files(&r);
        }
        self.save(&mut g);
        self.cond.notify_all();
        true
    }

    pub fn answer(&self, rid: &str, content: &str, by: &str) -> bool {
        self.change(
            rid,
            &["pending", "claimed"],
            |r| {
                let by = if by.is_empty() {
                    super::s(r, "by").to_string()
                } else {
                    by.to_string()
                };
                r["status"] = json!("answered");
                r["answer"] = json!(content);
                r["by"] = json!(by);
                r["answered"] = json!(now_iso());
            },
            true,
        )
    }

    pub fn claim(&self, rid: &str, by: &str) -> bool {
        self.change(
            rid,
            &["pending"],
            |r| {
                r["status"] = json!("claimed");
                r["by"] = json!(by);
                r["claimed"] = json!(now_iso());
            },
            false,
        )
    }

    pub fn close(&self, rid: &str, status: &str, error: &str) -> bool {
        self.change(
            rid,
            &["pending", "claimed"],
            |r| {
                r["status"] = json!(status);
                r["error"] = json!(error);
            },
            true,
        )
    }

    pub fn get(&self, rid: &str) -> Option<Value> {
        lock(&self.inner).reqs.get(rid).cloned()
    }

    pub fn list(&self, agent: Option<&str>, open_only: bool) -> Vec<Value> {
        let mut out: Vec<Value> = lock(&self.inner)
            .reqs
            .values()
            .filter(|r| {
                agent.is_none_or(|a| super::s(r, "agent") == a) && (!open_only || is_open(r))
            })
            .cloned()
            .collect();
        out.sort_by_key(created);
        if !open_only {
            out.reverse();
        }
        out
    }

    /// Ответы файлом: done/<rid>.md, размер которого не менялся с прошлого прохода.
    pub fn scan(&self) {
        let _g = lock(&self.scan_lock);
        let open: Vec<Value> = lock(&self.inner)
            .reqs
            .values()
            .filter(|r| is_open(r))
            .cloned()
            .collect();
        for r in open {
            let rid = super::s(&r, "rid").to_string();
            let p = self
                .root
                .join(super::s(&r, "agent"))
                .join("done")
                .join(format!("{rid}.md"));
            let Ok(md) = std::fs::metadata(&p) else {
                continue;
            };
            let size = md.len();
            let same = lock(&self.inner).sizes.get(&rid) == Some(&size);
            if same && size > 0 {
                let Ok(raw) = std::fs::read(&p) else { continue };
                let Ok(text) = String::from_utf8(raw) else {
                    continue;
                };
                let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
                lock(&self.inner).sizes.remove(&rid);
                self.answer(&rid, text.trim(), "файл");
            } else {
                lock(&self.inner).sizes.insert(rid, size);
            }
        }
    }

    /// Ждать ответа (или срока, или отмены задачи). -> итоговая запись.
    pub fn wait(&self, rid: &str, cancelled: &dyn Fn() -> bool) -> Option<Value> {
        loop {
            let deadline = {
                let g = lock(&self.inner);
                let r = g.reqs.get(rid)?;
                let deadline = crate::util::float_or0(r.get("deadline"));
                let g = if is_open(r) && now() < deadline {
                    self.cond
                        .wait_timeout(g, Duration::from_secs(1))
                        .map(|x| x.0)
                        .unwrap_or_else(|e| e.into_inner().0)
                } else {
                    g
                };
                let r = g.reqs.get(rid)?;
                if !is_open(r) {
                    return Some(r.clone());
                }
                deadline
            };
            if cancelled() {
                self.close(rid, "cancelled", "задача остановлена");
                return self.get(rid);
            }
            if now() > deadline {
                self.close(rid, "expired", "агент не ответил в срок");
                return self.get(rid);
            }
            self.scan();
        }
    }
}
