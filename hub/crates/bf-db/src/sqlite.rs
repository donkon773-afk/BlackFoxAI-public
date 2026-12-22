//! Импорт старых баз Python-хаба: чтение файла SQLite (формат 3) на чистом Rust, только чтение таблиц.
//! Нужен один раз — в день переключения: раздел, у которого ещё нет своего `*.redb`, переносит строки из
//! прежнего `*.sqlite3` / `*.db`. Индексы и виртуальные таблицы (FTS5) не читаются: индекс строится заново.
//!
//! Формат: <https://www.sqlite.org/fileformat2.html> — заголовок, b-деревья таблиц, записи, страницы переполнения.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};

use crate::{DbError, Result};

/// Строки одной таблицы: колонка -> значение. INTEGER -> число, REAL -> число, TEXT -> строка, NULL -> null,
/// BLOB -> {"$blob": "<hex>"}. Колонка `INTEGER PRIMARY KEY` получает rowid; rowid есть всегда как `_rowid`.
pub type Rows = Vec<Map<String, Value>>;

fn bad(p: &Path, why: impl std::fmt::Display) -> DbError {
    DbError::msg(format!("{}: {why}", p.display()))
}

/// Прочитать все обычные таблицы файла. Файл с непустым журналом WAL (`-wal`) не читается: сначала его нужно
/// закрыть Python-хабом (при остановке журнал переносится в базу).
pub fn read_all(path: impl AsRef<Path>) -> Result<BTreeMap<String, Rows>> {
    let p = path.as_ref();
    no_wal(p)?;
    let data = std::fs::read(p).map_err(|e| bad(p, e))?;
    File::new(Src::Mem(&data))
        .map_err(|e| bad(p, e))?
        .read_all()
        .map_err(|e| bad(p, e))
}

/// Строки одной таблицы по одной, по порядку rowid, в том же виде, что у [`read_all`] (для больших баз: файл
/// читается постранично, в памяти — одна страница и одна строка). Таблицы нет — ни одной строки. `f` с ошибкой
/// останавливает чтение. -> сколько строк передано.
pub fn for_each_row(
    path: impl AsRef<Path>,
    table: &str,
    mut f: impl FnMut(Map<String, Value>) -> Result<()>,
) -> Result<u64> {
    let p = path.as_ref();
    no_wal(p)?;
    let file = std::fs::File::open(p).map_err(|e| bad(p, e))?;
    let len = file.metadata().map_err(|e| bad(p, e))?.len() as usize;
    let db = File::new(Src::Disk(file, len)).map_err(|e| bad(p, e))?;
    let Some((root, cols)) = db.find_table(table).map_err(|e| bad(p, e))? else {
        return Ok(0);
    };
    let mut n = 0u64;
    let mut stopped = None;
    let walked = db.walk(root, &mut |rowid, body| {
        let row = db.row(&cols, rowid, &body)?;
        n += 1;
        f(row).map_err(|e| {
            stopped = Some(e);
            String::new()
        })
    });
    if let Some(e) = stopped {
        return Err(e);
    }
    walked.map_err(|e| bad(p, e))?;
    Ok(n)
}

/// Файл с непустым журналом WAL не читается: сначала Python-хаб должен его закрыть.
fn no_wal(p: &Path) -> Result<()> {
    let mut wal = p.as_os_str().to_owned();
    wal.push("-wal");
    if std::fs::metadata(&wal)
        .map(|m| m.len() > 0)
        .unwrap_or(false)
    {
        return Err(bad(
            p,
            "есть незакрытый журнал WAL: остановите Python-хаб (журнал перенесётся в базу) и повторите",
        ));
    }
    Ok(())
}

/// Разбор файла из памяти (для проверок).
pub fn read_bytes(data: &[u8]) -> std::result::Result<BTreeMap<String, Rows>, String> {
    File::new(Src::Mem(data))?.read_all()
}

/// Откуда страницы: файл целиком в памяти или файл на диске (чтение страницы по смещению).
enum Src<'a> {
    Mem(&'a [u8]),
    Disk(std::fs::File, usize),
}

