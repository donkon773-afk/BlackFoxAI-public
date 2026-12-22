//! Рабочая память функциональной сети (cognitive/store.py; ADR §10): таблицы в `cognitive.redb` (bf-db) и
//! файлы артефактов. Строки держатся в памяти (объёмы малы), изменения пишутся в базу одной транзакцией в конце
//! операции ([`Store::flush`]). Точки сохранения ([`Store::begin`]/[`Store::rollback`]) повторяют SAVEPOINT
//! Python: ошибка вложенной части откатывает только её записи.
//!
//! Публикация артефакта: атомарно записать файл, затем зарегистрировать запись. Артефакт неизменяем: тот же
//! alias с другими байтами — конфликт.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bf_db::Read;
use serde_json::{json, Map, Value};

use super::contracts::{cerr, check_logical_path, dumps_sorted, sha256_hex, CResult, CogError};

pub const TABLES: [&str; 8] = [
    "requests",
    "tasks",
    "attempts",
    "artifacts",
    "checks",
    "inbox",
    "events",
    "resource_leases",
];
/// Колонки, которые Python хранит строкой JSON: в Rust — сами значения.
const JSON_COLS: [&str; 4] = ["depends_on", "requirement_ids", "input_refs", "limits"];

pub fn k2(a: &str, b: &str) -> String {
    format!("{a}\u{1}{b}")
}

