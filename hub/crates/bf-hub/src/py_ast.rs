//! Разбор Python для агентов: инструменты `python_outline` и `python_syntax` (python_code_context.py) и
//! `legion_guard.code_parses`.
//!
//! Разбор — свой, на Rust: Python на машине хаба не нужен. Если он есть (`BLACKFOX_PYTHON` или PATH), `python_syntax`
//! дополнительно прогоняет верный по грамматике код через `compile` в отдельном процессе (`python -I -S`, предел 5 с);
//! код при этом не исполняется.

use std::time::Duration;

use bf_toolbox::py_code::{self, Definition, Problem};
use regex::Regex;
use serde_json::{json, Value};

use crate::code_ws::{cerr, CResult, CodeError, Session};

pub const MAX_SOURCE: usize = 256 * 1024;
pub const TOOLS: [&str; 2] = ["python_outline", "python_syntax"];
const TIMEOUT: Duration = Duration::from_secs(5);
/// `legion_guard.code_parses`: длиннее — «проверять нечего».
const MAX_GUARD_CODE: usize = 200_000;

/// Структура кода и ошибки — свой разбор (`bf_toolbox::py_code`). Компилятор Python, если он есть на машине хаба,
/// дополнительно ловит то, чего в грамматике нет (`return` вне функции, повтор имени аргумента).
const HELPER: &str = r#"import json
import sys

source = json.load(sys.stdin.buffer)["source"]
try:
    compile(source, "<source>", "exec", dont_inherit=True)
    out = {"ok": True}
except SyntaxError as exc:
    out = {"ok": False, "error": type(exc).__name__, "line": exc.lineno, "column": exc.offset, "message": exc.msg[:160]}
json.dump(out, sys.stdout)
"#;

/// Проверка компилятором Python -> ответ | None (Python нет, ошибка, предел времени, не JSON).
fn compile_check(source: &str) -> Option<Value> {
    let python = crate::toolbox::python()?;
    let argv: Vec<String> = [python.as_str(), "-I", "-S", "-Wignore", "-c", HELPER]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let input = serde_json::to_vec(&json!({"source": source})).ok()?;
    let done = crate::toolbox::run_tree(&argv, TIMEOUT, Some(&input), None, std::env::vars().collect())
        .ok()?;
    if done.code != Some(0) {
        return None;
    }
    let text = String::from_utf8(done.stdout).ok()?;
    serde_json::from_str(&crate::util::py_json_compat(&text, false)).ok()
}

const PAGE_SIZE: usize = 32;
const MAX_RESULT: usize = 4000;

/// `outline(tree, source, query, offset)` python_code_context.py.
fn outline(defs: &[Definition], query: &str, offset: i64) -> Value {
    let (mut symbols, mut count, mut used, mut omitted, mut full) = (vec![], 0i64, 0usize, 0, false);
    // полные имена объемлющих определений; None — имя длиннее предела, вложенное в него тоже не показывается
    let mut parents: Vec<Option<String>> = vec![];
    for d in defs {
        parents.truncate(d.depth);
        let name = match parents.last() {
            None => Some(d.name.clone()),
            Some(p) => p.as_ref().map(|p| format!("{p}.{}", d.name)),
        }
        .filter(|n| n.chars().count() <= 160);
        parents.push(name.clone());
        let Some(name) = name else {
            omitted += 1;
            continue;
        };
        if !crate::studio::casefold(&name).contains(query) {
            continue;
        }
        count += 1;
        if count < offset || full {
            continue;
        }
        let entry = json!({"name": name, "kind": d.kind, "start": d.start, "end": d.end});
        used += crate::util::dumps(&entry).chars().count() + 2;
        if symbols.len() >= PAGE_SIZE || used > MAX_RESULT - 180 {
            full = true;
        } else {
            symbols.push(entry);
        }
    }
    let next = full.then(|| offset + symbols.len() as i64);
    json!({"ok": true, "symbols": symbols, "matched": count, "omitted_long_names": omitted, "next_offset": next})
}

fn parse_request(tool: &str, source: &str, query: &str, offset: i64) -> Value {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    match py_code::definitions(source) {
        Ok(_) if tool == "python_syntax" => compile_check(source).unwrap_or_else(|| json!({"ok": true})),
        Ok(defs) => outline(&defs, &crate::studio::casefold(query), offset),
        Err(Problem::Syntax { kind, line, column, message }) => {
            json!({"ok": false, "error": kind, "line": line, "column": column, "message": crate::util::clip(&message, 160)})
        }
        Err(Problem::TooDeep) => {
            json!({"ok": false, "status": "analysis_limit", "error": "Invalid or overly complex Python source"})
        }
    }
}

