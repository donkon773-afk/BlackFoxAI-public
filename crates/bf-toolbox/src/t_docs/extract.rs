//! Извлечение текста из документа (hub_files.py `extract_text`, hub_archives.py `_decode`, `_looks_text`,
//! `signature_ext`, `binary_preview`), из памяти. Перенесено из хаба на Rust (`bf-hub/src/files_extract.rs`).

use std::io::Write;
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::arc::{self, Bytes, ARCHIVE_EXT, DOC_EXT};
use super::{native, office};
use crate::catalog::find_program_in_path;
use crate::proc::run_tree;

pub const MAX_TEXT: usize = 32_000_000;
const MAX_PDF_STREAMS: usize = 20000;
const MAX_PDF_STREAM: usize = 16 * 1024 * 1024;
const MAX_PDF_TOTAL: usize = 64 * 1024 * 1024;
const OFFICE_EXT: [&str; 3] = [".docx", ".xlsx", ".pptx"];

/// Текст, вид (text | image | binary) и пометка.
pub type Extracted = (String, &'static str, String);

fn binary_note(ext: &str) -> Option<&'static str> {
    Some(match ext {
        ".doc" => "старый формат Word (.doc) не читается — сохраните как .docx или PDF",
        ".xls" => "старый формат Excel (.xls) не читается — сохраните как .xlsx или CSV",
        ".ppt" => "старый формат PowerPoint (.ppt) не читается — сохраните как .pptx или PDF",
        ".exe" => "исполняемый файл: доступны байты и печатные строки",
        ".dll" => "библиотека: доступны байты и печатные строки",
        ".mp3" | ".wav" => "аудио: распознавание речи для вложений пока не подключено",
        ".mp4" | ".mov" | ".mkv" => "видео: доступен двоичный предпросмотр",
        _ => return None,
    })
}

// ---- кодировки -----------------------------------------------------------------------------------------------------

const CP1251: [u16; 128] = [
    0x0402, 0x0403, 0x201a, 0x0453, 0x201e, 0x2026, 0x2020, 0x2021, 0x20ac, 0x2030, 0x0409, 0x2039,
    0x040a, 0x040c, 0x040b, 0x040f, 0x0452, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014,
    0x0000, 0x2122, 0x0459, 0x203a, 0x045a, 0x045c, 0x045b, 0x045f, 0x00a0, 0x040e, 0x045e, 0x0408,
    0x00a4, 0x0490, 0x00a6, 0x00a7, 0x0401, 0x00a9, 0x0404, 0x00ab, 0x00ac, 0x00ad, 0x00ae, 0x0407,
    0x00b0, 0x00b1, 0x0406, 0x0456, 0x0491, 0x00b5, 0x00b6, 0x00b7, 0x0451, 0x2116, 0x0454, 0x00bb,
    0x0458, 0x0405, 0x0455, 0x0457, 0x0410, 0x0411, 0x0412, 0x0413, 0x0414, 0x0415, 0x0416, 0x0417,
    0x0418, 0x0419, 0x041a, 0x041b, 0x041c, 0x041d, 0x041e, 0x041f, 0x0420, 0x0421, 0x0422, 0x0423,
    0x0424, 0x0425, 0x0426, 0x0427, 0x0428, 0x0429, 0x042a, 0x042b, 0x042c, 0x042d, 0x042e, 0x042f,
    0x0430, 0x0431, 0x0432, 0x0433, 0x0434, 0x0435, 0x0436, 0x0437, 0x0438, 0x0439, 0x043a, 0x043b,
    0x043c, 0x043d, 0x043e, 0x043f, 0x0440, 0x0441, 0x0442, 0x0443, 0x0444, 0x0445, 0x0446, 0x0447,
    0x0448, 0x0449, 0x044a, 0x044b, 0x044c, 0x044d, 0x044e, 0x044f,
];

