//! Поиск по документам и точные расчёты по таблице (hub_program_tools.py `execute`): `search` — как FTS5
//! `unicode61 remove_diacritics 2` с ранжированием bm25 (bf_db::search), `aggregate` — CSV/JSON с десятичной
//! арифметикой без потери точности (как `decimal.Decimal` с точностью 64 знака).

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use serde_json::{json, Map, Value};

pub const MAX_BYTES: usize = 256 * 1024;
const MAX_DOCUMENTS: usize = 512;
const MAX_ROWS: usize = 4096;
const MAX_COLUMNS: usize = 64;
const MAX_GROUPS: usize = 256;
const MAX_QUOTE: usize = 240;
const MAX_HITS: i64 = 20;
const MAX_SKIP_EXAMPLES: usize = 10;

/// Ошибка операции: (имя класса исключения Python, текст).
type Picked = (Vec<String>, Option<Dec>);

#[derive(Debug)]
pub struct ToolError(pub &'static str, pub String);

type R<T> = Result<T, ToolError>;

fn verr(m: impl Into<String>) -> ToolError {
    ToolError("ValueError", m.into())
}

fn object(obj: &Value, required: &[&str], optional: &[&str]) -> R<()> {
    let Some(m) = obj.as_object() else {
        return Err(verr("Неверные или отсутствующие поля запроса"));
    };
    if required.iter().any(|k| !m.contains_key(*k))
        || m.keys()
            .any(|k| !required.contains(&k.as_str()) && !optional.contains(&k.as_str()))
    {
        return Err(verr("Неверные или отсутствующие поля запроса"));
    }
    Ok(())
}

fn text<'a>(v: &'a Value, label: &str, limit: usize, nonempty: bool) -> R<&'a str> {
    match v {
        Value::String(s) if s.chars().count() <= limit && (!nonempty || !s.trim().is_empty()) => {
            Ok(s)
        }
        _ => Err(verr(format!("Ожидался текст {label} до {limit} символов"))),
    }
}

/// `execute(op, params)`.
pub fn execute(op: &str, params: &Value) -> R<Value> {
    match op {
        "search" => search(params),
        "aggregate" => aggregate(params),
        _ => Err(verr("Неизвестная операция")),
    }
}

// ---- search -------------------------------------------------------------------------------------------------------

/// Токены с позицией первого символа (в кодовых точках).
fn tokens_at(text: &str) -> Vec<(usize, String)> {
    let mut out = vec![];
    let mut start = None;
    let mut cur = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if c.is_alphanumeric() || matches!(*c as u32, 0xE000..=0xF8FF) {
            if start.is_none() {
                start = Some(i);
            }
            cur.push(*c);
        } else if let Some(s) = start.take() {
            out.push((s, std::mem::take(&mut cur)));
        }
    }
    if let Some(s) = start {
        out.push((s, cur));
    }
    out.into_iter()
        .filter_map(|(s, t)| {
            bf_db::search::tokenize(&t)
                .into_iter()
                .next()
                .map(|t| (s, t))
        })
        .collect()
}

