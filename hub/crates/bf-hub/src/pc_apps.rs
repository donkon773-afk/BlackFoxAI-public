//! Программы ПК хаба: один список для вкладки «Инструменты» и открытие их окон (apps_mcp.py: `program_rows`,
//! `catalog`, `open_app`, `Apps.open_window`, `Apps._open_file`, `child_env`, `bridge_flag`; профиль РадиоПульс —
//! pc_apps_mcp.py: `load_profiles`, `check_profile`, `Apps.vars`, `fill`).
//!
//! Перенесено то, что нужно HTTP-хабу: действия `apps` и `app_open` пакета «Инструменты», строки `desktop:*`
//! реестра супер-админа и список программ живых окон. MCP-серверы коннекторов apps и pc-apps остаются отдельными
//! процессами Python (`apps_mcp.py`, `pc_apps_mcp.py`), их запускает Студия (studio/connectors.rs).
//!
//! Всё, что трогает систему, идёт через `Host`; тесты подменяют его целиком.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::app::App;
use crate::util::{clip, py_str};

/// Профиль РадиоПульс из поставки (pc_apps/radiopulse.json Python-хаба); `pc_apps\` в корне хаба важнее.
const RADIOPULSE_PROFILE: &str = include_str!("../../../defaults/pc_apps/radiopulse.json");

const SECRET_ENV: [&str; 6] = ["KEY", "TOKEN", "SECRET", "PASSW", "CREDENTIAL", "AUTH"];

/// `ARTCRAFT`: имя файла (без -cli.exe) -> (название, что умеет одной строкой).
const ARTCRAFT: [(&str, &str, &str); 17] = [
    ("cadcraft", "CADCraft", "чертежи и модели для производства (САПР)"),
    ("deckcraft", "DeckCraft", "презентации и колоды слайдов"),
    ("figcraft", "FigCraft", "рисунки, схемы и иллюстрации"),
    ("gridcraft", "GridCraft", "таблицы и расчёты"),
    ("pdfcraft", "PdfCraft", "PDF-документы"),
    ("photocraft", "PhotoCraft", "фотографии и изображения"),
    ("wordcraft", "WordCraft", "текстовые документы"),
    ("lightcraft", "LightCraft", "освещение и световые схемы"),
    ("filmcraft", "FilmCraft", "видео и монтаж"),
    ("designcraft", "DesignCraft", "дизайн-макеты"),
    ("vectorcraft", "VectorCraft", "векторная графика"),
    ("effectcraft", "EffectCraft", "эффекты и обработка изображений"),
    ("soundcraft", "SoundCraft", "звук и звуковые дорожки"),
    ("materialcraft", "MaterialCraft", "материалы и их свойства"),
    ("texturecraft", "TextureCraft", "текстуры"),
    ("solidcraft", "SolidCraft", "3D-тела и модели"),
    (
        "craft-anything",
        "Craft Anything",
        "универсальный помощник ArtCraft: собрать результат из программ набора",
    ),
];

/// `RESERVED`: служебные имена инструментов коннектора.
const RESERVED: [&str; 12] = [
    "apps_list",
    "hubtools",
    "radiopulse",
    "vscode",
    "machines",
    "workshop",
    "maps",
    "radio",
    "knowledge",
    "git",
    "net",
    "graphics",
];

/// `bridge_flag(app)`: флаг подключения MCP к открытому окну; None — моста нет.
pub fn bridge_flag(app: &str) -> Option<&'static str> {
    match app {
        "photocraft" | "effectcraft" | "filmcraft" | "texturecraft" | "anicraft" => Some("--bridge"),
        "figcraft" => Some("--attach"),
        "mailcraft" | "craft-anything" => None,
        _ => Some("--connect"),
    }
}

/// Ошибка открытия окна: `AppError` (текст уходит человеку как есть) или `OSError` (имя класса исключения).
#[derive(Debug, Clone, PartialEq)]
pub enum AppErr {
    App(String),
    Os(&'static str),
}

fn app_err<T>(text: impl Into<String>) -> Result<T, AppErr> {
    Err(AppErr::App(text.into()))
}

/// Имя класса исключения Python для ошибки запуска процесса.
pub fn os_error_name(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::NotFound => "FileNotFoundError",
        std::io::ErrorKind::PermissionDenied => "PermissionError",
        _ => "OSError",
    }
}

