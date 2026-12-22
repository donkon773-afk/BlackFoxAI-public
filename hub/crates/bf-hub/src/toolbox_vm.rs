//! Машины хаба во вкладке «Инструменты»: действия `vm_*` POST /api/toolbox (hub_vm.py `Machines`,
//! hub_parts/31_toolbox.py `_toolbox_vm_action`, `_save_machines`, `_vm_guest_*`).
//!
//! Ограниченный набор команд VBoxManage без оболочки (или подставная команда из `BLACKFOX_VM_COMMAND`, как в
//! Python), машины devai-* не меняются, все изменения — вошедший супер-админ с повторным паролем, kill-switch и
//! danger_gate; по kill-switch и в режиме «Игра» работающие машины сохраняются. Прямой экран (`vm_console*`,
//! hub_vmconsole) — модуль vmconsole, мастерская (`Workshop`, `create_workshop`) — модуль workshop.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Map, Value};

use crate::api::Ctx;
use crate::app::{is_super_admin_role, App};
use crate::exec::DangerCtx;
use crate::http::Resp;
use crate::maps::with_ok_false;
use crate::util::{py_str, truthy};

#[path = "vmconsole.rs"]
pub mod console;
#[path = "workshop.rs"]
pub mod workshop;

const READ_ACTIONS: [&str; 3] = ["vm_list", "vm_snapshots", "vm_screen"];
const TITLES: [&str; 14] = [
    "vm_list",
    "vm_start",
    "vm_pause",
    "vm_resume",
    "vm_save",
    "vm_poweroff",
    "vm_snapshots",
    "vm_snapshot_take",
    "vm_snapshot_restore",
    "vm_snapshot_delete",
    "vm_screen",
    "vm_input",
    "vm_exec",
    "vm_mouse_tablet",
];
const MAX_OUT: usize = 2 * 1024 * 1024;

fn state_title(s: &str) -> Option<&'static str> {
    Some(match s {
        "poweroff" => "Выключена",
        "saved" => "Сохранена",
        "running" => "Работает",
        "paused" => "На паузе",
        "aborted" => "Аварийно остановлена",
        "inaccessible" => "Недоступна",
        _ => return None,
    })
}

fn key_codes(k: &str) -> Option<&'static [u8]> {
    Some(match k {
        "Enter" => &[0x1c],
        "Tab" => &[0x0f],
        "Escape" => &[0x01],
        "Backspace" => &[0x0e],
        "Space" => &[0x39],
        "ArrowUp" => &[0xe0, 0x48],
        "ArrowDown" => &[0xe0, 0x50],
        "ArrowLeft" => &[0xe0, 0x4b],
        "ArrowRight" => &[0xe0, 0x4d],
        "Delete" => &[0xe0, 0x53],
        "Ctrl" => &[0x1d],
        "Alt" => &[0x38],
        "Shift" => &[0x2a],
        _ => return None,
    })
}

/// Ошибка машин: Shown — текст VMError/BudgetError для человека, Other — общий текст.
#[derive(Debug)]
enum VmErr {
    Shown(String),
    Budget(String),
    Other,
}

type Res<T> = Result<T, VmErr>;

fn vm_err<T>(msg: impl Into<String>) -> Res<T> {
    Err(VmErr::Shown(msg.into()))
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// `unquote`: кавычки по краям, `\\` и `\"` внутри.
fn unquote(v: &str) -> String {
    let v = v.trim();
    let v = if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        &v[1..v.len() - 1]
    } else {
        v
    };
    let mut out = String::new();
    let mut it = v.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' && matches!(it.peek(), Some('\\' | '"')) {
            out.push(it.next().unwrap());
        } else {
            out.push(c);
        }
    }
    out
}

fn machine_values(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in text.split(['\n', '\r']) {
        if let Some((k, v)) = line.split_once('=') {
            out.insert(unquote(k), unquote(v));
        }
    }
    out
}

/// Ключи в порядке вывода (для списка снимков).
fn machine_pairs(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for line in text.split(['\n', '\r']) {
        if let Some((k, v)) = line.split_once('=') {
            let (k, v) = (unquote(k), unquote(v));
            if let Some(slot) = out.iter_mut().find(|(n, _)| *n == k) {
                slot.1 = v;
            } else {
                out.push((k, v));
            }
        }
    }
    out
}

fn executable() -> Option<String> {
    let p = Path::new(r"C:\Program Files\Oracle\VirtualBox\VBoxManage.exe");
    if cfg!(windows) && p.is_file() {
        return Some(p.to_string_lossy().into_owned());
    }
    crate::toolbox::find_program_in_path("VBoxManage")
}