fn search(params: &Value) -> R<Value> {
    object(params, &["documents", "query"], &["limit"])?;
    let docs = match params["documents"].as_array() {
        Some(d) if d.len() <= MAX_DOCUMENTS => d,
        _ => return Err(verr(format!("Допустимо до {MAX_DOCUMENTS} документов"))),
    };
    let query = text(&params["query"], "запроса", 160, true)?;
    let mut words: Vec<String> = vec![];
    let mut cur = String::new();
    for c in query.chars().chain(std::iter::once(' ')) {
        if c.is_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            let w = std::mem::take(&mut cur);
            if !words.contains(&w) {
                words.push(w);
            }
        }
    }
    if !(1..=20).contains(&words.len()) {
        return Err(verr("В запросе нужно от 1 до 20 слов или чисел"));
    }
    let limit = match params.get("limit") {
        None => 5,
        Some(Value::Number(n)) if n.as_i64().is_some_and(|l| (1..=MAX_HITS).contains(&l)) => {
            n.as_i64().unwrap_or(5)
        }
        _ => return Err(verr(format!("limit должен быть от 1 до {MAX_HITS}"))),
    };
    let mut sources: Vec<(String, String)> = vec![];
    let mut size = 0usize;
    for doc in docs {
        object(doc, &["id", "text"], &[])?;
        let sid = text(&doc["id"], "ID", 128, true)?;
        let source = text(&doc["text"], "документа", MAX_BYTES, false)?;
        size += source.len() + sid.len();
        if size > MAX_BYTES {
            return Err(verr(format!(
                "Суммарный размер документов превышает {MAX_BYTES} байт UTF-8"
            )));
        }
        if sources.iter().any(|(s, _)| s == sid) || sid.contains('\0') || source.contains('\0') {
            return Err(verr("Требуются уникальные ID и текст без NUL"));
        }
        sources.push((sid.to_string(), source.to_string()));
    }
    let terms: Vec<bf_db::search::Term> = words
        .iter()
        .flat_map(|w| bf_db::search::tokenize(w))
        .map(|t| bf_db::search::Term {
            text: t,
            prefix: false,
        })
        .collect();
    let wanted: HashSet<&str> = terms.iter().map(|t| t.text.as_str()).collect();
    let mut ix = bf_db::search::Index::new();
    for (i, (_, body)) in sources.iter().enumerate() {
        ix.add(i as i64, body);
    }
    let mut found = ix.search(&terms, bf_db::search::Mode::Any);
    found.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| sources[a.0 as usize].0.cmp(&sources[b.0 as usize].0))
    });
    let total = found.len();
    let mut hits = vec![];
    for (i, score) in found.iter().take(limit as usize) {
        let (sid, source) = &sources[*i as usize];
        let loc = tokens_at(source)
            .into_iter()
            .find(|(_, t)| wanted.contains(t.as_str()))
            .map(|(s, _)| s)
            .unwrap_or(0);
        let chars: Vec<char> = source.chars().collect();
        let n = chars.len();
        let start = (loc as i64 - 48).min(n as i64 - MAX_QUOTE as i64).max(0) as usize;
        let end = n.min(start + MAX_QUOTE);
        let quote: String = chars[start..end].iter().collect();
        let nl = |to: usize| chars[..to.min(n)].iter().filter(|c| **c == '\n').count();
        hits.push(
            json!({"id": sid, "start": start, "end": end, "quote": quote, "score": score,
            "line_start": 1 + nl(start), "line_end": 1 + nl(end.saturating_sub(1))}),
        );
    }
    Ok(json!({"status": "ok", "hits": hits, "total_matches": total, "omitted": total - hits.len()}))
}

// ---- десятичные числа -----------------------------------------------------------------------------------------------

/// Десятичное число: знак, коэффициент (цифры без ведущих нулей), показатель. Как `Decimal` без округления.
#[derive(Clone, Debug)]
pub struct Dec {
    neg: bool,
    digits: Vec<u8>,
    exp: i64,
}

fn strip_zeros(d: &mut Vec<u8>) {
    let nz = d
        .iter()
        .position(|x| *x != 0)
        .unwrap_or(d.len().saturating_sub(1));
    d.drain(..nz);
    if d.is_empty() {
        d.push(0);
    }
}

fn is_zero(d: &[u8]) -> bool {
    d.iter().all(|x| *x == 0)
}

