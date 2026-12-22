//! Перенос скиллов и плагинов в реестр Студии (studio_registry.py: импорт папки, архива zip, источников машины).
//!
//! Всё переносится как данные: обычные файлы копируются потоком со счётом настоящих байт, ссылки, junction и любые
//! точки повторной обработки не проходят, секретные имена остаются в источнике, служебные папки пропускаются.
//! Готовая копия занимает место прежней только целиком (`swap`); сбой посреди импорта прежнюю не трогает.
//! Архив разбирается своим читателем оглавления zip (stored и deflate, flate2 на чистом Rust) до первой записи на диск.

use std::cell::Cell;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};

use super::registry::{good_name, hex8, read_text_io, write_text, Registry};
use super::{casefold, clip, SErr};
use crate::code_ws::{canon, clean_rel, is_secret_name, realpath, HIDDEN_DIRS};
use crate::util::{py_str, truthy};

pub const MAX_DEPTH: usize = 16;
pub const MAX_FILE_BYTES: i64 = 8 * 1024 * 1024;
pub const MAX_SKILL_BYTES: i64 = 64 * 1024 * 1024;
pub const MAX_IMPORT_FILES: i64 = 400;
pub const MAX_PLUGIN_FILES: usize = 4000;
pub const MAX_PLUGIN_BYTES: i64 = 256 * 1024 * 1024;
pub const MAX_ARCHIVE: u64 = 32 * 1024 * 1024;
const PLUGIN_EXTRAS: [(&str, &str); 3] = [
    ("hooks", "хуки"),
    ("agents", "агенты"),
    (".mcp.json", "MCP-серверы"),
];

static NOT_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\w.\-]+").unwrap());
static BAD_NAME_CHARS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[<>"|?*\x00-\x1f]"#).unwrap());

// ---- ошибки ---------------------------------------------------------------------------------------------------------

/// Сбой импорта: Limit — предел (скилл не переносится, прежняя копия остаётся), Err — отказ с текстом, Io — ошибка ОС.
#[derive(Debug)]
pub enum Fail {
    Limit(String),
    Err(SErr),
    Io(std::io::Error),
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Fail {
        Fail::Io(e)
    }
}

impl From<SErr> for Fail {
    fn from(e: SErr) -> Fail {
        Fail::Err(e)
    }
}

impl Fail {
    pub fn into_serr(self) -> SErr {
        match self {
            Fail::Limit(m) => SErr::bad(&m),
            Fail::Err(e) => e,
            Fail::Io(e) => super::registry::io_err(&e),
        }
    }
}

fn refuse(msg: &str) -> Fail {
    Fail::Err(SErr::bad(msg))
}

/// Имя класса ошибки ОС, как его назвал бы Python.
pub fn os_name(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NotFound => "FileNotFoundError",
        K::PermissionDenied => "PermissionError",
        K::AlreadyExists => "FileExistsError",
        K::IsADirectory => "IsADirectoryError",
        K::NotADirectory => "NotADirectoryError",
        _ => "OSError",
    }
}

fn chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ---- файлы ----------------------------------------------------------------------------------------------------------

/// Ссылка, junction и любая другая точка повторной обработки.
pub fn is_link(p: &Path) -> bool {
    let Ok(m) = std::fs::symlink_metadata(p) else {
        return false;
    };
    if m.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Остаток файлов и байт. parent — общий предел плагина.
pub struct Budget<'a> {
    files: Cell<i64>,
    size: Cell<i64>,
    parent: Option<&'a Budget<'a>>,
}

impl<'a> Budget<'a> {
    pub fn new(files: i64, size: i64, parent: Option<&'a Budget<'a>>) -> Budget<'a> {
        Budget {
            files: Cell::new(files),
            size: Cell::new(size),
            parent,
        }
    }

    pub fn take(&self, files: i64, size: i64) -> Result<(), Fail> {
        self.files.set(self.files.get() - files);
        self.size.set(self.size.get() - size);
        if self.files.get() < 0 {
            return Err(Fail::Limit("слишком много файлов".into()));
        }
        if self.size.get() < 0 {
            return Err(Fail::Limit("слишком большой объём".into()));
        }
        match self.parent {
            Some(p) => p.take(files, size),
            None => Ok(()),
        }
    }
}

fn big_file(name: &str) -> String {
    format!(
        "файл {} больше {} МБ",
        chars(name, 60),
        MAX_FILE_BYTES / (1 << 20)
    )
}

