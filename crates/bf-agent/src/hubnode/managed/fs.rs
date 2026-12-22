//! Закреплённые папки управляемого доступа (`managed_directory` и файловые помощники node_agent.py), Windows.
//!
//! Каждый предок пути открывается по очереди без перехода по ссылкам и остаётся открытым, пока идёт действие: папку
//! нельзя переименовать, удалить или подменить. Права проверяются ещё раз по настоящему пути открытого дескриптора —
//! короткие имена 8.3, `subst` и прочие псевдонимы правил не обходят. Файлы — обычные, без жёстких ссылок и точек
//! соединения; новое содержимое публикуется переименованием уже проверенного открытого файла.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem as w;

const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const DELETE: u32 = 0x0001_0000;
const LIST_DIRECTORY: u32 = 0x1;
const TRAVERSE: u32 = 0x20;
const READ_ATTRIBUTES: u32 = 0x80;
const SHARE_READ: u32 = 1;
const SHARE_WRITE: u32 = 2;
const SHARE_DELETE: u32 = 4;

/// Ошибка действия: Value — отказ по правилам, действие не выполнялось (denied=true); Unknown — исход неизвестен;
/// Io — сбой файловой системы или хранилища (пути в ответ не попадают).
#[derive(Debug)]
pub enum MErr {
    Value(String),
    Unknown(String),
    Io(Error),
}

impl From<Error> for MErr {
    fn from(e: Error) -> MErr {
        MErr::Io(e)
    }
}

pub type R<T> = Result<T, MErr>;

pub fn verr<T>(msg: &str) -> R<T> {
    Err(MErr::Value(msg.into()))
}

pub fn not_found(e: &MErr) -> bool {
    matches!(e, MErr::Io(io) if io.kind() == ErrorKind::NotFound)
}

fn check(ok: i32) -> R<()> {
    if ok == 0 { Err(Error::last_os_error().into()) } else { Ok(()) }
}

// ---------------------------------------------------------------- имена и пути

/// Имя устройства Windows, в том числе с расширением: `nul.txt`, `COM¹`.
pub fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_lowercase();
    let port = |r: &str| matches!(r, "¹" | "²" | "³") || (r.len() == 1 && r.as_bytes()[0].is_ascii_digit());
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        || stem.strip_prefix("com").or_else(|| stem.strip_prefix("lpt")).is_some_and(port)
}

/// Имя, которое Windows откроет буквально: без потоков (`:`), масок, устройств и отбрасываемых точек и пробелов в конце.
pub fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c))
        && !is_device(name)
}

/// Части пути без корня (`Path.parts[1:]`).
pub fn tail(p: &Path) -> Vec<String> {
    p.components()
        .filter(|c| matches!(c, Component::Normal(_) | Component::ParentDir))
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect()
}

/// `C:\` для абсолютного пути на диске, иначе пусто (UNC, `\\?\`, `\\.\`, относительный).
pub fn drive(p: &Path) -> String {
    let mut c = p.components();
    match (c.next(), c.next()) {
        (Some(Component::Prefix(x)), Some(Component::RootDir)) if matches!(x.kind(), std::path::Prefix::Disk(_)) => {
            format!("{}\\", x.as_os_str().to_string_lossy().to_uppercase())
        }
        _ => String::new(),
    }
}

/// Абсолютный путь на локальном диске из буквальных имён.
pub fn local_path_ok(p: &Path) -> bool {
    !drive(p).is_empty() && tail(p).iter().all(|n| name_ok(n))
}

fn low(c: Component) -> String {
    c.as_os_str().to_string_lossy().to_lowercase()
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    a.components().map(low).eq(b.components().map(low))
}

/// `a.is_relative_to(b)`, без учёта регистра.
pub fn under(a: &Path, b: &Path) -> bool {
    let mut x = a.components().map(low);
    b.components().map(low).all(|p| x.next() == Some(p))
}