fn mag_cmp(a: &[u8], b: &[u8]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn mag_add(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut out = vec![];
    let (mut i, mut j, mut carry) = (a.len(), b.len(), 0u8);
    while i > 0 || j > 0 || carry > 0 {
        let x = if i > 0 {
            i -= 1;
            a[i]
        } else {
            0
        };
        let y = if j > 0 {
            j -= 1;
            b[j]
        } else {
            0
        };
        let s = x + y + carry;
        out.push(s % 10);
        carry = s / 10;
    }
    out.reverse();
    strip_zeros(&mut out);
    out
}

/// a - b, a >= b.
fn mag_sub(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut out = vec![];
    let (mut i, mut j, mut borrow) = (a.len(), b.len(), 0i8);
    while i > 0 {
        i -= 1;
        let y = if j > 0 {
            j -= 1;
            b[j] as i8
        } else {
            0
        };
        let mut s = a[i] as i8 - y - borrow;
        borrow = 0;
        if s < 0 {
            s += 10;
            borrow = 1;
        }
        out.push(s as u8);
    }
    out.reverse();
    strip_zeros(&mut out);
    out
}

impl Dec {
    /// Коэффициент, приведённый к показателю `exp` (не больше своего).
    fn scaled(&self, exp: i64) -> Vec<u8> {
        let mut d = self.digits.clone();
        d.extend(std::iter::repeat_n(0, (self.exp - exp) as usize));
        strip_zeros(&mut d);
        d
    }

    pub fn cmp_num(&self, o: &Dec) -> Ordering {
        let e = self.exp.min(o.exp);
        let (a, b) = (self.scaled(e), o.scaled(e));
        let (za, zb) = (is_zero(&a), is_zero(&b));
        let sa = if za {
            0
        } else if self.neg {
            -1
        } else {
            1
        };
        let sb = if zb {
            0
        } else if o.neg {
            -1
        } else {
            1
        };
        if sa != sb {
            return sa.cmp(&sb);
        }
        match sa {
            0 => Ordering::Equal,
            1 => mag_cmp(&a, &b),
            _ => mag_cmp(&b, &a),
        }
    }

    pub fn add(&self, o: &Dec) -> Dec {
        let e = self.exp.min(o.exp);
        let (a, b) = (self.scaled(e), o.scaled(e));
        let (digits, neg) = if self.neg == o.neg {
            (mag_add(&a, &b), self.neg)
        } else {
            match mag_cmp(&a, &b) {
                Ordering::Equal => (vec![0], false),
                Ordering::Greater => (mag_sub(&a, &b), self.neg),
                Ordering::Less => (mag_sub(&b, &a), o.neg),
            }
        };
        let neg = if is_zero(&digits) {
            self.neg && o.neg
        } else {
            neg
        };
        Dec {
            neg,
            digits,
            exp: e,
        }
    }

    pub fn zero() -> Dec {
        Dec {
            neg: false,
            digits: vec![0],
            exp: 0,
        }
    }

    /// `format(value, "f")`.
    pub fn to_f(&self) -> String {
        let digits: String = self.digits.iter().map(|d| (b'0' + d) as char).collect();
        let body = if self.exp >= 0 {
            format!("{digits}{}", "0".repeat(self.exp as usize))
        } else {
            let k = (-self.exp) as usize;
            if digits.len() > k {
                format!(
                    "{}.{}",
                    &digits[..digits.len() - k],
                    &digits[digits.len() - k..]
                )
            } else {
                format!("0.{}{digits}", "0".repeat(k - digits.len()))
            }
        };
        format!("{}{body}", if self.neg { "-" } else { "" })
    }

    /// Разбор по `[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?` (полное совпадение).
    fn parse(token: &str) -> Option<Dec> {
        let b = token.as_bytes();
        let mut i = 0;
        let mut neg = false;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            neg = b[i] == b'-';
            i += 1;
        }
        let s = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let int = &token[s..i];
        let mut frac = "";
        if i < b.len() && b[i] == b'.' {
            i += 1;
            let f = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            frac = &token[f..i];
            if int.is_empty() && frac.is_empty() {
                return None;
            }
        } else if int.is_empty() {
            return None;
        }
        let mut exp: i64 = 0;
        if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
            i += 1;
            let mut eneg = false;
            if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                eneg = b[i] == b'-';
                i += 1;
            }
            let e = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if e == i {
                return None;
            }
            let v: i64 = token[e..i].parse().unwrap_or(i64::MAX / 4);
            exp = if eneg { -v } else { v };
        }
        if i != b.len() {
            return None;
        }
        let mut digits: Vec<u8> = int.bytes().chain(frac.bytes()).map(|c| c - b'0').collect();
        strip_zeros(&mut digits);
        Some(Dec {
            neg,
            digits,
            exp: exp.saturating_sub(frac.len() as i64),
        })
    }
}

/// Ячейка или параметр: строка, число JSON (исходный текст) и прочее.
#[derive(Clone, Debug)]
enum Cell {
    Null,
    Bool,
    Num(String),
    Str(String),
    Other,
}

fn cell_of(v: &Value) -> Cell {
    match v {
        Value::Null => Cell::Null,
        Value::Bool(_) => Cell::Bool,
        // float Python в фильтре — не число для _number
        Value::Number(n) if n.is_f64() => Cell::Other,
        Value::Number(n) => Cell::Num(n.to_string()),
        Value::String(s) => Cell::Str(s.clone()),
        _ => Cell::Other,
    }
}

