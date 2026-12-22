//! Хранилище Студии (studio_core.StudioStore + таблицы studio_queue.TurnQueue) на bf-db вместо `studio.sqlite3`.
//!
//! Таблицы — по именам SQL-таблиц Python. Строка — JSON-объект с колонками SQL; поле `body` хранится разобранным
//! объектом, а не строкой. Составные ключи склеиваются символом `\u{1}`.
//! - `projects`: id; `chats`: id; `items`: `<чат>\1<ikey(rowid)>` (порядок создания), индекс `item_ix`: `<чат>\1<id>` -> rowid;
//! - `artifacts`: id; `artifact_versions`: `<артефакт>\1<ikey(версия)>`; `settings`: владелец;
//! - `project_checks`, `check_runs`: id; `skill_history`: `<скилл>\1<ревизия>` (studio_extensions.py);
//! - очередь: `turn_jobs` (`ikey(seq)`, индекс `job_ix`: id -> seq), `turn_attempts`, `turn_receipts`, `turn_pauses`,
//!   `turn_effects`, `turn_events` (`ikey(cursor)`), `turn_notes`, `turn_decisions`, `turn_plans`.
//!
//! Первый запуск при наличии прежнего `studio.sqlite3` переносит его строки одной транзакцией (brief_db).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bf_db::{ikey, key_id, Db, Read, Tx};
use serde_json::{json, Map, Value};

use super::{SErr, SResult};
use crate::util::now;

pub const SEP: char = '\u{1}';

pub fn k2(a: &str, b: &str) -> String {
    format!("{a}{SEP}{b}")
}

pub fn k3(a: &str, b: &str, c: &str) -> String {
    format!("{a}{SEP}{b}{SEP}{c}")
}

pub const ARTIFACT_KINDS: [&str; 5] = ["html", "svg", "markdown", "code", "text"];
pub const MAX_ARTIFACT: usize = 2_000_000;
const ARTIFACT_VERSIONS_KEEP: i64 = 30;

pub struct Store {
    pub db: Db,
    /// Python: self.lock — один пишущий поток на базу; чтение-проверка-запись внутри одной транзакции bf-db.
    pub lock: Mutex<()>,
}

pub fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Null) | None => String::new(),
        Some(o) => o.to_string(),
    }
}

fn f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

