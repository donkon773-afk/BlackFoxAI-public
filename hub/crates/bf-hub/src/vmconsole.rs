//! Прямой экран работающей машины VirtualBox: непрерывные кадры, мышь и клавиатура (hub_vmconsole.py `Consoles`,
//! `Helper`; hub_parts/31_toolbox.py `_toolbox_vm_console`).
//!
//! Обмен идёт с постоянным помощником `vm_console.ps1` (вшит в EXE, `hub/defaults/vm_console.ps1`), который держит
//! общий замок машины через COM: строка-команда JSON → строка-ответ JSON. Клавиши передаются физическими кодами
//! (set 1), раскладку выбирает гость. Пароль и защитные ворота — один раз на сессию и машину, а выключатель, роль и
//! живая сессия проверяются при каждом запросе.
//!
//! Подставной помощник для тестов — `BLACKFOX_VM_CONSOLE_COMMAND` (JSON-список аргументов, UUID машины добавляется
//! последним), как параметр `command` у `Helper` в Python.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Map, Value};

use super::{blocked, gate, machines, session_matches, VmErr};
use crate::api::Ctx;
use crate::app::{is_super_admin_role, App};
use crate::http::Resp;
use crate::maps::with_ok_false;
use crate::util::py_str;

const SCRIPT: &str = include_str!("../../../defaults/vm_console.ps1");
const IDLE_S: f64 = 90.0;
const MAX_EVENTS: usize = 200;
const MAX_PNG: usize = 16 * 1024 * 1024;

/// Ошибка экрана: Shown — текст ConsoleError/VMError для человека, Other — общий текст.
#[derive(Debug)]
pub enum ConErr {
    Shown(String),
    Other,
}

type Res<T> = Result<T, ConErr>;

fn con_err<T>(msg: impl Into<String>) -> Res<T> {
    Err(ConErr::Shown(msg.into()))
}

impl From<VmErr> for ConErr {
    fn from(e: VmErr) -> Self {
        match e {
            VmErr::Shown(m) => ConErr::Shown(m),
            // BudgetError — не VMError и не ConsoleError: общий текст
            VmErr::Budget(_) | VmErr::Other => ConErr::Other,
        }
    }
}

// ---- клавиши ---------------------------------------------------------------------------------------------------

const ROW: &str = "Escape Digit1 Digit2 Digit3 Digit4 Digit5 Digit6 Digit7 Digit8 Digit9 Digit0 Minus Equal Backspace Tab \
KeyQ KeyW KeyE KeyR KeyT KeyY KeyU KeyI KeyO KeyP BracketLeft BracketRight Enter ControlLeft \
KeyA KeyS KeyD KeyF KeyG KeyH KeyJ KeyK KeyL Semicolon Quote Backquote ShiftLeft Backslash \
KeyZ KeyX KeyC KeyV KeyB KeyN KeyM Comma Period Slash ShiftRight NumpadMultiply AltLeft Space CapsLock \
F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 NumLock ScrollLock Numpad7 Numpad8 Numpad9 NumpadSubtract \
Numpad4 Numpad5 Numpad6 NumpadAdd Numpad1 Numpad2 Numpad3 Numpad0 NumpadDecimal";

/// `_codes()`: KeyboardEvent.code → скан-коды set 1 (расширенные клавиши с префиксом 0xE0).
fn codes() -> &'static HashMap<&'static str, Vec<u8>> {
    static T: OnceLock<HashMap<&'static str, Vec<u8>>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = HashMap::new();
        for (offset, name) in ROW.split_whitespace().enumerate() {
            t.insert(name, vec![0x01 + offset as u8]);
        }
        t.insert("IntlBackslash", vec![0x56]);
        t.insert("F11", vec![0x57]);
        t.insert("F12", vec![0x58]);
        for (name, code) in [
            ("NumpadEnter", 0x1C),
            ("ControlRight", 0x1D),
            ("NumpadDivide", 0x35),
            ("AltRight", 0x38),
            ("Home", 0x47),
            ("ArrowUp", 0x48),
            ("PageUp", 0x49),
            ("ArrowLeft", 0x4B),
            ("ArrowRight", 0x4D),
            ("End", 0x4F),
            ("ArrowDown", 0x50),
            ("PageDown", 0x51),
            ("Insert", 0x52),
            ("Delete", 0x53),
            ("MetaLeft", 0x5B),
            ("MetaRight", 0x5C),
            ("ContextMenu", 0x5D),
        ] {
            t.insert(name, vec![0xE0, code]);
        }
        t
    })
}

