//! TOML 1.0: перенос `tomllib` с теми же сообщениями (крейт `toml` понимает уже TOML 1.1 и ошибается другими словами).

use std::collections::HashMap;

use num_bigint::BigUint;

use super::json::{Dict, J, MAX_INT_DIGITS};
use super::py_repr;

type Key = Vec<String>;
type P<T> = Result<T, String>;

const MAX_DEPTH: usize = 490;
/// Пространство имён встроенной таблицы или массива: менять нельзя.
const FROZEN: usize = 0;
/// Таблица, объявленная явно: второй раз не открывается.
const EXPLICIT: usize = 1;

#[derive(Default)]
struct Flag {
    own: [bool; 2],
    recursive: [bool; 2],
    nested: HashMap<String, Flag>,
}

#[derive(Default)]
struct Flags {
    root: HashMap<String, Flag>,
    pending: Vec<(Key, usize)>,
}

impl Flags {
    fn node(&mut self, key: &[String]) -> Option<&mut Flag> {
        let (stem, parents) = key.split_last()?;
        let mut cont = &mut self.root;
        for k in parents {
            cont = &mut cont.entry(k.clone()).or_default().nested;
        }
        Some(cont.entry(stem.clone()).or_default())
    }
    fn set(&mut self, key: &[String], flag: usize, recursive: bool) {
        if let Some(n) = self.node(key) {
            if recursive {
                n.recursive[flag] = true;
            } else {
                n.own[flag] = true;
            }
        }
    }
    fn unset_all(&mut self, key: &[String]) {
        let Some((stem, parents)) = key.split_last() else { return };
        let mut cont = &mut self.root;
        for k in parents {
            match cont.get_mut(k) {
                Some(n) => cont = &mut n.nested,
                None => return,
            }
        }
        cont.remove(stem);
    }
    fn is(&self, key: &[String], flag: usize) -> bool {
        let mut cont = &self.root;
        for (i, k) in key.iter().enumerate() {
            let Some(n) = cont.get(k) else { return false };
            if n.recursive[flag] {
                return true;
            }
            if i + 1 == key.len() {
                return n.own[flag];
            }
            cont = &n.nested;
        }
        false
    }
    fn finalize_pending(&mut self) {
        for (key, flag) in std::mem::take(&mut self.pending) {
            self.set(&key, flag, false);
        }
    }
}

/// `NestedDict.get_or_create_nest`; `None` — на пути значение, а не таблица.
fn nest<'a>(root: &'a mut Dict, key: &[String], access_lists: bool) -> Option<&'a mut Dict> {
    let mut cont = root;
    for k in key {
        let item = cont.entry(k.clone()).or_insert_with(|| J::Dict(Dict::new()));
        cont = match item {
            J::Dict(d) => d,
            J::List(l) if access_lists => match l.last_mut() {
                Some(J::Dict(d)) => d,
                _ => return None,
            },
            _ => return None,
        };
    }
    Some(cont)
}

fn key_repr(key: &[String]) -> String {
    let items: Vec<String> = key.iter().map(|k| py_repr(k)).collect();
    format!("({}{})", items.join(", "), if key.len() == 1 { "," } else { "" })
}

struct Parser {
    s: Vec<char>,
    depth: usize,
}

/// `tomllib.loads`.
pub fn loads(text: &str) -> P<J> {
    let mut p = Parser { s: text.replace("\r\n", "\n").chars().collect(), depth: 0 };
    let (mut data, mut flags, mut header, mut pos) = (Dict::new(), Flags::default(), Key::new(), 0);
    loop {
        pos = p.ws(pos);
        match p.at(pos) {
            None => break,
            Some('\n') => {
                pos += 1;
                continue;
            }
            Some('[') => {
                flags.finalize_pending();
                (pos, header) = if p.at(pos + 1) == Some('[') {
                    p.list_header(pos, &mut data, &mut flags)?
                } else {
                    p.table_header(pos, &mut data, &mut flags)?
                };
                pos = p.ws(pos);
            }
            Some(c) if bare(c) || c == '"' || c == '\'' => {
                pos = p.key_value(pos, &mut data, &mut flags, &header)?;
                pos = p.ws(pos);
            }
            Some('#') => {}
            Some(_) => return p.err(pos, "Invalid statement"),
        }
        pos = p.comment(pos)?;
        match p.at(pos) {
            None => break,
            Some('\n') => pos += 1,
            Some(_) => return p.err(pos, "Expected newline or end of document after a statement"),
        }
    }
    Ok(J::Dict(data))
}

