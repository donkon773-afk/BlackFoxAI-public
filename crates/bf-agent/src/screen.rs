//! OnePC Plus · экран и управление: сторона узла (захват, кодек, приём ввода).
//! Показ кадров и отправка ввода — в окне OnePC (`onepc/src/screen.rs`).
//!
//! Захват: GDI BitBlt всего виртуального рабочего стола в DIB-секцию.
//! Кодек: кадр делится на плитки 64×64, передаются только изменившиеся. Плитка — BGR
//! с предсказанием от левого пикселя, затем deflate уровня 1. В «быстром» режиме младшие
//! 3 бита каждого канала отбрасываются: меньше цветов, но в 2–4 раза меньше трафика.
//! Поток: сервер шлёт кадр и ждёт подтверждения клиента. Так в сети никогда не больше
//! одного кадра, задержка не копится, а частота сама падает до пропускной способности.
//! Ввод идёт отдельным соединением, чтобы не ждать за тяжёлым кадром.
use crate::wire::Channel;
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    mem::{size_of, zeroed},
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Graphics::Gdi::*,
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub const TILE: usize = 64;
const MAGIC: &[u8; 4] = b"OPF1";
const BLOCKED: u8 = 1;
const LOSSY: u8 = 2;
/// Наибольший кадр, который клиент согласен принять.
pub const MAX_FRAME: usize = 256 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct ScreenOpts {
    pub fps: u8,
    pub lossy: bool,
}

// ───────────────────────────── захват ─────────────────────────────

fn desktop() -> (i32, i32, usize, usize) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(0) as usize,
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(0) as usize,
        )
    }
}
pub struct Grabber {
    rect: (i32, i32, usize, usize),
    screen: HDC,
    mem: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *const u8,
}
impl Grabber {
    pub fn new() -> Result<Self> {
        // Без этого Windows отдаёт масштабированный кадр в логических пикселях.
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let rect = desktop();
        let (_, _, w, h) = rect;
        ensure!(
            w > 0 && h > 0 && w <= 16384 && h <= 16384,
            "Нет активного дисплея · на ПК без монитора нужен виртуальный дисплей"
        );
        unsafe {
            let screen = GetDC(null_mut());
            ensure!(!screen.is_null(), "GetDC");
            let mem = CreateCompatibleDC(screen);
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w as i32;
            info.bmiHeader.biHeight = -(h as i32);
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bits = null_mut();
            let bmp = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                DeleteDC(mem);
                ReleaseDC(null_mut(), screen);
                bail!("CreateDIBSection");
            }
            let old = SelectObject(mem, bmp);
            Ok(Self {
                rect,
                screen,
                mem,
                bmp,
                old,
                bits: bits as *const u8,
            })
        }
    }
    pub fn size(&self) -> (usize, usize) {
        (self.rect.2, self.rect.3)
    }
    /// Сменилось разрешение или раскладка мониторов: захват надо пересоздать.
    pub fn stale(&self) -> bool {
        desktop() != self.rect
    }
    /// BGRA сверху вниз. Ошибка означает, что активен другой рабочий стол
    /// (экран блокировки, окно UAC): его обычный процесс снять не может.
    pub fn grab(&mut self) -> Result<&[u8]> {
        let (x, y, w, h) = self.rect;
        let ok = unsafe {
            let ok = BitBlt(
                self.mem,
                0,
                0,
                w as i32,
                h as i32,
                self.screen,
                x,
                y,
                SRCCOPY,
            );
            GdiFlush();
            ok
        };
        ensure!(ok != 0, "Рабочий стол недоступен");
        Ok(unsafe { std::slice::from_raw_parts(self.bits, w * h * 4) })
    }
}
impl Drop for Grabber {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.mem);
            ReleaseDC(null_mut(), self.screen);
        }
    }
}

// ───────────────────────────── кодек ─────────────────────────────

