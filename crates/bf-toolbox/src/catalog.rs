//! Каталог пакета «Инструменты» и проверка аргументов (hub_toolbox/core.py): снимок описаний
//! `hub/defaults/toolbox.json`, уровни и роли, поиск внешних программ, `core.validate`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use crate::py::py_str;

const SNAPSHOT: &str = include_str!("../../../hub/defaults/toolbox.json");

// ---- каталог пакета (снимок hub_toolbox) ------------------------------------------------------------------------

pub struct Param {
    pub name: String,
    pub label: String,
    pub ty: String,
    pub required: bool,
    pub default: Value,
    pub choices: Vec<Value>,
    pub min: Option<Value>,
    pub max: Option<Value>,
}

pub struct Tool {
    pub id: String,
    pub title: String,
    pub risk: String,
    pub params: Vec<Param>,
    pub needs: Vec<String>,
    pub timeout: u64,
    pub desc: Map<String, Value>,
}

pub struct Package {
    pub categories: Vec<Value>,
    pub tools: Vec<Tool>,
    pub programs: Vec<Value>,
    pub max_str: usize,
    pub max_text: usize,
    pub max_file: usize,
    pub max_files: usize,
}

pub fn package() -> &'static Package {
    static P: OnceLock<Package> = OnceLock::new();
    P.get_or_init(|| {
        let root: Value = serde_json::from_str(SNAPSHOT).expect("defaults/toolbox.json");
        let v = &root["value"];
        let lim = |k: &str| v["limits"][k].as_u64().unwrap_or(0) as usize;
        let tools = v["tools"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|t| {
                let params = t["params"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|p| Param {
                        name: py_str(&p["name"]),
                        label: py_str(&p["label"]),
                        ty: py_str(&p["type"]),
                        required: p["required"].as_bool().unwrap_or(false),
                        default: p.get("default").cloned().unwrap_or(Value::Null),
                        choices: p["choices"]
                            .as_array()
                            .map(|c| c.iter().map(|x| x[0].clone()).collect())
                            .unwrap_or_default(),
                        min: p.get("min").cloned(),
                        max: p.get("max").cloned(),
                    })
                    .collect();
                let mut desc = t.as_object().cloned().unwrap_or_default();
                desc.remove("timeout");
                Tool {
                    id: py_str(&t["id"]),
                    title: py_str(&t["title"]),
                    risk: py_str(&t["risk"]),
                    params,
                    needs: t["needs"]
                        .as_array()
                        .map(|a| a.iter().map(py_str).collect())
                        .unwrap_or_default(),
                    timeout: t["timeout"].as_u64().unwrap_or(30),
                    desc,
                }
            })
            .collect();
        Package {
            categories: v["categories"].as_array().cloned().unwrap_or_default(),
            tools,
            programs: v["programs"].as_array().cloned().unwrap_or_default(),
            max_str: lim("MAX_STR"),
            max_text: lim("MAX_TEXT"),
            max_file: lim("MAX_FILE"),
            max_files: lim("MAX_FILES"),
        }
    })
}

impl Tool {
    /// Описание инструмента из каталога (core.Tool.desc: model, help, category, params…).
    pub fn desc(&self) -> &Map<String, Value> {
        &self.desc
    }
}

/// `core.MAX_FILE`: предел одного входного файла инструмента.
pub fn max_file() -> usize {
    package().max_file
}

/// `core.get(tool_id)`.
pub fn get_tool(id: &str) -> Result<&'static Tool, String> {
    package()
        .tools
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| format!("Нет такого инструмента: {}", crate::py::clip(id, 80)))
}

/// Уровень инструмента для класса исполнения на узле (`_toolbox_action_risk`): неизвестный — по худшему.
pub fn action_risk(args: &Value) -> String {
    let id = crate::py::str_or_empty(args.get("tool"));
    get_tool(&id)
        .map(|t| t.risk.clone())
        .unwrap_or_else(|_| "change".into())
}

/// `core.allowed(tool, role)` по `ROLE_RISKS`.
pub fn allowed(tool: &Tool, role: &str) -> bool {
    match role {
        "user" => tool.risk == "safe",
        "admin" => matches!(tool.risk.as_str(), "safe" | "net"),
        "super_admin" | "dev_admin" => true,
        _ => false,
    }
}

// ---- поиск программ (core.find_program) ----------------------------------------------------------------------

