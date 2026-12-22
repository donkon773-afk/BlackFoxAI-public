//! Схемы графики без C-библиотек: разбор и запись XML как у `xml.etree.ElementTree` (expat), очистка mxGraph,
//! простой язык «A[Начало] --> B[Результат]», безопасное SVG-превью, импорт drawio/SVG/PNG и экспорт.
//! Python: hub_graphics.py (`xml_root`, `diagram_xml`, `clean_diagram`, `preview_svg`, `png_check`,
//! `import_diagram`, `inflate`) и `Graphics.call` (export).

use std::io::Read;

use serde_json::Value;

use crate::graphics::{gerr, MAX_XML};
use crate::maps::{AppErr, Res};

// ---- дерево и разбор ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct El {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub text: Option<String>,
    pub tail: Option<String>,
    pub children: Vec<El>,
}

impl El {
    pub fn new(tag: &str, attrs: &[(&str, &str)]) -> El {
        El {
            tag: tag.into(),
            attrs: attrs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }
    pub fn set(&mut self, k: &str, v: &str) {
        match self.attrs.iter_mut().find(|(n, _)| n == k) {
            Some(a) => a.1 = v.into(),
            None => self.attrs.push((k.into(), v.into())),
        }
    }
    pub fn find(&self, tag: &str) -> Option<&El> {
        self.children.iter().find(|c| c.tag == tag)
    }
    fn count(&self) -> usize {
        1 + self.children.iter().map(El::count).sum::<usize>()
    }
}

struct ParseError;

fn is_name_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == ':' || (c as u32) > 0x7f
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-' || c == '.' || c == '\u{b7}'
}

fn xml_char(c: char) -> bool {
    matches!(c as u32, 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF)
}

struct P<'a> {
    s: &'a str,
    i: usize,
}

impl P<'_> {
    fn rest(&self) -> &str {
        &self.s[self.i..]
    }
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += c.len_utf8();
        Some(c)
    }
    fn eat(&mut self, t: &str) -> bool {
        if self.rest().starts_with(t) {
            self.i += t.len();
            true
        } else {
            false
        }
    }
    fn ws(&mut self) -> bool {
        let start = self.i;
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.i += 1;
        }
        self.i > start
    }
    fn name(&mut self) -> Result<String, ParseError> {
        let start = self.i;
        match self.peek() {
            Some(c) if is_name_start(c) => {
                self.bump();
            }
            _ => return Err(ParseError),
        }
        while self.peek().is_some_and(is_name_char) {
            self.bump();
        }
        Ok(self.s[start..self.i].to_string())
    }
    fn until(&mut self, end: &str) -> Result<&str, ParseError> {
        let pos = self.rest().find(end).ok_or(ParseError)?;
        let out = &self.s[self.i..self.i + pos];
        self.i += pos + end.len();
        Ok(out)
    }
    /// Ссылка после '&'.
    fn reference(&mut self) -> Result<char, ParseError> {
        let body = self.until(";")?;
        let c = if let Some(hex) = body.strip_prefix("#x") {
            u32::from_str_radix(hex, 16)
                .ok()
                .filter(|_| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(char::from_u32)
        } else if let Some(dec) = body.strip_prefix('#') {
            dec.parse::<u32>()
                .ok()
                .filter(|_| !dec.is_empty() && dec.bytes().all(|b| b.is_ascii_digit()))
                .and_then(char::from_u32)
        } else {
            match body {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => None,
            }
        };
        c.filter(|c| xml_char(*c)).ok_or(ParseError)
    }
    fn misc(&mut self) -> Result<(), ParseError> {
        loop {
            self.ws();
            if self.eat("<!--") {
                self.until("-->")?;
            } else if self.rest().starts_with("<?") {
                self.i += 2;
                self.until("?>")?;
            } else {
                return Ok(());
            }
        }
    }
}

struct Open {
    el: El,
    ns: Vec<(String, String)>,
}

fn qualify(
    name: &str,
    scopes: &[Vec<(String, String)>],
    element: bool,
) -> Result<String, ParseError> {
    let lookup = |p: &str| -> Option<String> {
        if p == "xml" {
            return Some("http://www.w3.org/XML/1998/namespace".into());
        }
        scopes
            .iter()
            .rev()
            .flat_map(|s| s.iter().rev())
            .find(|(k, _)| k == p)
            .map(|(_, v)| v.clone())
    };
    match name.split_once(':') {
        Some((p, local)) => {
            if p.is_empty() || local.is_empty() || local.contains(':') {
                return Err(ParseError);
            }
            match lookup(p) {
                Some(uri) if !uri.is_empty() => Ok(format!("{{{uri}}}{local}")),
                _ => Err(ParseError),
            }
        }
        None if element => match lookup("") {
            Some(uri) if !uri.is_empty() => Ok(format!("{{{uri}}}{name}")),
            _ => Ok(name.to_string()),
        },
        None => Ok(name.to_string()),
    }
}

