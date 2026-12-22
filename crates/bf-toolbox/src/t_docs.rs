//! Раздел «Документы» (hub_toolbox/tools_docs.py): извлечение текста, свойства, конверсии и сборка документов.
//!
//! PDF, DOCX, XLSX, PPTX, ODT, EPUB и RTF разбирает код хаба с его же пределами: общий распакованный объём, число
//! событий XML и отказ на DOCTYPE — защита от архивных бомб и подмены сущностей.

pub mod arc;
mod extract;
mod markup;
mod native;
mod office;
mod tables;
mod xml;

use std::io::Write;

use chrono::{Datelike, Timelike};
use regex::{bytes, Regex};
use serde_json::{json, Map, Value};

use crate::{FileArg, Out, Res, A};
use arc::{kb, py_isspace, py_strip, splitext_lower, take_chars, Bytes, ZipArchive};
use office::{OfficeErr, Parts};
use tables::clip;

const LABELS: [(&str, &str); 7] = [
    (".docx", "Word (DOCX)"),
    (".epub", "EPUB"),
    (".odt", "ODT"),
    (".pdf", "PDF"),
    (".pptx", "PowerPoint (PPTX)"),
    (".rtf", "RTF"),
    (".xlsx", "Excel (XLSX)"),
];
const MAX_MAKE_ROWS: usize = 20_000;
const MAX_MAKE_CELLS: usize = 150_000;
const XML_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";

pub fn run(id: &str, a: &A) -> Option<Res> {
    let file = || a.file("file").ok_or_else(|| "Файл не получен".to_string());
    Some(match id {
        "docs.extract_text" => file().and_then(extract_text),
        "docs.info" => file().and_then(info),
        "docs.xlsx_to_csv" => file().and_then(xlsx_to_csv),
        "docs.make_docx" => make_docx(a.str("text")),
        "docs.make_xlsx" => source_text(a, "таблица CSV").and_then(|t| make_xlsx(&t, a.str("delimiter"))),
        "docs.markdown_to_html" => source_text(a, "текст Markdown").map(|t| markdown(&t, a.str("title"))),
        "docs.html_to_text" => source_text(a, "страница HTML").and_then(|t| html_to_text(&t)),
        _ => return None,
    })
}

/// Данные из файла или из вставленного текста: что-то одно.
fn source_text(a: &A, what: &str) -> Result<String, String> {
    match (a.file("file"), a.str("text")) {
        (Some(f), t) if !t.is_empty() => {
            Err(format!("Передайте что-то одно: файл «{}» или текст в поле ниже", f.name))
        }
        (Some(f), _) => f.text(),
        (None, "") => Err(format!("Данные не получены ({what}): приложите файл или вставьте текст")),
        (None, t) => Ok(t.to_string()),
    }
}

/// Расширение файла и название формата, если оно из допустимых.
fn format_of(f: &FileArg, only: Option<&str>) -> Result<(String, &'static str), String> {
    let ext = splitext_lower(&f.name);
    let allowed = || LABELS.iter().filter(|l| only.is_none_or(|o| o == l.0));
    if let Some(l) = allowed().find(|l| l.0 == ext) {
        return Ok((ext, l.1));
    }
    let names: Vec<&str> = allowed().map(|l| l.1).collect();
    let shown = if ext.is_empty() { "не указано" } else { &ext };
    Err(format!("Поддерживаются форматы: {}. У файла «{}» расширение «{shown}»", names.join(", "), f.name))
}

fn count_words(s: &str) -> usize {
    s.split(py_isspace).filter(|w| !w.is_empty()).count()
}

