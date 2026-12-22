//! bf-db — хранилище разделов Rust-хаба вместо SQLite (решение владельца 11.12.2026: чистый Rust, без C).
//!
//! Каждая база Python (`studio.sqlite3`, `memory.sqlite3`, `work.db`, …) становится одним файлом `*.redb`
//! в той же папке данных. Внутри — именованные таблицы: ключ — строка, значение — JSON-документ.
//! Строки SQL-таблицы с целым первичным ключом хранятся под ключом [`ikey`] (по порядку id), счётчик
//! AUTOINCREMENT — [`Tx::next_id`]. Транзакция записи атомарна: ошибка в замыкании — откат.
//!
//! Python-хаб эти файлы не читает: откат на Python после переключения теряет данные этих разделов,
//! накопленные Rust-хабом (принято владельцем). Выгрузка [`Db::dump`] — JSON всех таблиц для переноса.
//!
//! Полнотекстовый поиск вместо FTS5 — [`search`].

pub mod migrate;
pub mod search;
pub mod sqlite;
pub mod sqlite_write;

use std::path::{Path, PathBuf};

use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition, TableHandle};
use serde_json::{Map, Value};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("хранилище {0}: {1}")]
    Storage(String, String),
    #[error("{0}")]
    Msg(String),
}

pub type Result<T> = std::result::Result<T, DbError>;

impl DbError {
    /// Ошибка уровня раздела (проверка данных и т. п.): транзакция откатывается.
    pub fn msg(s: impl Into<String>) -> Self {
        DbError::Msg(s.into())
    }
}

fn st<E: std::fmt::Display>(path: &Path) -> impl Fn(E) -> DbError + '_ {
    move |e| {
        DbError::Storage(
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            e.to_string(),
        )
    }
}

type Def<'a> = TableDefinition<'a, &'static str, &'static [u8]>;

fn def(name: &str) -> Def<'_> {
    TableDefinition::new(name)
}

/// Служебная таблица: счётчики id и версия схемы.
const META: &str = "_meta";

/// Ключ строки с целым id: сортировка ключей = сортировка id (отрицательные — перед положительными).
pub fn ikey(id: i64) -> String {
    // сдвиг в беззнаковый диапазон сохраняет порядок
    format!("{:020}", (id as u64) ^ (1u64 << 63))
}

/// Обратно к id из ключа [`ikey`].
pub fn key_id(key: &str) -> Option<i64> {
    key.parse::<u64>().ok().map(|u| (u ^ (1u64 << 63)) as i64)
}

fn decode(raw: &[u8]) -> Value {
    serde_json::from_slice(raw).unwrap_or(Value::Null)
}

fn encode(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_else(|_| b"null".to_vec())
}

/// Открытая база раздела.
pub struct Db {
    db: redb::Database,
    path: PathBuf,
}

