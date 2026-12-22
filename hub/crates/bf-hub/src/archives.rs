//! Архивы и документы для моделей (hub_archives.py): оглавление и тексты файлов архива с пределами, ODF/EPUB/RTF.
//!
//! Хаб читает записи потоком, ограничивает размер оглавления, число файлов и размер результата. Пути из архива
//! остаются названиями записей: на диск ничего не распаковывается, кроме документа PDF/Office изнутри архива —
//! он, как в Python (`inner_document`), на время разбора лежит во временном файле.
//!
//! Форматы: zip (и всё на нём: jar, apk…), tar, tar.gz/tgz, tar.bz2/tbz2, tar.xz/txz, одиночные .gz/.bz2/.xz.
//! 7z, RAR4 и RAR5 — `archive_worker` (отдельный ограниченный процесс с системной libarchive).
//! Разбор повторяет zipfile/tarfile/gzip/bz2/lzma из Python 3.12: те же пределы, порядок чтения и тексты.
//! Распаковка — только на чистом Rust (flate2 на miniz/zlib-rs, bzip2 на libbz2-rs-sys, lzma-rust2).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::files_extract as fx;

pub const ARCHIVE_EXT: [&str; 12] = [
    ".zip", ".jar", ".apk", ".tar", ".tgz", ".gz", ".bz2", ".tbz2", ".xz", ".txz", ".7z", ".rar",
];
pub const DOC_EXT: [&str; 5] = [".odt", ".ods", ".odp", ".epub", ".rtf"];
pub const MAX_ENTRIES: usize = 5000; // записей оглавления, дальше — счётчик
const MAX_LISTED: usize = 400; // строк оглавления в тексте для модели
pub const MAX_SCAN: i64 = 512 * 1024 * 1024; // байт после распаковки на весь архив
pub const MAX_ENTRY: usize = 4 * 1024 * 1024; // байт одного текстового файла внутри
const MAX_INNER_DOC: usize = 16 * 1024 * 1024; // PDF/Office внутри архива
const MAX_FILES_READ: usize = 300; // файлов внутри, чей текст читается
pub const MAX_OUT: usize = 2_000_000; // символов итогового текста архива

const DOC_INNER: [&str; 9] = [
    ".pdf", ".docx", ".xlsx", ".pptx", ".odt", ".ods", ".odp", ".epub", ".rtf",
];
const IMAGE_HINT: [&str; 10] = [
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".svg", ".ico", ".tif", ".tiff",
];
const EOF_MSG: &str = "Compressed file ended before the end-of-stream marker was reached";

/// Пределы разбора: в отдельный процесс их передаёт хаб, а не запрос загрузки.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub scan: i64,
    pub out: usize,
    pub entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            scan: MAX_SCAN,
            out: MAX_OUT,
            entries: MAX_ENTRIES,
        }
    }
}

/// Исключения Python, от которых зависит ответ.
#[derive(Debug, Clone, PartialEq)]
pub enum ArcErr {
    /// BadZipFile, EOFError, LZMAError, ValueError: `archive_text` отвечает «архив не читается: …»
    Unreadable(String),
    /// OSError: то же, но `is_zipfile` его глотает
    Os(String),
    /// tarfile.ReadError внутри `_tar` — пометка «архив повреждён: …»
    TarRead(String),
    /// Budget — пометка, оглавление остаётся
    Budget(String),
    /// исключение, которое Python не ловит: процесс-декодер падает (zlib.error, NotImplementedError…)
    Crash(String),
}

impl ArcErr {
    pub fn message(&self) -> &str {
        match self {
            ArcErr::Unreadable(m)
            | ArcErr::Os(m)
            | ArcErr::TarRead(m)
            | ArcErr::Budget(m)
            | ArcErr::Crash(m) => m,
        }
    }
}

// ---- строки как в Python --------------------------------------------------------------------------------------------

/// `str.isspace`.
pub fn py_isspace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `str.strip()`.
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(py_isspace)
}

/// `str.isprintable` для одного символа: служебные, форматные, частные, разделители (кроме пробела) и
/// неназначенные плоскости — непечатные.
pub fn py_isprintable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    let u = c as u32;
    let format = matches!(u,
        0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 | 0x8e2 | 0x180e
        | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x2064 | 0x2066..=0x206f | 0xfeff
        | 0xfff9..=0xfffb | 0x110bd | 0x110cd | 0x13430..=0x1343f | 0x1bca0..=0x1bca3
        | 0x1d173..=0x1d17a | 0xe0001 | 0xe0020..=0xe007f);
    let private = matches!(u, 0xe000..=0xf8ff | 0xf0000..=0x10ffff);
    let unassigned = matches!(u, 0xfdd0..=0xfdef | 0x40000..=0xdffff | 0xe0080..=0xe00ff | 0xe01f0..=0xeffff)
        || u & 0xfffe == 0xfffe;
    !(format || private || unassigned)
}

fn py_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn repr_char(out: &mut String, c: char, quote: char) {
    match c {
        '\\' => out.push_str("\\\\"),
        '\t' => out.push_str("\\t"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        c if c == quote => {
            out.push('\\');
            out.push(c);
        }
        c if py_isprintable(c) => out.push(c),
        c if (c as u32) < 0x100 => out.push_str(&format!("\\x{:02x}", c as u32)),
        c if (c as u32) < 0x10000 => out.push_str(&format!("\\u{:04x}", c as u32)),
        c => out.push_str(&format!("\\U{:08x}", c as u32)),
    }
}

/// `repr(str)`.
pub fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        repr_char(&mut out, c, quote);
    }
    out.push(quote);
    out
}

/// `repr(bytes)`.
pub fn py_bytes_repr(b: &[u8]) -> String {
    let quote = if b.contains(&b'\'') && !b.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = format!("b{quote}");
    for &x in b {
        match x {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            x if x as char == quote => {
                out.push('\\');
                out.push(quote);
            }
            0x20..=0x7e => out.push(x as char),
            x => out.push_str(&format!("\\x{x:02x}")),
        }
    }
    out.push(quote);
    out
}

/// UTF-8 с `surrogateescape`: каждый неверный байт — отдельный символ. Такие символы непечатные, и в оглавлении
/// Python всё равно показывает вместо них «�», поэтому здесь сразу U+FFFD.
pub fn utf8_escape(mut b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len());
    loop {
        match std::str::from_utf8(b) {
            Ok(s) => {
                out.push_str(s);
                return out;
            }
            Err(e) => {
                let ok = e.valid_up_to();
                out.push_str(std::str::from_utf8(&b[..ok]).unwrap_or(""));
                let bad = e.error_len().unwrap_or(b.len() - ok);
                for _ in 0..bad {
                    out.push('\u{fffd}');
                }
                b = &b[ok + bad..];
            }
        }
    }
}

/// Текст `UnicodeDecodeError` строгого UTF-8.
fn utf8_strict(b: &[u8]) -> Result<String, String> {
    match std::str::from_utf8(b) {
        Ok(s) => Ok(s.to_string()),
        Err(e) => {
            let at = e.valid_up_to();
            Err(match e.error_len() {
                None if b.len() - at > 1 => format!(
                    "'utf-8' codec can't decode bytes in position {}-{}: unexpected end of data",
                    at,
                    b.len() - 1
                ),
                None => format!(
                    "'utf-8' codec can't decode byte 0x{:02x} in position {at}: unexpected end of data",
                    b[at]
                ),
                Some(_) => {
                    let lead = b[at];
                    let why = if (0xc2..=0xf4).contains(&lead) {
                        "invalid continuation byte"
                    } else {
                        "invalid start byte"
                    };
                    format!("'utf-8' codec can't decode byte 0x{lead:02x} in position {at}: {why}")
                }
            })
        }
    }
}

/// `int(s)` (основание 10): пробелы по краям, знак, подчёркивания между цифрами. Слишком большое — с насыщением.
pub fn py_int(s: &str) -> Option<i128> {
    py_int_base(py_strip(s), 10)
}

fn py_int_base(s: &str, base: u32) -> Option<i128> {
    let (neg, mut body) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if base == 8 {
        if let Some(rest) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
            body = rest.strip_prefix('_').unwrap_or(rest);
        }
    }
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    let mut n: i128 = 0;
    for c in body.chars() {
        if c == '_' {
            continue;
        }
        let d = c.to_digit(base)?;
        n = n
            .saturating_mul(i128::from(base))
            .saturating_add(i128::from(d));
    }
    Some(if neg { -n } else { n })
}