/// Обычные файлы папки: (путь, относительное имя через /, размер) в порядке обхода Python. Ссылки, junction и
/// секретные имена не проходят и попадают в left_out, служебные папки (.git, node_modules) пропускаются молча.
/// visit -> продолжать ли обход.
pub fn walk_files(
    source: &Path,
    mut left_out: Option<&mut Vec<String>>,
    visit: &mut dyn FnMut(&Path, &str, u64) -> Result<bool, Fail>,
) -> Result<(), Fail> {
    let mut stack = vec![(source.to_path_buf(), String::new(), 0usize)];
    while let Some((folder, prefix, depth)) = stack.pop() {
        let mut entries = vec![];
        for e in std::fs::read_dir(&folder)? {
            entries.push(e?);
        }
        entries.sort_by_key(|e| e.file_name().to_string_lossy().to_string());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            let rel = format!("{prefix}{name}");
            let path = entry.path();
            if HIDDEN_DIRS.contains(&name.to_lowercase().as_str()) {
                continue;
            }
            if is_secret_name(&name) || is_link(&path) {
                if let Some(out) = left_out.as_deref_mut() {
                    out.push(rel);
                }
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                if depth >= MAX_DEPTH {
                    return Err(Fail::Limit("слишком большая вложенность папок".into()));
                }
                stack.push((path, format!("{rel}/"), depth + 1));
            } else if meta.is_file() && !visit(&path, &rel, meta.len())? {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Число файлов скилла для перечня: сбой обхода даёт 0.
pub fn count_files(dir: &Path) -> usize {
    let mut n = 0;
    match walk_files(dir, None, &mut |_, _, _| {
        n += 1;
        Ok(n < MAX_PLUGIN_FILES)
    }) {
        Ok(()) => n,
        Err(_) => 0,
    }
}

/// Потоком, со счётом настоящих байт: файл мог вырасти после обхода, а размер в архиве мог быть ложным.
fn copy_stream(
    source: &mut dyn Read,
    target: &mut dyn Write,
    budget: &Budget,
    mut left: i64,
    name: &str,
) -> Result<(), Fail> {
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        left -= n as i64;
        if left < 0 {
            return Err(Fail::Limit(big_file(name)));
        }
        budget.take(0, n as i64)?;
        target.write_all(&buf[..n])?;
    }
}

/// Элемент папки по имени без учёта регистра на Windows (pathlib.glob 3.12) -> путь с настоящим именем.
fn child(dir: &Path, want: &str) -> Option<PathBuf> {
    if !cfg!(windows) {
        let p = dir.join(want);
        return std::fs::symlink_metadata(&p).is_ok().then_some(p);
    }
    let want = want.to_lowercase();
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().to_lowercase() == want)
        .map(|e| e.path())
}

/// Подпапки (по ссылкам тоже, как glob) в порядке каталога.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|it| {
            it.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// Порядок sorted() путей Python: на Windows без учёта регистра.
fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy().to_string();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

/// Папки скиллов прямо внутри root. Ссылка на папку вывела бы за пределы источника.
pub fn skill_folders(root: &Path) -> Vec<PathBuf> {
    let mut rows: Vec<PathBuf> = subdirs(root)
        .into_iter()
        .filter_map(|d| child(&d, "SKILL.md"))
        .collect();
    rows.sort_by_key(|p| path_key(p));
    rows.into_iter()
        .filter(|p| !is_link(p))
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .filter(|d| !is_link(d))
        .collect()
}

/// Папки скиллов плагина. Ссылка на саму skills вывела бы за пределы источника.
pub fn plugin_skills(root: &Path) -> Vec<PathBuf> {
    if is_link(&root.join("skills")) {
        return vec![];
    }
    skill_folders(&root.join("skills"))
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn skill_name(folder: &Path, hint: Option<&str>) -> Result<String, Fail> {
    let text = read_text_io(&folder.join("SKILL.md"))?;
    let fallback = match hint {
        Some(h) if !h.is_empty() => h.to_string(),
        _ => file_name(folder),
    };
    Ok(super::registry::skill_identity(&text, &fallback))
}

/// plugin.json -> словарь. Сломанный файл не должен закрывать список источников.
fn read_meta(path: &Path) -> Option<Value> {
    let raw = std::fs::read(path).ok()?;
    let text = String::from_utf8(raw).ok()?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
}

fn plugin_manifest(root: &Path) -> Option<Value> {
    for path in [
        root.join(".claude-plugin").join("plugin.json"),
        root.join("plugin.json"),
    ] {
        if path.is_file() && !is_link(&path) {
            return read_meta(&path);
        }
    }
    None
}

/// Полный путь на обычном диске. Сетевой путь (\\server\share, \\?\UNC, //server) не подходит.
fn local_path(text: &str) -> bool {
    if cfg!(windows) {
        let b = text.as_bytes();
        b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'/' || b[2] == b'\\')
    } else {
        text.starts_with('/') && (!text.starts_with("//") || text.starts_with("///"))
    }
}

fn plugin_extras(root: &Path) -> Vec<String> {
    PLUGIN_EXTRAS
        .iter()
        .filter(|(name, _)| root.join(name).exists())
        .map(|(_, title)| title.to_string())
        .collect()
}

/// `re.sub(r"[^\w.\-]+", "-", text)[:60].strip(".-")`.
fn clean_name(text: &str) -> String {
    chars(&NOT_NAME.replace_all(text, "-"), 60)
        .trim_matches(['.', '-'])
        .to_string()
}

/// Путь как его печатает pathlib на Windows: прямые черты — обратные, без пустых частей и «.».
fn py_path(p: &Path) -> String {
    let s = p.to_string_lossy().to_string();
    if !cfg!(windows) {
        return s;
    }
    let s = s.replace('/', "\\");
    let parts: Vec<&str> = s
        .split('\\')
        .filter(|x| !x.is_empty() && *x != ".")
        .collect();
    let mut out = parts.join("\\");
    if s.starts_with("\\\\") {
        out = format!("\\\\{out}");
    } else if s.starts_with('\\') {
        out = format!("\\{out}");
    }
    if out.len() == 2 && out.ends_with(':') && s.len() > 2 {
        out.push('\\');
    }
    out
}

// ---- отчёт ----------------------------------------------------------------------------------------------------------

#[derive(Default)]
pub struct Report {
    copied: u64,
    skills: Vec<String>,
    plugins: Vec<String>,
    skipped: Vec<(String, String)>,
    left_out: Vec<String>,
    dropped: Vec<String>,
}

/// Ничего не перенесено, но причина есть: это отказ, а не успех с нулём.
fn finished(r: Report) -> Result<Value, Fail> {
    if r.copied == 0 {
        if let Some((name, why)) = r.skipped.first() {
            return Err(refuse(&format!("{name}: {why}")));
        }
    }
    let skipped: Vec<Value> = r
        .skipped
        .iter()
        .map(|(n, w)| json!({"name": n, "why": w}))
        .collect();
    Ok(
        json!({"copied": r.copied, "skills": r.skills, "plugins": r.plugins, "skipped": skipped,
        "left_out": r.left_out.len(), "dropped": r.dropped}),
    )
}

// ---- zip ------------------------------------------------------------------------------------------------------------

/// Верхняя половина cp437: так zipfile читает имена без флага UTF-8.
const CP437: [char; 128] = [
    '\u{00c7}', '\u{00fc}', '\u{00e9}', '\u{00e2}', '\u{00e4}', '\u{00e0}', '\u{00e5}', '\u{00e7}',
    '\u{00ea}', '\u{00eb}', '\u{00e8}', '\u{00ef}', '\u{00ee}', '\u{00ec}', '\u{00c4}', '\u{00c5}',
    '\u{00c9}', '\u{00e6}', '\u{00c6}', '\u{00f4}', '\u{00f6}', '\u{00f2}', '\u{00fb}', '\u{00f9}',
    '\u{00ff}', '\u{00d6}', '\u{00dc}', '\u{00a2}', '\u{00a3}', '\u{00a5}', '\u{20a7}', '\u{0192}',
    '\u{00e1}', '\u{00ed}', '\u{00f3}', '\u{00fa}', '\u{00f1}', '\u{00d1}', '\u{00aa}', '\u{00ba}',
    '\u{00bf}', '\u{2310}', '\u{00ac}', '\u{00bd}', '\u{00bc}', '\u{00a1}', '\u{00ab}', '\u{00bb}',
    '\u{2591}', '\u{2592}', '\u{2593}', '\u{2502}', '\u{2524}', '\u{2561}', '\u{2562}', '\u{2556}',
    '\u{2555}', '\u{2563}', '\u{2551}', '\u{2557}', '\u{255d}', '\u{255c}', '\u{255b}', '\u{2510}',
    '\u{2514}', '\u{2534}', '\u{252c}', '\u{251c}', '\u{2500}', '\u{253c}', '\u{255e}', '\u{255f}',
    '\u{255a}', '\u{2554}', '\u{2569}', '\u{2566}', '\u{2560}', '\u{2550}', '\u{256c}', '\u{2567}',
    '\u{2568}', '\u{2564}', '\u{2565}', '\u{2559}', '\u{2558}', '\u{2552}', '\u{2553}', '\u{256b}',
    '\u{256a}', '\u{2518}', '\u{250c}', '\u{2588}', '\u{2584}', '\u{258c}', '\u{2590}', '\u{2580}',
    '\u{03b1}', '\u{00df}', '\u{0393}', '\u{03c0}', '\u{03a3}', '\u{03c3}', '\u{00b5}', '\u{03c4}',
    '\u{03a6}', '\u{0398}', '\u{03a9}', '\u{03b4}', '\u{221e}', '\u{03c6}', '\u{03b5}', '\u{2229}',
    '\u{2261}', '\u{00b1}', '\u{2265}', '\u{2264}', '\u{2320}', '\u{2321}', '\u{00f7}', '\u{2248}',
    '\u{00b0}', '\u{2219}', '\u{00b7}', '\u{221a}', '\u{207f}', '\u{00b2}', '\u{25a0}', '\u{00a0}',
];

struct ZipItem {
    /// ZipInfo.filename: до нулевого символа, обратная черта Windows — прямая.
    filename: String,
    raw_name: Vec<u8>,
    flags: u16,
    method: u16,
    crc: u32,
    csize: u64,
    size: u64,
    offset: u64,
    external: u32,
    /// Где кончаются данные записи: начало следующей по смещению (защита от перекрытых записей).
    end: u64,
}

fn bad_zip(name: &str) -> Fail {
    refuse(&format!("Архив не прочитан: {name}"))
}

fn not_zip() -> Fail {
    bad_zip("BadZipFile")
}

fn decode_name(raw: &[u8], flags: u16) -> Result<String, Fail> {
    if flags & 0x800 != 0 {
        return String::from_utf8(raw.to_vec()).map_err(|_| bad_zip("UnicodeDecodeError"));
    }
    Ok(raw
        .iter()
        .map(|&b| {
            if b < 0x80 {
                b as char
            } else {
                CP437[(b - 0x80) as usize]
            }
        })
        .collect())
}

fn le16(raw: &[u8], p: usize) -> Option<u64> {
    raw.get(p..p + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]) as u64)
}

