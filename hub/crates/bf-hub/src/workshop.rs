//! Мастерская: машина VirtualBox как приложение менеджера веб-приложений (hub_vm.py `Machines.create_workshop`,
//! `Workshop`, `WorkshopSupervisor`; hub_parts/31_toolbox.py `_workshop_webapps`, `toolbox_workshop`,
//! `_toolbox_workshop_action`; workshop/guest_mcp.py `validate`).
//!
//! Машина создаётся только по явному подтверждению размеров, запускается по требованию и сохраняется после простоя,
//! по kill-switch и в режиме «Игра». Секреты (пароль гостя, ключ гостевого сервера) и UUID лежат в закрытом
//! хранилище хаба (`secrets.json`, раздел `workshop`); публичное состояние их не содержит. Шлюз `/x/workshop/`
//! пускает только к машине, у которой оба NAT-проброса слушает один процесс и гостевой сервер отвечает с ключом.
//!
//! Шаблон и сценарии гостя вшиты в EXE (`hub/workshop/`); папка `workshop\` в корне хаба важнее вшитой копии.
//! ISO гостевых дополнений ищется рядом с VBoxManage (как в Python) или по `BLACKFOX_VM_ADDITIONS_ISO` (тесты).

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Map, Value};

use super::{blocked, machines, Machines, VmErr, BUDGET_LOCK};
use crate::api::Ctx;
use crate::app::App;
use crate::http::Resp;
use crate::supervisor::{Lease, SupErr, Supervisor, R, SR};
use crate::util::{py_str, truthy};

const TEMPLATE: &str = include_str!("../../../workshop/debian13.json");
const POSTINSTALL: &str = include_str!("../../../workshop/postinstall.sh");
const GUEST_MCP: &[u8] = include_bytes!("../../../workshop/guest_mcp.py");

/// Ошибка мастерской: Vm — текст VMError для человека, Budget — BudgetError (ответ 409), Value и Os — прочие
/// ValueError и OSError (общий текст).
#[derive(Debug)]
pub enum WErr {
    Vm(String),
    Budget(String),
    Value,
    Os,
}

pub type WRes<T> = Result<T, WErr>;

impl WErr {
    /// Имя исключения Python для журнала (`type(exc).__name__`).
    pub fn kind(&self) -> &'static str {
        match self {
            WErr::Vm(_) => "VMError",
            WErr::Budget(_) => "BudgetError",
            WErr::Value => "ValueError",
            WErr::Os => "OSError",
        }
    }

    /// Текст VMError и BudgetError; у прочих — пусто.
    pub fn text(&self) -> Option<&str> {
        match self {
            WErr::Vm(m) | WErr::Budget(m) => Some(m),
            _ => None,
        }
    }
}

impl From<VmErr> for WErr {
    fn from(e: VmErr) -> Self {
        match e {
            VmErr::Shown(m) => WErr::Vm(m),
            VmErr::Budget(m) => WErr::Budget(m),
            VmErr::Other => WErr::Value,
        }
    }
}

fn vm<T>(msg: impl Into<String>) -> WRes<T> {
    Err(WErr::Vm(msg.into()))
}

// ---- шаблон и файлы гостя ----------------------------------------------------------------------------------------

/// Файл папки `workshop`: с диска в корне хаба или вшитая копия.
fn asset(app: &App, name: &str) -> Option<Vec<u8>> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return None;
    }
    let disk = app.base.join("workshop").join(name);
    if disk.is_file() {
        return std::fs::read(disk).ok();
    }
    match name {
        "debian13.json" => Some(TEMPLATE.as_bytes().to_vec()),
        "postinstall.sh" => Some(POSTINSTALL.as_bytes().to_vec()),
        "guest_mcp.py" => Some(GUEST_MCP.to_vec()),
        _ => None,
    }
}

/// `workshop_template()`.
pub fn template(app: &App) -> R<Value> {
    let raw = asset(app, "debian13.json").ok_or("Шаблон мастерской не найден")?;
    let v: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    if !v.is_object() {
        return Err("Шаблон мастерской задан неверно".into());
    }
    Ok(v)
}

/// `_workshop_webapps(folder=None)`: шаблон мастерской — запись того же реестра; OpenWebRX и редактор живут в её
/// машине, вывод Gitea не публикуется.
pub fn registry_rows(app: &App, mut rows: Vec<Value>) -> R<Vec<Value>> {
    for row in rows.iter_mut() {
        match row["id"].as_str() {
            Some("openwebrx" | "code") => row["where"] = json!("vm:workshop"),
            Some("gitea") => row["private_output"] = json!(true),
            _ => {}
        }
    }
    let row = template(app)?;
    if rows
        .iter()
        .any(|r| r["id"] == row["id"] || r["port"] == row["port"])
    {
        return Err("Порт или имя мастерской уже заняты в реестре".into());
    }
    rows.push(row);
    Ok(rows)
}

// ---- проверка действий гостя (workshop/guest_mcp.py) -------------------------------------------------------------

const GUEST_TITLES: [&str; 14] = [
    "list_windows",
    "launch",
    "screenshot",
    "click",
    "type",
    "key",
    "radio_install",
    "radio_start",
    "radio_stop",
    "radio_status",
    "code_install",
    "code_start",
    "code_stop",
    "code_status",
];
const PROGRAMS: [&str; 4] = ["gimp", "inkscape", "qgis", "wireshark"];

/// Свойство схемы действия: целое в пределах или строка с пределом длины и разрешённым списком.
enum Prop {
    Int(i64, i64, Option<&'static [i64]>),
    Str(usize, Option<&'static [&'static str]>),
}

