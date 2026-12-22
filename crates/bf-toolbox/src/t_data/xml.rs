//! XML как у `xml.etree.ElementTree`: разбор повторяет expat (места и тексты ошибок те же), запись — `tostring`.
//!
//! DTD и сущностей в разборе нет вовсе: объявление `<!…` — ошибка, `&имя;` — только пять предопределённых.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// Глубже Python не может ни расставить отступы, ни записать дерево.
const MAX_DEPTH: usize = 990;
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";
/// `ElementTree._namespace_map`: приставки, которые ставятся вместо ns0, ns1…
const KNOWN: [(&str, &str); 7] = [
    (XML_NS, "xml"),
    ("http://www.w3.org/1999/xhtml", "html"),
    ("http://www.w3.org/1999/02/22-rdf-syntax-ns#", "rdf"),
    ("http://schemas.xmlsoap.org/wsdl/", "wsdl"),
    ("http://www.w3.org/2001/XMLSchema", "xs"),
    ("http://www.w3.org/2001/XMLSchema-instance", "xsi"),
    ("http://purl.org/dc/elements/1.1/", "dc"),
];

/// Элемент; имена с пространством имён — `{адрес}имя`, пустой текст значит «нет текста».
#[derive(Default)]
struct Node {
    tag: String,
    attrs: Vec<(String, String)>,
    text: String,
    tail: String,
    children: Vec<usize>,
}

/// Дерево списком: корень — первый; вложенность любой глубины не рекурсивна ни при разборе, ни при освобождении.
pub struct Tree(Vec<Node>);

/// Почему лексема не прочитана.
enum Bad {
    Invalid(usize),
    /// Текст кончился внутри лексемы.
    Partial,
}
type Scan<T> = Result<T, Bad>;

/// Ошибка expat: текст и место (номер символа).
type Fail = (&'static str, usize);

const INVALID: &str = "некорректный символ";
const UNCLOSED: &str = "незакрытая конструкция";
const NO_ELEMENT: &str = "документ оборван — нет содержимого или закрывающего тега";
const NO_ENTITY: &str = "неизвестная сущность &…;";
const BAD_REF: &str = "reference to invalid character number";
const MISPLACED_DECL: &str = "XML or text declaration not at start of entity";

/// Лексема вне корневого элемента.
enum Outer {
    End,
    Skip,
    XmlDecl,
    Instance,
    ParamRef,
    /// Всё, чему место только внутри DTD, в том числе обычный текст.
    Other,
}

struct Tag {
    name: Range<usize>,
    attrs: Vec<(Range<usize>, Range<usize>)>,
    empty: bool,
}

struct Open {
    node: usize,
    raw: Range<usize>,
    bound: Vec<String>,
}

fn space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// Символы, которых в XML быть не может.
fn invalid(c: char) -> bool {
    (c < ' ' && !space(c)) || matches!(c, '\u{fffe}' | '\u{ffff}')
}

fn within(table: &[(u16, u16)], c: char) -> bool {
    let Ok(c) = u16::try_from(c as u32) else { return false };
    let i = table.partition_point(|(_, end)| *end < c);
    table.get(i).is_some_and(|(start, _)| *start <= c)
}

fn name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (!c.is_ascii() && within(&NAME_START, c))
}

fn name_char(c: char) -> bool {
    name_start(c) || c.is_ascii_digit() || matches!(c, '.' | '-') || (!c.is_ascii() && within(&NAME_EXTRA, c))
}

struct Parser {
    s: Vec<char>,
    nodes: Vec<Node>,
    stack: Vec<Open>,
    /// Адреса приставок, последний — действующий; пустая приставка — пространство по умолчанию.
    prefixes: HashMap<String, Vec<String>>,
}

/// `ElementTree.fromstring`; ошибка — готовое сообщение со строкой и столбцом.
pub fn parse(text: &str) -> Result<Tree, String> {
    let mut p = Parser { s: text.chars().collect(), nodes: vec![], stack: vec![], prefixes: HashMap::new() };
    p.prefixes.insert("xml".into(), vec![XML_NS.into()]);
    match p.document() {
        Ok(()) => Ok(Tree(p.nodes)),
        Err((what, pos)) => {
            let (line, column) = p.place(pos);
            Err(format!("Ошибка XML на строке {line}, столбце {column}: {what}"))
        }
    }
}

impl Parser {
    fn at(&self, i: usize) -> Option<char> {
        self.s.get(i).copied()
    }

    fn need(&self, i: usize) -> Scan<char> {
        self.at(i).ok_or(Bad::Partial)
    }

    fn text(&self, r: Range<usize>) -> String {
        self.s[r].iter().collect()
    }

    fn place(&self, pos: usize) -> (usize, usize) {
        let (mut line, mut column) = (1, 1);
        for i in 0..pos.min(self.s.len()) {
            match self.s[i] {
                '\n' if i > 0 && self.s[i - 1] == '\r' => {}
                '\r' | '\n' => (line, column) = (line + 1, 1),
                _ => column += 1,
            }
        }
        (line, column)
    }

    fn spaces(&self, mut i: usize) -> usize {
        while self.at(i).is_some_and(space) {
            i += 1;
        }
        i
    }

