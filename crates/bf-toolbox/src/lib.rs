//! Пакет «Инструменты» (Python `hub_toolbox`) на Rust, общий для хаба и агента узла.
//!
//! Инструмент исполняется отдельным процессом той же программы: `bf-hub.exe --toolbox-worker` или
//! `bf-agent.exe --toolbox-worker`, запрос и ответ — JSON в stdin/stdout, как у `python -m hub_toolbox.runner`.
//! Зависший или упавший расчёт не задевает хаб: вызывающий снимает процесс по сроку `tool.timeout`.
//!
//! Раздел — модуль с `pub fn run(id, args) -> Option<Res>`; `None` — инструмент не его. Тексты ответов и ошибок
//! совпадают с Python: их сверяет `tests/golden.rs` с ответами, снятыми с Python (`tests/make_golden.py`).

pub mod catalog;
pub mod host;
pub mod proc;
pub mod py_code;
pub mod py;
pub mod regpath;

mod t_calc;
mod t_data;
mod t_dev;
mod t_docs;
mod t_files;
mod t_memory;
mod t_net;
mod t_programs;
mod t_system;
mod t_text;

use std::io::{Read, Write};

use base64::Engine;
use serde_json::{json, Map, Value};

pub use catalog::{Arg, Args, FileArg};

/// Скрытый режим программы-хозяина: рабочий процесс инструмента.
pub const FLAG: &str = "--toolbox-worker";

const MAX_OUTPUT_TEXT: usize = 200_000;
const MAX_TABLE_ROWS: usize = 2_000;

/// `core.Result`.
#[derive(Default, Debug)]
pub struct Out {
    /// Основной ответ для человека и модели.
    pub text: String,
    /// Названия столбцов и строки.
    pub table: Option<(Vec<String>, Vec<Vec<Value>>)>,
    /// Файлы, которые предлагается скачать.
    pub files: Vec<(String, Vec<u8>)>,
    /// Машиночитаемое значение для цепочек.
    pub data: Value,
}

/// `Err` — текст `ToolError`: понятное человеку сообщение по-русски.
pub type Res = Result<Out, String>;

impl Out {
    pub fn text(text: impl Into<String>) -> Self {
        Out { text: text.into(), ..Default::default() }
    }
    pub fn table<S: ToString>(mut self, columns: &[S], rows: Vec<Vec<Value>>) -> Self {
        self.table = Some((columns.iter().map(ToString::to_string).collect(), rows));
        self
    }
    pub fn data(mut self, data: Value) -> Self {
        self.data = data;
        self
    }
    pub fn file(mut self, name: impl Into<String>, data: Vec<u8>) -> Self {
        self.files.push((name.into(), data));
        self
    }
}

impl FileArg {
    /// `FileArg.text()`: UTF-8 (с BOM или без), UTF-16 с BOM, иначе cp1251.
    pub fn text(&self) -> Result<String, String> {
        let d = &self.data;
        if let Ok(s) = std::str::from_utf8(d.strip_prefix(b"\xef\xbb\xbf").unwrap_or(d)) {
            return Ok(s.to_string());
        }
        for (bom, enc) in [(b"\xff\xfe", encoding_rs::UTF_16LE), (b"\xfe\xff", encoding_rs::UTF_16BE)] {
            if d.starts_with(bom) {
                if let Some(s) = enc.decode_without_bom_handling_and_without_replacement(&d[2..]) {
                    return Ok(s.into_owned());
                }
            }
        }
        // 0x98 в cp1251 не определён: Python здесь отказывает, encoding_rs даёт U+0098
        if !d.contains(&0x98) {
            if let Some(s) = encoding_rs::WINDOWS_1251.decode_without_bom_handling_and_without_replacement(d) {
                return Ok(s.into_owned());
            }
        }
        Err(format!("Файл «{}» не похож на текстовый", self.name))
    }
}

/// Проверенные значения параметров инструмента: чтение по имени.
pub struct A<'a>(pub &'a Args);

impl A<'_> {
    pub fn get(&self, k: &str) -> Option<&Arg> {
        self.0.iter().find(|(n, _)| n == k).map(|(_, v)| v).filter(|v| !v.is_none())
    }
    pub fn json(&self, k: &str) -> Option<&Value> {
        match self.get(k) {
            Some(Arg::J(v)) => Some(v),
            _ => None,
        }
    }
    /// Строка; нет значения — пустая.
    pub fn str(&self, k: &str) -> &str {
        self.json(k).and_then(Value::as_str).unwrap_or("")
    }
    pub fn int(&self, k: &str) -> Option<i64> {
        self.json(k).and_then(Value::as_i64)
    }
    pub fn float(&self, k: &str) -> Option<f64> {
        self.json(k).and_then(Value::as_f64)
    }
    pub fn bool(&self, k: &str) -> bool {
        py::truthy(self.json(k))
    }
    pub fn file(&self, k: &str) -> Option<&FileArg> {
        match self.get(k) {
            Some(Arg::F(f)) => Some(f),
            _ => None,
        }
    }
    pub fn files(&self, k: &str) -> &[FileArg] {
        match self.get(k) {
            Some(Arg::Fs(v)) => v,
            _ => &[],
        }
    }
}