/// `Host`: всё, что трогает систему.
pub trait Host {
    /// Папки установки программ (обычно C:\Program Files).
    fn program_roots(&self) -> Vec<PathBuf>;
    /// Программа по имени (PATH и типичные места установки).
    fn find_program(&self, name: &str) -> Option<String>;
    /// Окно программы — отдельным процессом: оно живёт и после ответа хаба.
    fn launch(&self, argv: &[String]) -> std::io::Result<()>;
}

pub struct RealHost;

impl Host for RealHost {
    fn program_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = vec![];
        for name in ["ProgramFiles", "ProgramW6432"] {
            if let Some(v) = std::env::var_os(name).filter(|v| !v.is_empty()) {
                let p = PathBuf::from(v);
                if !roots.contains(&p) {
                    roots.push(p);
                }
            }
        }
        if cfg!(windows) && roots.is_empty() {
            roots.push(PathBuf::from("C:\\Program Files"));
        }
        roots
    }

    fn find_program(&self, name: &str) -> Option<String> {
        crate::toolbox::find_program(name)
    }

    fn launch(&self, argv: &[String]) -> std::io::Result<()> {
        let mut cmd = std::process::Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW
            cmd.creation_flags(0x0000_0008 | 0x0000_0200 | 0x0800_0000);
        }
        cmd.spawn().map(drop)
    }
}

/// `child_env()`: окружение дочерних процессов без секретов и без переменных хаба.
pub fn child_env() -> Vec<(String, String)> {
    let mut env: BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| {
            let up = k.to_uppercase();
            !SECRET_ENV.iter().any(|m| up.contains(m))
                && !up.starts_with("BLACKFOX_")
                && up != "PYTHONIOENCODING"
        })
        .collect();
    env.insert("PYTHONIOENCODING".into(), "utf-8".into());
    env.into_iter().collect()
}

// ---- программы ---------------------------------------------------------------------------------------------------

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `_dirs(folder)`: подпапки по имени (у WindowsPath сравнение без учёта регистра).
fn dirs(folder: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(folder)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|p| path_str(p).to_lowercase());
    out
}

/// `_stem(title)`: имя файла программы из названия папки: «Craft Anything» -> craft-anything.
fn stem(title: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for ch in title.to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' {
            if gap {
                out.push('-');
                gap = false;
            }
            out.push(ch);
        } else {
            gap = true;
        }
    }
    if gap {
        out.push('-');
    }
    out.trim_matches('-').to_string()
}

fn known(stem: &str) -> Option<(&'static str, &'static str)> {
    ARTCRAFT.iter().find(|r| r.0 == stem).map(|r| (r.1, r.2))
}

/// `craft_programs(host)`: установленные программы ArtCraft по шаблонам установки.
fn craft_programs(host: &dyn Host) -> BTreeMap<String, Value> {
    let mut out: BTreeMap<String, Value> = BTreeMap::new();
    for root in host.program_roots() {
        let mut folders = dirs(&root.join("ArtCraft"));
        folders.extend(dirs(&root));
        for folder in folders {
            let name = folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.to_lowercase() == "artcraft" {
                continue;
            }
            let st = stem(&name);
            let exe = folder.join(format!("{st}-cli.exe"));
            if st.is_empty() || RESERVED.contains(&st.as_str()) || !exe.is_file() {
                continue;
            }
            let (title, about) = match known(&st) {
                Some((t, a)) => (t.to_string(), a.to_string()),
                None => (
                    name.clone(),
                    "программа ArtCraft: список её инструментов даст find".to_string(),
                ),
            };
            out.entry(st.clone()).or_insert_with(|| {
                json!({"id": st, "kind": "craft", "title": title, "about": about, "exe": path_str(&exe),
                    "gui": path_str(&exe.with_file_name(format!("{st}.exe"))), "installed": true})
            });
        }
    }
    out
}

pub(crate) fn home() -> String {
    std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default()
}

/// `os.path.expanduser`: только `~` текущего пользователя.
pub(crate) fn expanduser(text: &str) -> String {
    match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            let h = home();
            if h.is_empty() {
                text.to_string()
            } else {
                format!("{h}{rest}")
            }
        }
        _ => text.to_string(),
    }
}