/// `scancodes(code, down)`.
pub fn scancodes(code: &str, down: bool) -> Res<Vec<u8>> {
    let Some(c) = codes().get(code) else {
        return con_err("Эта клавиша не поддерживается");
    };
    let mut out = c.clone();
    if !down {
        let last = out.len() - 1;
        out[last] |= 0x80;
    }
    Ok(out)
}

fn plain(c: char) -> Option<String> {
    Some(match c {
        'a'..='z' => format!("Key{}", c.to_ascii_uppercase()),
        '0'..='9' => format!("Digit{c}"),
        ' ' => "Space".into(),
        '\n' => "Enter".into(),
        '\t' => "Tab".into(),
        '-' => "Minus".into(),
        '=' => "Equal".into(),
        '[' => "BracketLeft".into(),
        ']' => "BracketRight".into(),
        ';' => "Semicolon".into(),
        '\'' => "Quote".into(),
        '`' => "Backquote".into(),
        '\\' => "Backslash".into(),
        ',' => "Comma".into(),
        '.' => "Period".into(),
        '/' => "Slash".into(),
        _ => return None,
    })
}

fn shifted(c: char) -> Option<String> {
    if c.is_ascii_uppercase() {
        return Some(format!("Key{c}"));
    }
    if let Some(n) = ")!@#$%^&*(".chars().position(|x| x == c) {
        return Some(format!("Digit{n}"));
    }
    Some(
        match c {
            '_' => "Minus",
            '+' => "Equal",
            '{' => "BracketLeft",
            '}' => "BracketRight",
            ':' => "Semicolon",
            '"' => "Quote",
            '~' => "Backquote",
            '|' => "Backslash",
            '<' => "Comma",
            '>' => "Period",
            '?' => "Slash",
            _ => return None,
        }
        .into(),
    )
}

/// `text_codes(text)`: текст с экранной клавиатуры телефона или вставка — только знаки раскладки US.
pub fn text_codes(text: &str) -> Res<Vec<u8>> {
    let mut out = vec![];
    for c in text.replace("\r\n", "\n").replace('\r', "\n").chars() {
        if let Some(code) = plain(c) {
            out.extend(scancodes(&code, true)?);
            out.extend(scancodes(&code, false)?);
        } else if let Some(code) = shifted(c) {
            out.extend(scancodes("ShiftLeft", true)?);
            out.extend(scancodes(&code, true)?);
            out.extend(scancodes(&code, false)?);
            out.extend(scancodes("ShiftLeft", false)?);
        } else {
            return con_err(
                "Вставка текста поддерживает латиницу и знаки раскладки US. Русский печатайте клавишами: \
раскладку выбирает сама машина",
            );
        }
    }
    Ok(out)
}

/// `video_size(raw)`: размер экрана из `VideoMode="800,600,32"@0,0 1`.
pub fn video_size(raw: &HashMap<String, String>) -> (i64, i64) {
    let re = regex::Regex::new(r"(\d+),(\d+),\d+").expect("regex");
    if let Some(m) = raw.get("VideoMode").and_then(|v| re.captures(v)) {
        if let (Ok(w), Ok(h)) = (m[1].parse::<i64>(), m[2].parse::<i64>()) {
            if (64..=7680).contains(&w) && (64..=4320).contains(&h) {
                return (w, h);
            }
        }
    }
    (800, 600)
}

