//! Тесты модуля живых окон (tests/test_hub_live.py, test_live_screen.py::test_window_keys,
//! test_apps_mcp.py::test_apps_action_rights / test_app_open_gates_and_launch / test_app_open_refused_while_killswitch).
//!
//! Всё работает на подставной системе `FakeSys`/`FakeProc` и `pc_apps::tests::FakeHost`: реальный рабочий стол,
//! мышь, клавиатура и настоящие программы не затрагиваются.

use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use crate::pc_apps::tests::{put, FakeHost};

#[derive(Clone, Debug)]
struct FakeWin {
    pid: u32,
    thread: u32,
    visible: bool,
    iconic: bool,
    owner: Hwnd,
    class: String,
    client: (i32, i32),
    origin: (i32, i32),
    outer_pad: (i32, i32),
    children: Vec<Hwnd>,
    child_at: Option<Hwnd>,
}

impl FakeWin {
    fn new(pid: u32, w: i32, h: i32) -> Self {
        Self {
            pid,
            thread: pid * 10 + 1,
            visible: true,
            iconic: false,
            owner: 0,
            class: "STATIC".into(),
            client: (w, h),
            origin: (100, 50),
            outer_pad: (16, 39),
            children: vec![],
            child_at: None,
        }
    }
}

type SpawnRec = (Vec<String>, Vec<(String, String)>, bool);

struct FakeState {
    now: f64,
    own_pid: u32,
    next_pid: u32,
    identities: HashMap<u32, u64>,
    windows: Vec<(Hwnd, FakeWin)>,
    metrics: [i32; 4], // 76, 77, 78, 79
    foreground: Hwnd,
    allow_activate: bool,
    cursor: (i32, i32),
    focus_by_thread: HashMap<u32, Hwnd>,
    connect_ok: bool,
    fail_send_key: bool,
    fail_print: bool,
    frame_fill: u8,
    print_calls: usize,
    desktop_calls: usize,
    posts: Vec<(Hwnd, u32, usize, isize)>,
    inputs: Vec<Input>,
    cursor_moves: Vec<(i32, i32)>,
    suspended: Vec<isize>,
    resumed: Vec<isize>,
    attached: Vec<(u32, bool)>,
    key_states: Vec<(Vec<u32>, bool)>,
    spawned: Vec<SpawnRec>,
    auto_close_on_wm_close: bool,
    procs: HashMap<u32, Arc<AtomicBool>>,
    terminated: Vec<u32>,
}

impl Default for FakeState {
    fn default() -> Self {
        let mut identities = HashMap::new();
        identities.insert(777, 100_000);
        Self {
            now: 100.0,
            own_pid: 777,
            next_pid: 2000,
            identities,
            windows: vec![],
            metrics: [0, 0, 1920, 1080],
            foreground: 0,
            allow_activate: true,
            cursor: (70, 80),
            focus_by_thread: HashMap::new(),
            connect_ok: true,
            fail_send_key: false,
            fail_print: false,
            frame_fill: 1,
            print_calls: 0,
            desktop_calls: 0,
            posts: vec![],
            inputs: vec![],
            cursor_moves: vec![],
            suspended: vec![],
            resumed: vec![],
            attached: vec![],
            key_states: vec![],
            spawned: vec![],
            auto_close_on_wm_close: true,
            procs: HashMap::new(),
            terminated: vec![],
        }
    }
}

struct FakeProc {
    pid: u32,
    dead: Arc<AtomicBool>,
    state: Arc<Mutex<FakeState>>,
}

impl Proc for FakeProc {
    fn pid(&self) -> u32 {
        self.pid
    }
    fn poll(&mut self) -> Option<i64> {
        self.dead.load(Ordering::SeqCst).then_some(0)
    }
    fn terminate(&mut self) {
        self.dead.store(true, Ordering::SeqCst);
        self.state.lock().unwrap().terminated.push(self.pid);
    }
}

struct FakeSys {
    st: Arc<Mutex<FakeState>>,
}

impl FakeSys {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            st: Arc::new(Mutex::new(FakeState::default())),
        })
    }

    fn win(&self, hwnd: Hwnd) -> Option<FakeWin> {
        self.st
            .lock()
            .unwrap()
            .windows
            .iter()
            .find(|(h, _)| *h == hwnd)
            .map(|(_, w)| w.clone())
    }
}