const CP866: [u16; 128] = [
    0x0410, 0x0411, 0x0412, 0x0413, 0x0414, 0x0415, 0x0416, 0x0417, 0x0418, 0x0419, 0x041a, 0x041b,
    0x041c, 0x041d, 0x041e, 0x041f, 0x0420, 0x0421, 0x0422, 0x0423, 0x0424, 0x0425, 0x0426, 0x0427,
    0x0428, 0x0429, 0x042a, 0x042b, 0x042c, 0x042d, 0x042e, 0x042f, 0x0430, 0x0431, 0x0432, 0x0433,
    0x0434, 0x0435, 0x0436, 0x0437, 0x0438, 0x0439, 0x043a, 0x043b, 0x043c, 0x043d, 0x043e, 0x043f,
    0x2591, 0x2592, 0x2593, 0x2502, 0x2524, 0x2561, 0x2562, 0x2556, 0x2555, 0x2563, 0x2551, 0x2557,
    0x255d, 0x255c, 0x255b, 0x2510, 0x2514, 0x2534, 0x252c, 0x251c, 0x2500, 0x253c, 0x255e, 0x255f,
    0x255a, 0x2554, 0x2569, 0x2566, 0x2560, 0x2550, 0x256c, 0x2567, 0x2568, 0x2564, 0x2565, 0x2559,
    0x2558, 0x2552, 0x2553, 0x256b, 0x256a, 0x2518, 0x250c, 0x2588, 0x2584, 0x258c, 0x2590, 0x2580,
    0x0440, 0x0441, 0x0442, 0x0443, 0x0444, 0x0445, 0x0446, 0x0447, 0x0448, 0x0449, 0x044a, 0x044b,
    0x044c, 0x044d, 0x044e, 0x044f, 0x0401, 0x0451, 0x0404, 0x0454, 0x0407, 0x0457, 0x040e, 0x045e,
    0x00b0, 0x2219, 0x00b7, 0x221a, 0x2116, 0x00a4, 0x25a0, 0x00a0,
];

/// Байт cp1251 с заменой неизвестного (`bytes([b]).decode("cp1251", "replace")`).
pub fn cp1251_char(b: u8) -> char {
    if b < 0x80 {
        return b as char;
    }
    match CP1251[usize::from(b - 0x80)] {
        0 => '\u{fffd}',
        u => char::from_u32(u32::from(u)).unwrap_or('\u{fffd}'),
    }
}

fn single_byte(data: &[u8], table: &[u16; 128]) -> Option<String> {
    let mut out = String::with_capacity(data.len());
    for &b in data {
        if b < 0x80 {
            out.push(b as char);
        } else {
            let u = table[(b - 0x80) as usize];
            if u == 0 {
                return None;
            }
            out.push(char::from_u32(u32::from(u)).unwrap_or('\u{fffd}'));
        }
    }
    Some(out)
}

fn utf16(data: &[u8], le: bool) -> String {
    let units: Vec<u16> = data
        .chunks(2)
        .map(|c| {
            if c.len() < 2 {
                0xfffd
            } else if le {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        })
        .collect();
    let mut s: String = char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{fffd}'))
        .collect();
    if s.starts_with('\u{feff}') {
        s.remove(0);
    }
    s
}

fn utf32(data: &[u8], le: bool) -> String {
    let mut s: String = data
        .chunks(4)
        .map(|c| {
            if c.len() < 4 {
                '\u{fffd}'
            } else {
                let v = if le {
                    u32::from_le_bytes([c[0], c[1], c[2], c[3]])
                } else {
                    u32::from_be_bytes([c[0], c[1], c[2], c[3]])
                };
                char::from_u32(v).unwrap_or('\u{fffd}')
            }
        })
        .collect();
    if s.starts_with('\u{feff}') {
        s.remove(0);
    }
    s
}

/// `hub_archives._decode`: BOM UTF-32/16, затем utf-8-sig, cp1251, cp866.
pub fn decode(data: &[u8]) -> String {
    if data.starts_with(&[0xff, 0xfe, 0, 0]) {
        return utf32(data, true);
    }
    if data.starts_with(&[0, 0, 0xfe, 0xff]) {
        return utf32(data, false);
    }
    if data.starts_with(&[0xff, 0xfe]) {
        return utf16(data, true);
    }
    if data.starts_with(&[0xfe, 0xff]) {
        return utf16(data, false);
    }
    let body = data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(data);
    if let Ok(s) = std::str::from_utf8(body) {
        return s.to_string();
    }
    if let Some(s) = single_byte(data, &CP1251) {
        return s;
    }
    single_byte(data, &CP866).unwrap_or_else(|| String::from_utf8_lossy(data).into_owned())
}

/// `hub_archives._looks_text`.
pub fn looks_text(data: &[u8]) -> bool {
    let head = &data[..data.len().min(8192)];
    if head.starts_with(&[0xff, 0xfe])
        || head.starts_with(&[0xfe, 0xff])
        || head.starts_with(&[0, 0, 0xfe, 0xff])
        || head.starts_with(&[0xef, 0xbb, 0xbf])
    {
        return true;
    }
    if head.contains(&0) {
        return false;
    }
    let bad = head
        .iter()
        .filter(|&&c| (c < 32 && ![9, 10, 12, 13].contains(&c)) || c == 127)
        .count();
    bad <= head.len() / 50
}

/// `hub_archives.signature_ext`.
pub fn signature_ext(head: &[u8]) -> &'static str {
    let table: [(&[u8], &str); 8] = [
        (b"Rar!\x1a\x07\x00", ".rar"),
        (b"Rar!\x1a\x07\x01\x00", ".rar"),
        (b"7z\xbc\xaf\x27\x1c", ".7z"),
        (b"PK\x03\x04", ".zip"),
        (b"PK\x05\x06", ".zip"),
        (b"\x1f\x8b\x08", ".gz"),
        (b"BZh", ".bz2"),
        (b"\xfd7zXZ\x00", ".xz"),
    ];
    for (prefix, ext) in table {
        if head.starts_with(prefix) {
            return ext;
        }
    }
    if head.len() >= 262 && &head[257..262] == b"ustar" {
        ".tar"
    } else {
        ""
    }
}

