//! Раздел «Программы» (hub_toolbox/tools_programs.py): инструменты, вызывающие установленные открытые программы.
//!
//! Имя приложенного файла в командную строку не попадает: содержимое пишется во временную папку под своим именем
//! `input0.<расширение>`, папка удаляется вместе с результатом.

mod external;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use num_bigint::BigUint;
use regex::Regex;
use serde_json::{json, Value};

use self::external::Ran;
use crate::py::{clip, py_str, truthy};
use crate::t_system::pypath::PyPath;
use crate::{catalog, FileArg, Out, Res, A};

const MAX_EXTRACT_FILES: usize = 200;
const MAX_EXTRACT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SINGLE_FILE: u64 = 32 * 1024 * 1024;
const MAX_RENDER_PAGES: i64 = 50;

const MEDIA_EXT: [&str; 18] = [
    ".mp3", ".wav", ".ogg", ".flac", ".aac", ".m4a", ".opus", ".wma", ".mp4", ".mkv", ".webm", ".avi", ".mov", ".m4v",
    ".ts", ".mpeg", ".mpg", ".3gp",
];
/// Расширение и формат для ImageMagick.
const IMAGE_FORMATS: [(&str, &str); 8] = [
    (".png", "png"),
    (".jpg", "jpg"),
    (".jpeg", "jpg"),
    (".webp", "webp"),
    (".gif", "gif"),
    (".bmp", "bmp"),
    (".tif", "tiff"),
    (".tiff", "tiff"),
];
/// Расширение и формат входа Pandoc.
const PANDOC_IN: [(&str, &str); 16] = [
    (".md", "markdown"),
    (".markdown", "markdown"),
    (".txt", "markdown"),
    (".html", "html"),
    (".htm", "html"),
    (".docx", "docx"),
    (".odt", "odt"),
    (".rst", "rst"),
    (".tex", "latex"),
    (".epub", "epub"),
    (".rtf", "rtf"),
    (".csv", "csv"),
    (".tsv", "tsv"),
    (".json", "json"),
    (".org", "org"),
    (".wiki", "mediawiki"),
];
/// Формат выхода Pandoc и расширение файла.
const PANDOC_OUT: [(&str, &str); 10] = [
    ("markdown", ".md"),
    ("html", ".html"),
    ("docx", ".docx"),
    ("odt", ".odt"),
    ("rst", ".rst"),
    ("latex", ".tex"),
    ("rtf", ".rtf"),
    ("plain", ".txt"),
    ("epub", ".epub"),
    ("mediawiki", ".wiki"),
];
const OFFICE_EXT: [&str; 12] =
    [".doc", ".docx", ".odt", ".rtf", ".txt", ".xls", ".xlsx", ".ods", ".csv", ".ppt", ".pptx", ".odp"];
const ARCHIVE_EXT: [&str; 12] =
    [".7z", ".zip", ".tar", ".gz", ".tgz", ".bz2", ".tbz2", ".xz", ".txz", ".wim", ".iso", ".cab"];

pub fn run(id: &str, a: &A) -> Option<Res> {
    Some(match id {
        "media.info" => media_info(a),
        "media.convert" => media_convert(a),
        "media.extract_audio" => media_extract_audio(a),
        "pdf.text" => pdf_text(a),
        "pdf.pages_to_images" => pdf_pages_to_images(a),
        "pdf.merge" => pdf_merge(a),
        "pdf.extract_pages" => pdf_extract_pages(a),
        "images.ocr" => images_ocr(a),
        "images.convert" => images_convert(a),
        "docs.convert" => docs_convert(a),
        "docs.to_pdf" => docs_to_pdf(a),
        "graph.render" => graph_render(a),
        "archive.extract_7z" => archive_extract_7z(a),
        "code.ruff_check" => code_ruff_check(a),
        _ => return None,
    })
}

// ---- временная папка, вход и выход -----------------------------------------------------------------------------

/// Временная папка одного запуска; удаляется вместе со значением.
struct Work(PathBuf);

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn io_error(what: &str) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("Не удалось {what}: {e}")
}

impl Work {
    fn new() -> Result<Self, String> {
        let mut id = [0u8; 8];
        getrandom::fill(&mut id).map_err(|e| format!("Не удалось создать временную папку: {e}"))?;
        let dir = std::env::temp_dir().join(format!("bfx_prog_{}", hex::encode(id)));
        std::fs::create_dir(&dir).map_err(io_error("создать временную папку"))?;
        Ok(Work(dir))
    }

    fn write(&self, name: &str, data: &[u8]) -> Result<(), String> {
        std::fs::write(self.0.join(name), data).map_err(io_error("записать входной файл"))
    }