fn text_arg(v: Option<&Value>, label: &str, limit: usize, empty: bool) -> Res<String> {
    match v {
        Some(Value::String(s))
            if (empty || !s.is_empty()) && s.chars().count() <= limit && !s.contains('\0') =>
        {
            Ok(s.clone())
        }
        _ => vm_err(format!("{label}: недопустимое значение")),
    }
}

struct Machines {
    command: Option<Vec<String>>,
    lock: Mutex<()>,
}

/// Блокировка запусков с бюджетом (`hub_budget._lock`).
pub(crate) static BUDGET_LOCK: Mutex<()> = Mutex::new(());

fn machines() -> Result<&'static Machines, String> {
    static M: OnceLock<Result<Machines, String>> = OnceLock::new();
    M.get_or_init(|| {
        let command = match std::env::var("BLACKFOX_VM_COMMAND") {
            Ok(raw) if !raw.is_empty() => {
                let parsed: Option<Vec<String>> = serde_json::from_str::<Value>(&raw)
                    .ok()
                    .and_then(|v| v.as_array().cloned())
                    .filter(|a| !a.is_empty())
                    .and_then(|a| {
                        a.iter()
                            .map(|x| {
                                x.as_str()
                                    .filter(|s| !s.is_empty() && !s.contains('\0'))
                                    .map(String::from)
                            })
                            .collect()
                    });
                match parsed {
                    Some(c) => Some(c),
                    None => return Err("Команда управления машинами задана неверно".to_string()),
                }
            }
            _ => None,
        };
        Ok(Machines {
            command,
            lock: Mutex::new(()),
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn blocked(app: &App) -> bool {
    crate::exec::halted(app)
}

impl Machines {
    fn run(&self, app: &App, args: &[&str], timeout: u64, cancel: bool) -> Res<String> {
        let command = match &self.command {
            Some(c) => c.clone(),
            None => match executable() {
                Some(e) => vec![e],
                None => return vm_err("Средство управления машинами не установлено на хабе"),
            },
        };
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let Ok(mut child) = cmd.spawn() else {
            return vm_err("Не удалось запустить средство управления машинами");
        };
        let mut out = child.stdout.take().expect("stdout");
        let mut err = child.stderr.take().expect("stderr");
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (c1, c2) = (counter.clone(), counter.clone());
        let ro = std::thread::spawn(move || {
            let mut buf = vec![];
            let mut chunk = [0u8; 65536];
            while let Ok(n) = out.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                c1.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                if buf.len() <= MAX_OUT {
                    buf.extend_from_slice(&chunk[..n]);
                }
            }
            buf
        });
        let re = std::thread::spawn(move || {
            let mut chunk = [0u8; 65536];
            while let Ok(n) = err.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                c2.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let deadline = Instant::now() + Duration::from_secs(timeout);
        let fail = |child: &mut std::process::Child, msg: &str| -> Res<String> {
            // только свой VBoxManage, никогда не процесс самой машины
            let _ = child.kill();
            let _ = child.wait();
            vm_err(msg)
        };
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {}
                Err(_) => {
                    return fail(
                        &mut child,
                        "Не удалось запустить средство управления машинами",
                    )
                }
            }
            if cancel && blocked(app) {
                return fail(&mut child, "Выключатель безопасности включён");
            }
            if Instant::now() > deadline {
                return fail(
                    &mut child,
                    "Машина не ответила вовремя; проверьте её состояние",
                );
            }
            if counter.load(std::sync::atomic::Ordering::Relaxed) > MAX_OUT {
                return fail(&mut child, "Ответ машины слишком большой");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let stdout = ro.join().unwrap_or_default();
        let _ = re.join();
        if stdout.len() > MAX_OUT {
            return vm_err("Ответ машины слишком большой");
        }
        if !status.success() {
            return vm_err(
                "Команда машине не выполнена. Проверьте состояние машины и гостевые дополнения",
            );
        }
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    fn ids(&self, app: &App) -> Res<Vec<(String, String)>> {
        let re = regex::Regex::new(
            r#"^"(.*)"\s+\{([0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12})\}$"#,
        )
        .expect("regex");
        let mut rows = vec![];
        for line in self.run(app, &["list", "vms"], 30, false)?.lines() {
            if let Some(m) = re.captures(line.trim()) {
                rows.push((m[2].to_lowercase(), unquote(&format!("\"{}\"", &m[1]))));
            }
        }
        Ok(rows)
    }

    fn info(&self, app: &App, ident: &Value) -> Res<(Map<String, Value>, HashMap<String, String>)> {
        let ident = match ident {
            Value::String(s) if s.chars().count() <= 256 => s.clone(),
            _ => return vm_err("Выберите машину"),
        };
        let Some((uid, name)) = self
            .ids(app)?
            .into_iter()
            .find(|(u, n)| *u == ident || *n == ident)
        else {
            return vm_err("Машина не найдена в списке хаба");
        };
        let raw = machine_values(&self.run(
            app,
            &["showvminfo", &uid, "--machinereadable"],
            30,
            false,
        )?);
        if raw.get("VMState").map(String::as_str) == Some("inaccessible") {
            return vm_err("Машина недоступна");
        }
        let state = raw
            .get("VMState")
            .cloned()
            .unwrap_or_else(|| "unknown".into());
        let int = |k: &str| -> Res<i64> {
            match raw.get(k) {
                None => Ok(0),
                Some(v) => v.trim().parse::<i64>().map_err(|_| VmErr::Other),
            }
        };
        let ram = int("memory")?;
        let cpus = int("cpus")?;
        if !(4..=1_048_576).contains(&ram) || !(1..=1024).contains(&cpus) {
            return vm_err("Не удалось прочитать объём памяти или число ядер машины");
        }
        let mut warnings: Vec<Value> = vec![];
        if let Some(logdir) = raw.get("LogFldr").filter(|s| !s.is_empty()) {
            match std::fs::File::open(PathBuf::from(logdir).join("VBox.log")) {
                Ok(f) => {
                    let mut buf = vec![];
                    let _ = f.take(4 * 1024 * 1024).read_to_end(&mut buf);
                    if buf.windows(9).any(|w| w == b"NEMR3Init") {
                        warnings.push(json!(
                            "Включён режим NEM: гипервизор Windows может замедлять машину"
                        ));
                    }
                }
                Err(_) => warnings.push(json!("Журнал машины недоступен; режим NEM не проверен")),
            }
        }
        let mut row = Map::new();
        row.insert("id".into(), json!(uid));
        row.insert("name".into(), json!(name));
        row.insert("state".into(), json!(state));
        row.insert(
            "state_title".into(),
            json!(state_title(&state).unwrap_or("Переходное состояние")),
        );
        row.insert("ram_mb".into(), json!(ram));
        row.insert("cpus".into(), json!(cpus));
        row.insert("warnings".into(), json!(warnings));
        row.insert(
            "tablet".into(),
            json!(raw.get("hidpointing").map(String::as_str) == Some("usbtablet")),
        );
        row.insert(
            "guest_additions".into(),
            json!(!matches!(
                raw.get("GuestAdditionsRunLevel")
                    .map(String::as_str)
                    .unwrap_or("0"),
                "0" | ""
            )),
        );
        row.insert(
            "protected".into(),
            json!(name.to_lowercase().starts_with("devai-")),
        );
        Ok((row, raw))
    }

    fn list(&self, app: &App) -> Res<Vec<Value>> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows = vec![];
        for (uid, name) in self.ids(app)? {
            match self.info(app, &json!(uid)) {
                Ok((r, _)) => rows.push(Value::Object(r)),
                Err(VmErr::Shown(_) | VmErr::Other | VmErr::Budget(_)) => {
                    rows.push(json!({
                    "id": uid, "name": name, "state": "inaccessible", "state_title": "Недоступна",
                    "ram_mb": 0, "cpus": 0, "warnings": ["Не удалось прочитать состояние машины"]}))
                }
            }
        }
        Ok(rows)
    }

    fn allowed(&self, app: &App, row: &Map<String, Value>) -> Res<()> {
        if blocked(app) {
            return vm_err("Выключатель безопасности включён");
        }
        if truthy(row.get("protected")) {
            return vm_err("Песочница Dev AI управляется отдельно, после проверки изоляции");
        }
        Ok(())
    }

    fn vrde(raw: &HashMap<String, String>) -> Res<()> {
        if raw.get("vrde").map(String::as_str).unwrap_or("off") != "off"
            && (raw.get("vrdeaddress").map(String::as_str) != Some("127.0.0.1")
                || !matches!(
                    raw.get("vrdeauthtype").map(String::as_str),
                    Some("external" | "guest")
                ))
        {
            return vm_err("Удалённый экран должен слушать только 127.0.0.1 и требовать пароль");
        }
        Ok(())
    }

    fn budget(app: &App, row: &Map<String, Value>) -> Res<()> {
        let current = crate::toolbox::budget_snapshot(app, true);
        let ram_mb = row["ram_mb"].as_u64().unwrap_or(0);
        crate::toolbox::budget_ensure(app, ram_mb).map_err(VmErr::Budget)?;
        let free = current["ram_free"].as_f64();
        if ram_mb == 0 || free.is_none_or(|f| f < (ram_mb * 1_048_576) as f64) {
            return Err(VmErr::Budget(
                "Недостаточно свободной ОЗУ для машины или датчик памяти недоступен".into(),
            ));
        }
        Ok(())
    }

    fn action(&self, app: &App, action: &str, body: &Value) -> Res<Map<String, Value>> {
        if !TITLES.contains(&action) {
            return vm_err("Неизвестное действие с машиной");
        }
        if action == "vm_list" {
            let rows = self.list(app)?;
            return Ok(json!({"machines": rows}).as_object().cloned().unwrap());
        }
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let (row, raw) = self.info(app, body.get("id").unwrap_or(&Value::Null))?;
        let uid = py_str(&row["id"]);
        let state = py_str(&row["state"]);
        if !READ_ACTIONS.contains(&action) {
            self.allowed(app, &row)?;
        }
        match action {
            "vm_start" | "vm_resume" => {
                let expected: &[&str] = if action == "vm_start" {
                    &["poweroff", "saved", "aborted"]
                } else {
                    &["paused"]
                };
                if !expected.contains(&state.as_str()) {
                    return vm_err("В этом состоянии машину нельзя запустить или продолжить");
                }
                Self::vrde(&raw)?;
                let _b = BUDGET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                Self::budget(app, &row)?;
                self.allowed(app, &row)?;
                let r = if action == "vm_start" {
                    self.run(app, &["startvm", &uid, "--type", "headless"], 90, false)
                } else {
                    self.run(app, &["controlvm", &uid, "resume"], 30, false)
                };
                if blocked(app) || crate::toolbox::budget_settings(app)["mode"] == "game" {
                    self.save_all_locked(app);
                }
                r?;
                self.allowed(app, &row)?;
            }
            "vm_pause" | "vm_save" | "vm_poweroff" => {
                let active = matches!(state.as_str(), "running" | "paused");
                if !active || (action == "vm_pause" && state != "running") {
                    return vm_err("Для этого действия машина должна работать");
                }
                let force = match body.get("force") {
                    None => false,
                    Some(Value::Bool(b)) => *b,
                    Some(_) => return vm_err("Принудительное выключение задаётся флагом да/нет"),
                };
                if action == "vm_poweroff" && state == "paused" && !force {
                    return vm_err("Для штатного выключения сначала продолжите работу машины");
                }
                let command = match action {
                    "vm_pause" => "pause",
                    "vm_save" => "savestate",
                    _ if force => "poweroff",
                    _ => "acpipowerbutton",
                };
                self.run(app, &["controlvm", &uid, command], 90, false)?;
            }
            "vm_snapshots" => {
                let text = self.run(
                    app,
                    &["snapshot", &uid, "list", "--machinereadable"],
                    30,
                    false,
                )?;
                let pairs = machine_pairs(&text);
                let get = |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
                let key_re = regex::Regex::new(r"^SnapshotUUID(?:-\d+)*$").expect("regex");
                let mut snaps = vec![];
                for (k, v) in &pairs {
                    if key_re.is_match(k) && is_uuid(v) {
                        let suffix = &k["SnapshotUUID".len()..];
                        snaps.push(json!({"id": v,
                            "name": get(&format!("SnapshotName{suffix}")).unwrap_or_else(|| v.clone()),
                            "current": Some(v.clone()) == get("CurrentSnapshotUUID")}));
                    }
                }
                return Ok(json!({"snapshots": snaps}).as_object().cloned().unwrap());
            }
            "vm_snapshot_take" => {
                let name = text_arg(body.get("name"), "Имя снимка", 120, false)?;
                if name.starts_with('-') || name.chars().any(|c| (c as u32) < 32) {
                    return vm_err("Недопустимое имя снимка");
                }
                self.run(app, &["snapshot", &uid, "take", &name], 120, false)?;
            }
            "vm_snapshot_restore" | "vm_snapshot_delete" => {
                let snap = match body.get("snapshot") {
                    Some(Value::String(s)) if is_uuid(s) => s.clone(),
                    _ => return vm_err("Выберите снимок по его идентификатору"),
                };
                if action == "vm_snapshot_restore"
                    && !matches!(state.as_str(), "poweroff" | "saved")
                {
                    return vm_err("Перед откатом выключите машину или сохраните её состояние");
                }
                let op = if action == "vm_snapshot_restore" {
                    "restore"
                } else {
                    "delete"
                };
                self.run(app, &["snapshot", &uid, op, &snap], 120, false)?;
            }
            "vm_screen" => {
                if blocked(app) {
                    return vm_err("Выключатель безопасности включён");
                }
                if !matches!(state.as_str(), "running" | "paused") {
                    return vm_err("Экран доступен у работающей машины или на паузе");
                }
                let dir = std::env::temp_dir()
                    .join(format!("blackfox-screen-{}", crate::util::uuid_hex()));
                std::fs::create_dir_all(&dir).map_err(|_| VmErr::Other)?;
                let path = dir.join("frame.png");
                let res = (|| -> Res<Vec<u8>> {
                    self.run(
                        app,
                        &["controlvm", &uid, "screenshotpng", &path.to_string_lossy()],
                        10,
                        true,
                    )?;
                    let size = std::fs::metadata(&path).map_err(|_| VmErr::Other)?.len();
                    if size > 16 * 1024 * 1024 {
                        return vm_err("Кадр больше 16 МБ");
                    }
                    std::fs::read(&path).map_err(|_| VmErr::Other)
                })();
                let _ = std::fs::remove_dir_all(&dir);
                let data = res?;
                if data.len() < 24 || &data[..8] != b"\x89PNG\r\n\x1a\n" || &data[12..16] != b"IHDR"
                {
                    return vm_err("Машина не вернула кадр PNG");
                }
                let w = u32::from_be_bytes(data[16..20].try_into().unwrap());
                let h = u32::from_be_bytes(data[20..24].try_into().unwrap());
                let digest = bf_proto::util::sha256_hex(&data);
                let changed = body.get("since").and_then(Value::as_str) != Some(digest.as_str());
                let png = if changed {
                    base64::engine::general_purpose::STANDARD.encode(&data)
                } else {
                    String::new()
                };
                return Ok(
                    json!({"w": w, "h": h, "seq": digest, "changed": changed, "png_b64": png})
                        .as_object()
                        .cloned()
                        .unwrap(),
                );
            }
            "vm_mouse_tablet" => {
                if !matches!(state.as_str(), "poweroff" | "aborted") {
                    return vm_err("Сначала выключите машину полностью (не «сохранить состояние»): мышь меняется только так");
                }
                self.run(
                    app,
                    &["modifyvm", &uid, "--mouse", "usbtablet", "--usb-ohci", "on"],
                    30,
                    true,
                )?;
            }
            "vm_input" => {
                if state != "running" {
                    return vm_err("Ввод доступен только в работающей машине");
                }
                let has_text = body.get("text").is_some();
                if has_text == body.get("keys").is_some() {
                    return vm_err("Укажите либо текст, либо клавиши");
                }
                if has_text {
                    let text = text_arg(body.get("text"), "Текст", 4096, false)?;
                    if text
                        .chars()
                        .any(|c| (c as u32) > 126 || ((c as u32) < 32 && !"\n\r\t".contains(c)))
                    {
                        return vm_err("Прямой ввод поддерживает латиницу и знаки в раскладке US. Для русского текста нужны гостевые средства");
                    }
                    self.run(
                        app,
                        &["controlvm", &uid, "keyboardputstring", &text],
                        30,
                        true,
                    )?;
                } else {
                    let keys: Vec<&'static [u8]> = match body.get("keys") {
                        Some(Value::Array(a)) if (1..=8).contains(&a.len()) => {
                            let k: Option<Vec<_>> =
                                a.iter().map(|k| k.as_str().and_then(key_codes)).collect();
                            match k {
                                Some(k) => k,
                                None => return vm_err("Выберите поддерживаемые клавиши"),
                            }
                        }
                        _ => return vm_err("Выберите поддерживаемые клавиши"),
                    };
                    let mut codes: Vec<u8> = keys.iter().flat_map(|k| k.iter().copied()).collect();
                    for k in keys.iter().rev() {
                        codes.extend_from_slice(&k[..k.len() - 1]);
                        codes.push(k[k.len() - 1] | 0x80);
                    }
                    let hex: Vec<String> = codes.iter().map(|c| format!("{c:02x}")).collect();
                    let mut args = vec!["controlvm", uid.as_str(), "keyboardputscancode"];
                    args.extend(hex.iter().map(String::as_str));
                    self.run(app, &args, 30, true)?;
                }
            }
            "vm_exec" => {
                if state != "running" || !truthy(row.get("guest_additions")) {
                    return vm_err("Для команд гостя установите и запустите гостевые дополнения (Guest Additions)");
                }
                return self.exec(app, &uid, body);
            }
            _ => {}
        }
        let (machine, _) = self.info(app, &json!(uid))?;
        let note = if action == "vm_poweroff" && !truthy(body.get("force")) {
            "Сигнал штатного выключения отправлен; дождитесь остановки гостя"
        } else {
            "Действие выполнено"
        };
        Ok(json!({"machine": machine, "note": note})
            .as_object()
            .cloned()
            .unwrap())
    }

    fn exec(&self, app: &App, uid: &str, body: &Value) -> Res<Map<String, Value>> {
        let exe = text_arg(body.get("exe"), "Путь программы в госте", 1024, false)?;
        let b = exe.as_bytes();
        let drive = b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/');
        if !(exe.starts_with('/') || drive) {
            return vm_err("Укажите абсолютный путь программы внутри гостя");
        }
        let user = text_arg(body.get("username"), "Имя пользователя гостя", 120, false)?;
        let password = text_arg(
            Some(body.get("guest_password").unwrap_or(&json!(""))),
            "Пароль гостя",
            1024,
            true,
        )?;
        if password.contains('\n') || password.contains('\r') {
            return vm_err("Пароль гостя должен быть одной строкой");
        }
        let args: Vec<String> = match body.get("args") {
            None => vec![],
            Some(Value::Array(a)) if a.len() <= 64 => a
                .iter()
                .map(|x| text_arg(Some(x), "Аргумент", 4096, true))
                .collect::<Res<_>>()?,
            _ => return vm_err("Аргументы гостевой программы — список до 64 строк"),
        };
        let timeout = match body.get("timeout") {
            None => 20,
            Some(v) if !v.is_boolean() && v.as_i64().is_some_and(|t| (1..=30).contains(&t)) => {
                v.as_i64().unwrap() as u64
            }
            _ => return vm_err("Время команды — от 1 до 30 секунд"),
        };
        let dir = std::env::temp_dir().join(format!("blackfox-guest-{}", crate::util::uuid_hex()));
        std::fs::create_dir(&dir).map_err(|_| VmErr::Other)?;
        let res = (|| -> Res<String> {
            protect(&dir)?;
            let path = dir.join("password");
            std::fs::write(&path, &password).map_err(|_| VmErr::Other)?;
            let mut a: Vec<String> = vec![
                "guestcontrol".into(),
                uid.into(),
                "run".into(),
                format!("--exe={exe}"),
                format!("--username={user}"),
                format!("--passwordfile={}", path.to_string_lossy()),
                format!("--timeout={}", timeout * 1000),
                "--wait-stdout".into(),
                "--wait-stderr".into(),
                "--".into(),
            ];
            a.extend(args);
            let refs: Vec<&str> = a.iter().map(String::as_str).collect();
            self.run(app, &refs, timeout + 5, true)
        })();
        let _ = std::fs::remove_dir_all(&dir);
        let output = res?;
        let shown = if password.is_empty() {
            output
        } else {
            output.replace(&password, "[пароль скрыт]")
        };
        Ok(json!({"output": crate::util::clip(&shown, 24000)})
            .as_object()
            .cloned()
            .unwrap())
    }

    /// `save_all` (аварийный путь разрешён при halt; ошибки одной машины не мешают остальным).
    fn save_all(&self, app: &App) -> Res<Value> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.save_all_inner(app)
    }

    /// Вызов из действия, уже держащего блокировку машин.
    fn save_all_locked(&self, app: &App) {
        let _ = self.save_all_inner(app);
    }

    fn save_all_inner(&self, app: &App) -> Res<Value> {
        let mut saved = vec![];
        let mut errors = vec![];
        let settled =
            |s: &str| matches!(s, "running" | "paused" | "poweroff" | "saved" | "aborted");
        for (uid, _) in self.ids(app)? {
            let r = (|| -> Res<bool> {
                let (mut row, _) = self.info(app, &json!(uid))?;
                let deadline = Instant::now() + Duration::from_secs(5);
                while !settled(&py_str(&row["state"])) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(100));
                    row = self.info(app, &json!(uid))?.0;
                }
                let state = py_str(&row["state"]);
                if matches!(state.as_str(), "running" | "paused") {
                    self.run(app, &["controlvm", &uid, "savestate"], 90, false)?;
                    if self.info(app, &json!(uid))?.0["state"] != "saved" {
                        return vm_err("Сохранение машины не подтверждено");
                    }
                    return Ok(true);
                }
                if !matches!(state.as_str(), "poweroff" | "saved" | "aborted") {
                    return vm_err("Машина остаётся в переходном состоянии; проверьте её вручную");
                }
                Ok(false)
            })();
            match r {
                Ok(true) => {
                    app.audit("vm_emergency_save", "", &uid, "super_admin");
                    saved.push(uid);
                }
                Ok(false) => {}
                Err(_) => {
                    app.audit("vm_emergency_save_error", "", &uid, "super_admin");
                    errors.push(uid);
                }
            }
        }
        Ok(json!({"saved": saved, "errors": errors}))
    }
}

/// Папка с временным паролем гостя — только текущей учётной записи (права до записи секрета).
fn protect(dir: &Path) -> Res<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| VmErr::Shown("Не удалось защитить временный пароль гостя".into()))?;
    }
    #[cfg(windows)]
    {
        let sid = crate::shield::current_sid()
            .map_err(|_| VmErr::Shown("Не удалось защитить временный пароль гостя".into()))?;
        let mut c = Command::new("icacls");
        c.arg(dir)
            .args(["/inheritance:r", "/grant:r", &format!("*{sid}:(OI)(CI)F")]);
        let ok =
            crate::net::run_timeout(c, Duration::from_secs(10)).is_some_and(|o| o.status.success());
        if !ok {
            return vm_err("Не удалось защитить временный пароль гостя");
        }
    }
    Ok(())
}