// ---- помощник --------------------------------------------------------------------------------------------------

/// Сценарий помощника на диске: `vm_console.ps1` в корне хаба (рабочая копия Python-хаба) или вшитая копия,
/// записанная в `data/vm_console.ps1`.
fn script_path(app: &App) -> Res<PathBuf> {
    let near = app.base.join("vm_console.ps1");
    if near.is_file() {
        return Ok(near);
    }
    let path = app.data_dir.join("vm_console.ps1");
    if std::fs::read(&path).ok().as_deref() != Some(SCRIPT.as_bytes()) {
        std::fs::write(&path, SCRIPT).map_err(|_| ConErr::Other)?;
    }
    Ok(path)
}

/// `Helper`: один процесс помощника, строка-команда → строка-ответ, с пределом ожидания.
struct Helper {
    proc: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Option<Vec<u8>>>,
}

impl Helper {
    fn start(app: &App, uuid: &str) -> Res<Helper> {
        let mut command: Vec<String> = match std::env::var("BLACKFOX_VM_CONSOLE_COMMAND") {
            Ok(raw) if !raw.is_empty() => serde_json::from_str::<Vec<String>>(&raw)
                .ok()
                .filter(|a| !a.is_empty() && a.iter().all(|s| !s.is_empty() && !s.contains('\0')))
                .ok_or_else(|| {
                    ConErr::Shown("Не удалось запустить помощник экрана машины".into())
                })?,
            _ => {
                let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
                let shell = PathBuf::from(root)
                    .join("System32/WindowsPowerShell/v1.0/powershell.exe")
                    .to_string_lossy()
                    .into_owned();
                vec![
                    shell,
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-ExecutionPolicy".into(),
                    "Bypass".into(),
                    "-File".into(),
                    script_path(app)?.to_string_lossy().into_owned(),
                    "-Uuid".into(),
                ]
            }
        };
        command.push(uuid.to_string());
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..])
            .env_clear()
            .envs(crate::toolbox::clean_env_pub())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let Ok(mut proc) = cmd.spawn() else {
            return con_err("Не удалось запустить помощник экрана машины");
        };
        let stdin = proc.stdin.take();
        let stdout = proc.stdout.take().expect("stdout");
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("vm-console-read".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = vec![];
                    match reader.read_until(b'\n', &mut line) {
                        Ok(n) if n > 0 => {
                            if tx.send(Some(line)).is_err() {
                                return;
                            }
                        }
                        _ => break,
                    }
                }
                let _ = tx.send(None);
            });
        let mut h = Helper {
            proc,
            stdin,
            lines: rx,
        };
        h.reply(20.0)?;
        Ok(h)
    }

    fn reply(&mut self, timeout: f64) -> Res<Value> {
        let reply = match self.lines.recv_timeout(Duration::from_secs_f64(timeout)) {
            Ok(Some(line)) => {
                let line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&line);
                serde_json::from_slice::<Value>(line).ok()
            }
            Ok(None) | Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
        };
        match reply {
            Some(v) if v.is_object() && crate::util::truthy(v.get("ok")) => Ok(v),
            _ => {
                self.close();
                con_err("Машина не отвечает на прямом экране. Проверьте, что она работает")
            }
        }
    }

    fn call(&mut self, command: &Value, timeout: f64) -> Res<Value> {
        // json.dumps(command) — только ASCII: в командах числа и латинские имена
        let line = format!("{command}\n");
        let sent = match self.stdin.as_mut() {
            Some(s) => s.write_all(line.as_bytes()).and_then(|_| s.flush()).is_ok(),
            None => false,
        };
        if !sent {
            self.close();
            return con_err("Соединение с экраном машины прервано");
        }
        self.reply(timeout)
    }

    fn alive(&mut self) -> bool {
        matches!(self.proc.try_wait(), Ok(None))
    }

    fn wait(&mut self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while Instant::now() < until {
            if !matches!(self.proc.try_wait(), Ok(None)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    fn close(&mut self) {
        if self.alive() {
            let asked = self
                .stdin
                .as_mut()
                .is_some_and(|s| s.write_all(b"{\"c\":\"quit\"}\n").and_then(|_| s.flush()).is_ok());
            if !asked || !self.wait(Duration::from_secs(3)) {
                // только собственный процесс помощника
                let _ = self.proc.kill();
                self.wait(Duration::from_secs(3));
            }
        }
        self.stdin = None;
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.close();
    }
}

// ---- экраны ----------------------------------------------------------------------------------------------------

struct Entry {
    helper: Helper,
    keys: BTreeSet<String>,
    buttons: i64,
    caps: Option<bool>,
    caps_at: f64,
    checked: f64,
    used: f64,
    size: (i64, i64),
    tablet: bool,
}

#[derive(Default)]
struct Consoles {
    rows: HashMap<String, Entry>,
}

fn consoles() -> MutexGuard<'static, Consoles> {
    static C: OnceLock<Mutex<Consoles>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Consoles::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Монотонные секунды (`time.monotonic`).
fn clock() -> f64 {
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_secs_f64()
}

static WATCHING: AtomicBool = AtomicBool::new(false);

/// `_watch`: раз в 5 с закрываются простаивающие экраны; поток живёт, пока есть открытые.
fn watch() {
    if WATCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("vm-console-watch".into())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_secs(5));
            let Some(app) = crate::app::global() else {
                WATCHING.store(false, Ordering::SeqCst);
                return;
            };
            let mut g = consoles();
            g.sweep(&app);
            if g.rows.is_empty() {
                WATCHING.store(false, Ordering::SeqCst);
                return;
            }
        });
}