impl Src<'_> {
    fn len(&self) -> usize {
        match self {
            Src::Mem(d) => d.len(),
            Src::Disk(_, n) => *n,
        }
    }
}

#[cfg(windows)]
fn read_at(f: &std::fs::File, buf: &mut [u8], off: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(f, buf, off)
}

#[cfg(unix)]
fn read_at(f: &std::fs::File, buf: &mut [u8], off: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, buf, off)
}

struct File<'a> {
    src: Src<'a>,
    page_size: usize,
    usable: usize,
    utf16: Option<bool>, // None — UTF-8, Some(true) — UTF-16le, Some(false) — UTF-16be
}

type R<T> = std::result::Result<T, String>;

fn varint(b: &[u8], mut i: usize) -> R<(i64, usize)> {
    let mut v: u64 = 0;
    for n in 0..9 {
        let c = *b.get(i).ok_or("запись обрезана")?;
        i += 1;
        if n == 8 {
            v = (v << 8) | c as u64;
            return Ok((v as i64, i));
        }
        v = (v << 7) | (c & 0x7f) as u64;
        if c & 0x80 == 0 {
            return Ok((v as i64, i));
        }
    }
    unreachable!()
}

fn be(b: &[u8]) -> i64 {
    let mut v: i64 = if b.first().is_some_and(|x| x & 0x80 != 0) {
        -1
    } else {
        0
    };
    for x in b {
        v = (v << 8) | *x as i64;
    }
    v
}

fn u16_at(b: &[u8], i: usize) -> R<usize> {
    b.get(i..i + 2)
        .map(|s| u16::from_be_bytes([s[0], s[1]]) as usize)
        .ok_or_else(|| "страница обрезана".into())
}