/// `_save_machines()`: опрос и сохранение работающих машин; сбой опроса — понятная ошибка в ответе.
pub fn save_machines(app: &App) -> Value {
    let res = machines()
        .map_err(|_| VmErr::Other)
        .and_then(|m| m.save_all(app));
    match res {
        Ok(v) => v,
        Err(_) => {
            app.audit(
                "vm_emergency_save_error",
                "",
                "Не удалось опросить машины",
                "super_admin",
            );
            json!({"saved": [], "errors": ["Не удалось опросить машины; проверьте их вручную"]})
        }
    }
}

// ---- гостевые пароли, выданные человеком модели (_VM_GUEST) ----------------------------------------------------

type GuestKey = (String, String, String);

fn guests() -> &'static Mutex<HashMap<GuestKey, (Instant, String)>> {
    static G: OnceLock<Mutex<HashMap<GuestKey, (Instant, String)>>> = OnceLock::new();
    G.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn forget_guests() {
    guests().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn remember_guest(session: &Value, body: &Value) {
    let key = (
        py_str(session.get("key").unwrap_or(&Value::Null)),
        py_str(body.get("id").unwrap_or(&Value::Null)),
        py_str(body.get("username").unwrap_or(&Value::Null)),
    );
    let pw = crate::util::str_or_empty(body.get("guest_password"));
    let mut g = guests().lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= 128 {
        let now = Instant::now();
        g.retain(|_, v| v.0 > now);
        if g.len() >= 128 {
            if let Some(k) = g.iter().min_by_key(|(_, v)| v.0).map(|(k, _)| k.clone()) {
                g.remove(&k);
            }
        }
    }
    g.insert(key, (Instant::now() + Duration::from_secs(300), pw));
}

/// `_vm_guest_password(session, body)`: пароль гостя, выданный человеком модели этой сессии (не старше 5 минут).
pub(crate) fn guest_password(session: &Value, body: &Value) -> Option<String> {
    let key = (
        py_str(session.get("key").unwrap_or(&Value::Null)),
        py_str(body.get("id").unwrap_or(&Value::Null)),
        py_str(body.get("username").unwrap_or(&Value::Null)),
    );
    let mut g = guests().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    g.retain(|_, v| v.0 > now);
    g.get(&key).map(|v| v.1.clone())
}

/// `toolbox_machines().action(action, body)` для модели Студии (studio/tools_apps.rs): ошибка — (класс
/// исключения Python, текст, если он показывается).
pub(crate) fn model_action(
    app: &App,
    action: &str,
    body: &Value,
) -> Result<Map<String, Value>, (&'static str, Option<String>)> {
    machines()
        .map_err(VmErr::Shown)
        .and_then(|m| m.action(app, action, body))
        .map_err(|e| match e {
            VmErr::Shown(m) => ("VMError", Some(m)),
            VmErr::Budget(m) => ("BudgetError", Some(m)),
            VmErr::Other => ("ValueError", None),
        })
}

// ---- маршрут ---------------------------------------------------------------------------------------------------

fn gate(c: &Ctx<'_>, role: &str, who: &str, action: &str, args: Value) -> Option<Resp> {
    let ctx = DangerCtx {
        channel: "toolbox".into(),
        node: "hub".into(),
        action: action.into(),
        args,
        who: who.into(),
        role: Some(role.into()),
        ip: c.ip().to_string(),
        ..Default::default()
    };
    crate::exec::danger_gate(c.app, &ctx).map(|(code, v)| with_ok_false(Resp::json(code, &v)))
}

fn session_matches(c: &Ctx<'_>, role: &str) -> Option<Value> {
    let s = c.app.request_session(c.req, false)?;
    (s.get("role").and_then(Value::as_str) == Some(role)).then_some(s)
}

/// `_toolbox_vm_action`.
pub fn vm_action(c: &Ctx<'_>, body: &Value, action: &str, role: &str, who: &str) -> Resp {
    let changing = !READ_ACTIONS.contains(&action);
    let session = session_matches(c, role);
    let ip = c.ip().to_string();
    if !is_super_admin_role(Some(role)) || session.is_none() {
        c.app.audit("vm_denied", &ip, action, role);
        return Resp::json(
            403,
            &json!({"ok": false, "error": "Машины доступны только вошедшему супер-админу"}),
        );
    }
    if let Some(r) = c.app.require_super(c.req, changing, "Управление машинами") {
        c.app.audit("vm_denied", &ip, action, role);
        return with_ok_false(r);
    }
    if changing && !c.app.sec().stepup_ok(&App::session_token(c.req).0) {
        c.app.audit(
            "vm_denied",
            &ip,
            &format!("{action}: повторный пароль"),
            role,
        );
        return Resp::json(
            403,
            &json!({"ok": false, "error": "stepup_required", "message": "Повторите пароль владельца для управления машиной"}),
        );
    }
    if crate::exec::halted(c.app) && !matches!(action, "vm_list" | "vm_snapshots") {
        c.app.audit(
            "vm_denied",
            &ip,
            &format!("{action}: выключатель безопасности"),
            role,
        );
        return with_ok_false(crate::maps::halted_resp(c.app));
    }
    if changing {
        let mut args = Map::new();
        for k in ["id", "snapshot", "force"] {
            if let Some(v) = body.get(k) {
                args.insert(k.into(), v.clone());
            }
        }
        if let Some(r) = gate(c, role, who, action, Value::Object(args)) {
            return r;
        }
    }
    let res = (|| -> Res<Map<String, Value>> {
        if action == "vm_exec"
            && body
                .get("share_credentials")
                .is_some_and(|v| !v.is_boolean())
        {
            return vm_err("Разрешение для модели задаётся флагом да/нет");
        }
        let m = machines().map_err(VmErr::Shown)?;
        m.action(c.app, action, body)
    })();
    match res {
        Ok(mut result) => {
            if action == "vm_exec" && body.get("share_credentials") == Some(&json!(true)) {
                // явное разрешение человека — только этой сессии; секрет не уходит модели и не пишется на диск
                if !crate::exec::halted(c.app) {
                    if let Some(s) = c.app.request_session(c.req, false) {
                        remember_guest(&s, body);
                    }
                }
            }
            let detail = match body.get("id") {
                Some(v) if truthy(Some(v)) => py_str(v),
                _ => "список".into(),
            };
            c.app
                .audit(action, &ip, &crate::util::clip(&detail, 120), role);
            result.insert("ok".into(), json!(true));
            Resp::json(200, &Value::Object(result))
        }
        Err(e) => {
            let (kind, code, msg) = match e {
                VmErr::Shown(m) => ("VMError", 400, m),
                VmErr::Budget(m) => ("BudgetError", 409, m),
                VmErr::Other => (
                    "ValueError",
                    400,
                    "Не удалось выполнить действие с машиной".to_string(),
                ),
            };
            c.app.audit(&format!("{action}_error"), &ip, kind, role);
            Resp::json(code, &json!({"ok": false, "error": msg}))
        }
    }
}

/// `_toolbox_vm_console`: прямой экран машины (модуль vmconsole).
pub fn console_action(c: &Ctx<'_>, body: &Value, action: &str, role: &str, who: &str) -> Resp {
    console::action(c, body, action, role, who)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_uuid() {
        let v = machine_values("name=\"Калыч \\\"тест\\\"\"\nVMState=\"running\"\n");
        assert_eq!(v["name"], "Калыч \"тест\"");
        assert_eq!(v["VMState"], "running");
        assert!(is_uuid("12345678-1234-1234-1234-123456789012"));
        assert!(!is_uuid("12345678-1234-1234-1234-12345678901"));
    }

    /// Пароль гостя для модели — только той же сессии, той же машины и того же пользователя.
    #[test]
    fn guest_password_bound_to_session() {
        let body = json!({"id": "vm-guest-test", "username": "guest", "guest_password": "secret-pw"});
        remember_guest(&json!({"key": "sess-a"}), &body);
        assert_eq!(
            guest_password(&json!({"key": "sess-a"}), &json!({"id": "vm-guest-test", "username": "guest"})),
            Some("secret-pw".into())
        );
        assert_eq!(guest_password(&json!({"key": "sess-b"}), &body), None);
        assert_eq!(
            guest_password(&json!({"key": "sess-a"}), &json!({"id": "vm-guest-test", "username": "root"})),
            None
        );
    }
}
