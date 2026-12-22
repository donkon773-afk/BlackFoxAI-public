//! Чаты (hub_parts/12_threads.py, chat_quota.py, проверки полей чата из 13_plans.py).
//!
//! Чат — объект JSON как в threads.json: хаб хранит его как есть и знает только свои поля. Чужие записи
//! уходят в `foreign` и пишутся обратно без изменений.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::app::{is_super_admin_role, App};
use crate::security::clip_name;
use crate::util::{now_iso, random_bytes, truthy};

pub const MAX_CHAT_VALUE: usize = 256 * 1024;
pub const MAX_CHAT_TEXT: usize = 300;
pub const MAX_MESSAGE_CHARS: usize = 1_000_000;
pub const MAX_HISTORY_TURNS: i64 = 50;
pub const MAX_COUNCIL_NODES: usize = 64;
pub const MAX_COUNCIL_ROUNDS: f64 = 16.0;
pub const MAX_PLAN_STAGES: usize = 64;
pub const MAX_STAGE_NODES: usize = 64;
pub const DETAIL_FIELDS: [&str; 4] = ["plan", "pipeline_plan", "council", "aml"];
const SUMMARY_FIELD_MAX: usize = 16 * 1024;
const SUMMARY_DETAIL_BUDGET: usize = 1024 * 1024;
const MIB: i64 = 1024 * 1024;
const BACKUP_EVERY: Duration = Duration::from_secs(600);

fn thread_defaults() -> Vec<(&'static str, Value)> {
    vec![
        ("owner_id", json!("")),
        ("owner_name", json!("")),
        ("visibility", json!("private")),
        ("llm_enabled", json!(true)),
        ("plan", Value::Null),
        ("no_roles", json!(false)),
        ("no_history", json!(false)),
        ("skill", json!("default")),
        ("council", Value::Null),
        ("lab", json!(false)),
        ("aml", Value::Null),
        ("title", json!("Новый чат")),
        ("created_at", json!("")),
        ("updated_at", json!("")),
    ]
}

/// Длина строки в символах, как `len()` Python.
pub fn chars(s: &str) -> usize {
    s.chars().count()
}

/// `value_cost`: размер значения в знаках JSON, обход останавливается на первом превышении `limit`.
pub fn value_cost(value: &Value, limit: usize) -> usize {
    let mut cost = 0usize;
    let mut stack: Vec<&Value> = vec![value];
    let mut keys: Vec<&str> = vec![];
    loop {
        if let Some(k) = keys.pop() {
            cost += chars(k) + 2;
        } else if let Some(item) = stack.pop() {
            match item {
                Value::String(s) => cost += chars(s) + 2,
                Value::Object(m) => {
                    cost += m.len() + 2;
                    if cost <= limit {
                        keys.extend(m.keys().map(|k| k.as_str()));
                        stack.extend(m.values());
                    }
                }
                Value::Array(a) => {
                    cost += a.len() + 2;
                    if cost <= limit {
                        stack.extend(a.iter());
                    }
                }
                _ => cost += 4,
            }
        } else {
            return cost;
        }
        if cost > limit {
            return cost;
        }
    }
}

/// `chatquota.text_size`: байты с запасом — не ASCII считается по 4 байта на символ.
fn text_size(s: &str) -> i64 {
    if s.is_ascii() {
        s.len() as i64
    } else {
        4 * chars(s) as i64
    }
}

/// `chatquota.size_of`: примерный объём значения на диске.
pub fn size_of(value: &Value) -> i64 {
    let mut total = 0i64;
    let mut stack: Vec<&Value> = vec![value];
    while let Some(item) = stack.pop() {
        total += 8;
        match item {
            Value::String(s) => total += text_size(s),
            Value::Object(m) => {
                for (k, v) in m {
                    total += 8 + text_size(k);
                    stack.push(v);
                }
            }
            Value::Array(a) => stack.extend(a.iter()),
            _ => {}
        }
    }
    total
}

/// `uuid.uuid4().hex[:10]`.
pub fn short_id() -> String {
    hex::encode(random_bytes(5))
}

pub fn now_hms() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

// ---------------------------------------------------------------------------
// Квоты (chat_quota.py)

const QUOTA_DEFAULTS: [(&str, i64); 8] = [
    ("chats_per_owner", 2000),
    ("chats_total", 20000),
    ("chat_mb", 64),
    ("owner_mb", 512),
    ("total_mb", 4096),
    ("chats_per_min", 120),
    ("messages_per_min", 600),
    ("list_size", 1000),
];

pub fn read_limits(section: Option<&Value>) -> HashMap<&'static str, i64> {
    let empty = Map::new();
    let section = section.and_then(|v| v.as_object()).unwrap_or(&empty);
    let mut out = HashMap::new();
    for (k, d) in QUOTA_DEFAULTS {
        let v = match section.get(k) {
            Some(Value::Number(n)) if n.is_i64() || n.is_u64() => {
                n.as_i64().filter(|x| *x >= 0).unwrap_or(d)
            }
            _ => d,
        };
        out.insert(k, v);
    }
    if out["list_size"] == 0 {
        out.insert("list_size", 1000);
    }
    out
}