impl Db {
    /// Открыть (или создать) файл базы. Папка создаётся.
    pub fn open(path: impl AsRef<Path>) -> Result<Db> {
        let path = path.as_ref().to_path_buf();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(st(&path))?;
        }
        let db = redb::Database::create(&path).map_err(st(&path))?;
        Ok(Db { db, path })
    }

    /// Открыть (или создать) с пределом кэша страниц redb в байтах (по умолчанию у redb — 1 ГиБ на базу): перенос
    /// большой базы ([`migrate`]) пишет каждую страницу один раз, большой кэш ему только раздувает память.
    pub fn open_with_cache(path: impl AsRef<Path>, cache: usize) -> Result<Db> {
        let path = path.as_ref().to_path_buf();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(st(&path))?;
        }
        let db = redb::Builder::new()
            .set_cache_size(cache)
            .create(&path)
            .map_err(st(&path))?;
        Ok(Db { db, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Транзакция записи: `Ok` — фиксация на диске, `Err` — откат.
    pub fn write<R>(&self, f: impl FnOnce(&mut Tx<'_>) -> Result<R>) -> Result<R> {
        self.write_with(true, f)
    }

    /// Транзакция записи без сброса на диск (перенос во временную базу [`migrate`] по частям): фиксация видна
    /// следующим транзакциям, на диск попадает со следующей обычной [`Db::write`].
    pub fn write_unsynced<R>(&self, f: impl FnOnce(&mut Tx<'_>) -> Result<R>) -> Result<R> {
        self.write_with(false, f)
    }

    fn write_with<R>(&self, durable: bool, f: impl FnOnce(&mut Tx<'_>) -> Result<R>) -> Result<R> {
        let mut txn = self.db.begin_write().map_err(st(&self.path))?;
        if !durable {
            txn.set_durability(redb::Durability::None)
                .map_err(st(&self.path))?;
        }
        let mut tx = Tx {
            txn,
            path: &self.path,
        };
        match f(&mut tx) {
            Ok(r) => {
                tx.txn.commit().map_err(st(&self.path))?;
                Ok(r)
            }
            Err(e) => {
                let _ = tx.txn.abort();
                Err(e)
            }
        }
    }

    /// Транзакция чтения (снимок).
    pub fn read<R>(&self, f: impl FnOnce(&RTx<'_>) -> Result<R>) -> Result<R> {
        let txn = self.db.begin_read().map_err(st(&self.path))?;
        f(&RTx {
            txn,
            path: &self.path,
        })
    }

    /// Все таблицы целиком: {"таблица": {"ключ": документ}} — для выгрузки и переноса.
    pub fn dump(&self) -> Result<Value> {
        self.read(|r| {
            let mut out = Map::new();
            for t in r.tables()? {
                let rows: Map<String, Value> = r.scan(&t)?.into_iter().collect();
                out.insert(t, Value::Object(rows));
            }
            Ok(Value::Object(out))
        })
    }

    /// Загрузить выгрузку [`Db::dump`] (таблицы заменяются целиком).
    pub fn load(&self, dump: &Value) -> Result<()> {
        let Some(tables) = dump.as_object() else {
            return Err(DbError::msg("выгрузка: ожидался объект"));
        };
        self.write(|w| {
            for (t, rows) in tables {
                w.clear(t)?;
                if let Some(rows) = rows.as_object() {
                    for (k, v) in rows {
                        w.put(t, k, v)?;
                    }
                }
            }
            Ok(())
        })
    }
}

/// Чтение: общее для транзакций чтения и записи.
pub trait Read {
    fn get(&self, table: &str, key: &str) -> Result<Option<Value>>;
    /// Все строки таблицы по порядку ключей.
    fn scan(&self, table: &str) -> Result<Vec<(String, Value)>>;
    /// Строки с ключами в [from, to) по порядку; `None` — без границы.
    fn range(
        &self,
        table: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> Result<Vec<(String, Value)>>;
    /// Строки в обратном порядке ключей, не больше `limit` (последние сначала).
    fn scan_rev(&self, table: &str, limit: usize) -> Result<Vec<(String, Value)>>;
    /// Строки с ключами в [from, to) в обратном порядке, пока `f` возвращает `true` (страница большого журнала:
    /// читается только нужное, а не вся таблица).
    fn visit_rev(
        &self,
        table: &str,
        from: Option<&str>,
        to: Option<&str>,
        f: &mut dyn FnMut(&str, Value) -> bool,
    ) -> Result<()>;
    fn count(&self, table: &str) -> Result<u64>;
    fn tables(&self) -> Result<Vec<String>>;

    /// Строки, ключ которых начинается с `prefix`.
    fn scan_prefix(&self, table: &str, prefix: &str) -> Result<Vec<(String, Value)>> {
        let mut end = prefix.to_string();
        end.push(char::MAX);
        self.range(table, Some(prefix), Some(&end))
    }

    fn get_id(&self, table: &str, id: i64) -> Result<Option<Value>> {
        self.get(table, &ikey(id))
    }

    /// Значение служебной записи (версия схемы и т. п.).
    fn meta(&self, key: &str) -> Result<Option<Value>> {
        self.get(META, key)
    }
}

macro_rules! read_impl {
    ($t:ty) => {
        impl Read for $t {
            fn get(&self, table: &str, key: &str) -> Result<Option<Value>> {
                let Some(t) = self.open(table)? else {
                    return Ok(None);
                };
                let g = t.get(key).map_err(st(self.path))?;
                Ok(g.map(|v| decode(v.value())))
            }

            fn scan(&self, table: &str) -> Result<Vec<(String, Value)>> {
                self.range(table, None, None)
            }

            fn range(
                &self,
                table: &str,
                from: Option<&str>,
                to: Option<&str>,
            ) -> Result<Vec<(String, Value)>> {
                let Some(t) = self.open(table)? else {
                    return Ok(vec![]);
                };
                use std::ops::Bound;
                let lo = from.map_or(Bound::Unbounded, Bound::Included);
                let hi = to.map_or(Bound::Unbounded, Bound::Excluded);
                let it = t.range((lo, hi)).map_err(st(self.path))?;
                let mut out = vec![];
                for item in it {
                    let (k, v) = item.map_err(st(self.path))?;
                    out.push((k.value().to_string(), decode(v.value())));
                }
                Ok(out)
            }

            fn scan_rev(&self, table: &str, limit: usize) -> Result<Vec<(String, Value)>> {
                let Some(t) = self.open(table)? else {
                    return Ok(vec![]);
                };
                let it = t.range(..).map_err(st(self.path))?;
                let mut out = vec![];
                for item in it.rev().take(limit) {
                    let (k, v) = item.map_err(st(self.path))?;
                    out.push((k.value().to_string(), decode(v.value())));
                }
                Ok(out)
            }

            fn visit_rev(
                &self,
                table: &str,
                from: Option<&str>,
                to: Option<&str>,
                f: &mut dyn FnMut(&str, Value) -> bool,
            ) -> Result<()> {
                let Some(t) = self.open(table)? else {
                    return Ok(());
                };
                use std::ops::Bound;
                let lo = from.map_or(Bound::Unbounded, Bound::Included);
                let hi = to.map_or(Bound::Unbounded, Bound::Excluded);
                let it = t.range((lo, hi)).map_err(st(self.path))?;
                for item in it.rev() {
                    let (k, v) = item.map_err(st(self.path))?;
                    if !f(k.value(), decode(v.value())) {
                        break;
                    }
                }
                Ok(())
            }

            fn count(&self, table: &str) -> Result<u64> {
                match self.open(table)? {
                    Some(t) => t.len().map_err(st(self.path)),
                    None => Ok(0),
                }
            }

            fn tables(&self) -> Result<Vec<String>> {
                let it = self.txn.list_tables().map_err(st(self.path))?;
                Ok(it
                    .map(|h| h.name().to_string())
                    .filter(|n| n != META)
                    .collect())
            }
        }
    };
}

/// Транзакция чтения.
pub struct RTx<'a> {
    txn: redb::ReadTransaction,
    path: &'a Path,
}

impl RTx<'_> {
    fn open(
        &self,
        table: &str,
    ) -> Result<Option<redb::ReadOnlyTable<&'static str, &'static [u8]>>> {
        match self.txn.open_table(def(table)) {
            Ok(t) => Ok(Some(t)),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(None),
            Err(e) => Err(st(self.path)(e)),
        }
    }
}

read_impl!(RTx<'_>);

/// Транзакция записи.
pub struct Tx<'a> {
    txn: redb::WriteTransaction,
    path: &'a Path,
}

impl Tx<'_> {
    fn open(&self, table: &str) -> Result<Option<redb::Table<'_, &'static str, &'static [u8]>>> {
        self.txn
            .open_table(def(table))
            .map(Some)
            .map_err(st(self.path))
    }

    fn table(&self, table: &str) -> Result<redb::Table<'_, &'static str, &'static [u8]>> {
        self.txn.open_table(def(table)).map_err(st(self.path))
    }

    /// Записать (заменить) документ.
    pub fn put(&mut self, table: &str, key: &str, v: &Value) -> Result<()> {
        let bytes = encode(v);
        self.table(table)?
            .insert(key, bytes.as_slice())
            .map_err(st(self.path))?;
        Ok(())
    }

    pub fn put_id(&mut self, table: &str, id: i64, v: &Value) -> Result<()> {
        self.put(table, &ikey(id), v)
    }

    /// Удалить; `true`, если строка была.
    pub fn del(&mut self, table: &str, key: &str) -> Result<bool> {
        let mut t = self.table(table)?;
        let r = t.remove(key).map_err(st(self.path))?;
        Ok(r.is_some())
    }

    pub fn del_id(&mut self, table: &str, id: i64) -> Result<bool> {
        self.del(table, &ikey(id))
    }

    /// Удалить строки, для которых `pred` истинно; -> сколько удалено.
    pub fn del_where(&mut self, table: &str, pred: impl Fn(&str, &Value) -> bool) -> Result<usize> {
        let keys: Vec<String> = self
            .scan(table)?
            .into_iter()
            .filter(|(k, v)| pred(k, v))
            .map(|(k, _)| k)
            .collect();
        for k in &keys {
            self.del(table, k)?;
        }
        Ok(keys.len())
    }

    /// Изменить документ на месте: `f` получает текущий (или `None`) и возвращает новый (или `None` — удалить).
    pub fn update(
        &mut self,
        table: &str,
        key: &str,
        f: impl FnOnce(Option<Value>) -> Option<Value>,
    ) -> Result<Option<Value>> {
        let cur = self.get(table, key)?;
        match f(cur) {
            Some(v) => {
                self.put(table, key, &v)?;
                Ok(Some(v))
            }
            None => {
                self.del(table, key)?;
                Ok(None)
            }
        }
    }

    /// Очистить таблицу.
    pub fn clear(&mut self, table: &str) -> Result<()> {
        match self.txn.delete_table(def(table)) {
            Ok(_) => Ok(()),
            Err(e) => Err(st(self.path)(e)),
        }
    }

    /// Следующий id для таблицы (как AUTOINCREMENT: не переиспользуется после удаления). Начинается с 1.
    pub fn next_id(&mut self, table: &str) -> Result<i64> {
        let key = format!("seq:{table}");
        let cur = self.get(META, &key)?.and_then(|v| v.as_i64()).unwrap_or(0);
        let n = cur + 1;
        self.put(META, &key, &Value::from(n))?;
        Ok(n)
    }

    /// Поднять счётчик id не ниже `id` (при вставке строки с явным id).
    pub fn bump_id(&mut self, table: &str, id: i64) -> Result<()> {
        let key = format!("seq:{table}");
        let cur = self.get(META, &key)?.and_then(|v| v.as_i64()).unwrap_or(0);
        if id > cur {
            self.put(META, &key, &Value::from(id))?;
        }
        Ok(())
    }

    /// Вставить документ с новым id; id записывается и в поле `id_field`, если оно задано. -> id.
    pub fn insert_auto(
        &mut self,
        table: &str,
        id_field: Option<&str>,
        mut v: Value,
    ) -> Result<i64> {
        let id = self.next_id(table)?;
        if let (Some(f), Some(o)) = (id_field, v.as_object_mut()) {
            o.insert(f.into(), Value::from(id));
        }
        self.put_id(table, id, &v)?;
        Ok(id)
    }

    pub fn set_meta(&mut self, key: &str, v: &Value) -> Result<()> {
        self.put(META, key, v)
    }
}

read_impl!(Tx<'_>);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_and_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x").join("t.redb");
        {
            let db = Db::open(&p).unwrap();
            let id = db
                .write(|w| w.insert_auto("rows", Some("id"), json!({"a": 1})))
                .unwrap();
            assert_eq!(id, 1);
            let r: Result<()> = db.write(|w| {
                w.put("rows", "x", &json!(2))?;
                Err(DbError::msg("стоп"))
            });
            assert!(r.is_err());
            db.read(|r| {
                assert_eq!(r.get("rows", "x")?, None);
                assert_eq!(r.get_id("rows", 1)?, Some(json!({"a": 1, "id": 1})));
                assert_eq!(r.get("nope", "x")?, None);
                assert_eq!(r.scan("nope")?.len(), 0);
                Ok(())
            })
            .unwrap();
        }
        // повторное открытие: данные и счётчик на месте, удалённый id не переиспользуется
        let db = Db::open(&p).unwrap();
        db.write(|w| {
            w.del_id("rows", 1)?;
            assert_eq!(w.next_id("rows")?, 2);
            Ok(())
        })
        .unwrap();
        assert_eq!(db.read(|r| r.count("rows")).unwrap(), 0);
    }

    #[test]
    fn ordering_prefix_dump() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("o.redb")).unwrap();
        db.write(|w| {
            for id in [10, -3, 2, 100] {
                w.put_id("n", id, &json!(id))?;
            }
            for k in ["a:1", "a:2", "b:1"] {
                w.put("s", k, &json!(k))?;
            }
            Ok(())
        })
        .unwrap();
        let ids: Vec<i64> = db
            .read(|r| r.scan("n"))
            .unwrap()
            .iter()
            .map(|(k, _)| key_id(k).unwrap())
            .collect();
        assert_eq!(ids, vec![-3, 2, 10, 100]);
        let mut seen = vec![];
        db.read(|r| {
            r.visit_rev("n", None, Some(&ikey(100)), &mut |k, _| {
                seen.push(key_id(k).unwrap());
                seen.len() < 2
            })
        })
        .unwrap();
        assert_eq!(seen, vec![10, 2]);
        let last = db.read(|r| r.scan_rev("n", 2)).unwrap();
        assert_eq!(last[0].1, json!(100));
        assert_eq!(last.len(), 2);
        assert_eq!(db.read(|r| r.scan_prefix("s", "a:")).unwrap().len(), 2);
        let d = db.dump().unwrap();
        let db2 = Db::open(dir.path().join("o2.redb")).unwrap();
        db2.load(&d).unwrap();
        assert_eq!(db2.dump().unwrap(), d);
    }
}