/// Прочитать `buf` целиком со смещения `off`.
fn read_full(f: &std::fs::File, buf: &mut [u8], off: u64) -> R<()> {
    let mut done = 0;
    while done < buf.len() {
        match read_at(f, &mut buf[done..], off + done as u64) {
            Ok(0) => return Err("файл обрезан".into()),
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

fn u32_at(b: &[u8], i: usize) -> R<usize> {
    b.get(i..i + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize)
        .ok_or_else(|| "страница обрезана".into())
}

impl<'a> File<'a> {
    fn new(src: Src<'a>) -> R<Self> {
        let head: Cow<'a, [u8]> = match &src {
            Src::Mem(d) => {
                let d: &'a [u8] = d;
                Cow::Borrowed(d.get(..100).unwrap_or(d))
            }
            Src::Disk(f, n) => {
                let mut b = vec![0u8; 100.min(*n)];
                read_full(f, &mut b, 0)?;
                Cow::Owned(b)
            }
        };
        let data: &[u8] = &head;
        if data.len() < 100 || &data[..16] != b"SQLite format 3\0" {
            return Err("не файл SQLite 3".into());
        }
        let ps = u16_at(data, 16)?;
        let page_size = if ps == 1 { 65536 } else { ps };
        if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
            return Err("неверный размер страницы".into());
        }
        let usable = page_size - data[20] as usize;
        let utf16 = match u32_at(data, 56)? {
            0 | 1 => None,
            2 => Some(true),
            3 => Some(false),
            _ => return Err("неизвестная кодировка текста".into()),
        };
        Ok(File {
            src,
            page_size,
            usable,
            utf16,
        })
    }

    fn pages(&self) -> usize {
        self.src.len() / self.page_size
    }

    fn page(&self, n: usize) -> R<Cow<'a, [u8]>> {
        if n == 0 {
            return Err("ссылка на страницу 0".into());
        }
        let s = (n - 1) * self.page_size;
        let beyond = || format!("страница {n} за концом файла");
        match &self.src {
            Src::Mem(d) => d
                .get(s..s + self.page_size)
                .map(Cow::Borrowed)
                .ok_or_else(beyond),
            Src::Disk(f, len) => {
                if s + self.page_size > *len {
                    return Err(beyond());
                }
                let mut b = vec![0u8; self.page_size];
                read_full(f, &mut b, s as u64)?;
                Ok(Cow::Owned(b))
            }
        }
    }

    /// Все (rowid, запись) таблицы с корнем `root`, по порядку rowid.
    fn table(&self, root: usize) -> R<Vec<(i64, Vec<u8>)>> {
        let mut out = vec![];
        self.walk(root, &mut |rowid, body| {
            out.push((rowid, body));
            Ok(())
        })?;
        Ok(out)
    }

    /// Обход таблицы с корнем `root` по порядку rowid: `f(rowid, запись)` для каждой строки.
    fn walk(&self, root: usize, f: &mut dyn FnMut(i64, Vec<u8>) -> R<()>) -> R<()> {
        let mut stack = vec![root];
        let mut seen = 0usize;
        while let Some(pn) = stack.pop() {
            seen += 1;
            if seen > self.pages() + 1 {
                return Err("цикл в дереве страниц".into());
            }
            let pg = self.page(pn)?;
            let pg: &[u8] = &pg;
            let h = if pn == 1 { 100 } else { 0 };
            let kind = *pg.get(h).ok_or("страница обрезана")?;
            let ncells = u16_at(pg, h + 3)?;
            match kind {
                0x0d => {
                    for c in 0..ncells {
                        let off = u16_at(pg, h + 8 + 2 * c)?;
                        let (rowid, body) = self.leaf_cell(pg, off)?;
                        f(rowid, body)?;
                    }
                }
                0x05 => {
                    let right = u32_at(pg, h + 8)?;
                    // в стек в обратном порядке: левые дети читаются первыми
                    stack.push(right);
                    for c in (0..ncells).rev() {
                        let off = u16_at(pg, h + 12 + 2 * c)?;
                        stack.push(u32_at(pg, off)?);
                    }
                }
                k => return Err(format!("страница {pn}: не таблица (тип {k:#x})")),
            }
        }
        Ok(())
    }

    fn leaf_cell(&self, pg: &[u8], off: usize) -> R<(i64, Vec<u8>)> {
        let (size, i) = varint(pg, off)?;
        let (rowid, i) = varint(pg, i)?;
        let p = size as usize;
        let u = self.usable;
        let x = u - 35;
        if p <= x {
            let body = pg.get(i..i + p).ok_or("запись обрезана")?;
            return Ok((rowid, body.to_vec()));
        }
        let m = ((u - 12) * 32 / 255) - 23;
        let k = m + ((p - m) % (u - 4));
        let local = if k <= x { k } else { m };
        let mut body = pg.get(i..i + local).ok_or("запись обрезана")?.to_vec();
        let mut next = u32_at(pg, i + local)?;
        let mut guard = 0;
        while body.len() < p {
            guard += 1;
            if next == 0 || guard > self.pages() + 1 {
                return Err("цепочка переполнения оборвана".into());
            }
            let op = self.page(next)?;
            let op: &[u8] = &op;
            next = u32_at(op, 0)?;
            let take = (p - body.len()).min(u - 4);
            body.extend_from_slice(
                op.get(4..4 + take)
                    .ok_or("страница переполнения обрезана")?,
            );
        }
        Ok((rowid, body))
    }

    fn text(&self, b: &[u8]) -> String {
        match self.utf16 {
            None => String::from_utf8_lossy(b).into_owned(),
            Some(le) => {
                let units: Vec<u16> = b
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| {
                        if le {
                            u16::from_le_bytes([c[0], c[1]])
                        } else {
                            u16::from_be_bytes([c[0], c[1]])
                        }
                    })
                    .collect();
                String::from_utf16_lossy(&units)
            }
        }
    }

    fn record(&self, b: &[u8]) -> R<Vec<Value>> {
        let (hlen, mut i) = varint(b, 0)?;
        let hlen = hlen as usize;
        let mut types = vec![];
        while i < hlen {
            let (t, j) = varint(b, i)?;
            types.push(t);
            i = j;
        }
        let mut pos = hlen;
        let mut out = vec![];
        for t in types {
            let (v, n) = match t {
                0 => (Value::Null, 0),
                1..=6 => {
                    let n = [0, 1, 2, 3, 4, 6, 8][t as usize];
                    (
                        Value::from(be(b.get(pos..pos + n).ok_or("запись обрезана")?)),
                        n,
                    )
                }
                7 => {
                    let s = b.get(pos..pos + 8).ok_or("запись обрезана")?;
                    let f = f64::from_be_bytes(s.try_into().unwrap_or([0; 8]));
                    (
                        serde_json::Number::from_f64(f)
                            .map(Value::Number)
                            .unwrap_or(Value::Null),
                        8,
                    )
                }
                8 => (Value::from(0), 0),
                9 => (Value::from(1), 0),
                t if t >= 12 && t % 2 == 0 => {
                    let n = ((t - 12) / 2) as usize;
                    let s = b.get(pos..pos + n).ok_or("запись обрезана")?;
                    let hex: String = s.iter().map(|x| format!("{x:02x}")).collect();
                    (serde_json::json!({ "$blob": hex }), n)
                }
                t if t >= 13 => {
                    let n = ((t - 13) / 2) as usize;
                    let s = b.get(pos..pos + n).ok_or("запись обрезана")?;
                    (Value::String(self.text(s)), n)
                }
                t => return Err(format!("неизвестный тип поля {t}")),
            };
            out.push(v);
            pos += n;
        }
        Ok(out)
    }

    /// Записи `sqlite_master`.
    fn schema(&self) -> R<Vec<Vec<Value>>> {
        self.table(1)?
            .into_iter()
            .map(|(_, rec)| self.record(&rec))
            .collect()
    }

    /// Корень и колонки обычной таблицы `name` (`None` — такой таблицы нет).
    fn find_table(&self, name: &str) -> R<Option<(usize, Vec<Col>)>> {
        for f in self.schema()? {
            let s = |i: usize| f.get(i).and_then(Value::as_str).unwrap_or("").to_string();
            let root = f.get(3).and_then(Value::as_i64).unwrap_or(0);
            if s(0) == "table" && s(1) == name && root > 0 {
                let sql = s(4);
                if sql.to_ascii_uppercase().contains("WITHOUT ROWID") {
                    return Err(format!("таблица {name}: WITHOUT ROWID не поддерживается"));
                }
                return Ok(Some((root as usize, columns(&sql))));
            }
        }
        Ok(None)
    }

    /// Строка таблицы: колонка -> значение (см. [`Rows`]).
    fn row(&self, cols: &[Col], rowid: i64, body: &[u8]) -> R<Map<String, Value>> {
        let vals = self.record(body)?;
        let mut m = Map::new();
        for (i, c) in cols.iter().enumerate() {
            let v = match vals.get(i) {
                Some(Value::Null) | None if c.rowid_alias => Value::from(rowid),
                Some(v) => v.clone(),
                None => c.default.clone(),
            };
            m.insert(c.name.clone(), v);
        }
        m.insert("_rowid".into(), Value::from(rowid));
        Ok(m)
    }

    fn read_all(&self) -> R<BTreeMap<String, Rows>> {
        let mut out = BTreeMap::new();
        let schema = self.schema()?;
        // теневые таблицы виртуальных (FTS5: <имя>_data, _idx, _content, _docsize, _config) — индекс, не данные
        let virt: Vec<String> = schema
            .iter()
            .filter(|f| {
                f.get(4).and_then(Value::as_str).is_some_and(|s| {
                    s.trim_start()
                        .to_ascii_uppercase()
                        .starts_with("CREATE VIRTUAL")
                })
            })
            .filter_map(|f| f.get(1).and_then(Value::as_str).map(|s| format!("{s}_")))
            .collect();
        for f in schema {
            let s = |i: usize| f.get(i).and_then(Value::as_str).unwrap_or("").to_string();
            let (kind, name, sql) = (s(0), s(1), s(4));
            let root = f.get(3).and_then(Value::as_i64).unwrap_or(0);
            if kind != "table" || root <= 0 || virt.iter().any(|v| name.starts_with(v.as_str())) {
                continue;
            }
            let up = sql.to_ascii_uppercase();
            if up.contains("WITHOUT ROWID") {
                return Err(format!("таблица {name}: WITHOUT ROWID не поддерживается"));
            }
            let cols = columns(&sql);
            let mut rows = vec![];
            for (rowid, body) in self.table(root as usize)? {
                rows.push(self.row(&cols, rowid, &body)?);
            }
            out.insert(name, rows);
        }
        Ok(out)
    }
}

