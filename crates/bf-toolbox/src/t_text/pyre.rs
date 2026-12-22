//! Регулярные выражения по правилам Python `re` 3.12: разбор шаблона с теми же текстами ошибок, что у
//! `re/_parser.py`, и поиск с возвратом с тем же порядком перебора, что у `_sre`.
//!
//! Крейты `regex` и `fancy-regex` здесь не подходят: у них другие `\w`, `\b`, `$`, правила пустых совпадений и тексты
//! ошибок. Перебор идёт на своём стеке в куче; у долгого поиска есть срок и предел памяти.

use std::time::{Duration, Instant};

use super::uni;

pub const IGNORECASE: u32 = 2;
pub const MULTILINE: u32 = 8;
pub const DOTALL: u32 = 16;
const TEMPLATE: u32 = 1;
const LOCALE: u32 = 4;
const UNICODE: u32 = 32;
const VERBOSE: u32 = 64;
const ASCII: u32 = 256;
const TYPE_FLAGS: u32 = ASCII | LOCALE | UNICODE;

const INF: u32 = u32::MAX;
const NONE: usize = usize::MAX;
const MAX_WIDTH: u128 = 1 << 64;
/// Python упирается в предел рекурсии (RecursionError) примерно на 490 вложенных скобках.
const MAX_NEST: usize = 400;
const TOO_DEEP: &str = "Слишком глубокая вложенность данных";
const MAX_STACK: usize = 16 << 20;

pub enum Bad {
    /// Текст `re.error`.
    Re(String),
    /// Python здесь падает с другим исключением: готовый ответ по-русски.
    Other(String),
}
type R<T> = Result<T, Bad>;

// ---- разбор шаблона (re/_parser.py) ------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum At {
    Start,
    End,
    StringStart,
    StringEnd,
    Bound,
    NotBound,
}

/// `\d`, `\s`, `\w`; заглавная буква — отрицание.
#[derive(Clone, Copy, PartialEq)]
struct Cat(char);

#[derive(Clone, PartialEq)]
enum Item {
    Range(u32, u32),
    Cat(Cat),
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Greedy,
    Lazy,
    Possessive,
}

enum Node {
    Lit(u32),
    NotLit(u32),
    Any,
    Set(bool, Vec<Item>),
    At(At),
    Branch(Vec<Vec<Node>>),
    Repeat(Kind, u32, u32, Vec<Node>),
    Group { id: Option<usize>, add: u32, del: u32, body: Vec<Node> },
    Atomic(Vec<Node>),
    Look { behind: bool, neg: bool, body: Vec<Node> },
    Ref(usize),
    Cond(usize, Vec<Node>, Option<Vec<Node>>),
}

struct Src {
    s: Vec<char>,
    i: usize,
    next: Option<String>,
}

fn at(msg: &str, s: &[char], pos: usize) -> Bad {
    let mut m = format!("{msg} at position {pos}");
    if s.contains(&'\n') {
        let line = s[..pos].iter().filter(|c| **c == '\n').count() + 1;
        let col = s[..pos].iter().rposition(|c| *c == '\n').map_or(pos + 1, |p| pos - p);
        m += &format!(" (line {line}, column {col})");
    }
    Bad::Re(m)
}

fn len(s: &str) -> usize {
    s.chars().count()
}

impl Src {
    fn new(s: &str) -> R<Src> {
        let mut t = Src { s: s.chars().collect(), i: 0, next: None };
        t.step()?;
        Ok(t)
    }
    fn step(&mut self) -> R<()> {
        self.next = None;
        if let Some(&c) = self.s.get(self.i) {
            let mut t = String::from(c);
            if c == '\\' {
                self.i += 1;
                match self.s.get(self.i) {
                    Some(&d) => t.push(d),
                    None => return Err(at("bad escape (end of pattern)", &self.s, self.s.len() - 1)),
                }
            }
            self.i += 1;
            self.next = Some(t);
        }
        Ok(())
    }
    fn is(&self, t: &str) -> bool {
        self.next.as_deref() == Some(t)
    }
    fn eat(&mut self, t: &str) -> R<bool> {
        let yes = self.is(t);
        if yes {
            self.step()?;
        }
        Ok(yes)
    }
    fn get(&mut self) -> R<Option<String>> {
        let t = self.next.take();
        self.step()?;
        Ok(t)
    }
    /// Следующий знак, если он один и подходит.
    fn peek(&self, ok: impl Fn(char) -> bool) -> bool {
        let mut c = self.next.iter().flat_map(|t| t.chars());
        c.next().is_some_and(ok) && c.next().is_none()
    }
    fn take_while(&mut self, n: usize, ok: impl Fn(char) -> bool) -> R<String> {
        let mut out = String::new();
        while len(&out) < n && self.peek(&ok) {
            out += &self.get()?.unwrap_or_default();
        }
        Ok(out)
    }
    fn until(&mut self, end: &str, name: &str) -> R<String> {
        let mut out = String::new();
        loop {
            match self.get()? {
                None if out.is_empty() => return Err(self.err(&format!("missing {name}"), 0)),
                None => return Err(self.err(&format!("missing {end}, unterminated name"), len(&out))),
                Some(c) if c == end && out.is_empty() => return Err(self.err(&format!("missing {name}"), 1)),
                Some(c) if c == end => return Ok(out),
                Some(c) => out += &c,
            }
        }
    }
    fn tell(&self) -> usize {
        self.i - self.next.as_deref().map_or(0, len)
    }
    fn err(&self, msg: &str, back: usize) -> Bad {
        at(msg, &self.s, self.tell().saturating_sub(back))
    }
    fn check_name(&self, name: &str) -> R<()> {
        if is_identifier(name) {
            return Ok(());
        }
        Err(self.err(&format!("bad character in group name {}", uni::repr(name)), len(name) + 1))
    }
}

/// `str.isidentifier()`.
pub fn is_identifier(s: &str) -> bool {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r"\A[\p{XID_Start}_]\p{XID_Continue}*\z").expect("шаблон имени")).is_match(s)
}

fn unknown_group(name: &str) -> String {
    format!("unknown group name {}", uni::repr(name))
}

fn is_number(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit())
}

fn is_octal(c: char) -> bool {
    c.is_digit(8)
}

fn simple_escape(c: char) -> Option<u32> {
    Some(match c {
        'a' => 7,
        'b' => 8,
        'f' => 12,
        'n' => 10,
        'r' => 13,
        't' => 9,
        'v' => 11,
        '\\' => 92,
        _ => return None,
    })
}

fn flag(t: &str) -> Option<u32> {
    Some(match t {
        "i" => IGNORECASE,
        "L" => LOCALE,
        "m" => MULTILINE,
        "s" => DOTALL,
        "x" => VERBOSE,
        "a" => ASCII,
        "t" => TEMPLATE,
        "u" => UNICODE,
        _ => return None,
    })
}

type Width = (u128, u128);