fn le32(raw: &[u8], p: usize) -> Option<u64> {
    raw.get(p..p + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64)
}

fn le64(raw: &[u8], p: usize) -> Option<u64> {
    raw.get(p..p + 8).map(|b| {
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        u64::from_le_bytes(a)
    })
}

/// Конец центрального каталога (_EndRecData): (позиция, размер каталога, смещение каталога, zip64).
fn end_record(raw: &[u8]) -> Result<(u64, u64, u64, bool), Fail> {
    let size = raw.len();
    let simple =
        size >= 22 && raw[size - 22..size - 18] == *b"PK\x05\x06" && raw[size - 2..] == [0, 0];
    let pos = if simple {
        size - 22
    } else {
        let from = size.saturating_sub((1 << 16) + 22);
        let at = raw[from..]
            .windows(4)
            .rposition(|w| w == b"PK\x05\x06")
            .ok_or_else(not_zip)?;
        if from + at + 22 > size {
            return Err(not_zip());
        }
        from + at
    };
    let mut cd_size = le32(raw, pos + 12).ok_or_else(not_zip)?;
    let mut cd_off = le32(raw, pos + 16).ok_or_else(not_zip)?;
    let mut zip64 = false;
    // _EndRecData64: указатель на запись zip64 прямо перед концом каталога
    if pos >= 20 && raw[pos - 20..pos - 16] == *b"PK\x06\x07" {
        let disk = le32(raw, pos - 16).ok_or_else(not_zip)?;
        let disks = le32(raw, pos - 4).ok_or_else(not_zip)?;
        if disk != 0 || disks > 1 {
            return Err(not_zip());
        }
        if pos >= 76 && raw[pos - 76..pos - 72] == *b"PK\x06\x06" {
            let rec = pos - 76;
            cd_size = le64(raw, rec + 40).ok_or_else(not_zip)?;
            cd_off = le64(raw, rec + 48).ok_or_else(not_zip)?;
            zip64 = true;
        }
    }
    Ok((pos as u64, cd_size, cd_off, zip64))
}

/// Поле zip64 (0x0001): размеры и смещение, равные 0xFFFFFFFF в каталоге (_decodeExtra).
fn decode_extra(item: &mut ZipItem, extra: &[u8]) -> Result<(), Fail> {
    let mut ex = extra;
    while ex.len() >= 4 {
        let tp = le16(ex, 0).unwrap_or(0);
        let ln = le16(ex, 2).unwrap_or(0) as usize;
        if ln + 4 > ex.len() {
            return Err(not_zip());
        }
        if tp == 1 {
            let mut data = &ex[4..ln + 4];
            for v in [&mut item.size, &mut item.csize, &mut item.offset] {
                if *v == 0xFFFF_FFFF {
                    *v = le64(data, 0).ok_or_else(not_zip)?;
                    data = &data[8..];
                }
            }
        }
        ex = &ex[ln + 4..];
    }
    Ok(())
}

/// Оглавление zip (_RealGetContents): записи центрального каталога по порядку.
fn zip_list(raw: &[u8]) -> Result<Vec<ZipItem>, Fail> {
    let (pos, cd_size, cd_off, zip64) = end_record(raw)?;
    let concat = pos as i128 - cd_size as i128 - cd_off as i128 - if zip64 { 76 } else { 0 };
    let start = usize::try_from(cd_off as i128 + concat).map_err(|_| not_zip())?;
    let stop = start
        .saturating_add(usize::try_from(cd_size).unwrap_or(usize::MAX))
        .min(raw.len());
    let cd = raw.get(start..stop).ok_or_else(not_zip)?;
    let mut items = vec![];
    let mut p = 0usize;
    while (p as u64) < cd_size {
        let head = cd.get(p..p + 46).ok_or_else(not_zip)?;
        if head[..4] != *b"PK\x01\x02" {
            return Err(not_zip());
        }
        let nlen = le16(head, 28).unwrap_or(0) as usize;
        let elen = le16(head, 30).unwrap_or(0) as usize;
        let clen = le16(head, 32).unwrap_or(0) as usize;
        let flags = le16(head, 8).unwrap_or(0) as u16;
        let raw_name = cd.get(p + 46..p + 46 + nlen).unwrap_or(&[]).to_vec();
        let extra = cd
            .get(p + 46 + nlen..(p + 46 + nlen + elen).min(cd.len()))
            .unwrap_or(&[]);
        let decoded = decode_name(&raw_name, flags)?;
        let mut filename = decoded.split('\0').next().unwrap_or("").to_string();
        if cfg!(windows) {
            filename = filename.replace('\\', "/");
        }
        if head[6] > 63 {
            return Err(bad_zip("NotImplementedError"));
        }
        let mut item = ZipItem {
            filename,
            raw_name,
            flags,
            method: le16(head, 10).unwrap_or(0) as u16,
            crc: le32(head, 16).unwrap_or(0) as u32,
            csize: le32(head, 20).unwrap_or(0),
            size: le32(head, 24).unwrap_or(0),
            offset: le32(head, 42).unwrap_or(0),
            external: le32(head, 38).unwrap_or(0) as u32,
            end: 0,
        };
        decode_extra(&mut item, extra)?;
        item.offset = u64::try_from(item.offset as i128 + concat).map_err(|_| not_zip())?;
        items.push(item);
        p += 46 + nlen + elen + clen;
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(items[i].offset));
    let mut end = start as u64;
    for i in order {
        items[i].end = end;
        end = items[i].offset;
    }
    Ok(items)
}

