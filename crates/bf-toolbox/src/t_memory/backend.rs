//! Чем меряется и освобождается память: Windows, Linux и macOS (hub_toolbox/ramfree.py).
//!
//! Linux и macOS обходятся файлами `/proc` и системными командами, поэтому собираются везде.

use std::time::Duration;

use super::ramfree::{Backend, Memory, Process, Stage};
use crate::proc;

pub fn system() -> Result<Box<dyn Backend>, String> {
    #[cfg(windows)]
    return Ok(Box::new(windows::Windows::new()));
    #[allow(unreachable_code)]
    match std::env::consts::OS {
        "linux" => Ok(Box::new(Linux)),
        "macos" => Ok(Box::new(Mac)),
        _ => Err("Освобождение памяти на этой системе не поддерживается".into()),
    }
}

/// Память системы без прав и привилегий (обзор компьютера, бюджет внешних программ).
pub(crate) fn system_memory() -> Option<Memory> {
    #[cfg(windows)]
    return windows::global_memory();
    #[allow(unreachable_code)]
    system().ok()?.memory().ok()
}

fn os_error(text: &str) -> String {
    format!("Система не дала выполнить действие: {}", crate::py::clip(text, 200))
}

/// Системная команда: вывод при успехе, иначе короткий текст ошибки.
fn command(argv: &[&str], seconds: u64) -> Result<String, String> {
    let argv: Vec<String> = argv.iter().map(ToString::to_string).collect();
    match proc::run_tree(&argv, Duration::from_secs(seconds), None, None) {
        Ok(d) if d.code == Some(0) => Ok(String::from_utf8_lossy(&d.stdout).into_owned()),
        Ok(_) => Err(format!("{} завершилась с ошибкой", argv[0])),
        Err(proc::RunErr::Timeout) => Err(format!("{} не ответила за {seconds} с", argv[0])),
        Err(proc::RunErr::Spawn(e)) => Err(crate::py::clip(&e.to_string(), 120)),
    }
}

fn is_root() -> bool {
    command(&["id", "-u"], 5).is_ok_and(|x| x.trim() == "0")
}

/// Обычная просьба завершиться (SIGTERM); SIGKILL не посылается.
fn ask_to_exit(processes: &[Process]) {
    for p in processes {
        let _ = command(&["kill", "-TERM", &p.pid.to_string()], 5);
    }
}

// ---- Linux ---------------------------------------------------------------------------------------------------

pub fn parse_meminfo(text: &str) -> Memory {
    let get = |key: &str| -> Option<u64> {
        let rest = text.lines().filter_map(|l| l.split_once(':')).rfind(|(k, _)| k.trim() == key)?.1;
        rest.split_whitespace().next()?.parse::<u64>().ok().map(|kb| kb * 1024)
    };
    let or0 = |key: &str| get(key).unwrap_or(0);
    let total = or0("MemTotal");
    let available = get("MemAvailable").unwrap_or(or0("MemFree"));
    Memory {
        total,
        available,
        commit_limit: Some(total + or0("SwapTotal")),
        commit_free: Some(available + or0("SwapFree")),
        standby: Some(or0("Cached") + or0("Buffers") + or0("SReclaimable")),
        modified: Some(or0("Dirty")),
        free: Some(or0("MemFree")),
    }
}

/// Поля `/proc/<pid>/status`: имя, родитель, память.
pub fn parse_proc_status(pid: u32, text: &str) -> Process {
    let get = |key: &str| text.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| *k == key).map(|x| x.1.trim());
    let rss = get("VmRSS").and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok());
    Process {
        pid,
        ppid: get("PPid").and_then(|v| v.parse().ok()).unwrap_or(0),
        name: get("Name").unwrap_or("").into(),
        rss: rss.map(|kb| kb * 1024),
    }
}

struct Linux;

