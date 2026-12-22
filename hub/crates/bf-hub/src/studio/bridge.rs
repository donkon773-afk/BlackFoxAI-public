//! Связь чата «Параллельной работы» с выбранной сессией Claude Code (`studio_bridge.py`): локальный почтовый ящик
//! с кодами на 24 часа.
//!
//! Хранилище — файл SQLite `data/studio/parallel.sqlite3`, как у Python-хаба: его же открывает обычным `sqlite3`
//! сторона Claude Code (`integrations/claude_studio_mcp.py`, инструменты `studio_results` и `studio_assign`).
//! Поэтому здесь не redb: файл читается [`bf_db::sqlite`] и пишется целиком заново [`bf_db::sqlite_write`]
//! (чистый Rust). Строк немного — по коду на чат, коды истекают через сутки.
//!
//! Блокировки — те же байты, что у SQLite (PENDING/RESERVED/SHARED за отметкой 1 ГиБ): на Windows `LockFileEx`,
//! хаб берёт их все исключительно на время операции, и `sqlite3` другой программы ждёт (timeout=5), а не читает
//! половину записи. На Unix байтовых блокировок без libc нет: файл заменяется атомарным переименованием.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bf_db::sqlite_write::{Cell, Table};
use serde_json::{json, Map, Value};

/// Длина задания модели (studio_files.JOB_TEXT_LIMIT).
pub const JOB_TEXT_LIMIT: usize = 16_000;
const TTL: f64 = 86_400.0;
const SQL: &str = "CREATE TABLE relay (\n                        code TEXT PRIMARY KEY, owner TEXT, chat TEXT, expires REAL,\n                        state TEXT, seats TEXT, results TEXT, incoming TEXT\n                    )";
const INDEX: &str = "sqlite_autoindex_relay_1";

#[derive(Debug)]
pub struct BridgeError(pub String);

type BResult<T> = Result<T, BridgeError>;

fn unavailable() -> BridgeError {
    BridgeError("Хранилище обмена Claude Code недоступно".into())
}

#[derive(Clone, Debug, PartialEq)]
struct Relay {
    code: String,
    owner: String,
    chat: String,
    expires: f64,
    state: String,
    seats: String,
    results: String,
    incoming: String,
}

fn text_of(m: &Map<String, Value>, k: &str) -> String {
    match m.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

fn parse(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}

fn obj_of(s: &str) -> Map<String, Value> {
    parse(s).as_object().cloned().unwrap_or_default()
}

fn dumps(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "{}".into())
}

pub struct Bridge {
    path: PathBuf,
    mu: Mutex<()>,
}

impl Bridge {
    pub fn new(path: &Path) -> Bridge {
        Bridge {
            path: path.to_path_buf(),
            mu: Mutex::new(()),
        }
    }

