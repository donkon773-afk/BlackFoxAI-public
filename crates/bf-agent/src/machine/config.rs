//! `agent.json` в профиле узла: параметры rpc-server, папки llama.cpp и моделей,
//! переключатель командной строки и список допущенных адресов. Формат — тот же, что у
//! агента BlackFox Link, поэтому его `agent.json` можно положить в профиль как есть
//! (токен из старого файла больше не используется). Неизвестные ключи сохраняются.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

pub type Cfg = Map<String, Value>;

pub fn agent_defaults() -> Cfg {
    obj(json!({
        "bin_dir": "",
        "rpc_bind": "0.0.0.0",
        "rpc_port": 50052,
        "rpc_threads": 6,
        "rpc_device": "",
        "rpc_cache": false,
        "rpc_autostart": false,
        "model_dir": "",
        "shell_enabled": false,
        "allowed_clients": [],
    }))
}

fn obj(v: Value) -> Cfg {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

pub fn agent_path(home: &Path) -> PathBuf {
    home.join("agent.json")
}

/// Рекурсивное слияние словарей.
pub fn merge(base: &Cfg, over: &Cfg) -> Cfg {
    let mut out = base.clone();
    for (k, v) in over {
        match (out.get(k), v) {
            (Some(Value::Object(b)), Value::Object(o)) => {
                let m = merge(b, o);
                out.insert(k.clone(), Value::Object(m));
            }
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

/// Настройки из файла поверх значений по умолчанию; нет файла или он испорчен — умолчания.
pub fn load(path: &Path, defaults: &Cfg) -> Cfg {
    let text = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return defaults.clone(),
    };
    // блокнот Windows мог добавить BOM
    let text = text.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&text);
    match serde_json::from_slice::<Value>(text) {
        Ok(Value::Object(m)) => merge(defaults, &m),
        _ => defaults.clone(),
    }
}

/// Атомарная запись: временный файл рядом и замена.
pub fn save(path: &Path, cfg: &Cfg) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("cfg"),
        std::process::id()
    ));
    let text =
        serde_json::to_string_pretty(&Value::Object(cfg.clone())).map_err(std::io::Error::other)?;
    let res = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

// ---------------------------------------------------------------- чтение значений как в Python

/// Правдивость значения по правилам Python (`bool(x)`).
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `int(x)` в Python: целое, дробное (отбрасывается), строка с целым, bool.
pub fn as_int(v: &Value) -> Result<i64, String> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| f.trunc() as i64)
            })
            .ok_or_else(|| format!("не целое число: {n}")),
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .map_err(|_| format!("invalid literal for int() with base 10: '{s}'")),
        other => Err(format!("не целое число: {other}")),
    }
}

/// `str(x)` в Python для простых значений.
pub fn as_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

pub fn get_str(cfg: &Cfg, key: &str) -> String {
    cfg.get(key)
        .map(as_str)
        .filter(|s| s != "None")
        .unwrap_or_default()
}

pub fn get_int(cfg: &Cfg, key: &str, default: i64) -> i64 {
    cfg.get(key).and_then(|v| as_int(v).ok()).unwrap_or(default)
}

pub fn get_list(cfg: &Cfg, key: &str) -> Vec<String> {
    match cfg.get(key) {
        Some(Value::Array(a)) => a.iter().map(as_str).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_merges_and_keeps_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let p = agent_path(dir.path());
        std::fs::write(
            &p,
            "\u{feff}{\"rpc_port\": 50099, \"extra\": 1}",
        )
        .unwrap();
        let c = load(&p, &agent_defaults());
        assert_eq!(get_int(&c, "rpc_port", 0), 50099);
        assert_eq!(get_int(&c, "rpc_threads", 0), 6);
        assert_eq!(c["extra"], 1);
        save(&p, &c).unwrap();
        let again = load(&p, &agent_defaults());
        assert_eq!(again, c);
    }

    #[test]
    fn broken_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = agent_path(dir.path());
        std::fs::write(&p, "{не json").unwrap();
        assert_eq!(load(&p, &agent_defaults()), agent_defaults());
    }

    #[test]
    fn python_conversions() {
        assert_eq!(as_int(&json!("8")).unwrap(), 8);
        assert_eq!(as_int(&json!(8.9)).unwrap(), 8);
        assert!(as_int(&json!("x")).is_err());
        assert!(truthy(Some(&json!("false"))));
        assert!(!truthy(Some(&json!(0))));
        assert_eq!(as_str(&json!(5)), "5");
    }
}