    /// `write_text`: переводы строк — как принято в системе.
    fn write_text(&self, name: &str, text: &str) -> Result<(), String> {
        if cfg!(windows) {
            return self.write(name, text.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes());
        }
        self.write(name, text.as_bytes())
    }

    /// `_write_input`: файл пользователя под своим именем → (имя, расширение).
    fn input(&self, index: usize, f: &FileArg, allowed: &[&str], default: &str) -> Result<(String, String), String> {
        if f.data.is_empty() {
            return Err("Передан пустой файл".into());
        }
        let ext = checked_ext(&f.name, allowed, default)?;
        let name = format!("input{index}{ext}");
        self.write(&name, &f.data)?;
        Ok((name, ext))
    }

    /// `_write_media_input`.
    fn media(&self, f: &FileArg) -> Result<String, String> {
        check_media_payload(f)?;
        Ok(self.input(0, f, &MEDIA_EXT, ".mp4")?.0)
    }

    fn run(&self, exe: &str, args: &[&str], timeout: u64) -> Result<Ran, String> {
        let argv: Vec<String> = std::iter::once(exe).chain(args.iter().copied()).map(String::from).collect();
        external::run(&argv, &self.0, timeout)
    }

    /// Запуск, после которого должен появиться файл `out`; `fail` — начало текста ошибки.
    fn make(&self, exe: &str, args: &[&str], timeout: u64, out: &str, fail: &str) -> Result<Vec<u8>, String> {
        let (code, stdout, stderr) = self.run(exe, args, timeout)?;
        let path = self.0.join(out);
        if code != 0 || !path.is_file() {
            return Err(format!("{fail}: {}", err_tail(&stdout, &stderr)));
        }
        std::fs::read(path).map_err(io_error("прочитать результат"))
    }
}

fn require_exe(names: &[&str]) -> Result<String, String> {
    #[cfg(test)]
    if external::FAKE.with_borrow(Option::is_some) {
        return Ok(names[0].into());
    }
    let found = names.iter().find_map(|n| catalog::find_program(n));
    found.ok_or_else(|| format!("Не установлена программа: {}", names.join(" или ")))
}

fn file<'a>(a: &'a A) -> Result<&'a FileArg, String> {
    a.file("file").ok_or_else(|| "Ожидался входной файл".into())
}

fn choice<'a>(a: &'a A, name: &str, default: &'a str) -> &'a str {
    match a.str(name) {
        "" => default,
        x => x,
    }
}

fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn strip(s: &str) -> &str {
    s.trim_matches(py_space)
}

/// `str.splitlines()`.
fn split_lines(s: &str) -> impl Iterator<Item = &str> {
    let end = |c: char| matches!(c, '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let mut rest = s;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let Some(i) = rest.find(end) else { return Some(std::mem::take(&mut rest)) };
        let line = &rest[..i];
        let tail = &rest[i..];
        rest = tail.strip_prefix("\r\n").unwrap_or_else(|| &tail[tail.chars().next().map_or(0, char::len_utf8)..]);
        Some(line)
    })
}

/// `_err_tail`: последняя непустая строка stderr, а без него — stdout.
fn err_tail(stdout: &str, stderr: &str) -> String {
    let text = strip(if stderr.is_empty() { stdout } else { stderr });
    let last = split_lines(text).map(strip).filter(|l| !l.is_empty()).last();
    last.map_or("без подробностей".into(), |l| clip(l, 300))
}

/// `_checked_ext`: допустимое расширение имени или запасное.
fn checked_ext(filename: &str, allowed: &[&str], default: &str) -> Result<String, String> {
    static NET: OnceLock<Regex> = OnceLock::new();
    let name = strip(filename);
    if NET.get_or_init(|| Regex::new(r"^(?i)[a-z][a-z0-9+.-]*://").expect("адрес")).is_match(name) {
        return Err("Сетевые адреса во входных файлах запрещены".into());
    }
    let ext = PyPath::parse(name).suffix().to_lowercase();
    if allowed.contains(&ext.as_str()) {
        return Ok(ext);
    }
    if !default.is_empty() && allowed.contains(&default) {
        return Ok(default.into());
    }
    let mut list = allowed.to_vec();
    list.sort();
    Err(format!("Неподдерживаемое расширение файла (допустимы: {})", list.join(", ")))
}

