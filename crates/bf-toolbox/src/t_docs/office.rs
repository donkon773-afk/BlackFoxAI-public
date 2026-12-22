//! Части Office из ZIP-контейнера (hub_files.py `OfficeParts`, `_docx`, `_xlsx`, `_pptx`; tools_docs.py
//! `_sheet_names`, `_xlsx_grids`): общий предел распакованного объёма, событий разбора и текста, отказ на DOCTYPE.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use super::arc::{self, py_int, py_repr, py_strip, ArcErr, Bytes, ZipArchive};
use super::extract::MAX_TEXT;
use super::tables::MAX_COLS;
use super::xml::{Ev, Xml, XmlErr};

const MAX_PARTS: usize = 2000; // листов таблицы, слайдов
const MAX_TOTAL: i64 = 128 << 20; // XML документа после распаковки
const MAX_EVENTS: i64 = 8_000_000; // <a/> даёт два события на 4 байта, одного счёта байт мало
const MAX_PREVIEW_ROWS: usize = 2000;
const CHUNK: i64 = 16 * 1024; // порция чтения ElementTree.iterparse
const CUT: &str = "… (обрезано: документ превысил предел разбора)";

const MAX_SHEETS: usize = 200;
const MAX_SHEET_ROWS: i64 = 50_000;
const MAX_SHEET_CELLS: usize = 500_000;
const R_ID: &str = "{http://schemas.openxmlformats.org/officeDocument/2006/relationships}id";

#[derive(Debug)]
pub enum OfficeErr {
    /// предел объёма, событий или текста
    Limit(String),
    /// DOCTYPE или особый метод сжатия
    Refused(String),
    /// сломанный XML
    Parse(String),
    /// повреждённый контейнер
    Zip(String),
    /// готовый ответ инструмента
    Tool(String),
}

use OfficeErr::*;

impl fmt::Display for OfficeErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Limit(m) | Refused(m) | Parse(m) | Zip(m) | Tool(m)) = self;
        f.write_str(m)
    }
}

impl From<ArcErr> for OfficeErr {
    fn from(e: ArcErr) -> Self {
        Zip(e.message().to_string())
    }
}

type Got<T> = Result<T, OfficeErr>;

pub struct Parts {
    pub z: ZipArchive,
    left: i64,
    events: i64,
    chars: i64,
}

/// Ячейка строки листа: адрес, ссылка ли на общую строку, значение.
struct Cell {
    at: String,
    shared: bool,
    value: Option<String>,
}

struct Row {
    at: Option<String>,
    cells: Vec<Cell>,
}

impl Parts {
    pub fn open(data: &Bytes) -> Got<Parts> {
        Ok(Parts { z: ZipArchive::open(data)?, left: MAX_TOTAL, events: MAX_EVENTS, chars: MAX_TEXT as i64 })
    }

    pub fn has(&self, name: &str) -> bool {
        self.z.getinfo(name).is_some()
    }

    fn spend(&mut self, size: u64) -> Got<()> {
        self.left = self.left.saturating_sub(i64::try_from(size).unwrap_or(i64::MAX));
        if self.left < 0 {
            return Err(Limit(format!("документ после распаковки больше {} МБ", MAX_TOTAL >> 20)));
        }
        Ok(())
    }

    fn keep(&mut self, text: &str) -> Got<()> {
        self.chars -= text.chars().count() as i64;
        if self.chars < 0 {
            return Err(Limit(format!("текст документа длиннее {MAX_TEXT} символов")));
        }
        Ok(())
    }

    fn find(&self, name: &str) -> Got<usize> {
        let i = self.z.getinfo(name);
        let i = i.ok_or_else(|| Zip(format!("\"There is no item named {} in the archive\"", py_repr(name))))?;
        if !matches!(self.z.infos[i].method, 0 | 8) {
            return Err(Refused("метод сжатия части не поддерживается, в Office это deflate".into()));
        }
        Ok(i)
    }

    /// Часть, которая нужна вся: размер из оглавления учитывается до распаковки.
    fn whole(&mut self, name: &str) -> Got<Xml> {
        let size = self.z.getinfo(name).map_or(0, |i| self.z.infos[i].fsize);
        self.spend(size)?;
        let i = self.find(name)?;
        let data = self.z.open_read(i, size as usize + 1)?;
        Xml::new(data, false).map_err(|e| self.wrong(e))
    }