fn sat_i64(n: i128) -> i64 {
    n.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

fn take_chars(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// `_kb`.
fn kb(size: i64) -> String {
    if size < 1024 {
        format!("{size} Б")
    } else if size < 1024 * 1024 {
        format!("{:.0} КБ", size as f64 / 1024.0)
    } else {
        format!("{:.1} МБ", size as f64 / 1024.0 / 1024.0)
    }
}

/// `os.path.splitext(name)[1].lower()` (ntpath на Windows).
fn splitext_lower(name: &str) -> String {
    let seps: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let start = name.rfind(seps).map_or(0, |i| i + 1);
    let base = &name[start..];
    match base.rfind('.') {
        Some(dot) if base[..dot].chars().any(|c| c != '.') => base[dot..].to_lowercase(),
        _ => String::new(),
    }
}

// ---- HTML, RTF, ODF, EPUB --------------------------------------------------------------------------------------------

/// Сравнение символа текста с буквой шаблона при re.I (простые регистровые пары Python, включая ſ, K, ı, İ).
fn ci_eq(c: char, n: char) -> bool {
    c == n
        || c.to_ascii_lowercase() == n
        || (n == 's' && c == '\u{17f}')
        || (n == 'k' && c == '\u{212a}')
        || (n == 'i' && (c == '\u{130}' || c == '\u{131}'))
}

/// Длина (в байтах) совпадения `word` в начале `s` с учётом регистра или без.
fn match_word(s: &str, word: &str, ci: bool) -> Option<usize> {
    let mut it = s.char_indices();
    for n in word.chars() {
        let (_, c) = it.next()?;
        if !(if ci { ci_eq(c, n) } else { c == n }) {
            return None;
        }
    }
    Some(it.next().map_or(s.len(), |(i, _)| i))
}

/// `\b` после имени: следующий символ — не буква/цифра/подчёркивание (или конец).
fn boundary_after(s: &str, at: usize) -> bool {
    s[at..].chars().next().is_none_or(|c| !py_word(c))
}

/// `[^>]{0,2000}>` с позиции `from` -> индекс после `>`.
fn tag_end(s: &str, from: usize) -> Option<usize> {
    let gt = s[from..].find('>')? + from;
    if gt - from <= 2000 || s[from..gt].chars().nth(2000).is_none() {
        Some(gt + 1)
    } else {
        None
    }
}

/// Замена тегов `</?(?:имена)\b[^>]{0,2000}>` (или без `/?`).
fn sub_named(s: &str, names: &[&str], slash: bool, ci: bool, repl: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    while let Some(off) = s[i..].find('<') {
        let lt = i + off;
        let mut j = lt + 1;
        if slash && s[j..].starts_with('/') {
            j += 1;
        }
        let hit = names.iter().find_map(|n| {
            let k = j + match_word(&s[j..], n, ci)?;
            boundary_after(s, k).then_some(k)
        });
        if let Some(end) = hit.and_then(|k| tag_end(s, k)) {
            out.push_str(&s[last..lt]);
            out.push_str(repl);
            last = end;
            i = end;
        } else {
            i = lt + 1;
        }
    }
    out.push_str(&s[last..]);
    out
}

/// `<[^>]{0,2000}>` -> "".
fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    while let Some(off) = s[i..].find('<') {
        let lt = i + off;
        if let Some(end) = tag_end(s, lt + 1) {
            out.push_str(&s[last..lt]);
            last = end;
            i = end;
        } else {
            i = lt + 1;
        }
    }
    out.push_str(&s[last..]);
    out
}

/// `<(script|style)\b.*?</\1>` (re.I | re.S) -> " ".
fn strip_scripts(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    // первое закрытие для имени, найденное от позиции: (имя, откуда искали, где нашлось)
    let mut cache: [(usize, Option<usize>); 2] = [(usize::MAX, None), (usize::MAX, None)];
    let close_of = |s: &str, name: &str, from: usize| -> Option<(usize, usize)> {
        let mut k = from;
        while let Some(off) = s[k..].find("</") {
            let p = k + off;
            if let Some(len) = match_word(&s[p + 2..], name, true) {
                if s[p + 2 + len..].starts_with('>') {
                    return Some((p, p + 2 + len + 1));
                }
            }
            k = p + 2;
        }
        None
    };
    while let Some(off) = s[i..].find('<') {
        let lt = i + off;
        let mut hit = None;
        for (slot, name) in ["script", "style"].into_iter().enumerate() {
            let Some(len) = match_word(&s[lt + 1..], name, true) else {
                continue;
            };
            let k = lt + 1 + len;
            if !boundary_after(s, k) {
                continue;
            }
            let (from, found) = cache[slot];
            let close = if from != usize::MAX && from <= k && found.is_none_or(|f| f >= k) {
                found.and_then(|f| close_of(s, name, f))
            } else {
                let c = close_of(s, name, k);
                cache[slot] = (k, c.map(|x| x.0));
                c
            };
            if let Some((_, end)) = close {
                hit = Some(end);
                break;
            }
        }
        if let Some(end) = hit {
            out.push_str(&s[last..lt]);
            out.push(' ');
            last = end;
            i = end;
        } else {
            i = lt + 1;
        }
    }
    out.push_str(&s[last..]);
    out
}

/// `re.sub(r"[ \t]+", " ", s)`.
fn squeeze_blanks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = false;
    for c in s.chars() {
        if c == ' ' || c == '\t' {
            if !blank {
                out.push(' ');
            }
            blank = true;
        } else {
            out.push(c);
            blank = false;
        }
    }
    out
}

/// `re.sub(r"\n\s*\n+", "\n\n", s)`.
fn squeeze_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while let Some(off) = s[i..].find('\n') {
        let nl = i + off;
        out.push_str(&s[i..nl]);
        // пробельный хвост после перевода строки и последний перевод строки в нём
        let mut last_nl = nl;
        let mut end = nl + 1;
        for (k, c) in s[nl + 1..].char_indices() {
            if !py_isspace(c) {
                break;
            }
            if c == '\n' {
                last_nl = nl + 1 + k;
            }
            end = nl + 1 + k + c.len_utf8();
        }
        let _ = end;
        if last_nl > nl {
            out.push_str("\n\n");
            i = last_nl + 1;
        } else {
            out.push('\n');
            i = nl + 1;
        }
    }
    out.push_str(&s[i..]);
    out
}

/// `html_text`: HTML/XHTML -> текст без XML-разбора (нет и разворота сущностей из DOCTYPE).
pub fn html_text(raw: &str) -> String {
    const BLOCK: [&str; 18] = [
        "p",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "div",
        "li",
        "tr",
        "br",
        "section",
        "article",
        "table",
        "ul",
        "ol",
        "blockquote",
        "pre",
    ];
    let text = strip_scripts(raw);
    let text = sub_named(&text, &BLOCK, true, true, "\n");
    let mut text = strip_tags(&text);
    for (a, b) in [
        ("&nbsp;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&amp;", "&"),
    ] {
        text = text.replace(a, b);
    }
    py_strip(&squeeze_lines(&squeeze_blanks(&text))).to_string()
}

fn rtf_re(p: &str) -> regex::Regex {
    regex::Regex::new(p).expect("rtf regex")
}

/// `rtf_text`: снимаются управляющие слова и группы служебных таблиц, \'xx и \uN раскрываются.
pub fn rtf_text(raw: &[u8]) -> String {
    use std::sync::OnceLock;
    static RES: OnceLock<[regex::Regex; 5]> = OnceLock::new();
    let re = RES.get_or_init(|| {
        [
            rtf_re(r"\{\\\*[^{}]*\}"),
            rtf_re(r"\{\\(?:fonttbl|colortbl|stylesheet|info|pict)[^{}]*(?:\{[^{}]*\}[^{}]*)*\}"),
            rtf_re(r"\\u(-?\d+)\??"),
            rtf_re(r"\\'([0-9a-fA-F]{2})"),
            rtf_re(r"\\[a-zA-Z]+-?\d* ?"),
        ]
    });
    let s: String = raw.iter().map(|&b| b as char).collect();
    let s = re[0].replace_all(&s, "");
    let s = re[1].replace_all(&s, "");
    let s = rtf_breaks(&s);
    let s = re[2].replace_all(&s, |c: &regex::Captures<'_>| {
        let m = &c[1];
        let (neg, digits) = m.strip_prefix('-').map_or((false, m), |d| (true, d));
        let mut v: u32 = 0;
        for ch in digits.chars() {
            v = (v * 10 + ch.to_digit(10).unwrap_or(0)) % 65536;
        }
        if neg {
            v = (65536 - v) % 65536;
        }
        // одиночная суррогатная половина: при записи UTF-8 с "replace" Python даёт «?»
        char::from_u32(v).unwrap_or('?').to_string()
    });
    let s = re[3].replace_all(&s, |c: &regex::Captures<'_>| {
        let b = u8::from_str_radix(&c[1], 16).unwrap_or(0);
        fx::cp1251_char(b).to_string()
    });
    let s = re[4].replace_all(&s, "");
    let s = s
        .replace("\\{", "{")
        .replace("\\}", "}")
        .replace("\\\\", "\\");
    let s: String = s.chars().filter(|&c| c != '{' && c != '}').collect();
    py_strip(&squeeze_lines(&s)).to_string()
}

/// `\\par[d]?\b ?|\\line\b ?` -> "\n".
fn rtf_breaks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    while let Some(off) = s[i..].find('\\') {
        let bs = i + off;
        let rest = &s[bs + 1..];
        let mut end = None;
        if let Some(r) = rest.strip_prefix("par") {
            let k = bs + 4;
            if r.starts_with('d') && boundary_after(s, k + 1) {
                end = Some(k + 1);
            } else if boundary_after(s, k) {
                end = Some(k);
            }
        } else if rest.starts_with("line") && boundary_after(s, bs + 5) {
            end = Some(bs + 5);
        }
        match end {
            Some(mut e) => {
                if s[e..].starts_with(' ') {
                    e += 1;
                }
                out.push_str(&s[last..bs]);
                out.push('\n');
                last = e;
                i = e;
            }
            None => i = bs + 1,
        }
    }
    out.push_str(&s[last..]);
    out
}

/// `odf_text`: content.xml без XML-разбора, абзацы и строки таблиц — с новой строки.
fn odf_text(path: &Path) -> Result<String, ArcErr> {
    let mut z = ZipArchive::open(path)?;
    let i = z.getinfo("content.xml").ok_or_else(|| {
        ArcErr::Crash("\"There is no item named 'content.xml' in the archive\"".into())
    })?;
    let Some(raw) = z.member(i, MAX_INNER_DOC)? else {
        return Ok(String::new());
    };
    let xml = fx::decode(&raw);
    let xml = sub_named(
        &xml,
        &[
            "text:p",
            "text:h",
            "table:table-row",
            "draw:page",
            "text:list-item",
        ],
        true,
        false,
        "\n",
    );
    let xml = sub_named(&xml, &["table:table-cell"], false, false, "\t");
    Ok(html_text(&xml))
}

fn epub_text(path: &Path) -> Result<String, ArcErr> {
    let mut z = ZipArchive::open(path)?;
    let mut names: Vec<usize> = (0..z.infos.len())
        .filter(|&i| {
            let low = z.infos[i].name.to_lowercase();
            low.ends_with(".xhtml") || low.ends_with(".html") || low.ends_with(".htm")
        })
        .take(2000)
        .collect();
    names.sort_by(|&a, &b| z.infos[a].name.cmp(&z.infos[b].name));
    let (mut out, mut used) = (Vec::new(), 0usize);
    for i in names {
        let Some(raw) = z.member(i, MAX_ENTRY)? else {
            continue;
        };
        let text = html_text(&fx::decode(&raw));
        if !text.is_empty() {
            used += text.chars().count();
            out.push(text);
            if used > MAX_OUT {
                break;
            }
        }
    }
    Ok(out.join("\n\n"))
}

/// `doc_text`: документы, которых нет в разборе Office -> (текст, пометка). Ошибка — текст исключения Python.
pub fn doc_text(path: &Path, ext: &str) -> Result<(String, String), ArcErr> {
    let text = match ext {
        ".odt" | ".ods" | ".odp" => odf_text(path)?,
        ".epub" => epub_text(path)?,
        ".rtf" => {
            let mut raw = vec![];
            File::open(path)
                .and_then(|f| f.take(MAX_INNER_DOC as u64).read_to_end(&mut raw))
                .map_err(|e| ArcErr::Os(e.to_string()))?;
            rtf_text(&raw)
        }
        _ => String::new(),
    };
    Ok((text, String::new()))
}

// ---- Reader: оглавление и тексты -----------------------------------------------------------------------------------

/// Текст документа внутри архива (PDF/Office): имя записи и её байты.
pub type Inner<'a> = &'a dyn Fn(&str, &[u8]) -> String;
/// Чтение записи: предел байт -> байты или None (зашифрована, особый метод).
pub type DataFn<'a> = &'a mut dyn FnMut(usize) -> Result<Option<Vec<u8>>, ArcErr>;

/// `Reader`: собирает оглавление и тексты файлов архива с пределами.
pub struct Reader<'a> {
    inner: Inner<'a>,
    lim: Limits,
    rows: Vec<String>,
    texts: Vec<String>,
    pub notes: Vec<String>,
    files: usize,
    dirs: usize,
    read: usize,
    pub total: i64,
    out: usize,
}

