//! Разбор XML частей Office по событиям: та же строгость и те же сообщения, что у expat в Python.
//!
//! DOCTYPE — отказ: в OOXML его нет, а сущности из него разворачиваются мимо всех пределов. Поэтому и свои сущности
//! здесь — только пять предопределённых и числовые.

use std::fmt;

/// Событие: имя элемента — без пространства имён, имя атрибута — «{пространство}имя» или просто имя.
#[derive(Debug, PartialEq)]
pub enum Ev {
    Start(String, Vec<(String, String)>),
    End(String),
    Text(String),
}

#[derive(Debug, PartialEq, Clone)]
pub enum XmlErr {
    /// ElementTree.ParseError: текст с номером строки и столбца
    Parse(String),
    /// объявление DOCTYPE
    Doctype,
    /// часть обрезана по пределу объёма (данные до обрыва уже отданы)
    Cut,
}

impl fmt::Display for XmlErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            XmlErr::Parse(m) => f.write_str(m),
            XmlErr::Doctype => f.write_str("в документе есть объявление DOCTYPE, в Office его не бывает"),
            XmlErr::Cut => f.write_str("часть документа обрезана"),
        }
    }
}

const INVALID: &str = "not well-formed (invalid token)";
const UNCLOSED: &str = "unclosed token";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// Чем кончаются данные.
#[derive(Clone, Copy, PartialEq)]
enum Tail {
    Eof,
    Cut,
    /// дальше байты не в той кодировке
    BadByte,
}

pub struct Xml {
    s: String,
    pos: usize,
    tail: Tail,
    /// открытые элементы: имя с префиксом
    stack: Vec<String>,
    /// объявления xmlns: глубина, префикс, пространство
    scopes: Vec<(usize, String, String)>,
    self_closed: bool,
    root_seen: bool,
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn bad_char(c: char) -> bool {
    (c < ' ' && !matches!(c, '\t' | '\n' | '\r')) || matches!(c, '\u{fffe}' | '\u{ffff}')
}

fn name_len(s: &str) -> usize {
    let mut chars = s.char_indices();
    match chars.next() {
        Some((_, c)) if c.is_ascii_alphabetic() || c == '_' || c == ':' || c.is_alphabetic() => {}
        _ => return 0,
    }
    let ok = |c: char| c.is_ascii_alphanumeric() || "_:.-".contains(c) || (!c.is_ascii() && c > '\u{b6}');
    chars.find(|&(_, c)| !ok(c)).map_or(s.len(), |(i, _)| i)
}

/// Байты части -> текст; второе значение — нашёлся ли байт не из этой кодировки (текст до него).
fn decode(data: Vec<u8>) -> Result<(String, bool), XmlErr> {
    let utf16 = |le: bool| {
        let unit = |c: &[u8; 2]| if le { u16::from_le_bytes(*c) } else { u16::from_be_bytes(*c) };
        let mut out = String::new();
        for c in char::decode_utf16(data.as_chunks::<2>().0.iter().map(unit)) {
            match c {
                Ok(c) => out.push(c),
                Err(_) => return (out, true),
            }
        }
        (out.strip_prefix('\u{feff}').map(String::from).unwrap_or(out), data.len() % 2 == 1)
    };
    match data.get(..2) {
        Some(b"\xff\xfe" | b"<\0") => return Ok(utf16(true)),
        Some(b"\xfe\xff" | b"\0<") => return Ok(utf16(false)),
        _ => {}
    }
    let label = declared_encoding(&data[..data.len().min(256)]);
    match label.as_deref() {
        None | Some("utf-8" | "us-ascii") => {}
        Some("iso-8859-1") => return Ok((data.iter().map(|&b| b as char).collect(), false)),
        Some(l) => {
            let wrong = |m: &str| XmlErr::Parse(format!("{m}: line 1, column 30"));
            let enc = encoding_rs::Encoding::for_label(l.as_bytes()).ok_or_else(|| wrong("unknown encoding"))?;
            if enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE {
                return Err(wrong("encoding specified in XML declaration is incorrect"));
            }
            if enc != encoding_rs::UTF_8 {
                let (text, bad) = enc.decode_without_bom_handling(&data);
                return Ok((text.into_owned(), bad));
            }
        }
    }
    let skip = if data.starts_with(b"\xef\xbb\xbf") { 3 } else { 0 };
    let (mut text, bad) = match String::from_utf8(data) {
        Ok(s) => (s, false),
        Err(e) => {
            let good = e.utf8_error().valid_up_to();
            let mut data = e.into_bytes();
            data.truncate(good);
            (String::from_utf8(data).unwrap_or_default(), true)
        }
    };
    text.drain(..skip.min(text.len()));
    Ok((text, bad))
}

/// `encoding="…"` из объявления XML, строчными.
fn declared_encoding(head: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(head);
    let decl = head.trim_start_matches('\u{feff}').strip_prefix("<?xml")?;
    let decl = &decl[..decl.find("?>")?];
    let rest = decl[decl.find("encoding")? + 8..].trim_start().strip_prefix('=')?.trim_start();
    let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    Some(rest[1..].split(quote).next()?.to_ascii_lowercase())
}

type Attr = (String, String);

impl Xml {
    /// cut — данные обрезаны по пределу: дойдя до обрыва, разбор ответит `XmlErr::Cut`.
    pub fn new(data: Vec<u8>, cut: bool) -> Result<Xml, XmlErr> {
        let (s, bad) = decode(data)?;
        let tail = if cut { Tail::Cut } else if bad { Tail::BadByte } else { Tail::Eof };
        Ok(Xml { s, pos: 0, tail, stack: vec![], scopes: vec![], self_closed: false, root_seen: false })
    }