    /// Часть для потокового разбора: за пределом объёма разбор ответит `Limit`, а до него отдаст всё прочитанное.
    fn stream(&mut self, name: &str) -> Got<Xml> {
        let i = self.find(name)?;
        let room = self.left.max(0);
        let size = self.z.infos[i].fsize.min(room as u64 + 1);
        let mut data = self.z.open_read(i, size as usize + 1)?;
        let cut = data.len() as i64 > room;
        if cut {
            data.truncate((room - room % CHUNK) as usize);
            self.left = 0;
        } else {
            self.left -= data.len() as i64;
        }
        Xml::new(data, cut).map_err(|e| self.wrong(e))
    }

    fn wrong(&self, e: XmlErr) -> OfficeErr {
        match e {
            XmlErr::Parse(m) => Parse(m),
            XmlErr::Doctype => Refused(e.to_string()),
            XmlErr::Cut => Limit(format!("документ после распаковки больше {} МБ", MAX_TOTAL >> 20)),
        }
    }

    fn next(&mut self, x: &mut Xml) -> Got<Option<Ev>> {
        let ev = x.next().map_err(|e| self.wrong(e))?;
        if matches!(ev, Some(Ev::Start(..) | Ev::End(_))) {
            self.events -= 1;
            if self.events < 0 {
                return Err(Limit(format!("в документе больше {MAX_EVENTS} событий разбора")));
            }
        }
        Ok(ev)
    }