/// Имя в архиве -> части пути. Всё, что вывело бы за папку распаковки, — отказ всего архива.
fn zip_parts(name: &str) -> Result<Vec<String>, Fail> {
    let fail = || {
        refuse(&format!(
            "Архив отклонён: недопустимый путь {}",
            chars(name, 80)
        ))
    };
    let parts = clean_rel(Some(&Value::String(name.to_string())), false).map_err(|_| fail())?;
    if BAD_NAME_CHARS.is_match(&parts.concat()) {
        return Err(fail());
    }
    Ok(parts)
}

type ZipRows = (Vec<(usize, Vec<String>)>, u64);

/// Проверка оглавления до первой записи на диск. -> ([(запись, части пути)], пропущено секретных файлов).
fn zip_entries(items: &[ZipItem]) -> Result<ZipRows, Fail> {
    let budget = Budget::new(MAX_PLUGIN_FILES as i64, MAX_PLUGIN_BYTES, None);
    let (mut rows, mut hidden) = (vec![], 0u64);
    let mut seen = std::collections::HashSet::new();
    for (i, info) in items.iter().enumerate() {
        let shown = chars(&info.filename, 80);
        // первой проверкой: и для файла, который импорт пропустил бы, отказ всему архиву
        if info.method != 0 && info.method != 8 {
            return Err(refuse(&format!(
                "Архив отклонён: метод сжатия не поддерживается ({shown}), нужен deflate"
            )));
        }
        let mode = info.external >> 16;
        let kind = mode & 0o170000;
        if kind == 0o120000
            || info.external & 0x400 != 0
            || (kind != 0 && kind != 0o100000 && kind != 0o040000)
        {
            return Err(refuse(&format!("Архив отклонён: ссылка внутри ({shown})")));
        }
        if info.flags & 1 != 0 {
            return Err(refuse("Архив отклонён: файлы зашифрованы"));
        }
        if info
            .filename
            .replace('\\', "/")
            .split('/')
            .any(|p| HIDDEN_DIRS.contains(&p.to_lowercase().as_str()))
        {
            continue;
        }
        let parts = zip_parts(&info.filename)?;
        if info.filename.ends_with('/') {
            continue;
        }
        if parts.iter().any(|p| is_secret_name(p)) {
            hidden += 1;
            continue;
        }
        if info.size > MAX_FILE_BYTES as u64 {
            return Err(refuse(&format!(
                "Архив отклонён: {}",
                big_file(parts.last().map(String::as_str).unwrap_or(""))
            )));
        }
        if !seen.insert(casefold(&parts.join("/"))) {
            return Err(refuse("Архив отклонён: два файла с одним именем"));
        }
        budget.take(1, info.size as i64)?;
        rows.push((i, parts));
    }
    Ok((rows, hidden))
}

/// Начало данных записи после проверки локального заголовка (ZipFile.open).
fn zip_data_start(raw: &[u8], info: &ZipItem) -> Result<usize, Fail> {
    let at = usize::try_from(info.offset).map_err(|_| not_zip())?;
    let head = raw.get(at..at + 30).ok_or_else(not_zip)?;
    if head[..4] != *b"PK\x03\x04" {
        return Err(not_zip());
    }
    let nlen = le16(head, 26).unwrap_or(0) as usize;
    let elen = le16(head, 28).unwrap_or(0) as usize;
    let name = raw.get(at + 30..at + 30 + nlen).ok_or_else(not_zip)?;
    if info.flags & 0x60 != 0 {
        return Err(bad_zip("NotImplementedError"));
    }
    let lflags = le16(head, 6).unwrap_or(0) as u16;
    if decode_name(name, lflags)? != decode_name(&info.raw_name, info.flags)? {
        return Err(not_zip());
    }
    let start = at + 30 + nlen + elen;
    if start as u64 + info.csize > info.end {
        return Err(not_zip());
    }
    Ok(start)
}

/// Данные записи (ZipExtFile): не больше file_size байт, с проверкой CRC.
fn zip_read(raw: &[u8], start: usize, info: &ZipItem) -> Result<Vec<u8>, Fail> {
    let want = usize::try_from(info.size).map_err(|_| not_zip())?;
    let stop = start.saturating_add(usize::try_from(info.csize).unwrap_or(usize::MAX));
    let comp = raw.get(start..stop).ok_or_else(|| bad_zip("EOFError"))?;
    let data = if info.method == 0 {
        comp[..comp.len().min(want)].to_vec()
    } else {
        let mut z = flate2::Decompress::new(false);
        let mut out = Vec::with_capacity(want.min(1 << 20));
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let (before_in, before_out) = (z.total_in(), z.total_out());
            let input = &comp[(before_in as usize).min(comp.len())..];
            let room = buf.len().min(want - out.len());
            let status = z
                .decompress(input, &mut buf[..room], flate2::FlushDecompress::None)
                .map_err(|_| bad_zip("error"))?;
            let made = (z.total_out() - before_out) as usize;
            out.extend_from_slice(&buf[..made]);
            if status == flate2::Status::StreamEnd
                || out.len() >= want
                || (z.total_in() == before_in && made == 0)
            {
                break;
            }
        }
        out
    };
    let mut crc = flate2::Crc::new();
    crc.update(&data);
    if crc.sum() != info.crc {
        return Err(not_zip());
    }
    Ok(data)
}

/// Распаковка как данные, в служебную папку реестра. -> число пропущенных секретных файлов.
fn unzip(path: &Path, stage: &Path) -> Result<u64, Fail> {
    let os = |e: std::io::Error| bad_zip(os_name(&e));
    let raw = std::fs::read(path).map_err(os)?;
    let items = zip_list(&raw)?;
    let (rows, hidden) = zip_entries(&items)?;
    let budget = Budget::new(MAX_PLUGIN_FILES as i64, MAX_PLUGIN_BYTES, None);
    for (i, parts) in rows {
        let info = &items[i];
        let mut target = stage.to_path_buf();
        target.extend(&parts);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(os)?;
        }
        let start = zip_data_start(&raw, info)?;
        let mut dst = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(os)?;
        let data = zip_read(&raw, start, info)?;
        match copy_stream(
            &mut &data[..],
            &mut dst,
            &budget,
            MAX_FILE_BYTES,
            &info.filename,
        ) {
            Err(Fail::Io(e)) => return Err(os(e)),
            other => other?,
        }
    }
    Ok(hidden)
}