impl<'a> Reader<'a> {
    pub fn new(inner: Inner<'a>, lim: Limits) -> Self {
        Reader {
            inner,
            lim,
            rows: vec![],
            texts: vec![],
            notes: vec![],
            files: 0,
            dirs: 0,
            read: 0,
            total: 0,
            out: 0,
        }
    }

    pub fn has_rows(&self) -> bool {
        !self.rows.is_empty()
    }

    pub fn entry(
        &mut self,
        name: &str,
        size: i64,
        data: DataFn<'_>,
        is_dir: bool,
        note: &str,
    ) -> Result<(), ArcErr> {
        let name: String = name
            .chars()
            .take(512)
            .map(|c| if py_isprintable(c) { c } else { '\u{fffd}' })
            .collect();
        if self.rows.len() >= self.lim.entries {
            self.files += usize::from(!is_dir);
            return Ok(());
        }
        if is_dir {
            self.dirs += 1;
            return Ok(());
        }
        self.files += 1;
        self.total = self.total.saturating_add(size.max(0));
        let low = name.to_lowercase();
        let kind = if !note.is_empty() {
            note
        } else if ARCHIVE_EXT.iter().any(|e| low.ends_with(e)) {
            "вложенный архив — не раскрывается"
        } else if IMAGE_HINT.iter().any(|e| low.ends_with(e)) {
            "изображение"
        } else {
            ""
        };
        let tail = if kind.is_empty() {
            String::new()
        } else {
            format!(" — {kind}")
        };
        self.rows.push(format!("{name} ({}){tail}", kb(size)));
        if !kind.is_empty() || self.read >= MAX_FILES_READ || self.out >= self.lim.out {
            return Ok(());
        }
        let doc = DOC_INNER.iter().any(|e| low.ends_with(e));
        let limit = if doc { MAX_INNER_DOC } else { MAX_ENTRY };
        let row = self.rows.len() - 1;
        if size > limit as i64 {
            self.rows[row] += " — слишком большой для чтения";
            return Ok(());
        }
        let Some(bytes) = data(limit)? else {
            self.rows[row] += " — не читается (зашифрован или особый метод сжатия)";
            return Ok(());
        };
        let text = if doc {
            (self.inner)(&name, &bytes)
        } else if fx::looks_text(&bytes) {
            fx::decode(&bytes)
        } else {
            self.rows[row] += " — двоичный";
            fx::binary_preview(&bytes, size.max(0) as u64)
        };
        if py_strip(&text).is_empty() {
            return Ok(());
        }
        self.read += 1;
        let text = take_chars(&text, self.lim.out.saturating_sub(self.out));
        self.out += text.chars().count();
        self.texts.push(format!("=== {name} ===\n{text}"));
        Ok(())
    }

    pub fn result(&mut self, title: &str) -> (String, String) {
        let mut head = vec![
            format!(
                "{title}: файлов {}, папок {}, всего {} после распаковки.",
                self.files,
                self.dirs,
                kb(self.total)
            ),
            "Оглавление:".to_string(),
        ];
        head.extend(self.rows.iter().take(MAX_LISTED).cloned());
        if self.rows.len() > MAX_LISTED || self.files > self.rows.len() {
            head.push(format!(
                "… и ещё {}",
                self.files - self.rows.len().min(MAX_LISTED)
            ));
        }
        if self.read >= MAX_FILES_READ || self.out >= self.lim.out {
            self.notes
                .push("прочитан текст не всех файлов: предел объёма".into());
        }
        let mut body = head.join("\n");
        if !self.texts.is_empty() {
            body += "\n\nСодержимое файлов:\n\n";
            body += &self.texts.join("\n\n");
        }
        (body, self.notes.join("; "))
    }
}

// ---- ZIP (zipfile) ---------------------------------------------------------------------------------------------------

const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn cp437(b: &[u8]) -> String {
    b.iter()
        .map(|&x| {
            if x < 0x80 {
                x as char
            } else {
                CP437_HIGH.chars().nth(usize::from(x - 0x80)).unwrap_or('?')
            }
        })
        .collect()
}

fn u16_at(d: &[u8], p: usize) -> u16 {
    u16::from_le_bytes([d[p], d[p + 1]])
}

fn u32_at(d: &[u8], p: usize) -> u32 {
    u32::from_le_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]])
}

fn u64_at(d: &[u8], p: usize) -> u64 {
    u64::from_le_bytes(d[p..p + 8].try_into().unwrap_or([0; 8]))
}

/// Чтение до n байт с позиции (короткое у конца файла, как `file.read`).
fn read_at(f: &mut File, pos: u64, n: usize) -> Result<Vec<u8>, ArcErr> {
    f.seek(SeekFrom::Start(pos))
        .map_err(|e| ArcErr::Os(e.to_string()))?;
    let mut out = vec![];
    f.take(n as u64)
        .read_to_end(&mut out)
        .map_err(|e| ArcErr::Os(e.to_string()))?;
    Ok(out)
}

const EINVAL: &str = "[Errno 22] Invalid argument";

struct EndRec {
    zip64: bool,
    entries_total: u64,
    size: u64,
    offset: u64,
    location: i64,
}

/// `_EndRecData` + `_EndRecData64`.
fn end_rec(f: &mut File) -> Result<Option<EndRec>, ArcErr> {
    let filesize = f
        .seek(SeekFrom::End(0))
        .map_err(|e| ArcErr::Os(e.to_string()))? as i64;
    if filesize < 22 {
        return Ok(None);
    }
    let parse = |d: &[u8], location: i64| EndRec {
        zip64: false,
        entries_total: u64::from(u16_at(d, 10)),
        size: u64::from(u32_at(d, 12)),
        offset: u64::from(u32_at(d, 16)),
        location,
    };
    let data = read_at(f, (filesize - 22) as u64, 22)?;
    let (rec, rel) = if data.len() == 22 && &data[..4] == b"PK\x05\x06" && data[20..] == [0, 0] {
        (parse(&data, filesize - 22), -22)
    } else {
        let start = (filesize - 65535 - 22).max(0);
        let data = read_at(f, start as u64, 65535 + 22)?;
        let Some(at) = data.windows(4).rposition(|w| w == b"PK\x05\x06") else {
            return Ok(None);
        };
        if data.len() - at < 22 {
            return Ok(None);
        }
        (
            parse(&data[at..], start + at as i64),
            start + at as i64 - filesize,
        )
    };
    let mut rec = rec;
    // _EndRecData64
    let loc = filesize + rel - 20;
    if loc < 0 {
        return Ok(Some(rec));
    }
    let d = read_at(f, loc as u64, 20)?;
    if d.len() != 20 || &d[..4] != b"PK\x06\x07" {
        return Ok(Some(rec));
    }
    if u32_at(&d, 4) != 0 || u32_at(&d, 16) > 1 {
        return Err(ArcErr::Unreadable(
            "zipfiles that span multiple disks are not supported".into(),
        ));
    }
    let at = filesize + rel - 20 - 56;
    if at < 0 {
        return Err(ArcErr::Os(EINVAL.into()));
    }
    let d = read_at(f, at as u64, 56)?;
    if d.len() != 56 || &d[..4] != b"PK\x06\x06" {
        return Ok(Some(rec));
    }
    rec.zip64 = true;
    rec.entries_total = u64_at(&d, 32);
    rec.size = u64_at(&d, 40);
    rec.offset = u64_at(&d, 48);
    Ok(Some(rec))
}