impl Backend for Linux {
    fn name(&self) -> &'static str {
        "Linux"
    }
    fn can_trim(&self) -> bool {
        false
    }
    fn is_admin(&self) -> bool {
        is_root()
    }
    fn memory(&mut self) -> Result<Memory, String> {
        let text = std::fs::read("/proc/meminfo").map_err(|e| os_error(&e.to_string()))?;
        Ok(parse_meminfo(&String::from_utf8_lossy(&text)))
    }
    fn processes(&mut self) -> Result<Vec<Process>, String> {
        let dir = std::fs::read_dir("/proc").map_err(|e| os_error(&e.to_string()))?;
        let pids = dir.flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
        let read = |pid| Some((pid, std::fs::read(format!("/proc/{pid}/status")).ok()?));
        Ok(pids.filter_map(read).map(|(pid, b)| parse_proc_status(pid, &String::from_utf8_lossy(&b))).collect())
    }
    fn trim(&mut self, _pid: u32) -> bool {
        false
    }
    fn request_close(&mut self, processes: &[Process]) {
        ask_to_exit(processes);
    }
    fn stages(&self) -> &'static [Stage] {
        &[
            Stage { key: "sync", title: "Запись несохранённых данных на диск", level: "normal" },
            Stage { key: "drop_caches", title: "Сброс дискового кэша", level: "max" },
            Stage { key: "compact", title: "Уплотнение памяти", level: "max" },
        ]
    }
    fn run_stage(&mut self, key: &str) -> (bool, String) {
        let (path, value) = match key {
            "sync" => {
                let done = command(&["sync"], 120);
                return (done.is_ok(), done.err().unwrap_or_default());
            }
            "drop_caches" => ("/proc/sys/vm/drop_caches", "3"),
            _ => ("/proc/sys/vm/compact_memory", "1"),
        };
        match std::fs::OpenOptions::new().write(true).open(path).and_then(|mut f| {
            use std::io::Write;
            f.write_all(value.as_bytes())
        }) {
            Ok(()) => (true, String::new()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => (false, "нужны права root".into()),
            Err(e) => (false, crate::py::clip(&e.to_string(), 120)),
        }
    }
}

// ---- macOS ---------------------------------------------------------------------------------------------------

pub fn parse_vm_stat(text: &str, total: u64) -> Memory {
    let number = |s: &str| s.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<u64>().ok();
    let page = text.split_once("page size of ").and_then(|x| number(x.1)).unwrap_or(4096);
    let pages = |key: &str| -> u64 {
        let row = text.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(key));
        row.and_then(|(_, v)| number(v.trim_start())).unwrap_or(0) * page
    };
    let free = pages("pages free");
    let cache = pages("pages inactive") + pages("pages speculative") + pages("pages purgeable");
    Memory {
        total,
        available: free + cache,
        commit_limit: None,
        commit_free: None,
        standby: Some(cache),
        modified: None,
        free: Some(free),
    }
}

/// Строки `ps -axo pid=,ppid=,rss=,comm=`.
pub fn parse_ps(text: &str) -> Vec<Process> {
    let row = |line: &str| -> Option<Process> {
        let mut rest = line.trim();
        let mut number = || -> Option<u64> {
            let (head, tail) = rest.split_once(char::is_whitespace)?;
            rest = tail.trim_start();
            head.parse().ok()
        };
        let (pid, ppid, kb) = (number()?, number()?, number()?);
        let name = (!rest.is_empty()).then(|| rest.to_string())?;
        Some(Process { pid: pid as u32, ppid: ppid as u32, name, rss: Some(kb * 1024) })
    };
    text.lines().filter_map(row).collect()
}

struct Mac;

impl Backend for Mac {
    fn name(&self) -> &'static str {
        "macOS"
    }
    fn can_trim(&self) -> bool {
        false
    }
    fn is_admin(&self) -> bool {
        is_root()
    }
    fn memory(&mut self) -> Result<Memory, String> {
        let total = command(&["sysctl", "-n", "hw.memsize"], 5).map_err(|e| os_error(&e))?;
        let total = total.trim().parse().map_err(|_| os_error("sysctl не сообщила объём памяти"))?;
        Ok(parse_vm_stat(&command(&["vm_stat"], 5).map_err(|e| os_error(&e))?, total))
    }
    fn processes(&mut self) -> Result<Vec<Process>, String> {
        Ok(parse_ps(&command(&["ps", "-axo", "pid=,ppid=,rss=,comm="], 15).map_err(|e| os_error(&e))?))
    }
    fn trim(&mut self, _pid: u32) -> bool {
        false
    }
    fn request_close(&mut self, processes: &[Process]) {
        ask_to_exit(processes);
    }
    fn stages(&self) -> &'static [Stage] {
        &[Stage { key: "purge", title: "Сброс дискового кэша (purge)", level: "max" }]
    }
    fn run_stage(&mut self, _key: &str) -> (bool, String) {
        if !self.is_admin() {
            return (false, "нужны права root".into());
        }
        let done = command(&["purge"], 120);
        (done.is_ok(), done.err().unwrap_or_default())
    }
}

// ---- Windows -------------------------------------------------------------------------------------------------

#[cfg(windows)]
pub mod windows {
    use std::collections::BTreeSet;
    use std::ffi::c_void;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::*;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    use windows_sys::Win32::System::Memory::SetSystemFileCacheSize;
    use windows_sys::Win32::System::ProcessStatus::*;
    use windows_sys::Win32::System::SystemInformation::{
        GetNativeSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
    };
    use windows_sys::Win32::System::Threading::*;
    use windows_sys::Win32::UI::Shell::IsUserAnAdmin;