pub fn tools_dirs() -> Vec<PathBuf> {
    if let Some(p) = std::env::var_os("BLACKFOX_TOOLS_DIR").filter(|v| !v.is_empty()) {
        return vec![PathBuf::from(p)];
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_default();
    vec![home.join(".blackfox").join("tools").join("bin")]
}

/// Папки, куда ставят себя программы Windows без записи в PATH (`_WINDOWS_PLACES`).
pub const WINDOWS_PLACES: [(&str, &str); 11] = [
    ("LOCALAPPDATA", "Microsoft/WinGet/Links"),
    ("LOCALAPPDATA", "Pandoc"),
    ("ProgramFiles", "7-Zip"),
    ("ProgramFiles", "Tesseract-OCR"),
    ("ProgramFiles", "LibreOffice/program"),
    ("ProgramFiles", "Graphviz/bin"),
    ("ProgramFiles", "qpdf*/bin"),
    ("ProgramFiles", "Pandoc"),
    ("ProgramFiles", "ImageMagick*"),
    ("ProgramFiles", "Microsoft VS Code/bin"),
    ("LOCALAPPDATA", "Programs/Microsoft VS Code/bin"),
];

pub fn wild_match(pat: &str, name: &str) -> bool {
    match pat.split_once('*') {
        None => pat == name,
        Some((a, b)) => name.len() >= a.len() + b.len() && name.starts_with(a) && name.ends_with(b),
    }
}

/// `sorted(Path(root).glob(pattern), reverse=True)` для шаблонов с `*` внутри одного имени.
pub fn glob_dirs(root: &Path, pattern: &str) -> Vec<PathBuf> {
    let mut cur = vec![root.to_path_buf()];
    for part in pattern.split('/') {
        let mut next = vec![];
        for dir in cur {
            if part.contains('*') {
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    for e in rd.flatten() {
                        if wild_match(part, &e.file_name().to_string_lossy()) {
                            next.push(e.path());
                        }
                    }
                }
            } else {
                let p = dir.join(part);
                if p.exists() {
                    next.push(p);
                }
            }
        }
        cur = next;
    }
    cur.sort();
    cur.reverse();
    cur.into_iter().filter(|p| p.is_dir()).collect()
}

pub fn windows_places() -> Vec<PathBuf> {
    let mut out = vec![];
    for (var, pattern) in WINDOWS_PLACES {
        if let Some(root) = std::env::var_os(var).map(PathBuf::from) {
            if root.is_dir() {
                out.extend(glob_dirs(&root, pattern));
            }
        }
    }
    out
}

#[cfg(unix)]
pub fn executable_file(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
pub fn executable_file(p: &Path) -> bool {
    p.is_file()
}

/// `shutil.which(name, path=folder)`.
pub fn which_in(name: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        // расширения — как в PATHEXT (`ffmpeg.EXE`, как у shutil.which); сравнение с именем — без учёта регистра
        let list: Vec<String> = pathext
            .split(';')
            .filter(|e| !e.is_empty())
            .map(String::from)
            .collect();
        if list.iter().any(|e| {
            name.to_ascii_lowercase()
                .ends_with(e.to_ascii_lowercase().as_str())
        })
        {
            vec![String::new()]
        } else {
            list
        }
    } else {
        vec![String::new()]
    };
    if name.contains('/') || (cfg!(windows) && name.contains('\\')) {
        let p = PathBuf::from(name);
        return exts
            .iter()
            .map(|e| PathBuf::from(format!("{name}{e}")))
            .find(|c| executable_file(c))
            .or_else(|| executable_file(&p).then_some(p));
    }
    for dir in folders {
        for e in &exts {
            let c = dir.join(format!("{name}{e}"));
            if executable_file(&c) {
                return Some(c);
            }
        }
    }
    None
}

pub fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default()
}

/// `core.find_program(name)` -> путь | None: PATH процесса, папки портативных программ, PATH из реестра Windows
/// (поставленное через winget после запуска хаба видно без перезапуска) и папки, куда программы ставят себя сами.
pub fn find_program(name: &str) -> Option<String> {
    if let Some(p) = which_in(name, &path_dirs()) {
        return Some(p.to_string_lossy().into_owned());
    }
    let mut folders = tools_dirs();
    if cfg!(windows) {
        folders.extend(crate::regpath::registry_path());
        folders.extend(windows_places());
    }
    which_in(name, &folders).map(|p| p.to_string_lossy().into_owned())
}

/// `shutil.which(name)`: только PATH процесса.
pub fn find_program_in_path(name: &str) -> Option<String> {
    which_in(name, &path_dirs()).map(|p| p.to_string_lossy().into_owned())
}

