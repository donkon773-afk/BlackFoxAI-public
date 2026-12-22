//! Закреплённые папки управляемого доступа (node_agent.managed_directory и файловые помощники).
//! Каждый предок пути открывается по очереди без перехода по ссылкам и остаётся открытым, пока идёт действие:
//! на Unix — openat(O_NOFOLLOW) от дескриптора предыдущего уровня, на Windows — дескрипторы без FILE_SHARE_DELETE
//! с OPEN_REPARSE_POINT (папку нельзя подменить или переименовать). Файлы — обычные, без жёстких ссылок и точек соединения.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Ошибка действия: Value — отказ по правилам (denied=true), Unknown — исход неизвестен, Io — сбой файловой системы.
#[derive(Debug)]
pub enum MErr {
    Value(String),
    Unknown(String),
    Io(std::io::Error),
}

impl From<std::io::Error> for MErr {
    fn from(e: std::io::Error) -> MErr {
        MErr::Io(e)
    }
}

pub fn verr<T>(msg: &str) -> Result<T, MErr> {
    Err(MErr::Value(msg.into()))
}

pub type R<T> = Result<T, MErr>;

pub fn not_found(e: &MErr) -> bool {
    matches!(e, MErr::Io(io) if io.kind() == std::io::ErrorKind::NotFound)
}

/// Сведения о файле (os.fstat).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meta {
    pub dev: u64,
    pub ino: u64,
    pub nlink: u64,
    pub size: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
    pub is_dir: bool,
    pub is_reg: bool,
    pub reparse: bool,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

impl Meta {
    pub fn key(&self) -> (u64, u64, u64, i128, i128) {
        (self.dev, self.ino, self.size, self.mtime_ns, self.ctime_ns)
    }
}

// ---- Unix -------------------------------------------------------------------------------------------------------

#[cfg(unix)]
mod os {
    use super::*;
    use rustix::fs::{AtFlags, FileType, Mode, OFlags, CWD};
    use std::os::fd::OwnedFd;

    pub fn meta(st: &rustix::fs::Stat) -> Meta {
        let ft = FileType::from_raw_mode(st.st_mode as _);
        #[allow(clippy::unnecessary_cast)]
        Meta {
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
            nlink: st.st_nlink as u64,
            size: st.st_size as u64,
            mtime_ns: st.st_mtime as i128 * 1_000_000_000 + st.st_mtime_nsec as i128,
            ctime_ns: st.st_ctime as i128 * 1_000_000_000 + st.st_ctime_nsec as i128,
            is_dir: ft == FileType::Directory,
            is_reg: ft == FileType::RegularFile,
            reparse: false,
            uid: st.st_uid as u32,
            gid: st.st_gid as u32,
            mode: st.st_mode as u32,
        }
    }

    pub struct Dir {
        pub path: PathBuf,
        fd: OwnedFd,
        _held: Vec<OwnedFd>,
    }

    fn io(e: rustix::io::Errno) -> MErr {
        MErr::Io(e.into())
    }

    /// `managed_directory`: закрепить каждого предка. grant — (корень разрешения, его [dev, ino] при выдаче).
    pub fn pin(path: &Path, grant: Option<(&Path, &[u64])>) -> R<Dir> {
        let mut comps: Vec<PathBuf> = path.ancestors().map(Path::to_path_buf).collect();
        comps.reverse();
        let mut held: Vec<OwnedFd> = vec![];
        for comp in &comps {
            let flags = OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let fd = match held.last() {
                None => rustix::fs::openat(CWD, comp.as_path(), flags, Mode::empty()),
                Some(parent) => {
                    let name = comp
                        .file_name()
                        .ok_or_else(|| MErr::Value("Некорректный путь".into()))?;
                    rustix::fs::openat(parent, name, flags, Mode::empty())
                }
            }
            .map_err(io)?;
            let m = meta(&rustix::fs::fstat(&fd).map_err(io)?);
            if let Some((root, ident)) = grant {
                if comp.as_path() == root && ident != [m.dev, m.ino] {
                    return verr("Рабочая область была заменена. Требуется новая выдача.");
                }
            }
            held.push(fd);
        }
        let fd = held
            .pop()
            .ok_or_else(|| MErr::Value("Некорректный путь".into()))?;
        Ok(Dir {
            path: path.to_path_buf(),
            fd,
            _held: held,
        })
    }

    impl Dir {
        pub fn meta(&self) -> R<Meta> {
            Ok(meta(&rustix::fs::fstat(&self.fd).map_err(io)?))
        }