/// Событие ввода: число `name` в пределах, по умолчанию 0 (`number`).
fn number(event: &Map<String, Value>, name: &str, low: i64, high: i64) -> Res<i64> {
    let v = match event.get(name) {
        None => return in_range(0, low, high),
        Some(v) => v,
    };
    match v.as_i64() {
        Some(n) if v.is_i64() || v.is_u64() => in_range(n, low, high),
        _ => con_err("Недопустимое значение ввода"),
    }
}

fn in_range(n: i64, low: i64, high: i64) -> Res<i64> {
    if (low..=high).contains(&n) {
        Ok(n)
    } else {
        con_err("Недопустимое значение ввода")
    }
}

/// Итог `_plan`: команды помощнику и новое состояние клавиш и кнопок.
struct Plan {
    batches: Vec<Value>,
    keys: BTreeSet<String>,
    buttons: i64,
}

/// `_plan(entry, events)`: вся пачка проверяется до первого события.
fn plan(size: (i64, i64), keys: &BTreeSet<String>, buttons: i64, events: &[Value]) -> Res<Plan> {
    let (width, height) = size;
    let mut keys = keys.clone();
    let mut buttons = buttons;
    let mut batches: Vec<Value> = vec![];
    fn mouse(batches: &mut Vec<Value>, absolute: bool, value: Value) {
        if let Some(last) = batches.last_mut() {
            if last["c"] == "mouse" && last["absolute"] == json!(absolute) {
                last["events"].as_array_mut().expect("events").push(value);
                return;
            }
        }
        batches.push(json!({"c": "mouse", "absolute": absolute, "events": [value]}));
    }
    fn scan(batches: &mut Vec<Value>, codes: Vec<u8>) {
        if let Some(last) = batches.last_mut() {
            if last["c"] == "scan" {
                let arr = last["codes"].as_array_mut().expect("codes");
                arr.extend(codes.iter().map(|c| json!(c)));
                return;
            }
        }
        batches.push(json!({"c": "scan", "codes": codes}));
    }
    for event in events {
        let Some(event) = event.as_object() else {
            return con_err("Событие должно быть объектом");
        };
        match event.get("type").and_then(Value::as_str) {
            Some("mouse") => {
                let x = number(event, "x", 0, width - 1)?;
                let y = number(event, "y", 0, height - 1)?;
                buttons = number(event, "buttons", 0, 7)?;
                let wheel = number(event, "wheel", -1, 1)?;
                mouse(&mut batches, true, json!([x + 1, y + 1, wheel, buttons]));
            }
            Some("relative") => {
                buttons = number(event, "buttons", 0, 7)?;
                let dx = number(event, "dx", -2000, 2000)?;
                let dy = number(event, "dy", -2000, 2000)?;
                let wheel = number(event, "wheel", -1, 1)?;
                mouse(&mut batches, false, json!([dx, dy, wheel, buttons]));
            }
            Some("key") => {
                let (Some(Value::String(code)), Some(Value::Bool(down))) =
                    (event.get("code"), event.get("down"))
                else {
                    return con_err("Клавиша задаётся кодом и признаком нажатия");
                };
                scan(&mut batches, scancodes(code, *down)?);
                if *down {
                    keys.insert(code.clone());
                } else {
                    keys.remove(code);
                }
            }
            Some("text") => {
                let text = match event.get("text") {
                    Some(Value::String(t)) if (1..=1000).contains(&t.chars().count()) => t,
                    _ => return con_err("Текст — от 1 до 1000 знаков"),
                };
                scan(&mut batches, text_codes(text)?);
            }
            Some("release") => {
                if !keys.is_empty() {
                    let mut all = vec![];
                    for code in &keys {
                        all.extend(scancodes(code, false)?);
                    }
                    scan(&mut batches, all);
                    keys.clear();
                }
                if buttons != 0 {
                    mouse(&mut batches, false, json!([0, 0, 0, 0]));
                    buttons = 0;
                }
            }
            _ => return con_err("Неизвестный вид события ввода"),
        }
    }
    Ok(Plan {
        batches,
        keys,
        buttons,
    })
}