pub fn available(tool: &Tool) -> bool {
    tool.needs.is_empty() || tool.needs.iter().any(|n| find_program(n).is_some())
}

/// `core.describe(tool)`.
pub fn describe(tool: &Tool) -> Value {
    let mut out = Map::new();
    for (k, v) in &tool.desc {
        if k == "model" {
            out.insert("available".into(), available(tool).into());
        }
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

/// `hub_toolbox.catalog(role)`.
pub fn catalog(role: &str) -> Vec<Value> {
    package()
        .tools
        .iter()
        .filter(|t| allowed(t, role))
        .map(describe)
        .collect()
}

// ---- аргументы и проверка (core.validate) ----------------------------------------------------------------------

#[derive(Clone)]
pub struct FileArg {
    pub name: String,
    pub data: Vec<u8>,
}

#[derive(Clone)]
pub enum Arg {
    J(Value),
    F(FileArg),
    Fs(Vec<FileArg>),
}

impl Arg {
    pub fn is_none(&self) -> bool {
        matches!(self, Arg::J(Value::Null))
    }
    pub fn is_empty_str(&self) -> bool {
        matches!(self, Arg::J(Value::String(s)) if s.is_empty())
    }
}

pub type Args = Vec<(String, Arg)>;

pub fn args_get<'a>(args: &'a Args, k: &str) -> Option<&'a Arg> {
    args.iter().find(|(n, _)| n == k).map(|(_, v)| v)
}

pub fn args_set(args: &mut Args, k: &str, v: Arg) {
    if let Some(slot) = args.iter_mut().find(|(n, _)| n == k) {
        slot.1 = v;
    } else {
        args.push((k.to_string(), v));
    }
}

pub fn args_from(v: &Map<String, Value>) -> Args {
    v.iter()
        .map(|(k, x)| (k.clone(), Arg::J(x.clone())))
        .collect()
}

/// `int(s)` Python для строки: пробелы по краям, знак, подчёркивания между цифрами.
pub fn py_int(s: &str) -> Option<i64> {
    let t = s.trim();
    let t = strip_underscores(t)?;
    if t.is_empty() || t.starts_with("+-") || t.starts_with("-+") {
        return None;
    }
    t.parse::<i64>().ok()
}

pub fn strip_underscores(t: &str) -> Option<String> {
    if !t.contains('_') {
        return Some(t.to_string());
    }
    let b: Vec<char> = t.chars().collect();
    for (i, c) in b.iter().enumerate() {
        if *c == '_'
            && !(i > 0 && i + 1 < b.len() && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit())
        {
            return None;
        }
    }
    Some(t.replace('_', ""))
}

/// `float(s)` Python.
pub fn py_float(s: &str) -> Option<f64> {
    let t = strip_underscores(s.trim())?;
    let low = t.to_ascii_lowercase();
    let body = low.trim_start_matches(['+', '-']);
    if !matches!(body, "inf" | "infinity" | "nan")
        && !body
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | '+' | '-'))
    {
        return None;
    }
    t.parse::<f64>().ok()
}

pub fn num_lt(a: f64, b: &Value) -> bool {
    b.as_f64().is_some_and(|b| a < b)
}

pub fn num_gt(a: f64, b: &Value) -> bool {
    b.as_f64().is_some_and(|b| a > b)
}

pub fn opt_str(v: &Option<Value>) -> String {
    v.as_ref().map(py_str).unwrap_or_else(|| "None".into())
}