/// `Path(name).stem`.
fn stem(name: &str) -> String {
    if name == "." {
        return String::new();
    }
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => name[..i].to_string(),
        _ => name.to_string(),
    }
}

/// `str(d.get(k) or "")`.
fn str_or(d: &Value, k: &str) -> String {
    crate::util::str_or_empty(d.get(k))
}

fn count_md(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|it| {
            it.flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    if cfg!(windows) {
                        n.to_lowercase().ends_with(".md")
                    } else {
                        n.ends_with(".md")
                    }
                })
                .count()
        })
        .unwrap_or(0)
}

// ---- импорт ---------------------------------------------------------------------------------------------------------

impl Registry {
    /// Что можно перенести с этой машины: личные скиллы, скиллы агентов, .claude/skills проектов, кэш плагинов.
    pub fn sources(&self, projects: &[Value]) -> Vec<Value> {
        let mut out = vec![];
        for (sid, title, folder, label) in [
            (
                "personal",
                "Личные скиллы",
                self.home.join(".claude").join("skills"),
                "личные",
            ),
            (
                "agents",
                "Скиллы агентов",
                self.home.join(".agents").join("skills"),
                "~/.agents",
            ),
        ] {
            if folder.is_dir() {
                out.push(
                    json!({"id": sid, "name": title, "path": py_path(&folder), "label": label,
                    "skills": skill_folders(&folder).len()}),
                );
            }
        }
        for project in projects {
            let has = truthy(project.get("path"));
            let base = PathBuf::from(if has {
                py_str(&project["path"])
            } else {
                String::new()
            });
            let folder = base.join(".claude").join("skills");
            // Папка проекта — содержимое репозитория: ссылка в ней вывела бы к личным файлам владельца.
            if has && folder.is_dir() && !is_link(&base.join(".claude")) && !is_link(&folder) {
                let name = project.get("name").map(py_str).unwrap_or_default();
                out.push(json!({"id": format!("project:{}", py_str(&project["id"])),
                    "name": format!("Проект «{name}»"), "path": py_path(&folder),
                    "label": format!("проект {}", chars(&name, 60)), "skills": skill_folders(&folder).len()}));
            }
        }
        let plugins = self.home.join(".claude").join("plugins");
        for base in [plugins.join("cache"), plugins.join("synced")] {
            let mut manifests = vec![];
            for depth in [3usize, 2] {
                let mut level = vec![base.clone()];
                for _ in 0..depth {
                    level = level.iter().flat_map(|d| subdirs(d)).collect();
                }
                for d in level {
                    let Some(meta_dir) = child(&d, ".claude-plugin").filter(|p| p.is_dir()) else {
                        continue;
                    };
                    if let Some(m) = child(&meta_dir, "plugin.json") {
                        manifests.push(m);
                    }
                }
            }
            for manifest in manifests {
                let Some(root) = manifest.parent().and_then(Path::parent) else {
                    continue;
                };
                let Some(meta) = read_meta(&manifest) else {
                    continue;
                };
                let raw = if truthy(meta.get("name")) {
                    py_str(&meta["name"])
                } else {
                    file_name(root)
                };
                let name = chars(&NOT_NAME.replace_all(&raw, "-"), 60);
                if !good_name(&name) {
                    continue;
                }
                let commands = child(root, "commands")
                    .filter(|p| p.is_dir())
                    .map_or(0, |p| count_md(&p));
                out.push(json!({"id": format!("plugin:{name}"), "name": name, "path": py_path(root),
                    "version": chars(&str_or(&meta, "version"), 30),
                    "description": clip(&str_or(&meta, "description"), 200),
                    "skills": plugin_skills(root).len(), "commands": commands, "dropped": plugin_extras(root)}));
            }
        }
        out
    }

    /// Копия всех обычных файлов как данных: режим не копируется. only(имя) сужает выбор.
    fn copy_tree(
        source: &Path,
        target: &Path,
        budget: &Budget,
        left_out: Option<&mut Vec<String>>,
        only: Option<&dyn Fn(&str) -> bool>,
    ) -> Result<u64, Fail> {
        if is_link(source) {
            return Ok(0); // сам корень обхода тоже мог оказаться ссылкой наружу
        }
        let mut count = 0;
        walk_files(source, left_out, &mut |path, rel, size| {
            if only.is_some_and(|f| !f(rel)) {
                return Ok(true);
            }
            if size > MAX_FILE_BYTES as u64 {
                return Err(Fail::Limit(big_file(rel)));
            }
            budget.take(1, 0)?;
            let mut dest = target.to_path_buf();
            dest.extend(rel.split('/'));
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut src = std::fs::File::open(path)?;
            let mut dst = std::fs::File::create(&dest)?;
            copy_stream(
                &mut src,
                &mut dst,
                budget,
                MAX_FILE_BYTES,
                &path.to_string_lossy(),
            )?;
            count += 1;
            Ok(true)
        })?;
        Ok(count)
    }

    fn fresh(&self) -> std::io::Result<PathBuf> {
        let path = self.root.join(format!(".import-{}", hex8()));
        std::fs::create_dir(&path)?;
        Ok(path)
    }

    /// Готовая копия занимает место прежней. Прежняя сначала отодвигается: её имя говорит recover, что вернуть.
    fn swap(&self, section: &str, name: &str, fresh: &Path) -> std::io::Result<()> {
        let target = self.root.join(section).join(name);
        let aside = self.root.join(format!(".swap-{section}-{name}"));
        {
            let _g = self.edit_lock();
            let _ = std::fs::remove_dir_all(&aside);
            let had = target.exists();
            if had {
                std::fs::rename(&target, &aside)?;
            }
            if let Err(e) = std::fs::rename(fresh, &target) {
                if had {
                    let _ = std::fs::rename(&aside, &target);
                }
                return Err(e);
            }
        }
        let _ = std::fs::remove_dir_all(&aside);
        Ok(())
    }