impl Sys for FakeSys {
    fn now(&self) -> f64 {
        self.st.lock().unwrap().now
    }
    fn sleep(&self, seconds: f64) {
        self.st.lock().unwrap().now += seconds;
    }
    fn own_pid(&self) -> u32 {
        self.st.lock().unwrap().own_pid
    }
    fn identity(&self, pid: u32) -> Option<u64> {
        self.st.lock().unwrap().identities.get(&pid).copied()
    }
    fn spawn(&self, argv: &[String], env: &[(String, String)], hidden: bool) -> R<Box<dyn Proc>> {
        let mut st = self.st.lock().unwrap();
        st.spawned.push((argv.to_vec(), env.to_vec(), hidden));
        st.next_pid += 1;
        let pid = st.next_pid;
        let dead = Arc::new(AtomicBool::new(false));
        st.procs.insert(pid, dead.clone());
        st.identities.insert(pid, 500_000 + pid as u64);
        let hwnd = (pid as isize) * 10;
        let w = FakeWin::new(pid, 320, 200);
        st.windows.push((hwnd, w));
        Ok(Box::new(FakeProc {
            pid,
            dead,
            state: self.st.clone(),
        }))
    }
    fn on_desktop(&self, job: Box<dyn FnOnce() + Send>) -> R<()> {
        self.st.lock().unwrap().desktop_calls += 1;
        job();
        Ok(())
    }
    fn connect(&self, _port: u16) -> bool {
        self.st.lock().unwrap().connect_ok
    }
    fn pid(&self, hwnd: Hwnd) -> u32 {
        self.win(hwnd).map(|w| w.pid).unwrap_or(0)
    }
    fn thread(&self, hwnd: Hwnd) -> u32 {
        self.win(hwnd).map(|w| w.thread).unwrap_or(0)
    }
    fn top_windows(&self) -> Vec<Hwnd> {
        self.st
            .lock()
            .unwrap()
            .windows
            .iter()
            .map(|(h, _)| *h)
            .collect()
    }
    fn children(&self, hwnd: Hwnd) -> Vec<Hwnd> {
        self.win(hwnd).map(|w| w.children).unwrap_or_default()
    }
    fn visible(&self, hwnd: Hwnd) -> bool {
        self.win(hwnd).is_some_and(|w| w.visible)
    }
    fn iconic(&self, hwnd: Hwnd) -> bool {
        self.win(hwnd).is_some_and(|w| w.iconic)
    }
    fn owner(&self, hwnd: Hwnd) -> Hwnd {
        self.win(hwnd).map(|w| w.owner).unwrap_or(0)
    }
    fn class_name(&self, hwnd: Hwnd) -> String {
        self.win(hwnd).map(|w| w.class).unwrap_or_default()
    }
    fn client_rect(&self, hwnd: Hwnd) -> Option<(i32, i32)> {
        self.win(hwnd).map(|w| w.client)
    }
    fn window_rect(&self, hwnd: Hwnd) -> Option<[i32; 4]> {
        self.win(hwnd).map(|w| {
            [
                w.origin.0,
                w.origin.1,
                w.origin.0 + w.client.0 + w.outer_pad.0,
                w.origin.1 + w.client.1 + w.outer_pad.1,
            ]
        })
    }
    fn show(&self, hwnd: Hwnd, command: i32) {
        let mut st = self.st.lock().unwrap();
        if let Some((_, w)) = st.windows.iter_mut().find(|(h, _)| *h == hwnd) {
            if command == 4 || command == 9 {
                w.iconic = false;
            }
        }
    }
    fn set_pos(&self, hwnd: Hwnd, x: i32, y: i32, w: i32, h: i32) -> bool {
        let mut st = self.st.lock().unwrap();
        if let Some((_, win)) = st.windows.iter_mut().find(|(hh, _)| *hh == hwnd) {
            win.origin = (x, y);
            win.client = (w - win.outer_pad.0, h - win.outer_pad.1);
            true
        } else {
            false
        }
    }
    fn metric(&self, n: i32) -> i32 {
        let m = self.st.lock().unwrap().metrics;
        match n {
            76 => m[0],
            77 => m[1],
            78 => m[2],
            79 => m[3],
            _ => 0,
        }
    }
    fn client_to_screen(&self, hwnd: Hwnd, p: (i32, i32)) -> Option<(i32, i32)> {
        self.win(hwnd).map(|w| (w.origin.0 + p.0, w.origin.1 + p.1))
    }
    fn screen_to_client(&self, hwnd: Hwnd, p: (i32, i32)) -> (i32, i32) {
        self.win(hwnd)
            .map(|w| (p.0 - w.origin.0, p.1 - w.origin.1))
            .unwrap_or(p)
    }
    fn child_from_point(&self, hwnd: Hwnd, _p: (i32, i32)) -> Hwnd {
        self.win(hwnd).and_then(|w| w.child_at).unwrap_or(hwnd)
    }
    fn map_vk(&self, vk: u32) -> u32 {
        vk & 0xff
    }
    fn post(&self, hwnd: Hwnd, message: u32, wp: usize, lp: isize) -> bool {
        let mut st = self.st.lock().unwrap();
        st.posts.push((hwnd, message, wp, lp));
        if message == 0x10 && st.auto_close_on_wm_close {
            if let Some(pid) = st.windows.iter().find(|(h, _)| *h == hwnd).map(|(_, w)| w.pid) {
                if let Some(dead) = st.procs.get(&pid) {
                    dead.store(true, Ordering::SeqCst);
                }
            }
        }
        true
    }
    fn print(&self, _hwnd: Hwnd, w: i32, h: i32) -> R<Vec<u8>> {
        let mut st = self.st.lock().unwrap();
        st.print_calls += 1;
        if st.fail_print {
            return le("Программа не смогла нарисовать окно");
        }
        let mut buf = vec![st.frame_fill; w as usize * h as usize * 4];
        for px in buf.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Ok(buf)
    }
    fn foreground(&self) -> Hwnd {
        self.st.lock().unwrap().foreground
    }
    fn activate(&self, hwnd: Hwnd) {
        let mut st = self.st.lock().unwrap();
        if st.allow_activate {
            st.foreground = hwnd;
        }
    }
    fn cursor(&self) -> Option<(i32, i32)> {
        Some(self.st.lock().unwrap().cursor)
    }
    fn set_cursor(&self, p: (i32, i32)) -> bool {
        let mut st = self.st.lock().unwrap();
        st.cursor = p;
        st.cursor_moves.push(p);
        true
    }
    fn send_input(&self, item: Input) -> bool {
        let mut st = self.st.lock().unwrap();
        if st.fail_send_key && matches!(item, Input::Key { .. }) {
            return false;
        }
        st.inputs.push(item);
        true
    }
    fn focus(&self, thread: u32) -> Hwnd {
        self.st
            .lock()
            .unwrap()
            .focus_by_thread
            .get(&thread)
            .copied()
            .unwrap_or(0)
    }
    fn open_thread(&self, thread: u32) -> isize {
        thread as isize
    }
    fn suspend(&self, handle: isize) {
        self.st.lock().unwrap().suspended.push(handle);
    }
    fn resume(&self, handle: isize) {
        self.st.lock().unwrap().resumed.push(handle);
    }
    fn close_handle(&self, _handle: isize) {}
    fn attach_input(&self, thread: u32, on: bool) -> bool {
        self.st.lock().unwrap().attached.push((thread, on));
        true
    }
    fn set_keys(&self, codes: &[u32], down: bool) {
        self.st.lock().unwrap().key_states.push((codes.to_vec(), down));
    }
}