/// Плейлист под видом ролика заставил бы FFmpeg открывать чужие файлы и адреса.
fn check_media_payload(f: &FileArg) -> Result<(), String> {
    if f.data.is_empty() {
        return Err("Передан пустой файл".into());
    }
    const BOMS: [&[u8]; 5] = [b"\xef\xbb\xbf", b"\xff\xfe\x00\x00", b"\x00\x00\xfe\xff", b"\xff\xfe", b"\xfe\xff"];
    const BAD: [&[u8]; 5] = [b"#extm3u", b"ffconcat", b"<?xml", b"<mpd", b"v=0"];
    let head = &f.data[..f.data.len().min(4096)];
    let head = BOMS.iter().find_map(|b| head.strip_prefix(*b)).unwrap_or(head);
    let text: Vec<u8> = head
        .iter()
        .filter(|b| **b != 0)
        .skip_while(|b| matches!(b, b'\t'..=b'\r' | b' '))
        .map(u8::to_ascii_lowercase)
        .collect();
    if BAD.iter().any(|p| text.starts_with(p)) {
        return Err("Плейлисты и списки потоков (M3U, ffconcat, DASH/XML, SDP) запрещены".into());
    }
    Ok(())
}

fn image_exts() -> Vec<&'static str> {
    IMAGE_FORMATS.iter().map(|x| x.0).collect()
}

/// `_detect_image_format`: по содержимому, иначе по имени → (расширение, формат).
fn detect_image(f: &FileArg) -> Result<(String, &'static str), String> {
    let d = &f.data;
    let by_magic = match d {
        _ if d.starts_with(b"\x89PNG\r\n\x1a\n") => Some((".png", "png")),
        _ if d.starts_with(b"\xff\xd8\xff") => Some((".jpg", "jpg")),
        _ if d.starts_with(b"GIF87a") || d.starts_with(b"GIF89a") => Some((".gif", "gif")),
        _ if d.len() >= 12 && &d[..4] == b"RIFF" && &d[8..12] == b"WEBP" => Some((".webp", "webp")),
        _ if d.starts_with(b"BM") => Some((".bmp", "bmp")),
        _ if d.starts_with(b"II*\x00") || d.starts_with(b"MM\x00*") => Some((".tif", "tiff")),
        _ => None,
    };
    if let Some((ext, format)) = by_magic {
        return Ok((ext.into(), format));
    }
    let ext = checked_ext(&f.name, &image_exts(), "")?;
    let format = IMAGE_FORMATS.iter().find(|x| x.0 == ext).map_or("png", |x| x.1);
    Ok((ext, format))
}

fn lossy(data: &[u8]) -> String {
    String::from_utf8_lossy(data).into_owned()
}

/// `value or default` для поля JSON.
fn or<'a>(v: &'a Value, key: &str, default: &'a Value) -> &'a Value {
    v.get(key).filter(|x| truthy(Some(x))).unwrap_or(default)
}

// ---- аудио и видео -------------------------------------------------------------------------------------------

fn media_info(a: &A) -> Res {
    let exe = require_exe(&["ffprobe"])?;
    let f = file(a)?;
    let work = Work::new()?;
    let input = work.media(f)?;
    let args = [
        "-v", "error", "-protocol_whitelist", "file,pipe", "-show_format", "-show_streams", "-of", "json", &input,
    ];
    let (code, out, err) = work.run(&exe, &args, 30)?;
    if code != 0 {
        return Err(format!("Не удалось прочитать свойства медиафайла: {}", err_tail(&out, &err)));
    }
    let out = if out.is_empty() { "{}" } else { &out };
    let info: Value = serde_json::from_str(out).map_err(|_| "ffprobe вернул некорректный JSON")?;
    media_report(&info, f.data.len())
}

fn media_report(info: &Value, file_size: usize) -> Res {
    let (empty, unknown, question) = (json!({}), json!("неизвестно"), json!("?"));
    let fmt = or(info, "format", &empty);
    let streams = info["streams"].as_array().cloned().unwrap_or_default();
    let number = |key: &str| -> Result<Option<f64>, String> {
        match fmt.get(key).filter(|x| truthy(Some(x))) {
            Some(v) => {
                let n = catalog::py_float(&py_str(v)).filter(|x| x.is_finite());
                n.map(Some).ok_or_else(|| format!("ffprobe вернул непонятное значение {key}: {}", py_str(v)))
            }
            None => Ok(None),
        }
    };
    let duration = number("duration")?.unwrap_or(0.0);
    let size = number("size")?.map_or(file_size as i64, |x| x as i64);
    let bit_rate = number("bit_rate")?.unwrap_or(0.0) as i64;
    let format_name = py_str(or(fmt, "format_long_name", or(fmt, "format_name", &unknown)));
    let mut rows = vec![
        vec![json!("Формат"), json!(format_name)],
        vec![json!("Длительность, с"), json!(format!("{duration:.2}"))],
        vec![json!("Размер, байт"), json!(size)],
        vec![json!("Битрейт, бит/с"), json!(bit_rate)],
        vec![json!("Потоков"), json!(streams.len())],
    ];
    let mut summary = vec![];
    let stream = json!("stream");
    for (i, st) in streams.iter().enumerate() {
        let kind = or(st, "codec_type", &stream);
        let codec = or(st, "codec_name", &question);
        let field = |key: &str| py_str(or(st, key, &question));
        let name = py_str(codec);
        let detail = match kind.as_str() {
            Some("video") => format!("{name} ({}x{})", field("width"), field("height")),
            Some("audio") => format!("{name} ({} Гц, каналов: {})", field("sample_rate"), field("channels")),
            _ => name,
        };
        rows.push(vec![json!(format!("Поток #{i} ({})", py_str(kind))), json!(detail)]);
        summary.push(json!({"index": i, "type": kind, "codec": codec, "detail": detail}));
    }
    let text: Vec<String> = rows.iter().map(|r| format!("{}: {}", py_str(&r[0]), py_str(&r[1]))).collect();
    let data = json!({"format": fmt, "streams": streams, "summary": summary});
    Ok(Out::text(text.join("\n")).table(&["Свойство", "Значение"], rows).data(data))
}