    /// Один скилл. Предел или сбой оставляют прежнюю копию и попадают в отчёт. Скилл, созданный здесь, не заменяется.
    fn import_skill(
        &self,
        folder: &Path,
        name: &str,
        label: &str,
        report: &mut Report,
    ) -> Result<(), Fail> {
        if !good_name(name) {
            report
                .skipped
                .push((chars(name, 60), "недопустимое имя".into()));
            return Ok(());
        }
        let origins = self.state()["origins"].clone();
        if self
            .root
            .join("skills")
            .join(name)
            .join("SKILL.md")
            .exists()
            && origins.get(name).is_none()
        {
            report
                .skipped
                .push((name.into(), "имя занято скиллом, созданным здесь".into()));
            return Ok(());
        }
        let fresh = self.fresh()?;
        let budget = Budget::new(MAX_IMPORT_FILES, MAX_SKILL_BYTES, None);
        let res = Self::copy_tree(folder, &fresh, &budget, Some(&mut report.left_out), None)
            .and_then(|copied| {
                self.swap("skills", name, &fresh)?;
                self.update_state(|st| {
                    if !st.get("origins").is_some_and(Value::is_object) {
                        st["origins"] = json!({});
                    }
                    st["origins"][name] = json!({"source": label});
                })?;
                Ok(copied)
            });
        let _ = std::fs::remove_dir_all(&fresh);
        match res {
            Ok(copied) => {
                report.copied += copied;
                report.skills.push(name.into());
            }
            Err(Fail::Limit(m)) => report.skipped.push((name.into(), m)),
            Err(Fail::Io(e)) => report
                .skipped
                .push((name.into(), format!("сбой копирования: {}", os_name(&e)))),
            Err(e) => return Err(e),
        }
        Ok(())
    }

    fn import_many(&self, root: &Path, label: &str, report: &mut Report) -> Result<(), Fail> {
        for folder in skill_folders(root) {
            let name = skill_name(&folder, None)?;
            self.import_skill(&folder, &name, label, report)?;
        }
        Ok(())
    }

    /// Плагин заменяется целиком: прежняя копия не перенесённого скилла переходит в новую. Не умещается в предел
    /// плагина — Limit отказывает всему обновлению, прежний плагин остаётся.
    fn keep_old_skill(
        &self,
        plugin: &str,
        skill: &str,
        fresh: &Path,
        whole: &Budget,
    ) -> Result<(), Fail> {
        let old = self
            .root
            .join("plugins")
            .join(plugin)
            .join("skills")
            .join(skill);
        if old.is_dir() {
            let budget = Budget::new(MAX_IMPORT_FILES, MAX_SKILL_BYTES, Some(whole));
            Self::copy_tree(&old, &fresh.join("skills").join(skill), &budget, None, None)?;
        }
        Ok(())
    }

    /// Копия плагина в fresh и замена прежнего. -> Some(число файлов) или None, если переносить нечего.
    fn plugin_copy(
        &self,
        root: &Path,
        meta: (&str, &str, &str),
        fresh: &Path,
        report: &mut Report,
    ) -> Result<Option<u64>, Fail> {
        let (name, version, about) = meta;
        let whole = Budget::new(MAX_PLUGIN_FILES as i64, MAX_PLUGIN_BYTES, None);
        let mut copied = 0;
        for folder in plugin_skills(root) {
            let fname = file_name(&folder);
            let res = if good_name(&fname) {
                let budget = Budget::new(MAX_IMPORT_FILES, MAX_SKILL_BYTES, Some(&whole));
                let target = fresh.join("skills").join(&fname);
                Self::copy_tree(&folder, &target, &budget, Some(&mut report.left_out), None)
            } else {
                Err(Fail::Limit("недопустимое имя".into()))
            };
            match res {
                Ok(c) => copied += c,
                Err(Fail::Limit(m)) => {
                    let _ = std::fs::remove_dir_all(fresh.join("skills").join(&fname));
                    report.skipped.push((fname.clone(), m));
                    self.keep_old_skill(name, &fname, fresh, &whole)?;
                }
                Err(e) => return Err(e),
            }
        }
        if root.join("commands").is_dir() {
            let budget = Budget::new(MAX_IMPORT_FILES, MAX_SKILL_BYTES, Some(&whole));
            let md = |rel: &str| rel.to_lowercase().ends_with(".md");
            copied += Self::copy_tree(
                &root.join("commands"),
                &fresh.join("commands"),
                &budget,
                Some(&mut report.left_out),
                Some(&md),
            )?;
        }
        if copied == 0 {
            if report.skipped.is_empty() {
                report
                    .skipped
                    .push((name.into(), "в плагине нет скиллов и команд".into()));
            }
            return Ok(None);
        }
        let meta = json!({"name": name, "version": version, "description": about});
        write_text(
            &fresh.join("plugin.json"),
            &bf_proto::pyjson::to_string(&meta).unwrap_or_default(),
        )?;
        self.swap("plugins", name, fresh)?;
        Ok(Some(copied))
    }

    /// Из плагина переносятся только skills/ и команды. Прежний плагин заменяется только готовой копией.
    fn import_plugin(
        &self,
        root: &Path,
        meta: (&str, &str, &str),
        report: &mut Report,
    ) -> Result<(), Fail> {
        let fresh = self.fresh()?;
        let res = self.plugin_copy(root, meta, &fresh, report);
        let _ = std::fs::remove_dir_all(&fresh);
        match res {
            Err(Fail::Io(e)) => Err(refuse(&format!("Импорт не выполнен: {}", os_name(&e)))),
            Err(e) => Err(e),
            Ok(None) => Ok(()),
            Ok(Some(copied)) => {
                report.copied += copied;
                report.plugins.push(meta.0.into());
                report.dropped = plugin_extras(root);
                Ok(())
            }
        }
    }

    pub fn import_source(&self, source_id: &str, projects: &[Value]) -> Result<Value, Fail> {
        let source = self
            .sources(projects)
            .into_iter()
            .find(|s| s["id"] == json!(source_id))
            .ok_or_else(|| Fail::Err(SErr::new("Источник не найден", 404)))?;
        let mut report = Report::default();
        let root = PathBuf::from(py_str(&source["path"]));
        if source_id.starts_with("plugin:") {
            let (name, version, about) = (
                py_str(&source["name"]),
                str_or(&source, "version"),
                str_or(&source, "description"),
            );
            self.import_plugin(&root, (&name, &version, &about), &mut report)?;
        } else {
            self.import_many(&root, &py_str(&source["label"]), &mut report)?;
        }
        finished(report)
    }

    /// Папка или распакованный архив: один скилл, плагин или набор скиллов. Обёртка из одной папки снимается.
    fn import_tree(&self, root: &Path, hint: &str, label: &str) -> Result<Value, Fail> {
        let mut rows = vec![];
        for e in std::fs::read_dir(root)? {
            rows.push(e?);
        }
        let (mut root, mut hint) = (root.to_path_buf(), hint.to_string());
        if rows.len() == 1
            && rows[0].file_type().is_ok_and(|t| t.is_dir())
            && !is_link(&rows[0].path())
        {
            root = rows[0].path();
            hint = rows[0].file_name().to_string_lossy().to_string();
        }
        let mut report = Report::default();
        let meta = plugin_manifest(&root);
        let skill = root.join("SKILL.md");
        if skill.is_file() && !is_link(&skill) {
            let name = skill_name(&root, Some(&clean_name(&hint)))?;
            self.import_skill(&root, &name, label, &mut report)?;
        } else if let Some(meta) = meta {
            let raw = if truthy(meta.get("name")) {
                py_str(&meta["name"])
            } else {
                hint.clone()
            };
            let name = clean_name(&raw);
            if !good_name(&name) {
                return Err(refuse("Недопустимое имя плагина"));
            }
            let version = chars(&str_or(&meta, "version"), 30);
            let about = clip(&str_or(&meta, "description"), 200);
            self.import_plugin(&root, (&name, &version, &about), &mut report)?;
        } else {
            let mut places = vec![root.clone(), root.join("skills")];
            if !is_link(&root.join(".claude")) {
                places.push(root.join(".claude").join("skills"));
            }
            let found = places
                .into_iter()
                .find(|x| !is_link(x) && !skill_folders(x).is_empty())
                .ok_or_else(|| refuse("Здесь нет SKILL.md и plugin.json"))?;
            self.import_many(&found, label, &mut report)?;
        }
        finished(report)
    }