    fn fail(&self, message: &str, at: usize) -> XmlErr {
        let before = &self.s[..at.min(self.s.len())];
        let b = before.as_bytes();
        let breaks = (0..b.len()).filter(|&i| b[i] == b'\n' || (b[i] == b'\r' && b.get(i + 1) != Some(&b'\n')));
        let (lines, start) = breaks.fold((1, 0), |(n, _), i| (n + 1, i + 1));
        XmlErr::Parse(format!("{message}: line {lines}, column {}", before[start..].chars().count()))
    }

    /// Данные кончились посреди знака разметки, начатого в `at`.
    fn ended(&self, message: &str, at: usize) -> XmlErr {
        match self.tail {
            Tail::Eof => self.fail(message, at),
            Tail::Cut => XmlErr::Cut,
            Tail::BadByte => self.fail(INVALID, self.s.len()),
        }
    }

    /// Следующее событие; `None` — документ закончился правильно.
    pub fn next(&mut self) -> Result<Option<Ev>, XmlErr> {
        if std::mem::take(&mut self.self_closed) {
            return Ok(Some(self.close()));
        }
        loop {
            let at = self.pos;
            let rest = &self.s[at..];
            let Some(&first) = rest.as_bytes().first() else {
                if self.tail == Tail::Eof && self.stack.is_empty() && self.root_seen {
                    return Ok(None);
                }
                return Err(self.ended("no element found", at));
            };
            if first != b'<' {
                let end = rest.find('<').map_or(self.s.len(), |i| at + i);
                if self.stack.is_empty() {
                    if let Some(i) = rest[..end - at].bytes().position(|b| !is_ws(b)) {
                        return Err(self.outside(at + i));
                    }
                    self.pos = end;
                    continue;
                }
                let text = self.unescape(at, end, false)?;
                self.pos = end;
                return Ok(Some(Ev::Text(text)));
            }
            if let Some(body) = rest.strip_prefix("<!--") {
                let Some(i) = body.find("--") else { return Err(self.ended(UNCLOSED, at)) };
                match body.as_bytes().get(i + 2) {
                    Some(b'>') => self.pos = at + 4 + i + 3,
                    Some(_) => return Err(self.fail(INVALID, at + 4 + i + 2)),
                    None => return Err(self.ended(UNCLOSED, at)),
                }
                self.check_chars(at + 4, at + 4 + i)?;
                continue;
            }
            if let Some(body) = rest.strip_prefix("<?") {
                let Some(i) = rest.find("?>") else { return Err(self.ended(UNCLOSED, at)) };
                let target = &body[..name_len(body)];
                if target.is_empty() {
                    return Err(self.fail(INVALID, at + 2));
                }
                if target.eq_ignore_ascii_case("xml") && at != 0 {
                    return Err(self.fail("XML or text declaration not at start of entity", at));
                }
                self.pos = at + i + 2;
                continue;
            }
            if let Some(body) = rest.strip_prefix("<![CDATA[").filter(|_| !self.stack.is_empty()) {
                let Some(i) = body.find("]]>") else { return Err(self.ended("unclosed CDATA section", self.s.len())) };
                self.check_chars(at + 9, at + 9 + i)?;
                let text = body[..i].replace("\r\n", "\n").replace('\r', "\n");
                self.pos = at + 9 + i + 3;
                return Ok(Some(Ev::Text(text)));
            }
            if let Some(body) = rest.strip_prefix("<!") {
                if !self.stack.is_empty() {
                    return Err(self.fail(INVALID, at + 2));
                }
                if self.root_seen {
                    return Err(self.outside(at));
                }
                let doctype = body.starts_with("DOCTYPE");
                return Err(if doctype { XmlErr::Doctype } else { self.fail(INVALID, at + 2 + name_len(body)) });
            }
            if rest.starts_with("</") {
                return self.end_tag(at).map(Some);
            }
            if self.stack.is_empty() && self.root_seen {
                return Err(self.outside(at));
            }
            return self.start_tag(at).map(Some);
        }
    }