    fn stamp(code: &str) -> BResult<String> {
        if code.len() != 32
            || !code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(BridgeError("Код связи недействителен".into()));
        }
        use sha2::Digest;
        Ok(hex::encode(sha2::Sha256::digest(code.as_bytes())))
    }

    /// Операция над всеми строками под блокировкой файла; `true` из `f` — записать файл заново.
    fn with<T>(&self, f: impl FnOnce(&mut Vec<Relay>) -> BResult<(T, bool)>) -> BResult<T> {
        let _g = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|_| unavailable())?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)
            .map_err(|_| unavailable())?;
        // блокировка снимается в конце функции (на Unix её нет — пустая структура)
        let _lock = os::Lock::take(&file)?;
        let mut data = vec![];
        file.seek(SeekFrom::Start(0)).map_err(|_| unavailable())?;
        file.read_to_end(&mut data).map_err(|_| unavailable())?;
        // журнал отката после сбоя чужой записи: без отката строки могли бы быть половинчатыми — ящик начинается заново
        let journal = journal_path(&self.path);
        let hot = std::fs::read(&journal)
            .map(|j| j.len() >= 8 && j[..8].iter().any(|b| *b != 0))
            .unwrap_or(false);
        let mut change = bf_db::sqlite_write::change_counter(&data);
        let mut rows = if hot || data.is_empty() {
            // пустой ящик сразу: другая программа видит целую базу, журнал после этого не нужен
            change = change.wrapping_add(1);
            save(&mut file, &self.path, change, &[])?;
            if hot {
                let _ = std::fs::remove_file(&journal);
            }
            vec![]
        } else {
            load(&data)?
        };
        let (out, dirty) = f(&mut rows)?;
        if dirty {
            save(&mut file, &self.path, change.wrapping_add(1), &rows)?;
        }
        Ok(out)
    }

    fn find<'a>(
        rows: &'a mut [Relay],
        code: &str,
        who: Option<(&str, &str)>,
    ) -> BResult<&'a mut Relay> {
        let stamp = Self::stamp(code)?;
        let now = crate::util::now();
        let row = rows.iter_mut().find(|r| r.code == stamp && r.expires > now);
        match row {
            Some(r) if who.is_none_or(|(o, c)| r.owner == o && r.chat == c) => Ok(r),
            _ => Err(BridgeError("Код связи недействителен или истёк".into())),
        }
    }

    /// После перезапуска хаба задания прерваны.
    pub fn recover(&self) -> BResult<()> {
        if !self.path.exists() {
            return Ok(());
        }
        self.with(|rows| {
            let mut dirty = false;
            for r in rows.iter_mut().filter(|r| r.state == "running") {
                r.state = "interrupted".into();
                dirty = true;
            }
            Ok(((), dirty))
        })
    }

    pub fn create(&self, owner: &str, chat: &str, seats: &Value) -> BResult<String> {
        use base64::Engine;
        let code =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(crate::util::random_bytes(24));
        let stamp = Self::stamp(&code)?;
        self.with(|rows| {
            let now = crate::util::now();
            rows.retain(|r| {
                r.expires > now && !(r.owner == owner && r.chat == chat && r.state != "running")
            });
            rows.push(Relay {
                code: stamp,
                owner: owner.into(),
                chat: chat.into(),
                expires: now + TTL,
                state: "ready".into(),
                seats: dumps(seats),
                results: "{}".into(),
                incoming: "{}".into(),
            });
            Ok(((), true))
        })?;
        Ok(code)
    }

    pub fn start(&self, code: &str, owner: &str, chat: &str, seats: &Value) -> BResult<()> {
        self.with(|rows| {
            let row = Self::find(rows, code, Some((owner, chat)))?;
            if row.state == "running" {
                return Err(BridgeError("Задания по этому коду уже выполняются".into()));
            }
            let mut incoming = obj_of(&row.incoming);
            for seat in seats.as_array().into_iter().flatten() {
                let id = crate::util::py_str(&seat["id"]);
                let same = incoming
                    .get(&id)
                    .is_some_and(|q| truthy_obj(q) && seat.get("task") == q.get("task"));
                if same {
                    incoming.remove(&id);
                }
            }
            row.state = "running".into();
            row.seats = dumps(seats);
            row.results = "{}".into();
            row.incoming = dumps(&Value::Object(incoming));
            Ok(((), true))
        })
    }

    pub fn result(&self, code: &str, seat: &str, answer: &str, state: &str) -> BResult<()> {
        self.with(|rows| {
            let row = Self::find(rows, code, None)?;
            let mut results = obj_of(&row.results);
            let n = answer.chars().count();
            results.insert(
                seat.into(),
                json!({"state": state, "text": answer.chars().take(16_000).collect::<String>(), "truncated": n > 16_000}),
            );
            row.results = dumps(&Value::Object(results));
            Ok(((), true))
        })
    }

    pub fn finish(&self, code: &str) -> BResult<()> {
        self.with(|rows| {
            let row = Self::find(rows, code, None)?;
            row.state = "finished".into();
            Ok(((), true))
        })
    }

    pub fn inbox(&self, code: &str, owner: &str, chat: &str) -> BResult<Value> {
        Self::stamp(code)?;
        self.with(|rows| {
            let row = Self::find(rows, code, Some((owner, chat)))?;
            Ok((json!({"tasks": parse(&row.incoming)}), false))
        })
    }

    /// `studio_results` стороны Claude Code (для проверок обмена).
    #[cfg(test)]
    fn results(&self, code: &str) -> BResult<Value> {
        self.with(|rows| {
            let row = Self::find(rows, code, None)?;
            let results = obj_of(&row.results);
            let models: Vec<Value> = parse(&row.seats)
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|mut s| {
                    let id = crate::util::py_str(&s["id"]);
                    s["result"] = results.get(&id).cloned().unwrap_or(Value::Null);
                    s
                })
                .collect();
            Ok((json!({"state": row.state, "models": models}), false))
        })
    }

    /// `studio_assign` стороны Claude Code (для проверок обмена).
    #[cfg(test)]
    fn assign(&self, code: &str, seat: &str, task: &str, path: &str, full: bool) -> BResult<Value> {
        if task.trim().is_empty() || task.chars().count() > JOB_TEXT_LIMIT {
            return Err(BridgeError(format!(
                "Задание должно содержать от 1 до {JOB_TEXT_LIMIT} символов"
            )));
        }
        self.with(|rows| {
            let row = Self::find(rows, code, None)?;
            let seats = parse(&row.seats);
            if !seats
                .as_array()
                .into_iter()
                .flatten()
                .any(|s| crate::util::py_str(&s["id"]) == seat)
            {
                return Err(BridgeError("Модель отсутствует в связанном чате".into()));
            }
            let mut incoming = obj_of(&row.incoming);
            incoming.insert(
                seat.into(),
                json!({"task": task.trim(), "path": path, "full_access": full}),
            );
            row.incoming = dumps(&Value::Object(incoming));
            Ok((json!({"queued": true}), true))
        })
    }
}