/// `chatquota.validate`: проверка раздела при сохранении.
pub fn validate_limits(section: &Value) -> Result<(), String> {
    let m = section.as_object().ok_or("chat_limits: объект")?;
    for (k, v) in m {
        if !QUOTA_DEFAULTS.iter().any(|(n, _)| n == k) {
            return Err(format!(
                "chat_limits: неизвестное поле {}",
                k.chars().take(40).collect::<String>()
            ));
        }
        let floor = if k == "list_size" { 1 } else { 0 };
        let ok = matches!(v, Value::Number(n) if n.as_i64().is_some_and(|x| (floor..=1_000_000_000).contains(&x)));
        if !ok {
            return Err(format!("chat_limits.{k}: целое число от {floor}"));
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct Ledger {
    chats: HashMap<String, HashMap<String, i64>>,
    owner_of: HashMap<String, String>,
    owned: HashMap<String, i64>,
    spent: HashMap<String, i64>,
    total: i64,
}

impl Ledger {
    fn track(&mut self, tid: &str, owner: &str) {
        if let Some(prev) = self.owner_of.get(tid) {
            if prev == owner {
                return;
            }
            *self.owned.entry(prev.clone()).or_default() -= 1;
        }
        self.owner_of.insert(tid.into(), owner.into());
        *self.owned.entry(owner.into()).or_default() += 1;
    }

    fn charge(&mut self, tid: &str, payer: &str, delta: i64) {
        *self
            .chats
            .entry(tid.into())
            .or_default()
            .entry(payer.into())
            .or_default() += delta;
        *self.spent.entry(payer.into()).or_default() += delta;
        self.total += delta;
    }

    fn empty(&mut self, tid: &str) {
        if let Some(row) = self.chats.remove(tid) {
            for (payer, size) in row {
                *self.spent.entry(payer).or_default() -= size;
                self.total -= size;
            }
        }
    }

    fn forget(&mut self, tid: &str) {
        self.empty(tid);
        if let Some(o) = self.owner_of.remove(tid) {
            *self.owned.entry(o).or_default() -= 1;
        }
    }

    fn chat(&self, tid: &str) -> i64 {
        self.chats.get(tid).map(|r| r.values().sum()).unwrap_or(0)
    }
}

pub type Refusal = (u16, Value);

fn refusal(code: u16, quota: &str, text: String) -> Refusal {
    (code, json!({"error": text, "quota": quota}))
}

fn mb(size: i64) -> i64 {
    std::cmp::max(1, (size as f64 / MIB as f64).round() as i64)
}

fn refuse_volume(
    limits: &HashMap<&str, i64>,
    ledger: &Ledger,
    tid: Option<&str>,
    payer: &str,
    size: i64,
) -> Option<Refusal> {
    let chat_mb = limits["chat_mb"];
    if chat_mb > 0 {
        if let Some(tid) = tid {
            if ledger.chat(tid) + size > chat_mb * MIB {
                return Some(refusal(413, "chat_mb", format!("Чат заполнен: предел {chat_mb} МБ на чат. Начните новый чат, сообщения этого чата остаются на месте.")));
            }
        }
    }
    let owner_mb = limits["owner_mb"];
    let spent = ledger.spent.get(payer).copied().unwrap_or(0);
    if owner_mb > 0 && spent + size > owner_mb * MIB {
        return Some(refusal(413, "owner_mb", format!("Ваши сообщения заняли {} МБ при пределе {owner_mb} МБ. Удалите ненужные чаты или попросите супер-админа поднять chat_limits.owner_mb.", mb(spent))));
    }
    let total_mb = limits["total_mb"];
    if total_mb > 0 && ledger.total + size > total_mb * MIB {
        return Some(refusal(413, "total_mb", format!("На хабе достигнут общий предел объёма сообщений: {total_mb} МБ. Удалите ненужные чаты или попросите супер-админа поднять chat_limits.total_mb.")));
    }
    None
}

fn refuse_chat(
    limits: &HashMap<&str, i64>,
    ledger: &Ledger,
    owner: &str,
    chats_now: usize,
    size: i64,
) -> Option<Refusal> {
    let total = limits["chats_total"];
    if total > 0 && chats_now as i64 >= total {
        return Some(refusal(429, "chats_total", format!("На хабе достигнут общий предел чатов: {total}. Удалите ненужные чаты или попросите супер-админа поднять chat_limits.chats_total.")));
    }
    let per = limits["chats_per_owner"];
    let owned = ledger.owned.get(owner).copied().unwrap_or(0);
    if per > 0 && owned >= per {
        return Some(refusal(429, "chats_per_owner", format!("У вас уже {owned} чатов, это предел. Удалите ненужные чаты или попросите супер-админа поднять chat_limits.chats_per_owner.")));
    }
    refuse_volume(limits, ledger, None, owner, size)
}

/// `chatquota.Rate`: скользящее окно в минуту по ключу.
#[derive(Default)]
pub struct Rate {
    hits: Mutex<HashMap<(String, String), VecDeque<Instant>>>,
}

impl Rate {
    const WINDOW: Duration = Duration::from_secs(60);
    const MAX_KEYS: usize = 4096;

    pub fn wait(&self, key: (&str, &str), per_min: i64) -> i64 {
        if per_min <= 0 {
            return 0;
        }
        let now = Instant::now();
        let mut g = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        let k = (key.0.to_string(), key.1.to_string());
        if !g.contains_key(&k) && g.len() >= Self::MAX_KEYS {
            g.retain(|_, v| {
                v.back()
                    .is_some_and(|t| now.duration_since(*t) < Self::WINDOW)
            });
        }
        let hits = g.entry(k).or_default();
        while hits
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Self::WINDOW)
        {
            hits.pop_front();
        }
        if hits.len() as i64 >= per_min {
            let left = Self::WINDOW.saturating_sub(now.duration_since(hits[0]));
            return std::cmp::max(1, left.as_secs() as i64 + 1);
        }
        hits.push_back(now);
        0
    }

    pub fn refuse(&self, key: (&str, &str), per_min: i64, what: &str) -> Option<Refusal> {
        let wait = self.wait(key, per_min);
        if wait == 0 {
            return None;
        }
        let (code, mut body) = refusal(
            429,
            "rate",
            format!(
                "Слишком часто: не больше {per_min} {what} в минуту. Повторите через {wait} с."
            ),
        );
        body["retry_after"] = json!(wait);
        Some((code, body))
    }
}

// ---------------------------------------------------------------------------
// Хранилище

fn plain_message(m: &Value) -> bool {
    let Some(o) = m.as_object() else { return false };
    o.get("id").is_some_and(|v| v.is_string())
        && o.get("role").is_some_and(|v| v.is_string())
        && ["content", "error", "author_id", "author_ip", "ts"]
            .iter()
            .all(|k| matches!(o.get(*k), None | Some(Value::Null) | Some(Value::String(_))))
}

fn s<'a>(t: &'a Value, k: &str) -> &'a str {
    t.get(k).and_then(|v| v.as_str()).unwrap_or("")
}

fn payer(t: &Value, m: Option<&Value>) -> String {
    let who = m.map(|m| s(m, "author_id")).unwrap_or("");
    if !who.is_empty() {
        return who.into();
    }
    s(t, "owner_id").into()
}

#[derive(Default)]
pub struct Inner {
    pub threads: HashMap<String, Value>,
    pub order: Vec<String>,
    foreign: Vec<Value>,
    pub ledger: Ledger,
    dirty: bool,
}

impl Inner {
    fn mark(&mut self) {
        self.dirty = true;
    }

    fn recount(&mut self, tid: &str) {
        let Some(t) = self.threads.get(tid) else {
            return;
        };
        let p = payer(t, None);
        let detail = Value::Array(
            DETAIL_FIELDS
                .iter()
                .map(|k| t.get(*k).cloned().unwrap_or(Value::Null))
                .collect(),
        );
        let mut charges = vec![(p.clone(), size_of(&detail))];
        if let Some(Value::Array(msgs)) = t.get("messages") {
            for m in msgs {
                charges.push((payer(t, Some(m)), size_of(m)));
            }
        }
        self.ledger.track(tid, &p);
        self.ledger.empty(tid);
        for (who, size) in charges {
            self.ledger.charge(tid, &who, size);
        }
    }

    fn set_aside(&mut self, record: Value) {
        println!("[!] threads.json: запись чужой формы отложена в поле foreign");
        self.foreign.push(record);
        self.dirty = true;
    }

    fn adopt(&mut self, mut t: Value) {
        let id = match t.get("id") {
            Some(Value::String(s)) if !s.is_empty() && !self.threads.contains_key(s) => s.clone(),
            _ => return self.set_aside(t),
        };
        if !t.is_object() {
            return self.set_aside(t);
        }
        self.settle_messages(&mut t, &id);
        for (k, v) in thread_defaults() {
            if t.get(k).is_none() {
                t[k] = v;
            }
        }
        self.heal(&mut t);
        self.threads.insert(id.clone(), t);
        self.order.push(id.clone());
        self.recount(&id);
    }

