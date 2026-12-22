//! Протокол управляемого доступа: операции, разбор аргументов и отпечатки (`MANAGED_*`, `managed_parts`,
//! `managed_file_parts`, `managed_args`, `managed_digest` из node_agent.py). Копия правил хаба
//! (hub/crates/bf-hub/src/studio/managed.rs): хаб и узел считают одни и те же отпечатки, поэтому меняются вместе.

use base64::Engine;
use bf_proto::sha256_hex;
use serde_json::{Map, Value, json};

/// Операции в порядке `MANAGED_OPS`.
pub const OPS: [&str; 14] = [
    "status", "list", "read", "write", "disk", "model_catalog", "load_model", "stop_model", "owner_action",
    "system_command", "file_read", "file_create", "file_change", "file_delete",
];
const FILE_OPS: [&str; 4] = ["file_read", "file_create", "file_change", "file_delete"];
const MUTATIONS: [&str; 8] = [
    "write", "load_model", "stop_model", "owner_action", "system_command", "file_create", "file_change", "file_delete",
];
const SUFFIXES: [&str; 5] = [".txt", ".md", ".csv", ".tsv", ".rst"];
const PRIVATE: [&str; 18] = [
    "data", "appdata", "windows", "programdata", "program files", "startup", "etc", "program files (x86)",
    "program files (arm)", "system volume information", "recovery", "winsxs", "chats", "threads", "conversations",
    "chat_history", "credentials", "backups",
];
/// Наибольший блок файла и его запись в base64.
const BLOCK: usize = 16384;
const BLOCK_B64: usize = 22000;

pub fn is_op(op: &str) -> bool {
    OPS.contains(&op)
}

pub fn is_file_op(op: &str) -> bool {
    FILE_OPS.contains(&op)
}

pub fn is_mutation(op: &str) -> bool {
    MUTATIONS.contains(&op)
}

/// Имя закрытой папки: скрытая или из `_MANAGED_PRIVATE`.
pub fn is_private(part: &str) -> bool {
    part.starts_with('.') || PRIVATE.contains(&part.to_lowercase().as_str())
}

fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|k| (k.clone(), sorted(&m[k]))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// `json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))`.
pub fn dumps_sorted(v: &Value) -> String {
    sorted(v).to_string()
}

/// `managed_digest`: SHA-256 канонического JSON.
pub fn digest(v: &Value) -> String {
    sha256_hex(dumps_sorted(v).as_bytes())
}

pub fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Часть пути рабочей области: `[\w][\w .()-]{0,95}` и запреты имён.
fn part_ok(part: &str) -> bool {
    let word = |c: char| c == '_' || c.is_alphanumeric();
    if !part.starts_with(word)
        || part.chars().count() > 96
        || !part.chars().all(|c| word(c) || matches!(c, ' ' | '.' | '(' | ')' | '-'))
        || part.ends_with(['.', ' '])
    {
        return false;
    }
    let low = part.to_lowercase();
    let starts = ["secret", "password", "token", "credential", "id_rsa", "id_ed25519", "id_ecdsa"];
    let ends = [".pem", ".key", ".pfx", ".p12", ".kdbx", ".token", ".sqlite", ".sqlite3", ".db"];
    let inside = ["secret", "auth", "creds", "token", "key"];
    !(PRIVATE.contains(&low.as_str())
        || starts.iter().any(|p| low.starts_with(p))
        || ends.iter().any(|p| low.ends_with(p))
        || (low.ends_with(".json") && inside.iter().any(|x| low.contains(x)))
        || super::fs::is_device(part))
}

/// `managed_parts`: путь рабочей области -> части.
pub fn parts(value: &Value, allow_empty: bool) -> Result<Vec<String>, String> {
    match value.as_str() {
        Some("") if allow_empty => Ok(vec![]),
        Some(v) if v.chars().count() <= 480 && v.split('/').all(part_ok) => Ok(v.split('/').map(String::from).collect()),
        _ => Err("Недопустимый путь в рабочей области".into()),
    }
}

/// `managed_file_parts`: путь файловых операций — любые имена, но без выхода за пределы области.
pub fn file_parts(value: &Value, allow_empty: bool) -> Result<Vec<String>, String> {
    let v = match value.as_str() {
        Some("") if allow_empty => return Ok(vec![]),
        Some(v) if !v.is_empty() && !v.contains(['\0', '\\']) => v,
        _ => return Err("Некорректный путь файла".into()),
    };
    if v.split('/').any(|p| p.is_empty() || p == "." || p == "..") {
        return Err("Переход за пределы выбранной области запрещён".into());
    }
    Ok(v.split('/').map(String::from).collect())
}

