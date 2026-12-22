//! Живые окна только собственных дочерних процессов хаба (hub_live.py) и действия `live_*` пакета
//! «Инструменты» (hub_parts/31_toolbox.py `_toolbox_live_action`, `_LIVE_SESSIONS`).
//!
//! События: {type: mouse_down|mouse_up|double_click|mouse_move|wheel, x, y, button: left|right|middle, delta};
//! {type: text, text}; {type: key, key, ctrl, shift, alt, down}. Размеры и координаты — пиксели клиентской
//! области.
//!
//! Раскладка: `Sys` — по одному вызову Win32 на метод (настоящий — hub_live_win.rs, в тестах подставной);
//! свободные функции `window`, `capture`, `resize`, `mode`, `input`, `direct_input`, `hidden_input` — класс
//! `Win32` из Python; `LiveApps` — одноимённый менеджер; `api_action` — часть `_toolbox_live_action` после
//! проверок прав, kill-switch и danger_gate.
//!
//! Формат `~/.blackfox/live/state.json` (и чтение `live_bridge`) совпадает с Python, чтобы отдельный процесс
//! коннектора apps (`apps_mcp.py`) подключался к открытым хабом живым окнам.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine;
use serde_json::{json, Value};
use sha2::Digest;

use crate::api::Ctx;
use crate::app::App;
use crate::http::Resp;
use crate::pc_apps::{self, AppErr, Host};
use crate::util::{py_str, truthy};

#[cfg(windows)]
#[path = "hub_live_win.rs"]
mod win;

pub type Hwnd = isize;

/// `LiveError` (текст — человеку) или другое исключение Python (в ответе общий текст, в журнале имя класса).
#[derive(Debug, Clone, PartialEq)]
pub enum LiveErr {
    Live(String),
    Other(&'static str),
}

pub type R<T> = Result<T, LiveErr>;

pub fn le<T>(text: impl Into<String>) -> R<T> {
    Err(LiveErr::Live(text.into()))
}

impl LiveErr {
    fn class(&self) -> &'static str {
        match self {
            LiveErr::Live(_) => "LiveError",
            LiveErr::Other(name) => name,
        }
    }
}

/// Один элемент `SendInput`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    Mouse { dx: i32, dy: i32, data: u32, flags: u32 },
    Key { vk: u16, scan: u16, flags: u32 },
}

/// Собственный дочерний процесс (`subprocess.Popen` или `HiddenProcess`): только по дескриптору, не по имени.
pub trait Proc: Send {
    fn pid(&self) -> u32;
    fn poll(&mut self) -> Option<i64>;
    fn terminate(&mut self);
}

/// Всё, что трогает Windows. Координаты одного вызова — физические пиксели (`dpi_enter`/`dpi_leave`).
pub trait Sys: Send + Sync {
    fn now(&self) -> f64;
    fn sleep(&self, seconds: f64);
    fn own_pid(&self) -> u32 {
        std::process::id()
    }
    /// Время создания живого процесса (`Win32.identity`); None — процесса нет.
    fn identity(&self, pid: u32) -> Option<u64>;
    /// Запуск программы окна; `hidden` — на скрытом рабочем столе.
    fn spawn(&self, argv: &[String], env: &[(String, String)], hidden: bool) -> R<Box<dyn Proc>>;
    /// Выполнить в потоке скрытого рабочего стола (`HiddenDesktop.run`).
    fn on_desktop(&self, job: Box<dyn FnOnce() + Send>) -> R<()> {
        job();
        Ok(())
    }
    fn connect(&self, port: u16) -> bool {
        std::net::TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            std::time::Duration::from_millis(100),
        )
        .is_ok()
    }
    fn dpi_enter(&self) -> isize {
        0
    }
    fn dpi_leave(&self, _previous: isize) {}

    fn pid(&self, hwnd: Hwnd) -> u32;
    fn thread(&self, hwnd: Hwnd) -> u32;
    fn top_windows(&self) -> Vec<Hwnd>;
    fn children(&self, hwnd: Hwnd) -> Vec<Hwnd>;
    fn visible(&self, hwnd: Hwnd) -> bool;
    fn iconic(&self, hwnd: Hwnd) -> bool;
    /// `GetWindow(hwnd, GW_OWNER)`.
    fn owner(&self, hwnd: Hwnd) -> Hwnd;
    fn class_name(&self, hwnd: Hwnd) -> String;
    /// Размер клиентской области (right, bottom).
    fn client_rect(&self, hwnd: Hwnd) -> Option<(i32, i32)>;
    /// left, top, right, bottom.
    fn window_rect(&self, hwnd: Hwnd) -> Option<[i32; 4]>;
    fn show(&self, hwnd: Hwnd, command: i32);
    /// `SetWindowPos(…, SWP_NOZORDER | SWP_NOACTIVATE)`.
    fn set_pos(&self, hwnd: Hwnd, x: i32, y: i32, w: i32, h: i32) -> bool;
    fn metric(&self, n: i32) -> i32;
    fn client_to_screen(&self, hwnd: Hwnd, p: (i32, i32)) -> Option<(i32, i32)>;
    fn screen_to_client(&self, hwnd: Hwnd, p: (i32, i32)) -> (i32, i32);
    /// `ChildWindowFromPointEx(hwnd, p, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT)`.
    fn child_from_point(&self, hwnd: Hwnd, p: (i32, i32)) -> Hwnd;
    fn map_vk(&self, vk: u32) -> u32;
    fn post(&self, hwnd: Hwnd, message: u32, wp: usize, lp: isize) -> bool;
    /// Пиксели клиентской области `PrintWindow`: BGRA, сверху вниз.
    fn print(&self, hwnd: Hwnd, w: i32, h: i32) -> R<Vec<u8>>;

    fn foreground(&self) -> Hwnd;
    /// Попытка вывести окно вперёд (`Win32.foreground` без итоговой проверки).
    fn activate(&self, hwnd: Hwnd);
    fn cursor(&self) -> Option<(i32, i32)>;
    fn set_cursor(&self, p: (i32, i32)) -> bool;
    fn send_input(&self, item: Input) -> bool;

    /// Окно с фокусом ввода в потоке (`GetGUIThreadInfo.hwndFocus`), 0 — нет.
    fn focus(&self, thread: u32) -> Hwnd;
    fn open_thread(&self, thread: u32) -> isize;
    fn suspend(&self, handle: isize);
    fn resume(&self, handle: isize);
    fn close_handle(&self, handle: isize);
    fn attach_input(&self, thread: u32, on: bool) -> bool;
    /// Состояние Ctrl/Shift/Alt в очереди ввода (`Win32._keys`).
    fn set_keys(&self, codes: &[u32], down: bool);
}

/// Настоящая система: `Win32()`; не Windows — понятная ошибка.
pub fn native() -> R<Arc<dyn Sys>> {
    #[cfg(windows)]
    {
        Ok(Arc::new(win::Native::new()))
    }
    #[cfg(not(windows))]
    {
        le("Живые окна доступны только на Windows")
    }
}

// ---- клавиши и события -------------------------------------------------------------------------------------------

const EXTENDED: [u32; 10] = [33, 34, 35, 36, 37, 38, 39, 40, 45, 46];
const MODIFIERS: [(&str, u32); 3] = [("ctrl", 17), ("shift", 16), ("alt", 18)];
/// (нажатие, отпускание, двойной щелчок, маска) для left, right, middle.
const BUTTONS: [(u32, u32, u32, u32); 3] = [
    (0x201, 0x202, 0x203, 1),
    (0x204, 0x205, 0x206, 2),
    (0x207, 0x208, 0x209, 16),
];
/// Флаги SendInput (нажатие, отпускание) для left, right, middle.
const DIRECT_BUTTONS: [(u32, u32); 3] = [(2, 4), (8, 16), (32, 64)];

fn named_key(name: &str) -> Option<u32> {
    Some(match name {
        "Enter" => 13,
        "Tab" => 9,
        "Esc" | "Escape" => 27,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Delete" => 46,
        "Backspace" => 8,
        "Home" => 36,
        "End" => 35,
        "PageUp" => 33,
        "PageDown" => 34,
        "Insert" => 45,
        " " => 32,
        _ => {
            let n: u32 = name.strip_prefix('F')?.parse().ok()?;
            if !(1..=12).contains(&n) || name != format!("F{n}") {
                return None;
            }
            111 + n
        }
    })
}

