//! Управляемый доступ, общий протокол (node_agent.MANAGED_*, managed_parts, managed_args, managed_digest).
//! Хаб и Node Agent считают одни и те же отпечатки: подтверждение владельца — `managed_digest` с ключами по порядку,
//! компактный JSON без экранирования не-ASCII, как `json.dumps(..., sort_keys=True, ensure_ascii=False, separators=(",", ":"))`.
//! Цель «Этот хаб» (agentlib.ManagedTarget в процессе хаба) — в `managed_host.rs`.

use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::Digest;

/// Операции в порядке node_agent.MANAGED_OPS (порядок виден в описании функции и в выдаче полного профиля).
pub const OPS: [(&str, &str); 14] = [
    ("status", "Состояние агента и список процессов моделей, запущенных BlackFox"),
    ("list", "Список папок и обычных файлов в рабочей области"),
    ("read", "Чтение файла до 32 КиБ. Для двоичного формата возвращаются метаданные и первые байты"),
    ("write", "Создание или замена текстового документа после разового подтверждения"),
    ("disk", "Свободное место на диске рабочей области"),
    ("model_catalog", "Список установленных однофайловых GGUF-моделей и версий их файлов"),
    ("load_model", "Загрузка выбранной установленной GGUF-модели в локальный загрузчик на 127.0.0.1:1237 после подтверждения"),
    ("stop_model", "Остановка указанного экземпляра загрузчика моделей BlackFox после разового подтверждения"),
    ("owner_action", "Передать владельцу конкретное системное действие для самостоятельного выполнения"),
    ("system_command", "Выполнить системную команду с правами процесса агента"),
    ("file_read", "Читать блоки файлов любых форматов"),
    ("file_create", "Создавать файлы любых форматов блоками"),
    ("file_change", "Изменять файлы любых форматов блоками"),
    ("file_delete", "Удалять файлы"),
];
pub const FILE_OPS: [&str; 4] = ["file_read", "file_create", "file_change", "file_delete"];
pub const MUTATIONS: [&str; 8] = [
    "write",
    "load_model",
    "stop_model",
    "owner_action",
    "system_command",
    "file_create",
    "file_change",
    "file_delete",
];
const SUFFIXES: [&str; 5] = [".txt", ".md", ".csv", ".tsv", ".rst"];
pub const PRIVATE: [&str; 18] = [
    "data",
    "appdata",
    "windows",
    "programdata",
    "program files",
    "startup",
    "etc",
    "program files (x86)",
    "program files (arm)",
    "system volume information",
    "recovery",
    "winsxs",
    "chats",
    "threads",
    "conversations",
    "chat_history",
    "credentials",
    "backups",
];
/// Версия протокола агента, которую сообщает цель «Этот хаб» (node_agent.VERSION).
pub const AGENT_VERSION: &str = "2.4";

pub fn is_op(op: &str) -> bool {
    OPS.iter().any(|(k, _)| *k == op)
}

pub fn op_title(op: &str) -> &'static str {
    OPS.iter()
        .find(|(k, _)| *k == op)
        .map(|x| x.1)
        .unwrap_or("")
}

pub fn is_file_op(op: &str) -> bool {
    FILE_OPS.contains(&op)
}

pub fn is_mutation(op: &str) -> bool {
    MUTATIONS.contains(&op)
}

/// `MANAGED_OPS` словарём {операция: описание} в порядке протокола.
pub fn ops_map() -> Value {
    let mut m = Map::new();
    for (k, v) in OPS {
        m.insert(k.into(), json!(v));
    }
    Value::Object(m)
}

// ---- отпечатки ----------------------------------------------------------------------------------------------------

/// Копия значения с ключами объектов по порядку (sort_keys=True).
pub fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), sorted(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// `json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))`.
pub fn dumps_sorted(v: &Value) -> String {
    serde_json::to_string(&sorted(v)).unwrap_or_default()
}

/// `managed_digest`: SHA-256 канонического JSON.
pub fn digest(v: &Value) -> String {
    hex::encode(sha2::Sha256::digest(dumps_sorted(v).as_bytes()))
}

pub fn sha_hex(data: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(data))
}

pub fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// ---- пути ---------------------------------------------------------------------------------------------------------