/// ZIP из частей (сжатие deflate). Время записей — текущее местное, как у zipfile.
pub fn zip_bytes<'a>(parts: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Result<Vec<u8>, String> {
    let t = chrono::Local::now().naive_local();
    let part = |v: u32| v as u8;
    let stamp = zip::DateTime::from_date_and_time(
        t.year() as u16, part(t.month()), part(t.day()), part(t.hour()), part(t.minute()), part(t.second()),
    );
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(6))
        .last_modified_time(stamp.unwrap_or_default());
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
    for (name, data) in parts {
        z.start_file(name, options).map_err(|e| e.to_string())?;
        z.write_all(data).map_err(|e| e.to_string())?;
    }
    Ok(z.finish().map_err(|e| e.to_string())?.into_inner())
}

// ---- извлечение текста и свойства --------------------------------------------------------------------------------------

fn extract_text(f: &FileArg) -> Res {
    let (ext, label) = format_of(f, None)?;
    let (text, kind, note) = extract::extract_text(&f.data.as_slice().into(), &ext, &f.name);
    if kind != "text" {
        let why = if note.is_empty() { format!("файл не похож на документ {label}") } else { note };
        return Err(format!("Не удалось извлечь текст из «{}»: {why}", f.name));
    }
    if py_strip(&text).is_empty() {
        let why = if note.is_empty() { "Возможно, это скан без распознанного текста." } else { &note };
        return Err(format!("Текст не найден. {why}"));
    }
    let (chars, words) = (text.chars().count(), count_words(&text));
    let note = if note.is_empty() { String::new() } else { format!("\n\nПометка: {note}") };
    let out = Out::text(format!("{text}{note}\n\nСимволов: {chars}, слов: {words}."))
        .data(json!({"chars": chars, "words": words}));
    Ok(if text.len() <= 8 << 20 { out.file("текст.txt", text.into_bytes()) } else { out })
}