/// `hub_files.image_format`.
pub fn image_format(head: &[u8]) -> &'static str {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return ".png";
    }
    if head.starts_with(b"\xff\xd8\xff") {
        return ".jpg";
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return ".gif";
    }
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return ".webp";
    }
    if head.len() >= 30
        && &head[..2] == b"BM"
        && [b"\x28\0\0\0", b"\x6c\0\0\0", b"\x7c\0\0\0"]
            .contains(&&[head[14], head[15], head[16], head[17]])
    {
        return ".bmp";
    }
    ""
}

fn image_description(ext: &str, head: &[u8]) -> String {
    let (mut w, mut h) = (0i64, 0i64);
    if ext == ".png" && head.len() >= 24 && &head[12..16] == b"IHDR" {
        w = i64::from(u32::from_be_bytes([head[16], head[17], head[18], head[19]]));
        h = i64::from(u32::from_be_bytes([head[20], head[21], head[22], head[23]]));
    } else if ext == ".gif" && head.len() >= 10 {
        w = i64::from(u16::from_le_bytes([head[6], head[7]]));
        h = i64::from(u16::from_le_bytes([head[8], head[9]]));
    } else if ext == ".bmp" && head.len() >= 26 {
        w = i64::from(i32::from_le_bytes([head[18], head[19], head[20], head[21]]));
        h = i64::from(i32::from_le_bytes([head[22], head[23], head[24], head[25]])).abs();
    }
    let dims = if w > 0 && h > 0 {
        format!(", {w} × {h} пикселей")
    } else {
        String::new()
    };
    format!(
        "Изображение {}{dims}. Исходные пиксели доступны подключениям с поддержкой изображений.",
        ext[1..].to_uppercase()
    )
}

/// `hub_archives.binary_preview`.
pub fn binary_preview(head: &[u8], size: u64) -> String {
    let sample = &head[..head.len().min(4096)];
    let n = 64.min(size as usize).min(sample.len());
    let hex: Vec<String> = sample[..sample.len().min(64)]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut parts = vec![
        format!("Двоичные данные: {size} байт. Первые {n} байт (hex):"),
        hex.join(" "),
    ];
    let mut strings = vec![];
    let mut run = vec![];
    for &b in sample.iter().chain(std::iter::once(&0u8)) {
        if (0x20..=0x7e).contains(&b) {
            run.push(b);
            continue;
        }
        if run.len() >= 5 && strings.len() < 12 {
            strings.push(String::from_utf8_lossy(&run[..run.len().min(160)]).into_owned());
        }
        run.clear();
    }
    if !strings.is_empty() {
        parts.push(format!(
            "Печатные фрагменты первых {} байт:\n{}",
            sample.len(),
            strings.join("\n")
        ));
    }
    parts.join("\n")
}