    // ---- лексемы ----

    /// Имя без двоеточия: место после него.
    fn name(&self, i: usize) -> Scan<usize> {
        if !name_start(self.need(i)?) {
            return Err(Bad::Invalid(i));
        }
        let mut i = i + 1;
        while self.at(i).is_some_and(name_char) {
            i += 1;
        }
        Ok(i)
    }

    /// Имя с приставкой или без.
    fn qname(&self, i: usize) -> Scan<usize> {
        let end = self.name(i)?;
        if self.at(end) == Some(':') {
            return self.name(end + 1);
        }
        Ok(end)
    }

    /// После «<!-».
    fn comment(&self, i: usize) -> Scan<usize> {
        if self.need(i)? != '-' {
            return Err(Bad::Invalid(i));
        }
        let mut i = i + 1;
        loop {
            let c = self.need(i)?;
            if invalid(c) {
                return Err(Bad::Invalid(i));
            }
            i += 1;
            if c == '-' && self.need(i)? == '-' {
                return if self.need(i + 1)? == '>' { Ok(i + 2) } else { Err(Bad::Invalid(i + 1)) };
            }
        }
    }

    /// После «<?»: место после «?>» и признак объявления `<?xml …?>`.
    fn instruction(&self, start: usize) -> Scan<(usize, bool)> {
        let mut i = self.name(start)?;
        let c = self.need(i)?;
        if !space(c) && c != '?' {
            return Err(Bad::Invalid(i));
        }
        let target = self.text(start..i);
        let xml = target == "xml";
        if !xml && target.eq_ignore_ascii_case("xml") {
            return Err(Bad::Invalid(i));
        }
        i += 1;
        if c == '?' {
            return if self.need(i)? == '>' { Ok((i + 1, xml)) } else { Err(Bad::Invalid(i)) };
        }
        loop {
            let c = self.need(i)?;
            if invalid(c) {
                return Err(Bad::Invalid(i));
            }
            i += 1;
            if c == '?' && self.need(i)? == '>' {
                return Ok((i + 1, xml));
            }
        }
    }

    /// После «&»: место после «;».
    fn reference(&self, i: usize) -> Scan<usize> {
        let mut end = if self.need(i)? != '#' {
            self.name(i)?
        } else {
            let hex = self.need(i + 1)? == 'x';
            let radix = if hex { 16 } else { 10 };
            let start = i + 1 + usize::from(hex);
            if !self.need(start)?.is_digit(radix) {
                return Err(Bad::Invalid(start));
            }
            let mut k = start;
            while self.at(k).is_some_and(|c| c.is_digit(radix)) {
                k += 1;
            }
            k
        };
        if self.need(end)? != ';' {
            return Err(Bad::Invalid(end));
        }
        end += 1;
        Ok(end)
    }

    /// Открывающий тег с именем с позиции `i`.
    fn start_tag(&self, i: usize) -> Scan<(Tag, usize)> {
        let mut j = self.qname(i)?;
        let mut tag = Tag { name: i..j, attrs: vec![], empty: false };
        loop {
            let after = self.spaces(j);
            match self.need(after)? {
                '>' => return Ok((tag, after + 1)),
                '/' => {
                    if self.need(after + 1)? != '>' {
                        return Err(Bad::Invalid(after + 1));
                    }
                    tag.empty = true;
                    return Ok((tag, after + 2));
                }
                _ if after == j => return Err(Bad::Invalid(j)),
                _ => {}
            }
            let end = self.qname(after)?;
            j = self.spaces(end);
            if self.need(j)? != '=' {
                return Err(Bad::Invalid(j));
            }
            j = self.spaces(j + 1);
            let quote = self.need(j)?;
            if quote != '"' && quote != '\'' {
                return Err(Bad::Invalid(j));
            }
            let value = j + 1;
            j = value;
            loop {
                match self.need(j)? {
                    c if c == quote => break,
                    '&' => j = self.reference(j + 1)?,
                    c if c == '<' || invalid(c) => return Err(Bad::Invalid(j)),
                    _ => j += 1,
                }
            }
            tag.attrs.push((after..end, value..j));
            j += 1;
        }
    }

    /// После «</»: конец имени и место после «>».
    fn end_tag(&self, i: usize) -> Scan<(usize, usize)> {
        let mut end = self.name(i)?;
        while self.at(end).is_some_and(|c| c == ':' || name_char(c)) {
            end += 1;
        }
        let close = self.spaces(end);
        if self.need(close)? != '>' {
            return Err(Bad::Invalid(close));
        }
        Ok((end, close + 1))
    }