    fn settle_messages(&mut self, t: &mut Value, id: &str) {
        let mut odd: Vec<Value> = match t.get("foreign_messages") {
            Some(Value::Array(a)) => a.clone(),
            _ => vec![],
        };
        let moved = odd.len();
        let msgs = match t.get_mut("messages").map(Value::take) {
            Some(Value::Array(a)) => {
                let (good, bad): (Vec<Value>, Vec<Value>) = a.into_iter().partition(plain_message);
                odd.extend(bad);
                good
            }
            None | Some(Value::Null) => vec![],
            Some(other) => {
                odd.push(other);
                vec![]
            }
        };
        let mut msgs = msgs;
        for m in msgs.iter_mut() {
            if s(m, "status") == "streaming" {
                m["status"] = json!("error");
                if !truthy(m.get("error")) {
                    m["error"] = json!("Сервер был перезапущен во время генерации");
                }
            }
            if m.get("content").is_none_or(Value::is_null) {
                m["content"] = json!("");
            }
        }
        t["messages"] = Value::Array(msgs);
        if !odd.is_empty() {
            let n = odd.len();
            t["foreign_messages"] = Value::Array(odd);
            if n > moved {
                println!(
                    "[!] чат {}: {} сообщений чужой формы отложено в foreign_messages",
                    id.chars().take(40).collect::<String>(),
                    n - moved
                );
                self.dirty = true;
            }
        }
    }

    fn heal(&mut self, t: &mut Value) {
        for k in DETAIL_FIELDS {
            if value_cost(t.get(k).unwrap_or(&Value::Null), MAX_CHAT_VALUE) > MAX_CHAT_VALUE {
                t[k] = Value::Null;
                self.dirty = true;
            }
        }
        for k in ["pinned", "no_roles", "no_history", "llm_enabled", "lab"] {
            if !t.get(k).is_some_and(Value::is_boolean) {
                t[k] = json!(truthy(t.get(k)));
                self.dirty = true;
            }
        }
        for (k, fb) in [
            ("title", "Новый чат"),
            ("mode", "single"),
            ("node", ""),
            ("gui_node", ""),
            ("skill", "default"),
            ("pipeline_protocol", "text"),
            ("visibility", "private"),
            ("created_at", ""),
            ("updated_at", ""),
        ] {
            match t.get(k) {
                None | Some(Value::Null) => {}
                Some(Value::String(v)) if chars(v) <= MAX_CHAT_TEXT => {}
                _ => {
                    t[k] = json!(fb);
                    self.dirty = true;
                }
            }
        }
        let on = clip_name(t.get("owner_name"));
        if t.get("owner_name") != Some(&json!(on)) {
            t["owner_name"] = json!(on);
            self.dirty = true;
        }
        if let Some(Value::Array(msgs)) = t.get_mut("messages") {
            for m in msgs {
                if truthy(m.get("author")) {
                    let a = clip_name(m.get("author"));
                    if m.get("author") != Some(&json!(a)) {
                        m["author"] = json!(a);
                        self.dirty = true;
                    }
                }
                if let Some(Value::Array(files)) = m.get_mut("files") {
                    for f in files {
                        if f.is_object() && truthy(f.get("owner_name")) {
                            let n = clip_name(f.get("owner_name"));
                            if f.get("owner_name") != Some(&json!(n)) {
                                f["owner_name"] = json!(n);
                                self.dirty = true;
                            }
                        }
                    }
                }
            }
        }
    }

    fn touch_order(&mut self, tid: &str) {
        if let Some(i) = self.order.iter().position(|x| x == tid) {
            self.order.remove(i);
        }
        self.order.insert(0, tid.into());
    }
}

pub struct ThreadStore {
    file: PathBuf,
    inner: Mutex<Inner>,
    save_lock: Mutex<Option<Instant>>,
    pub save_error: Mutex<String>,
    pub rate: Rate,
}