fn media_convert(a: &A) -> Res {
    let exe = require_exe(&["ffmpeg"])?;
    let format = a.str("format");
    let work = Work::new()?;
    let input = work.media(file(a)?)?;
    let out = format!("output.{format}");
    let args = ["-y", "-v", "error", "-protocol_whitelist", "file,pipe", "-i", &input, &out];
    let data = work.make(&exe, &args, 60, &out, "Не удалось конвертировать медиафайл")?;
    let size = data.len();
    Ok(Out::text(format!("Медиафайл переведён в формат {} ({size} байт).", format.to_uppercase()))
        .data(json!({"format": format, "size": size}))
        .file(out, data))
}

fn media_extract_audio(a: &A) -> Res {
    let exe = require_exe(&["ffmpeg"])?;
    let format = choice(a, "format", "mp3");
    let work = Work::new()?;
    let input = work.media(file(a)?)?;
    let out = format!("audio.{format}");
    let args = ["-y", "-v", "error", "-protocol_whitelist", "file,pipe", "-i", &input, "-vn", &out];
    let data = work.make(&exe, &args, 60, &out, "Не удалось извлечь звук из файла")?;
    let size = data.len();
    Ok(Out::text(format!("Звуковая дорожка извлечена в {} ({size} байт).", format.to_uppercase()))
        .data(json!({"format": format, "size": size}))
        .file(out, data))
}

// ---- PDF -----------------------------------------------------------------------------------------------------

fn pdf_text(a: &A) -> Res {
    let exe = require_exe(&["pdftotext"])?;
    let work = Work::new()?;
    let (input, _) = work.input(0, file(a)?, &[".pdf"], ".pdf")?;
    let args = ["-layout", "-enc", "UTF-8", &input, "output.txt"];
    let extracted = lossy(&work.make(&exe, &args, 30, "output.txt", "Не удалось извлечь текст из PDF")?);
    let clean = strip(&extracted);
    let text = if clean.is_empty() { "В PDF не обнаружено текстового слоя." } else { clean };
    Ok(Out::text(text)
        .data(json!({"length": clean.chars().count()}))
        .file("extracted.txt", extracted.clone().into_bytes()))
}

fn pdf_pages_to_images(a: &A) -> Res {
    let exe = require_exe(&["pdftoppm"])?;
    let format = choice(a, "format", "png");
    let dpi = a.int("dpi").unwrap_or(150);
    let first = a.int("first_page").unwrap_or(1);
    let last = a.int("last_page").unwrap_or(10);
    if last < first {
        return Err("Номер последней страницы меньше первой".into());
    }
    if last - first + 1 > MAX_RENDER_PAGES {
        return Err(format!("За один раз можно перевести не более {MAX_RENDER_PAGES} страниц"));
    }
    let (flag, ext) = if format == "png" { ("-png", ".png") } else { ("-jpeg", ".jpg") };
    let work = Work::new()?;
    let (input, _) = work.input(0, file(a)?, &[".pdf"], ".pdf")?;
    let (r, f, l) = (dpi.to_string(), first.to_string(), last.to_string());
    let (code, out, err) = work.run(&exe, &[flag, "-r", &r, "-f", &f, "-l", &l, &input, "page"], 60)?;
    if code != 0 {
        return Err(format!("Не удалось перевести страницы PDF в картинки: {}", err_tail(&out, &err)));
    }
    let mut pages: Vec<String> = std::fs::read_dir(&work.0)
        .map_err(io_error("прочитать результат"))?
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("page") && [".png", ".jpg", ".jpeg"].contains(&PyPath::parse(n).suffix()))
        .collect();
    pages.sort();
    if pages.is_empty() {
        return Err("Программа не создала ни одного изображения страницы".into());
    }
    let count = pages.len();
    let mut out = Out::text(format!("Переведено страниц в {}: {count} (DPI {dpi}).", format.to_uppercase()))
        .data(json!({"count": count, "format": format, "dpi": dpi}));
    for (number, page) in (first..).zip(&pages) {
        let data = std::fs::read(work.0.join(page)).map_err(io_error("прочитать результат"))?;
        out = out.file(format!("page_{number:03}{ext}"), data);
    }
    Ok(out)
}