    fn outside(&self, at: usize) -> XmlErr {
        let word = name_len(&self.s[at..]);
        let gap = self.s.as_bytes().get(at + word).is_none_or(|&b| is_ws(b));
        match (self.root_seen, word > 0 && gap) {
            (true, _) => self.fail("junk after document element", at),
            (false, true) => self.fail("syntax error", at),
            (false, false) => self.fail(INVALID, at + word),
        }
    }

    fn close(&mut self) -> Ev {
        let depth = self.stack.len();
        while self.scopes.last().is_some_and(|s| s.0 >= depth) {
            self.scopes.pop();
        }
        let name = self.stack.pop().unwrap_or_default();
        Ev::End(name.rsplit(':').next().unwrap_or("").to_string())
    }

    fn end_tag(&mut self, at: usize) -> Result<Ev, XmlErr> {
        if self.stack.is_empty() {
            return Err(if self.root_seen { self.outside(at) } else { self.fail(INVALID, at + 1) });
        }
        let (from, rest) = (at + 2, &self.s[at + 2..]);
        let n = name_len(rest);
        if n == 0 && !rest.is_empty() {
            return Err(self.fail(INVALID, from));
        }
        let gap = rest[n..].bytes().take_while(|&b| is_ws(b)).count();
        match rest.as_bytes().get(n + gap) {
            None => return Err(self.ended(UNCLOSED, at)),
            Some(b'>') => {}
            Some(_) => return Err(self.fail(INVALID, from + n + gap)),
        }
        if self.stack.last().map(String::as_str) != Some(&rest[..n]) {
            return Err(self.fail("mismatched tag", from));
        }
        self.pos = from + n + gap + 1;
        Ok(self.close())
    }