/// `zipfile.is_zipfile`: OSError — «нет», BadZipFile уходит выше.
pub fn is_zipfile(path: &Path) -> Result<bool, ArcErr> {
    let Ok(mut f) = File::open(path) else {
        return Ok(false);
    };
    match end_rec(&mut f) {
        Ok(r) => Ok(r.is_some()),
        Err(ArcErr::Os(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// `check_zip_catalog`: оглавление ограничено до разбора записей.
pub fn check_zip_catalog(path: &Path, max_entries: usize) -> Result<(), ArcErr> {
    let bad = |m: &str| ArcErr::Unreadable(m.into());
    let mut f = File::open(path).map_err(|e| ArcErr::Os(e.to_string()))?;
    let end = end_rec(&mut f)?.ok_or_else(|| bad("нет оглавления ZIP"))?;
    let mut size = end.size;
    if size > 4 * 1024 * 1024 || end.entries_total > max_entries as u64 {
        return Err(bad("оглавление ZIP превышает предел разбора"));
    }
    let mut pos = end.location - size as i64;
    if end.zip64 {
        pos -= 56 + 20;
    }
    if pos < 0 {
        return Err(bad("повреждено оглавление ZIP"));
    }
    let data = read_at(&mut f, pos as u64, size as usize)?;
    let mut at = 0usize;
    let mut entries = 0;
    while size > 0 {
        let header = data.get(at..at + 46);
        let Some(h) = header.filter(|h| &h[..4] == b"PK\x01\x02") else {
            return Err(bad("повреждена запись оглавления ZIP"));
        };
        let skip = u64::from(u16_at(h, 28)) + u64::from(u16_at(h, 30)) + u64::from(u16_at(h, 32));
        if 46 + skip > size {
            return Err(bad("некорректная длина записи ZIP"));
        }
        entries += 1;
        if entries > max_entries {
            return Err(bad("превышен предел записей ZIP"));
        }
        at += 46 + skip as usize;
        size -= 46 + skip;
    }
    Ok(())
}

struct ZInfo {
    orig: String,
    name: String,
    flags: u16,
    method: u16,
    create_system: u8,
    crc: u32,
    csize: u64,
    fsize: u64,
    header_offset: i64,
    external_attr: u32,
    end_offset: i64,
}

/// `_sanitize_filename`.
fn sanitize(name: &str) -> String {
    let name = name.split('\0').next().unwrap_or("");
    if cfg!(windows) {
        name.replace('\\', "/")
    } else {
        name.to_string()
    }
}

/// Открытый ZIP (`zipfile.ZipFile` на чтение).
struct ZipArchive {
    f: File,
    infos: Vec<ZInfo>,
}

impl ZipArchive {
    /// `_RealGetContents`.
    fn open(path: &Path) -> Result<ZipArchive, ArcErr> {
        let bad = |m: &str| ArcErr::Unreadable(m.into());
        let mut f = File::open(path).map_err(|e| ArcErr::Os(e.to_string()))?;
        let end = match end_rec(&mut f) {
            Ok(Some(e)) => e,
            Ok(None) | Err(ArcErr::Os(_)) => return Err(bad("File is not a zip file")),
            Err(e) => return Err(e),
        };
        let mut concat = end.location - end.size as i64 - end.offset as i64;
        if end.zip64 {
            concat -= 56 + 20;
        }
        let start_dir = end.offset as i64 + concat;
        if start_dir < 0 {
            return Err(bad("Bad offset for central directory"));
        }
        let size_cd = end.size.min(64 * 1024 * 1024) as usize;
        let data = read_at(&mut f, start_dir as u64, size_cd)?;
        let mut infos = vec![];
        let (mut total, mut p) = (0u64, 0usize);
        let take = |p: &mut usize, n: usize| -> &[u8] {
            let s = (*p).min(data.len());
            let e = (s + n).min(data.len());
            *p = e;
            &data[s..e]
        };
        while total < end.size {
            let cd = take(&mut p, 46);
            if cd.len() != 46 {
                return Err(bad("Truncated central directory"));
            }
            if &cd[..4] != b"PK\x01\x02" {
                return Err(bad("Bad magic number for central directory"));
            }
            let cd = cd.to_vec();
            let (nl, xl, cl) = (
                usize::from(u16_at(&cd, 28)),
                usize::from(u16_at(&cd, 30)),
                usize::from(u16_at(&cd, 32)),
            );
            let raw_name = take(&mut p, nl).to_vec();
            let mut crc = flate2::Crc::new();
            crc.update(&raw_name);
            let flags = u16_at(&cd, 8);
            let orig = if flags & 0x800 != 0 {
                utf8_strict(&raw_name).map_err(ArcErr::Unreadable)?
            } else {
                cp437(&raw_name)
            };
            let extra = take(&mut p, xl).to_vec();
            let _ = take(&mut p, cl);
            let extract_version = cd[6];
            if extract_version > 63 {
                return Err(ArcErr::Crash(format!(
                    "zip file version {:.1}",
                    f64::from(extract_version) / 10.0
                )));
            }
            let mut info = ZInfo {
                name: sanitize(&orig),
                orig,
                flags,
                method: u16_at(&cd, 10),
                create_system: cd[5],
                crc: u32_at(&cd, 16),
                csize: u64::from(u32_at(&cd, 20)),
                fsize: u64::from(u32_at(&cd, 24)),
                header_offset: i64::from(u32_at(&cd, 42)),
                external_attr: u32_at(&cd, 38),
                end_offset: 0,
            };
            decode_extra(&mut info, &extra, crc.sum())?;
            info.header_offset += concat;
            infos.push(info);
            total += (46 + nl + xl + cl) as u64;
        }
        let mut order: Vec<usize> = (0..infos.len()).collect();
        order.sort_by_key(|&i| infos[i].header_offset);
        let mut end_offset = start_dir;
        for &i in order.iter().rev() {
            infos[i].end_offset = end_offset;
            end_offset = infos[i].header_offset;
        }
        Ok(ZipArchive { f, infos })
    }

    fn getinfo(&self, name: &str) -> Option<usize> {
        self.infos.iter().rposition(|i| i.name == name)
    }

    /// `_zip_member`: байты файла не больше limit или None.
    fn member(&mut self, i: usize, limit: usize) -> Result<Option<Vec<u8>>, ArcErr> {
        let info = &self.infos[i];
        if info.flags & 1 != 0 || !matches!(info.method, 0 | 8) || info.fsize > limit as u64 {
            return Ok(None);
        }
        let mut out = self.open_read(i, limit + 1)?;
        out.truncate(limit);
        Ok(Some(out))
    }

    /// `ZipFile.open(info).read(n)`.
    fn open_read(&mut self, i: usize, n: usize) -> Result<Vec<u8>, ArcErr> {
        let bad = |m: String| ArcErr::Unreadable(m);
        let info = &self.infos[i];
        if info.header_offset < 0 {
            return Err(ArcErr::Os(EINVAL.into()));
        }
        let ho = info.header_offset as u64;
        let fh = read_at(&mut self.f, ho, 30)?;
        if fh.len() != 30 {
            return Err(bad("Truncated file header".into()));
        }
        if &fh[..4] != b"PK\x03\x04" {
            return Err(bad("Bad magic number for file header".into()));
        }
        let (nl, xl) = (u64::from(u16_at(&fh, 26)), u64::from(u16_at(&fh, 28)));
        let fname = read_at(&mut self.f, ho + 30, nl as usize)?;
        let data_at = ho + 30 + fname.len() as u64 + xl;
        if info.flags & 0x20 != 0 {
            return Err(ArcErr::Crash("compressed patched data (flag bit 5)".into()));
        }
        if info.flags & 0x40 != 0 {
            return Err(ArcErr::Crash("strong encryption (flag bit 6)".into()));
        }
        let fname_str = if u16_at(&fh, 6) & 0x800 != 0 {
            utf8_strict(&fname).map_err(ArcErr::Unreadable)?
        } else {
            cp437(&fname)
        };
        if fname_str != info.orig {
            return Err(bad(format!(
                "File name in directory {} and header {} differ.",
                py_repr(&info.orig),
                py_bytes_repr(&fname)
            )));
        }
        if data_at as i64 + info.csize as i64 > info.end_offset
            && info.end_offset != info.header_offset
        {
            return Err(bad(format!(
                "Overlapped entries: {} (possible zip bomb)",
                py_repr(&info.orig)
            )));
        }
        let (method, csize, fsize, crc_want) = (info.method, info.csize, info.fsize, info.crc);
        let name = info.name.clone();
        ext_read(
            &mut self.f,
            data_at,
            method,
            csize,
            fsize,
            crc_want,
            &name,
            n,
        )
    }
}

/// Запись оглавления ZIP для распаковки пакета (`ZipInfo`: filename, file_size, external_attr).
pub(crate) struct ZipEntry {
    pub name: String,
    pub size: u64,
    pub external_attr: u32,
}

/// ZIP для распаковки на диск (hub_graphics `_install`): оглавление и потоковое чтение файла кусками.
pub(crate) struct ZipExtract(ZipArchive);

impl ZipExtract {
    /// `zipfile.ZipFile(path)`.
    pub(crate) fn open(path: &Path) -> Result<ZipExtract, ArcErr> {
        ZipArchive::open(path).map(ZipExtract)
    }

    /// `archive.infolist()`.
    pub(crate) fn entries(&self) -> Vec<ZipEntry> {
        self.0
            .infos
            .iter()
            .map(|i| ZipEntry {
                name: i.name.clone(),
                size: i.fsize,
                external_attr: i.external_attr,
            })
            .collect()
    }

    /// `archive.open(info)` и чтение до конца кусками не больше 1 МиБ: проверки заголовка — те же, что у
    /// `open_read`; размер ограничен `file_size`, в конце сверяется CRC-32 (иначе BadZipFile).
    pub(crate) fn stream(
        &mut self,
        i: usize,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), ArcErr>,
    ) -> Result<(), ArcErr> {
        let bad = |m: String| ArcErr::Unreadable(m);
        let info = &self.0.infos[i];
        if info.flags & 1 != 0 {
            return Err(ArcErr::Crash(format!(
                "File {} is encrypted, password required for extraction",
                py_repr(&info.name)
            )));
        }
        if !matches!(info.method, 0 | 8) {
            return Err(ArcErr::Crash(
                "That compression method is not supported".into(),
            ));
        }
        if info.header_offset < 0 {
            return Err(ArcErr::Os(EINVAL.into()));
        }
        let ho = info.header_offset as u64;
        let f = &mut self.0.f;
        let fh = read_at(f, ho, 30)?;
        if fh.len() != 30 {
            return Err(bad("Truncated file header".into()));
        }
        if &fh[..4] != b"PK\x03\x04" {
            return Err(bad("Bad magic number for file header".into()));
        }
        let (nl, xl) = (u64::from(u16_at(&fh, 26)), u64::from(u16_at(&fh, 28)));
        let fname = read_at(f, ho + 30, nl as usize)?;
        // NotImplementedError у ZipFile.open (для распаковки — тот же отказ, что у RuntimeError)
        if info.flags & 0x20 != 0 {
            return Err(ArcErr::Crash("compressed patched data (flag bit 5)".into()));
        }
        if info.flags & 0x40 != 0 {
            return Err(ArcErr::Crash("strong encryption (flag bit 6)".into()));
        }
        let fname_str = if u16_at(&fh, 6) & 0x800 != 0 {
            utf8_strict(&fname).map_err(ArcErr::Unreadable)?
        } else {
            cp437(&fname)
        };
        if fname_str != info.orig {
            return Err(bad(format!(
                "File name in directory {} and header {} differ.",
                py_repr(&info.orig),
                py_bytes_repr(&fname)
            )));
        }
        let data_at = ho + 30 + fname.len() as u64 + xl;
        if data_at as i64 + info.csize as i64 > info.end_offset
            && info.end_offset != info.header_offset
        {
            return Err(bad(format!(
                "Overlapped entries: {} (possible zip bomb)",
                py_repr(&info.orig)
            )));
        }
        const CHUNK: usize = 1024 * 1024;
        let (method, mut compress_left, mut left) = (info.method, info.csize, info.fsize);
        let (crc_want, name) = (info.crc, info.name.clone());
        let mut crc = flate2::Crc::new();
        let mut dec = flate2::Decompress::new(false);
        let mut out = vec![0u8; CHUNK];
        f.seek(SeekFrom::Start(data_at))
            .map_err(|e| ArcErr::Os(e.to_string()))?;
        let mut input = vec![0u8; 64 * 1024];
        let mut ended = false;
        while left > 0 && !ended {
            let want = input.len().min(compress_left as usize);
            let got = if want == 0 {
                0
            } else {
                f.read(&mut input[..want])
                    .map_err(|e| ArcErr::Os(e.to_string()))?
            };
            if want > 0 && got == 0 {
                return Err(ArcErr::Unreadable("EOFError".into()));
            }
            compress_left -= got as u64;
            if method == 0 {
                if got == 0 {
                    break;
                }
                let take = (got as u64).min(left) as usize;
                crc.update(&input[..take]);
                left -= take as u64;
                sink(&input[..take])?;
                continue;
            }
            let mut pos = 0usize;
            loop {
                let (bi, bo) = (dec.total_in(), dec.total_out());
                let flush = if compress_left == 0 && pos == got {
                    flate2::FlushDecompress::Finish
                } else {
                    flate2::FlushDecompress::None
                };
                let st = dec
                    .decompress(&input[pos..got], &mut out, flush)
                    .map_err(|e| {
                        ArcErr::Crash(format!(
                            "Error -3 while decompressing data: {}",
                            e.message().unwrap_or("invalid data")
                        ))
                    })?;
                pos += (dec.total_in() - bi) as usize;
                let n = (dec.total_out() - bo) as usize;
                let take = (n as u64).min(left) as usize;
                if take > 0 {
                    crc.update(&out[..take]);
                    left -= take as u64;
                    sink(&out[..take])?;
                }
                if st == flate2::Status::StreamEnd || left == 0 {
                    ended = true;
                    break;
                }
                if n == 0 && (pos == got || dec.total_in() == bi) {
                    // вход порции исчерпан (или распаковщик ждёт продолжения) — читаем дальше
                    if compress_left == 0 && pos == got {
                        ended = true;
                    }
                    break;
                }
            }
        }
        if crc.sum() != crc_want || left > 0 {
            return Err(bad(format!("Bad CRC-32 for file {}", py_repr(&name))));
        }
        Ok(())
    }
}

/// `ZipInfo._decodeExtra`.
fn decode_extra(info: &mut ZInfo, mut extra: &[u8], name_crc: u32) -> Result<(), ArcErr> {
    while extra.len() >= 4 {
        let (tp, ln) = (u16_at(extra, 0), usize::from(u16_at(extra, 2)));
        if ln + 4 > extra.len() {
            return Err(ArcErr::Unreadable(format!(
                "Corrupt extra field {tp:04x} (size={ln})"
            )));
        }
        let mut data = &extra[4..ln + 4];
        if tp == 1 {
            let mut next = |field: &str| -> Result<u64, ArcErr> {
                if data.len() < 8 {
                    return Err(ArcErr::Unreadable(format!(
                        "Corrupt zip64 extra field. {field} not found."
                    )));
                }
                let v = u64_at(data, 0);
                data = &data[8..];
                Ok(v)
            };
            if info.fsize == 0xffff_ffff_ffff_ffff || info.fsize == 0xffff_ffff {
                info.fsize = next("File size")?;
            }
            if info.csize == 0xffff_ffff {
                info.csize = next("Compress size")?;
            }
            if info.header_offset == 0xffff_ffff {
                info.header_offset = next("Header offset")?.min(i64::MAX as u64) as i64;
            }
        } else if tp == 0x7075 {
            if data.len() < 5 {
                return Err(ArcErr::Unreadable(
                    "Corrupt unicode path extra field (0x7075)".into(),
                ));
            }
            if data[0] == 1 && u32_at(data, 1) == name_crc {
                let name = std::str::from_utf8(&data[5..]).map_err(|_| {
                    ArcErr::Unreadable(
                        "Corrupt unicode path extra field (0x7075): invalid utf-8 bytes".into(),
                    )
                })?;
                if !name.is_empty() {
                    info.name = sanitize(name);
                }
            }
        }
        extra = &extra[ln + 4..];
    }
    Ok(())
}

/// `zlib.decompressobj(-15).decompress(data, max)` -> (данные, сколько входа взято, конец потока).
fn z_step(
    d: &mut flate2::Decompress,
    data: &[u8],
    max: usize,
) -> Result<(Vec<u8>, usize, bool), String> {
    let mut out = vec![0u8; max];
    let (mut produced, mut consumed) = (0usize, 0usize);
    loop {
        let (bi, bo) = (d.total_in(), d.total_out());
        let st = d
            .decompress(
                &data[consumed..],
                &mut out[produced..],
                flate2::FlushDecompress::None,
            )
            .map_err(|e| {
                format!(
                    "Error -3 while decompressing data: {}",
                    e.message().unwrap_or("invalid data")
                )
            })?;
        consumed += (d.total_in() - bi) as usize;
        produced += (d.total_out() - bo) as usize;
        if st == flate2::Status::StreamEnd {
            out.truncate(produced);
            return Ok((out, consumed, true));
        }
        if produced == max || (d.total_in() == bi && d.total_out() == bo) {
            out.truncate(produced);
            return Ok((out, consumed, false));
        }
    }
}

/// `flush()` распаковщика: остаток внутреннего буфера.
fn z_flush(d: &mut flate2::Decompress) -> Vec<u8> {
    let mut out = vec![];
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let bo = d.total_out();
        let st = d.decompress(&[], &mut buf, flate2::FlushDecompress::Finish);
        let n = (d.total_out() - bo) as usize;
        out.extend_from_slice(&buf[..n]);
        if n == 0 || !matches!(st, Ok(flate2::Status::Ok)) {
            return out;
        }
    }
}

/// `ZipExtFile.read(n)` для stored и deflate: тот же порядок чтения, предел file_size и проверка CRC.
#[allow(clippy::too_many_arguments)]
fn ext_read(
    f: &mut File,
    at: u64,
    method: u16,
    csize: u64,
    fsize: u64,
    crc_want: u32,
    name: &str,
    n: usize,
) -> Result<Vec<u8>, ArcErr> {
    const MIN_READ: usize = 4096;
    let mut pos = at;
    let mut compress_left = csize as i64;
    let mut left = fsize as i64;
    let mut eof = false;
    let mut crc = flate2::Crc::new();
    let mut dec = flate2::Decompress::new(false);
    let mut tail: Vec<u8> = vec![];
    let mut buf = vec![];
    let mut want = n as i64;
    let mut read2 = |f: &mut File, k: i64, compress_left: &mut i64| -> Result<Vec<u8>, ArcErr> {
        if *compress_left <= 0 {
            return Ok(vec![]);
        }
        let k = k.max(MIN_READ as i64).min(*compress_left) as usize;
        let data = read_at(f, pos, k)?;
        pos += data.len() as u64;
        *compress_left -= data.len() as i64;
        if data.is_empty() {
            return Err(ArcErr::Unreadable("EOFError".into()));
        }
        Ok(data)
    };
    while want > 0 && !eof {
        let mut data;
        if method == 0 {
            data = read2(f, want, &mut compress_left)?;
            eof = compress_left <= 0;
        } else {
            let mut input = std::mem::take(&mut tail);
            if want > input.len() as i64 {
                input.extend(read2(f, want - input.len() as i64, &mut compress_left)?);
            }
            let max = (want as usize).max(MIN_READ);
            let (out, consumed, end) = z_step(&mut dec, &input, max).map_err(ArcErr::Crash)?;
            if !end {
                tail = input[consumed..].to_vec();
            }
            if out.is_empty() && consumed == 0 && !end && compress_left <= 0 && !tail.is_empty() {
                return Err(ArcErr::Crash(
                    "Error -3 while decompressing data: no progress".into(),
                ));
            }
            data = out;
            eof = end || (compress_left <= 0 && tail.is_empty());
            if eof {
                data.extend(z_flush(&mut dec));
            }
        }
        data.truncate(left.max(0) as usize);
        left -= data.len() as i64;
        if left <= 0 {
            eof = true;
        }
        crc.update(&data);
        if eof && crc.sum() != crc_want {
            return Err(ArcErr::Unreadable(format!(
                "Bad CRC-32 for file {}",
                py_repr(name)
            )));
        }
        want -= data.len() as i64;
        buf.extend(data);
    }
    Ok(buf)
}

fn zip_listing(path: &Path, reader: &mut Reader<'_>) -> Result<(String, String), ArcErr> {
    check_zip_catalog(path, reader.lim.entries)?;
    let mut z = ZipArchive::open(path)?;
    let mut left = reader.lim.scan;
    for i in 0..z.infos.len() {
        let info = &z.infos[i];
        let mode = if info.create_system == 3 {
            info.external_attr >> 16
        } else {
            0
        };
        let mut note = if info.flags & 1 != 0 {
            "зашифрован"
        } else {
            ""
        };
        if !matches!(mode & 0o170000, 0 | 0o100000 | 0o040000) {
            note = "ссылка или особый файл — не читается";
        }
        let (name, size, is_dir) = (
            info.name.clone(),
            info.fsize.min(i64::MAX as u64) as i64,
            info.name.ends_with('/'),
        );
        let z = &mut z;
        let left = &mut left;
        reader.entry(
            &name,
            size,
            &mut |limit| {
                if *left <= 0 {
                    return Ok(None);
                }
                let raw = z.member(i, limit)?;
                if let Some(r) = &raw {
                    *left -= r.len() as i64;
                }
                Ok(raw)
            },
            is_dir,
            note,
        )?;
    }
    Ok(reader.result("ZIP-архив"))
}

// ---- сжатые потоки (gzip, bz2, lzma) --------------------------------------------------------------------------------

/// Ошибка распакованного потока: тип исключения Python.
#[derive(Debug)]
enum SErr {
    /// OSError, BadGzipFile, LZMAError
    Os(String),
    /// EOFError
    Eof,
    /// zlib.error
    Zlib(String),
    Budget(String),
}

impl SErr {
    /// Исключение вне разбора заголовка tar.
    fn arc(self) -> ArcErr {
        match self {
            SErr::Os(m) => ArcErr::Unreadable(m),
            SErr::Eof => ArcErr::Unreadable(EOF_MSG.into()),
            SErr::Zlib(m) => ArcErr::Crash(m),
            SErr::Budget(m) => ArcErr::Budget(m),
        }
    }
}

/// Файл с возвратом прочитанного (`_PaddedFile.prepend`).
struct PFile {
    f: File,
    front: Vec<u8>,
}

impl PFile {
    fn read(&mut self, n: usize) -> Result<Vec<u8>, SErr> {
        let k = n.min(self.front.len());
        let mut out: Vec<u8> = self.front.drain(..k).collect();
        if out.len() < n {
            (&mut self.f)
                .take((n - out.len()) as u64)
                .read_to_end(&mut out)
                .map_err(|e| SErr::Os(e.to_string()))?;
        }
        Ok(out)
    }

    fn exact(&mut self, n: usize) -> Result<Vec<u8>, SErr> {
        let d = self.read(n)?;
        if d.len() < n {
            return Err(SErr::Eof);
        }
        Ok(d)
    }

    fn prepend(&mut self, mut data: Vec<u8>) {
        data.append(&mut self.front);
        self.front = data;
    }
}

/// Источник распакованных байт: `read(n)` отдаёт до n байт, пусто — конец.
trait Src {
    fn chunk(&mut self, n: usize) -> Result<Vec<u8>, SErr>;

    /// `BufferedReader.read(n)`: до n байт или до конца.
    fn read_full(&mut self, n: usize) -> Result<Vec<u8>, SErr> {
        let mut out = vec![];
        while out.len() < n {
            let d = self.chunk(n - out.len())?;
            if d.is_empty() {
                break;
            }
            out.extend(d);
        }
        Ok(out)
    }
}

struct RawSrc(File);

impl Src for RawSrc {
    fn chunk(&mut self, n: usize) -> Result<Vec<u8>, SErr> {
        let mut out = vec![];
        (&mut self.0)
            .take(n as u64)
            .read_to_end(&mut out)
            .map_err(|e| SErr::Os(e.to_string()))?;
        Ok(out)
    }
}

/// `gzip._GzipReader`: члены подряд, заголовок, CRC и длина каждого члена.
struct GzSrc {
    fp: PFile,
    dec: flate2::Decompress,
    dec_eof: bool,
    new_member: bool,
    pending: Vec<u8>,
    full: bool,
    crc: flate2::Crc,
}

impl GzSrc {
    fn new(f: File) -> Self {
        GzSrc {
            fp: PFile { f, front: vec![] },
            dec: flate2::Decompress::new(false),
            dec_eof: false,
            new_member: true,
            pending: vec![],
            full: false,
            crc: flate2::Crc::new(),
        }
    }

    fn header(&mut self) -> Result<bool, SErr> {
        let magic = self.fp.read(2)?;
        if magic.is_empty() {
            return Ok(false);
        }
        if magic != b"\x1f\x8b" {
            return Err(SErr::Os(format!(
                "Not a gzipped file ({})",
                py_bytes_repr(&magic)
            )));
        }
        let h = self.fp.exact(8)?;
        if h[0] != 8 {
            return Err(SErr::Os("Unknown compression method".into()));
        }
        let flag = h[1];
        if flag & 4 != 0 {
            let n = self.fp.exact(2)?;
            self.fp.exact(usize::from(u16_at(&n, 0)))?;
        }
        for bit in [8u8, 16] {
            if flag & bit != 0 {
                loop {
                    let s = self.fp.read(1)?;
                    if s.is_empty() || s[0] == 0 {
                        break;
                    }
                }
            }
        }
        if flag & 2 != 0 {
            self.fp.exact(2)?;
        }
        Ok(true)
    }

    fn member_end(&mut self) -> Result<(), SErr> {
        let t = self.fp.exact(8)?;
        let (crc, isize) = (u32_at(&t, 0), u32_at(&t, 4));
        if crc != self.crc.sum() {
            return Err(SErr::Os(format!(
                "CRC check failed {crc:#x} != {:#x}",
                self.crc.sum()
            )));
        }
        if isize != self.crc.amount() {
            return Err(SErr::Os("Incorrect length of data produced".into()));
        }
        loop {
            let c = self.fp.read(1)?;
            if c != [0] {
                self.fp.prepend(c);
                return Ok(());
            }
        }
    }
}

impl Src for GzSrc {
    fn chunk(&mut self, size: usize) -> Result<Vec<u8>, SErr> {
        if size == 0 {
            return Ok(vec![]);
        }
        loop {
            if self.dec_eof {
                self.member_end()?;
                self.new_member = true;
                self.dec = flate2::Decompress::new(false);
                self.dec_eof = false;
            }
            if self.new_member {
                self.crc = flate2::Crc::new();
                if !self.header()? {
                    return Ok(vec![]);
                }
                self.new_member = false;
            }
            let mut empty_read = false;
            if self.pending.is_empty() && !self.full {
                self.pending = self.fp.read(128 * 1024)?;
                empty_read = self.pending.is_empty();
            }
            let (out, consumed, end) =
                z_step(&mut self.dec, &self.pending, size).map_err(SErr::Zlib)?;
            self.pending.drain(..consumed);
            self.full = out.len() == size && !end;
            if end {
                let unused = std::mem::take(&mut self.pending);
                self.fp.prepend(unused);
                self.dec_eof = true;
            }
            if !out.is_empty() {
                self.crc.update(&out);
                return Ok(out);
            }
            if empty_read {
                return Err(SErr::Eof);
            }
            if consumed == 0 && !end && !self.pending.is_empty() {
                // распаковщику нужно больше входа
                let more = self.fp.read(128 * 1024)?;
                if more.is_empty() {
                    return Err(SErr::Eof);
                }
                self.pending.extend(more);
            }
        }
    }
}

/// `bz2.BZ2File` (`_compression.DecompressReader`): потоки подряд, мусор после первого потока — конец.
struct Bz2Src {
    f: File,
    dec: bzip2::Decompress,
    dec_eof: bool,
    unused: Vec<u8>,
    pending: Vec<u8>,
    full: bool,
    done: bool,
}

impl Bz2Src {
    fn new(f: File) -> Self {
        Bz2Src {
            f,
            dec: bzip2::Decompress::new(false),
            dec_eof: false,
            unused: vec![],
            pending: vec![],
            full: false,
            done: false,
        }
    }

    fn raw(&mut self, n: usize) -> Result<Vec<u8>, SErr> {
        let mut out = vec![];
        (&mut self.f)
            .take(n as u64)
            .read_to_end(&mut out)
            .map_err(|e| SErr::Os(e.to_string()))?;
        Ok(out)
    }

    fn step(&mut self, size: usize) -> Result<Vec<u8>, SErr> {
        let mut out = vec![0u8; size];
        let (mut produced, mut consumed) = (0usize, 0usize);
        loop {
            let (bi, bo) = (self.dec.total_in(), self.dec.total_out());
            let st = self
                .dec
                .decompress(&self.pending[consumed..], &mut out[produced..])
                .map_err(|_| SErr::Os("Invalid data stream".into()))?;
            consumed += (self.dec.total_in() - bi) as usize;
            produced += (self.dec.total_out() - bo) as usize;
            if st == bzip2::Status::StreamEnd {
                self.dec_eof = true;
                self.unused = self.pending[consumed..].to_vec();
                self.pending.clear();
                break;
            }
            if produced == size || (self.dec.total_in() == bi && self.dec.total_out() == bo) {
                self.pending.drain(..consumed);
                break;
            }
        }
        self.full = produced == size && !self.dec_eof;
        out.truncate(produced);
        Ok(out)
    }
}

impl Src for Bz2Src {
    fn chunk(&mut self, size: usize) -> Result<Vec<u8>, SErr> {
        if size == 0 || self.done {
            return Ok(vec![]);
        }
        loop {
            let data;
            if self.dec_eof {
                let block = if self.unused.is_empty() {
                    self.raw(8192)?
                } else {
                    std::mem::take(&mut self.unused)
                };
                if block.is_empty() {
                    self.done = true;
                    return Ok(vec![]);
                }
                self.dec = bzip2::Decompress::new(false);
                self.dec_eof = false;
                self.pending = block;
                match self.step(size) {
                    Ok(d) => data = d,
                    Err(_) => {
                        self.done = true;
                        return Ok(vec![]);
                    }
                }
            } else {
                if self.pending.is_empty() && !self.full {
                    let block = self.raw(8192)?;
                    if block.is_empty() {
                        return Err(SErr::Eof);
                    }
                    self.pending = block;
                }
                let before = self.pending.len();
                data = self.step(size)?;
                if data.is_empty() && !self.dec_eof && self.pending.len() == before {
                    let block = self.raw(8192)?;
                    if block.is_empty() {
                        return Err(SErr::Eof);
                    }
                    self.pending.extend(block);
                }
            }
            if !data.is_empty() {
                return Ok(data);
            }
        }
    }
}

/// `lzma.LZMAFile` (FORMAT_AUTO: xz или «.lzma»), чтение через lzma-rust2 с пределом памяти словаря.
struct XzSrc(Box<dyn Read>);

const XZ_MEM_KB: u32 = 192 * 1024;

impl XzSrc {
    fn open(mut f: File) -> Result<XzSrc, SErr> {
        let mut magic = [0u8; 6];
        let n = f.read(&mut magic).map_err(|e| SErr::Os(e.to_string()))?;
        f.seek(SeekFrom::Start(0))
            .map_err(|e| SErr::Os(e.to_string()))?;
        if n == 6 && magic == *b"\xfd7zXZ\x00" {
            let r =
                lzma_rust2::XzReader::new_mem_limit(std::io::BufReader::new(f), true, XZ_MEM_KB);
            return Ok(XzSrc(Box::new(r)));
        }
        if n == 0 {
            return Ok(XzSrc(Box::new(std::io::empty())));
        }
        match lzma_rust2::LzmaReader::new_mem_limit(std::io::BufReader::new(f), XZ_MEM_KB, None) {
            Ok(r) => Ok(XzSrc(Box::new(r))),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Err(SErr::Eof),
            Err(_) => Err(SErr::Os("Input format not supported by decoder".into())),
        }
    }
}

impl Src for XzSrc {
    fn chunk(&mut self, n: usize) -> Result<Vec<u8>, SErr> {
        let mut buf = vec![0u8; n.min(1 << 20)];
        match self.0.read(&mut buf) {
            Ok(k) => {
                buf.truncate(k);
                Ok(buf)
            }
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Err(SErr::Eof),
            Err(e) if e.to_string().contains("memory") => {
                Err(SErr::Os("Memory usage limit was reached".into()))
            }
            Err(_) => Err(SErr::Os("Corrupt input data".into())),
        }
    }
}

fn opener(ext: &str, path: &Path) -> Result<Box<dyn Src>, SErr> {
    let f = File::open(path).map_err(|e| SErr::Os(e.to_string()))?;
    Ok(match ext {
        ".gz" | ".tgz" => Box::new(GzSrc::new(f)),
        ".bz2" | ".tbz2" => Box::new(Bz2Src::new(f)),
        _ => Box::new(XzSrc::open(f)?),
    })
}

/// `Counter`: распакованный поток с общим пределом байт.
struct Counter {
    src: Box<dyn Src>,
    left: i64,
    scan: i64,
}

impl Counter {
    fn read(&mut self, n: usize) -> Result<Vec<u8>, SErr> {
        let data = self.src.read_full(n.min(1 << 20))?;
        self.left -= data.len() as i64;
        if self.left < 0 {
            return Err(SErr::Budget(format!(
                "архив после распаковки больше {} МБ",
                self.scan / (1024 * 1024)
            )));
        }
        Ok(data)
    }
}

// ---- TAR (tarfile, режим потока "r|") --------------------------------------------------------------------------------

/// `tarfile._Stream` без сжатия: чтение блоками по 10240 байт, перемотка только вперёд.
struct TStream {
    c: Counter,
    buf: Vec<u8>,
    pos: i64,
}

impl TStream {
    fn read(&mut self, size: usize) -> Result<Vec<u8>, SErr> {
        while self.buf.len() < size {
            let b = self.c.read(10240)?;
            if b.is_empty() {
                break;
            }
            self.buf.extend(b);
        }
        let k = size.min(self.buf.len());
        let out: Vec<u8> = self.buf.drain(..k).collect();
        self.pos += out.len() as i64;
        Ok(out)
    }

    fn seek(&mut self, to: i64) -> Result<(), ArcErr> {
        if to < self.pos {
            return Err(ArcErr::Crash("seeking backwards is not allowed".into()));
        }
        let (blocks, rem) = ((to - self.pos) / 10240, (to - self.pos) % 10240);
        for _ in 0..blocks {
            self.read(10240).map_err(SErr::arc)?;
        }
        self.read(rem as usize).map_err(SErr::arc)?;
        Ok(())
    }
}

/// Ошибки заголовка tar (HeaderError и то, что пролетает через `next()`).
enum HErr {
    Eof,
    Invalid(String),
    Empty,
    Truncated,
    Subsequent(String),
    Value(String),
    S(SErr),
}

impl HErr {
    fn header_message(&self) -> Option<String> {
        Some(match self {
            HErr::Eof => "end of file header".into(),
            HErr::Invalid(m) | HErr::Subsequent(m) => m.clone(),
            HErr::Empty => "empty header".into(),
            HErr::Truncated => "truncated header".into(),
            _ => return None,
        })
    }
}

/// Разреженный файл старого GNU: участки, есть ли продолжение, настоящий размер.
type SparseHead = (Vec<(i64, i64)>, bool, i64);

#[derive(Clone)]
struct TInfo {
    name: String,
    size: i64,
    typ: u8,
    offset: i64,
    offset_data: i64,
    sparse: Option<Vec<(i64, i64)>>,
    sparse_structs: Option<SparseHead>,
}

const REGULAR: [u8; 4] = [b'0', 0, b'7', b'S'];
const SUPPORTED: [u8; 12] = [
    b'0', 0, b'1', b'2', b'5', b'6', b'7', b'3', b'4', b'L', b'K', b'S',
];

impl TInfo {
    fn isreg(&self) -> bool {
        REGULAR.contains(&self.typ)
    }
    fn isdir(&self) -> bool {
        self.typ == b'5'
    }
    fn data_member(&self) -> bool {
        self.isreg() || !SUPPORTED.contains(&self.typ)
    }
}

fn block(count: i64) -> i64 {
    let (blocks, rem) = (count.div_euclid(512), count.rem_euclid(512));
    (blocks + i64::from(rem != 0)).saturating_mul(512)
}

fn nts(b: &[u8]) -> String {
    let end = b.iter().position(|&x| x == 0).unwrap_or(b.len());
    utf8_escape(&b[..end])
}

/// `nti`: число поля заголовка.
fn nti(s: &[u8]) -> Result<i64, HErr> {
    let invalid = || HErr::Invalid("invalid header".into());
    let first = *s
        .first()
        .ok_or_else(|| HErr::Value("index out of range".into()))?;
    if first == 0o200 || first == 0o377 {
        let mut n: i128 = 0;
        for &b in &s[1..] {
            n = (n << 8) + i128::from(b);
        }
        if first == 0o377 {
            n = -((1i128 << (8 * (s.len() - 1))) - n);
        }
        return Ok(sat_i64(n));
    }
    let end = s.iter().position(|&x| x == 0).unwrap_or(s.len());
    let t = std::str::from_utf8(&s[..end])
        .ok()
        .filter(|t| t.is_ascii())
        .ok_or_else(invalid)?;
    let t = py_strip(t);
    if t.is_empty() {
        return Ok(0);
    }
    py_int_base(t, 8).map(sat_i64).ok_or_else(invalid)
}

fn calc_chksums(buf: &[u8]) -> (i64, i64) {
    let parts = buf[..148].iter().chain(&buf[156..512]);
    let u: i64 = parts.clone().map(|&b| i64::from(b)).sum();
    let s: i64 = parts.map(|&b| i64::from(b as i8)).sum();
    (256 + u, 256 + s)
}

/// `TarInfo.frombuf`.
fn frombuf(buf: &[u8]) -> Result<TInfo, HErr> {
    if buf.is_empty() {
        return Err(HErr::Empty);
    }
    if buf.len() != 512 {
        return Err(HErr::Truncated);
    }
    if buf.iter().all(|&b| b == 0) {
        return Err(HErr::Eof);
    }
    let chksum = nti(&buf[148..156])?;
    let (u, s) = calc_chksums(buf);
    if chksum != u && chksum != s {
        return Err(HErr::Invalid("bad checksum".into()));
    }
    let mut name = nts(&buf[..100]);
    for (a, b) in [(100, 108), (108, 116), (116, 124)] {
        nti(&buf[a..b])?;
    }
    let size = nti(&buf[124..136])?;
    nti(&buf[136..148])?;
    let mut typ = buf[156];
    nti(&buf[329..337])?;
    nti(&buf[337..345])?;
    let prefix = nts(&buf[345..500]);
    if typ == 0 && name.ends_with('/') {
        typ = b'5';
    }
    let mut sparse_structs = None;
    if typ == b'S' {
        let mut structs = vec![];
        let mut pos = 386;
        for _ in 0..4 {
            let offset = nti(&buf[pos..pos + 12])?;
            let numbytes = nti(&buf[pos + 12..pos + 24])?;
            structs.push((offset, numbytes));
            pos += 24;
        }
        sparse_structs = Some((structs, buf[482] != 0, nti(&buf[483..495])?));
    }
    if typ == b'5' {
        name = name.trim_end_matches('/').to_string();
    }
    if !prefix.is_empty() && !matches!(typ, b'L' | b'K' | b'S') {
        name = format!("{prefix}/{name}");
    }
    Ok(TInfo {
        name,
        size,
        typ,
        offset: 0,
        offset_data: 0,
        sparse: None,
        sparse_structs,
    })
}

type Pax = Vec<(String, String)>;

fn pax_get<'a>(p: &'a Pax, k: &str) -> Option<&'a str> {
    p.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
}