fn word(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// Часть пути рабочей области: `[\w][\w .()-]{0,95}` и запреты имён.
fn part_ok(part: &str) -> bool {
    let mut chars = part.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !word(first) || part.chars().count() > 96 {
        return false;
    }
    if !chars.all(|c| word(c) || matches!(c, ' ' | '.' | '(' | ')' | '-')) {
        return false;
    }
    if part.ends_with('.') || part.ends_with(' ') {
        return false;
    }
    let low = part.to_lowercase();
    if PRIVATE.contains(&low.as_str()) {
        return false;
    }
    if [
        "secret",
        "password",
        "token",
        "credential",
        "id_rsa",
        "id_ed25519",
        "id_ecdsa",
    ]
    .iter()
    .any(|p| low.starts_with(p))
    {
        return false;
    }
    if [
        ".pem", ".key", ".pfx", ".p12", ".kdbx", ".token", ".sqlite", ".sqlite3", ".db",
    ]
    .iter()
    .any(|p| low.ends_with(p))
    {
        return false;
    }
    if low.ends_with(".json")
        && ["secret", "auth", "creds", "token", "key"]
            .iter()
            .any(|x| low.contains(x))
    {
        return false;
    }
    // (con|prn|aux|nul|com[1-9]|lpt[1-9])(\..*)? без учёта регистра
    let stem = low.split('.').next().unwrap_or("");
    let reserved = matches!(stem, "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    !reserved
}

const BAD_PATH: &str = "Недопустимый путь в рабочей области";

/// `managed_parts`: путь рабочей области -> части.
pub fn parts(value: &Value, allow_empty: bool) -> Result<Vec<String>, String> {
    if allow_empty && value.as_str() == Some("") {
        return Ok(vec![]);
    }
    let Some(v) = value.as_str() else {
        return Err(BAD_PATH.into());
    };
    if v.chars().count() > 480 {
        return Err(BAD_PATH.into());
    }
    let out: Vec<String> = v.split('/').map(String::from).collect();
    if out.iter().all(|p| part_ok(p)) {
        Ok(out)
    } else {
        Err(BAD_PATH.into())
    }
}

/// `managed_file_parts`: путь файловых операций — любые имена, но без выхода за пределы области.
pub fn file_parts(value: &Value, allow_empty: bool) -> Result<Vec<String>, String> {
    if allow_empty && value.as_str() == Some("") {
        return Ok(vec![]);
    }
    let Some(v) = value
        .as_str()
        .filter(|v| !v.is_empty() && !v.contains('\0') && !v.contains('\\'))
    else {
        return Err("Некорректный путь файла".into());
    };
    let out: Vec<String> = v.split('/').map(String::from).collect();
    if out.iter().any(|p| p.is_empty() || p == "." || p == "..") {
        return Err("Переход за пределы выбранной области запрещён".into());
    }
    Ok(out)
}

/// `Path(name).suffix` в нижнем регистре.
fn suffix(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => name[i..].to_lowercase(),
        _ => String::new(),
    }
}

fn int(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    }
}

fn b64(data: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(data).ok()
}