fn push_text(stack: &mut [Open], root_done: bool, text: &str) -> Result<(), ParseError> {
    if text.is_empty() {
        return Ok(());
    }
    let Some(top) = stack.last_mut() else {
        // вне корня допустимы только пробелы
        if root_done || !text.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r')) {
            return Err(ParseError);
        }
        return Ok(());
    };
    let slot = match top.el.children.last_mut() {
        Some(child) => &mut child.tail,
        None => &mut top.el.text,
    };
    slot.get_or_insert_with(String::new).push_str(text);
    Ok(())
}

/// `ET.fromstring(text)`: разбор без DTD и внешних сущностей, с пространствами имён как у ElementTree.
fn parse(s: &str) -> Result<El, ParseError> {
    let s = s.strip_prefix('\u{feff}').unwrap_or(s);
    if s.chars().any(|c| !xml_char(c)) {
        return Err(ParseError);
    }
    let mut p = P { s, i: 0 };
    if p.rest().starts_with("<?xml") {
        p.until("?>")?;
    }
    p.misc()?;
    let mut stack: Vec<Open> = vec![];
    let mut root: Option<El> = None;
    let mut text = String::new();
    loop {
        if p.i >= s.len() {
            break;
        }
        if root.is_some() {
            p.misc()?;
            if p.i >= s.len() {
                break;
            }
            return Err(ParseError);
        }
        if p.eat("<!--") {
            p.until("-->")?;
            continue;
        }
        if p.eat("<![CDATA[") {
            if stack.is_empty() {
                return Err(ParseError);
            }
            let body = p.until("]]>")?;
            text.push_str(&body.replace("\r\n", "\n").replace('\r', "\n"));
            continue;
        }
        if p.rest().starts_with("<?") {
            p.i += 2;
            p.until("?>")?;
            continue;
        }
        if p.rest().starts_with("<!") {
            return Err(ParseError);
        }
        if p.eat("</") {
            push_text(&mut stack, false, &std::mem::take(&mut text))?;
            let name = p.name()?;
            p.ws();
            if !p.eat(">") {
                return Err(ParseError);
            }
            let open = stack.pop().ok_or(ParseError)?;
            let scopes: Vec<Vec<(String, String)>> = stack
                .iter()
                .map(|o| o.ns.clone())
                .chain(std::iter::once(open.ns.clone()))
                .collect();
            if qualify(&name, &scopes, true)? != open.el.tag {
                return Err(ParseError);
            }
            match stack.last_mut() {
                Some(parent) => parent.el.children.push(open.el),
                None => root = Some(open.el),
            }
            continue;
        }
        if p.eat("<") {
            push_text(&mut stack, false, &std::mem::take(&mut text))?;
            let name = p.name()?;
            let mut raw_attrs: Vec<(String, String)> = vec![];
            let empty;
            loop {
                let had_ws = p.ws();
                if p.eat("/>") {
                    empty = true;
                    break;
                }
                if p.eat(">") {
                    empty = false;
                    break;
                }
                if !had_ws {
                    return Err(ParseError);
                }
                let an = p.name()?;
                p.ws();
                if !p.eat("=") {
                    return Err(ParseError);
                }
                p.ws();
                let q = p.bump().ok_or(ParseError)?;
                if q != '"' && q != '\'' {
                    return Err(ParseError);
                }
                let mut val = String::new();
                loop {
                    match p.bump().ok_or(ParseError)? {
                        c if c == q => break,
                        '<' => return Err(ParseError),
                        '&' => val.push(p.reference()?),
                        '\r' => {
                            p.eat("\n");
                            val.push(' ');
                        }
                        '\n' | '\t' => val.push(' '),
                        c => val.push(c),
                    }
                }
                if raw_attrs.iter().any(|(k, _)| *k == an) {
                    return Err(ParseError);
                }
                raw_attrs.push((an, val));
            }
            let mut ns = vec![];
            let mut plain = vec![];
            for (k, v) in raw_attrs {
                if k == "xmlns" {
                    ns.push((String::new(), v));
                } else if let Some(pfx) = k.strip_prefix("xmlns:") {
                    if v.is_empty() {
                        return Err(ParseError);
                    }
                    ns.push((pfx.to_string(), v));
                } else {
                    plain.push((k, v));
                }
            }
            let scopes: Vec<Vec<(String, String)>> = stack
                .iter()
                .map(|o| o.ns.clone())
                .chain(std::iter::once(ns.clone()))
                .collect();
            let tag = qualify(&name, &scopes, true)?;
            let mut attrs: Vec<(String, String)> = vec![];
            for (k, v) in plain {
                let q = qualify(&k, &scopes, false)?;
                if attrs.iter().any(|(n, _)| *n == q) {
                    return Err(ParseError);
                }
                attrs.push((q, v));
            }
            let el = El {
                tag,
                attrs,
                ..Default::default()
            };
            if empty {
                match stack.last_mut() {
                    Some(parent) => parent.el.children.push(el),
                    None => root = Some(el),
                }
            } else {
                stack.push(Open { el, ns });
            }
            continue;
        }
        // текст
        match p.bump().ok_or(ParseError)? {
            '&' => {
                if stack.is_empty() {
                    return Err(ParseError);
                }
                text.push(p.reference()?);
            }
            '\r' => {
                p.eat("\n");
                text.push('\n');
            }
            c => {
                if stack.is_empty() && !matches!(c, ' ' | '\t' | '\n') {
                    return Err(ParseError);
                }
                if !stack.is_empty() {
                    text.push(c);
                }
            }
        }
    }
    if !stack.is_empty() {
        return Err(ParseError);
    }
    root.ok_or(ParseError)
}

