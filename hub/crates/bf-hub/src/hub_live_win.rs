//! Настоящая Windows для живых окон: вызовы user32/gdi32/kernel32 (класс `Win32` в hub_live.py), скрытый рабочий
//! стол (`HiddenDesktop`) и процесс на нём (`HiddenProcess`).
//!
//! Скрытый рабочий стол: человек за ПК хаба окон не видит, они не попадают на панель задач, не забирают фокус и не
//! получают его нажатий. Сообщения окнам можно слать только с того же рабочего стола, поэтому вся работа с такими
//! окнами идёт в одном потоке, привязанном к нему (`SetThreadDesktop`).

use std::ffi::c_void;
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{le, Hwnd, Input, LiveErr, Proc, Sys, R};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MouseInput {
    dx: i32,
    dy: i32,
    data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KeybdInput {
    vk: u16,
    scan: u16,
    flags: u32,
    time: u32,
    extra: usize,
}

#[repr(C)]
union InputUnion {
    mi: MouseInput,
    ki: KeybdInput,
}

#[repr(C)]
struct RawInput {
    kind: u32,
    u: InputUnion,
}

#[repr(C)]
#[derive(Default)]
struct GuiThreadInfo {
    size: u32,
    flags: u32,
    active: isize,
    focus: isize,
    capture: isize,
    menu_owner: isize,
    move_size: isize,
    caret: isize,
    caret_rect: Rect,
}

#[repr(C)]
struct StartupInfo {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: u32,
    y: u32,
    x_size: u32,
    y_size: u32,
    x_chars: u32,
    y_chars: u32,
    fill: u32,
    flags: u32,
    show: u16,
    reserved2_len: u16,
    reserved2: *mut u8,
    stdin: isize,
    stdout: isize,
    stderr: isize,
}

#[repr(C)]
#[derive(Default)]
struct ProcessInfo {
    process: isize,
    thread: isize,
    pid: u32,
    tid: u32,
}

type EnumProc = unsafe extern "system" fn(isize, isize) -> i32;

#[link(name = "user32")]
extern "system" {
    fn EnumWindows(callback: EnumProc, lp: isize) -> i32;
    fn EnumChildWindows(parent: isize, callback: EnumProc, lp: isize) -> i32;
    fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn IsIconic(hwnd: isize) -> i32;
    fn GetWindow(hwnd: isize, command: u32) -> isize;
    fn GetClientRect(hwnd: isize, rect: *mut Rect) -> i32;
    fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
    fn GetDC(hwnd: isize) -> isize;
    fn ReleaseDC(hwnd: isize, dc: isize) -> i32;
    fn PrintWindow(hwnd: isize, dc: isize, flags: u32) -> i32;
    fn PostMessageW(hwnd: isize, message: u32, wp: usize, lp: isize) -> i32;
    fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
    fn GetSystemMetrics(n: i32) -> i32;
    fn ClientToScreen(hwnd: isize, point: *mut Point) -> i32;
    fn ScreenToClient(hwnd: isize, point: *mut Point) -> i32;
    fn ChildWindowFromPointEx(hwnd: isize, point: Point, flags: u32) -> isize;
    fn MapVirtualKeyW(code: u32, kind: u32) -> u32;
    fn GetClassNameW(hwnd: isize, name: *mut u16, len: i32) -> i32;
    fn GetForegroundWindow() -> isize;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn BringWindowToTop(hwnd: isize) -> i32;
    fn SetActiveWindow(hwnd: isize) -> isize;
    fn SetFocus(hwnd: isize) -> isize;
    fn AllowSetForegroundWindow(pid: u32) -> i32;
    fn AttachThreadInput(from: u32, to: u32, attach: i32) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn SetCursorPos(x: i32, y: i32) -> i32;
    fn ShowWindow(hwnd: isize, command: i32) -> i32;
    fn SendInput(count: u32, inputs: *const RawInput, size: i32) -> u32;
    fn GetKeyboardState(state: *mut u8) -> i32;
    fn SetKeyboardState(state: *const u8) -> i32;
    fn GetGUIThreadInfo(thread: u32, info: *mut GuiThreadInfo) -> i32;
    fn SetThreadDpiAwarenessContext(context: isize) -> isize;
    fn CreateDesktopW(
        name: *const u16,
        device: *const u16,
        devmode: *const c_void,
        flags: u32,
        access: u32,
        security: *const c_void,
    ) -> isize;
    fn SetThreadDesktop(desktop: isize) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(dc: isize) -> isize;
    fn CreateCompatibleBitmap(dc: isize, w: i32, h: i32) -> isize;
    fn SelectObject(dc: isize, object: isize) -> isize;
    fn DeleteObject(object: isize) -> i32;
    fn DeleteDC(dc: isize) -> i32;
    fn GetDIBits(dc: isize, bitmap: isize, start: u32, lines: u32, bits: *mut u8, info: *mut u8, usage: u32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn GetProcessTimes(process: isize, created: *mut u64, exited: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn GetExitCodeProcess(process: isize, code: *mut u32) -> i32;
    fn CloseHandle(handle: isize) -> i32;
    fn TerminateProcess(process: isize, code: u32) -> i32;
    fn OpenThread(access: u32, inherit: i32, thread: u32) -> isize;
    fn SuspendThread(thread: isize) -> u32;
    fn ResumeThread(thread: isize) -> u32;
    fn GetCurrentThreadId() -> u32;
    #[allow(clippy::too_many_arguments)]
    fn CreateProcessW(
        application: *const u16,
        command: *mut u16,
        process_security: *const c_void,
        thread_security: *const c_void,
        inherit: i32,
        flags: u32,
        environment: *const c_void,
        directory: *const u16,
        startup: *const StartupInfo,
        info: *mut ProcessInfo,
    ) -> i32;
}

unsafe extern "system" fn collect(hwnd: isize, lp: isize) -> i32 {
    // SAFETY: lp — указатель на Vec<isize>, живущий на время EnumWindows/EnumChildWindows в вызывающем потоке.
    unsafe { (*(lp as *mut Vec<isize>)).push(hwnd) };
    1
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `subprocess.list2cmdline(argv)`.
fn cmdline(argv: &[String]) -> String {
    let mut out = String::new();
    for arg in argv {
        if !out.is_empty() {
            out.push(' ');
        }
        let quote = arg.is_empty() || arg.contains(' ') || arg.contains('\t');
        if quote {
            out.push('"');
        }
        let mut slashes = 0usize;
        for c in arg.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    out.push_str(&"\\".repeat(slashes * 2));
                    slashes = 0;
                    out.push_str("\\\"");
                }
                _ => {
                    out.push_str(&"\\".repeat(slashes));
                    slashes = 0;
                    out.push(c);
                }
            }
        }
        out.push_str(&"\\".repeat(slashes));
        if quote {
            out.push_str(&"\\".repeat(slashes));
            out.push('"');
        }
    }
    out
}

type Job = (Box<dyn FnOnce() + Send>, mpsc::Sender<R<()>>);

/// `HiddenDesktop`: отдельный рабочий стол Windows для окон, открытых из хаба.
struct Desktop {
    /// `WinSta0\BlackFoxHub-<pid>` для `STARTUPINFOW.lpDesktop`.
    path: String,
    thread_id: std::thread::ThreadId,
    jobs: Mutex<mpsc::Sender<Job>>,
}

fn desktop() -> R<&'static Desktop> {
    static DESKTOP: OnceLock<R<Desktop>> = OnceLock::new();
    DESKTOP
        .get_or_init(|| {
            let name = format!("BlackFoxHub-{}", std::process::id());
            // SAFETY: имя — строка с нулём на конце, остальные указатели пустые; GENERIC_ALL.
            let handle = unsafe {
                CreateDesktopW(
                    wide(&name).as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    0x1000_0000,
                    std::ptr::null(),
                )
            };
            if handle == 0 {
                return le("Не удалось создать скрытый рабочий стол для окон хаба");
            }
            let (tx, rx) = mpsc::channel::<Job>();
            let join = std::thread::Builder::new()
                .name("live-hidden-desktop".into())
                .spawn(move || {
                    // SAFETY: дескриптор рабочего стола действителен; у нового потока ещё нет окон и перехватов.
                    let ok = unsafe { SetThreadDesktop(handle) } != 0;
                    for (job, done) in rx {
                        let result = if !ok {
                            le("Поток не смог перейти на скрытый рабочий стол")
                        } else {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                                .map_err(|_| LiveErr::Other("RuntimeError"))
                        };
                        let _ = done.send(result);
                    }
                })
                .map_err(|_| LiveErr::Other("RuntimeError"))?;
            Ok(Desktop {
                path: format!("WinSta0\\{name}"),
                thread_id: join.thread().id(),
                jobs: Mutex::new(tx),
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// `HiddenProcess`: процесс на скрытом рабочем столе — только по собственному дескриптору.
struct HiddenProc {
    handle: isize,
    pid: u32,
    code: Option<i64>,
}

impl Proc for HiddenProc {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn poll(&mut self) -> Option<i64> {
        if self.code.is_none() {
            let mut code = 0u32;
            // SAFETY: дескриптор получен при запуске и закрывается один раз — здесь, когда процесс завершился.
            unsafe {
                if GetExitCodeProcess(self.handle, &mut code) != 0 && code != 259 {
                    self.code = Some(code as i64);
                    CloseHandle(self.handle);
                }
            }
        }
        self.code
    }

    fn terminate(&mut self) {
        if self.poll().is_none() {
            // SAFETY: дескриптор собственного процесса ещё открыт (poll вернул None).
            unsafe { TerminateProcess(self.handle, 1) };
        }
    }
}

impl Drop for HiddenProc {
    fn drop(&mut self) {
        if self.code.is_none() && self.handle != 0 {
            // SAFETY: дескриптор ещё не был закрыт в poll().
            unsafe { CloseHandle(self.handle) };
            self.handle = 0;
        }
    }
}

struct VisibleProc(std::process::Child);

impl Proc for VisibleProc {
    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn poll(&mut self) -> Option<i64> {
        self.0.try_wait().ok().flatten().map(|s| s.code().unwrap_or(1) as i64)
    }

    fn terminate(&mut self) {
        let _ = self.0.kill();
    }
}

pub struct Native {
    started: Instant,
}

impl Native {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
        }
    }

    fn spawn_hidden(&self, argv: &[String], env: &[(String, String)]) -> R<Box<dyn Proc>> {
        let desk = desktop()?;
        let mut pairs: Vec<&(String, String)> = env
            .iter()
            .filter(|(k, v)| !k.is_empty() && !k.contains('\0') && !v.contains('\0'))
            .collect();
        // CREATE_UNICODE_ENVIRONMENT на Windows требует сортировку имён без учёта регистра.
        pairs.sort_by(|a, b| {
            a.0.to_uppercase()
                .cmp(&b.0.to_uppercase())
                .then_with(|| a.0.cmp(&b.0))
        });
        let mut block: Vec<u16> = vec![];
        for (k, v) in pairs {
            block.extend(format!("{k}={v}").encode_utf16());
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        let mut command = wide(&cmdline(argv));
        let mut desktop_name = wide(&desk.path);
        // SAFETY: структура из нулей допустима для STARTUPINFOW; заполняются размер и имя рабочего стола.
        let mut si: StartupInfo = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<StartupInfo>() as u32;
        si.desktop = desktop_name.as_mut_ptr();
        let mut pi = ProcessInfo::default();
        // CREATE_UNICODE_ENVIRONMENT | CREATE_NEW_PROCESS_GROUP; дескрипторы хаба процессу не передаются.
        // SAFETY: все буферы живут до конца вызова; командная строка изменяемая, как требует CreateProcessW.
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                command.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0x400 | 0x200,
                block.as_ptr().cast(),
                std::ptr::null(),
                &si,
                &mut pi,
            )
        };
        if ok == 0 {
            let e = std::io::Error::last_os_error();
            return Err(LiveErr::Other(crate::pc_apps::os_error_name(&e)));
        }
        // SAFETY: дескриптор потока получен от CreateProcessW и больше не нужен.
        unsafe { CloseHandle(pi.thread) };
        Ok(Box::new(HiddenProc {
            handle: pi.process,
            pid: pi.pid,
            code: None,
        }))
    }
}

// SAFETY (для всех вызовов ниже): функции user32/gdi32/kernel32 получают HWND и дескрипторы как числа и сами
// проверяют их действительность; указатели — на локальные переменные, живущие дольше вызова.
impl Sys for Native {
    fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn sleep(&self, seconds: f64) {
        std::thread::sleep(Duration::from_secs_f64(seconds));
    }

    fn identity(&self, pid: u32) -> Option<u64> {
        unsafe {
            let handle = OpenProcess(0x1000, 0, pid);
            if handle == 0 {
                return None;
            }
            let (mut code, mut times) = (0u32, [0u64; 4]);
            let alive = GetExitCodeProcess(handle, &mut code) != 0 && code == 259;
            let [created, exited, kernel, user] = &mut times;
            let ok = alive && GetProcessTimes(handle, created, exited, kernel, user) != 0;
            CloseHandle(handle);
            ok.then_some(times[0])
        }
    }

    fn spawn(&self, argv: &[String], env: &[(String, String)], hidden: bool) -> R<Box<dyn Proc>> {
        if hidden {
            return self.spawn_hidden(argv, env);
        }
        use std::os::windows::process::CommandExt;
        let child = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x200) // CREATE_NEW_PROCESS_GROUP
            .spawn()
            .map_err(|e| LiveErr::Other(crate::pc_apps::os_error_name(&e)))?;
        Ok(Box::new(VisibleProc(child)))
    }

    fn on_desktop(&self, job: Box<dyn FnOnce() + Send>) -> R<()> {
        let desk = desktop()?;
        if std::thread::current().id() == desk.thread_id {
            job();
            return Ok(());
        }
        let (tx, rx) = mpsc::channel();
        desk.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send((job, tx))
            .or_else(|_| le("Скрытый рабочий стол не ответил вовремя"))?;
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(result) => result,
            Err(_) => le("Скрытый рабочий стол не ответил вовремя"),
        }
    }

    fn dpi_enter(&self) -> isize {
        // Контекст только текущего потока (PER_MONITOR_AWARE_V2); настройки всего хаба не меняются.
        unsafe { SetThreadDpiAwarenessContext(-4) }
    }

    fn dpi_leave(&self, previous: isize) {
        if previous != 0 {
            unsafe { SetThreadDpiAwarenessContext(previous) };
        }
    }

    fn pid(&self, hwnd: Hwnd) -> u32 {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        pid
    }

    fn thread(&self, hwnd: Hwnd) -> u32 {
        unsafe { GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) }
    }

    fn top_windows(&self) -> Vec<Hwnd> {
        let mut found: Vec<isize> = vec![];
        unsafe { EnumWindows(collect, &mut found as *mut Vec<isize> as isize) };
        found
    }

    fn children(&self, hwnd: Hwnd) -> Vec<Hwnd> {
        let mut found: Vec<isize> = vec![];
        unsafe { EnumChildWindows(hwnd, collect, &mut found as *mut Vec<isize> as isize) };
        found
    }

    fn visible(&self, hwnd: Hwnd) -> bool {
        unsafe { IsWindowVisible(hwnd) != 0 }
    }

    fn iconic(&self, hwnd: Hwnd) -> bool {
        unsafe { IsIconic(hwnd) != 0 }
    }

    fn owner(&self, hwnd: Hwnd) -> Hwnd {
        unsafe { GetWindow(hwnd, 4) }
    }

    fn class_name(&self, hwnd: Hwnd) -> String {
        let mut name = [0u16; 256];
        let n = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32) };
        String::from_utf16_lossy(&name[..n.clamp(0, 255) as usize])
    }

    fn client_rect(&self, hwnd: Hwnd) -> Option<(i32, i32)> {
        let mut r = Rect::default();
        (unsafe { GetClientRect(hwnd, &mut r) } != 0).then_some((r.right, r.bottom))
    }

    fn window_rect(&self, hwnd: Hwnd) -> Option<[i32; 4]> {
        let mut r = Rect::default();
        (unsafe { GetWindowRect(hwnd, &mut r) } != 0).then_some([r.left, r.top, r.right, r.bottom])
    }

    fn show(&self, hwnd: Hwnd, command: i32) {
        unsafe { ShowWindow(hwnd, command) };
    }

    fn set_pos(&self, hwnd: Hwnd, x: i32, y: i32, w: i32, h: i32) -> bool {
        unsafe { SetWindowPos(hwnd, 0, x, y, w, h, 0x14) != 0 }
    }

    fn metric(&self, n: i32) -> i32 {
        unsafe { GetSystemMetrics(n) }
    }

    fn client_to_screen(&self, hwnd: Hwnd, p: (i32, i32)) -> Option<(i32, i32)> {
        let mut point = Point { x: p.0, y: p.1 };
        (unsafe { ClientToScreen(hwnd, &mut point) } != 0).then_some((point.x, point.y))
    }

    fn screen_to_client(&self, hwnd: Hwnd, p: (i32, i32)) -> (i32, i32) {
        let mut point = Point { x: p.0, y: p.1 };
        unsafe { ScreenToClient(hwnd, &mut point) };
        (point.x, point.y)
    }

    fn child_from_point(&self, hwnd: Hwnd, p: (i32, i32)) -> Hwnd {
        unsafe { ChildWindowFromPointEx(hwnd, Point { x: p.0, y: p.1 }, 7) }
    }

    fn map_vk(&self, vk: u32) -> u32 {
        unsafe { MapVirtualKeyW(vk, 0) }
    }

    fn post(&self, hwnd: Hwnd, message: u32, wp: usize, lp: isize) -> bool {
        unsafe { PostMessageW(hwnd, message, wp, lp) != 0 }
    }

    fn print(&self, hwnd: Hwnd, w: i32, h: i32) -> R<Vec<u8>> {
        unsafe {
            let dc = GetDC(hwnd);
            if dc == 0 {
                return le("Не удалось получить поверхность окна");
            }
            let mem = CreateCompatibleDC(dc);
            let bmp = CreateCompatibleBitmap(dc, w, h);
            let result = (|| {
                if mem == 0 || bmp == 0 {
                    return le("Не удалось создать поверхность снимка");
                }
                let old = SelectObject(mem, bmp);
                if old == 0 || old == -1 {
                    return le("Не удалось подготовить поверхность снимка");
                }
                // PW_CLIENTONLY | PW_RENDERFULLCONTENT
                let printed = PrintWindow(hwnd, mem, 3) != 0;
                SelectObject(mem, old);
                if !printed {
                    return le("Программа не смогла нарисовать окно");
                }
                // BITMAPINFOHEADER: 32 бита, строки сверху вниз (высота со знаком минус).
                let mut info = [0u8; 40];
                info[0..4].copy_from_slice(&40u32.to_le_bytes());
                info[4..8].copy_from_slice(&w.to_le_bytes());
                info[8..12].copy_from_slice(&(-h).to_le_bytes());
                info[12..14].copy_from_slice(&1u16.to_le_bytes());
                info[14..16].copy_from_slice(&32u16.to_le_bytes());
                let mut raw = vec![0u8; w as usize * h as usize * 4];
                if GetDIBits(mem, bmp, 0, h as u32, raw.as_mut_ptr(), info.as_mut_ptr(), 0) != h {
                    return le("Не удалось прочитать пиксели окна");
                }
                Ok(raw)
            })();
            if bmp != 0 {
                DeleteObject(bmp);
            }
            if mem != 0 {
                DeleteDC(mem);
            }
            ReleaseDC(hwnd, dc);
            result
        }
    }

    fn foreground(&self) -> Hwnd {
        unsafe { GetForegroundWindow() }
    }

    fn activate(&self, hwnd: Hwnd) {
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, 9);
            }
            AllowSetForegroundWindow(self.pid(hwnd));
            SetForegroundWindow(hwnd);
            if GetForegroundWindow() == hwnd {
                return;
            }
            let current = GetCurrentThreadId();
            let mut threads: Vec<u32> = vec![];
            for h in [hwnd, GetForegroundWindow()] {
                let tid = if h == 0 { 0 } else { self.thread(h) };
                if tid != 0 && tid != current && !threads.contains(&tid) {
                    threads.push(tid);
                }
            }
            let attached: Vec<u32> = threads
                .into_iter()
                .filter(|tid| AttachThreadInput(current, *tid, 1) != 0)
                .collect();
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
            SetActiveWindow(hwnd);
            SetFocus(hwnd);
            for tid in attached.into_iter().rev() {
                AttachThreadInput(current, tid, 0);
            }
        }
    }

    fn cursor(&self) -> Option<(i32, i32)> {
        let mut p = Point::default();
        (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
    }

    fn set_cursor(&self, p: (i32, i32)) -> bool {
        unsafe { SetCursorPos(p.0, p.1) != 0 }
    }

    fn send_input(&self, item: Input) -> bool {
        let raw = match item {
            Input::Mouse { dx, dy, data, flags } => RawInput {
                kind: 0,
                u: InputUnion {
                    mi: MouseInput {
                        dx,
                        dy,
                        data,
                        flags,
                        time: 0,
                        extra: 0,
                    },
                },
            },
            Input::Key { vk, scan, flags } => RawInput {
                kind: 1,
                u: InputUnion {
                    ki: KeybdInput {
                        vk,
                        scan,
                        flags,
                        time: 0,
                        extra: 0,
                    },
                },
            },
        };
        unsafe { SendInput(1, &raw, std::mem::size_of::<RawInput>() as i32) == 1 }
    }

    fn focus(&self, thread: u32) -> Hwnd {
        let mut info = GuiThreadInfo {
            size: std::mem::size_of::<GuiThreadInfo>() as u32,
            ..Default::default()
        };
        if unsafe { GetGUIThreadInfo(thread, &mut info) } != 0 {
            info.focus
        } else {
            0
        }
    }

    fn open_thread(&self, thread: u32) -> isize {
        unsafe { OpenThread(0x2, 0, thread) } // THREAD_SUSPEND_RESUME
    }

    fn suspend(&self, handle: isize) {
        unsafe { SuspendThread(handle) };
    }

    fn resume(&self, handle: isize) {
        unsafe { ResumeThread(handle) };
    }

    fn close_handle(&self, handle: isize) {
        unsafe { CloseHandle(handle) };
    }

    fn attach_input(&self, thread: u32, on: bool) -> bool {
        unsafe { AttachThreadInput(GetCurrentThreadId(), thread, on as i32) != 0 }
    }

    fn set_keys(&self, codes: &[u32], down: bool) {
        let mut state = [0u8; 256];
        unsafe {
            if GetKeyboardState(state.as_mut_ptr()) != 0 {
                for code in codes {
                    state[(*code & 0xff) as usize] = if down { 0x80 } else { 0 };
                }
                SetKeyboardState(state.as_ptr());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmdline_like_list2cmdline() {
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(cmdline(&argv(&["a b", "c", ""])), "\"a b\" c \"\"");
        assert_eq!(cmdline(&argv(&["a\\\\b", "c\"d"])), "a\\\\b c\\\"d");
        assert_eq!(cmdline(&argv(&["C:\\Program Files\\x\\"])), "\"C:\\Program Files\\x\\\\\"");
        assert_eq!(cmdline(&argv(&["a\\\"b"])), "a\\\\\\\"b");
    }

    #[test]
    fn struct_sizes_match_win32() {
        if cfg!(target_pointer_width = "64") {
            assert_eq!(std::mem::size_of::<RawInput>(), 40);
            assert_eq!(std::mem::size_of::<GuiThreadInfo>(), 72);
            assert_eq!(std::mem::size_of::<StartupInfo>(), 104);
            assert_eq!(std::mem::size_of::<ProcessInfo>(), 24);
        }
    }

    /// Только чтение: свой процесс опознаётся, список окон и размеры экрана читаются. Ничего не открывает и не
    /// нажимает.
    #[test]
    fn identity_and_read_only_calls() {
        let api = Native::new();
        let own = api.identity(std::process::id()).unwrap();
        assert_eq!(api.identity(std::process::id()), Some(own));
        assert!(own > 0);
        let _ = api.top_windows();
        assert!(api.metric(78) > 0 && api.metric(79) > 0);
    }
}
