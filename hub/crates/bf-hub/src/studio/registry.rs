//! Реестр Студии (studio_registry.Registry): скиллы (папка с SKILL.md), плагины (plugin.json), слэш-команды.
//! Всё это данные: ничего не исполняется. Встроенные скиллы — `studio_skills/` поставки хаба (только чтение).

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use serde_json::{json, Map, Value};

use super::registry_import::{
    count_files, os_name, walk_files, Budget, Fail, MAX_FILE_BYTES, MAX_IMPORT_FILES,
    MAX_PLUGIN_FILES, MAX_SKILL_BYTES,
};
use super::{clip, sv, text_field, SErr, SResult};
use crate::code_ws::{canon, clean_rel, is_secret_name, realpath, CodeError};

pub const BUILTIN_COMMANDS: [(&str, &str); 17] = [
    ("new", "Новый чат"),
    ("clear", "Новый чат с теми же моделями"),
    ("model", "Выбрать модели чата"),
    ("together", "Как работают модели вместе"),
    ("effort", "Усилие модели"),
    ("mode", "Режим: разговор, план, правки"),
    ("files", "Рабочая папка"),
    ("diff", "Изменения чата"),
    ("artifacts", "Артефакты"),
    ("computer", "Управление компьютером"),
    ("voice", "Голосовой разговор"),
    ("skills", "Скиллы"),
    ("plugins", "Плагины"),
    ("connectors", "Коннекторы"),
    ("settings", "Настройки Студии"),
    ("stop", "Остановить работу"),
    ("help", "Команды Студии"),
];

const MAX_SKILL: usize = 200_000;
const MAX_READ: usize = 40_000;
const MAX_LISTED: usize = 100;

pub struct Registry {
    pub root: PathBuf,
    pub builtin: Option<PathBuf>,
    /// Домашняя папка владельца хаба: источники импорта (~/.claude/skills, кэш плагинов).
    pub home: PathBuf,
    state: Mutex<Value>,
    /// registry.lock Python: история версий скилла читает и пишет инструкцию под ним
    guard: Mutex<()>,
    /// self.lock Python: правка, удаление и замена копии не пересекаются.
    edit: Mutex<()>,
}

/// Поле заголовка: строка или список строк.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Field {
    S(String),
    L(Vec<String>),
}

/// Поля заголовка в порядке появления; повтор ключа заменяет значение на прежнем месте (словарь Python).
pub(super) type Fields = Vec<(String, Field)>;

fn put_field(fields: &mut Fields, key: String, value: Field) {
    match fields.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = value,
        None => fields.push((key, value)),
    }
}

static HEAD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\A---\s*\r?\n(.*?)\r?\n---\s*\r?\n?").unwrap());
static BLOCK_HEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A([>|])([1-9]?[+\-]?|[+\-]?[1-9]?)\z").unwrap());
static FLOW_ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\s*("[^"]*"|'[^']*'|[^,\s][^,]*)"#).unwrap());
static DUMP_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[\w.\-]{1,60}\z").unwrap());

fn starts_blank(line: &str) -> bool {
    line.starts_with([' ', '\t'])
}

fn is_key(line: &str) -> bool {
    let Some((key, value)) = line.split_once(':') else {
        return false;
    };
    let first = line.chars().next().unwrap_or(' ');
    !" \t#-".contains(first)
        && (value.is_empty() || starts_blank(value))
        && !key.trim_matches([' ', '\t', '"', '\'']).is_empty()
}

fn drop_comment(t: &str) -> String {
    t.split(" #").next().unwrap_or("").trim_end().to_string()
}

/// Значение после >: соседние строки — одна, пустая строка — перевод, строка с большим отступом остаётся собой.
fn fold(rows: &[String]) -> String {
    let (mut parts, mut gap, mut deep) = (String::new(), 0usize, false);
    let mut any = false;
    for row in rows {
        if row.is_empty() {
            gap += 1;
            continue;
        }
        let inner = starts_blank(row);
        if any {
            if gap > 0 || deep || inner {
                parts.push_str(&"\n".repeat(gap + usize::from(deep || inner)));
            } else {
                parts.push(' ');
            }
        }
        parts.push_str(row);
        any = true;
        (gap, deep) = (0, inner);
    }
    parts
}

/// Значение после > или |: строки с отступом и пустые. -> (текст, следующая строка).
fn block_scalar(lines: &[&str], at: usize, style: &str, mark: &str) -> (String, usize) {
    let mut stop = at;
    while stop < lines.len() && (lines[stop].trim().is_empty() || starts_blank(lines[stop])) {
        stop += 1;
    }
    let taken = &lines[at..stop];
    let digit = mark.chars().find(char::is_ascii_digit);
    let base = match digit {
        Some(d) => d.to_digit(10).unwrap_or(0) as usize,
        None => taken
            .iter()
            .find(|x| !x.trim().is_empty())
            .map(|x| x.chars().count() - x.trim_start_matches([' ', '\t']).chars().count())
            .unwrap_or(0),
    };
    let mut rows: Vec<String> = taken
        .iter()
        .map(|x| {
            if x.trim().is_empty() {
                String::new()
            } else {
                x.chars().skip(base).collect()
            }
        })
        .collect();
    let mut tail = rows.len();
    while tail > 0 && rows[tail - 1].is_empty() {
        tail -= 1;
    }
    let blank = rows.len() - tail;
    rows.truncate(tail);
    let text = if style == "|" {
        rows.join("\n")
    } else {
        fold(&rows)
    };
    if mark.contains('-') || text.is_empty() {
        return (text, stop);
    }
    let end = if mark.contains('+') {
        "\n".repeat(blank + 1)
    } else {
        "\n".into()
    };
    (text + &end, stop)
}