// ---- запись -----------------------------------------------------------------------------------------------------

fn escape_cdata(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_attrib(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            '\n' => out.push_str("&#10;"),
            '\t' => out.push_str("&#09;"),
            c => out.push(c),
        }
    }
    out
}

const NAMESPACE_MAP: [(&str, &str); 7] = [
    ("http://www.w3.org/XML/1998/namespace", "xml"),
    ("http://www.w3.org/1999/xhtml", "html"),
    ("http://www.w3.org/1999/02/22-rdf-syntax-ns#", "rdf"),
    ("http://schemas.xmlsoap.org/wsdl/", "wsdl"),
    ("http://www.w3.org/2001/XMLSchema", "xs"),
    ("http://www.w3.org/2001/XMLSchema-instance", "xsi"),
    ("http://purl.org/dc/elements/1.1/", "dc"),
];

fn collect_ns(el: &El, ns: &mut Vec<(String, String)>) {
    let mut add = |q: &str| {
        if let Some(rest) = q.strip_prefix('{') {
            let uri = rest.rsplit_once('}').map(|x| x.0).unwrap_or("");
            if ns.iter().any(|(u, _)| u == uri) {
                return;
            }
            let prefix = NAMESPACE_MAP
                .iter()
                .find(|(u, _)| *u == uri)
                .map(|(_, p)| p.to_string())
                .unwrap_or_else(|| format!("ns{}", ns.len()));
            if prefix != "xml" {
                ns.push((uri.to_string(), prefix));
            }
        }
    };
    add(&el.tag);
    for (k, _) in &el.attrs {
        add(k);
    }
    for c in &el.children {
        collect_ns(c, ns);
    }
}

fn qname(q: &str, ns: &[(String, String)]) -> String {
    match q.strip_prefix('{').and_then(|r| r.rsplit_once('}')) {
        Some((uri, local)) => {
            let prefix = if uri == "http://www.w3.org/XML/1998/namespace" {
                "xml".to_string()
            } else {
                ns.iter()
                    .find(|(u, _)| u == uri)
                    .map(|(_, p)| p.clone())
                    .unwrap_or_default()
            };
            format!("{prefix}:{local}")
        }
        None => q.to_string(),
    }
}

fn write(el: &El, ns: &[(String, String)], root: bool, out: &mut String) {
    let tag = qname(&el.tag, ns);
    out.push('<');
    out.push_str(&tag);
    if root {
        let mut sorted: Vec<&(String, String)> = ns.iter().collect();
        sorted.sort_by(|a, b| a.1.cmp(&b.1));
        for (uri, prefix) in sorted {
            out.push_str(&format!(" xmlns:{prefix}=\"{}\"", escape_attrib(uri)));
        }
    }
    for (k, v) in &el.attrs {
        out.push_str(&format!(" {}=\"{}\"", qname(k, ns), escape_attrib(v)));
    }
    let text = el.text.as_deref().filter(|t| !t.is_empty());
    if text.is_some() || !el.children.is_empty() {
        out.push('>');
        if let Some(t) = text {
            out.push_str(&escape_cdata(t));
        }
        for c in &el.children {
            write(c, ns, false, out);
        }
        out.push_str(&format!("</{tag}>"));
    } else {
        out.push_str(" />");
    }
    if let Some(t) = el.tail.as_deref() {
        out.push_str(&escape_cdata(t));
    }
}

/// `ET.tostring(el, encoding='unicode')`.
pub fn tostring(el: &El) -> String {
    let mut ns = vec![];
    collect_ns(el, &mut ns);
    let mut out = String::new();
    write(el, &ns, true, &mut out);
    out
}

// ---- hub_graphics ---------------------------------------------------------------------------------------------

/// `xml_root(text)`.
pub fn xml_root(text: &Value) -> Res<El> {
    let Some(t) = text.as_str() else {
        return Err(gerr(
            "XML слишком велик или содержит запрещённые объявления",
        ));
    };
    xml_root_str(t)
}