/// `managed_args`: проверенные аргументы одной операции. machine — область всей машины или тома: абсолютный путь через /.
pub fn args(raw: &Value, machine: bool) -> Result<Map<String, Value>, String> {
    let Some(rawm) = raw.as_object() else {
        return Err("Нужен объект с операцией".into());
    };
    let fields: &[&str] = match raw.get("op").and_then(Value::as_str).unwrap_or("") {
        "status" | "disk" | "model_catalog" => &[],
        "list" | "read" => &["path"],
        "write" => &["path", "text", "expected"],
        "load_model" => &["model", "version"],
        "stop_model" => &["instance"],
        "owner_action" => &["description"],
        "system_command" => &["shell", "command", "timeout"],
        "file_read" => &["path", "offset", "length", "version"],
        "file_create" => &[
            "path",
            "upload",
            "offset",
            "data",
            "chunk_sha256",
            "total",
            "sha256",
            "finish",
        ],
        "file_change" => &[
            "path",
            "upload",
            "offset",
            "data",
            "chunk_sha256",
            "total",
            "sha256",
            "finish",
            "expected",
        ],
        "file_delete" => &["path", "expected"],
        "file_hash" => &["data"],
        _ => return Err("Неизвестная операция или аргумент".into()),
    };
    if rawm
        .keys()
        .any(|k| k != "op" && !fields.contains(&k.as_str()))
    {
        return Err("Неизвестная операция или аргумент".into());
    }
    let op = raw["op"].as_str().unwrap_or("").to_string();
    let mut a = Map::new();
    a.insert("op".into(), json!(op));
    if matches!(op.as_str(), "list" | "read" | "write") || is_file_op(&op) {
        let value = raw.get("path").cloned().unwrap_or(json!(""));
        let parse = |v: &Value, empty: bool| {
            if is_file_op(&op) {
                file_parts(v, empty)
            } else {
                parts(v, empty)
            }
        };
        let (ps, joined) = if machine {
            let Some(v) = value
                .as_str()
                .filter(|v| v.chars().count() <= 1024 && !v.contains('\\'))
            else {
                return Err("Укажите абсолютный путь через /".into());
            };
            let b = v.as_bytes();
            let prefix_len =
                if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/' {
                    3
                } else if v.starts_with('/') {
                    1
                } else {
                    return Err("Укажите абсолютный локальный путь".into());
                };
            if v.contains('\n') {
                return Err("Укажите абсолютный локальный путь".into());
            }
            let ps = parse(&json!(&v[prefix_len..]), op == "list")?;
            let joined = format!("{}{}", &v[..prefix_len], ps.join("/"));
            (ps, joined)
        } else {
            let ps = parse(&value, op == "list")?;
            let joined = ps.join("/");
            (ps, joined)
        };
        if op == "write"
            && !SUFFIXES.contains(&suffix(ps.last().map(String::as_str).unwrap_or("")).as_str())
        {
            return Err("Записывать можно только TXT, MD, CSV, TSV и RST".into());
        }
        a.insert("path".into(), json!(joined));
    }
    if op == "file_read" {
        let offset = if raw.get("offset").is_some() {
            int(raw.get("offset"))
        } else {
            Some(0)
        };
        let length = if raw.get("length").is_some() {
            int(raw.get("length"))
        } else {
            Some(16384)
        };
        let version = raw.get("version").cloned().unwrap_or(json!(""));
        let (Some(offset), Some(length)) = (offset, length) else {
            return Err("Некорректный размер или смещение блока".into());
        };
        if offset < 0 || !(1..=16384).contains(&length) {
            return Err("Некорректный размер или смещение блока".into());
        }
        match version.as_str() {
            Some(v) if v.is_empty() || is_hex(v, 64) => {}
            _ => return Err("Некорректная версия файла".into()),
        }
        a.insert("offset".into(), json!(offset));
        a.insert("length".into(), json!(length));
        a.insert("version".into(), version);
    }
    if op == "file_create" || op == "file_change" {
        let bad = || "Некорректные параметры загрузки файла".to_string();
        let upload = raw
            .get("upload")
            .and_then(Value::as_str)
            .filter(|u| is_hex(u, 32))
            .ok_or_else(bad)?;
        let offset = int(raw.get("offset")).filter(|o| *o >= 0).ok_or_else(bad)?;
        let total = int(raw.get("total")).filter(|o| *o >= 0).ok_or_else(bad)?;
        let data = raw
            .get("data")
            .and_then(Value::as_str)
            .filter(|d| d.chars().count() <= 22000)
            .ok_or_else(bad)?;
        let digest_v = raw
            .get("sha256")
            .and_then(Value::as_str)
            .filter(|d| d.is_empty() || is_hex(d, 64))
            .ok_or_else(bad)?;
        let chunk_hash = raw
            .get("chunk_sha256")
            .and_then(Value::as_str)
            .filter(|d| is_hex(d, 64))
            .ok_or_else(bad)?;
        let finish = raw.get("finish").and_then(Value::as_bool).ok_or_else(bad)?;
        let Some(chunk) = b64(data) else {
            return Err("Некорректный блок файла".into());
        };
        if chunk.len() > 16384
            || sha_hex(&chunk) != chunk_hash
            || offset + chunk.len() as i64 > total
        {
            return Err("Размер или контрольная сумма блока не совпадают".into());
        }
        a.insert("upload".into(), json!(upload));
        a.insert("offset".into(), json!(offset));
        a.insert("data".into(), json!(data));
        a.insert("chunk_sha256".into(), json!(chunk_hash));
        a.insert("total".into(), json!(total));
        a.insert("sha256".into(), json!(digest_v));
        a.insert("finish".into(), json!(finish));
    }
    if op == "file_hash" {
        let Some(data) = raw
            .get("data")
            .and_then(Value::as_str)
            .filter(|d| d.chars().count() <= 22000)
        else {
            return Err("Некорректный блок".into());
        };
        let Some(decoded) = b64(data) else {
            return Err("Некорректный блок".into());
        };
        if decoded.len() > 16384 {
            return Err("Блок превышает 16384 байта".into());
        }
        a.insert("data".into(), json!(data));
    }
    if op == "file_change" || op == "file_delete" {
        let Some(expected) = raw
            .get("expected")
            .and_then(Value::as_str)
            .filter(|e| is_hex(e, 64))
        else {
            return Err("Нужна контрольная сумма текущей версии файла".into());
        };
        a.insert("expected".into(), json!(expected));
    }
    if op == "write" {
        let Some(text) = raw
            .get("text")
            .and_then(Value::as_str)
            .filter(|t| !t.contains('\0') && t.len() <= 32768)
        else {
            return Err("Текст должен занимать до 32 КиБ в UTF-8".into());
        };
        let Some(expected) = raw
            .get("expected")
            .and_then(Value::as_str)
            .filter(|e| e.is_empty() || is_hex(e, 64))
        else {
            return Err(
                "Для записи нужен SHA-256 прочитанной версии, для нового файла — пустая строка"
                    .into(),
            );
        };
        a.insert("text".into(), json!(text));
        a.insert("expected".into(), json!(expected));
    }
    if op == "load_model" {
        let ps = parts(raw.get("model").unwrap_or(&Value::Null), false)?;
        let version = raw.get("version").and_then(Value::as_str).unwrap_or("");
        if !ps
            .last()
            .is_some_and(|p| p.to_lowercase().ends_with(".gguf"))
            || !is_hex(version, 64)
        {
            return Err("Выберите установленную GGUF-модель и версию из model_catalog".into());
        }
        a.insert("model".into(), json!(ps.join("/")));
        a.insert("version".into(), json!(version));
    }
    if op == "stop_model" {
        let Some(instance) = raw
            .get("instance")
            .and_then(Value::as_str)
            .filter(|i| is_hex(i, 32))
        else {
            return Err("Выберите экземпляр из результата status".into());
        };
        a.insert("instance".into(), json!(instance));
    }
    if op == "owner_action" {
        let Some(d) = raw
            .get("description")
            .and_then(Value::as_str)
            .filter(|d| !d.trim().is_empty() && d.chars().count() <= 2000 && !d.contains('\0'))
        else {
            return Err("Опишите конкретное действие для владельца".into());
        };
        a.insert("description".into(), json!(d.trim()));
    }
    if op == "system_command" {
        let shell = raw.get("shell").and_then(Value::as_str).unwrap_or("");
        let command = raw.get("command").and_then(Value::as_str);
        let ok = matches!(shell, "powershell" | "cmd" | "bash")
            && command.is_some_and(|c| !c.trim().is_empty() && !c.contains('\0'));
        if !ok {
            return Err("Укажите оболочку и команду".into());
        }
        let timeout = if raw.get("timeout").is_some() {
            int(raw.get("timeout"))
        } else {
            Some(120)
        };
        let Some(timeout) = timeout.filter(|t| (5..=1800).contains(t)) else {
            return Err("Тайм-аут команды должен составлять от 5 до 1800 секунд".into());
        };
        a.insert("shell".into(), json!(shell));
        a.insert("command".into(), json!(command.unwrap_or("")));
        a.insert("timeout".into(), json!(timeout));
    }
    Ok(a)
}