/// `extract_text`: name — подпись файла для архива.
pub fn extract_text(data: &Bytes, ext: &str, name: &str) -> Extracted {
    finish(extract(data, ext, name, false))
}

/// `extract_text(..., nested=True)`: документ изнутри архива, вложенные архивы не раскрываются.
pub fn extract_text_nested(data: &Bytes, ext: &str) -> Extracted {
    finish(extract(data, ext, "", true))
}

fn finish(r: Result<Extracted, String>) -> Extracted {
    let (mut text, kind, mut note) =
        r.unwrap_or_else(|e| (String::new(), "binary", format!("не удалось прочитать: {e}")));
    if let Some((at, _)) = text.char_indices().nth(MAX_TEXT) {
        text.truncate(at);
        let cut = format!("текст обрезан до {MAX_TEXT} символов");
        note = if note.is_empty() { cut } else { format!("{note}; {cut}") };
    }
    (text, kind, note)
}

fn extract(data: &Bytes, ext: &str, name: &str, nested: bool) -> Result<Extracted, String> {
    let mut ext = ext.to_lowercase();
    let head = &data[..data.len().min(8192)];
    let fmt = signature_ext(head);
    let zip_doc = OFFICE_EXT.contains(&ext.as_str()) || DOC_EXT.contains(&ext.as_str());
    // DOCX, ODF и EPUB — контейнеры ZIP со своим разбором
    if !fmt.is_empty() && !(fmt == ".zip" && zip_doc) {
        ext = fmt.to_string();
    } else if head.starts_with(b"%PDF-") {
        ext = ".pdf".into();
    }
    let ext = ext.as_str();
    let img = image_format(head);
    if !img.is_empty() {
        return Ok((image_description(img, head), "image", String::new()));
    }
    if ARCHIVE_EXT.contains(&ext) {
        if nested {
            return Ok((String::new(), "binary", "вложенный архив не раскрывается".into()));
        }
        return Ok(native::preview(data, ext, name));
    }
    let arc = |e: arc::ArcErr| e.message().to_string();
    if OFFICE_EXT.contains(&ext) || [".odt", ".ods", ".odp", ".epub"].contains(&ext) {
        arc::check_zip_catalog(data, arc::MAX_ENTRIES).map_err(arc)?;
    }
    if DOC_EXT.contains(&ext) {
        let (text, note) = arc::doc_text(data, ext).map_err(arc)?;
        return Ok((text, "text", note));
    }
    if ext == ".pdf" {
        let (text, note) = pdf(data);
        return Ok((text, "text", note));
    }
    if OFFICE_EXT.contains(&ext) {
        let text = office::text(data, ext).map_err(|e| e.to_string())?;
        return Ok((text, "text", String::new()));
    }
    // архив с необычным расширением (whl, nupkg, crx…)
    if !nested && arc::is_zipfile(data).map_err(arc)? {
        return Ok(native::preview(data, ".zip", name));
    }
    if head.is_empty() {
        return Ok((String::new(), "text", "пустой файл (0 байт)".into()));
    }
    if looks_text(head) && binary_note(ext).is_none() {
        return Ok((decode(data), "text", String::new()));
    }
    let note = binary_note(ext).unwrap_or("для этого двоичного формата доступен предпросмотр байтов");
    let digest = hex::encode(Sha256::digest(data));
    let preview = format!("{}\nSHA-256: {digest}", binary_preview(head, data.len() as u64));
    Ok((preview, "binary", note.to_string()))
}

// ---- PDF -----------------------------------------------------------------------------------------------------------

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > hay.len() || needle.is_empty() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Тела потоков между `stream\r?\n` и ближайшим `\nendstream`.
fn pdf_streams(raw: &[u8]) -> Vec<&[u8]> {
    let mut out = vec![];
    let mut pos = 0;
    loop {
        let Some(s) = find(raw, b"stream", pos).map(|mut s| loop {
            // stream\r?\n
            let after = s + 6;
            if raw.get(after) == Some(&b'\n') {
                break Some(after + 1);
            }
            if raw.get(after) == Some(&b'\r') && raw.get(after + 1) == Some(&b'\n') {
                break Some(after + 2);
            }
            match find(raw, b"stream", s + 1) {
                Some(n) => s = n,
                None => break None,
            }
        }) else {
            return out;
        };
        let Some(start) = s else { return out };
        let Some(stop) = find(raw, b"\nendstream", start) else {
            return out;
        };
        pos = stop + 10;
        let end = if stop > 0 && raw[stop - 1] == 13 {
            stop - 1
        } else {
            stop
        };
        out.push(&raw[start..end.max(start)]);
    }
}