fn xml_root_str(t: &str) -> Res<El> {
    let up = t.to_uppercase();
    if t.len() > MAX_XML || up.contains("<!DOCTYPE") || up.contains("<!ENTITY") {
        return Err(gerr(
            "XML слишком велик или содержит запрещённые объявления",
        ));
    }
    parse(t).map_err(|_| gerr("Не удалось прочитать XML схемы"))
}

fn label(s: &str) -> Res<String> {
    if s.chars().count() > 200 || s.chars().any(|c| (c as u32) < 32) {
        return Err(gerr(
            "Название: до 200 букв и знаков без управляющих символов",
        ));
    }
    Ok(s.to_string())
}

/// `float(text)` Python для размеров узла.
fn py_float(s: &str) -> Option<f64> {
    let t = s.trim_matches(|c: char| c.is_whitespace());
    if t.is_empty() || t.contains('_') {
        return None;
    }
    let low = t.to_ascii_lowercase();
    let body = low.trim_start_matches(['+', '-']);
    if matches!(body, "inf" | "infinity" | "nan") {
        return t.parse::<f64>().ok().or(Some(f64::NAN));
    }
    if !t
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'))
    {
        return None;
    }
    t.parse::<f64>().ok()
}

fn repr(v: f64) -> String {
    bf_proto::pyjson::py_float_repr(v)
}

const STYLE_KEYS: [&str; 18] = [
    "rounded",
    "shape",
    "fillColor",
    "strokeColor",
    "fontColor",
    "fontSize",
    "fontStyle",
    "align",
    "verticalAlign",
    "endArrow",
    "startArrow",
    "edgeStyle",
    "orthogonalLoop",
    "jettySize",
    "whiteSpace",
    "strokeWidth",
    "dashed",
    "ellipse",
];

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// raw deflate (`zlib.decompressobj(-15)`) с пределом MAX_XML, конец потока и ничего лишнего после него.
fn inflate(data: &[u8]) -> Res<Vec<u8>> {
    let err = || gerr("Схема сжата неверно или слишком велика");
    let mut d = flate2::Decompress::new(false);
    let mut out = Vec::with_capacity(64 * 1024);
    loop {
        if out.len() == out.capacity() {
            out.reserve(64 * 1024);
        }
        let before = (d.total_in(), d.total_out());
        let st = d
            .decompress_vec(
                &data[d.total_in() as usize..],
                &mut out,
                flate2::FlushDecompress::None,
            )
            .map_err(|_| err())?;
        if out.len() > MAX_XML {
            return Err(err());
        }
        if st == flate2::Status::StreamEnd {
            if (d.total_in() as usize) != data.len() {
                return Err(err());
            }
            return Ok(out);
        }
        if (d.total_in(), d.total_out()) == before {
            return Err(err());
        }
    }
}

fn b64_strict(s: &str) -> Option<Vec<u8>> {
    use base64::engine::{
        general_purpose::GeneralPurpose, DecodePaddingMode, GeneralPurposeConfig,
    };
    use base64::Engine as _;
    const E: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
    );
    E.decode(s).ok()
}