struct Col {
    name: String,
    rowid_alias: bool,
    default: Value,
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() >= 2 {
        let (f, l) = (b[0], b[b.len() - 1]);
        if (f == b'"' && l == b'"') || (f == b'`' && l == b'`') || (f == b'\'' && l == b'\'') {
            return s[1..s.len() - 1].replace(
                &format!("{}{}", f as char, f as char),
                &(f as char).to_string(),
            );
        }
        if f == b'[' && l == b']' {
            return s[1..s.len() - 1].to_string();
        }
    }
    s.to_string()
}

/// Части определения через запятую верхнего уровня (скобки и кавычки учитываются).
fn split_top(s: &str) -> Vec<String> {
    let mut out = vec![];
    let (mut depth, mut q, mut cur) = (0i32, None::<char>, String::new());
    for c in s.chars() {
        match q {
            Some(qc) => {
                cur.push(c);
                if c == qc {
                    q = None;
                }
            }
            None => match c {
                '\'' | '"' | '`' => {
                    q = Some(c);
                    cur.push(c);
                }
                '[' => {
                    q = Some(']');
                    cur.push(c);
                }
                '(' => {
                    depth += 1;
                    cur.push(c);
                }
                ')' => {
                    depth -= 1;
                    cur.push(c);
                }
                ',' if depth == 0 => out.push(std::mem::take(&mut cur)),
                _ => cur.push(c),
            },
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// Первый токен определения колонки (имя может быть в кавычках).
fn first_token(s: &str) -> (String, &str) {
    let s = s.trim_start();
    let mut chars = s.char_indices();
    let Some((_, f)) = chars.next() else {
        return (String::new(), "");
    };
    let close = match f {
        '"' | '`' | '\'' => Some(f),
        '[' => Some(']'),
        _ => None,
    };
    let end = match close {
        Some(cl) => s[1..].find(cl).map(|i| i + 2).unwrap_or(s.len()),
        None => s.find(|c: char| c.is_whitespace()).unwrap_or(s.len()),
    };
    (unquote(&s[..end]), &s[end..])
}

fn default_of(rest: &str) -> Value {
    let up = rest.to_ascii_uppercase();
    let Some(i) = up.find("DEFAULT") else {
        return Value::Null;
    };
    let after = rest[i + 7..].trim_start();
    let after = after.strip_prefix('(').unwrap_or(after);
    if let Some(q) = after.strip_prefix('\'') {
        let mut s = String::new();
        let mut it = q.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\'' {
                if it.peek() == Some(&'\'') {
                    it.next();
                    s.push('\'');
                    continue;
                }
                break;
            }
            s.push(c);
        }
        return Value::String(s);
    }
    let tok: String = after
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != ')' && *c != ',')
        .collect();
    if tok.eq_ignore_ascii_case("NULL") {
        return Value::Null;
    }
    if let Ok(n) = tok.parse::<i64>() {
        return Value::from(n);
    }
    if let Ok(f) = tok.parse::<f64>() {
        return serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null);
    }
    Value::Null
}