/// `virtual_key(name)`: код клавиши Windows — из таблицы, буква или цифра; остальное — None.
pub fn virtual_key(name: &str) -> Option<u32> {
    if let Some(vk) = named_key(name) {
        return Some(vk);
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase() as u32),
        _ => None,
    }
}

/// `normalize_events(events)`: названия событий интерфейса (down, up, move, click, dblclick, wheel с dy) ->
/// внутренние; click = нажатие + отпускание.
pub fn normalize_events(events: &Value) -> R<Vec<Value>> {
    let Some(list) = events.as_array() else {
        return le("События ввода — список");
    };
    let mut out = vec![];
    for e in list {
        let Some(obj) = e.as_object() else {
            out.push(e.clone());
            continue;
        };
        let mut e = obj.clone();
        let kind = e.get("type").and_then(Value::as_str).map(String::from);
        if kind.as_deref() == Some("wheel") && !e.contains_key("delta") {
            if let Some(dy) = e.shift_remove("dy") {
                e.insert("delta".into(), dy);
            }
        }
        match kind.as_deref() {
            Some("click") => {
                for name in ["mouse_down", "mouse_up"] {
                    let mut part = e.clone();
                    part.insert("type".into(), json!(name));
                    out.push(Value::Object(part));
                }
                continue;
            }
            Some("down") => e.insert("type".into(), json!("mouse_down")),
            Some("up") => e.insert("type".into(), json!("mouse_up")),
            Some("move") => e.insert("type".into(), json!("mouse_move")),
            Some("dblclick") => e.insert("type".into(), json!("double_click")),
            _ => None,
        };
        out.push(Value::Object(e));
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mk {
    Down,
    Up,
    Double,
    Move,
    Wheel,
}

/// Проверенное событие ввода.
#[derive(Clone, Debug, PartialEq)]
enum Ev {
    Mouse { kind: Mk, x: i32, y: i32, button: usize, delta: i64 },
    Text(String),
    Key { vk: u32, mods: Vec<u32>, down: Option<bool> },
}

fn strict_int(v: Option<&Value>) -> Option<i64> {
    v.filter(|x| x.is_i64() || x.is_u64()).and_then(Value::as_i64)
}

/// Проверка всей пачки до первого сообщения (начало `Win32.input`).
fn check_events(events: &[Value], rect: (i32, i32)) -> R<Vec<Ev>> {
    let mut out = vec![];
    let mut typed = 0usize;
    for e in events {
        let Some(e) = e.as_object() else {
            return le("Событие должно быть объектом");
        };
        let kind = match e.get("type").and_then(Value::as_str) {
            Some("mouse_down") => Some(Mk::Down),
            Some("mouse_up") => Some(Mk::Up),
            Some("double_click") => Some(Mk::Double),
            Some("mouse_move") => Some(Mk::Move),
            Some("wheel") => Some(Mk::Wheel),
            _ => None,
        };
        if let Some(kind) = kind {
            let (x, y) = match (strict_int(e.get("x")), strict_int(e.get("y"))) {
                (Some(x), Some(y))
                    if (0..rect.0 as i64).contains(&x) && (0..rect.1 as i64).contains(&y) =>
                {
                    (x as i32, y as i32)
                }
                _ => return le("Координаты должны быть внутри кадра"),
            };
            let button = match e.get("button") {
                None => 0,
                Some(Value::String(s)) if s == "left" => 0,
                Some(Value::String(s)) if s == "right" => 1,
                Some(Value::String(s)) if s == "middle" => 2,
                Some(_) => return le("Неизвестная кнопка мыши"),
            };
            let delta = strict_int(e.get("delta"));
            if kind == Mk::Wheel && !delta.is_some_and(|d| (-1200..=1200).contains(&d)) {
                return le("Прокрутка должна быть от −1200 до 1200");
            }
            out.push(Ev::Mouse {
                kind,
                x,
                y,
                button,
                delta: delta.unwrap_or(0),
            });
            continue;
        }
        match e.get("type").and_then(Value::as_str) {
            Some("text") => {
                let Some(text) = e
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|t| t.chars().count() <= 4096)
                else {
                    return le("Текст должен быть строкой до 4096 знаков");
                };
                typed += text.chars().count();
                out.push(Ev::Text(text.to_string()));
            }
            Some("key") => {
                let on = |name: &str| e.get(name) == Some(&Value::Bool(true));
                // Буквы и цифры — только в сочетании; сами по себе они передаются как текст.
                let vk = e
                    .get("key")
                    .and_then(Value::as_str)
                    .and_then(|k| Some((k, virtual_key(k)?)))
                    .filter(|(k, _)| named_key(k).is_some() || on("ctrl") || on("alt"))
                    .map(|(_, vk)| vk);
                let Some(vk) = vk else {
                    return le("Эта клавиша не поддерживается");
                };
                if ["down", "ctrl", "shift", "alt"]
                    .iter()
                    .any(|n| e.get(*n).is_some_and(|v| !v.is_boolean()))
                {
                    return le("down, ctrl, shift и alt должны быть логическими значениями");
                }
                out.push(Ev::Key {
                    vk,
                    mods: MODIFIERS
                        .iter()
                        .filter(|(n, _)| on(n))
                        .map(|(_, c)| *c)
                        .collect(),
                    down: e.get("down").and_then(Value::as_bool),
                });
            }
            _ => return le("Неизвестный вид события ввода"),
        }
    }
    if typed > 8192 {
        return le("За один запрос можно ввести не больше 8192 знаков");
    }
    Ok(out)
}

fn pack(p: (i32, i32)) -> isize {
    ((p.0 & 0xffff) | ((p.1 & 0xffff) << 16)) as isize
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

// ---- Win32 -------------------------------------------------------------------------------------------------------

/// `png(width, height, bgra)`: PNG RGB из строк BGRA сверху вниз.
pub fn png(width: usize, height: usize, bgra: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut rows = Vec::with_capacity((width * 3 + 1) * height);
    for y in 0..height {
        rows.push(0);
        for px in bgra[y * width * 4..(y + 1) * width * 4].as_chunks::<4>().0 {
            rows.extend_from_slice(&[px[2], px[1], px[0]]);
        }
    }
    let chunk = |kind: &[u8], data: &[u8], out: &mut Vec<u8>| {
        out.extend((data.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend(crc.sum().to_be_bytes());
    };
    let mut ihdr = (width as u32).to_be_bytes().to_vec();
    ihdr.extend((height as u32).to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(1));
    let _ = z.write_all(&rows);
    let idat = z.finish().unwrap_or_default();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(b"IHDR", &ihdr, &mut out);
    chunk(b"IDAT", &idat, &mut out);
    chunk(b"IEND", b"", &mut out);
    out
}

/// `Win32.window(pid)`: главное окно процесса — видимое, без владельца, наибольшее; 0 — нет.
pub fn window(sys: &dyn Sys, pid: u32) -> Hwnd {
    let mut found: Vec<(i64, Hwnd)> = vec![];
    for hwnd in sys.top_windows() {
        if sys.pid(hwnd) != pid || !sys.visible(hwnd) || sys.owner(hwnd) != 0 {
            continue;
        }
        let name = sys.class_name(hwnd);
        // служебные окна (диспетчер событий, индикатор языка ввода), не интерфейс программы
        if name == "Winit Thread Event Target"
            || ["UAC", "Cicero", "CicLoader", "IME", "MSCTFIME"]
                .iter()
                .any(|p| name.starts_with(p))
        {
            continue;
        }
        if sys.iconic(hwnd) {
            found.push((1, hwnd)); // свёрнутое окно тоже наше: capture развернёт его без перехвата фокуса
        } else if let Some((w, h)) = sys.client_rect(hwnd).filter(|r| r.0 > 0 && r.1 > 0) {
            found.push((w as i64 * h as i64, hwnd));
        }
    }
    found.into_iter().max().map(|f| f.1).unwrap_or(0)
}

/// `Win32.capture(hwnd)` -> (ширина, высота, BGRA).
pub fn capture(sys: &dyn Sys, hwnd: Hwnd) -> R<(i32, i32, Vec<u8>)> {
    if sys.iconic(hwnd) {
        // Свернули на ПК хаба — в хабе окно должно остаться видимым: разворачиваем, не забирая фокус у человека.
        sys.show(hwnd, 4);
        sys.sleep(0.25);
        if sys.iconic(hwnd) {
            return le("Окно свёрнуто: разверните его для получения снимка");
        }
    }
    let Some((w, h)) = sys.client_rect(hwnd) else {
        return le("Не удалось определить размер окна");
    };
    if !(1..=4096).contains(&w) || !(1..=2160).contains(&h) {
        return le("Размер окна должен быть не больше 4096 × 2160 пикселей");
    }
    Ok((w, h, sys.print(hwnd, w, h)?))
}

fn resize_once(sys: &dyn Sys, hwnd: Hwnd, width: i32, height: i32, offscreen: bool) -> R<()> {
    let (Some(outer), Some(client)) = (sys.window_rect(hwnd), sys.client_rect(hwnd)) else {
        return le("Не удалось определить положение окна");
    };
    let w = width + outer[2] - outer[0] - client.0;
    let h = height + outer[3] - outer[1] - client.1;
    let mut x = if offscreen {
        sys.metric(76) + sys.metric(78) + 100
    } else {
        sys.metric(76) + 40
    };
    let mut y = sys.metric(77) + 40;
    if !offscreen {
        x = sys.metric(76).max(x.min(sys.metric(76) + sys.metric(78) - w));
        y = sys.metric(77).max(y.min(sys.metric(77) + sys.metric(79) - h));
    }
    if !sys.set_pos(hwnd, x, y, w, h) {
        return le("Не удалось изменить размер окна");
    }
    Ok(())
}

/// `Win32.resize`: программа может закончить первую раскладку позже — размер применяется повторно, пока
/// клиентская область не станет устойчивой.
pub fn resize(sys: &dyn Sys, hwnd: Hwnd, width: i32, height: i32, offscreen: bool) -> R<()> {
    if sys.iconic(hwnd) {
        sys.show(hwnd, 9);
    }
    let deadline = sys.now() + 4.0;
    let mut stable: Option<f64> = None;
    loop {
        resize_once(sys, hwnd, width, height, offscreen)?;
        sys.sleep(0.05);
        let Some(rect) = sys.client_rect(hwnd) else {
            return le("Не удалось проверить размер клиентской области");
        };
        let now = sys.now();
        if rect == (width, height) {
            let since = *stable.get_or_insert(now);
            if now - since >= 0.4 {
                return Ok(());
            }
        } else {
            stable = None;
        }
        if now >= deadline {
            return le("Программа не применила запрошенный размер клиентской области");
        }
    }
}

fn browser(sys: &dyn Sys, hwnd: Hwnd) -> bool {
    let name = sys.class_name(hwnd);
    name.starts_with("Chrome_")
        || name.starts_with("WebView")
        || matches!(name.as_str(), "Window Class" | "SDL_app" | "GLFW30")
}

/// `Win32.mode(hwnd, requested, target)`: direct — для окон со встроенным браузером, иначе background.
pub fn mode(sys: &dyn Sys, hwnd: Hwnd, requested: &str, target: Option<Hwnd>) -> String {
    if requested != "auto" {
        return requested.to_string();
    }
    let direct = match target.filter(|t| *t != 0) {
        Some(t) => browser(sys, t),
        None => browser(sys, hwnd) || sys.children(hwnd).iter().any(|c| browser(sys, *c)),
    };
    if direct { "direct" } else { "background" }.to_string()
}

/// `Win32.child_at(hwnd, x, y)`: самое глубокое дочернее окно под точкой кадра.
pub fn child_at(sys: &dyn Sys, hwnd: Hwnd, x: i32, y: i32) -> R<Hwnd> {
    let Some(screen) = sys.client_to_screen(hwnd, (x, y)) else {
        return le("Не удалось перевести координаты кадра");
    };
    let mut child = hwnd;
    for _ in 0..64 {
        let next = sys.child_from_point(child, sys.screen_to_client(child, screen));
        if next == 0 || next == child {
            return Ok(child);
        }
        // Потомки WebView2 могут принадлежать процессу отрисовки: спускаемся только от своего окна верхнего уровня.
        child = next;
    }
    le("Слишком глубокая иерархия окна")
}

/// `Win32.require_onscreen(hwnd)`.
pub fn require_onscreen(sys: &dyn Sys, hwnd: Hwnd) -> R<()> {
    let (Some(rect), Some(origin)) = (sys.client_rect(hwnd), sys.client_to_screen(hwnd, (0, 0)))
    else {
        return le("Не удалось определить положение клиентской области");
    };
    let [left, top, width, height] = [76, 77, 78, 79].map(|n| sys.metric(n));
    if !(left <= origin.0
        && top <= origin.1
        && origin.0 + rect.0 <= left + width
        && origin.1 + rect.1 <= top + height)
    {
        return le("Окно прямого ввода должно целиком находиться на экране; используйте background");
    }
    Ok(())
}

static DIRECT_LOCK: Mutex<()> = Mutex::new(());

/// `Win32.direct_input(hwnd, events)`: настоящий ввод (SendInput) в окно на переднем плане; курсор человека
/// возвращается на место, всё нажатое отпускается.
fn direct_input(sys: &dyn Sys, hwnd: Hwnd, events: &[Ev]) -> R<()> {
    let _guard = DIRECT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cursor) = sys.cursor() else {
        return le("Не удалось сохранить положение курсора");
    };
    let mut keys: Vec<(u16, u16, u32)> = vec![];
    let mut buttons: Vec<u32> = vec![];
    let result = direct_events(sys, hwnd, events, &mut keys, &mut buttons);
    // Курсор не возвращается, пока наша кнопка физически зажата: сначала всё отпускаем.
    for (vk, scan, flags) in keys {
        sys.send_input(Input::Key {
            vk,
            scan,
            flags: flags | 2,
        });
    }
    for flag in buttons {
        sys.send_input(Input::Mouse {
            dx: 0,
            dy: 0,
            data: 0,
            flags: flag,
        });
    }
    sys.sleep(0.05);
    if !sys.set_cursor(cursor) {
        return le("Не удалось вернуть курсор после прямого ввода");
    }
    result
}

fn direct_events(
    sys: &dyn Sys,
    hwnd: Hwnd,
    events: &[Ev],
    keys: &mut Vec<(u16, u16, u32)>,
    buttons: &mut Vec<u32>,
) -> R<()> {
    let mut send = |item: Input| -> R<()> {
        if sys.foreground() != hwnd {
            return le("Окно потеряло фокус: прямой ввод остановлен");
        }
        if !sys.send_input(item) {
            return le("Windows не приняла прямой ввод (SendInput)");
        }
        match item {
            Input::Key { vk, scan, flags } => {
                let k = (vk, scan, flags & !2);
                keys.retain(|x| *x != k);
                if flags & 2 == 0 {
                    keys.push(k);
                }
            }
            Input::Mouse { flags, .. } => {
                for (down, up) in DIRECT_BUTTONS {
                    if flags & down != 0 && !buttons.contains(&up) {
                        buttons.push(up);
                    }
                    if flags & up != 0 {
                        buttons.retain(|b| *b != up);
                    }
                }
            }
        }
        Ok(())
    };
    sys.activate(hwnd);
    if sys.foreground() != hwnd {
        return le("Windows не разрешила вывести окно вперёд для прямого ввода");
    }
    for e in events {
        match e {
            Ev::Mouse { kind, x, y, button, delta } => {
                let Some(point) = sys.client_to_screen(hwnd, (*x, *y)) else {
                    return le("Не удалось перевести координаты кадра");
                };
                let [left, top, width, height] = [76, 77, 78, 79].map(|n| sys.metric(n));
                if !((left..left + width).contains(&point.0) && (top..top + height).contains(&point.1)) {
                    return le("Прямой ввод невозможен за пределами экрана; offscreen требует background");
                }
                let scale = |v: i32, size: i32| {
                    (v as f64 * 65535.0 / (size - 1).max(1) as f64).round_ties_even() as i32
                };
                let (dx, dy) = (scale(point.0 - left, width), scale(point.1 - top, height));
                let (down, up) = DIRECT_BUTTONS[*button];
                let flags: Vec<u32> = match kind {
                    Mk::Down => vec![down],
                    Mk::Up => vec![up],
                    Mk::Move => vec![0],
                    Mk::Wheel => vec![0x800],
                    Mk::Double => vec![down, up, down, up],
                };
                for flag in flags {
                    send(Input::Mouse {
                        dx,
                        dy,
                        data: *delta as u32,
                        flags: flag | 0xc001,
                    })?;
                }
            }
            Ev::Text(text) => {
                for unit in utf16(text) {
                    send(Input::Key { vk: 0, scan: unit, flags: 4 })?;
                    send(Input::Key { vk: 0, scan: unit, flags: 6 })?;
                    sys.sleep(0.012); // встроенный браузер программ теряет символы при слишком частом вводе
                }
            }
            Ev::Key { vk, mods, down } => {
                let flags = u32::from(EXTENDED.contains(vk));
                for code in mods {
                    send(Input::Key { vk: *code as u16, scan: 0, flags: 0 })?;
                }
                let mut done = Ok(());
                for d in down.map_or(vec![true, false], |d| vec![d]) {
                    done = send(Input::Key {
                        vk: *vk as u16,
                        scan: 0,
                        flags: flags | if d { 0 } else { 2 },
                    });
                    if done.is_err() {
                        break;
                    }
                }
                // Зажатые Ctrl/Shift/Alt отпускаются и при сбое.
                for code in mods.iter().rev() {
                    send(Input::Key { vk: *code as u16, scan: 0, flags: 2 })?;
                }
                done?;
            }
        }
        // Нарисованный интерфейс может спрашивать настоящий курсор, пока разбирает ввод.
        sys.sleep(0.02);
    }
    Ok(())
}

fn post(sys: &dyn Sys, hwnd: Hwnd, message: u32, wp: usize, lp: isize) -> R<()> {
    if !sys.post(hwnd, message, wp, lp) {
        return le("Windows не приняла ввод в окно");
    }
    Ok(())
}

fn focused(sys: &dyn Sys, hwnd: Hwnd, thread: u32) -> Hwnd {
    let focus = sys.focus(thread);
    if focus != 0 && sys.pid(focus) == sys.pid(hwnd) {
        focus
    } else {
        hwnd
    }
}

fn key_lparam(sys: &dyn Sys, code: u32, down: bool) -> isize {
    let mut lp: u64 = 1 | ((sys.map_vk(code) as u64) << 16);
    if EXTENDED.contains(&code) {
        lp |= 1 << 24;
    }
    if !down {
        lp |= 3 << 30;
    }
    lp as isize
}

/// `Win32.hidden_input(hwnd, events, held)`: ввод сообщениями в окно на скрытом рабочем столе -> маска зажатых
/// кнопок.
fn hidden_input(sys: &dyn Sys, root: Hwnd, events: &[Ev], mut held: u32) -> R<u32> {
    let thread = sys.thread(root);
    for e in events {
        match e {
            Ev::Mouse { kind, x, y, button, delta } => {
                let hwnd = root;
                let mut target = child_at(sys, hwnd, *x, *y)?;
                if sys.pid(target) != sys.pid(hwnd) {
                    target = hwnd;
                }
                let screen = sys.client_to_screen(hwnd, (*x, *y)).unwrap_or((*x, *y));
                let lp = pack(sys.screen_to_client(target, screen));
                let (down, up, double, mask) = BUTTONS[*button];
                // Программа берёт место нажатия из последнего перемещения, поэтому оно идёт перед каждой кнопкой.
                post(sys, target, 0x200, held as usize, lp)?;
                match kind {
                    Mk::Wheel => post(
                        sys,
                        target,
                        0x20a,
                        ((((*delta & 0xffff) as u32) << 16) | held) as usize,
                        pack(screen),
                    )?,
                    Mk::Down => {
                        held |= mask;
                        post(sys, target, down, held as usize, lp)?;
                    }
                    Mk::Up => {
                        held &= !mask;
                        post(sys, target, up, held as usize, lp)?;
                        sys.sleep(0.02); // программа применяет щелчок на следующем проходе; не обгоняем его текстом
                    }
                    Mk::Double => {
                        post(sys, target, down, (held | mask) as usize, lp)?;
                        post(sys, target, up, held as usize, lp)?;
                        post(sys, target, double, (held | mask) as usize, lp)?;
                        post(sys, target, up, held as usize, lp)?;
                    }
                    Mk::Move => {}
                }
            }
            Ev::Text(text) => {
                // клавиши — в поле с курсором ввода (у обычных программ это дочернее окно)
                let hwnd = focused(sys, root, thread);
                let handle = sys.open_thread(thread);
                let typed = (|| -> R<()> {
                    for unit in utf16(&text.replace("\r\n", "\n")) {
                        if unit == 10 {
                            post(sys, hwnd, 0x100, 13, 0x001C_0001)?;
                            post(sys, hwnd, 0x101, 13, 0xC01C_0001u32 as isize)?;
                            sys.sleep(0.03);
                        } else {
                            // Нажатие и его символ должны лечь в очередь вместе: иначе программа успевает
                            // обработать нажатие «без символа» и буква теряется. На микросекунды придерживаем её
                            // поток интерфейса.
                            if handle != 0 {
                                sys.suspend(handle);
                            }
                            let sent = post(sys, hwnd, 0x100, 0xE7, 1) // VK_PACKET: «символ не с клавиатуры»
                                .and_then(|_| post(sys, hwnd, 0x102, unit as usize, 1))
                                .and_then(|_| post(sys, hwnd, 0x101, 0xE7, 0xC000_0001u32 as isize));
                            if handle != 0 {
                                sys.resume(handle);
                            }
                            sent?;
                        }
                        sys.sleep(0.012); // программа принимает по символу за проход (проверено)
                    }
                    Ok(())
                })();
                if handle != 0 {
                    sys.close_handle(handle);
                }
                typed?;
            }
            Ev::Key { vk, mods, down } => {
                let hwnd = focused(sys, root, thread);
                let send = |code: u32, down: bool| {
                    post(
                        sys,
                        hwnd,
                        if down { 0x100 } else { 0x101 },
                        code as usize,
                        key_lparam(sys, code, down),
                    )
                };
                // Сочетания: программа спрашивает состояние Ctrl/Shift/Alt у Windows, а не у сообщений.
                let attached = !mods.is_empty() && sys.attach_input(thread, true);
                if attached {
                    sys.set_keys(mods, true);
                }
                let sent = (|| -> R<()> {
                    for code in mods {
                        send(*code, true)?;
                    }
                    let presses = match down {
                        Some(d) => vec![*d],
                        None => vec![true, false],
                    };
                    for d in presses {
                        send(*vk, d)?;
                    }
                    for code in mods.iter().rev() {
                        send(*code, false)?;
                    }
                    if !mods.is_empty() {
                        sys.sleep(0.06); // состояние Ctrl/Shift/Alt держим, пока программа разберёт нажатия
                    }
                    Ok(())
                })();
                if attached {
                    sys.set_keys(mods, false);
                    sys.attach_input(thread, false);
                }
                sent?;
                sys.sleep(0.03); // служебные клавиши программа применяет на следующем проходе
            }
        }
    }
    Ok(held)
}

/// Итог `Win32.input`: окно для следующего текста, маска зажатых кнопок, применённый способ ввода.
#[derive(Debug, PartialEq)]
pub struct InputOut {
    pub target: Hwnd,
    pub buttons: u32,
    pub mode: String,
}

/// `Win32.input(hwnd, events, target, state, input_mode, offscreen, hidden)`.
#[allow(clippy::too_many_arguments)]
pub fn input(
    sys: &dyn Sys,
    hwnd: Hwnd,
    events: &Value,
    target: Option<Hwnd>,
    mut held: u32,
    input_mode: &str,
    offscreen: bool,
    hidden: bool,
) -> R<InputOut> {
    let events = normalize_events(events)?;
    // Окно прежнего ввода годится, только если оно того же процесса.
    let mut target = target
        .filter(|t| *t != 0 && sys.pid(*t) == sys.pid(hwnd))
        .unwrap_or(hwnd);
    let rect = sys.client_rect(hwnd).unwrap_or((0, 0));
    let events = check_events(&events, rect)?;
    if hidden {
        return Ok(InputOut {
            target: hwnd,
            buttons: hidden_input(sys, hwnd, &events, held)?,
            mode: "hidden".into(),
        });
    }
    let mut modes = vec![];
    for e in &events {
        if let Ev::Mouse { x, y, .. } = e {
            modes.push(mode(sys, hwnd, input_mode, Some(child_at(sys, hwnd, *x, *y)?)));
        }
    }
    let chosen = if modes.is_empty() {
        mode(sys, hwnd, input_mode, None)
    } else if modes.iter().any(|m| m == "direct") {
        "direct".to_string()
    } else {
        "background".to_string()
    };
    if chosen == "direct" {
        if offscreen {
            return le("offscreen несовместим с прямым вводом; выберите background");
        }
        require_onscreen(sys, hwnd)?;
        static DIRECT_LOCK: Mutex<()> = Mutex::new(());
        let _guard = DIRECT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        direct_input(sys, hwnd, &events)?;
        return Ok(InputOut {
            target: hwnd,
            buttons: held,
            mode: chosen,
        });
    }
    for e in &events {
        match e {
            Ev::Mouse { kind, x, y, button, delta } => {
                let screen = sys.client_to_screen(hwnd, (*x, *y)).unwrap_or((*x, *y));
                let mut child = hwnd;
                loop {
                    let next = sys.child_from_point(child, sys.screen_to_client(child, screen));
                    if next == 0 || next == child || sys.pid(next) != sys.pid(hwnd) {
                        break;
                    }
                    child = next;
                }
                target = child;
                let mut lp = pack(sys.screen_to_client(target, screen));
                let (down, up, double, mask) = BUTTONS[*button];
                let message = match kind {
                    Mk::Down => down,
                    Mk::Up => up,
                    Mk::Double => double,
                    Mk::Move => 0x200,
                    Mk::Wheel => 0x20a,
                };
                match kind {
                    Mk::Down | Mk::Double => held |= mask,
                    Mk::Up => held &= !mask,
                    _ => {}
                }
                let mut wp = held as usize;
                if *kind == Mk::Wheel {
                    wp = (((*delta & 0xffff) as u32) << 16) as usize;
                    lp = pack(screen);
                }
                if *kind == Mk::Double {
                    post(sys, target, down, mask as usize, lp)?;
                    post(sys, target, up, 0, lp)?;
                }
                post(sys, target, message, wp, lp)?;
                if *kind == Mk::Double {
                    held &= !mask;
                    post(sys, target, up, held as usize, lp)?;
                }
            }
            Ev::Text(text) => {
                for unit in utf16(text) {
                    post(sys, target, 0x102, unit as usize, 1)?;
                }
            }
            Ev::Key { vk, mods, down } => {
                let send = |code: u32, down: bool| {
                    post(
                        sys,
                        target,
                        if down { 0x100 } else { 0x101 },
                        code as usize,
                        key_lparam(sys, code, down),
                    )
                };
                for code in mods {
                    send(*code, true)?;
                }
                let sent = match down {
                    Some(d) => send(*vk, *d),
                    None => send(*vk, true).and_then(|_| send(*vk, false)),
                };
                // Зажатые Ctrl/Shift/Alt отпускаются и при сбое.
                for code in mods.iter().rev() {
                    send(*code, false)?;
                }
                sent?;
            }
        }
    }
    Ok(InputOut {
        target,
        buttons: held,
        mode: chosen,
    })
}

/// `live_bridge(app, path)`: чтение реестра живых окон MCP-процессом; PID и время создания исключают устаревшие
/// записи.
#[allow(dead_code)]
pub fn live_bridge(sys: &dyn Sys, app: &str, path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    let data: Value = serde_json::from_str(&text).ok()?;
    let owner_pid = u32::try_from(strict_int(data.get("owner_pid"))?).ok()?;
    let owner_start = data.get("owner_start").and_then(Value::as_u64).filter(|&s| s > 0)?;
    if sys.identity(owner_pid) != Some(owner_start) {
        return None;
    }
    for row in data.get("windows")?.as_array()? {
        if row.get("app").and_then(Value::as_str) != Some(app) {
            continue;
        }
        let port = strict_int(row.get("port")).filter(|p| (1..=65535).contains(p))?;
        let pid = u32::try_from(strict_int(row.get("pid"))?).ok()?;
        let start = row.get("start").and_then(Value::as_u64).filter(|&s| s > 0)?;
        if sys.identity(pid) == Some(start) {
            return Some(json!({
                "id": row.get("id").cloned().unwrap_or(Value::Null),
                "port": port,
                "token_file": row.get("token_file").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    None
}

// ---- менеджер окон -----------------------------------------------------------------------------------------------

/// `state_path()`: ~/.blackfox/live/state.json.
pub fn state_path() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".blackfox").join("live").join("state.json")
}

/// Связи менеджера с хабом: kill-switch, журнал, бюджет памяти, списки программ.
pub struct Hooks<'a> {
    pub blocked: &'a dyn Fn() -> bool,
    pub audit: &'a dyn Fn(&str, &str),
    /// `hub_budget.ensure()`.
    pub budget: &'a dyn Fn() -> Result<(), String>,
    /// `LiveApps.catalog()`.
    pub catalog: &'a dyn Fn() -> Vec<Value>,
    /// `apps_mcp.program_rows()`.
    pub sources: &'a dyn Fn() -> Vec<Value>,
}

struct Rec {
    id: String,
    app: String,
    title: String,
    proc: Box<dyn Proc>,
    pid: u32,
    start: Option<u64>,
    port: Option<u16>,
    token_file: Option<String>,
    offscreen: bool,
    note: String,
    seq: u64,
    digest: Option<Vec<u8>>,
    png: Option<String>,
    w: i32,
    h: i32,
    last: f64,
    target: Option<Hwnd>,
    buttons: u32,
    requested_mode: String,
    input_mode: String,
    hidden: bool,
    hwnd: Hwnd,
}

/// `LiveApps._public(r)`.
fn public(r: &Rec) -> Value {
    json!({"id": r.id, "app": r.app, "title": r.title, "pid": r.pid, "port": r.port, "offscreen": r.offscreen,
        "note": r.note, "input_mode": r.input_mode, "hidden": r.hidden})
}

fn size_ok(width: Option<&Value>, height: Option<&Value>) -> R<(i32, i32)> {
    match (strict_int(width), strict_int(height)) {
        (Some(w), Some(h)) if (160..=4096).contains(&w) && (100..=2160).contains(&h) => Ok((w as i32, h as i32)),
        _ => le("Размер окна: ширина 160–4096, высота 100–2160 пикселей"),
    }
}

fn wait(sys: &dyn Sys, proc: &mut dyn Proc, timeout: f64) -> bool {
    let end = sys.now() + timeout;
    while proc.poll().is_none() {
        if sys.now() >= end {
            return false;
        }
        sys.sleep(0.05);
    }
    true
}

pub struct LiveApps {
    pub path: PathBuf,
    sys: Arc<dyn Sys>,
    windows: Vec<Rec>,
    /// Настоящая Windows: окна по умолчанию открываются на скрытом рабочем столе. Подставная (тесты) — нет.
    pub hidden_default: bool,
}

impl LiveApps {
    pub fn new(path: PathBuf, sys: Arc<dyn Sys>, hidden_default: bool) -> Self {
        Self {
            path,
            sys,
            windows: vec![],
            hidden_default,
        }
    }

    /// Вызов Win32 для записи окна: у скрытого окна — в потоке его рабочего стола (`_OnDesktop`); координаты —
    /// физические пиксели (`physical_pixels`).
    fn on<T: Send + 'static>(&self, hidden: bool, f: impl FnOnce(&dyn Sys) -> T + Send + 'static) -> R<T> {
        let sys = self.sys.clone();
        let run = move || {
            let previous = sys.dpi_enter();
            let out = f(&*sys);
            sys.dpi_leave(previous);
            out
        };
        if !hidden {
            return Ok(run());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.sys.on_desktop(Box::new(move || {
            let _ = tx.send(run());
        }))?;
        rx.recv()
            .or_else(|_| le("Скрытый рабочий стол не ответил вовремя"))
    }

    fn index(&self, ident: &str) -> Option<usize> {
        self.windows.iter().position(|r| r.id == ident)
    }

    fn save(&self) -> R<()> {
        let windows: Vec<Value> = self
            .windows
            .iter()
            .map(|r| {
                let mut row = public(r);
                row["start"] = json!(r.start);
                row["token_file"] = json!(r.token_file);
                row
            })
            .collect();
        let data = json!({"owner_pid": self.sys.own_pid(), "owner_start": self.sys.identity(self.sys.own_pid()),
            "windows": windows});
        let io = |_| LiveErr::Other("OSError");
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = self
            .path
            .with_file_name(format!("{name}.{}.tmp", crate::util::uuid_hex()));
        let done = std::fs::write(&tmp, crate::util::dumps(&data)).and_then(|_| std::fs::rename(&tmp, &self.path));
        let _ = std::fs::remove_file(&tmp);
        done.map_err(io)
    }

    fn forget(&mut self, ident: &str) -> R<()> {
        if let Some(i) = self.index(ident) {
            let r = self.windows.remove(i);
            if let Some(file) = &r.token_file {
                let _ = std::fs::remove_file(file);
            }
        }
        self.save()
    }

    /// `LiveApps._get(ident)`: запись живого окна с действующим HWND.
    fn get(&mut self, ident: Option<&Value>) -> R<usize> {
        let Some(i) = ident.and_then(Value::as_str).and_then(|s| self.index(s)) else {
            return le("Живое окно не найдено");
        };
        if self.windows[i].proc.poll().is_some() {
            let id = self.windows[i].id.clone();
            self.forget(&id)?;
            return le("Программа уже закрыта");
        }
        let (pid, hidden) = (self.windows[i].pid, self.windows[i].hidden);
        let hwnd = self.on(hidden, move |sys| {
            let hwnd = window(sys, pid);
            (hwnd != 0 && sys.pid(hwnd) == pid).then_some(hwnd)
        })?;
        let Some(hwnd) = hwnd else {
            return le("Окно программы ещё не готово или уже закрыто");
        };
        self.windows[i].hwnd = hwnd;
        Ok(i)
    }

    fn get_id(&mut self, ident: &str) -> R<usize> {
        self.get(Some(&json!(ident)))
    }

    /// `LiveApps.list()`.
    pub fn list(&mut self) -> R<Vec<Value>> {
        let dead: Vec<String> = self
            .windows
            .iter_mut()
            .filter_map(|r| r.proc.poll().is_some().then(|| r.id.clone()))
            .collect();
        for id in dead {
            self.forget(&id)?;
        }
        Ok(self.windows.iter().map(public).collect())
    }

    /// `LiveApps.open(app, file, width, height, offscreen, input_mode, hidden)`.
    pub fn open(&mut self, hooks: &Hooks, body: &Value) -> R<Value> {
        (hooks.budget)().map_err(LiveErr::Live)?;
        let app = match body.get("app").and_then(Value::as_str) {
            Some("code") => "vscode".to_string(),
            Some(a) => a.to_string(),
            None => String::new(),
        };
        if (hooks.blocked)() {
            return le("Запуски остановлены выключателем безопасности");
        }
        let (width, height) = size_ok(
            Some(body.get("width").unwrap_or(&json!(1280))),
            Some(body.get("height").unwrap_or(&json!(800))),
        )?;
        let Some(mut offscreen) = body.get("offscreen").map_or(Some(false), Value::as_bool) else {
            return le("offscreen должен быть логическим значением");
        };
        let hidden = match body.get("hidden") {
            None => self.hidden_default,
            Some(Value::Bool(b)) => *b,
            Some(Value::Null) => self.hidden_default,
            Some(_) => return le("hidden должен быть логическим значением"),
        };
        let mut input_mode = body.get("input_mode").cloned().unwrap_or(json!("auto"));
        if hidden {
            offscreen = false;
            input_mode = json!("background");
        }
        let input_mode = match input_mode.as_str() {
            Some(m @ ("auto" | "direct" | "background")) => m.to_string(),
            _ => return le("input_mode: auto, direct или background"),
        };
        if input_mode == "direct" && offscreen {
            return le("offscreen несовместим с прямым вводом; выберите background");
        }
        self.list()?;
        if self.windows.len() >= 6 {
            return le("Можно открыть не больше шести живых окон");
        }
        let rows = (hooks.catalog)();
        let Some(row) = rows
            .iter()
            .find(|r| r["id"] == app && truthy(r.get("installed")))
        else {
            return le("Программа не найдена или не установлена");
        };
        if self.windows.iter().any(|r| r.app == app) {
            return le("Живое окно этой программы уже открыто");
        }
        let sources = (hooks.sources)();
        let source = sources.iter().find(|r| r["id"] == app).unwrap_or(row);
        let file = pc_apps::open_file(source, body.get("file")).map_err(|e| match e {
            AppErr::App(_) => LiveErr::Other("AppError"),
            AppErr::Os(name) => LiveErr::Other(name),
        })?;
        let exe = row.get("gui").and_then(Value::as_str).unwrap_or("");
        let ext = Path::new(exe)
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if exe.is_empty() || !Path::new(exe).is_file() || ext == "cmd" || ext == "bat" {
            return le("Нет исполняемого файла окна программы");
        }
        let ident = crate::util::uuid_hex();
        let mut argv: Vec<String> = source
            .get("launch")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
            .map(|a| a.iter().map(py_str).collect())
            .unwrap_or_else(|| vec![exe.to_string()]);
        let (mut port, mut token_file) = (None, None);
        let mut env = pc_apps::child_env();
        let dir = self.path.parent().map(Path::to_path_buf).unwrap_or_default();
        let io = |_| LiveErr::Other("OSError");
        if truthy(row.get("bridge")) {
            let free = std::net::TcpListener::bind("127.0.0.1:0")
                .and_then(|l| l.local_addr())
                .map_err(io)?
                .port();
            port = Some(free);
            argv.extend(["--control".to_string(), free.to_string()]);
            if matches!(app.as_str(), "pdfcraft" | "photocraft" | "gridcraft") {
                std::fs::create_dir_all(&dir).map_err(io)?;
                let file = dir.join(format!("{ident}.token")).to_string_lossy().into_owned();
                if app == "gridcraft" {
                    let token = crate::util::new_token(32);
                    std::fs::write(&file, &token).map_err(io)?;
                    env.push(("GRIDCRAFT_CONTROL_TOKEN".into(), token));
                } else {
                    argv.extend(["--control-token-file".to_string(), file.clone()]);
                }
                token_file = Some(file);
            }
        }
        if row["kind"] == "vscode" {
            argv.extend([
                "--new-window".to_string(),
                "--user-data-dir".to_string(),
                dir.join(format!("code-{ident}")).to_string_lossy().into_owned(),
            ]);
            if hidden {
                // на скрытом рабочем столе видеокарта окно не рисует — программная отрисовка
                argv.push("--disable-gpu".into());
            }
        }
        argv.extend(file);
        let proc = match self.sys.spawn(&argv, &env, hidden) {
            Ok(p) => p,
            Err(e) => {
                if let Some(f) = &token_file {
                    let _ = std::fs::remove_file(f);
                }
                return Err(e);
            }
        };
        let pid = proc.pid();
        let start = self.on(hidden, move |sys| sys.identity(pid))?;
        self.windows.push(Rec {
            id: ident.clone(),
            app: app.clone(),
            title: py_str(&row["title"]),
            proc,
            pid,
            start,
            port,
            token_file,
            offscreen,
            note: row.get("note").map(py_str).unwrap_or_default(),
            seq: 0,
            digest: None,
            png: None,
            w: 0,
            h: 0,
            last: 0.0,
            target: None,
            buttons: 0,
            requested_mode: input_mode.clone(),
            input_mode: input_mode.clone(),
            hidden,
            hwnd: 0,
        });
        if let Err(exc) = self.settle(hooks, &ident, width, height) {
            let _ = self.close(hooks, Some(&json!(ident)), true);
            return Err(match exc {
                LiveErr::Live(text) if hidden => LiveErr::Live(format!(
                    "Программа не открылась в скрытом режиме ({text}). Включите «Открывать окна видимыми на ПК хаба» и попробуйте снова"
                )),
                other => other,
            });
        }
        (hooks.audit)("live_open", &format!("{app} {ident}"));
        let i = self.index(&ident).expect("окно только что открыто");
        Ok(public(&self.windows[i]))
    }

    /// Ожидание окна, канала моста и устойчивого размера (вторая половина `LiveApps.open`).
    fn settle(&mut self, hooks: &Hooks, ident: &str, width: i32, height: i32) -> R<()> {
        let stopped = || -> R<()> {
            if (hooks.blocked)() {
                return le("Запуски остановлены выключателем безопасности");
            }
            Ok(())
        };
        let i = self.index(ident).expect("окно только что открыто");
        let (pid, hidden, port, offscreen) = {
            let r = &self.windows[i];
            (r.pid, r.hidden, r.port, r.offscreen)
        };
        let deadline = self.sys.now() + 10.0;
        while self.windows[i].proc.poll().is_none()
            && self.on(hidden, move |sys| window(sys, pid))? == 0
            && self.sys.now() < deadline
        {
            stopped()?;
            self.sys.sleep(0.05);
        }
        if self.windows[i].start.is_none_or(|s| s == 0) {
            return le("Не удалось подтвердить запуск собственного процесса");
        }
        self.get_id(ident)?;
        if let Some(port) = port {
            // Сначала ждём цикл событий самой программы: иначе запуск WebView перезапишет первый SetWindowPos.
            while !self.sys.connect(port) {
                if self.windows[i].proc.poll().is_some() || self.sys.now() >= deadline || (hooks.blocked)() {
                    return le("Канал живого окна не готов");
                }
                self.sys.sleep(0.05);
            }
            self.get_id(ident)?;
        }
        // GridCraft при запуске заменяет первое окно верхнего уровня: проверяем то, которое выберет frame().
        let (mut stable_hwnd, mut stable_since) = (0, self.sys.now());
        loop {
            self.get_id(ident)?;
            let hwnd = self.windows[i].hwnd;
            if hwnd != stable_hwnd {
                stable_hwnd = hwnd;
                stable_since = self.sys.now();
            }
            self.on(hidden, move |sys| resize(sys, hwnd, width, height, offscreen))??;
            self.get_id(ident)?;
            if self.windows[i].hwnd == hwnd && self.sys.now() - stable_since >= 0.8 {
                break;
            }
            if self.sys.now() >= deadline || (hooks.blocked)() {
                return le("Окно программы не завершило настройку размера");
            }
        }
        let hwnd = self.windows[i].hwnd;
        let requested = self.windows[i].requested_mode.clone();
        let applied = if hidden {
            "hidden".to_string()
        } else {
            self.on(false, move |sys| mode(sys, hwnd, &requested, None))?
        };
        self.windows[i].input_mode = applied.clone();
        if offscreen && applied == "direct" {
            return le("offscreen несовместим с прямым вводом WebView; выберите background");
        }
        if applied == "direct" {
            self.on(hidden, move |sys| require_onscreen(sys, hwnd))??;
        }
        stopped()?;
        self.save()
    }

    /// `LiveApps.frame(ident, since)`.
    pub fn frame(&mut self, ident: Option<&Value>, since: Option<&Value>) -> R<Value> {
        let i = self.get(ident)?;
        let (hwnd, hidden) = (self.windows[i].hwnd, self.windows[i].hidden);
        let requested = self.windows[i].requested_mode.clone();
        self.windows[i].input_mode = if hidden {
            "hidden".to_string()
        } else {
            self.on(false, move |sys| mode(sys, hwnd, &requested, None))?
        };
        if self.windows[i].png.is_none() || self.sys.now() - self.windows[i].last >= 1.0 / 25.0 {
            let (w, h, raw) = self.on(hidden, move |sys| capture(sys, hwnd))??;
            let now = self.sys.now();
            let r = &mut self.windows[i];
            r.last = now;
            let mut hash = sha2::Sha256::new();
            hash.update((w as u32).to_le_bytes());
            hash.update((h as u32).to_le_bytes());
            hash.update(&raw);
            let digest = hash.finalize().to_vec();
            if r.digest.as_ref() != Some(&digest) {
                r.digest = Some(digest);
                r.png = Some(
                    base64::engine::general_purpose::STANDARD.encode(png(w as usize, h as usize, &raw)),
                );
                r.w = w;
                r.h = h;
                r.seq += 1;
            }
        }
        let r = &self.windows[i];
        let same = since
            .and_then(Value::as_f64)
            .is_some_and(|s| s == r.seq as f64);
        Ok(json!({"changed": !same, "png_b64": if same { None } else { r.png.clone() }, "w": r.w, "h": r.h,
            "seq": r.seq, "input_mode": r.input_mode}))
    }

    /// `LiveApps.input(ident, events)`.
    pub fn input(&mut self, hooks: &Hooks, ident: Option<&Value>, events: Option<&Value>) -> R<Value> {
        if (hooks.blocked)() {
            return le("Ввод остановлен выключателем безопасности");
        }
        let Some(events) = events.filter(|e| e.as_array().is_some_and(|a| (1..=100).contains(&a.len())))
        else {
            return le("Передайте от 1 до 100 событий ввода");
        };
        let i = self.get(ident)?;
        let r = &self.windows[i];
        let (hwnd, hidden, target, held, offscreen) = (r.hwnd, r.hidden, r.target, r.buttons, r.offscreen);
        let requested = r.requested_mode.clone();
        let count = events.as_array().map_or(0, Vec::len);
        let events = events.clone();
        let out = self.on(hidden, move |sys| {
            if hidden {
                input(sys, hwnd, &events, target, held, "background", false, true)
            } else {
                input(sys, hwnd, &events, target, held, &requested, offscreen, false)
            }
        })??;
        let r = &mut self.windows[i];
        r.target = Some(out.target);
        r.buttons = out.buttons;
        r.input_mode = out.mode;
        (hooks.audit)("live_input", &format!("{} событий: {count}", r.id));
        Ok(json!({}))
    }

    /// `LiveApps.resize(ident, width, height, offscreen)`.
    pub fn resize(&mut self, hooks: &Hooks, body: &Value) -> R<Value> {
        if (hooks.blocked)() {
            return le("Изменение окон остановлено выключателем безопасности");
        }
        let (width, height) = size_ok(body.get("width"), body.get("height"))?;
        let i = self.get(body.get("id"))?;
        let offscreen = match body.get("offscreen") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return le("offscreen должен быть логическим значением"),
        };
        let r = &self.windows[i];
        if offscreen == Some(true) && r.input_mode == "direct" {
            return le("offscreen несовместим с прямым вводом; выберите background");
        }
        let (hwnd, hidden) = (r.hwnd, r.hidden);
        let want = !hidden && offscreen.unwrap_or(r.offscreen);
        let direct = r.input_mode == "direct";
        self.on(hidden, move |sys| resize(sys, hwnd, width, height, want))??;
        if direct {
            self.on(false, move |sys| require_onscreen(sys, hwnd))??;
        }
        let r = &mut self.windows[i];
        r.offscreen = want;
        r.png = None;
        r.digest = None;
        self.save()?;
        let r = &self.windows[i];
        (hooks.audit)("live_resize", &r.id);
        Ok(public(r))
    }

    /// `LiveApps.close(ident, force)`.
    pub fn close(&mut self, hooks: &Hooks, ident: Option<&Value>, force: bool) -> R<Value> {
        let Some(i) = ident.and_then(Value::as_str).and_then(|s| self.index(s)) else {
            return le("Живое окно не найдено");
        };
        let id = self.windows[i].id.clone();
        if self.windows[i].proc.poll().is_none() {
            let (pid, hidden) = (self.windows[i].pid, self.windows[i].hidden);
            self.on(hidden, move |sys| {
                let hwnd = window(sys, pid);
                if hwnd != 0 && sys.pid(hwnd) == pid {
                    sys.post(hwnd, 0x10, 0, 0);
                }
            })?;
            let sys = self.sys.clone();
            if !wait(&*sys, &mut *self.windows[i].proc, 3.0) {
                if !force {
                    // программа, скорее всего, спрашивает «Сохранить?» — работу не теряем
                    (hooks.audit)("live_close_pending", &id);
                    return Ok(json!({"pending": true, "message":
                        "Программа не закрылась: вероятно, она спрашивает о сохранении. Ответьте в её окне или закройте принудительно."}));
                }
                self.windows[i].proc.terminate(); // дескриптор именно нашего процесса
                if !wait(&*sys, &mut *self.windows[i].proc, 3.0) {
                    return Err(LiveErr::Other("TimeoutExpired"));
                }
            }
        }
        self.forget(&id)?;
        (hooks.audit)("live_close", &id);
        Ok(json!({}))
    }

    /// `LiveApps.close_all()`.
    pub fn close_all(&mut self, hooks: &Hooks) {
        let ids: Vec<String> = self.windows.iter().map(|r| r.id.clone()).collect();
        for id in ids {
            if self.close(hooks, Some(&json!(id)), false).is_err() {
                (hooks.audit)("live_close_error", &id);
            }
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.windows.len()
    }
}

/// `LiveApps.catalog()`: программы ПК хаба и внешние программы пакета «Инструменты» с признаком моста ИИ.
pub fn catalog(host: &dyn Host, base: &Path, programs: &[Value]) -> Vec<Value> {
    let mut rows = pc_apps::catalog(host, base);
    for entry in programs {
        let id = py_str(&entry["id"]);
        if rows.iter().any(|r| r["id"] == entry["id"]) {
            continue;
        }
        let exe = entry["executables"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find_map(|name| host.find_program(name).filter(|p| !p.is_empty()))
            .unwrap_or_default();
        let code = id == "code" || id == "vscode";
        rows.push(json!({"id": id, "kind": if code { "vscode" } else { "external" }, "title": entry["title"],
            "about": entry["about"], "installed": !exe.is_empty(), "path": exe,
            "gui": if code { pc_apps::code_window(Some(&exe)) } else { exe.clone() }}));
    }
    for r in &mut rows {
        let craft = r["kind"] == "craft";
        let flag = pc_apps::bridge_flag(r["id"].as_str().unwrap_or(""));
        r["bridge"] = json!(craft && flag.is_some());
        r["note"] = json!(if craft && flag.is_none() {
            "ИИ работает с отдельной копией без окна"
        } else if !craft {
            "Управление окном без моста ИИ"
        } else {
            "ИИ подключается к открытому окну"
        });
    }
    rows
}

// ---- API хаба ----------------------------------------------------------------------------------------------------

static LIVE: Mutex<Option<LiveApps>> = Mutex::new(None);
/// `_LIVE_SESSIONS`: сессии входа, уже подтвердившие живые окна паролем (не больше 2048, уходит самая старая).
/// Ключ — (папка данных хранилища, ключ сессии), как `(id(security), key)` в Python.
static SESSIONS: Mutex<VecDeque<(PathBuf, String)>> = Mutex::new(VecDeque::new());

fn session_key(c: &Ctx<'_>) -> Option<(PathBuf, String)> {
    let key = c
        .app
        .request_session(c.req, false)?
        .get("key")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
        .map(String::from)?;
    Some((c.app.data_dir.clone(), key))
}

/// Подтверждение связано с действующей сессией входа: пароль для живых окон повторяется один раз за сессию.
pub fn session_confirmed(c: &Ctx<'_>) -> bool {
    session_key(c).is_some_and(|k| SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).contains(&k))
}

/// Запомнить сессию после пройденного `require_super` (для `live_open` и `live_input`).
pub fn session_confirm(c: &Ctx<'_>, action: &str) {
    if !matches!(action, "live_open" | "live_input") {
        return;
    }
    if let Some(key) = session_key(c) {
        let mut g = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|k| *k != key);
        while g.len() >= 2048 {
            g.pop_front();
        }
        g.push_back(key);
    }
}

fn with_hooks<T>(app: &App, f: impl FnOnce(&Hooks) -> T) -> T {
    let host = pc_apps::RealHost;
    f(&Hooks {
        blocked: &|| crate::exec::halted(app),
        audit: &|action, detail| app.audit(action, "", detail, "super_admin"),
        budget: &|| crate::toolbox::budget_ensure(app, 0),
        catalog: &|| catalog(&host, &app.base, &crate::toolbox::package().programs),
        sources: &|| pc_apps::program_rows(&host, &app.base),
    })
}

/// Kill-switch и остановка хаба: закрыть свои окна, если менеджер уже создан (`_LIVE_APPS.close_all()`).
pub fn close_all(app: &App) {
    let mut g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(live) = g.as_mut() {
        with_hooks(app, |hooks| live.close_all(hooks));
    }
}

fn merge(into: &mut Value, from: &Value) {
    for (k, v) in from.as_object().into_iter().flatten() {
        into[k.as_str()] = v.clone();
    }
}

fn run_action(app: &App, body: &Value, action: &str) -> R<Value> {
    if action == "live_close" && crate::exec::halted(app) {
        // Выключатель безопасности уже мог закрыть это окно.
        return Ok(json!({}));
    }
    let mut g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        *g = Some(LiveApps::new(state_path(), native()?, cfg!(windows)));
    }
    let live = g.as_mut().expect("менеджер создан");
    let ident = body.get("id");
    with_hooks(app, |hooks| match action {
        "live_list" => {
            let mut result = json!({"windows": live.list()?, "apps": (hooks.catalog)()});
            if body.get("platform") == Some(&Value::Bool(true)) {
                result["budget"] = crate::toolbox::budget_snapshot(app, false);
                let manager = crate::supervisor::manager(app);
                let mut rows = crate::supervisor::webapps(app).map_err(|_| LiveErr::Other("ValueError"))?;
                for r in &mut rows {
                    let id = py_str(&r["id"]);
                    // Сбой одного приложения не должен ронять весь список программ (`_webapp_status_safe`).
                    let status = manager
                        .status(app, &id)
                        .unwrap_or_else(|_| json!({"id": id, "state": "error", "installed": false}));
                    merge(r, &status);
                }
                result["webapps"] = Value::Array(rows);
            }
            Ok(result)
        }
        "live_open" => live.open(hooks, body),
        "live_frame" => live.frame(ident, body.get("since")),
        "live_input" => live.input(hooks, ident, body.get("events")),
        "live_resize" => live.resize(hooks, body),
        // Выключатель безопасности уже мог закрыть это окно.
        _ if (hooks.blocked)() => Ok(json!({})),
        _ => live.close(hooks, ident, body.get("force") == Some(&Value::Bool(true))),
    })
}

/// Часть `_toolbox_live_action` после проверок прав, kill-switch и danger_gate: само действие, журнал, ответ.
pub fn api_action(c: &Ctx<'_>, body: &Value, action: &str, role: &str) -> Resp {
    match run_action(c.app, body, action) {
        Ok(mut result) => {
            let what = ["app", "id"]
                .iter()
                .filter_map(|k| body.get(*k))
                .find(|v| truthy(Some(v)))
                .map(py_str)
                .unwrap_or_else(|| "список".into());
            c.app
                .audit(action, c.ip(), &what.chars().take(120).collect::<String>(), role);
            result["ok"] = json!(true);
            Resp::json(200, &result)
        }
        Err(exc) => {
            c.app
                .audit(&format!("{action}_error"), c.ip(), exc.class(), role);
            let text = match exc {
                LiveErr::Live(text) => text,
                LiveErr::Other(_) => "Не удалось выполнить действие с окном".to_string(),
            };
            Resp::json(400, &json!({"ok": false, "error": text}))
        }
    }
}

#[cfg(test)]
#[path = "hub_live_tests.rs"]
mod tests;