        /// Открыть обычный файл для чтения без перехода по ссылке. -> (файл, сведения).
        pub fn open_read(&self, name: &str, _delete: bool) -> R<(File, Meta)> {
            let fd = rustix::fs::openat(
                &self.fd,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(io)?;
            let m = meta(&rustix::fs::fstat(&fd).map_err(io)?);
            if !m.is_reg || m.nlink != 1 {
                return verr("Доступен только обычный файл без ссылок");
            }
            Ok((File::from(fd), m))
        }

        pub fn create_excl(&self, name: &str) -> R<File> {
            let fd = rustix::fs::openat(
                &self.fd,
                name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            )
            .map_err(io)?;
            Ok(File::from(fd))
        }

        /// Новый файл под именем name, не заменяя существующий (os.link).
        pub fn publish_new(&self, tmp: &str, name: &str) -> R<()> {
            rustix::fs::linkat(&self.fd, tmp, &self.fd, name, AtFlags::empty()).map_err(io)
        }

        /// Заменить name готовым tmp (os.replace).
        pub fn replace(&self, tmp: &str, name: &str) -> R<()> {
            rustix::fs::renameat(&self.fd, tmp, &self.fd, name).map_err(io)
        }

        /// Замена с сохранением атрибутов исходника (на Unix — тот же rename: права и xattr уже перенесены).
        pub fn replace_keep(&self, tmp: &str, name: &str) -> R<()> {
            self.replace(tmp, name)
        }

        pub fn unlink(&self, name: &str) -> R<()> {
            rustix::fs::unlinkat(&self.fd, name, AtFlags::empty()).map_err(io)
        }

        pub fn stat_nofollow(&self, name: &str) -> R<Meta> {
            Ok(meta(
                &rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io)?,
            ))
        }

        /// Удалить проверенный открытый файл: имя должно указывать на тот же файл.
        pub fn delete_open(&self, name: &str, _file: &File, before: &Meta) -> R<()> {
            let cur = self.stat_nofollow(name)?;
            if (cur.dev, cur.ino) != (before.dev, before.ino) {
                return verr("Файл был заменён");
            }
            self.unlink(name)
        }

        /// Имена в папке (scandir), без . и ..
        pub fn names(&self) -> R<Vec<String>> {
            let dir = rustix::fs::Dir::read_from(&self.fd).map_err(io)?;
            let mut out = vec![];
            for entry in dir {
                let entry = entry.map_err(io)?;
                let name = entry.file_name().to_string_lossy().to_string();
                if name != "." && name != ".." {
                    out.push(name);
                }
            }
            Ok(out)
        }
    }

