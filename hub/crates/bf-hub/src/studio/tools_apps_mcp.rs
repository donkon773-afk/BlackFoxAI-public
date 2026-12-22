//! Проверки вызова `call` коннектора «Программы ПК» до карточки (apps_mcp.py `Apps.machines`, `workshop`, `maps`,
//! `radio`, `graphics`, `net`, `code_program`, `check_args`, `paged`) и названия действий программ хаба
//! (`TITLES` и `tool_schema` модулей hub_vm, workshop/guest_mcp, hub_maps, hub_radio, hub_graphics, hub_net,
//! hub_knowledge). Поиск (`find`) и схемы (`describe`) модели по-прежнему отдаёт процесс apps_mcp.py.

use serde_json::{json, Map, Value};

/// Отказ перехвата: класс исключения Python, текст (если у исключения он показывается) и чьё оно.
#[derive(Debug, Clone, PartialEq)]
pub struct Fail {
    pub class: &'static str,
    pub text: Option<String>,
    /// Исключение самого перехвата или проверки apps_mcp (`AppError`): текст всегда показывается модели.
    pub own: bool,
    /// Исключение, которое перехват не ловит: ход пишет «внутренняя ошибка (класс)».
    pub crash: bool,
}

impl Fail {
    pub fn own(class: &'static str, text: impl Into<String>) -> Fail {
        Fail {
            class,
            text: Some(text.into()),
            own: true,
            crash: false,
        }
    }

    /// Исключение программы хаба: класс и текст (None — у класса текст не показывается).
    pub fn prog(class: &'static str, text: Option<String>) -> Fail {
        Fail {
            class,
            text,
            own: false,
            crash: false,
        }
    }

    pub fn crash(class: &'static str) -> Fail {
        Fail {
            class,
            text: None,
            own: false,
            crash: true,
        }
    }
}

/// `apps_mcp.AppError`.
fn app_error(text: impl Into<String>) -> Fail {
    Fail::own("AppError", text)
}

pub type R<T> = Result<T, Fail>;

// ---- названия действий -----------------------------------------------------------------------------------------

/// `hub_vm.TITLES`.
pub const VM: [(&str, &str); 14] = [
    ("vm_list", "Список машин и состояние"),
    ("vm_start", "Запустить машину без окна"),
    ("vm_pause", "Поставить на паузу"),
    ("vm_resume", "Продолжить работу"),
    ("vm_save", "Сохранить состояние"),
    ("vm_poweroff", "Выключить машину"),
    ("vm_snapshots", "Список снимков"),
    ("vm_snapshot_take", "Создать снимок"),
    ("vm_snapshot_restore", "Откатить снимок"),
    ("vm_snapshot_delete", "Удалить снимок"),
    ("vm_screen", "Снимок экрана"),
    ("vm_input", "Ввести текст или клавиши"),
    ("vm_exec", "Выполнить команду в госте"),
    ("vm_mouse_tablet", "Включить точную мышь"),
];
/// `hub_vm.READ_ACTIONS`.
pub const VM_READ: [&str; 3] = ["vm_list", "vm_snapshots", "vm_screen"];
/// `hub_vm.KEYS`: клавиши vm_input.
const VM_KEYS: [&str; 13] = [
    "Enter",
    "Tab",
    "Escape",
    "Backspace",
    "Space",
    "ArrowUp",
    "ArrowDown",
    "ArrowLeft",
    "ArrowRight",
    "Delete",
    "Ctrl",
    "Alt",
    "Shift",
];

/// `workshop.guest_mcp.TITLES`.
pub const WORKSHOP: [(&str, &str); 14] = [
    ("list_windows", "Список окон"),
    ("launch", "Открыть программу"),
    ("screenshot", "Снимок экрана"),
    ("click", "Нажать мышью"),
    ("type", "Ввести текст"),
    ("key", "Нажать клавиши"),
    ("radio_install", "Установить отдельный набор радио"),
    ("radio_start", "Открыть веб-приёмник"),
    ("radio_stop", "Остановить веб-приёмник"),
    ("radio_status", "Состояние радио в Мастерской"),
    ("code_install", "Установить редактор"),
    ("code_start", "Запустить редактор"),
    ("code_stop", "Остановить редактор"),
    ("code_status", "Состояние редактора"),
];