/// `analyze(tool, source, query, offset)`: проверка входа (Err — текст ValueError Python) и разбор.
pub fn analyze(tool: &str, source: &str, query: &Value, offset: &Value) -> Result<Value, String> {
    if !TOOLS.contains(&tool) {
        return Err("Unknown Python tool".into());
    }
    if source.chars().count() > MAX_SOURCE {
        return Err("Expected Python source up to 256 KiB".into());
    }
    let off = crate::util::as_int(Some(offset)).filter(|o| (1..=MAX_SOURCE as i64).contains(o));
    let q = query.as_str().filter(|q| q.chars().count() <= 160);
    let (Some(q), Some(off)) = (q, off) else {
        return Err(
            "Expected a literal query up to 160 characters and positive integer offset".into(),
        );
    };
    if source.len() > MAX_SOURCE {
        return Err("Expected Python source up to 256 KiB".into());
    }
    Ok(parse_request(tool, source, q, off))
}

/// `analyze_file(session, tool, args)` -> JSON-текст ответа (`json.dumps(result, ensure_ascii=False)`).
pub fn analyze_file(s: &Session, tool: &str, args: &Value) -> CResult<String> {
    let path = s.resolve(args.get("path"), false, false)?;
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if !(ext == "py" || ext == "pyi") || !path.is_file() {
        return cerr("Укажите существующий файл .py или .pyi");
    }
    let mut raw = Vec::new();
    let read = std::fs::File::open(&path).and_then(|f| {
        std::io::Read::read_to_end(&mut std::io::Read::take(f, MAX_SOURCE as u64 + 1), &mut raw)
    });
    if let Err(e) = read {
        return cerr(e.to_string());
    }
    if raw.len() > MAX_SOURCE {
        return cerr("Python file exceeds 256 KiB");
    }
    let body = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&raw);
    let Ok(source) = std::str::from_utf8(body) else {
        return cerr("Для анализа нужен Python-файл в UTF-8");
    };
    let query = args.get("query").cloned().unwrap_or_else(|| json!(""));
    let offset = args.get("offset").cloned().unwrap_or_else(|| json!(1));
    let result = analyze(tool, source, &query, &offset).map_err(CodeError)?;
    if result.get("status").and_then(Value::as_str) == Some("analysis_limit") {
        return Err(CodeError(crate::util::py_str(&result["error"])));
    }
    Ok(crate::util::dumps(&result))
}

/// `legion_guard.python_code`: ровно один блок Python (или один блок без языка, если это не JSON и не разметка).
fn python_code(text: &str) -> Option<&str> {
    static FENCE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?is)```[ \t]*(python|py|python3)?[ \t]*\r?\n(.*?)```").expect("_FENCE")
    });
    let mut it = FENCE.captures_iter(text);
    let first = it.next()?;
    if it.next().is_some() {
        return None;
    }
    let body = first.get(2).map(|m| m.as_str()).unwrap_or("");
    let py_space = |c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c);
    let lead = body.trim_start_matches(py_space);
    if first.get(1).is_some() || !lead.starts_with(['{', '[', '<']) {
        Some(body)
    } else {
        None
    }
}