    /// Владелец, права и расширенные атрибуты исходника — на подготовленную замену (только Linux, как в агенте).
    pub fn copy_owner(target: &File, src: &File, before: &Meta) -> R<()> {
        let tm = meta(&rustix::fs::fstat(target).map_err(io)?);
        if (tm.uid, tm.gid) != (before.uid, before.gid) {
            rustix::fs::fchown(
                target,
                Some(rustix::fs::Uid::from_raw(before.uid)),
                Some(rustix::fs::Gid::from_raw(before.gid)),
            )
            .map_err(io)?;
        }
        rustix::fs::fchmod(target, Mode::from_raw_mode((before.mode & 0o7777) as _)).map_err(io)?;
        #[cfg(target_os = "linux")]
        {
            let mut names = vec![0u8; 65536];
            let n = rustix::fs::flistxattr(src, &mut names[..]).map_err(io)?;
            for key in names[..n].split(|b| *b == 0).filter(|k| !k.is_empty()) {
                let key = std::ffi::CString::new(key.to_vec())
                    .map_err(|_| MErr::Value("Некорректный атрибут".into()))?;
                let mut value = vec![0u8; 65536];
                let size =
                    rustix::fs::fgetxattr(src, key.as_c_str(), &mut value[..]).map_err(io)?;
                rustix::fs::fsetxattr(
                    target,
                    key.as_c_str(),
                    &value[..size],
                    rustix::fs::XattrFlags::empty(),
                )
                .map_err(io)?;
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = src;
        Ok(())
    }

    pub fn fmeta(f: &File) -> R<Meta> {
        Ok(meta(&rustix::fs::fstat(f).map_err(io)?))
    }

    pub fn path_meta(p: &Path) -> R<Meta> {
        Ok(meta(
            &rustix::fs::statat(CWD, p, AtFlags::SYMLINK_NOFOLLOW).map_err(io)?,
        ))
    }

    pub fn disk(p: &Path) -> R<(u64, u64)> {
        let s = rustix::fs::statvfs(p).map_err(io)?;
        #[allow(clippy::unnecessary_cast)]
        Ok((
            s.f_blocks as u64 * s.f_frsize as u64,
            s.f_bavail as u64 * s.f_frsize as u64,
        ))
    }

    pub fn volumes() -> Vec<String> {
        vec!["/".into()]
    }

    pub fn elevated() -> bool {
        rustix::process::geteuid().is_root()
    }

    pub fn local_volume(_anchor: &str) -> bool {
        true
    }
}

// ---- Windows ----------------------------------------------------------------------------------------------------

#[cfg(windows)]
mod os {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem as fs;

    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const REPARSE_ATTR: u32 = 0x400;
    const DIR_ATTR: u32 = 0x10;

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn fmeta(f: &File) -> R<Meta> {
        let mut info: fs::BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: дескриптор открыт, структура — выходной буфер нужного размера.
        let ok = unsafe { fs::GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let ft = |t: windows_sys::Win32::Foundation::FILETIME| -> i128 {
            let v = ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
            (v as i128 - 116_444_736_000_000_000) * 100
        };
        let attrs = info.dwFileAttributes;
        Ok(Meta {
            dev: info.dwVolumeSerialNumber as u64,
            ino: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
            nlink: info.nNumberOfLinks as u64,
            size: ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64,
            mtime_ns: ft(info.ftLastWriteTime),
            ctime_ns: ft(info.ftCreationTime),
            is_dir: attrs & DIR_ATTR != 0,
            is_reg: attrs & DIR_ATTR == 0 && attrs & REPARSE_ATTR == 0,
            reparse: attrs & REPARSE_ATTR != 0,
            uid: 0,
            gid: 0,
            mode: 0,
        })
    }

    pub struct Dir {
        pub path: PathBuf,
        _held: Vec<File>,
    }

    fn open_dir(p: &Path) -> R<File> {
        Ok(std::fs::OpenOptions::new()
            .access_mode(0x80) // FILE_READ_ATTRIBUTES
            .share_mode(3) // чтение и запись, без удаления и переименования
            .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
            .open(p)?)
    }

    pub fn pin(path: &Path, grant: Option<(&Path, &[u64])>) -> R<Dir> {
        let mut comps: Vec<PathBuf> = path.ancestors().map(Path::to_path_buf).collect();
        comps.reverse();
        let mut held = vec![];
        for comp in &comps {
            let h = open_dir(comp)?;
            let m = fmeta(&h)?;
            if !m.is_dir || m.reparse {
                return verr("Ссылки и точки соединения недоступны");
            }
            if let Some((root, ident)) = grant {
                if super::same_path(comp, root) && ident != [m.dev, m.ino] {
                    return verr("Рабочая область была заменена. Требуется новая выдача.");
                }
            }
            held.push(h);
        }
        Ok(Dir {
            path: path.to_path_buf(),
            _held: held,
        })
    }

    impl Dir {
        pub fn meta(&self) -> R<Meta> {
            fmeta(
                self._held
                    .last()
                    .ok_or_else(|| MErr::Value("Некорректный путь".into()))?,
            )
        }

        pub fn open_read(&self, name: &str, delete: bool) -> R<(File, Meta)> {
            let f = std::fs::OpenOptions::new()
                .access_mode(0x8000_0000 | if delete { 0x0001_0000 } else { 0 })
                .share_mode(1)
                .custom_flags(OPEN_REPARSE_POINT)
                .open(self.path.join(name))?;
            let m = fmeta(&f)?;
            if !m.is_reg || m.nlink != 1 || m.reparse {
                return verr("Доступен только обычный файл без ссылок");
            }
            Ok((f, m))
        }

        pub fn create_excl(&self, name: &str) -> R<File> {
            Ok(std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.path.join(name))?)
        }

        /// Новый файл без замены существующего: жёсткая ссылка не создаётся поверх имени.
        pub fn publish_new(&self, tmp: &str, name: &str) -> R<()> {
            std::fs::hard_link(self.path.join(tmp), self.path.join(name))?;
            Ok(())
        }

        pub fn replace(&self, tmp: &str, name: &str) -> R<()> {
            std::fs::rename(self.path.join(tmp), self.path.join(name))?;
            Ok(())
        }

        /// ReplaceFileW: замена с сохранением атрибутов и прав исходника.
        pub fn replace_keep(&self, tmp: &str, name: &str) -> R<()> {
            let (a, b) = (wide(&self.path.join(name)), wide(&self.path.join(tmp)));
            // SAFETY: строки завершены нулём и живут до конца вызова.
            let ok = unsafe {
                fs::ReplaceFileW(
                    a.as_ptr(),
                    b.as_ptr(),
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(())
        }

        pub fn unlink(&self, name: &str) -> R<()> {
            std::fs::remove_file(self.path.join(name))?;
            Ok(())
        }

        pub fn stat_nofollow(&self, name: &str) -> R<Meta> {
            let f = std::fs::OpenOptions::new()
                .access_mode(0x80)
                .share_mode(7)
                .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                .open(self.path.join(name))?;
            fmeta(&f)
        }

        /// SetFileInformationByHandle(FileDispositionInfo) на уже открытом и проверенном файле.
        pub fn delete_open(&self, _name: &str, file: &File, _before: &Meta) -> R<()> {
            let info = fs::FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: дескриптор открыт с правом DELETE, структура нужного размера.
            let ok = unsafe {
                fs::SetFileInformationByHandle(
                    file.as_raw_handle() as _,
                    fs::FileDispositionInfo,
                    &info as *const _ as *const _,
                    std::mem::size_of::<fs::FILE_DISPOSITION_INFO>() as u32,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(())
        }

        pub fn names(&self) -> R<Vec<String>> {
            let mut out = vec![];
            for e in std::fs::read_dir(&self.path)? {
                out.push(e?.file_name().to_string_lossy().to_string());
            }
            Ok(out)
        }
    }

    pub fn copy_owner(_target: &File, _src: &File, _before: &Meta) -> R<()> {
        Ok(())
    }

    pub fn path_meta(p: &Path) -> R<Meta> {
        let f = std::fs::OpenOptions::new()
            .access_mode(0x80)
            .share_mode(7)
            .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
            .open(p)?;
        fmeta(&f)
    }

    pub fn disk(p: &Path) -> R<(u64, u64)> {
        let (mut free, mut total, mut all_free) = (0u64, 0u64, 0u64);
        let w = wide(p);
        // SAFETY: строка завершена нулём, выходные значения — локальные переменные.
        let ok =
            unsafe { fs::GetDiskFreeSpaceExW(w.as_ptr(), &mut free, &mut total, &mut all_free) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok((total, all_free))
    }

    fn drive_type(anchor: &str) -> u32 {
        let w: Vec<u16> = anchor.encode_utf16().chain(Some(0)).collect();
        // SAFETY: строка завершена нулём.
        unsafe { fs::GetDriveTypeW(w.as_ptr()) }
    }

    pub fn local_volume(anchor: &str) -> bool {
        matches!(drive_type(anchor), 2 | 3 | 6)
    }

    pub fn volumes() -> Vec<String> {
        // SAFETY: без аргументов.
        let drives = unsafe { fs::GetLogicalDrives() };
        (0..26u32)
            .filter(|i| drives & (1 << i) != 0)
            .map(|i| char::from(b'A' + i as u8))
            .filter(|c| local_volume(&format!("{c}:\\")))
            .map(|c| format!("{c}:/"))
            .collect()
    }

    pub fn elevated() -> bool {
        // SAFETY: без аргументов.
        unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
    }
}

pub use os::{copy_owner, disk, elevated, fmeta, local_volume, path_meta, pin, volumes, Dir};

// ---- сравнение путей (pathlib: на Windows без учёта регистра) ---------------------------------------------------

fn comp_eq(a: &std::path::Component, b: &std::path::Component) -> bool {
    if cfg!(windows) {
        a.as_os_str().to_string_lossy().to_lowercase()
            == b.as_os_str().to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    let (x, y): (Vec<_>, Vec<_>) = (a.components().collect(), b.components().collect());
    x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| comp_eq(p, q))
}

/// `a.is_relative_to(b)` (лексически, как pathlib).
pub fn under(a: &Path, b: &Path) -> bool {
    let (x, y): (Vec<_>, Vec<_>) = (a.components().collect(), b.components().collect());
    x.len() >= y.len() && x.iter().zip(&y).all(|(p, q)| comp_eq(p, q))
}

// ---- блоки и хэши -----------------------------------------------------------------------------------------------

/// SHA-256 всего файла с начала.
pub fn hash_file(f: &mut File) -> R<String> {
    use sha2::Digest;
    f.seek(SeekFrom::Start(0))?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(hex::encode(h.finalize()));
        }
        h.update(&buf[..n]);
    }
}

pub fn read_up_to(f: &mut File, limit: usize) -> R<Vec<u8>> {
    let mut out = vec![];
    f.take(limit as u64).read_to_end(&mut out)?;
    Ok(out)
}

pub fn write_all_sync(f: &mut File, data: &[u8]) -> R<()> {
    f.write_all(data)?;
    f.flush()?;
    f.sync_all()?;
    Ok(())
}