fn pdf_merge(a: &A) -> Res {
    let exe = require_exe(&["qpdf"])?;
    let items = a.files("files");
    if items.len() < 2 {
        return Err("Для склейки приложите минимум 2 PDF-файла".into());
    }
    let work = Work::new()?;
    let mut names = vec![];
    for (i, item) in items.iter().enumerate() {
        names.push(work.input(i, item, &[".pdf"], ".pdf")?.0);
    }
    let mut args = vec!["--empty", "--pages"];
    args.extend(names.iter().map(String::as_str));
    args.extend(["--", "merged.pdf"]);
    let data = work.make(&exe, &args, 30, "merged.pdf", "Не удалось склеить PDF")?;
    let (count, size) = (items.len(), data.len());
    Ok(Out::text(format!("Склеено PDF-файлов: {count}. Размер итогового документа: {size} байт."))
        .data(json!({"merged_count": count, "size": size}))
        .file("merged.pdf", data))
}

/// Проверенный перечень страниц: «1-3,5».
fn pages_spec(raw: &str) -> Result<String, String> {
    let pages = raw.replace(' ', "");
    let number = |s: &str| -> Option<BigUint> {
        let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| BigUint::parse_bytes(s.as_bytes(), 10)).flatten()
    };
    let parts: Option<Vec<_>> = pages
        .split(',')
        .map(|part| match part.split_once('-') {
            Some((a, b)) => Some((part, number(a)?, Some(number(b)?))),
            None => Some((part, number(part)?, None)),
        })
        .collect();
    let parts = parts.ok_or("Укажите номера страниц цифрами через запятую или дефис, например: 1-3,5")?;
    for (part, a, b) in &parts {
        let zero = *a == BigUint::default();
        match b {
            Some(b) if zero || b < a => return Err(format!("Неверный диапазон страниц: {part}")),
            None if zero => return Err("Номер страницы должен быть больше нуля".into()),
            _ => {}
        }
    }
    Ok(pages)
}

fn pdf_extract_pages(a: &A) -> Res {
    let exe = require_exe(&["qpdf"])?;
    let pages = pages_spec(a.str("pages"))?;
    let work = Work::new()?;
    let (input, _) = work.input(0, file(a)?, &[".pdf"], ".pdf")?;
    let args = [&input, "--pages", ".", &pages, "--", "pages.pdf"];
    let data = work.make(&exe, &args, 30, "pages.pdf", "Не удалось вырезать страницы из PDF")?;
    let size = data.len();
    Ok(Out::text(format!("Вырезаны страницы ({pages}) в новый PDF ({size} байт)."))
        .data(json!({"pages": pages, "size": size}))
        .file("pages.pdf", data))
}

// ---- картинки ------------------------------------------------------------------------------------------------

fn images_ocr(a: &A) -> Res {
    let exe = require_exe(&["tesseract"])?;
    let f = file(a)?;
    let lang = choice(a, "lang", "rus+eng");
    let work = Work::new()?;
    let (ext, _) = detect_image(f)?;
    let (input, _) = work.input(0, f, &image_exts(), &ext)?;
    let args = [&input, "ocr_out", "-l", lang];
    let raw = lossy(&work.make(&exe, &args, 60, "ocr_out.txt", "Не удалось распознать текст на изображении")?);
    let found = strip(&raw);
    let text = if found.is_empty() { "Текст на изображении не обнаружен." } else { found };
    Ok(Out::text(text)
        .data(json!({"lang": lang, "text": found, "length": found.chars().count()}))
        .file("ocr.txt", found.as_bytes().to_vec()))
}

fn images_convert(a: &A) -> Res {
    let exe = require_exe(&["magick"])?;
    let f = file(a)?;
    let format = choice(a, "format", "png");
    let (width, height) = (a.int("width"), a.int("height"));
    let (ext, in_format) = detect_image(f)?;
    let work = Work::new()?;
    let (input, _) = work.input(0, f, &image_exts(), &ext)?;
    let out = format!("output.{format}");
    // формат входа указан явно: иначе ImageMagick выбирает обработчик сам, по содержимому
    let (source, target) = (format!("{in_format}:{input}"), format!("{format}:{out}"));
    let side = |v: Option<i64>, none: &str| v.map_or(none.to_string(), |x| x.to_string());
    let size = format!("{}x{}", side(width, ""), side(height, ""));
    let resize = width.is_some() || height.is_some();
    let mut args = vec![source.as_str()];
    if resize {
        args.extend(["-resize", &size]);
    }
    args.push(&target);
    let data = work.make(&exe, &args, 30, &out, "Не удалось обработать изображение")?;
    let note = if resize {
        format!(" с изменением размера ({}x{})", side(width, "авто"), side(height, "авто"))
    } else {
        String::new()
    };
    let size = data.len();
    Ok(Out::text(format!("Изображение переведено в {}{note} ({size} байт).", format.to_uppercase()))
        .data(json!({"format": format, "width": width, "height": height, "size": size}))
        .file(out, data))
}