/// `_inflate` -> (данные, уместились ли).
fn inflate(data: &[u8], limit: usize) -> (Vec<u8>, bool) {
    let mut d = flate2::Decompress::new(true);
    let mut out = Vec::with_capacity(limit.min(1 << 20));
    let mut eof = false;
    let mut failed = false;
    loop {
        if out.len() >= limit {
            break;
        }
        let want = (limit - out.len()).min(1 << 20);
        out.reserve(want);
        let before_in = d.total_in();
        let before_out = d.total_out();
        let input = &data[(d.total_in() as usize).min(data.len())..];
        match d.decompress_vec(input, &mut out, flate2::FlushDecompress::None) {
            Ok(flate2::Status::StreamEnd) => {
                eof = true;
                break;
            }
            Ok(_) => {
                if d.total_in() == before_in && d.total_out() == before_out {
                    break;
                }
            }
            Err(_) => {
                failed = true;
                break;
            }
        }
        if out.len() > limit {
            out.truncate(limit);
        }
    }
    if failed {
        out.clear();
    }
    if eof {
        return (out, true);
    }
    if out.len() >= limit {
        out.truncate(limit);
        return (out, false);
    }
    (data[..data.len().min(limit)].to_vec(), data.len() <= limit)
}

fn pdf_strings(body: &[u8]) -> Vec<&[u8]> {
    let mut parts = vec![];
    let mut pos = 0;
    loop {
        let Some(start) = find(body, b"(", pos) else {
            return parts;
        };
        let mut stop = find(body, b")", start + 1);
        while let Some(s) = stop {
            if s > 0 && body[s - 1] == 0x5c {
                stop = find(body, b")", s + 1);
            } else {
                break;
            }
        }
        let Some(stop) = stop else { return parts };
        parts.push(&body[start + 1..stop]);
        pos = stop + 1;
    }
}

/// Поиск `<close>\s*<op>` с позиции from -> (начало, конец).
fn show_end(data: &[u8], from: usize, close: u8, op: &[u8]) -> Option<(usize, usize)> {
    let mut i = from;
    while i < data.len() {
        let p = data[i..].iter().position(|&b| b == close)? + i;
        let mut j = p + 1;
        while j < data.len() && is_ws(data[j]) {
            j += 1;
        }
        if data[j..].starts_with(op) {
            return Some((p, j + op.len()));
        }
        i = p + 1;
    }
    None
}

fn pdf_shown(data: &[u8]) -> Vec<Vec<u8>> {
    let mut chunks = vec![];
    let pos_of = |b: u8, from: usize| {
        data.get(from..)
            .and_then(|d| d.iter().position(|&x| x == b))
            .map(|p| p + from)
    };
    let (mut square, mut round) = (pos_of(b'[', 0), pos_of(b'(', 0));
    while square.is_some() || round.is_some() {
        let is_array = match (square, round) {
            (_, None) => true,
            (Some(s), Some(r)) => s < r,
            (None, Some(_)) => false,
        };
        let start = if is_array {
            square.unwrap()
        } else {
            round.unwrap()
        };
        let end = if is_array {
            show_end(data, start + 1, b']', b"TJ")
        } else {
            show_end(data, start + 1, b')', b"Tj")
        };
        let Some((e0, e1)) = end else {
            if is_array {
                square = None;
            } else {
                round = None;
            }
            continue;
        };
        if is_array {
            chunks.push(pdf_strings(&data[start + 1..e0]).concat());
        } else {
            chunks.push(data[start + 1..e0].to_vec());
        }
        let pos = e1;
        if square.is_some_and(|s| s < pos) {
            square = pos_of(b'[', pos);
        }
        if round.is_some_and(|r| r < pos) {
            round = pos_of(b'(', pos);
        }
    }
    chunks
}