/// Область разрешения `area:{...}` или None для области обмена.
pub fn area_of(scope: &str) -> Option<Value> {
    scope
        .strip_prefix("area:")
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
}

/// Область всей машины или тома: пути абсолютные.
pub fn machine_scope(scope: &str) -> bool {
    area_of(scope).is_some_and(|a| {
        matches!(
            a.get("kind").and_then(Value::as_str),
            Some("machine" | "volume")
        )
    })
}

/// Проверка формы области (общая для хаба и цели): ключи kind/path, допустимые confirm и wide.
pub fn area_shape_ok(area: &Value) -> bool {
    let Some(m) = area.as_object() else {
        return false;
    };
    m.contains_key("kind")
        && m.contains_key("path")
        && m.keys()
            .all(|k| matches!(k.as_str(), "kind" | "path" | "confirm" | "wide"))
}

/// Схема нативного инструмента `managed_target` для узла (как 10_llm.py).
pub fn native_tools(allowed_ops: &[String]) -> Value {
    let mut allowed: Vec<&str> = OPS
        .iter()
        .map(|(o, _)| *o)
        .filter(|o| allowed_ops.iter().any(|a| a == o))
        .collect();
    if allowed.iter().any(|o| is_file_op(o)) {
        allowed.push("file_hash");
    }
    let properties = json!({
        "op": {"type": "string", "enum": allowed},
        "path": {"type": "string", "description": "Relative document path"},
        "text": {"type": "string"},
        "expected": {"type": "string", "description": "Current SHA-256, empty for a new document"},
        "model": {"type": "string", "description": "Installed GGUF name from model_catalog"},
        "version": {"type": "string", "description": "GGUF version from model_catalog or SHA-256 from file_read"},
        "instance": {"type": "string", "description": "Instance ID from status"},
        "description": {"type": "string", "description": "Specific action for the owner to perform manually"},
        "shell": {"type": "string", "enum": ["powershell", "cmd", "bash"]},
        "command": {"type": "string", "description": "System command on the selected machine"},
        "timeout": {"type": "integer", "description": "Command timeout in seconds"},
        "offset": {"type": "integer"}, "length": {"type": "integer"},
        "upload": {"type": "string"}, "data": {"type": "string"}, "chunk_sha256": {"type": "string"},
        "total": {"type": "integer"}, "sha256": {"type": "string"}, "finish": {"type": "boolean"}
    });
    json!([{"type": "function", "function": {"name": "managed_target",
        "description": "Use the managed BlackFox machine for a permitted operation. Read the requested file with op=read and path.",
        "parameters": {"type": "object", "properties": properties, "additionalProperties": false, "required": ["op"]}}}])
}