    fn start_tag(&mut self, at: usize) -> Result<Ev, XmlErr> {
        let s = self.s.as_bytes();
        let n = name_len(&self.s[at + 1..]);
        if n == 0 {
            return Err(if at + 1 < s.len() { self.fail(INVALID, at + 1) } else { self.ended(UNCLOSED, at) });
        }
        let mut p = at + 1 + n;
        let mut attrs: Vec<(usize, Attr)> = vec![];
        let skip = |mut p: usize| {
            while p < s.len() && is_ws(s[p]) {
                p += 1;
            }
            p
        };
        let closed = loop {
            let next = skip(p);
            match s.get(next) {
                None => return Err(self.ended(UNCLOSED, at)),
                Some(b'>') => {
                    p = next + 1;
                    break false;
                }
                Some(b'/') => match s.get(next + 1) {
                    None => return Err(self.ended(UNCLOSED, at)),
                    Some(b'>') => {
                        p = next + 2;
                        break true;
                    }
                    Some(_) => return Err(self.fail(INVALID, next + 1)),
                },
                Some(_) => {}
            }
            let len = name_len(&self.s[next..]);
            if next == p || len == 0 {
                return Err(self.fail(INVALID, next));
            }
            let eq = skip(next + len);
            let open = skip(eq + 1);
            match (s.get(eq), s.get(open)) {
                (Some(b'='), Some(b'"' | b'\'')) => {}
                (None, _) | (Some(b'='), None) => return Err(self.ended(UNCLOSED, at)),
                (Some(b'='), _) => return Err(self.fail(INVALID, open)),
                _ => return Err(self.fail(INVALID, eq)),
            }
            let stop = s[open + 1..].iter().position(|&b| b == s[open] || b == b'<').map(|i| open + 1 + i);
            let Some(stop) = stop else { return Err(self.ended(UNCLOSED, at)) };
            if s[stop] == b'<' {
                return Err(self.fail(INVALID, stop));
            }
            let value = self.unescape(open + 1, stop, true)?;
            attrs.push((next, (self.s[next..next + len].to_string(), value)));
            p = stop + 1;
        };
        let name = self.s[at + 1..at + 1 + n].to_string();
        let attrs = self.resolve(at, &name, attrs)?;
        self.pos = p;
        self.root_seen = true;
        self.self_closed = closed;
        let local = name.rsplit(':').next().unwrap_or("").to_string();
        self.stack.push(name);
        Ok(Ev::Start(local, attrs))
    }

    /// Пространства имён: объявления xmlns запоминаются, префиксы имён раскрываются.
    fn resolve(&mut self, at: usize, name: &str, attrs: Vec<(usize, Attr)>) -> Result<Vec<Attr>, XmlErr> {
        let depth = self.stack.len() + 1;
        let mut out: Vec<Attr> = Vec::with_capacity(attrs.len());
        let mut plain = vec![];
        for (i, (from, (key, value))) in attrs.iter().enumerate() {
            if attrs[..i].iter().any(|(_, (k, _))| k == key) {
                return Err(self.fail("duplicate attribute", *from));
            }
            if key == "xmlns" {
                self.scopes.push((depth, String::new(), value.clone()));
            } else if let Some(prefix) = key.strip_prefix("xmlns:") {
                if value.is_empty() {
                    return Err(self.fail("must not undeclare prefix", at));
                }
                self.scopes.push((depth, prefix.to_string(), value.clone()));
            } else {
                plain.push((key, value));
            }
        }
        let uri = |prefix: &str| match prefix {
            "xml" => Some(XML_NS),
            _ => self.scopes.iter().rev().find(|s| s.1 == prefix).map(|s| s.2.as_str()),
        };
        let unbound = || self.fail("unbound prefix", at);
        if let Some((prefix, _)) = name.split_once(':') {
            uri(prefix).ok_or_else(unbound)?;
        }
        for (key, value) in plain {
            let key = match key.split_once(':') {
                Some((prefix, local)) => format!("{{{}}}{local}", uri(prefix).ok_or_else(unbound)?),
                None => key.clone(),
            };
            if out.iter().any(|(k, _)| *k == key) {
                return Err(self.fail("duplicate attribute", at));
            }
            out.push((key, value.clone()));
        }
        Ok(out)
    }

    fn check_chars(&self, from: usize, to: usize) -> Result<(), XmlErr> {
        self.s[from..to].find(bad_char).map_or(Ok(()), |i| Err(self.fail(INVALID, from + i)))
    }

