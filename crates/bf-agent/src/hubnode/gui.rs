//! Dev Mode (`gui_*`) на узле: снимок рабочего стола (GDI → PNG), щелчок, ввод текста (SendInput Unicode),
//! клавиши из белого списка — `run_gui_action`, `_run_gui_action`, `gui_capture_size`, `gui_png`
//! (node_agent.py стр. ~2700–3010).
//!
//! «Человеческий» бэкенд (`BLACKFOX_GUI_BACKEND=human`: плавное движение, прокрутка, перетаскивание,
//! правая кнопка) в bf-agent не перенесён — эти действия отвечают отказом, как Python без него.

use serde_json::{Value, json};

fn err(m: impl Into<String>) -> Value {
    json!({"ok": false, "error": m.into()})
}

/// `gui_capture_size`: ограничения влияют только на картинку.
pub fn capture_size(width: i32, height: i32, args: &Value) -> Result<(i32, i32), String> {
    let lim = |k: &str, d: i32| -> Result<i32, String> {
        match args.get(k) {
            None => Ok(d),
            Some(v) => v
                .as_i64()
                .filter(|x| v.is_i64() && (1..=16000).contains(x))
                .map(|x| x as i32)
                .ok_or_else(|| "Invalid screenshot bounds".to_string()),
        }
    };
    let (mw, mh) = (lim("max_width", width)?, lim("max_height", height)?);
    let ratio = (1.0f64).min(mw as f64 / width as f64).min(mh as f64 / height as f64);
    Ok((((width as f64 * ratio) as i32).max(1), ((height as f64 * ratio) as i32).max(1)))
}

/// `gui_png`: DIB снизу вверх (BGRA) → PNG RGB.
pub fn png(bgra: &[u8], width: usize, height: usize) -> Vec<u8> {
    let stride = width * 4;
    let mut raw = Vec::with_capacity((width * 3 + 1) * height);
    for y in 0..height {
        raw.push(0);
        let row = &bgra[(height - y - 1) * stride..(height - y) * stride];
        for px in row.chunks_exact(4) {
            raw.extend_from_slice(&[px[2], px[1], px[0]]);
        }
    }
    let chunk = |kind: &[u8], payload: &[u8], out: &mut Vec<u8>| {
        out.extend((payload.len() as u32).to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(payload);
        out.extend_from_slice(&c);
        out.extend(crc32fast::hash(&c).to_be_bytes());
    };
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = (width as u32).to_be_bytes().to_vec();
    ihdr.extend((height as u32).to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr, &mut out);
    chunk(b"IDAT", &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6), &mut out);
    chunk(b"IEND", b"", &mut out);
    out
}

#[cfg(not(windows))]
pub fn run(_action: &str, _args: &Value) -> Value {
    err("Dev Mode пока поддерживается только на Windows")
}

#[cfg(windows)]
pub fn run(action: &str, args: &Value) -> Value {
    use windows_sys::Win32::UI::HiDpi::SetThreadDpiAwarenessContext;
    // физические пиксели, как у человека за этим экраном; DPI процесса не меняется
    let prev = unsafe { SetThreadDpiAwarenessContext(-4isize as _) };
    let r = win::run(action, args);
    if !prev.is_null() {
        unsafe { SetThreadDpiAwarenessContext(prev) };
    }
    r
}

