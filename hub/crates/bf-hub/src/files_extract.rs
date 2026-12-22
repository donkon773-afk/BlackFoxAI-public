//! Извлечение текста из приложенных файлов (hub_files.py `extract_text`, hub_archives.py `_decode`,
//! `_looks_text`, `signature_ext`, `binary_preview`).
//!
//! Перенесено: текст (UTF-8/16/32, cp1251, cp866), изображения (описание и размеры), PDF (`pdftotext`, иначе грубый
//! разбор потоков), DOCX/XLSX/PPTX (свой разбор ZIP и XML с пределами объёма), двоичный предпросмотр с SHA-256.
//! Архивы (zip/tar/gz/bz2/xz, RAR/7z) разбирает отдельный ограниченный процесс (`archive_worker`, как
//! hub_archive_native.py), ODF/EPUB/RTF — `archives::doc_text` (hub_archives.py).

use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

pub const MAX_TEXT: usize = 32_000_000;
const MAX_PDF_STREAMS: usize = 20000;
const MAX_PDF_STREAM: usize = 16 * 1024 * 1024;
const MAX_PDF_TOTAL: usize = 64 * 1024 * 1024;
const MAX_OFFICE_PARTS: usize = 2000;
const MAX_OFFICE_TOTAL: usize = 128 * 1024 * 1024;
const MAX_OFFICE_EVENTS: i64 = 8_000_000;
const MAX_ZIP_ENTRIES: usize = crate::archives::MAX_ENTRIES;
const OFFICE_CUT: &str = "… (обрезано: документ превысил предел разбора)";

const OFFICE_EXT: [&str; 3] = [".docx", ".xlsx", ".pptx"];
use crate::archives::{ARCHIVE_EXT, DOC_EXT};

pub fn image_mime(ext: &str) -> Option<&'static str> {
    Some(match ext {
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".webp" => "image/webp",
        ".gif" => "image/gif",
        ".bmp" => "image/bmp",
        _ => return None,
    })
}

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
    if data.len() % 2 == 1 && s.ends_with('\u{fffd}') {
        // нечётный хвост — один символ замены, как у Python
    }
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

fn sha256_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// `extract_text` -> (текст, kind: text | image | binary, пометка). name — подпись файла для архива.
pub fn extract_text(path: &Path, ext: &str, name: &str) -> (String, &'static str, String) {
    finish(extract(path, ext, name, false))
}

/// `extract_text(..., nested=True)`: документ изнутри архива, вложенные архивы не раскрываются.
pub fn extract_text_nested(path: &Path, ext: &str) -> (String, &'static str, String) {
    finish(extract(path, ext, "", true))
}