/// `os.path.normpath` для путей Windows с буквой диска и относительных: обратные косые, без `.` и лишних `..`.
fn normpath(text: &str) -> String {
    if !cfg!(windows) {
        return text.to_string();
    }
    let p = text.replace('/', "\\");
    let (drive, rest) = match p.as_bytes() {
        [_, b':', ..] => p.split_at(2),
        _ => ("", p.as_str()),
    };
    if drive.is_empty() && rest.starts_with("\\\\") {
        return p; // UNC и пути устройств не трогаем
    }
    let rooted = rest.starts_with('\\');
    let mut parts: Vec<&str> = vec![];
    for part in rest.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let body = parts.join("\\");
    let out = format!("{drive}{}{body}", if rooted { "\\" } else { "" });
    if out.is_empty() {
        ".".into()
    } else {
        out
    }
}

/// `fill(text, values)`: {имя} → значение; неизвестное имя — ошибка профиля.
fn fill(text: &str, values: &Map<String, Value>) -> Result<String, String> {
    let re = regex::Regex::new(r"\{(\w+)\}").expect("regex");
    let mut out = String::new();
    let mut last = 0;
    for m in re.captures_iter(text) {
        let whole = m.get(0).expect("match");
        let Some(v) = values.get(&m[1]) else {
            return Err(format!("В профиле неизвестная подстановка {{{}}}", &m[1]));
        };
        out.push_str(&text[last..whole.start()]);
        out.push_str(&py_str(v));
        last = whole.end();
    }
    out.push_str(&text[last..]);
    Ok(out)
}

fn name_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 40
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

fn pattern_ok(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => fancy_regex::Regex::new(s).is_ok(),
        Some(_) => false,
    }
}

/// `check_profile(p)`: профиль приложения ПК; битый профиль в список не попадает.
fn check_profile(mut p: Value) -> Option<Value> {
    let obj = p.as_object_mut()?;
    if !name_ok(&obj.get("id").map(py_str).unwrap_or_default()) {
        return None;
    }
    for key in ["areas", "actions", "vars"] {
        if !obj.entry(key).or_insert_with(|| json!({})).is_object() {
            return None;
        }
    }
    for key in ["logs", "deny", "redact", "ports", "launch"] {
        if !obj.entry(key).or_insert_with(|| json!([])).is_array() {
            return None;
        }
    }
    for (name, area) in obj["areas"].as_object()? {
        if !name_ok(name) || !area.get("path").is_some_and(Value::is_string) {
            return None;
        }
    }
    for name in obj["logs"].as_array()? {
        if !name
            .as_str()
            .is_some_and(|n| obj["areas"].get(n).is_some())
        {
            return None;
        }
    }
    for (name, act) in obj["actions"].as_object()? {
        if !name_ok(name)
            || !act
                .get("command")
                .and_then(Value::as_array)
                .is_some_and(|c| !c.is_empty())
        {
            return None;
        }
        let params = match act.get("params") {
            None => continue,
            Some(v) => v.as_object()?,
        };
        for (pname, spec) in params {
            let ty = spec.get("type").and_then(Value::as_str);
            if !name_ok(pname)
                || !spec.is_object()
                || !matches!(ty, Some("integer" | "number" | "enum" | "string"))
            {
                return None;
            }
            if ty == Some("string")
                && (!pattern_ok(spec.get("pattern"))
                    || !crate::util::truthy(spec.get("pattern")))
            {
                return None;
            }
        }
    }
    for rule in obj["redact"].as_array()? {
        if rule.is_object()
            && !rule
                .get("pattern")
                .is_some_and(|v| v.is_string() && pattern_ok(Some(v)))
        {
            return None;
        }
    }
    Some(p)
}

/// Профиль РадиоПульс: `pc_apps\*.json` в корне хаба (как `load_profiles` — позже идущий файл заслоняет раньше
/// идущий), иначе вшитая копия.
fn radiopulse_profile(base: &Path) -> Option<Value> {
    let dir = base.join("pc_apps");
    let texts: Vec<String> = if dir.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e == "json"))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
            .iter()
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .collect()
    } else {
        vec![RADIOPULSE_PROFILE.to_string()]
    };
    texts
        .iter()
        .filter_map(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok())
        .filter_map(check_profile)
        .rfind(|p| p["id"] == "radiopulse")
}