/// Часть значения в кавычках. -> (текст без экранирования, встретилась ли закрывающая кавычка).
fn closed(text: &str, mark: char) -> (String, bool) {
    let chars: Vec<char> = text.chars().collect();
    let (mut out, mut pos) = (String::new(), 0);
    while pos < chars.len() {
        let c = chars[pos];
        if c == mark {
            if mark != '\'' || chars.get(pos + 1) != Some(&'\'') {
                return (out, true);
            }
            out.push('\'');
            pos += 2;
        } else if c == '\\' && mark == '"' && pos + 1 < chars.len() {
            let code = chars[pos + 1];
            match code {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '"' | '\\' | '/' => out.push(code),
                _ => {
                    out.push('\\');
                    out.push(code);
                }
            }
            pos += 2;
        } else {
            out.push(c);
            pos += 1;
        }
    }
    (out, false)
}

/// Значение в кавычках, в том числе на нескольких строках; незакрытая кавычка кончается на следующем ключе.
fn quoted(lines: &[&str], mut at: usize, first: &str) -> (String, usize) {
    let mark = first.chars().next().unwrap_or('"');
    let mut text = first[mark.len_utf8()..].to_string();
    let mut parts = vec![];
    loop {
        let (piece, done) = closed(&text, mark);
        parts.push(piece);
        if done || at >= lines.len() || (!lines[at].is_empty() && is_key(lines[at])) {
            let kept: Vec<String> = parts.into_iter().filter(|x| !x.is_empty()).collect();
            return (kept.join(" "), at);
        }
        text = lines[at].trim().to_string();
        at += 1;
    }
}

/// Обычное значение и его продолжение на строках с отступом.
fn plain(lines: &[&str], mut at: usize, first: &str) -> (String, usize) {
    let mut parts = if first.is_empty() {
        vec![]
    } else {
        vec![drop_comment(first)]
    };
    while at < lines.len() {
        let line = lines[at];
        if !line.trim().is_empty() && starts_blank(line) {
            parts.push(drop_comment(line.trim()));
        } else if !line.trim().is_empty() || at + 1 >= lines.len() || !starts_blank(lines[at + 1]) {
            break;
        }
        at += 1;
    }
    let kept: Vec<String> = parts.into_iter().filter(|x| !x.is_empty()).collect();
    (kept.join(" "), at)
}

/// [a, "b, c"] -> список. Без закрывающей скобки в конце — обычная строка.
fn flow_list(value: &str) -> Option<Vec<String>> {
    let text = drop_comment(value);
    if !text.ends_with(']') {
        return None;
    }
    if let Ok(Value::Array(rows)) = serde_json::from_str::<Value>(&text) {
        return Some(rows.iter().map(crate::util::py_str).collect());
    }
    let inner = &text[1..text.len() - 1];
    Some(
        FLOW_ITEM
            .captures_iter(inner)
            .map(|c| c[1].trim().trim_matches(['"', '\'']).to_string())
            .collect(),
    )
}

/// Список строками «- значение», с отступом и без него.
fn item_list(lines: &[&str], mut at: usize) -> (Vec<String>, usize) {
    let mut rows = vec![];
    while at < lines.len() {
        let line = lines[at].trim();
        if line.starts_with("- ") || line == "-" {
            rows.push(line[1..].trim().trim_matches(['"', '\'']).to_string());
        } else if !line.is_empty() && !starts_blank(lines[at]) {
            break;
        }
        at += 1;
    }
    (rows, at)
}

/// Текст между чертами -> поля. Неизвестные формы дают строку, а не отказ.
fn head_fields(block: &str) -> Fields {
    let lines: Vec<&str> = block
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut fields: Fields = vec![];
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        at += 1;
        if line.is_empty() || !is_key(line) {
            continue;
        }
        let (k, v) = line.split_once(':').unwrap_or((line, ""));
        let key = k.trim_matches([' ', '\t', '"', '\'']).to_string();
        let value = v.trim();
        let style = if value.starts_with(['>', '|']) {
            BLOCK_HEAD
                .captures(&drop_comment(value))
                .map(|c| (c[1].to_string(), c[2].to_string()))
        } else {
            None
        };
        let rows = if value.starts_with('[') {
            flow_list(value)
        } else {
            None
        };
        let val = if let Some((style, mark)) = style {
            let (t, next) = block_scalar(&lines, at, &style, &mark);
            at = next;
            Field::S(t)
        } else if value.starts_with(['"', '\'']) {
            let (t, next) = quoted(&lines, at, value);
            at = next;
            Field::S(t)
        } else if let Some(rows) = rows {
            Field::L(rows)
        } else if value.is_empty() && lines.get(at).is_some_and(|l| l.trim().starts_with('-')) {
            let (r, next) = item_list(&lines, at);
            at = next;
            Field::L(r)
        } else {
            let (t, next) = plain(&lines, at, value);
            at = next;
            Field::S(t)
        };
        put_field(&mut fields, key, val);
    }
    fields
}

/// -> (поля, тело).
pub(super) fn parse_head(text: &str) -> (Fields, String) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.contains("\n---") {
        if let Some(m) = HEAD_RE.captures(text) {
            let end = m.get(0).map_or(0, |x| x.end());
            return (head_fields(&m[1]), text[end..].to_string());
        }
    }
    (vec![], text.to_string())
}

/// Заголовок файла. Значения в кавычках JSON: описание «> текст» иначе разобралось бы как блок.
pub(super) fn dump_head(fields: &Fields) -> String {
    let mut lines = vec!["---".to_string()];
    for (key, value) in fields {
        if !DUMP_KEY.is_match(key) {
            continue;
        }
        let text = match value {
            Field::S(s) if s == "true" || s == "false" => s.clone(),
            Field::S(s) => bf_proto::pyjson::to_string(s).unwrap_or_default(),
            Field::L(l) => bf_proto::pyjson::to_string(l).unwrap_or_default(),
        };
        lines.push(format!("{key}: {text}"));
    }
    lines.join("\n") + "\n---\n\n"
}