    /// Лексема вне корня (`prologTok`). Текст и куски DTD там запрещены, но место ошибки зависит от их разбора.
    fn outer(&self, i: usize) -> Scan<(Outer, usize)> {
        let Some(c) = self.at(i) else { return Ok((Outer::End, i)) };
        let other = |r: Scan<()>| r.map(|()| (Outer::Other, i + 1));
        match c {
            _ if space(c) => Ok((Outer::Skip, self.spaces(i))),
            '<' => match self.need(i + 1)? {
                '!' => match self.need(i + 2)? {
                    '-' => self.comment(i + 3).map(|end| (Outer::Skip, end)),
                    '[' => other(Ok(())),
                    c if c.is_ascii_alphabetic() || c == '_' => other(self.declaration(i + 3)),
                    _ => Err(Bad::Invalid(i + 2)),
                },
                '?' => {
                    let (end, xml) = self.instruction(i + 2)?;
                    Ok((if xml { Outer::XmlDecl } else { Outer::Skip }, end))
                }
                c if name_start(c) || !c.is_ascii() => Ok((Outer::Instance, i)),
                _ => Err(Bad::Invalid(i + 1)),
            },
            '"' | '\'' => other(self.literal(i + 1, c)),
            '%' => match self.need(i + 1)? {
                c if space(c) || c == '%' => other(Ok(())),
                _ => {
                    let end = self.name(i + 1)?;
                    match self.need(end)? {
                        ';' => Ok((Outer::ParamRef, end + 1)),
                        _ => Err(Bad::Invalid(end)),
                    }
                }
            },
            '#' => {
                let end = self.name(i + 1)?;
                match self.at(end) {
                    Some(c) if !space(c) && !matches!(c, ')' | '>' | '%' | '|') => Err(Bad::Invalid(end)),
                    _ => other(Ok(())),
                }
            }
            ']' if self.at(i + 1) == Some(']') => other(self.need(i + 2).map(|_| ())),
            ')' => match self.at(i + 1) {
                Some(c) if !space(c) && !matches!(c, '*' | '?' | '+' | '>' | ',' | '|' | ')') => {
                    Err(Bad::Invalid(i + 1))
                }
                _ => other(Ok(())),
            },
            ',' | '[' | ']' | '(' | '|' | '>' => other(Ok(())),
            ':' => other(self.word(i + 1, false)),
            _ if name_char(c) => other(self.word(i + 1, name_start(c))),
            _ => Err(Bad::Invalid(i)),
        }
    }

    /// Слово в прологе; `named` — началось как имя, а не как NMTOKEN.
    fn word(&self, mut i: usize, mut named: bool) -> Scan<()> {
        let mut prefixed = false;
        loop {
            match self.at(i) {
                None => return Ok(()),
                Some(c) if name_char(c) => {}
                Some(c) if space(c) || matches!(c, '>' | ')' | ',' | '|' | '[' | '%') => return Ok(()),
                Some('+' | '*' | '?') if named => return Ok(()),
                Some(':') if named && !prefixed => {
                    let c = self.need(i + 1)?;
                    if !c.is_ascii() && !name_char(c) {
                        return Err(Bad::Invalid(i + 1));
                    }
                    prefixed = true;
                    named = name_char(c);
                }
                Some(':') => named = false,
                Some(_) => return Err(Bad::Invalid(i)),
            }
            i += 1;
        }
    }

    /// Имя объявления после «<!» и первой буквы.
    fn declaration(&self, mut i: usize) -> Scan<()> {
        loop {
            match self.need(i)? {
                c if c.is_ascii_alphabetic() || c == '_' => i += 1,
                c if space(c) => return Ok(()),
                '%' => {
                    let next = self.need(i + 1)?;
                    return if space(next) || next == '%' { Err(Bad::Invalid(i)) } else { Ok(()) };
                }
                _ => return Err(Bad::Invalid(i)),
            }
        }
    }

    fn literal(&self, mut i: usize, quote: char) -> Scan<()> {
        loop {
            let c = self.need(i)?;
            if invalid(c) {
                return Err(Bad::Invalid(i));
            }
            i += 1;
            if c == quote {
                return match self.at(i) {
                    Some(c) if !space(c) && !matches!(c, '>' | '%' | '[') => Err(Bad::Invalid(i)),
                    _ => Ok(()),
                };
            }
        }
    }

    // ---- документ ----

    fn document(&mut self) -> Result<(), Fail> {
        let fail = |bad: Bad, s: usize| match bad {
            Bad::Invalid(at) => (INVALID, at),
            Bad::Partial => (UNCLOSED, s),
        };
        let mut s = usize::from(self.at(0) == Some('\u{feff}'));
        let start = s;
        loop {
            let (token, next) = self.outer(s).map_err(|b| fail(b, s))?;
            match token {
                Outer::End => return Err((NO_ELEMENT, s)),
                Outer::Skip => {}
                Outer::XmlDecl if s == start => self
                    .xml_decl(s + 5, next - 2)
                    .map_err(|at| ("XML declaration not well-formed", at))?,
                Outer::XmlDecl => return Err((MISPLACED_DECL, s)),
                Outer::Instance => break,
                Outer::ParamRef => return Err(("illegal parameter entity reference", s)),
                Outer::Other => return Err(("syntax error", s)),
            }
            s = next;
        }
        s = self.content(s, fail)?;
        loop {
            let (token, next) = self.outer(s).map_err(|b| fail(b, s))?;
            match token {
                Outer::End => return Ok(()),
                Outer::Skip => s = next,
                _ => return Err(("после корневого элемента есть лишнее", s)),
            }
        }
    }

