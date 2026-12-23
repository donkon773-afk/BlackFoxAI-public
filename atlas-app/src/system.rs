//! То немногое, что берётся у операционной системы напрямую.
use std::path::PathBuf;
use tao::window::{Icon, Window};

/// Папка настроек. BF_ATLAS_HOME подменяет её для проверок.
pub fn data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("BF_ATLAS_HOME") {
        return p.into();
    }
    let base = std::env::var_os(if cfg!(windows) { "LOCALAPPDATA" } else { "HOME" }).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    if cfg!(windows) { base.join("BlackFox").join("Atlas") } else { base.join(".blackfox-atlas") }
}

#[cfg(windows)]
mod win {
    use super::*;
    use tao::platform::windows::{IconExtWindows, WindowExtWindows};
    use windows::{
        core::{w, HSTRING},
        Win32::{
            Foundation::HWND,
            Globalization::GetUserDefaultUILanguage,
            Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR},
            UI::{
                Shell::ShellExecuteW,
                WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, SW_SHOWNORMAL},
            },
        },
    };

    pub fn open(url: &str) {
        unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL) };
    }

    pub fn fail(text: &str) {
        unsafe { MessageBoxW(None, &HSTRING::from(text), w!("BlackFox Atlas"), MB_ICONERROR) };
    }

    /// Язык интерфейса Windows; для остальных языков английский.
    pub fn language() -> &'static str {
        match unsafe { GetUserDefaultUILanguage() } & 0x3ff {
            0x19 => "ru",
            0x22 => "uk",
            _ => "en",
        }
    }

    pub fn icon() -> Option<Icon> {
        Icon::from_resource(1, None).ok()
    }

    /// Заголовок окна в цвет страницы. Windows 10 этого не умеет и просто откажет.
    pub fn paint_title(window: &Window, ground: (u8, u8, u8), on: (u8, u8, u8)) {
        let hwnd = HWND(window.hwnd() as _);
        for (what, c) in [(DWMWA_CAPTION_COLOR, ground), (DWMWA_TEXT_COLOR, on)] {
            let bgr = u32::from_le_bytes([c.0, c.1, c.2, 0]);
            let _ = unsafe { DwmSetWindowAttribute(hwnd, what, &bgr as *const u32 as _, 4) };
        }
    }
}
#[cfg(windows)]
pub use win::*;

#[cfg(not(windows))]
mod other {
    use super::*;
    pub fn open(url: &str) {
        let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let _ = std::process::Command::new(program).arg(url).spawn();
    }
    pub fn fail(text: &str) {
        eprintln!("{text}");
    }
    pub fn language() -> &'static str {
        let l = std::env::var("LANG").unwrap_or_default();
        crate::pages::known(l.get(..2).unwrap_or("")).unwrap_or("en")
    }
    pub fn icon() -> Option<Icon> {
        None
    }
    pub fn paint_title(_: &Window, _: (u8, u8, u8), _: (u8, u8, u8)) {}
}
#[cfg(not(windows))]
pub use other::*;