fn field(fields: &Fields, key: &str, limit: usize) -> String {
    let v = fields
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| match v {
            Field::S(s) => s.clone(),
            Field::L(l) => l.join(", "),
        })
        .unwrap_or_default();
    let v = v.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(v.trim(), limit).replace('\n', " ")
}

fn flag(fields: &Fields, key: &str, default: bool) -> bool {
    match field(fields, key, 300).to_lowercase().as_str() {
        "true" | "yes" | "on" => true,
        "false" | "no" | "off" => false,
        _ => default,
    }
}

/// Имя становится папкой реестра: «..», «keep.» и nul туда не попадают.
pub fn good_name(name: &str) -> bool {
    let n = name.chars().count();
    let ok = (1..=60).contains(&n)
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        && name
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-')
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "_.-".contains(c));
    ok && !crate::code_ws::windows_reserved(name.split('.').next().unwrap_or(""))
}

fn identity(fields: &Fields, body: &str, fallback: &str) -> (String, String) {
    let name = field(fields, "name", 300);
    let mut about = field(fields, "description", 400);
    if about.is_empty() {
        about = clip(
            body.lines()
                .find(|x| !x.trim().is_empty())
                .map(|x| x.trim_matches(['#', ' ']).trim().to_string())
                .unwrap_or_default()
                .as_str(),
            400,
        )
        .replace('\n', " ");
    }
    (
        if good_name(&name) {
            name
        } else {
            fallback.to_string()
        },
        about,
    )
}

/// Имя скилла из SKILL.md (`parse_skill(text, fallback)[0]`).
pub(super) fn skill_identity(text: &str, fallback: &str) -> String {
    let (fields, body) = parse_head(text);
    identity(&fields, &body, fallback).0
}

/// Удаление папки или файла без ошибок (rmtree(ignore_errors) / unlink).
fn remove_any(p: &Path) {
    if std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir_all(p);
    } else {
        let _ = std::fs::remove_file(p);
    }
}

fn read_text(p: &Path) -> Option<String> {
    read_text_io(p).ok()
}

/// `open(path, encoding="utf-8", errors="replace").read(MAX_SKILL)`: переводы строк — как в текстовом режиме Python.
pub(super) fn read_text_io(p: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut raw = vec![];
    std::fs::File::open(p)?
        .take(MAX_SKILL as u64 * 4 + 4)
        .read_to_end(&mut raw)?;
    let t = String::from_utf8_lossy(&raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    Ok(t.chars().take(MAX_SKILL).collect())
}

/// $ARGUMENTS, $ARGUMENTS[N], $N и ${CLAUDE_SKILL_DIR}. -> (текст, встретились ли аргументы).
fn fill(body: &str, args: &str, folder: &Path) -> (String, bool) {
    let words = split_args(args);
    let re = regex::Regex::new(
        r"\$\{CLAUDE_SKILL_DIR\}|\$ARGUMENTS\[(\d{1,4})\]|\$ARGUMENTS|\$(\d{1,4})",
    )
    .unwrap();
    let mut used = false;
    let mut out = String::new();
    let mut last = 0;
    for m in re.captures_iter(body) {
        let whole = m.get(0).unwrap();
        // (?!\d) Python: после $N не должно идти ещё цифры
        if m.get(2).is_some() && body[whole.end()..].starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        out.push_str(&body[last..whole.start()]);
        if whole.as_str() == "${CLAUDE_SKILL_DIR}" {
            out.push_str(&folder.to_string_lossy());
        } else {
            used = true;
            match m.get(1).or(m.get(2)) {
                None => out.push_str(args),
                Some(n) => {
                    let n: usize = n.as_str().parse().unwrap_or(usize::MAX);
                    out.push_str(words.get(n).map(String::as_str).unwrap_or(""));
                }
            }
        }
        last = whole.end();
    }
    out.push_str(&body[last..]);
    (out, used)
}

fn split_args(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let (mut words, mut pos) = (vec![], 0);
    while pos < chars.len() {
        let c = chars[pos];
        if c.is_whitespace() {
            pos += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            if let Some(end) = chars[pos + 1..].iter().position(|x| *x == c) {
                words.push(chars[pos + 1..pos + 1 + end].iter().collect());
                pos += end + 2;
                continue;
            }
        }
        let mut stop = pos;
        while stop < chars.len() && !chars[stop].is_whitespace() {
            stop += 1;
        }
        words.push(chars[pos..stop].iter().collect());
        pos = stop;
    }
    words
}

fn slash(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..end];
    let ok = (1..=130).contains(&name.chars().count())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "_.:-".contains(c));
    ok.then(|| (name.to_string(), rest[end..].trim().to_string()))
}

impl Registry {
    pub fn open(root: &Path, builtin: Option<&Path>) -> Registry {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .unwrap_or_default();
        Self::open_with_home(root, builtin, &home)
    }