fn decode_png(data: &[u8]) -> Vec<u8> {
    use std::io::Read;
    assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n");
    let mut pos = 8;
    let mut idat = vec![];
    while pos < data.len() {
        let n = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = &data[pos + 4..pos + 8];
        let body = &data[pos + 8..pos + 8 + n];
        let want_crc = u32::from_be_bytes(data[pos + 8 + n..pos + 12 + n].try_into().unwrap());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(body);
        assert_eq!(crc.sum(), want_crc);
        if kind == b"IDAT" {
            idat.extend_from_slice(body);
        }
        pos += 12 + n;
    }
    let mut z = flate2::read::ZlibDecoder::new(idat.as_slice());
    let mut out = vec![];
    z.read_to_end(&mut out).unwrap();
    out
}

/// test_hub_live.py::test_png_rgb_and_crc
#[test]
fn png_rgb_and_crc() {
    let raw = png(2, 1, b"\x01\x02\x03\x00\x04\x05\x06\xff");
    assert_eq!(decode_png(&raw), b"\x00\x03\x02\x01\x06\x05\x04");
}

/// test_live_screen.py::test_window_keys
#[test]
fn virtual_key_table() {
    assert_eq!(virtual_key("F5"), Some(116));
    assert_eq!(virtual_key("F1"), Some(112));
    assert_eq!(virtual_key("F12"), Some(123));
    assert_eq!(virtual_key("F0"), None);
    assert_eq!(virtual_key("F13"), None);
    assert_eq!(virtual_key("F01"), None);
    assert_eq!(virtual_key("Home"), Some(36));
    assert_eq!(virtual_key("s"), Some(83));
    assert_eq!(virtual_key("7"), Some(55));
    assert_eq!(virtual_key(" "), Some(32));
    assert_eq!(virtual_key("Esc"), Some(27));
    assert_eq!(virtual_key("Escape"), Some(27));
    assert_eq!(virtual_key("ж"), None);
    assert_eq!(virtual_key("Shift"), None);
}

/// test_hub_live.py::test_interface_event_names_are_accepted
#[test]
fn interface_event_names_normalized() {
    let out = normalize_events(&json!([
        {"type": "click", "x": 1, "y": 2, "button": "left"},
        {"type": "dblclick", "x": 1, "y": 2},
        {"type": "wheel", "x": 1, "y": 2, "dy": 120},
        {"type": "move", "x": 3, "y": 4},
        {"type": "down", "x": 5, "y": 6},
        {"type": "up", "x": 5, "y": 6}
    ]))
    .unwrap();
    let types: Vec<&str> = out
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        ["mouse_down", "mouse_up", "double_click", "wheel", "mouse_move", "mouse_down", "mouse_up"]
    );
    assert_eq!(out[3]["delta"], 120);
    assert!(normalize_events(&json!("bad")).is_err());
}

/// test_hub_live.py::test_window_ignores_winit_event_target
#[test]
fn window_ignores_service_classes_and_handles_iconic() {
    let sys = FakeSys::new();
    {
        let mut st = sys.st.lock().unwrap();
        let mut w1 = FakeWin::new(42, 1440, 900);
        w1.class = "Winit Thread Event Target".into();
        let mut w2 = FakeWin::new(42, 1200, 760);
        w2.class = "Window Class".into();
        let mut w3 = FakeWin::new(42, 1600, 900);
        w3.class = "MSCTFIME UI".into();
        let mut w4 = FakeWin::new(42, 1800, 900);
        w4.owner = 999;
        st.windows.extend([(1, w1), (2, w2), (3, w3), (4, w4)]);
    }
    assert_eq!(window(&*sys, 42), 2);
    // свёрнутое окно тоже находится и разворачивается при capture
    {
        let mut st = sys.st.lock().unwrap();
        st.windows.clear();
        let mut ic = FakeWin::new(55, 640, 480);
        ic.iconic = true;
        st.windows.push((10, ic));
    }
    assert_eq!(window(&*sys, 55), 10);
    let (w, h, raw) = capture(&*sys, 10).unwrap();
    assert_eq!((w, h, raw.len()), (640, 480, 640 * 480 * 4));
}

/// test_hub_live.py::test_auto_detects_browser_renderer_in_other_pid
#[test]
fn auto_detects_browser_renderer_in_other_pid() {
    let sys = FakeSys::new();
    {
        let mut st = sys.st.lock().unwrap();
        let mut host = FakeWin::new(10, 800, 600);
        host.class = "Host".into();
        host.children = vec![2];
        host.child_at = Some(2);
        let mut chrome = FakeWin::new(20, 800, 600);
        chrome.class = "Chrome_RenderWidgetHostHWND".into();
        let mut edit = FakeWin::new(30, 100, 30);
        edit.class = "EDIT".into();
        st.windows.extend([(1, host), (2, chrome), (3, edit)]);
    }
    assert_eq!(child_at(&*sys, 1, 20, 30).unwrap(), 2);
    assert_eq!(mode(&*sys, 1, "auto", Some(2)), "direct");
    assert_eq!(mode(&*sys, 1, "auto", None), "direct");
    assert_eq!(mode(&*sys, 1, "auto", Some(3)), "background");
    assert_eq!(mode(&*sys, 1, "background", Some(2)), "background");
    assert_eq!(mode(&*sys, 1, "direct", Some(3)), "direct");
}