/// `legion_guard.code_parses`: True/False — разбирается ли единственный блок Python; None — проверять нечего.
/// Код не исполняется.
pub fn code_parses(text: &str) -> Option<bool> {
    let code = python_code(text)?;
    if code.chars().count() > MAX_GUARD_CODE {
        return None;
    }
    Some(py_code::definitions(code).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn have_python() -> bool {
        crate::toolbox::python().is_some()
    }

    #[test]
    fn input_checks_match_python() {
        let e = |r: Result<Value, String>| r.unwrap_err();
        assert_eq!(e(analyze("x", "", &json!(""), &json!(1))), "Unknown Python tool");
        let bad = "Expected a literal query up to 160 characters and positive integer offset";
        assert_eq!(e(analyze("python_outline", "", &json!(""), &json!(false))), bad);
        assert_eq!(e(analyze("python_outline", "", &json!(""), &json!(0))), bad);
        assert_eq!(e(analyze("python_outline", "", &json!(""), &json!(1.0))), bad);
        assert_eq!(e(analyze("python_outline", "", &json!(null), &json!(1))), bad);
        assert_eq!(e(analyze("python_outline", "", &json!("q".repeat(161)), &json!(1))), bad);
        let big = "ы".repeat(MAX_SOURCE / 2 + 1);
        assert_eq!(
            e(analyze("python_syntax", &big, &json!(""), &json!(1))),
            "Expected Python source up to 256 KiB"
        );
    }

    #[test]
    fn python_code_blocks() {
        assert_eq!(python_code("```python\nx = 1\n```"), Some("x = 1\n"));
        assert_eq!(python_code("```\nx = 1\n```"), Some("x = 1\n"));
        assert_eq!(python_code("```\n{\"a\": 1}\n```"), None);
        assert_eq!(python_code("```PY3\nx\n```"), None); // язык не из списка — не блок Python
        assert_eq!(python_code("```py\n{}\n```"), Some("{}\n"));
        assert_eq!(python_code("```python\na\n```\n```python\nb\n```"), None);
        assert_eq!(python_code("нет кода"), None);
    }

    /// Ответы — те же, что у python_code_context.py (tests/test_python_code_context.py).
    #[test]
    fn outline_and_syntax_match_python() {
        let src = "import x\n\n@dec\n@dec2(1)\nclass A:\n    def b(self):\n        pass\n\n    async def c(self):\n        pass\n\ndef MÉTHODE():\n    return 1\n";
        let r = analyze("python_outline", src, &json!(""), &json!(1)).unwrap();
        assert_eq!(
            crate::util::dumps(&r),
            r#"{"ok": true, "symbols": [{"name": "A", "kind": "class", "start": 3, "end": 10}, {"name": "A.b", "kind": "def", "start": 6, "end": 7}, {"name": "A.c", "kind": "async def", "start": 9, "end": 10}, {"name": "MÉTHODE", "kind": "def", "start": 12, "end": 13}], "matched": 4, "omitted_long_names": 0, "next_offset": null}"#
        );
        let r = analyze("python_outline", src, &json!("méthode"), &json!(1)).unwrap();
        assert_eq!(r["matched"], 1);
        assert_eq!(
            analyze("python_syntax", src, &json!(""), &json!(1)).unwrap(),
            json!({"ok": true})
        );
        let r = analyze("python_syntax", "if x:\npass\n", &json!(""), &json!(1)).unwrap();
        assert_eq!((&r["ok"], &r["error"], &r["line"]), (&json!(false), &json!("IndentationError"), &json!(2)), "{r}");
        let r = analyze("python_syntax", "return", &json!(""), &json!(1)).unwrap();
        if have_python() {
            assert_eq!(
                crate::util::dumps(&r),
                r#"{"ok": false, "error": "SyntaxError", "line": 1, "column": 1, "message": "'return' outside function"}"#
            );
        } else {
            assert_eq!(r, json!({"ok": true}));
        }
        // слишком длинное имя скрывает и вложенное в него
        let long = format!("class {}:\n    def a(self):\n        pass\ndef b():\n    pass\n", "x".repeat(161));
        let r = analyze("python_outline", &long, &json!(""), &json!(1)).unwrap();
        assert_eq!((&r["omitted_long_names"], &r["matched"], &r["symbols"][0]["name"]), (&json!(2), &json!(1), &json!("b")), "{r}");
        // страницы по 32 символа
        let many: String = (0..40).map(|i| format!("def f{i}():\n    pass\n")).collect();
        let r = analyze("python_outline", &many, &json!("f"), &json!(1)).unwrap();
        assert_eq!(r["symbols"].as_array().unwrap().len(), 32);
        assert_eq!(r["next_offset"], 33);
        let r = analyze("python_outline", &many, &json!("f"), &json!(33)).unwrap();
        assert_eq!(r["symbols"].as_array().unwrap().len(), 8);
        assert_eq!(r["next_offset"], Value::Null);
    }

    #[test]
    fn code_parses_without_python() {
        assert_eq!(code_parses("```python\ndef f():\n    return 1\n```"), Some(true));
        assert_eq!(code_parses("```python\ndef f(:\n```"), Some(false));
        assert_eq!(code_parses("```python\n\u{feff}x = 1\n```"), Some(false));
        assert_eq!(code_parses("без кода"), None);
    }
}