fn unquote(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// `clean_diagram(text)`: только обычные узлы и стрелки mxCell без HTML, ссылок и изображений.
pub fn clean_diagram(text: &Value) -> Res<String> {
    let mut source = xml_root(text)?;
    if source.tag == "mxfile" {
        let diagrams: Vec<&El> = source
            .children
            .iter()
            .filter(|c| c.tag == "diagram")
            .collect();
        if diagrams.len() != 1 {
            return Err(gerr("Импортируйте одну страницу схемы за раз"));
        }
        source = diagrams[0].clone();
    }
    if source.tag == "diagram" {
        source = match source.find("mxGraphModel") {
            Some(m) => m.clone(),
            None => {
                let corrupt = || gerr("Повреждённая сжатая схема");
                let raw = b64_strict(source.text.as_deref().unwrap_or("")).ok_or_else(corrupt)?;
                let xml = inflate(&raw).map_err(|_| corrupt())?;
                let xml = String::from_utf8(xml).map_err(|_| corrupt())?;
                xml_root_str(&unquote(&xml)).map_err(|_| corrupt())?
            }
        };
    }
    let root = source.find("root");
    let bad = source.tag != "mxGraphModel"
        || root.is_none_or(|r| r.children.len() > 1000)
        || source.count() > 8000;
    if bad {
        return Err(gerr("Нужен mxGraph XML: не более 1000 ячеек"));
    }
    let mut out = El::new("mxGraphModel", &[]);
    let mut target = El::new("root", &[]);
    let mut ids: Vec<String> = vec![];
    for cell in &root.unwrap().children {
        if cell.tag != "mxCell" {
            return Err(gerr(
                "Поддерживаются обычные узлы и стрелки mxCell без HTML, ссылок и изображений",
            ));
        }
        let ident = cell.get("id").unwrap_or("");
        let n = ident.chars().count();
        if !(1..=100).contains(&n)
            || !ident.chars().all(|c| is_word(c) || c == '.' || c == '-')
            || ids.iter().any(|i| i == ident)
        {
            return Err(gerr("Неверный или повторный номер узла"));
        }
        ids.push(ident.to_string());
        let mut attrs = vec![("id".to_string(), ident.to_string())];
        for key in ["parent", "source", "target", "vertex", "edge"] {
            if let Some(v) = cell.get(key) {
                attrs.push((key.into(), v.into()));
            }
        }
        attrs.push(("value".into(), label(cell.get("value").unwrap_or(""))?));
        let mut styles: Vec<String> = vec![];
        for part in cell.get("style").unwrap_or("").split(';') {
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            let vn = v.chars().count();
            if STYLE_KEYS.contains(&k)
                && (1..=80).contains(&vn)
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '#' | '_' | '.' | ' ' | '-'))
            {
                styles.push(format!("{k}={v}"));
            }
        }
        styles.push("html=0".into());
        attrs.push(("style".into(), format!("{};", styles.join(";"))));
        let mut new = El {
            tag: "mxCell".into(),
            attrs,
            ..Default::default()
        };
        if let Some(geometry) = cell.find("mxGeometry") {
            let mut values = vec![("as".to_string(), "geometry".to_string())];
            for key in ["x", "y", "width", "height", "relative"] {
                if let Some(v) = geometry.get(key) {
                    let lo = if key == "width" || key == "height" {
                        0.0
                    } else {
                        -10000.0
                    };
                    let f = py_float(v)
                        .filter(|f| f.is_finite() && lo <= *f && *f <= 10000.0)
                        .ok_or_else(|| gerr("Неверный размер узла"))?;
                    values.push((key.into(), repr(f)));
                }
            }
            new.children.push(El {
                tag: "mxGeometry".into(),
                attrs: values,
                ..Default::default()
            });
        }
        target.children.push(new);
    }
    if !ids.iter().any(|i| i == "0") || !ids.iter().any(|i| i == "1") {
        return Err(gerr("В схеме должны быть служебные ячейки 0 и 1"));
    }
    for cell in &target.children {
        for k in ["parent", "source", "target"] {
            if let Some(v) = cell.get(k) {
                if !ids.iter().any(|i| i == v) {
                    return Err(gerr("Стрелка или узел ссылается на отсутствующую ячейку"));
                }
            }
        }
    }
    out.children.push(target);
    Ok(tostring(&out))
}

/// Узел простого языка: `([A-Za-zА-Яа-яЁё_][\w-]{0,63})(?:\[([^\[\]\r\n]{1,200})\])?`.
fn parse_node(s: &str) -> Option<(String, Option<String>)> {
    let s = s.trim();
    let (key, title) = match s.find('[') {
        Some(i) => {
            let t = s[i + 1..].strip_suffix(']')?;
            let n = t.chars().count();
            if !(1..=200).contains(&n) || t.contains(['[', ']', '\r', '\n']) {
                return None;
            }
            (&s[..i], Some(t.to_string()))
        }
        None => (s, None),
    };
    let mut ch = key.chars();
    let first = ch.next()?;
    let first_ok = first.is_ascii_alphabetic()
        || first == '_'
        || ('А'..='я').contains(&first)
        || first == 'Ё'
        || first == 'ё';
    if !first_ok || key.chars().count() > 64 || !ch.all(|c| is_word(c) || c == '-') {
        return None;
    }
    Some((key.to_string(), title))
}

/// `re.split(r'\s*(?:-->|->)\s*', line)`.
fn split_arrows(line: &str) -> Vec<&str> {
    let mut parts = vec![];
    let b = line.as_bytes();
    let (mut start, mut i) = (0, 0);
    while i < b.len() {
        let mut j = i;
        while j < b.len() && (b[j] as char).is_ascii_whitespace() {
            j += 1;
        }
        let arrow = if line[j..].starts_with("-->") {
            3
        } else if line[j..].starts_with("->") {
            2
        } else {
            0
        };
        if arrow == 0 {
            i += 1;
            while i < b.len() && !line.is_char_boundary(i) {
                i += 1;
            }
            continue;
        }
        let mut k = j + arrow;
        while k < b.len() && (b[k] as char).is_ascii_whitespace() {
            k += 1;
        }
        parts.push(&line[start..i]);
        start = k;
        i = k;
    }
    parts.push(&line[start..]);
    parts
}