    /// Текст или значение атрибута: переводы строк — «\n» (в атрибуте пробел), сущности раскрыты.
    fn unescape(&self, from: usize, to: usize, attr: bool) -> Result<String, XmlErr> {
        let raw = &self.s[from..to];
        // первая ошибка по тексту: сущность до неё разбирается раньше
        let bracket = raw.find("]]>").filter(|_| !attr).map(|i| i + 2);
        let wrong = bracket.into_iter().chain(raw.find(bad_char)).min();
        let mut out = String::with_capacity(raw.len());
        let mut i = 0;
        while let Some(k) = raw[i..].find(['&', '\r', '\n', '\t']).filter(|k| wrong.is_none_or(|w| i + k < w)) {
            out.push_str(&raw[i..i + k]);
            i += k;
            match raw.as_bytes()[i] {
                b'&' => {
                    let (c, len) = self.entity(from + i, to)?;
                    out.push(c);
                    i += len;
                }
                b => {
                    if b == b'\r' && raw[i + 1..].starts_with('\n') {
                        i += 1;
                    }
                    out.push(if attr { ' ' } else if b == b'\t' { '\t' } else { '\n' });
                    i += 1;
                }
            }
        }
        if let Some(w) = wrong {
            return Err(self.fail(INVALID, from + w));
        }
        out.push_str(&raw[i..]);
        Ok(out)
    }

