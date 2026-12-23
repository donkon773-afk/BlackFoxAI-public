//! BlackFox Atlas: окно с атласом внутри. Порт не открывает, интернет нужен только шрифтам.
#![windows_subsystem = "windows"]
mod pages;
mod state;
mod system;

use state::State;
use std::{borrow::Cow, path::PathBuf};
use tao::{
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::{Fullscreen, WindowBuilder},
};
use wry::{http::Response, NewWindowResponse, WebContext, WebViewBuilder};

#[cfg(windows)]
const HOME: &str = "http://atlas.localhost";
#[cfg(not(windows))]
const HOME: &str = "atlas://localhost";

/// Внутри окна живёт только атлас. Ссылка наружу открывается в обычном браузере.
fn stays_inside(url: &str) -> bool {
    if url.strip_prefix(HOME).is_some_and(|rest| rest.starts_with('/')) {
        return true;
    }
    if url.starts_with("https://") {
        system::open(url);
    }
    false
}

fn main() {
    if let Err(e) = run() {
        system::fail(&format!("Атлас не открылся.\n\n{e}\n\nНужен Microsoft Edge WebView2 Runtime (в Windows 11 он уже есть)."));
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let data = system::data_dir();
    std::fs::create_dir_all(&data)?;
    let file = data.join("window.txt");
    let mut state = State::load(&file);
    let lang = state.lang.clone().unwrap_or_else(|| system::language().into());
    let folder: PathBuf = std::env::current_exe()?.with_file_name("atlas");

    let events = EventLoopBuilder::<String>::with_user_event().build();
    let mut wb = WindowBuilder::new()
        .with_title("BlackFox Atlas")
        .with_inner_size(PhysicalSize::new(state.size.0, state.size.1))
        .with_min_inner_size(LogicalSize::new(360.0, 420.0))
        .with_window_icon(system::icon())
        .with_visible(false);
    // Монитор могли отключить: место берётся, только если полоса заголовка на нём видна.
    let seen = |x: i32, y: i32| {
        events.available_monitors().any(|m| {
            let (p, s) = (m.position(), m.size());
            x + 200 >= p.x && x + 100 < p.x + s.width as i32 && y >= p.y - 10 && y + 40 < p.y + s.height as i32
        })
    };
    if let Some((x, y)) = state.pos.filter(|(x, y)| seen(*x, *y)) {
        wb = wb.with_position(PhysicalPosition::new(x, y));
    }
    let window = wb.build(&events)?;
    window.set_maximized(state.max);
    system::paint_title(&window, state.ground, state.on);

    let proxy = events.create_proxy();
    let mut context = WebContext::new(Some(data.join("web")));
    let (r, g, b) = state.ground;
    let _view = WebViewBuilder::new_with_web_context(&mut context)
        .with_background_color((r, g, b, 255))
        .with_devtools(false)
        .with_hotkeys_zoom(true)
        .with_initialization_script(include_str!("host.js"))
        .with_custom_protocol("atlas".into(), move |_, request| {
            let (code, body) = match pages::lang_of(request.uri().path()) {
                Some(lang) => (200, Cow::Owned(pages::load(lang, &folder).into_owned().into_bytes())),
                None => (404, Cow::Borrowed(&b""[..])),
            };
            Response::builder()
                .status(code)
                .header("Content-Type", "text/html; charset=utf-8")
                .header("Content-Security-Policy", pages::CSP)
                .header("Cache-Control", "no-store")
                .body(body)
                .unwrap()
        })
        .with_navigation_handler(|url| stays_inside(&url))
        .with_new_window_req_handler(|url, _| {
            stays_inside(&url);
            NewWindowResponse::Deny
        })
        .with_ipc_handler(move |m| drop(proxy.send_event(m.into_body())))
        .with_url(format!("{HOME}/atlas.{lang}.html"))
        .build(&window)?;
    window.set_visible(true);

    events.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(message) => {
                let mut words = message.split(' ');
                match (words.next(), words.next(), words.next()) {
                    (Some("lang"), Some(l), _) => state.lang = pages::known(l).map(Into::into),
                    (Some("ground"), Some(ground), Some(on)) => {
                        if let (Some(ground), Some(on)) = (state::rgb(ground), state::rgb(on)) {
                            (state.ground, state.on) = (ground, on);
                            system::paint_title(&window, ground, on);
                        }
                    }
                    (Some("fullscreen"), ..) if window.fullscreen().is_none() => window.set_fullscreen(Some(Fullscreen::Borderless(None))),
                    (Some("fullscreen" | "escape"), ..) => window.set_fullscreen(None),
                    _ => {}
                }
            }
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                    if window.fullscreen().is_some() || window.is_minimized() {
                        return;
                    }
                    state.max = window.is_maximized();
                    if !state.max {
                        let size = window.inner_size();
                        state.size = (size.width, size.height);
                        state.pos = window.outer_position().ok().map(|p| (p.x, p.y));
                    }
                }
                WindowEvent::CloseRequested => {
                    let _ = std::fs::write(&file, state.text());
                    *flow = ControlFlow::Exit;
                }
                _ => {}
            },
            _ => {}
        }
    })
}