struct Parser {
    src: Src,
    flags: u32,
    names: Vec<(String, usize)>,
    /// Ширина каждой закрытой группы; у открытой — None.
    widths: Vec<Option<Width>>,
    behind: Option<usize>,
    cond_pos: Vec<(usize, usize)>,
}

fn width(p: &[Node], groups: &[Option<Width>]) -> Width {
    let (mut lo, mut hi) = (0u128, 0u128);
    let either = |parts: &mut dyn Iterator<Item = Width>| {
        parts.fold((MAX_WIDTH, 0), |(l, h), (a, b)| (l.min(a), h.max(b)))
    };
    for n in p {
        let (l, h) = match n {
            Node::Branch(items) => either(&mut items.iter().map(|b| width(b, groups))),
            Node::Atomic(b) | Node::Group { body: b, .. } => width(b, groups),
            Node::Repeat(_, min, max, b) => {
                let (l, h) = width(b, groups);
                (l * *min as u128, if *max == INF && h > 0 { MAX_WIDTH } else { h * *max as u128 })
            }
            Node::Lit(_) | Node::NotLit(_) | Node::Any | Node::Set(..) => (1, 1),
            Node::Ref(g) => groups[*g].unwrap_or((0, 0)),
            Node::Cond(_, yes, no) => {
                let no = no.as_ref().map_or((0, 0), |b| width(b, groups));
                either(&mut [width(yes, groups), no].into_iter())
            }
            Node::At(_) | Node::Look { .. } => (0, 0),
        };
        (lo, hi) = (lo + l, hi + h);
    }
    (lo.min(MAX_WIDTH), hi.min(MAX_WIDTH))
}

impl Parser {
    fn closed(&self, g: usize) -> bool {
        self.widths.get(g).is_some_and(Option::is_some)
    }
    fn check_behind(&self, g: usize) -> R<()> {
        match self.behind {
            Some(_) if !self.closed(g) => Err(self.src.err("cannot refer to an open group", 0)),
            Some(b) if g >= b => {
                Err(self.src.err("cannot refer to group defined in the same lookbehind subpattern", 0))
            }
            _ => Ok(()),
        }
    }