/// Записать строки файлом SQLite целиком.
fn save(file: &mut File, path: &Path, change: u32, rows: &[Relay]) -> BResult<()> {
    let cells: Vec<Vec<Cell>> = rows
        .iter()
        .map(|r| {
            vec![
                Cell::Text(r.code.clone()),
                Cell::Text(r.owner.clone()),
                Cell::Text(r.chat.clone()),
                Cell::Real(r.expires),
                Cell::Text(r.state.clone()),
                Cell::Text(r.seats.clone()),
                Cell::Text(r.results.clone()),
                Cell::Text(r.incoming.clone()),
            ]
        })
        .collect();
    let bytes = bf_db::sqlite_write::write(
        &Table {
            name: "relay",
            sql: SQL,
            rows: &cells,
            unique: Some((INDEX, 0)),
        },
        change,
    )
    .map_err(|_| unavailable())?;
    os::store(file, path, &bytes).map_err(|_| unavailable())
}

fn truthy_obj(v: &Value) -> bool {
    crate::util::truthy(Some(v))
}

fn journal_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push("-journal");
    PathBuf::from(s)
}

fn load(data: &[u8]) -> BResult<Vec<Relay>> {
    let all = bf_db::sqlite::read_bytes(data).map_err(|_| unavailable())?;
    let Some(rows) = all.get("relay") else {
        return Ok(vec![]);
    };
    Ok(rows
        .iter()
        .map(|m| Relay {
            code: text_of(m, "code"),
            owner: text_of(m, "owner"),
            chat: text_of(m, "chat"),
            expires: m.get("expires").and_then(Value::as_f64).unwrap_or(0.0),
            state: text_of(m, "state"),
            seats: text_of(m, "seats"),
            results: text_of(m, "results"),
            incoming: text_of(m, "incoming"),
        })
        .collect())
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, UnlockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    /// Байты блокировок SQLite (os_win.c): PENDING, RESERVED и диапазон SHARED.
    const PENDING: u32 = 0x4000_0000;
    const RANGES: [(u32, u32); 3] = [(PENDING, 1), (PENDING + 1, 1), (PENDING + 2, 510)];

    fn overlapped(off: u32) -> OVERLAPPED {
        // SAFETY: OVERLAPPED — простая C-структура, нули — допустимое значение.
        let mut o: OVERLAPPED = unsafe { std::mem::zeroed() };
        o.Anonymous.Anonymous.Offset = off;
        o
    }

    pub struct Lock {
        handle: HANDLE,
        held: usize,
    }

    impl Lock {
        /// Исключительная блокировка, как у пишущего SQLite; занято — повтор до 5 с.
        pub fn take(file: &File) -> BResult<Lock> {
            let handle = file.as_raw_handle() as HANDLE;
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let mut lock = Lock { handle, held: 0 };
                for (off, len) in RANGES {
                    let mut o = overlapped(off);
                    // SAFETY: дескриптор открыт на время вызова, o живёт до возврата (синхронный файл).
                    let ok = unsafe {
                        LockFileEx(
                            handle,
                            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                            0,
                            len,
                            0,
                            &mut o,
                        )
                    };
                    if ok == 0 {
                        break;
                    }
                    lock.held += 1;
                }
                if lock.held == RANGES.len() {
                    return Ok(lock);
                }
                drop(lock);
                if Instant::now() >= deadline {
                    return Err(unavailable());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    impl Drop for Lock {
        fn drop(&mut self) {
            for (off, len) in RANGES.iter().take(self.held).rev() {
                let mut o = overlapped(*off);
                // SAFETY: снимается ровно та блокировка, что взята выше этим же дескриптором.
                unsafe { UnlockFileEx(self.handle, 0, *len, 0, &mut o) };
            }
        }
    }

    /// Запись на месте под исключительной блокировкой: читатели SQLite ждут её снятия.
    pub fn store(file: &mut File, _path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        file.seek(SeekFrom::Start(0))?;
        file.write_all(bytes)?;
        file.set_len(bytes.len() as u64)?;
        file.sync_data()
    }
}

#[cfg(not(windows))]
mod os {
    use super::*;

    pub struct Lock;

    impl Lock {
        pub fn take(_file: &File) -> BResult<Lock> {
            let _ = (Instant::now(), Duration::ZERO);
            Ok(Lock)
        }
    }

    /// Новый файл рядом и атомарная замена: открытый другим процессом файл читается целиком старым или новым.
    pub fn store(_file: &mut File, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bridge() -> (tempfile::TempDir, Bridge) {
        let dir = tempfile::tempdir().unwrap();
        let b = Bridge::new(&dir.path().join("parallel.sqlite3"));
        (dir, b)
    }

    #[test]
    fn pair_start_results_assign_inbox() {
        let (_d, b) = bridge();
        let seats = json!([{"id": "a", "name": "A"}, {"id": "b", "name": "Б"}]);
        let code = b.create("own", "c1", &seats).unwrap();
        assert_eq!(code.len(), 32);
        // чужой владелец или чат — как истёкший код
        assert!(b.inbox(&code, "other", "c1").is_err());
        assert_eq!(
            b.inbox("short", "own", "c1").unwrap_err().0,
            "Код связи недействителен"
        );
        assert_eq!(b.inbox(&code, "own", "c1").unwrap(), json!({"tasks": {}}));
        b.assign(&code, "a", " задание ", "", false).unwrap();
        assert!(b.assign(&code, "zz", "x", "", false).is_err());
        let started = json!([{"id": "a", "name": "A", "task": "задание"}, {"id": "b", "name": "Б", "task": "другое"}]);
        b.start(&code, "own", "c1", &started).unwrap();
        // то же задание уже запущено: из входящих снято
        assert_eq!(b.inbox(&code, "own", "c1").unwrap(), json!({"tasks": {}}));
        assert_eq!(
            b.start(&code, "own", "c1", &started).unwrap_err().0,
            "Задания по этому коду уже выполняются"
        );
        b.result(&code, "a", &"я".repeat(16_001), "done").unwrap();
        let r = b.results(&code).unwrap();
        assert_eq!(r["state"], "running");
        assert_eq!(r["models"][0]["result"]["truncated"], true);
        assert_eq!(
            r["models"][0]["result"]["text"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            16_000
        );
        assert_eq!(r["models"][1]["result"], Value::Null);
        // перезапуск хаба: выполнявшиеся задания прерваны
        b.recover().unwrap();
        assert_eq!(b.results(&code).unwrap()["state"], "interrupted");
        b.finish(&code).unwrap();
        assert_eq!(b.results(&code).unwrap()["state"], "finished");
        // новый код того же чата заменяет прежний
        let again = b.create("own", "c1", &seats).unwrap();
        assert!(b.results(&code).is_err());
        assert!(b.results(&again).is_ok());
    }

    #[test]
    fn hot_journal_resets_and_garbage_is_unavailable() {
        let (d, b) = bridge();
        let code = b
            .create("o", "c", &json!([{"id": "a", "name": "A"}]))
            .unwrap();
        std::fs::write(d.path().join("parallel.sqlite3-journal"), [0xd9u8; 64]).unwrap();
        assert!(b.inbox(&code, "o", "c").is_err());
        assert!(!d.path().join("parallel.sqlite3-journal").exists());
        std::fs::write(d.path().join("parallel.sqlite3"), b"not a database at all").unwrap();
        assert_eq!(
            b.create("o", "c", &json!([])).unwrap_err().0,
            "Хранилище обмена Claude Code недоступно"
        );
    }
}