    /// Папка на машине хаба. Сетевой путь не принимается: обращение к нему отдало бы чужому серверу учётные данные.
    pub fn import_folder(&self, raw: &str) -> Result<Value, Fail> {
        let text = raw.trim();
        if text.is_empty()
            || text.chars().count() > 1000
            || text.contains('\0')
            || !local_path(text)
        {
            return Err(refuse("Папка: полный локальный путь"));
        }
        let path = PathBuf::from(text);
        if !path.is_dir() || is_link(&path) {
            return Err(refuse("Папка не найдена"));
        }
        let real = canon(&path).unwrap_or_else(|_| realpath(&path));
        let data_dir = self
            .root
            .parent()
            .and_then(Path::parent)
            .unwrap_or(&self.root);
        let data = canon(data_dir).unwrap_or_else(|_| realpath(data_dir));
        if real.starts_with(&data) || data.starts_with(&real) {
            return Err(refuse(
                "Папка данных хаба не импортируется: там хранятся его секреты",
            ));
        }
        let name = file_name(&real);
        self.import_tree(&real, &name, &format!("папка {}", chars(&name, 60)))
    }

    /// Архив zip из вложений: оглавление проверяется до первой записи, дальше — обычный импорт папки.
    pub fn import_archive(&self, path: &Path, title: &str) -> Result<Value, Fail> {
        let size = std::fs::metadata(path)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len());
        if size.is_none_or(|s| s > MAX_ARCHIVE) {
            return Err(refuse(&format!(
                "Архив не найден или больше {} МБ",
                MAX_ARCHIVE >> 20
            )));
        }
        let stage = self.fresh()?;
        let res = (|| {
            let hidden = unzip(path, &stage)?;
            if std::fs::read_dir(&stage)?.next().is_none() {
                return Err(refuse("Архив пуст"));
            }
            let base = title.replace('\\', "/");
            let name = stem(base.rsplit('/').next().unwrap_or(""));
            let label = format!("архив {}", chars(title, 60));
            let mut report = self.import_tree(&stage, &name, &label)?;
            let left = report["left_out"].as_u64().unwrap_or(0) + hidden;
            report["left_out"] = json!(left);
            Ok(report)
        })();
        let _ = std::fs::remove_dir_all(&stage);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        _dir: tempfile::TempDir,
        base: PathBuf,
        reg: Registry,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let base = canon(dir.path()).unwrap();
        let root = base.join("data").join("studio").join("registry");
        std::fs::create_dir_all(base.join("home")).unwrap();
        let reg = Registry::open_with_home(&root, None, &base.join("home"));
        Env {
            _dir: dir,
            base,
            reg,
        }
    }

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn msg(r: Result<Value, Fail>) -> String {
        match r {
            Ok(v) => panic!("ожидался отказ, получено {v}"),
            Err(e) => e.into_serr().msg,
        }
    }

    /// Архив zip: (имя, данные, метод 0|8, external_attr, флаги).
    type Row<'a> = (&'a str, &'a [u8], u16, u32, u16);

    fn make_zip(rows: &[Row]) -> Vec<u8> {
        let (mut out, mut central) = (vec![], vec![]);
        for (name, data, method, external, flags) in rows {
            let body = if *method == 8 {
                let mut e =
                    flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let mut crc = flate2::Crc::new();
            crc.update(data);
            let off = out.len() as u32;
            let mut local = vec![];
            local.extend(0x0403_4b50u32.to_le_bytes());
            local.extend(20u16.to_le_bytes());
            local.extend(flags.to_le_bytes());
            local.extend(method.to_le_bytes());
            local.extend([0u8; 4]);
            local.extend(crc.sum().to_le_bytes());
            local.extend((body.len() as u32).to_le_bytes());
            local.extend((data.len() as u32).to_le_bytes());
            local.extend((name.len() as u16).to_le_bytes());
            local.extend(0u16.to_le_bytes());
            local.extend(name.as_bytes());
            out.extend(&local);
            out.extend(&body);
            central.extend(0x0201_4b50u32.to_le_bytes());
            central.extend([20u8, 3, 20, 0]);
            central.extend(flags.to_le_bytes());
            central.extend(method.to_le_bytes());
            central.extend([0u8; 4]);
            central.extend(crc.sum().to_le_bytes());
            central.extend((body.len() as u32).to_le_bytes());
            central.extend((data.len() as u32).to_le_bytes());
            central.extend((name.len() as u16).to_le_bytes());
            central.extend([0u8; 8]);
            central.extend(external.to_le_bytes());
            central.extend(off.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let cd_off = out.len() as u32;
        out.extend(&central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend((rows.len() as u16).to_le_bytes());
        out.extend((rows.len() as u16).to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(cd_off.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    const FILE: u32 = 0o100644 << 16;

    #[test]
    fn folder_import_of_a_skill() {
        let e = env();
        let src = e.base.join("src").join("my skill");
        put(
            &src.join("SKILL.md"),
            "---\nname: demo\ndescription: Проба\n---\nТело",
        );
        put(&src.join("ref").join("notes.txt"), "заметки");
        put(&src.join(".env"), "KEY=1");
        put(&src.join("node_modules").join("x.js"), "x");
        let r = e.reg.import_folder(&src.to_string_lossy()).unwrap();
        assert_eq!(r["copied"], 2);
        assert_eq!(r["skills"], json!(["demo"]));
        assert_eq!(r["left_out"], 1);
        let dest = e.reg.root.join("skills").join("demo");
        assert!(dest.join("ref").join("notes.txt").is_file());
        assert!(!dest.join(".env").exists());
        assert!(!dest.join("node_modules").exists());
        let row = e.reg.find("demo").unwrap();
        assert_eq!(row["kind"], "imported");
        assert_eq!(row["source"], "папка my skill");
        assert_eq!(row["editable"], false);
        // повторный импорт заменяет копию, скилл, созданный здесь, — нет
        e.reg
            .save_skill(&json!("own"), &json!("свой"), &json!("тело"))
            .unwrap();
        let other = e.base.join("own");
        put(&other.join("SKILL.md"), "чужой");
        let m = msg(e.reg.import_folder(&other.to_string_lossy()));
        assert_eq!(m, "own: имя занято скиллом, созданным здесь");
    }

    #[test]
    fn plugin_import_takes_skills_and_commands_only() {
        let e = env();
        let src = e.base.join("plug");
        put(
            &src.join(".claude-plugin").join("plugin.json"),
            r#"{"name": "Мой плагин", "version": "1.2", "description": "d"}"#,
        );
        put(&src.join("skills").join("s1").join("SKILL.md"), "навык");
        put(&src.join("skills").join("bad name").join("SKILL.md"), "x");
        put(&src.join("commands").join("go.md"), "команда");
        put(&src.join("commands").join("run.sh"), "echo");
        put(&src.join("hooks").join("h.json"), "{}");
        let r = e.reg.import_folder(&src.to_string_lossy()).unwrap();
        assert_eq!(r["plugins"], json!(["Мой-плагин"]));
        assert_eq!(r["copied"], 2);
        assert_eq!(r["dropped"], json!(["хуки"]));
        assert_eq!(
            r["skipped"],
            json!([{"name": "bad name", "why": "недопустимое имя"}])
        );
        let dest = e.reg.root.join("plugins").join("Мой-плагин");
        assert!(dest.join("commands").join("go.md").is_file());
        assert!(!dest.join("commands").join("run.sh").exists());
        assert!(!dest.join("hooks").exists());
        let p = &e.reg.plugins()[0];
        assert_eq!(
            (p["skills"].clone(), p["commands"].clone()),
            (json!(1), json!(1))
        );
        assert!(e.reg.find("Мой-плагин:s1").is_some());
    }

    #[test]
    fn zip_import_and_refusals() {
        let e = env();
        let arch = e.base.join("a.zip");
        let ok = make_zip(&[
            ("pack/SKILL.md", b"---\nname: zipped\n---\nbody", 8, FILE, 0),
            ("pack/data/x.txt", b"stored", 0, FILE, 0),
            ("pack/secrets.json", b"{}", 0, FILE, 0),
        ]);
        std::fs::write(&arch, &ok).unwrap();
        let r = e.reg.import_archive(&arch, "Мой архив.zip").unwrap();
        assert_eq!(
            (r["copied"].clone(), r["left_out"].clone()),
            (json!(2), json!(1))
        );
        assert_eq!(r["skills"], json!(["zipped"]));
        let cases: [(&[Row], &str); 6] = [
            (
                &[("../evil.txt", b"x", 0, FILE, 0)],
                "Архив отклонён: недопустимый путь ../evil.txt",
            ),
            (
                &[("a/../../x", b"x", 0, FILE, 0)],
                "Архив отклонён: недопустимый путь a/../../x",
            ),
            (
                &[("link", b"t", 0, 0o120777 << 16, 0)],
                "Архив отклонён: ссылка внутри (link)",
            ),
            (
                &[("x.txt", b"x", 0, FILE, 1)],
                "Архив отклонён: файлы зашифрованы",
            ),
            (
                &[("A.txt", b"x", 0, FILE, 0), ("a.TXT", b"y", 0, FILE, 0)],
                "Архив отклонён: два файла с одним именем",
            ),
            (
                &[("x.txt", b"x", 12, FILE, 0)],
                "Архив отклонён: метод сжатия не поддерживается (x.txt), нужен deflate",
            ),
        ];
        for (rows, want) in cases {
            std::fs::write(&arch, make_zip(rows)).unwrap();
            assert_eq!(msg(e.reg.import_archive(&arch, "a.zip")), want);
        }
        // испорченные данные: CRC не сходится
        let mut bad = make_zip(&[("x/SKILL.md", b"hello", 0, FILE, 0)]);
        let at = bad.windows(5).position(|w| w == b"hello").unwrap();
        bad[at] = b'j';
        std::fs::write(&arch, &bad).unwrap();
        assert_eq!(
            msg(e.reg.import_archive(&arch, "a.zip")),
            "Архив не прочитан: BadZipFile"
        );
        std::fs::write(&arch, b"not a zip").unwrap();
        assert_eq!(
            msg(e.reg.import_archive(&arch, "a.zip")),
            "Архив не прочитан: BadZipFile"
        );
        // ни одной служебной папки распаковки не осталось
        let left: Vec<_> = std::fs::read_dir(&e.reg.root)
            .unwrap()
            .flatten()
            .filter(|x| x.file_name().to_string_lossy().starts_with(".import-"))
            .collect();
        assert!(left.is_empty());
    }

    #[test]
    fn copy_skips_links() {
        let e = env();
        let src = e.base.join("linked");
        put(&src.join("SKILL.md"), "тело");
        let outside = e.base.join("outside.txt");
        put(&outside, "чужое");
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&outside, src.join("leak.txt")).is_ok();
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&outside, src.join("leak.txt")).is_ok();
        let r = e.reg.import_folder(&src.to_string_lossy()).unwrap();
        assert_eq!(r["copied"], 1);
        let dest = e.reg.root.join("skills").join("linked");
        assert!(!dest.join("leak.txt").exists());
        if made {
            assert_eq!(r["left_out"], 1);
        }
        // корень-ссылка и путь не на локальном диске не принимаются
        assert_eq!(
            msg(e.reg.import_folder("relative\\path")),
            "Папка: полный локальный путь"
        );
        assert_eq!(
            msg(e.reg.import_folder("\\\\server\\share")),
            "Папка: полный локальный путь"
        );
        let data = e.reg.root.parent().unwrap().parent().unwrap();
        assert_eq!(
            msg(e.reg.import_folder(&data.to_string_lossy())),
            "Папка данных хаба не импортируется: там хранятся его секреты"
        );
    }

    #[test]
    fn finished_refuses_when_nothing_copied() {
        let mut r = Report::default();
        r.skipped.push(("x".into(), "слишком много файлов".into()));
        match finished(r) {
            Err(f) => assert_eq!(f.into_serr().msg, "x: слишком много файлов"),
            Ok(v) => panic!("{v}"),
        }
        let v = finished(Report::default()).unwrap();
        assert_eq!(
            v,
            json!({"copied": 0, "skills": [], "plugins": [], "skipped": [], "left_out": 0, "dropped": []})
        );
        let e = env();
        let empty = e.base.join("plug2");
        put(&empty.join("plugin.json"), r#"{"name": "p"}"#);
        assert_eq!(
            msg(e.reg.import_folder(&empty.to_string_lossy())),
            "p: в плагине нет скиллов и команд"
        );
    }

    #[test]
    fn budget_counts_parent() {
        let whole = Budget::new(2, 100, None);
        let one = Budget::new(10, 100, Some(&whole));
        one.take(1, 50).unwrap();
        one.take(1, 50).unwrap();
        assert!(matches!(one.take(1, 0), Err(Fail::Limit(m)) if m == "слишком много файлов"));
    }
}
