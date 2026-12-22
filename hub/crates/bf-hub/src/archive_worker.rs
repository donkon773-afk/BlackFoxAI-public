//! Ограниченный процесс разбора архивов (hub_archive_native.py): сам хаб в скрытом режиме
//! `bf-hub --archive-worker <путь> <ext> <MAX_SCAN> <MAX_OUT> <MAX_ENTRIES>`.
//!
//! RAR4/RAR5/7z читает системная libarchive (`archiveint.dll` из System32 через LoadLibraryExW, на других ОС —
//! libarchive через dlopen), остальные форматы — `archives`. Родитель держит не больше 2 таких процессов,
//! запускает их с минимальным окружением, в Job Object с пределом памяти 256 МБ (на Unix — RLIMIT_AS
//! в самом процессе) и снимает через 20 с. Ответ — JSON `[текст, kind, пометка]` на stdout, не больше 8 млн символов.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::archives::{self, Limits};

pub const MEMORY_LIMIT: usize = 256 * 1024 * 1024;
pub const TIME_LIMIT: Duration = Duration::from_secs(20);
const MAX_OUTPUT: usize = 8_000_000;
pub const FLAG: &str = "--archive-worker";

const NOT_AVAILABLE: &str = "архив не читается: отдельный процесс декодера недоступен";

/// `SLOTS = threading.BoundedSemaphore(2)`.
static SLOTS: Mutex<usize> = Mutex::new(2);
static SLOT_FREED: Condvar = Condvar::new();

struct Slot;