impl ThreadStore {
    pub fn load(data_dir: &Path) -> Result<ThreadStore, String> {
        let file = data_dir.join("threads.json");
        let mut inner = Inner::default();
        if file.exists() {
            let parsed = fs::read(&file).map_err(|e| e.to_string()).and_then(|b| {
                let b = b.strip_prefix(b"\xef\xbb\xbf".as_slice()).unwrap_or(&b);
                serde_json::from_slice::<Value>(b).map_err(|e| e.to_string())
            });
            let data = match parsed {
                Ok(Value::Object(m)) => m,
                _ => return Err("threads.json unreadable; restore a verified backup (data/threads.json.bak keeps a copy at most 10 min old) before starting the hub".into()),
            };
            inner.foreign = match data.get("foreign") {
                Some(Value::Array(a)) => a.clone(),
                None | Some(Value::Null) => vec![],
                Some(v) => vec![v.clone()],
            };
            let records = match data.get("threads") {
                Some(Value::Array(a)) => a.clone(),
                None | Some(Value::Null) => vec![],
                Some(v) => vec![v.clone()],
            };
            for t in records {
                inner.adopt(t);
            }
        }
        Ok(ThreadStore {
            file,
            inner: Mutex::new(inner),
            save_lock: Mutex::new(None),
            save_error: Mutex::new(String::new()),
            rate: Rate::default(),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Фоновая запись раз в 2 с, если были правки (`_flush_loop`).
    pub fn flush_if_dirty(&self) {
        if !self.lock().dirty {
            return;
        }
        if let Err(e) = self.save() {
            println!(
                "[!] threads save failed: {}",
                e.chars().take(300).collect::<String>()
            );
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let mut backup_at = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<String> = {
            let mut g = self.lock();
            g.dirty = false;
            g.order
                .iter()
                .filter(|i| g.threads.contains_key(*i))
                .cloned()
                .collect()
        };
        let res = self.write_file(&ids, &mut backup_at);
        match &res {
            Ok(()) => self.save_error.lock().unwrap().clear(),
            Err(e) => {
                self.lock().dirty = true;
                *self.save_error.lock().unwrap() = e.chars().take(200).collect();
            }
        }
        res
    }

    fn write_file(&self, ids: &[String], backup_at: &mut Option<Instant>) -> Result<(), String> {
        let tmp = self.file.with_extension("tmp");
        let mut f = std::io::BufWriter::new(fs::File::create(&tmp).map_err(|e| py_os_error(&e))?);
        let dumps = |v: &Value| bf_proto::pyjson::to_string(v).unwrap_or_else(|_| "null".into());
        let w = |f: &mut std::io::BufWriter<fs::File>, s: &str| {
            f.write_all(s.as_bytes()).map_err(|e| e.to_string())
        };
        w(&mut f, "{\"threads\": [")?;
        let mut comma = "";
        for tid in ids {
            // заголовок и сообщения берутся под замком по частям: запись большого файла не останавливает хаб
            let (head, n) = {
                let g = self.lock();
                let Some(t) = g.threads.get(tid) else {
                    continue;
                };
                let mut h = t.as_object().cloned().unwrap_or_default();
                h.shift_remove("messages");
                let n = t
                    .get("messages")
                    .and_then(|m| m.as_array())
                    .map_or(0, |a| a.len());
                (dumps(&Value::Object(h)), n)
            };
            let head = if head == "{}" {
                "{".to_string()
            } else {
                format!("{}, ", &head[..head.len() - 1])
            };
            w(&mut f, &format!("{comma}{head}\"messages\": ["))?;
            comma = ", ";
            let mut i = 0;
            while i < n {
                let chunk: Vec<String> = {
                    let g = self.lock();
                    let msgs = g
                        .threads
                        .get(tid)
                        .and_then(|t| t.get("messages"))
                        .and_then(|m| m.as_array());
                    match msgs {
                        Some(a) => a.iter().skip(i).take(64.min(n - i)).map(dumps).collect(),
                        None => vec![],
                    }
                };
                if chunk.is_empty() {
                    break;
                }
                for piece in &chunk {
                    w(&mut f, &format!("{}{piece}", if i > 0 { ", " } else { "" }))?;
                    i += 1;
                }
            }
            w(&mut f, "]}")?;
        }
        let foreign = dumps(&Value::Array(self.lock().foreign.clone()));
        w(
            &mut f,
            &format!(
                "], \"foreign\": {foreign}, \"saved_at\": {}}}",
                dumps(&json!(now_iso()))
            ),
        )?;
        let file = f.into_inner().map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        if backup_at.is_none_or(|t| t.elapsed() >= BACKUP_EVERY) && self.file.exists() {
            let bak = self.file.with_file_name("threads.json.bak");
            match fs::copy(&self.file, &bak) {
                Ok(_) => *backup_at = Some(Instant::now()),
                Err(e) => println!("[!] threads.json.bak не обновлён: {}", e.kind()),
            }
        }
        fs::rename(&tmp, &self.file).map_err(|e| e.to_string())
    }

    pub fn get(&self, tid: &str) -> Option<Value> {
        self.lock().threads.get(tid).cloned()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &self,
        title: &str,
        mode: &str,
        node: &str,
        owner_id: &str,
        owner_name: &str,
        visibility: &str,
        llm_enabled: bool,
        lab: bool,
        plan: Value,
        council: Value,
        aml: Value,
    ) -> Value {
        let mut g = self.lock();
        let tid = short_id();
        let t = json!({"id": tid, "title": title, "created_at": now_iso(), "updated_at": now_iso(), "mode": mode, "node": node,
            "pinned": false, "messages": [], "owner_id": owner_id, "owner_name": owner_name,
            "visibility": if visibility == "shared" { "shared" } else { "private" }, "llm_enabled": llm_enabled,
            "plan": plan, "pipeline_plan": null, "no_roles": false, "no_history": false, "skill": "default",
            "council": council, "lab": lab, "aml": aml});
        g.threads.insert(tid.clone(), t.clone());
        g.order.insert(0, tid.clone());
        g.recount(&tid);
        g.mark();
        t
    }

    pub fn rename(&self, tid: &str, title: &str) {
        let mut g = self.lock();
        if let Some(t) = g.threads.get_mut(tid) {
            let clipped: String = crate::security::py_strip(title).chars().take(120).collect();
            if !clipped.is_empty() {
                t["title"] = json!(clipped);
            }
            t["updated_at"] = json!(now_iso());
            g.mark();
        }
    }

    pub fn set_meta(&self, tid: &str, kw: Map<String, Value>) {
        const ALLOWED: [&str; 15] = [
            "mode",
            "node",
            "gui_node",
            "pipeline_protocol",
            "pipeline_plan",
            "pinned",
            "plan",
            "no_roles",
            "no_history",
            "skill",
            "owner_id",
            "owner_name",
            "visibility",
            "llm_enabled",
            "council",
        ];
        let mut g = self.lock();
        let Some(t) = g.threads.get_mut(tid) else {
            return;
        };
        let mut recount = false;
        for (k, v) in kw {
            if ALLOWED.contains(&k.as_str()) || k == "aml" {
                recount |= k == "owner_id" || DETAIL_FIELDS.contains(&k.as_str());
                t[k.as_str()] = v;
            }
        }
        if recount {
            g.recount(tid);
        }
        g.mark();
    }

    pub fn delete(&self, tid: &str) {
        let mut g = self.lock();
        g.threads.remove(tid);
        g.ledger.forget(tid);
        g.order.retain(|x| x != tid);
        g.mark();
    }

    pub fn clear(&self, tid: &str) {
        let mut g = self.lock();
        if let Some(t) = g.threads.get_mut(tid) {
            t["messages"] = json!([]);
            t["updated_at"] = json!(now_iso());
            g.recount(tid);
            g.mark();
        }
    }

    /// `add_message`: сообщение в конец чата; чат поднимается наверх списка. None — чата нет.
    pub fn add_message(&self, tid: &str, msg: Value) -> Option<Value> {
        self.add_message_as(tid, msg, None)
    }

    /// `add_message(tid, msg, actor)`: сообщение пользователя (не вмешательство) пишется в журнал аккаунта.
    pub fn add_message_as(
        &self,
        tid: &str,
        mut msg: Value,
        actor: Option<&Value>,
    ) -> Option<Value> {
        let mut g = self.lock();
        let t = g.threads.get_mut(tid)?;
        // BFCTL: результат инструмента или Sky наследует эпоху памяти ответа своей задачи
        if matches!(s(&msg, "role"), "tool" | "sky")
            && msg.get("memory_epoch").is_none()
            && msg.get("task_id").is_some_and(|v| !v.is_null())
        {
            let origin = t["messages"].as_array().and_then(|ms| {
                ms.iter()
                    .rev()
                    .filter(|x| x.get("task_id") == msg.get("task_id"))
                    .find_map(|x| {
                        if s(x, "role") == "user" && !truthy(x.get("steer")) {
                            Some(None)
                        } else if s(x, "role") == "assistant" && x.get("memory_epoch").is_some() {
                            Some(Some(x.clone()))
                        } else {
                            None
                        }
                    })
                    .flatten()
            });
            if let Some(o) = origin {
                msg["memory_epoch"] = o["memory_epoch"].clone();
                msg["memory_binding"] = o.get("memory_binding").cloned().unwrap_or(Value::Null);
            }
        }
        if msg.get("id").is_none() {
            msg["id"] = json!(short_id());
        }
        if msg.get("ts").is_none() {
            msg["ts"] = json!(now_iso());
        }
        if msg.get("time").is_none() {
            msg["time"] = json!(now_hms());
        }
        let msgs = t["messages"].as_array_mut()?;
        msgs.push(msg.clone());
        let users = msgs.iter().filter(|m| s(m, "role") == "user").count();
        let p = payer(t, Some(&msg));
        t["updated_at"] = json!(now_iso());
        if s(&msg, "role") == "user" && matches!(s(t, "title"), "Новый чат" | "") && users == 1
        {
            let text = s(&msg, "content")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let title: String = text.chars().take(48).collect();
            if !title.is_empty() {
                t["title"] = json!(title);
            }
        }
        g.ledger.charge(tid, &p, size_of(&msg));
        g.touch_order(tid);
        g.mark();
        drop(g);
        if matches!(s(&msg, "role"), "tool" | "assistant") {
            crate::term_console::touch(tid, s(&msg, "id"));
        }
        if s(&msg, "role") == "user" && !truthy(msg.get("steer")) {
            if let Some(app) = crate::app::global() {
                let r = format!("thread:{tid}:{}", s(&msg, "id"));
                crate::account_activity::account_chat(
                    &app,
                    actor,
                    "user",
                    "Чат",
                    Some(&r),
                    s(&msg, "content"),
                );
            }
        }
        Some(msg)
    }

    pub fn update_message(&self, tid: &str, mid: &str, fields: Map<String, Value>) {
        let mut g = self.lock();
        let Some(t) = g.threads.get_mut(tid) else {
            return;
        };
        let mut charge = None;
        let mut feed = false;
        let touched_content = fields.contains_key("content") || fields.contains_key("status");
        let (mut answer, mut origin): (Option<(Option<Value>, String)>, Option<String>) =
            (None, None);
        let owner = s(t, "owner_id").to_string();
        if let Some(msgs) = t.get_mut("messages").and_then(|m| m.as_array_mut()) {
            if let Some(m) = msgs.iter_mut().find(|m| s(m, "id") == mid) {
                let before = size_of(m);
                for (k, v) in fields {
                    m[k.as_str()] = v;
                }
                let who = if s(m, "author_id").is_empty() {
                    owner
                } else {
                    s(m, "author_id").to_string()
                };
                charge = Some((who, size_of(m) - before));
                feed = matches!(s(m, "role"), "tool" | "assistant");
                if matches!(s(m, "role"), "assistant" | "sky")
                    && matches!(s(m, "status"), "done" | "error" | "cancelled")
                    && truthy(m.get("content"))
                    && (touched_content)
                {
                    answer = Some((m.get("task_id").cloned(), s(m, "content").to_string()));
                }
            }
            if let Some((task, _)) = &answer {
                origin = msgs
                    .iter()
                    .rev()
                    .find(|o| {
                        o.get("task_id") == task.as_ref()
                            && s(o, "role") == "user"
                            && !truthy(o.get("steer"))
                    })
                    .map(|o| s(o, "id").to_string());
            }
        }
        t["updated_at"] = json!(now_iso());
        if let Some((who, d)) = charge {
            g.ledger.charge(tid, &who, d);
        }
        g.mark();
        drop(g);
        if feed {
            crate::term_console::touch(tid, mid);
        }
        if let (Some((_, text)), Some(oid)) = (answer, origin) {
            if let Some(app) = crate::app::global() {
                let actor =
                    crate::account_activity::actor_by_ref(&app, &format!("thread:{tid}:{oid}"));
                let r = format!("thread:{tid}:{mid}");
                crate::account_activity::account_chat(
                    &app,
                    actor.as_ref(),
                    "assistant",
                    "Чат",
                    Some(&r),
                    &text,
                );
            }
        }
    }

    pub fn delete_message(&self, tid: &str, mid: &str) {
        let mut g = self.lock();
        if let Some(t) = g.threads.get_mut(tid) {
            if let Some(a) = t.get_mut("messages").and_then(|m| m.as_array_mut()) {
                a.retain(|m| s(m, "id") != mid);
            }
            g.recount(tid);
            g.mark();
        }
    }

    /// `window`: id чатов страницы и сколько видно всего; закреплённые первыми.
    pub fn window(
        &self,
        allowed: impl Fn(&Value) -> bool,
        offset: usize,
        limit: usize,
    ) -> (Vec<String>, usize) {
        let g = self.lock();
        let seen: Vec<&Value> = g
            .order
            .iter()
            .filter_map(|i| g.threads.get(i))
            .filter(|t| allowed(t))
            .collect();
        let pinned = |t: &Value| truthy(t.get("pinned"));
        let ids: Vec<String> = seen
            .iter()
            .filter(|t| pinned(t))
            .chain(seen.iter().filter(|t| !pinned(t)))
            .map(|t| s(t, "id").to_string())
            .collect();
        let total = ids.len();
        (ids.into_iter().skip(offset).take(limit).collect(), total)
    }

    pub fn summaries(&self, ids: &[String]) -> Vec<Value> {
        let g = self.lock();
        let mut out = vec![];
        let mut budget = SUMMARY_DETAIL_BUDGET;
        for tid in ids {
            let Some(t) = g.threads.get(tid) else {
                continue;
            };
            let empty = vec![];
            let msgs = t
                .get("messages")
                .and_then(|m| m.as_array())
                .unwrap_or(&empty);
            let mut item = json!({"id": tid, "title": t.get("title"), "created_at": t.get("created_at"), "updated_at": t.get("updated_at"),
                "mode": t.get("mode").cloned().unwrap_or("single".into()), "node": t.get("node").cloned().unwrap_or("".into()),
                "gui_node": t.get("gui_node").cloned().unwrap_or("".into()), "pinned": t.get("pinned").cloned().unwrap_or(false.into()),
                "owner_id": t.get("owner_id").cloned().unwrap_or("".into()), "owner_name": t.get("owner_name").cloned().unwrap_or("".into()),
                "skill": t.get("skill").cloned().unwrap_or("default".into()), "visibility": t.get("visibility").cloned().unwrap_or("private".into()),
                "llm_enabled": t.get("llm_enabled").cloned().unwrap_or(true.into()), "no_roles": t.get("no_roles").cloned().unwrap_or(false.into()),
                "no_history": t.get("no_history").cloned().unwrap_or(false.into()), "lab": t.get("lab").cloned().unwrap_or(false.into()),
                "count": msgs.len()});
            let mut omitted = vec![];
            for k in DETAIL_FIELDS {
                let cap = SUMMARY_FIELD_MAX.min(budget);
                let mut v = t.get(k).cloned().unwrap_or(Value::Null);
                if !v.is_null() {
                    let cost = value_cost(&v, cap);
                    if cost > cap {
                        omitted.push(k);
                        v = Value::Null;
                    } else {
                        budget -= cost;
                    }
                }
                item[k] = v;
            }
            if !omitted.is_empty() {
                item["detail_omitted"] = json!(omitted);
            }
            item["pipeline_protocol"] =
                t.get("pipeline_protocol").cloned().unwrap_or("text".into());
            item["busy"] = json!(msgs
                .iter()
                .rev()
                .take(8)
                .any(|m| s(m, "status") == "streaming"));
            item["preview"] = json!(msgs
                .last()
                .map(|m| {
                    let c = s(m, "content");
                    let c = if c.is_empty() { s(m, "error") } else { c };
                    c.chars().take(80).collect::<String>()
                })
                .unwrap_or_default());
            out.push(item);
        }
        out.sort_by_key(|x| !truthy(x.get("pinned")));
        out
    }

    pub fn count(&self) -> usize {
        self.lock().threads.len()
    }
}

// ---------------------------------------------------------------------------
// Права и выдача

pub fn can_view(t: Option<&Value>, role: &str, user_id: &str) -> bool {
    let Some(t) = t else { return false };
    is_super_admin_role(Some(role))
        || s(t, "visibility") == "shared"
        || (!user_id.is_empty() && s(t, "owner_id") == user_id)
}

pub fn can_manage(t: Option<&Value>, role: &str, user_id: &str) -> bool {
    let Some(t) = t else { return false };
    is_super_admin_role(Some(role)) || (!user_id.is_empty() && s(t, "owner_id") == user_id)
}

/// `public_thread`: копия для зрителя без чужих идентификаторов.
pub fn public_thread(t: &Value, role: &str, user_id: &str, include_messages: bool) -> Value {
    let mut out = t.clone();
    let Some(o) = out.as_object_mut() else {
        return out;
    };
    o.shift_remove("foreign_messages");
    if let Some(Value::Array(msgs)) = o.get_mut("messages") {
        for m in msgs.iter_mut() {
            if let Some(f) = m.get_mut("files") {
                *f = match f.take() {
                    Value::Array(a) => {
                        Value::Array(a.into_iter().filter(Value::is_object).collect())
                    }
                    _ => json!([]),
                };
            }
        }
    }
    let vis = t
        .get("visibility")
        .and_then(|v| v.as_str())
        .unwrap_or("private");
    o.insert(
        "is_owner".into(),
        json!(!user_id.is_empty() && s(t, "owner_id") == user_id),
    );
    o.insert(
        "can_manage".into(),
        json!(can_manage(Some(t), role, user_id)),
    );
    o.insert("visible_to_super_admin".into(), json!(vis == "private"));
    if !is_super_admin_role(Some(role)) {
        o.shift_remove("owner_id");
        if let Some(Value::Array(msgs)) = o.get_mut("messages") {
            for m in msgs.iter_mut().filter_map(|m| m.as_object_mut()) {
                m.shift_remove("author_id");
                m.shift_remove("author_ip");
            }
        }
    }
    if !include_messages {
        o.shift_remove("messages");
    }
    out
}

pub fn chat_limits(app: &App) -> HashMap<&'static str, i64> {
    read_limits(app.cfg().settings.get("chat_limits"))
}

/// `thread_page`: сводки для /api/state и /api/threads.
pub fn page_at(app: &App, role: &str, user_id: &str, offset: usize, limit: Option<usize>) -> Value {
    let size = chat_limits(app)["list_size"] as usize;
    let store = &app.threads;
    let (ids, total) = store.window(
        |t| can_view(Some(t), role, user_id),
        offset,
        limit.map_or(size, |l| l.min(size)),
    );
    let list: Vec<Value> = store
        .summaries(&ids)
        .into_iter()
        .map(|sm| public_thread(&sm, role, user_id, false))
        .collect();
    let hidden = total.saturating_sub(offset + ids.len());
    json!({"threads": list, "threads_total": total, "threads_hidden": hidden})
}

pub fn page(app: &App, role: &str, user_id: &str) -> Value {
    page_at(app, role, user_id, 0, None)
}

pub fn volume_refusal(
    app: &App,
    tid: &str,
    role: &str,
    user_id: &str,
    size: i64,
) -> Option<Refusal> {
    if is_super_admin_role(Some(role)) {
        return None;
    }
    let limits = chat_limits(app);
    let g = app.threads.lock();
    refuse_volume(&limits, &g.ledger, Some(tid), user_id, size)
}

pub fn chat_refusal(app: &App, role: &str, user_id: &str, ip: &str, size: i64) -> Option<Refusal> {
    if is_super_admin_role(Some(role)) {
        return None;
    }
    let limits = chat_limits(app);
    let refused = {
        let g = app.threads.lock();
        refuse_chat(&limits, &g.ledger, user_id, g.threads.len(), size)
    };
    refused.or_else(|| {
        app.threads
            .rate
            .refuse(("chat", ip), limits["chats_per_min"], "новых чатов")
    })
}

pub fn message_refusal(
    app: &App,
    tid: &str,
    role: &str,
    user_id: &str,
    ip: &str,
    size: i64,
) -> Option<Refusal> {
    if is_super_admin_role(Some(role)) {
        return None;
    }
    volume_refusal(app, tid, role, user_id, size).or_else(|| {
        app.threads.rate.refuse(
            ("message", ip),
            chat_limits(app)["messages_per_min"],
            "сообщений",
        )
    })
}

/// `message_text`: текст сообщения без пробелов по краям.
pub fn message_text(v: Option<&Value>) -> Result<String, String> {
    match v {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => {
            if chars(s) > MAX_MESSAGE_CHARS {
                Err(format!(
                    "Сообщение длиннее {MAX_MESSAGE_CHARS} символов: приложите текст файлом"
                ))
            } else {
                Ok(crate::security::py_strip(s).to_string())
            }
        }
        _ => Err("Текст сообщения: строка".into()),
    }
}

/// `history_limit`: 0..=50 ходов.
pub fn history_limit(v: &Value) -> Result<i64, String> {
    let n = match v {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.trunc() as i64)
        }),
        Value::String(s) => crate::security::py_strip(s).parse::<i64>().ok(),
        _ => None,
    };
    n.map(|n| n.clamp(0, MAX_HISTORY_TURNS))
        .ok_or_else(|| "history_turns: число ходов".into())
}

