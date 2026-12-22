//! Журнал разрешений узла: у Python — grants.sqlite3, здесь — дописываемый файл строк JSON, как журнал nonce узла.
//! Строка `{"t": таблица, "id": …, "v": запись}`; последняя строка с тем же ключом действует. Запись считается
//! принятой только после сброса на диск. Оборванный хвост (сбой питания) отбрасывается — по нему никто не получил
//! подтверждения; любая другая порча закрывает журнал целиком: лучше отказать, чем забыть отзыв.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result, Seek, SeekFrom, Write};
use std::path::Path;

use serde_json::{Value, json};

pub const GRANTS: &str = "grants";
pub const USES: &str = "uses";
pub const UPLOADS: &str = "uploads";
const TABLES: [&str; 3] = [GRANTS, USES, UPLOADS];
const FILE: &str = "grants.jsonl";
/// Сколько устаревших строк копится до перезаписи файла.
const SLACK: usize = 2000;
/// Принятые команды давно истёкшего разрешения повторить нельзя: при перезаписи файла они не нужны.
const KEEP_S: f64 = 7.0 * 86400.0;

type Rows = BTreeMap<(String, String), Value>;

pub struct Ledger {
    file: File,
    rows: Rows,
}

fn line(t: &str, id: &str, v: &Value) -> Vec<u8> {
    let mut s = json!({"t": t, "id": id, "v": v}).to_string().into_bytes();
    s.push(b'\n');
    s
}

fn open_file(path: &Path, new: bool) -> Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).create(true).truncate(new);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(1); // второй агент на той же папке писать не сможет
    }
    o.open(path)
}

impl Ledger {
    pub fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(FILE);
        let mut file = open_file(&path, false)?;
        let mut raw = vec![];
        file.read_to_end(&mut raw)?;
        let whole = raw.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        if whole < raw.len() {
            file.set_len(whole as u64)?;
            file.sync_all()?;
        }
        let bad = || Error::new(ErrorKind::InvalidData, "журнал разрешений повреждён");
        let (mut rows, mut lines) = (Rows::new(), 0);
        for l in raw[..whole].split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            let mut v: Value = serde_json::from_slice(l).map_err(|_| bad())?;
            let t = v["t"].as_str().filter(|t| TABLES.contains(t)).ok_or_else(bad)?.to_string();
            let id = v["id"].as_str().ok_or_else(bad)?.to_string();
            if !v["v"].is_object() {
                return Err(bad());
            }
            rows.insert((t, id), v["v"].take());
            lines += 1;
        }
        if lines > rows.len() + SLACK {
            forget_expired(&mut rows);
            drop(file);
            let tmp = dir.join(format!("{FILE}.new"));
            let mut f = open_file(&tmp, true)?;
            for ((t, id), v) in &rows {
                f.write_all(&line(t, id, v))?;
            }
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, &path)?;
            file = open_file(&path, false)?;
        }
        file.seek(SeekFrom::End(0))?;
        Ok(Self { file, rows })
    }

    pub fn get(&self, t: &str, id: &str) -> Option<&Value> {
        self.rows.get(&(t.to_string(), id.to_string()))
    }

    /// Все записи таблицы: (id, запись).
    pub fn all(&self, t: &str) -> Vec<(String, Value)> {
        self.rows.iter().filter(|((k, _), _)| k == t).map(|((_, id), v)| (id.clone(), v.clone())).collect()
    }

    /// Записать и сбросить на диск. После ошибки журнал нужно открыть заново: в файле мог остаться обрывок строки.
    pub fn put(&mut self, t: &str, id: &str, v: Value) -> Result<()> {
        self.file.write_all(&line(t, id, &v))?;
        self.file.sync_data()?;
        self.rows.insert((t.into(), id.into()), v);
        Ok(())
    }
}

fn forget_expired(rows: &mut Rows) {
    let old: Vec<String> = rows
        .iter()
        .filter(|((t, _), _)| t == GRANTS)
        .filter(|(_, v)| {
            let spec: Value = v["body"].as_str().and_then(|b| serde_json::from_str(b).ok()).unwrap_or_default();
            spec["expires"].as_f64().is_some_and(|e| e + KEEP_S < bf_proto::unix_now())
        })
        .map(|((_, id), _)| id.clone())
        .collect();
    rows.retain(|(t, _), v| t == GRANTS || !v["grant"].as_str().is_some_and(|g| old.iter().any(|o| o == g)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn torn_tail_is_dropped_and_damage_closes_the_ledger() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(FILE);
        let mut l = Ledger::open(d.path()).unwrap();
        l.put(USES, "a", json!({"state": "started"})).unwrap();
        l.put(USES, "a", json!({"state": "done"})).unwrap();
        assert!(Ledger::open(d.path()).is_err(), "второй владелец журнала");
        drop(l);
        let good = std::fs::read(&path).unwrap();
        std::fs::write(&path, [&good[..], b"{\"t\":\"uses\",\"id\":\"b\""].concat()).unwrap();
        let mut l = Ledger::open(d.path()).unwrap();
        assert_eq!(l.get(USES, "a").unwrap()["state"], "done");
        assert!(l.get(USES, "b").is_none());
        l.put(USES, "c", json!({})).unwrap();
        drop(l);
        assert_eq!(Ledger::open(d.path()).unwrap().all(USES).len(), 2);
        for bad in [&b"garbage\n"[..], b"{\"t\":\"other\",\"id\":\"x\",\"v\":{}}\n", b"{\"t\":\"uses\",\"id\":\"x\"}\n", b"\0\0\0\n"] {
            std::fs::write(&path, [bad, &good[..]].concat()).unwrap();
            assert!(Ledger::open(d.path()).is_err());
        }
    }

    #[test]
    fn rewrite_keeps_revocations_and_live_uses() {
        let d = tempfile::tempdir().unwrap();
        let now = bf_proto::unix_now() as i64;
        let grant = |expires: i64, revoked: bool| json!({"body": json!({"expires": expires}).to_string(), "revoked": revoked});
        let mut raw = vec![];
        raw.extend(line(GRANTS, "old", &grant(now - 30 * 86400, true)));
        raw.extend(line(GRANTS, "live", &grant(now + 60, false)));
        raw.extend(line(USES, "u-old", &json!({"grant": "old"})));
        for i in 0..SLACK + 10 {
            raw.extend(line(USES, "u-live", &json!({"grant": "live", "n": i})));
        }
        std::fs::write(d.path().join(FILE), &raw).unwrap();
        let l = Ledger::open(d.path()).unwrap();
        assert!(std::fs::metadata(d.path().join(FILE)).unwrap().len() < 1000);
        assert_eq!(l.get(GRANTS, "old").unwrap()["revoked"], true);
        assert_eq!(l.get(USES, "u-live").unwrap()["n"], SLACK + 9);
        assert!(l.get(USES, "u-old").is_none());
    }
}