/// `Path(name).suffix` в нижнем регистре.
fn suffix(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => name[i..].to_lowercase(),
        _ => String::new(),
    }
}

/// Целое JSON (`type(x) is int`): не дробь, не bool; нет ключа — `default`.
fn int(raw: &Value, key: &str, default: Option<i64>) -> Option<i64> {
    raw.get(key).map_or(default, Value::as_i64)
}

pub fn b64(data: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(data).ok()
}

/// `managed_args`: проверенные аргументы одной операции. machine — область всей машины или тома: абсолютный путь через /.
pub fn args(raw: &Value, machine: bool) -> Result<Map<String, Value>, String> {
    let Some(given) = raw.as_object() else {
        return Err("Нужен объект с операцией".into());
    };
    let op = given.get("op").and_then(Value::as_str).unwrap_or("");
    const UPLOAD: [&str; 9] = ["path", "upload", "offset", "data", "chunk_sha256", "total", "sha256", "finish", "expected"];
    let fields: &[&str] = match op {
        "status" | "disk" | "model_catalog" => &[],
        "list" | "read" => &["path"],
        "write" => &["path", "text", "expected"],
        "load_model" => &["model", "version"],
        "stop_model" => &["instance"],
        "owner_action" => &["description"],
        "system_command" => &["shell", "command", "timeout"],
        "file_read" => &["path", "offset", "length", "version"],
        "file_create" => &UPLOAD[..8],
        "file_change" => &UPLOAD,
        "file_delete" => &["path", "expected"],
        "file_hash" => &["data"],
        _ => return Err("Неизвестная операция или аргумент".into()),
    };
    if given.keys().any(|k| k != "op" && !fields.contains(&k.as_str())) {
        return Err("Неизвестная операция или аргумент".into());
    }
    let text = |k: &str| given.get(k).and_then(Value::as_str);
    let hash = |k: &str, empty: bool| text(k).filter(|d| is_hex(d, 64) || (empty && d.is_empty()));
    let mut a = Map::new();
    a.insert("op".into(), json!(op));
    if matches!(op, "list" | "read" | "write") || is_file_op(op) {
        let value = given.get("path").cloned().unwrap_or(json!(""));
        let parse = |v: &Value| if is_file_op(op) { file_parts(v, false) } else { parts(v, op == "list") };
        let (prefix, ps) = if machine {
            let Some(v) = value.as_str().filter(|v| v.chars().count() <= 1024 && !v.contains('\\')) else {
                return Err("Укажите абсолютный путь через /".into());
            };
            let n = match v.as_bytes() {
                [d, b':', b'/', ..] if d.is_ascii_alphabetic() => 3,
                [b'/', ..] => 1,
                _ => return Err("Укажите абсолютный локальный путь".into()),
            };
            if v.contains('\n') {
                return Err("Укажите абсолютный локальный путь".into());
            }
            (v[..n].to_string(), parse(&json!(v[n..]))?)
        } else {
            (String::new(), parse(&value)?)
        };
        if op == "write" && !SUFFIXES.contains(&suffix(ps.last().map_or("", String::as_str)).as_str()) {
            return Err("Записывать можно только TXT, MD, CSV, TSV и RST".into());
        }
        a.insert("path".into(), json!(format!("{prefix}{}", ps.join("/"))));
    }
    match op {
        "file_read" => {
            let (offset, length) = (int(raw, "offset", Some(0)), int(raw, "length", Some(BLOCK as i64)));
            let (Some(offset @ 0..), Some(length @ 1..=16384)) = (offset, length) else {
                return Err("Некорректный размер или смещение блока".into());
            };
            let version = if given.contains_key("version") { hash("version", true) } else { Some("") };
            let version = version.ok_or("Некорректная версия файла")?;
            a.insert("offset".into(), json!(offset));
            a.insert("length".into(), json!(length));
            a.insert("version".into(), json!(version));
        }
        "file_create" | "file_change" => {
            let bad = "Некорректные параметры загрузки файла";
            let upload = text("upload").filter(|u| is_hex(u, 32)).ok_or(bad)?;
            let offset = int(raw, "offset", None).filter(|o| *o >= 0).ok_or(bad)?;
            let total = int(raw, "total", None).filter(|o| *o >= 0).ok_or(bad)?;
            let data = text("data").filter(|d| d.chars().count() <= BLOCK_B64).ok_or(bad)?;
            let whole = hash("sha256", true).ok_or(bad)?;
            let chunk_hash = hash("chunk_sha256", false).ok_or(bad)?;
            let finish = given.get("finish").and_then(Value::as_bool).ok_or(bad)?;
            let chunk = b64(data).ok_or("Некорректный блок файла")?;
            if chunk.len() > BLOCK
                || sha256_hex(&chunk) != chunk_hash
                || offset.checked_add(chunk.len() as i64).is_none_or(|end| end > total)
            {
                return Err("Размер или контрольная сумма блока не совпадают".into());
            }
            for (k, v) in [("upload", json!(upload)), ("offset", json!(offset)), ("data", json!(data)),
                           ("chunk_sha256", json!(chunk_hash)), ("total", json!(total)), ("sha256", json!(whole)),
                           ("finish", json!(finish))] {
                a.insert(k.into(), v);
            }
        }
        "file_hash" => {
            let data = text("data").filter(|d| d.chars().count() <= BLOCK_B64).ok_or("Некорректный блок")?;
            if b64(data).ok_or("Некорректный блок")?.len() > BLOCK {
                return Err("Блок превышает 16384 байта".into());
            }
            a.insert("data".into(), json!(data));
        }
        "write" => {
            let value = text("text")
                .filter(|t| !t.contains('\0') && t.len() <= 32768)
                .ok_or("Текст должен занимать до 32 КиБ в UTF-8")?;
            let expected = hash("expected", true)
                .ok_or("Для записи нужен SHA-256 прочитанной версии, для нового файла — пустая строка")?;
            a.insert("text".into(), json!(value));
            a.insert("expected".into(), json!(expected));
        }
        "load_model" => {
            let ps = parts(given.get("model").unwrap_or(&Value::Null), false)?;
            let version = hash("version", false)
                .filter(|_| ps.last().is_some_and(|p| p.to_lowercase().ends_with(".gguf")))
                .ok_or("Выберите установленную GGUF-модель и версию из model_catalog")?;
            a.insert("model".into(), json!(ps.join("/")));
            a.insert("version".into(), json!(version));
        }
        "stop_model" => {
            let id = text("instance").filter(|i| is_hex(i, 32)).ok_or("Выберите экземпляр из результата status")?;
            a.insert("instance".into(), json!(id));
        }
        "owner_action" => {
            let d = text("description")
                .filter(|d| !d.trim().is_empty() && d.chars().count() <= 2000 && !d.contains('\0'))
                .ok_or("Опишите конкретное действие для владельца")?;
            a.insert("description".into(), json!(d.trim()));
        }
        "system_command" => {
            let shell = text("shell").filter(|s| matches!(*s, "powershell" | "cmd" | "bash"));
            let command = text("command").filter(|c| !c.trim().is_empty() && !c.contains('\0'));
            let (Some(shell), Some(command)) = (shell, command) else {
                return Err("Укажите оболочку и команду".into());
            };
            let Some(timeout @ 5..=1800) = int(raw, "timeout", Some(120)) else {
                return Err("Тайм-аут команды должен составлять от 5 до 1800 секунд".into());
            };
            a.insert("shell".into(), json!(shell));
            a.insert("command".into(), json!(command));
            a.insert("timeout".into(), json!(timeout));
        }
        _ => {}
    }
    if matches!(op, "file_change" | "file_delete") {
        let expected = hash("expected", false).ok_or("Нужна контрольная сумма текущей версии файла")?;
        a.insert("expected".into(), json!(expected));
    }
    Ok(a)
}

/// Область `area:{...}` разрешения: None — папка обмена; ошибка — испорченная область (отказ).
pub fn area_of(scope: &str) -> Result<Option<Value>, String> {
    let Some(raw) = scope.strip_prefix("area:") else {
        return Ok(None);
    };
    let bad = || "Некорректная область разрешения".to_string();
    let area: Value = serde_json::from_str(raw).map_err(|_| bad())?;
    let ok = area.as_object().is_some_and(|m| {
        m.get("path").is_some_and(Value::is_string)
            && matches!(m.get("kind").and_then(Value::as_str), Some("exchange" | "directory" | "volume" | "machine"))
            && m.keys().all(|k| matches!(k.as_str(), "kind" | "path" | "confirm" | "wide"))
    });
    if ok { Ok(Some(area)) } else { Err(bad()) }
}

/// Поблочный доступ к любым файлам разрешён явно.
pub fn is_wide(area: Option<&Value>) -> bool {
    area.is_some_and(|a| a.get("wide") == Some(&Value::Bool(true)))
}

/// Область всей машины или тома: пути абсолютные.
pub fn is_machine(area: Option<&Value>) -> bool {
    area.is_some_and(|a| matches!(a["kind"].as_str(), Some("machine" | "volume")))
}