/// `_number`: текст или целое -> Decimal с проверкой диапазона.
fn number(raw: &Cell) -> Result<Dec, &'static str> {
    let token = match raw {
        Cell::Num(s) | Cell::Str(s) => s.trim(),
        _ => return Err("invalid_number"),
    };
    if token.chars().count() > 80 {
        return Err("invalid_number");
    }
    let d = Dec::parse(token).ok_or("invalid_number")?;
    let adjusted = d.exp + d.digits.len() as i64 - 1;
    if d.digits.len() > 52 || !(-18..=34).contains(&d.exp) || adjusted >= 34 {
        return Err("number_out_of_range");
    }
    Ok(d)
}

fn field(v: &Value) -> R<String> {
    Ok(text(v, "имени столбца", 128, true)?.to_string())
}

// ---- чтение таблицы ---------------------------------------------------------------------------------------------------

type Row = Option<BTreeMap<String, Cell>>;

/// `csv.reader(strict=True)` диалекта excel: строки и поля; пустая строка — пустой список полей.
fn csv_records(data: &str) -> Result<Vec<Vec<String>>, String> {
    // Порт _csv.c (диалект excel, strict=True) поверх io.StringIO(newline=""): разбор построчно с маркером конца строки.
    #[derive(PartialEq, Clone, Copy)]
    enum S {
        StartRecord,
        StartField,
        InField,
        InQuoted,
        QuoteInQuoted,
        EatCrnl,
    }
    let mut lines: Vec<&str> = vec![];
    let bytes = data.as_bytes();
    let (mut start, mut i) = (0, 0);
    while i < bytes.len() {
        if bytes[i] == b'\n' || bytes[i] == b'\r' {
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
            lines.push(&data[start..=i]);
            start = i + 1;
        }
        i += 1;
    }
    if start < data.len() {
        lines.push(&data[start..]);
    }
    let mut out = vec![];
    let mut fields: Vec<String> = vec![];
    let mut f = String::new();
    let mut st = S::StartRecord;
    for line in lines {
        for c in line.chars().map(Some).chain(std::iter::once(None)) {
            let nl = matches!(c, Some('\n') | Some('\r') | None);
            let end = |eol: bool| if eol { S::StartRecord } else { S::EatCrnl };
            loop {
                match st {
                    S::StartRecord => {
                        if c.is_none() {
                            break;
                        }
                        if nl {
                            st = S::EatCrnl;
                            break;
                        }
                        st = S::StartField;
                        continue;
                    }
                    S::StartField => {
                        if nl {
                            fields.push(std::mem::take(&mut f));
                            st = end(c.is_none());
                        } else if c == Some('"') {
                            st = S::InQuoted;
                        } else if c == Some(',') {
                            fields.push(std::mem::take(&mut f));
                        } else {
                            f.extend(c);
                            st = S::InField;
                        }
                    }
                    S::InField => {
                        if nl {
                            fields.push(std::mem::take(&mut f));
                            st = end(c.is_none());
                        } else if c == Some(',') {
                            fields.push(std::mem::take(&mut f));
                            st = S::StartField;
                        } else {
                            f.extend(c);
                        }
                    }
                    S::InQuoted => {
                        if c == Some('"') {
                            st = S::QuoteInQuoted;
                        } else {
                            f.extend(c);
                        }
                    }
                    S::QuoteInQuoted => {
                        if c == Some('"') {
                            f.push('"');
                            st = S::InQuoted;
                        } else if c == Some(',') {
                            fields.push(std::mem::take(&mut f));
                            st = S::StartField;
                        } else if nl {
                            fields.push(std::mem::take(&mut f));
                            st = end(c.is_none());
                        } else {
                            return Err("',' expected after '\"'".into());
                        }
                    }
                    S::EatCrnl => {
                        if c.is_none() {
                            st = S::StartRecord;
                        } else if !nl {
                            return Err("new-line character seen in unquoted field - do you need to open the file with newline=''?".into());
                        }
                    }
                }
                break;
            }
        }
        if st == S::StartRecord {
            out.push(std::mem::take(&mut fields));
        }
    }
    if !f.is_empty() || st == S::InQuoted {
        return Err("unexpected end of data".into());
    }
    Ok(out)
}

/// Разбор JSON с числами как текстом, проверкой повторов имён и предела полей (как `json.loads` с хуками).
struct JsonP<'a> {
    s: &'a [u8],
    i: usize,
    depth: usize,
}