    /// Сущность с позиции `at` -> знак и длина записи.
    fn entity(&self, at: usize, to: usize) -> Result<(char, usize), XmlErr> {
        let body = &self.s[at + 1..to];
        let number = body.strip_prefix('#').map(|d| match d.strip_prefix('x') {
            Some(h) => (h, 16, 2),
            None => (d, 10, 1),
        });
        let (len, skip) = match number {
            Some((d, radix, skip)) => (d.chars().take_while(|c| c.is_digit(radix)).count(), skip),
            None => (name_len(body), 0),
        };
        let end = skip + len;
        match body.as_bytes().get(end) {
            Some(b';') if len > 0 => {}
            None if to == self.s.len() => return Err(self.ended(UNCLOSED, at)),
            _ => return Err(self.fail(INVALID, at + 1 + end)),
        }
        let c = match number {
            Some((d, radix, _)) => {
                let ok = |c: &char| matches!(c, '\t' | '\n' | '\r' | ' '..='\u{fffd}' | '\u{10000}'..);
                let c = u32::from_str_radix(&d[..len], radix).ok().and_then(char::from_u32).filter(ok);
                c.ok_or_else(|| self.fail("reference to invalid character number", at))?
            }
            None => match &body[..end] {
                "lt" => '<',
                "gt" => '>',
                "amp" => '&',
                "quot" => '"',
                "apos" => '\'',
                _ => return Err(self.fail("undefined entity", at)),
            },
        };
        Ok((c, end + 2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(s: &str) -> Result<Vec<String>, XmlErr> {
        let mut x = Xml::new(s.as_bytes().to_vec(), false)?;
        let mut out = vec![];
        while let Some(e) = x.next()? {
            out.push(match e {
                Ev::Start(n, a) => format!("<{n}{}", a.iter().map(|(k, v)| format!(" {k}={v}")).collect::<String>()),
                Ev::End(n) => format!("/{n}"),
                Ev::Text(t) => t,
            });
        }
        Ok(out)
    }

    #[test]
    fn events() {
        let s = "<?xml version=\"1.0\"?>\n<!-- c --><w:p xmlns:w='u' w:a=\"1>2&#10;\r\n3\" b=''><w:t>A&amp;B\r\n</w:t><![CDATA[<x>]]><e/></w:p>\n";
        let want = ["<p {u}a=1>2\n 3 b=", "<t", "A&B\n", "/t", "<x>", "<e", "/e", "/p"];
        assert_eq!(all(s).unwrap(), want);
    }

    /// Ошибки и позиции сняты с ElementTree (expat 2.7.1).
    #[test]
    fn errors_like_expat() {
        for (s, want) in [
            ("", "no element found: line 1, column 0"),
            ("<a>", "no element found: line 1, column 3"),
            ("<a>\n<b></a>", "mismatched tag: line 2, column 5"),
            ("<a>\nя<b", "unclosed token: line 2, column 1"),
            ("<a/><b/>", "junk after document element: line 1, column 4"),
            ("<a/> x", "junk after document element: line 1, column 5"),
            ("x<a/>", "not well-formed (invalid token): line 1, column 1"),
            ("x y<a/>", "syntax error: line 1, column 0"),
            ("</a>", "not well-formed (invalid token): line 1, column 1"),
            ("<a>\r\n\rя</b>", "mismatched tag: line 3, column 3"),
            ("<!X><a/>", "not well-formed (invalid token): line 1, column 3"),
            ("<a>&amp</a>", "not well-formed (invalid token): line 1, column 7"),
            ("<a>&nbsp;</a>", "undefined entity: line 1, column 3"),
            ("<a>& b</a>", "not well-formed (invalid token): line 1, column 4"),
            ("<a>&#0;</a>", "reference to invalid character number: line 1, column 3"),
            ("<a b='1' b='2'/>", "duplicate attribute: line 1, column 9"),
            ("<a b='1'c='2'/>", "not well-formed (invalid token): line 1, column 8"),
            ("<a b=1/>", "not well-formed (invalid token): line 1, column 5"),
            ("<a b='<'/>", "not well-formed (invalid token): line 1, column 6"),
            ("<w:a/>", "unbound prefix: line 1, column 0"),
            ("<a>\n <w:b/></a>", "unbound prefix: line 2, column 1"),
            ("<a>x]]>y</a>", "not well-formed (invalid token): line 1, column 6"),
            ("<a>&x;\u{1}</a>", "undefined entity: line 1, column 3"),
            ("<a></ a>", "not well-formed (invalid token): line 1, column 5"),
            ("<a>\u{1}</a>", "not well-formed (invalid token): line 1, column 3"),
            ("<a><!-- -- --></a>", "not well-formed (invalid token): line 1, column 10"),
            ("<a><![CDATA[x</a>", "unclosed CDATA section: line 1, column 17"),
            (" <?xml version='1.0'?><a/>", "XML or text declaration not at start of entity: line 1, column 1"),
            ("< a/>", "not well-formed (invalid token): line 1, column 1"),
        ] {
            assert_eq!(all(s), Err(XmlErr::Parse(want.into())), "{s:?}");
        }
        assert_eq!(all("<!DOCTYPE a [<!ENTITY x 'y'>]><a>&x;</a>"), Err(XmlErr::Doctype));
    }

    #[test]
    fn encodings_and_cut() {
        let utf16: Vec<u8> = "\u{feff}<a>Привет</a>".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut x = Xml::new(utf16, false).unwrap();
        x.next().unwrap();
        assert_eq!(x.next(), Ok(Some(Ev::Text("Привет".into()))));
        let doctype: Vec<u8> = "\u{feff}<!DOCTYPE a><a/>".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(Xml::new(doctype, false).unwrap().next(), Err(XmlErr::Doctype));
        let mut x = Xml::new(b"<?xml version='1.0' encoding='windows-1251'?><a>\xcf</a>".to_vec(), false).unwrap();
        x.next().unwrap();
        assert_eq!(x.next(), Ok(Some(Ev::Text("П".into()))));
        let mut x = Xml::new(b"<a>\xff</a>".to_vec(), false).unwrap();
        x.next().unwrap();
        assert_eq!(x.next(), Err(XmlErr::Parse(format!("{INVALID}: line 1, column 3"))));
        let mut x = Xml::new(b"<a><b".to_vec(), true).unwrap();
        x.next().unwrap();
        assert_eq!(x.next(), Err(XmlErr::Cut));
    }
}
