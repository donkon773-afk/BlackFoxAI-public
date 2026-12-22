//! Лексемы Python 3.12: отступы, скобки, числа, строки и f-строки (PEP 701). Тексты ошибок и места — как у CPython
//! (Parser/tokenizer.c).

use unicode_general_category::{get_general_category, GeneralCategory as G};

use super::py_expr::printable_cp;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum K {
    Name,
    Kw,
    Num,
    Str,
    Op,
    Newline,
    Indent,
    Dedent,
    End,
    FStart,
    FMid,
    FEnd,
}

#[derive(Clone, Copy, Debug)]
pub struct Tok {
    pub k: K,
    /// Знак или ключевое слово; у прочих лексем пусто.
    pub s: &'static str,
    pub a: usize,
    pub b: usize,
    /// Начало строки кода, на которой начинается лексема.
    pub ls: usize,
    pub line: u32,
    pub end_line: u32,
    /// Глубина скобок после лексемы.
    pub level: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SynErr {
    pub line: u32,
    pub offset: usize,
    pub msg: String,
}

/// Чем закончилась неудача лексического разбора.
#[derive(Debug)]
pub enum Bad {
    /// Готовая ошибка: важнее любой ошибки разбора.
    Raised(SynErr),
    /// Коды `tok->done`: видны, только если до лексемы дошёл сам разбор.
    Eof,
    Dedent,
    Tabs,
    TooDeep,
    Backslash,
}

#[derive(Clone, Copy)]
struct Mode {
    in_expr: bool,
    quote: u8,
    size: usize,
    start: usize,
    line_start: usize,
    line: u32,
    raw: bool,
    depth: i32,
    expr_depth: i32,
    in_spec: bool,
}

pub struct Lexer<'a> {
    src: &'a [u8],
    pub cur: usize,
    inp: usize,
    /// Откуда CPython считает место ошибки в продолженной строке.
    pub buf: usize,
    pub line_start: usize,
    pub line: u32,
    bol: bool,
    indents: Vec<(usize, usize)>,
    pending: i32,
    /// Открытые скобки: знак, номер строки, начало строки, место.
    pub parens: Vec<(u8, u32, usize, usize)>,
    modes: Vec<Mode>,
    start: usize,
}

const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or",
    "pass", "raise", "return", "try", "while", "with", "yield",
];
const OPS: [&str; 48] = [
    "**=", "//=", ">>=", "<<=", "...", "!=", "->", "==", ":=", "<=", ">=", "<<", ">>", "<>", "**", "//", "+=", "-=", "*=",
    "/=", "%=", "&=", "|=", "^=", "@=", "+", "-", "*", "/", "%", "&", "|", "^", "~", "<", ">", "(", ")", "[", "]", "{",
    "}", ",", ":", ".", ";", "@", "=",
];
const MAX_LEVEL: usize = 200;
const MAX_INDENT: usize = 100;
const MAX_FSTRINGS: usize = 150;

fn id_start(c: char) -> bool {
    use G::*;
    if c.is_ascii() {
        return c == '_' || c.is_ascii_alphabetic();
    }
    let letter = matches!(
        get_general_category(c),
        UppercaseLetter | LowercaseLetter | TitlecaseLetter | ModifierLetter | OtherLetter | LetterNumber
    );
    // XID_Start: Other_ID_Start минус знаки, которые меняет NFKC
    (letter || matches!(c, '\u{1885}'..='\u{1886}' | '\u{2118}' | '\u{212e}'))
        && !matches!(c, '\u{37a}' | '\u{e33}' | '\u{eb3}' | '\u{309b}'..='\u{309c}' | '\u{2e2f}'
            | '\u{fc5e}'..='\u{fc63}' | '\u{fdfa}'..='\u{fdfb}' | '\u{fe70}' | '\u{fe72}' | '\u{fe74}' | '\u{fe76}'
            | '\u{fe78}' | '\u{fe7a}' | '\u{fe7c}' | '\u{fe7e}' | '\u{ff9e}'..='\u{ff9f}')
}