#[derive(Debug)]
enum J {
    Null,
    Bool,
    Num(String),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl JsonP<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }
    fn bad(&self) -> ToolError {
        ToolError(
            "JSONDecodeError",
            format!("Expecting value: char {}", self.i),
        )
    }
    fn value(&mut self) -> R<J> {
        self.ws();
        let Some(&c) = self.s.get(self.i) else {
            return Err(self.bad());
        };
        match c {
            b'{' | b'[' => {
                self.depth += 1;
                if self.depth > 900 {
                    return Err(verr("Некорректная глубина или числовое значение JSON"));
                }
                self.i += 1;
                let r = if c == b'{' { self.obj() } else { self.arr() };
                self.depth -= 1;
                r
            }
            b'"' => Ok(J::Str(self.string()?)),
            b't' if self.s[self.i..].starts_with(b"true") => {
                self.i += 4;
                Ok(J::Bool)
            }
            b'f' if self.s[self.i..].starts_with(b"false") => {
                self.i += 5;
                Ok(J::Bool)
            }
            b'n' if self.s[self.i..].starts_with(b"null") => {
                self.i += 4;
                Ok(J::Null)
            }
            b'N' | b'I' => Err(verr("JSON допускает только конечные числа")),
            b'-' if self.s[self.i..].starts_with(b"-Infinity") => {
                Err(verr("JSON допускает только конечные числа"))
            }
            b'-' | b'0'..=b'9' => {
                let st = self.i;
                if self.s[self.i] == b'-' {
                    self.i += 1;
                }
                let d0 = self.i;
                while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                    self.i += 1;
                }
                if self.i == d0 || (self.s[d0] == b'0' && self.i - d0 > 1) {
                    if self.i == d0 {
                        return Err(self.bad());
                    }
                    self.i = d0 + 1;
                }
                if self.i < self.s.len() && self.s[self.i] == b'.' {
                    let f = self.i + 1;
                    let mut k = f;
                    while k < self.s.len() && self.s[k].is_ascii_digit() {
                        k += 1;
                    }
                    if k > f {
                        self.i = k;
                    }
                }
                if self.i < self.s.len() && matches!(self.s[self.i], b'e' | b'E') {
                    let mut k = self.i + 1;
                    if k < self.s.len() && matches!(self.s[k], b'+' | b'-') {
                        k += 1;
                    }
                    let e = k;
                    while k < self.s.len() && self.s[k].is_ascii_digit() {
                        k += 1;
                    }
                    if k > e {
                        self.i = k;
                    }
                }
                Ok(J::Num(
                    String::from_utf8_lossy(&self.s[st..self.i]).into_owned(),
                ))
            }
            _ => Err(self.bad()),
        }
    }
    fn string(&mut self) -> R<String> {
        // от кавычки до кавычки, с экранированием — через serde_json
        let st = self.i;
        self.i += 1;
        while self.i < self.s.len() {
            match self.s[self.i] {
                b'\\' => self.i += 2,
                b'"' => {
                    self.i += 1;
                    let raw = String::from_utf8_lossy(&self.s[st..self.i]).into_owned();
                    let fixed = crate::util::py_json_compat(&raw, false);
                    return serde_json::from_str::<String>(&fixed).map_err(|_| self.bad());
                }
                _ => self.i += 1,
            }
        }
        Err(self.bad())
    }
    fn arr(&mut self) -> R<J> {
        let mut out = vec![];
        self.ws();
        if self.s.get(self.i) == Some(&b']') {
            self.i += 1;
            return Ok(J::Arr(out));
        }
        loop {
            out.push(self.value()?);
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(J::Arr(out));
                }
                _ => return Err(self.bad()),
            }
        }
    }
    fn obj(&mut self) -> R<J> {
        let mut out: Vec<(String, J)> = vec![];
        self.ws();
        if self.s.get(self.i) == Some(&b'}') {
            self.i += 1;
            return Ok(J::Obj(out));
        }
        loop {
            self.ws();
            if self.s.get(self.i) != Some(&b'"') {
                return Err(self.bad());
            }
            let k = self.string()?;
            self.ws();
            if self.s.get(self.i) != Some(&b':') {
                return Err(self.bad());
            }
            self.i += 1;
            let v = self.value()?;
            out.push((k, v));
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    let keys: HashSet<&String> = out.iter().map(|(k, _)| k).collect();
                    if keys.len() != out.len() {
                        return Err(verr("В JSON повторяется имя поля"));
                    }
                    if out.len() > MAX_COLUMNS {
                        return Err(verr(format!("Допустимо до {MAX_COLUMNS} полей")));
                    }
                    return Ok(J::Obj(out));
                }
                _ => return Err(self.bad()),
            }
        }
    }
}