/// `tool_schema(name)`: (свойства, обязательные).
fn guest_schema(name: &str) -> (Vec<(&'static str, Prop)>, Vec<&'static str>) {
    match name {
        "launch" => (
            vec![("program", Prop::Str(80, Some(&PROGRAMS)))],
            vec!["program"],
        ),
        "click" => (
            vec![
                ("x", Prop::Int(0, 8191, None)),
                ("y", Prop::Int(0, 8191, None)),
                ("button", Prop::Int(0, 8191, Some(&[1, 2, 3]))),
            ],
            vec!["x", "y"],
        ),
        "type" => (vec![("text", Prop::Str(4096, None))], vec!["text"]),
        "key" => (vec![("key", Prop::Str(80, None))], vec!["key"]),
        "radio_start" => (vec![("endpoint", Prop::Str(100, None))], vec!["endpoint"]),
        _ => (vec![], vec![]),
    }
}

/// `validate(name, args)`: ошибка — текст ValueError гостя.
pub fn guest_validate(name: &Value, args: &Value) -> Result<(), &'static str> {
    let (Some(name), Some(args)) = (name.as_str(), args.as_object()) else {
        return Err("Неизвестное действие или неверные параметры");
    };
    if !GUEST_TITLES.contains(&name) {
        return Err("Неизвестное действие или неверные параметры");
    }
    let (props, required) = guest_schema(name);
    if args.keys().any(|k| !props.iter().any(|(p, _)| p == k))
        || required.iter().any(|k| !args.contains_key(*k))
    {
        return Err("Параметры не совпадают со схемой действия");
    }
    for (key, value) in args {
        let prop = &props.iter().find(|(p, _)| p == key).expect("свойство").1;
        match prop {
            Prop::Int(lo, hi, allowed) => {
                let n = match value.as_i64() {
                    Some(n) if (value.is_i64() || value.is_u64()) && (*lo..=*hi).contains(&n) => n,
                    _ => {
                        return Err(
                            "Координаты и кнопка должны быть целыми числами в пределах экрана",
                        )
                    }
                };
                if allowed.is_some_and(|a| !a.contains(&n)) {
                    return Err("Значение отсутствует в разрешённом списке");
                }
            }
            Prop::Str(limit, allowed) => {
                let s = match value.as_str() {
                    Some(s) if !s.contains('\0') && s.chars().count() <= *limit => s,
                    _ => return Err("Недопустимый текст"),
                };
                if allowed.is_some_and(|a| !a.contains(&s)) {
                    return Err("Значение отсутствует в разрешённом списке");
                }
            }
        }
    }
    if name == "key" {
        let re = regex::Regex::new(
            r"^(?:ctrl\+|alt\+|shift\+|super\+){0,4}(?:[a-zA-Z0-9]|F(?:[1-9]|1[0-2])|Return|Tab|Escape|BackSpace|Delete|space|Left|Right|Up|Down|Home|End|Page_Up|Page_Down)$",
        )
        .expect("regex");
        if !re.is_match(args["key"].as_str().unwrap_or("")) {
            return Err("Неподдерживаемое сочетание клавиш");
        }
    }
    Ok(())
}

// ---- создание машины (Machines.create_workshop) ------------------------------------------------------------------

/// `Path.resolve()` без раскрытия ссылок: путь для VBoxManage без префикса `\\?\`.
fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `protect_folder(folder)`: папка с установочными носителями тоже содержит секреты unattended.
pub(crate) fn protect_folder(dir: &Path) -> WRes<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| WErr::Os)?;
    }
    #[cfg(windows)]
    {
        let Ok(sid) = crate::shield::current_sid() else {
            return vm("Не удалось определить владельца защищённой папки");
        };
        let mut c = std::process::Command::new("icacls");
        c.arg(dir)
            .args(["/inheritance:r", "/grant:r", &format!("*{sid}:(OI)(CI)F")]);
        let ok =
            crate::net::run_timeout(c, Duration::from_secs(10)).is_some_and(|o| o.status.success());
        if !ok {
            return vm("Не удалось защитить установочные файлы машины");
        }
    }
    Ok(())
}

/// ISO гостевых дополнений: рядом с VBoxManage (`executable()`), для тестов — `BLACKFOX_VM_ADDITIONS_ISO`.
fn additions_iso() -> PathBuf {
    if let Some(p) = std::env::var_os("BLACKFOX_VM_ADDITIONS_ISO").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    PathBuf::from(super::executable().unwrap_or_default())
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
        .join("VBoxGuestAdditions.iso")
}