/// `diagram_xml(text)`: mxGraph XML или строки `A[Начало] --> B[Результат]`.
pub fn diagram_xml(text: &Value) -> Res<String> {
    let Some(t) = text.as_str().filter(|t| t.chars().count() <= 100000) else {
        return Err(gerr("Текст схемы слишком велик"));
    };
    if t.trim_start().starts_with('<') {
        return clean_diagram(text);
    }
    let mut nodes: Vec<(String, String)> = vec![];
    let mut edges: Vec<(String, String)> = vec![];
    for line in t.split(['\n', ';']) {
        let line = line.trim();
        if line.is_empty()
            || matches!(
                line,
                "graph LR" | "graph TD" | "flowchart LR" | "flowchart TD"
            )
        {
            continue;
        }
        let mut ids = vec![];
        for part in split_arrows(line) {
            let Some((key, title)) = parse_node(part) else {
                return Err(gerr("Пример строки схемы: A[Начало] --> B[Результат]"));
            };
            match nodes.iter_mut().find(|(k, _)| *k == key) {
                Some(n) => {
                    if let Some(t) = title {
                        n.1 = t;
                    }
                }
                None => nodes.push((key.clone(), title.unwrap_or_else(|| key.clone()))),
            }
            ids.push(key);
        }
        for w in ids.windows(2) {
            edges.push((w[0].clone(), w[1].clone()));
        }
        if nodes.len() > 200 || edges.len() > 400 {
            return Err(gerr("Предел схемы: 200 узлов и 400 стрелок"));
        }
    }
    if nodes.is_empty() {
        return Err(gerr("Добавьте хотя бы один узел"));
    }
    let mut root = El::new("root", &[]);
    root.children.push(El::new("mxCell", &[("id", "0")]));
    root.children
        .push(El::new("mxCell", &[("id", "1"), ("parent", "0")]));
    for (i, (key, title)) in nodes.iter().enumerate() {
        let title = label(title)?;
        let mut cell = El::new(
            "mxCell",
            &[
                ("id", key),
                ("value", &title),
                ("vertex", "1"),
                ("parent", "1"),
                ("style", "rounded=1;html=0;"),
            ],
        );
        let (x, y) = (
            (40 + i % 4 * 220).to_string(),
            (40 + i / 4 * 120).to_string(),
        );
        cell.children.push(El::new(
            "mxGeometry",
            &[
                ("x", &x),
                ("y", &y),
                ("width", "180"),
                ("height", "60"),
                ("as", "geometry"),
            ],
        ));
        root.children.push(cell);
    }
    for (i, (source, target)) in edges.iter().enumerate() {
        let mut edge_id = format!("edge_{i}");
        while nodes.iter().any(|(k, _)| *k == edge_id) {
            edge_id = format!("_{edge_id}");
        }
        let mut cell = El::new(
            "mxCell",
            &[
                ("id", &edge_id),
                ("edge", "1"),
                ("source", source),
                ("target", target),
                ("parent", "1"),
                ("style", "endArrow=classic;html=0;"),
            ],
        );
        cell.children.push(El::new(
            "mxGeometry",
            &[("relative", "1"), ("as", "geometry")],
        ));
        root.children.push(cell);
    }
    let mut model = El::new("mxGraphModel", &[]);
    model.children.push(root);
    clean_diagram(&Value::String(tostring(&model)))
}

/// Число Python: целое по умолчанию (пустая схема) или дробное (`str(float)`).
#[derive(Clone, Copy)]
enum Num {
    I(i64),
    F(f64),
}

impl Num {
    fn f(self) -> f64 {
        match self {
            Num::I(i) => i as f64,
            Num::F(f) => f,
        }
    }
    fn s(self) -> String {
        match self {
            Num::I(i) => i.to_string(),
            Num::F(f) => repr(f),
        }
    }
}