    /// `_escape` и `_class_escape` (в наборе `[...]`).
    fn escape(&mut self, esc: &str, class: bool) -> R<Node> {
        let c = esc.chars().nth(1).unwrap_or('\\');
        let cat = || Node::Set(false, vec![Item::Cat(Cat(c))]);
        match c {
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => return Ok(cat()),
            'A' if !class => return Ok(Node::At(At::StringStart)),
            'Z' if !class => return Ok(Node::At(At::StringEnd)),
            'b' if !class => return Ok(Node::At(At::Bound)),
            'B' if !class => return Ok(Node::At(At::NotBound)),
            _ => {}
        }
        if let Some(n) = simple_escape(c) {
            return Ok(Node::Lit(n));
        }
        let mut esc = esc.to_string();
        let src = &mut self.src;
        match c {
            'x' | 'u' | 'U' => {
                let n = match c {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                esc += &src.take_while(n, |c| c.is_ascii_hexdigit())?;
                if len(&esc) != n + 2 {
                    return Err(src.err(&format!("incomplete escape {esc}"), len(&esc)));
                }
                if let Some(v) = u32::from_str_radix(&esc[2..], 16).ok().filter(|v| *v <= 0x10ffff) {
                    return Ok(Node::Lit(v));
                }
            }
            'N' => {
                if !src.eat("{")? {
                    return Err(src.err("missing {", 0));
                }
                let name = src.until("}", "character name")?;
                return Err(Bad::Other(format!(
                    "Имя символа \\N{{{name}}} в шаблоне не поддерживается: вставьте сам символ или его код \\uXXXX"
                )));
            }
            '0' if !class => {
                esc += &src.take_while(2, is_octal)?;
                return Ok(Node::Lit(u32::from_str_radix(&esc[1..], 8).unwrap_or(0)));
            }
            '0'..='9' => {
                let mut octal = class && is_octal(c);
                if octal {
                    esc += &src.take_while(2, is_octal)?;
                } else if !class && src.peek(|c| c.is_ascii_digit()) {
                    esc += &src.get()?.unwrap_or_default();
                    if esc[1..].chars().all(is_octal) && src.peek(is_octal) {
                        esc += &src.get()?.unwrap_or_default();
                        octal = true;
                    }
                }
                if octal {
                    let v = u32::from_str_radix(&esc[1..], 8).unwrap_or(0);
                    if v > 0o377 {
                        let m = format!("octal escape value {esc} outside of range 0-0o377");
                        return Err(src.err(&m, len(&esc)));
                    }
                    return Ok(Node::Lit(v));
                }
                if !class {
                    let g: usize = esc[1..].parse().unwrap_or(0);
                    if g >= self.widths.len() {
                        return Err(src.err(&format!("invalid group reference {g}"), len(&esc) - 1));
                    }
                    if !self.closed(g) {
                        return Err(self.src.err("cannot refer to an open group", len(&esc)));
                    }
                    self.check_behind(g)?;
                    return Ok(Node::Ref(g));
                }
            }
            _ if !c.is_ascii_alphabetic() => return Ok(Node::Lit(c as u32)),
            _ => {}
        }
        Err(self.src.err(&format!("bad escape {esc}"), len(&esc)))
    }

    fn alternatives(&mut self, mut verbose: bool, nested: usize) -> R<Vec<Node>> {
        if nested > MAX_NEST {
            return Err(Bad::Other(TOO_DEEP.into()));
        }
        let mut items = vec![];
        loop {
            items.push(self.sequence(verbose, nested + 1, nested == 0 && items.is_empty())?);
            if !self.src.eat("|")? {
                break;
            }
            if nested == 0 {
                verbose = self.flags & VERBOSE != 0;
            }
        }
        if items.len() == 1 {
            return Ok(items.remove(0));
        }
        // «а|б|[вг]» — это набор символов
        let set: Option<Vec<Vec<Item>>> = items
            .iter()
            .map(|b| match b.as_slice() {
                [Node::Lit(c)] => Some(vec![Item::Range(*c, *c)]),
                [Node::Set(false, s)] => Some(s.clone()),
                _ => None,
            })
            .collect();
        Ok(vec![match set {
            Some(s) => Node::Set(false, s.concat()),
            None => Node::Branch(items),
        }])
    }

    fn sequence(&mut self, mut verbose: bool, nested: usize, first: bool) -> R<Vec<Node>> {
        let mut out: Vec<Node> = vec![];
        while let Some(this) = self.src.next.clone() {
            if this == "|" || this == ")" {
                break;
            }
            self.src.step()?;
            if verbose && matches!(this.as_str(), " " | "\t" | "\n" | "\r" | "\x0b" | "\x0c") {
                continue;
            }
            if verbose && this == "#" {
                while self.src.get()?.is_some_and(|c| c != "\n") {}
                continue;
            }
            match this.as_str() {
                "[" => {
                    let set = self.set()?;
                    out.push(set);
                }
                "*" | "+" | "?" | "{" => self.repeat(&this, &mut out)?,
                "." => out.push(Node::Any),
                "^" => out.push(Node::At(At::Start)),
                "$" => out.push(Node::At(At::End)),
                "(" => match self.group(verbose, nested, first && out.is_empty())? {
                    Some(n) => out.push(n),
                    None => verbose = self.pick_verbose(verbose),
                },
                _ if this.starts_with('\\') => out.push(self.escape(&this, false)?),
                _ => out.push(Node::Lit(this.chars().next().map_or(0, |c| c as u32))),
            }
        }
        // незахватывающая группа без флагов — просто её содержимое
        if out.iter().any(|n| matches!(n, Node::Group { id: None, add: 0, del: 0, .. })) {
            out = out
                .into_iter()
                .flat_map(|n| match n {
                    Node::Group { id: None, add: 0, del: 0, body } => body,
                    n => vec![n],
                })
                .collect();
        }
        Ok(out)
    }

    /// После «(?x)» в начале шаблона пробелы и комментарии пропускаются; «(?#…)» режим не меняет.
    fn pick_verbose(&self, now: bool) -> bool {
        now || self.flags & VERBOSE != 0
    }

    fn set(&mut self) -> R<Node> {
        let here = self.src.tell() - 1;
        let unterminated = |s: &Src| s.err("unterminated character set", s.tell() - here);
        let mut set: Vec<Item> = vec![];
        let neg = self.src.eat("^")?;
        let item = |n: Node| match n {
            Node::Lit(c) => Item::Range(c, c),
            Node::Set(_, mut s) => s.remove(0),
            _ => unreachable!("в наборе бывают только символы и классы"),
        };
        loop {
            let Some(this) = self.src.get()? else { return Err(unterminated(&self.src)) };
            if this == "]" && !set.is_empty() {
                break;
            }
            let a = self.set_char(&this)?;
            if !self.src.eat("-")? {
                set.push(item(a));
                continue;
            }
            let Some(that) = self.src.get()? else { return Err(unterminated(&self.src)) };
            if that == "]" {
                set.push(item(a));
                set.push(Item::Range('-' as u32, '-' as u32));
                break;
            }
            match (a, self.set_char(&that)?) {
                (Node::Lit(lo), Node::Lit(hi)) if lo <= hi => set.push(Item::Range(lo, hi)),
                _ => {
                    let m = format!("bad character range {this}-{that}");
                    return Err(self.src.err(&m, len(&this) + 1 + len(&that)));
                }
            }
        }
        set.dedup();
        Ok(match set[..] {
            [Item::Range(a, b)] if a == b => {
                if neg {
                    Node::NotLit(a)
                } else {
                    Node::Lit(a)
                }
            }
            _ => Node::Set(neg, set),
        })
    }

    fn set_char(&mut self, t: &str) -> R<Node> {
        if t.starts_with('\\') {
            return self.escape(t, true);
        }
        Ok(Node::Lit(t.chars().next().map_or(0, |c| c as u32)))
    }

    fn repeat(&mut self, this: &str, out: &mut Vec<Node>) -> R<()> {
        let here = self.src.tell();
        let (mut min, mut max) = match this {
            "?" => (0, 1),
            "+" => (1, INF),
            _ => (0, INF),
        };
        if this == "{" {
            if self.src.is("}") {
                out.push(Node::Lit('{' as u32));
                return Ok(());
            }
            let digit = |c: char| c.is_ascii_digit();
            let lo = self.src.take_while(NONE, digit)?;
            let hi = if self.src.eat(",")? { self.src.take_while(NONE, digit)? } else { lo.clone() };
            if !self.src.eat("}")? {
                out.push(Node::Lit('{' as u32));
                self.src.i = here;
                return self.src.step();
            }
            let number = |s: &str| match s.parse::<u32>() {
                Ok(n) if n < INF => Ok(n),
                _ => Err(Bad::Other("Слишком большое число повторений в шаблоне".into())),
            };
            if !lo.is_empty() {
                min = number(&lo)?;
            }
            if !hi.is_empty() {
                max = number(&hi)?;
                if max < min {
                    return Err(self.src.err("min repeat greater than max repeat", self.src.tell() - here));
                }
            }
        }
        let back = self.src.tell() - here + 1;
        let item = match out.pop() {
            None | Some(Node::At(_)) => return Err(self.src.err("nothing to repeat", back)),
            Some(Node::Repeat(..)) => return Err(self.src.err("multiple repeat", back)),
            Some(Node::Group { id: None, add: 0, del: 0, body }) => body,
            Some(n) => vec![n],
        };
        let kind = if self.src.eat("?")? {
            Kind::Lazy
        } else if self.src.eat("+")? {
            Kind::Possessive
        } else {
            Kind::Greedy
        };
        out.push(Node::Repeat(kind, min, max, item));
        Ok(())
    }

    /// Всё, что начинается со скобки; None — комментарий или общие флаги.
    fn group(&mut self, verbose: bool, nested: usize, first: bool) -> R<Option<Node>> {
        let start = self.src.tell() - 1;
        let close = |p: &mut Parser| -> R<()> {
            if p.src.eat(")")? {
                return Ok(());
            }
            Err(p.src.err("missing ), unterminated subpattern", p.src.tell() - start))
        };
        let (mut capture, mut atomic, mut name, mut add, mut del) = (true, false, None, 0, 0);
        if self.src.eat("?")? {
            let end = |s: &Src| s.err("unexpected end of pattern", 0);
            let Some(char) = self.src.get()? else { return Err(end(&self.src)) };
            match char.as_str() {
                "P" => {
                    if self.src.eat("<")? {
                        let n = self.src.until(">", "group name")?;
                        self.src.check_name(&n)?;
                        name = Some(n);
                    } else if self.src.eat("=")? {
                        let n = self.src.until(")", "group name")?;
                        self.src.check_name(&n)?;
                        let Some(g) = self.names.iter().find(|x| x.0 == n).map(|x| x.1) else {
                            return Err(self.src.err(&unknown_group(&n), len(&n) + 1));
                        };
                        if !self.closed(g) {
                            return Err(self.src.err("cannot refer to an open group", len(&n) + 1));
                        }
                        self.check_behind(g)?;
                        return Ok(Some(Node::Ref(g)));
                    } else {
                        let Some(c) = self.src.get()? else { return Err(end(&self.src)) };
                        return Err(self.src.err(&format!("unknown extension ?P{c}"), len(&c) + 2));
                    }
                }
                ":" => capture = false,
                "#" => loop {
                    match self.src.get()? {
                        None => return Err(self.src.err("missing ), unterminated comment", self.src.tell() - start)),
                        Some(c) if c == ")" => return Ok(None),
                        _ => {}
                    }
                },
                "=" | "!" | "<" => {
                    let behind = char == "<";
                    let mut sign = char;
                    let outer = self.behind;
                    if behind {
                        let Some(c) = self.src.get()? else { return Err(end(&self.src)) };
                        if c != "=" && c != "!" {
                            return Err(self.src.err(&format!("unknown extension ?<{c}"), len(&c) + 2));
                        }
                        sign = c;
                        self.behind = outer.or(Some(self.widths.len()));
                    }
                    let body = self.alternatives(verbose, nested + 1)?;
                    if behind {
                        self.behind = outer;
                    }
                    close(self)?;
                    return Ok(Some(Node::Look { behind, neg: sign == "!", body }));
                }
                "(" => {
                    let n = self.src.until(")", "group name")?;
                    let back = len(&n) + 1;
                    let g = if is_number(&n) {
                        let g = n.parse::<usize>().ok().filter(|g| *g < 1 << 30);
                        match g {
                            Some(0) => return Err(self.src.err("bad group number", back)),
                            None => return Err(self.src.err(&format!("invalid group reference {n}"), back)),
                            Some(g) => {
                                if !self.cond_pos.iter().any(|x| x.0 == g) {
                                    self.cond_pos.push((g, self.src.tell() - back));
                                }
                                g
                            }
                        }
                    } else {
                        self.src.check_name(&n)?;
                        match self.names.iter().find(|x| x.0 == n) {
                            Some(x) => x.1,
                            None => return Err(self.src.err(&unknown_group(&n), back)),
                        }
                    };
                    self.check_behind(g)?;
                    if nested > MAX_NEST {
                        return Err(Bad::Other(TOO_DEEP.into()));
                    }
                    let yes = self.sequence(verbose, nested + 1, false)?;
                    let mut no = None;
                    if self.src.eat("|")? {
                        no = Some(self.sequence(verbose, nested + 1, false)?);
                        if self.src.is("|") {
                            return Err(self.src.err("conditional backref with more than two branches", 0));
                        }
                    }
                    close(self)?;
                    return Ok(Some(Node::Cond(g, yes, no)));
                }
                ">" => (capture, atomic) = (false, true),
                c if c == "-" || flag(c).is_some() => {
                    match self.inline_flags(c)? {
                        Some(f) => (add, del) = f,
                        None if first => return Ok(None),
                        None => {
                            let m = "global flags not at the start of the expression";
                            return Err(self.src.err(m, self.src.tell() - start));
                        }
                    }
                    capture = false;
                }
                c => return Err(self.src.err(&format!("unknown extension ?{c}"), len(c) + 1)),
            }
        }
        let id = capture.then_some(self.widths.len());
        if let Some(gid) = id {
            self.widths.push(None);
            if let Some(n) = name {
                if let Some(old) = self.names.iter().find(|x| x.0 == n) {
                    let r = uni::repr(&n);
                    let m = format!("redefinition of group name {r} as group {gid}; was group {}", old.1);
                    return Err(self.src.err(&m, len(&n) + 1));
                }
                self.names.push((n, gid));
            }
        }
        let body = self.alternatives((verbose || add & VERBOSE != 0) && del & VERBOSE == 0, nested + 1)?;
        close(self)?;
        if let Some(gid) = id {
            self.widths[gid] = Some(width(&body, &self.widths));
        }
        Ok(Some(if atomic { Node::Atomic(body) } else { Node::Group { id, add, del, body } }))
    }

    /// `_parse_flags`; None — флаги всего выражения.
    fn inline_flags(&mut self, first: &str) -> R<Option<(u32, u32)>> {
        let (mut add, mut del) = (0, 0);
        let mut c = first.to_string();
        let src = &mut self.src;
        let unknown = |src: &Src, c: &str, other: &str| {
            let letters = c.chars().all(uni::is_alpha);
            src.err(if letters { "unknown flag" } else { other }, len(c))
        };
        if c != "-" {
            loop {
                let f = flag(&c).unwrap_or(0);
                if f == LOCALE {
                    return Err(src.err("bad inline flags: cannot use 'L' flag with a str pattern", 0));
                }
                add |= f;
                if f & TYPE_FLAGS != 0 && add & TYPE_FLAGS != f {
                    return Err(src.err("bad inline flags: flags 'a', 'u' and 'L' are incompatible", 0));
                }
                c = src.get()?.ok_or_else(|| src.err("missing -, : or )", 0))?;
                if matches!(c.as_str(), ")" | "-" | ":") {
                    break;
                }
                if flag(&c).is_none() {
                    return Err(unknown(src, &c, "missing -, : or )"));
                }
            }
        }
        if c == ")" {
            self.flags |= add;
            return Ok(None);
        }
        if add & TEMPLATE != 0 {
            return Err(src.err("bad inline flags: cannot turn on global flag", 1));
        }
        if c == "-" {
            c = src.get()?.ok_or_else(|| src.err("missing flag", 0))?;
            if flag(&c).is_none() {
                return Err(unknown(src, &c, "missing flag"));
            }
            loop {
                let f = flag(&c).unwrap_or(0);
                if f & TYPE_FLAGS != 0 {
                    return Err(src.err("bad inline flags: cannot turn off flags 'a', 'u' and 'L'", 0));
                }
                del |= f;
                c = src.get()?.ok_or_else(|| src.err("missing :", 0))?;
                if c == ":" {
                    break;
                }
                if flag(&c).is_none() {
                    return Err(unknown(src, &c, "missing :"));
                }
            }
        }
        if del & TEMPLATE != 0 {
            return Err(src.err("bad inline flags: cannot turn off global flag", 1));
        }
        if add & del != 0 {
            return Err(src.err("bad inline flags: flag turned on and off", 1));
        }
        Ok(Some((add, del)))
    }
}

// ---- программа поиска (re/_compiler.py) ---------------------------------------------------------------------------

/// Строчные буквы, у которых одна прописная (`re/_casefix.py`): «σ» и «ς», «с» и «ᲃ».
const SAME_CASE: [&[u32]; 24] = [
    &[0x69, 0x131], &[0x73, 0x17f], &[0xb5, 0x3bc], &[0x345, 0x3b9, 0x1fbe], &[0x390, 0x1fd3], &[0x3b0, 0x1fe3],
    &[0x3b2, 0x3d0], &[0x3b5, 0x3f5], &[0x3b8, 0x3d1], &[0x3ba, 0x3f0], &[0x3c0, 0x3d6], &[0x3c1, 0x3f1],
    &[0x3c2, 0x3c3], &[0x3c6, 0x3d5], &[0x432, 0x1c80], &[0x434, 0x1c81], &[0x43e, 0x1c82], &[0x441, 0x1c83],
    &[0x442, 0x1c84, 0x1c85], &[0x44a, 0x1c86], &[0x463, 0x1c87], &[0x1c88, 0xa64b], &[0x1e61, 0x1e9b],
    &[0xfb05, 0xfb06],
];

fn same_case(lo: u32) -> &'static [u32] {
    SAME_CASE.iter().find(|s| s.contains(&lo)).copied().unwrap_or(&[])
}