/// test_hub_live.py::test_direct_native_unicode_mouse_and_restore
#[test]
fn direct_native_unicode_mouse_and_restore() {
    let sys = FakeSys::new();
    {
        let mut st = sys.st.lock().unwrap();
        st.metrics = [-1920, 0, 3840, 1080];
        st.cursor = (70, 80);
        let mut w = FakeWin::new(10, 800, 600);
        w.origin = (100, 50);
        st.windows.push((123, w));
    }
    let out = input(
        &*sys,
        123,
        &json!([
            {"type": "click", "x": 20, "y": 30},
            {"type": "text", "text": "😀"},
            {"type": "key", "key": "Enter"}
        ]),
        None,
        0,
        "direct",
        false,
        false,
    )
    .unwrap();
    assert_eq!(out.mode, "direct");
    let st = sys.st.lock().unwrap();
    assert_eq!(st.cursor_moves.last(), Some(&(70, 80)));
    let unicode_downs: Vec<u16> = st
        .inputs
        .iter()
        .filter_map(|i| match *i {
            Input::Key { scan, flags: 4, .. } => Some(scan),
            _ => None,
        })
        .collect();
    assert_eq!(unicode_downs, [0xd83d, 0xde00]);
    let mouse = st
        .inputs
        .iter()
        .find_map(|i| match *i {
            Input::Mouse { dx, dy, flags, .. } => Some((dx, dy, flags)),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        (mouse.0, mouse.1),
        (
            ((120.0f64 + 1920.0) * 65535.0 / 3839.0).round_ties_even() as i32,
            (80.0f64 * 65535.0 / 1079.0).round_ties_even() as i32
        )
    );
    assert_eq!(mouse.2 & 0xc001, 0xc001);
    assert!(st.inputs.contains(&Input::Key { vk: 13, scan: 0, flags: 0 }));
}

/// test_hub_live.py::test_direct_failure_restores_cursor_and_releases_button
#[test]
fn direct_failure_restores_cursor_and_releases_button() {
    let sys = FakeSys::new();
    {
        let mut st = sys.st.lock().unwrap();
        st.cursor = (9, 8);
        st.fail_send_key = true;
        st.windows.push((1, FakeWin::new(10, 800, 600)));
    }
    let err = input(
        &*sys,
        1,
        &json!([{"type": "mouse_down", "x": 20, "y": 30}, {"type": "text", "text": "x"}]),
        None,
        0,
        "direct",
        false,
        false,
    )
    .unwrap_err();
    assert!(matches!(err, LiveErr::Live(ref m) if m.contains("SendInput")), "{err:?}");
    let st = sys.st.lock().unwrap();
    assert!(st
        .inputs
        .iter()
        .any(|i| matches!(*i, Input::Mouse { flags: 4, .. })));
    assert_eq!(st.cursor_moves.last(), Some(&(9, 8)));
}

/// test_hub_live.py::test_direct_prevalidation_and_offscreen + лимит 6 окон
#[test]
fn direct_prevalidation_offscreen_and_six_window_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = put(tmp.path(), "app.exe");
    let exe_str = exe.to_string_lossy().into_owned();
    let sys = FakeSys::new();
    let mut mgr = LiveApps::new(tmp.path().join("state.json"), sys.clone(), false);
    let rows: Vec<Value> = (0..7)
        .map(|i| {
            json!({"id": format!("app{i}"), "title": format!("App {i}"), "kind": "external",
                "installed": true, "path": exe_str, "gui": exe_str, "bridge": false, "note": ""})
        })
        .collect();
    let hooks = Hooks {
        blocked: &|| false,
        audit: &|_, _| {},
        budget: &|| Ok(()),
        catalog: &|| rows.clone(),
        sources: &|| rows.clone(),
    };
    let w0 = mgr
        .open(&hooks, &json!({"app": "app0", "offscreen": true, "input_mode": "background"}))
        .unwrap();
    let id0 = py_str(&w0["id"]);
    mgr.windows[0].requested_mode = "direct".into();
    for bad in [
        json!([{"type": "click", "x": -1, "y": 0}]),
        json!([{"type": "click", "x": 20, "y": 20}, {"type": "text", "text": null}]),
        json!([{"type": "text", "text": "x"}]),
    ] {
        assert!(mgr.input(&hooks, Some(&json!(id0)), Some(&bad)).is_err(), "{bad}");
    }
    assert!(sys.st.lock().unwrap().inputs.is_empty());

    for i in 1..6 {
        mgr.open(&hooks, &json!({"app": format!("app{i}")})).unwrap();
    }
    assert_eq!(mgr.len(), 6);
    let err = mgr.open(&hooks, &json!({"app": "app6"})).unwrap_err();
    assert!(matches!(err, LiveErr::Live(ref m) if m.contains("шести")), "{err:?}");
    mgr.close_all(&hooks);
    assert_eq!(mgr.len(), 0);
}