fn uuid4() -> String {
    let h = crate::util::uuid_hex();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// Текст сценария, который установщик Debian кладёт в систему (`post-install-template.sh`): пакеты и службы
/// ставятся на первом настоящем старте, где уже работает systemd.
fn post_install_template(script: &str) -> String {
    format!(
        "#!/bin/sh\nset -eu\n\
mkdir -p /target/usr/local/sbin /target/etc/systemd/system\n\
cat > /target/usr/local/sbin/blackfox-workshop-install <<'BLACKFOX_SCRIPT'\n{script}\nBLACKFOX_SCRIPT\n\
chmod 700 /target/usr/local/sbin/blackfox-workshop-install\n\
cat > /target/etc/systemd/system/workshop-install.service <<'UNIT'\n\
[Unit]\nDescription=Установка мастерской\nAfter=network-online.target\nWants=network-online.target\n\
ConditionPathExists=!/home/workshop/.config/blackfox/installed\n\
[Service]\nType=oneshot\nExecStart=/usr/local/sbin/blackfox-workshop-install\nTimeoutStartSec=7200\n\
[Install]\nWantedBy=multi-user.target\nUNIT\n\
@@VBOX_INSERT_POST_INSTALL_COMMAND@@\n"
    )
}

fn int_field(row: &Value, key: &str) -> WRes<i64> {
    row.get(key).and_then(Value::as_i64).ok_or(WErr::Value)
}

fn str_field(row: &Value, key: &str) -> WRes<String> {
    row.get(key)
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or(WErr::Value)
}

/// Размеры новой машины, уже проверенные (`type(x) is int` и пределы).
#[derive(Clone, Copy)]
struct Sizes {
    ram_mb: i64,
    disk_gb: i64,
}

/// Секреты новой машины: пароль пользователя гостя и ключ гостевого сервера.
struct Secrets {
    password: String,
    token: String,
}

/// `Machines.create_workshop`: создаёт только новую машину; не ищет и не удаляет чужие диски.
fn create_machine(
    m: &Machines,
    app: &App,
    folder: &Path,
    row: &Value,
    secrets: &Secrets,
    sizes: Sizes,
    record: &dyn Fn(&Map<String, Value>) -> WRes<()>,
) -> WRes<Map<String, Value>> {
    let Sizes { ram_mb, disk_gb } = sizes;
    if !(6144..=8192).contains(&ram_mb) {
        return vm("Память мастерской — от 6144 до 8192 МБ");
    }
    if !(20..=200).contains(&disk_gb) {
        return vm("Диск мастерской — от 20 до 200 ГБ");
    }
    let iso = PathBuf::from(crate::pc_apps::expanduser(&str_field(row, "iso")?));
    let additions = additions_iso();
    if !iso.is_file() || !additions.is_file() {
        return vm(
            "Не найден установочный образ Debian или ISO гостевых дополнений рядом с VirtualBox",
        );
    }
    let _g = m.lock.lock().unwrap_or_else(|e| e.into_inner());
    let _b = BUDGET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let none = Map::new();
    m.allowed(app, &none)?;
    Machines::budget(app, json!({"ram_mb": ram_mb}).as_object().expect("объект"))?;
    let folder = absolute(folder);
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent).map_err(|_| WErr::Os)?;
    }
    std::fs::create_dir(&folder).map_err(|_| WErr::Os)?;
    protect_folder(&folder)?;
    let uid = uuid4();
    let mut data = Map::new();
    data.insert("id".into(), json!(uid));
    data.insert("ram_mb".into(), json!(ram_mb));
    data.insert("disk_gb".into(), json!(disk_gb));
    data.insert("phase".into(), json!("creating"));
    // UUID сохраняется до первой команды: после сбоя не создаём дубликат.
    record(&data)?;
    let script = asset(app, &str_field(row, "postinstall")?).ok_or(WErr::Os)?;
    let guest = asset(app, "guest_mcp.py").ok_or(WErr::Os)?;
    let script = String::from_utf8(script)
        .map_err(|_| WErr::Value)?
        .replace("__MCP_TOKEN__", &secrets.token)
        .replace(
            "__GUEST_MCP_B64__",
            &base64::engine::general_purpose::STANDARD.encode(guest),
        );
    let post = folder.join("post-install-template.sh");
    std::fs::write(&post, post_install_template(&script)).map_err(|_| WErr::Os)?;
    let passwordfile = folder.join("install-password");
    std::fs::write(&passwordfile, &secrets.password).map_err(|_| WErr::Os)?;
    let res = (|| -> WRes<()> {
        let run = |args: &[&str], timeout: u64| m.run(app, args, timeout, true).map(|_| ());
        let name = format!("BlackFox-Workshop-{}", &uid[..8]);
        let (ostype, user) = (str_field(row, "ostype")?, str_field(row, "username")?);
        let folder_s = path_str(&folder);
        run(
            &[
                "createvm",
                "--name",
                &name,
                "--uuid",
                &uid,
                "--ostype",
                &ostype,
                "--basefolder",
                &folder_s,
                "--register",
            ],
            30,
        )?;
        let (ram, cpus, vrde) = (
            ram_mb.to_string(),
            int_field(row, "cpus")?.to_string(),
            int_field(row, "vrde_port")?.to_string(),
        );
        run(
            &[
                "modifyvm",
                &uid,
                "--memory",
                &ram,
                "--cpus",
                &cpus,
                "--graphicscontroller",
                "vmsvga",
                "--vram",
                "64",
                "--nic1",
                "nat",
                "--nic2",
                "none",
                "--clipboard-mode",
                "disabled",
                "--drag-and-drop",
                "disabled",
                "--vrde",
                "on",
                "--vrde-address",
                "127.0.0.1",
                "--vrde-auth-type",
                "external",
                "--vrde-port",
                &vrde,
                "--mouse",
                "usbtablet",
                "--usb-ohci",
                "on",
            ],
            30,
        )?;
        for (name, host, guest) in [
            ("xpra", int_field(row, "port")?, 14600),
            ("mcp", int_field(row, "mcp_port")?, 14601),
        ] {
            let rule = format!("{name},tcp,127.0.0.1,{host},,{guest}");
            run(&["modifyvm", &uid, "--nat-pf1", &rule], 30)?;
        }
        let disk = path_str(&folder.join("workshop.vdi"));
        let size = (disk_gb * 1024).to_string();
        run(
            &[
                "createmedium",
                "disk",
                "--filename",
                &disk,
                "--size",
                &size,
                "--format",
                "VDI",
                "--variant",
                "Standard",
            ],
            120,
        )?;
        run(
            &[
                "storagectl",
                &uid,
                "--name",
                "SATA",
                "--add",
                "sata",
                "--controller",
                "IntelAhci",
            ],
            30,
        )?;
        let (iso_s, add_s) = (path_str(&iso), path_str(&additions));
        for (port, kind, medium) in [
            ("0", "hdd", disk.as_str()),
            ("1", "dvddrive", iso_s.as_str()),
            ("2", "dvddrive", add_s.as_str()),
        ] {
            run(
                &[
                    "storageattach",
                    &uid,
                    "--storagectl",
                    "SATA",
                    "--port",
                    port,
                    "--device",
                    "0",
                    "--type",
                    kind,
                    "--medium",
                    medium,
                ],
                30,
            )?;
        }
        run(
            &[
                "unattended",
                "install",
                &uid,
                &format!("--iso={iso_s}"),
                &format!("--user={user}"),
                &format!("--user-password-file={}", path_str(&passwordfile)),
                "--full-user-name=Мастерская",
                "--locale=ru_RU",
                "--country=UA",
                "--time-zone=Europe/Kyiv",
                "--hostname=workshop.local",
                &format!(
                    "--auxiliary-base-path={}",
                    path_str(&folder.join("unattended-"))
                ),
                &format!("--post-install-template={}", path_str(&post)),
                "--post-install-command=chroot /target /bin/systemctl enable workshop-install.service",
            ],
            120,
        )?;
        m.allowed(app, &none)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&passwordfile);
    res?;
    app.audit("workshop_created", "", &uid, "super_admin");
    data.insert("phase".into(), json!("installing"));
    Ok(data)
}