/// Разбор `tool_calls` ответа узла: ровно один вызов `managed_target` с аргументами-объектом.
pub fn native_call(native: &Value) -> Result<Value, String> {
    let one = match native.as_array() {
        Some(a) if a.len() == 1 && a[0].is_object() => &a[0],
        _ => return Err("За один ответ принимается одно управляемое действие".into()),
    };
    let f = one.get("function").cloned().unwrap_or(json!({}));
    let arguments = f.get("arguments").and_then(Value::as_str);
    let Some(arguments) = arguments.filter(|a| {
        f.get("name").and_then(Value::as_str) == Some("managed_target")
            && a.chars().count() <= 50000
    }) else {
        return Err("Модель вернула неподдерживаемый вызов".into());
    };
    let parsed: Value = serde_json::from_str(arguments).map_err(|e| e.to_string())?;
    if !parsed.is_object() {
        return Err("Аргументы управляемого действия должны быть объектом".into());
    }
    let id = one
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| {
            let n = s.chars().count();
            (1..=120).contains(&n)
                && s.chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '-')
        })
        .map(String::from)
        .unwrap_or_else(crate::util::uuid_hex);
    Ok(json!({"id": id, "args": parsed}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_matches_python_canonical_json() {
        // json.dumps({"b":1,"a":["ж",{"d":2,"c":"x"}]}, ensure_ascii=False, sort_keys=True, separators=(",",":"))
        let v = json!({"b": 1, "a": ["ж", {"d": 2, "c": "x"}]});
        assert_eq!(dumps_sorted(&v), r#"{"a":["ж",{"c":"x","d":2}],"b":1}"#);
        assert_eq!(digest(&json!("x")).len(), 64);
    }

    #[test]
    fn parts_and_args() {
        assert!(parts(&json!("notes/brief.txt"), false).is_ok());
        for bad in [
            "../x",
            "a//b",
            ".hidden",
            "secret.txt",
            "x.pem",
            "CON",
            "com1.txt",
            "data",
            "a.",
        ] {
            assert!(parts(&json!(bad), false).is_err(), "{bad}");
        }
        assert_eq!(parts(&json!(""), true).unwrap(), Vec::<String>::new());
        assert!(file_parts(&json!(".fixture.bin"), false).is_ok());
        assert!(file_parts(&json!("a/../b"), false).is_err());
        let a = args(&json!({"op": "read", "path": "brief.txt"}), false).unwrap();
        assert_eq!(a["path"], "brief.txt");
        assert!(args(
            &json!({"op": "read", "path": "brief.txt", "target": "x"}),
            false
        )
        .is_err());
        let m = args(&json!({"op": "read", "path": "C:/Users/note.txt"}), true).unwrap();
        assert_eq!(m["path"], "C:/Users/note.txt");
        assert!(args(&json!({"op": "read", "path": "note.txt"}), true).is_err());
        assert!(args(
            &json!({"op": "write", "path": "a.exe", "text": "", "expected": ""}),
            false
        )
        .is_err());
        let sc = args(
            &json!({"op": "system_command", "shell": "bash", "command": "echo 1"}),
            true,
        )
        .unwrap();
        assert_eq!(sc["timeout"], 120);
        assert!(args(
            &json!({"op": "system_command", "shell": "bash", "command": "x", "timeout": 4}),
            true
        )
        .is_err());
        let data = base64::engine::general_purpose::STANDARD.encode(b"abc");
        let up = json!({"op": "file_create", "path": "x.bin", "upload": "0".repeat(32), "offset": 0, "data": data,
            "chunk_sha256": sha_hex(b"abc"), "total": 3, "sha256": "", "finish": true});
        assert!(args(&up, false).is_ok());
        let mut wrong = up.clone();
        wrong["total"] = json!(2);
        assert!(args(&wrong, false).is_err());
        assert!(args(&json!({"op": "file_read", "path": "x", "length": 0}), false).is_err());
    }
}
