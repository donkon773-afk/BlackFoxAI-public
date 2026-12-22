//! Пакет «Инструменты» на узле: `toolbox_catalog`, `toolbox_run` (node_agent.py стр. ~4345–4500).
//!
//! Каталог, проверка аргументов и сами инструменты — крейт bf-toolbox, общий с хабом. Инструмент исполняется отдельным
//! процессом этой же программы (`bf-agent.exe --toolbox-worker`; узел внутри хаба — `bf-hub.exe` с тем же ключом),
//! Python на узле не нужен.

use std::time::Instant;

use base64::Engine;
use bf_toolbox::catalog::{self, Arg, Args, FileArg};
use serde_json::{Map, Value, json};

use super::{HubNode, py_str};

pub const MAX_FILES_BYTES: usize = 512 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

fn role(args: &Value) -> String {
    Some(py_str(args.get("role").unwrap_or(&Value::Null))).filter(|s| !s.is_empty()).unwrap_or("user".into())
}

/// `toolbox_catalog`.
pub fn list(args: &Value) -> Value {
    json!({"ok": true, "output": {"tools": catalog::catalog(&role(args)), "categories": catalog::package().categories}})
}

fn clean_name(raw: &Value) -> Result<String, String> {
    let s = py_str(raw).replace('\\', "/");
    let name: String = s.rsplit('/').next().unwrap_or("").trim().chars().take(120).collect();
    if name.is_empty() || name.chars().any(|c| (c as u32) < 32 || c as u32 == 127) {
        return Err("некорректное имя файла".into());
    }
    Ok(name)
}

/// `_toolbox_file_arg`: `{"name", "b64"}`, общий предел сырых байт — под предел тела /exec.
fn file_arg(spec: &Value, budget: &mut usize) -> Result<(String, Vec<u8>), String> {
    let o = spec.as_object().filter(|o| o.keys().all(|k| k == "name" || k == "b64") && o.get("b64").is_some_and(Value::is_string));
    let Some(o) = o else {
        return Err("файл задаётся объектом {\"name\", \"b64\"}".into());
    };
    let b64 = o["b64"].as_str().unwrap();
    let limit_kb = MAX_FILES_BYTES / 1024;
    if b64.len() > (*budget * 4) / 3 + 64 {
        return Err(format!("общий размер файлов превышает {limit_kb} КБ (предел тела запроса /exec)"));
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| "содержимое файла не является корректным base64".to_string())?;
    if raw.len() > *budget {
        return Err(format!("общий размер файлов превышает {limit_kb} КБ (предел тела запроса /exec)"));
    }
    *budget -= raw.len();
    Ok((clean_name(o.get("name").unwrap_or(&Value::Null))?, raw))
}

/// `toolbox_run`.
pub fn run(node: &HubNode, args: &Value) -> Value {
    let id = py_str(args.get("tool").unwrap_or(&Value::Null)).trim().to_string();
    let tool = match catalog::get_tool(&id) {
        Ok(t) => t,
        Err(_) => return json!({"ok": false, "error": format!("Неизвестный инструмент: {id}")}),
    };
    let role = role(args);
    if !catalog::allowed(tool, &role) {
        return json!({"ok": false, "error": format!("инструмент «{id}» недоступен роли «{role}» на узле")});
    }
    let raw_args = match args.get("args") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        _ => return json!({"ok": false, "error": "args должен быть объектом"}),
    };
    let raw_files = match args.get("files") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        _ => return json!({"ok": false, "error": "files должен быть объектом {имя параметра: список файлов}"}),
    };
    let known: Vec<&str> = tool.params.iter().map(|p| p.name.as_str()).collect();
    let mut unknown: Vec<&String> = raw_args.keys().chain(raw_files.keys()).filter(|k| !known.contains(&k.as_str())).collect();
    if !unknown.is_empty() {
        unknown.sort();
        unknown.dedup();
        return json!({"ok": false, "error": format!("Лишние поля: {}", unknown.iter().take(5).map(|s| s.as_str()).collect::<Vec<_>>().join(", "))});
    }
    let mut budget = MAX_FILES_BYTES;
    let mut resolved: Args = vec![];
    for p in &tool.params {
        if let Some(specs) = raw_files.get(&p.name) {
            let (label, most) = (&p.label, catalog::package().max_files);
            let Some(list) = specs.as_array().filter(|l| (1..=most).contains(&l.len())) else {
                return json!({"ok": false, "error": format!("«{label}»: приложите от 1 до {most} файлов")});
            };
            let mut items = vec![];
            for s in list {
                match file_arg(s, &mut budget) {
                    Ok((name, data)) => items.push(FileArg { name, data }),
                    Err(e) => return json!({"ok": false, "error": e}),
                }
            }
            resolved.push((p.name.clone(), if p.ty == "file" { Arg::F(items.swap_remove(0)) } else { Arg::Fs(items) }));
        } else if let Some(v) = raw_args.get(&p.name) {
            resolved.push((p.name.clone(), Arg::J(v.clone())));
        }
    }
    let values = match catalog::validate(tool, &resolved) {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "error": e}),
    };
    let t0 = Instant::now();
    let answer = bf_toolbox::host::call(tool, &values, &node.cfg.dir);
    let ms = t0.elapsed().as_millis() as u64;
    if answer["ok"] != true {
        let e = Some(py_str(&answer["error"])).filter(|s| !s.is_empty()).unwrap_or("инструмент завершился с ошибкой".into());
        return json!({"ok": false, "error": e, "tool": id, "duration_ms": ms});
    }
    let files: Vec<(String, Vec<u8>)> = answer["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| (py_str(&f["name"]), base64::engine::general_purpose::STANDARD.decode(f["b64"].as_str().unwrap_or("")).unwrap_or_default()))
        .collect();
    if files.iter().map(|f| f.1.len()).sum::<usize>() > MAX_OUTPUT_BYTES {
        return json!({"ok": false, "error": format!("выходные файлы превышают предел {} МБ", MAX_OUTPUT_BYTES / 1048576), "tool": id});
    }
    let mut out = json!({"tool": id, "text": answer.get("text").cloned().unwrap_or(json!("")), "data": answer.get("data").cloned().unwrap_or(Value::Null),
        "duration_ms": ms, "files": files.iter().map(|(n, d)| json!({"name": n, "size": d.len(), "b64": base64::engine::general_purpose::STANDARD.encode(d)})).collect::<Vec<_>>()});
    if answer.get("table").is_some_and(super::truthy) {
        out["table"] = answer["table"].clone();
    }
    json!({"ok": true, "output": out})
}