// ---- гостевой сервер ---------------------------------------------------------------------------------------------

/// POST на 127.0.0.1 без прокси и перенаправлений: (код, тело до `limit`+1 байт).
fn local_post(
    port: u16,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
    timeout: Duration,
    limit: usize,
) -> std::io::Result<(u16, Vec<u8>)> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = std::net::TcpStream::connect_timeout(&addr, timeout)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    let mut head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept-Encoding: identity\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "ответ");
    let deadline = Instant::now() + timeout;
    let mut raw = vec![];
    let mut chunk = [0u8; 65536];
    let (mut split, mut length) = (None, None);
    loop {
        if split.is_none() {
            if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                split = Some(i + 4);
                let text = String::from_utf8_lossy(&raw[..i]).to_lowercase();
                length = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok());
            } else if raw.len() > 65536 {
                return Err(bad());
            }
        }
        if let Some(at) = split {
            let got = raw.len() - at;
            if length.is_some_and(|n| got >= n) || got > limit {
                break;
            }
        }
        if Instant::now() > deadline {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "время"));
        }
        match s.read(&mut chunk)? {
            0 => break,
            n => raw.extend_from_slice(&chunk[..n]),
        }
    }
    let at = split.ok_or_else(bad)?;
    let status = std::str::from_utf8(&raw[..at])
        .ok()
        .and_then(|t| t.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(bad)?;
    let mut body = raw.split_off(at);
    if let Some(n) = length {
        body.truncate(n);
    }
    Ok((status, body))
}

// ---- мастерская --------------------------------------------------------------------------------------------------

struct St {
    last: Instant,
    active: i64,
    creating: bool,
    error: String,
    /// `rec["state"]`: состояние записи для шлюза.
    rec_state: String,
}

/// `Workshop`: машина как приложение менеджера; та же аренда для HTTP и WebSocket.
pub struct Workshop {
    pub row: Value,
    machines: &'static Machines,
    runtime: PathBuf,
    /// `self.lock`: действия идут по одному.
    op: Mutex<()>,
    st: Mutex<St>,
}

static WORKSHOP: OnceLock<Result<Arc<Workshop>, String>> = OnceLock::new();

/// `toolbox_workshop()`: одна мастерская на хаб; папка — `data/workshop`. Вместе с ней — сторож простоя.
pub fn get(app: &App) -> WRes<Arc<Workshop>> {
    WORKSHOP
        .get_or_init(|| {
            let m = machines()?;
            let w = Arc::new(Workshop::new(
                template(app)?,
                m,
                app.data_dir.join("workshop"),
            ));
            let weak = Arc::downgrade(&w);
            let _ = std::thread::Builder::new()
                .name("workshop-watch".into())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_secs(5));
                    let Some(w) = weak.upgrade() else { return };
                    let Some(app) = crate::app::global() else {
                        continue;
                    };
                    if w.check_idle(&app, 0.0).is_err() {
                        app.audit("workshop_watch_error", "", "workshop", "super_admin");
                    }
                });
            Ok(w)
        })
        .clone()
        .map_err(WErr::Vm)
}

/// Мастерская, если она уже создана в этом процессе.
pub fn existing() -> Option<Arc<Workshop>> {
    WORKSHOP.get().and_then(|r| r.as_ref().ok().cloned())
}

/// Запись мастерской в закрытом хранилище (`load`).
fn load(app: &App) -> Map<String, Value> {
    crate::util::obj(app.sec().data.get("workshop")).clone()
}

/// `save(value)`: запись раздела с возвратом прежнего значения при сбое диска.
fn save(app: &App, value: &Map<String, Value>) -> WRes<()> {
    let mut sec = app.sec();
    let old = sec
        .data
        .insert("workshop".into(), Value::Object(value.clone()));
    if sec.save().is_err() {
        match old {
            Some(v) => sec.data.insert("workshop".into(), v),
            None => sec.data.remove("workshop"),
        };
        return Err(WErr::Os);
    }
    Ok(())
}

/// `_record(data)`: дополнить запись атомарно под блокировкой хранилища.
fn record(app: &App, data: &Map<String, Value>) -> WRes<()> {
    let mut sec = app.sec();
    let old = sec.data.get("workshop").cloned();
    let mut rec = crate::util::obj(old.as_ref()).clone();
    for (k, v) in data {
        rec.insert(k.clone(), v.clone());
    }
    sec.data.insert("workshop".into(), Value::Object(rec));
    if sec.save().is_err() {
        match old {
            Some(v) => sec.data.insert("workshop".into(), v),
            None => sec.data.remove("workshop"),
        };
        return Err(WErr::Os);
    }
    Ok(())
}