impl Slot {
    fn acquire(timeout: Duration) -> Option<Slot> {
        let deadline = Instant::now() + timeout;
        let mut free = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        while *free == 0 {
            let left = deadline.checked_duration_since(Instant::now())?;
            free = SLOT_FREED
                .wait_timeout(free, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        *free -= 1;
        Some(Slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        *SLOTS.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        SLOT_FREED.notify_one();
    }
}

type Preview = (String, &'static str, String);

fn binary(note: &str) -> Preview {
    (String::new(), "binary", note.to_string())
}

/// `preview(path, ext, name)`: разбор архива в отдельном процессе.
pub fn preview(path: &Path, ext: &str, name: &str) -> Preview {
    let Some(_slot) = Slot::acquire(Duration::from_secs(2)) else {
        return binary("распаковщики заняты; повторите чтение позже");
    };
    let Ok(exe) = std::env::current_exe() else {
        return binary(NOT_AVAILABLE);
    };
    let Ok(full) = std::path::absolute(path) else {
        return binary(NOT_AVAILABLE);
    };
    let lim = Limits::default();
    // процессу достаются файл с именем от сервера и самое необходимое из окружения
    let keep = [
        "SYSTEMROOT",
        "WINDIR",
        "SYSTEMDRIVE",
        "TEMP",
        "TMP",
        "TMPDIR",
        "PATH",
        "LANG",
        "LC_ALL",
    ];
    let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
        .filter(|(k, _)| keep.contains(&k.to_string_lossy().to_uppercase().as_str()))
        .collect();
    env.push(("NoDefaultCurrentDirectoryInExePath".into(), "1".into()));
    let label: String = name.chars().take(120).collect();
    if label.contains('\0') {
        return binary(NOT_AVAILABLE);
    }
    env.push(("BF_ARCHIVE_LABEL".into(), label.into()));
    let mut cmd = Command::new(&exe);
    cmd.arg(FLAG)
        .arg(&full)
        .arg(ext)
        .arg(lim.scan.to_string())
        .arg(lim.out.to_string())
        .arg(lim.entries.to_string())
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    match run_bounded(cmd, TIME_LIMIT) {
        Run::Failed => binary(NOT_AVAILABLE),
        Run::TimedOut => binary("разбор архива остановлен по пределу времени"),
        Run::Done { code, output } => {
            let text = String::from_utf8_lossy(&output);
            if code != Some(0) || output.len() > MAX_OUTPUT * 4 || text.chars().count() > MAX_OUTPUT
            {
                return binary(
                    "архив не читается: декодер остановлен или превышен предел ресурсов",
                );
            }
            parse_answer(&text).unwrap_or_else(|| binary(NOT_AVAILABLE))
        }
    }
}

fn parse_answer(text: &str) -> Option<Preview> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let a = v.as_array().filter(|a| a.len() == 3)?;
    let kind = match a[1].as_str()? {
        "text" => "text",
        "binary" => "binary",
        _ => return None,
    };
    Some((a[0].as_str()?.to_string(), kind, a[2].as_str()?.to_string()))
}

enum Run {
    Failed,
    TimedOut,
    Done { code: Option<i32>, output: Vec<u8> },
}

/// Запуск с разрешением на старт: процесс ждёт байт «1» на stdin, пока его не поместят в Job Object.
fn run_bounded(mut cmd: Command, timeout: Duration) -> Run {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let start = Instant::now();
    let Ok(mut child) = cmd.spawn() else {
        return Run::Failed;
    };
    #[cfg(windows)]
    let job = match job::Job::contain(&child, MEMORY_LIMIT) {
        Some(j) => j,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Run::Failed;
        }
    };
    let stop = |child: &mut std::process::Child| {
        #[cfg(unix)]
        crate::toolbox::kill_tree(child.id());
        let _ = child.kill();
    };
    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(b"1").is_err() {
            stop(&mut child);
            let _ = child.wait();
            return Run::Failed;
        }
    }
    let mut out = child.stdout.take().expect("stdout");
    let reader = std::thread::spawn(move || {
        let mut buf = vec![];
        let _ = (&mut out)
            .take((MAX_OUTPUT * 4 + 1) as u64)
            .read_to_end(&mut buf);
        // остаток вывода сверх предела — в никуда, чтобы процесс не встал на записи
        let _ = std::io::copy(&mut out, &mut std::io::sink());
        buf
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if start.elapsed() >= timeout => break None,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    #[cfg(windows)]
    drop(job); // KILL_ON_JOB_CLOSE: снимаются и потомки
    let Some(status) = status else {
        stop(&mut child);
        let _ = child.wait();
        return Run::TimedOut;
    };
    #[cfg(unix)]
    crate::toolbox::kill_tree(child.id());
    let t0 = Instant::now();
    while !reader.is_finished() && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    if !reader.is_finished() {
        return Run::Failed;
    }
    Run::Done {
        code: status.code(),
        output: reader.join().unwrap_or_default(),
    }
}

#[cfg(windows)]
mod job {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    };

    pub struct Job(HANDLE);

    impl Job {
        /// Job Object без выхода из него: предел памяти на процесс и на всё дерево, снятие при закрытии.
        pub fn contain(child: &std::process::Child, memory: usize) -> Option<Job> {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: вызовы WinAPI с проверкой результата; структура инициализирована нулями.
            unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h.is_null() {
                    return None;
                }
                let job = Job(h);
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                    | JOB_OBJECT_LIMIT_JOB_MEMORY
                    | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
                info.JobMemoryLimit = memory;
                info.ProcessMemoryLimit = memory;
                let ok = SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) != 0
                    && AssignProcessToJobObject(h, child.as_raw_handle() as HANDLE) != 0;
                ok.then_some(job)
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: свой дескриптор, закрывается один раз.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

// ---- сам процесс-декодер -----------------------------------------------------------------------------------------------

/// Точка входа скрытого режима: args — то, что после `--archive-worker`. Возвращает код выхода.
pub fn worker_main(args: &[String]) -> i32 {
    let mut permit = [0u8; 1];
    if std::io::stdin().read_exact(&mut permit).is_err() || permit[0] != b'1' {
        return 125;
    }
    #[cfg(unix)]
    {
        let lim = rustix::process::Rlimit {
            current: Some(MEMORY_LIMIT as u64),
            maximum: Some(MEMORY_LIMIT as u64),
        };
        let _ = rustix::process::setrlimit(rustix::process::Resource::As, lim);
    }
    if args.len() < 5 {
        return 2;
    }
    let (path, ext) = (Path::new(&args[0]), args[1].as_str());
    let (Ok(scan), Ok(out), Ok(entries)) = (
        args[2].parse::<i64>(),
        args[3].parse::<usize>(),
        args[4].parse::<usize>(),
    ) else {
        return 1;
    };
    let lim = Limits { scan, out, entries };
    let name = std::env::var("BF_ARCHIVE_LABEL").unwrap_or_default();
    std::env::remove_var("BF_ARCHIVE_LABEL");
    let answer = match worker_answer(path, ext, &name, lim) {
        Ok(a) => a,
        Err(_) => return 1,
    };
    let json = serde_json::json!([answer.0, answer.1, answer.2]).to_string();
    let mut stdout = std::io::stdout().lock();
    if stdout.write_all(json.as_bytes()).is_err() || stdout.flush().is_err() {
        return 1;
    }
    0
}

/// Ответ процесса-декодера; Err — процесс падает (как необработанное исключение в Python).
pub fn worker_answer(path: &Path, ext: &str, name: &str, lim: Limits) -> archives::Answer {
    if ext == ".7z" || ext == ".rar" {
        return Ok(match native::read_archive(path, ext, lim) {
            Ok(a) => a,
            Err(native::Fail::Read(m)) => (String::new(), "binary", m),
            Err(native::Fail::NoLib) => (
                String::new(),
                "binary",
                "системный декодер libarchive для RAR/7z недоступен".into(),
            ),
            Err(native::Fail::Memory) => (
                String::new(),
                "binary",
                "превышен предел памяти при разборе архива".into(),
            ),
        });
    }
    archives::archive_text(path, ext, name, &archives::inner_document, lim)
}

mod native {
    use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
    use std::path::Path;

    use crate::archives::{self, Limits, Reader};

    pub enum Fail {
        Read(String),
        NoLib,
        Memory,
    }

    type PNew = unsafe extern "C" fn() -> *mut c_void;
    type PInt = unsafe extern "C" fn(*mut c_void) -> c_int;
    #[cfg(windows)]
    type POpen = unsafe extern "C" fn(*mut c_void, *const u16, usize) -> c_int;
    #[cfg(not(windows))]
    type POpen = unsafe extern "C" fn(*mut c_void, *const c_char, usize) -> c_int;
    type PNext = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int;
    type PStr = unsafe extern "C" fn(*mut c_void) -> *const c_char;
    type PType = unsafe extern "C" fn(*mut c_void) -> c_uint;
    type PSize = unsafe extern "C" fn(*mut c_void) -> i64;
    type PRead = unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> isize;

    /// Только нужный формат; ни записи на диск, ни внешних фильтров, ни запроса пароля.
    struct Lib {
        new: PNew,
        support: PInt,
        open: POpen,
        next: PNext,
        path_utf8: PStr,
        path: PStr,
        filetype: PType,
        size: PSize,
        size_set: PInt,
        hardlink: PStr,
        encrypted: PInt,
        read: PRead,
        error: PStr,
        free: PInt,
    }

    #[cfg(windows)]
    fn load() -> Option<*mut c_void> {
        use windows_sys::Win32::System::LibraryLoader::{
            LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
        };
        let name: Vec<u16> = "archiveint.dll\0".encode_utf16().collect();
        // SAFETY: строка с нулём в конце; библиотека ищется только в System32.
        let h = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        (!h.is_null()).then_some(h)
    }

    #[cfg(windows)]
    fn sym(lib: *mut c_void, name: &str) -> Option<*const c_void> {
        let c = std::ffi::CString::new(name).ok()?;
        // SAFETY: lib — загруженный модуль, имя с нулём в конце.
        let p = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetProcAddress(lib, c.as_ptr().cast())
        };
        p.map(|f| f as *const c_void)
    }

    #[cfg(unix)]
    fn load() -> Option<*mut c_void> {
        for name in [
            "libarchive.so.13",
            "libarchive.so",
            "libarchive.13.dylib",
            "libarchive.dylib",
        ] {
            let c = std::ffi::CString::new(name).ok()?;
            // SAFETY: dlopen с именем библиотеки ОС.
            let h = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if !h.is_null() {
                return Some(h);
            }
        }
        None
    }

    #[cfg(unix)]
    fn sym(lib: *mut c_void, name: &str) -> Option<*const c_void> {
        let c = std::ffi::CString::new(name).ok()?;
        // SAFETY: lib — дескриптор dlopen.
        let p = unsafe { libc::dlsym(lib, c.as_ptr()) };
        (!p.is_null()).then_some(p as *const c_void)
    }

    #[cfg(not(any(windows, unix)))]
    fn load() -> Option<*mut c_void> {
        None
    }

    #[cfg(not(any(windows, unix)))]
    fn sym(_: *mut c_void, _: &str) -> Option<*const c_void> {
        None
    }

    fn bindings(ext: &str, signature: &[u8]) -> Option<Lib> {
        let lib = load()?;
        let fmt = if ext == ".7z" {
            "7zip"
        } else if signature.starts_with(b"Rar!\x1a\x07\x01\x00") {
            "rar5"
        } else {
            "rar"
        };
        macro_rules! f {
            ($name:expr, $t:ty) => {{
                let p = sym(lib, $name)?;
                // SAFETY: тип совпадает с объявлением функции libarchive.
                unsafe { std::mem::transmute::<*const c_void, $t>(p) }
            }};
        }
        Some(Lib {
            new: f!("archive_read_new", PNew),
            support: f!(&format!("archive_read_support_format_{fmt}"), PInt),
            #[cfg(windows)]
            open: f!("archive_read_open_filename_w", POpen),
            #[cfg(not(windows))]
            open: f!("archive_read_open_filename", POpen),
            next: f!("archive_read_next_header", PNext),
            path_utf8: f!("archive_entry_pathname_utf8", PStr),
            path: f!("archive_entry_pathname", PStr),
            filetype: f!("archive_entry_filetype", PType),
            size: f!("archive_entry_size", PSize),
            size_set: f!("archive_entry_size_is_set", PInt),
            hardlink: f!("archive_entry_hardlink", PStr),
            encrypted: f!("archive_entry_is_encrypted", PInt),
            read: f!("archive_read_data", PRead),
            error: f!("archive_error_string", PStr),
            free: f!("archive_read_free", PInt),
        })
    }

    struct Handle<'a>(&'a Lib, *mut c_void);

    impl Drop for Handle<'_> {
        fn drop(&mut self) {
            // SAFETY: дескриптор archive_read_new, освобождается один раз.
            unsafe {
                (self.0.free)(self.1);
            }
        }
    }

    impl Handle<'_> {
        fn check(&self, code: i64) -> Result<(), String> {
            if code >= 0 {
                return Ok(());
            }
            // SAFETY: строка ошибки libarchive или NULL.
            let detail = unsafe {
                let p = (self.0.error)(self.1);
                if p.is_null() {
                    vec![]
                } else {
                    CStr::from_ptr(p).to_bytes().to_ascii_lowercase()
                }
            };
            let has = |w: &[u8]| detail.windows(w.len()).any(|x| x == w);
            Err(
                if has(b"encryp") || has(b"passphrase") || has(b"password") {
                    "архив зашифрован: для чтения нужна незашифрованная копия".into()
                } else if has(b"volume") || has(b"multi") {
                    "многотомный архив: нужна полная однотомная копия".into()
                } else {
                    "архив не читается: повреждён, метод не поддерживается или превышен предел ресурсов"
                    .into()
                },
            )
        }

        fn read_data(&self, limit: usize) -> Result<Vec<u8>, String> {
            let mut buf = vec![0u8; 64 * 1024];
            let mut raw = vec![];
            while raw.len() <= limit {
                let want = buf.len().min(limit + 1 - raw.len());
                // SAFETY: буфер на want байт.
                let n = unsafe { (self.0.read)(self.1, buf.as_mut_ptr().cast(), want) };
                self.check(n as i64)?;
                if n == 0 {
                    return Ok(raw);
                }
                raw.extend_from_slice(&buf[..n as usize]);
            }
            Err("размер записи превысил предел распаковки".into())
        }
    }