impl Consoles {
    /// `_get(ident)`: живой помощник и свежие сведения о машине (состояние и размер экрана не чаще раза в 1,5 с).
    fn get(&mut self, app: &App, ident: &str) -> Res<()> {
        if blocked(app) {
            self.close_all();
            return con_err("Выключатель безопасности включён");
        }
        let now = clock();
        let stale = self
            .rows
            .get(ident)
            .is_none_or(|e| now - e.checked >= 1.5);
        if stale {
            let m = machines().map_err(ConErr::Shown)?;
            let (row, raw) = m.info(app, &json!(ident))?;
            m.allowed(app, &row)?;
            if row["state"] != "running" {
                self.close(ident);
                return con_err("Прямой экран доступен только у работающей машины");
            }
            let dead = match self.rows.get_mut(ident) {
                None => true,
                Some(e) => !e.helper.alive(),
            };
            if dead {
                if !self.rows.contains_key(ident) && self.rows.len() >= 4 {
                    return con_err("Открыто слишком много экранов машин");
                }
                let helper = Helper::start(app, &py_str(&row["id"]))?;
                self.rows.insert(
                    ident.to_string(),
                    Entry {
                        helper,
                        keys: BTreeSet::new(),
                        buttons: 0,
                        caps: None,
                        caps_at: -10.0,
                        checked: now,
                        used: now,
                        size: (800, 600),
                        tablet: false,
                    },
                );
                watch();
            }
            let e = self.rows.get_mut(ident).expect("строка экрана");
            e.checked = now;
            e.size = video_size(&raw);
            e.tablet = raw.get("hidpointing").map(String::as_str) == Some("usbtablet");
        }
        if let Some(e) = self.rows.get_mut(ident) {
            e.used = now;
        }
        Ok(())
    }