/// Простое приведение к строчной (один символ в один).
fn lower(c: char, ascii: bool) -> char {
    if ascii || c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

fn lower_code(c: u32, ascii: bool) -> u32 {
    char::from_u32(c).map_or(c, |c| lower(c, ascii) as u32)
}

impl Cat {
    fn has(self, c: char, ascii: bool) -> bool {
        let yes = match (self.0.to_ascii_lowercase(), ascii) {
            ('d', false) => uni::is_decimal(c),
            ('d', true) => c.is_ascii_digit(),
            ('s', false) => uni::is_space(c),
            ('s', true) => matches!(c, ' ' | '\t'..='\r'),
            (_, false) => uni::is_word(c),
            (_, true) => c == '_' || c.is_ascii_alphanumeric(),
        };
        yes != self.0.is_ascii_uppercase()
    }
}

#[derive(Default)]
struct Set {
    neg: bool,
    /// Без учёта регистра: сравнивается строчный вид символа.
    fold: bool,
    ascii: bool,
    ranges: Vec<(u32, u32)>,
    /// Диапазоны вне BMP без учёта регистра: подходит и прописной вид.
    either: Vec<(u32, u32)>,
    cats: Vec<Cat>,
    /// Ответ для первых 256 символов.
    small: Vec<bool>,
}

fn within(r: &[(u32, u32)], c: u32) -> bool {
    let i = r.partition_point(|x| x.1 < c);
    r.get(i).is_some_and(|x| x.0 <= c)
}

impl Set {
    fn new(neg: bool, items: &[Item], flags: u32) -> Set {
        let ascii = flags & UNICODE == 0;
        let mut s = Set { neg, ascii, fold: flags & IGNORECASE != 0, ..Default::default() };
        for it in items {
            match *it {
                Item::Cat(c) => s.cats.push(c),
                Item::Range(a, b) if !s.fold => s.ranges.push((a, b)),
                Item::Range(a, b) => {
                    for c in a..=b.min(0xffff) {
                        let lo = lower_code(c, ascii);
                        s.ranges.push((lo, lo));
                        if !ascii {
                            s.ranges.extend(same_case(lo).iter().map(|&k| (k, k)));
                        }
                    }
                    if b > 0xffff && a == b {
                        let lo = lower_code(a, ascii);
                        s.ranges.push((lo, lo));
                    } else if b > 0xffff && ascii {
                        s.ranges.push((a, b));
                    } else if b > 0xffff {
                        s.either.push((a, b));
                    }
                }
            }
        }
        s.ranges.sort_unstable();
        let mut merged: Vec<(u32, u32)> = vec![];
        for &(a, b) in &s.ranges {
            match merged.last_mut() {
                Some(m) if a <= m.1.saturating_add(1) => m.1 = m.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        s.ranges = merged;
        s.small = (0..=255u8).map(|c| s.test(c as char)).collect();
        s
    }
    fn test(&self, c: char) -> bool {
        let c = if self.fold { lower(c, self.ascii) } else { c };
        let n = c as u32;
        let up = || c.to_uppercase().next().map_or(n, |c| c as u32);
        let yes = within(&self.ranges, n)
            || self.cats.iter().any(|k| k.has(c, self.ascii))
            || self.either.iter().any(|r| (r.0..=r.1).contains(&n) || (r.0..=r.1).contains(&up()));
        yes != self.neg
    }
    fn has(&self, c: char) -> bool {
        self.small.get(c as usize).copied().unwrap_or_else(|| self.test(c))
    }
}

enum One {
    Any,
    All,
    Is(u32),
    Not(u32),
    Set(Set),
}

impl One {
    fn has(&self, c: char) -> bool {
        match self {
            One::Any => c != '\n',
            One::All => true,
            One::Is(x) => c as u32 == *x,
            One::Not(x) => c as u32 != *x,
            One::Set(s) => s.has(c),
        }
    }
}

enum Op {
    One(One),
    /// Повтор одного символа; `tail` — обязательный символ сразу за повтором.
    Many { one: One, kind: Kind, min: usize, max: usize, tail: Option<u32> },
    At(At, bool, bool),
    Save(usize),
    Split(usize),
    Jump(usize),
    LoopStart(usize, usize),
    Loop { id: usize, kind: Kind, min: u32, max: u32, body: usize },
    /// Начало части, внутрь которой после успеха не возвращаются.
    Mark(usize),
    Cut(usize),
    Look { id: usize, back: usize },
    LookEnd(usize),
    NotLook { id: usize, back: usize, after: usize },
    NotLookEnd(usize),
    Ref(usize, u32),
    Cond(usize, usize),
    Match,
}

struct Compiler<'a> {
    code: Vec<Op>,
    widths: &'a [Option<Width>],
    loops: usize,
    marks: usize,
}

impl Compiler<'_> {
    fn one(n: &Node, flags: u32) -> Option<One> {
        let set = |neg, items: &[Item]| Some(One::Set(Set::new(neg, items, flags)));
        match n {
            Node::Any if flags & DOTALL != 0 => Some(One::All),
            Node::Any => Some(One::Any),
            Node::Set(neg, items) => set(*neg, items),
            Node::Lit(c) | Node::NotLit(c) => {
                let (c, neg) = (*c, matches!(n, Node::NotLit(_)));
                let cased = char::from_u32(c).is_some_and(|c| c.is_lowercase() || c.is_uppercase() || !c.is_ascii());
                if flags & IGNORECASE != 0 && cased {
                    return set(neg, &[Item::Range(c, c)]);
                }
                Some(if neg { One::Not(c) } else { One::Is(c) })
            }
            Node::Group { id: None, add, del, body } if body.len() == 1 => Self::one(&body[0], combine(flags, *add, *del)),
            _ => None,
        }
    }
    fn mark(&mut self) -> usize {
        self.marks += 1;
        self.marks - 1
    }
    fn emit(&mut self, op: Op) -> usize {
        self.code.push(op);
        self.code.len() - 1
    }
    fn seq(&mut self, p: &[Node], flags: u32) -> R<()> {
        for n in p {
            self.node(n, flags)?;
        }
        Ok(())
    }
    fn node(&mut self, n: &Node, flags: u32) -> R<()> {
        if let Some(one) = Self::one(n, flags) {
            self.emit(Op::One(one));
            return Ok(());
        }
        match n {
            Node::At(a) => {
                self.emit(Op::At(*a, flags & MULTILINE != 0, flags & UNICODE == 0));
            }
            Node::Group { id, add, del, body } => {
                if let Some(g) = id {
                    self.emit(Op::Save(g * 2));
                }
                self.seq(body, combine(flags, *add, *del))?;
                if let Some(g) = id {
                    self.emit(Op::Save(g * 2 + 1));
                }
            }
            Node::Branch(items) => {
                let mut ends = vec![];
                for (i, b) in items.iter().enumerate() {
                    let split = (i + 1 < items.len()).then(|| self.emit(Op::Split(0)));
                    self.seq(b, flags)?;
                    if let Some(s) = split {
                        ends.push(self.emit(Op::Jump(0)));
                        self.code[s] = Op::Split(self.code.len());
                    }
                }
                for e in ends {
                    self.code[e] = Op::Jump(self.code.len());
                }
            }
            Node::Repeat(kind, min, max, body) => self.repeat(*kind, *min, *max, body, flags)?,
            Node::Atomic(body) => {
                let id = self.mark();
                self.emit(Op::Mark(id));
                self.seq(body, flags)?;
                self.emit(Op::Cut(id));
            }
            Node::Look { behind, neg, body } => {
                let mut back = 0;
                if *behind {
                    let (lo, hi) = width(body, self.widths);
                    if lo > u32::MAX as u128 {
                        return Err(Bad::Re("looks too much behind".into()));
                    }
                    if lo != hi {
                        return Err(Bad::Re("look-behind requires fixed-width pattern".into()));
                    }
                    back = lo as usize;
                }
                let id = self.mark();
                let start = self.emit(Op::Look { id, back });
                self.seq(body, flags)?;
                if *neg {
                    self.emit(Op::NotLookEnd(id));
                    self.code[start] = Op::NotLook { id, back, after: self.code.len() };
                } else {
                    self.emit(Op::LookEnd(id));
                }
            }
            Node::Ref(g) => {
                self.emit(Op::Ref(*g, flags));
            }
            Node::Cond(g, yes, no) => {
                let cond = self.emit(Op::Cond(*g, 0));
                self.seq(yes, flags)?;
                if let Some(no) = no {
                    let jump = self.emit(Op::Jump(0));
                    self.code[cond] = Op::Cond(*g, self.code.len());
                    self.seq(no, flags)?;
                    self.code[jump] = Op::Jump(self.code.len());
                } else {
                    self.code[cond] = Op::Cond(*g, self.code.len());
                }
            }
            _ => unreachable!("одиночные символы разобраны выше"),
        }
        Ok(())
    }
    fn repeat(&mut self, kind: Kind, min: u32, max: u32, body: &[Node], flags: u32) -> R<()> {
        if flags & TEMPLATE != 0 {
            let name = match kind {
                Kind::Greedy => "MAX_REPEAT",
                Kind::Lazy => "MIN_REPEAT",
                Kind::Possessive => "POSSESSIVE_REPEAT",
            };
            return Err(Bad::Re(format!("internal: unsupported template operator {name}")));
        }
        if let [n] = body {
            if let Some(one) = Self::one(n, flags) {
                let max = if max == INF { NONE } else { max as usize };
                self.emit(Op::Many { one, kind, min: min as usize, max, tail: None });
                return Ok(());
            }
        }
        // сверхжадный повтор — часть без возврата, каждый проход которой тоже без возврата
        let whole = (kind == Kind::Possessive).then(|| (self.mark(), self.mark()));
        if let Some((outer, _)) = whole {
            self.emit(Op::Mark(outer));
        }
        let id = self.loops;
        self.loops += 1;
        let start = self.emit(Op::LoopStart(id, 0));
        if let Some((_, inner)) = whole {
            self.emit(Op::Mark(inner));
        }
        self.seq(body, flags)?;
        if let Some((_, inner)) = whole {
            self.emit(Op::Cut(inner));
        }
        let end = self.emit(Op::Loop { id, kind, min, max, body: start + 1 });
        self.code[start] = Op::LoopStart(id, end);
        if let Some((outer, _)) = whole {
            self.emit(Op::Cut(outer));
        }
        Ok(())
    }
}

fn combine(flags: u32, add: u32, del: u32) -> u32 {
    let keep = if add & TYPE_FLAGS != 0 { flags & !TYPE_FLAGS } else { flags };
    (keep | add) & !del
}

pub struct Rx {
    code: Vec<Op>,
    pub groups: usize,
    names: Vec<(String, usize)>,
    loops: usize,
    marks: usize,
}

impl Rx {
    /// `re.compile(pattern, flags)`.
    pub fn new(pattern: &str, flags: u32) -> R<Rx> {
        let src = Src::new(pattern)?;
        let mut p = Parser { src, flags, names: vec![], widths: vec![None], behind: None, cond_pos: vec![] };
        let tree = p.alternatives(flags & VERBOSE != 0, 0)?;
        if p.src.next.is_some() {
            return Err(p.src.err("unbalanced parenthesis", 0));
        }
        if let Some((g, pos)) = p.cond_pos.iter().find(|x| x.0 >= p.widths.len()) {
            return Err(at(&format!("invalid group reference {g}"), &p.src.s, *pos));
        }
        let flags = if p.flags & ASCII == 0 { p.flags | UNICODE } else { p.flags };
        let mut c = Compiler { code: vec![], widths: &p.widths, loops: 0, marks: 0 };
        c.seq(&tree, flags)?;
        c.emit(Op::Match);
        let (mut code, loops, marks) = (c.code, c.loops, c.marks);
        for i in 0..code.len() {
            let after = code[i + 1..].iter().find(|o| !matches!(o, Op::Save(_)));
            let lit = match after {
                Some(Op::One(One::Is(c))) => Some(*c),
                _ => None,
            };
            if let Op::Many { tail, .. } = &mut code[i] {
                *tail = lit;
            }
        }
        Ok(Rx { code, groups: p.widths.len() - 1, names: p.names, loops, marks })
    }

    /// Шаблон из исходника: он заведомо верен.
    pub fn fixed(pattern: &str) -> Rx {
        Rx::new(pattern, 0).unwrap_or_else(|_| panic!("неверный шаблон {pattern}"))
    }

    pub fn find_iter<'a>(&'a self, text: &'a [char]) -> Finder<'a> {
        Finder {
            rx: self,
            text,
            start: 0,
            empty: false,
            until: None,
            steps: 0,
            slots: vec![],
            loops: vec![(-1, NONE); self.loops],
            marks: vec![(0, 0); self.marks],
            stack: vec![],
        }
    }

    /// Совпадение с начала текста (`re.match`).
    pub fn match_start(&self, text: &[char]) -> Option<Found> {
        self.find_iter(text).run(0, false).ok().flatten()
    }

    /// Тексты всех совпадений (`findall` для шаблона без групп).
    pub fn find_all(&self, text: &[char]) -> Vec<String> {
        let mut it = self.find_iter(text);
        std::iter::from_fn(|| it.next().ok().flatten()).map(|m| m.get(text, 0).unwrap_or_default()).collect()
    }
}

// ---- поиск (_sre) -----------------------------------------------------------------------------------------------

/// Границы групп совпадения: пары «начало, конец», группа 0 — совпадение целиком.
pub struct Found(Vec<usize>);

impl Found {
    pub fn span(&self, g: usize) -> Option<(usize, usize)> {
        let (a, b) = (self.0[g * 2], self.0[g * 2 + 1]);
        (a != NONE && b != NONE).then_some((a, b))
    }
    pub fn get(&self, text: &[char], g: usize) -> Option<String> {
        self.span(g).map(|(a, b)| text[a..b].iter().collect())
    }
}

enum Back {
    Try(usize, usize),
    /// Жадный повтор: позиции, до которых его ещё можно сократить.
    Shrink { pc: usize, lo: usize, hi: usize },
    /// Ленивый повтор: сколько символов ещё можно добавить.
    Grow { pc: usize, pos: usize, left: usize },
    Slot(usize, usize),
    Loop(usize, (i64, usize)),
}

/// Поиск остановлен: вышел срок или память.
pub struct Stopped;

pub struct Finder<'a> {
    rx: &'a Rx,
    text: &'a [char],
    start: usize,
    empty: bool,
    until: Option<Instant>,
    steps: usize,
    slots: Vec<usize>,
    /// Номер прохода и место, где начался последний необязательный.
    loops: Vec<(i64, usize)>,
    marks: Vec<(usize, usize)>,
    stack: Vec<Back>,
}