/// `core._value(p, raw)`.
pub fn value_of(pkg: &Package, p: &Param, raw: &Arg) -> Result<Arg, String> {
    let label = format!("«{}»", p.label);
    if p.ty == "file" || p.ty == "files" {
        let items: Vec<&Arg> = match (p.ty.as_str(), raw) {
            ("files", Arg::Fs(v)) => {
                if v.is_empty() || v.len() > pkg.max_files {
                    return Err(format!(
                        "{label}: приложите от 1 до {} файлов",
                        pkg.max_files
                    ));
                }
                return check_files(pkg, &label, v).map(|_| raw.clone());
            }
            ("files", Arg::J(Value::Array(a))) if !a.is_empty() && a.len() <= pkg.max_files => {
                return Err(format!("{label}: нужен файл"));
            }
            ("files", _) => {
                return Err(format!(
                    "{label}: приложите от 1 до {} файлов",
                    pkg.max_files
                ))
            }
            (_, x) => vec![x],
        };
        return match items[0] {
            Arg::F(f) => check_files(pkg, &label, std::slice::from_ref(f)).map(|_| raw.clone()),
            _ => Err(format!("{label}: нужен файл")),
        };
    }
    let Arg::J(raw) = raw else {
        return Err(format!("{label}: нужен текст"));
    };
    if p.ty == "bool" {
        if let Value::Bool(_) = raw {
            return Ok(Arg::J(raw.clone()));
        }
        if raw.as_f64().is_some_and(|f| f == 0.0 || f == 1.0) {
            return Ok(Arg::J(raw.clone()));
        }
        let s = py_str(raw).to_lowercase();
        if matches!(s.as_str(), "true" | "1" | "да" | "on") {
            return Ok(Arg::J(true.into()));
        }
        if matches!(s.as_str(), "false" | "0" | "нет" | "off" | "") {
            return Ok(Arg::J(false.into()));
        }
        return Err(format!("{label}: нужно да или нет"));
    }
    if p.ty == "int" || p.ty == "float" {
        let bad = || {
            format!(
                "{label}: нужно {}",
                if p.ty == "int" {
                    "целое число"
                } else {
                    "число"
                }
            )
        };
        if raw.is_boolean() {
            return Err(bad());
        }
        let text = py_str(raw);
        let (number, out) = if p.ty == "int" {
            let n = py_int(&text).ok_or_else(bad)?;
            (n as f64, json!(n))
        } else {
            let f = py_float(&text.trim().replace(',', ".")).ok_or_else(bad)?;
            (
                f,
                serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
            )
        };
        if !number.is_finite()
            || p.min.as_ref().is_some_and(|m| num_lt(number, m))
            || p.max.as_ref().is_some_and(|m| num_gt(number, m))
        {
            return Err(format!(
                "{label}: допустимо от {} до {}",
                opt_str(&p.min),
                opt_str(&p.max)
            ));
        }
        return Ok(Arg::J(out));
    }
    let Value::String(s) = raw else {
        return Err(format!("{label}: нужен текст"));
    };
    if p.ty == "choice" {
        if !p.choices.iter().any(|c| c == raw) {
            return Err(format!(
                "{label}: допустимые значения — {}",
                p.choices.iter().map(py_str).collect::<Vec<_>>().join(", ")
            ));
        }
        return Ok(Arg::J(raw.clone()));
    }
    let limit = if p.ty == "text" {
        pkg.max_text
    } else {
        pkg.max_str
    };
    if s.chars().count() > limit {
        return Err(format!("{label}: не длиннее {limit} символов"));
    }
    if p.ty == "path" && s.contains('\0') {
        return Err(format!("{label}: неверный путь"));
    }
    Ok(Arg::J(raw.clone()))
}

pub fn check_files(pkg: &Package, label: &str, items: &[FileArg]) -> Result<(), String> {
    for f in items {
        if f.data.len() > pkg.max_file {
            return Err(format!(
                "{label}: файл «{}» больше {} МБ",
                f.name,
                pkg.max_file / 1_048_576
            ));
        }
    }
    Ok(())
}

pub fn sorted_unknown(names: impl Iterator<Item = String>) -> String {
    let mut v: Vec<String> = names.collect();
    v.sort();
    v.dedup();
    v.truncate(5);
    v.join(", ")
}

/// `core.validate(tool, args)` -> значения по всем параметрам (None — значение по умолчанию отсутствует).
pub fn validate(tool: &Tool, args: &Args) -> Result<Args, String> {
    let pkg = package();
    let unknown: Vec<String> = args
        .iter()
        .filter(|(k, _)| !tool.params.iter().any(|p| &p.name == k))
        .map(|(k, _)| k.clone())
        .collect();
    if !unknown.is_empty() {
        return Err(format!(
            "Лишние поля: {}",
            sorted_unknown(unknown.into_iter())
        ));
    }
    let mut out = vec![];
    for p in &tool.params {
        let raw = args_get(args, &p.name)
            .cloned()
            .unwrap_or(Arg::J(Value::Null));
        let text_like = p.ty == "text" || p.ty == "str";
        if raw.is_none() || (raw.is_empty_str() && (!text_like || p.required)) {
            if p.required {
                return Err(format!("Заполните поле «{}»", p.label));
            }
            out.push((p.name.clone(), Arg::J(p.default.clone())));
            continue;
        }
        out.push((p.name.clone(), value_of(pkg, p, &raw)?));
    }
    Ok(out)
}