    /// `_call`: отказ помощника снимает экран из списка.
    fn call(&mut self, ident: &str, command: &Value) -> Res<Value> {
        let Some(e) = self.rows.get_mut(ident) else {
            return Err(ConErr::Other);
        };
        match e.helper.call(command, 10.0) {
            Ok(v) => Ok(v),
            Err(err) => {
                self.rows.remove(ident);
                Err(err)
            }
        }
    }

    fn frame(&mut self, app: &App, ident: &str, since: Option<&str>) -> Res<Value> {
        self.get(app, ident)?;
        let (width, height) = self.rows[ident].size;
        let reply = self.call(ident, &json!({"c": "frame", "w": width, "h": height}))?;
        let data = base64::engine::general_purpose::STANDARD
            .decode(reply.get("png").and_then(Value::as_str).unwrap_or(""))
            .map_err(|_| ConErr::Other)?;
        if !(24..=MAX_PNG).contains(&data.len()) || &data[..8] != b"\x89PNG\r\n\x1a\n" {
            return con_err("Машина не вернула кадр");
        }
        if clock() - self.rows[ident].caps_at >= 2.0 {
            let reply = self.call(ident, &json!({"c": "caps"}))?;
            let e = self.rows.get_mut(ident).expect("строка экрана");
            e.caps = Some(crate::util::truthy(reply.get("absolute")));
            e.caps_at = clock();
        }
        let digest = bf_proto::util::sha256_hex(&data)[..24].to_string();
        let changed = since != Some(digest.as_str());
        let w = u32::from_be_bytes(data[16..20].try_into().expect("4 байта"));
        let h = u32::from_be_bytes(data[20..24].try_into().expect("4 байта"));
        let e = &self.rows[ident];
        let png = if changed {
            base64::engine::general_purpose::STANDARD.encode(&data)
        } else {
            String::new()
        };
        Ok(json!({"w": w, "h": h, "seq": digest, "changed": changed, "png_b64": png,
            "absolute": e.caps, "tablet": e.tablet}))
    }

    fn input(&mut self, app: &App, ident: &str, events: Option<&Value>) -> Res<Value> {
        let events = match events.and_then(Value::as_array) {
            Some(a) if (1..=MAX_EVENTS).contains(&a.len()) => a,
            _ => return con_err(format!("Передайте от 1 до {MAX_EVENTS} событий ввода")),
        };
        self.get(app, ident)?;
        let e = &self.rows[ident];
        let p = plan(e.size, &e.keys, e.buttons, events)?;
        let e = self.rows.get_mut(ident).expect("строка экрана");
        e.keys = p.keys;
        e.buttons = p.buttons;
        for command in &p.batches {
            self.call(ident, command)?;
        }
        Ok(json!({}))
    }

    fn close(&mut self, ident: &str) {
        if let Some(mut e) = self.rows.remove(ident) {
            if (!e.keys.is_empty() || e.buttons != 0) && e.helper.alive() {
                // не оставлять в госте «залипшие» клавиши
                if let Ok(p) = plan(e.size, &e.keys, e.buttons, &[json!({"type": "release"})]) {
                    for command in &p.batches {
                        if e.helper.call(command, 3.0).is_err() {
                            break;
                        }
                    }
                }
            }
            e.helper.close();
        }
    }

    fn close_all(&mut self) {
        let ids: Vec<String> = self.rows.keys().cloned().collect();
        for id in ids {
            self.close(&id);
        }
    }

    fn sweep(&mut self, app: &App) {
        let now = clock();
        let halted = blocked(app);
        let ids: Vec<String> = self
            .rows
            .iter_mut()
            .filter_map(|(id, e)| {
                (halted || now - e.used > IDLE_S || !e.helper.alive()).then(|| id.clone())
            })
            .collect();
        for id in ids {
            self.close(&id);
        }
    }
}

/// Kill-switch: открытые экраны закрываются сразу (в Python — при следующем запросе экрана или обходе раз в 5 с).
pub fn close_all() {
    consoles().close_all();
}

// ---- маршрут ---------------------------------------------------------------------------------------------------

