//! Запись маленького файла SQLite (формат 3) на чистом Rust: одна таблица и, по желанию, уникальный индекс одной
//! колонки (`TEXT PRIMARY KEY` → `sqlite_autoindex_<таблица>_1`). Файл собирается целиком заново: без журнала,
//! без свободных страниц, страница 4096 байт, кодировка UTF-8.
//!
//! Нужен там, где файл SQLite — общий формат с внешней программой на Python (почтовый ящик связи с Claude Code,
//! `studio_bridge.py`): та открывает файл обычным `sqlite3` и читает/правит строки. Чтение — [`crate::sqlite`].
//! Формат: <https://www.sqlite.org/fileformat2.html>.

const PAGE: usize = 4096;
const USABLE: usize = PAGE; // зарезервированных байт в конце страницы нет
/// SQLITE_VERSION_NUMBER в заголовке: версия библиотеки, писавшей файл последней
const VERSION: u32 = 3_046_000;

/// Значение колонки.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

/// Таблица для записи. `sql` — текст `CREATE TABLE ...` как в sqlite_master. `unique` — индекс одной колонки:
/// (имя индекса, номер колонки); значения этой колонки должны быть уникальными строками.
pub struct Table<'a> {
    pub name: &'a str,
    pub sql: &'a str,
    pub rows: &'a [Vec<Cell>],
    pub unique: Option<(&'a str, usize)>,
}

fn varint(mut v: u64, out: &mut Vec<u8>) {
    if v > 0x00ff_ffff_ffff_ffff {
        // 9 байт: 8 групп по 7 бит и последний байт целиком
        let mut buf = [0u8; 9];
        buf[8] = v as u8;
        v >>= 8;
        for i in (0..8).rev() {
            buf[i] = ((v & 0x7f) as u8) | 0x80;
            v >>= 7;
        }
        out.extend_from_slice(&buf);
        return;
    }
    let mut tmp = vec![(v & 0x7f) as u8];
    v >>= 7;
    while v > 0 {
        tmp.push(((v & 0x7f) as u8) | 0x80);
        v >>= 7;
    }
    tmp.reverse();
    out.extend_from_slice(&tmp);
}

fn varint_len(v: u64) -> usize {
    let mut b = vec![];
    varint(v, &mut b);
    b.len()
}

/// Запись (record format): заголовок с типами полей, затем значения.
pub fn record(cells: &[Cell]) -> Vec<u8> {
    let mut types = vec![];
    let mut body = vec![];
    for c in cells {
        match c {
            Cell::Null => varint(0, &mut types),
            Cell::Int(0) => varint(8, &mut types),
            Cell::Int(1) => varint(9, &mut types),
            Cell::Int(n) => {
                let n = *n;
                let (t, len) = if (-128..=127).contains(&n) {
                    (1, 1)
                } else if (-32768..=32767).contains(&n) {
                    (2, 2)
                } else if (-8_388_608..=8_388_607).contains(&n) {
                    (3, 3)
                } else if (-2_147_483_648..=2_147_483_647).contains(&n) {
                    (4, 4)
                } else if (-140_737_488_355_328..=140_737_488_355_327).contains(&n) {
                    (5, 6)
                } else {
                    (6, 8)
                };
                varint(t, &mut types);
                body.extend_from_slice(&n.to_be_bytes()[8 - len..]);
            }
            Cell::Real(f) => {
                varint(7, &mut types);
                body.extend_from_slice(&f.to_be_bytes());
            }
            Cell::Text(s) => {
                varint(s.len() as u64 * 2 + 13, &mut types);
                body.extend_from_slice(s.as_bytes());
            }
        }
    }
    // длина заголовка включает собственный varint
    let mut hlen = types.len() + 1;
    while varint_len(hlen as u64) + types.len() != hlen {
        hlen = varint_len(hlen as u64) + types.len();
    }
    let mut out = vec![];
    varint(hlen as u64, &mut out);
    out.extend_from_slice(&types);
    out.extend_from_slice(&body);
    out
}

struct Pages {
    list: Vec<Vec<u8>>, // list[0] — страница 1
}

impl Pages {
    fn alloc(&mut self) -> u32 {
        self.list.push(vec![0; PAGE]);
        self.list.len() as u32
    }

    fn set(&mut self, n: u32, data: Vec<u8>) {
        self.list[n as usize - 1] = data;
    }
}