// ---- документы -----------------------------------------------------------------------------------------------

fn docs_convert(a: &A) -> Res {
    let exe = require_exe(&["pandoc"])?;
    let to = a.str("to_format");
    let ext = PANDOC_OUT.iter().find(|x| x.0 == to).map(|x| x.1).ok_or("Неизвестный формат документа")?;
    let work = Work::new()?;
    let allowed: Vec<&str> = PANDOC_IN.iter().map(|x| x.0).collect();
    let (input, in_ext) = work.input(0, file(a)?, &allowed, ".md")?;
    let from = match choice(a, "from_format", "auto") {
        "auto" => PANDOC_IN.iter().find(|x| x.0 == in_ext).map_or("markdown", |x| x.1),
        other => other,
    };
    let out = format!("converted{ext}");
    let args = ["--sandbox", "-f", from, "-t", to, "-o", &out, &input];
    let data = work.make(&exe, &args, 30, &out, "Не удалось конвертировать документ")?;
    let size = data.len();
    let mut text = format!("Документ переведён из {from} в {to} ({size} байт).");
    if matches!(ext, ".md" | ".html" | ".rst" | ".tex" | ".txt" | ".wiki") {
        text += &format!("\n\n{}", clip(&lossy(&data), 4000));
    }
    Ok(Out::text(text).data(json!({"from": from, "to": to, "size": size})).file(out, data))
}

/// `path.resolve().as_uri()`.
fn file_uri(path: &Path) -> String {
    use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC.remove(b'_').remove(b'.').remove(b'-').remove(b'~').remove(b'/');
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let full = full.to_string_lossy();
    if !cfg!(windows) {
        return format!("file://{}", utf8_percent_encode(&full, KEEP));
    }
    let full = match full.strip_prefix(r"\\?\") {
        Some(rest) => rest.strip_prefix(r"UNC\").map_or(rest.to_string(), |share| format!(r"\\{share}")),
        None => full.into_owned(),
    }
    .replace('\\', "/");
    match full.split_at_checked(2) {
        Some((drive, rest)) if drive.ends_with(':') => format!("file:///{drive}{}", utf8_percent_encode(rest, KEEP)),
        _ => format!("file:{}", utf8_percent_encode(&full, KEEP)),
    }
}

fn docs_to_pdf(a: &A) -> Res {
    let exe = require_exe(&["soffice", "libreoffice"])?;
    let work = Work::new()?;
    let (input, _) = work.input(0, file(a)?, &OFFICE_EXT, ".docx")?;
    // свой профиль: запуск не зависит от открытого LibreOffice и не меняет настройки пользователя
    let profile = work.0.join("lo_profile");
    std::fs::create_dir(&profile).map_err(io_error("создать временную папку"))?;
    let profile = format!("-env:UserInstallation={}", file_uri(&profile));
    let args = [
        "--headless", "--nologo", "--nodefault", "--nofirststartwizard", "--norestore", &profile, "--convert-to",
        "pdf", "--outdir", ".", &input,
    ];
    let data = work.make(&exe, &args, 60, "input0.pdf", "Не удалось перевести документ в PDF")?;
    let size = data.len();
    Ok(Out::text(format!("Документ переведён в PDF ({size} байт).")).data(json!({"size": size})).file("document.pdf", data))
}

fn graph_render(a: &A) -> Res {
    let exe = require_exe(&["dot"])?;
    let source = a.str("dot");
    let format = choice(a, "format", "svg");
    if strip(source).is_empty() {
        return Err("Введите описание графа на языке DOT".into());
    }
    static DANGER: OnceLock<Regex> = OnceLock::new();
    let danger = DANGER.get_or_init(|| {
        let re = r"(?i)\b(?:image|shapefile|imagepath|fontpath)[\s\x1c-\x1f]*=|<[\s\x1c-\x1f]*img\b";
        Regex::new(re).expect("запреты DOT")
    });
    if danger.is_match(source) {
        return Err("В описании графа запрещены атрибуты image, shapefile, imagepath, fontpath и тег <img>".into());
    }
    let work = Work::new()?;
    work.write_text("input0.dot", source)?;
    let out = format!("graph.{format}");
    let args = [&format!("-T{format}"), "-o", &out, "input0.dot"];
    let data = work.make(&exe, &args, 30, &out, "Не удалось построить схему Graphviz")?;
    let size = data.len();
    Ok(Out::text(format!("Схема построена в формате {} ({size} байт).", format.to_uppercase()))
        .data(json!({"format": format, "size": size}))
        .file(out, data))
}

// ---- архив ---------------------------------------------------------------------------------------------------

/// `_check_archive_entry_path`: только относительный путь внутри рабочей папки.
fn check_entry_path(raw: &str) -> Result<(), String> {
    let p = strip(raw);
    if p.contains(['\0', ':']) || p.starts_with(['/', '\\']) {
        return Err(format!("Недопустимый путь файла в архиве: {}", clip(p, 120)));
    }
    if p.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(format!("Архив пытается записать файл за пределы рабочей папки: {}", clip(p, 120)));
    }
    Ok(())
}

