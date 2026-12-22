//! CSV: разбор как у `csv.reader(strict=True)` и запись как у `csv.writer` (диалект excel).

use std::collections::HashSet;

pub const MAX_ROWS: usize = 20_000;
pub const MAX_COLS: usize = 256;
const MAX_NAME: usize = 128;
/// `csv.field_size_limit()` по умолчанию.
const MAX_FIELD: usize = 131_072;

pub type Table = (Vec<String>, Vec<Vec<String>>);

/// «20 000»: разряды через пробел.
pub fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn pick_delim(text: &str) -> char {
    let first: String = text.split('\n').next().unwrap_or("").chars().take(4000).collect();
    let count = |d: char| first.chars().filter(|c| *c == d).count();
    let mut best = ',';
    for d in [';', '\t'] {
        if count(d) > count(best) {
            best = d;
        }
    }
    best
}

#[derive(PartialEq)]
enum State {
    Record,
    Start,
    Field,
    Quoted,
    QuoteInQuoted,
    /// После перевода строки внутри записи: дальше может идти только конец строки.
    Eol,
}

/// Построчный разбор: строки делятся по `\n`, `\r\n` и `\r`, запись может занимать несколько строк.
struct Reader<'a> {
    text: std::iter::Peekable<std::str::Chars<'a>>,
    delim: char,
    state: State,
    field: String,
    len: usize,
}

impl Reader<'_> {
    fn add(&mut self, c: char) -> Result<(), String> {
        if self.len >= MAX_FIELD {
            return Err(format!("field larger than field limit ({MAX_FIELD})"));
        }
        self.len += 1;
        self.field.push(c);
        Ok(())
    }

    fn save(&mut self, row: &mut Vec<String>) {
        row.push(std::mem::take(&mut self.field));
        self.len = 0;
    }

    /// Один символ или конец строки (`None`).
    fn step(&mut self, c: Option<char>, row: &mut Vec<String>) -> Result<(), String> {
        let newline = matches!(c, None | Some('\n' | '\r'));
        let after = if c.is_none() { State::Record } else { State::Eol };
        if self.state == State::Record {
            if newline {
                self.state = after;
                return Ok(());
            }
            self.state = State::Start;
        }
        match self.state {
            State::Record => {}
            State::Eol => match newline {
                true if c.is_none() => self.state = State::Record,
                true => {}
                false => {
                    return Err("new-line character seen in unquoted field - do you need to open the file with \
                                newline=''?"
                        .into())
                }
            },
            State::Quoted => match c {
                None => {}
                Some('"') => self.state = State::QuoteInQuoted,
                Some(c) => self.add(c)?,
            },
            State::QuoteInQuoted if c == Some('"') => {
                self.add('"')?;
                self.state = State::Quoted;
            }
            State::Start if c == Some('"') => self.state = State::Quoted,
            _ if newline => {
                self.save(row);
                self.state = after;
            }
            _ if c == Some(self.delim) => {
                self.save(row);
                self.state = State::Start;
            }
            State::QuoteInQuoted => return Err(format!("'{}' expected after '\"'", self.delim)),
            State::Start | State::Field => {
                self.state = State::Field;
                self.add(c.unwrap_or('\n'))?;
            }
        }
        Ok(())
    }

    /// Следующая запись; `None` — конец текста.
    fn next(&mut self) -> Result<Option<Vec<String>>, String> {
        let mut row = vec![];
        loop {
            if self.text.peek().is_none() {
                return if self.state == State::Quoted { Err("unexpected end of data".into()) } else { Ok(None) };
            }
            while let Some(c) = self.text.next() {
                self.step(Some(c), &mut row)?;
                if c == '\n' || (c == '\r' && self.text.peek() != Some(&'\n')) {
                    break;
                }
            }
            self.step(None, &mut row)?;
            if self.state == State::Record {
                return Ok(Some(row));
            }
        }
    }
}

/// `_read_csv`: заголовки уникальны и непусты, строки выровнены по заголовку.
pub fn read(text: &str, delim: &str, max_rows: usize) -> Result<Table, String> {
    let delim = match delim {
        "comma" => ',',
        "semicolon" => ';',
        "tab" => '\t',
        _ => pick_delim(text),
    };
    let mut reader =
        Reader { text: text.chars().peekable(), delim, state: State::Record, field: String::new(), len: 0 };
    let bad = |e: String| format!("Некорректный CSV: {e}");
    let header = reader.next().map_err(bad)?;
    let mut rows = vec![];
    while let Some(row) = reader.next().map_err(bad)? {
        if rows.len() >= max_rows {
            return Err(format!(
                "В таблице больше {} строк — обработайте файл частями или уменьшите его",
                thousands(max_rows)
            ));
        }
        rows.push(row);
    }
    let Some(header) = header else {
        return Err("В CSV нет строки заголовков — первой строкой должны идти названия столбцов".into());
    };
    let mut header: Vec<String> = header.iter().map(|n| super::strip(n).to_string()).collect();
    while header.last().is_some_and(String::is_empty) {
        let index = header.len() - 1;
        if rows.iter().any(|r| r.get(index).is_some_and(|c| !super::strip(c).is_empty())) {
            return Err(format!("У столбца {} нет имени в заголовке — задайте ему название", index + 1));
        }
        header.pop();
    }
    if header.is_empty() {
        return Err("В CSV не нашлось ни одного столбца с именем".into());
    }
    if header.iter().any(String::is_empty) {
        return Err("В заголовке есть пустое имя столбца".into());
    }
    if header.len() > MAX_COLS {
        return Err(format!("Слишком широкая таблица: {} столбцов, допустимо {MAX_COLS}", header.len()));
    }
    let mut seen = HashSet::new();
    if let Some(name) = header.iter().filter(|n| !seen.insert(n.as_str())).min() {
        return Err(format!("Столбец «{name}» встречается в заголовке дважды — задайте столбцам разные имена"));
    }
    if let Some(name) = header.iter().find(|n| n.chars().count() > MAX_NAME) {
        return Err(format!("Имя столбца длиннее {MAX_NAME} символов: «{}…»", crate::py::clip(name, 40)));
    }
    let width = header.len();
    for (i, row) in rows.iter_mut().enumerate() {
        if row.len() > width && row[width..].iter().any(|c| !super::strip(c).is_empty()) {
            return Err(format!(
                "В строке {} значений {}, а столбцов {width} — проверьте разделитель",
                i + 2,
                row.len()
            ));
        }
        row.resize(width, String::new());
    }
    Ok((header, rows))
}

/// `_csv_bytes`: ячейки, начинающиеся с = + - @, помечаются апострофом — защита от формул в табличных программах.
pub fn write<R: AsRef<[String]>>(rows: impl IntoIterator<Item = R>) -> Vec<u8> {
    let mut out = String::new();
    for row in rows {
        let row = row.as_ref();
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let guard = if cell.starts_with(['=', '+', '-', '@']) { "'" } else { "" };
            // одинокая пустая ячейка пишется кавычками, иначе строка исчезла бы при чтении
            if cell.contains([',', '"', '\r', '\n']) || (row.len() == 1 && cell.is_empty()) {
                out.extend(["\"", guard, &cell.replace('"', "\"\""), "\""]);
            } else {
                out.extend([guard, cell]);
            }
        }
        out.push_str("\r\n");
    }
    out.into_bytes()
}