/// test_hub_live.py::test_mouse_drag_wheel_double_and_keyboard_messages
#[test]
fn mouse_drag_wheel_double_and_keyboard_messages() {
    let sys = FakeSys::new();
    {
        let mut st = sys.st.lock().unwrap();
        st.windows.push((10, FakeWin::new(42, 320, 200)));
    }
    let first = input(
        &*sys,
        10,
        &json!([{"type": "mouse_down", "x": 20, "y": 20}]),
        None,
        0,
        "background",
        true,
        false,
    )
    .unwrap();
    assert_eq!(first.buttons, 1);
    let second = input(
        &*sys,
        10,
        &json!([
            {"type": "mouse_move", "x": 30, "y": 30},
            {"type": "mouse_up", "x": 30, "y": 30},
            {"type": "double_click", "x": 30, "y": 30},
            {"type": "wheel", "x": 30, "y": 30, "delta": -120},
            {"type": "text", "text": "😀"},
            {"type": "key", "key": "Enter"},
            {"type": "key", "key": "Tab"},
            {"type": "key", "key": "Esc"},
            {"type": "key", "key": "ArrowLeft"},
            {"type": "key", "key": "ArrowRight"},
            {"type": "key", "key": "ArrowUp"},
            {"type": "key", "key": "ArrowDown"},
            {"type": "key", "key": "Delete"},
            {"type": "key", "key": "Backspace"},
            {"type": "key", "key": "z", "ctrl": true}
        ]),
        Some(first.target),
        first.buttons,
        "background",
        true,
        false,
    )
    .unwrap();
    assert_eq!(second.buttons, 0);
    let posts = sys.st.lock().unwrap().posts.clone();
    // Перетаскивание сохраняет нажатую кнопку между запросами.
    assert_eq!((posts[1].1, posts[1].2), (0x200, 1));
    assert_eq!(
        posts[3..7].iter().map(|p| p.1).collect::<Vec<_>>(),
        [0x201, 0x202, 0x203, 0x202]
    );
    assert_eq!(
        (posts[7].1, posts[7].2),
        (0x20a, (((-120i64 & 0xffff) as u32) << 16) as usize)
    );
    let chars: Vec<usize> = posts
        .iter()
        .filter(|p| p.1 == 0x102)
        .map(|p| p.2)
        .collect();
    assert_eq!(chars, [0xd83d, 0xde00]);
    let tail: Vec<(u32, usize)> = posts[posts.len() - 4..]
        .iter()
        .map(|p| (p.1, p.2))
        .collect();
    assert_eq!(tail, [(0x100, 17), (0x100, 90), (0x101, 90), (0x101, 17)]);
    assert_eq!((posts.last().unwrap().3 as u64) & (3 << 30), 3 << 30);
}

/// Ввод на скрытом рабочем столе: фокусное дочернее окно, SuspendThread/ResumeThread вокруг VK_PACKET,
/// AttachThreadInput + SetKeyboardState для сочетаний клавиш.
#[test]
fn hidden_input_focus_suspend_and_modifiers() {
    let sys = FakeSys::new();
    {
        let mut st = sys.st.lock().unwrap();
        let root = FakeWin::new(77, 400, 300);
        let tid = root.thread;
        let edit = FakeWin::new(77, 200, 100);
        st.windows.extend([(10, root), (11, edit)]);
        st.focus_by_thread.insert(tid, 11);
    }
    let out = input(
        &*sys,
        10,
        &json!([
            {"type": "click", "x": 20, "y": 20},
            {"type": "text", "text": "А\nБ"},
            {"type": "key", "key": "s", "ctrl": true}
        ]),
        None,
        0,
        "background",
        false,
        true,
    )
    .unwrap();
    assert_eq!(out.mode, "hidden");
    let st = sys.st.lock().unwrap();
    assert_eq!(st.suspended.len(), 2);
    assert_eq!(st.resumed.len(), 2);
    // текст и сочетание ушли в фокусный EDIT (hwnd=11)
    assert!(st.posts.iter().any(|p| p.0 == 11 && p.1 == 0x102 && p.2 == 'А' as usize));
    assert!(st.posts.iter().any(|p| p.0 == 11 && p.1 == 0x100 && p.2 == 13)); // Enter за \n
    assert!(st.posts.iter().any(|p| p.0 == 11 && p.1 == 0x102 && p.2 == 'Б' as usize));
    assert_eq!(st.attached, [(771, true), (771, false)]);
    assert_eq!(st.key_states, [(vec![17], true), (vec![17], false)]);
}

/// test_hub_live.py::test_catalog_no_bridge_and_external
#[test]
fn catalog_no_bridge_and_external() {
    let tmp = tempfile::tempdir().unwrap();
    let pf = tmp.path().join("pf");
    put(&pf.join("ArtCraft").join("MailCraft"), "mailcraft-cli.exe");
    put(&pf.join("ArtCraft").join("GridCraft"), "gridcraft-cli.exe");
    let host = FakeHost::new(vec![pf]);
    let rows = catalog(&host, tmp.path(), &crate::toolbox::package().programs);
    let by_id: HashMap<String, Value> = rows
        .into_iter()
        .map(|r| (py_str(&r["id"]), r))
        .collect();
    for name in ["mailcraft", "craft-anything"] {
        assert_eq!(by_id[name]["bridge"], false);
        assert!(py_str(&by_id[name]["note"]).contains("отдельной копией"));
    }
    assert_eq!(by_id["gridcraft"]["bridge"], true);
    assert!(by_id.contains_key("vscode") && by_id.contains_key("ffmpeg"));
}