fn id_continue(c: char) -> bool {
    use G::*;
    if c.is_ascii() {
        return c == '_' || c.is_ascii_alphanumeric();
    }
    let part = matches!(get_general_category(c), NonspacingMark | SpacingMark | DecimalNumber | ConnectorPunctuation);
    id_start(c)
        || part
        || matches!(c, '\u{b7}' | '\u{387}' | '\u{e33}' | '\u{eb3}' | '\u{1369}'..='\u{1371}' | '\u{19da}'
            | '\u{ff9e}'..='\u{ff9f}')
}

type Digit = fn(u8) -> bool;

fn word(c: u8) -> bool {
    c == b'_' || c.is_ascii_alphanumeric() || c >= 128
}

impl<'a> Lexer<'a> {
    /// Код должен заканчиваться переводом строки `\n`; других переводов и нулевых байтов в нём нет.
    pub fn new(src: &'a [u8]) -> Self {
        Lexer {
            src,
            cur: 0,
            inp: 0,
            buf: 0,
            line_start: 0,
            line: 0,
            bol: true,
            indents: vec![(0, 0)],
            pending: 0,
            parens: vec![],
            modes: vec![],
            start: 0,
        }
    }

    /// Следующий байт; 0 — конец кода. Номер строки растёт, когда читается её первый байт.
    fn next(&mut self) -> u8 {
        if self.cur == self.inp {
            if self.inp == self.src.len() {
                return 0;
            }
            self.line_start = self.cur;
            self.buf = self.cur;
            self.line += 1;
            let rest = &self.src[self.cur..];
            self.inp += rest.iter().position(|c| *c == b'\n').map_or(rest.len(), |i| i + 1);
        }
        self.cur += 1;
        self.src[self.cur - 1]
    }

    fn back(&mut self, c: u8) {
        if c != 0 {
            self.cur -= 1;
        }
    }

    /// Сколько знаков в строке кода до текущего места: столбец последнего прочитанного знака, с единицы.
    pub fn chars_to_cur(&self) -> usize {
        self.chars(self.line_start, self.cur)
    }

    pub fn chars(&self, a: usize, b: usize) -> usize {
        self.src[a..b.max(a)].iter().filter(|c| **c & 0xc0 != 0x80).count()
    }

    fn err<T>(&self, msg: impl Into<String>) -> Result<T, Bad> {
        Err(Bad::Raised(SynErr { line: self.line, offset: self.chars_to_cur(), msg: msg.into() }))
    }

    fn make(&self, k: K, s: &'static str, a: usize, b: usize) -> Tok {
        Tok {
            k,
            s,
            a,
            b,
            ls: self.line_start,
            line: self.line,
            end_line: self.line,
            level: self.parens.len(),
        }
    }

    /// Лексема без места: отступ или конец файла.
    fn bare(&self, k: K) -> Tok {
        self.make(k, "", self.cur, self.cur)
    }

    pub fn token(&mut self) -> Result<Tok, Bad> {
        match self.modes.last() {
            Some(m) if !m.in_expr => self.fstring(),
            _ => self.normal(),
        }
    }

    fn continuation(&mut self) -> Result<(), Bad> {
        if self.next() != b'\n' {
            return Err(Bad::Backslash);
        }
        match self.next() {
            0 => Err(Bad::Eof),
            c => {
                self.back(c);
                Ok(())
            }
        }
    }

    /// Отступ новой строки; `true` — строка пустая или только с комментарием.
    fn indentation(&mut self) -> Result<bool, Bad> {
        let (mut col, mut alt, mut cont) = (0usize, 0usize, 0usize);
        let c = loop {
            match self.next() {
                b' ' => (col, alt) = (col + 1, alt + 1),
                b'\t' => (col, alt) = ((col / 8 + 1) * 8, alt + 1),
                0x0c => (col, alt) = (0, 0),
                b'\\' => {
                    // отступ нельзя разбить на несколько строк: действует тот, что до первой косой черты
                    if cont == 0 {
                        cont = col;
                    }
                    self.continuation()?;
                }
                c => break c,
            }
        };
        self.back(c);
        if c == b'#' || c == b'\n' {
            return Ok(true);
        }
        if !self.parens.is_empty() {
            return Ok(false);
        }
        if cont != 0 {
            (col, alt) = (cont, cont);
        }
        let top = *self.indents.last().unwrap();
        if col > top.0 {
            if self.indents.len() >= MAX_INDENT {
                self.cur = self.inp;
                return Err(Bad::TooDeep);
            }
            if alt <= top.1 {
                self.cur = self.inp;
                return Err(Bad::Tabs);
            }
            self.pending += 1;
            self.indents.push((col, alt));
            return Ok(false);
        }
        while self.indents.len() > 1 && col < self.indents.last().unwrap().0 {
            self.pending -= 1;
            self.indents.pop();
        }
        let top = *self.indents.last().unwrap();
        if (col, alt) != top {
            self.cur = self.inp;
            return Err(if col != top.0 { Bad::Dedent } else { Bad::Tabs });
        }
        Ok(false)
    }

