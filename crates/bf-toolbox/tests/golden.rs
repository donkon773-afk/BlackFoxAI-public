//! Ответы Rust против ответов, снятых с Python (`make_golden.py`). Python для теста не нужен.

use base64::Engine;
use serde_json::{json, Value};

fn prepare(v: &Value) -> Value {
    match v {
        Value::Array(a) => a.iter().map(prepare).collect(),
        Value::Object(o) if o.contains_key("__file__") && o.contains_key("text") => {
            let b = base64::engine::general_purpose::STANDARD.encode(o["text"].as_str().unwrap());
            json!({"__file__": o["__file__"], "b64": b})
        }
        _ => v.clone(),
    }
}

/// Числа равны по значению: 1 и 1.0 в JSON Python и Rust — одно число.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            x == y || matches!((x.as_f64(), y.as_f64()), (Some(x), Some(y)) if x == y || (x - y).abs() <= 1e-12 * x.abs().max(y.abs()))
        }
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn answers_match_python() {
    let only = std::env::var("GOLDEN").unwrap_or_default();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("golden");
    let (mut bad, mut all) = (vec![], 0);
    for f in std::fs::read_dir(dir).unwrap().flatten() {
        let name = f.path().file_stem().unwrap().to_string_lossy().into_owned();
        if !only.is_empty() && only != name {
            continue;
        }
        let cases: Vec<Value> = serde_json::from_slice(&std::fs::read(f.path()).unwrap()).unwrap();
        for (i, c) in cases.iter().enumerate() {
            all += 1;
            let args: Value = c["args"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), prepare(v))).collect();
            let got = bf_toolbox::answer(&json!({"tool": c["tool"], "args": args}));
            let want = &c["want"];
            let default = json!(["error", "text", "table", "data", "files"]);
            let mut keys = vec!["ok".to_string()];
            for k in c.get("check").unwrap_or(&default).as_array().unwrap() {
                keys.push(k.as_str().unwrap().to_string());
            }
            if c.get("check").is_some() && !keys.iter().skip(1).any(|k| k == "ok") {
                keys.push("error".into());
            }
            for k in keys {
                let pick = |v: &Value| match k.as_str() {
                    "names" => v["files"].as_array().into_iter().flatten().map(|f| f["name"].clone()).collect(),
                    _ => v.get(&k).cloned().unwrap_or(Value::Null),
                };
                let (g, w) = (pick(&got), pick(want));
                if !same(&g, &w) {
                    let cut = |v: &Value| v.to_string().chars().take(700).collect::<String>();
                    bad.push(format!("{name}[{i}] {} {k}\n   Python: {}\n   Rust:   {}", c["tool"], cut(&w), cut(&g)));
                    break;
                }
            }
        }
    }
    assert!(bad.is_empty(), "расхождений {} из {all}:\n{}", bad.len(), bad.iter().take(12).cloned().collect::<Vec<_>>().join("\n"));
    println!("сверено {all}");
}