// ---------------------------------------------------------------------------
// Поля плана и совета (13_plans.py)

fn plan_text(v: Option<&Value>) -> String {
    v.and_then(|v| v.as_str())
        .map(|s| crate::security::py_strip(s).to_string())
        .unwrap_or_default()
}

pub fn normalize_plan(plan: &Value, require_nodes: bool, nodes: &Map<String, Value>) -> Value {
    let mut stages = vec![];
    if let Some(Value::Array(raw)) = plan.get("stages") {
        for (i, st) in raw.iter().take(MAX_PLAN_STAGES).enumerate() {
            if !st.is_object() {
                continue;
            }
            let mut out_nodes = vec![];
            let mut seen = std::collections::HashSet::new();
            if let Some(Value::Array(ns)) = st.get("nodes") {
                for n in ns {
                    let n = if n.is_string() {
                        json!({"key": n})
                    } else {
                        n.clone()
                    };
                    if let Some(Value::String(key)) = n.get("key") {
                        if nodes.contains_key(key)
                            && !seen.contains(key)
                            && out_nodes.len() < MAX_STAGE_NODES
                        {
                            seen.insert(key.clone());
                            out_nodes.push(
                                json!({"key": key, "instruction": plan_text(n.get("instruction"))}),
                            );
                        }
                    }
                }
            }
            if !out_nodes.is_empty() || !require_nodes {
                let ctx = st
                    .get("context")
                    .and_then(|v| v.as_str())
                    .filter(|c| matches!(*c, "all" | "last" | "none"))
                    .unwrap_or("all");
                let name = plan_text(st.get("name"));
                stages.push(json!({"name": if name.is_empty() { format!("Этап {}", i + 1) } else { name },
                    "nodes": out_nodes, "instruction": plan_text(st.get("instruction")), "context": ctx}));
            }
        }
    }
    let mut common = String::new();
    if plan.is_object() {
        for k in ["common_plan", "overall_plan", "general_plan"] {
            if truthy(plan.get(k)) {
                common = plan_text(plan.get(k));
                break;
            }
        }
    }
    json!({"stages": stages, "common_plan": common})
}