fn read_rows(kind: &Value, data: &Value) -> R<(HashSet<String>, Vec<Row>)> {
    let data = text(data, "таблицы", MAX_BYTES, false)?;
    if data.len() > MAX_BYTES {
        return Err(verr(format!("Таблица превышает {MAX_BYTES} байт UTF-8")));
    }
    if kind == "csv" {
        let recs = csv_records(data).map_err(|e| verr(format!("Некорректный CSV: {e}")))?;
        let mut it = recs.into_iter();
        let header = it.next().unwrap_or_default();
        let uniq: HashSet<&String> = header.iter().collect();
        if header.is_empty() || header.len() > MAX_COLUMNS || uniq.len() != header.len() {
            return Err(verr("Нужен CSV с уникальными заголовками"));
        }
        let mut columns = HashSet::new();
        for h in &header {
            columns.insert(field(&json!(h))?);
        }
        let mut rows = vec![];
        for fields in it {
            if rows.len() >= MAX_ROWS {
                return Err(verr(format!("Допустимо до {MAX_ROWS} записей")));
            }
            rows.push(if fields.len() == header.len() {
                let mut m = BTreeMap::new();
                for (h, v) in header.iter().zip(fields) {
                    m.insert(h.clone(), Cell::Str(v));
                }
                Some(m)
            } else {
                None
            });
        }
        return Ok((columns, rows));
    }
    if kind != "json" {
        return Err(verr("Поддерживаются форматы csv и json"));
    }
    let mut p = JsonP {
        s: data.as_bytes(),
        i: 0,
        depth: 0,
    };
    let v = p.value()?;
    p.ws();
    if p.i != p.s.len() {
        return Err(ToolError("JSONDecodeError", "Extra data".into()));
    }
    let J::Arr(items) = v else {
        return Err(verr(format!("Нужен JSON-массив до {MAX_ROWS} записей")));
    };
    if items.len() > MAX_ROWS {
        return Err(verr(format!("Нужен JSON-массив до {MAX_ROWS} записей")));
    }
    let mut columns = HashSet::new();
    let mut rows = vec![];
    for it in items {
        rows.push(match it {
            J::Obj(pairs) => {
                let mut m = BTreeMap::new();
                for (k, v) in pairs {
                    columns.insert(field(&json!(k))?);
                    m.insert(
                        k,
                        match v {
                            J::Null => Cell::Null,
                            J::Bool => Cell::Bool,
                            J::Num(s) => Cell::Num(s),
                            J::Str(s) => Cell::Str(s),
                            _ => Cell::Other,
                        },
                    );
                }
                Some(m)
            }
            _ => None,
        });
    }
    if columns.len() > MAX_COLUMNS {
        return Err(verr(format!("Допустимо до {MAX_COLUMNS} разных полей")));
    }
    Ok((columns, rows))
}

// ---- aggregate --------------------------------------------------------------------------------------------------------

enum Filter {
    Text(String, bool, String),
    Num(String, String, Dec),
}

fn filters(spec: &Value) -> R<Vec<Filter>> {
    let Some(list) = spec.as_array().filter(|l| l.len() <= 8) else {
        return Err(verr("Допустимо до 8 фильтров"));
    };
    let mut out = vec![];
    for item in list {
        object(item, &["field", "op", "value"], &[])?;
        let name = field(&item["field"])?;
        match item["op"].as_str() {
            Some(op @ ("eq" | "ne")) => {
                let t = text(&item["value"], "фильтра", 1024, false)?;
                out.push(Filter::Text(name, op == "eq", t.to_string()));
            }
            Some(op @ ("num_eq" | "lt" | "lte" | "gt" | "gte")) => {
                let d = number(&cell_of(&item["value"])).map_err(verr)?;
                out.push(Filter::Num(name, op.to_string(), d));
            }
            _ => return Err(verr("Неизвестная операция фильтра")),
        }
    }
    Ok(out)
}

struct Issue(&'static str, Option<String>);

fn cell<'a>(row: &'a BTreeMap<String, Cell>, name: &str) -> Result<&'a Cell, Issue> {
    match row.get(name) {
        None | Some(Cell::Null) => Err(Issue("missing_field", Some(name.into()))),
        Some(c) => Ok(c),
    }
}

