//! JSON с точными числами: разбор с сообщениями `json.loads` и запись, где «0.10» остаётся «0.10».

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::dec::Dec;

/// Глубже Python не может записать значение (`RecursionError`), а читает до этого предела с запасом.
const MAX_WRITE_DEPTH: usize = 497;
const MAX_READ_DEPTH: usize = 1000;
/// Предел `int()` Python на число цифр.
pub const MAX_INT_DIGITS: usize = 4300;
/// Столько знаков могут занять все дробные числа документа: «1e999999999» в развёрнутом виде — гигабайт нулей.
const MAX_FIXED: usize = 64 << 20;

pub type Dict = IndexMap<String, J>;

#[derive(Clone, Debug)]
pub enum J {
    Null,
    Bool(bool),
    /// Целое любой длины, запись как у `str(int)`.
    Int(String),
    Dec(Dec),
    Float(f64),
    Str(String),
    List(Vec<J>),
    Dict(Dict),
}

struct Parser<'a> {
    s: &'a [char],
    depth: usize,
    fixed: usize,
    /// Первая половина суррогатной пары без второй: код и место.
    half: Option<(u32, usize)>,
}

type P<T> = Result<T, String>;

/// `_loads`: ошибка — с номером строки и столбца.
pub fn loads(text: &str) -> P<J> {
    let s: Vec<char> = text.chars().collect();
    let mut p = Parser { s: &s, depth: 0, fixed: 0, half: None };
    if s.first() == Some(&'\u{feff}') {
        return p.err("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0);
    }
    let start = p.skip(0);
    let (value, end) = p.value(start)?;
    let end = p.skip(end);
    if end != s.len() {
        return p.err("после значения есть лишние данные", end);
    }
    // ошибки самого JSON важнее, поэтому только в конце
    if let Some((code, pos)) = p.half {
        return p.err(&format!("\\u{code:04x} — половина суррогатной пары, такого символа нет"), pos);
    }
    Ok(value)
}

impl Parser<'_> {
    fn err<T>(&self, what: &str, pos: usize) -> P<T> {
        let before = &self.s[..pos.min(self.s.len())];
        let line = before.iter().filter(|c| **c == '\n').count() + 1;
        let start = before.iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1);
        Err(format!("Ошибка JSON на строке {line}, столбце {}: {what}", pos - start + 1))
    }

    fn no_value<T>(&self, pos: usize) -> P<T> {
        self.err("ожидалось значение (возможно, лишняя запятая)", pos)
    }

    fn at(&self, i: usize) -> Option<char> {
        self.s.get(i).copied()
    }

    fn digit(&self, i: usize) -> bool {
        self.at(i).is_some_and(|c| c.is_ascii_digit())
    }

    fn skip(&self, mut i: usize) -> usize {
        while matches!(self.at(i), Some(' ' | '\t' | '\n' | '\r')) {
            i += 1;
        }
        i
    }

    fn word(&self, i: usize, word: &str) -> bool {
        word.chars().enumerate().all(|(k, c)| self.at(i + k) == Some(c))
    }

    fn value(&mut self, i: usize) -> P<(J, usize)> {
        match self.at(i) {
            Some('"') => self.string(i + 1).map(|(s, end)| (J::Str(s), end)),
            Some(open @ ('{' | '[')) => {
                self.depth += 1;
                if self.depth > MAX_READ_DEPTH {
                    return Err("Слишком глубокая вложенность JSON".into());
                }
                let r = if open == '{' { self.object(i + 1) } else { self.array(i + 1) };
                self.depth -= 1;
                r
            }
            _ if self.word(i, "null") => Ok((J::Null, i + 4)),
            _ if self.word(i, "true") => Ok((J::Bool(true), i + 4)),
            _ if self.word(i, "false") => Ok((J::Bool(false), i + 5)),
            _ if ["NaN", "Infinity", "-Infinity"].iter().any(|w| self.word(i, w)) => {
                Err("В JSON есть NaN или Infinity — такие числа не поддерживаются".into())
            }
            _ => self.number(i),
        }
    }

    fn object(&mut self, i: usize) -> P<(J, usize)> {
        let mut out = Dict::new();
        let mut i = self.skip(i);
        if self.at(i) == Some('}') {
            return Ok((J::Dict(out), i + 1));
        }
        loop {
            if self.at(i) != Some('"') {
                return self.err("имя поля должно быть в двойных кавычках", i);
            }
            let (key, end) = self.string(i + 1)?;
            i = self.skip(end);
            if self.at(i) != Some(':') {
                return self.err("ожидалось двоеточие после имени поля", i);
            }
            let (value, end) = self.value(self.skip(i + 1))?;
            out.insert(key, value);
            i = self.skip(end);
            match self.at(i) {
                Some('}') => return Ok((J::Dict(out), i + 1)),
                Some(',') => i = self.skip(i + 1),
                _ => return self.err("ожидалась запятая", i),
            }
        }
    }

    fn array(&mut self, i: usize) -> P<(J, usize)> {
        let mut out = vec![];
        let mut i = self.skip(i);
        if self.at(i) == Some(']') {
            return Ok((J::List(out), i + 1));
        }
        loop {
            let (value, end) = self.value(i)?;
            out.push(value);
            i = self.skip(end);
            match self.at(i) {
                Some(']') => return Ok((J::List(out), i + 1)),
                Some(',') => i = self.skip(i + 1),
                _ => return self.err("ожидалась запятая", i),
            }
        }
    }

    /// Четыре шестнадцатеричные цифры с позиции `i`; `bad` — место ошибки.
    fn hex4(&self, i: usize, bad: usize) -> P<u32> {
        let digits = self.s.get(i..i + 4).and_then(|h| h.iter().try_fold(0, |n, c| Some(n * 16 + c.to_digit(16)?)));
        digits.map_or_else(|| self.err("Invalid \\uXXXX escape", bad), Ok)
    }

    /// Строка после открывающей кавычки.
    fn string(&mut self, start: usize) -> P<(String, usize)> {
        let mut out = String::new();
        let mut i = start;
        loop {
            let c = match self.at(i) {
                None => return self.err("незакрытая кавычка", start - 1),
                Some('"') => return Ok((out, i + 1)),
                Some(c) if c < ' ' => return self.err("управляющий символ внутри строки", i),
                Some(c) => c,
            };
            i += 1;
            if c != '\\' {
                out.push(c);
                continue;
            }
            out.push(match self.at(i) {
                None => return self.err("незакрытая кавычка", start - 1),
                Some(c @ ('"' | '\\' | '/')) => c,
                Some('b') => '\u{8}',
                Some('f') => '\u{c}',
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('u') => {
                    // за четырьмя цифрами Python ждёт ещё хотя бы один символ
                    if i + 5 >= self.s.len() {
                        return self.err("Invalid \\uXXXX escape", i);
                    }
                    let mut code = self.hex4(i + 1, i)?;
                    i += 4;
                    if (0xD800..0xDC00).contains(&code)
                        && i + 7 < self.s.len()
                        && self.at(i + 1) == Some('\\')
                        && self.at(i + 2) == Some('u')
                    {
                        let low = self.hex4(i + 3, i + 2)?;
                        if (0xDC00..0xE000).contains(&low) {
                            code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                            i += 6;
                        }
                    }
                    char::from_u32(code).unwrap_or_else(|| {
                        self.half.get_or_insert((code, i - 5));
                        char::REPLACEMENT_CHARACTER
                    })
                }
                Some(_) => return self.err(" неверный символ после обратной косой черты", i - 1),
            });
            i += 1;
        }
    }

    fn number(&mut self, start: usize) -> P<(J, usize)> {
        let mut i = start + usize::from(self.at(start) == Some('-'));
        if !self.digit(i) {
            return self.no_value(start);
        }
        let zero = self.at(i) == Some('0');
        i += 1;
        while !zero && self.digit(i) {
            i += 1;
        }
        let whole = i;
        if self.at(i) == Some('.') && self.digit(i + 1) {
            i += 2;
            while self.digit(i) {
                i += 1;
            }
        }
        if matches!(self.at(i), Some('e' | 'E')) {
            let mut k = i + 1 + usize::from(matches!(self.at(i + 1), Some('+' | '-')));
            if self.digit(k) {
                while self.digit(k) {
                    k += 1;
                }
                i = k;
            }
        }
        let text: String = self.s[start..i].iter().collect();
        if i == whole {
            return int(&text).map(|n| (n, i)).map_err(|e| format!("Некорректный JSON: {e}"));
        }
        let too_big = || {
            let shown = super::clip(&text, 40);
            format!("В JSON есть число со слишком большой степенью: {shown}")
        };
        let dec = Dec::parse(&text).ok_or_else(too_big)?;
        self.fixed = self.fixed.saturating_add(dec.fixed_len());
        if self.fixed > MAX_FIXED {
            return Err(too_big());
        }
        Ok((J::Dec(dec), i))
    }
}