fn opt_str_ok(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null) | Some(Value::String(_)))
}

fn checked_plan(plan: &Value, nodes: &Map<String, Value>) -> Result<Value, String> {
    if !plan.is_object() {
        return Err("План: объект".into());
    }
    let empty = json!([]);
    let stages = match plan.get("stages") {
        None | Some(Value::Null) => &empty,
        Some(v) => v,
    };
    let Some(stages) = stages.as_array().filter(|a| a.len() <= MAX_PLAN_STAGES) else {
        return Err(format!("План: не больше {MAX_PLAN_STAGES} этапов"));
    };
    if ["common_plan", "overall_plan", "general_plan"]
        .iter()
        .any(|k| !opt_str_ok(plan.get(*k)))
    {
        return Err("Общий план должен быть текстом".into());
    }
    for st in stages {
        if !st.is_object()
            || ["name", "instruction", "context"]
                .iter()
                .any(|k| !opt_str_ok(st.get(*k)))
        {
            return Err("Название и инструкции этапа должны быть текстом".into());
        }
        if !matches!(st.get("context"), None | Some(Value::Null))
            && !matches!(
                st.get("context").and_then(|v| v.as_str()),
                Some("" | "all" | "last" | "none")
            )
        {
            return Err("Недопустимый режим контекста этапа".into());
        }
        let ns = match st.get("nodes") {
            None | Some(Value::Null) => &empty,
            Some(v) => v,
        };
        let Some(ns) = ns.as_array().filter(|a| a.len() <= MAX_STAGE_NODES) else {
            return Err(format!("В этапе плана не больше {MAX_STAGE_NODES} узлов"));
        };
        for n in ns {
            let key = if n.is_object() { n.get("key") } else { Some(n) };
            if !opt_str_ok(key) || (n.is_object() && !opt_str_ok(n.get("instruction"))) {
                return Err("Узел этапа: ключ и инструкция — текст".into());
            }
        }
    }
    Ok(normalize_plan(plan, false, nodes))
}

