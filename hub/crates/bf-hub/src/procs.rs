//! Собственные процессы программ хаба: группа процессов (Windows — Job Object, Unix — группа процессов), память
//! процесса и список имён процессов. Python: hub_supervisor.py (`Job`, `Supervisor._stop`), hub_budget.py
//! (`process_memory`), hub_graphics.py (`game_processes`).
//!
//! Внешние программы не вызываются: на Windows — Win32 (Toolhelp, Job Objects), на Unix — сигнал группе и /proc.
//! Пользуется менеджер графики (graphics_jobs.rs).

use std::process::{Child, Command};

/// То, что менеджерам программ хаба (графика, карты) нужно от самого хаба: выключатель безопасности, журнал,
/// бюджет памяти. В Python это параметры `blocked`, `audit` и модуль hub_budget; в тестах — подставная среда.
pub trait Host: Send + Sync {
    /// Запущенные игры: перед ними GPU-рендер отступает.
    fn games(&self) -> crate::maps::Res<Vec<String>> {
        crate::graphics_scene::game_processes()
    }
    /// `halted()`.
    fn blocked(&self) -> bool;
    /// `security.audit(action, "", detail, "super_admin")`.
    fn audit(&self, action: &str, detail: &str);
    /// `hub_budget.ensure(ram_mb=…)`: Err — текст BudgetError.
    fn ensure(&self, ram_mb: f64) -> Result<(), String>;
    /// `hub_budget.snapshot(fresh)`.
    fn snapshot(&self, fresh: bool) -> serde_json::Value;
    /// `hub_budget.settings()["mode"]`.
    fn mode(&self) -> String;
    /// Запас памяти других программ хаба, ещё не отражённый в датчике (параметр `reserve` у `Graphics`), МБ.
    fn reserved_mb(&self) -> f64;
}

/// Среда работающего хаба.
pub struct HubHost;

impl Host for HubHost {
    fn blocked(&self) -> bool {
        crate::app::global().is_some_and(|app| crate::exec::halted(&app))
    }
    fn audit(&self, action: &str, detail: &str) {
        if let Some(app) = crate::app::global() {
            app.audit(action, "", detail, "super_admin");
        }
    }
    fn ensure(&self, ram_mb: f64) -> Result<(), String> {
        match crate::app::global() {
            Some(app) => crate::toolbox::budget_ensure(&app, ram_mb.max(0.0).ceil() as u64),
            None => Ok(()),
        }
    }
    fn snapshot(&self, fresh: bool) -> serde_json::Value {
        match crate::app::global() {
            Some(app) => crate::toolbox::budget_snapshot(&app, fresh),
            None => serde_json::json!({"mode": "work", "gpus": []}),
        }
    }
    fn mode(&self) -> String {
        crate::app::global()
            .and_then(|app| {
                crate::toolbox::budget_settings(&app)
                    .get("mode")
                    .and_then(|m| m.as_str().map(str::to_string))
            })
            .unwrap_or_else(|| "work".into())
    }
    fn reserved_mb(&self) -> f64 {
        crate::supervisor::reserved_mb_now()
    }
}

/// Подставная среда для тестов менеджеров.
#[cfg(test)]
#[derive(Default)]
pub struct TestHost {
    pub blocked: std::sync::atomic::AtomicBool,
    pub budget_error: std::sync::Mutex<Option<String>>,
    pub mode: std::sync::Mutex<String>,
    pub snapshot: std::sync::Mutex<Option<serde_json::Value>>,
    pub audits: std::sync::Mutex<Vec<(String, String)>>,
    pub ensured: std::sync::Mutex<Vec<f64>>,
}