/// `hub_maps.TITLES`.
pub const MAPS: [(&str, &str); 4] = [
    (
        "route",
        "Маршрут авто, пешком или на велосипеде; показать человеку",
    ),
    ("measure", "Измерить расстояние и площадь"),
    ("search", "Поиск населённого пункта по названию"),
    ("show", "Показать GeoJSON на карте человека"),
];

/// `hub_radio.TITLES`.
pub const RADIO: [(&str, &str); 6] = [
    ("receivers", "Найти приёмники"),
    ("scan", "Обзор диапазона"),
    ("active", "Активные частоты обзора"),
    ("events_433", "Последние события датчиков 433 МГц"),
    ("traffic", "Самолёты и суда"),
    ("match_radiopulse", "Сопоставить частоты с журналом РадиоПульса"),
];

/// `hub_graphics.TITLES`.
pub const GRAPHICS: [(&str, &str); 3] = [
    ("render", "Создать PNG из описания 3D-сцены"),
    ("diagram", "Создать схему из XML или узлов и стрелок"),
    ("show", "Показать свою схему человеку во вкладке «Графика»"),
];

/// `hub_net.TITLES`.
pub const NET: [(&str, &str); 6] = [
    ("trace", "Маршрут до хоста или узла"),
    ("speed", "Скорость до узла туда и обратно"),
    ("capture_summary", "Сводка своего захвата"),
    ("analyze", "Разобрать свой файл пакетов"),
    ("scan", "Проверить порты своей частной сети"),
    ("explain", "Объяснить тормоза канала"),
];
/// `hub_net.READ_ACTIONS`.
pub const NET_READ: [&str; 3] = ["status", "result", "capture_summary"];

/// `hub_knowledge.TITLES['knowledge']`.
pub const KNOWLEDGE: [(&str, &str); 3] = [
    ("search", "Поиск по знаниям"),
    ("status", "Состояние индекса"),
    ("reindex", "Переиндексировать разрешённые папки"),
];
/// `hub_knowledge.TITLES['git']`.
pub const GIT: [(&str, &str); 4] = [
    ("list_repos", "Список репозиториев"),
    ("issues", "Задачи репозитория"),
    ("create_issue", "Создать задачу"),
    ("open_pr", "Открыть запрос на слияние"),
];

pub fn title(titles: &[(&'static str, &'static str)], name: &str) -> Option<&'static str> {
    titles.iter().find(|(k, _)| *k == name).map(|(_, t)| *t)
}

// ---- схемы ------------------------------------------------------------------------------------------------------