impl Finder<'_> {
    pub fn limit(mut self, time: Duration) -> Self {
        self.until = Some(Instant::now() + time);
        self
    }

    /// Следующее совпадение по правилам `finditer`: пустое не повторяется на том же месте.
    pub fn next(&mut self) -> Result<Option<Found>, Stopped> {
        let first = self.rx.code.iter().find(|o| !matches!(o, Op::Save(_)));
        let first = match first {
            Some(Op::One(o) | Op::Many { one: o, min: 1.., .. }) => Some(o),
            _ => None,
        };
        let from = self.start;
        for s in from..=self.text.len() {
            if first.is_some_and(|o| !self.text.get(s).is_some_and(|c| o.has(*c))) {
                continue;
            }
            if let Some(m) = self.run(s, self.empty && s == from)? {
                (self.start, self.empty) = (m.0[1], m.0[1] == s);
                return Ok(Some(m));
            }
        }
        self.start = self.text.len() + 1;
        Ok(None)
    }

    fn is_word(&self, i: usize, ascii: bool) -> bool {
        self.text.get(i).is_some_and(|c| Cat('w').has(*c, ascii))
    }

    fn at(&self, a: At, pos: usize, multi: bool, ascii: bool) -> bool {
        let n = self.text.len();
        match a {
            At::Start => pos == 0 || (multi && self.text[pos - 1] == '\n'),
            At::End => pos == n || (self.text[pos] == '\n' && (multi || pos + 1 == n)),
            At::StringStart => pos == 0,
            At::StringEnd => pos == n,
            At::Bound | At::NotBound => {
                let edge = (pos > 0 && self.is_word(pos - 1, ascii)) != self.is_word(pos, ascii);
                n > 0 && edge == (a == At::Bound)
            }
        }
    }

    fn save(&mut self, i: usize, v: usize) {
        self.stack.push(Back::Slot(i, self.slots[i]));
        self.slots[i] = v;
    }

    fn set_loop(&mut self, id: usize, v: (i64, usize)) {
        self.stack.push(Back::Loop(id, self.loops[id]));
        self.loops[id] = v;
    }

    /// Убирает точки возврата после отметки; прежние значения групп остаются — их вернёт более ранний откат.
    fn cut(&mut self, from: usize) {
        let mut keep = from;
        for i in from..self.stack.len() {
            if matches!(self.stack[i], Back::Slot(..) | Back::Loop(..)) {
                self.stack.swap(keep, i);
                keep += 1;
            }
        }
        self.stack.truncate(keep);
    }

    fn undo(&mut self, b: Back) {
        match b {
            Back::Slot(i, v) => self.slots[i] = v,
            Back::Loop(i, v) => self.loops[i] = v,
            _ => {}
        }
    }

    /// Откат к последней точке возврата: где продолжить.
    fn back(&mut self) -> Option<(usize, usize)> {
        let rx = self.rx;
        let follows = |text: &[char], p: usize, tail: Option<u32>| match tail {
            Some(t) => text.get(p).is_some_and(|c| *c as u32 == t),
            None => true,
        };
        while let Some(b) = self.stack.pop() {
            match b {
                Back::Try(pc, pos) => return Some((pc, pos)),
                Back::Shrink { pc, lo, hi } => {
                    let Op::Many { tail, .. } = &rx.code[pc] else { unreachable!() };
                    let found = (lo..=hi).rev().find(|p| follows(self.text, *p, *tail));
                    self.steps += hi - found.unwrap_or(lo);
                    if let Some(p) = found {
                        if p > lo {
                            self.stack.push(Back::Shrink { pc, lo, hi: p - 1 });
                        }
                        return Some((pc + 1, p));
                    }
                }
                Back::Grow { pc, mut pos, mut left } => {
                    let Op::Many { one, tail, .. } = &rx.code[pc] else { unreachable!() };
                    while left > 0 && self.text.get(pos).is_some_and(|c| one.has(*c)) {
                        (pos, left) = (pos + 1, left - 1);
                        self.steps += 1;
                        if follows(self.text, pos, *tail) {
                            self.stack.push(Back::Grow { pc, pos, left });
                            return Some((pc + 1, pos));
                        }
                    }
                }
                b => self.undo(b),
            }
        }
        None
    }

    fn check(&mut self) -> Result<(), Stopped> {
        self.steps = 0;
        if self.stack.len() > MAX_STACK || self.until.is_some_and(|t| Instant::now() > t) {
            return Err(Stopped);
        }
        Ok(())
    }

    /// Одна попытка с позиции `s`; `advance` — пустое совпадение не подходит.
    fn run(&mut self, s: usize, advance: bool) -> Result<Option<Found>, Stopped> {
        let rx = self.rx;
        self.slots.clear();
        self.slots.resize(rx.groups * 2 + 2, NONE);
        self.stack.clear();
        let (mut pc, mut pos) = (0, s);
        loop {
            self.steps += 1;
            if self.steps > 100_000 {
                self.check()?;
            }
            let ok = match &rx.code[pc] {
                Op::One(o) => {
                    let ok = self.text.get(pos).is_some_and(|c| o.has(*c));
                    pos += 1;
                    ok
                }
                Op::Many { one, kind, min, max, .. } => {
                    let want = if *kind == Kind::Lazy { *min } else { *max };
                    let n = self.text[pos..].iter().take(want).take_while(|c| one.has(**c)).count();
                    self.steps += n;
                    pos += n;
                    match kind {
                        _ if n < *min => false,
                        Kind::Possessive => true,
                        Kind::Lazy => {
                            // первая попытка — без добавленных символов, дальше их добавляет откат
                            self.stack.push(Back::Grow { pc, pos, left: max - min });
                            true
                        }
                        Kind::Greedy => {
                            self.stack.push(Back::Shrink { pc, lo: pos - n + min, hi: pos });
                            false
                        }
                    }
                }
                Op::At(a, multi, ascii) => self.at(*a, pos, *multi, *ascii),
                Op::Save(i) => {
                    self.save(*i, pos);
                    true
                }
                Op::Split(other) => {
                    self.stack.push(Back::Try(*other, pos));
                    true
                }
                Op::Jump(to) => {
                    pc = *to;
                    continue;
                }
                Op::LoopStart(id, end) => {
                    self.set_loop(*id, (-1, NONE));
                    pc = *end;
                    continue;
                }
                Op::Loop { id, kind, min, max, body } => {
                    let (count, last) = self.loops[*id];
                    let count = count + 1;
                    let more = (*max == INF || count < *max as i64) && last != pos;
                    if count < *min as i64 {
                        self.set_loop(*id, (count, last));
                        pc = *body;
                        continue;
                    }
                    if *kind != Kind::Lazy && more {
                        self.stack.push(Back::Try(pc + 1, pos));
                        self.set_loop(*id, (count, pos));
                        pc = *body;
                        continue;
                    }
                    if *kind == Kind::Lazy && more {
                        self.stack.push(Back::Try(*body, pos));
                        // откат к телу должен увидеть новый счётчик, а продолжение за повтором — прежний
                        let old = std::mem::replace(&mut self.loops[*id], (count, pos));
                        self.stack.push(Back::Loop(*id, (count, pos)));
                        self.loops[*id] = old;
                    }
                    true
                }
                Op::Mark(id) => {
                    self.marks[*id] = (self.stack.len(), pos);
                    true
                }
                Op::Cut(id) => {
                    self.cut(self.marks[*id].0);
                    true
                }
                Op::Look { id, back } => {
                    self.marks[*id] = (self.stack.len(), pos);
                    let ok = pos >= *back;
                    pos = pos.saturating_sub(*back);
                    ok
                }
                Op::LookEnd(id) => {
                    let (mark, from) = self.marks[*id];
                    self.cut(mark);
                    pos = from;
                    true
                }
                Op::NotLook { id, back, after } => {
                    if pos < *back {
                        pc = *after;
                        continue;
                    }
                    self.marks[*id] = (self.stack.len(), pos);
                    self.stack.push(Back::Try(*after, pos));
                    pos -= back;
                    true
                }
                Op::NotLookEnd(id) => {
                    let mark = self.marks[*id].0;
                    while self.stack.len() > mark {
                        if let Some(b) = self.stack.pop() {
                            self.undo(b);
                        }
                    }
                    false
                }
                Op::Ref(g, flags) => match (self.slots[g * 2], self.slots[g * 2 + 1]) {
                    (a, b) if a == NONE || b == NONE || b < a => false,
                    (a, b) => {
                        let (fold, ascii) = (flags & IGNORECASE != 0, flags & UNICODE == 0);
                        let key = |c: char| if fold { lower(c, ascii) } else { c };
                        let end = pos + (b - a);
                        let ok = end <= self.text.len()
                            && self.text[a..b].iter().zip(&self.text[pos..end]).all(|(x, y)| key(*x) == key(*y));
                        pos = end;
                        ok
                    }
                },
                Op::Cond(g, no) => {
                    let set = self.slots.get(g * 2 + 1).is_some_and(|e| *e != NONE && self.slots[g * 2] != NONE);
                    if !set {
                        pc = *no;
                        continue;
                    }
                    true
                }
                Op::Match => {
                    if !(advance && pos == s) {
                        (self.slots[0], self.slots[1]) = (s, pos);
                        return Ok(Some(Found(std::mem::take(&mut self.slots))));
                    }
                    false
                }
            };
            if ok {
                pc += 1;
                continue;
            }
            match self.back() {
                Some(to) => (pc, pos) = to,
                None => return Ok(None),
            }
        }
    }
}