fn pax_set(p: &mut Pax, k: String, v: String) {
    match p.iter_mut().find(|(a, _)| *a == k) {
        Some(slot) => slot.1 = v,
        None => p.push((k, v)),
    }
}

fn int_value(v: &str) -> Result<i64, HErr> {
    py_int(v).map(sat_i64).ok_or_else(|| {
        HErr::Value(format!(
            "invalid literal for int() with base 10: {}",
            py_repr(v)
        ))
    })
}

/// `_apply_pax_info`: путь и размер (остальные поля хабу не нужны).
fn apply_pax(t: &mut TInfo, pax: &Pax) -> Result<(), HErr> {
    for (k, v) in pax {
        match k.as_str() {
            "GNU.sparse.name" => t.name = v.clone(),
            "GNU.sparse.size" | "GNU.sparse.realsize" => t.size = int_value(v)?,
            "path" => t.name = v.trim_end_matches('/').to_string(),
            "size" => t.size = py_int(v).map_or(0, sat_i64),
            _ => {}
        }
    }
    Ok(())
}

struct Tar {
    s: TStream,
    offset: i64,
    pax_global: Pax,
}

impl Tar {
    fn read(&mut self, n: i64) -> Result<Vec<u8>, HErr> {
        self.s.read(n.max(0) as usize).map_err(HErr::S)
    }