type Undo = (&'static str, String, Option<Value>);

pub struct Store {
    db: bf_db::Db,
    data_dir: PathBuf,
    t: BTreeMap<&'static str, BTreeMap<String, Value>>,
    dirty: BTreeSet<(&'static str, String)>,
    next_event: i64,
    next_n: i64,
    journal: Vec<Undo>,
    sps: Vec<(usize, i64, i64)>,
}

fn table_name(t: &str) -> Option<&'static str> {
    TABLES.iter().find(|x| **x == t).copied()
}

fn row_key(table: &str, r: &Map<String, Value>) -> Option<String> {
    let s = |k: &str| match r.get(k) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    Some(match table {
        "requests" => s("request_id")?,
        "tasks" => k2(&s("request_id")?, &s("task_id")?),
        "attempts" => k2(&s("request_id")?, &s("attempt_id")?),
        "artifacts" => k2(&s("request_id")?, &s("alias")?),
        "checks" => k2(&s("request_id")?, &s("check_alias")?),
        "inbox" => format!(
            "{}\u{1}{}\u{1}{}\u{1}{}",
            s("session")?,
            s("sender")?,
            s("recipient")?,
            bf_db::ikey(r.get("seq")?.as_i64()?)
        ),
        "events" => bf_db::ikey(r.get("id")?.as_i64()?),
        "resource_leases" => s("resource_group")?,
        _ => return None,
    })
}

impl Store {
    /// Открыть `<dir>/cognitive.redb`; при первом открытии перенести строки прежней `cognitive.db` (Python).
    pub fn open(dir: &Path, artifacts: &Path) -> Result<Store, String> {
        std::fs::create_dir_all(artifacts).map_err(|e| e.to_string())?;
        let path = dir.join("cognitive.redb");
        let old = dir.join("cognitive.db");
        // перенос атомарный (bf_db::migrate): сбой посреди него не оставляет пустую cognitive.redb
        bf_db::migrate::import_once(&path, &old, |db| {
            let tables = bf_db::sqlite::read_all(&old)?;
            db.write(|w| {
                for (name, rows) in tables {
                    let Some(tn) = table_name(&name) else {
                        continue;
                    };
                    for mut r in rows {
                        let rowid = r.remove("_rowid");
                        for c in JSON_COLS {
                            if let Some(Value::String(s)) = r.get(c) {
                                let v = serde_json::from_str(s).unwrap_or(Value::Null);
                                r.insert(c.into(), v);
                            }
                        }
                        if tn == "requests" || tn == "attempts" {
                            r.insert("_n".into(), rowid.unwrap_or(Value::from(0)));
                        }
                        let Some(k) = row_key(tn, &r) else { continue };
                        w.put(tn, &k, &Value::Object(r))?;
                    }
                }
                Ok(())
            })
        })
        .map_err(|e| {
            format!("Не удалось перенести прежнюю базу функциональной сети (cognitive.db): {e}")
        })?;
        let db = bf_db::Db::open(&path).map_err(|e| e.to_string())?;
        let data_dir = artifacts.canonicalize().map_err(|e| e.to_string())?;
        let mut st = Store {
            db,
            data_dir,
            t: TABLES.iter().map(|n| (*n, BTreeMap::new())).collect(),
            dirty: BTreeSet::new(),
            next_event: 1,
            next_n: 1,
            journal: vec![],
            sps: vec![],
        };
        let all = st
            .db
            .read(|r| {
                let mut out = vec![];
                for n in TABLES {
                    out.push((n, r.scan(n)?));
                }
                Ok(out)
            })
            .map_err(|e| e.to_string())?;
        for (n, rows) in all {
            st.t.insert(n, rows.into_iter().collect());
        }
        st.next_event = st.t["events"]
            .keys()
            .filter_map(|k| bf_db::key_id(k))
            .max()
            .unwrap_or(0)
            + 1;
        st.next_n = ["requests", "attempts"]
            .iter()
            .flat_map(|t| st.t[t].values())
            .filter_map(|r| r.get("_n").and_then(Value::as_i64))
            .max()
            .unwrap_or(0)
            + 1;
        Ok(st)
    }

    // ---- таблицы
    pub fn get(&self, table: &'static str, key: &str) -> Option<&Value> {
        self.t[table].get(key)
    }

    pub fn rows(&self, table: &'static str) -> impl Iterator<Item = &Value> {
        self.t[table].values()
    }

    pub fn prefix<'a>(&'a self, table: &'static str, p: &str) -> Vec<&'a Value> {
        let lo = format!("{p}\u{1}");
        let hi = format!("{p}\u{2}");
        self.t[table].range(lo..hi).map(|(_, v)| v).collect()
    }

    pub fn put(&mut self, table: &'static str, key: &str, v: Value) {
        let old = self.t.get_mut(table).unwrap().insert(key.to_string(), v);
        if !self.sps.is_empty() {
            self.journal.push((table, key.to_string(), old));
        }
        self.dirty.insert((table, key.to_string()));
    }

    pub fn del(&mut self, table: &'static str, key: &str) {
        let old = self.t.get_mut(table).unwrap().remove(key);
        if old.is_some() {
            if !self.sps.is_empty() {
                self.journal.push((table, key.to_string(), old));
            }
            self.dirty.insert((table, key.to_string()));
        }
    }

    /// Изменить поля строки (UPDATE ... SET).
    pub fn set(&mut self, table: &'static str, key: &str, fields: &[(&str, Value)]) {
        let Some(mut row) = self.get(table, key).cloned() else {
            return;
        };
        for (k, v) in fields {
            row[*k] = v.clone();
        }
        self.put(table, key, row);
    }

    /// Порядковый номер вставки (rowid) для ORDER BY с равными временами.
    pub fn next_n(&mut self) -> i64 {
        let n = self.next_n;
        self.next_n += 1;
        n
    }

    pub fn log(&mut self, request_id: Option<&str>, ts_ms: i64, kind: &str, detail: Value) {
        let id = self.next_event;
        self.next_event += 1;
        let row = json!({"id": id, "request_id": request_id, "ts_ms": ts_ms, "kind": kind,
                         "detail": dumps_sorted(&detail)});
        self.put("events", &bf_db::ikey(id), row);
    }

    // ---- точки сохранения
    pub fn begin(&mut self) {
        self.sps
            .push((self.journal.len(), self.next_event, self.next_n));
    }

    pub fn commit(&mut self) {
        self.sps.pop();
        if self.sps.is_empty() {
            self.journal.clear();
        }
    }

    pub fn rollback(&mut self) {
        let Some((len, ev, n)) = self.sps.pop() else {
            return;
        };
        while self.journal.len() > len {
            let (table, key, old) = self.journal.pop().unwrap();
            let t = self.t.get_mut(table).unwrap();
            match old {
                Some(v) => {
                    t.insert(key, v);
                }
                None => {
                    t.remove(&key);
                }
            }
        }
        self.next_event = ev;
        self.next_n = n;
        if self.sps.is_empty() {
            self.journal.clear();
        }
    }

    /// Записать изменённые строки в базу одной транзакцией.
    pub fn flush(&mut self) -> Result<(), String> {
        if self.dirty.is_empty() {
            return Ok(());
        }
        let dirty = std::mem::take(&mut self.dirty);
        let t = &self.t;
        let r = self.db.write(|w| {
            for (table, key) in &dirty {
                match t[table].get(key) {
                    Some(v) => w.put(table, key, v)?,
                    None => {
                        w.del(table, key)?;
                    }
                }
            }
            Ok(())
        });
        if let Err(e) = r {
            self.dirty.extend(dirty);
            return Err(e.to_string());
        }
        Ok(())
    }

    // ---- артефакты
    fn file(&self, path: &str) -> CResult<PathBuf> {
        check_logical_path(path)?;
        Ok(self.data_dir.join(path))
    }

    fn path_key(path: &str) -> String {
        let parts: Vec<&str> = path.split('/').collect();
        let alias = parts
            .get(2)
            .map(|a| a.strip_suffix(".json").unwrap_or(a))
            .unwrap_or("");
        k2(parts.get(1).copied().unwrap_or(""), alias)
    }

    /// Атомарная запись байтов. Зарегистрированный артефакт неизменяем.
    pub fn write_artifact_file(&self, path: &str, data: &[u8]) -> CResult<()> {
        let f = self.file(path)?;
        let reg = self
            .get("artifacts", &Self::path_key(path))
            .filter(|r| r.get("path").and_then(Value::as_str) == Some(path));
        if let Some(reg) = reg {
            if reg.get("sha256").and_then(Value::as_str) != Some(&sha256_hex(data)) {
                return cerr("artifact is immutable: different bytes for a registered path");
            }
            if std::fs::read(&f).is_ok_and(|b| b == data) {
                return Ok(());
            }
        }
        let io = |e: std::io::Error| CogError::Other(e.to_string());
        if let Some(p) = f.parent() {
            std::fs::create_dir_all(p).map_err(io)?;
        }
        let tmp = f.with_file_name(format!(
            "{}.tmp{}.{}",
            f.file_name().unwrap_or_default().to_string_lossy(),
            std::process::id(),
            crate::util::token_hex(4)
        ));
        {
            use std::io::Write;
            let mut fh = std::fs::File::create(&tmp).map_err(io)?;
            fh.write_all(data).map_err(io)?;
            fh.sync_all().map_err(io)?;
        }
        std::fs::rename(&tmp, &f).map_err(io)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register_artifact(
        &mut self,
        rid: &str,
        alias: &str,
        path: &str,
        data: &[u8],
        schema: &str,
        ts_ms: i64,
        source_task: Option<&str>,
        source_attempt: Option<&str>,
        fingerprint: Option<&str>,
    ) -> CResult<String> {
        let sha = sha256_hex(data);
        let key = k2(rid, alias);
        if let Some(row) = self.get("artifacts", &key) {
            if row.get("sha256").and_then(Value::as_str) != Some(&sha)
                || row.get("path").and_then(Value::as_str) != Some(path)
            {
                return cerr(format!("alias {alias} reused for different content"));
            }
            return Ok(sha);
        }
        self.put(
            "artifacts",
            &key,
            json!({"request_id": rid, "alias": alias, "path": path, "sha256": sha, "schema": schema,
                   "source_task": source_task, "source_attempt": source_attempt, "fingerprint": fingerprint,
                   "created_ms": ts_ms}),
        );
        Ok(sha)
    }

    pub fn artifact(&self, rid: &str, alias: &str) -> Option<&Value> {
        self.get("artifacts", &k2(rid, alias))
    }

    /// Доверенное чтение для адаптеров хаба. Сверяет байты с зарегистрированным хэшем.
    pub fn artifact_bytes(&self, rid: &str, alias: &str) -> CResult<Vec<u8>> {
        let Some(row) = self.artifact(rid, alias) else {
            return Err(CogError::Other(format!("KeyError: '{alias}'")));
        };
        let path = row.get("path").and_then(Value::as_str).unwrap_or("");
        let data = std::fs::read(self.file(path)?).map_err(|e| CogError::Other(e.to_string()))?;
        if Some(sha256_hex(&data).as_str()) != row.get("sha256").and_then(Value::as_str) {
            return cerr(format!(
                "artifact {alias} bytes do not match registered sha256"
            ));
        }
        Ok(data)
    }

    /// Чтение от имени пользователя: только владелец запроса.
    pub fn read_artifact(&self, rid: &str, alias: &str, owner: &str) -> CResult<Value> {
        let req = self.get("requests", rid);
        if req.and_then(|r| r.get("owner")).and_then(Value::as_str) != Some(owner) {
            return Err(CogError::Permission(
                "artifact belongs to another owner".into(),
            ));
        }
        serde_json::from_slice(&self.artifact_bytes(rid, alias)?)
            .map_err(|e| CogError::Other(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn savepoints_and_persistence() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::open(d.path(), &d.path().join("artifacts")).unwrap();
        s.put(
            "requests",
            "Q1",
            json!({"request_id": "Q1", "status": "running"}),
        );
        s.begin();
        s.set("requests", "Q1", &[("status", json!("done"))]);
        s.log(Some("Q1"), 1, "x", json!({"b": 1, "a": 2}));
        s.rollback();
        assert_eq!(s.get("requests", "Q1").unwrap()["status"], "running");
        assert!(s.t["events"].is_empty());
        s.log(Some("Q1"), 1, "x", json!({"b": 1, "a": 2}));
        s.flush().unwrap();
        drop(s);
        let s = Store::open(d.path(), &d.path().join("artifacts")).unwrap();
        assert_eq!(s.get("requests", "Q1").unwrap()["status"], "running");
        let ev = s.rows("events").next().unwrap();
        assert_eq!(ev["detail"], "{\"a\": 2, \"b\": 1}");
        assert_eq!(s.next_event, 2);
    }
}