/// `preview_svg(xml)`: безопасное превью базовых узлов и стрелок.
pub fn preview_svg(xml: &str) -> Res<String> {
    let model = xml_root_str(xml)?;
    let cells = &model
        .find("root")
        .ok_or(AppErr::other("TypeError"))?
        .children;
    let mut pos: Vec<(String, [f64; 4], &El)> = vec![];
    for c in cells {
        if c.get("vertex") != Some("1") {
            continue;
        }
        let Some(g) = c.find("mxGeometry") else {
            continue;
        };
        let id = c.get("id").unwrap_or("None").to_string();
        let mut p = [0.0; 4];
        for (i, (a, d)) in [("x", "0"), ("y", "0"), ("width", "180"), ("height", "60")]
            .iter()
            .enumerate()
        {
            p[i] = py_float(g.get(a).unwrap_or(d)).ok_or(AppErr::other("ValueError"))?;
        }
        match pos.iter_mut().find(|(k, _, _)| *k == id) {
            Some(e) => {
                e.1 = p;
                e.2 = c;
            }
            None => pos.push((id, p, c)),
        }
    }
    let empty = pos.is_empty();
    let agg = |f: &dyn Fn(&[f64; 4]) -> f64, max: bool, default: i64| -> Num {
        if empty {
            return Num::I(default);
        }
        let it = pos.iter().map(|(_, p, _)| f(p));
        Num::F(if max {
            it.fold(f64::NEG_INFINITY, f64::max)
        } else {
            it.fold(f64::INFINITY, f64::min)
        })
    };
    let sub = |a: Num, b: i64| match a {
        Num::I(i) => Num::I(i - b),
        Num::F(x) => Num::F(x - b as f64),
    };
    let minx = sub(agg(&|p| p[0], false, 0), 40);
    let miny = sub(agg(&|p| p[1], false, 0), 40);
    let span = |m: Num, lo: Num| match (m, lo) {
        (Num::I(a), Num::I(b)) => Num::I(a - b + 40),
        (a, b) => Num::F(a.f() - b.f() + 40.0),
    };
    let width = span(agg(&|p| p[0] + p[2], true, 400), minx);
    let height = span(agg(&|p| p[1] + p[3], true, 200), miny);
    let scale = 1f64.min(3840.0 / width.f()).min(2160.0 / height.f());
    let w_attr = 1i64.max((width.f() * scale) as i64).to_string();
    let h_attr = 1i64.max((height.f() * scale) as i64).to_string();
    let view = format!("{} {} {} {}", minx.s(), miny.s(), width.s(), height.s());
    let mut svg = El::new(
        "svg",
        &[
            ("xmlns", "http://www.w3.org/2000/svg"),
            ("viewBox", &view),
            ("width", &w_attr),
            ("height", &h_attr),
        ],
    );
    let find = |id: Option<&str>| {
        id.and_then(|i| pos.iter().find(|(k, _, _)| k == i))
            .map(|e| e.1)
    };
    for cell in cells {
        let (Some(a), Some(b)) = (find(cell.get("source")), find(cell.get("target"))) else {
            continue;
        };
        let (x1, y1, x2, y2) = (
            a[0] + a[2] / 2.0,
            a[1] + a[3] / 2.0,
            b[0] + b[2] / 2.0,
            b[1] + b[3] / 2.0,
        );
        let d = format!("M {} {} L {} {}", repr(x1), repr(y1), repr(x2), repr(y2));
        svg.children.push(El::new(
            "path",
            &[
                ("d", &d),
                ("stroke", "#556677"),
                ("fill", "none"),
                ("stroke-width", "2"),
            ],
        ));
        let angle = (y2 - y1).atan2(x2 - x1);
        let pts = [
            (x2, y2),
            (
                x2 - 12.0 * (angle - 0.4).cos(),
                y2 - 12.0 * (angle - 0.4).sin(),
            ),
            (
                x2 - 12.0 * (angle + 0.4).cos(),
                y2 - 12.0 * (angle + 0.4).sin(),
            ),
        ];
        let points = pts
            .iter()
            .map(|(x, y)| format!("{},{}", repr(*x), repr(*y)))
            .collect::<Vec<_>>()
            .join(" ");
        svg.children.push(El::new(
            "polygon",
            &[("points", &points), ("fill", "#556677")],
        ));
    }
    for (_, p, cell) in &pos {
        let [x, y, w, h] = *p;
        svg.children.push(El::new(
            "rect",
            &[
                ("x", &repr(x)),
                ("y", &repr(y)),
                ("width", &repr(w)),
                ("height", &repr(h)),
                ("rx", "12"),
                ("fill", "#e8f3ff"),
                ("stroke", "#345"),
            ],
        ));
        let mut t = El::new(
            "text",
            &[
                ("x", &repr(x + w / 2.0)),
                ("y", &repr(y + h / 2.0)),
                ("fill", "#123"),
                ("text-anchor", "middle"),
                ("font-size", "16"),
            ],
        );
        t.text = Some(cell.get("value").unwrap_or("").to_string());
        svg.children.push(t);
    }
    Ok(tostring(&svg))
}

/// `png_check(raw)`: PNG до 24 МБ и 3840×2160, все блоки с верной CRC, IDAT и IEND в конце.
pub fn png_check(raw: &[u8]) -> Res<()> {
    if raw.len() > 24 * 1024 * 1024 || raw.len() < 33 || &raw[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err(gerr("Нужен PNG размером до 24 МБ"));
    }
    let u32_at = |o: usize| u32::from_be_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
    let (w, h) = (u32_at(16), u32_at(20));
    if &raw[12..16] != b"IHDR" || !(1..=3840).contains(&w) || !(1..=2160).contains(&h) {
        return Err(gerr("Размер PNG не должен превышать 3840×2160"));
    }
    let (mut offset, mut image) = (8usize, false);
    while offset + 12 <= raw.len() {
        let n = u32_at(offset) as usize;
        let end = offset + n + 12;
        if end > raw.len() {
            return Err(gerr("PNG повреждён"));
        }
        let mut crc = flate2::Crc::new();
        crc.update(&raw[offset + 4..end - 4]);
        if crc.sum() != u32_at(end - 4) {
            return Err(gerr("PNG повреждён"));
        }
        let tag = &raw[offset + 4..offset + 8];
        image |= tag == b"IDAT";
        if tag == b"IEND" {
            if n != 0 || end != raw.len() || !image {
                return Err(gerr("PNG повреждён"));
            }
            return Ok(());
        }
        offset = end;
    }
    Err(gerr("PNG не завершён"))
}