/// Сравнение значений как `==` в Python: числа — по величине, True равно 1.
fn py_eq(a: &Value, b: &Value) -> bool {
    let num = |v: &Value| match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    match (num(a), num(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

fn strict_int(v: &Value) -> Option<i64> {
    v.as_i64().filter(|_| v.is_i64() || v.is_u64())
}

impl Workshop {
    fn new(row: Value, machines: &'static Machines, runtime: PathBuf) -> Workshop {
        Workshop {
            row,
            machines,
            runtime,
            op: Mutex::new(()),
            st: Mutex::new(St {
                last: Instant::now(),
                active: 0,
                creating: false,
                error: String::new(),
                rec_state: "stopped".into(),
            }),
        }
    }

    fn st(&self) -> MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn op(&self) -> MutexGuard<'_, ()> {
        self.op.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn port(&self, key: &str) -> u16 {
        self.row[key].as_u64().unwrap_or(0) as u16
    }

    /// Ключ гостевого сервера для шлюза (`load()['token']`).
    pub fn token(&self, app: &App) -> String {
        crate::util::str_or_empty(load(app).get("token"))
    }

    /// `create(body)`: новая машина по явному подтверждению размеров; установка идёт в фоне.
    pub fn create(self: &Arc<Self>, app: &App, body: &Value) -> WRes<Value> {
        let ram = body.get("ram_mb").cloned().unwrap_or(json!(6144));
        let disk = body.get("disk_gb").cloned().unwrap_or(json!(40));
        let confirmed = body
            .get("confirm")
            .and_then(Value::as_object)
            .is_some_and(|c| {
                c.len() == 2
                    && c.get("ram_mb").is_some_and(|v| py_eq(v, &ram))
                    && c.get("disk_gb").is_some_and(|v| py_eq(v, &disk))
            });
        if !confirmed {
            return vm("Подтвердите объём памяти и размер динамического диска");
        }
        let sizes = match (strict_int(&ram), strict_int(&disk)) {
            (Some(r), Some(d)) if (6144..=8192).contains(&r) && (20..=200).contains(&d) => Sizes {
                ram_mb: r,
                disk_gb: d,
            },
            _ => return vm("Память — 6144–8192 МБ, диск — 20–200 ГБ"),
        };
        let _op = self.op();
        let previous = load(app);
        if self.st().creating
            || truthy(previous.get("id"))
            || previous.get("phase") == Some(&json!("creating"))
            || self.runtime.join("machine").exists()
        {
            return vm(
                "Мастерская уже создана или её создание начато; проверьте состояние машины",
            );
        }
        self.machines.allowed(app, &Map::new())?;
        Machines::budget(
            app,
            json!({"ram_mb": sizes.ram_mb}).as_object().expect("объект"),
        )?;
        {
            // Резервируем порты только проверкой, без остановки их владельцев.
            let mut held = vec![];
            for key in ["port", "mcp_port", "vrde_port"] {
                match std::net::TcpListener::bind(("127.0.0.1", self.port(key))) {
                    Ok(l) => held.push(l),
                    Err(_) => return vm("Порт мастерской занят; освободите его вручную"),
                }
            }
        }
        let secrets = Secrets {
            password: crate::util::new_token(32),
            token: crate::util::new_token(32),
        };
        let mut credentials = Map::new();
        credentials.insert("password".into(), json!(secrets.password));
        credentials.insert("token".into(), json!(secrets.token));
        credentials.insert("phase".into(), json!("creating"));
        credentials.insert("ram_mb".into(), json!(sizes.ram_mb));
        credentials.insert("disk_gb".into(), json!(sizes.disk_gb));
        save(app, &credentials)?;
        {
            let mut st = self.st();
            st.error.clear();
            st.creating = true;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("workshop-create".into())
            .spawn(move || {
                let Some(app) = crate::app::global() else {
                    me.st().creating = false;
                    return;
                };
                me.build(&app, &secrets, sizes);
            });
        if spawned.is_err() {
            self.st().creating = false;
            return Err(WErr::Os);
        }
        Ok(json!({"state": "creating", "installed": false}))
    }

    /// Фоновая часть `create`: машина, запись о ней и первый запуск.
    fn build(&self, app: &App, secrets: &Secrets, sizes: Sizes) {
        let res = (|| -> WRes<()> {
            let result = create_machine(
                self.machines,
                app,
                &self.runtime.join("machine"),
                &self.row,
                secrets,
                sizes,
                &|data| record(app, data),
            )?;
            record(app, &result)?;
            self.machines
                .action(app, "vm_start", &json!({"id": result["id"]}))?;
            self.st().last = Instant::now();
            Ok(())
        })();
        if let Err(e) = res {
            self.st().error = e
                .text()
                .map(String::from)
                .unwrap_or_else(|| "Не удалось создать мастерскую".into());
            let _ = record(
                app,
                json!({"phase": "error"}).as_object().expect("объект"),
            );
            app.audit("workshop_create_error", "", e.kind(), "super_admin");
        }
        self.st().creating = false;
    }

    /// `_info()`: машина мастерской; доступ закрывается, если кто-то вручную ослабил сеть или VRDP.
    fn info(&self, app: &App) -> WRes<(Map<String, Value>, Map<String, Value>)> {
        let stored = load(app);
        if !truthy(stored.get("id")) {
            return vm("Сначала создайте мастерскую");
        }
        let (row, raw) = self.machines.info(app, &stored["id"])?;
        if truthy(row.get("protected")) {
            return vm("Песочница Dev AI не может быть мастерской");
        }
        Machines::vrde(&raw)?;
        let nic = |n: usize| raw.get(&format!("nic{n}")).map(String::as_str);
        if nic(1) != Some("nat") || (2..9).any(|n| nic(n).unwrap_or("none") != "none") {
            return vm("У мастерской должна быть только сеть NAT");
        }
        let expected: HashSet<String> = [
            format!("xpra,tcp,127.0.0.1,{},,14600", self.port("port")),
            format!("mcp,tcp,127.0.0.1,{},,14601", self.port("mcp_port")),
        ]
        .into();
        let forwards: HashSet<String> = raw
            .iter()
            .filter(|(k, _)| k.starts_with("Forwarding("))
            .map(|(_, v)| v.clone())
            .collect();
        if forwards != expected {
            return vm(
                "Проброс портов мастерской изменён; нужны только два порта на 127.0.0.1",
            );
        }
        Ok((row, stored))
    }

    /// `rpc(method, params)`: запрос гостевому серверу с ключом из закрытого хранилища.
    pub fn rpc(&self, app: &App, method: &str, params: Value) -> WRes<Map<String, Value>> {
        self.machines.allowed(app, &Map::new())?;
        let token = self.token(app);
        if token.is_empty() {
            return vm("Ключ гостевого сервера отсутствует");
        }
        let slow = method == "tools/call" && params.get("name") == Some(&json!("screenshot"));
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        const LIMIT: usize = 23 * 1024 * 1024;
        let not_ready = || WErr::Vm("Гостевой сервер ещё не готов или не отвечает".into());
        let (status, raw) = local_post(
            self.port("mcp_port"),
            "/mcp",
            &[
                ("Authorization", format!("Bearer {token}")),
                ("Content-Type", "application/json".into()),
            ],
            request.to_string().as_bytes(),
            Duration::from_secs(if slow { 30 } else { 12 }),
            LIMIT,
        )
        .map_err(|_| not_ready())?;
        if status != 200 || raw.len() > LIMIT {
            return vm("Гостевой сервер отклонил запрос");
        }
        let data: Value = serde_json::from_slice(&raw).map_err(|_| not_ready())?;
        let Some(data) = data.as_object() else {
            return Err(not_ready());
        };
        match data.get("result") {
            Some(Value::Object(result))
                if data.get("id").is_some_and(|i| py_eq(i, &json!(1)))
                    && !data.contains_key("error") =>
            {
                Ok(result.clone())
            }
            _ => vm("Неверный ответ гостевого сервера"),
        }
    }

    /// `_owned()`: машина работает, оба NAT-проброса слушает один процесс, гость отвечает с ключом. Одного ping
    /// недостаточно: другой процесс мог занять порт окон при старте VBox.
    pub fn owned(&self, app: &App) -> WRes<bool> {
        let (row, _) = self.info(app)?;
        if row["state"] != "running" {
            return Ok(false);
        }
        let Ok(owners) = crate::supervisor::listener_pids(self.port("mcp_port")) else {
            return Ok(false);
        };
        if owners.len() != 1 || crate::supervisor::listener_pids(self.port("port")).ok() != Some(owners)
        {
            return Ok(false);
        }
        Ok(self
            .rpc(app, "ping", json!({}))
            .is_ok_and(|r| r.get("ready") == Some(&json!(true))))
    }

    /// `status()`: публичное состояние без секретов и UUID.
    pub fn status(&self, app: &App) -> Value {
        let stored = load(app);
        let phase = stored.get("phase").and_then(Value::as_str).unwrap_or("");
        let (mut state, mut vm_title) = ("missing", "Не создана".to_string());
        if self.st().creating || phase == "creating" {
            state = "creating";
            vm_title = "Создаётся; при сбое проверьте машину вручную".into();
        } else if truthy(stored.get("id")) {
            let res = (|| -> WRes<&'static str> {
                let (machine, _) = self.info(app)?;
                vm_title = py_str(&machine["state_title"]);
                if machine["state"] != "running" {
                    return Ok("stopped");
                }
                let state = if self.owned(app)? {
                    "ready"
                } else if phase == "installing" {
                    "installing"
                } else {
                    "starting"
                };
                if state == "ready" {
                    self.st().error.clear();
                    if phase != "ready" {
                        record(app, json!({"phase": "ready"}).as_object().expect("объект"))?;
                    }
                }
                Ok(state)
            })();
            match res {
                Ok(s) => state = s,
                Err(e) => {
                    state = "error";
                    if let WErr::Vm(m) = e {
                        self.st().error = m;
                    }
                }
            }
        } else if phase == "error" {
            state = "error";
            vm_title = "Создание не завершено".into();
        }
        let mut st = self.st();
        st.rec_state = state.into();
        json!({"id": "workshop", "state": state, "vm_state_title": vm_title, "error": st.error,
            "installed": truthy(stored.get("id")),
            "ram_mb": stored.get("ram_mb").unwrap_or(&self.row["ram_mb"]),
            "disk_gb": stored.get("disk_gb").unwrap_or(&self.row["disk_gb"]),
            "programs": self.row["programs"]})
    }

    /// `start()`.
    pub fn start(&self, app: &App) -> WRes<Value> {
        let _op = self.op();
        self.start_locked(app)
    }

    fn start_locked(&self, app: &App) -> WRes<Value> {
        if self.st().creating {
            return Ok(self.status(app));
        }
        self.machines.allowed(app, &Map::new())?;
        let (row, stored) = self.info(app)?;
        if matches!(
            stored.get("phase").and_then(Value::as_str),
            Some("creating" | "error")
        ) {
            return vm("Создание мастерской не завершено; проверьте машину вручную");
        }
        if row["state"] != "running" {
            let action = if row["state"] == "paused" {
                "vm_resume"
            } else {
                "vm_start"
            };
            self.machines
                .action(app, action, &json!({"id": row["id"]}))?;
        }
        self.st().last = Instant::now();
        Ok(self.status(app))
    }

    /// `stop()`: сохранить состояние машины. Аварийное сохранение допустимо даже при halt и ошибке бюджета.
    pub fn stop(&self, app: &App) -> WRes<Value> {
        let _op = self.op();
        self.stop_locked(app)
    }

    fn stop_locked(&self, app: &App) -> WRes<Value> {
        if self.st().creating {
            return vm("Создание ещё идёт; используйте выключатель безопасности");
        }
        let stored = load(app);
        if truthy(stored.get("id")) {
            let (row, _) = self.machines.info(app, &stored["id"])?;
            if matches!(row["state"].as_str(), Some("running" | "paused")) {
                let uid = py_str(&row["id"]);
                {
                    let _g = self.machines.lock.lock().unwrap_or_else(|e| e.into_inner());
                    self.machines
                        .run(app, &["controlvm", &uid, "savestate"], 90, false)?;
                    if self.machines.info(app, &json!(uid))?.0["state"] != "saved" {
                        return vm("Сохранение мастерской не подтверждено");
                    }
                }
                app.audit("workshop_saved", "", &uid, "super_admin");
            }
        }
        self.st().rec_state = "stopped".into();
        Ok(json!({"id": "workshop", "state": "stopped"}))
    }

    /// `call(name, args)`: действие гостя по проверенной схеме; машина запускается по требованию.
    pub fn call(&self, app: &App, name: &str, args: Value) -> WRes<Map<String, Value>> {
        guest_validate(&json!(name), &args).map_err(|_| WErr::Value)?;
        let _op = self.op();
        self.start_locked(app)?;
        if !self.owned(app)? {
            return vm("Мастерская запускается. Дождитесь готовности и повторите действие");
        }
        self.st().last = Instant::now();
        let result = self.rpc(app, "tools/call", json!({"name": name, "arguments": args}))?;
        if truthy(result.get("isError")) {
            return vm("Гостевой сервер не выполнил действие");
        }
        app.audit(&format!("workshop_{name}"), "", "workshop", "super_admin");
        Ok(result)
    }

    /// `lease()`: начало аренды; конец — `release()`.
    pub fn acquire(&self, app: &App) -> WRes<()> {
        let _op = self.op();
        if !self.owned(app)? {
            return vm("Мастерская не готова. Нажмите «Открыть» и дождитесь запуска");
        }
        let mut st = self.st();
        st.rec_state = "ready".into();
        st.active += 1;
        st.last = Instant::now();
        Ok(())
    }

    pub fn release(&self) {
        let mut st = self.st();
        st.active -= 1;
        st.last = Instant::now();
    }

    /// Состояние записи для шлюза — «ready» (`rec["state"] == "ready"`).
    pub fn rec_ready(&self) -> bool {
        self.st().rec_state == "ready"
    }

    /// `check_idle(now)`: сохранить по простою, kill-switch и в режиме «Игра». `ahead` — сдвиг часов вперёд, с.
    pub fn check_idle(&self, app: &App, ahead: f64) -> WRes<()> {
        let _op = self.op();
        let stored = load(app);
        if self.st().creating || !truthy(stored.get("id")) {
            return Ok(());
        }
        // Установке даём два часа. Уже готовая машина сохраняется через 30 минут.
        let limit = if stored.get("phase") == Some(&json!("installing")) {
            7200.0
        } else {
            self.row["idle_s"].as_f64().unwrap_or(1800.0)
        };
        let idle = {
            let st = self.st();
            st.active == 0 && st.last.elapsed().as_secs_f64() + ahead >= limit
        };
        if blocked(app) || crate::toolbox::budget_settings(app)["mode"] == "game" || idle {
            self.stop_locked(app)?;
        }
        Ok(())
    }
}

/// После перезапуска хаба сохранение по простою действует и без открытия вкладки. Пока машины нет, запуск хаба не
/// создаёт ни папок, ни процессов, ни соединений VBox.
pub fn boot(app: &App) {
    if truthy(load(app).get("id")) {
        let _ = get(app);
    }
}

/// Kill-switch (`WorkshopSupervisor.stop_all`): машина сохраняется; сбой — в журнал, остальные машины сохраняет
/// общий аварийный путь.
pub fn on_halt(app: &App) {
    if let Some(w) = existing() {
        if w.stop(app).is_err() {
            app.audit("workshop_save_error", "", "workshop", "super_admin");
        }
    }
}

// ---- менеджер веб-приложений (WorkshopSupervisor) ----------------------------------------------------------------

/// Ошибка мастерской для менеджера: текст, признак отказа бюджета и класс исключения Python.
pub fn sup_err(e: WErr) -> SupErr {
    let generic = || "Не удалось выполнить действие мастерской".to_string();
    match e {
        WErr::Vm(m) => SupErr(m, false, "VMError"),
        WErr::Budget(m) => SupErr(m, true, "BudgetError"),
        WErr::Value => SupErr(generic(), false, "ValueError"),
        WErr::Os => SupErr(generic(), false, "OSError"),
    }
}

/// Действие менеджера над записью «workshop» (`start`, `stop`, `status`, `install`); другие записи — None.
pub fn sup_call(app: &App, op: &str, ident: &str) -> Option<SR<Value>> {
    if ident != "workshop" {
        return None;
    }
    let res = get(app).and_then(|w| match op {
        "start" => w.start(app),
        "stop" => w.stop(app),
        "status" => Ok(w.status(app)),
        _ => vm("Используйте кнопку «Создать мастерскую» с подтверждением размера диска"),
    });
    Some(res.map_err(sup_err))
}

/// Аренда шлюза для записи «workshop». Отказ — ValueError (не AppError) Python: признак `.1` ошибки для шлюза
/// значит ответ 400, а не 409.
pub fn sup_lease(sup: &Arc<Supervisor>, app: &App, ident: &str) -> Option<SR<Lease>> {
    if ident != "workshop" {
        return None;
    }
    let res = get(app).and_then(|w| {
        w.acquire(app)?;
        Ok(Lease::external(
            sup.clone(),
            ident,
            String::new(),
            w.row.clone(),
        ))
    });
    Some(res.map_err(|e| {
        let e = sup_err(e);
        SupErr(e.0, true, e.2)
    }))
}

/// Конец аренды записи мастерской или приложения в её машине.
pub fn sup_release(ident: &str) {
    if matches!(ident, "workshop" | "openwebrx" | "code") {
        if let Some(w) = existing() {
            w.release();
        }
    }
}

/// `_owned(rec)` для записей мастерской и приложений в её машине; другие записи — None.
pub fn sup_owned(ident: &str) -> Option<bool> {
    if !matches!(ident, "workshop" | "openwebrx" | "code") {
        return None;
    }
    let (Some(app), Some(w)) = (crate::app::global(), existing()) else {
        return Some(false);
    };
    Some(w.owned(&app).unwrap_or(false))
}

// ---- маршрут -----------------------------------------------------------------------------------------------------

/// Тело `_toolbox_workshop_action` после проверок прав, kill-switch и danger_gate.
pub fn action(c: &Ctx<'_>, body: &Value, action: &str, role: &str) -> Resp {
    let app = c.app;
    let res = get(app).and_then(|w| match action {
        "workshop_create" => w.create(app, body),
        "workshop_status" => Ok(w.status(app)),
        "workshop_open" => w.start(app),
        "workshop_launch" => {
            let program = body.get("program").cloned().unwrap_or(Value::Null);
            w.call(app, "launch", json!({"program": program}))?;
            Ok(w.status(app))
        }
        "workshop_save" => w.stop(app),
        _ => vm("Неизвестное действие мастерской"),
    });
    match res {
        Ok(result) => {
            app.audit(action, c.ip(), "workshop", role);
            Resp::json(200, &json!({"ok": true, "app": result}))
        }
        Err(e) => {
            app.audit(&format!("{action}_error"), c.ip(), e.kind(), role);
            let code = if matches!(e, WErr::Budget(_)) { 409 } else { 400 };
            let msg = match e {
                WErr::Vm(m) => m,
                _ => "Не удалось выполнить действие мастерской".into(),
            };
            Resp::json(code, &json!({"ok": false, "error": msg}))
        }
    }
}

#[allow(dead_code)]
fn _unused(_: HashMap<String, String>) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// workshop/guest_mcp.py `validate` (tests/test_workshop.py `test_guest_bearer_schema_and_no_shell`).
    #[test]
    fn guest_schema_checks() {
        let ok = |n: &str, a: Value| guest_validate(&json!(n), &a).is_ok();
        assert!(ok("list_windows", json!({})));
        assert!(ok("launch", json!({"program": "gimp"})));
        assert!(ok("click", json!({"x": 2, "y": 3})));
        assert!(ok("click", json!({"x": 2, "y": 3, "button": 3})));
        assert!(ok("type", json!({"text": "Привет; $(test)"})));
        assert!(ok("key", json!({"key": "ctrl+s"})));
        assert!(ok("key", json!({"key": "ctrl+alt+Delete"})));
        assert!(ok("radio_start", json!({"endpoint": "tcp://127.0.0.1:1234"})));
        assert!(ok("code_status", json!({})));
        for (n, a) in [
            ("launch", json!({"program": "/bin/sh"})),
            ("launch", json!({})),
            ("click", json!({"x": true, "y": 1})),
            ("click", json!({"x": 1.0, "y": 1})),
            ("click", json!({"x": 8192, "y": 1})),
            ("click", json!({"x": 1, "y": 1, "button": 4})),
            ("click", json!({"x": 5, "y": 5, "shell": true})),
            ("key", json!({"key": "--file=/tmp/key"})),
            ("key", json!({"key": "ctrl+ctrl+ctrl+ctrl+ctrl+s"})),
            ("type", json!({"text": "a\0b"})),
            ("type", json!({"text": 5})),
            ("list_windows", json!({"x": 1})),
            ("shell", json!({})),
            ("launch", json!([])),
        ] {
            assert!(!ok(n, a.clone()), "{n} {a}");
        }
        assert!(guest_validate(&json!(5), &json!({})).is_err());
        assert_eq!(
            guest_validate(&json!("launch"), &json!({"program": "sh"})),
            Err("Значение отсутствует в разрешённом списке")
        );
    }

    #[test]
    fn python_equality_and_ints() {
        assert!(py_eq(&json!(6144), &json!(6144.0)));
        assert!(py_eq(&json!(true), &json!(1)));
        assert!(!py_eq(&json!(6144), &json!(6145)));
        assert!(!py_eq(&json!("40"), &json!(40)));
        assert_eq!(strict_int(&json!(40)), Some(40));
        assert_eq!(strict_int(&json!(40.0)), None);
        assert_eq!(strict_int(&json!(true)), None);
    }

    /// Шаблон вшит, сценарий установки несёт ключ и гостевой сервер, реестр получает запись мастерской один раз.
    #[test]
    fn template_and_install_script() {
        let row: Value = serde_json::from_str(TEMPLATE).unwrap();
        assert_eq!(row["id"], "workshop");
        assert_eq!(row["where"], "vm:workshop");
        assert_eq!(row["prefix"], false);
        assert!(row["port"].as_u64().unwrap() != row["mcp_port"].as_u64().unwrap());
        assert!(POSTINSTALL.contains("__MCP_TOKEN__") && POSTINSTALL.contains("__GUEST_MCP_B64__"));
        assert!(!POSTINSTALL.contains('\r'));
        let text = post_install_template("echo ok");
        assert!(text.starts_with("#!/bin/sh\nset -eu\n"));
        assert!(text.contains("<<'BLACKFOX_SCRIPT'\necho ok\nBLACKFOX_SCRIPT\n"));
        assert!(text.contains("Description=Установка мастерской\n"));
        assert!(text.ends_with("WantedBy=multi-user.target\nUNIT\n@@VBOX_INSERT_POST_INSTALL_COMMAND@@\n"));
        let u = uuid4();
        assert!(super::super::is_uuid(&u), "{u}");
    }

    #[test]
    fn registry_rows_patches_and_detects_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(
            dir.path().to_path_buf(),
            dir.path().join("web"),
            dir.path().join("data"),
            19301,
        )
        .unwrap();
        let base = vec![
            json!({"id": "openwebrx", "port": 14501, "where": "host"}),
            json!({"id": "code", "port": 14505, "where": "host"}),
            json!({"id": "gitea", "port": 14506, "where": "host"}),
        ];
        let rows = registry_rows(&app, base).unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["where"], "vm:workshop");
        assert_eq!(rows[1]["where"], "vm:workshop");
        assert_eq!(rows[2]["private_output"], true);
        assert_eq!(rows[3]["id"], "workshop");
        // Конфликт по порту 14500 отклоняется
        let conflict = vec![json!({"id": "other", "port": 14500})];
        assert!(registry_rows(&app, conflict).is_err());
    }
}