    fn fromtarfile(&mut self) -> Result<TInfo, HErr> {
        let buf = self.read(512)?;
        let mut t = frombuf(&buf)?;
        t.offset = self.s.pos - 512;
        match t.typ {
            b'L' | b'K' => self.proc_gnulong(t),
            b'S' => self.proc_sparse(t),
            b'x' | b'g' | b'X' => self.proc_pax(t),
            _ => self.proc_builtin(t),
        }
    }

    fn subsequent(&mut self) -> Result<TInfo, HErr> {
        self.fromtarfile().map_err(|e| match e.header_message() {
            Some(m) => HErr::Subsequent(m),
            None => e,
        })
    }

    fn proc_builtin(&mut self, mut t: TInfo) -> Result<TInfo, HErr> {
        t.offset_data = self.s.pos;
        let mut offset = t.offset_data;
        if t.data_member() {
            offset = offset.saturating_add(block(t.size));
        }
        self.offset = offset;
        let global = self.pax_global.clone();
        apply_pax(&mut t, &global)?;
        if t.isdir() {
            t.name = t.name.trim_end_matches('/').to_string();
        }
        Ok(t)
    }

    fn proc_gnulong(&mut self, t: TInfo) -> Result<TInfo, HErr> {
        let buf = self.read(block(t.size))?;
        let mut next = self.subsequent()?;
        next.offset = t.offset;
        if t.typ == b'L' {
            next.name = nts(&buf);
        }
        if next.isdir() {
            if let Some(n) = next.name.strip_suffix('/') {
                next.name = n.to_string();
            }
        }
        Ok(next)
    }