fn schema(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

/// `hub_vm.tool_schema(action)`.
pub fn vm_schema(action: &str) -> Value {
    let mut props = Map::new();
    let mut required: Vec<&str> = vec![];
    if action != "vm_list" {
        props.insert("id".into(), json!({"type": "string"}));
        required.push("id");
    }
    match action {
        "vm_poweroff" => {
            props.insert("force".into(), json!({"type": "boolean"}));
        }
        "vm_snapshot_take" => {
            props.insert("name".into(), json!({"type": "string", "maxLength": 120}));
            required.push("name");
        }
        "vm_snapshot_restore" | "vm_snapshot_delete" => {
            props.insert("snapshot".into(), json!({"type": "string"}));
            required.push("snapshot");
        }
        "vm_input" => {
            props.insert("text".into(), json!({"type": "string", "maxLength": 4096}));
            props.insert(
                "keys".into(),
                json!({"type": "array", "maxItems": 8, "items": {"type": "string", "enum": VM_KEYS}}),
            );
        }
        "vm_exec" => {
            props.insert("exe".into(), json!({"type": "string"}));
            props.insert("username".into(), json!({"type": "string"}));
            props.insert(
                "args".into(),
                json!({"type": "array", "items": {"type": "string"}, "maxItems": 64}),
            );
            props.insert(
                "timeout".into(),
                json!({"type": "integer", "minimum": 1, "maximum": 30}),
            );
            required.extend(["exe", "username"]);
        }
        _ => {}
    }
    schema(Value::Object(props), &required)
}

/// `hub_maps.tool_schema(name)`.
pub fn maps_schema(name: &str) -> Value {
    let coord = json!({"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 3});
    match name {
        "route" => schema(
            json!({"from": coord, "to": coord, "profile": {"type": "string", "enum": ["car", "foot", "bike"]}}),
            &["from", "to"],
        ),
        "measure" => schema(
            json!({"points": {"type": "array", "items": coord, "minItems": 2, "maxItems": 20000}}),
            &["points"],
        ),
        "search" => schema(
            json!({"name": {"type": "string", "minLength": 1, "maxLength": 120}}),
            &["name"],
        ),
        _ => schema(json!({"geojson": {"type": "object"}}), &["geojson"]),
    }
}

/// `hub_radio.tool_schema(name)`.
pub fn radio_schema(name: &str) -> Value {
    match name {
        "scan" => schema(
            json!({"receiver": {"type": "string", "maxLength": 150}, "range": {"type": "object"}}),
            &["receiver", "range"],
        ),
        "active" | "match_radiopulse" => schema(
            json!({"scan_id": {"type": "string", "maxLength": 64}}),
            &["scan_id"],
        ),
        "events_433" => schema(
            json!({"limit": {"type": "integer", "minimum": 1, "maximum": 500}}),
            &[],
        ),
        "traffic" => schema(
            json!({"kind": {"type": "string", "enum": ["all", "aircraft", "ships"]}}),
            &[],
        ),
        _ => schema(json!({}), &[]),
    }
}

/// `hub_graphics.tool_schema(name)`.
pub fn graphics_schema(name: &str) -> Value {
    match name {
        "render" => schema(
            json!({"scene_json": {"type": "object"}}),
            &["scene_json"],
        ),
        "diagram" => schema(
            json!({"text": {"type": "string", "maxLength": crate::graphics::MAX_XML},
                "title": {"type": "string", "maxLength": 200}}),
            &["text"],
        ),
        _ => schema(
            json!({"diagram_id": {"type": "string", "maxLength": 32}}),
            &["diagram_id"],
        ),
    }
}

/// `hub_net.tool_schema(action)`.
pub fn net_schema(action: &str) -> Value {
    let key = match action {
        "trace" => "target",
        "speed" | "explain" => "node",
        "capture_summary" => "id",
        "analyze" => "pcap_id",
        _ => "range",
    };
    let mut props = Map::new();
    props.insert(
        key.into(),
        json!({"type": "string", "minLength": 1, "maxLength": 253}),
    );
    if action == "scan" {
        props.insert(
            "ports".into(),
            json!({"type": "array", "items": {"type": "integer", "minimum": 1, "maximum": 65535}, "maxItems": 1024, "minItems": 1}),
        );
    }
    if action == "explain" {
        props.insert(
            "pcap_id".into(),
            json!({"type": "string", "maxLength": 64}),
        );
    }
    schema(Value::Object(props), &[key])
}

/// `hub_knowledge.tool_schema(program, name)`.
pub fn code_schema(program: &str, name: &str) -> Value {
    let mut props = Map::new();
    let mut required: Vec<&str> = vec![];
    if name == "search" {
        props.insert(
            "query".into(),
            json!({"type": "string", "minLength": 1, "maxLength": 500}),
        );
        props.insert(
            "k".into(),
            json!({"type": "integer", "minimum": 1, "maximum": 20}),
        );
        props.insert("docs_only".into(), json!({"type": "boolean"}));
        required.push("query");
    }
    if program == "git" && name != "list_repos" {
        props = Map::new();
        for p in ["owner", "repo"] {
            props.insert(
                p.into(),
                json!({"type": "string", "minLength": 1, "maxLength": 100}),
            );
        }
        required = vec!["owner", "repo"];
        if matches!(name, "create_issue" | "open_pr") {
            props.insert(
                "title".into(),
                json!({"type": "string", "minLength": 1, "maxLength": 200}),
            );
            props.insert(
                "body".into(),
                json!({"type": "string", "maxLength": 10000}),
            );
            required.push("title");
        }
        if name == "open_pr" {
            for p in ["head", "base"] {
                props.insert(
                    p.into(),
                    json!({"type": "string", "minLength": 1, "maxLength": 200}),
                );
            }
            required.extend(["head", "base"]);
        }
    }
    schema(Value::Object(props), &required)
}

// ---- проверки apps_mcp --------------------------------------------------------------------------------------------

/// Сравнение `==` Python для значений JSON: числа по величине, True равно 1.
fn py_eq(a: &Value, b: &Value) -> bool {
    let num = |v: &Value| match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    match (num(a), num(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

fn int_of(v: &Value) -> Option<i128> {
    v.as_i64()
        .map(i128::from)
        .or_else(|| v.as_u64().map(i128::from))
}

/// `check_args(spec, args)`: типы и пределы аргументов до выполнения.
pub fn check_args(spec: &Value, args: &Map<String, Value>) -> R<()> {
    let empty = vec![];
    let required = spec["required"].as_array().unwrap_or(&empty);
    for (key, value) in args {
        let prop = &spec["properties"][key];
        let kind = prop.get("type").and_then(Value::as_str);
        if value.is_null() {
            if required.iter().any(|r| r == key) {
                return Err(app_error(format!("{key}: нужен параметр")));
            }
            continue;
        }
        match kind {
            Some("string") => {
                let Some(s) = value.as_str() else {
                    return Err(app_error(format!("{key}: нужна строка")));
                };
                if let Some(max) = prop.get("maxLength").and_then(Value::as_u64) {
                    if s.chars().count() as u64 > max {
                        return Err(app_error(format!("{key}: не длиннее {max} символов")));
                    }
                }
            }
            Some("integer") if !(value.is_i64() || value.is_u64()) => {
                return Err(app_error(format!("{key}: нужно целое число")));
            }
            Some("object") if !value.is_object() => {
                return Err(app_error(format!("{key}: нужен объект")));
            }
            _ => {}
        }
        if kind == Some("integer") {
            let n = int_of(value).unwrap_or(0);
            if let Some(min) = prop.get("minimum").and_then(int_of) {
                if n < min {
                    return Err(app_error(format!("{key}: не меньше {min}")));
                }
            }
            if let Some(max) = prop.get("maximum").and_then(int_of) {
                if n > max {
                    return Err(app_error(format!("{key}: не больше {max}")));
                }
            }
        }
        if let Some(allowed) = prop.get("enum").and_then(Value::as_array) {
            if !allowed.iter().any(|x| py_eq(x, value)) {
                let list: Vec<String> = allowed.iter().map(crate::util::py_str).collect();
                return Err(app_error(format!("{key}: одно из {}", list.join(", "))));
            }
        }
    }
    Ok(())
}

/// `args = values.get("args", {})`: не объект или ключи не по схеме — отказ с текстом программы.
fn args_by_schema(values: &Value, spec: &Value, mismatch: &str) -> R<Map<String, Value>> {
    let args = match values.get("args") {
        None => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(app_error(mismatch)),
    };
    let props = spec["properties"].as_object().cloned().unwrap_or_default();
    let empty = vec![];
    let required = spec["required"].as_array().unwrap_or(&empty);
    if args.keys().any(|k| !props.contains_key(k))
        || required
            .iter()
            .any(|r| !args.contains_key(r.as_str().unwrap_or("")))
    {
        return Err(app_error(mismatch));
    }
    check_args(spec, &args)?;
    Ok(args)
}

/// Имя действия из перечня программы.
fn action_name(
    values: &Value,
    titles: &[(&'static str, &'static str)],
    refused: &str,
) -> R<&'static str> {
    values
        .get("name")
        .and_then(Value::as_str)
        .and_then(|n| titles.iter().find(|(k, _)| *k == n).map(|(k, _)| *k))
        .ok_or_else(|| app_error(refused))
}

/// `Apps.machines(values)` при `call`: (действие, аргументы).
pub fn machines(values: &Value) -> R<(&'static str, Map<String, Value>)> {
    let name = action_name(values, &VM, "Выберите действие машин из find")?;
    let args = args_by_schema(
        values,
        &vm_schema(name),
        "Параметры действия машины не совпадают со схемой describe",
    )?;
    Ok((name, args))
}

/// `Apps.workshop(values)` при `call`: проверка `guest_mcp.validate`.
pub fn workshop(values: &Value) -> R<(&'static str, Map<String, Value>)> {
    let name = action_name(values, &WORKSHOP, "Выберите действие мастерской из find")?;
    let empty = json!({});
    let body = values.get("args").unwrap_or(&empty);
    crate::toolbox::vm::workshop::guest_validate(&json!(name), body).map_err(app_error)?;
    Ok((name, body.as_object().cloned().unwrap_or_default()))
}

/// `Apps.maps(values)` при `call`.
pub fn maps(values: &Value) -> R<(&'static str, Map<String, Value>)> {
    let name = action_name(values, &MAPS, "Выберите действие карт из find")?;
    let args = args_by_schema(
        values,
        &maps_schema(name),
        "Параметры карты не совпадают со схемой describe",
    )?;
    Ok((name, args))
}

/// `Apps.radio(values)` при `call`: у обзора — ещё `hub_radio.scan_range`.
pub fn radio(values: &Value) -> R<(&'static str, Map<String, Value>)> {
    let name = action_name(values, &RADIO, "Выберите действие радио из find")?;
    let args = args_by_schema(
        values,
        &radio_schema(name),
        "Параметры радио не совпадают со схемой describe",
    )?;
    if name == "scan" {
        crate::radio::run::scan_range(args.get("range"))
            .map_err(|e| Fail::prog(e.kind(), radio_text(&e)))?;
    }
    Ok((name, args))
}

/// Текст отказа радио, если у его класса он есть.
pub fn radio_text(e: &crate::radio::run::RadioErr) -> Option<String> {
    use crate::radio::run::RadioErr;
    match e {
        RadioErr::Other(_) => None,
        other => Some(other.message()),
    }
}

/// `Apps.graphics(values)` при `call`: сцена и схема проверяются до карточки.
pub fn graphics(values: &Value) -> R<(&'static str, Map<String, Value>)> {
    let name = action_name(values, &GRAPHICS, "Выберите действие графики из find")?;
    let body = args_by_schema(
        values,
        &graphics_schema(name),
        "Параметры графики не совпадают со схемой describe",
    )?;
    let checked = match name {
        "render" => crate::graphics_scene::scene_json(&body["scene_json"]).map(|_| ()),
        "diagram" => crate::graphics_xml::diagram_xml(&body["text"]).map(|_| ()),
        _ => Ok(()),
    };
    checked.map_err(|e| Fail::prog(e.kind, e.shown.then_some(e.msg)))?;
    Ok((name, body))
}

/// `Apps.net(values)` при `call`: обзор — только частная сеть (`hub_net.scan_spec`).
pub fn net(values: &Value) -> R<(&'static str, Map<String, Value>)> {
    let name = action_name(values, &NET, "Выберите действие сети из find")?;
    let body = args_by_schema(
        values,
        &net_schema(name),
        "Параметры сети не совпадают со схемой describe",
    )?;
    if name == "scan" {
        crate::hub_net::scan_confirm(body.get("range"), body.get("ports"))
            .map_err(|m| Fail::prog("NetError", Some(m)))?;
    }
    Ok((name, body))
}

/// `Apps.code_program(program, values)` при `call`: ещё логические значения и непустые строки.
pub fn code_program(program: &str, values: &Value) -> R<(&'static str, Map<String, Value>)> {
    let titles: &[(&str, &str)] = if program == "git" { &GIT } else { &KNOWLEDGE };
    let name = action_name(values, titles, "Выберите действие из find")?;
    let spec = code_schema(program, name);
    let body = args_by_schema(values, &spec, "Параметры не совпадают со схемой describe")?;
    for (key, value) in &body {
        let prop = &spec["properties"][key];
        let kind = prop.get("type").and_then(Value::as_str);
        if kind == Some("boolean") && !value.is_boolean() {
            return Err(app_error(format!(
                "Укажите логическое значение параметра: {key}"
            )));
        }
        if kind == Some("string") {
            let min = crate::util::truthy(prop.get("minLength"));
            match value {
                // `not None and minLength or '\0' in None`: без minLength — TypeError
                Value::Null if !min => return Err(Fail::crash("TypeError")),
                Value::Null => {}
                Value::String(s) if !(s.is_empty() && min) && !s.contains('\0') => continue,
                _ => {}
            }
            return Err(app_error(format!("Укажите непустой текст параметра: {key}")));
        }
    }
    Ok((name, body))
}

// ---- ответ -------------------------------------------------------------------------------------------------------

/// `MAX_ANSWER`: предел ответа инструмента; длинное — страницами через offset.
pub const MAX_ANSWER: usize = 5500;

/// `paged(text, offset)`: не длиннее MAX_ANSWER символов, продолжение — повтор вызова с offset.
pub fn paged(text: &str, offset: Option<&Value>) -> String {
    let off = match offset {
        Some(Value::Bool(true)) => 1,
        Some(v) => crate::util::as_int(Some(v))
            .filter(|n| *n > 0)
            .map_or(0, |n| n as usize),
        None => 0,
    };
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    if off > 0 && off >= len {
        return format!("Конец ответа: всего {len} символов.");
    }
    if len - off <= MAX_ANSWER {
        return chars[off..].iter().collect();
    }
    let room = MAX_ANSWER - 200;
    format!(
        "{}\n\n…ещё {} символов: повторите тот же вызов с offset={}",
        chars[off..off + room].iter().collect::<String>(),
        len - off - room,
        off + room
    )
}

/// `json.dumps(value, ensure_ascii=False)`.
pub fn dumps(v: &Value) -> String {
    bf_proto::pyjson::to_string(v).unwrap_or_default()
}

/// `json.dumps(value, ensure_ascii=False, indent=2)` — текст карточки.
pub fn shown(v: &Value) -> String {
    bf_proto::pyjson::to_string_indent(v, 2).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(r: R<(&'static str, Map<String, Value>)>) -> (String, &'static str) {
        let f = r.unwrap_err();
        (f.text.unwrap_or_default(), f.class)
    }

    #[test]
    fn machines_schema_and_types() {
        let (n, a) = machines(&json!({"action": "call", "name": "vm_list"})).unwrap();
        assert_eq!((n, a.len()), ("vm_list", 0));
        assert_eq!(
            err(machines(&json!({"name": "vm_nope"}))).0,
            "Выберите действие машин из find"
        );
        let mismatch = "Параметры действия машины не совпадают со схемой describe";
        assert_eq!(
            err(machines(&json!({"name": "vm_start", "args": {"id": "x", "y": 1}}))).0,
            mismatch
        );
        assert_eq!(err(machines(&json!({"name": "vm_start", "args": {}}))).0, mismatch);
        assert_eq!(err(machines(&json!({"name": "vm_list", "args": null}))).0, mismatch);
        assert_eq!(
            err(machines(&json!({"name": "vm_exec", "args": {"id": "x", "exe": "e", "username": "u", "timeout": "5"}}))),
            ("timeout: нужно целое число".into(), "AppError")
        );
        assert_eq!(
            err(machines(&json!({"name": "vm_exec", "args": {"id": "x", "exe": "e", "username": "u", "timeout": 31}}))).0,
            "timeout: не больше 30"
        );
        assert_eq!(
            err(machines(&json!({"name": "vm_exec", "args": {"id": null, "exe": "e", "username": "u"}}))).0,
            "id: нужен параметр"
        );
        assert_eq!(
            err(machines(&json!({"name": "vm_snapshot_take", "args": {"id": "x", "name": "я".repeat(121)}}))).0,
            "name: не длиннее 120 символов"
        );
        // тип boolean и массивы check_args не проверяет: это делает сама программа
        assert!(machines(&json!({"name": "vm_poweroff", "args": {"id": "x", "force": "да"}})).is_ok());
    }

    #[test]
    fn enums_workshop_and_code() {
        assert_eq!(
            err(maps(&json!({"name": "route", "args": {"from": [1, 2], "to": [1, 2], "profile": "boat"}}))).0,
            "profile: одно из car, foot, bike"
        );
        assert_eq!(
            err(workshop(&json!({"name": "key", "args": {"key": "ctrl+zz"}}))).0,
            "Неподдерживаемое сочетание клавиш"
        );
        assert_eq!(
            err(workshop(&json!({"name": "list_windows", "args": []}))).0,
            "Неизвестное действие или неверные параметры"
        );
        assert_eq!(
            err(code_program("knowledge", &json!({"name": "search", "args": {"query": "a", "docs_only": "yes"}}))).0,
            "Укажите логическое значение параметра: docs_only"
        );
        assert_eq!(
            err(code_program("git", &json!({"name": "issues", "args": {"owner": "", "repo": "b"}}))).0,
            "Укажите непустой текст параметра: owner"
        );
        let crash = code_program(
            "git",
            &json!({"name": "create_issue", "args": {"owner": "a", "repo": "b", "title": "t", "body": null}}),
        )
        .unwrap_err();
        assert!(crash.crash && crash.class == "TypeError");
        assert!(code_program("git", &json!({"name": "create_issue", "args": {"owner": "a", "repo": "b", "title": "t", "body": ""}})).is_ok());
        assert_eq!(
            err(code_program("git", &json!({"name": "search", "args": {}}))).0,
            "Выберите действие из find"
        );
    }

    #[test]
    fn program_checks_before_card() {
        let (t, c) = err(radio(&json!({"name": "scan", "args": {"receiver": "x", "range": {"start_hz": 1}}})));
        assert_eq!(c, "RadioError");
        assert!(t.starts_with("Начало, Гц: укажите число от 24000000"), "{t}");
        let (t, c) = err(net(&json!({"name": "scan", "args": {"range": "8.8.8.0/24"}})));
        assert_eq!(c, "NetError");
        assert!(t.starts_with("Публичные адреса запрещены"), "{t}");
        let (_, c) = err(graphics(&json!({"name": "render", "args": {"scene_json": {"objects": []}}})));
        assert_eq!(c, "GraphicsError");
    }

    #[test]
    fn paging() {
        assert_eq!(paged("abc", None), "abc");
        assert_eq!(paged("abc", Some(&json!(1))), "bc");
        assert_eq!(paged("abc", Some(&json!(3))), "Конец ответа: всего 3 символов.");
        assert_eq!(paged("abc", Some(&json!(true))), "bc");
        assert_eq!(paged("abc", Some(&json!(-2))), "abc");
        let long = "я".repeat(6000);
        let p = paged(&long, None);
        assert!(p.starts_with(&"я".repeat(5300)));
        assert!(p.ends_with("\n\n…ещё 700 символов: повторите тот же вызов с offset=5300"));
    }

    #[test]
    fn card_text_like_python() {
        assert_eq!(shown(&json!({})), "{}");
        assert_eq!(
            shown(&json!({"id": "x", "keys": ["Enter"]})),
            "{\n  \"id\": \"x\",\n  \"keys\": [\n    \"Enter\"\n  ]\n}"
        );
    }
}