fn numeric_cell(row: &BTreeMap<String, Cell>, name: &str) -> Result<Dec, Issue> {
    number(cell(row, name)?).map_err(|e| Issue(e, Some(name.into())))
}

fn passes(row: &BTreeMap<String, Cell>, fs: &[Filter]) -> Result<bool, Issue> {
    for f in fs {
        let ok = match f {
            Filter::Text(name, eq, target) => match cell(row, name)? {
                Cell::Str(v) => (v == target) == *eq,
                _ => return Err(Issue("non_text_filter", Some(name.clone()))),
            },
            Filter::Num(name, op, target) => {
                let o = numeric_cell(row, name)?.cmp_num(target);
                match op.as_str() {
                    "num_eq" => o == Ordering::Equal,
                    "lt" => o == Ordering::Less,
                    "lte" => o != Ordering::Greater,
                    "gt" => o == Ordering::Greater,
                    _ => o != Ordering::Less,
                }
            }
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

fn aggregate(params: &Value) -> R<Value> {
    object(
        params,
        &["format", "data", "metric"],
        &["field", "group_by", "filters"],
    )?;
    let metric = params["metric"].as_str().unwrap_or("\u{0}");
    if !["count", "sum", "min", "max"].contains(&metric) {
        return Err(verr("metric должен быть count, sum, min или max"));
    }
    let raw_field = params.get("field").unwrap_or(&Value::Null);
    if metric == "count" && !raw_field.is_null() {
        return Err(verr("count считает строки, поле field не требуется"));
    }
    let fieldname = if metric != "count" {
        Some(field(raw_field)?)
    } else {
        None
    };
    let empty = json!([]);
    let keys_v = params.get("group_by").unwrap_or(&empty);
    let Some(keys_l) = keys_v.as_array().filter(|k| k.len() <= 3) else {
        return Err(verr("Можно группировать по 0–3 текстовым полям"));
    };
    let mut keys = vec![];
    for k in keys_l {
        keys.push(field(k)?);
    }
    if keys.iter().collect::<HashSet<_>>().len() != keys.len() {
        return Err(verr("Повторяющееся поле группировки"));
    }
    let fs = filters(params.get("filters").unwrap_or(&empty))?;
    let (columns, rows) = read_rows(&params["format"], &params["data"])?;
    let mut expected: HashSet<String> = keys.iter().cloned().collect();
    for f in &fs {
        expected.insert(match f {
            Filter::Text(n, ..) | Filter::Num(n, ..) => n.clone(),
        });
    }
    if let Some(f) = &fieldname {
        expected.insert(f.clone());
    }
    if !columns.is_empty() || !rows.is_empty() {
        let mut missing: Vec<&String> = expected.iter().filter(|e| !columns.contains(*e)).collect();
        missing.sort();
        if let Some(m) = missing.first() {
            return Err(verr(format!("Столбец отсутствует в таблице: {m}")));
        }
    }
    let mut groups: BTreeMap<Vec<String>, (i64, Option<Dec>)> = BTreeMap::new();
    let mut reasons: Vec<(String, i64)> = vec![];
    let mut examples = vec![];
    let (mut used, mut filtered) = (0, 0);
    for (ordinal, row) in rows.iter().enumerate() {
        let step = (|| -> Result<Option<Picked>, Issue> {
            let Some(row) = row else {
                return Err(Issue("malformed_row", None));
            };
            if !passes(row, &fs)? {
                return Ok(None);
            }
            let mut group = vec![];
            for k in &keys {
                match cell(row, k)? {
                    Cell::Str(v) => {
                        if v.chars().count() > 256 {
                            return Err(Issue("group_value_too_long", Some(k.clone())));
                        }
                        group.push(v.clone());
                    }
                    _ => return Err(Issue("non_text_group", Some(k.clone()))),
                }
            }
            let value = match &fieldname {
                Some(f) => Some(numeric_cell(row, f)?),
                None => None,
            };
            Ok(Some((group, value)))
        })();
        match step {
            Err(Issue(reason, f)) => {
                match reasons.iter_mut().find(|(r, _)| r == reason) {
                    Some(e) => e.1 += 1,
                    None => reasons.push((reason.into(), 1)),
                }
                if examples.len() < MAX_SKIP_EXAMPLES {
                    examples.push(json!({"row": ordinal + 1, "reason": reason, "field": f}));
                }
            }
            Ok(None) => filtered += 1,
            Ok(Some((group, value))) => {
                if !groups.contains_key(&group) && groups.len() >= MAX_GROUPS {
                    return Err(verr(format!("Таблица содержит более {MAX_GROUPS} групп")));
                }
                let (count, old) = groups.remove(&group).unwrap_or((0, None));
                let value = match (metric, old, value) {
                    ("sum", Some(o), Some(v)) if count > 0 => Some(o.add(&v)),
                    ("min", Some(o), Some(v)) if count > 0 => {
                        Some(if v.cmp_num(&o) == Ordering::Less {
                            v
                        } else {
                            o
                        })
                    }
                    ("max", Some(o), Some(v)) if count > 0 => {
                        Some(if v.cmp_num(&o) == Ordering::Greater {
                            v
                        } else {
                            o
                        })
                    }
                    (_, _, v) => v,
                };
                groups.insert(group, (count + 1, value));
                used += 1;
            }
        }
    }
    if groups.is_empty() && keys.is_empty() {
        groups.insert(
            vec![],
            (
                0,
                if metric == "sum" {
                    Some(Dec::zero())
                } else {
                    None
                },
            ),
        );
    }
    let result: Vec<Value> = groups
        .into_iter()
        .map(|(g, (count, value))| {
            let key: Map<String, Value> = keys.iter().cloned().zip(g.into_iter().map(Value::from)).collect();
            json!({"key": key, "count": count,
                "value": if metric == "count" { json!(count) } else { value.map(|v| json!(v.to_f())).unwrap_or(Value::Null) }})
        })
        .collect();
    let skipped: i64 = reasons.iter().map(|r| r.1).sum();
    let n_examples = examples.len() as i64;
    let reasons: Map<String, Value> = reasons.into_iter().map(|(r, n)| (r, json!(n))).collect();
    Ok(
        json!({"status": "ok", "groups": result, "rows_total": rows.len(), "rows_used": used, "filtered": filtered,
        "skipped": skipped, "skipped_reasons": reasons, "skipped_examples": examples,
        "omitted_skip_examples": skipped - n_examples}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_decimal_sum() {
        let r = execute(
            "aggregate",
            &json!({"format": "csv", "data": "id,amount\n0007,0.1\n0007,0.2", "metric": "sum", "field": "amount", "group_by": ["id"], "filters": []}),
        )
        .unwrap();
        assert_eq!(r["groups"][0]["value"], "0.3");
        assert_eq!(r["groups"][0]["key"]["id"], "0007");
        let r = execute(
            "aggregate",
            &json!({"format": "json", "data": "[{\"a\": 1.50}, {\"a\": \"-2\"}, {\"b\": 1}]", "metric": "sum", "field": "a"}),
        )
        .unwrap();
        assert_eq!(r["groups"][0]["value"], "-0.50");
        assert_eq!(r["skipped_reasons"]["missing_field"], 1);
        assert_eq!(Dec::parse("1e2").unwrap().to_f(), "100");
        assert_eq!(Dec::parse(".5").unwrap().to_f(), "0.5");
    }

    #[test]
    fn csv_strict() {
        assert_eq!(
            csv_records("a,\"b,c\"\r\n\n1,2").unwrap(),
            vec![vec!["a", "b,c"], vec![], vec!["1", "2"]]
        );
        assert!(csv_records("\"a\"x").is_err());
        assert!(csv_records("\"a").is_err());
        assert_eq!(
            csv_records("a\rb\r\n\"x\ny\"\nq,").unwrap(),
            vec![vec!["a"], vec!["b"], vec!["x\ny"], vec!["q", ""]]
        );
        assert_eq!(csv_records("a\r\r\n").unwrap(), vec![vec!["a"], vec![]]);
        assert_eq!(csv_records(",").unwrap(), vec![vec!["", ""]]);
    }

    #[test]
    fn search_ranks_and_quotes() {
        let r = execute(
            "search",
            &json!({"documents": [{"id": "b", "text": "nothing here"}, {"id": "a", "text": "line\nThe Café answer"}], "query": "cafe"}),
        )
        .unwrap();
        assert_eq!(r["total_matches"], 1);
        assert_eq!(r["hits"][0]["id"], "a");
        assert_eq!(r["hits"][0]["line_start"], 1);
        assert_eq!(r["hits"][0]["line_end"], 2);
    }
}