    use super::super::ramfree::{Backend, Memory, Process, Stage, NEED_ADMIN};
    use super::os_error;

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQuerySystemInformation(class: i32, info: *mut c_void, len: u32, got: *mut u32) -> i32;
        fn NtSetSystemInformation(class: i32, info: *mut c_void, len: u32) -> i32;
    }

    const MEMORY_LIST: i32 = 80; // SystemMemoryListInformation
    const COMBINE: i32 = 130; // SystemCombinePhysicalMemoryInformation
    const FLUSH_MODIFIED: u32 = 3;
    const PURGE_STANDBY: u32 = 4;
    const PURGE_LOW_STANDBY: u32 = 5;

    /// SYSTEM_MEMORY_LIST_INFORMATION.
    #[repr(C)]
    #[derive(Default)]
    struct MemoryList {
        zero: usize,
        free: usize,
        modified: usize,
        modified_no_write: usize,
        bad: usize,
        by_priority: [usize; 8],
        repurposed: [usize; 8],
        modified_page_file: usize,
    }

    /// MEMORY_COMBINE_INFORMATION_EX.
    #[repr(C)]
    struct Combine {
        handle: HANDLE,
        pages: usize,
        flags: u32,
    }

    /// Дескриптор закрывается сам.
    struct Handle(HANDLE);

    impl Handle {
        fn process(access: u32, pid: u32) -> Option<Self> {
            // SAFETY: обычный вызов без указателей
            let h = unsafe { OpenProcess(access, 0, pid) };
            (!h.is_null()).then_some(Handle(h))
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: дескриптор получен при создании и закрывается один раз
            unsafe { CloseHandle(self.0) };
        }
    }

    pub fn global_memory() -> Option<Memory> {
        // SAFETY: структура из нулей допустима, её размер передан
        let state = unsafe {
            let mut state: MEMORYSTATUSEX = std::mem::zeroed();
            state.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
            (GlobalMemoryStatusEx(&mut state) != 0).then_some(state)
        }?;
        Some(Memory {
            total: state.ullTotalPhys,
            available: state.ullAvailPhys,
            commit_limit: Some(state.ullTotalPageFile),
            commit_free: Some(state.ullAvailPageFile),
            ..Default::default()
        })
    }

    /// Рабочий набор процесса; None — процесс не открылся.
    pub fn rss(pid: u32) -> Option<u64> {
        let process = Handle::process(PROCESS_QUERY_LIMITED_INFORMATION, pid)?;
        // SAFETY: размер структуры передан; EX начинается с полей обычной структуры
        unsafe {
            let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
            c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            (K32GetProcessMemoryInfo(process.0, (&raw mut c).cast(), c.cb) != 0).then_some(c.WorkingSetSize as u64)
        }
    }

    /// Привилегии есть в токене администратора, но выключены: включаются на время работы этого процесса.
    fn enable_privilege(name: &str) {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: токен свой, структуры живут до конца вызовов; отказ не мешает: шаг сам сообщит о правах
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
                return;
            }
            let token = Handle(token);
            let mut state: TOKEN_PRIVILEGES = std::mem::zeroed();
            state.PrivilegeCount = 1;
            state.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
            if LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut state.Privileges[0].Luid) != 0 {
                AdjustTokenPrivileges(token.0, 0, &state, 0, std::ptr::null_mut(), std::ptr::null_mut());
            }
        }
    }

    pub struct Windows;

    impl Windows {
        pub fn new() -> Self {
            for name in ["SeDebugPrivilege", "SeProfileSingleProcessPrivilege", "SeIncreaseQuotaPrivilege"] {
                enable_privilege(name);
            }
            Windows
        }
    }

    /// Ответ `NtSetSystemInformation` словами; отказ по правам — отдельным текстом.
    fn answer(status: i32, done: String) -> (bool, String) {
        match status as u32 {
            0 => (true, done),
            // STATUS_PRIVILEGE_NOT_HELD, STATUS_ACCESS_DENIED
            0xC000_0061 | 0xC000_0022 => (false, NEED_ADMIN.into()),
            code => (false, format!("система ответила кодом 0x{code:08X}")),
        }
    }

    fn memory_list(mut command: u32) -> (bool, String) {
        // SAFETY: команда — одно число, размер передан точно
        let status = unsafe { NtSetSystemInformation(MEMORY_LIST, (&raw mut command).cast(), 4) };
        answer(status, String::new())
    }

    fn file_cache() -> (bool, String) {
        // SAFETY: предельные значения означают «сбросить кэш», указателей нет
        let (ok, error) = unsafe {
            let ok = SetSystemFileCacheSize(usize::MAX, usize::MAX, 0) != 0;
            (ok, GetLastError())
        };
        match (ok, error) {
            (true, _) => (true, String::new()),
            (_, 5 | 1314) => (false, NEED_ADMIN.into()),
            _ => (false, format!("система ответила кодом {error}")),
        }
    }

    fn combine() -> (bool, String) {
        let mut info = Combine { handle: std::ptr::null_mut(), pages: 0, flags: 0 };
        // SAFETY: структура нужного вида, размер передан точно
        let status = unsafe { NtSetSystemInformation(COMBINE, (&raw mut info).cast(), size_of::<Combine>() as u32) };
        answer(status, format!("объединено страниц: {}", info.pages))
    }

    impl Backend for Windows {
        fn name(&self) -> &'static str {
            "Windows"
        }
        fn can_trim(&self) -> bool {
            true
        }
        fn is_admin(&self) -> bool {
            // SAFETY: вызов без параметров
            unsafe { IsUserAnAdmin() != 0 }
        }

        fn memory(&mut self) -> Result<Memory, String> {
            let mut out = global_memory().ok_or_else(|| os_error("Windows не сообщила состояние памяти"))?;
            let mut lists = MemoryList::default();
            // SAFETY: структура нужного размера; без прав администратора вызов отказывает, и поля остаются пустыми
            let page = unsafe {
                let len = size_of::<MemoryList>() as u32;
                if NtQuerySystemInformation(MEMORY_LIST, (&raw mut lists).cast(), len, std::ptr::null_mut()) != 0 {
                    return Ok(out);
                }
                let mut info: SYSTEM_INFO = std::mem::zeroed();
                GetNativeSystemInfo(&mut info);
                info.dwPageSize as u64
            };
            out.standby = Some(lists.by_priority.iter().sum::<usize>() as u64 * page);
            out.modified = Some((lists.modified + lists.modified_no_write) as u64 * page);
            out.free = Some((lists.zero + lists.free) as u64 * page);
            Ok(out)
        }

        fn processes(&mut self) -> Result<Vec<Process>, String> {
            let mut rows = vec![];
            // SAFETY: снимок закрывается сам, у записи заполнен размер
            unsafe {
                let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
                if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
                    return Err(os_error("Windows не отдала список процессов"));
                }
                let snapshot = Handle(snapshot);
                let mut e: PROCESSENTRY32W = std::mem::zeroed();
                e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
                let mut more = Process32FirstW(snapshot.0, &mut e);
                while more != 0 {
                    let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                    let pid = e.th32ProcessID;
                    rows.push(Process {
                        pid,
                        ppid: e.th32ParentProcessID,
                        name: String::from_utf16_lossy(&e.szExeFile[..len]),
                        rss: if pid == 0 { None } else { rss(pid) },
                    });
                    more = Process32NextW(snapshot.0, &mut e);
                }
            }
            Ok(rows)
        }

        fn trim(&mut self, pid: u32) -> bool {
            let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA;
            // SAFETY: дескриптор открыт с нужными правами и живёт до конца вызова
            Handle::process(access, pid).is_some_and(|p| unsafe { K32EmptyWorkingSet(p.0) } != 0)
        }

        /// Как крестиком окна: taskkill без /F. Фоновая программа без окна не закроется.
        fn request_close(&mut self, processes: &[Process]) {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
            for image in processes.iter().map(|p| p.name.as_str()).collect::<BTreeSet<_>>() {
                let argv = [format!(r"{root}\System32\taskkill.exe"), "/IM".into(), image.into()];
                let _ = crate::proc::run_tree(&argv, Duration::from_secs(20), None, None);
            }
        }

        fn stages(&self) -> &'static [Stage] {
            &[
                Stage { key: "file_cache", title: "Системный файловый кэш", level: "normal" },
                Stage { key: "modified", title: "Запись изменённых страниц в файл подкачки", level: "normal" },
                Stage { key: "standby_low", title: "Список ожидания низкого приоритета", level: "normal" },
                Stage { key: "standby", title: "Весь список ожидания (дисковый кэш)", level: "max" },
                Stage { key: "combine", title: "Объединение одинаковых страниц", level: "max" },
            ]
        }

        fn run_stage(&mut self, key: &str) -> (bool, String) {
            match key {
                "file_cache" => file_cache(),
                "modified" => memory_list(FLUSH_MODIFIED),
                "standby_low" => memory_list(PURGE_LOW_STANDBY),
                "standby" => memory_list(PURGE_STANDBY),
                _ => combine(),
            }
        }
    }
}