/// `int(text)` для десятичной записи; ошибка — текст `ValueError`.
pub fn int(text: &str) -> Result<J, String> {
    let (sign, digits) = text.strip_prefix('-').map_or(("", text), |d| ("-", d));
    if digits.len() > MAX_INT_DIGITS {
        return Err(format!(
            "Exceeds the limit ({MAX_INT_DIGITS} digits) for integer string conversion: value has {} digits; use \
             sys.set_int_max_str_digits() to increase the limit",
            digits.len()
        ));
    }
    Ok(J::Int(if digits == "0" { "0".into() } else { format!("{sign}{digits}") }))
}

/// `json.dumps(s, ensure_ascii=False)`.
fn quote(out: &mut String, s: &str) {
    out.push_str(&Value::from(s).to_string());
}

/// `_dumps`: с отступом или в одну строку без пробелов.
pub fn dumps(value: &J, indent: usize, sort_keys: bool) -> P<String> {
    let mut out = String::new();
    write(&mut out, value, indent, sort_keys, 0)?;
    Ok(out)
}

fn write(out: &mut String, value: &J, indent: usize, sort_keys: bool, level: usize) -> P<()> {
    if level > MAX_WRITE_DEPTH {
        return Err("Слишком глубокая вложенность JSON".into());
    }
    let line = |out: &mut String, level: usize| {
        if indent > 0 {
            out.push('\n');
            out.push_str(&" ".repeat(indent * level));
        }
    };
    match value {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Int(n) => out.push_str(n),
        J::Dec(d) => out.push_str(&d.fixed()),
        J::Float(f) => out.push_str(&bf_proto::pyjson::py_float_repr(*f)),
        J::Str(s) => quote(out, s),
        J::List(items) if items.is_empty() => out.push_str("[]"),
        J::Dict(items) if items.is_empty() => out.push_str("{}"),
        J::List(items) => {
            for (i, v) in items.iter().enumerate() {
                out.push(if i == 0 { '[' } else { ',' });
                line(out, level + 1);
                write(out, v, indent, sort_keys, level + 1)?;
            }
            line(out, level);
            out.push(']');
        }
        J::Dict(items) => {
            let mut pairs: Vec<(&String, &J)> = items.iter().collect();
            if sort_keys {
                pairs.sort_by_key(|(k, _)| *k);
            }
            for (i, (k, v)) in pairs.into_iter().enumerate() {
                out.push(if i == 0 { '{' } else { ',' });
                line(out, level + 1);
                quote(out, k);
                out.push_str(if indent > 0 { ": " } else { ":" });
                write(out, v, indent, sort_keys, level + 1)?;
            }
            line(out, level);
            out.push('}');
        }
    }
    Ok(())
}

/// `_plain`: значение для цепочек. Дробные — строкой с точным значением; так же и целые длиннее 64 бит,
/// которым нет места в числе `serde_json`.
pub fn plain(value: &J) -> Value {
    match value {
        J::Null => Value::Null,
        J::Bool(b) => (*b).into(),
        J::Int(n) => match (n.parse::<i64>(), n.parse::<u64>()) {
            (Ok(n), _) => n.into(),
            (_, Ok(n)) => n.into(),
            _ => n.as_str().into(),
        },
        J::Dec(d) => d.fixed().into(),
        J::Float(f) => (*f).into(),
        J::Str(s) => s.as_str().into(),
        J::List(items) => items.iter().map(plain).collect(),
        J::Dict(items) => Value::Object(items.iter().map(|(k, v)| (k.clone(), plain(v))).collect::<Map<_, _>>()),
    }
}