const LINK: &str = "Архив содержит символическую ссылку, распаковка отклонена";

fn too_many() -> String {
    format!("В архиве слишком много файлов (предел — {MAX_EXTRACT_FILES})")
}

/// Размер очередного файла и сумма — в пределах; иначе это «бомба».
fn check_size(size: u64, total: &mut u64) -> Result<(), String> {
    if size > MAX_SINGLE_FILE {
        return Err(format!("Файл в архиве превышает допустимый размер {} МБ", MAX_SINGLE_FILE / 1_048_576));
    }
    *total += size;
    if *total > MAX_EXTRACT_BYTES {
        return Err(format!("Суммарный размер распакованных файлов превышает {} МБ", MAX_EXTRACT_BYTES / 1_048_576));
    }
    Ok(())
}

/// Проверка оглавления `7z l -slt` до распаковки.
fn check_listing(out: &str) -> Result<(), String> {
    let mut entries: Vec<HashMap<&str, &str>> = vec![];
    let mut current: HashMap<&str, &str> = HashMap::new();
    let mut inside = false;
    for line in split_lines(out).map(strip) {
        let rule = line.starts_with("----------");
        inside |= rule;
        if rule || (inside && line.is_empty()) {
            if !current.is_empty() {
                entries.push(std::mem::take(&mut current));
            }
        } else if let (true, Some((k, v))) = (inside, line.split_once('=')) {
            current.insert(strip(k), strip(v));
        }
    }
    if !current.is_empty() {
        entries.push(current);
    }
    let (mut count, mut total) = (0, 0);
    for item in &entries {
        let get = |k: &str| item.get(k).copied().unwrap_or("");
        let Some(path) = item.get("Path") else { continue };
        check_entry_path(path)?;
        let (attr, mode) = (get("Attributes"), get("Mode"));
        if !get("Symbolic Link").is_empty() || mode.to_lowercase().contains('l') || attr.to_lowercase().contains('l') {
            return Err(LINK.into());
        }
        let folder = get("Folder") == "+" || attr.to_uppercase().contains('D') || mode.starts_with('d');
        count += usize::from(!folder);
        if count > MAX_EXTRACT_FILES || entries.len() > MAX_EXTRACT_FILES * 2 {
            return Err(too_many());
        }
        let raw = get("Size");
        let size = if raw.is_empty() {
            0
        } else if raw.bytes().all(|b| b.is_ascii_digit()) {
            raw.parse().unwrap_or(u64::MAX) // больше u64 — тоже больше предела
        } else {
            let n = catalog::py_int(raw).and_then(|n| u64::try_from(n).ok());
            n.ok_or("Некорректный размер файла в оглавлении архива")?
        };
        check_size(size, &mut total)?;
    }
    Ok(())
}

/// Файлы распакованного архива: имя с путём внутри архива и содержимое.
type Extracted = Vec<(String, Vec<u8>)>;

/// `_validate_extracted_tree`: повторная проверка уже на диске.
fn read_tree(root: &Path) -> Result<(Extracted, u64), String> {
    let fail = io_error("прочитать распакованный архив");
    let root = std::fs::canonicalize(root).map_err(&fail)?;
    let (mut files, mut total) = (vec![], 0);
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let (mut dirs, mut names) = (vec![], vec![]);
        for e in std::fs::read_dir(&dir).map_err(&fail)? {
            let e = e.map_err(&fail)?;
            let kind = e.file_type().map_err(&fail)?;
            if kind.is_symlink() {
                return Err(LINK.into());
            }
            if kind.is_dir() { &mut dirs } else { &mut names }.push(e.path());
        }
        for d in &dirs {
            if !std::fs::canonicalize(d).map_err(&fail)?.starts_with(&root) {
                return Err("Архив пытается записать файлы за пределы рабочей папки".into());
            }
        }
        names.sort();
        for path in names {
            let full = std::fs::canonicalize(&path).map_err(&fail)?;
            let rel = full
                .strip_prefix(&root)
                .map_err(|_| "Архив пытается записать файл за пределы рабочей папки")?
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            if files.len() >= MAX_EXTRACT_FILES {
                return Err(too_many());
            }
            check_size(std::fs::metadata(&full).map_err(&fail)?.len(), &mut total)?;
            files.push((rel, std::fs::read(&full).map_err(&fail)?));
        }
        stack.extend(dirs.into_iter().rev()); // порядок os.walk: папка целиком, затем следующая
    }
    Ok((files, total))
}