    /// Содержимое от корневого тега до его закрытия: место после него.
    fn content(&mut self, mut s: usize, fail: impl Fn(Bad, usize) -> Fail) -> Result<usize, Fail> {
        loop {
            let bad = |b: Bad| fail(b, s);
            match self.at(s) {
                None => return Err((NO_ELEMENT, s)),
                Some('<') => match self.need(s + 1).map_err(bad)? {
                    '!' => match self.need(s + 2).map_err(bad)? {
                        '-' => s = self.comment(s + 3).map_err(bad)?,
                        '[' => s = self.cdata(s)?,
                        _ => return Err((INVALID, s + 2)),
                    },
                    '?' => match self.instruction(s + 2).map_err(bad)? {
                        (_, true) => return Err((MISPLACED_DECL, s)),
                        (next, false) => s = next,
                    },
                    '/' => {
                        let (end, next) = self.end_tag(s + 2).map_err(bad)?;
                        let same = self.stack.last().is_some_and(|o| self.s[o.raw.clone()] == self.s[s + 2..end]);
                        if !same {
                            return Err(("тег закрыт не там, где открыт", s + 2));
                        }
                        let open = self.stack.pop();
                        self.unbind(open.map(|o| o.bound).unwrap_or_default());
                        s = next;
                        if self.stack.is_empty() {
                            return Ok(s);
                        }
                    }
                    _ => {
                        let (tag, next) = self.start_tag(s + 1).map_err(bad)?;
                        let (node, bound) = self.element(s, &tag)?;
                        let id = self.nodes.len();
                        if let Some(parent) = self.stack.last() {
                            self.nodes[parent.node].children.push(id);
                        }
                        self.nodes.push(node);
                        s = next;
                        if tag.empty {
                            self.unbind(bound);
                            if self.stack.is_empty() {
                                return Ok(s);
                            }
                        } else {
                            self.stack.push(Open { node: id, raw: tag.name, bound });
                        }
                    }
                },
                Some('&') => {
                    let next = self.reference(s + 1).map_err(bad)?;
                    let c = self.resolve(s + 1..next - 1).map_err(|e| (e, s))?;
                    self.data(c);
                    s = next;
                }
                Some('\r') if s + 1 == self.s.len() => return Err((NO_ELEMENT, s)),
                Some(']') if self.at(s + 1) == Some(']') && self.at(s + 2) == Some('>') => {
                    return Err((INVALID, s + 2))
                }
                Some(c) if invalid(c) => return Err((INVALID, s)),
                Some(_) => s = self.char_data(s),
            }
        }
    }

    /// Один символ текста; `\r\n` и `\r` — перевод строки.
    fn char_data(&mut self, s: usize) -> usize {
        if self.s[s] != '\r' {
            self.data(self.s[s]);
            return s + 1;
        }
        self.data('\n');
        s + 1 + usize::from(self.at(s + 1) == Some('\n'))
    }

    fn cdata(&mut self, s: usize) -> Result<usize, Fail> {
        let head = s + 3;
        // шесть символов «CDATA[» expat ждёт целиком и только потом сравнивает
        if self.s.len() < head + 6 {
            return Err((UNCLOSED, s));
        }
        if let Some(k) = "CDATA[".chars().enumerate().position(|(k, c)| self.s[head + k] != c) {
            return Err((INVALID, head + k));
        }
        let mut s = head + 6;
        loop {
            let left = self.s.len() - s;
            match self.at(s) {
                Some(']') if self.at(s + 1) == Some(']') && self.at(s + 2) == Some('>') => return Ok(s + 3),
                Some(c) if invalid(c) => return Err((INVALID, s)),
                Some('\r') if left > 1 => s = self.char_data(s),
                Some(']') if left > 2 || (left == 2 && self.at(s + 1) != Some(']')) => s = self.char_data(s),
                Some(c) if c != '\r' && c != ']' => s = self.char_data(s),
                _ => return Err(("unclosed CDATA section", s)),
            }
        }
    }

    fn data(&mut self, c: char) {
        let Some(open) = self.stack.last() else { return };
        let last = self.nodes[open.node].children.last().copied();
        match last {
            Some(child) => self.nodes[child].tail.push(c),
            None => self.nodes[open.node].text.push(c),
        }
    }