    fn normal(&mut self) -> Result<Tok, Bad> {
        let mut blank;
        'line: loop {
            blank = false;
            if std::mem::take(&mut self.bol) {
                blank = self.indentation()?;
            }
            if self.pending < 0 {
                self.pending += 1;
                return Ok(self.bare(K::Dedent));
            }
            if self.pending > 0 {
                self.pending -= 1;
                return Ok(self.bare(K::Indent));
            }
            loop {
                let mut c = self.next();
                while matches!(c, b' ' | b'\t' | 0x0c) {
                    c = self.next();
                }
                self.start = self.cur.saturating_sub((c != 0) as usize);
                if c == b'#' {
                    while c != 0 && c != b'\n' {
                        c = self.next();
                    }
                }
                match c {
                    0 if self.parens.is_empty() => return Ok(self.bare(K::End)),
                    0 => return Err(Bad::Eof),
                    b'\n' => {
                        self.bol = true;
                        if blank || !self.parens.is_empty() {
                            continue 'line;
                        }
                        return Ok(self.make(K::Newline, "", self.start, self.cur - 1));
                    }
                    b'\\' => {
                        let buf = self.buf;
                        self.continuation()?;
                        self.buf = buf;
                    }
                    _ => return self.lexeme(c),
                }
            }
        }
    }

    fn lexeme(&mut self, first: u8) -> Result<Tok, Bad> {
        let mut c = first;
        if c == b'_' || c.is_ascii_alphabetic() || c >= 128 {
            let (mut b, mut r, mut u, mut f) = (false, false, false, false);
            loop {
                match c {
                    b'b' | b'B' if !(b || u || f) => b = true,
                    b'u' | b'U' if !(b || u || r || f) => u = true,
                    b'r' | b'R' if !(r || u) => r = true,
                    b'f' | b'F' if !(f || b || u) => f = true,
                    _ => break,
                }
                c = self.next();
                if c == b'"' || c == b'\'' {
                    return if f { self.fstring_start(c, r) } else { self.string(c) };
                }
            }
            while word(c) {
                c = self.next();
            }
            self.back(c);
            return self.name();
        }
        if c.is_ascii_digit() {
            return self.number(c);
        }
        if c == b'.' {
            let d = self.next();
            self.back(d);
            if d.is_ascii_digit() {
                return self.number(c);
            }
        }
        if c == b'"' || c == b'\'' {
            return self.string(c);
        }
        self.operator(c)
    }

    fn name(&mut self) -> Result<Tok, Bad> {
        let text = std::str::from_utf8(&self.src[self.start..self.cur]).unwrap_or("");
        if !text.is_ascii() {
            let mut it = text.char_indices();
            let bad = it.next().filter(|(_, c)| !id_start(*c)).or_else(|| it.find(|(_, c)| !id_continue(*c)));
            if let Some((i, c)) = bad {
                self.cur = self.start + i + c.len_utf8();
                let hex = format!("{:04X}", c as u32);
                return self.err(if printable_cp(c as u32) {
                    format!("invalid character '{c}' (U+{hex})")
                } else {
                    format!("invalid non-printable character U+{hex}")
                });
            }
        }
        match KEYWORDS.binary_search(&text) {
            Ok(i) => Ok(self.make(K::Kw, KEYWORDS[i], self.start, self.cur)),
            Err(_) => Ok(self.make(K::Name, "", self.start, self.cur)),
        }
    }

    // ---- числа ----

    /// Цифры с одиночными подчёркиваниями; возвращает первый знак после них.
    fn decimal_tail(&mut self) -> Result<u8, Bad> {
        loop {
            let mut c = self.next();
            while c.is_ascii_digit() {
                c = self.next();
            }
            if c != b'_' {
                return Ok(c);
            }
            c = self.next();
            if !c.is_ascii_digit() {
                self.back(c);
                return self.err("invalid decimal literal");
            }
        }
    }

    /// После числа не может сразу идти имя; исключение — ключевые слова вроде `1if x else 2`.
    fn number_end(&mut self, c: u8, kind: &str) -> Result<(), Bad> {
        let rest = &self.src[self.cur..];
        let next_is = |s: &[u8]| rest.starts_with(s) && !rest.get(s.len()).copied().is_some_and(word);
        let keyword = match c {
            b'a' => next_is(b"nd"),
            b'e' => next_is(b"lse"),
            b'f' => next_is(b"or"),
            b'i' => matches!(rest.first(), Some(b'f' | b'n' | b's')),
            b'o' => next_is(b"r"),
            b'n' => next_is(b"ot"),
            _ => false,
        };
        if !keyword && c < 128 && word(c) {
            self.back(c);
            return self.err(format!("invalid {kind} literal"));
        }
        Ok(())
    }

    fn radix(&mut self, kind: &str, ok: fn(u8) -> bool) -> Result<u8, Bad> {
        let mut c = self.next();
        loop {
            if c == b'_' {
                c = self.next();
            }
            if !ok(c) {
                if c.is_ascii_digit() {
                    return self.err(format!("invalid digit '{}' in {kind} literal", c as char));
                }
                self.back(c);
                return self.err(format!("invalid {kind} literal"));
            }
            while ok(c) {
                c = self.next();
            }
            if c != b'_' {
                break;
            }
        }
        if c.is_ascii_digit() {
            return self.err(format!("invalid digit '{}' in {kind} literal", c as char));
        }
        self.number_end(c, kind)?;
        Ok(c)
    }

    fn number(&mut self, first: u8) -> Result<Tok, Bad> {
        let mut c = first;
        let mut octal_like = false;
        if first == b'0' {
            c = self.next();
            let radix: Option<(&str, Digit)> = match c {
                b'x' | b'X' => Some(("hexadecimal", |c| c.is_ascii_hexdigit())),
                b'o' | b'O' => Some(("octal", |c| (b'0'..b'8').contains(&c))),
                b'b' | b'B' => Some(("binary", |c| c == b'0' || c == b'1')),
                _ => None,
            };
            if let Some((kind, ok)) = radix {
                let c = self.radix(kind, ok)?;
                self.back(c);
                return Ok(self.make(K::Num, "", self.start, self.cur));
            }
            loop {
                if c == b'_' {
                    c = self.next();
                    if !c.is_ascii_digit() {
                        self.back(c);
                        return self.err("invalid decimal literal");
                    }
                }
                if c != b'0' {
                    break;
                }
                c = self.next();
            }
            if c.is_ascii_digit() {
                octal_like = true;
                c = self.decimal_tail()?;
            }
        } else if first != b'.' {
            c = self.decimal_tail()?;
        }
        let mut float = false;
        if c == b'.' {
            float = true;
            c = self.next();
            if c.is_ascii_digit() {
                c = self.decimal_tail()?;
            }
        }
        if matches!(c, b'e' | b'E') {
            let e = c;
            c = self.next();
            if c == b'+' || c == b'-' {
                c = self.next();
                if !c.is_ascii_digit() {
                    self.back(c);
                    return self.err("invalid decimal literal");
                }
            } else if !c.is_ascii_digit() {
                self.back(c);
                self.number_end(e, "decimal")?;
                self.back(e);
                return Ok(self.make(K::Num, "", self.start, self.cur));
            }
            float = true;
            c = self.decimal_tail()?;
        }
        if matches!(c, b'j' | b'J') {
            c = self.next();
            self.number_end(c, "imaginary")?;
        } else if octal_like && !float {
            self.back(c);
            // место ошибки — начало числа
            let line = self.line;
            let offset = self.chars(self.line_start, self.start) + 1;
            let msg = "leading zeros in decimal integer literals are not permitted; use an 0o prefix for octal integers";
            return Err(Bad::Raised(SynErr { line, offset, msg: msg.into() }));
        } else {
            self.number_end(c, "decimal")?;
        }
        self.back(c);
        Ok(self.make(K::Num, "", self.start, self.cur))
    }

    // ---- строки ----

    /// Лексема, начало которой, возможно, на одной из прошлых строк.
    fn spanning(&self, k: K, line: u32, line_start: usize) -> Tok {
        let mut t = self.make(k, "", self.start, self.cur);
        (t.line, t.ls) = (line, line_start);
        t
    }

    fn string(&mut self, quote: u8) -> Result<Tok, Bad> {
        let (line, line_start) = (self.line, self.line_start);
        let (mut size, mut end) = (1, 0);
        let mut c = self.next();
        if c == quote {
            c = self.next();
            if c == quote {
                size = 3;
            } else {
                end = 1;
            }
        }
        if c != quote {
            self.back(c);
        }
        while end != size {
            c = self.next();
            if c == 0 || (size == 1 && c == b'\n') {
                let last = self.line;
                self.cur = self.start + 1;
                self.line_start = line_start;
                self.line = line;
                if self.modes.last().is_some_and(|m| m.quote == quote && m.size == size) {
                    return self.err("f-string: expecting '}'");
                }
                let kind = if size == 3 { "triple-quoted string" } else { "string" };
                return self.err(format!("unterminated {kind} literal (detected at line {last})"));
            }
            if c == quote {
                end += 1;
            } else {
                end = 0;
                if c == b'\\' {
                    self.next();
                }
            }
        }
        Ok(self.spanning(K::Str, line, line_start))
    }

    fn fstring_start(&mut self, quote: u8, raw: bool) -> Result<Tok, Bad> {
        let mut size = 1;
        let a = self.next();
        if a == quote {
            let b = self.next();
            if b == quote {
                size = 3;
            } else {
                self.back(b);
                self.back(a);
            }
        } else {
            self.back(a);
        }
        if self.modes.len() + 2 > MAX_FSTRINGS {
            return self.err("too many nested f-strings");
        }
        self.modes.push(Mode {
            in_expr: false,
            quote,
            size,
            start: self.start,
            line_start: self.line_start,
            line: self.line,
            raw,
            depth: 0,
            expr_depth: -1,
            in_spec: false,
        });
        Ok(self.make(K::FStart, "", self.start, self.cur))
    }

    /// Текст f-строки до `{`, `}` или закрывающей кавычки.
    fn fstring(&mut self) -> Result<Tok, Bad> {
        const MAX_NESTING: i32 = 3;
        let top = self.modes.len() - 1;
        let m = self.modes[top];
        self.start = self.cur;
        let first = self.next();
        // первая строка лексемы: next() мог перейти на новую
        let (line, line_start) = (self.line, self.line_start);
        if first == b'{' {
            let p = self.next();
            self.back(p);
            self.back(first);
            if p != b'{' {
                return self.enter_expr(top, MAX_NESTING).and_then(|_| self.normal());
            }
        } else {
            self.back(first);
        }
        if self.src[self.cur..].iter().take(m.size).filter(|c| **c == m.quote).count() == m.size {
            for _ in 0..m.size {
                self.next();
            }
            self.modes.pop();
            return Ok(self.spanning(K::FEnd, line, line_start));
        }
        let (mut end, mut named) = (0, false);
        while end != m.size {
            let c = self.next();
            let in_spec = m.in_spec && m.expr_depth >= 0;
            if c == 0 || (m.size == 1 && c == b'\n') {
                if in_spec && c == b'\n' {
                    self.back(c);
                    self.modes[top].in_expr = true;
                    self.modes[top].in_spec = false;
                    return Ok(self.spanning(K::FMid, line, line_start));
                }
                let last = self.line;
                self.cur = m.start + 1;
                self.line_start = m.line_start;
                self.line = m.line;
                let kind = if m.size == 3 { "triple-quoted f-string" } else { "f-string" };
                return self.err(format!("unterminated {kind} literal (detected at line {last})"));
            }
            if c == m.quote {
                end += 1;
                continue;
            }
            end = 0;
            match c {
                b'{' => {
                    let p = self.next();
                    if p != b'{' || in_spec {
                        self.back(p);
                        self.back(c);
                        self.enter_expr(top, MAX_NESTING)?;
                        return Ok(self.spanning(K::FMid, line, line_start));
                    }
                    let mut t = self.spanning(K::FMid, line, line_start);
                    t.b -= 1;
                    return Ok(t);
                }
                b'}' => {
                    if named {
                        return Ok(self.spanning(K::FMid, line, line_start));
                    }
                    let p = self.next();
                    if p == b'}' && !in_spec && m.depth == 0 {
                        let mut t = self.spanning(K::FMid, line, line_start);
                        t.b -= 1;
                        return Ok(t);
                    }
                    self.back(p);
                    self.back(c);
                    self.modes[top].in_expr = true;
                    return Ok(self.spanning(K::FMid, line, line_start));
                }
                b'\\' => {
                    let p = self.next();
                    if p == b'{' || p == b'}' {
                        self.back(p);
                    } else if !m.raw && p == b'N' {
                        let q = self.next();
                        if q == b'{' {
                            named = true;
                        } else {
                            self.back(q);
                        }
                    }
                }
                _ => {}
            }
        }
        self.cur -= m.size;
        Ok(self.spanning(K::FMid, line, line_start))
    }

    fn enter_expr(&mut self, top: usize, limit: i32) -> Result<(), Bad> {
        self.modes[top].expr_depth += 1;
        if self.modes[top].expr_depth >= limit {
            return self.err("f-string: expressions nested too deeply");
        }
        self.modes[top].in_expr = true;
        Ok(())
    }

    // ---- знаки ----

    fn operator(&mut self, c: u8) -> Result<Tok, Bad> {
        let one = |s: &mut Self, name| Ok(s.make(K::Op, name, s.start, s.cur));
        if let Some(m) = self.modes.last_mut().filter(|m| m.expr_depth >= 0) {
            if c == b':' && m.depth - 1 == m.expr_depth {
                m.in_expr = false;
                m.in_spec = true;
                return one(self, ":");
            }
        }
        let rest = &self.src[self.start..];
        let op = OPS.iter().copied().find(|o| rest.starts_with(o.as_bytes()));
        if let Some(op) = op.filter(|o| o.len() > 1) {
            self.cur = self.start + op.len();
            return one(self, op);
        }
        match c {
            b'(' | b'[' | b'{' => {
                if self.parens.len() >= MAX_LEVEL {
                    return self.err("too many nested parentheses");
                }
                self.parens.push((c, self.line, self.line_start, self.start));
                if let Some(m) = self.modes.last_mut() {
                    m.depth += 1;
                }
            }
            b')' | b']' | b'}' => self.close(c)?,
            _ => {}
        }
        if c < 32 || c == 127 {
            return self.err(format!("invalid non-printable character U+{c:04X}"));
        }
        // `$`, `?`, `!` и обратный апостроф: лексема есть, но грамматика её не знает
        one(self, op.unwrap_or(if c == b'!' { "!" } else { "?" }))
    }

    fn close(&mut self, c: u8) -> Result<(), Bad> {
        let mode = self.modes.last().copied();
        if mode.is_some_and(|m| m.depth == 0) && c == b'}' {
            return self.err("f-string: single '}' is not allowed");
        }
        let Some((open, line, ..)) = self.parens.pop() else {
            return self.err(format!("unmatched '{}'", c as char));
        };
        if !matches!((open, c), (b'(', b')') | (b'[', b']') | (b'{', b'}')) {
            if open == b'{' && mode.is_some_and(|m| m.depth - 1 == m.expr_depth) {
                return self.err(format!("f-string: unmatched '{}'", c as char));
            }
            let (c, open) = (c as char, open as char);
            let mut msg = format!("closing parenthesis '{c}' does not match opening parenthesis '{open}'");
            if line != self.line {
                msg += &format!(" on line {line}");
            }
            return self.err(msg);
        }
        if let Some(m) = self.modes.last_mut() {
            m.depth -= 1;
            if c == b'}' && m.depth == m.expr_depth {
                m.expr_depth -= 1;
                m.in_expr = false;
                m.in_spec = false;
            }
        }
        Ok(())
    }
}