/// Полный жизненный цикл LiveApps на подставной системе: open (мост + токен gridcraft + state.json),
/// ограничение 25 кадр/с и кэш хэша, resize, валидация, предел 6 окон, kill-switch, close pending/force.
#[test]
fn manager_lifecycle_limits_cache_and_halt() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = put(tmp.path(), "gridcraft.exe");
    let exe_str = exe.to_string_lossy().into_owned();
    let state_file = tmp.path().join("live").join("state.json");
    let sys = FakeSys::new();
    let mut mgr = LiveApps::new(state_file.clone(), sys.clone(), false);

    let blocked = AtomicBool::new(false);
    let audits: Mutex<Vec<(String, String)>> = Mutex::new(vec![]);
    let rows = vec![
        json!({"id": "gridcraft", "title": "GridCraft", "kind": "craft", "installed": true,
            "path": exe_str, "gui": exe_str, "bridge": true, "note": "ИИ подключается к открытому окну"}),
        json!({"id": "vscode", "title": "VS Code", "kind": "vscode", "installed": true,
            "path": exe_str, "gui": exe_str, "bridge": false, "note": "Управление окном без моста ИИ"}),
    ];
    let hooks = Hooks {
        blocked: &|| blocked.load(Ordering::SeqCst),
        audit: &|a, d| audits.lock().unwrap().push((a.into(), d.into())),
        budget: &|| Ok(()),
        catalog: &|| rows.clone(),
        sources: &|| rows.clone(),
    };

    // Проверки параметров до запуска
    assert!(mgr.open(&hooks, &json!({"app": "gridcraft", "width": true})).is_err());
    assert!(mgr
        .open(&hooks, &json!({"app": "gridcraft", "offscreen": true, "input_mode": "direct"}))
        .unwrap_err()
        .class()
        == "LiveError");
    assert_eq!(mgr.len(), 0);

    // Открытие окна GridCraft с мостом: порт, файл токена, GRIDCRAFT_CONTROL_TOKEN в окружении
    let opened = mgr
        .open(&hooks, &json!({"app": "gridcraft", "width": 320, "height": 200, "offscreen": true}))
        .unwrap();
    let id = py_str(&opened["id"]);
    assert_eq!(opened["app"], "gridcraft");
    assert_eq!(opened["offscreen"], true);
    assert_eq!(opened["hidden"], false);
    assert!(opened["port"].as_u64().is_some());

    // Проверка окружения дочернего процесса и формата ~/.blackfox/live/state.json (совместимо с live_bridge)
    {
        let st = sys.st.lock().unwrap();
        let (argv, env, hidden) = &st.spawned[0];
        assert!(!hidden);
        assert!(argv.iter().any(|a| a == "--control"));
        assert!(env.iter().any(|(k, v)| k == "GRIDCRAFT_CONTROL_TOKEN" && !v.is_empty()));
        assert!(!argv.iter().any(|a| a == "--control-token-file"));
    }
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(saved["owner_pid"], 777);
    assert_eq!(saved["owner_start"], 100_000);
    assert_eq!(saved["windows"][0]["id"], id);
    let token_path = saved["windows"][0]["token_file"].as_str().unwrap().to_string();
    assert!(Path::new(&token_path).is_file());

    // Повторное открытие той же программы запрещено
    assert!(mgr.open(&hooks, &json!({"app": "gridcraft"})).is_err());

    // Кадры: ограничение 25 кадр/с и повторное использование кэша PNG
    let first = mgr.frame(Some(&json!(id)), None).unwrap();
    assert_eq!(first["changed"], true);
    assert_eq!(first["w"], 320);
    assert_eq!(first["h"], 200);
    assert!(!decode_png(&base64::engine::general_purpose::STANDARD.decode(first["png_b64"].as_str().unwrap()).unwrap()).is_empty());
    for _ in 0..10 {
        let same = mgr.frame(Some(&json!(id)), Some(&first["seq"])).unwrap();
        assert_eq!(same["changed"], false);
        assert!(same["png_b64"].is_null());
    }
    assert_eq!(sys.st.lock().unwrap().print_calls, 1);
    sys.st.lock().unwrap().now += 0.1;
    let same_hash = mgr.frame(Some(&json!(id)), Some(&first["seq"])).unwrap();
    assert_eq!(same_hash["changed"], false);
    assert_eq!(sys.st.lock().unwrap().print_calls, 2);
    // Новое содержимое меняет seq
    sys.st.lock().unwrap().frame_fill = 9;
    sys.st.lock().unwrap().now += 0.1;
    let next = mgr.frame(Some(&json!(id)), Some(&first["seq"])).unwrap();
    assert_eq!(next["changed"], true);
    assert_eq!(next["seq"], 2);

    // Неверные события ввода отклоняются до отправки сообщений
    let before_posts = sys.st.lock().unwrap().posts.len();
    for bad in [
        json!([]),
        json!([null]),
        json!([{"type": "key", "key": []}]),
        json!([{"type": "mouse_down", "x": -1, "y": 0}]),
        json!([{"type": "text", "text": "a".repeat(9000)}]),
        json!([{"type": "wheel", "x": 0, "y": 0, "delta": 9999}]),
        json!([{"type": "key", "key": "a"}]),
    ] {
        assert!(mgr.input(&hooks, Some(&json!(id)), Some(&bad)).is_err(), "{bad}");
    }
    assert_eq!(sys.st.lock().unwrap().posts.len(), before_posts);

    // Resize перезаписывает state.json (проверка замены существующего файла на Windows)
    let resized = mgr
        .resize(&hooks, &json!({"id": id, "width": 400, "height": 300, "offscreen": true}))
        .unwrap();
    assert_eq!(resized["id"], id);
    let after_resize = mgr.frame(Some(&json!(id)), None).unwrap();
    assert_eq!((after_resize["w"].as_i64(), after_resize["h"].as_i64()), (Some(400), Some(300)));

    // Скрытый режим для VS Code: добавляет --disable-gpu, запускается на скрытом столе
    let vs = mgr
        .open(&hooks, &json!({"app": "code", "hidden": true, "width": 320, "height": 200}))
        .unwrap();
    assert_eq!(vs["app"], "vscode");
    assert_eq!(vs["hidden"], true);
    assert_eq!(vs["input_mode"], "hidden");
    assert_eq!(vs["offscreen"], false);
    assert!(sys.st.lock().unwrap().desktop_calls > 0);
    assert!(sys.st.lock().unwrap().spawned[1].0.iter().any(|a| a == "--disable-gpu"));

    // Kill-switch останавливает open / input / resize
    blocked.store(true, Ordering::SeqCst);
    assert!(mgr.open(&hooks, &json!({"app": "gridcraft"})).is_err());
    assert!(mgr.input(&hooks, Some(&json!(id)), Some(&json!([{"type": "text", "text": "x"}]))).is_err());
    assert!(mgr.resize(&hooks, &json!({"id": id, "width": 320, "height": 200})).is_err());
    blocked.store(false, Ordering::SeqCst);

    // Если программа не закрылась по WM_CLOSE — pending=true, при force=true снимается по дескриптору
    sys.st.lock().unwrap().auto_close_on_wm_close = false;
    let pending = mgr.close(&hooks, Some(&json!(id)), false).unwrap();
    assert_eq!(pending["pending"], true);
    assert_eq!(mgr.len(), 2);
    let forced = mgr.close(&hooks, Some(&json!(id)), true).unwrap();
    assert_eq!(forced, json!({}));
    assert!(!Path::new(&token_path).exists());
    assert_eq!(mgr.len(), 1);

    // close_all закрывает оставшееся окно
    sys.st.lock().unwrap().auto_close_on_wm_close = true;
    mgr.close_all(&hooks);
    assert_eq!(mgr.len(), 0);
    assert!(mgr.close(&hooks, Some(&json!("777")), false).is_err());
}