pub fn normalize_council(c: &Value) -> Result<Value, String> {
    let Some(o) = c.as_object() else {
        return Err("council: объект".into());
    };
    let mut out = Map::new();
    match o.get("nodes") {
        None | Some(Value::Null) => {}
        Some(Value::Array(ns)) if ns.len() <= MAX_COUNCIL_NODES => {
            let mut keys: Vec<String> = vec![];
            for n in ns {
                let k = if n.is_object() { n.get("key") } else { Some(n) };
                match k {
                    Some(Value::String(k)) if chars(k) <= MAX_CHAT_TEXT => {
                        if !keys.contains(k) {
                            keys.push(k.clone());
                        }
                    }
                    _ => return Err("council.nodes: ключи узлов".into()),
                }
            }
            out.insert("nodes".into(), json!(keys));
        }
        _ => {
            return Err(format!(
                "council.nodes: список до {MAX_COUNCIL_NODES} узлов"
            ))
        }
    }
    match o.get("moderator") {
        None | Some(Value::Null) => {}
        Some(Value::String(m)) if chars(m) <= MAX_CHAT_TEXT => {
            out.insert("moderator".into(), json!(m));
        }
        _ => return Err("council.moderator: ключ узла".into()),
    }
    match o.get("rounds") {
        None | Some(Value::Null) => {}
        Some(Value::Number(n))
            if n.as_f64()
                .is_some_and(|r| (0.0..=MAX_COUNCIL_ROUNDS).contains(&r)) =>
        {
            out.insert("rounds".into(), json!(n.as_f64().unwrap().trunc() as i64));
        }
        _ => {
            return Err(format!(
                "council.rounds: число от 0 до {}",
                MAX_COUNCIL_ROUNDS as i64
            ))
        }
    }
    Ok(Value::Object(out))
}

const AML_DEFAULTS: &str = r#"{"format": "res_sum", "sum_chars": 400, "frame_max_tokens": 200, "retries": 1, "fallback": "prose",
 "moderator_input": "frames", "ttl_ms": 60000, "reasoning": "none", "numeric_reference": null, "fixed_drafts": null,
 "draft_chars": 8000, "critique_chars": 3000, "justify": "quote", "sum_guard": "drop"}"#;

fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if !(n.is_i64() || n.is_u64()) => bf_proto::pyjson::py_float_repr(f),
            _ => n.to_string(),
        },
        other => bf_proto::pyjson::to_string(other).unwrap_or_default(),
    }
}

fn bounded_number(v: &Value) -> bool {
    matches!(v, Value::Number(n) if n.as_f64().is_some_and(|f| f.is_finite() && f.abs() <= 1e15))
}

fn normalize_reference(raw: Option<&Value>) -> Option<Value> {
    let m = raw?.as_object()?;
    if !(1..=16).contains(&m.len()) {
        return None;
    }
    let mut out = Map::new();
    for (name, spec) in m {
        let ident = name
            .chars()
            .next()
            .is_some_and(|c| c == '_' || c.is_alphabetic())
            && name.chars().all(|c| c == '_' || c.is_alphanumeric());
        if !ident || chars(name) > 40 {
            return None;
        }
        let (value, tol) = match spec {
            Value::Number(_) => (spec.clone(), json!(0)),
            Value::Object(o)
                if o.contains_key("value")
                    && o.keys().all(|k| k == "value" || k == "tolerance") =>
            {
                (
                    o["value"].clone(),
                    o.get("tolerance").cloned().unwrap_or(json!(0)),
                )
            }
            _ => return None,
        };
        if !bounded_number(&value) || !bounded_number(&tol) || tol.as_f64().unwrap_or(0.0) < 0.0 {
            return None;
        }
        out.insert(name.clone(), json!({"value": value, "tolerance": tol}));
    }
    Some(Value::Object(out))
}