/// Без разбора пути в Win32: имена уже проверены, предел 260 знаков не действует.
fn verbatim(p: &Path) -> PathBuf {
    let mut s = OsString::from(r"\\?\");
    s.push(p.components().collect::<PathBuf>());
    PathBuf::from(s)
}

/// `\\?\C:\x` -> `C:\x`; сетевой путь остаётся как есть и дальше не проходит как локальный.
fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

/// Настоящий путь: полные имена, без ссылок и `subst`; несуществующий хвост — как есть.
pub fn real(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    for up in abs.ancestors() {
        if let (Ok(r), Ok(rest)) = (std::fs::canonicalize(up), abs.strip_prefix(up)) {
            return plain(r).join(rest).components().collect();
        }
    }
    abs
}

/// Настоящий путь открытого файла или папки.
fn final_path(f: &File) -> R<PathBuf> {
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: дескриптор открыт, длина буфера передана в знаках.
        let n = unsafe { w::GetFinalPathNameByHandleW(f.as_raw_handle() as _, buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
        if n == 0 {
            return Err(Error::last_os_error().into());
        }
        if n < buf.len() {
            return Ok(plain(OsString::from_wide(&buf[..n]).into()));
        }
        buf.resize(n + 1, 0);
    }
}

// ---------------------------------------------------------------- сведения

/// Сведения об открытом файле (os.fstat).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meta {
    pub dev: u64,
    pub ino: u64,
    pub nlink: u32,
    pub size: u64,
    pub mtime: u64,
    /// Время последнего изменения записи о файле: растёт, даже если mtime вернули назад.
    pub change: i64,
    pub is_dir: bool,
    pub reparse: bool,
}

pub type FileKey = (u64, u64, u64, u64, i64);

impl Meta {
    pub fn key(&self) -> FileKey {
        (self.dev, self.ino, self.size, self.mtime, self.change)
    }
    pub fn plain_file(&self) -> bool {
        !self.is_dir && !self.reparse && self.nlink == 1
    }
}

pub fn fmeta(f: &File) -> R<Meta> {
    let h = f.as_raw_handle();
    // SAFETY: дескриптор открыт; обе структуры — выходные буферы своего размера, нулевое значение допустимо.
    let (info, basic) = unsafe {
        let mut info: w::BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        check(w::GetFileInformationByHandle(h as _, &mut info))?;
        let mut basic: w::FILE_BASIC_INFO = std::mem::zeroed();
        let size = size_of::<w::FILE_BASIC_INFO>() as u32;
        check(w::GetFileInformationByHandleEx(h as _, w::FileBasicInfo, (&raw mut basic).cast(), size))?;
        (info, basic)
    };
    let wide = |hi: u32, lo: u32| ((hi as u64) << 32) | lo as u64;
    Ok(Meta {
        dev: info.dwVolumeSerialNumber as u64,
        ino: wide(info.nFileIndexHigh, info.nFileIndexLow),
        nlink: info.nNumberOfLinks,
        size: wide(info.nFileSizeHigh, info.nFileSizeLow),
        mtime: wide(info.ftLastWriteTime.dwHighDateTime, info.ftLastWriteTime.dwLowDateTime),
        change: basic.ChangeTime,
        is_dir: info.dwFileAttributes & 0x10 != 0,
        reparse: info.dwFileAttributes & 0x400 != 0,
    })
}

/// lstat.
pub fn path_meta(p: &Path) -> R<Meta> {
    fmeta(&open(p, READ_ATTRIBUTES, SHARE_READ | SHARE_WRITE | SHARE_DELETE, BACKUP_SEMANTICS)?)
}

/// (всего, свободно).
pub fn disk(p: &Path) -> R<(u64, u64)> {
    let (mut user, mut total, mut free) = (0u64, 0u64, 0u64);
    let name = nul(p);
    // SAFETY: строка завершена нулём, выходные значения — локальные переменные.
    check(unsafe { w::GetDiskFreeSpaceExW(name.as_ptr(), &mut user, &mut total, &mut free) })?;
    Ok((total, free))
}

/// Съёмный, жёсткий или электронный диск этой машины: `C:\`.
pub fn local_volume(root: &str) -> bool {
    let name = nul(Path::new(root));
    // SAFETY: строка завершена нулём.
    !root.is_empty() && matches!(unsafe { w::GetDriveTypeW(name.as_ptr()) }, 2 | 3 | 6)
}

pub fn volumes() -> Vec<String> {
    // SAFETY: без аргументов.
    let mask = unsafe { w::GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(i, c)| mask & (1 << i) != 0 && local_volume(&format!("{c}:\\")))
        .map(|(_, c)| format!("{c}:/"))
        .collect()
}

// ---------------------------------------------------------------- закреплённая папка

fn nul(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

fn open(p: &Path, access: u32, share: u32, flags: u32) -> R<File> {
    Ok(OpenOptions::new().access_mode(access).share_mode(share).custom_flags(flags | OPEN_REPARSE_POINT).open(p)?)
}

/// Открыть папку так, чтобы её нельзя было переименовать. Одного FILE_READ_ATTRIBUTES мало: такой дескриптор в
/// проверке совместного доступа не участвует, поэтому нужно право чтения списка или прохода.
fn open_dir(p: &Path) -> R<File> {
    let share = SHARE_READ | SHARE_WRITE;
    match open(p, LIST_DIRECTORY | READ_ATTRIBUTES, share, BACKUP_SEMANTICS) {
        Err(MErr::Io(e)) if e.kind() == ErrorKind::PermissionDenied => {
            open(p, TRAVERSE | READ_ATTRIBUTES, share, BACKUP_SEMANTICS)
        }
        other => other,
    }
}

/// Папка, открытая вместе со всеми предками.
#[derive(Debug)]
pub struct Dir {
    path: PathBuf,
    /// Настоящий путь по дескриптору — по нему проверяются права.
    pub real: PathBuf,
    held: Vec<File>,
}

/// `managed_directory`: закрепить каждого предка. grant — корень разрешения и его [том, номер] при выдаче.
pub fn pin(path: &Path, grant: Option<(&Path, &[u64])>) -> R<Dir> {
    if !local_path_ok(path) {
        return verr("Нужен абсолютный локальный путь без ссылок");
    }
    let mut chain: Vec<&Path> = path.ancestors().collect();
    chain.reverse();
    let mut held = vec![];
    let mut inside = grant.is_none();
    for comp in chain {
        let h = open_dir(&verbatim(comp))?;
        let m = fmeta(&h)?;
        if !m.is_dir || m.reparse {
            return verr("Ссылки и точки соединения недоступны");
        }
        if let Some((root, ident)) = grant
            && same_path(comp, root)
        {
            if ident != [m.dev, m.ino] {
                return verr("Рабочая область была заменена. Требуется новая выдача.");
            }
            inside = true;
        }
        held.push(h);
    }
    let Some(last) = held.last().filter(|_| inside) else {
        return verr("Переход за пределы выбранной области запрещён");
    };
    Ok(Dir { path: verbatim(path), real: final_path(last)?, held })
}

impl Dir {
    pub fn meta(&self) -> R<Meta> {
        fmeta(self.held.last().ok_or_else(|| MErr::Value("Некорректный путь".into()))?)
    }

    /// Файл открыт именно в этой папке под этим именем.
    fn holds(&self, f: &File, name: &str) -> R<bool> {
        Ok(same_path(&final_path(f)?, &self.real.join(name)))
    }

    fn open_file(&self, name: &str, access: u32, share: u32) -> R<(File, Meta)> {
        let f = open(&self.path.join(name), access, share, 0)?;
        let m = fmeta(&f)?;
        if !m.plain_file() || !final_path(&f)?.parent().is_some_and(|p| same_path(p, &self.real)) {
            return verr("Доступен только обычный файл без ссылок");
        }
        Ok((f, m))
    }

    /// Обычный файл для чтения; пока он открыт, его не изменить и не удалить.
    pub fn open_read(&self, name: &str) -> R<(File, Meta)> {
        self.open_file(name, GENERIC_READ, SHARE_READ)
    }

    /// То же для последующей замены: изменить файл нельзя, заменить его под нашим контролем — можно.
    pub fn open_hold(&self, name: &str) -> R<(File, Meta)> {
        self.open_file(name, GENERIC_READ, SHARE_READ | SHARE_DELETE)
    }

    /// Для чтения и удаления по дескриптору.
    pub fn open_delete(&self, name: &str) -> R<(File, Meta)> {
        self.open_file(name, GENERIC_READ | DELETE, SHARE_READ)
    }

    /// Новый временный файл в этой папке; до публикации его никто другой не меняет.
    pub fn create(&self, name: &str) -> R<File> {
        let f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .share_mode(SHARE_READ)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(self.path.join(name))?;
        if !self.holds(&f, name)? {
            delete_open(&f)?;
            return verr("Рабочая область была заменена. Требуется новая выдача.");
        }
        Ok(f)
    }

    /// Дать готовому файлу имя, не заменяя существующий.
    pub fn publish(&self, tmp: &File, name: &str) -> R<()> {
        self.rename(tmp, name, w::FileRenameInfo, 0)?;
        self.published(tmp, name)
    }

    /// Заменить `name` готовым файлом. `old` — прежний файл, открытый `open_hold`: до замены его никто не изменит.
    pub fn replace(&self, tmp: &File, name: &str, old: File) -> R<()> {
        if !self.holds(&old, name)? {
            return verr("Файл был заменён");
        }
        const REPLACE: u32 = 1;
        const POSIX: u32 = 2;
        if self.rename(tmp, name, w::FileRenameInfoEx, REPLACE | POSIX).is_err() {
            // без семантики POSIX (FAT, старая Windows) открытый файл не заменить
            drop(old);
            self.rename(tmp, name, w::FileRenameInfo, REPLACE)?;
        }
        self.published(tmp, name)
    }

    fn published(&self, tmp: &File, name: &str) -> R<()> {
        if self.holds(tmp, name)? { Ok(()) } else { Err(MErr::Unknown("Файл сохранён не там, где ожидалось. Проверьте папку.".into())) }
    }

    fn rename(&self, f: &File, name: &str, class: i32, flags: u32) -> R<()> {
        let to: Vec<u16> = self.path.join(name).as_os_str().encode_wide().collect();
        let head = std::mem::offset_of!(w::FILE_RENAME_INFO, FileName);
        let size = head + (to.len() + 1) * 2;
        let mut buf = vec![0u64; size.div_ceil(8) + 1];
        let info = buf.as_mut_ptr().cast::<w::FILE_RENAME_INFO>();
        // SAFETY: буфер выровнен по 8 байт, обнулён и вмещает заголовок, имя и завершающий ноль; дескриптор открыт с DELETE.
        check(unsafe {
            (*info).Anonymous.Flags = flags;
            (*info).FileNameLength = (to.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(to.as_ptr(), (&raw mut (*info).FileName).cast(), to.len());
            w::SetFileInformationByHandle(f.as_raw_handle() as _, class, info.cast(), size as u32)
        })
    }

    /// ReplaceFileW: замена с сохранением прав, атрибутов и потоков прежнего файла (`old` — из `open_hold`).
    pub fn replace_keep(&self, tmp: File, tmp_name: &str, name: &str, old: File) -> R<()> {
        if !self.holds(&old, name)? {
            return verr("Файл был заменён");
        }
        drop(tmp); // ReplaceFileW открывает подготовленный файл на запись сам
        let (a, b) = (nul(&self.path.join(name)), nul(&self.path.join(tmp_name)));
        // SAFETY: строки завершены нулём и живут до конца вызова.
        check(unsafe { w::ReplaceFileW(a.as_ptr(), b.as_ptr(), std::ptr::null(), 0, std::ptr::null(), std::ptr::null()) })
    }

    /// Убрать свой временный файл, если он остался.
    pub fn remove_temp(&self, name: &str) -> R<()> {
        match std::fs::remove_file(self.path.join(name)) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub fn stat(&self, name: &str) -> R<Meta> {
        path_meta(&self.path.join(name))
    }

    /// Имена в папке; после чтения проверяется, что папка осталась папкой.
    pub fn names(&self) -> R<Vec<String>> {
        let out = std::fs::read_dir(&self.path)?
            .map(|e| Ok(e?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<Vec<_>, Error>>()?;
        if self.meta()?.reparse {
            return verr("Ссылки и точки соединения недоступны");
        }
        Ok(out)
    }
}

/// Удалить уже открытый и проверенный файл (дескриптор с правом DELETE).
pub fn delete_open(f: &File) -> R<()> {
    let info = w::FILE_DISPOSITION_INFO { DeleteFile: true };
    let size = size_of::<w::FILE_DISPOSITION_INFO>() as u32;
    // SAFETY: дескриптор открыт с правом DELETE, структура нужного размера.
    check(unsafe { w::SetFileInformationByHandle(f.as_raw_handle() as _, w::FileDispositionInfo, (&raw const info).cast(), size) })
}

// ---------------------------------------------------------------- содержимое

/// SHA-256 всего файла с начала.
pub fn hash_file(f: &mut File) -> R<String> {
    use sha2::Digest;
    f.seek(SeekFrom::Start(0))?;
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut std::io::BufReader::with_capacity(1 << 20, f), &mut h)?;
    Ok(hex::encode(h.finalize()))
}

pub fn read_up_to(f: &mut File, limit: usize) -> R<Vec<u8>> {
    let mut out = vec![];
    f.take(limit as u64).read_to_end(&mut out)?;
    Ok(out)
}

pub fn write_all_sync(f: &mut File, data: &[u8]) -> R<()> {
    f.write_all(data)?;
    Ok(f.sync_all()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident(d: &Dir) -> Vec<u64> {
        let m = d.meta().unwrap();
        vec![m.dev, m.ino]
    }

    #[test]
    fn names_windows_would_reinterpret_are_refused() {
        for bad in ["", ".", "..", "a.", "a ", "a:b", "a::$DATA", "x*", "a?", "a|b", "a\u{1}", "a\\b", "a/b", "nul", "NUL.txt", "con .md",
                    "COM1", "com0.log", "LPT¹", "conin$", "CONOUT$.x", "$I30:$INDEX_ALLOCATION"] {
            assert!(!name_ok(bad), "{bad:?}");
        }
        for good in ["a", ".hidden", "console", "com10", "lpt", "комета.txt", "PROGRA~1", "a b.c"] {
            assert!(name_ok(good), "{good:?}");
        }
        for bad in [r"\\srv\share\x", r"\\?\C:\x", r"\\.\C:\x", r"C:x", r"\x", "x", r"C:\a\..\b", r"C:\a\con"] {
            assert!(!local_path_ok(Path::new(bad)), "{bad}");
        }
        assert!(local_path_ok(Path::new("c:/a/b")) && drive(Path::new("c:/a")) == "C:\\");
        assert!(under(Path::new(r"C:\A\b"), Path::new("c:/a")) && !under(Path::new(r"C:\ab"), Path::new(r"C:\a")));
    }

    #[test]
    fn pinned_folder_cannot_be_swapped() {
        let t = tempfile::tempdir().unwrap();
        let root = real(t.path()).join("grant");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let id = ident(&pin(&root, None).unwrap());
        let d = pin(&root.join("sub"), Some((&root, &id))).unwrap();
        for p in [root.join("sub"), root.clone()] {
            assert!(std::fs::rename(&p, p.with_file_name("moved")).is_err(), "{}", p.display());
        }
        assert!(std::fs::remove_dir(root.join("sub")).is_err());
        drop(d);
        std::fs::rename(&root, root.with_file_name("moved")).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        assert!(matches!(pin(&root.join("sub"), Some((&root, &id))), Err(MErr::Value(m)) if m.contains("заменена")));
        // корень разрешения обязан быть среди предков
        assert!(matches!(pin(t.path(), Some((&root, &id))), Err(MErr::Value(_))));
    }

    #[test]
    fn held_file_is_replaced_without_a_gap() {
        let t = tempfile::tempdir().unwrap();
        let d = pin(&real(t.path()), None).unwrap();
        let path = t.path().join("a.txt");
        for keep in [false, true] {
            std::fs::write(&path, "old").unwrap();
            let (old, _) = d.open_hold("a.txt").unwrap();
            assert!(std::fs::write(&path, "чужое").is_err(), "файл держится до замены");
            let mut tmp = d.create(".tmp").unwrap();
            assert!(std::fs::write(t.path().join(".tmp"), "чужое").is_err());
            write_all_sync(&mut tmp, b"new").unwrap();
            if keep { d.replace_keep(tmp, ".tmp", "a.txt", old) } else { d.replace(&tmp, "a.txt", old) }.unwrap();
            d.remove_temp(".tmp").unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
        }
        let tmp = d.create(".tmp").unwrap();
        assert!(d.publish(&tmp, "a.txt").is_err(), "существующий файл не заменяется");
        d.publish(&tmp, "b.txt").unwrap();
        drop(tmp);
        assert_eq!(d.names().unwrap().len(), 2);
    }
}