pub fn i(v: &Value, k: &str) -> i64 {
    v.get(k)
        .and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

fn body_obj(v: &Value) -> Map<String, Value> {
    v.get("body")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

pub(super) fn db_err(e: bf_db::DbError) -> SErr {
    match e {
        bf_db::DbError::Msg(m) => match serde_json::from_str::<Value>(&m) {
            Ok(v) if v.get("_studio").is_some() => SErr::new(
                &s(&v, "error"),
                v.get("status").and_then(Value::as_u64).unwrap_or(400) as u16,
            ),
            _ => SErr::storage(&m),
        },
        other => SErr::storage(&other.to_string()),
    }
}

/// Ошибка раздела изнутри транзакции: откат и тот же ответ.
pub fn txe(msg: &str, status: u16) -> bf_db::DbError {
    bf_db::DbError::msg(json!({"_studio": true, "error": msg, "status": status}).to_string())
}

fn sha256_hex(s: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(s.as_bytes()))
}

pub fn uid(n: usize) -> String {
    crate::util::uuid_hex()[..n].to_string()
}

impl Store {
    pub fn open(path: &Path) -> SResult<Store> {
        let redb = path.with_extension("redb");
        // перенос атомарный (bf_db::migrate): сбой посреди него не оставляет пустую studio.redb
        bf_db::migrate::import_once(&redb, path, |db| Self::import(db, path))
            .map_err(|e| SErr::new(&format!("Перенос базы Студии не удался: {e}"), 503))?;
        let db = Db::open(&redb).map_err(db_err)?;
        Ok(Store {
            db,
            lock: Mutex::new(()),
        })
    }

    pub fn write<R>(&self, f: impl FnOnce(&mut Tx<'_>) -> bf_db::Result<R>) -> SResult<R> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.db.write(f).map_err(db_err)
    }

    pub fn read<R>(&self, f: impl FnOnce(&bf_db::RTx<'_>) -> bf_db::Result<R>) -> SResult<R> {
        self.db.read(f).map_err(db_err)
    }

    /// Перенос `studio.sqlite3` Python-хаба (день переключения) в новую базу `db`. Ошибка — раздел не открывается.
    fn import(db: &Db, path: &Path) -> bf_db::Result<()> {
        let all = bf_db::sqlite::read_all(path)?;
        let rows = |t: &str| all.get(t).cloned().unwrap_or_default();
        let parse = |r: &Map<String, Value>, k: &str| -> Value {
            r.get(k)
                .and_then(Value::as_str)
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or(json!({}))
        };
        let obj = |r: &Map<String, Value>| Value::Object(r.clone());
        db.write(|w| {
            for r in rows("projects") {
                let mut v = obj(&r);
                v["body"] = parse(&r, "body");
                w.put("projects", &s(&v, "id"), &v)?;
            }
            for r in rows("chats") {
                let mut v = obj(&r);
                v["body"] = parse(&r, "body");
                w.put("chats", &s(&v, "id"), &v)?;
            }
            let mut top = 0;
            for r in rows("items") {
                let mut v = obj(&r);
                v["body"] = parse(&r, "body");
                let seq = i(&v, "_rowid");
                top = top.max(seq);
                v["seq"] = json!(seq);
                let cid = s(&v, "chat_id");
                w.put("items", &k2(&cid, &ikey(seq)), &v)?;
                w.put("item_ix", &k2(&cid, &s(&v, "id")), &json!(seq))?;
            }
            w.bump_id("items", top)?;
            for r in rows("artifacts") {
                let v = obj(&r);
                w.put("artifacts", &s(&v, "id"), &v)?;
            }
            for r in rows("artifact_versions") {
                let v = obj(&r);
                w.put(
                    "artifact_versions",
                    &k2(&s(&v, "artifact_id"), &ikey(i(&v, "version"))),
                    &v,
                )?;
            }
            for r in rows("settings") {
                w.put("settings", &s(&obj(&r), "owner"), &parse(&r, "body"))?;
            }
            let mut top = 0;
            for r in rows("turn_jobs") {
                let v = obj(&r);
                top = top.max(i(&v, "seq"));
                w.put("turn_jobs", &ikey(i(&v, "seq")), &v)?;
                w.put("job_ix", &s(&v, "id"), &json!(i(&v, "seq")))?;
            }
            w.bump_id("turn_jobs", top)?;
            for r in rows("turn_attempts") {
                w.put("turn_attempts", &s(&obj(&r), "id"), &obj(&r))?;
            }
            for r in rows("turn_receipts") {
                let v = obj(&r);
                w.put(
                    "turn_receipts",
                    &k3(&s(&v, "owner"), &s(&v, "chat"), &s(&v, "command")),
                    &v,
                )?;
            }
            for r in rows("turn_pauses") {
                w.put("turn_pauses", &s(&obj(&r), "chat"), &json!(true))?;
            }
            for r in rows("turn_effects") {
                w.put("turn_effects", &s(&obj(&r), "id"), &obj(&r))?;
            }
            let mut top = 0;
            for r in rows("turn_events") {
                let v = obj(&r);
                top = top.max(i(&v, "cursor"));
                w.put("turn_events", &ikey(i(&v, "cursor")), &v)?;
            }
            w.bump_id("turn_events", top)?;
            let mut top = 0;
            for r in rows("turn_notes") {
                let mut v = obj(&r);
                let n = i(&v, "_rowid");
                top = top.max(n);
                v["rowid"] = json!(n);
                w.put("turn_notes", &k2(&s(&v, "job"), &s(&v, "command")), &v)?;
            }
            w.bump_id("turn_notes", top)?;
            for r in rows("turn_decisions") {
                let v = obj(&r);
                w.put(
                    "turn_decisions",
                    &k3(&s(&v, "job"), &s(&v, "attempt"), &s(&v, "request")),
                    &v,
                )?;
            }
            for r in rows("turn_plans") {
                w.put("turn_plans", &s(&obj(&r), "job"), &obj(&r))?;
            }
            let mut top = 0;
            for r in rows("managed_audit") {
                let v = obj(&r);
                top = top.max(i(&v, "seq"));
                w.put("managed_audit", &ikey(i(&v, "seq")), &v)?;
            }
            w.bump_id("managed_audit", top)?;
            // проверки проекта и история скиллов (studio_extensions.Extensions)
            for t in ["project_checks", "check_runs"] {
                for r in rows(t) {
                    w.put(t, &s(&obj(&r), "id"), &obj(&r))?;
                }
            }
            for r in rows("skill_history") {
                let v = obj(&r);
                w.put("skill_history", &k2(&s(&v, "name"), &s(&v, "revision")), &v)?;
            }
            for (t, key) in [("managed_grants", "id"), ("studio_evidence", "turn")] {
                for r in rows(t) {
                    let v = obj(&r);
                    let k = if v.get(key).is_some() {
                        s(&v, key)
                    } else {
                        ikey(i(&v, "_rowid"))
                    };
                    w.put(t, &k, &v)?;
                }
            }
            Ok(())
        })
    }

    // ---- проекты ----
    fn project_of(row: &Value) -> Value {
        let mut out = body_obj(row);
        out.insert("id".into(), row["id"].clone());
        out.insert("created".into(), row["created"].clone());
        out.insert("updated".into(), row["updated"].clone());
        Value::Object(out)
    }

    pub fn projects(&self, owner: &str) -> SResult<Vec<Value>> {
        let mut rows: Vec<Value> = self
            .read(|r| r.scan("projects"))?
            .into_iter()
            .map(|(_, v)| v)
            .filter(|v| s(v, "owner") == owner)
            .collect();
        rows.sort_by(|a, b| f(b, "updated").total_cmp(&f(a, "updated")));
        Ok(rows.iter().map(Self::project_of).collect())
    }

    pub fn all_projects(&self) -> SResult<Vec<Value>> {
        Ok(self
            .read(|r| r.scan("projects"))?
            .into_iter()
            .map(|(_, v)| Self::project_of(&v))
            .collect())
    }

    pub fn project(&self, owner: &str, pid: &str) -> SResult<Value> {
        match self.read(|r| r.get("projects", pid))? {
            Some(v) if s(&v, "owner") == owner => Ok(Self::project_of(&v)),
            _ => Err(SErr::new("Проект не найден", 404)),
        }
    }

    fn forget_folder(w: &mut Tx<'_>, owner: &str, pid: &str) -> bf_db::Result<()> {
        for (k, mut v) in w.scan("chats")? {
            if s(&v, "project_id") == pid && s(&v, "owner") == owner {
                v["body"]["always_allow"] = json!([]);
                v["body"]["session_id"] = json!("");
                w.put("chats", &k, &v)?;
            }
        }
        Ok(())
    }

    pub fn project_save(
        &self,
        owner: &str,
        pid: &str,
        body: &Value,
        folder_changed: bool,
    ) -> SResult<Value> {
        let t = now();
        let pid = self.write(|w| {
            if !pid.is_empty() {
                let Some(mut row) = w.get("projects", pid)?.filter(|v| s(v, "owner") == owner)
                else {
                    return Err(txe("Проект не найден", 404));
                };
                row["body"] = body.clone();
                row["updated"] = json!(t);
                w.put("projects", pid, &row)?;
                if folder_changed {
                    Self::forget_folder(w, owner, pid)?;
                }
                Ok(pid.to_string())
            } else {
                let id = uid(12);
                w.put(
                    "projects",
                    &id,
                    &json!({"id": id, "owner": owner, "body": body, "created": t, "updated": t}),
                )?;
                Ok(id)
            }
        })?;
        self.project(owner, &pid)
    }

    pub fn projects_on_workspace(&self, ws_id: &str) -> SResult<Vec<String>> {
        Ok(self
            .all_projects()?
            .into_iter()
            .filter(|p| s(p, "ws_id") == ws_id)
            .map(|p| s(&p, "name"))
            .collect())
    }

    pub fn project_delete(&self, owner: &str, pid: &str) -> SResult<()> {
        self.write(|w| {
            if w.get("projects", pid)?
                .filter(|v| s(v, "owner") == owner)
                .is_none()
            {
                return Err(txe("Проект не найден", 404));
            }
            w.del("projects", pid)?;
            Self::forget_folder(w, owner, pid)?;
            super::extensions::drop_project(w, owner, pid)?;
            for (k, mut v) in w.scan("chats")? {
                if s(&v, "project_id") == pid && s(&v, "owner") == owner {
                    v["project_id"] = json!("");
                    w.put("chats", &k, &v)?;
                }
            }
            Ok(())
        })
    }

    // ---- чаты ----
    pub fn chat_of(row: &Value) -> Value {
        let mut out = body_obj(row);
        for k in ["id", "project_id", "title", "rev", "created", "updated"] {
            out.insert(k.into(), row[k].clone());
        }
        Value::Object(out)
    }

    fn chat_rows(r: &impl Read, owner: &str) -> bf_db::Result<Vec<Value>> {
        let mut rows: Vec<Value> = r
            .scan("chats")?
            .into_iter()
            .map(|(_, v)| v)
            .filter(|v| s(v, "owner") == owner)
            .collect();
        rows.sort_by(|a, b| f(b, "updated").total_cmp(&f(a, "updated")));
        Ok(rows)
    }

    pub fn chats(&self, owner: &str, limit: usize) -> SResult<Vec<Value>> {
        let rows = self.read(|r| Self::chat_rows(r, owner))?;
        Ok(rows.iter().take(limit).map(Self::chat_of).collect())
    }

    pub fn chat_row(&self, owner: &str, cid: &str) -> SResult<Option<Value>> {
        Ok(self
            .read(|r| r.get("chats", cid))?
            .filter(|v| s(v, "owner") == owner))
    }

    pub fn chat(&self, owner: &str, cid: &str) -> SResult<Value> {
        self.chat_row(owner, cid)?
            .map(|v| Self::chat_of(&v))
            .ok_or_else(|| SErr::new("Чат не найден", 404))
    }

    pub fn chat_create(
        &self,
        owner: &str,
        project_id: &str,
        title: &str,
        body: &Value,
    ) -> SResult<Value> {
        let cid = uid(12);
        let t = now();
        self.write(|w| {
            if !project_id.is_empty()
                && w.get("projects", project_id)?
                    .filter(|v| s(v, "owner") == owner)
                    .is_none()
            {
                return Err(txe("Проект не найден", 404));
            }
            w.put(
                "chats",
                &cid,
                &json!({"id": cid, "owner": owner, "project_id": project_id, "title": title, "body": body,
                    "rev": 0, "created": t, "updated": t}),
            )
        })?;
        self.chat(owner, &cid)
    }

    /// Поля тела сливаются с сохранённым значением в одной транзакции.
    pub fn chat_update(
        &self,
        owner: &str,
        cid: &str,
        title: Option<&str>,
        project_id: Option<&str>,
        fields: &Map<String, Value>,
    ) -> SResult<Value> {
        let t = now();
        let _members = fields
            .contains_key("participants")
            .then(super::access::lock);
        self.write(|w| {
            let Some(mut row) = w.get("chats", cid)?.filter(|v| s(v, "owner") == owner) else {
                return Err(txe("Чат не найден", 404));
            };
            let old = Value::Object(body_obj(&row));
            let mut body = body_obj(&row);
            for (k, v) in fields {
                body.insert(k.clone(), v.clone());
            }
            let new = Value::Object(body.clone());
            super::access::membership_changed(w, cid, &old, &new)?;
            row["body"] = Value::Object(body);
            if let Some(x) = title {
                row["title"] = json!(x);
            }
            if let Some(x) = project_id {
                row["project_id"] = json!(x);
            }
            row["updated"] = json!(t);
            w.put("chats", cid, &row)
        })?;
        self.chat(owner, cid)
    }

    pub fn chat_set(&self, owner: &str, cid: &str, fields: Value) -> SResult<Value> {
        let m = fields.as_object().cloned().unwrap_or_default();
        self.chat_update(owner, cid, None, None, &m)
    }

    /// Удаление чата с его лентой, артефактами и очередью (триггер erase_turn_queue).
    pub fn chat_delete(&self, owner: &str, cid: &str) -> SResult<()> {
        let _members = super::access::lock();
        self.write(|w| {
            if w.get("chats", cid)?
                .filter(|v| s(v, "owner") == owner)
                .is_none()
            {
                return Err(txe("Чат не найден", 404));
            }
            w.del("chats", cid)?;
            super::access::chat_deleted(w, cid)?;
            super::evidence::chat_deleted(w, cid)?;
            super::extensions::drop_chat(w, owner, cid)?;
            let pre = format!("{cid}{SEP}");
            for t in ["items", "item_ix"] {
                for (k, _) in w.scan_prefix(t, &pre)? {
                    w.del(t, &k)?;
                }
            }
            let arts: Vec<String> = w
                .scan("artifacts")?
                .into_iter()
                .filter(|(_, v)| s(v, "owner") == owner && s(v, "chat_id") == cid)
                .map(|(k, _)| k)
                .collect();
            for a in &arts {
                w.del("artifacts", a)?;
                for (k, _) in w.scan_prefix("artifact_versions", &format!("{a}{SEP}"))? {
                    w.del("artifact_versions", &k)?;
                }
            }
            let jobs: Vec<(String, String)> = w
                .scan("turn_jobs")?
                .into_iter()
                .filter(|(_, v)| s(v, "chat") == cid)
                .map(|(k, v)| (k, s(&v, "id")))
                .collect();
            for (k, jid) in &jobs {
                w.del_where("turn_effects", |_, v| s(v, "job") == *jid)?;
                w.del_where("turn_notes", |_, v| s(v, "job") == *jid)?;
                w.del_where("turn_attempts", |_, v| s(v, "job") == *jid)?;
                w.del_where("turn_decisions", |_, v| s(v, "job") == *jid)?;
                w.del("turn_plans", jid)?;
                w.del("turn_jobs", k)?;
                w.del("job_ix", jid)?;
            }
            w.del("turn_pauses", cid)?;
            w.del_where("turn_receipts", |_, v| s(v, "chat") == cid)?;
            w.del_where("turn_events", |_, v| s(v, "chat") == cid)?;
            Ok(())
        })
    }

    // ---- элементы чата ----
    /// Записать элемент (вставка или правка на месте). job_id — ход очереди: запись только у живой попытки.
    pub fn put_item(
        &self,
        cid: &str,
        iid: &str,
        turn: &str,
        kind: &str,
        body: &Value,
        job_id: &str,
    ) -> SResult<i64> {
        let t = now();
        self.write(|w| {
            if !job_id.is_empty() {
                let live = super::queue::job_by_id(w, job_id)?.is_some_and(|j| {
                    s(&j, "attempt") == turn
                        && ["starting", "running", "stopping"].contains(&s(&j, "state").as_str())
                });
                if !live {
                    return Err(txe("Попытка завершена", 409));
                }
            }
            let Some(mut chat) = w.get("chats", cid)? else {
                return Ok(0);
            };
            let rev = i(&chat, "rev") + 1;
            chat["rev"] = json!(rev);
            w.put("chats", cid, &chat)?;
            let ix = k2(cid, iid);
            match w.get("item_ix", &ix)?.and_then(|v| v.as_i64()) {
                Some(seq) => {
                    let key = k2(cid, &ikey(seq));
                    let mut row = w.get("items", &key)?.unwrap_or(json!({}));
                    row["rev"] = json!(rev);
                    row["body"] = body.clone();
                    row["turn"] = json!(turn);
                    w.put("items", &key, &row)?;
                }
                None => {
                    let seq = w.next_id("items")?;
                    w.put(
                        "items",
                        &k2(cid, &ikey(seq)),
                        &json!({"chat_id": cid, "id": iid, "rev": rev, "turn": turn, "kind": kind, "body": body, "at": t, "seq": seq}),
                    )?;
                    w.put("item_ix", &ix, &json!(seq))?;
                }
            }
            Ok(rev)
        })
    }

    fn chat_items(r: &impl Read, cid: &str) -> bf_db::Result<Vec<Value>> {
        Ok(r.scan_prefix("items", &format!("{cid}{SEP}"))?
            .into_iter()
            .map(|(_, v)| v)
            .collect())
    }

    pub fn item_row(&self, cid: &str, iid: &str) -> SResult<Option<Value>> {
        self.read(|r| {
            let Some(seq) = r.get("item_ix", &k2(cid, iid))?.and_then(|v| v.as_i64()) else {
                return Ok(None);
            };
            r.get("items", &k2(cid, &ikey(seq)))
        })
    }

    /// Убрать реплику пользователя `iid` и всё после неё. -> тело реплики с removed и seq.
    pub fn rewind(&self, owner: &str, cid: &str, iid: &str) -> SResult<Value> {
        let t = now();
        self.write(|w| {
            let Some(mut chat) = w.get("chats", cid)?.filter(|v| s(v, "owner") == owner) else {
                return Err(txe("Чат не найден", 404));
            };
            let seq = w.get("item_ix", &k2(cid, iid))?.and_then(|v| v.as_i64());
            let row = match seq {
                Some(q) => w.get("items", &k2(cid, &ikey(q)))?,
                None => None,
            };
            let Some(row) = row.filter(|r| s(r, "kind") == "user") else {
                return Err(txe("Вернуться можно только к своему сообщению", 400));
            };
            let seq = seq.unwrap_or(0);
            let mut gone = 0;
            for (k, v) in w.range(
                "items",
                Some(&k2(cid, &ikey(seq))),
                Some(&format!("{cid}\u{2}")),
            )? {
                w.del("items", &k)?;
                w.del("item_ix", &k2(cid, &s(&v, "id")))?;
                gone += 1;
            }
            chat["rev"] = json!(i(&chat, "rev") + 1);
            chat["updated"] = json!(t);
            w.put("chats", cid, &chat)?;
            let mut out = body_obj(&row);
            out.insert("removed".into(), json!(gone));
            out.insert("seq".into(), json!(seq));
            Ok(Value::Object(out))
        })
    }

    fn text_of(row: &Value) -> String {
        match row.pointer("/body/text") {
            Some(Value::String(t)) => t.clone(),
            None | Some(Value::Null) => String::new(),
            Some(o) => crate::util::py_str(o),
        }
    }

    pub fn user_lines(&self, owner: &str, chats: usize, budget: usize) -> SResult<(String, usize)> {
        self.read(|r| {
            let mut out: Vec<String> = vec![];
            let mut used = 0;
            for c in Self::chat_rows(r, owner)?.iter().take(chats) {
                let mut rows = Self::chat_items(r, &s(c, "id"))?;
                rows.retain(|x| s(x, "kind") == "user");
                rows.sort_by(|a, b| f(a, "at").total_cmp(&f(b, "at")));
                let lines: Vec<String> = rows
                    .iter()
                    .map(|x| Self::text_of(x).trim().to_string())
                    .filter(|t| !t.is_empty())
                    .map(|t| t.chars().take(1500).collect())
                    .collect();
                if lines.is_empty() {
                    continue;
                }
                let title = s(c, "title");
                let block = format!(
                    "## {}\n{}",
                    if title.is_empty() { "Чат" } else { &title },
                    lines
                        .iter()
                        .map(|x| format!("- {}", x.replace('\n', " ")))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                let n = block.chars().count();
                if used + n > budget {
                    break;
                }
                used += n;
                out.push(block);
            }
            let n = out.len();
            Ok((out.join("\n\n"), n))
        })
    }

    /// Поиск по названиям и репликам владельца (до 300 свежих чатов).
    pub fn search(&self, owner: &str, query: &str, limit: usize) -> SResult<Vec<Value>> {
        let low = super::casefold(query);
        let words: Vec<&str> = low.split_whitespace().take(8).collect();
        if words.is_empty() {
            return Ok(vec![]);
        }
        self.read(|r| {
            let mut out = vec![];
            for c in Self::chat_rows(r, owner)?.iter().take(300) {
                let title = s(c, "title");
                let tl = super::casefold(&title);
                if words.iter().all(|w| tl.contains(w)) {
                    out.push(json!({"chat_id": c["id"], "title": title, "project_id": c["project_id"], "where": "title", "snippet": title}));
                    if out.len() >= limit {
                        return Ok(out);
                    }
                    continue;
                }
                let mut rows = Self::chat_items(r, &s(c, "id"))?;
                rows.retain(|x| matches!(s(x, "kind").as_str(), "user" | "text"));
                rows.sort_by(|a, b| f(a, "at").total_cmp(&f(b, "at")));
                for row in rows {
                    let text = Self::text_of(&row);
                    let low: Vec<char> = super::casefold(&text).chars().collect();
                    let lows: String = low.iter().collect();
                    if words.iter().all(|w| lows.contains(w)) {
                        let at = lows
                            .find(words[0])
                            .map(|b| lows[..b].chars().count())
                            .unwrap_or(0);
                        let chars: Vec<char> = text.chars().collect();
                        let from = at.saturating_sub(60);
                        let to = (at + 140).min(chars.len());
                        let piece: String = chars[from.min(to)..to].iter().collect();
                        out.push(json!({"chat_id": c["id"], "title": title, "project_id": c["project_id"], "where": "text",
                            "snippet": format!("{}{}", if at > 60 { "…" } else { "" }, piece.replace('\n', " "))}));
                        break;
                    }
                }
                if out.len() >= limit {
                    break;
                }
            }
            Ok(out)
        })
    }

    fn item_out(r: &Value) -> Value {
        let mut out = body_obj(r);
        for k in ["id", "turn", "kind", "rev", "at", "seq"] {
            out.insert(k.into(), r[k].clone());
        }
        Value::Object(out)
    }

    /// Изменения ленты после ревизии `after`. -> (элементы, курсор).
    pub fn items(
        &self,
        owner: &str,
        cid: &str,
        after: &Value,
        limit: usize,
    ) -> SResult<(Vec<Value>, i64)> {
        let after = match after {
            Value::Number(n) if n.is_i64() && n.as_i64().unwrap_or(-1) >= 0 => {
                n.as_i64().unwrap_or(0)
            }
            Value::Number(n) if n.is_u64() => i64::MAX,
            _ => return Err(SErr::new("after: неотрицательное целое", 400)),
        };
        let (head, mut rows) = self.read(|r| {
            let Some(chat) = r.get("chats", cid)?.filter(|v| s(v, "owner") == owner) else {
                return Err(txe("Чат не найден", 404));
            };
            Ok((i(&chat, "rev"), Self::chat_items(r, cid)?))
        })?;
        rows.retain(|r| i(r, "rev") > after);
        rows.sort_by_key(|r| i(r, "rev"));
        let full = rows.len() >= limit;
        rows.truncate(limit);
        let mut out: Vec<Value> = rows.iter().map(Self::item_out).collect();
        let cursor = if full {
            out.last().map(|r| i(r, "rev")).unwrap_or(head)
        } else {
            head
        };
        if after == 0 {
            out.sort_by_key(|r| i(r, "seq"));
        }
        Ok((out, cursor))
    }

    /// Реплики и вызовы инструментов прошлых ходов после позиции `after`: [{seq, kind, text, author, body}].
    pub fn transcript(&self, cid: &str, turn: &str, after: i64) -> SResult<Vec<Value>> {
        let mut rows = self.read(|r| Self::chat_items(r, cid))?;
        rows.retain(|r| {
            s(r, "turn") != turn
                && i(r, "seq") > after
                && matches!(s(r, "kind").as_str(), "user" | "text" | "tool")
        });
        rows.sort_by(|a, b| {
            f(a, "at")
                .total_cmp(&f(b, "at"))
                .then(i(a, "seq").cmp(&i(b, "seq")))
        });
        let mut out = vec![];
        for row in rows {
            let body = row["body"].clone();
            let kind = s(&row, "kind");
            if kind == "tool" {
                out.push(json!({"seq": row["seq"], "kind": "tool", "text": "", "author": "", "body": body}));
                continue;
            }
            let text = Self::text_of(&row);
            if !text.is_empty() && s(&body, "status") != "hidden" {
                let cut = s(&body, "status") == "interrupted";
                out.push(json!({"seq": row["seq"], "kind": kind, "author": s(&body, "author_name"), "body": body,
                    "text": format!("{text}{}", if cut { "\n\n[ответ оборван, команды из него не выполнялись]" } else { "" })}));
            }
        }
        Ok(out)
    }

    /// Хаб перезапущен: идущие элементы завершить меткой «прервано».
    pub fn recover(&self) -> SResult<usize> {
        self.write(|w| {
            let mut fixed = 0;
            for (k, mut v) in w.scan("items")? {
                let st = s(&v["body"], "status");
                if st == "running" || st == "pending" {
                    let cid = s(&v, "chat_id");
                    let mut chat = w.get("chats", &cid)?;
                    let rev = chat.as_ref().map(|c| i(c, "rev") + 1).unwrap_or(0);
                    if let Some(c) = chat.as_mut() {
                        c["rev"] = json!(rev);
                        w.put("chats", &cid, c)?;
                    }
                    v["body"]["status"] = json!("interrupted");
                    v["rev"] = if chat.is_some() {
                        json!(rev)
                    } else {
                        Value::Null
                    };
                    w.put("items", &k, &v)?;
                    fixed += 1;
                }
            }
            Ok(fixed)
        })
    }

    // ---- артефакты ----
    fn artifact_of(r: &Value) -> Value {
        let mut out = Map::new();
        for k in [
            "id",
            "chat_id",
            "project_id",
            "title",
            "kind",
            "lang",
            "version",
            "updated",
        ] {
            out.insert(k.into(), r[k].clone());
        }
        Value::Object(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn artifact_put(
        &self,
        owner: &str,
        cid: &str,
        project_id: &str,
        title: &Value,
        kind: &str,
        content: &str,
        lang: &str,
    ) -> SResult<Value> {
        if !ARTIFACT_KINDS.contains(&kind) {
            return Err(SErr::new("Неизвестный тип артефакта", 400));
        }
        let n = content.chars().count();
        if n == 0 || n > MAX_ARTIFACT {
            return Err(SErr::new("Артефакт: от 1 символа до 2 млн символов", 400));
        }
        let title = super::text_field(title, "title", 120, false)?;
        let t = now();
        let sha = sha256_hex(content);
        self.write(|w| {
            let found = w.scan("artifacts")?.into_iter().map(|(_, v)| v).find(|v| {
                s(v, "owner") == owner && s(v, "chat_id") == cid && s(v, "title") == title
            });
            let (aid, version) = if let Some(mut row) = found {
                let aid = s(&row, "id");
                let cur = i(&row, "version");
                if let Some(same) = w.get("artifact_versions", &k2(&aid, &ikey(cur)))? {
                    if s(&same, "sha256") == sha {
                        return Ok(Self::artifact_of(&row));
                    }
                }
                row["version"] = json!(cur + 1);
                row["kind"] = json!(kind);
                row["lang"] = json!(lang);
                row["updated"] = json!(t);
                w.put("artifacts", &aid, &row)?;
                (aid, cur + 1)
            } else {
                let aid = uid(12);
                w.put(
                    "artifacts",
                    &aid,
                    &json!({"id": aid, "owner": owner, "chat_id": cid, "project_id": project_id, "title": title,
                        "kind": kind, "lang": lang, "version": 1, "updated": t}),
                )?;
                (aid, 1)
            };
            w.put(
                "artifact_versions",
                &k2(&aid, &ikey(version)),
                &json!({"artifact_id": aid, "version": version, "content": content, "sha256": sha, "at": t}),
            )?;
            for (k, v) in w.scan_prefix("artifact_versions", &format!("{aid}{SEP}"))? {
                if i(&v, "version") <= version - ARTIFACT_VERSIONS_KEEP {
                    w.del("artifact_versions", &k)?;
                }
            }
            let row = w.get("artifacts", &aid)?.unwrap_or(json!({}));
            Ok(Self::artifact_of(&row))
        })
    }

    pub fn artifacts(&self, owner: &str, cid: &str, project_id: &str) -> SResult<Vec<Value>> {
        let mut rows: Vec<Value> = self
            .read(|r| r.scan("artifacts"))?
            .into_iter()
            .map(|(_, v)| v)
            .filter(|v| {
                s(v, "owner") == owner
                    && (cid.is_empty() || s(v, "chat_id") == cid)
                    && (project_id.is_empty() || s(v, "project_id") == project_id)
            })
            .collect();
        rows.sort_by(|a, b| f(b, "updated").total_cmp(&f(a, "updated")));
        Ok(rows.iter().take(200).map(Self::artifact_of).collect())
    }

    pub fn artifact_get(&self, owner: &str, aid: &str, version: &Value) -> SResult<Value> {
        self.read(|r| {
            let Some(row) = r.get("artifacts", aid)?.filter(|v| s(v, "owner") == owner) else {
                return Err(txe("Артефакт не найден", 404));
            };
            let ver = match version {
                Value::Null => Some(i(&row, "version")),
                Value::String(x) if x.is_empty() => Some(i(&row, "version")),
                Value::Number(n) if n.as_f64() == Some(0.0) => Some(i(&row, "version")),
                Value::Number(n) => n.as_i64(),
                _ => None,
            };
            let body = match ver {
                Some(v) => r.get("artifact_versions", &k2(aid, &ikey(v)))?,
                None => None,
            };
            let Some(body) = body else {
                return Err(txe("Версия не найдена", 404));
            };
            let mut versions: Vec<Value> = r
                .scan_prefix("artifact_versions", &format!("{aid}{SEP}"))?
                .into_iter()
                .map(
                    |(_, v)| json!({"version": v["version"], "sha256": v["sha256"], "at": v["at"]}),
                )
                .collect();
            versions.reverse();
            let mut out = Self::artifact_of(&row);
            out["content"] = body["content"].clone();
            out["shown"] = json!(ver);
            out["sha256"] = body["sha256"].clone();
            out["versions"] = json!(versions);
            Ok(out)
        })
    }

    pub fn artifact_delete(&self, owner: &str, aid: &str) -> SResult<()> {
        self.write(|w| {
            if w.get("artifacts", aid)?
                .filter(|v| s(v, "owner") == owner)
                .is_none()
            {
                return Err(txe("Артефакт не найден", 404));
            }
            w.del("artifacts", aid)?;
            for (k, _) in w.scan_prefix("artifact_versions", &format!("{aid}{SEP}"))? {
                w.del("artifact_versions", &k)?;
            }
            Ok(())
        })
    }

    // ---- настройки ----
    pub fn settings(&self, owner: &str) -> SResult<Map<String, Value>> {
        Ok(self
            .read(|r| r.get("settings", owner))?
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default())
    }

    pub fn settings_save(&self, owner: &str, body: &Value) -> SResult<Value> {
        self.write(|w| w.put("settings", owner, body))?;
        Ok(body.clone())
    }

    /// Есть ли в базе проект на папке реестра «Кода» (code_mgr: удалять занятую папку нельзя).
    pub fn uses_workspace(path: &Path, ws_id: &str) -> bool {
        let Ok(db) = Db::open(path) else {
            return true;
        };
        db.read(|r| r.scan("projects"))
            .map(|rows| rows.iter().any(|(_, v)| s(&v["body"], "ws_id") == ws_id))
            .unwrap_or(true)
    }
}

pub fn redb_path(root: &Path) -> PathBuf {
    root.join("studio.redb")
}

#[allow(dead_code)]
pub fn seq_of(key: &str) -> i64 {
    key.rsplit(SEP).next().and_then(key_id).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Перенос настоящей базы, созданной Python-хабом (StudioStore + TurnQueue). Путь к копии — в
    /// BF_STUDIO_SQLITE_FIXTURE (база создаётся скриптом во временной папке); без переменной тест пропускается.
    #[test]
    fn import_python_studio_base() {
        let Ok(src) = std::env::var("BF_STUDIO_SQLITE_FIXTURE") else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("bf-studio-import-{}", uid(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("studio.sqlite3");
        std::fs::copy(&src, &db).unwrap();
        let before = std::fs::read(&db).unwrap();
        let store = Store::open(&db).expect("импорт");
        assert_eq!(
            std::fs::read(&db).unwrap(),
            before,
            "старый файл не меняется"
        );
        let projects = store.projects("super").unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(s(&projects[0], "instructions"), "инструкции");
        assert_eq!(store.projects_on_workspace("w_abc123").unwrap().len(), 1);
        let chats = store.chats("super", 300).unwrap();
        assert_eq!(chats.len(), 1);
        let cid = s(&chats[0], "id");
        assert_eq!(chats[0]["participants"][0]["engine"], "node:x");
        assert!(store.chat("super", &cid).is_ok());
        assert_eq!(store.chats("client:abc", 300).unwrap().len(), 1);
        let (items, _) = store.items("super", &cid, &json!(0), 400).unwrap();
        assert_eq!(items.len(), 5);
        assert!(items.iter().all(|it| it.to_string().contains("реплика")));
        let arts = store.artifacts("super", &cid, "").unwrap();
        assert_eq!(arts.len(), 1);
        let art = store
            .artifact_get("super", &s(&arts[0], "id"), &Value::Null)
            .unwrap();
        assert_eq!(art["version"], 2);
        assert_eq!(
            s(
                &store
                    .settings("super")
                    .unwrap()
                    .into_iter()
                    .collect::<Value>(),
                "mode"
            ),
            "chat"
        );
        let jobs = store
            .read(|r| super::super::queue::chat_jobs(r, &cid))
            .unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(s(&jobs[0], "state"), "queued");
        // повторное открытие берёт уже перенесённую базу
        drop(store);
        assert!(Store::open(&db).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