/// `aml_lab.normalize`: настройки test-lab с пределами.
pub fn normalize_aml(raw: &Value) -> Result<Value, String> {
    let Some(r) = raw.as_object() else {
        return Err("aml: объект".into());
    };
    let defaults: Map<String, Value> = serde_json::from_str(AML_DEFAULTS).unwrap();
    let mut s = defaults.clone();
    for (k, v) in r {
        if defaults.contains_key(k) && !v.is_null() && v != &json!("") {
            s.insert(k.clone(), v.clone());
        }
    }
    let pick = |s: &mut Map<String, Value>, k: &str, ok: &[&str]| {
        let good = s
            .get(k)
            .and_then(|v| v.as_str())
            .is_some_and(|v| ok.contains(&v));
        if !good {
            s.insert(k.into(), defaults[k].clone());
        }
    };
    pick(&mut s, "format", &["res_sum", "res"]);
    pick(&mut s, "fallback", &["prose", "skip"]);
    pick(&mut s, "moderator_input", &["frames", "decoded"]);
    pick(&mut s, "reasoning", &["none", "inherit"]);
    pick(&mut s, "justify", &["quote", "off"]);
    pick(&mut s, "sum_guard", &["drop", "flag", "off"]);
    for (k, lo, hi) in [
        ("sum_chars", 60, 1000),
        ("frame_max_tokens", 48, 800),
        ("retries", 0, 2),
        ("ttl_ms", 1000, 60000),
        ("draft_chars", 500, 20000),
        ("critique_chars", 100, 8000),
    ] {
        let text = py_str(&s[k]);
        let digits = text.strip_prefix('-').unwrap_or(&text);
        let v = if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
            text.parse::<i64>()
                .map(|x| x.clamp(lo, hi))
                .unwrap_or(if text.starts_with('-') { lo } else { hi })
        } else {
            defaults[k].as_i64().unwrap()
        };
        s.insert(k.into(), json!(v));
    }
    let mut fixed = Value::Null;
    if let Some(Value::Object(f)) = r.get("fixed_drafts") {
        let mut m = Map::new();
        for (k, v) in f {
            let key_ok = k.len() >= 2
                && k.len() <= 3
                && k.starts_with('D')
                && k[1..].chars().all(|c| c.is_ascii_digit());
            let text = if v.is_null() {
                String::new()
            } else {
                py_str(v)
            };
            let text = crate::security::py_strip(&text);
            if key_ok && truthy(Some(v)) && !text.is_empty() {
                m.insert(
                    k.clone(),
                    json!(text.chars().take(8000).collect::<String>()),
                );
            }
        }
        if !m.is_empty() {
            fixed = Value::Object(m);
        }
    }
    s.insert("fixed_drafts".into(), fixed);
    let raw_ref = r.get("numeric_reference").filter(|v| !v.is_null());
    let reference = normalize_reference(raw_ref);
    s.insert(
        "numeric_reference".into(),
        reference.clone().unwrap_or(Value::Null),
    );
    if (raw_ref.is_some() && reference.is_none())
        || (raw_ref.is_none() && truthy(r.get("numeric_reference_error")))
    {
        s.insert(
            "numeric_reference_error".into(),
            json!("некорректный числовой эталон"),
        );
    }
    Ok(Value::Object(s))
}

pub fn normalize_pipeline_plan(plan: &Value, nodes: &Map<String, Value>) -> Result<Value, String> {
    let stages = plan
        .get("stages")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() >= 2);
    let Some(stages) = stages else {
        return Err("Конвейеру нужны минимум два этапа".into());
    };
    if stages.len() > MAX_PLAN_STAGES {
        return Err(format!("Конвейер: не больше {MAX_PLAN_STAGES} этапов"));
    }
    if ["common_plan", "overall_plan", "general_plan"]
        .iter()
        .any(|k| plan.get(*k).is_some_and(|v| !v.is_string()))
    {
        return Err("Общий план конвейера должен быть текстом".into());
    }
    if stages.iter().any(|st| {
        st.get("nodes")
            .and_then(|v| v.as_array())
            .is_none_or(|a| a.len() != 1)
    }) {
        return Err("В каждом этапе конвейера должен быть ровно один узел".into());
    }
    for st in stages {
        let node = &st["nodes"][0];
        let key = if node.is_string() {
            Some(node)
        } else if node.is_object() {
            node.get("key")
        } else {
            None
        };
        match key {
            Some(Value::String(k)) if nodes.contains_key(k) => {}
            _ => return Err("В плане конвейера есть неизвестный узел".into()),
        }
        if ["name", "instruction", "context"]
            .iter()
            .any(|k| st.get(*k).is_some_and(|v| !v.is_string()))
            || (node.is_object() && node.get("instruction").is_some_and(|v| !v.is_string()))
        {
            return Err("Название и инструкции этапа должны быть текстом".into());
        }
        if !matches!(
            st.get("context").map_or(Some("all"), |v| v.as_str()),
            Some("all" | "last" | "none")
        ) {
            return Err("Недопустимый режим контекста этапа".into());
        }
    }
    let n = normalize_plan(plan, true, nodes);
    let ns = n["stages"].as_array().unwrap();
    if ns.len() != stages.len()
        || ns
            .iter()
            .any(|st| st["nodes"].as_array().map_or(0, |a| a.len()) != 1)
    {
        return Err("В плане конвейера есть неизвестный узел".into());
    }
    Ok(n)
}

/// `chat_fields`: присланные plan, pipeline_plan, council, aml после проверки.
pub fn chat_fields(body: &Value, nodes: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for k in DETAIL_FIELDS {
        let Some(v) = body.get(k) else { continue };
        if value_cost(v, MAX_CHAT_VALUE) > MAX_CHAT_VALUE {
            return Err(format!("{k}: значение больше {} КБ", MAX_CHAT_VALUE / 1024));
        }
        let value = if k == "pipeline_plan" {
            normalize_pipeline_plan(v, nodes)?
        } else if !truthy(Some(v)) {
            Value::Null
        } else {
            match k {
                "plan" => checked_plan(v, nodes)?,
                "council" => normalize_council(v)?,
                _ => normalize_aml(v)?,
            }
        };
        out.insert(k.into(), value);
    }
    Ok(out)
}

/// Текст ошибки ввода-вывода как в Python (`IsADirectoryError: …`): журнал и плашка администратора одинаковы.
pub fn py_os_error(e: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    let name = match e.kind() {
        K::IsADirectory => "IsADirectoryError",
        K::PermissionDenied => "PermissionError",
        K::NotFound => "FileNotFoundError",
        K::AlreadyExists => "FileExistsError",
        K::NotADirectory => "NotADirectoryError",
        _ => "OSError",
    };
    format!("{name}: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_and_size_match_python() {
        // значения посчитаны настоящими value_cost и chatquota.size_of
        let v = json!({"a": ["xy", 1, null], "б": "тест"});
        assert_eq!(value_cost(&v, 1 << 20), 33);
        assert_eq!(size_of(&json!("abc")), 11);
        assert_eq!(size_of(&json!("тест")), 8 + 16);
        assert_eq!(size_of(&json!({"a": 1})), 8 + 8 + 1 + 8);
    }

    #[test]
    fn limits_and_rate() {
        let l = read_limits(Some(&json!({"list_size": 0, "chat_mb": -1, "owner_mb": 5})));
        assert_eq!(l["list_size"], 1000);
        assert_eq!(l["chat_mb"], 64);
        assert_eq!(l["owner_mb"], 5);
        let r = Rate::default();
        assert_eq!(r.wait(("a", "b"), 2), 0);
        assert_eq!(r.wait(("a", "b"), 2), 0);
        assert!(r.wait(("a", "b"), 2) > 0);
    }
}