    pub fn open_with_home(root: &Path, builtin: Option<&Path>, home: &Path) -> Registry {
        for sub in ["skills", "plugins", "commands"] {
            let _ = std::fs::create_dir_all(root.join(sub));
        }
        let state = std::fs::read_to_string(root.join("state.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .filter(Value::is_object)
            .unwrap_or(json!({"disabled": []}));
        let reg = Registry {
            root: root.to_path_buf(),
            builtin: builtin.map(Path::to_path_buf),
            home: home.to_path_buf(),
            state: Mutex::new(state),
            guard: Mutex::new(()),
            edit: Mutex::new(()),
        };
        reg.recover();
        reg
    }

    /// Хаб упал во время импорта: копия, ждавшая замены, не нужна, а отодвинутая прежняя возвращается на место.
    fn recover(&self) {
        let Ok(it) = std::fs::read_dir(&self.root) else {
            return;
        };
        let names: Vec<(PathBuf, String)> = it
            .flatten()
            .map(|e| (e.path(), e.file_name().to_string_lossy().to_string()))
            .collect();
        for (path, name) in &names {
            if name.starts_with(".import-") {
                remove_any(path);
            }
        }
        for (path, name) in &names {
            let Some(rest) = name.strip_prefix(".swap-") else {
                continue;
            };
            let (section, inner) = rest.split_once('-').unwrap_or((rest, ""));
            let target = self.root.join(section).join(inner);
            if matches!(section, "skills" | "plugins")
                && good_name(inner)
                && std::fs::symlink_metadata(&target).is_err()
            {
                let _ = std::fs::rename(path, &target); // занятая папка остаётся до следующего запуска
            } else {
                let _ = std::fs::remove_dir_all(path);
            }
        }
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.guard.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn state(&self) -> Value {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Изменение состояния и запись state.json под одним замком.
    pub(super) fn update_state(&self, f: impl FnOnce(&mut Value)) -> std::io::Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.is_object() {
            *st = json!({});
        }
        f(&mut st);
        let tmp = self.root.join("state.tmp");
        std::fs::write(&tmp, bf_proto::pyjson::to_string(&*st).unwrap_or_default())?;
        std::fs::rename(&tmp, self.root.join("state.json"))
    }

    pub(super) fn edit_lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.edit.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn enabled(&self, key: &str) -> bool {
        !self.state()["disabled"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == key))
    }

    pub fn toggle(&self, key: &str, on: bool) -> SResult<()> {
        let ok = ["skill:", "plugin:", "command:"].iter().any(|p| {
            key.strip_prefix(p).is_some_and(|r| {
                (1..=130).contains(&r.chars().count())
                    && r.chars().all(|c| c.is_alphanumeric() || "_.:-".contains(c))
            })
        });
        if !ok {
            return Err(SErr::bad("Некорректный элемент реестра"));
        }
        self.update_state(|st| {
            let mut rows: Vec<Value> = st["disabled"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|x| x != key)
                .collect();
            if !on {
                rows.push(json!(key));
            }
            st["disabled"] = json!(rows);
        })
        .map_err(|e| io_err(&e))
    }

    fn skills_in(&self, folder: &Path, prefix: &str, source: &str) -> Vec<Value> {
        let origins = self.state()["origins"].clone();
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(folder)
            .map(|it| {
                it.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.join("SKILL.md").is_file())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        let mut out = vec![];
        for dir in dirs {
            let path = dir.join("SKILL.md");
            let Some(text) = read_text(&path) else {
                continue;
            };
            let (fields, body) = parse_head(&text);
            let folder_name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let (name, about) = identity(&fields, &body, &folder_name);
            let full = format!("{prefix}{name}");
            let origin = if prefix.is_empty() {
                origins.get(&folder_name).cloned()
            } else {
                None
            };
            let kind = if !prefix.is_empty() {
                "plugin"
            } else if origin.is_some() {
                "imported"
            } else {
                "own"
            };
            let mut info = Map::new();
            for k in ["allowed-tools", "model", "effort"] {
                info.insert(k.replace('-', "_"), json!(field(&fields, k, 300)));
            }
            out.push(json!({"name": full, "description": about,
                "source": origin.as_ref().map(|o| o["source"].clone()).unwrap_or(json!(source)), "kind": kind,
                "editable": prefix.is_empty() && origin.is_none(), "path": path.to_string_lossy(), "dir": dir.to_string_lossy(),
                "enabled": self.enabled(&format!("skill:{full}")), "argument_hint": field(&fields, "argument-hint", 120),
                "model_invocable": !flag(&fields, "disable-model-invocation", false), "user_invocable": flag(&fields, "user-invocable", true),
                "pin": flag(&fields, "pin-to-chat", false), "title": field(&fields, "title", 80), "icon": field(&fields, "icon", 8),
                "addon": flag(&fields, "addon", false), "connector": field(&fields, "connector", 40), "app": field(&fields, "app", 40),
                "info": info}));
        }
        out
    }

    pub fn plugins(&self) -> Vec<Value> {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(self.root.join("plugins"))
            .map(|it| {
                it.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.join("plugin.json").is_file())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        dirs.iter()
            .map(|d| {
                let meta = std::fs::read_to_string(d.join("plugin.json"))
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    .filter(Value::is_object)
                    .unwrap_or(json!({}));
                let pid = d.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let count = |sub: &str, file: Option<&str>| {
                    std::fs::read_dir(d.join(sub))
                        .map(|it| {
                            it.flatten()
                                .filter(|e| match file {
                                    Some(f) => e.path().join(f).is_file(),
                                    None => e.path().extension().is_some_and(|x| x == "md"),
                                })
                                .count()
                        })
                        .unwrap_or(0)
                };
                let name = if crate::util::truthy(meta.get("name")) { sv(&meta, "name") } else { pid.clone() };
                json!({"id": pid, "name": name.chars().take(80).collect::<String>(),
                    "version": sv(&meta, "version").chars().take(30).collect::<String>(),
                    "description": clip(&sv(&meta, "description"), 300), "enabled": self.enabled(&format!("plugin:{pid}")),
                    "skills": count("skills", Some("SKILL.md")), "commands": count("commands", None)})
            })
            .collect()
    }

    pub fn skills(&self) -> Vec<Value> {
        let mut out = self.skills_in(&self.root.join("skills"), "", "свой");
        if let Some(b) = self.builtin.as_ref().filter(|b| b.is_dir()) {
            let taken: Vec<String> = out.iter().map(|s| sv(s, "name")).collect();
            for mut s in self.skills_in(b, "", "встроенный") {
                if !taken.contains(&sv(&s, "name")) {
                    s["kind"] = json!("builtin");
                    s["source"] = json!("встроенный");
                    s["editable"] = json!(false);
                    out.push(s);
                }
            }
        }
        for p in self.plugins() {
            if p["enabled"] == json!(true) {
                let id = sv(&p, "id");
                out.extend(self.skills_in(
                    &self.root.join("plugins").join(&id).join("skills"),
                    &format!("{id}:"),
                    &id,
                ));
            }
        }
        out
    }

    pub fn find(&self, name: &str) -> Option<Value> {
        self.skills().into_iter().find(|s| sv(s, "name") == name)
    }

    pub fn for_model(&self, off: &[String]) -> Vec<Value> {
        self.skills()
            .into_iter()
            .filter(|s| {
                s["enabled"] == json!(true)
                    && s["model_invocable"] == json!(true)
                    && !off.contains(&sv(s, "name"))
            })
            .collect()
    }

    fn commands_in(&self, folder: &Path, prefix: &str, source: &str) -> Vec<Value> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(folder)
            .map(|it| {
                it.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "md"))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        let mut out = vec![];
        for path in files {
            let Some(text) = read_text(&path) else {
                continue;
            };
            let (fields, body) = parse_head(&text);
            let stem = path
                .file_stem()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let about = identity(&fields, &body, &stem).1;
            let name = format!("{prefix}{stem}");
            out.push(json!({"name": name, "description": about, "source": source, "path": path.to_string_lossy(), "kind": "prompt",
                "enabled": self.enabled(&format!("command:{name}")), "argument_hint": field(&fields, "argument-hint", 120),
                "user_invocable": flag(&fields, "user-invocable", true)}));
        }
        out
    }

    pub fn commands(&self) -> Vec<Value> {
        let mut out: Vec<Value> = BUILTIN_COMMANDS
            .iter()
            .map(|(n, d)| json!({"name": n, "description": d, "source": "Студия", "kind": "builtin", "enabled": true}))
            .collect();
        out.extend(self.commands_in(&self.root.join("commands"), "", "свой"));
        for p in self.plugins() {
            if p["enabled"] == json!(true) {
                let id = sv(&p, "id");
                out.extend(self.commands_in(
                    &self.root.join("plugins").join(&id).join("commands"),
                    &format!("{id}:"),
                    &id,
                ));
            }
        }
        out
    }

    fn public_row(row: &Value) -> Value {
        let mut r = row.clone();
        if let Some(o) = r.as_object_mut() {
            o.remove("path");
            o.remove("dir");
        }
        r
    }

    pub fn public(&self, builtin_only: bool) -> Value {
        if builtin_only {
            let cmds: Vec<Value> = self
                .commands()
                .iter()
                .filter(|c| sv(c, "kind") == "builtin")
                .map(Self::public_row)
                .collect();
            return json!({"skills": [], "plugins": [], "commands": cmds});
        }
        let skills: Vec<Value> = self
            .skills()
            .iter()
            .map(|s| {
                let mut r = Self::public_row(s);
                r["files"] = json!(count_files(Path::new(&sv(s, "dir"))));
                r
            })
            .collect();
        json!({"skills": skills, "plugins": self.plugins(), "commands": self.commands().iter().map(Self::public_row).collect::<Vec<_>>()})
    }

    fn body_of(row: &Value) -> String {
        let text = read_text(Path::new(&sv(row, "path"))).unwrap_or_default();
        parse_head(&text).1
    }

    pub fn skill_text(&self, name: &str, args: &str, off: &[String]) -> Option<String> {
        let row = self.skills().into_iter().find(|s| {
            sv(s, "name") == name && s["enabled"] == json!(true) && !off.contains(&sv(s, "name"))
        })?;
        Some(fill(&Self::body_of(&row), args, Path::new(&sv(&row, "dir"))).0)
    }

    fn prompt_command(&self, name: &str) -> Option<Value> {
        self.commands().into_iter().find(|c| {
            sv(c, "name") == name && sv(c, "kind") == "prompt" && c["enabled"] == json!(true)
        })
    }

    pub fn pinned_by(&self, text: &str, off: &[String]) -> String {
        let Some((name, _)) = slash(text) else {
            return String::new();
        };
        if self.prompt_command(&name).is_some() {
            return String::new();
        }
        self.skills()
            .into_iter()
            .find(|s| sv(s, "name") == name && s["enabled"] == json!(true) && !off.contains(&name))
            .filter(|s| s["pin"] == json!(true))
            .map(|s| sv(&s, "name"))
            .unwrap_or_default()
    }

    pub fn addon_by(&self, text: &str, off: &[String]) -> String {
        let Some((name, _)) = slash(text) else {
            return String::new();
        };
        if self.prompt_command(&name).is_some() {
            return String::new();
        }
        self.skills()
            .into_iter()
            .find(|s| sv(s, "name") == name && s["enabled"] == json!(true) && !off.contains(&name))
            .filter(|s| s["addon"] == json!(true) && s["pin"] != json!(true))
            .map(|s| sv(&s, "name"))
            .unwrap_or_default()
    }

    /// `/имя аргументы` -> (текст для модели, инструкция скилла).
    pub fn expand(&self, text: &str, off: &[String]) -> SResult<(String, String)> {
        let Some((name, args)) = slash(text) else {
            return Ok((text.to_string(), String::new()));
        };
        if let Some(cmd) = self.prompt_command(&name) {
            let p = PathBuf::from(sv(&cmd, "path"));
            let body = parse_head(&read_text(&p).unwrap_or_default()).1;
            let (body, used) = fill(&body, &args, p.parent().unwrap_or(Path::new(".")));
            return Ok((
                if used || args.is_empty() {
                    body
                } else {
                    format!("{body}\n\n{args}")
                },
                String::new(),
            ));
        }
        if let Some(row) = self.find(&name) {
            if row["addon"] == json!(true)
                && row["pin"] != json!(true)
                && row["enabled"] == json!(true)
                && !off.contains(&name)
                && Self::body_of(&row).trim().is_empty()
            {
                return Err(SErr::bad(&format!("Дополнение «{name}» не подключено: у его SKILL.md пустое тело — нет инструкции для модели. Заполните тело скилла в Студии (Скиллы) и вызовите дополнение снова.")));
            }
        }
        Ok(match self.skill_text(&name, &args, off) {
            Some(skill) => (
                if args.is_empty() {
                    "Выполни скилл.".into()
                } else {
                    args
                },
                skill,
            ),
            None => (text.to_string(), String::new()),
        })
    }

    #[allow(dead_code)]
    pub const MAX_READ: usize = MAX_READ;

    /// Для окна настроек: тело и файлы скилла или один файл (skill_read).
    pub fn view(&self, name: &str, path: Option<&Value>) -> SResult<Value> {
        let row = self
            .find(name)
            .ok_or_else(|| SErr::new("Скилл не найден", 404))?;
        if let Some(p) = path.filter(|p| crate::util::truthy(Some(p))) {
            let text = self
                .read_file(&row, p)
                .map_err(|e| SErr::bad(&e.to_string()))?;
            let shown: String = crate::util::py_str(p).chars().take(400).collect();
            return Ok(json!({"file": {"path": shown, "text": text}}));
        }
        let body = read_text_io(Path::new(&sv(&row, "path"))).map_err(|e| io_err(&e))?;
        let mut out = Self::public_row(&row);
        out["body"] = json!(parse_head(&body).1);
        out["files"] = json!(Self::files(&row)?);
        Ok(json!({"skill": out}))
    }

    /// Файлы папки скилла: без ссылок, секретных имён и служебных папок.
    fn files(row: &Value) -> SResult<Vec<Value>> {
        let mut out = vec![];
        walk_files(Path::new(&sv(row, "dir")), None, &mut |_, rel, size| {
            out.push(json!({"path": rel, "size": size}));
            Ok(out.len() < MAX_PLUGIN_FILES)
        })
        .map_err(Fail::into_serr)?;
        Ok(out)
    }

    /// Путь внутри папки скилла: проверяется после разрешения ссылок, секретные имена — и в запросе, и в пути.
    fn locate(row: &Value, rel: &Value, allow_empty: bool) -> Result<PathBuf, CodeError> {
        let dir = PathBuf::from(sv(row, "dir"));
        let folder = canon(&dir).unwrap_or_else(|_| realpath(&dir));
        let parts = clean_rel(Some(rel), allow_empty)?;
        let mut full = folder.clone();
        full.extend(&parts);
        let full = realpath(&full);
        if !full.starts_with(&folder) {
            return Err(CodeError("путь выходит за пределы скилла".into()));
        }
        let real: Vec<String> = full
            .strip_prefix(&folder)
            .map(|r| {
                r.components()
                    .map(|c| c.as_os_str().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        if parts.iter().chain(real.iter()).any(|p| is_secret_name(p)) {
            return Err(CodeError("файл похож на секретный и недоступен".into()));
        }
        Ok(full)
    }

    /// `roots()`: папки, откуда берутся скиллы — из них ничего не запускается напрямую.
    pub fn roots(&self) -> Vec<PathBuf> {
        let mut out = vec![self.root.clone()];
        out.extend(self.builtin.clone());
        out
    }

    /// `model_text(row, args)`: ответ use_skill — инструкция и перечень файлов рядом с ней.
    pub fn model_text(&self, row: &Value, args: &str) -> Result<String, CodeError> {
        let text = super::clip(
            &fill(&Self::body_of(row), args, Path::new(&sv(row, "dir"))).0,
            MAX_READ,
        );
        let rows: Vec<Value> = Self::files(row)
            .map_err(|e| CodeError(e.msg))?
            .into_iter()
            .filter(|x| sv(x, "path") != "SKILL.md")
            .collect();
        if rows.is_empty() {
            return Ok(text);
        }
        let mut lines: Vec<String> = rows
            .iter()
            .take(MAX_LISTED)
            .map(|x| format!("- {} ({} байт)", super::clip(&sv(x, "path"), 180), x["size"]))
            .collect();
        if rows.len() > MAX_LISTED {
            lines.push(format!("…и ещё {}", rows.len() - MAX_LISTED));
        }
        Ok(format!(
            "{text}\n\nФайлы скилла. skill_file прочитает текстовый файл, skill_copy скопирует файл или папку в рабочую папку:\n{}",
            lines.join("\n")
        ))
    }

    /// `pick(row, rel)`: что копирует skill_copy -> ([(файл, имя относительно выбранного)], выбран ли один файл).
    /// Пределы те же, что у импорта: файл на диске могли изменить руками.
    #[allow(clippy::type_complexity)]
    pub fn pick(
        &self,
        row: &Value,
        rel: &Value,
    ) -> Result<(Vec<(PathBuf, String)>, bool), CodeError> {
        let full = Self::locate(row, rel, true)?;
        let budget = Budget::new(MAX_IMPORT_FILES, MAX_SKILL_BYTES, None);
        let fail = |f: Fail| CodeError(f.into_serr().msg);
        let mut rows: Vec<(PathBuf, String, u64)> = vec![];
        let single = full.is_file();
        if single {
            let name = full
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let size = std::fs::metadata(&full).map(|m| m.len()).unwrap_or(0);
            rows.push((full.clone(), name, size));
        } else if full.is_dir() {
            walk_files(&full, None, &mut |path, inner, size| {
                rows.push((path.to_path_buf(), inner.to_string(), size));
                Ok(rows.len() < MAX_IMPORT_FILES as usize + 1)
            })
            .map_err(fail)?;
        } else {
            let shown: String = crate::util::py_str(rel).chars().take(120).collect();
            return Err(CodeError(format!("файл не найден: {shown}")));
        }
        for (_, inner, size) in &rows {
            budget.take(1, *size as i64).map_err(fail)?;
            if *size > MAX_FILE_BYTES as u64 {
                return Err(CodeError(format!(
                    "файл {} больше {} МБ",
                    inner.chars().take(60).collect::<String>(),
                    MAX_FILE_BYTES / (1 << 20)
                )));
            }
        }
        if rows.is_empty() {
            return Err(CodeError("в папке нет файлов".into()));
        }
        Ok((rows.into_iter().map(|(p, i, _)| (p, i)).collect(), single))
    }

    /// Текстовый файл скилла, до MAX_READ символов. Двоичный файл — отказ.
    pub fn read_file(&self, row: &Value, rel: &Value) -> Result<String, CodeError> {
        use std::io::Read;
        let full = Self::locate(row, rel, false)?;
        let shown: String = crate::util::py_str(rel).chars().take(120).collect();
        if !full.is_file() {
            return Err(CodeError(format!("файл не найден: {shown}")));
        }
        let fail = |e: std::io::Error| CodeError(format!("Ошибка диска: {}", os_name(&e)));
        let mut raw = vec![];
        std::fs::File::open(&full)
            .map_err(fail)?
            .take(MAX_READ as u64 * 4 + 4)
            .read_to_end(&mut raw)
            .map_err(fail)?;
        if raw.contains(&0) {
            return Err(CodeError("двоичный файл".into()));
        }
        let text = match std::str::from_utf8(&raw) {
            Ok(t) => t.to_string(),
            Err(e) => {
                let start = e.valid_up_to();
                if start + 4 < raw.len() || raw.len() <= MAX_READ * 4 {
                    return Err(CodeError("двоичный файл".into()));
                }
                String::from_utf8_lossy(&raw[..start]).to_string()
            }
        };
        let size = std::fs::metadata(&full).map(|m| m.len()).unwrap_or(0);
        let count = text.chars().count();
        if size <= raw.len() as u64 && count <= MAX_READ {
            return Ok(text);
        }
        Ok(format!(
            "{}\n…[обрезано: показано {} символов, размер файла {} байт]",
            text.chars().take(MAX_READ).collect::<String>(),
            count.min(MAX_READ),
            size
        ))
    }

    // ---- изменение ----

    /// Запись целиком через временный файл: сбой не оставит половину инструкции.
    fn write(&self, path: &Path, text: &str) -> std::io::Result<()> {
        let tmp = self.root.join(format!(".import-{}", hex8()));
        write_text(&tmp, text)?;
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    pub fn save_skill(&self, name: &Value, about: &Value, body: &Value) -> SResult<()> {
        let name = text_field(name, "name", 60, false)?;
        if !good_name(&name) {
            return Err(SErr::bad("Имя скилла: буквы, цифры, точка, дефис"));
        }
        let body = text_field(body, "body", MAX_SKILL, false)?;
        let _g = self.edit_lock();
        let row = self.find(&name);
        if let Some(row) = &row {
            if sv(row, "kind") == "builtin" {
                return Err(SErr::new(
                    "Встроенный скилл здесь не меняется: он обновляется вместе с хабом",
                    409,
                ));
            }
            if row["editable"] != json!(true) {
                return Err(SErr::new(
                    "Перенесённый скилл здесь не меняется: его обновляет повторный импорт",
                    409,
                ));
            }
        }
        // имя из заголовка может отличаться от папки
        let folder = match &row {
            Some(r) => PathBuf::from(sv(r, "dir")),
            None => self.root.join("skills").join(&name),
        };
        let path = folder.join("SKILL.md");
        let mut fields = if path.is_file() {
            parse_head(&read_text_io(&path).map_err(|e| io_err(&e))?).0
        } else {
            vec![]
        };
        if let Err(e) = std::fs::create_dir(&folder) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(io_err(&e));
            }
        }
        put_field(&mut fields, "description".into(), Field::S(one_line(about)));
        put_field(&mut fields, "name".into(), Field::S(name));
        self.write(&path, &(dump_head(&fields) + &body))
            .map_err(|e| io_err(&e))
    }

    pub fn save_command(&self, name: &Value, about: &Value, body: &Value) -> SResult<()> {
        let name = text_field(name, "name", 60, false)?;
        if !good_name(&name) || BUILTIN_COMMANDS.iter().any(|(n, _)| *n == name) {
            return Err(SErr::bad("Имя команды занято или недопустимо"));
        }
        let head = dump_head(&vec![("description".into(), Field::S(one_line(about)))]);
        let body = text_field(body, "body", MAX_SKILL, false)?;
        self.write(
            &self.root.join("commands").join(format!("{name}.md")),
            &(head + &body),
        )
        .map_err(|e| io_err(&e))
    }

    pub fn delete(&self, kind: &str, name: &str) -> SResult<()> {
        if !good_name(name) {
            return Err(SErr::bad("Некорректное имя"));
        }
        let _g = self.edit_lock();
        let mut folder_key = None;
        match kind {
            "skill" => {
                let row = self
                    .skills()
                    .into_iter()
                    .find(|s| sv(s, "name") == name && sv(s, "kind") != "plugin");
                if row.as_ref().is_some_and(|r| sv(r, "kind") == "builtin") {
                    return Err(SErr::new(
                        "Встроенный скилл не удаляется: выключите его флажком",
                        409,
                    ));
                }
                let folder = row
                    .and_then(|r| {
                        Path::new(&sv(&r, "dir"))
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                    })
                    .unwrap_or_else(|| name.to_string());
                self.remove("skills", &folder)?;
                folder_key = Some(folder);
            }
            "plugin" => self.remove("plugins", name)?,
            "command" => {
                let p = self.root.join("commands").join(format!("{name}.md"));
                if let Err(e) = std::fs::remove_file(&p) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        return Err(io_err(&e));
                    }
                }
            }
            _ => return Err(SErr::bad("Неизвестный тип")),
        }
        let key = format!("{kind}:{name}");
        self.update_state(|st| {
            if let (Some(f), Some(o)) = (
                folder_key.as_ref(),
                st.get_mut("origins").and_then(Value::as_object_mut),
            ) {
                o.remove(f);
            }
            let rows: Vec<Value> = st
                .get("disabled")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|x| *x != json!(key))
                .collect();
            st["disabled"] = json!(rows);
        })
        .map_err(|e| io_err(&e))
    }

    /// Удаление только прямого ребёнка раздела реестра.
    fn remove(&self, section: &str, name: &str) -> SResult<()> {
        let base = self.root.join(section);
        let base = canon(&base).unwrap_or_else(|_| realpath(&base));
        let target = realpath(&base.join(name));
        if target.parent() != Some(base.as_path()) {
            return Err(SErr::bad("Некорректное имя"));
        }
        let _ = std::fs::remove_dir_all(&target);
        Ok(())
    }
}

/// `re.sub(r"\s+", " ", str(about or ""))[:400]`.
fn one_line(about: &Value) -> String {
    let text = crate::util::str_or_empty(Some(about));
    let mut out = String::new();
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    if space {
        out.push(' ');
    }
    out.chars().take(400).collect()
}

/// `Path.write_text`: на Windows перевод строки пишется как \r\n (текстовый режим Python).
pub(super) fn write_text(path: &Path, text: &str) -> std::io::Result<()> {
    if cfg!(windows) {
        std::fs::write(path, text.replace('\n', "\r\n"))
    } else {
        std::fs::write(path, text)
    }
}

/// `uuid.uuid4().hex[:8]`.
pub(super) fn hex8() -> String {
    hex::encode(crate::util::random_bytes(4))
}

/// Ошибка ОС, как её отдаёт handle Python: «Ошибка диска: <класс>».
pub(super) fn io_err(e: &std::io::Error) -> SErr {
    SErr::new(&format!("Ошибка диска: {}", os_name(e)), 500)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_round_trip_keeps_quotes_and_order() {
        let fields: Fields = vec![
            ("description".into(), Field::S("a \"b\" > c # d".into())),
            ("pin-to-chat".into(), Field::S("true".into())),
            ("tags".into(), Field::L(vec!["x".into(), "y z".into()])),
        ];
        let text = dump_head(&fields) + "тело";
        assert!(text.starts_with("---\ndescription: \"a \\\"b\\\" > c # d\"\npin-to-chat: true\ntags: [\"x\", \"y z\"]\n---\n\n"));
        let (back, body) = parse_head(&text);
        assert_eq!(back, fields);
        assert_eq!(body, "тело"); // \s* после закрывающей черты съедает пустую строку, как у Python
    }

    #[test]
    fn head_block_scalars_and_lists() {
        let (f, _) = parse_head("---\na: >\n  one\n  two\n\n  three\nb: |-\n  x\n  y\nc:\n  - p\n  - 'q'\nd: plain # note\n  more\n---\n");
        assert_eq!(f[0].1, Field::S("one two\nthree\n".into()));
        assert_eq!(f[1].1, Field::S("x\ny".into()));
        assert_eq!(f[2].1, Field::L(vec!["p".into(), "q".into()]));
        assert_eq!(f[3].1, Field::S("plain more".into()));
    }

    #[test]
    fn save_edit_delete() {
        let d = tempfile::tempdir().unwrap();
        let reg = Registry::open_with_home(&d.path().join("registry"), None, d.path());
        assert_eq!(
            reg.save_skill(&json!("bad name"), &json!(""), &json!("x"))
                .unwrap_err()
                .msg,
            "Имя скилла: буквы, цифры, точка, дефис"
        );
        assert_eq!(
            reg.save_skill(&json!("ok"), &json!(""), &json!("  "))
                .unwrap_err()
                .msg,
            "body: строка до 200000 символов"
        );
        reg.save_skill(&json!("ok"), &json!("one\n two"), &json!("тело"))
            .unwrap();
        let row = reg.find("ok").unwrap();
        assert_eq!(
            (sv(&row, "description"), sv(&row, "kind")),
            ("one two".into(), "own".into())
        );
        assert_eq!(
            reg.save_command(&json!("help"), &json!(""), &json!("x"))
                .unwrap_err()
                .msg,
            "Имя команды занято или недопустимо"
        );
        reg.save_command(&json!("go"), &json!("делай"), &json!("$ARGUMENTS!"))
            .unwrap();
        assert!(reg
            .commands()
            .iter()
            .any(|c| sv(c, "name") == "go" && sv(c, "description") == "делай"));
        reg.toggle("skill:ok", false).unwrap();
        reg.delete("skill", "ok").unwrap();
        assert!(reg.find("ok").is_none());
        assert!(reg.enabled("skill:ok"));
        assert_eq!(
            reg.delete("thing", "ok").unwrap_err().msg,
            "Неизвестный тип"
        );
        assert_eq!(
            reg.delete("skill", "..").unwrap_err().msg,
            "Некорректное имя"
        );
    }
}