fn columns(sql: &str) -> Vec<Col> {
    let (Some(a), Some(b)) = (sql.find('('), sql.rfind(')')) else {
        return vec![];
    };
    let mut out = vec![];
    for part in split_top(&sql[a + 1..b]) {
        let t = part.trim();
        let up = t.to_ascii_uppercase();
        if [
            "CONSTRAINT",
            "PRIMARY KEY",
            "PRIMARY",
            "UNIQUE",
            "CHECK",
            "FOREIGN",
        ]
        .iter()
        .any(|k| {
            // ограничение таблицы, а не колонка: слово целиком; `checks_done` или `unique_id` — имена колонок
            up.starts_with(k)
                && (up.len() == k.len() || {
                    let c = up.as_bytes()[k.len()];
                    !(c.is_ascii_alphanumeric() || c == b'_')
                })
        }) {
            continue;
        }
        let (name, rest) = first_token(t);
        let rup = rest.to_ascii_uppercase();
        let ty = rup.split_whitespace().next().unwrap_or("");
        out.push(Col {
            name,
            rowid_alias: ty == "INTEGER" && rup.contains("PRIMARY KEY"),
            default: default_of(rest),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_parsing() {
        let c = columns(
            "CREATE TABLE t(\"id\" INTEGER PRIMARY KEY AUTOINCREMENT, [a b] TEXT NOT NULL DEFAULT 'x''y', n REAL DEFAULT (1.5), j, PRIMARY KEY(a), CHECK(n>0), UNIQUE(j))",
        );
        let names: Vec<&str> = c.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["id", "a b", "n", "j"]);
        assert!(c[0].rowid_alias && !c[1].rowid_alias);
        assert_eq!(c[1].default, Value::from("x'y"));
        assert_eq!(c[2].default, serde_json::json!(1.5));
        assert!(read_bytes(b"nope").is_err());
    }

    /// Построчное чтение с диска даёт те же строки, что `read_all`, на многостраничной таблице со страницами
    /// переполнения; ошибка `f` останавливает чтение и возвращается как есть; нет таблицы — ни одной строки.
    #[test]
    fn for_each_row_matches_read_all() {
        use crate::sqlite_write::{write, Cell, Table};
        let rows: Vec<Vec<Cell>> = (1..=2500)
            .map(|i| {
                vec![
                    Cell::Null,
                    Cell::Text(if i == 5 {
                        "ю".repeat(9000)
                    } else {
                        format!("строка {i}")
                    }),
                    if i % 2 == 0 {
                        Cell::Real(i as f64 / 4.0)
                    } else {
                        Cell::Null
                    },
                ]
            })
            .collect();
        let sql = "CREATE TABLE t(id INTEGER PRIMARY KEY, s TEXT, x REAL DEFAULT 7)";
        let bytes = write(
            &Table {
                name: "t",
                sql,
                rows: &rows,
                unique: None,
            },
            1,
        )
        .unwrap();
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.sqlite3");
        std::fs::write(&p, &bytes).unwrap();
        let all = read_all(&p).unwrap().remove("t").unwrap();
        let mut got = vec![];
        assert_eq!(
            for_each_row(&p, "t", |r| {
                got.push(r);
                Ok(())
            })
            .unwrap(),
            2500
        );
        assert_eq!(got, all);
        assert_eq!(got[4]["s"].as_str().unwrap().chars().count(), 9000);
        assert_eq!(got[99]["id"], Value::from(100));
        let mut n = 0;
        let e = for_each_row(&p, "t", |_| {
            n += 1;
            if n == 10 {
                Err(DbError::msg("стоп"))
            } else {
                Ok(())
            }
        });
        assert!(matches!(e, Err(DbError::Msg(m)) if m == "стоп"));
        assert_eq!(n, 10);
        assert_eq!(
            for_each_row(&p, "nope", |_| panic!("нет таблицы")).unwrap(),
            0
        );
        std::fs::write(d.path().join("t.sqlite3-wal"), b"x").unwrap();
        assert!(for_each_row(&p, "t", |_| Ok(())).is_err());
    }

    /// Колонки, имя которых начинается со слова ограничения (cognitive.db `checks`: `check_id`, `checks_done`).
    #[test]
    fn column_named_like_constraint() {
        let c = columns(
            "CREATE TABLE checks(check_id TEXT, checks_done INTEGER, unique_key TEXT, primary_node TEXT, \
             constraint_note TEXT, foreign_ref TEXT, CHECK (check_id <> ''), UNIQUE (unique_key))",
        );
        let names: Vec<&str> = c.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["check_id", "checks_done", "unique_key", "primary_node", "constraint_note", "foreign_ref"]
        );
    }
}