    fn cstr(p: *const c_char) -> Option<Vec<u8>> {
        // SAFETY: строка записи libarchive или NULL.
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_bytes().to_vec())
    }

    /// `read_archive`.
    pub fn read_archive(
        path: &Path,
        ext: &str,
        lim: Limits,
    ) -> Result<(String, &'static str, String), Fail> {
        use std::io::Read;
        let mut signature = vec![];
        std::fs::File::open(path)
            .and_then(|f| f.take(12).read_to_end(&mut signature))
            .map_err(|_| Fail::NoLib)?;
        if archives_signature(&signature) != ext {
            return Err(Fail::Read(
                "архив не читается: сигнатура формата отсутствует".into(),
            ));
        }
        let lib = bindings(ext, &signature).ok_or(Fail::NoLib)?;
        // SAFETY: archive_read_new без аргументов.
        let raw = unsafe { (lib.new)() };
        if raw.is_null() {
            return Err(Fail::Memory);
        }
        let h = Handle(&lib, raw);
        let inner = archives::inner_document;
        let mut reader = Reader::new(&inner, lim);
        let title = if ext == ".7z" {
            "7z-архив"
        } else {
            "RAR-архив"
        };
        let res = walk(&h, path, &mut reader, lim);
        if let Err(e) = res {
            if !reader.has_rows() {
                return Err(Fail::Read(e));
            }
            reader.notes.push(e);
        }
        drop(h);
        let (text, note) = reader.result(title);
        Ok((text, "text", note))
    }

    fn archives_signature(head: &[u8]) -> &'static str {
        crate::files_extract::signature_ext(head)
    }

    fn walk(
        h: &Handle<'_>,
        path: &Path,
        reader: &mut Reader<'_>,
        lim: Limits,
    ) -> Result<(), String> {
        let lib = h.0;
        // SAFETY: дескриптор жив до конца функции; путь — строка с нулём в конце.
        unsafe {
            h.check(i64::from((lib.support)(h.1)))?;
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStrExt;
                let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
                h.check(i64::from((lib.open)(h.1, w.as_ptr(), 64 * 1024)))?;
            }
            #[cfg(not(windows))]
            {
                use std::os::unix::ffi::OsStrExt;
                let c = std::ffi::CString::new(path.as_os_str().as_bytes())
                    .map_err(|_| "архив не читается: повреждён, метод не поддерживается или превышен предел ресурсов".to_string())?;
                h.check(i64::from((lib.open)(h.1, c.as_ptr(), 64 * 1024)))?;
            }
        }
        let mut entry: *mut c_void = std::ptr::null_mut();
        for _ in 0..lim.entries {
            // SAFETY: entry заполняет libarchive; поля читаются до следующего заголовка.
            let code = unsafe { (lib.next)(h.1, &mut entry) };
            if code == 1 {
                return Ok(()); // ARCHIVE_EOF
            }
            h.check(i64::from(code))?;
            let (name, size, mode, encrypted, link, size_set) = unsafe {
                (
                    cstr((lib.path_utf8)(entry))
                        .or_else(|| cstr((lib.path)(entry)))
                        .unwrap_or_else(|| b"?".to_vec()),
                    (lib.size)(entry),
                    (lib.filetype)(entry) & 0xffff,
                    (lib.encrypted)(entry) != 0,
                    !(lib.hardlink)(entry).is_null(),
                    (lib.size_set)(entry) != 0,
                )
            };
            let (is_reg, is_dir) = (mode & 0o170000 == 0o100000, mode & 0o170000 == 0o040000);
            let mut note = "";
            if encrypted {
                note = "зашифрован";
            } else if link || !(is_reg || is_dir) {
                note = "ссылка или особый файл — не читается";
            } else if !size_set || size < 0 {
                note = "размер неизвестен";
            } else if size > lim.scan - reader.total {
                reader
                    .notes
                    .push("достигнут предел суммарного размера архива после распаковки".into());
                return Ok(());
            }
            let name = String::from_utf8_lossy(&name).into_owned();
            let mut failure = None;
            let r = reader.entry(
                &name,
                size.max(0),
                &mut |limit| match h.read_data(limit) {
                    Ok(d) => Ok(Some(d)),
                    Err(e) => {
                        failure = Some(e.clone());
                        Err(archives::ArcErr::Unreadable(e))
                    }
                },
                is_dir,
                note,
            );
            if r.is_err() {
                return Err(failure.unwrap_or_else(|| {
                    "архив не читается: повреждён, метод не поддерживается или превышен предел ресурсов"
                        .into()
                }));
            }
        }
        reader.notes.push("достигнут предел записей архива".into());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    // те же крошечные архивы, что в tests/test_attachment_context.py: RAR4 (UnRAR t), RAR5 WinRAR, 7z bsdtar
    const RAR4: &str = "UmFyIRoHAM+QcwAADQAAAAAAAAD98XQAgCgAHgAAAB4AAAACiQJYdAAAAAAUMAgAIAAAAG5vdGUudHh00J/RgNC40LLQtdGCIFVURi04IExvY2FsIHByb2JlBLB7AAAHAA==";
    const RAR5: &str = "UmFyIRoHAQAzkrXlCgEFBgAFAQGAgABdvbQMJAIDC54ABJ4AIIkCWHSAAAAIbm90ZS50eHQKAwJc8a06633dAdCf0YDQuNCy0LXRgiBVVEYtOCBMb2NhbCBwcm9iZR13VlEDBQQA";
    const SEVEN: &str = "N3q8ryccAAPg9mesKgAAAAAAAABoAAAAAAAAAMsY4P8AaCfWJ8cIE5IVU0idHWSSxTKsg0zZ4bzutcl2SNan7vjCzYac//4ziAABBAYAAQkqAAcLAQABIwMBAQVdAACAAAweAAgKAYkCWHQAAAUBERMAbgBvAHQAZQAuAHQAeAB0AAAAFAoBAFzxrTrrfd0BEgoBAFzxrTrrfd0BEwoBALmkyDrrfd0BFQYBACCAtoEAAA==";
    const LOCKED: &str = concat!(
        "UmFyIRoHAQCmGcP1IQQAAAEPhDLz6yhwhtzTAw6BRR9479+Iu9xgH6aCKnxJ/e3fcYTb3Uz2KrqtyNUPRR5zUwKw//7gbYckFM9Tf3FQ03X9p5cUzD/7QEBdz4BJkDL7NlGRvEt",
        "G0OS3aaL+TVH50MKVZmrN+j1yLTQ2v7Kde1/AfOn6lruK0kqvi0AtsFvunPbuJk437P4OnF56JyXWT1dYAK+GZOff8wnsHyva0P5qCzWmQ+qPLxysSU88XOCziKukGQoKg85Fu0BpJV",
        "WWwjj2o2Cs4n8rQ36O1Ojf97kThwgpYUbU7Nxu0XqseAmHdnORokSu0Q34aobXuOuX3gGkKTopCcLCsb24/yml"
    );
    const TEXT: &str = "Привет UTF-8 Local probe";
    const NO_LIB: &str = "системный декодер libarchive для RAR/7z недоступен";

    fn answer(dir: &tempfile::TempDir, name: &str, b64: &str, ext: &str) -> (String, &'static str, String) {
        let path = dir.path().join(name);
        let raw = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        std::fs::write(&path, raw).unwrap();
        worker_answer(&path, ext, name, Limits::default()).unwrap()
    }

    /// test_native_archive_by_signature / test_encrypted_archive_explains_why: системная libarchive в процессе.
    #[test]
    fn native_rar_and_7z() {
        let dir = tempfile::tempdir().unwrap();
        let probe = answer(&dir, "probe.rar", RAR5, ".rar");
        if probe.2 == NO_LIB && !cfg!(windows) {
            eprintln!("libarchive нет в системе — проверка пропущена");
            return;
        }
        for (name, b64, ext, title) in [
            ("legacy.rar", RAR4, ".rar", "RAR-архив"),
            ("winrar.payload", RAR5, ".rar", "RAR-архив"),
            ("custom.txt", SEVEN, ".7z", "7z-архив"),
        ] {
            let (text, kind, note) = answer(&dir, name, b64, ext);
            assert_eq!(kind, "text", "{name}: {note}");
            assert!(text.contains(title) && text.contains("note.txt") && text.contains(TEXT), "{name}: {text}");
        }
        assert!(!dir.path().join("note.txt").exists(), "запись не распаковывается на диск");
        let (text, kind, note) = answer(&dir, "locked.rar", LOCKED, ".rar");
        assert!(kind == "binary" && note.contains("зашифрован") && !text.contains(TEXT), "{note}");
        let (_, kind, note) = answer(&dir, "fake.rar", SEVEN, ".rar");
        assert_eq!((kind, note.as_str()), ("binary", "архив не читается: сигнатура формата отсутствует"));
        let (_, kind, note) = answer(&dir, "cut.7z", &SEVEN[..60], ".7z");
        assert!(kind == "binary" && note.starts_with("архив не читается"), "{note}");
    }
}
