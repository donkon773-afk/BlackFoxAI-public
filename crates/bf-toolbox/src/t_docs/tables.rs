//! Таблица CSV и точные числа (tools_data.py `_read_csv`, `_csv_bytes`, `_num`, `_dec`).

use super::arc::py_strip;

pub const MAX_COLS: usize = 256;
const MAX_NAME: usize = 128;
const FIELD_LIMIT: usize = 131_072; // csv.field_size_limit()

pub fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit - 1).chain(['…']).collect()
}

/// Строки таблицы, которые `csv.reader(strict=True)` отдаёт по одной.
struct Reader<'a> {
    text: &'a str,
    delimiter: char,
}

impl Reader<'_> {
    /// Следующая запись; Err — `csv.Error`.
    fn record(&mut self) -> Option<Result<Vec<String>, String>> {
        #[derive(PartialEq)]
        enum At {
            Start,
            Plain,
            Quoted,
            AfterQuote,
        }
        if self.text.is_empty() {
            return None;
        }
        let (mut fields, mut field, mut size, mut at) = (vec![], String::new(), 0usize, At::Start);
        let mut chars = self.text.char_indices().peekable();
        let mut touched = false;
        while let Some((i, c)) = chars.next() {
            let newline = c == '\n' || c == '\r';
            if newline && at != At::Quoted {
                let crlf = c == '\r' && matches!(chars.peek(), Some((_, '\n')));
                self.text = &self.text[i + 1 + usize::from(crlf)..];
                if touched {
                    fields.push(field);
                }
                return Some(Ok(fields));
            }
            touched = true;
            let mut add = |c: char| {
                size += 1;
                field.push(c);
                size <= FIELD_LIMIT
            };
            let fits = match at {
                At::Quoted if c == '"' => {
                    at = At::AfterQuote;
                    true
                }
                At::Quoted => add(c),
                At::Start if c == '"' => {
                    at = At::Quoted;
                    true
                }
                _ if c == self.delimiter => {
                    fields.push(std::mem::take(&mut field));
                    (size, at) = (0, At::Start);
                    true
                }
                At::AfterQuote if c == '"' => {
                    at = At::Quoted;
                    add(c)
                }
                At::AfterQuote => return Some(Err(format!("'{}' expected after '\"'", self.delimiter))),
                _ => {
                    at = At::Plain;
                    add(c)
                }
            };
            if !fits {
                return Some(Err(format!("field larger than field limit ({FIELD_LIMIT})")));
            }
        }
        self.text = "";
        if at == At::Quoted {
            return Some(Err("unexpected end of data".into()));
        }
        fields.push(field);
        Some(Ok(fields))
    }
}

fn pick_delimiter(text: &str) -> char {
    let first: String = text.split('\n').next().unwrap_or("").chars().take(4000).collect();
    let count = |d: char| first.matches(d).count();
    [';', '\t'].into_iter().fold(',', |best, d| if count(d) > count(best) { d } else { best })
}

pub struct Table {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// `_read_csv`: заголовки уникальны и непусты; строки выровнены по заголовку.
pub fn read_csv(text: &str, delimiter: &str, max_rows: usize) -> Result<Table, String> {
    let delimiter = match delimiter {
        "comma" => ',',
        "semicolon" => ';',
        "tab" => '\t',
        _ => pick_delimiter(text),
    };
    let mut reader = Reader { text, delimiter };
    let mut record = || reader.record().transpose().map_err(|e| format!("Некорректный CSV: {e}"));
    let header = record()?;
    let mut rows: Vec<Vec<String>> = vec![];
    while let Some(fields) = record()? {
        if rows.len() >= max_rows {
            let shown = match max_rows / 1000 {
                0 => max_rows.to_string(),
                k => format!("{k} {:03}", max_rows % 1000),
            };
            return Err(format!("В таблице больше {shown} строк — обработайте файл частями или уменьшите его"));
        }
        rows.push(fields);
    }
    let header = header.ok_or("В CSV нет строки заголовков — первой строкой должны идти названия столбцов")?;
    let mut header: Vec<String> = header.iter().map(|n| py_strip(n).to_string()).collect();
    let filled = |c: &String| !py_strip(c).is_empty();
    while header.last().is_some_and(String::is_empty) {
        let index = header.len() - 1;
        if rows.iter().any(|r| r.get(index).is_some_and(filled)) {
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
    let mut sorted: Vec<&String> = header.iter().collect();
    sorted.sort();
    if let Some(w) = sorted.windows(2).find(|w| w[0] == w[1]) {
        return Err(format!("Столбец «{}» встречается в заголовке дважды — задайте столбцам разные имена", w[0]));
    }
    if let Some(name) = header.iter().find(|n| n.chars().count() > MAX_NAME) {
        let start: String = name.chars().take(40).collect();
        return Err(format!("Имя столбца длиннее {MAX_NAME} символов: «{start}…»"));
    }
    let width = header.len();
    for (i, row) in rows.iter_mut().enumerate() {
        if row.iter().skip(width).any(filled) {
            return Err(format!(
                "В строке {} значений {}, а столбцов {width} — проверьте разделитель",
                i + 2,
                row.len()
            ));
        }
        row.resize(width, String::new());
    }
    Ok(Table { header, rows })
}

/// `_csv_bytes`: апостроф у ячеек, начинающихся с = + - @ (защита от формул в Excel и подобных).
pub fn csv_bytes<'a>(rows: impl Iterator<Item = Vec<&'a str>>) -> Vec<u8> {
    let mut out = String::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let guard = if cell.starts_with(['=', '+', '-', '@']) { "'" } else { "" };
            if cell.contains([',', '"', '\r', '\n']) || (cell.is_empty() && row.len() == 1) {
                out += &format!("\"{guard}{}\"", cell.replace('"', "\"\""));
            } else {
                out.push_str(guard);
                out.push_str(cell);
            }
        }
        out.push_str("\r\n");
    }
    out.into_bytes()
}