/// Ошибка открытия в скрытом режиме получает подсказку про видимый режим.
#[test]
fn hidden_open_error_gives_visible_hint() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = put(tmp.path(), "app.exe");
    let exe_str = exe.to_string_lossy().into_owned();
    let sys = FakeSys::new();
    sys.st.lock().unwrap().connect_ok = false; // канал моста не поднимется -> LiveError
    let mut mgr = LiveApps::new(tmp.path().join("state.json"), sys, true);
    let rows = vec![json!({"id": "cadcraft", "title": "CADCraft", "kind": "craft", "installed": true,
        "path": exe_str, "gui": exe_str, "bridge": true, "note": ""})];
    let hooks = Hooks {
        blocked: &|| false,
        audit: &|_, _| {},
        budget: &|| Ok(()),
        catalog: &|| rows.clone(),
        sources: &|| rows.clone(),
    };
    let err = mgr.open(&hooks, &json!({"app": "cadcraft", "hidden": true})).unwrap_err();
    match err {
        LiveErr::Live(msg) => assert!(msg.contains("Открывать окна видимыми на ПК хаба"), "{msg}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(mgr.len(), 0);
}

/// HTTP-слой `/api/toolbox` (без запуска реальных окон): права, step-up (один раз за сессию и отзыв),
/// kill-switch, действия `apps`, `app_open`, `registry` супер-админа и `live_*`.
#[test]
fn toolbox_http_gates_apps_registry_and_live() {
    use crate::http::Req;

    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let app = App::new(
        tmp.path().to_path_buf(),
        tmp.path().join("web"),
        data,
        19299,
    )
    .unwrap();
    app.update_settings(&json!({"security": {"enabled": true, "killswitch": {"active": false}}}))
        .unwrap();
    {
        let mut s = app.sec();
        for role in ["super_admin", "admin", "user"] {
            s.set_password_record(role, Some(json!({"algo": "pbkdf2", "salt": "aa", "hash": "bb", "iter": 1})))
                .unwrap();
        }
    }
    let make_tok = |role: &str, cid: &str, stepup: bool| {
        let mut s = app.sec();
        let tok = s
            .create_session(role, "127.0.0.1", role, "test", 12.0, cid, "", "", None)
            .unwrap();
        if stepup {
            s.set_stepup(&tok, 300);
        }
        tok
    };
    let seq = AtomicU32::new(1);
    let call = |tok: &str, body: Value| -> (u16, Value) {
        let raw = serde_json::to_vec(&body).unwrap();
        let mut req = Req::new(
            "POST",
            "/api/toolbox",
            vec![
                ("Host".into(), "127.0.0.1".into()),
                ("X-BF-Auth".into(), tok.into()),
                ("X-BF-Client-Id".into(), format!("cid-{}", seq.fetch_add(1, Ordering::Relaxed))),
                ("Content-Type".into(), "application/json".into()),
                ("Content-Length".into(), raw.len().to_string()),
            ],
            "127.0.0.1".into(),
            false,
        );
        req.body = raw;
        let resp = crate::handler::handle(&app, &req);
        let v: Value = serde_json::from_slice(&resp.body).unwrap_or(json!({}));
        (resp.status, v)
    };

    let t_user = make_tok("user", "u1", false);
    let t_admin = make_tok("admin", "a1", false);
    let t_super = make_tok("super_admin", "s1", false);
    let t_super2 = make_tok("super_admin", "s2", false);

    // 1) apps: 403 user/admin, 200 super_admin (без запуска программ)
    for tok in [&t_user, &t_admin] {
        let (st, r) = call(tok, json!({"action": "apps"}));
        assert_eq!(st, 403);
        assert_eq!(r["ok"], false);
    }
    let (st, r) = call(&t_super, json!({"action": "apps"}));
    assert_eq!(st, 200, "{r}");
    assert_eq!(r["ok"], true);
    assert!(r["apps"].as_array().is_some_and(|a| !a.is_empty()));

    // 2) app_open: права, step-up, валидация id и отказ на несуществующей программе
    for tok in [&t_user, &t_admin] {
        let (st, _) = call(tok, json!({"action": "app_open", "app": "nope"}));
        assert_eq!(st, 403);
    }
    let (st, r) = call(&t_super, json!({"action": "app_open", "app": "nope"}));
    assert_eq!(st, 403);
    assert_eq!(r["error"], "stepup_required");

    // 3) registry: user -> только tools; admin -> +program:*; super_admin -> +desktop:* и webapps
    let (st, ru) = call(&t_user, json!({"action": "registry"}));
    assert_eq!(st, 200);
    assert!(ru["entries"].as_array().unwrap().iter().all(|e| e["kind"] == "tool"));
    let (st, ra) = call(&t_admin, json!({"action": "registry"}));
    assert_eq!(st, 200);
    assert!(ra["entries"].as_array().unwrap().iter().any(|e| e["kind"] == "program"));
    assert!(!ra["entries"].as_array().unwrap().iter().any(|e| e["kind"] == "desktop"));
    let (st, rs) = call(&t_super, json!({"action": "registry"}));
    assert_eq!(st, 200, "{rs}");
    let entries = rs["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["kind"] == "desktop" && py_str(&e["id"]).starts_with("desktop:")));
    assert!(entries.iter().any(|e| e["kind"] == "webapp"));
    let (st, rq) = call(&t_super, json!({"action": "registry", "query": "vscode"}));
    assert_eq!(st, 200);
    assert!(rq["entries"].as_array().unwrap().iter().any(|e| e["id"] == "desktop:vscode"));

    // 4) live_*: роли user/admin -> 403
    for act in ["live_list", "live_open", "live_frame", "live_input", "live_resize", "live_close"] {
        for tok in [&t_user, &t_admin] {
            let (st, r) = call(tok, json!({"action": act, "id": "x", "app": "nope"}));
            assert_eq!(st, 403, "{act}");
            assert_eq!(r["ok"], false);
        }
    }

    // 5) live_list (+ platform=true) и live_unknown
    let (st, rl) = call(&t_super, json!({"action": "live_list", "platform": true}));
    assert_eq!(st, 200, "{rl}");
    assert_eq!(rl["ok"], true);
    assert!(rl["windows"].is_array() && rl["apps"].is_array() && rl["budget"].is_object() && rl["webapps"].is_array());
    let (st, _) = call(&t_super, json!({"action": "live_unknown"}));
    assert_eq!(st, 400);

    // 6) step-up на live_open/live_input запоминается один раз на сессию (до отзыва)
    let (st, r) = call(&t_super, json!({"action": "live_open", "app": "no_such_app"}));
    assert_eq!(st, 403);
    assert_eq!(r["error"], "stepup_required");
    app.sec().set_stepup(&t_super, 300);
    // Запрос проходит require_super, запоминает сессию и отвечает 400 (нет программы) — реальные окна не открываются
    let (st, r) = call(&t_super, json!({"action": "live_open", "app": "no_such_app"}));
    assert_eq!(st, 400, "{r}");
    // Сбрасываем step-up: для этой же сессии live_input всё равно проходит require_super (ошибка 400 по пустому events)
    app.sec().set_stepup(&t_super, -1);
    let (st, r) = call(&t_super, json!({"action": "live_input", "id": "x", "events": []}));
    assert_eq!(st, 400, "{r}");
    assert_ne!(r["error"], "stepup_required");
    // Другая сессия супер-админа всё ещё требует повторный пароль
    let (st, r) = call(&t_super2, json!({"action": "live_open", "app": "no_such_app"}));
    assert_eq!(st, 403);
    assert_eq!(r["error"], "stepup_required");
    // После отзыва сессии вход закрыт (401/403)
    app.sec().revoke(&t_super);
    let (st, _) = call(&t_super, json!({"action": "live_open", "app": "no_such_app"}));
    assert!(st == 401 || st == 403, "{st}");

    // 7) kill-switch: app_open/live_open/live_input/live_resize/live_frame -> 423, apps/live_list/live_close -> 200
    app.sec().set_stepup(&t_super2, 300);
    app.update_settings(&json!({"security": {"killswitch": {"active": true, "reason": "тест"}}}))
        .unwrap();
    for body in [
        json!({"action": "app_open", "app": "nope"}),
        json!({"action": "live_open", "app": "nope"}),
        json!({"action": "live_input", "id": "x", "events": []}),
        json!({"action": "live_resize", "id": "x", "width": 320, "height": 200}),
        json!({"action": "live_frame", "id": "x"}),
    ] {
        let (st, r) = call(&t_super2, body.clone());
        assert_eq!(st, 423, "{body} -> {r}");
        assert_eq!(r["error"], "halted");
    }
    assert_eq!(call(&t_super2, json!({"action": "apps"})).0, 200);
    assert_eq!(call(&t_super2, json!({"action": "live_list"})).0, 200);
    assert_eq!(call(&t_super2, json!({"action": "live_close", "id": "x"})).0, 200);
    // app_open после снятия kill-switch доходит до open_app (400 на неизвестной программе, 400 на битом id)
    app.update_settings(&json!({"security": {"killswitch": {"active": false}}}))
        .unwrap();
    assert_eq!(call(&t_super2, json!({"action": "app_open", "app": "../x"})).0, 400);
    let (st, r) = call(&t_super2, json!({"action": "app_open", "app": "nope"}));
    assert_eq!(st, 400);
    assert!(py_str(&r["error"]).contains("Нет программы"));
}