    /// Ссылка между «&» и «;».
    fn resolve(&self, r: Range<usize>) -> Result<char, &'static str> {
        let name = self.text(r);
        if let Some(number) = name.strip_prefix('#') {
            let (digits, radix) = number.strip_prefix('x').map_or((number, 10), |d| (d, 16));
            let code = u32::from_str_radix(digits, radix).ok().and_then(char::from_u32);
            return code.filter(|c| !invalid(*c)).ok_or(BAD_REF);
        }
        match name.as_str() {
            "lt" => Ok('<'),
            "gt" => Ok('>'),
            "amp" => Ok('&'),
            "quot" => Ok('"'),
            "apos" => Ok('\''),
            _ => Err(NO_ENTITY),
        }
    }

    /// Значение атрибута: пробельные символы — пробелы, ссылки раскрыты.
    fn attr_value(&self, s: usize, r: Range<usize>) -> Result<String, Fail> {
        let mut out = String::new();
        let mut i = r.start;
        while i < r.end {
            match self.s[i] {
                '&' => {
                    let end = (i..r.end).find(|k| self.s[*k] == ';').unwrap_or(r.end);
                    out.push(self.resolve(i + 1..end).map_err(|e| (e, if e == BAD_REF { i } else { s }))?);
                    i = end;
                }
                '\r' => {
                    out.push(' ');
                    i += usize::from(self.at(i + 1) == Some('\n'));
                }
                c => out.push(if space(c) { ' ' } else { c }),
            }
            i += 1;
        }
        Ok(out)
    }

    /// `storeAtts`: имена с адресами пространств; второе значение — приставки, объявленные этим тегом.
    fn element(&mut self, s: usize, tag: &Tag) -> Result<(Node, Vec<String>), Fail> {
        let (mut attrs, mut bound, mut seen) = (vec![], vec![], HashSet::new());
        for (name, value) in &tag.attrs {
            let raw = self.text(name.clone());
            if !seen.insert(raw.clone()) {
                return Err(("duplicate attribute", name.start));
            }
            let value = self.attr_value(s, value.clone())?;
            let prefix = if raw == "xmlns" { Some("") } else { raw.strip_prefix("xmlns:") };
            match prefix {
                Some(prefix) => {
                    check_binding(prefix, &value).map_err(|e| (e, s))?;
                    self.prefixes.entry(prefix.into()).or_default().push(value);
                    bound.push(prefix.to_string());
                }
                None => attrs.push((raw, value)),
            }
        }
        let mut full = HashSet::new();
        for (name, _) in &mut attrs {
            if let Some((prefix, local)) = name.split_once(':') {
                *name = self.universal(prefix, local).ok_or(("unbound prefix", s))?;
                if !full.insert(name.clone()) {
                    return Err(("duplicate attribute", s));
                }
            }
        }
        let raw = self.text(tag.name.clone());
        let tag = match raw.split_once(':') {
            Some((prefix, local)) => self.universal(prefix, local).ok_or(("unbound prefix", s))?,
            None => self.universal("", &raw).unwrap_or(raw),
        };
        Ok((Node { tag, attrs, ..Default::default() }, bound))
    }

    fn universal(&self, prefix: &str, local: &str) -> Option<String> {
        let uri = self.prefixes.get(prefix)?.last().filter(|u| !u.is_empty())?;
        Some(format!("{{{uri}}}{local}"))
    }

    fn unbind(&mut self, bound: Vec<String>) {
        for prefix in bound {
            if let Some(uris) = self.prefixes.get_mut(&prefix) {
                uris.pop();
            }
        }
    }

    /// `doParseXmlDecl` для `<?xml …?>`: версия, кодировка, самостоятельность — в этом порядке. Ошибка — место.
    fn xml_decl(&self, start: usize, end: usize) -> Result<(), usize> {
        let Some((name, _, mut next)) = self.pseudo_attr(start, end)? else { return Err(start) };
        if self.text(name.clone()) != "version" {
            return Err(name.start);
        }
        for expected in ["encoding", "standalone"] {
            let Some((name, value, after)) = self.pseudo_attr(next, end)? else { return Ok(()) };
            next = after;
            if self.text(name.clone()) == "encoding" && expected == "encoding" {
                if !self.at(value.start).is_some_and(|c| c.is_ascii_alphabetic()) {
                    return Err(value.start);
                }
                continue;
            }
            if self.text(name.clone()) != "standalone" {
                return Err(name.start);
            }
            if !matches!(self.text(value.clone()).as_str(), "yes" | "no") {
                return Err(value.start);
            }
            let rest = self.spaces(next);
            return if rest == end { Ok(()) } else { Err(rest) };
        }
        Ok(())
    }

    /// `имя="значение"` в объявлении: имя, значение и место после кавычки.
    #[allow(clippy::type_complexity)]
    fn pseudo_attr(&self, i: usize, end: usize) -> Result<Option<(Range<usize>, Range<usize>, usize)>, usize> {
        let at = |i: usize| (i < end).then(|| self.s[i]).filter(char::is_ascii);
        if i == end {
            return Ok(None);
        }
        if !at(i).is_some_and(space) {
            return Err(i);
        }
        let start = self.spaces(i);
        if start == end {
            return Ok(None);
        }
        let mut k = start;
        while at(k).ok_or(k)? != '=' && !at(k).is_some_and(space) {
            k += 1;
        }
        let name = start..k;
        k = self.spaces(k);
        if at(k) != Some('=') || name.is_empty() {
            return Err(k);
        }
        k = self.spaces(k + 1);
        let quote = at(k).filter(|c| matches!(c, '"' | '\'')).ok_or(k)?;
        let value = k + 1;
        k = value;
        while at(k) != Some(quote) {
            if !at(k).is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')) {
                return Err(k);
            }
            k += 1;
        }
        Ok(Some((name, value..k, k + 1)))
    }
}