type Section = fn(&str, &A) -> Option<Res>;
const SECTIONS: [Section; 10] = [
    t_text::run, t_calc::run, t_data::run, t_docs::run, t_files::run, t_dev::run, t_net::run, t_system::run,
    t_memory::run, t_programs::run,
];

/// `core.clip`: ответ не раздувает интерфейс, ленту и запрос к модели.
fn clip(mut r: Out) -> Out {
    if r.text.chars().count() > MAX_OUTPUT_TEXT {
        r.text = py::clip(&r.text, MAX_OUTPUT_TEXT) + "\n… (обрезано)";
    }
    if let Some((_, rows)) = r.table.as_mut().filter(|t| t.1.len() > MAX_TABLE_ROWS) {
        let all = rows.len();
        rows.truncate(MAX_TABLE_ROWS);
        r.text = format!("{}\nВ таблице показаны первые {MAX_TABLE_ROWS} строк из {all}.", r.text).trim().to_string();
    }
    r
}

/// `core.execute(tool_id, args)` в текущем процессе.
pub fn execute(id: &str, args: &Args) -> Res {
    let tool = catalog::get_tool(id)?;
    let values = catalog::validate(tool, args)?;
    if !catalog::available(tool) {
        return Err(format!("Не установлена программа: {}", tool.needs.join(" или ")));
    }
    let a = A(&values);
    let done = SECTIONS.iter().find_map(|run| run(id, &a));
    done.unwrap_or_else(|| Err(format!("Нет такого инструмента: {id}"))).map(clip)
}

fn b64() -> &'static base64::engine::GeneralPurpose {
    &base64::engine::general_purpose::STANDARD
}

/// Аргумент из JSON запроса: файл — `{"__file__": имя, "b64": …}`.
pub fn unpack(v: &Value) -> Result<Arg, String> {
    let file = |v: &Value| -> Option<Result<FileArg, String>> {
        let name = v.as_object()?.get("__file__")?;
        let data = b64().decode(v["b64"].as_str().unwrap_or("")).map_err(|e| format!("содержимое файла: {e}"));
        Some(data.map(|data| FileArg { name: py::py_str(name), data }))
    };
    if let Some(f) = file(v) {
        return f.map(Arg::F);
    }
    if let Some(list) = v.as_array().filter(|a| !a.is_empty()) {
        if let Some(files) = list.iter().map(file).collect::<Option<Vec<_>>>() {
            return files.into_iter().collect::<Result<_, _>>().map(Arg::Fs);
        }
    }
    Ok(Arg::J(v.clone()))
}

/// Ответ рабочего процесса на запрос `{"tool", "args"}`.
pub fn answer(request: &Value) -> Value {
    let args: Result<Args, String> = request["args"]
        .as_object()
        .unwrap_or(&Map::new())
        .iter()
        .map(|(k, v)| unpack(v).map(|a| (k.clone(), a)))
        .collect();
    match args.and_then(|a| execute(request["tool"].as_str().unwrap_or(""), &a)) {
        Err(e) => json!({"ok": false, "error": e}),
        Ok(r) => {
            let files: Vec<Value> = r.files.iter().map(|(n, d)| json!({"name": n, "b64": b64().encode(d)})).collect();
            let mut a = json!({"ok": true, "text": r.text, "data": r.data, "files": files});
            if let Some((columns, rows)) = r.table {
                a["table"] = json!({"columns": columns, "rows": rows});
            }
            a
        }
    }
}

/// Рабочий процесс: запрос из stdin, ответ в stdout. Стек с запасом — глубоко вложенные данные дают ошибку, а не
/// падение; паника инструмента — короткая ошибка в stderr и код 101.
pub fn worker_main() -> i32 {
    let run = || {
        let mut raw = vec![];
        std::io::stdin().read_to_end(&mut raw).ok()?;
        let out = serde_json::to_vec(&answer(&serde_json::from_slice(&raw).ok()?)).ok()?;
        let mut so = std::io::stdout();
        so.write_all(&out).and_then(|_| so.flush()).ok()
    };
    let t = std::thread::Builder::new().stack_size(64 << 20).spawn(run);
    match t.map(|h| h.join()) {
        Ok(Ok(Some(()))) => 0,
        Ok(Ok(None)) | Err(_) => 2,
        Ok(Err(_)) => 101,
    }
}
