//! Разбор выражения по правилам `ast.parse(…, mode="eval")` Python 3.12, с теми же текстами синтаксических ошибок.
//!
//! Для расчёта нужны только числа, имена, операции и вызовы. Остальной синтаксис Python (списки, сравнения, строки,
//! индексы) разбирается ровно настолько, чтобы отличить «так нельзя в калькуляторе» от «ошибка в записи».

use num_bigint::BigInt;
use unicode_normalization::UnicodeNormalization;

use super::dec::Dec;
use crate::t_text::{pyre::is_identifier, uni};

const MAX_BRACKETS: usize = 200;
/// Глубже Python упирается в предел рекурсии.
const MAX_DEPTH: usize = 990;
pub const TOO_DEEP: &str = "Слишком глубокая вложенность скобок в выражении";

pub enum Node {
    Num(Dec),
    /// Строка, True, None, мнимое число — то, что калькулятор не считает.
    Const(&'static str),
    Name(String),
    /// Знак перед числом; «~» и «not» калькулятор не знает.
    Unary(&'static str, Box<Node>),
    Binary(&'static str, Box<Node>, Box<Node>),
    Call { func: Box<Node>, args: Vec<Node>, keywords: bool },
    /// Прочий синтаксис: как он назван в сообщениях Python.
    Other(&'static str),
}

pub enum Bad {
    Syntax(String),
    /// Готовый ответ.
    Text(&'static str),
}
type R<T> = Result<T, Bad>;

fn bad<T>(m: impl Into<String>) -> R<T> {
    Err(Bad::Syntax(m.into()))
}
fn invalid<T>() -> R<T> {
    bad("invalid syntax")
}

// ---- лексемы -----------------------------------------------------------------------------------------------------

enum Tok {
    Num(Dec),
    Imaginary,
    Name(String),
    /// Строка: байтовая ли, f-строка ли, только ли из ASCII.
    Str { bytes: bool, format: bool, ascii: bool },
    Op(&'static str),
    Newline,
    Indent,
}

const OPS: [&str; 48] = [
    "**=", "//=", "<<=", ">>=", "...", "**", "//", "<<", ">>", "<=", ">=", "==", "!=", "<>", "->", "+=", "-=", "*=",
    "/=", "%=", "&=", "|=", "^=", "@=", ":=", "+", "-", "*", "/", "%", "&", "|", "^", "~", "@", "<", ">", "=", ".",
    ",", ":", ";", "(", ")", "[", "]", "{", "}",
];

struct Lexer {
    c: Vec<char>,
    i: usize,
}

impl Lexer {
    fn at(&self, i: usize) -> char {
        self.c.get(i).copied().unwrap_or('\0')
    }
    fn starts(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(k, c)| self.at(self.i + k) == c)
    }
    /// Цифры с одиночными подчёркиваниями; `false` — подчёркивание не на месте.
    fn digits(&mut self) -> bool {
        loop {
            while self.at(self.i).is_ascii_digit() {
                self.i += 1;
            }
            if self.at(self.i) != '_' {
                return true;
            }
            self.i += 1;
            if !self.at(self.i).is_ascii_digit() {
                return false;
            }
        }
    }
    /// Сразу за числом не может идти буква, кроме слов вроде «if» и «or».
    fn number_end(&self, kind: &str) -> R<()> {
        let c = self.at(self.i);
        let word = ["and", "else", "for", "if", "in", "is", "or", "not"].iter().any(|w| self.starts(w));
        if !word && (c.is_ascii_alphanumeric() || c == '_') {
            return bad(format!("invalid {kind} literal"));
        }
        Ok(())
    }
    fn radix(&mut self, base: u32, kind: &str) -> R<Tok> {
        self.i += 2;
        let from = self.i;
        // после «0x» и после каждого подчёркивания нужна цифра
        loop {
            self.i += (self.at(self.i) == '_') as usize;
            let c = self.at(self.i);
            if c.is_ascii_digit() && !c.is_digit(base) {
                return bad(format!("invalid digit '{c}' in {kind} literal"));
            }
            if !c.is_digit(base) {
                return bad(format!("invalid {kind} literal"));
            }
            while self.at(self.i).is_digit(base) {
                self.i += 1;
            }
            if self.at(self.i) != '_' {
                break;
            }
        }
        let c = self.at(self.i);
        if c.is_ascii_digit() {
            return bad(format!("invalid digit '{c}' in {kind} literal"));
        }
        self.number_end(kind)?;
        let text: String = self.c[from..self.i].iter().filter(|c| **c != '_').collect();
        Ok(Tok::Num(Dec::big(&BigInt::parse_bytes(text.as_bytes(), base).unwrap_or_default())))
    }
    fn number(&mut self) -> R<Tok> {
        let from = self.i;
        if self.at(from) == '0' {
            match self.at(from + 1) {
                'x' | 'X' => return self.radix(16, "hexadecimal"),
                'o' | 'O' => return self.radix(8, "octal"),
                'b' | 'B' => return self.radix(2, "binary"),
                _ => {}
            }
        }
        const BAD: &str = "invalid decimal literal";
        let mut float = false;
        if !self.digits() {
            return bad(BAD);
        }
        let whole = self.i;
        if self.at(self.i) == '.' {
            float = true;
            self.i += 1;
            if self.at(self.i).is_ascii_digit() && !self.digits() {
                return bad(BAD);
            }
        }
        if matches!(self.at(self.i), 'e' | 'E') {
            let sign = matches!(self.at(self.i + 1), '+' | '-');
            if self.at(self.i + 1 + sign as usize).is_ascii_digit() {
                float = true;
                self.i += 1 + sign as usize;
                if !self.digits() {
                    return bad(BAD);
                }
            } else if sign {
                return bad(BAD);
            }
        }
        if matches!(self.at(self.i), 'e' | 'E') {
            self.number_end("decimal")?;
        }
        let text: String = self.c[from..self.i].iter().filter(|c| **c != '_').collect();
        if matches!(self.at(self.i), 'j' | 'J') {
            self.i += 1;
            self.number_end("imaginary")?;
            return Ok(Tok::Imaginary);
        }
        if !float && text.starts_with('0') && self.c[from..whole].iter().any(|c| matches!(c, '1'..='9')) {
            return bad(
                "leading zeros in decimal integer literals are not permitted; use an 0o prefix for octal integers",
            );
        }
        self.number_end("decimal")?;
        // дробное число в Python — float: калькулятор берёт его кратчайшую запись
        let text = if float {
            let v: f64 = text.parse().unwrap_or(f64::INFINITY);
            if v.is_infinite() { "inf".into() } else { bf_proto::pyjson::py_float_repr(v) }
        } else {
            text
        };
        Dec::parse(&text).map(Tok::Num).or_else(|_| bad(BAD))
    }
    fn string(&mut self, bytes: bool, format: bool) -> R<Tok> {
        let q = self.at(self.i);
        let from = self.i;
        let size = if self.at(from + 1) == q && self.at(from + 2) == q { 3 } else { 1 };
        self.i += size;
        let mut end = 0;
        while end < size {
            let c = self.at(self.i);
            if self.i >= self.c.len() || (size == 1 && c == '\n') {
                let line = 1 + self.c[..self.i].iter().filter(|c| **c == '\n').count();
                let triple = if size == 3 { "triple-quoted " } else { "" };
                let f = if format { "f-" } else { "" };
                return bad(format!("unterminated {triple}{f}string literal (detected at line {line})"));
            }
            end = if c == q { end + 1 } else { 0 };
            self.i += 1 + (c == '\\') as usize;
        }
        let ascii = self.c[from..self.i].iter().all(char::is_ascii);
        Ok(Tok::Str { bytes, format, ascii })
    }
    fn name(&mut self) -> R<Tok> {
        let from = self.i;
        while matches!(self.at(self.i), 'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '\u{80}'..) {
            self.i += 1;
        }
        let text: String = self.c[from..self.i].iter().collect();
        if matches!(self.at(self.i), '"' | '\'') {
            let prefix = text.to_ascii_lowercase();
            if matches!(prefix.as_str(), "b" | "u" | "r" | "f" | "br" | "rb" | "fr" | "rf") {
                return self.string(prefix.contains('b'), prefix.contains('f'));
            }
        }
        if text.is_ascii() || is_identifier(&text) {
            return Ok(Tok::Name(if text.is_ascii() { text } else { text.nfkc().collect() }));
        }
        let wrong = (1..).map(|n| &self.c[from..from + n]).find(|s| !is_identifier(&s.iter().collect::<String>()));
        Err(wrong_char(wrong.and_then(|s| s.last()).copied().unwrap_or(' ')))
    }
}

fn wrong_char(c: char) -> Bad {
    let n = c as u32;
    Bad::Syntax(if uni::printable(c) {
        format!("invalid character '{c}' (U+{n:04X})")
    } else {
        format!("invalid non-printable character U+{n:04X}")
    })
}

/// Лексемы и глубина скобок после каждой.
type Tokens = Vec<(Tok, usize)>;

/// Второе в ответе — незакрытые скобки.
fn tokenize(s: &str) -> R<(Tokens, Vec<char>)> {
    if s.contains('\0') {
        return bad("source code string cannot contain null bytes");
    }
    let c = s.replace("\r\n", "\n").replace('\r', "\n").chars().collect();
    let mut x = Lexer { c, i: 0 };
    let (mut out, mut open): (Tokens, Vec<(char, usize)>) = (vec![], vec![]);
    let mut line = 1;
    while x.i < x.c.len() {
        let c = x.at(x.i);
        let tok = match c {
            ' ' | '\t' | '\x0c' => {
                x.i += 1;
                continue;
            }
            '#' => {
                while x.i < x.c.len() && x.at(x.i) != '\n' {
                    x.i += 1;
                }
                continue;
            }
            '\n' => {
                x.i += 1;
                line += 1;
                if !open.is_empty() {
                    continue;
                }
                let blank = x.c[x.i..].iter().take_while(|c| matches!(c, ' ' | '\t' | '\x0c')).count();
                if matches!(x.at(x.i + blank), '\n' | '#' | '\0') {
                    continue;
                }
                out.push((Tok::Newline, 0));
                if blank == 0 {
                    continue;
                }
                Tok::Indent
            }
            '\\' => {
                if x.at(x.i + 1) != '\n' {
                    return bad("unexpected character after line continuation character");
                }
                x.i += 2;
                line += 1;
                continue;
            }
            '0'..='9' => x.number()?,
            '.' if x.at(x.i + 1).is_ascii_digit() => x.number()?,
            '"' | '\'' => x.string(false, false)?,
            'a'..='z' | 'A'..='Z' | '_' | '\u{80}'.. => x.name()?,
            _ if !uni::printable(c) => return Err(wrong_char(c)),
            _ => {
                let op = OPS.iter().find(|o| x.starts(o)).copied().unwrap_or("?");
                x.i += op.len();
                match op {
                    "(" | "[" | "{" => {
                        if open.len() >= MAX_BRACKETS {
                            return bad("too many nested parentheses");
                        }
                        open.push((c, line));
                    }
                    ")" | "]" | "}" => match open.pop() {
                        None => return bad(format!("unmatched '{c}'")),
                        Some(('(', _)) if c == ')' => {}
                        Some(('[', _)) if c == ']' => {}
                        Some(('{', _)) if c == '}' => {}
                        Some((o, l)) => {
                            let on = if l != line { format!(" on line {l}") } else { String::new() };
                            let m = "does not match opening parenthesis";
                            return bad(format!("closing parenthesis '{c}' {m} '{o}'{on}"));
                        }
                    },
                    _ => {}
                }
                Tok::Op(op)
            }
        };
        out.push((tok, open.len()));
    }
    Ok((out, open.into_iter().map(|o| o.0).collect()))
}

// ---- грамматика --------------------------------------------------------------------------------------------------

const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
    "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal",
    "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];

/// Двухместные операции: знак и старшинство.
const BINARY: [(&str, u8); 12] = [
    ("|", 1), ("^", 2), ("&", 3), ("<<", 4), (">>", 4), ("+", 5), ("-", 5), ("*", 6), ("/", 6), ("//", 6), ("%", 6),
    ("@", 6),
];

struct Parser {
    t: Tokens,
    i: usize,
    open: Vec<char>,
    depth: usize,
    /// Пробный разбор: подсказки об ошибках внутри него не нужны.
    trial: bool,
}

impl Node {
    /// `_PyPegen_get_expr_name`.
    fn kind(&self) -> &'static str {
        match self {
            Node::Num(_) => "literal",
            Node::Name(_) => "name",
            Node::Call { .. } => "function call",
            Node::Unary(..) | Node::Binary(..) => "expression",
            Node::Const(k) | Node::Other(k) => k,
        }
    }
}

impl Parser {
    fn peek(&self) -> R<Option<&Tok>> {
        match (self.t.get(self.i), self.open.last()) {
            (None, Some(c)) => bad(format!("'{c}' was never closed")),
            (t, _) => Ok(t.map(|t| &t.0)),
        }
    }
    fn is(&self, op: &str) -> R<bool> {
        Ok(match self.peek()? {
            Some(Tok::Op(o)) => *o == op,
            Some(Tok::Name(n)) => n == op && KEYWORDS.contains(&op),
            _ => false,
        })
    }
    fn eat(&mut self, op: &str) -> R<bool> {
        let yes = self.is(op)?;
        self.i += yes as usize;
        Ok(yes)
    }
    fn need(&mut self, op: &str) -> R<()> {
        if self.eat(op)? {
            return Ok(());
        }
        invalid()
    }
    fn soft_keyword(&self) -> R<bool> {
        Ok(matches!(self.peek()?, Some(Tok::Name(n)) if matches!(n.as_str(), "_" | "case" | "match" | "type")))
    }

    fn expression(&mut self) -> R<Node> {
        let from = self.i;
        let soft = self.soft_keyword()?;
        let a = self.disjunction()?;
        if self.eat("if")? {
            self.disjunction()?;
            if !self.eat("else")? {
                return if self.is(":")? { invalid() } else { bad("expected 'else' after 'if' expression") };
            }
            self.expression()?;
            return Ok(Node::Other("conditional expression"));
        }
        let word = match &a {
            Node::Name(n) if self.i == from + 1 && matches!(n.as_str(), "print" | "exec") => Some(n.as_str()),
            _ => None,
        };
        let name_string = self.i == from + 1 && matches!(a, Node::Name(_)) && matches!(self.peek()?, Some(Tok::Str { .. }));
        if (self.is("for")? || self.is("async")?) && self.t[self.i].1 > 0 {
            return Err(Bad::Text(""));
        }
        if self.trial || (word.is_none() && (soft || name_string)) || !self.starts_expression()? {
            return Ok(a);
        }
        // за выражением сразу следует другое: в скобках, скорее всего, пропущена запятая
        let (here, depth) = (self.i, self.depth);
        self.trial = true;
        let next = self.expression();
        self.trial = false;
        match next {
            Err(Bad::Syntax(m)) if !m.ends_with("was never closed") => self.depth = depth,
            Err(e) => return Err(e),
            Ok(_) => {
                if let Some(w) = word {
                    return bad(format!("Missing parentheses in call to '{w}'. Did you mean {w}(...)?"));
                }
                if self.t[self.i - 1].1 > 0 {
                    return bad("invalid syntax. Perhaps you forgot a comma?");
                }
            }
        }
        self.i = here;
        Ok(a)
    }

    fn starts_expression(&self) -> R<bool> {
        Ok(match self.peek()? {
            Some(Tok::Op(o)) => matches!(*o, "(" | "[" | "{" | "+" | "-" | "~" | "..."),
            Some(Tok::Name(n)) => {
                let n = n.as_str();
                !KEYWORDS.contains(&n) || matches!(n, "True" | "False" | "None" | "not" | "lambda" | "await")
            }
            Some(Tok::Newline | Tok::Indent) | None => false,
            Some(_) => true,
        })
    }

    fn disjunction(&mut self) -> R<Node> {
        let mut v = self.inversion()?;
        while self.eat("or")? || self.eat("and")? {
            self.inversion()?;
            v = Node::Other("expression");
        }
        Ok(v)
    }

    fn inversion(&mut self) -> R<Node> {
        if self.eat("not")? {
            let v = self.deeper(Self::inversion)?;
            return Ok(Node::Unary("not", v.into()));
        }
        let mut v = self.binary(0)?;
        loop {
            let from = self.i;
            if self.eat("not")? {
                if !self.eat("in")? {
                    self.i = from;
                    return Ok(v);
                }
            } else if self.eat("is")? {
                self.eat("not")?;
            } else {
                let compare = matches!(self.peek()?, Some(Tok::Op("<" | ">" | "<=" | ">=" | "==" | "!=")));
                if !compare && !self.is("in")? {
                    return Ok(v);
                }
                self.i += 1;
            }
            self.binary(0)?;
            v = Node::Other("comparison");
        }
    }

    fn binary(&mut self, above: u8) -> R<Node> {
        let mut left = self.unary()?;
        loop {
            let next = match self.peek()? {
                Some(Tok::Op(o)) => BINARY.iter().find(|b| b.0 == *o && b.1 > above),
                _ => None,
            };
            let Some(&(op, level)) = next else { return Ok(left) };
            self.i += 1;
            let right = self.binary(level)?;
            left = Node::Binary(op, left.into(), right.into());
        }
    }

    fn deeper<T>(&mut self, f: impl Fn(&mut Self) -> R<T>) -> R<T> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Bad::Text(TOO_DEEP));
        }
        let v = f(self);
        self.depth -= 1;
        v
    }

    fn unary(&mut self) -> R<Node> {
        for op in ["-", "+", "~"] {
            if self.eat(op)? {
                let v = self.deeper(Self::unary)?;
                return Ok(Node::Unary(op, v.into()));
            }
        }
        let base = self.primary()?;
        if !self.eat("**")? {
            return Ok(base);
        }
        let exp = self.deeper(Self::unary)?;
        Ok(Node::Binary("**", base.into(), exp.into()))
    }

    fn primary(&mut self) -> R<Node> {
        let mut v = self.atom()?;
        loop {
            if self.eat("(")? {
                let (args, keywords) = self.deeper(Self::arguments)?;
                v = Node::Call { func: v.into(), args, keywords };
            } else if self.eat("[")? {
                self.deeper(Self::slices)?;
                v = Node::Other("subscript");
            } else if self.eat(".")? {
                match self.peek()? {
                    Some(Tok::Name(n)) if !KEYWORDS.contains(&n.as_str()) => self.i += 1,
                    _ => return invalid(),
                }
                v = Node::Other("attribute");
            } else {
                return Ok(v);
            }
        }
    }

    fn slices(&mut self) -> R<()> {
        loop {
            for _ in 0..3 {
                if !matches!(self.peek()?, Some(Tok::Op(":" | "," | "]"))) {
                    self.eat("*")?;
                    self.named()?;
                }
                if !self.eat(":")? {
                    break;
                }
            }
            if !self.eat(",")? {
                return self.need("]");
            }
            if self.eat("]")? {
                return Ok(());
            }
        }
    }

    fn arguments(&mut self) -> R<(Vec<Node>, bool)> {
        let (mut args, mut keyword, mut double) = (vec![], false, false);
        loop {
            if self.eat(")")? {
                return Ok((args, keyword));
            }
            let from = self.i;
            if self.eat("**")? {
                self.expression()?;
                (keyword, double) = (true, true);
            } else if self.eat("*")? {
                if double {
                    return bad("iterable argument unpacking follows keyword argument unpacking");
                }
                self.expression()?;
                args.push(Node::Other("starred"));
            } else {
                let v = self.expression()?;
                let first = match &self.t[from].0 {
                    Tok::Name(n) if self.i == from + 1 => Some(n.clone()),
                    _ => None,
                };
                if self.eat(":=")? {
                    if !matches!(v, Node::Name(_)) || first.is_none() {
                        return invalid();
                    }
                    self.expression()?;
                    args.push(Node::Other("named expression"));
                } else if self.eat("=")? {
                    match first.as_deref() {
                        Some(w @ ("True" | "False" | "None")) => return bad(format!("cannot assign to {w}")),
                        Some(_) => {}
                        None => return bad("expression cannot contain assignment, perhaps you meant \"==\"?"),
                    }
                    if matches!(self.peek()?, Some(Tok::Op(")" | ","))) {
                        return bad("expected argument value expression");
                    }
                    self.expression()?;
                    keyword = true;
                } else if keyword {
                    let after = if double { "keyword argument unpacking" } else { "keyword argument" };
                    return bad(format!("positional argument follows {after}"));
                } else {
                    args.push(v);
                }
            }
            if !self.eat(",")? {
                self.need(")")?;
                return Ok((args, keyword));
            }
        }
    }

    /// `named_expression`: в скобках допустимо «имя := значение».
    fn named(&mut self) -> R<Node> {
        let v = self.expression()?;
        if self.is("=")? {
            return self.assignment(&v);
        }
        if !self.eat(":=")? {
            return Ok(v);
        }
        if self.starts_expression()? {
            self.expression()?;
            if !matches!(v, Node::Name(_)) {
                return bad(format!("cannot use assignment expressions with {}", v.kind()));
            }
            return Ok(Node::Other("named expression"));
        }
        invalid()
    }

    /// Содержимое скобок до закрывающей: сами значения и была ли запятая.
    fn items(&mut self, close: &str) -> R<(Vec<Node>, bool)> {
        let (mut out, mut comma) = (vec![], false);
        while !self.eat(close)? {
            if self.eat("*")? {
                self.binary(0)?;
                out.push(Node::Other("starred"));
            } else {
                let double = self.eat("**")?;
                out.push(self.named()?);
                if double {
                    *out.last_mut().expect("только что добавлен") = Node::Other("double starred");
                }
            }
            if self.eat(close)? {
                break;
            }
            self.need(",")?;
            comma = true;
        }
        Ok((out, comma))
    }

    /// «=» внутри скобок: Python подсказывает, что имелось в виду.
    fn assignment<T>(&mut self, left: &Node) -> R<T> {
        self.i += 1;
        self.binary(0)?;
        if self.is("=")? || self.is(":=")? {
            return invalid();
        }
        match left {
            Node::Name(_) => bad("invalid syntax. Maybe you meant '==' or ':=' instead of '='?"),
            v @ (Node::Num(_)
            | Node::Const(_)
            | Node::Call { .. }
            | Node::Unary(..)
            | Node::Binary(..)
            | Node::Other("attribute" | "subscript" | "set display" | "f-string expression"))
                if !matches!(v, Node::Unary("not", _)) && !matches!(v.kind(), "True" | "False" | "None") =>
            {
                bad(format!("cannot assign to {} here. Maybe you meant '==' instead of '='?", v.kind()))
            }
            _ => invalid(),
        }
    }

    /// Словарь или множество — решает первый элемент. Без повторного разбора: иначе «{{{{…» растёт как 2ⁿ.
    fn dict_or_set(&mut self) -> R<Node> {
        let mut dict = None;
        while !self.eat("}")? {
            let pair = if self.eat("**")? {
                self.binary(0)?;
                true
            } else if self.eat("*")? {
                self.binary(0)?;
                false
            } else {
                self.named()?;
                let pair = self.eat(":")?;
                if dict == Some(true) && !pair {
                    return bad("':' expected after dictionary key");
                }
                if pair {
                    if matches!(self.peek()?, Some(Tok::Op("}" | ","))) {
                        return bad("expression expected after dictionary key and ':'");
                    }
                    self.expression()?;
                }
                pair
            };
            if *dict.get_or_insert(pair) != pair {
                return invalid();
            }
            if !self.eat(",")? {
                self.need("}")?;
                break;
            }
        }
        Ok(Node::Other(if dict == Some(false) { "set display" } else { "dict literal" }))
    }

    fn atom(&mut self) -> R<Node> {
        self.peek()?;
        let Some((tok, _)) = self.t.get(self.i) else { return invalid() };
        self.i += 1;
        Ok(match tok {
            Tok::Num(n) => Node::Num(n.clone()),
            Tok::Imaginary => Node::Const("literal"),
            Tok::Name(n) => match n.as_str() {
                "True" => Node::Const("True"),
                "False" => Node::Const("False"),
                "None" => Node::Const("None"),
                // эти конструкции калькулятор не считает в любом виде: дальше их разбирать незачем
                "lambda" | "await" | "yield" => return Err(Bad::Text("")),
                n if KEYWORDS.contains(&n) => return invalid(),
                n => Node::Name(n.to_string()),
            },
            Tok::Str { .. } => {
                self.i -= 1;
                return self.strings();
            }
            Tok::Op("...") => Node::Const("ellipsis"),
            Tok::Op("(") => {
                let (mut v, comma) = self.deeper(|p| p.items(")"))?;
                match v.pop() {
                    Some(Node::Other(k @ ("starred" | "double starred"))) if !comma => {
                        return bad(format!("cannot use {k} expression here"));
                    }
                    Some(one) if !comma => one,
                    _ => Node::Other("tuple"),
                }
            }
            Tok::Op("[") => {
                self.deeper(|p| p.items("]"))?;
                Node::Other("list")
            }
            Tok::Op("{") => self.deeper(Self::dict_or_set)?,
            _ => return invalid(),
        })
    }

    /// Строки подряд склеиваются в одну.
    fn strings(&mut self) -> R<Node> {
        let (mut plain, mut binary, mut any_format) = (false, false, false);
        while let Some(&Tok::Str { bytes, format, ascii }) = self.peek()? {
            if bytes && !ascii {
                return bad("bytes can only contain ASCII literal characters");
            }
            any_format |= format;
            (binary, plain) = (binary || bytes, plain || !bytes);
            self.i += 1;
        }
        if plain && binary {
            return bad("cannot mix bytes and nonbytes literals");
        }
        Ok(if any_format { Node::Other("f-string expression") } else { Node::Const("literal") })
    }
}

/// `Err(Text(""))` — синтаксис Python, которого в калькуляторе нет.
pub fn parse(s: &str) -> R<Node> {
    let (t, open) = tokenize(s)?;
    let mut p = Parser { t, i: 0, open, depth: 0, trial: false };
    let mut v = p.expression()?;
    while p.eat(",")? {
        v = Node::Other("tuple");
        if p.starts_expression()? {
            p.expression()?;
        } else {
            break;
        }
    }
    while matches!(p.peek()?, Some(Tok::Newline)) {
        p.i += 1;
    }
    match p.peek()? {
        None => Ok(v),
        Some(Tok::Indent) => bad("unexpected indent"),
        _ => invalid(),
    }
}