#[cfg(windows)]
mod win {
    use super::*;
    use base64::Engine;
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetSystemMetrics, SetCursorPos};

    pub fn run(action: &str, args: &Value) -> Value {
        if let Ok(t) = std::env::var("BLACKFOX_GUI_TARGET_HWND") {
            let fg = unsafe { GetForegroundWindow() } as usize;
            match t.trim().parse::<usize>() {
                Ok(v) if v == fg => {}
                Ok(_) => return err("Target window lost foreground; action stopped"),
                Err(_) => return err("Target foreground could not be verified; action stopped"),
            }
        }
        let mut sid = 0u32;
        if unsafe { ProcessIdToSessionId(std::process::id(), &mut sid) } == 0 || sid == 0 {
            return err("Dev Mode требует интерактивную пользовательскую сессию Windows; служба Session 0 не поддерживается");
        }
        let desk = unsafe { OpenInputDesktop(0, 0, 0x0001) };
        if desk.is_null() {
            return err("не удалось открыть активный рабочий стол Windows");
        }
        let mut name = [0u16; 128];
        let mut need = 0u32;
        unsafe {
            GetUserObjectInformationW(desk, UOI_NAME, name.as_mut_ptr().cast(), (name.len() * 2) as u32, &mut need);
            CloseDesktop(desk);
        }
        let n = String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(0)]);
        if n.to_lowercase() != "default" {
            return err(format!("активен защищённый или заблокированный рабочий стол Windows ({n}); Dev Mode остановлен"));
        }
        let backend = std::env::var("BLACKFOX_GUI_BACKEND").unwrap_or_else(|_| "native".into()).to_lowercase();
        let (w, h) = unsafe { (GetSystemMetrics(0), GetSystemMetrics(1)) };
        if action != "gui_screenshot"
            && [("screen_width", w), ("screen_height", h)]
                .iter()
                .any(|(k, a)| args.get(*k).is_some_and(|v| v.as_i64() != Some(*a as i64)))
        {
            return err("Desktop dimensions changed; request a fresh screenshot");
        }
        if backend == "human" && action != "gui_screenshot" {
            return err("человеческий бэкенд Dev Mode (BLACKFOX_GUI_BACKEND=human) в bf-agent не перенесён");
        }
        if backend != "native" && backend != "human" {
            return err("Unknown BLACKFOX_GUI_BACKEND");
        }
        let button = args.get("button").and_then(Value::as_str).unwrap_or("left");
        if ["gui_move", "gui_scroll", "gui_drag"].contains(&action) || (action == "gui_click" && button != "left") {
            return err("This action requires BLACKFOX_GUI_BACKEND=human on the target node");
        }
        match action {
            "gui_screenshot" => screenshot(w, h, args),
            "gui_click" => {
                let x = args.get("x").and_then(super::super::py_int).unwrap_or(-1);
                let y = args.get("y").and_then(super::super::py_int).unwrap_or(-1);
                let clicks = args.get("clicks").and_then(super::super::py_int).unwrap_or(1).clamp(1, 2);
                if !(0..w as i64).contains(&x) || !(0..h as i64).contains(&y) {
                    return err(format!("координаты вне экрана {w}x{h}"));
                }
                if unsafe { SetCursorPos(x as i32, y as i32) } == 0 {
                    return err("не удалось переместить указатель");
                }
                for _ in 0..clicks {
                    unsafe {
                        mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0);
                        mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
                json!({"ok": true, "output": {"action": "click", "x": x, "y": y, "clicks": clicks}})
            }
            "gui_type" => {
                let text = super::super::py_str(args.get("text").unwrap_or(&Value::Null));
                if text.is_empty() || text.chars().count() > 2000 {
                    return err("text обязателен и ограничен 2000 символами");
                }
                let mut ev = vec![];
                for unit in text.encode_utf16() {
                    for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
                        ev.push(INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: 0, wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
                        });
                    }
                }
                let sent = unsafe { SendInput(ev.len() as u32, ev.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
                if sent as usize != ev.len() {
                    return err(format!("Windows приняла только {sent} из {} событий ввода", ev.len()));
                }
                json!({"ok": true, "output": {"action": "type", "characters": text.chars().count()}})
            }
            "gui_key" => {
                let key = super::super::py_str(args.get("key").unwrap_or(&Value::Null)).to_uppercase().replace(' ', "");
                let vk: u8 = match key.as_str() {
                    "ENTER" => 0x0D, "TAB" => 0x09, "ESC" => 0x1B, "UP" => 0x26, "DOWN" => 0x28, "LEFT" => 0x25, "RIGHT" => 0x27,
                    "BACKSPACE" => 0x08, "DELETE" => 0x2E, "SPACE" => 0x20, "F5" => 0x74, "CTRL+L" => 0x4C, "CTRL+A" => 0x41,
                    "CTRL+C" => 0x43, "CTRL+V" => 0x56, "CTRL+S" => 0x53, "CTRL+W" => 0x57, "CTRL+SHIFT+N" => 0x4E,
                    "CTRL+SHIFT+P" => 0x50, "ALT+F4" => 0x73,
                    _ => return err("неподдерживаемая клавиша; разрешены ENTER, TAB, ESC, стрелки, BACKSPACE, DELETE, SPACE, F5, CTRL+L/A/C/V/S/W, CTRL+SHIFT+N/P и ALT+F4"),
                };
                let mut mods: Vec<u8> = if key.starts_with("CTRL+") { vec![0x11] } else if key.starts_with("ALT+") { vec![0x12] } else { vec![] };
                if key.contains("+SHIFT+") {
                    mods.push(0x10);
                }
                unsafe {
                    for m in &mods {
                        keybd_event(*m, 0, 0, 0);
                    }
                    keybd_event(vk, 0, 0, 0);
                    keybd_event(vk, 0, KEYEVENTF_KEYUP, 0);
                    for m in mods.iter().rev() {
                        keybd_event(*m, 0, KEYEVENTF_KEYUP, 0);
                    }
                }
                json!({"ok": true, "output": {"action": "key", "key": key}})
            }
            _ => err("неизвестное действие Dev Mode"),
        }
    }

    fn screenshot(sw: i32, sh: i32, args: &Value) -> Value {
        if sw < 1 || sh < 1 || sw as i64 * sh as i64 > 16_000_000 {
            return err("не удалось определить безопасный размер рабочего стола");
        }
        let (w, h) = match capture_size(sw, sh, args) {
            Ok(x) => x,
            Err(e) => return err(format!("ошибка Dev Mode: {e}")),
        };
        unsafe {
            let hdc = GetDC(std::ptr::null_mut());
            let mem = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old = SelectObject(mem, bmp);
            let ok = if (w, h) != (sw, sh) {
                SetStretchBltMode(mem, HALFTONE);
                SetBrushOrgEx(mem, 0, 0, std::ptr::null_mut());
                StretchBlt(mem, 0, 0, w, h, hdc, 0, 0, sw, sh, SRCCOPY) != 0
            } else {
                BitBlt(mem, 0, 0, w, h, hdc, 0, 0, SRCCOPY | CAPTUREBLT) != 0 || BitBlt(mem, 0, 0, w, h, hdc, 0, 0, SRCCOPY) != 0
            };
            let mut result = err("не удалось снять рабочий стол");
            if ok {
                let mut info: BITMAPINFO = std::mem::zeroed();
                info.bmiHeader = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: 0,
                    biSizeImage: (w * h * 4) as u32,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                };
                let mut px = vec![0u8; (w * h * 4) as usize];
                SelectObject(mem, old);
                if GetDIBits(hdc, bmp, 0, h as u32, px.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS) == 0 {
                    result = err("не удалось прочитать пиксели рабочего стола");
                } else {
                    let data = png(&px, w as usize, h as usize);
                    result = json!({"ok": true, "output": {"data_url": format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(data)),
                        "width": w, "height": h, "screen_width": sw, "screen_height": sh, "backend": "gdi"}});
                }
            }
            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), hdc);
            result
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_and_bounds() {
        let px = [0u8, 0, 255, 255, 0, 255, 0, 255]; // 2×1 BGRA: красный, зелёный
        let p = png(&px, 2, 1);
        assert!(p.starts_with(b"\x89PNG\r\n\x1a\n") && p.ends_with(&crc32fast::hash(b"IEND").to_be_bytes()));
        assert_eq!(capture_size(1920, 1080, &json!({})).unwrap(), (1920, 1080));
        assert_eq!(capture_size(1920, 1080, &json!({"max_width": 960})).unwrap(), (960, 540));
        assert!(capture_size(1920, 1080, &json!({"max_width": 0})).is_err());
        assert!(capture_size(1920, 1080, &json!({"max_width": "9"})).is_err());
    }
}