type Rows = Vec<(&'static str, Value)>;

fn docx_extra(data: &Bytes) -> Result<Rows, arc::ArcErr> {
    let mut z = ZipArchive::open(data)?;
    let mut out = vec![];
    if let Some(i) = z.getinfo("word/document.xml") {
        if let Some(raw) = z.member(i, 16 << 20)? {
            let tables = raw.windows(6).filter(|w| w == b"<w:tbl").count();
            out.push(("Таблиц", json!(tables)));
        }
    }
    let images = z.infos.iter().filter(|i| i.name.starts_with("word/media/")).count();
    if images > 0 {
        out.push(("Изображений", json!(images)));
    }
    Ok(out)
}

fn xlsx_extra(data: &Bytes) -> Result<Rows, String> {
    let names = arc::check_zip_catalog(data, arc::MAX_ENTRIES)
        .map_err(OfficeErr::from)
        .and_then(|_| Parts::open(data))
        .and_then(|mut p| p.sheet_names());
    let names = match names {
        Ok(n) => n,
        Err(OfficeErr::Tool(m)) => return Err(m),
        Err(_) => return Ok(vec![("Листов", json!("не удалось прочитать"))]),
    };
    let shown: Vec<&str> = names.iter().take(10).map(|n| n.0.as_str()).collect();
    let more = if names.len() > 10 { format!(" и ещё {}", names.len() - 10) } else { String::new() };
    Ok(vec![("Листов", json!(names.len())), ("Названия листов", json!(shown.join(", ") + &more))])
}

fn epub_extra(data: &Bytes) -> Result<Rows, arc::ArcErr> {
    let mut z = ZipArchive::open(data)?;
    let chapter = |n: &str| [".xhtml", ".html", ".htm"].iter().any(|e| n.to_lowercase().ends_with(e));
    let chapters = z.infos.iter().filter(|i| chapter(&i.name)).count();
    let mut out = vec![("Глав (HTML-файлов)", json!(chapters))];
    let mut read = |name: &str, limit: usize| match z.getinfo(name) {
        Some(i) => z.member(i, limit),
        None => Ok(None),
    };
    let container = read("META-INF/container.xml", 256 << 10)?.unwrap_or_default();
    let path = bytes::Regex::new("full-path=\"([^\"]+)\"").unwrap();
    let Some(path) = path.captures(&container) else { return Ok(out) };
    let opf = extract::decode(&read(&String::from_utf8_lossy(&path[1]), 2 << 20)?.unwrap_or_default());
    for (tag, label) in [("dc:title", "Заголовок"), ("dc:creator", "Автор"), ("dc:language", "Язык")] {
        let re = Regex::new(&format!("(?s)<{tag}[^>]*>(.*?)</{tag}>")).unwrap();
        let value = re.captures(&opf).map(|c| plain(py_strip(&c[1]))).unwrap_or_default();
        if !value.is_empty() {
            out.push((label, json!(clip(&value, 120))));
        }
    }
    Ok(out)
}

/// `_unescape`: основные сущности раскрыты, разметка убрана.
fn plain(text: &str) -> String {
    let pairs = [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&apos;", "'"), ("&amp;", "&")];
    let text = pairs.iter().fold(text.to_string(), |s, (from, to)| s.replace(from, to));
    Regex::new("<[^>]{0,200}>").unwrap().replace_all(&text, "").into_owned()
}

fn pdf_extra(data: &[u8]) -> Rows {
    // regex не умеет «не дальше s»: страницы — все «/Type /Page» без «/Type /Pages»
    let count = |re: &str| bytes::Regex::new(re).unwrap().find_iter(data).count();
    let pages = count(r"(?-u)/Type[ \t\n\r\x0b\x0c]*/Page") - count(r"(?-u)/Type[ \t\n\r\x0b\x0c]*/Pages");
    let version = bytes::Regex::new(r"(?-u)^%PDF-([0-9]+\.[0-9]+)").unwrap();
    let version = version.captures(&data[..data.len().min(32)]);
    let mut out: Rows = version.iter().map(|v| ("Версия PDF", json!(String::from_utf8_lossy(&v[1])))).collect();
    out.push(("Страниц", json!(format!("{pages} (примерно)"))));
    out
}

fn info(f: &FileArg) -> Res {
    let (ext, label) = format_of(f, None)?;
    let mut rows: Rows = vec![("Формат", json!(label)), ("Размер", json!(kb(f.data.len() as i64)))];
    if ext == ".pdf" {
        rows.extend(pdf_extra(&f.data));
    } else {
        let data: Bytes = f.data.as_slice().into();
        let alien = |e: arc::ArcErr| format!("Файл не похож на {label}: {}", take_chars(e.message(), 160));
        rows.extend(match ext.as_str() {
            ".docx" => docx_extra(&data).map_err(alien)?,
            ".xlsx" => xlsx_extra(&data)?,
            ".pptx" => {
                let slides = Parts::open(&data).map_err(|e| {
                    format!("Файл не похож на {label}: {}", take_chars(&e.to_string(), 160))
                })?;
                vec![("Слайдов", json!(slides.numbered("ppt/slides/slide").len()))]
            }
            ".epub" => epub_extra(&data).map_err(alien)?,
            _ => vec![],
        });
        let (text, kind, _) = extract::extract_text(&data, &ext, &f.name);
        if kind == "text" && !py_strip(&text).is_empty() {
            if ext == ".docx" {
                rows.push(("Абзацев", json!(text.matches('\n').count() + 1)));
            }
            rows.push(("Слов", json!(count_words(&text))));
            rows.push(("Символов", json!(text.chars().count())));
        }
    }
    let show = |(k, v): &(&str, Value)| format!("{k} — {}", crate::py::py_str(v));
    let detail = rows[2..].iter().map(show).collect::<Vec<_>>().join(", ");
    let detail = if detail.is_empty() { "нет сведений" } else { &detail };
    let answer: Map<String, Value> = rows.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    Ok(Out::text(format!("Файл «{}»: {detail}.", f.name))
        .table(&["Свойство", "Значение"], rows.into_iter().map(|(k, v)| vec![json!(k), v]).collect())
        .data(Value::Object(answer)))
}

// ---- XLSX → CSV --------------------------------------------------------------------------------------------------------

fn safe_file_name(name: &str) -> String {
    let clean = name.replace(|c: char| c < ' ' || "\\/:*?\"<>|".contains(c), "_");
    let clean = clean.trim_matches([' ', '.']);
    clip(if clean.is_empty() { "лист" } else { clean }, 60)
}

fn xlsx_to_csv(f: &FileArg) -> Res {
    format_of(f, Some(".xlsx"))?;
    let sheets = office::grids(&f.data.as_slice().into()).map_err(|e| match e {
        OfficeErr::Tool(m) => m,
        OfficeErr::Limit(m) | OfficeErr::Refused(m) => format!("Документ не разобран: {m}"),
        OfficeErr::Parse(_) => "Разбор листа не удался: файл повреждён".into(),
        OfficeErr::Zip(m) => format!("Файл не похож на XLSX: {}", take_chars(&m, 160)),
    })?;
    if sheets.is_empty() {
        return Err("В книге нет листов".into());
    }
    let (mut out, mut notes, mut list) = (Out::default(), vec![], vec![]);
    for s in &sheets {
        let csv = tables::csv_bytes((0..s.height).map(|i| s.line(i)));
        out.files.push((format!("{}.csv", safe_file_name(&s.name)), csv));
        notes.push(format!("Лист «{}»: строк {}, столбцов {}", s.name, s.height, s.columns()));
        list.push(json!({"name": s.name, "rows": s.height}));
    }
    out.text = format!(
        "Листов: {}. {}. Текст, похожий на формулу (начинается с = + - @), помечен апострофом.",
        sheets.len(),
        notes.join(". ")
    );
    Ok(out.data(json!({"sheets": list})))
}

// ---- сборка документов -------------------------------------------------------------------------------------------------

/// Текст для XML: без запрещённых знаков, разметка экранирована.
fn xml_clean(text: &str) -> String {
    let banned = |c: char| (c < ' ' && !matches!(c, '\t' | '\n' | '\r')) || matches!(c, '\u{fffe}' | '\u{ffff}');
    text.replace(banned, "").replace('&', "&amp;").replace('>', "&gt;").replace('<', "&lt;")
}

fn docx_paragraph(text: &str, style: Option<&str>) -> String {
    let props = style.map_or(String::new(), |s| {
        let indent = if s == "ListParagraph" { "<w:ind w:left=\"567\"/>" } else { "" };
        format!("<w:pPr><w:pStyle w:val=\"{s}\"/>{indent}</w:pPr>")
    });
    format!("<w:p>{props}<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>", xml_clean(text))
}

/// Разделители строк `str.splitlines`.
fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn make_docx(text: &str) -> Res {
    let (mut body, mut paragraphs, mut headings, mut bullets) = (String::new(), 0, 0, 0);
    for line in text.split(is_line_break).map(py_strip).filter(|l| !l.is_empty()) {
        paragraphs += 1;
        body += &if let Some((level, title)) = markup::heading(line) {
            headings += 1;
            docx_paragraph(title, Some(&format!("Heading{level}")))
        } else if let Some(item) = markup::item(line) {
            bullets += 1;
            docx_paragraph(&format!("• {item}"), Some("ListParagraph"))
        } else {
            docx_paragraph(line, None)
        };
    }
    if paragraphs == 0 {
        return Err("В тексте нет ни одной строки для документа".into());
    }
    let document = format!(
        "{XML_HEAD}<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{body}\
         <w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"1134\" w:right=\"850\" w:bottom=\"1134\" \
         w:left=\"1701\"/></w:sectPr></w:body></w:document>"
    );
    let data = zip_bytes([
        ("[Content_Types].xml", include_bytes!("t_docs/ooxml/docx_types.xml").as_slice()),
        ("_rels/.rels", include_bytes!("t_docs/ooxml/docx_rels.xml")),
        ("word/document.xml", document.as_bytes()),
        ("word/_rels/document.xml.rels", include_bytes!("t_docs/ooxml/docx_document_rels.xml")),
        ("word/styles.xml", include_bytes!("t_docs/ooxml/docx_styles.xml")),
    ])?;
    Ok(Out::text(format!(
        "Документ Word готов: абзацев {paragraphs} (заголовков {headings}, пунктов списка {bullets}), слов около {}. \
         Файл «документ.docx».",
        count_words(text)
    ))
    .file("документ.docx", data)
    .data(json!({"paragraphs": paragraphs, "headings": headings, "bullets": bullets})))
}

fn col_letters(index: usize) -> String {
    let last = (b'A' + (index % 26) as u8) as char;
    if index < 26 { last.to_string() } else { col_letters(index / 26 - 1) + &last.to_string() }
}

fn text_cell(at: &str, value: &str, style: &str) -> String {
    let value = xml_clean(value);
    format!("<c r=\"{at}\"{style} t=\"inlineStr\"><is><t xml:space=\"preserve\">{value}</t></is></c>")
}

fn make_xlsx(text: &str, delimiter: &str) -> Res {
    let table = tables::read_csv(text, delimiter, MAX_MAKE_ROWS)?;
    let (rows, columns) = (table.rows.len(), table.header.len());
    if rows * columns > MAX_MAKE_CELLS {
        return Err(format!(
            "Слишком большая таблица для книги Excel: {rows} строк на {columns} столбцов — допустимо до \
             {MAX_MAKE_CELLS} ячеек"
        ));
    }
    let letters: Vec<String> = (0..columns).map(col_letters).collect();
    let head: String =
        letters.iter().zip(&table.header).map(|(l, name)| text_cell(&format!("{l}1"), name, " s=\"1\"")).collect();
    let mut sheet = format!("<row r=\"1\">{head}</row>");
    let mut numbers = 0;
    for (n, row) in table.rows.iter().enumerate().map(|(i, r)| (i + 2, r)) {
        let mut cells = String::new();
        for (l, cell) in letters.iter().zip(row) {
            let token = py_strip(cell);
            if token.is_empty() {
                continue;
            }
            match tables::number(token).filter(|_| !tables::is_id_like(token)) {
                Some(v) => {
                    numbers += 1;
                    cells += &format!("<c r=\"{l}{n}\"><v>{v}</v></c>");
                }
                None => cells += &text_cell(&format!("{l}{n}"), cell, ""),
            }
        }
        if !cells.is_empty() {
            sheet += &format!("<row r=\"{n}\">{cells}</row>");
        }
    }
    let sheet = format!(
        "{XML_HEAD}<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{sheet}\
         </sheetData></worksheet>"
    );
    let data = zip_bytes([
        ("[Content_Types].xml", include_bytes!("t_docs/ooxml/xlsx_types.xml").as_slice()),
        ("_rels/.rels", include_bytes!("t_docs/ooxml/xlsx_rels.xml")),
        ("xl/workbook.xml", include_bytes!("t_docs/ooxml/xlsx_workbook.xml")),
        ("xl/_rels/workbook.xml.rels", include_bytes!("t_docs/ooxml/xlsx_workbook_rels.xml")),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
        ("xl/styles.xml", include_bytes!("t_docs/ooxml/xlsx_styles.xml")),
    ])?;
    Ok(Out::text(format!(
        "Книга Excel готова: строк {rows}, столбцов {columns}, числовых ячеек {numbers}. Коды с ведущими нулями \
         остались текстом, заголовок выделен жирным. Файл «таблица.xlsx»."
    ))
    .file("таблица.xlsx", data)
    .data(json!({"rows": rows, "columns": columns, "numbers": numbers})))
}

// ---- Markdown → HTML и HTML → текст ------------------------------------------------------------------------------------

fn markdown(text: &str, title: &str) -> Out {
    let title = Some(py_strip(title)).filter(|t| !t.is_empty()).unwrap_or("Документ");
    let page = format!(
        "<!DOCTYPE html>\n<html lang=\"ru\">\n<head>\n<meta charset=\"utf-8\">\n<title>{}</title>\n</head>\n\
         <body>\n{}\n</body>\n</html>\n",
        markup::escape(title),
        markup::markdown(text)
    );
    let chars = page.chars().count();
    Out::text(page.clone()).file("страница.html", page.into_bytes()).data(json!({"chars": chars}))
}

fn html_to_text(page: &str) -> Res {
    let text = markup::html_text(page)?;
    let answer = json!({"chars": text.chars().count(), "words": count_words(&text)});
    Ok(Out::text(if text.is_empty() { "Страница не содержит текста.".into() } else { text }).data(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(data: &[u8], name: &str) -> String {
        let mut z = ZipArchive::open(&data.into()).unwrap();
        let i = z.getinfo(name).unwrap_or_else(|| panic!("нет части {name}"));
        String::from_utf8(z.member(i, 1 << 26).unwrap().unwrap()).unwrap()
    }

    fn file(name: &str, data: Vec<u8>) -> FileArg {
        FileArg { name: name.into(), data }
    }

    #[test]
    fn docx_reads_back() {
        let made = make_docx("# Заголовок <1>\n\nтекст & «кавычки»\u{1}\n- пункт\u{2028}#тег").unwrap();
        let data = made.files[0].1.clone();
        let back = extract_text(&file("a.docx", data.clone())).unwrap();
        assert_eq!(String::from_utf8(back.files[0].1.clone()).unwrap(),
                   "Заголовок <1>\nтекст & «кавычки»\n• пункт\n#тег");
        let xml = part(&data, "word/document.xml");
        assert!(xml.contains("<w:pStyle w:val=\"Heading1\"/>") && xml.contains("&lt;1&gt;"));
        // каждая часть документа — правильный XML
        let z = ZipArchive::open(&data.as_slice().into()).unwrap();
        for i in &z.infos {
            let mut x = xml::Xml::new(part(&data, &i.name).into_bytes(), false).unwrap();
            while x.next().unwrap_or_else(|e| panic!("{}: {e}", i.name)).is_some() {}
        }
    }

    #[test]
    fn xlsx_reads_back() {
        let made = make_xlsx("код;сумма;формула\n007;1.50;=A1\n;;\n8;-0;\"a;b\"", "auto").unwrap();
        let data = made.files[0].1.clone();
        let sheet = part(&data, "xl/worksheets/sheet1.xml");
        assert!(sheet.contains("<c r=\"B2\"><v>1.50</v></c>") && sheet.contains("<c r=\"A2\" t=\"inlineStr\">"));
        let back = xlsx_to_csv(&file("a.xlsx", data)).unwrap();
        assert_eq!(back.files[0].0, "Данные.csv");
        assert_eq!(String::from_utf8(back.files[0].1.clone()).unwrap(),
                   "код,сумма,формула\r\n007,1.50,'=A1\r\n\r\n8,'-0,a;b\r\n");
    }

    #[test]
    fn xlsx_size_limits() {
        let rows = |n: usize, line: &str| format!("a\n{}", format!("{line}\n").repeat(n));
        assert!(make_xlsx(&rows(MAX_MAKE_ROWS, "1"), "comma").is_ok());
        let e = make_xlsx(&rows(MAX_MAKE_ROWS + 1, "1"), "comma").unwrap_err();
        assert_eq!(e, "В таблице больше 20 000 строк — обработайте файл частями или уменьшите его");
        let head: Vec<String> = (0..10).map(|i| format!("c{i}")).collect();
        let wide = format!("{}\n{}", head.join(","), "1\n".repeat(15_001));
        assert!(make_xlsx(&wide, "comma").unwrap_err().contains("15001 строк на 10 столбцов"));
    }

    #[test]
    fn letters() {
        assert_eq!([0, 25, 26, 51, 52, 255, 701, 702].map(col_letters), ["A", "Z", "AA", "AZ", "BA", "IV", "ZZ", "AAA"]);
    }
}