fn finish(r: Result<(String, &'static str, String), String>) -> (String, &'static str, String) {
    let (mut text, kind, mut note) = match r {
        Ok(r) => r,
        Err(e) => (
            String::new(),
            "binary",
            format!("не удалось прочитать: {e}"),
        ),
    };
    if text.chars().count() > MAX_TEXT {
        text = text.chars().take(MAX_TEXT).collect();
        let cut = format!("текст обрезан до {MAX_TEXT} символов");
        note = if note.is_empty() {
            cut
        } else {
            format!("{note}; {cut}")
        };
    }
    (text, kind, note)
}

fn extract(
    path: &Path,
    ext: &str,
    name: &str,
    nested: bool,
) -> Result<(String, &'static str, String), String> {
    use crate::archives;
    let mut ext = ext.to_lowercase();
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let mut head = vec![0u8; 8192];
    let n = {
        let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let mut n = 0;
        while n < head.len() {
            let k = f.read(&mut head[n..]).map_err(|e| e.to_string())?;
            if k == 0 {
                break;
            }
            n += k;
        }
        n
    };
    head.truncate(n);
    let fmt = signature_ext(&head);
    // DOCX, ODF и EPUB — контейнеры ZIP со своим разбором
    if !fmt.is_empty()
        && !(fmt == ".zip"
            && (OFFICE_EXT.contains(&ext.as_str()) || DOC_EXT.contains(&ext.as_str())))
    {
        ext = fmt.to_string();
    } else if head.starts_with(b"%PDF-") {
        ext = ".pdf".into();
    }
    let img = image_format(&head);
    if !img.is_empty() {
        return Ok((image_description(img, &head), "image", String::new()));
    }
    let label = || {
        if name.is_empty() {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            name.to_string()
        }
    };
    if ARCHIVE_EXT.contains(&ext.as_str()) {
        if nested {
            return Ok((
                String::new(),
                "binary",
                "вложенный архив не раскрывается".into(),
            ));
        }
        return Ok(crate::archive_worker::preview(path, &ext, &label()));
    }
    let arc = |e: archives::ArcErr| e.message().to_string();
    if OFFICE_EXT.contains(&ext.as_str())
        || [".odt", ".ods", ".odp", ".epub"].contains(&ext.as_str())
    {
        archives::check_zip_catalog(path, archives::MAX_ENTRIES).map_err(arc)?;
    }
    if DOC_EXT.contains(&ext.as_str()) {
        let (text, note) = archives::doc_text(path, &ext).map_err(arc)?;
        return Ok((text, "text", note));
    }
    if ext == ".pdf" {
        let (text, note) = pdf(path)?;
        return Ok((text, "text", note));
    }
    if OFFICE_EXT.contains(&ext.as_str()) {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        let z = Zip::open(&data)?;
        let text = match ext.as_str() {
            ".docx" => docx(&z)?,
            ".xlsx" => xlsx(&z)?,
            _ => pptx(&z)?,
        };
        return Ok((text, "text", String::new()));
    }
    // архив с необычным расширением (whl, nupkg, crx…)
    if !nested && archives::is_zipfile(path).map_err(arc)? {
        return Ok(crate::archive_worker::preview(path, ".zip", &label()));
    }
    if head.is_empty() {
        return Ok((String::new(), "text", "пустой файл (0 байт)".into()));
    }
    if looks_text(&head) && binary_note(&ext).is_none() {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        return Ok((decode(&data), "text", String::new()));
    }
    let note =
        binary_note(&ext).unwrap_or("для этого двоичного формата доступен предпросмотр байтов");
    let preview = binary_preview(&head, size)
        + "\nSHA-256: "
        + &sha256_file(path).map_err(|e| e.to_string())?;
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

fn which(exe: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for name in [exe.to_string(), format!("{exe}.exe")] {
            let p = dir.join(&name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn pdf(path: &Path) -> Result<(String, String), String> {
    if let Some(exe) = which("pdftotext") {
        let child = std::process::Command::new(exe)
            .args(["-layout", "-enc", "UTF-8"])
            .arg(path)
            .arg("-")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Ok(mut child) = child {
            let mut out = vec![];
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            let mut stdout = child.stdout.take();
            let reader = std::thread::spawn(move || {
                let mut buf = vec![];
                if let Some(s) = stdout.as_mut() {
                    let _ = s.read_to_end(&mut buf);
                }
                buf
            });
            let status = loop {
                match child.try_wait() {
                    Ok(Some(st)) => break Some(st),
                    Ok(None) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(50))
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                }
            };
            if let Ok(b) = reader.join() {
                out = b;
            }
            if status.is_some_and(|s| s.success()) && out.iter().any(|b| !b.is_ascii_whitespace()) {
                return Ok((
                    String::from_utf8_lossy(&out).into_owned(),
                    "pdftotext".into(),
                ));
            }
        }
    }
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    let (text, whole) = pdf_rough(&raw);
    let note = "грубый разбор (установите poppler/pdftotext для точного текста)";
    let text = decode(&text).trim().to_string();
    Ok((
        text,
        if whole {
            note.to_string()
        } else {
            format!("{note}; текст неполный: файл превысил предел разбора")
        },
    ))
}

// ---- ZIP (только чтение частей Office) ------------------------------------------------------------------------------

struct Entry {
    name: String,
    method: u16,
    flags: u16,
    csize: usize,
    usize_: usize,
    offset: usize,
}

struct Zip<'a> {
    data: &'a [u8],
    entries: Vec<Entry>,
}

fn u16_at(d: &[u8], p: usize) -> Option<u16> {
    d.get(p..p + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(d: &[u8], p: usize) -> Option<u32> {
    d.get(p..p + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

impl<'a> Zip<'a> {
    fn open(data: &'a [u8]) -> Result<Zip<'a>, String> {
        let lo = data.len().saturating_sub(22 + 65535);
        let mut eocd = None;
        let mut i = data.len().saturating_sub(22);
        loop {
            if data.get(i..i + 4) == Some(b"PK\x05\x06") {
                eocd = Some(i);
                break;
            }
            if i == lo {
                break;
            }
            i -= 1;
        }
        let e = eocd.ok_or("нет оглавления ZIP")?;
        let total = usize::from(u16_at(data, e + 10).ok_or("повреждено оглавление ZIP")?);
        let size = u32_at(data, e + 12).ok_or("повреждено оглавление ZIP")? as usize;
        let start = u32_at(data, e + 16).ok_or("повреждено оглавление ZIP")? as usize;
        if size > 4 * 1024 * 1024 || total > MAX_ZIP_ENTRIES {
            return Err("оглавление ZIP превышает предел разбора".into());
        }
        if start == 0xffff_ffff || total == 0xffff {
            return Err("ZIP64 не поддерживается Rust-хабом".into());
        }
        let mut pos = e.checked_sub(size).ok_or("повреждено оглавление ZIP")?;
        let mut entries = vec![];
        let end = pos + size;
        while pos < end {
            if data.get(pos..pos + 4) != Some(b"PK\x01\x02") {
                return Err("повреждена запись оглавления ZIP".into());
            }
            let flags = u16_at(data, pos + 8).ok_or("повреждена запись оглавления ZIP")?;
            let method = u16_at(data, pos + 10).ok_or("повреждена запись оглавления ZIP")?;
            let csize = u32_at(data, pos + 20).ok_or("повреждена запись оглавления ZIP")? as usize;
            let usz = u32_at(data, pos + 24).ok_or("повреждена запись оглавления ZIP")? as usize;
            let nl = usize::from(u16_at(data, pos + 28).ok_or("повреждена запись оглавления ZIP")?);
            let xl = usize::from(u16_at(data, pos + 30).ok_or("повреждена запись оглавления ZIP")?);
            let cl = usize::from(u16_at(data, pos + 32).ok_or("повреждена запись оглавления ZIP")?);
            let offset = u32_at(data, pos + 42).ok_or("повреждена запись оглавления ZIP")? as usize;
            let name = data
                .get(pos + 46..pos + 46 + nl)
                .ok_or("некорректная длина записи ZIP")?;
            entries.push(Entry {
                name: String::from_utf8_lossy(name).into_owned(),
                method,
                flags,
                csize,
                usize_: usz,
                offset,
            });
            if entries.len() > MAX_ZIP_ENTRIES {
                return Err("превышен предел записей ZIP".into());
            }
            pos += 46 + nl + xl + cl;
        }
        Ok(Zip { data, entries })
    }

    fn names(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.name.as_str()).collect()
    }

    /// Часть архива после распаковки, не больше budget байт.
    fn read(&self, name: &str, budget: &mut i64) -> Result<Vec<u8>, String> {
        let e = self
            .entries
            .iter()
            .find(|e| e.name == name)
            .ok_or_else(|| format!("There is no item named '{name}' in the archive"))?;
        if e.flags & 1 != 0 {
            return Err("часть зашифрована".into());
        }
        let p = e.offset;
        if self.data.get(p..p + 4) != Some(b"PK\x03\x04") {
            return Err("повреждён локальный заголовок ZIP".into());
        }
        let nl = usize::from(u16_at(self.data, p + 26).ok_or("повреждён локальный заголовок ZIP")?);
        let xl = usize::from(u16_at(self.data, p + 28).ok_or("повреждён локальный заголовок ZIP")?);
        let start = p + 30 + nl + xl;
        let raw = self
            .data
            .get(start..start + e.csize)
            .ok_or("часть ZIP обрывается")?;
        let limit = (*budget).max(0) as usize;
        let out = match e.method {
            0 => raw[..raw.len().min(limit + 1)].to_vec(),
            8 => {
                let mut d = flate2::read::DeflateDecoder::new(raw);
                let mut out = vec![];
                (&mut d)
                    .take(limit as u64 + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| e.to_string())?;
                out
            }
            _ => return Err("метод сжатия части не поддерживается, в Office это deflate".into()),
        };
        let _ = e.usize_;
        *budget -= out.len() as i64;
        if *budget < 0 {
            return Err(format!(
                "документ после распаковки больше {} МБ",
                MAX_OFFICE_TOTAL / (1024 * 1024)
            ));
        }
        Ok(out)
    }
}

// ---- XML (без DOCTYPE и сущностей из него) --------------------------------------------------------------------------

enum Tok<'a> {
    Start(&'a str, &'a str, bool), // локальное имя, атрибуты, самозакрытый
    End(&'a str),
    Text(String),
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(j) = rest.find(';').filter(|&j| j <= 12) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..j];
        let ch = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[j + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

struct Xml<'a> {
    s: &'a str,
    pos: usize,
    events: i64,
}

impl<'a> Xml<'a> {
    fn new(data: &'a [u8]) -> Result<Xml<'a>, String> {
        let s = std::str::from_utf8(data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(data))
            .map_err(|_| "часть документа не в кодировке UTF-8".to_string())?;
        Ok(Xml {
            s,
            pos: 0,
            events: MAX_OFFICE_EVENTS,
        })
    }

    /// Следующий токен; Err — отказ (DOCTYPE) или предел; Ok(None) — конец или сломанный XML.
    fn next(&mut self) -> Result<Option<Tok<'a>>, String> {
        loop {
            let s = self.s;
            if self.pos >= s.len() {
                return Ok(None);
            }
            self.events -= 1;
            if self.events < 0 {
                return Err(format!(
                    "в документе больше {MAX_OFFICE_EVENTS} событий разбора"
                ));
            }
            let rest = &s[self.pos..];
            if !rest.starts_with('<') {
                let n = rest.find('<').unwrap_or(rest.len());
                self.pos += n;
                return Ok(Some(Tok::Text(unescape(&rest[..n]))));
            }
            if rest.starts_with("<!--") {
                let Some(n) = rest.find("-->") else {
                    return Ok(None);
                };
                self.pos += n + 3;
                continue;
            }
            if rest.starts_with("<![CDATA[") {
                let Some(n) = rest.find("]]>") else {
                    return Ok(None);
                };
                self.pos += n + 3;
                return Ok(Some(Tok::Text(rest[9..n].to_string())));
            }
            if let Some(decl) = rest.strip_prefix("<!") {
                if decl.trim_start().to_uppercase().starts_with("DOCTYPE") {
                    return Err(
                        "в документе есть объявление DOCTYPE, в Office его не бывает".into(),
                    );
                }
                let Some(n) = rest.find('>') else {
                    return Ok(None);
                };
                self.pos += n + 1;
                continue;
            }
            if rest.starts_with("<?") {
                let Some(n) = rest.find("?>") else {
                    return Ok(None);
                };
                self.pos += n + 2;
                continue;
            }
            // тег: '>' внутри значения атрибута в кавычках не закрывает его
            let b = rest.as_bytes();
            let mut i = 1;
            let mut quote = 0u8;
            while i < b.len() {
                let c = b[i];
                if quote != 0 {
                    if c == quote {
                        quote = 0;
                    }
                } else if c == b'"' || c == b'\'' {
                    quote = c;
                } else if c == b'>' {
                    break;
                }
                i += 1;
            }
            if i >= b.len() {
                return Ok(None);
            }
            let inner = &rest[1..i];
            self.pos += i + 1;
            if let Some(name) = inner.strip_prefix('/') {
                return Ok(Some(Tok::End(local(name.trim()))));
            }
            let selfc = inner.ends_with('/');
            let inner = inner.strip_suffix('/').unwrap_or(inner);
            let (name, attrs) = match inner.find(|c: char| c.is_whitespace()) {
                Some(k) => (&inner[..k], &inner[k..]),
                None => (inner, ""),
            };
            return Ok(Some(Tok::Start(local(name), attrs, selfc)));
        }
    }
}

fn attr(attrs: &str, name: &str) -> Option<String> {
    let mut rest = attrs;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let q = after.chars().next()?;
        if q != '"' && q != '\'' {
            return None;
        }
        let end = after[1..].find(q)? + 1;
        if key == name {
            return Some(unescape(&after[1..end]));
        }
        rest = &after[end + 1..];
    }
    None
}

struct TextBudget(i64);

impl TextBudget {
    fn keep(&mut self, s: &str) -> Result<(), String> {
        self.0 -= s.chars().count() as i64;
        if self.0 < 0 {
            return Err(format!("текст документа длиннее {MAX_TEXT} символов"));
        }
        Ok(())
    }
}

fn docx(z: &Zip<'_>) -> Result<String, String> {
    let mut budget = MAX_OFFICE_TOTAL as i64;
    let data = z.read("word/document.xml", &mut budget)?;
    let mut x = Xml::new(&data)?;
    let mut tb = TextBudget(MAX_TEXT as i64);
    let (mut paras, mut text): (Vec<String>, Vec<String>) = (vec![], vec![]);
    let (mut opened, mut in_t) = (0usize, 0usize);
    let mut cur_t = String::new();
    loop {
        let Some(tok) = x.next()? else {
            if opened > 0 {
                paras.push(text.concat());
            }
            break;
        };
        match tok {
            Tok::Start(name, _, selfc) => {
                if selfc {
                    // пустой абзац верхнего уровня — пустая строка, как у ElementTree
                    if name == "p" && opened == 0 {
                        paras.push(text.concat());
                        text.clear();
                    }
                    continue;
                }
                if name == "p" {
                    opened += 1;
                } else if name == "t" {
                    in_t += 1;
                    cur_t.clear();
                }
            }
            Tok::Text(t) => {
                if in_t > 0 {
                    cur_t.push_str(&t);
                }
            }
            Tok::End(name) => {
                if name == "t" && in_t > 0 {
                    in_t -= 1;
                    if !cur_t.is_empty() {
                        tb.keep(&cur_t)?;
                        if opened > 0 {
                            text.push(std::mem::take(&mut cur_t));
                        } else {
                            paras.push(std::mem::take(&mut cur_t));
                        }
                    }
                } else if name == "p" && opened > 0 {
                    opened -= 1;
                    if opened == 0 {
                        paras.push(text.concat());
                        text.clear();
                    }
                }
            }
        }
    }
    Ok(paras.join("\n").trim().to_string())
}

fn xlsx(z: &Zip<'_>) -> Result<String, String> {
    const MAX_ROWS: usize = 2000;
    let mut budget = MAX_OFFICE_TOTAL as i64;
    let mut tb = TextBudget(MAX_TEXT as i64);
    let names = z.names();
    let mut shared: Vec<String> = vec![];
    if names.contains(&"xl/sharedStrings.xml") {
        let data = z.read("xl/sharedStrings.xml", &mut budget)?;
        let mut x = Xml::new(&data)?;
        let (mut in_si, mut in_t) = (false, 0usize);
        let mut cur = String::new();
        while let Some(tok) = x.next()? {
            match tok {
                Tok::Start("si", _, selfc) => {
                    if selfc {
                        shared.push(String::new());
                    } else {
                        in_si = true;
                        cur.clear();
                    }
                }
                Tok::Start("t", _, false) if in_si => in_t += 1,
                Tok::Text(t) if in_si && in_t > 0 => cur.push_str(&t),
                Tok::End("t") if in_t > 0 => in_t -= 1,
                Tok::End("si") if in_si => {
                    in_si = false;
                    shared.push(std::mem::take(&mut cur));
                }
                _ => {}
            }
        }
    }
    let mut sheets: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml"))
        .collect();
    sheets.sort();
    let mut out: Vec<String> = vec![];
    let mut rows_total = 0;
    for (i, sn) in sheets.iter().enumerate() {
        if i >= MAX_OFFICE_PARTS || budget <= 0 {
            out.push(OFFICE_CUT.into());
            break;
        }
        let base = sn.rsplit('/').next().unwrap_or(sn);
        out.push(format!("### Лист {}", &base[..base.len() - 4]));
        let data = match z.read(sn, &mut budget) {
            Ok(d) => d,
            Err(e) if e.contains("после распаковки") => {
                out.push(OFFICE_CUT.into());
                break;
            }
            Err(e) => return Err(e),
        };
        let mut x = Xml::new(&data)?;
        let mut cells: Vec<String> = vec![];
        let (mut in_row, mut in_c, mut in_v) = (false, false, 0usize);
        let mut ctype = String::new();
        let mut v: Option<String> = None;
        loop {
            let tok = match x.next() {
                Ok(Some(t)) => t,
                Ok(None) => break,
                Err(e) if e.contains("событий") => {
                    out.push(OFFICE_CUT.into());
                    return Ok(out.join("\n").trim().to_string());
                }
                Err(e) => return Err(e),
            };
            match tok {
                Tok::Start("row", _, selfc) => {
                    if !selfc {
                        in_row = true;
                        cells.clear();
                    }
                }
                Tok::Start("c", attrs, selfc) if in_row => {
                    ctype = attr(attrs, "t").unwrap_or_default();
                    if selfc {
                        cells.push(String::new());
                    } else {
                        in_c = true;
                        v = None;
                    }
                }
                Tok::Start(n, _, selfc) if in_c && (n == "v" || n == "is") => {
                    if selfc {
                        v = Some(String::new());
                    } else {
                        in_v += 1;
                        v = Some(String::new());
                    }
                }
                Tok::Text(t) if in_v > 0 => {
                    if let Some(x) = v.as_mut() {
                        x.push_str(&t);
                    }
                }
                Tok::End(n) if in_v > 0 && (n == "v" || n == "is") => in_v -= 1,
                Tok::End("c") if in_c => {
                    in_c = false;
                    cells.push(match v.take() {
                        None => String::new(),
                        Some(val) if ctype == "s" => val
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|k| shared.get(k).cloned())
                            .unwrap_or(val),
                        Some(val) => val,
                    });
                }
                Tok::End("row") if in_row => {
                    in_row = false;
                    if cells.iter().any(|c| !c.is_empty()) {
                        for c in &cells {
                            tb.keep(c)?;
                        }
                        out.push(cells.join("\t"));
                        rows_total += 1;
                        if rows_total >= MAX_ROWS {
                            out.push(format!("… (обрезано после {MAX_ROWS} строк)"));
                            return Ok(out.join("\n"));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(out.join("\n").trim().to_string())
}

fn pptx(z: &Zip<'_>) -> Result<String, String> {
    let mut budget = MAX_OFFICE_TOTAL as i64;
    let mut tb = TextBudget(MAX_TEXT as i64);
    let num = |n: &str| -> Option<u64> {
        let rest = n.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?;
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            rest.parse().ok()
        } else {
            None
        }
    };
    let mut slides: Vec<(u64, &str)> = z
        .names()
        .into_iter()
        .filter_map(|n| num(n).map(|k| (k, n)))
        .collect();
    slides.sort_by_key(|s| s.0);
    let mut out: Vec<String> = vec![];
    for (i, (_, sn)) in slides.iter().enumerate() {
        let i = i + 1;
        if i > MAX_OFFICE_PARTS {
            out.push(OFFICE_CUT.into());
            break;
        }
        let data = match z.read(sn, &mut budget) {
            Ok(d) => d,
            Err(e) if e.contains("после распаковки") => {
                out.push(OFFICE_CUT.into());
                break;
            }
            Err(e) => return Err(e),
        };
        let mut texts: Vec<String> = vec![];
        let mut x = Xml::new(&data)?;
        let mut in_t = 0usize;
        let mut cur = String::new();
        let mut cut = false;
        loop {
            let tok = match x.next() {
                Ok(Some(t)) => t,
                Ok(None) => break,
                Err(e) if e.contains("DOCTYPE") => return Err(e),
                Err(_) => {
                    cut = true;
                    break;
                }
            };
            match tok {
                Tok::Start("t", _, false) => {
                    in_t += 1;
                    cur.clear();
                }
                Tok::Text(t) if in_t > 0 => cur.push_str(&t),
                Tok::End("t") if in_t > 0 => {
                    in_t -= 1;
                    if !cur.is_empty() {
                        if tb.keep(&cur).is_err() {
                            cut = true;
                            break;
                        }
                        texts.push(std::mem::take(&mut cur));
                    }
                }
                _ => {}
            }
        }
        if cut {
            out.push(OFFICE_CUT.into());
            break;
        }
        let body: Vec<&str> = texts
            .iter()
            .map(String::as_str)
            .filter(|t| !t.trim().is_empty())
            .collect();
        out.push(format!("### Слайд {i}\n{}", body.join("\n")));
    }
    Ok(out.join("\n\n").trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_like_python() {
        assert_eq!(decode("Привет".as_bytes()), "Привет");
        let cp = [0xcf, 0xf0, 0xe8, 0xe2, 0xe5, 0xf2];
        assert_eq!(decode(&cp), "Привет");
        let mut u16le = vec![0xff, 0xfe];
        for u in "Привет".encode_utf16() {
            u16le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode(&u16le), "Привет");
        assert!(looks_text(b"hello\n"));
        assert!(!looks_text(b"a\0b"));
    }

    #[test]
    fn preview_and_signatures() {
        assert_eq!(signature_ext(b"PK\x03\x04rest"), ".zip");
        assert_eq!(image_format(b"\x89PNG\r\n\x1a\nxxxx"), ".png");
        let p = binary_preview(b"\x00\x01hello world\x00", 15);
        assert!(p.contains("00 01 68") && p.contains("hello world"));
    }

    #[test]
    fn pdf_rough_reads_tj() {
        let raw = b"%PDF-1.4\n1 0 obj<<>>stream\nBT (Hello) Tj [(Wor) 10 (ld)] TJ ET\nendstream\n";
        let (t, whole) = pdf_rough(raw);
        assert!(whole);
        assert_eq!(String::from_utf8_lossy(&t).trim(), "HelloWorld");
    }

    #[test]
    fn xml_tokens() {
        let mut x = Xml::new(b"<w:p a=\"1>2\"><w:t>A&amp;B</w:t></w:p>").unwrap();
        let mut seen = vec![];
        while let Some(t) = x.next().unwrap() {
            seen.push(match t {
                Tok::Start(n, _, _) => format!("<{n}"),
                Tok::End(n) => format!("</{n}"),
                Tok::Text(s) => s,
            });
        }
        assert_eq!(seen, ["<p", "<t", "A&B", "</t", "</p"]);
        assert!(Xml::new(b"<!DOCTYPE x><a/>").unwrap().next().is_err());
    }
}