fn png_diagram(content: &str) -> Res<Option<String>> {
    let fail = || gerr("Не удалось прочитать схему в PNG");
    let raw = b64_strict(content).ok_or_else(fail)?;
    png_check(&raw).map_err(|_| fail())?;
    let u32_at = |o: usize| u32::from_be_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
    let mut offset = 8;
    while offset + 12 <= raw.len() {
        let n = u32_at(offset) as usize;
        if offset + n + 12 > raw.len() {
            break;
        }
        let tag = &raw[offset + 4..offset + 8];
        let chunk = &raw[offset + 8..offset + 8 + n];
        if (tag == b"tEXt" || tag == b"zTXt") && chunk.starts_with(b"mxfile\0") {
            let mut payload = chunk[7..].to_vec();
            if tag == b"zTXt" {
                if payload.first() != Some(&0) {
                    break;
                }
                let mut out = vec![];
                let mut dec = flate2::read::ZlibDecoder::new(&payload[1..]);
                (&mut dec)
                    .take(MAX_XML as u64 + 1)
                    .read_to_end(&mut out)
                    .map_err(|_| fail())?;
                if out.len() > MAX_XML {
                    // «Схема в PNG слишком велика» в Python заменяется общей ошибкой блока
                    return Err(fail());
                }
                payload = out;
            }
            let text = String::from_utf8(payload).map_err(|_| fail())?;
            return clean_diagram(&Value::String(unquote(&text)))
                .map(Some)
                .map_err(|_| fail());
        }
        offset += n + 12;
    }
    Ok(None)
}

/// `import_diagram(kind, content)`.
pub fn import_diagram(kind: &Value, content: &Value) -> Res<String> {
    match kind.as_str() {
        Some("drawio") => return clean_diagram(content),
        Some("svg") => {
            let root = xml_root(content)?;
            return clean_diagram(&Value::String(root.get("content").unwrap_or("").into()));
        }
        Some("png") => {
            let Some(c) = content.as_str() else {
                return Err(AppErr::other("TypeError"));
            };
            if let Some(xml) = png_diagram(c)? {
                return Ok(xml);
            }
        }
        _ => {}
    }
    Err(gerr(
        "Для импорта SVG/PNG нужен файл со встроенной схемой draw.io",
    ))
}

/// Экспорт drawio: `<mxfile><diagram name="Схема">…</diagram></mxfile>`.
pub fn export_drawio(xml: &str) -> Res<String> {
    let mut root = El::new("mxfile", &[]);
    let mut d = El::new("diagram", &[("name", "Схема")]);
    d.children.push(xml_root_str(xml)?);
    root.children.push(d);
    Ok(tostring(&root))
}

/// Экспорт SVG: превью со схемой в атрибуте content.
pub fn export_svg(svg: &str, xml: &str) -> Res<String> {
    let mut root = xml_root_str(svg)?;
    root.set("content", xml);
    Ok(tostring(&root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_like_elementtree() {
        let r = parse("<a  b=\"x\ny\r\nz\tw&#10;\">a\r\nb<!--c-->d<![CDATA[<e>]]></a>")
            .ok()
            .unwrap();
        assert_eq!(r.get("b"), Some("x y z w\n"));
        assert_eq!(r.text.as_deref(), Some("a\nbd<e>"));
        let svg = parse("<svg xmlns=\"http://www.w3.org/2000/svg\" a=\"1\"><path d=\"x\"/></svg>")
            .ok()
            .unwrap();
        let mut s = svg.clone();
        s.set("content", "<m/>");
        assert_eq!(
            tostring(&s),
            "<ns0:svg xmlns:ns0=\"http://www.w3.org/2000/svg\" a=\"1\" content=\"&lt;m/&gt;\"><ns0:path d=\"x\" /></ns0:svg>"
        );
        for bad in [
            "<a>",
            "<a></b>",
            "<a b=1/>",
            "<a>&nbsp;</a>",
            "<a/><b/>",
            "<p:a/>",
            "text<a/>",
            "<a b='1'b='2'/>",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn simple_language() {
        let xml = diagram_xml(&json!("A[Начало] --> B[Результат]")).unwrap();
        assert!(
            xml.starts_with("<mxGraphModel><root><mxCell id=\"0\" value=\"\" style=\"html=0;\" />"),
            "{xml}"
        );
        assert!(xml.contains("<mxCell id=\"A\" parent=\"1\" vertex=\"1\" value=\"Начало\" style=\"rounded=1;html=0;\"><mxGeometry as=\"geometry\" x=\"40.0\" y=\"40.0\" width=\"180.0\" height=\"60.0\" /></mxCell>"), "{xml}");
        assert!(diagram_xml(&json!("")).is_err());
        assert!(diagram_xml(&json!("1bad --> x")).is_err());
        assert_eq!(split_arrows("A -> B-->C"), vec!["A", "B", "C"]);
    }

    #[test]
    fn png_checks() {
        assert!(png_check(b"not a png at all, definitely not one").is_err());
    }
}
