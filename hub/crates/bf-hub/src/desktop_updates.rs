//! `desktop_updates.py`: публичный манифест интерфейса для BlackFox Desktop (`/updates/desktop-ui.json`)
//! и выдача файлов выпуска из `data/updates/` (`/updates/<имя>`). Только чтение, без входа.
//! Ссылки (symlink, reparse point, жёсткие ссылки) не отдаются; файл сверяется после открытия.

use crate::api::Ctx;
use crate::http::Resp;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const STATIC_EXT: &[&str] = &[
    "html",
    "js",
    "mjs",
    "css",
    "png",
    "jpg",
    "jpeg",
    "gif",
    "svg",
    "ico",
    "webp",
    "json",
    "webmanifest",
    "woff",
    "woff2",
    "ttf",
    "map",
];
const DYNAMIC: &[&str] = &["api", "updates", "downloads", "shield", "e", "lab", "data"];
const MAX_FILES: usize = 4096;
const MAX_FILE: u64 = 16 * 1024 * 1024;
const MAX_TOTAL: u64 = 128 * 1024 * 1024;
const MAX_MANIFEST: usize = 1024 * 1024;
/// До этого размера ответ собирается в памяти; больше — отдаётся потоком из проверенного дескриптора.
const MAX_ARTIFACT: u64 = 16 * 1024 * 1024;
const CHUNK: usize = 256 * 1024;

/// `os.lstat` без перехода по ссылкам: то, что сверяет Python (`_stamp`, `_linked`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stat {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: u128,
    ctime: u128,
    is_dir: bool,
    is_file: bool,
    linked: bool,
}

impl Stat {
    /// `_stamp(st)[:4]`.
    fn head(&self) -> (u64, u64, u64, u128) {
        (self.dev, self.ino, self.size, self.mtime)
    }

    fn stamp(&self) -> (u64, u64, u64, u128, u128) {
        (self.dev, self.ino, self.size, self.mtime, self.ctime)
    }
}

#[cfg(unix)]
fn stat_of(m: &std::fs::Metadata) -> Stat {
    use std::os::unix::fs::MetadataExt;
    let ft = m.file_type();
    let ns = |s: i64, n: i64| (s.max(0) as u128) * 1_000_000_000 + n.max(0) as u128;
    Stat {
        dev: m.dev(),
        ino: m.ino(),
        size: m.size(),
        mtime: ns(m.mtime(), m.mtime_nsec()),
        ctime: ns(m.ctime(), m.ctime_nsec()),
        is_dir: ft.is_dir(),
        is_file: ft.is_file(),
        linked: ft.is_symlink() || (ft.is_file() && m.nlink() != 1),
    }
}

#[cfg(unix)]
fn lstat(path: &Path) -> std::io::Result<Stat> {
    std::fs::symlink_metadata(path).map(|m| stat_of(&m))
}

#[cfg(unix)]
fn fstat(f: &File) -> std::io::Result<Stat> {
    f.metadata().map(|m| stat_of(&m))
}

#[cfg(unix)]
fn open_nofollow(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    const FLAGS: i32 = 0o100000 | 0o4000;
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "aarch64", target_arch = "arm"))
    ))]
    const FLAGS: i32 = 0o400000 | 0o4000;
    #[cfg(target_os = "macos")]
    const FLAGS: i32 = 0x0100 | 0x0004;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const FLAGS: i32 = 0;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FLAGS)
        .open(path)
}

#[cfg(windows)]
mod win {
    use super::Stat;
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    #[repr(C)]
    #[derive(Default)]
    struct Info {
        attrs: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        written: [u32; 2],
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(handle: *mut core::ffi::c_void, info: *mut Info) -> i32;
    }

    const REPARSE: u32 = 0x400;
    const DIRECTORY: u32 = 0x10;
    const DEVICE: u32 = 0x40;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const READ_ATTRIBUTES: u32 = 0x80;
    const SHARE_ALL: u32 = 0x7;