/// `_num` + `_dec`: число из ячейки в виде без экспоненты или None. Границы — 52 цифры, порядок −18…34.
pub fn number(cell: &str) -> Option<String> {
    let token = py_strip(cell);
    if token.is_empty() || token.len() > 80 || !token.is_ascii() {
        return None;
    }
    let (sign, body) = match token.as_bytes()[0] {
        b'-' => ("-", &token[1..]),
        b'+' => ("", &token[1..]),
        _ => ("", token),
    };
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let (whole, part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = [whole, part].concat();
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(&digits) {
        return None;
    }
    let exponent = match exponent {
        Some(e) => {
            let bare = e.strip_prefix(['+', '-']).unwrap_or(e);
            let n: i64 = if all_digits(bare) { bare.parse().unwrap_or(i64::from(i32::MAX)) } else { return None };
            if e.starts_with('-') { -n } else { n }
        }
        None => 0,
    };
    let exponent = exponent.checked_sub(part.len() as i64)?;
    let digits = digits.trim_start_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let adjusted = exponent.checked_add(digits.len() as i64 - 1)?;
    if digits.len() > 52 || !(-18..=34).contains(&exponent) || adjusted >= 34 {
        return None;
    }
    Some(if exponent >= 0 {
        let zeros = if digits == "0" { 0 } else { exponent as usize };
        format!("{sign}{digits}{}", "0".repeat(zeros))
    } else {
        let after = exponent.unsigned_abs() as usize;
        let padded = format!("{digits:0>width$}", width = after + 1);
        let (a, b) = padded.split_at(padded.len() - after);
        format!("{sign}{a}.{b}")
    })
}

/// Ведущие нули: «007» и «-01» — похоже на код, такое число портить нельзя.
pub fn is_id_like(token: &str) -> bool {
    let body = token.strip_prefix(['+', '-']).unwrap_or(token).as_bytes();
    body.first() == Some(&b'0') && body.get(1).is_some_and(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Значения сняты с `format(Decimal(x), "f")`.
    #[test]
    fn decimals() {
        for (s, want) in [
            ("0e3", "0"), ("-0", "-0"), ("0.00", "0.00"), ("1e3", "1000"), ("+5", "5"), (".5", "0.5"), ("5.", "5"),
            ("1E-3", "0.001"), ("00012", "12"), ("0e-3", "0.000"), ("1.50e2", "150"), ("-.0", "-0.0"), (" 7 ", "7"),
        ] {
            assert_eq!(number(s).as_deref(), Some(want), "{s}");
        }
        for s in ["", ".", "1e", "1,5", "0x1", "1e35", "1e-19", "NaN", "1_0", "--1", "٣", "1e99999999999999999999"] {
            assert_eq!(number(s), None, "{s}");
        }
        assert!(number(&"9".repeat(34)).is_some() && number(&"9".repeat(35)).is_none());
    }

    #[test]
    fn csv_records() {
        let read = |t: &str| {
            let mut r = Reader { text: t, delimiter: ',' };
            std::iter::from_fn(|| r.record()).collect::<Result<Vec<_>, _>>()
        };
        assert_eq!(read("a,\"b\"\"c\r\nd\"\r\n\r\n,\rx").unwrap(), vec![
            vec!["a", "b\"c\r\nd"], vec![], vec!["", ""], vec!["x"]
        ]);
        assert_eq!(read("\"a\" ,b").unwrap_err(), "',' expected after '\"'");
        assert_eq!(read("\"a").unwrap_err(), "unexpected end of data");
        assert!(read(&"x".repeat(FIELD_LIMIT)).is_ok() && read(&"x".repeat(FIELD_LIMIT + 1)).is_err());
    }

    #[test]
    fn csv_out() {
        let rows = [vec![""], vec![], vec!["=1", "a,b", "\"q\"", " x"], vec!["-1", ""]];
        let text = String::from_utf8(csv_bytes(rows.into_iter())).unwrap();
        assert_eq!(text, "\"\"\r\n\r\n'=1,\"a,b\",\"\"\"q\"\"\", x\r\n'-1,\r\n");
    }
}