    fn docx_paragraphs(&mut self, x: &mut Xml, paras: &mut Vec<String>, line: &mut String) -> Got<()> {
        // открытые элементы: у <t> — его текст до первого вложенного элемента
        let (mut open, mut stack, mut lead) = (0usize, Vec::<Option<String>>::new(), false);
        while let Some(ev) = self.next(x)? {
            match ev {
                Ev::Start(name, _) => {
                    open += usize::from(name == "p");
                    lead = name == "t";
                    stack.push(lead.then(String::new));
                }
                Ev::Text(t) => {
                    if let Some(Some(run)) = stack.last_mut().filter(|_| lead) {
                        run.push_str(&t);
                    }
                }
                Ev::End(name) => {
                    lead = false;
                    if let Some(run) = stack.pop().flatten().filter(|r| !r.is_empty()) {
                        self.keep(&run)?;
                        if open > 0 {
                            line.push_str(&run);
                        } else {
                            paras.push(run);
                        }
                    }
                    if name == "p" {
                        open -= 1;
                        if open == 0 {
                            paras.push(std::mem::take(line));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Абзацы — внешние <w:p>, внутри текст <w:t> по порядку.
    fn docx(&mut self) -> Got<String> {
        let mut x = self.whole("word/document.xml")?;
        let (mut paras, mut line) = (vec![], String::new());
        match self.docx_paragraphs(&mut x, &mut paras, &mut line) {
            Err(Parse(_)) => paras.push(line), // текст до ошибки
            r => r?,
        }
        Ok(py_strip(&paras.join("\n")).to_string())
    }

    /// Общие строки книги: текст всех <t> внутри <si>.
    fn shared_strings(&mut self) -> Got<Vec<String>> {
        let mut out = vec![];
        if !self.has("xl/sharedStrings.xml") {
            return Ok(out);
        }
        let mut x = self.stream("xl/sharedStrings.xml")?;
        let (mut depth, mut lead, mut cur) = (0usize, false, String::new());
        while let Some(ev) = self.next(&mut x)? {
            match ev {
                Ev::Start(name, _) => {
                    lead = depth > 0 && name == "t";
                    depth += usize::from(depth > 0 || name == "si");
                }
                Ev::Text(t) if lead => cur.push_str(&t),
                Ev::Text(_) => {}
                Ev::End(_) => {
                    lead = false;
                    if depth == 1 {
                        out.push(std::mem::take(&mut cur));
                    }
                    depth = depth.saturating_sub(1);
                }
            }
        }
        Ok(out)
    }

    /// Следующая внешняя строка листа.
    fn row(&mut self, x: &mut Xml) -> Got<Option<Row>> {
        let mut row = Row { at: None, cells: vec![] };
        let (mut depth, mut in_cell, mut in_value) = (0usize, false, false);
        while let Some(ev) = self.next(x)? {
            match ev {
                Ev::Start(name, attrs) => {
                    let get = |k: &str| attrs.iter().find(|a| a.0 == k).map(|a| a.1.clone());
                    match depth {
                        0 if name == "row" => row.at = get("r"),
                        0 => continue,
                        1 => {
                            in_cell = name == "c";
                            if in_cell {
                                let (at, shared) = (get("r").unwrap_or_default(), get("t").as_deref() == Some("s"));
                                row.cells.push(Cell { at, shared, value: None });
                            }
                        }
                        2 if in_cell && (name == "v" || name == "is") => {
                            in_value = true;
                            if let Some(c) = row.cells.last_mut() {
                                c.value = Some(String::new());
                            }
                        }
                        _ => {}
                    }
                    depth += 1;
                }
                Ev::Text(t) if in_value => {
                    if let Some(v) = row.cells.last_mut().and_then(|c| c.value.as_mut()) {
                        v.push_str(&t);
                    }
                }
                Ev::Text(_) => {}
                Ev::End(_) if depth == 0 => {}
                Ev::End(_) => {
                    depth -= 1;
                    in_value &= depth > 2;
                    in_cell &= depth > 1;
                    if depth == 0 {
                        return Ok(Some(row));
                    }
                }
            }
        }
        Ok(None)
    }

    fn xlsx(&mut self) -> Got<String> {
        let shared = self.shared_strings()?;
        let sheet = |n: &&str| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml");
        let mut sheets: Vec<String> =
            self.z.infos.iter().map(|i| i.name.as_str()).filter(sheet).map(String::from).collect();
        sheets.sort();
        let (mut out, mut rows) = (vec![], 0);
        'sheets: for (i, name) in sheets.iter().enumerate() {
            if i >= MAX_PARTS || self.left <= 0 {
                out.push(CUT.to_string());
                break;
            }
            let base = name.rsplit('/').next().unwrap_or("");
            out.push(format!("### Лист {}", &base[..base.len() - 4]));
            let mut x = self.stream(name)?;
            loop {
                let line = self.row(&mut x).and_then(|r| r.map(|r| self.preview_line(r, &shared)).transpose());
                match line {
                    Ok(Some(Some(line))) => out.push(line),
                    Ok(Some(None)) => continue,
                    Ok(None) => break,
                    Err(Limit(_)) => {
                        out.push(CUT.to_string());
                        break 'sheets;
                    }
                    Err(e) => return Err(e),
                }
                rows += 1;
                if rows >= MAX_PREVIEW_ROWS {
                    out.push(format!("… (обрезано после {MAX_PREVIEW_ROWS} строк)"));
                    return Ok(out.join("\n"));
                }
            }
        }
        Ok(py_strip(&out.join("\n")).to_string())
    }

    /// Строка предпросмотра: значения через табуляцию; None — все пусты.
    fn preview_line(&mut self, row: Row, shared: &[String]) -> Got<Option<String>> {
        let cells: Vec<String> =
            row.cells.into_iter().map(|c| value_of(c.shared, c.value, shared).unwrap_or_default()).collect();
        if cells.iter().all(String::is_empty) {
            return Ok(None);
        }
        for c in &cells {
            self.keep(c)?;
        }
        Ok(Some(cells.join("\t")))
    }

    /// Имена слайдов или листов по номеру: `prefix` + цифры + «.xml».
    pub fn numbered(&self, prefix: &str) -> Vec<String> {
        let number = |n: &str| {
            let d = n.strip_prefix(prefix)?.strip_suffix(".xml")?;
            (!d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())).then(|| d.trim_start_matches('0').to_string())
        };
        let mut found: Vec<_> =
            self.z.infos.iter().filter_map(|i| number(&i.name).map(|d| (d.len(), d, i.name.clone()))).collect();
        found.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        found.into_iter().map(|f| f.2).collect()
    }

    /// Тексты внешних <t> слайда; сломанный XML — всё, что до ошибки.
    fn slide(&mut self, name: &str) -> Got<Vec<String>> {
        let mut texts = vec![];
        let mut x = self.stream(name)?;
        let (mut depth, mut lead, mut run) = (0usize, false, String::new());
        loop {
            match self.next(&mut x) {
                Ok(Some(Ev::Start(name, _))) => {
                    lead = depth == 0 && name == "t";
                    depth += usize::from(depth > 0 || name == "t");
                }
                Ok(Some(Ev::Text(t))) if lead => run.push_str(&t),
                Ok(Some(Ev::Text(_))) => {}
                Ok(Some(Ev::End(_))) => {
                    lead = false;
                    if depth == 1 && !run.is_empty() {
                        self.keep(&run)?;
                        texts.push(std::mem::take(&mut run));
                    }
                    depth = depth.saturating_sub(1);
                }
                Ok(None) | Err(Parse(_)) => return Ok(texts),
                Err(e) => return Err(e),
            }
        }
    }

    fn pptx(&mut self) -> Got<String> {
        let mut out = vec![];
        for (i, name) in self.numbered("ppt/slides/slide").iter().enumerate() {
            if i >= MAX_PARTS {
                out.push(CUT.to_string());
                break;
            }
            match self.slide(name) {
                Ok(mut texts) => {
                    texts.retain(|t| !py_strip(t).is_empty());
                    out.push(format!("### Слайд {}\n{}", i + 1, texts.join("\n")));
                }
                Err(Limit(_)) => {
                    out.push(CUT.to_string());
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(py_strip(&out.join("\n\n")).to_string())
    }

    /// `_xlsx_member`: часть книги целиком; None, если её нет или она не читается.
    fn member(&mut self, name: &str, cap: u64) -> Got<Option<Xml>> {
        let Some(i) = self.z.getinfo(name) else { return Ok(None) };
        let info = &self.z.infos[i];
        if info.flags & 1 != 0 || info.fsize > cap || !matches!(info.method, 0 | 8) {
            return Ok(None);
        }
        let size = info.fsize;
        self.spend(size)?;
        let raw = self.z.open_read(i, size as usize + 1)?;
        if has_declaration(&raw[..raw.len().min(65536)]) {
            return Err(declared());
        }
        Ok(Xml::new(raw, false).ok())
    }

    /// Все элементы части с их вложенностью; None — XML сломан.
    fn elements(x: Option<Xml>) -> Got<Option<Vec<Element>>> {
        let Some(mut x) = x else { return Ok(None) };
        let (mut out, mut depth) = (vec![], 0usize);
        loop {
            match x.next() {
                Ok(Some(Ev::Start(name, attrs))) => {
                    if depth == 1 || name == "sheet" {
                        out.push(Element { depth, name, attrs });
                    }
                    depth += 1;
                }
                Ok(Some(Ev::End(_))) => depth -= 1,
                Ok(Some(Ev::Text(_))) => {}
                Ok(None) => return Ok(Some(out)),
                Err(XmlErr::Doctype) => return Err(declared()),
                Err(_) => return Ok(None),
            }
        }
    }

    /// `_sheet_names`: (имя листа, часть) из workbook.xml; запасной порядок — файлы sheet*.xml по номеру.
    pub fn sheet_names(&mut self) -> Got<Vec<(String, String)>> {
        let mut targets = HashMap::new();
        let rels = self.member("xl/_rels/workbook.xml.rels", 1 << 20)?;
        for r in Self::elements(rels)?.unwrap_or_default().iter().filter(|e| e.depth == 1) {
            let target = r.get("Target").trim_start_matches('/');
            let full = if target.is_empty() || target.starts_with("xl/") { "" } else { "xl/" };
            targets.insert(r.get("Id").to_string(), format!("{full}{target}"));
        }
        let members: HashSet<String> = self.z.infos.iter().map(|i| i.name.clone()).collect();
        let book = self.member("xl/workbook.xml", 4 << 20)?;
        let mut names = vec![];
        for e in Self::elements(book)?.unwrap_or_default().iter().filter(|e| e.name == "sheet") {
            if let Some(member) = targets.get(e.get(R_ID)).filter(|m| members.contains(*m)) {
                let name = Some(e.get("name")).filter(|n| !n.is_empty()).unwrap_or("Лист");
                names.push((name.to_string(), member.clone()));
            }
        }
        if names.is_empty() {
            let sheets = self.numbered("xl/worksheets/sheet");
            names = sheets.into_iter().enumerate().map(|(i, m)| (format!("Лист {}", i + 1), m)).collect();
        }
        Ok(names)
    }

    fn text(&mut self, ext: &str) -> Got<String> {
        match ext {
            ".docx" => self.docx(),
            ".xlsx" => self.xlsx(),
            _ => self.pptx(),
        }
    }

    fn grids(&mut self) -> Got<Vec<Grid>> {
        let shared = self.shared_strings()?;
        let names = self.sheet_names()?;
        if names.len() > MAX_SHEETS {
            return Err(Tool(format!("В книге {} листов — допустимо до {MAX_SHEETS}", names.len())));
        }
        names.iter().map(|(name, member)| self.grid(name, member, &shared)).collect()
    }

    fn grid(&mut self, name: &str, member: &str, shared: &[String]) -> Got<Grid> {
        let mut g = Grid { name: name.to_string(), ..Default::default() };
        let mut cells = 0;
        let mut x = self.stream(member)?;
        while let Some(row) = self.row(&mut x)? {
            let number = row.at.filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            let at = number.map_or(g.rows.len() as i64, |n| n.parse::<i64>().unwrap_or(i64::MAX) - 1);
            if at >= MAX_SHEET_ROWS {
                return Err(Tool(format!(
                    "Лист «{name}»: строки уходят дальше {MAX_SHEET_ROWS} — не выгружается"
                )));
            }
            let line = g.rows.entry(at).or_default();
            let mut next = line.keys().next_back().map_or(0, |c| c + 1);
            for c in row.cells {
                let column = col_index(&c.at).unwrap_or(next);
                next = column + 1;
                if column >= MAX_COLS {
                    return Err(Tool(format!("Лист «{name}» шире {MAX_COLS} столбцов — не выгружается")));
                }
                // нет значения — пустая ячейка или формула без сохранённого результата
                let Some(value) = value_of(c.shared, c.value, shared) else { continue };
                line.insert(column, value);
                g.width = g.width.max(column + 1);
                cells += 1;
                if cells > MAX_SHEET_CELLS {
                    return Err(Tool(format!("Лист «{name}»: больше {MAX_SHEET_CELLS} ячеек — не выгружается")));
                }
            }
        }
        // пустые строки в конце листа не выгружаются
        let filled = |l: &BTreeMap<usize, String>| l.values().any(|v| !py_strip(v).is_empty());
        g.height = g.rows.iter().rev().find(|(_, l)| filled(l)).map_or(0, |(at, _)| (at + 1).max(0) as usize);
        Ok(g)
    }
}

/// Элемент служебной части книги.
struct Element {
    depth: usize,
    name: String,
    attrs: Vec<(String, String)>,
}

impl Element {
    fn get(&self, key: &str) -> &str {
        self.attrs.iter().find(|a| a.0 == key).map_or("", |a| &a.1)
    }
}

/// Лист книги: заполненные ячейки по строкам.
#[derive(Default)]
pub struct Grid {
    pub name: String,
    rows: BTreeMap<i64, BTreeMap<usize, String>>,
    width: usize,
    pub height: usize,
}

impl Grid {
    /// Строка листа по порядку столбцов; строки, которой в листе нет, — пустая.
    pub fn line(&self, at: usize) -> Vec<&str> {
        match self.rows.get(&(at as i64)) {
            Some(l) => (0..self.width).map(|c| l.get(&c).map_or("", String::as_str)).collect(),
            None => vec![],
        }
    }
    pub fn columns(&self) -> usize {
        if self.rows.range(0..self.height as i64).next().is_some() { self.width } else { 0 }
    }
}

/// Значение ячейки: у общей строки — текст по номеру (номера считаются и с конца, как в списках Python).
fn value_of(shared: bool, value: Option<String>, strings: &[String]) -> Option<String> {
    let value = value?;
    let index = if shared { py_int(&value) } else { None };
    let text = index.and_then(|n| {
        let n = if n < 0 { n + strings.len() as i128 } else { n };
        strings.get(usize::try_from(n).ok()?)
    });
    Some(text.cloned().unwrap_or(value))
}

/// «BC12» → номер столбца (A = 0); None, если адреса нет.
fn col_index(at: &str) -> Option<usize> {
    let letters = at.bytes().take_while(u8::is_ascii_alphabetic);
    let n = letters.fold(0usize, |n, b| n.saturating_mul(26).saturating_add(usize::from(b.to_ascii_uppercase() - 64)));
    n.checked_sub(1).map(|n| n.min(usize::MAX - 1))
}

/// `<!\s*(?:DOCTYPE|ENTITY)` без учёта регистра.
fn has_declaration(raw: &[u8]) -> bool {
    raw.windows(2).enumerate().filter(|(_, w)| w == b"<!").any(|(i, _)| {
        let rest = raw[i + 2..].trim_ascii_start();
        [b"DOCTYPE".as_slice(), b"ENTITY"].iter().any(|w| rest.len() >= w.len() && rest[..w.len()].eq_ignore_ascii_case(w))
    })
}

fn declared() -> OfficeErr {
    Tool("В документе есть объявление DOCTYPE или ENTITY — такие файлы не разбираются".into())
}

/// Текст DOCX, XLSX или PPTX.
pub fn text(data: &Bytes, ext: &str) -> Got<String> {
    Parts::open(data)?.text(ext)
}

/// `_xlsx_grids`: листы книги с пределами объёма.
pub fn grids(data: &Bytes) -> Got<Vec<Grid>> {
    arc::check_zip_catalog(data, arc::MAX_ENTRIES)?;
    Parts::open(data)?.grids()
}

#[cfg(test)]
mod tests {
    use super::super::zip_bytes;
    use super::*;

    fn book(sheet: &str) -> Bytes {
        zip_bytes([("xl/worksheets/sheet1.xml", sheet.as_bytes())]).unwrap().into()
    }

    #[test]
    fn columns() {
        assert_eq!(["A1", "Z", "aa3", "BC12", "12", ""].map(col_index), [Some(0), Some(25), Some(26), Some(54), None, None]);
        assert!(col_index(&"Z".repeat(100)).unwrap() > MAX_COLS);
    }

    #[test]
    fn sheet_limits() {
        let refused = |sheet: &str| match grids(&book(sheet)) {
            Err(Tool(m)) => m,
            other => panic!("{:?}", other.map(|g| g.len())),
        };
        assert!(refused("<s><row r='50001'><c><v>1</v></c></row></s>").contains("дальше 50000"));
        assert!(refused("<s><row><c r='IW1'><v>1</v></c></row></s>").contains("шире 256 столбцов"));
        let wide = format!("<s>{}</s>", format!("<row>{}</row>", "<c><v>1</v></c>".repeat(256)).repeat(1954));
        assert!(refused(&wide).contains("больше 500000 ячеек"));
        assert_eq!(grids(&book("<s><row r='50000'><c><v>1</v></c></row></s>")).unwrap()[0].height, 50000);
    }

    /// Бомба: маленький архив, большой XML. Разбор останавливается, а не съедает память.
    #[test]
    fn volume_and_event_limits() {
        let small = |data: &Bytes| Parts { left: 1 << 20, events: 1000, chars: 5000, ..Parts::open(data).unwrap() };
        let limit = |r: Got<Vec<Grid>>| match r {
            Err(Limit(m)) => m,
            other => panic!("{:?}", other.map(|g| g.len())),
        };
        let data = book(&format!("<s><row><c><v>1</v></c></row>{}</s>", " ".repeat(2 << 20)));
        assert!(data.len() < 1 << 14);
        assert_eq!(small(&data).text(".xlsx").unwrap(), format!("### Лист sheet1\n1\n{CUT}"));
        assert_eq!(limit(small(&data).grids()), "документ после распаковки больше 128 МБ");
        let doc: Bytes = zip_bytes([("word/document.xml", " ".repeat(2 << 20).as_bytes())]).unwrap().into();
        assert!(matches!(small(&doc).text(".docx"), Err(Limit(_))));
        let data = book(&format!("<s>{}</s>", "<a/>".repeat(500)));
        assert_eq!(limit(small(&data).grids()), "в документе больше 8000000 событий разбора");
        // общая строка повторяется в ячейках: объём текста растёт без роста файла
        let shared = format!("<sst><si><t>{}</t></si></sst>", "x".repeat(1000));
        let sheet = format!("<s>{}</s>", "<row><c t='s'><v>0</v></c></row>".repeat(40));
        let data = zip_bytes([("xl/sharedStrings.xml", shared.as_bytes()), ("xl/worksheets/sheet1.xml", sheet.as_bytes())]);
        let out = small(&data.unwrap().into()).text(".xlsx").unwrap();
        assert!(out.ends_with(CUT) && out.len() < 6000);
    }
}