/// `_VM_CONSOLE_CONFIRMED` (`_Recent(512)`): (ключ сессии, машина) — пароль уже повторён, ворота пройдены.
fn confirmed() -> MutexGuard<'static, VecDeque<(String, String)>> {
    static C: OnceLock<Mutex<VecDeque<(String, String)>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(VecDeque::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// `_toolbox_vm_console`.
pub fn action(c: &Ctx<'_>, body: &Value, action: &str, role: &str, who: &str) -> Resp {
    let ip = c.ip().to_string();
    let session = session_matches(c, role);
    let Some(session) = session.filter(|_| is_super_admin_role(Some(role))) else {
        c.app.audit("vm_denied", &ip, action, role);
        return Resp::json(
            403,
            &json!({"ok": false, "error": "Машины доступны только вошедшему супер-админу"}),
        );
    };
    if crate::exec::halted(c.app) {
        close_all();
        return with_ok_false(crate::maps::halted_resp(c.app));
    }
    let ident = match body.get("id") {
        Some(Value::String(s)) if s.chars().count() <= 256 => s.clone(),
        _ => return Resp::json(400, &json!({"ok": false, "error": "Выберите машину"})),
    };
    let key = (
        py_str(session.get("key").unwrap_or(&Value::Null)),
        ident.clone(),
    );
    let known = confirmed().contains(&key);
    let writing = action == "vm_console_input";
    if let Some(r) = c
        .app
        .require_super(c.req, writing && !known, "Прямой ввод в машину")
    {
        return with_ok_false(r);
    }
    if writing && !known {
        if !c.app.sec().stepup_ok(&App::session_token(c.req).0) {
            return Resp::json(
                403,
                &json!({"ok": false, "error": "stepup_required", "message": "Повторите пароль владельца для управления машиной"}),
            );
        }
        if let Some(r) = gate(c, role, who, "vm_input", json!({"id": ident})) {
            return r;
        }
        {
            let mut g = confirmed();
            g.retain(|k| *k != key);
            while g.len() >= 512 {
                g.pop_front();
            }
            g.push_back(key);
        }
        // без нажатий и текста
        c.app.audit(
            "vm_console_input",
            &ip,
            &format!("прямой ввод: {}", crate::util::clip(&ident, 100)),
            role,
        );
    }
    let res = match action {
        "vm_console" => consoles().frame(c.app, &ident, body.get("since").and_then(Value::as_str)),
        "vm_console_input" => consoles().input(c.app, &ident, body.get("events")),
        "vm_console_close" => {
            consoles().close(&ident);
            Ok(json!({}))
        }
        _ => {
            return Resp::json(
                400,
                &json!({"ok": false, "error": "Неизвестное действие экрана"}),
            )
        }
    };
    match res {
        Ok(mut v) => {
            v["ok"] = json!(true);
            Resp::json(200, &v)
        }
        Err(e) => {
            let msg = match e {
                ConErr::Shown(m) => m,
                ConErr::Other => "Не удалось выполнить действие с экраном машины".into(),
            };
            Resp::json(400, &json!({"ok": false, "error": msg}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err_text<T>(r: Res<T>) -> String {
        match r {
            Err(ConErr::Shown(m)) => m,
            _ => String::new(),
        }
    }

    /// tests/test_live_screen.py `test_scancodes_and_text`.
    #[test]
    fn scancodes_and_text() {
        assert_eq!(scancodes("KeyA", true).unwrap(), [0x1E]);
        assert_eq!(scancodes("KeyA", false).unwrap(), [0x9E]);
        assert_eq!(scancodes("ArrowUp", false).unwrap(), [0xE0, 0xC8]);
        assert_eq!(scancodes("F12", true).unwrap(), [0x58]);
        assert_eq!(scancodes("Delete", true).unwrap(), [0xE0, 0x53]);
        assert_eq!(scancodes("NumpadDecimal", true).unwrap(), [0x53]);
        assert_eq!(scancodes("Space", true).unwrap(), [0x39]);
        assert_eq!(
            text_codes("aA").unwrap(),
            [0x1E, 0x9E, 0x2A, 0x1E, 0x9E, 0xAA]
        );
        assert_eq!(text_codes("\r\n").unwrap(), [0x1C, 0x9C]);
        assert_eq!(text_codes("!").unwrap(), [0x2A, 0x02, 0x82, 0xAA]);
        let raw = HashMap::from([("VideoMode".to_string(), "800,600,32\"@0,0 1".to_string())]);
        assert_eq!(video_size(&raw), (800, 600));
        let big = HashMap::from([("VideoMode".to_string(), "1920,1080,32".to_string())]);
        assert_eq!(video_size(&big), (1920, 1080));
        assert_eq!(video_size(&HashMap::new()), (800, 600));
        assert!(text_codes("ж").is_err() && text_codes("\0").is_err());
        assert!(scancodes("Bogus", true).is_err());
    }

    /// tests/test_live_screen.py `test_frames_input_and_release`, `test_bad_batch_sends_nothing` (план пачки).
    #[test]
    fn plan_batches_and_release() {
        let none = BTreeSet::new();
        let p = plan(
            (800, 600),
            &none,
            0,
            &[
                json!({"type": "mouse", "x": 0, "y": 599, "buttons": 1}),
                json!({"type": "mouse", "x": 5, "y": 5, "buttons": 0, "wheel": 1}),
                json!({"type": "key", "code": "ControlLeft", "down": true}),
                json!({"type": "text", "text": "ls\n"}),
            ],
        )
        .unwrap();
        assert_eq!(
            p.batches[0],
            json!({"c": "mouse", "absolute": true, "events": [[1, 600, 0, 1], [6, 6, 1, 0]]})
        );
        assert_eq!(p.batches[1]["c"], "scan");
        assert_eq!(p.batches[1]["codes"][0], 0x1D);
        assert_eq!(p.batches.len(), 2);
        assert!(p.keys.contains("ControlLeft") && p.buttons == 0);
        let r = plan((800, 600), &p.keys, 0, &[json!({"type": "release"})]).unwrap();
        assert_eq!(r.batches, vec![json!({"c": "scan", "codes": [0x9D]})]);
        assert!(r.keys.is_empty());
        let r = plan(
            (800, 600),
            &none,
            0,
            &[json!({"type": "relative", "dx": -3, "dy": 4, "buttons": 0})],
        )
        .unwrap();
        assert_eq!(
            r.batches,
            vec![json!({"c": "mouse", "absolute": false, "events": [[-3, 4, 0, 0]]})]
        );
        // нажатая кнопка мыши отпускается относительным событием
        let r = plan((800, 600), &none, 1, &[json!({"type": "release"})]).unwrap();
        assert_eq!(
            r.batches,
            vec![json!({"c": "mouse", "absolute": false, "events": [[0, 0, 0, 0]]})]
        );
        let good = json!({"type": "key", "code": "KeyA", "down": true});
        for bad in [
            json!({"type": "mouse", "x": 800, "y": 0}),
            json!({"type": "mouse", "x": 1, "y": 1, "buttons": 8}),
            json!({"type": "mouse", "x": 1.0, "y": 1}),
            json!({"type": "mouse", "x": true, "y": 1}),
            json!({"type": "key", "code": "Nope", "down": true}),
            json!({"type": "key", "code": "KeyA", "down": 1}),
            json!({"type": "text", "text": "привет"}),
            json!({"type": "text", "text": ""}),
            json!({"type": "reboot"}),
            json!("x"),
        ] {
            assert!(plan((800, 600), &none, 0, &[good.clone(), bad.clone()]).is_err(), "{bad}");
        }
        assert_eq!(
            err_text(plan((800, 600), &none, 0, &[json!({"type": "reboot"})])),
            "Неизвестный вид события ввода"
        );
    }
}