    fn proc_sparse(&mut self, mut t: TInfo) -> Result<TInfo, HErr> {
        let (mut structs, mut ext, origsize) = t.sparse_structs.take().unwrap_or_default();
        while ext {
            let buf = self.read(512)?;
            let mut pos = 0;
            for _ in 0..21 {
                let field = |a: usize, b: usize| buf.get(a..b.min(buf.len())).unwrap_or(&[]);
                let offset = nti(field(pos, pos + 12))?;
                let numbytes = nti(field(pos + 12, pos + 24))?;
                if offset != 0 && numbytes != 0 {
                    structs.push((offset, numbytes));
                }
                pos += 24;
            }
            ext = *buf
                .get(504)
                .ok_or_else(|| HErr::Value("index out of range".into()))?
                != 0;
        }
        t.sparse = Some(structs);
        t.offset_data = self.s.pos;
        self.offset = t.offset_data.saturating_add(block(t.size));
        t.size = origsize;
        Ok(t)
    }

    fn proc_pax(&mut self, t: TInfo) -> Result<TInfo, HErr> {
        let invalid = || HErr::Invalid("invalid header".into());
        let buf = self.read(block(t.size))?;
        let mut pax = if t.typ == b'g' {
            std::mem::take(&mut self.pax_global)
        } else {
            self.pax_global.clone()
        };
        let mut raw: Vec<(Vec<u8>, Vec<u8>)> = vec![];
        let mut pos = 0usize;
        let res: Result<(), HErr> = (|| {
            while buf.len() > pos && buf[pos] != 0 {
                let digits = buf[pos..]
                    .iter()
                    .take(21)
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                if digits == 0 || digits > 20 || buf.get(pos + digits) != Some(&b' ') {
                    return Err(invalid());
                }
                let length: usize = std::str::from_utf8(&buf[pos..pos + digits])
                    .ok()
                    .and_then(|d| d.parse().ok())
                    .ok_or_else(invalid)?;
                if length < 5 || pos + length > buf.len() {
                    return Err(invalid());
                }
                let end = pos + length - 1;
                let kv = buf.get(pos + digits + 1..end).unwrap_or(&[]);
                let eq = kv.iter().position(|&b| b == b'=');
                let Some(eq) = eq.filter(|&e| e > 0) else {
                    return Err(invalid());
                };
                if buf[end] != b'\n' {
                    return Err(invalid());
                }
                raw.push((kv[..eq].to_vec(), kv[eq + 1..].to_vec()));
                pos += length;
            }
            Ok(())
        })();
        if t.typ == b'g' && res.is_err() {
            self.pax_global = pax.clone();
        }
        res?;
        for (k, v) in &raw {
            pax_set(&mut pax, utf8_escape(k), utf8_escape(v));
        }
        if t.typ == b'g' {
            self.pax_global = pax.clone();
        }
        let mut next = self.subsequent()?;
        if let Some(map) = pax_get(&pax, "GNU.sparse.map") {
            let mut nums = vec![];
            for x in map.split(',') {
                nums.push(int_value(x)?);
            }
            next.sparse = Some(
                nums.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| (c[0], c[1]))
                    .collect(),
            );
        } else if pax_get(&pax, "GNU.sparse.size").is_some() {
            let (mut offs, mut nums) = (vec![], vec![]);
            for (k, v) in &raw {
                let val = || {
                    std::str::from_utf8(v)
                        .ok()
                        .and_then(py_int)
                        .map(sat_i64)
                        .ok_or_else(invalid)
                };
                if k == b"GNU.sparse.offset" {
                    offs.push(val()?);
                } else if k == b"GNU.sparse.numbytes" {
                    nums.push(val()?);
                }
            }
            next.sparse = Some(offs.into_iter().zip(nums).collect());
        } else if pax_get(&pax, "GNU.sparse.major") == Some("1")
            && pax_get(&pax, "GNU.sparse.minor") == Some("0")
        {
            let value_err =
                || HErr::Value("not enough values to unpack (expected 2, got 1)".into());
            let mut b = self.read(512)?;
            let nl = b.iter().position(|&x| x == b'\n').ok_or_else(value_err)?;
            let fields = int_value(&String::from_utf8_lossy(&b[..nl]))?;
            b.drain(..=nl);
            let mut sparse = vec![];
            while (sparse.len() as i64) < fields.saturating_mul(2) {
                if !b.contains(&b'\n') {
                    b.extend(self.read(512)?);
                }
                let nl = b.iter().position(|&x| x == b'\n').ok_or_else(value_err)?;
                sparse.push(int_value(&String::from_utf8_lossy(&b[..nl]))?);
                b.drain(..=nl);
            }
            next.offset_data = self.s.pos;
            next.sparse = Some(
                sparse
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| (c[0], c[1]))
                    .collect(),
            );
        }
        if matches!(t.typ, b'x' | b'X') {
            apply_pax(&mut next, &pax)?;
            next.offset = t.offset;
            if pax_get(&pax, "size").is_some() {
                let mut offset = next.offset_data;
                if next.data_member() {
                    offset = offset.saturating_add(block(next.size));
                }
                self.offset = offset;
            }
        }
        Ok(next)
    }

    /// `TarFile.next()`.
    fn next(&mut self) -> Result<Option<TInfo>, ArcErr> {
        if self.offset != self.s.pos {
            if self.offset == 0 {
                return Ok(None);
            }
            self.s.seek(self.offset - 1)?;
            if self.s.read(1).map_err(SErr::arc)?.is_empty() {
                return Err(ArcErr::TarRead("unexpected end of data".into()));
            }
        }
        let at_start = self.offset == 0;
        match self.fromtarfile() {
            Ok(t) => Ok(Some(t)),
            Err(HErr::Eof) => Ok(None),
            Err(HErr::Invalid(m)) if at_start => Err(ArcErr::TarRead(m)),
            Err(HErr::Truncated) if at_start => Err(ArcErr::TarRead("truncated header".into())),
            Err(HErr::Empty) if at_start => Err(ArcErr::TarRead("empty file".into())),
            Err(HErr::Invalid(_)) | Err(HErr::Empty) | Err(HErr::Truncated) => Ok(None),
            Err(HErr::Subsequent(m)) => Err(ArcErr::TarRead(m)),
            Err(HErr::Value(m)) => Err(ArcErr::Unreadable(m)),
            Err(HErr::S(SErr::Zlib(m))) => Err(ArcErr::TarRead(format!("zlib error: {m}"))),
            Err(HErr::S(e)) => Err(e.arc()),
        }
    }

    /// `extractfile(m).read(n)` (`_FileInFile` с картой разреженного файла).
    fn extract(&mut self, t: &TInfo, n: usize) -> Result<Vec<u8>, ArcErr> {
        let blockinfo = t.sparse.clone().unwrap_or_else(|| vec![(0, t.size)]);
        let mut map: Vec<(bool, i64, i64, i64)> = vec![];
        let (mut lastpos, mut realpos) = (0i64, t.offset_data);
        for (offset, size) in blockinfo {
            if offset > lastpos {
                map.push((false, lastpos, offset, 0));
            }
            map.push((true, offset, offset.saturating_add(size), realpos));
            realpos = realpos.saturating_add(size);
            lastpos = offset.saturating_add(size);
        }
        if lastpos < t.size {
            map.push((false, lastpos, t.size, 0));
        }
        let mut size = (n as i64).min(t.size);
        let (mut position, mut index) = (0i64, 0usize);
        let mut buf = vec![];
        while size > 0 {
            let mut tries = 0;
            let (data, start, stop, offset) = loop {
                let m = map[index];
                if m.1 <= position && position < m.2 {
                    break m;
                }
                index = (index + 1) % map.len();
                tries += 1;
                if tries > map.len() {
                    return Err(ArcErr::Crash("sparse map does not cover the file".into()));
                }
            };
            let length = size.min(stop - position);
            if data {
                self.s.seek(offset + (position - start))?;
                let b = self.s.read(length as usize).map_err(SErr::arc)?;
                if b.len() as i64 != length {
                    return Err(ArcErr::TarRead("unexpected end of data".into()));
                }
                buf.extend(b);
            } else {
                buf.resize(buf.len() + length as usize, 0);
            }
            size -= length;
            position += length;
        }
        Ok(buf)
    }
}