fn bare(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

/// Управляющие символы, запрещённые в строках и комментариях; в многострочных перевод строки разрешён.
fn illegal(c: char, multiline: bool) -> bool {
    c.is_ascii_control() && c != '\t' && !(multiline && c == '\n')
}

impl Parser {
    fn err<T>(&self, pos: usize, msg: &str) -> P<T> {
        if pos >= self.s.len() {
            return Err(format!("{msg} (at end of document)"));
        }
        let before = &self.s[..pos];
        let line = before.iter().filter(|c| **c == '\n').count() + 1;
        let start = before.iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1);
        Err(format!("{msg} (at line {line}, column {})", pos - start + 1))
    }

    fn at(&self, i: usize) -> Option<char> {
        self.s.get(i).copied()
    }

    fn starts(&self, i: usize, what: &str) -> bool {
        what.chars().enumerate().all(|(k, c)| self.at(i + k) == Some(c))
    }

    fn skip(&self, mut i: usize, f: impl Fn(char) -> bool) -> usize {
        while self.at(i).is_some_and(&f) {
            i += 1;
        }
        i
    }

    fn ws(&self, i: usize) -> usize {
        self.skip(i, |c| c == ' ' || c == '\t')
    }

    fn text(&self, from: usize, to: usize) -> String {
        self.s[from.min(self.s.len())..to.min(self.s.len())].iter().collect()
    }

    /// `skip_until`: запрещённый символ до искомого места — ошибка.
    fn until(&self, pos: usize, expect: &str, multiline: bool, need: bool) -> P<usize> {
        let found = (pos..self.s.len()).find(|i| self.starts(*i, expect));
        let end = match found {
            Some(i) => i,
            None if need => return self.err(self.s.len(), &format!("Expected {}", py_repr(expect))),
            None => self.s.len(),
        };
        match (pos..end).find(|i| illegal(self.s[*i], multiline)) {
            Some(i) => {
                self.err(i, &format!("Found invalid character {}", py_repr(&self.s[i].to_string())))
            }
            None => Ok(end),
        }
    }

    fn comment(&self, pos: usize) -> P<usize> {
        if self.at(pos) == Some('#') {
            return self.until(pos + 1, "\n", false, false);
        }
        Ok(pos)
    }

    fn comments_and_ws(&self, mut pos: usize) -> P<usize> {
        loop {
            let before = pos;
            pos = self.comment(self.skip(pos, |c| matches!(c, ' ' | '\t' | '\n')))?;
            if pos == before {
                return Ok(pos);
            }
        }
    }

    fn table_header(&mut self, pos: usize, data: &mut Dict, flags: &mut Flags) -> P<(usize, Key)> {
        let (pos, key) = self.key(self.ws(pos + 1))?;
        if flags.is(&key, EXPLICIT) || flags.is(&key, FROZEN) {
            return self.err(pos, &format!("Cannot declare {} twice", key_repr(&key)));
        }
        flags.set(&key, EXPLICIT, false);
        if nest(data, &key, true).is_none() {
            return self.err(pos, "Cannot overwrite a value");
        }
        if self.at(pos) != Some(']') {
            return self.err(pos, "Expected ']' at the end of a table declaration");
        }
        Ok((pos + 1, key))
    }

    fn list_header(&mut self, pos: usize, data: &mut Dict, flags: &mut Flags) -> P<(usize, Key)> {
        let (pos, key) = self.key(self.ws(pos + 2))?;
        if flags.is(&key, FROZEN) {
            return self.err(pos, &format!("Cannot mutate immutable namespace {}", key_repr(&key)));
        }
        flags.unset_all(&key);
        flags.set(&key, EXPLICIT, false);
        let (stem, parents) = key.split_last().expect("ключ не пуст");
        let list = nest(data, parents, true)
            .map(|d| d.entry(stem.clone()).or_insert_with(|| J::List(vec![])));
        let Some(J::List(list)) = list else {
            return self.err(pos, "Cannot overwrite a value");
        };
        list.push(J::Dict(Dict::new()));
        if !self.starts(pos, "]]") {
            return self.err(pos, "Expected ']]' at the end of an array declaration");
        }
        Ok((pos + 2, key))
    }

    fn key_value(&mut self, pos: usize, data: &mut Dict, flags: &mut Flags, header: &Key) -> P<usize> {
        let (pos, key, value) = self.pair(pos)?;
        let full = [header.as_slice(), &key].concat();
        for i in 1..key.len() {
            let cont = &full[..header.len() + i];
            if flags.is(cont, EXPLICIT) {
                return self.err(pos, &format!("Cannot redefine namespace {}", key_repr(cont)));
            }
            flags.pending.push((cont.to_vec(), EXPLICIT));
        }
        let (stem, parents) = full.split_last().expect("ключ не пуст");
        if flags.is(parents, FROZEN) {
            return self.err(pos, &format!("Cannot mutate immutable namespace {}", key_repr(parents)));
        }
        let place = nest(data, parents, true).filter(|d| !d.contains_key(stem));
        let Some(place) = place else {
            return self.err(pos, "Cannot overwrite a value");
        };
        if matches!(value, J::Dict(_) | J::List(_)) {
            flags.set(&full, FROZEN, true);
        }
        place.insert(stem.clone(), value);
        Ok(pos)
    }

    fn pair(&mut self, pos: usize) -> P<(usize, Key, J)> {
        let (pos, key) = self.key(pos)?;
        if self.at(pos) != Some('=') {
            return self.err(pos, "Expected '=' after a key in a key/value pair");
        }
        let (pos, value) = self.value(self.ws(pos + 1))?;
        Ok((pos, key, value))
    }

    fn key(&mut self, pos: usize) -> P<(usize, Key)> {
        let (mut pos, part) = self.key_part(pos)?;
        let mut key = vec![part];
        loop {
            pos = self.ws(pos);
            if self.at(pos) != Some('.') {
                return Ok((pos, key));
            }
            let (next, part) = self.key_part(self.ws(pos + 1))?;
            key.push(part);
            if key.len() > MAX_DEPTH {
                return Err(deep());
            }
            pos = next;
        }
    }

    fn key_part(&mut self, pos: usize) -> P<(usize, String)> {
        match self.at(pos) {
            Some(c) if bare(c) => {
                let end = self.skip(pos, bare);
                Ok((end, self.text(pos, end)))
            }
            Some('\'') => self.literal(pos),
            Some('"') => self.basic(pos + 1, false),
            _ => self.err(pos, "Invalid initial character for a key part"),
        }
    }

    fn literal(&self, pos: usize) -> P<(usize, String)> {
        let end = self.until(pos + 1, "'", false, true)?;
        Ok((end + 1, self.text(pos + 1, end)))
    }

    fn multiline(&self, pos: usize, quote: char) -> P<(usize, String)> {
        let mut pos = pos + 3;
        if self.at(pos) == Some('\n') {
            pos += 1;
        }
        let (mut pos, mut out) = if quote == '\'' {
            let end = self.until(pos, "'''", true, true)?;
            (end + 3, self.text(pos, end))
        } else {
            self.basic(pos, true)?
        };
        // конец из четырёх или пяти кавычек: лишние — часть строки
        for _ in 0..2 {
            if self.at(pos) != Some(quote) {
                break;
            }
            out.push(quote);
            pos += 1;
        }
        Ok((pos, out))
    }

    fn basic(&self, mut pos: usize, multiline: bool) -> P<(usize, String)> {
        let mut out = String::new();
        loop {
            match self.at(pos) {
                None => return self.err(pos, "Unterminated string"),
                Some('"') if !multiline => return Ok((pos + 1, out)),
                Some('"') if self.starts(pos, "\"\"\"") => return Ok((pos + 3, out)),
                Some('\\') => pos = self.escape(pos, multiline, &mut out)?,
                Some(c) if illegal(c, multiline) => {
                    return self.err(pos, &format!("Illegal character {}", py_repr(&c.to_string())))
                }
                Some(c) => {
                    out.push(c);
                    pos += 1;
                }
            }
        }
    }

    fn escape(&self, pos: usize, multiline: bool, out: &mut String) -> P<usize> {
        let id = self.at(pos + 1);
        // у обрезанного в конце текста «\» Python всё равно отступает на два символа
        let mut pos = pos + 2;
        if multiline && matches!(id, Some(' ' | '\t' | '\n')) {
            if id != Some('\n') {
                pos = self.ws(pos);
                match self.at(pos) {
                    None => return Ok(pos),
                    Some('\n') => pos += 1,
                    Some(_) => return self.err(pos, "Unescaped '\\' in a string"),
                }
            }
            return Ok(self.skip(pos, |c| matches!(c, ' ' | '\t' | '\n')));
        }
        out.push(match id {
            Some('b') => '\u{8}',
            Some('t') => '\t',
            Some('n') => '\n',
            Some('f') => '\u{c}',
            Some('r') => '\r',
            Some(c @ ('"' | '\\')) => c,
            Some(u @ ('u' | 'U')) => {
                let len = if u == 'u' { 4 } else { 8 };
                let hex = self.text(pos, pos + len);
                if hex.len() != len || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return self.err(pos, "Invalid hex value");
                }
                pos += len;
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(c) => c,
                    None => return self.err(pos, "Escaped character is not a Unicode scalar value"),
                }
            }
            _ => return self.err(pos, "Unescaped '\\' in a string"),
        });
        Ok(pos)
    }

    fn value(&mut self, pos: usize) -> P<(usize, J)> {
        let text = |r: P<(usize, String)>| r.map(|(p, s)| (p, J::Str(s)));
        match self.at(pos) {
            Some('"') if self.starts(pos, "\"\"\"") => return text(self.multiline(pos, '"')),
            Some('"') => return text(self.basic(pos + 1, false)),
            Some('\'') if self.starts(pos, "'''") => return text(self.multiline(pos, '\'')),
            Some('\'') => return text(self.literal(pos)),
            Some('t') if self.starts(pos, "true") => return Ok((pos + 4, J::Bool(true))),
            Some('f') if self.starts(pos, "false") => return Ok((pos + 5, J::Bool(false))),
            Some(open @ ('[' | '{')) => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(deep());
                }
                let r = if open == '[' { self.array(pos) } else { self.inline_table(pos) };
                self.depth -= 1;
                return r;
            }
            _ => {}
        }
        if let Some((end, value)) = self.datetime(pos) {
            return match value {
                Some(v) => Ok((end, J::Str(v))),
                None => self.err(pos, "Invalid date or datetime"),
            };
        }
        if let Some((end, value)) = self.time(pos) {
            return Ok((end, J::Str(value)));
        }
        if let Some(r) = self.number(pos) {
            return r;
        }
        let signed = usize::from(matches!(self.at(pos), Some('+' | '-')));
        for word in ["inf", "nan"] {
            if self.starts(pos + signed, word) {
                let minus = if word == "inf" && self.at(pos) == Some('-') { "-" } else { "" };
                return Ok((pos + signed + 3, J::Str(format!("{minus}{word}"))));
            }
        }
        self.err(pos, "Invalid value")
    }

    fn array(&mut self, pos: usize) -> P<(usize, J)> {
        let mut out = vec![];
        let mut pos = self.comments_and_ws(pos + 1)?;
        while self.at(pos) != Some(']') {
            let (next, value) = self.value(pos)?;
            out.push(value);
            pos = self.comments_and_ws(next)?;
            match self.at(pos) {
                Some(']') => break,
                Some(',') => pos = self.comments_and_ws(pos + 1)?,
                _ => return self.err(pos, "Unclosed array"),
            }
        }
        Ok((pos + 1, J::List(out)))
    }

    fn inline_table(&mut self, pos: usize) -> P<(usize, J)> {
        let (mut out, mut flags) = (Dict::new(), Flags::default());
        let mut pos = self.ws(pos + 1);
        if self.at(pos) == Some('}') {
            return Ok((pos + 1, J::Dict(out)));
        }
        loop {
            let (next, key, value) = self.pair(pos)?;
            pos = next;
            if flags.is(&key, FROZEN) {
                return self.err(pos, &format!("Cannot mutate immutable namespace {}", key_repr(&key)));
            }
            let (stem, parents) = key.split_last().expect("ключ не пуст");
            let Some(place) = nest(&mut out, parents, false) else {
                return self.err(pos, "Cannot overwrite a value");
            };
            if place.contains_key(stem) {
                return self.err(pos, &format!("Duplicate inline table key {}", py_repr(stem)));
            }
            let nested = matches!(value, J::Dict(_) | J::List(_));
            place.insert(stem.clone(), value);
            pos = self.ws(pos);
            match self.at(pos) {
                Some('}') => return Ok((pos + 1, J::Dict(out))),
                Some(',') => {}
                _ => return self.err(pos, "Unclosed inline table"),
            }
            if nested {
                flags.set(&key, FROZEN, true);
            }
            pos = self.ws(pos + 1);
        }
    }

    /// `n` цифр подряд.
    fn digits(&self, pos: usize, n: usize) -> Option<u32> {
        self.s.get(pos..pos + n)?.iter().try_fold(0, |a, c| Some(a * 10 + c.to_digit(10)?))
    }

    /// Время «ЧЧ:ММ:СС[.доли]» в записи `isoformat()`.
    fn time(&self, pos: usize) -> Option<(usize, String)> {
        let part = |i: usize, max: u32| self.digits(pos + i, 2).filter(|n| *n <= max);
        let (h, m, s) = (part(0, 23)?, part(3, 59)?, part(6, 59)?);
        if self.at(pos + 2) != Some(':') || self.at(pos + 5) != Some(':') {
            return None;
        }
        let mut out = format!("{h:02}:{m:02}:{s:02}");
        let mut end = pos + 8;
        let frac = self.skip(end + 1, |c| c.is_ascii_digit());
        if self.at(end) == Some('.') && frac > end + 1 {
            let micros = format!("{:0<6}", self.text(end + 1, frac.min(end + 7)));
            if micros != "000000" {
                out = format!("{out}.{micros}");
            }
            end = frac;
        }
        Some((end, out))
    }

    /// Дата и, возможно, время со сдвигом; внутренний `None` — такой даты нет в календаре.
    fn datetime(&self, pos: usize) -> Option<(usize, Option<String>)> {
        let (y, m, d) = (self.digits(pos, 4)?, self.digits(pos + 5, 2)?, self.digits(pos + 8, 2)?);
        let dashes = self.at(pos + 4) == Some('-') && self.at(pos + 7) == Some('-');
        if !dashes || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
            return None;
        }
        let mut out = format!("{y:04}-{m:02}-{d:02}");
        let mut end = pos + 10;
        if matches!(self.at(end), Some('T' | 't' | ' ')) {
            if let Some((next, time)) = self.time(end + 1) {
                out = format!("{out}T{time}");
                end = next;
                let offset = || {
                    let (h, m) = (self.digits(end + 1, 2)?, self.digits(end + 4, 2)?);
                    (h < 24 && m < 60 && self.at(end + 3) == Some(':')).then_some((h, m))
                };
                match (self.at(end), offset()) {
                    (Some('Z' | 'z'), _) => {
                        out += "+00:00";
                        end += 1;
                    }
                    (Some(sign @ ('+' | '-')), Some((h, m))) => {
                        let sign = if (h, m) == (0, 0) { '+' } else { sign };
                        out += &format!("{sign}{h:02}:{m:02}");
                        end += 6;
                    }
                    _ => {}
                }
            }
        }
        let real = y > 0 && chrono::NaiveDate::from_ymd_opt(y as i32, m, d).is_some();
        Some((end, real.then_some(out)))
    }

    /// Цифры с одиночными подчёркиваниями между ними; `None` — с `pos` нет цифры.
    fn run(&self, pos: usize, radix: u32) -> Option<usize> {
        let digit = |i: usize| self.at(i).is_some_and(|c| c.is_digit(radix));
        if !digit(pos) {
            return None;
        }
        let mut end = pos + 1;
        loop {
            if digit(end) {
                end += 1;
            } else if self.at(end) == Some('_') && digit(end + 1) {
                end += 2;
            } else {
                return Some(end);
            }
        }
    }

    fn number(&self, pos: usize) -> Option<P<(usize, J)>> {
        let clean = |from: usize, to: usize| self.text(from, to).replace('_', "");
        if self.at(pos) == Some('0') {
            let radix = match self.at(pos + 1) {
                Some('x') => 16,
                Some('b') => 2,
                Some('o') => 8,
                _ => 0,
            };
            if let Some(end) = (radix > 0).then(|| self.run(pos + 2, radix)).flatten() {
                let digits = clean(pos + 2, end);
                // запись длиннее предела десятичных цифр Python всё равно не напечатает
                let n = (digits.len() <= 4 * MAX_INT_DIGITS)
                    .then(|| BigUint::parse_bytes(digits.as_bytes(), radix))
                    .flatten();
                return Some(self.int(end, n.map(|n| n.to_string())));
            }
        }
        let start = pos + usize::from(matches!(self.at(pos), Some('+' | '-')));
        let whole = if self.at(start) == Some('0') { start + 1 } else { self.run(start, 10)? };
        let mut end = whole;
        if self.at(end) == Some('.') {
            end = self.run(end + 1, 10).unwrap_or(end);
        }
        if matches!(self.at(end), Some('e' | 'E')) {
            let sign = usize::from(matches!(self.at(end + 1), Some('+' | '-')));
            end = self.run(end + 1 + sign, 10).unwrap_or(end);
        }
        let text = clean(pos, end);
        if end == whole {
            return Some(self.int(end, Some(text.trim_start_matches('+').to_string())));
        }
        let value = text.parse::<f64>().unwrap_or(f64::NAN);
        // бесконечность в JSON не пишется, Python отдаёт её словом
        let value = if value.is_finite() { J::Float(value) } else { J::Str(value.to_string()) };
        Some(Ok((end, value)))
    }

    fn int(&self, end: usize, n: Option<String>) -> P<(usize, J)> {
        n.and_then(|n| super::json::int(&n).ok())
            .map(|n| (end, n))
            .ok_or_else(|| format!("целое число длиннее {MAX_INT_DIGITS} цифр"))
    }
}

fn deep() -> String {
    "Слишком глубокая вложенность TOML".into()
}