/// `pc_apps_mcp.Apps.vars(p)`: подстановки профиля.
fn profile_vars(p: &Value, state: &str) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    out.insert("state".into(), json!(state));
    out.insert("home".into(), json!(home()));
    for (name, spec) in p["vars"].as_object().into_iter().flatten() {
        let (env, default) = match spec {
            Value::Object(o) => (
                o.get("env").and_then(Value::as_str).filter(|e| !e.is_empty()),
                o.get("default"),
            ),
            other => (None, Some(other)),
        };
        let value = env
            .and_then(|e| std::env::var(e).ok())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                default
                    .filter(|d| crate::util::truthy(Some(d)))
                    .map(py_str)
                    .unwrap_or_default()
            });
        out.insert(name.clone(), json!(expanduser(&value)));
    }
    for name in ["data", "exe"] {
        if let Some(text) = p.get(name).and_then(Value::as_str) {
            let v = fill(text, &out)?;
            out.insert(name.into(), json!(v));
        }
    }
    if let Some(exe) = out.get("exe").and_then(Value::as_str).map(normpath) {
        out.insert("exe_native".into(), json!(exe)); // explorer.exe понимает только обратные косые
    }
    Ok(out)
}

/// `_radiopulse_row(host, state)`: запускаемый файл и команда запуска — из профиля pc_apps/radiopulse.json.
fn radiopulse_row(base: &Path) -> Option<Value> {
    let prof = radiopulse_profile(base)?;
    let values = profile_vars(&prof, &path_str(&base.join(".apps-state"))).ok()?;
    let exe = values
        .get("exe")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut argv: Vec<String> = vec![];
    for part in prof["launch"].as_array().into_iter().flatten() {
        argv.push(fill(&py_str(part), &values).ok()?);
    }
    if argv.is_empty() && !exe.is_empty() {
        argv.push(exe.clone());
    }
    Some(json!({"id": "radiopulse", "kind": "radiopulse", "title": "РадиоПульс",
        "about": "окно станции РадиоПульс на ПК хаба; журналы, отчёты и разбор архива уже делает коннектор pc-apps, здесь — только открытие окна",
        "exe": exe, "gui": exe, "installed": !exe.is_empty() && Path::new(&exe).is_file(), "launch": argv}))
}

/// `_code_window(found)`: bin\code.cmd — обёртка, окно — Code.exe рядом с папкой bin.
pub fn code_window(found: Option<&str>) -> String {
    let Some(found) = found.filter(|f| !f.is_empty()) else {
        return String::new();
    };
    let p = Path::new(found);
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if ext == "exe" {
        return found.to_string();
    }
    if ext == "cmd" || ext == "bat" {
        if let Some(exe) = p.parent().and_then(Path::parent).map(|d| d.join("Code.exe")) {
            if exe.is_file() {
                return path_str(&exe);
            }
        }
    }
    String::new()
}

fn vscode_row(host: &dyn Host) -> Value {
    let found = host.find_program("code");
    json!({"id": "vscode", "kind": "vscode", "title": "VS Code",
        "about": "редактор кода: открыть окно на папке или файле",
        "exe": found.clone().unwrap_or_default(), "gui": code_window(found.as_deref()),
        "installed": found.is_some()})
}

/// `program_rows(host, state)`: все программы коннектора, включая известные, но ещё не установленные.
pub fn program_rows(host: &dyn Host, base: &Path) -> Vec<Value> {
    let mut found = craft_programs(host);
    let mut rows = vec![];
    let mut table: Vec<&(&str, &str, &str)> = ARTCRAFT.iter().collect();
    table.sort_by_key(|r| r.0);
    for (st, title, about) in table {
        match found.remove(*st) {
            Some(row) => rows.push(row),
            None => rows.push(json!({"id": st, "kind": "craft", "title": title, "about": about, "exe": "",
                "gui": "", "installed": false, "not_installed_hint": "программу ставит лаунчер ArtCraft"})),
        }
    }
    rows.extend(found.into_values()); // новые каталоги, которых нет в таблице известных
    if let Some(row) = radiopulse_row(base) {
        rows.push(row);
    }
    rows.push(vscode_row(host));
    rows
}