fn tiles(w: usize, h: usize) -> Vec<(usize, usize)> {
    let (cols, rows) = (w.div_ceil(TILE), h.div_ceil(TILE));
    (0..rows)
        .flat_map(|ty| (0..cols).map(move |tx| (tx, ty)))
        .collect()
}
fn bounds(w: usize, h: usize, tx: usize, ty: usize) -> (usize, usize, usize, usize) {
    let (x, y) = (tx * TILE, ty * TILE);
    (x, y, TILE.min(w - x), TILE.min(h - y))
}
fn threads() -> usize {
    thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8)
}
pub struct Encoder {
    prev: Vec<u8>,
    size: (usize, usize),
    lossy: bool,
}
impl Encoder {
    pub fn new(lossy: bool) -> Self {
        Self {
            prev: vec![],
            size: (0, 0),
            lossy,
        }
    }
    fn tile(&self, cur: &[u8], w: usize, (x, y, tw, th): (usize, usize, usize, usize)) -> Vec<u8> {
        let mask = if self.lossy { 0xF8 } else { 0xFF };
        let mut raw = Vec::with_capacity(tw * th * 3);
        for row in y..y + th {
            let line = &cur[(row * w + x) * 4..(row * w + x + tw) * 4];
            let mut left = [0u8; 3];
            for px in line.as_chunks::<4>().0 {
                for c in 0..3 {
                    let v = px[c] & mask;
                    raw.push(v.wrapping_sub(left[c]));
                    left[c] = v;
                }
            }
        }
        miniz_oxide::deflate::compress_to_vec(&raw, 1)
    }
    fn changed(&self, cur: &[u8], w: usize, (x, y, tw, th): (usize, usize, usize, usize)) -> bool {
        (y..y + th).any(|row| {
            let r = (row * w + x) * 4..(row * w + x + tw) * 4;
            cur[r.clone()] != self.prev[r]
        })
    }
    /// Сообщение с изменившимися плитками; None, если кадр не изменился.
    pub fn encode(&mut self, cur: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
        let full = self.size != (w, h);
        let list = tiles(w, h);
        let chunk = list.len().div_ceil(threads()).max(1);
        let this = &*self;
        let parts: Vec<Vec<(usize, usize, Vec<u8>)>> = thread::scope(|s| {
            let jobs: Vec<_> = list
                .chunks(chunk)
                .map(|part| {
                    s.spawn(move || {
                        part.iter()
                            .filter_map(|&(tx, ty)| {
                                let b = bounds(w, h, tx, ty);
                                (full || this.changed(cur, w, b))
                                    .then(|| (tx, ty, this.tile(cur, w, b)))
                            })
                            .collect()
                    })
                })
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap()).collect()
        });
        let count: usize = parts.iter().map(Vec::len).sum();
        if count == 0 {
            return None;
        }
        self.prev.clear();
        self.prev.extend_from_slice(cur);
        self.size = (w, h);
        let flags = if self.lossy { LOSSY } else { 0 };
        let mut out = header(flags, w, h, count);
        for (tx, ty, data) in parts.into_iter().flatten() {
            out.extend((tx as u16).to_le_bytes());
            out.extend((ty as u16).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend(data);
        }
        Some(out)
    }
    pub fn reset(&mut self) {
        self.size = (0, 0);
    }
}
fn header(flags: u8, w: usize, h: usize, count: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend(MAGIC);
    out.push(flags);
    out.extend((w as u16).to_le_bytes());
    out.extend((h as u16).to_le_bytes());
    out.extend((count as u32).to_le_bytes());
    out
}
/// Разобранный кадр. Тип пикселя выбирает показ: окну OnePC нужен свой цвет egui,
/// узлу и тестам хватает `[u8; 3]` (RGB).
pub struct Frame<P> {
    pub w: usize,
    pub h: usize,
    pub blocked: bool,
    /// (x, y, ширина, высота, пиксели)
    pub tiles: Vec<(usize, usize, usize, usize, Vec<P>)>,
}
/// Разбор кадра; `rgb` превращает канал R, G, B в пиксель показа.
pub fn decode<P: Send>(msg: &[u8], rgb: impl Fn(u8, u8, u8) -> P + Sync) -> Result<Frame<P>> {
    ensure!(msg.len() >= 13 && &msg[..4] == MAGIC, "Неверный кадр");
    let flags = msg[4];
    let w = u16::from_le_bytes([msg[5], msg[6]]) as usize;
    let h = u16::from_le_bytes([msg[7], msg[8]]) as usize;
    let count = u32::from_le_bytes(msg[9..13].try_into().unwrap()) as usize;
    let (cols, rows) = (w.div_ceil(TILE), h.div_ceil(TILE));
    ensure!(count <= cols * rows, "Неверное число плиток");
    let mut list = Vec::with_capacity(count);
    let mut at = 13;
    for _ in 0..count {
        ensure!(msg.len() >= at + 8, "Обрыв кадра");
        let tx = u16::from_le_bytes([msg[at], msg[at + 1]]) as usize;
        let ty = u16::from_le_bytes([msg[at + 2], msg[at + 3]]) as usize;
        let len = u32::from_le_bytes(msg[at + 4..at + 8].try_into().unwrap()) as usize;
        at += 8;
        ensure!(
            tx < cols && ty < rows && msg.len() >= at + len,
            "Неверная плитка"
        );
        list.push((tx, ty, &msg[at..at + len]));
        at += len;
    }
    let lossy = flags & LOSSY != 0;
    let chunk = list.len().div_ceil(threads()).max(1);
    let rgb = &rgb;
    let tiles = thread::scope(|s| -> Result<Vec<_>> {
        let jobs: Vec<_> = list
            .chunks(chunk)
            .map(|part| {
                s.spawn(move || -> Result<Vec<_>> {
                    part.iter()
                        .map(|&(tx, ty, data)| {
                            let (x, y, tw, th) = bounds(w, h, tx, ty);
                            let raw = miniz_oxide::inflate::decompress_to_vec_with_limit(
                                data,
                                tw * th * 3,
                            )
                            .map_err(|e| anyhow::anyhow!("Плитка: {e:?}"))?;
                            ensure!(raw.len() == tw * th * 3, "Неверный размер плитки");
                            let mut px = Vec::with_capacity(tw * th);
                            for line in raw.chunks_exact(tw * 3) {
                                let mut left = [0u8; 3];
                                for p in line.as_chunks::<3>().0 {
                                    for c in 0..3 {
                                        left[c] = left[c].wrapping_add(p[c]);
                                    }
                                    // Растянуть 5 бит обратно на весь диапазон 0–255.
                                    let v = |c: u8| if lossy { c | c >> 5 } else { c };
                                    px.push(rgb(v(left[2]), v(left[1]), v(left[0])));
                                }
                            }
                            Ok((x, y, tw, th, px))
                        })
                        .collect()
                })
            })
            .collect();
        let mut all = Vec::new();
        for j in jobs {
            all.extend(j.join().unwrap()?);
        }
        Ok(all)
    })?;
    Ok(Frame {
        w,
        h,
        blocked: flags & BLOCKED != 0,
        tiles,
    })
}