fn archive_extract_7z(a: &A) -> Res {
    let exe = require_exe(&["7z", "7zz"])?;
    let work = Work::new()?;
    let (input, _) = work.input(0, file(a)?, &ARCHIVE_EXT, ".7z")?;
    let (code, out, err) = work.run(&exe, &["l", "-slt", "-p", &input], 30)?;
    if code != 0 {
        return Err(format!("Не удалось прочитать оглавление архива 7-Zip: {}", err_tail(&out, &err)));
    }
    check_listing(&out)?;
    let dir = work.0.join("extracted");
    std::fs::create_dir(&dir).map_err(io_error("создать временную папку"))?;
    let (code, out, err) = work.run(&exe, &["x", "-y", "-bd", "-snl-", "-p", "-oextracted", &input], 60)?;
    if code != 0 {
        return Err(format!("Не удалось распаковать архив 7-Zip: {}", err_tail(&out, &err)));
    }
    let (files, total) = read_tree(&dir)?;
    let columns = ["Файл", "Размер, байт"];
    if files.is_empty() {
        return Ok(Out::text("Архив пуст.").table(&columns, vec![]).data(json!({"files": [], "total_bytes": 0})));
    }
    let count = files.len();
    let rows = files.iter().map(|(n, d)| vec![json!(n), json!(d.len())]).collect();
    let list: Vec<Value> = files.iter().map(|(n, d)| json!({"name": n, "size": d.len()})).collect();
    let mut out = Out::text(format!("Распаковано файлов: {count} (всего {total} байт)."))
        .table(&columns, rows)
        .data(json!({"count": count, "total_bytes": total, "files": list}));
    out.files = files.into_iter().map(|(n, d)| (n.replace('/', "__"), d)).collect();
    Ok(out)
}

// ---- код -----------------------------------------------------------------------------------------------------

fn code_ruff_check(a: &A) -> Res {
    let exe = require_exe(&["ruff"])?;
    let code = match a.file("file") {
        Some(f) => f.text()?,
        None => a.str("code").into(),
    };
    if strip(&code).is_empty() {
        return Err("Передайте код на Python текстом или приложите файл .py".into());
    }
    let work = Work::new()?;
    work.write_text("input0.py", &code)?;
    let args = ["check", "--output-format", "json", "--no-cache", "input0.py"];
    let (code, out, err) = work.run(&exe, &args, 30)?;
    if !matches!(code, 0 | 1) {
        return Err(format!("Ошибка запуска Ruff: {}", err_tail(&out, &err)));
    }
    let out = if out.is_empty() { "[]" } else { &out };
    let found: Vec<Value> = serde_json::from_str(out).map_err(|_| "Ruff вернул некорректный отчёт JSON")?;
    let (one, rule, empty) = (json!(1), json!("RUFF"), json!(""));
    let rows: Vec<Vec<Value>> = found
        .iter()
        .map(|x| {
            let at = &x["location"];
            vec![or(at, "row", &one), or(at, "column", &one), or(x, "code", &rule), or(x, "message", &empty)]
                .into_iter()
                .cloned()
                .collect()
        })
        .collect();
    let columns = ["Строка", "Столбец", "Правило", "Сообщение"];
    if rows.is_empty() {
        return Ok(Out::text("Проверка Ruff завершена: замечаний нет.")
            .table(&columns, rows)
            .data(json!({"count": 0, "diagnostics": []})));
    }
    let mut lines = vec![format!("Найдено замечаний Ruff: {}", rows.len())];
    lines.extend(rows.iter().take(50).map(|r| {
        format!("Строка {}:{} [{}] {}", py_str(&r[0]), py_str(&r[1]), py_str(&r[2]), py_str(&r[3]))
    }));
    let list: Vec<Value> =
        rows.iter().map(|r| json!({"row": r[0], "column": r[1], "code": r[2], "message": r[3]})).collect();
    Ok(Out::text(lines.join("\n")).table(&columns, rows).data(json!({"count": list.len(), "diagnostics": list})))
}