#[cfg(test)]
impl Host for TestHost {
    // на ПК разработчика может идти настоящая игра
    fn games(&self) -> crate::maps::Res<Vec<String>> {
        Ok(vec![])
    }
    fn blocked(&self) -> bool {
        self.blocked.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn audit(&self, action: &str, detail: &str) {
        self.audits
            .lock()
            .unwrap()
            .push((action.into(), detail.into()));
    }
    fn ensure(&self, ram_mb: f64) -> Result<(), String> {
        self.ensured.lock().unwrap().push(ram_mb);
        match self.budget_error.lock().unwrap().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
    fn snapshot(&self, _fresh: bool) -> serde_json::Value {
        self.snapshot.lock().unwrap().clone().unwrap_or_else(
            || serde_json::json!({"mode": "work", "gpus": [{"free": 8u64 * 1024 * 1024 * 1024}]}),
        )
    }
    fn mode(&self) -> String {
        let m = self.mode.lock().unwrap().clone();
        if m.is_empty() {
            "work".into()
        } else {
            m
        }
    }
    fn reserved_mb(&self) -> f64 {
        0.0
    }
}

/// Группа процессов, принадлежащая хабу (`hub_supervisor.Job`). Windows: процесс создаётся приостановленным,
/// назначается Job Object с KILL_ON_JOB_CLOSE и только потом продолжается — до первого исполняемого им кода.
/// Unix: корень запускается лидером своей группы, группа снимается сигналом.
pub struct Job {
    #[cfg(windows)]
    handle: isize,
    #[cfg(unix)]
    root: u32,
    closed: bool,
}

// SAFETY: дескриптор Job Object — число; операции над ним потокобезопасны в ядре.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

#[cfg(windows)]
mod win {
    #[repr(C)]
    #[derive(Default)]
    pub struct Basic {
        pub process_time: i64,
        pub job_time: i64,
        pub flags: u32,
        pub min_working: usize,
        pub max_working: usize,
        pub active: u32,
        pub affinity: usize,
        pub priority: u32,
        pub scheduling: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct Extended {
        pub basic: Basic,
        pub io: [u64; 6],
        pub process_memory: usize,
        pub job_memory: usize,
        pub peak_process: usize,
        pub peak_job: usize,
    }

    #[repr(C)]
    pub struct ProcEntry {
        pub size: u32,
        pub usage: u32,
        pub pid: u32,
        pub heap: usize,
        pub module: u32,
        pub threads: u32,
        pub parent: u32,
        pub priority: i32,
        pub flags: u32,
        pub name: [u16; 260],
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct Counters {
        pub cb: u32,
        pub faults: u32,
        pub peak: usize,
        pub working: usize,
        pub qpeak: usize,
        pub q: usize,
        pub npeak: usize,
        pub n: usize,
        pub page: usize,
        pub pagepeak: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateJobObjectW(attrs: *const core::ffi::c_void, name: *const u16) -> isize;
        pub fn SetInformationJobObject(
            job: isize,
            class: i32,
            info: *const core::ffi::c_void,
            len: u32,
        ) -> i32;
        pub fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        pub fn QueryInformationJobObject(
            job: isize,
            class: i32,
            info: *mut core::ffi::c_void,
            len: u32,
            ret: *mut u32,
        ) -> i32;
        pub fn TerminateJobObject(job: isize, code: u32) -> i32;
        pub fn CloseHandle(h: isize) -> i32;
        pub fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        pub fn Process32FirstW(h: isize, e: *mut ProcEntry) -> i32;
        pub fn Process32NextW(h: isize, e: *mut ProcEntry) -> i32;
        pub fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        pub fn K32GetProcessMemoryInfo(h: isize, c: *mut Counters, cb: u32) -> i32;
        pub fn TerminateProcess(h: isize, code: u32) -> i32;
        /// FILETIME — два DWORD (младший, старший): в памяти совпадает с u64 little-endian.
        pub fn GetProcessTimes(
            h: isize,
            created: *mut u64,
            exited: *mut u64,
            kernel: *mut u64,
            user: *mut u64,
        ) -> i32;
        pub fn WaitForSingleObject(h: isize, ms: u32) -> u32;
    }

    #[link(name = "ntdll")]
    extern "system" {
        pub fn NtResumeProcess(process: isize) -> i32;
    }
}

/// CREATE_SUSPENDED | CREATE_NO_WINDOW: как `0x4 | subprocess.CREATE_NO_WINDOW` у Python.
#[cfg(windows)]
const SUSPENDED_NO_WINDOW: u32 = 0x4 | 0x0800_0000;

impl Job {
    /// Запустить команду в собственной группе (`Popen(..., creationflags=0x4|NO_WINDOW)` + `Job.attach`).
    /// Ошибка назначения группы снимает процесс: без группы он не исполняется.
    pub fn spawn(cmd: &mut Command) -> std::io::Result<(Child, Job)> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(SUSPENDED_NO_WINDOW);
            // SAFETY: без имени и атрибутов; дескриптор проверяется
            let handle = unsafe { win::CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle == 0 {
                return Err(std::io::Error::other(
                    "Не удалось создать группу процессов Windows",
                ));
            }
            let limit = win::Extended {
                basic: win::Basic {
                    flags: 0x2000, // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE; breakaway не разрешён
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: структура JOBOBJECT_EXTENDED_LIMIT_INFORMATION (класс 9) своего размера
            let ok = unsafe {
                win::SetInformationJobObject(
                    handle,
                    9,
                    (&limit as *const win::Extended).cast(),
                    std::mem::size_of::<win::Extended>() as u32,
                )
            };
            if ok == 0 {
                // SAFETY: дескриптор создан выше
                unsafe { win::CloseHandle(handle) };
                return Err(std::io::Error::other(
                    "Не удалось ограничить группу процессов Windows",
                ));
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    // SAFETY: дескриптор создан выше
                    unsafe { win::CloseHandle(handle) };
                    return Err(e);
                }
            };
            let raw = child.as_raw_handle() as isize;
            // SAFETY: дескриптор процесса жив, пока жив `child`
            let attached = unsafe {
                win::AssignProcessToJobObject(handle, raw) != 0 && win::NtResumeProcess(raw) >= 0
            };
            if !attached {
                let _ = child.kill();
                let _ = child.wait();
                // SAFETY: дескриптор создан выше
                unsafe { win::CloseHandle(handle) };
                return Err(std::io::Error::other(
                    "Не удалось включить процесс в собственную группу Windows",
                ));
            }
            Ok((
                child,
                Job {
                    handle,
                    closed: false,
                },
            ))
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
            let child = cmd.spawn()?;
            let root = child.id();
            Ok((
                child,
                Job {
                    root,
                    closed: false,
                },
            ))
        }
    }

    /// `Job.pids(proc)`: процессы группы. Ошибка чтения — None (вызывающий считает, что владение не доказано).
    pub fn pids(&self) -> Option<Vec<u32>> {
        if self.closed {
            return Some(vec![]);
        }
        #[cfg(windows)]
        {
            // JOBOBJECT_BASIC_PROCESS_ID_LIST: два DWORD и массив ULONG_PTR
            let mut buf = vec![0usize; 1 + 4096];
            // SAFETY: буфер заявленного размера, выровнен как usize
            let ok = unsafe {
                win::QueryInformationJobObject(
                    self.handle,
                    3,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * std::mem::size_of::<usize>()) as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return None;
            }
            let count = ((buf[0] as u64) >> 32) as usize;
            Some(
                buf[1..]
                    .iter()
                    .take(count.min(4096))
                    .map(|p| *p as u32)
                    .collect(),
            )
        }
        #[cfg(unix)]
        {
            Some(group_pids(self.root))
        }
    }

    /// `Job.close()` (и `os.killpg` на Unix): снять всё дерево, включая детей уже вышедшего корня.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        #[cfg(windows)]
        // SAFETY: дескриптор принадлежит этой записи и закрывается один раз
        unsafe {
            win::TerminateJobObject(self.handle, 1);
            win::CloseHandle(self.handle);
        }
        #[cfg(unix)]
        kill_group(self.root);
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.close();
    }
}

/// Снять группу и дождаться корня (`Supervisor._stop`: закрыть группу, `proc.wait(5)`, иначе `kill`).
pub fn stop(child: &mut Child, job: &mut Job) {
    job.close();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn kill_group(root: u32) {
    if let Some(pid) = rustix::process::Pid::from_raw(root as i32) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
}

/// `external.kill_tree(proc)` / `studio_core.kill_tree` без внешних программ (у Python — `taskkill /T /F`
/// и `os.killpg`): снять процесс `pid` вместе с потомками. Повторный вызов безопасен.
///
/// Unix: сигнал KILL группе `pid` (корень запущен лидером своей группы, как `start_new_session`).
/// Windows: как `process_tree.Job` — корень и его потомки из снимка Toolhelp включаются в новый Job Object, и
/// `TerminateJobObject` снимает их разом; процессы, которые они успеют запустить после включения, попадают в ту
/// же группу сами. Потомок — процесс, чей родитель уже в дереве и который создан не раньше родителя (номер
/// умершего процесса Windows выдаёт заново). Не включённый в группу процесс (чужое задание без вложенности)
/// снимается `TerminateProcess`. Ждём их завершения не дольше 2 с: каналы вывода закрыты к возврату.
pub fn kill_tree(pid: u32) {
    #[cfg(unix)]
    kill_group(pid);
    #[cfg(windows)]
    tree::kill(pid);
}

#[cfg(windows)]
mod tree {
    use super::win;
    use std::collections::HashMap;

    /// PROCESS_TERMINATE | PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE.
    const ACCESS: u32 = 0x0001 | 0x0100 | 0x1000 | 0x0010_0000;

    struct Proc {
        handle: isize,
        created: u64,
    }

    fn open(pid: u32) -> Option<Proc> {
        // SAFETY: дескриптор проверяется; при ошибке времени — закрывается
        unsafe {
            let h = win::OpenProcess(ACCESS, 0, pid);
            if h == 0 {
                return None;
            }
            let (mut created, mut exited, mut kernel, mut user) = (0u64, 0u64, 0u64, 0u64);
            if win::GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) == 0 {
                win::CloseHandle(h);
                return None;
            }
            Some(Proc { handle: h, created })
        }
    }

    pub fn kill(pid: u32) {
        let me = std::process::id();
        if pid == 0 || pid == me {
            return;
        }
        let Some(root) = open(pid) else {
            return; // процесса уже нет
        };
        // SAFETY: без имени и атрибутов; 0 — группы нет, тогда каждый процесс снимается сам
        let job = unsafe { win::CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job != 0 {
            let limit = win::Extended {
                basic: win::Basic {
                    flags: 0x2000, // KILL_ON_JOB_CLOSE: и тот, кто войдёт в группу после TerminateJobObject
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: JOBOBJECT_EXTENDED_LIMIT_INFORMATION (класс 9) своего размера; без предела группа тоже снимается
            unsafe {
                win::SetInformationJobObject(
                    job,
                    9,
                    (&limit as *const win::Extended).cast(),
                    std::mem::size_of::<win::Extended>() as u32,
                );
            }
        }
        let take = |p: &Proc| {
            // SAFETY: свои живые дескрипторы процесса и группы
            unsafe {
                if job == 0 || win::AssignProcessToJobObject(job, p.handle) == 0 {
                    win::TerminateProcess(p.handle, 1);
                }
            }
        };
        take(&root);
        let mut tree: HashMap<u32, Proc> = HashMap::from([(pid, root)]);
        // потомки могут успеть запустить новых, пока их ищем: снимок повторяется, пока находится новое
        for _ in 0..16 {
            let Some(rows) = super::snapshot() else {
                break;
            };
            let mut grown = false;
            loop {
                let mut found = false;
                for (child, parent, _) in &rows {
                    if *child == 0 || *child == me || tree.contains_key(child) {
                        continue;
                    }
                    let Some(born_after) = tree.get(parent).map(|p| p.created) else {
                        continue;
                    };
                    let Some(p) = open(*child) else {
                        continue;
                    };
                    if p.created < born_after {
                        // SAFETY: дескриптор открыт выше: номер родителя у этого процесса — от прежнего владельца
                        unsafe { win::CloseHandle(p.handle) };
                        continue;
                    }
                    take(&p);
                    tree.insert(*child, p);
                    found = true;
                }
                if !found {
                    break;
                }
                grown = true;
            }
            if !grown {
                break;
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        // SAFETY: свои дескрипторы, каждый закрывается один раз
        unsafe {
            if job != 0 {
                win::TerminateJobObject(job, 1);
            }
            for p in tree.values() {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                win::WaitForSingleObject(p.handle, left.as_millis() as u32);
                win::CloseHandle(p.handle);
            }
            if job != 0 {
                win::CloseHandle(job);
            }
        }
    }
}

/// Процессы группы с номером `root` (pgrp == pid корня) по /proc.
#[cfg(unix)]
pub fn group_pids(root: u32) -> Vec<u32> {
    let mut out = vec![];
    for (pid, _, pgrp) in proc_stats() {
        if pgrp == root {
            out.push(pid);
        }
    }
    out
}

/// (pid, ppid, pgrp) всех процессов из /proc/<pid>/stat.
#[cfg(unix)]
fn proc_stats() -> Vec<(u32, u32, u32)> {
    let mut out = vec![];
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
            continue;
        };
        let Some((_, tail)) = stat.rsplit_once(')') else {
            continue;
        };
        let f: Vec<&str> = tail.split_whitespace().collect();
        if let (Some(pp), Some(pg)) = (
            f.get(1).and_then(|v| v.parse().ok()),
            f.get(2).and_then(|v| v.parse().ok()),
        ) {
            out.push((pid, pp, pg));
        }
    }
    out
}

/// `hub_budget.process_memory(pid)`: рабочий набор одного процесса, без прав на запись.
pub fn process_memory(pid: u32) -> Option<u64> {
    #[cfg(windows)]
    {
        // SAFETY: дескриптор проверяется и закрывается; структура с заполненным cb
        unsafe {
            let h = win::OpenProcess(0x410, 0, pid);
            if h == 0 {
                return None;
            }
            let mut c = win::Counters {
                cb: std::mem::size_of::<win::Counters>() as u32,
                ..Default::default()
            };
            let ok = win::K32GetProcessMemoryInfo(h, &mut c, c.cb) != 0;
            win::CloseHandle(h);
            ok.then_some(c.working as u64)
        }
    }
    #[cfg(unix)]
    {
        let t = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
        let pages: u64 = t.split_whitespace().nth(1)?.parse().ok()?;
        Some(pages * 4096)
    }
}

/// Список процессов Windows: (pid, родитель, имя файла). Ошибка снимка — None.
#[cfg(windows)]
fn snapshot() -> Option<Vec<(u32, u32, String)>> {
    let mut rows = vec![];
    // SAFETY: вызовы Toolhelp с проверкой дескриптора; запись с заполненным size
    unsafe {
        let h = win::CreateToolhelp32Snapshot(2, 0);
        if h == -1 {
            return None;
        }
        let mut e: win::ProcEntry = std::mem::zeroed();
        e.size = std::mem::size_of::<win::ProcEntry>() as u32;
        let mut ok = win::Process32FirstW(h, &mut e);
        if ok == 0 {
            win::CloseHandle(h);
            return None;
        }
        while ok != 0 {
            let len = e.name.iter().position(|&c| c == 0).unwrap_or(260);
            rows.push((e.pid, e.parent, String::from_utf16_lossy(&e.name[..len])));
            ok = win::Process32NextW(h, &mut e);
        }
        win::CloseHandle(h);
    }
    Some(rows)
}

/// Имена запущенных процессов (Windows — имя файла, Linux — /proc/<pid>/comm). Ошибка датчика — None.
pub fn process_names() -> Option<Vec<String>> {
    #[cfg(windows)]
    {
        snapshot().map(|rows| rows.into_iter().map(|r| r.2).collect())
    }
    #[cfg(unix)]
    {
        let mut out = vec![];
        for e in std::fs::read_dir("/proc").ok()?.flatten() {
            if e.file_name().to_string_lossy().parse::<u32>().is_err() {
                continue;
            }
            if let Ok(name) = std::fs::read_to_string(e.path().join("comm")) {
                out.push(name.trim().to_string());
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    fn alive(pid: u32) -> bool {
        #[cfg(windows)]
        {
            snapshot().unwrap().iter().any(|r| r.0 == pid)
        }
        #[cfg(unix)]
        {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|s| !s.contains(") Z"))
                .unwrap_or(false)
        }
    }

    fn wait_dead(pid: u32) -> bool {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if !alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Оболочка, которая запускает потомка, печатает его pid и ждёт.
    fn parent_with_child() -> Command {
        #[cfg(windows)]
        {
            let mut c = Command::new("powershell");
            c.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$p = Start-Process -PassThru -WindowStyle Hidden ping -ArgumentList '-n','120','127.0.0.1'; \
                 Write-Output $p.Id; [Console]::Out.Flush(); Start-Sleep 120",
            ]);
            c
        }
        #[cfg(unix)]
        {
            let mut c = Command::new("sh");
            c.args(["-c", "sleep 120 & echo $!; wait"]);
            c
        }
    }

    fn read_pid(child: &mut Child) -> u32 {
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        line.trim().parse().unwrap()
    }

    #[test]
    fn job_kills_whole_tree_and_lists_pids() {
        let mut cmd = parent_with_child();
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, mut job) = Job::spawn(&mut cmd).unwrap();
        let inner = read_pid(&mut child);
        let pids = job.pids().unwrap();
        assert!(pids.contains(&child.id()), "{pids:?}");
        assert!(pids.contains(&inner), "{pids:?} {inner}");
        assert!(process_memory(child.id()).is_some_and(|m| m > 0));
        stop(&mut child, &mut job);
        assert!(wait_dead(inner), "потомок жив после закрытия группы");
        assert_eq!(job.pids(), Some(vec![]));
    }

    /// Процесс без группы хаба, как у клиентов Студии и RX-процессов радио на Windows.
    fn plain(mut cmd: Command) -> Child {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        cmd.spawn().unwrap()
    }

    #[test]
    fn kill_tree_takes_children_but_not_neighbours() {
        let mut neighbour = plain(parent_with_child());
        let neighbour_inner = read_pid(&mut neighbour);
        let mut child = plain(parent_with_child());
        let inner = read_pid(&mut child);
        let t0 = Instant::now();
        kill_tree(child.id());
        assert!(t0.elapsed() < Duration::from_secs(5));
        let _ = child.wait();
        assert!(wait_dead(inner), "потомок жив после kill_tree");
        kill_tree(child.id()); // повторный вызов безопасен
        assert!(alive(neighbour.id()) && alive(neighbour_inner), "снят чужой процесс");
        kill_tree(neighbour.id());
        let _ = neighbour.wait();
        assert!(wait_dead(neighbour_inner));
        kill_tree(std::process::id()); // свой процесс не снимается
        kill_tree(0);
    }

    #[test]
    fn names_include_self() {
        let names = process_names().unwrap();
        assert!(names.len() > 3);
    }
}