fn replace_bytes(data: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

fn pdf_rough(raw: &[u8]) -> (Vec<u8>, bool) {
    let mut chunks: Vec<u8> = vec![];
    let (mut left, mut whole) = (MAX_PDF_TOTAL as i64, true);
    for (count, body) in pdf_streams(raw).into_iter().enumerate() {
        if count >= MAX_PDF_STREAMS || left <= 0 {
            whole = false;
            break;
        }
        let (data, fits) = inflate(body, MAX_PDF_STREAM.min(left as usize));
        whole = whole && fits;
        left -= data.len() as i64;
        for c in pdf_shown(&data) {
            chunks.extend_from_slice(&c);
        }
        chunks.push(b'\n');
    }
    let text = replace_bytes(&chunks, b"\\(", b"(");
    let text = replace_bytes(&text, b"\\)", b")");
    let text = replace_bytes(&text, b"\\n", b"\n");
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i] == b'\n' {
            let mut j = i;
            while j < text.len() && text[j] == b'\n' {
                j += 1;
            }
            if j - i >= 3 {
                out.extend_from_slice(b"\n\n");
            } else {
                out.extend_from_slice(&text[i..j]);
            }
            i = j;
        } else {
            out.push(text[i]);
            i += 1;
        }
    }
    (out, whole)
}

/// Временный файл: pdftotext читает только с диска.
struct Temp(std::path::PathBuf);

impl Temp {
    fn write(data: &[u8], ext: &str) -> std::io::Result<Temp> {
        let mut tag = [0u8; 8];
        getrandom::fill(&mut tag).map_err(std::io::Error::other)?;
        let path = std::env::temp_dir().join(format!("bf-doc-{}{ext}", hex::encode(tag)));
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        let temp = Temp(path);
        f.write_all(data)?;
        Ok(temp)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn pdftotext(data: &[u8]) -> Option<String> {
    let exe = find_program_in_path("pdftotext")?;
    let temp = Temp::write(data, ".pdf").ok()?;
    let argv = [&exe, "-layout", "-enc", "UTF-8", temp.0.to_str()?, "-"].map(String::from);
    let done = run_tree(&argv, Duration::from_secs(60), None, None).ok()?;
    let found = done.code == Some(0) && done.stdout.iter().any(|&b| !is_ws(b));
    found.then(|| String::from_utf8_lossy(&done.stdout).into_owned())
}

fn pdf(data: &[u8]) -> (String, String) {
    if let Some(text) = pdftotext(data) {
        return (text, "pdftotext".into());
    }
    let (text, whole) = pdf_rough(data);
    let mut note = "грубый разбор (установите poppler/pdftotext для точного текста)".to_string();
    if !whole {
        note += "; текст неполный: файл превысил предел разбора";
    }
    (arc::py_strip(&decode(&text)).to_string(), note)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_like_python() {
        assert_eq!(decode(&[0xcf, 0xf0, 0xe8, 0xe2, 0xe5, 0xf2]), "Привет");
        let u16le: Vec<u8> = "\u{feff}Привет".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode(&u16le), "Привет");
        assert!(looks_text(b"hello\n") && !looks_text(b"a\0b"));
    }

    #[test]
    fn rough_pdf() {
        let raw = b"%PDF-1.4\n1 0 obj<<>>stream\nBT (Hello) Tj [(Wor) 10 (ld)] TJ (\\(x\\)) Tj ET\nendstream\n";
        let (t, whole) = pdf_rough(raw);
        assert!(whole);
        assert_eq!(String::from_utf8_lossy(&t).trim(), "HelloWorld(x)");
        // сжатый поток и поток, который распаковывается больше предела
        let pack = |d: &[u8]| {
            let mut e = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::best());
            e.write_all(d).unwrap();
            [b"stream\r\n".as_slice(), &e.finish().unwrap(), b"\r\nendstream\n"].concat()
        };
        let (t, whole) = pdf_rough(&pack("(Привет) Tj".as_bytes()));
        assert_eq!((decode(&t).trim(), whole), ("Привет", true));
        let (t, whole) = pdf_rough(&pack(&vec![b' '; MAX_PDF_STREAM + 10]));
        assert!(!whole && t.len() < 10, "бомба обрезана по пределу потока");
    }

    #[test]
    fn temp_file_is_removed() {
        let t = Temp::write(b"x", ".pdf").unwrap();
        let path = t.0.clone();
        assert!(path.is_file());
        drop(t);
        assert!(!path.exists());
    }
}