/// Ячейка с payload: локальная часть и, если не помещается, цепочка страниц переполнения.
fn payload_cell(pages: &mut Pages, prefix: Vec<u8>, payload: &[u8], max_local: usize) -> Vec<u8> {
    let p = payload.len();
    let mut cell = prefix;
    if p <= max_local {
        cell.extend_from_slice(payload);
        return cell;
    }
    let m = ((USABLE - 12) * 32 / 255) - 23;
    let k = m + ((p - m) % (USABLE - 4));
    let local = if k <= max_local { k } else { m };
    cell.extend_from_slice(&payload[..local]);
    let chunks: Vec<&[u8]> = payload[local..].chunks(USABLE - 4).collect();
    let numbers: Vec<u32> = chunks.iter().map(|_| pages.alloc()).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let mut pg = vec![0u8; PAGE];
        let next = numbers.get(i + 1).copied().unwrap_or(0);
        pg[..4].copy_from_slice(&next.to_be_bytes());
        pg[4..4 + chunk.len()].copy_from_slice(chunk);
        pages.set(numbers[i], pg);
    }
    cell.extend_from_slice(&numbers[0].to_be_bytes());
    cell
}

/// Страница b-дерева: `start` — смещение заголовка (100 у страницы 1), `right` — правый ребёнок внутренней страницы.
fn page_bytes(kind: u8, cells: &[Vec<u8>], right: Option<u32>, start: usize) -> Vec<u8> {
    let mut pg = vec![0u8; PAGE];
    let head = if right.is_some() { 12 } else { 8 };
    let mut end = PAGE;
    let mut ptrs = vec![];
    for c in cells {
        end -= c.len();
        pg[end..end + c.len()].copy_from_slice(c);
        ptrs.push(end as u16);
    }
    pg[start] = kind;
    pg[start + 3..start + 5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
    pg[start + 5..start + 7].copy_from_slice(&(end as u16).to_be_bytes());
    if let Some(r) = right {
        pg[start + 8..start + 12].copy_from_slice(&r.to_be_bytes());
    }
    for (i, p) in ptrs.iter().enumerate() {
        let at = start + head + 2 * i;
        pg[at..at + 2].copy_from_slice(&p.to_be_bytes());
    }
    pg
}

fn fits(cells: &[Vec<u8>], extra: &[u8], head: usize, start: usize) -> bool {
    let used: usize = cells.iter().map(|c| c.len() + 2).sum::<usize>() + extra.len() + 2;
    start + head + used <= PAGE
}

/// Размеры групп детей одной внутренней страницы: поровну, не больше `cap`, в каждой не меньше двух.
fn groups(n: usize, cap: usize) -> Vec<usize> {
    let k = n.div_ceil(cap.max(2));
    let (base, rem) = (n / k, n % k);
    (0..k).map(|i| base + usize::from(i < rem)).collect()
}

/// Внутренние уровни дерева таблицы: (страница, наибольший rowid) детей -> корень в странице `root`.
fn table_interior(pages: &mut Pages, mut level: Vec<(u32, i64)>, root: u32) {
    let cap = (PAGE - 12) / (4 + 9 + 2) + 1;
    loop {
        let sizes = groups(level.len(), cap);
        let mut out = vec![];
        let mut at = 0;
        for size in &sizes {
            let part = &level[at..at + size];
            at += size;
            let cells: Vec<Vec<u8>> = part[..size - 1]
                .iter()
                .map(|(child, key)| {
                    let mut c = child.to_be_bytes().to_vec();
                    varint(*key as u64, &mut c);
                    c
                })
                .collect();
            let (right, key) = part[size - 1];
            let page = page_bytes(0x05, &cells, Some(right), 0);
            if sizes.len() == 1 {
                pages.set(root, page);
                return;
            }
            let n = pages.alloc();
            pages.set(n, page);
            out.push((n, key));
        }
        level = out;
    }
}

fn build_table(pages: &mut Pages, rows: &[Vec<Cell>], root: u32) {
    let max_local = USABLE - 35;
    let mut leaves: Vec<(Vec<Vec<u8>>, i64)> = vec![];
    let mut cells: Vec<Vec<u8>> = vec![];
    let mut last = 0i64;
    for (i, row) in rows.iter().enumerate() {
        let rowid = i as i64 + 1;
        let rec = record(row);
        let mut prefix = vec![];
        varint(rec.len() as u64, &mut prefix);
        varint(rowid as u64, &mut prefix);
        let cell = payload_cell(pages, prefix, &rec, max_local);
        if !cells.is_empty() && !fits(&cells, &cell, 8, 0) {
            leaves.push((std::mem::take(&mut cells), last));
        }
        cells.push(cell);
        last = rowid;
    }
    leaves.push((cells, last));
    if leaves.len() == 1 {
        pages.set(root, page_bytes(0x0d, &leaves[0].0, None, 0));
        return;
    }
    let level: Vec<(u32, i64)> = leaves
        .into_iter()
        .map(|(cells, key)| {
            let n = pages.alloc();
            pages.set(n, page_bytes(0x0d, &cells, None, 0));
            (n, key)
        })
        .collect();
    table_interior(pages, level, root);
}

/// Ячейка индекса: payload (запись ключа) целиком на странице.
fn index_cell(key: &[u8]) -> Vec<u8> {
    let mut c = vec![];
    varint(key.len() as u64, &mut c);
    c.extend_from_slice(key);
    c
}

fn build_index(pages: &mut Pages, keys: &[Vec<u8>], root: u32) {
    let cells: Vec<Vec<u8>> = keys.iter().map(|k| index_cell(k)).collect();
    let widest = cells.iter().map(Vec::len).max().unwrap_or(0) + 2;
    let cap = ((PAGE - 8) / widest).max(2);
    if cells.len() <= cap {
        pages.set(root, page_bytes(0x0a, &cells, None, 0));
        return;
    }
    // листья по `cap` ключей; ключ между соседними листьями поднимается во внутреннюю страницу (в листьях его нет)
    let mut children: Vec<u32> = vec![];
    let mut dividers: Vec<Vec<u8>> = vec![];
    let mut rest = &cells[..];
    while !rest.is_empty() {
        // последний лист не остаётся пустым: перед единственным оставшимся ключом лист берёт на один меньше
        let take = if rest.len() > cap && rest.len() - cap == 1 {
            cap - 1
        } else {
            cap.min(rest.len())
        };
        let n = pages.alloc();
        pages.set(n, page_bytes(0x0a, &rest[..take], None, 0));
        children.push(n);
        rest = &rest[take..];
        if let Some((d, tail)) = rest.split_first() {
            dividers.push(d.clone());
            rest = tail;
        }
    }
    // внутренние уровни: дети c0 d0 c1 d1 ... cn; ячейка — (левый ребёнок, ключ)
    let cap = ((PAGE - 12) / (widest + 4)).max(2) + 1;
    loop {
        let sizes = groups(children.len(), cap);
        let (mut next, mut up) = (vec![], vec![]);
        let mut at = 0;
        for size in &sizes {
            let cells: Vec<Vec<u8>> = (at..at + size - 1)
                .map(|i| {
                    let mut c = children[i].to_be_bytes().to_vec();
                    c.extend_from_slice(&dividers[i]);
                    c
                })
                .collect();
            let right = children[at + size - 1];
            at += size;
            let page = page_bytes(0x02, &cells, Some(right), 0);
            if sizes.len() == 1 {
                pages.set(root, page);
                return;
            }
            let n = pages.alloc();
            pages.set(n, page);
            next.push(n);
            if let Some(d) = dividers.get(at - 1) {
                up.push(d.clone());
            }
        }
        children = next;
        dividers = up;
    }
}

/// Весь файл базы. `change` — счётчик изменений файла (у прежнего файла +1: читатели сбрасывают кэш страниц).
pub fn write(table: &Table, change: u32) -> Result<Vec<u8>, String> {
    let mut pages = Pages { list: vec![] };
    pages.alloc(); // 1 — sqlite_master
    let table_root = pages.alloc();
    let index_root = table.unique.map(|_| pages.alloc());
    let mut master = vec![vec![
        Cell::Text("table".into()),
        Cell::Text(table.name.into()),
        Cell::Text(table.name.into()),
        Cell::Int(table_root as i64),
        Cell::Text(table.sql.into()),
    ]];
    if let (Some((iname, _)), Some(root)) = (table.unique, index_root) {
        master.push(vec![
            Cell::Text("index".into()),
            Cell::Text(iname.into()),
            Cell::Text(table.name.into()),
            Cell::Int(root as i64),
            Cell::Null,
        ]);
    }
    build_table(&mut pages, table.rows, table_root);
    if let (Some((_, col)), Some(root)) = (table.unique, index_root) {
        let mut keys: Vec<(String, i64)> = vec![];
        for (i, row) in table.rows.iter().enumerate() {
            let Some(Cell::Text(v)) = row.get(col) else {
                return Err("значение уникальной колонки — не строка".into());
            };
            keys.push((v.clone(), i as i64 + 1));
        }
        // BINARY: побайтовое сравнение UTF-8
        keys.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()).then(a.1.cmp(&b.1)));
        if keys.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err("повтор значения уникальной колонки".into());
        }
        let max_local = ((USABLE - 12) * 64 / 255) - 23;
        let recs: Vec<Vec<u8>> = keys
            .iter()
            .map(|(k, id)| record(&[Cell::Text(k.clone()), Cell::Int(*id)]))
            .collect();
        if recs.iter().any(|r| r.len() > max_local) {
            return Err("ключ индекса слишком длинный".into());
        }
        build_index(&mut pages, &recs, root);
    }
    // схема — на странице 1 после заголовка файла
    let mut cells = vec![];
    for (i, row) in master.iter().enumerate() {
        let rec = record(row);
        let mut cell = vec![];
        varint(rec.len() as u64, &mut cell);
        varint(i as u64 + 1, &mut cell);
        cell.extend_from_slice(&rec);
        cells.push(cell);
    }
    if !fits(&cells[1..], &cells[0], 8, 100) {
        return Err("схема не помещается на первую страницу".into());
    }
    let mut first = page_bytes(0x0d, &cells, None, 100);
    let n = pages.list.len() as u32;
    first[..16].copy_from_slice(b"SQLite format 3\0");
    first[16..18].copy_from_slice(&(PAGE as u16).to_be_bytes());
    first[18] = 1; // журнал отката (не WAL)
    first[19] = 1;
    first[20] = 0;
    first[21] = 64;
    first[22] = 32;
    first[23] = 32;
    first[24..28].copy_from_slice(&change.to_be_bytes());
    first[28..32].copy_from_slice(&n.to_be_bytes());
    // 32..40: свободных страниц нет
    first[40..44].copy_from_slice(&change.max(1).to_be_bytes()); // schema cookie
    first[44..48].copy_from_slice(&4u32.to_be_bytes());
    first[56..60].copy_from_slice(&1u32.to_be_bytes()); // UTF-8
    first[92..96].copy_from_slice(&change.to_be_bytes());
    first[96..100].copy_from_slice(&VERSION.to_be_bytes());
    pages.set(1, first);
    Ok(pages.list.concat())
}