// ───────────────────────────── сервер ─────────────────────────────

/// Трансляция экрана этого ПК. Возвращает Ok, когда клиент закрыл окно.
pub fn serve_screen(c: &mut Channel, o: ScreenOpts, check: impl Fn() -> Result<()>) -> Result<()> {
    c.set_timeout(Duration::from_secs(20))?;
    let interval = Duration::from_secs_f64(1.0 / o.fps.clamp(1, 60) as f64);
    let mut grabber: Option<Grabber> = None;
    let mut enc = Encoder::new(o.lossy);
    let mut sent = Instant::now() - Duration::from_secs(5);
    loop {
        let start = Instant::now();
        check()?;
        if grabber.as_ref().is_none_or(Grabber::stale) {
            grabber = Grabber::new().ok();
            enc.reset();
        }
        let msg = match grabber.as_mut() {
            Some(g) => {
                let (w, h) = g.size();
                match g.grab() {
                    Ok(px) => enc.encode(px, w, h),
                    Err(_) => {
                        // Чужой рабочий стол: следующий доступный кадр уйдёт целиком.
                        enc.reset();
                        Some(header(BLOCKED, w, h, 0))
                    }
                }
            }
            None => Some(header(BLOCKED, 0, 0, 0)),
        };
        let msg = match msg {
            Some(m) if m[4] & BLOCKED == 0 || sent.elapsed() >= Duration::from_secs(1) => m,
            // Пустой кадр раз в секунду: клиент видит, что связь жива, а сервер — что клиент на месте.
            None if sent.elapsed() >= Duration::from_secs(1) => header(0, 0, 0, 0),
            _ => {
                thread::sleep(interval.saturating_sub(start.elapsed()));
                continue;
            }
        };
        if c.put_bytes(&msg).and_then(|_| c.recv()).is_err() {
            return Ok(());
        }
        sent = Instant::now();
        thread::sleep(interval.saturating_sub(start.elapsed()));
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum InputEvent {
    /// Доли ширины и высоты всего рабочего стола, 0..1.
    Move(f32, f32),
    /// 0 левая, 1 правая, 2 средняя, 3 и 4 боковые.
    Button(u8, bool),
    /// Деления колеса, 120 на щелчок: (по горизонтали, по вертикали).
    Wheel(i32, i32),
    Key(u16, bool),
    Text(String),
    Ping,
    ReleaseAll,
}
fn send(inputs: &[INPUT]) {
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
}
fn mouse(flags: u32, data: i32, dx: i32, dy: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
fn keyboard(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
/// Клавиши, которые Windows ждёт с флагом расширенной клавиатуры.
fn extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5
    )
}
fn button(b: u8, down: bool) -> INPUT {
    let (d, u, data) = match b {
        0 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        1 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        2 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        n => (
            MOUSEEVENTF_XDOWN,
            MOUSEEVENTF_XUP,
            if n == 3 { 1 } else { 2 },
        ),
    };
    mouse(if down { d } else { u }, data, 0, 0)
}
fn key(vk: u16, down: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
    if extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    keyboard(vk, scan, flags)
}
#[derive(Default)]
struct Held {
    keys: Vec<u16>,
    buttons: Vec<u8>,
}
impl Held {
    fn release(&mut self) {
        let mut list: Vec<INPUT> = self.keys.drain(..).map(|vk| key(vk, false)).collect();
        list.extend(self.buttons.drain(..).map(|b| button(b, false)));
        send(&list);
    }
}
fn inject(e: &InputEvent, held: &mut Held) {
    match e {
        InputEvent::Move(x, y) => {
            let (x, y) = (
                (x.clamp(0., 1.) * 65535.).round() as i32,
                (y.clamp(0., 1.) * 65535.).round() as i32,
            );
            send(&[mouse(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                0,
                x,
                y,
            )]);
        }
        &InputEvent::Button(b, down) if b <= 4 => {
            held.buttons.retain(|&v| v != b);
            if down {
                held.buttons.push(b);
            }
            send(&[button(b, down)]);
        }
        &InputEvent::Wheel(x, y) => {
            if y != 0 {
                send(&[mouse(MOUSEEVENTF_WHEEL, y.clamp(-1200, 1200), 0, 0)]);
            }
            if x != 0 {
                send(&[mouse(MOUSEEVENTF_HWHEEL, x.clamp(-1200, 1200), 0, 0)]);
            }
        }
        &InputEvent::Key(vk, down) if vk > 0 && vk < 0xFF => {
            held.keys.retain(|&v| v != vk);
            if down {
                held.keys.push(vk);
            }
            send(&[key(vk, down)]);
        }
        InputEvent::Text(s) => {
            let list: Vec<INPUT> = s
                .encode_utf16()
                .take(4096)
                .flat_map(|u| {
                    [
                        keyboard(0, u, KEYEVENTF_UNICODE),
                        keyboard(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                    ]
                })
                .collect();
            send(&list);
        }
        InputEvent::ReleaseAll => held.release(),
        _ => {}
    }
}
/// Приём ввода. Все нажатые клавиши и кнопки отпускаются при любом завершении,
/// иначе при обрыве на ПК мог бы «залипнуть» Ctrl или левая кнопка.
pub fn serve_input(c: &mut Channel, check: impl Fn() -> Result<()>) -> Result<()> {
    c.set_timeout(Duration::from_secs(10))?;
    let mut held = Held::default();
    let result = loop {
        let Ok(batch) = c.get::<Vec<InputEvent>>(256 * 1024) else {
            break Ok(());
        };
        if let Err(e) = check() {
            break Err(e);
        }
        for e in &batch {
            inject(e, &mut held);
        }
    };
    held.release();
    result
}