// ---- строка замены (_parser.parse_template) ------------------------------------------------------------------------

pub enum Piece {
    Text(String),
    Group(usize),
}

pub fn template(rx: &Rx, s: &str) -> R<Vec<Piece>> {
    let mut src = Src::new(s)?;
    let (mut out, mut text) = (vec![], String::new());
    let group = |src: &Src, g: Option<usize>, shown: &str, back: usize| match g {
        Some(g) if g <= rx.groups => Ok(Piece::Group(g)),
        _ => Err(src.err(&format!("invalid group reference {shown}"), back)),
    };
    let short = |digits: &str| {
        let t = digits.trim_start_matches('0');
        if t.is_empty() { "0".to_string() } else { t.to_string() }
    };
    while let Some(mut this) = src.get()? {
        let Some(c) = this.chars().nth(1) else {
            text += &this;
            continue;
        };
        let piece = match c {
            'g' => {
                if !src.eat("<")? {
                    return Err(src.err("missing <", 0));
                }
                let name = src.until(">", "group name")?;
                if is_number(&name) {
                    group(&src, name.parse().ok(), &short(&name), len(&name) + 1)?
                } else {
                    src.check_name(&name)?;
                    match rx.names.iter().find(|x| x.0 == name) {
                        Some(x) => Piece::Group(x.1),
                        None => return Err(Bad::Other(format!("В шаблоне нет группы с именем «{name}»"))),
                    }
                }
            }
            '0' => {
                this += &src.take_while(2, is_octal)?;
                text.extend(char::from_u32(u32::from_str_radix(&this[1..], 8).unwrap_or(0) & 0xff));
                continue;
            }
            '1'..='9' => {
                if src.peek(|c| c.is_ascii_digit()) {
                    this += &src.get()?.unwrap_or_default();
                    if this[1..].chars().all(is_octal) && src.peek(is_octal) {
                        this += &src.get()?.unwrap_or_default();
                        let v = u32::from_str_radix(&this[1..], 8).unwrap_or(0);
                        if v > 0o377 {
                            let m = format!("octal escape value {this} outside of range 0-0o377");
                            return Err(src.err(&m, len(&this)));
                        }
                        text.extend(char::from_u32(v));
                        continue;
                    }
                }
                group(&src, this[1..].parse().ok(), &this[1..], len(&this) - 1)?
            }
            _ => {
                match simple_escape(c) {
                    Some(n) => text.extend(char::from_u32(n)),
                    None if c.is_ascii_alphabetic() => return Err(src.err(&format!("bad escape {this}"), len(&this))),
                    None => text += &this,
                }
                continue;
            }
        };
        out.push(Piece::Text(std::mem::take(&mut text)));
        out.push(piece);
    }
    out.push(Piece::Text(text));
    Ok(out)
}

/// `Pattern.sub` для уже найденных совпадений; несработавшая группа — пустая строка.
pub fn replace(text: &[char], found: &[Found], with: &[Piece]) -> String {
    let (mut out, mut from) = (String::new(), 0);
    for m in found {
        let (a, b) = m.span(0).unwrap_or((from, from));
        out.extend(&text[from..a]);
        for p in with {
            match p {
                Piece::Text(t) => out += t,
                Piece::Group(g) => out += &m.get(text, *g).unwrap_or_default(),
            }
        }
        from = b;
    }
    out.extend(&text[from..]);
    out
}