fn tar_members(src: Box<dyn Src>, reader: &mut Reader<'_>) -> Result<(), ArcErr> {
    let scan = reader.lim.scan;
    let mut tar = Tar {
        s: TStream {
            c: Counter {
                src,
                left: scan,
                scan,
            },
            buf: vec![],
            pos: 0,
        },
        offset: 0,
        pax_global: vec![],
    };
    while let Some(m) = tar.next()? {
        if m.isdir() {
            reader.entry(&m.name, 0, &mut |_| Ok(None), true, "")?;
        } else if !m.isreg() {
            reader.entry(
                &m.name,
                0,
                &mut |_| Ok(None),
                false,
                "ссылка или особый файл — не читается",
            )?;
        } else {
            let tar = &mut tar;
            reader.entry(
                &m.name,
                m.size,
                &mut |limit| {
                    let mut d = tar.extract(&m, limit + 1)?;
                    d.truncate(limit);
                    Ok(Some(d))
                },
                false,
                "",
            )?;
        }
    }
    Ok(())
}

/// `_tar`: Budget и ReadError — пометки, оглавление остаётся.
fn tar_listing(
    src: Box<dyn Src>,
    reader: &mut Reader<'_>,
    title: &str,
) -> Result<(String, String), ArcErr> {
    match tar_members(src, reader) {
        Ok(()) => {}
        Err(ArcErr::Budget(m)) => reader.notes.push(m),
        Err(ArcErr::TarRead(m)) => reader.notes.push(format!("архив повреждён: {m}")),
        Err(e) => return Err(e),
    }
    Ok(reader.result(title))
}

// ---- archive_text ----------------------------------------------------------------------------------------------------

const OPENERS: [&str; 6] = [".gz", ".tgz", ".bz2", ".tbz2", ".xz", ".txz"];

/// Ответ разбора: (текст, kind, пометка) или Err — процесс-декодер падает (исключение, которое Python не ловит).
pub type Answer = Result<(String, &'static str, String), String>;

/// `archive_text` для zip/tar/gz/bz2/xz. name — подпись файла (для одиночного сжатого файла).
pub fn archive_text(path: &Path, ext: &str, name: &str, inner: Inner<'_>, lim: Limits) -> Answer {
    let ext = ext.to_lowercase();
    let mut reader = Reader::new(inner, lim);
    match archive_body(path, &ext, name, inner, &mut reader) {
        Ok(r) => Ok(r),
        Err(ArcErr::Crash(m)) => Err(m),
        Err(e) => {
            let m = take_chars(e.message(), 200);
            Ok((
                String::new(),
                "binary",
                format!(
                    "архив не читается: {}",
                    if m.is_empty() { "Exception" } else { m }
                ),
            ))
        }
    }
}

fn archive_body(
    path: &Path,
    ext: &str,
    name: &str,
    inner: Inner<'_>,
    reader: &mut Reader<'_>,
) -> Result<(String, &'static str, String), ArcErr> {
    if matches!(ext, ".zip" | ".jar" | ".apk")
        || (!OPENERS.contains(&ext) && ext != ".tar" && is_zipfile(path)?)
    {
        let (text, note) = zip_listing(path, reader)?;
        return Ok((text, "text", note));
    }
    if ext == ".tar" {
        let f = File::open(path).map_err(|e| ArcErr::Os(e.to_string()))?;
        let (text, note) = tar_listing(Box::new(RawSrc(f)), reader, "TAR-архив")?;
        return Ok((text, "text", note));
    }
    if !OPENERS.contains(&ext) {
        return Err(ArcErr::Crash(py_repr(ext)));
    }
    let head = opener(ext, path)
        .and_then(|mut s| s.read_full(1024))
        .map_err(SErr::arc)?;
    if head.len() >= 262 && &head[257..262] == b"ustar" {
        let src = opener(ext, path).map_err(SErr::arc)?;
        let title = format!("TAR-архив ({})", ext.trim_start_matches('.'));
        let (text, note) = tar_listing(src, reader, &title)?;
        return Ok((text, "text", note));
    }
    let inner_name = strip_compress_suffix(name);
    let inner_name = if inner_name.is_empty() {
        "файл".to_string()
    } else {
        inner_name
    };
    let mut data = opener(ext, path)
        .and_then(|mut s| s.read_full(MAX_ENTRY + 1))
        .map_err(SErr::arc)?;
    let cut = data.len() > MAX_ENTRY;
    data.truncate(MAX_ENTRY);
    let low = inner_name.to_lowercase();
    let text = if DOC_INNER.iter().any(|e| low.ends_with(e)) {
        inner(&inner_name, &data)
    } else if fx::looks_text(&data) {
        fx::decode(&data)
    } else {
        return Ok((
            format!("Сжатый файл {inner_name}: двоичный, текст не извлечён."),
            "text",
            String::new(),
        ));
    };
    let note = if cut {
        format!(
            "показано начало: файл больше {} МБ",
            MAX_ENTRY / (1024 * 1024)
        )
    } else {
        String::new()
    };
    Ok((format!("Сжатый файл {inner_name}:\n\n{text}"), "text", note))
}

/// `re.sub(r"\.(gz|bz2|xz)$", "", name, flags=re.I)`: `$` совпадает и перед последним переводом строки.
fn strip_compress_suffix(name: &str) -> String {
    let (body, nl) = match name.strip_suffix('\n') {
        Some(b) => (b, "\n"),
        None => (name, ""),
    };
    for suf in ["gz", "bz2", "xz"] {
        let n = suf.len() + 1;
        if body.len() >= n && body.is_char_boundary(body.len() - n) {
            let tail = &body[body.len() - n..];
            if tail.starts_with('.') && tail[1..].eq_ignore_ascii_case(suf) {
                return format!("{}{nl}", &body[..body.len() - n]);
            }
        }
    }
    name.to_string()
}

/// `inner_document`: документ изнутри архива — во временный файл и через обычный разбор (вложенные архивы не раскрываются).
pub fn inner_document(name: &str, data: &[u8]) -> String {
    let ext = splitext_lower(name);
    let dir = std::env::temp_dir();
    for _ in 0..16 {
        let tag = crate::util::uuid_hex();
        let tmp = dir.join(format!("tmp{}{ext}", &tag[..8]));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp);
        let Ok(mut file) = file else { continue };
        let ok = std::io::Write::write_all(&mut file, data).is_ok();
        drop(file);
        let text = if ok {
            fx::extract_text_nested(&tmp, &ext).0
        } else {
            String::new()
        };
        let _ = std::fs::remove_file(&tmp);
        return text;
    }
    String::new()
}

#[cfg(test)]
#[path = "archives_tests.rs"]
mod tests;