fn text(row: &Value, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `catalog(host)`: один список программ для MCP и API хаба. MCP не запускается.
pub fn catalog(host: &dyn Host, base: &Path) -> Vec<Value> {
    program_rows(host, base)
        .iter()
        .map(|r| {
            json!({"id": r["id"], "kind": r["kind"], "title": r["title"], "about": r["about"],
                "installed": r["installed"] == true, "path": text(r, "exe"), "gui": text(r, "gui")})
        })
        .collect()
}

/// `Apps._open_file(row, file)`: существующий файл (у VS Code — файл или папка), без аргументов с «-».
pub fn open_file(row: &Value, file: Option<&Value>) -> Result<Option<String>, AppErr> {
    let file = match file {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim(),
        Some(_) => return app_err("file: путь к существующему файлу или пусто"),
    };
    if file.starts_with('-') {
        return app_err("file: путь не может начинаться с «-»");
    }
    let path = PathBuf::from(expanduser(file));
    if row["kind"] == "vscode" {
        if !path.exists() {
            return app_err(format!("Путь не найден: {}", clip(file, 200)));
        }
    } else if !path.is_file() {
        return app_err(format!("Это не существующий файл: {}", clip(file, 200)));
    }
    let full = if path.is_absolute() {
        path
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    Ok(Some(path_str(&full)))
}

fn not_installed(row: &Value) -> AppErr {
    let hint = text(row, "not_installed_hint");
    AppErr::App(format!(
        "Программа «{}» не установлена на этом ПК: {}",
        text(row, "title"),
        if hint.is_empty() {
            "сначала установите её"
        } else {
            &hint
        }
    ))
}

/// `Apps.open_window(row, file)`: открыть графическое окно программы. `budget` — `hub_budget.ensure()`.
pub fn open_window(
    host: &dyn Host,
    row: &Value,
    file: Option<&Value>,
    budget: &dyn Fn() -> Result<(), String>,
) -> Result<String, AppErr> {
    budget().map_err(AppErr::App)?;
    let kind = row["kind"].as_str().unwrap_or("");
    if kind == "craft" && row["installed"] != true {
        return Err(not_installed(row));
    }
    let file = open_file(row, file)?;
    let (exe, gui, title) = (text(row, "exe"), text(row, "gui"), text(row, "title"));
    let mut argv: Vec<String> = match kind {
        "radiopulse" => {
            if exe.is_empty() || !Path::new(&exe).is_file() {
                return app_err(format!(
                    "Нет файла программы РадиоПульс: {} (профиль pc_apps/radiopulse.json)",
                    if exe.is_empty() { "—" } else { &exe }
                ));
            }
            let launch: Vec<String> = row["launch"]
                .as_array()
                .map(|a| a.iter().map(py_str).collect())
                .unwrap_or_default();
            if launch.is_empty() {
                vec![exe]
            } else {
                launch
            }
        }
        "vscode" => {
            if row["installed"] != true {
                return app_err("VS Code не найден на этом ПК: программа code не установлена (поставить — «Инструменты» → «Программы»)");
            }
            if gui.is_empty() || !Path::new(&gui).is_file() {
                return app_err(format!(
                    "VS Code найден ({}), но файл окна Code.exe не нашёлся: откройте редактор вручную",
                    clip(&exe, 200)
                ));
            }
            vec![gui]
        }
        _ => {
            if gui.is_empty() || !Path::new(&gui).is_file() {
                return app_err(format!(
                    "Не найден файл окна программы «{title}»: {}",
                    if gui.is_empty() { "—" } else { &gui }
                ));
            }
            vec![gui]
        }
    };
    if kind != "radiopulse" {
        argv.extend(file.clone());
    }
    host.launch(&argv)
        .map_err(|e| AppErr::Os(os_error_name(&e)))?;
    Ok(format!(
        "Окно «{title}» открыто{}.",
        file.map(|f| format!(" с файлом {f}")).unwrap_or_default()
    ))
}

/// `open_app(app_id, file, host)`: открыть окно программы (API хаба) -> {app, title, opened, note}.
pub fn open_app(
    host: &dyn Host,
    base: &Path,
    app_id: &str,
    budget: &dyn Fn() -> Result<(), String>,
) -> Result<Value, AppErr> {
    let want = app_id.trim();
    let rows = program_rows(host, base);
    let Some(row) = rows.iter().find(|r| r["id"] == want) else {
        return app_err(format!(
            "Нет программы «{}». Список даёт действие apps",
            app_id.chars().take(40).collect::<String>()
        ));
    };
    let note = open_window(host, row, None, budget)?;
    Ok(json!({"app": row["id"], "title": row["title"], "opened": true, "note": note}))
}

// ---- API хаба ----------------------------------------------------------------------------------------------------

/// Действие `apps` пакета «Инструменты»: список программ коннектора apps.
pub fn apps_action(app: &App) -> Value {
    json!({"ok": true, "apps": catalog(&RealHost, &app.base)})
}

/// Действие `app_open` после проверок прав, kill-switch и danger_gate: (код, ответ).
pub fn app_open_action(app: &App, ip: &str, role: &str, app_id: &str) -> (u16, Value) {
    let budget = || crate::toolbox::budget_ensure(app, 0);
    match open_app(&RealHost, &app.base, app_id, &budget) {
        Ok(info) => {
            let note = text(&info, "note");
            app.audit(
                "toolbox_app_open",
                ip,
                &format!("{app_id} — {}", note.chars().take(160).collect::<String>()),
                role,
            );
            (
                200,
                json!({"ok": true, "app": app_id, "title": info["title"], "note": note}),
            )
        }
        Err(AppErr::App(e)) => (400, json!({"ok": false, "error": e})),
        Err(AppErr::Os(name)) => (
            500,
            json!({"ok": false, "error": format!("Не удалось открыть окно программы: {name}")}),
        ),
    }
}

/// Добавка `hub_registry.catalog(role)` для супер-админа: программы ПК (`desktop:*`) и веб-приложения.
pub fn registry_rows(app: &App) -> Result<Vec<Value>, String> {
    let mut rows = desktop_rows(&RealHost, &app.base);
    rows.extend(crate::supervisor::webapps(app)?);
    Ok(rows)
}

fn desktop_rows(host: &dyn Host, base: &Path) -> Vec<Value> {
    catalog(host, base)
        .into_iter()
        .map(|mut r| {
            let id = text(&r, "id");
            r["source_id"] = json!(id);
            r["id"] = json!(format!("desktop:{id}"));
            r["kind"] = json!("desktop");
            r["where"] = json!("host");
            r
        })
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Подставная система (tests/test_apps_mcp.py `FakeHost`): программы «стоят» во временной папке, окна не
    /// открываются — запуски только записываются.
    pub struct FakeHost {
        pub roots: Vec<PathBuf>,
        pub code: Option<String>,
        pub launched: Mutex<Vec<Vec<String>>>,
    }

    impl FakeHost {
        pub fn new(roots: Vec<PathBuf>) -> Self {
            Self {
                roots,
                code: None,
                launched: Mutex::new(vec![]),
            }
        }
    }

    impl Host for FakeHost {
        fn program_roots(&self) -> Vec<PathBuf> {
            self.roots.clone()
        }
        fn find_program(&self, name: &str) -> Option<String> {
            (name == "code").then(|| self.code.clone()).flatten()
        }
        fn launch(&self, argv: &[String]) -> std::io::Result<()> {
            self.launched.lock().unwrap().push(argv.to_vec());
            Ok(())
        }
    }

    pub fn put(folder: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(folder).unwrap();
        let p = folder.join(name);
        std::fs::write(&p, b"x").unwrap();
        p
    }

    fn by_id(rows: &[Value]) -> BTreeMap<String, Value> {
        rows.iter().map(|r| (text(r, "id"), r.clone())).collect()
    }

    fn ok() -> Result<(), String> {
        Ok(())
    }

    /// test_apps_mcp.py::test_discovery_by_templates
    #[test]
    fn discovery_by_templates() {
        let tmp = tempfile::tempdir().unwrap();
        let pf = tmp.path().join("Program Files");
        put(&pf.join("ArtCraft").join("TestCraft"), "testcraft-cli.exe");
        put(&pf.join("OtherCraft"), "othercraft-cli.exe");
        put(&pf.join("Craft Anything"), "craft-anything-cli.exe");
        put(&pf.join("ArtCraft").join("Radiopulse"), "radiopulse-cli.exe");
        put(&pf.join("Plain"), "plain.exe");
        let base = tmp.path().join("base");
        let rows = by_id(&catalog(&FakeHost::new(vec![pf]), &base));
        assert!(rows["testcraft"]["installed"] == true);
        assert!(text(&rows["testcraft"], "path").ends_with("testcraft-cli.exe"));
        assert!(text(&rows["testcraft"], "gui").ends_with("testcraft.exe"));
        assert_eq!(rows["othercraft"]["title"], "OtherCraft");
        assert!(rows["craft-anything"]["installed"] == true);
        assert_eq!(rows["craft-anything"]["title"], "Craft Anything");
        assert!(!rows.contains_key("plain"));
        assert_eq!(rows["radiopulse"]["kind"], "radiopulse");
        assert!(rows["pdfcraft"]["installed"] == false && rows["pdfcraft"]["path"] == "");
        assert!(!text(&rows["lightcraft"], "about").is_empty());
        assert!(rows["vscode"]["installed"] == false);
        for r in rows.values() {
            let keys: Vec<&String> = r.as_object().unwrap().keys().collect();
            assert_eq!(keys, ["id", "kind", "title", "about", "installed", "path", "gui"]);
        }
    }

    #[test]
    fn rows_order_like_python() {
        let tmp = tempfile::tempdir().unwrap();
        let pf = tmp.path().join("pf");
        put(&pf.join("ZetaCraft"), "zetacraft-cli.exe");
        put(&pf.join("AlphaCraft"), "alphacraft-cli.exe");
        let ids: Vec<String> = program_rows(&FakeHost::new(vec![pf]), tmp.path())
            .iter()
            .map(|r| text(r, "id"))
            .collect();
        let mut known: Vec<&str> = ARTCRAFT.iter().map(|r| r.0).collect();
        known.sort();
        let mut want: Vec<String> = known.iter().map(|s| s.to_string()).collect();
        want.extend(["alphacraft", "zetacraft", "radiopulse", "vscode"].map(String::from));
        assert_eq!(ids, want);
    }

    #[test]
    fn stem_and_bridge_flags() {
        assert_eq!(stem("Craft Anything"), "craft-anything");
        assert_eq!(stem("  Фото Craft 2 "), "craft-2");
        for name in ["cadcraft", "gridcraft", "newcraft"] {
            assert_eq!(bridge_flag(name), Some("--connect"));
        }
        for name in ["photocraft", "effectcraft", "filmcraft", "texturecraft", "anicraft"] {
            assert_eq!(bridge_flag(name), Some("--bridge"));
        }
        assert_eq!(bridge_flag("figcraft"), Some("--attach"));
        assert_eq!(bridge_flag("mailcraft"), None);
        assert_eq!(bridge_flag("craft-anything"), None);
    }

    /// Профиль РадиоПульс: подстановки, команда запуска через explorer.exe с обратными косыми.
    #[test]
    fn radiopulse_row_from_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("rp");
        let dir = tmp.path().join("pc_apps");
        std::fs::create_dir_all(&dir).unwrap();
        let prof: Value = serde_json::from_str(RADIOPULSE_PROFILE).unwrap();
        let mut mine = prof.clone();
        mine["vars"]["datadir"] = json!({"default": path_str(&data).replace('\\', "/")});
        std::fs::write(dir.join("radiopulse.json"), mine.to_string()).unwrap();
        let row = radiopulse_row(tmp.path()).unwrap();
        assert_eq!(row["installed"], false);
        let exe = text(&row, "exe");
        assert!(exe.ends_with("/app/radiopulse-pc.exe"), "{exe}");
        assert_eq!(row["launch"][0], "explorer.exe");
        if cfg!(windows) {
            assert!(row["launch"][1].as_str().unwrap().ends_with("\\app\\radiopulse-pc.exe"));
        }
        put(&data.join("app"), "radiopulse-pc.exe");
        let row = radiopulse_row(tmp.path()).unwrap();
        assert_eq!(row["installed"], true);
        let host = FakeHost::new(vec![]);
        let note = open_window(&host, &row, None, &ok).unwrap();
        assert_eq!(note, "Окно «РадиоПульс» открыто.");
        assert_eq!(host.launched.lock().unwrap()[0][0], "explorer.exe");
        // битый профиль — строки нет; вшитая копия проходит проверку
        std::fs::write(dir.join("radiopulse.json"), "{\"id\": \"radiopulse\", \"launch\": 5}").unwrap();
        assert!(radiopulse_row(tmp.path()).is_none());
        assert!(check_profile(prof).is_some());
    }

    #[test]
    fn normpath_and_fill() {
        if cfg!(windows) {
            assert_eq!(normpath("C:/a/./b/../c.exe"), "C:\\a\\c.exe");
            assert_eq!(normpath("a//b/"), "a\\b");
            assert_eq!(normpath("C:/../x"), "C:\\x");
        }
        let mut v = Map::new();
        v.insert("a".into(), json!("1"));
        assert_eq!(fill("{a}-{a}", &v).unwrap(), "1-1");
        assert!(fill("{b}", &v).unwrap_err().contains("{b}"));
    }

    /// test_apps_mcp.py::test_app_open_gates_and_launch (часть про сам запуск) и ошибки `open_window`.
    #[test]
    fn open_app_launches_gui_only() {
        let tmp = tempfile::tempdir().unwrap();
        let pf = tmp.path().join("Program Files");
        put(&pf.join("ArtCraft").join("TestCraft"), "testcraft-cli.exe");
        let gui = put(&pf.join("ArtCraft").join("TestCraft"), "testcraft.exe");
        put(&pf.join("NoGui"), "nogui-cli.exe");
        let host = FakeHost::new(vec![pf]);
        let info = open_app(&host, tmp.path(), " testcraft ", &ok).unwrap();
        assert_eq!(info["app"], "testcraft");
        assert_eq!(info["title"], "TestCraft");
        assert_eq!(info["note"], "Окно «TestCraft» открыто.");
        assert_eq!(*host.launched.lock().unwrap(), vec![vec![path_str(&gui)]]);
        let err = |r: Result<Value, AppErr>| match r {
            Err(AppErr::App(e)) => e,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            err(open_app(&host, tmp.path(), "nope", &ok)),
            "Нет программы «nope». Список даёт действие apps"
        );
        assert!(err(open_app(&host, tmp.path(), "pdfcraft", &ok))
            .contains("не установлена на этом ПК: программу ставит лаунчер ArtCraft"));
        assert!(err(open_app(&host, tmp.path(), "nogui", &ok)).starts_with("Не найден файл окна программы «NoGui»"));
        assert!(err(open_app(&host, tmp.path(), "vscode", &ok)).starts_with("VS Code не найден"));
        assert_eq!(
            err(open_app(&host, tmp.path(), "testcraft", &|| Err("мало памяти".into()))),
            "мало памяти"
        );
        assert_eq!(host.launched.lock().unwrap().len(), 1);
    }

    #[test]
    fn open_file_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let f = put(tmp.path(), "a.txt");
        let craft = json!({"kind": "craft"});
        let code = json!({"kind": "vscode"});
        assert_eq!(open_file(&craft, None).unwrap(), None);
        assert_eq!(open_file(&craft, Some(&json!(path_str(&f)))).unwrap(), Some(path_str(&f)));
        assert!(open_file(&craft, Some(&json!(""))).is_err());
        assert!(open_file(&craft, Some(&json!(5))).is_err());
        assert!(open_file(&craft, Some(&json!("-x"))).is_err());
        assert!(open_file(&craft, Some(&json!(path_str(tmp.path())))).is_err());
        assert!(open_file(&code, Some(&json!(path_str(tmp.path())))).is_ok());
        assert!(open_file(&code, Some(&json!(path_str(&tmp.path().join("нет"))))).is_err());
    }

    #[test]
    fn code_window_and_desktop_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let cmd = put(&tmp.path().join("VS").join("bin"), "code.cmd");
        assert_eq!(code_window(Some(&path_str(&cmd))), "");
        let exe = put(&tmp.path().join("VS"), "Code.exe");
        assert_eq!(code_window(Some(&path_str(&cmd))), path_str(&exe));
        assert_eq!(code_window(Some(&path_str(&exe))), path_str(&exe));
        assert_eq!(code_window(None), "");
        let mut host = FakeHost::new(vec![]);
        host.code = Some(path_str(&cmd));
        let rows = by_id(&desktop_rows(&host, tmp.path()));
        let r = &rows["desktop:vscode"];
        assert_eq!(r["source_id"], "vscode");
        assert_eq!(r["kind"], "desktop");
        assert_eq!(r["where"], "host");
        assert_eq!(r["installed"], true);
        let keys: Vec<&String> = r.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["id", "kind", "title", "about", "installed", "path", "gui", "source_id", "where"]
        );
    }

    #[test]
    fn child_env_has_no_secrets() {
        let env = child_env();
        assert!(env.iter().any(|(k, v)| k == "PYTHONIOENCODING" && v == "utf-8"));
        assert!(!env.iter().any(|(k, _)| {
            let up = k.to_uppercase();
            up.starts_with("BLACKFOX_") || up.contains("TOKEN") || up.contains("SECRET")
        }));
    }
}
