//! JSON-хранилища хаба, совместимые с файлами Python-хаба (docs/MIGRATION_PLAN.md §1.4 п. 8, этап 0).
//!
//! * чтение UTF-8 с допуском BOM (файл могли править в Блокноте);
//! * неизвестные ключи переживают перезапись: документ — `serde_json::Value` с порядком вставки;
//! * запись через временный файл с **уникальным** именем, `fsync` и атомарную замену
//!   (у Python имя фиксированное — `secrets.tmp`, два писателя затирают друг друга);
//! * межпроцессная блокировка на время «прочитать — изменить — записать».
//!
//! Блокировку соблюдают только процессы на `bf-store`. Python-хаб её не берёт, поэтому правило
//! переходного периода прежнее: у каждого файла один владелец (план, §3.3).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{}: файл не разбирается как JSON: {source}", path.display())]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("{}: файл не в кодировке UTF-8", path.display())]
    Utf8 { path: PathBuf },
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> StoreError + '_ {
    move |source| StoreError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Вид текста при записи — как пишет файл Python.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// `json.dumps(data, ensure_ascii=False)`.
    Compact,
    /// `json.dumps(data, ensure_ascii=False, indent=N)`: `secrets.json` — 2, `lockout.json` — 1.
    Indent(usize),
}

/// Прочитать JSON-файл. Файла нет — `Ok(None)` (обычный первый запуск). Нечитаемый или неразборчивый
/// файл — ошибка: вызывающий не должен принимать его за пустой и затирать при первой записи.
pub fn read_json(path: &Path) -> Result<Option<Value>, StoreError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err(path)(e)),
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| StoreError::Utf8 {
        path: path.to_owned(),
    })?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str(text)
        .map(Some)
        .map_err(|source| StoreError::Json {
            path: path.to_owned(),
            source,
        })
}

/// Текст документа в заданном виде.
pub fn render(value: &Value, layout: Layout) -> String {
    match layout {
        Layout::Compact => bf_proto::pyjson::to_string(value),
        Layout::Indent(n) => bf_proto::pyjson::to_string_indent(value, n),
    }
    .expect("serde_json::Value сериализуется всегда")
}

/// Атомарная запись: временный файл рядом с целевым, `fsync`, замена. После сбоя питания остаётся
/// старый или новый файл целиком. `private` — файл только для владельца (Unix: 0600; в Windows права
/// по SID выставляет вызывающий, как `_restrict_permissions` у Python).
pub fn write_atomic(path: &Path, bytes: &[u8], private: bool) -> Result<(), StoreError> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| io_err(path)(io::Error::other("у пути нет имени файла")))?;
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|e| io_err(path)(io::Error::other(e.to_string())))?;
    let tmp = dir.join(format!(
        "{}.{}.tmp",
        name.to_string_lossy(),
        hex::encode(random)
    ));

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;

    let written = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?; // имя нового файла тоже должно пережить сбой питания
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.map_err(io_err(path))
}

/// Записать JSON-документ атомарно.
pub fn write_json(
    path: &Path,
    value: &Value,
    layout: Layout,
    private: bool,
) -> Result<(), StoreError> {
    write_atomic(path, render(value, layout).as_bytes(), private)
}

/// Межпроцессная блокировка файла состояния: отдельный файл `<имя>.lock` рядом с ним. Снимается при
/// уничтожении значения (и ОС снимает её сама, если процесс упал).
#[derive(Debug)]
pub struct FileLock {
    file: File,
}

impl FileLock {
    fn lock_path(path: &Path) -> PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".lock");
        path.with_file_name(name)
    }

    fn open(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(Self::lock_path(path))
    }

    /// Взять блокировку, дождавшись других процессов.
    pub fn acquire(path: &Path) -> Result<Self, StoreError> {
        let file = Self::open(path).map_err(io_err(path))?;
        file.lock().map_err(io_err(path))?;
        Ok(Self { file })
    }

    /// Взять блокировку без ожидания. `Ok(None)` — её держит другой процесс.
    pub fn try_acquire(path: &Path) -> Result<Option<Self>, StoreError> {
        let file = Self::open(path).map_err(io_err(path))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(io_err(path)(e)),
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// JSON-файл состояния с одним владельцем.
#[derive(Debug, Clone)]
pub struct JsonFile {
    pub path: PathBuf,
    pub layout: Layout,
    pub private: bool,
}

impl JsonFile {
    pub fn new(path: impl Into<PathBuf>, layout: Layout, private: bool) -> Self {
        Self {
            path: path.into(),
            layout,
            private,
        }
    }

    pub fn read(&self) -> Result<Option<Value>, StoreError> {
        read_json(&self.path)
    }

    /// «Прочитать — изменить — записать» под межпроцессной блокировкой. Файла нет — функция получает
    /// пустой объект. Ключи, которых функция не трогала, остаются в файле на своих местах.
    pub fn update<R>(&self, change: impl FnOnce(&mut Value) -> R) -> Result<R, StoreError> {
        let _lock = FileLock::acquire(&self.path)?;
        let mut value = self
            .read()?
            .unwrap_or_else(|| Value::Object(Default::default()));
        let result = change(&mut value);
        write_json(&self.path, &value, self.layout, self.private)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn missing_file_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_json(&dir.path().join("нет.json")).unwrap().is_none());
    }

    #[test]
    fn bom_is_tolerated_and_broken_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, b"\xef\xbb\xbf{\"a\": 1}").unwrap();
        assert_eq!(read_json(&path).unwrap(), Some(json!({"a": 1})));
        fs::write(&path, b"{\"a\": ").unwrap();
        assert!(matches!(read_json(&path), Err(StoreError::Json { .. })));
        fs::write(&path, b"\xff\xfe").unwrap();
        assert!(matches!(read_json(&path), Err(StoreError::Utf8 { .. })));
    }

    #[test]
    fn unknown_keys_and_order_survive_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        let python_text = "{\n  \"passwords\": {},\n  \"я чужой ключ\": [\n    1,\n    2.5,\n    \"ё\"\n  ],\n  \"agent_secret\": \"\",\n  \"expires\": 1e+16\n}";
        fs::write(&path, python_text).unwrap();
        let file = JsonFile::new(&path, Layout::Indent(2), true);
        file.update(|v| v["agent_secret"] = json!("x")).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            python_text.replace("\"agent_secret\": \"\"", "\"agent_secret\": \"x\"")
        );
    }

    #[test]
    fn atomic_write_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("threads.json");
        write_json(&path, &json!({"a": [1, 2]}), Layout::Compact, false).unwrap();
        write_json(&path, &json!({"a": [1, 2, 3]}), Layout::Compact, false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"a\": [1, 2, 3]}");
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["threads.json"]);
    }

    #[cfg(unix)]
    #[test]
    fn private_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.json");
        write_json(&path, &json!({}), Layout::Indent(2), true).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn lock_excludes_second_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let first = FileLock::acquire(&path).unwrap();
        assert!(FileLock::try_acquire(&path).unwrap().is_none());
        drop(first);
        assert!(FileLock::try_acquire(&path).unwrap().is_some());
    }

    #[test]
    fn concurrent_updates_do_not_lose_writes() {
        let dir = tempfile::tempdir().unwrap();
        let file = JsonFile::new(dir.path().join("counter.json"), Layout::Indent(1), false);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..25 {
                        file.update(|v| v["n"] = json!(v["n"].as_u64().unwrap_or(0) + 1))
                            .unwrap();
                    }
                });
            }
        });
        assert_eq!(file.read().unwrap().unwrap()["n"], json!(200));
    }
}
