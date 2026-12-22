//! Однократный перенос базы Python-хаба (`*.sqlite3` / `*.db`) в `*.redb` — атомарный для следующего запуска.
//!
//! Перенос пишет во временный `<имя>.redb.part` (сколько угодно транзакций), закрывает его, сбрасывает файл на диск
//! и только потом переименовывает в `<имя>.redb`. Пока переименования нет, раздел считается не перенесённым:
//! `.part`, оставшийся после сбоя (процесс убит, питание, ошибка переноса), при следующем открытии удаляется, и
//! перенос начинается заново. Файл SQLite не меняется никогда.
//!
//! Без этого пустой `<имя>.redb`, созданный до сбоя посреди переноса, при следующем запуске выглядел бы как уже
//! перенесённая база — история раздела молча терялась бы.

use std::path::{Path, PathBuf};

use crate::{Db, DbError, Result};

/// Кэш страниц redb временной базы переноса: страницы пишутся по одному разу (журнал учётных записей — 1,9 млн
/// строк, ~600 МБ на диске), кэш по умолчанию (1 ГиБ) только раздул бы память хаба.
const IMPORT_CACHE: usize = 32 << 20;

/// Временный файл переноса: `<redb>.part`.
pub fn part_path(redb: &Path) -> PathBuf {
    let mut s = redb.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> DbError + '_ {
    move |e| {
        DbError::Storage(
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            e.to_string(),
        )
    }
}

/// Удалить остаток прерванного переноса. Не удаляется — ошибка: переносить поверх него нельзя.
fn remove_part(part: &Path) -> Result<()> {
    match std::fs::remove_file(part) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io(part)(e)),
    }
}

/// Нужен ли перенос: базы `redb` нет, прежний файл `legacy` есть. Остаток прерванного переноса удаляется всегда.
pub fn pending(redb: &Path, legacy: &Path) -> Result<bool> {
    remove_part(&part_path(redb))?;
    Ok(!redb.exists() && legacy.is_file())
}

/// Перенести, если нужно ([`pending`]): `import` наполняет новую базу (её транзакции — свои, хоть по частям);
/// успех — файл становится `redb`, ошибка — `.part` удаляется, `redb` не появляется. -> был ли перенос.
pub fn import_once(
    redb: &Path,
    legacy: &Path,
    import: impl FnOnce(&Db) -> Result<()>,
) -> Result<bool> {
    if !pending(redb, legacy)? {
        return Ok(false);
    }
    let part = part_path(redb);
    let res = (|| {
        let db = Db::open_with_cache(&part, IMPORT_CACHE)?;
        import(&db)?;
        // обычная фиксация переносит на диск и всё, что `import` зафиксировал без сброса (`write_unsynced`)
        db.write(|_| Ok(()))?;
        drop(db);
        // фиксации redb уже на диске; сброс — ещё раз, на случай буферов ОС, перед переименованием
        std::fs::OpenOptions::new()
            .write(true)
            .open(&part)
            .and_then(|f| f.sync_all())
            .map_err(io(&part))?;
        rename(&part, redb)?;
        sync_dir(redb);
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    res.map(|()| true)
}

/// Переименование с повторами: на Windows файл ещё может держать антивирус или индексатор.
fn rename(from: &Path, to: &Path) -> Result<()> {
    let mut last = None;
    for _ in 0..20 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(io(to)(
        last.unwrap_or_else(|| std::io::Error::other("rename")),
    ))
}

/// Запись о переименовании — на диск (POSIX: fsync папки). На Windows NTFS журналирует её сама; если она всё же
/// не дошла до диска, остаётся `.part` и перенос просто повторится.
fn sync_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Read;
    use serde_json::json;

    fn fill(db: &Db, n: i64) -> Result<()> {
        db.write_unsynced(|w| {
            for i in 1..=n {
                w.put_id("rows", i, &json!(i))?;
            }
            Ok(())
        })
    }

    #[test]
    fn nothing_to_import() {
        let d = tempfile::tempdir().unwrap();
        let redb = d.path().join("x.redb");
        let legacy = d.path().join("x.sqlite3");
        assert!(!import_once(&redb, &legacy, |_| panic!("нечего переносить")).unwrap());
        assert!(!redb.exists());
        std::fs::write(&legacy, b"old").unwrap();
        Db::open(&redb).unwrap();
        assert!(!import_once(&redb, &legacy, |_| panic!("база уже есть")).unwrap());
    }

    /// Сбой посреди переноса: ни `redb`, ни `.part` не остаются, прежний файл цел; следующее открытие переносит всё.
    #[test]
    fn failed_import_leaves_nothing_and_is_redone() {
        let d = tempfile::tempdir().unwrap();
        let redb = d.path().join("x.redb");
        let legacy = d.path().join("x.sqlite3");
        std::fs::write(&legacy, b"old").unwrap();
        let r = import_once(&redb, &legacy, |db| {
            fill(db, 5)?; // часть уже зафиксирована во временной базе
            Err(DbError::msg("сбой посреди переноса"))
        });
        assert!(r.is_err());
        assert!(!redb.exists() && !part_path(&redb).exists());
        assert_eq!(std::fs::read(&legacy).unwrap(), b"old");
        assert!(import_once(&redb, &legacy, |db| fill(db, 10)).unwrap());
        let db = Db::open(&redb).unwrap();
        assert_eq!(db.read(|r| r.count("rows")).unwrap(), 10);
    }

    /// Процесс убит посреди переноса (остался `.part` с частью строк, `redb` нет): следующее открытие удаляет
    /// остаток и переносит заново, а не открывает недоделанную базу.
    #[test]
    fn stale_part_after_crash_is_discarded() {
        let d = tempfile::tempdir().unwrap();
        let redb = d.path().join("x.redb");
        let legacy = d.path().join("x.sqlite3");
        std::fs::write(&legacy, b"old").unwrap();
        {
            let half = Db::open(part_path(&redb)).unwrap();
            fill(&half, 3).unwrap();
            half.write(|w| w.put("junk", "k", &json!(1))).unwrap();
        }
        assert!(import_once(&redb, &legacy, |db| {
            assert_eq!(
                db.read(|r| r.count("rows")).unwrap(),
                0,
                "перенос начат с чистой базы"
            );
            fill(db, 7)
        })
        .unwrap());
        assert!(!part_path(&redb).exists());
        let db = Db::open(&redb).unwrap();
        assert_eq!(db.read(|r| r.count("rows")).unwrap(), 7);
        assert_eq!(db.read(|r| r.count("junk")).unwrap(), 0);
        drop(db);
        // остаток рядом с готовой базой — мусор: удаляется, база не трогается
        std::fs::write(part_path(&redb), b"junk").unwrap();
        assert!(!import_once(&redb, &legacy, |_| panic!("база уже есть")).unwrap());
        assert!(!part_path(&redb).exists());
    }
}