/// Счётчик изменений из заголовка файла (0 — не SQLite или файла нет).
pub fn change_counter(data: &[u8]) -> u32 {
    if data.len() < 100 || &data[..16] != b"SQLite format 3\0" {
        return 0;
    }
    u32::from_be_bytes([data[24], data[25], data[26], data[27]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const SQL: &str =
        "CREATE TABLE relay (\n code TEXT PRIMARY KEY, n INTEGER, x REAL, body TEXT\n )";

    fn rows(n: usize, big: usize) -> Vec<Vec<Cell>> {
        (0..n)
            .map(|i| {
                vec![
                    Cell::Text(format!("{:064x}", i * 7919 % 100_003)),
                    Cell::Int(i as i64 * 1_000_003 - 70_000),
                    Cell::Real(i as f64 + 0.5),
                    if i % 3 == 0 {
                        Cell::Null
                    } else {
                        Cell::Text("ж".repeat(big * (i % 5)))
                    },
                ]
            })
            .collect()
    }

    fn check(n: usize, big: usize) {
        let data = rows(n, big);
        let bytes = write(
            &Table {
                name: "relay",
                sql: SQL,
                rows: &data,
                unique: Some(("sqlite_autoindex_relay_1", 0)),
            },
            7,
        )
        .unwrap();
        assert_eq!(bytes.len() % PAGE, 0);
        // проверка внешним sqlite3: BF_SQLITE_DUMP=<папка> — файлы для `PRAGMA integrity_check`
        if let Some(dir) = std::env::var_os("BF_SQLITE_DUMP") {
            let path = std::path::Path::new(&dir).join(format!("t{n}_{big}.sqlite3"));
            std::fs::write(path, &bytes).unwrap();
        }
        assert_eq!(change_counter(&bytes), 7);
        let all = crate::sqlite::read_bytes(&bytes).unwrap();
        let got = &all["relay"];
        assert_eq!(got.len(), n);
        for (row, want) in got.iter().zip(&data) {
            let cell = |v: &Value| match v {
                Value::Null => Cell::Null,
                Value::String(s) => Cell::Text(s.clone()),
                Value::Number(x) if x.is_f64() => Cell::Real(x.as_f64().unwrap()),
                Value::Number(x) => Cell::Int(x.as_i64().unwrap()),
                _ => unreachable!(),
            };
            let have: Vec<Cell> = ["code", "n", "x", "body"]
                .iter()
                .map(|k| cell(&row[*k]))
                .collect();
            assert_eq!(&have, want);
        }
    }

    #[test]
    fn roundtrip_small_and_large() {
        check(0, 0);
        check(1, 10);
        check(5, 3000); // переполнение
        check(400, 200); // несколько листьев, внутренние страницы таблицы и индекса
        check(3000, 1); // индекс в несколько уровней
    }

    #[test]
    fn varints_and_records() {
        for v in [0u64, 127, 128, 16383, 16384, 1 << 56, u64::MAX] {
            let mut b = vec![];
            varint(v, &mut b);
            assert_eq!(b.len(), varint_len(v));
        }
        let r = record(&[
            Cell::Int(0),
            Cell::Int(1),
            Cell::Int(-1),
            Cell::Int(i64::MIN),
        ]);
        assert_eq!(r[..5], [5, 8, 9, 1, 6]);
    }
}