    pub fn fstat(f: &File) -> std::io::Result<Stat> {
        let mut i = Info::default();
        // SAFETY: дескриптор открыт, структура совпадает с BY_HANDLE_FILE_INFORMATION.
        if unsafe { GetFileInformationByHandle(f.as_raw_handle() as *mut _, &mut i) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let ft = |t: [u32; 2]| ((t[1] as u128) << 32 | t[0] as u128) * 100;
        let is_dir = i.attrs & DIRECTORY != 0;
        let linked = i.attrs & REPARSE != 0;
        let is_file = !is_dir && !linked && i.attrs & DEVICE == 0;
        Ok(Stat {
            dev: i.volume as u64,
            ino: (i.index_high as u64) << 32 | i.index_low as u64,
            size: (i.size_high as u64) << 32 | i.size_low as u64,
            mtime: ft(i.written),
            ctime: ft(i.created),
            is_dir,
            is_file,
            linked: linked || (is_file && i.links != 1),
        })
    }

    fn open(path: &Path, access: u32) -> std::io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .access_mode(access)
            .share_mode(SHARE_ALL)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(path)
    }

    pub fn lstat(path: &Path) -> std::io::Result<Stat> {
        fstat(&open(path, READ_ATTRIBUTES)?)
    }

    pub fn open_nofollow(path: &Path) -> std::io::Result<File> {
        open(path, 0x8000_0000 | READ_ATTRIBUTES)
    }
}

#[cfg(windows)]
use win::{fstat, lstat, open_nofollow};

/// `code_workspace.WINDOWS_RESERVED | {"conin$", "conout$"}`.
fn reserved(stem: &str) -> bool {
    let s = stem.to_lowercase();
    if matches!(
        s.as_str(),
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
    ) {
        return true;
    }
    ["com", "lpt"].iter().any(|p| {
        s.strip_prefix(p)
            .is_some_and(|d| d.len() == 1 && ("1"..="9").contains(&d))
    })
}

/// `str.isprintable()` с запасом: управляющие, пробельные кроме пробела, форматные и частные символы — нет.
fn printable(c: char) -> bool {
    let u = c as u32;
    !(c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(u, 0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x180E | 0x200B..=0x200F
            | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0xE000..=0xF8FF
            | 0xF0000..)
        || (u & 0xFFFE) == 0xFFFE)
}

/// `_portable(name)`.
fn portable(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with([' ', '.'])
        && name
            .chars()
            .all(|c| printable(c) && !"/\\:<>\"|?*#%".contains(c))
        && !reserved(name.split('.').next().unwrap_or(""))
}

/// `_open_regular(path, expected)`: открыть без перехода по ссылке и убедиться, что это тот же файл.
fn open_regular(path: &Path, expected: &Stat) -> std::io::Result<File> {
    let gone = || std::io::Error::from(std::io::ErrorKind::NotFound);
    if expected.linked || !expected.is_file {
        return Err(gone());
    }
    let f = open_nofollow(path)?;
    let actual = fstat(&f)?;
    if actual.linked || actual.head() != expected.head() {
        return Err(std::io::Error::other("File changed"));
    }
    Ok(f)
}

/// `_digest(path, expected)`.
fn digest(path: &Path, expected: &Stat) -> std::io::Result<String> {
    let mut f = open_regular(path, expected)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > expected.size {
            return Err(std::io::Error::other("File grew during digest"));
        }
        h.update(&buf[..n]);
    }
    if total != expected.size || fstat(&f)?.head() != expected.head() {
        return Err(std::io::Error::other("File changed during digest"));
    }
    Ok(hex::encode(h.finalize()))
}

type Stamp = (u64, u64, u64, u128, u128);