/// `addBinding`: какие объявления пространств имён запрещены.
fn check_binding(prefix: &str, uri: &str) -> Result<(), &'static str> {
    if uri.is_empty() && !prefix.is_empty() {
        return Err("must not undeclare prefix");
    }
    if prefix == "xmlns" {
        return Err("reserved prefix (xmlns) must not be declared or undeclared");
    }
    // «}» отделяет адрес от имени внутри ElementTree
    if uri.contains('}') {
        return Err("syntax error");
    }
    match (prefix == "xml", uri == XML_NS) {
        (true, false) => Err("reserved prefix (xml) must not be undeclared or bound to another namespace name"),
        (false, true) => Err("prefix must not be bound to one of the reserved namespace names"),
        _ if prefix != "xml" && uri == XMLNS_NS => {
            Err("prefix must not be bound to one of the reserved namespace names")
        }
        _ => Ok(()),
    }
}

// ---- запись ------------------------------------------------------------------------------------------------------

fn blank(s: &str) -> bool {
    super::strip(s).is_empty()
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn escape_attr(s: &str) -> String {
    escape(s).replace('"', "&quot;").replace('\r', "&#13;").replace('\n', "&#10;").replace('\t', "&#09;")
}

impl Tree {
    fn depth(&self) -> usize {
        let mut depth = vec![1; self.0.len()];
        // родитель в списке всегда раньше детей
        for i in 0..self.0.len() {
            for c in &self.0[i].children {
                depth[*c] = depth[i] + 1;
            }
        }
        depth.into_iter().max().unwrap_or(0)
    }

    /// `ElementTree.indent(root, "  ")`.
    fn indent(&mut self, id: usize, level: usize) {
        let children = self.0[id].children.clone();
        let Some(last) = children.last().copied() else { return };
        let inner = format!("\n{}", "  ".repeat(level + 1));
        if blank(&self.0[id].text) {
            self.0[id].text.clone_from(&inner);
        }
        for c in children {
            self.indent(c, level + 1);
            if blank(&self.0[c].tail) {
                self.0[c].tail.clone_from(&inner);
            }
        }
        if blank(&self.0[last].tail) {
            self.0[last].tail = format!("\n{}", "  ".repeat(level));
        }
    }

    /// Текст документа: с отступами либо без пробельных промежутков между тегами.
    pub fn render(mut self, pretty: bool) -> Result<String, String> {
        if self.depth() > MAX_DEPTH {
            return Err("Слишком глубокая вложенность XML".into());
        }
        if pretty {
            self.indent(0, 0);
        } else {
            for n in &mut self.0 {
                for part in [&mut n.text, &mut n.tail] {
                    if blank(part) {
                        part.clear();
                    }
                }
            }
        }
        let (names, spaces) = self.names();
        let mut out = String::new();
        self.write(&mut out, 0, &names, &spaces);
        Ok(out)
    }

    /// `_namespaces`: имена с приставками и объявления `(приставка, адрес)` для корня, по порядку приставок.
    fn names(&self) -> (HashMap<String, String>, Vec<(String, String)>) {
        let (mut names, mut spaces) = (HashMap::new(), HashMap::<String, String>::new());
        // порядок обхода документа совпадает с порядком элементов в списке
        for name in self.0.iter().flat_map(|n| std::iter::once(&n.tag).chain(n.attrs.iter().map(|(k, _)| k))) {
            if names.contains_key(name) {
                continue;
            }
            let short = match name.strip_prefix('{').and_then(|n| n.rsplit_once('}')) {
                None => name.clone(),
                Some((uri, local)) => {
                    let known = KNOWN.iter().find(|(u, _)| *u == uri).map(|(_, p)| p.to_string());
                    let prefix = spaces.get(uri).cloned().or(known).unwrap_or_else(|| format!("ns{}", spaces.len()));
                    let short = format!("{prefix}:{local}");
                    if prefix != "xml" {
                        spaces.insert(uri.into(), prefix);
                    }
                    short
                }
            };
            names.insert(name.clone(), short);
        }
        let mut spaces: Vec<_> = spaces.into_iter().map(|(uri, prefix)| (prefix, uri)).collect();
        spaces.sort();
        (names, spaces)
    }

    fn write(&self, out: &mut String, id: usize, names: &HashMap<String, String>, spaces: &[(String, String)]) {
        let n = &self.0[id];
        let tag = &names[&n.tag];
        out.extend(["<", tag]);
        for (prefix, uri) in spaces {
            out.push_str(&format!(" xmlns:{prefix}=\"{}\"", escape_attr(uri)));
        }
        for (k, v) in &n.attrs {
            out.push_str(&format!(" {}=\"{}\"", names[k], escape_attr(v)));
        }
        if n.text.is_empty() && n.children.is_empty() {
            out.push_str(" />");
        } else {
            out.push('>');
            out.push_str(&escape(&n.text));
            for c in &n.children {
                self.write(out, *c, names, &[]);
            }
            out.extend(["</", tag, ">"]);
        }
        out.push_str(&escape(&n.tail));
    }
}

// ---- символы имён ------------------------------------------------------------------------------------------------

// Таблицы expat (nametab.h, XML 1.0 до пятой редакции) вне ASCII: начало имени и добавка к нему внутри имени.
#[rustfmt::skip]
const NAME_START: [(u16, u16); 202] = [
    (0xC0, 0xD6), (0xD8, 0xF6), (0xF8, 0x131), (0x134, 0x13E), (0x141, 0x148), (0x14A, 0x17E), (0x180, 0x1C3),
    (0x1CD, 0x1F0), (0x1F4, 0x1F5), (0x1FA, 0x217), (0x250, 0x2A8), (0x2BB, 0x2C1), (0x386, 0x386), (0x388, 0x38A),
    (0x38C, 0x38C), (0x38E, 0x3A1), (0x3A3, 0x3CE), (0x3D0, 0x3D6), (0x3DA, 0x3DA), (0x3DC, 0x3DC), (0x3DE, 0x3DE),
    (0x3E0, 0x3E0), (0x3E2, 0x3F3), (0x401, 0x40C), (0x40E, 0x44F), (0x451, 0x45C), (0x45E, 0x481), (0x490, 0x4C4),
    (0x4C7, 0x4C8), (0x4CB, 0x4CC), (0x4D0, 0x4EB), (0x4EE, 0x4F5), (0x4F8, 0x4F9), (0x531, 0x556), (0x559, 0x559),
    (0x561, 0x586), (0x5D0, 0x5EA), (0x5F0, 0x5F2), (0x621, 0x63A), (0x641, 0x64A), (0x671, 0x6B7), (0x6BA, 0x6BE),
    (0x6C0, 0x6CE), (0x6D0, 0x6D3), (0x6D5, 0x6D5), (0x6E5, 0x6E6), (0x905, 0x939), (0x93D, 0x93D), (0x958, 0x961),
    (0x985, 0x98C), (0x98F, 0x990), (0x993, 0x9A8), (0x9AA, 0x9B0), (0x9B2, 0x9B2), (0x9B6, 0x9B9), (0x9DC, 0x9DD),
    (0x9DF, 0x9E1), (0x9F0, 0x9F1), (0xA05, 0xA0A), (0xA0F, 0xA10), (0xA13, 0xA28), (0xA2A, 0xA30), (0xA32, 0xA33),
    (0xA35, 0xA36), (0xA38, 0xA39), (0xA59, 0xA5C), (0xA5E, 0xA5E), (0xA72, 0xA74), (0xA85, 0xA8B), (0xA8D, 0xA8D),
    (0xA8F, 0xA91), (0xA93, 0xAA8), (0xAAA, 0xAB0), (0xAB2, 0xAB3), (0xAB5, 0xAB9), (0xABD, 0xABD), (0xAE0, 0xAE0),
    (0xB05, 0xB0C), (0xB0F, 0xB10), (0xB13, 0xB28), (0xB2A, 0xB30), (0xB32, 0xB33), (0xB36, 0xB39), (0xB3D, 0xB3D),
    (0xB5C, 0xB5D), (0xB5F, 0xB61), (0xB85, 0xB8A), (0xB8E, 0xB90), (0xB92, 0xB95), (0xB99, 0xB9A), (0xB9C, 0xB9C),
    (0xB9E, 0xB9F), (0xBA3, 0xBA4), (0xBA8, 0xBAA), (0xBAE, 0xBB5), (0xBB7, 0xBB9), (0xC05, 0xC0C), (0xC0E, 0xC10),
    (0xC12, 0xC28), (0xC2A, 0xC33), (0xC35, 0xC39), (0xC60, 0xC61), (0xC85, 0xC8C), (0xC8E, 0xC90), (0xC92, 0xCA8),
    (0xCAA, 0xCB3), (0xCB5, 0xCB9), (0xCDE, 0xCDE), (0xCE0, 0xCE1), (0xD05, 0xD0C), (0xD0E, 0xD10), (0xD12, 0xD28),
    (0xD2A, 0xD39), (0xD60, 0xD61), (0xE01, 0xE2E), (0xE30, 0xE30), (0xE32, 0xE33), (0xE40, 0xE45), (0xE81, 0xE82),
    (0xE84, 0xE84), (0xE87, 0xE88), (0xE8A, 0xE8A), (0xE8D, 0xE8D), (0xE94, 0xE97), (0xE99, 0xE9F), (0xEA1, 0xEA3),
    (0xEA5, 0xEA5), (0xEA7, 0xEA7), (0xEAA, 0xEAB), (0xEAD, 0xEAE), (0xEB0, 0xEB0), (0xEB2, 0xEB3), (0xEBD, 0xEBD),
    (0xEC0, 0xEC4), (0xF40, 0xF47), (0xF49, 0xF69), (0x10A0, 0x10C5), (0x10D0, 0x10F6), (0x1100, 0x1100),
    (0x1102, 0x1103), (0x1105, 0x1107), (0x1109, 0x1109), (0x110B, 0x110C), (0x110E, 0x1112), (0x113C, 0x113C),
    (0x113E, 0x113E), (0x1140, 0x1140), (0x114C, 0x114C), (0x114E, 0x114E), (0x1150, 0x1150), (0x1154, 0x1155),
    (0x1159, 0x1159), (0x115F, 0x1161), (0x1163, 0x1163), (0x1165, 0x1165), (0x1167, 0x1167), (0x1169, 0x1169),
    (0x116D, 0x116E), (0x1172, 0x1173), (0x1175, 0x1175), (0x119E, 0x119E), (0x11A8, 0x11A8), (0x11AB, 0x11AB),
    (0x11AE, 0x11AF), (0x11B7, 0x11B8), (0x11BA, 0x11BA), (0x11BC, 0x11C2), (0x11EB, 0x11EB), (0x11F0, 0x11F0),
    (0x11F9, 0x11F9), (0x1E00, 0x1E9B), (0x1EA0, 0x1EF9), (0x1F00, 0x1F15), (0x1F18, 0x1F1D), (0x1F20, 0x1F45),
    (0x1F48, 0x1F4D), (0x1F50, 0x1F57), (0x1F59, 0x1F59), (0x1F5B, 0x1F5B), (0x1F5D, 0x1F5D), (0x1F5F, 0x1F7D),
    (0x1F80, 0x1FB4), (0x1FB6, 0x1FBC), (0x1FBE, 0x1FBE), (0x1FC2, 0x1FC4), (0x1FC6, 0x1FCC), (0x1FD0, 0x1FD3),
    (0x1FD6, 0x1FDB), (0x1FE0, 0x1FEC), (0x1FF2, 0x1FF4), (0x1FF6, 0x1FFC), (0x2126, 0x2126), (0x212A, 0x212B),
    (0x212E, 0x212E), (0x2180, 0x2182), (0x3007, 0x3007), (0x3021, 0x3029), (0x3041, 0x3094), (0x30A1, 0x30FA),
    (0x3105, 0x312C), (0x4E00, 0x9FA5), (0xAC00, 0xD7A3),
];

#[rustfmt::skip]
const NAME_EXTRA: [(u16, u16); 108] = [
    (0xB7, 0xB7), (0x2D0, 0x2D1), (0x300, 0x345), (0x360, 0x361), (0x387, 0x387), (0x483, 0x486), (0x591, 0x5A1),
    (0x5A3, 0x5B9), (0x5BB, 0x5BD), (0x5BF, 0x5BF), (0x5C1, 0x5C2), (0x5C4, 0x5C4), (0x640, 0x640), (0x64B, 0x652),
    (0x660, 0x669), (0x670, 0x670), (0x6D6, 0x6E4), (0x6E7, 0x6E8), (0x6EA, 0x6ED), (0x6F0, 0x6F9), (0x901, 0x903),
    (0x93C, 0x93C), (0x93E, 0x94D), (0x951, 0x954), (0x962, 0x963), (0x966, 0x96F), (0x981, 0x983), (0x9BC, 0x9BC),
    (0x9BE, 0x9C4), (0x9C7, 0x9C8), (0x9CB, 0x9CD), (0x9D7, 0x9D7), (0x9E2, 0x9E3), (0x9E6, 0x9EF), (0xA02, 0xA02),
    (0xA3C, 0xA3C), (0xA3E, 0xA42), (0xA47, 0xA48), (0xA4B, 0xA4D), (0xA66, 0xA71), (0xA81, 0xA83), (0xABC, 0xABC),
    (0xABE, 0xAC5), (0xAC7, 0xAC9), (0xACB, 0xACD), (0xAE6, 0xAEF), (0xB01, 0xB03), (0xB3C, 0xB3C), (0xB3E, 0xB43),
    (0xB47, 0xB48), (0xB4B, 0xB4D), (0xB56, 0xB57), (0xB66, 0xB6F), (0xB82, 0xB83), (0xBBE, 0xBC2), (0xBC6, 0xBC8),
    (0xBCA, 0xBCD), (0xBD7, 0xBD7), (0xBE7, 0xBEF), (0xC01, 0xC03), (0xC3E, 0xC44), (0xC46, 0xC48), (0xC4A, 0xC4D),
    (0xC55, 0xC56), (0xC66, 0xC6F), (0xC82, 0xC83), (0xCBE, 0xCC4), (0xCC6, 0xCC8), (0xCCA, 0xCCD), (0xCD5, 0xCD6),
    (0xCE6, 0xCEF), (0xD02, 0xD03), (0xD3E, 0xD43), (0xD46, 0xD48), (0xD4A, 0xD4D), (0xD57, 0xD57), (0xD66, 0xD6F),
    (0xE31, 0xE31), (0xE34, 0xE3A), (0xE46, 0xE4E), (0xE50, 0xE59), (0xEB1, 0xEB1), (0xEB4, 0xEB9), (0xEBB, 0xEBC),
    (0xEC6, 0xEC6), (0xEC8, 0xECD), (0xED0, 0xED9), (0xF18, 0xF19), (0xF20, 0xF29), (0xF35, 0xF35), (0xF37, 0xF37),
    (0xF39, 0xF39), (0xF3E, 0xF3F), (0xF71, 0xF84), (0xF86, 0xF8B), (0xF90, 0xF95), (0xF97, 0xF97), (0xF99, 0xFAD),
    (0xFB1, 0xFB7), (0xFB9, 0xFB9), (0x20D0, 0x20DC), (0x20E1, 0x20E1), (0x3005, 0x3005), (0x302A, 0x302F),
    (0x3031, 0x3035), (0x3099, 0x309A), (0x309D, 0x309E), (0x30FC, 0x30FE),
];