#[derive(Default)]
struct Cache {
    root: Option<PathBuf>,
    snapshot: Option<(String, Vec<u8>)>,
    hashes: HashMap<String, (Stamp, String)>,
    scan_after: Option<Instant>,
    rehash_after: Option<Instant>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// `ManifestCache.get(root)`: (revision, json) или ошибка (→ 503).
fn manifest(cache: &mut Cache, root: &Path, max_file: u64) -> Result<(String, Vec<u8>), String> {
    let now = Instant::now();
    let same = cache.root.as_deref() == Some(root);
    if same && cache.scan_after.is_some_and(|t| now < t) {
        if let Some(s) = &cache.snapshot {
            return Ok(s.clone());
        }
    }
    let reuse = same && cache.rehash_after.is_some_and(|t| now < t);
    let previous = if reuse {
        std::mem::take(&mut cache.hashes)
    } else {
        HashMap::new()
    };
    let e = |x: std::io::Error| x.to_string();
    let mut files: Vec<(String, u64, String)> = vec![];
    let mut names: HashSet<String> = HashSet::new();
    let mut hashes: HashMap<String, (Stamp, String)> = HashMap::new();
    let mut directories: Vec<(PathBuf, Stamp)> = vec![];
    let mut pending = vec![root.to_path_buf()];
    let (mut total, mut visited) = (0u64, 0usize);
    while let Some(folder) = pending.pop() {
        let entry = lstat(&folder).map_err(e)?;
        if entry.linked || !entry.is_dir {
            return Err("Invalid UI directory".into());
        }
        directories.push((folder.clone(), entry.stamp()));
        for item in std::fs::read_dir(&folder).map_err(e)? {
            let item = item.map_err(e)?;
            visited += 1;
            if visited > 20000 {
                return Err("Tree scan exceeds limit".into());
            }
            let Some(name) = item.file_name().to_str().map(str::to_string) else {
                return Err("Invalid or duplicate public UI path".into());
            };
            let low = name.to_lowercase();
            if name.starts_with('.')
                || crate::code_ws::is_secret_name(&name)
                || low == "node_modules"
                || (folder == root && DYNAMIC.contains(&low.as_str()))
            {
                continue;
            }
            let path = item.path();
            let st = lstat(&path).map_err(e)?;
            if st.linked {
                continue;
            }
            let ext = Path::new(&name)
                .extension()
                .and_then(|x| x.to_str())
                .unwrap_or("")
                .to_lowercase();
            if !st.is_dir && (!st.is_file || !STATIC_EXT.contains(&ext.as_str())) {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map_err(|_| "Invalid UI path".to_string())?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if !portable(&name) || rel.len() > 1024 || !names.insert(rel.to_lowercase()) {
                return Err("Invalid or duplicate public UI path".into());
            }
            if st.is_dir {
                pending.push(path);
                continue;
            }
            total += st.size;
            if files.len() >= MAX_FILES || st.size > max_file || total > MAX_TOTAL {
                return Err("UI release exceeds size limits".into());
            }
            let stamp = st.stamp();
            let hexd = match previous.get(&rel) {
                Some((s, h)) if *s == stamp => h.clone(),
                _ => digest(&path, &st).map_err(e)?,
            };
            hashes.insert(rel.clone(), (stamp, hexd.clone()));
            files.push((rel, st.size, hexd));
        }
    }
    if !hashes.contains_key("index.html") {
        return Err("Missing UI entry point".into());
    }
    for (folder, stamp) in &directories {
        if lstat(folder).map_err(e)?.stamp() != *stamp {
            return Err("UI tree changed during scan".into());
        }
    }
    let (revision, raw) = manifest_json(files)?;
    cache.root = Some(root.to_path_buf());
    cache.hashes = hashes;
    cache.snapshot = Some((revision.clone(), raw.clone()));
    cache.scan_after = Some(now + Duration::from_secs(1));
    if !reuse {
        cache.rehash_after = Some(now + Duration::from_secs(60));
    }
    Ok((revision, raw))
}

/// Манифест вшитой копии интерфейса — по тем же правилам отбора, что и обход папки.
fn manifest_embedded() -> Result<(String, Vec<u8>), String> {
    static M: std::sync::OnceLock<Result<(String, Vec<u8>), String>> = std::sync::OnceLock::new();
    M.get_or_init(|| {
        let mut files: Vec<(String, u64, String)> = vec![];
        let mut names: HashSet<String> = HashSet::new();
        let mut total = 0u64;
        for (i, e) in crate::embedded::WEB.iter().enumerate() {
            let parts: Vec<&str> = e.path.split('/').collect();
            let hidden = parts.iter().enumerate().any(|(k, name)| {
                let low = name.to_lowercase();
                name.starts_with('.')
                    || crate::code_ws::is_secret_name(name)
                    || low == "node_modules"
                    || (k == 0 && DYNAMIC.contains(&low.as_str()))
            });
            let ext = Path::new(e.path)
                .extension()
                .and_then(|x| x.to_str())
                .unwrap_or("")
                .to_lowercase();
            if hidden || !STATIC_EXT.contains(&ext.as_str()) {
                continue;
            }
            for k in 1..=parts.len() {
                if !names.insert(parts[..k].join("/").to_lowercase()) && k == parts.len() {
                    return Err("Invalid or duplicate public UI path".into());
                }
            }
            if !parts.iter().all(|n| portable(n)) || e.path.len() > 1024 {
                return Err("Invalid or duplicate public UI path".into());
            }
            let size = e.data.len() as u64;
            total += size;
            if files.len() >= MAX_FILES || size > MAX_FILE || total > MAX_TOTAL {
                return Err("UI release exceeds size limits".into());
            }
            files.push((e.path.to_string(), size, crate::embedded::web_sha256(i).to_string()));
        }
        manifest_json(files)
    })
    .clone()
}

/// Ревизия и JSON манифеста по списку (путь, размер, sha256).
fn manifest_json(mut files: Vec<(String, u64, String)>) -> Result<(String, Vec<u8>), String> {
    if !files.iter().any(|f| f.0 == "index.html") {
        return Err("Missing UI entry point".into());
    }
    // Python сортирует по str (кодовые точки) — для UTF-8 порядок байтов тот же.
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut d = Sha256::new();
    for (path, size, sha) in &files {
        d.update(path.as_bytes());
        d.update(b"\0");
        d.update(size.to_string().as_bytes());
        d.update(b"\0");
        d.update(hex::decode(sha).unwrap_or_default());
    }
    let revision = hex::encode(d.finalize());
    let list: Vec<_> = files
        .iter()
        .map(|(p, s, h)| json!({"path": p, "size": s, "sha256": h}))
        .collect();
    let raw = serde_json::to_string(&json!({"schema": 1, "revision": revision, "files": list}))
        .unwrap_or_default()
        .into_bytes();
    if raw.len() > MAX_MANIFEST {
        return Err("Manifest exceeds size limit".into());
    }
    Ok((revision, raw))
}

fn manifest_resp(c: &mut Ctx<'_>) -> Resp {
    let web = c.app.web_dir.clone();
    let got = if crate::embedded::web_on_disk(&web) {
        let mut g = CACHE.lock().unwrap_or_else(|p| p.into_inner());
        manifest(g.get_or_insert_with(Cache::default), &web, MAX_FILE)
    } else {
        manifest_embedded()
    };
    let Ok((revision, raw)) = got else {
        let mut r = Resp::new(503);
        r.add("Cache-Control", "no-store");
        r.add("Retry-After", "2");
        r.add("Content-Length", "0");
        return r;
    };
    let fresh = crate::statics::matches_etag(&c.req.header_all("If-None-Match"), &revision);
    let mut r = Resp::new(if fresh { 304 } else { 200 });
    r.add("Cache-Control", "no-cache");
    r.add("ETag", format!("\"{revision}\""));
    if !fresh {
        r.add("Content-Type", "application/json");
        r.add("Content-Length", raw.len().to_string());
        r.body = raw;
    }
    r
}

/// Файл выпуска из `data/updates/` — те же проверки, что `desktop_updates.serve`.
/// Тело обновления: маленький файл — байтами, большой — открытым дескриптором и размером.
enum Artifact {
    Bytes(Vec<u8>),
    Stream(File, u64),
}

fn artifact(updates: &Path, name: &str) -> std::io::Result<Artifact> {
    let gone = || std::io::Error::from(std::io::ErrorKind::NotFound);
    let parent = lstat(updates)?;
    if !portable(name) || crate::code_ws::is_secret_name(name) || parent.linked || !parent.is_dir {
        return Err(gone());
    }
    let path = updates.join(name);
    let entry = lstat(&path)?;
    let mut f = open_regular(&path, &entry)?;
    let same = |a: &Stat, b: &Stat| a.dev == b.dev && a.ino == b.ino;
    if !same(&lstat(updates)?, &parent) || !same(&lstat(&path)?, &entry) {
        return Err(gone());
    }
    if entry.size > MAX_ARTIFACT {
        return Ok(Artifact::Stream(f, entry.size));
    }
    let mut body = Vec::with_capacity(entry.size as usize);
    (&mut f).take(entry.size).read_to_end(&mut body)?;
    if body.len() as u64 != entry.size {
        return Err(std::io::Error::other("short read"));
    }
    Ok(Artifact::Bytes(body))
}

/// GET `/updates/<имя>`.
pub fn get_updates(c: &mut Ctx<'_>) -> Resp {
    let raw = c
        .req
        .path
        .strip_prefix("/updates/")
        .unwrap_or("")
        .to_string();
    let name = crate::routes::unquote(&raw);
    if name == "desktop-ui.json" {
        return manifest_resp(c);
    }
    let updates = c.app.data_dir.join("updates");
    match artifact(&updates, &name) {
        Ok(a) => {
            let ctype = if name.ends_with(".json") {
                "application/json"
            } else {
                "application/octet-stream"
            };
            match a {
                Artifact::Bytes(body) => Resp::bytes(200, ctype, body),
                Artifact::Stream(f, size) => Resp::file_range(200, ctype, f, 0, size),
            }
            .header("Cache-Control", "no-cache")
        }
        Err(_) => Resp::json(404, &json!({"error": "нет такого обновления"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_reserved() {
        assert!(portable("BlackFox-Desktop_1.2.3_x64-setup.exe"));
        for bad in [
            "",
            ".x",
            "a.",
            "a ",
            "con.txt",
            "COM1",
            "conin$",
            "a/b",
            "a%2f",
            "a\u{200b}b",
        ] {
            assert!(!portable(bad), "{bad}");
        }
        assert!(portable("com0.js") && portable("console.js"));
    }

    #[test]
    fn manifest_of_embedded_ui() {
        let (rev, raw) = manifest_embedded().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        let files = v["files"].as_array().unwrap();
        assert_eq!(v["revision"], json!(rev));
        assert!(files.iter().any(|f| f["path"] == "index.html"));
        assert!(files.iter().any(|f| f["path"] == "atlas/neural/index.html"));
        // как при обходе папки: файлы не из списка расширений в манифест не входят
        assert!(!files.iter().any(|f| f["path"].as_str().unwrap().ends_with(".txt")));
        let index = crate::embedded::web_file("index.html").unwrap();
        let f = files.iter().find(|f| f["path"] == "index.html").unwrap();
        assert_eq!(f["sha256"], json!(hex::encode(Sha256::digest(index.data))));
    }

    #[test]
    fn manifest_scan_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("index.html"), b"before").unwrap();
        std::fs::write(root.join("notes.txt"), b"x").unwrap();
        std::fs::create_dir(root.join("lab")).unwrap();
        std::fs::write(root.join("lab/x.js"), b"x").unwrap();
        std::fs::write(root.join("credentials.json"), b"{}").unwrap();
        let mut c = Cache::default();
        let (rev, raw) = manifest(&mut c, root, MAX_FILE).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["files"].as_array().unwrap().len(), 1);
        let mut d = Sha256::new();
        let sha = Sha256::digest(b"before");
        d.update(b"index.html\x006\x00");
        d.update(sha);
        assert_eq!(rev, hex::encode(d.finalize()));
        c.scan_after = None;
        assert!(manifest(&mut c, root, 2).is_err());
        std::fs::remove_file(root.join("index.html")).unwrap();
        c.scan_after = None;
        assert!(manifest(&mut c, root, MAX_FILE).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("web");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("index.html"), b"x").unwrap();
        std::fs::write(dir.path().join("f.txt"), b"secret").unwrap();
        std::fs::hard_link(dir.path().join("f.txt"), root.join("linked.js")).unwrap();
        let (_, raw) = manifest(&mut Cache::default(), &root, MAX_FILE).unwrap();
        assert!(!String::from_utf8(raw).unwrap().contains("linked"));
        let upd = dir.path().join("updates");
        std::fs::create_dir(&upd).unwrap();
        std::fs::hard_link(dir.path().join("f.txt"), upd.join("a.bin")).unwrap();
        assert!(artifact(&upd, "a.bin").is_err());
        std::fs::write(upd.join("b.bin"), b"ok").unwrap();
        assert!(matches!(artifact(&upd, "b.bin").unwrap(), Artifact::Bytes(b) if b == b"ok"));
    }
}
