//! Конструктор функций (hub_builder.py `Builder` + hub_parts/29_builder.py `r_builder`) на bf-db.
//!
//! Черновики приложений владельца, неизменяемые опубликованные версии и исполнение графа шагов с записью
//! хода. Повтор запуска с тем же `request_key` возвращает прежнее состояние, а не исполняет граф снова.
//! Файл: `data/builder.redb` (прежний Python — `data/builder.sqlite3`).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use bf_db::{Db, DbError, Read, Tx};
use serde_json::{json, Map, Value};

use crate::api::Ctx;
use crate::app::{is_admin_role, App};
use crate::http::Resp;
use crate::util::{truthy, uuid_hex};
use crate::work::{insert_row, k2, open_section, parse, sv};

type InvokeFn<'a> = dyn FnMut(&str, &Map<String, Value>, &str) -> Result<Value, Invoke> + 'a;

#[derive(Debug)]
pub struct BuilderError(pub u16, pub String);

type R<T> = Result<T, BuilderError>;

impl From<DbError> for BuilderError {
    fn from(e: DbError) -> Self {
        BuilderError(500, format!("storage: {e}"))
    }
}

fn req(ok: bool, m: &str) -> R<()> {
    if ok {
        Ok(())
    } else {
        Err(BuilderError(400, m.into()))
    }
}

fn req_st(ok: bool, m: &str, st: u16) -> R<()> {
    if ok {
        Ok(())
    } else {
        Err(BuilderError(st, m.into()))
    }
}

fn op(id: &str, label: &str, params: &[(&str, &str, bool)]) -> Value {
    json!({"id": id, "label": label, "params": params.iter().map(|(k, n, r)| json!({"key": k, "label": n, "required": r})).collect::<Vec<_>>()})
}

pub fn operations() -> Value {
    json!([
        op("value", "Значение", &[("value", "Значение", true)]),
        op(
            "join",
            "Объединить",
            &[
                ("first", "Первое", true),
                ("second", "Второе", true),
                ("separator", "Разделитель", false)
            ]
        ),
        op(
            "equals",
            "Сравнить",
            &[("first", "Первое", true), ("second", "Второе", true)]
        ),
        op(
            "choose",
            "Выбрать",
            &[
                ("condition", "Условие", true),
                ("yes", "Если да", true),
                ("no", "Если нет", true)
            ]
        ),
        op(
            "search",
            "Найти фрагменты",
            &[("documents", "Документы", true), ("query", "Запрос", true)]
        ),
        op(
            "aggregate",
            "Агрегировать",
            &[
                ("data", "Данные", true),
                ("column", "Столбец", false),
                ("group", "Группа", false),
                ("metric", "Метрика", false),
                ("format", "Формат", false),
                ("filters", "Фильтры", false)
            ]
        ),
        op(
            "work_task",
            "Создать задачу",
            &[
                ("title", "Название", true),
                ("prompt", "Задание", true),
                ("node", "Узел", true)
            ]
        ),
        op(
            "work_run",
            "Запустить задачу",
            &[("task", "Задача", true), ("revision", "Версия", true)]
        ),
        op("nodes", "Список узлов", &[]),
        op("node_add", "Добавить узел", &[]),
        op("enroll_node", "Подключить узел", &[]),
    ])
}

/// op -> (параметр -> обязателен), в порядке объявления.
fn params() -> &'static HashMap<String, Vec<(String, bool)>> {
    static P: OnceLock<HashMap<String, Vec<(String, bool)>>> = OnceLock::new();
    P.get_or_init(|| {
        operations()
            .as_array()
            .unwrap()
            .iter()
            .map(|o| {
                (
                    sv(o, "id").to_string(),
                    o["params"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|p| (sv(p, "key").to_string(), p["required"] == json!(true)))
                        .collect(),
                )
            })
            .collect()
    })
}

fn required(op: &str, key: &str) -> bool {
    params()
        .get(op)
        .and_then(|p| p.iter().find(|(k, _)| k == key))
        .is_some_and(|(_, r)| *r)
}

fn identifier(v: Option<&Value>) -> R<String> {
    match v {
        Some(Value::String(s))
            if (1..=96).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') =>
        {
            Ok(s.clone())
        }
        _ => Err(BuilderError(400, "Некорректный идентификатор".into())),
    }
}

fn encoded(v: &Value, limit: usize) -> R<String> {
    let data = crate::work::compact(v);
    req_st(
        data.len() <= limit,
        "Превышен размер данных конструктора",
        413,
    )?;
    Ok(data)
}

fn number(v: &Value) -> bool {
    v.is_number()
}

fn title(v: Option<&Value>) -> R<()> {
    req(
        matches!(v, Some(Value::String(s)) if !s.trim().is_empty() && s.chars().count() <= 200),
        "Требуется короткое название",
    )
}

fn items(v: Option<&Value>, limit: usize) -> R<Vec<Value>> {
    let Some(list) = v.and_then(Value::as_array) else {
        return Err(BuilderError(400, "Требуется список".into()));
    };
    req_st(list.len() <= limit, "Слишком много элементов", 413)?;
    req(
        list.iter().all(Value::is_object),
        "Требуются объекты в списке",
    )?;
    Ok(list.clone())
}

/// Строки по id в порядке списка.
fn indexed(v: Option<&Value>, limit: usize) -> R<Vec<(String, Value)>> {
    let rows = items(v, limit)?;
    let mut out: Vec<(String, Value)> = vec![];
    for r in rows {
        let id = identifier(r.get("id"))?;
        if let Some(e) = out.iter_mut().find(|(k, _)| *k == id) {
            e.1 = r;
        } else {
            out.push((id, r));
        }
    }
    req(
        out.len() == v.and_then(Value::as_array).map_or(0, Vec::len),
        "Повторяется идентификатор",
    )?;
    Ok(out)
}

fn get<'a>(list: &'a [(String, Value)], k: &str) -> Option<&'a Value> {
    list.iter().find(|(id, _)| id == k).map(|(_, v)| v)
}

fn args_of(node: &Value) -> Map<String, Value> {
    node.get("args")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

type Plan = (Vec<Value>, HashSet<String>);

fn plan(graph: &Value) -> R<Plan> {
    let nodes = indexed(graph.get("nodes"), 64)?;
    let output = identifier(graph.get("output"))?;
    req(get(&nodes, &output).is_some(), "Нет выходного шага")?;
    let mut deps: HashMap<String, Vec<String>> = HashMap::new();
    let mut fields = HashSet::new();
    for (key, node) in &nodes {
        let op = node.get("op").and_then(Value::as_str).unwrap_or("");
        let args = node.get("args").cloned().unwrap_or(json!({}));
        req(
            params().contains_key(op) && args.is_object(),
            "Неизвестная операция или параметры",
        )?;
        let ps = &params()[op];
        let am = args.as_object().unwrap();
        req(
            am.keys().all(|k| ps.iter().any(|(p, _)| p == k))
                && ps.iter().all(|(k, r)| !*r || am.contains_key(k)),
            "Проверьте параметры операции",
        )?;
        let d = deps.entry(key.clone()).or_default();
        for r in am.values() {
            let Some(rm) = r.as_object() else {
                return Err(BuilderError(400, "Неверный источник значения".into()));
            };
            let ks: HashSet<&str> = rm.keys().map(String::as_str).collect();
            if ks == HashSet::from(["value"]) {
                continue;
            }
            if ks == HashSet::from(["field"]) {
                fields.insert(identifier(rm.get("field"))?);
                continue;
            }
            req(
                ks == HashSet::from(["node"]) || ks == HashSet::from(["node", "path"]),
                "Неверная ссылка шага",
            )?;
            let dep = identifier(rm.get("node"))?;
            let empty = json!([]);
            let path = rm.get("path").unwrap_or(&empty);
            req(
                get(&nodes, &dep).is_some()
                    && path.as_array().is_some_and(|p| {
                        p.len() <= 16
                            && p.iter().all(|x| {
                                x.as_str()
                                    .is_some_and(|s| (1..=128).contains(&s.chars().count()))
                            })
                    }),
                "Неверная ссылка или путь",
            )?;
            d.push(dep);
        }
    }
    let mut order = vec![];
    let mut seen = HashSet::new();
    let mut visiting = HashSet::new();
    fn visit(
        key: &str,
        nodes: &[(String, Value)],
        deps: &HashMap<String, Vec<String>>,
        order: &mut Vec<Value>,
        seen: &mut HashSet<String>,
        visiting: &mut HashSet<String>,
    ) -> R<()> {
        req(!visiting.contains(key), "Цикл в графе")?;
        if seen.contains(key) {
            return Ok(());
        }
        visiting.insert(key.to_string());
        for d in deps.get(key).into_iter().flatten() {
            visit(d, nodes, deps, order, seen, visiting)?;
        }
        visiting.remove(key);
        seen.insert(key.to_string());
        order.push(get(nodes, key).cloned().unwrap_or(Value::Null));
        Ok(())
    }
    visit(&output, &nodes, &deps, &mut order, &mut seen, &mut visiting)?;
    req(
        seen.len() == nodes.len(),
        "Есть шаги без связи с выходом графа",
    )?;
    Ok((order, fields))
}

fn types_for(op: &str, key: &str) -> Option<&'static [&'static str]> {
    Some(match (op, key) {
        ("choose", "condition") => &["boolean"],
        ("search", "query") => &["text"],
        ("search", "documents") => &["text", "array"],
        ("aggregate", "data" | "group" | "filters") => &["text", "array"],
        ("aggregate", "column" | "metric" | "format") => &["text"],
        ("work_task", "title" | "prompt" | "node") => &["text"],
        ("work_run", "task") => &["object", "text"],
        ("work_run", "revision") => &["number"],
        _ => return None,
    })
}

fn output_type(op: &str) -> Option<&'static str> {
    Some(match op {
        "equals" => "boolean",
        "join" => "text",
        "aggregate" | "search" | "node_add" | "enroll_node" | "work_task" | "work_run" => "object",
        "nodes" => "array",
        _ => return None,
    })
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
        Value::String(_) => "text",
    }
}

fn check_arg_type(op: &str, key: &str, k: Option<&str>) -> R<()> {
    let expected = types_for(op, key);
    req(
        match k {
            None => true,
            Some(k) => {
                expected.is_none_or(|e| e.contains(&k)) || (k == "null" && !required(op, key))
            }
        },
        &format!("Неверный тип параметра {op}.{key}"),
    )
}

fn check_types(plan: &[Value], fields: &[(String, Value)]) -> R<()> {
    let mut outputs: HashMap<String, Option<String>> = HashMap::new();
    for node in plan {
        let op = sv(node, "op");
        let mut types: HashMap<String, Option<String>> = HashMap::new();
        for (key, r) in args_of(node) {
            let k: Option<String> = if let Some(v) = r.get("value") {
                Some(kind(v).into())
            } else if let Some(f) = r.get("field") {
                let t = get(fields, f.as_str().unwrap_or(""))
                    .map(|f| sv(f, "type").to_string())
                    .unwrap_or_default();
                Some(if t == "multiline" { "text".into() } else { t })
            } else {
                let k = outputs.get(sv(&r, "node")).cloned().flatten();
                if r.get("path").is_some_and(|p| truthy(Some(p))) {
                    req(
                        k.as_deref().is_none_or(|k| k == "object"),
                        "Путь требует объект в результате шага",
                    )?;
                    None
                } else {
                    k
                }
            };
            check_arg_type(op, &key, k.as_deref())?;
            types.insert(key, k);
        }
        let mut out = output_type(op).map(String::from);
        if op == "value" {
            out = types.get("value").cloned().flatten();
        } else if op == "choose" && types.get("yes") == types.get("no") {
            out = types.get("yes").cloned().flatten();
        }
        outputs.insert(sv(node, "id").to_string(), out);
    }
    Ok(())
}

type Validated = (
    Vec<(String, Value)>,
    Vec<(String, Value)>,
    HashMap<String, Plan>,
);

fn validate(spec: &Value) -> R<Validated> {
    req(spec.is_object(), "Требуется приложение")?;
    title(spec.get("title"))?;
    let pages = indexed(spec.get("pages"), 32)?;
    let graphs = indexed(spec.get("graphs"), 32)?;
    req(
        !pages.is_empty() && !graphs.is_empty(),
        "Требуется страница и граф",
    )?;
    let mut plans = HashMap::new();
    for (key, g) in &graphs {
        title(g.get("title"))?;
        plans.insert(key.clone(), plan(g)?);
    }
    let mut used = HashSet::new();
    for (_, page) in &pages {
        title(page.get("title"))?;
        let fields = indexed(page.get("fields"), 64)?;
        for (_, f) in &fields {
            title(f.get("label"))?;
            req(
                ["text", "multiline", "number", "boolean"].contains(&sv(f, "type"))
                    && f.get("required").is_none_or(Value::is_boolean),
                "Неверный тип поля",
            )?;
        }
        for b in items(page.get("buttons"), 32)? {
            title(b.get("label"))?;
            let g = identifier(b.get("graph"))?;
            req(
                plans
                    .get(&g)
                    .is_some_and(|p| p.1.iter().all(|f| get(&fields, f).is_some())),
                "Неверная ссылка кнопки или поля",
            )?;
            check_types(&plans[&g].0, &fields)?;
            used.insert(g);
        }
    }
    req(
        used.len() == graphs.len() && graphs.iter().all(|(k, _)| used.contains(k)),
        "Граф должен быть связан со страницей",
    )?;
    Ok((pages, graphs, plans))
}

fn check_inputs(page: &Value, inputs: &Value) -> R<()> {
    let Some(inp) = inputs.as_object() else {
        return Err(BuilderError(400, "Требуются поля запуска".into()));
    };
    let fields: Vec<Value> = page
        .get("fields")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    req(
        inp.keys().all(|k| fields.iter().any(|f| sv(f, "id") == k)),
        "Неизвестное поле",
    )?;
    let mut seen = HashSet::new();
    for f in fields.iter().rev() {
        let key = sv(f, "id");
        if !seen.insert(key.to_string()) {
            continue;
        }
        let reqd = f.get("required") == Some(&json!(true));
        let v = match inp.get(key) {
            None | Some(Value::Null) => {
                req(!reqd, &format!("Требуется поле {key}"))?;
                continue;
            }
            Some(v) => v,
        };
        let valid = match sv(f, "type") {
            "number" => number(v),
            "boolean" => v.is_boolean(),
            _ => v.as_str().is_some_and(|s| !reqd || !s.trim().is_empty()),
        };
        req(valid, &format!("Неверное значение поля {key}"))?;
    }
    Ok(())
}

fn resolve(r: &Value, inputs: &Value, results: &HashMap<String, Value>) -> R<Value> {
    if let Some(v) = r.get("value") {
        return Ok(v.clone());
    }
    if let Some(f) = r.get("field") {
        return Ok(inputs
            .get(f.as_str().unwrap_or(""))
            .cloned()
            .unwrap_or(Value::Null));
    }
    let mut value = results.get(sv(r, "node")).cloned().unwrap_or(Value::Null);
    for part in r
        .get("path")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let p = part.as_str().unwrap_or("");
        let next = value.get(p).filter(|_| value.is_object()).cloned();
        let Some(n) = next else {
            return Err(BuilderError(
                400,
                "В результате шага отсутствует поле".into(),
            ));
        };
        value = n;
    }
    Ok(value)
}

/// `uuid.uuid5(uuid.UUID(rid), name).hex`.
fn uuid5_hex(ns_hex: &str, name: &str) -> String {
    let mut data = hex::decode(ns_hex).unwrap_or_default();
    data.extend_from_slice(name.as_bytes());
    let d = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &data);
    let mut b = d.as_ref()[..16].to_vec();
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    hex::encode(b)
}

/// Процесс жив (`_alive`): чужой процесс хаба мог продолжать исполнение.
fn alive(pid: i64) -> bool {
    if cfg!(target_os = "linux") {
        return std::path::Path::new(&format!("/proc/{pid}")).exists();
    }
    if cfg!(windows) {
        return std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
            .unwrap_or(true);
    }
    true
}

fn session_id() -> &'static str {
    static S: OnceLock<String> = OnceLock::new();
    S.get_or_init(uuid_hex)
}

fn active_runs() -> &'static Mutex<HashSet<String>> {
    static A: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(HashSet::new()))
}

// ---- хранилище -----------------------------------------------------------------------------------------------------

pub struct Builder {
    db: Db,
}

const T_APPS: &str = "apps";
const T_VERSIONS: &str = "versions";
const T_RUNS: &str = "runs";

fn vkey(app: &str, rev: i64) -> String {
    k2(app, &bf_db::ikey(rev))
}

impl Builder {
    pub fn open(dir: &std::path::Path) -> Result<Builder, String> {
        let db = open_section(
            &dir.join("builder.redb"),
            &dir.join("builder.sqlite3"),
            |w, rows| {
                crate::work::import_rows(w, &rows, T_APPS, |v| sv(v, "id").into())?;
                crate::work::import_rows(w, &rows, T_VERSIONS, |v| {
                    vkey(
                        sv(v, "app"),
                        v.get("rev").and_then(Value::as_i64).unwrap_or(0),
                    )
                })?;
                crate::work::import_rows(w, &rows, T_RUNS, |v| sv(v, "id").into())
            },
        )?;
        Ok(Builder { db })
    }

    fn tx<T>(&self, f: impl FnOnce(&mut Tx<'_>) -> R<T>) -> R<T> {
        let mut err = None;
        let r = self.db.write(|w| match f(w) {
            Ok(v) => Ok(v),
            Err(e) => {
                err = Some(e);
                Err(DbError::msg("rollback"))
            }
        });
        r.map_err(|e| err.unwrap_or_else(|| e.into()))
    }

    fn view(w: &impl Read, owner: &str, aid: &str, draft: bool, can_edit: bool) -> R<Value> {
        let row = w.get(T_APPS, aid)?;
        let editable = row
            .as_ref()
            .is_some_and(|r| can_edit && sv(r, "owner") == owner);
        let rev = row.as_ref().and_then(|r| {
            if draft && editable {
                r.get("revision").and_then(Value::as_i64)
            } else {
                r.get("published").and_then(Value::as_i64)
            }
        });
        let Some(rev) = rev.filter(|r| *r != 0 && (!draft || editable)) else {
            return Err(BuilderError(404, "Приложение не найдено".into()));
        };
        let row = row.unwrap_or(Value::Null);
        let spec = w
            .get(T_VERSIONS, &vkey(aid, rev))?
            .map(|v| parse(v.get("spec")))
            .unwrap_or(Value::Null);
        let history: Vec<Value> = w
            .scan_prefix(T_VERSIONS, &format!("{aid}\u{1}"))?
            .into_iter()
            .filter(|(_, v)| v.get("published").is_some_and(|p| truthy(Some(p))))
            .map(|(_, v)| v["rev"].clone())
            .collect();
        Ok(
            json!({"id": aid, "title": spec.get("title").cloned().unwrap_or(Value::Null), "revision": rev,
            "published_revision": row.get("published").cloned().unwrap_or(Value::Null), "spec": spec,
            "history": history, "editable": editable}),
        )
    }

    pub fn list(&self, owner: &str, can_edit: bool) -> R<Vec<Value>> {
        self.db.read(|r| {
            let mut out = vec![];
            for (id, row) in r.scan(T_APPS)? {
                let mine = sv(&row, "owner") == owner;
                if row.get("published").is_none_or(Value::is_null) && !(mine && can_edit) {
                    continue;
                }
                match Self::view(r, owner, &id, can_edit && mine, can_edit) {
                    Ok(mut app) => {
                        let m = app.as_object_mut().unwrap();
                        m.shift_remove("spec");
                        m.shift_remove("history");
                        out.push(app);
                    }
                    Err(e) => return Ok(Err(e)),
                }
            }
            Ok(Ok(out))
        })?
    }

    pub fn get(&self, owner: &str, id: &str, draft: bool, can_edit: bool) -> R<Value> {
        let id = identifier(Some(&json!(id)))?;
        self.db
            .read(|r| Ok(Self::view(r, owner, &id, draft, can_edit)))?
    }

    pub fn edit(&self, owner: &str, body: &Value) -> R<Value> {
        req(body.is_object(), "Требуется объект")?;
        let action = body.get("action").and_then(Value::as_str).unwrap_or("");
        let gen = json!(uuid_hex());
        let aid = identifier(Some(body.get("id").unwrap_or(&gen)))?;
        let base = crate::work::py_int(body.get("base_revision"));
        req(
            ["save", "publish", "rollback"].contains(&action) && base.is_some_and(|b| b >= 0),
            "Неверная операция или версия",
        )?;
        let base = base.unwrap_or(0);
        self.tx(|w| {
            let row = w.get(T_APPS, &aid)?;
            req_st(
                row.as_ref().is_none_or(|r| sv(r, "owner") == owner),
                "Приложение не найдено",
                404,
            )?;
            req_st(
                row.as_ref()
                    .map_or(0, |r| r.get("revision").and_then(Value::as_i64).unwrap_or(0))
                    == base,
                "Версия изменилась",
                409,
            )?;
            let spec = if action == "rollback" {
                let target = crate::work::py_int(body.get("target_revision"));
                req(target.is_some_and(|t| t > 0), "Требуется опубликованная версия")?;
                let saved = w
                    .get(T_VERSIONS, &vkey(&aid, target.unwrap_or(0)))?
                    .filter(|v| v.get("published").is_some_and(|p| truthy(Some(p))));
                let Some(saved) = saved else {
                    return Err(BuilderError(404, "Версия не найдена".into()));
                };
                parse(saved.get("spec"))
            } else if let Some(s) = body.get("spec") {
                s.clone()
            } else {
                req(row.is_some() && action == "publish", "Требуется спецификация")?;
                Self::view(w, owner, &aid, true, true)?["spec"].clone()
            };
            let data = encoded(&spec, 262144)?;
            req(spec.is_object(), "Требуется объект приложения")?;
            title(spec.get("title"))?;
            let published = action != "save";
            if published {
                validate(&spec)?;
            }
            let revision = base + 1;
            let mut app = row.unwrap_or_else(|| json!({"id": aid, "owner": owner, "revision": revision, "published": null}));
            if app.get("_rowid").is_none() {
                insert_row(w, T_APPS, &aid, app.clone())?;
                app = w.get(T_APPS, &aid)?.unwrap_or(app);
            }
            app["revision"] = json!(revision);
            if published {
                app["published"] = json!(revision);
            }
            w.put(T_APPS, &aid, &app)?;
            insert_row(
                w,
                T_VERSIONS,
                &vkey(&aid, revision),
                json!({"app": aid, "rev": revision, "published": i64::from(published), "spec": data}),
            )?;
            Self::view(w, owner, &aid, true, true)
        })
    }

    fn persist(w: &mut Tx<'_>, state: &Value) -> R<()> {
        let id = sv(state, "id").to_string();
        let data = encoded(state, 2097152)?;
        if let Some(mut row) = w.get(T_RUNS, &id)? {
            row["state"] = json!(data);
            w.put(T_RUNS, &id, &row)?;
        }
        Ok(())
    }

    fn save(&self, state: &Value) -> R<()> {
        self.tx(|w| Self::persist(w, state))
    }

    fn state(w: &mut Tx<'_>, row: &Value) -> R<Value> {
        let mut state = parse(row.get("state"));
        if sv(&state, "status") == "running" {
            let pid = row.get("pid").and_then(Value::as_i64).unwrap_or(0);
            let active = if pid == std::process::id() as i64 {
                sv(row, "session") == session_id()
                    && active_runs()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains(sv(&state, "id"))
            } else {
                alive(pid)
            };
            if !active {
                state["status"] = json!("interrupted");
                state["error"] =
                    json!("Исполнитель остановлен. Проверьте эффекты последнего шага.");
                if let Some(last) = state["steps"].as_array_mut().and_then(|s| s.last_mut()) {
                    if sv(last, "status") == "running" {
                        last["status"] = json!("unknown");
                    }
                }
                Self::persist(w, &state)?;
            }
        }
        Ok(state)
    }

    pub fn get_run(&self, owner: &str, run_id: &str) -> R<Value> {
        let rid = identifier(Some(&json!(run_id)))?;
        self.tx(|w| {
            let row = w.get(T_RUNS, &rid)?.filter(|r| sv(r, "owner") == owner);
            let Some(row) = row else {
                return Err(BuilderError(404, "Запуск не найден".into()));
            };
            Self::state(w, &row)
        })
    }

    pub fn run(
        &self,
        owner: &str,
        body: &Value,
        can_edit: bool,
        invoke: &mut InvokeFn<'_>,
    ) -> R<Value> {
        req(body.is_object(), "Требуется запрос запуска")?;
        let aid = identifier(body.get("id"))?;
        let page_id = identifier(body.get("page"))?;
        let graph_id = identifier(body.get("graph"))?;
        let key = identifier(body.get("request_key"))?;
        let rev = crate::work::py_int(body.get("revision"));
        let draft = body.get("draft").cloned().unwrap_or(json!(false));
        let empty = json!({});
        let inputs = body.get("inputs").unwrap_or(&empty).clone();
        req(
            rev.is_some_and(|r| r > 0) && draft.is_boolean(),
            "Неверная версия или режим",
        )?;
        let (rev, draft) = (rev.unwrap_or(0), draft == json!(true));
        let request = encoded(&json!([aid, rev, draft, page_id, graph_id, inputs]), 131072)?;
        let rid = uuid_hex();
        active_runs()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(rid.clone());
        let out = self.run_inner(
            owner, &rid, &aid, &page_id, &graph_id, &key, rev, draft, &inputs, &request, can_edit,
            invoke,
        );
        active_runs()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&rid);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn run_inner(
        &self,
        owner: &str,
        rid: &str,
        aid: &str,
        page_id: &str,
        graph_id: &str,
        key: &str,
        rev: i64,
        draft: bool,
        inputs: &Value,
        request: &str,
        can_edit: bool,
        invoke: &mut InvokeFn<'_>,
    ) -> R<Value> {
        enum Start {
            Replay(Value),
            New(Box<Plan>, String, Value),
        }
        let start = self.tx(|w| {
            if draft {
                req_st(can_edit, "Приложение не найдено", 404)?;
            }
            let prior = w
                .scan(T_RUNS)?
                .into_iter()
                .map(|(_, v)| v)
                .find(|r| sv(r, "owner") == owner && sv(r, "req") == key);
            if let Some(row) = prior {
                req_st(sv(&row, "body") == request, "Ключ запуска уже использован", 409)?;
                return Ok(Start::Replay(Self::state(w, &row)?));
            }
            let app = Self::view(w, owner, aid, draft, can_edit)?;
            req_st(app["revision"] == json!(rev), "Изменилась версия приложения", 409)?;
            let (pages, graphs, mut plans) = validate(&app["spec"])?;
            let page = get(&pages, page_id);
            req(
                page.is_some_and(|p| {
                    p.get("buttons")
                        .and_then(Value::as_array)
                        .is_some_and(|b| b.iter().any(|b| sv(b, "graph") == graph_id))
                }),
                "Граф недоступен со страницы",
            )?;
            check_inputs(page.unwrap(), inputs)?;
            let state = json!({"id": rid, "status": "running", "revision": rev, "result": null, "steps": []});
            insert_row(
                w,
                T_RUNS,
                rid,
                json!({"id": rid, "owner": owner, "req": key, "body": request, "pid": std::process::id(),
                    "session": session_id(), "state": encoded(&state, 262144)?}),
            )?;
            let output = sv(get(&graphs, graph_id).unwrap_or(&Value::Null), "output").to_string();
            let p = plans.remove(graph_id).unwrap_or_default();
            Ok(Start::New(Box::new(p), output, state))
        })?;
        let (plan, output, mut state) = match start {
            Start::Replay(s) => return Ok(s),
            Start::New(p, o, s) => (*p, o, s),
        };
        let nodes: HashMap<String, Value> = plan
            .0
            .iter()
            .map(|n| (sv(n, "id").to_string(), n.clone()))
            .collect();
        let mut ex = Exec {
            b: self,
            rid,
            inputs,
            nodes: &nodes,
            plan: &plan.0,
            output: &output,
            results: HashMap::new(),
            preparing: None,
            invoke,
        };
        if let Err(e) = ex.evaluate(&output, &mut state) {
            let (message, status) = match e {
                Invoke::Builder(BuilderError(st, m)) => (crate::work::take(&m, 400), Some(st)),
                Invoke::Other(kind) => (format!("Операция не завершена: {kind}"), None),
            };
            let preparing = ex.preparing.clone();
            let failed_running = state["steps"]
                .as_array()
                .and_then(|s| s.last())
                .is_some_and(|l| sv(l, "status") == "running");
            if failed_running {
                let last = state["steps"].as_array_mut().unwrap().last_mut().unwrap();
                last["status"] = json!("failed");
                last["error"] = json!(message);
            } else if let Some(p) = preparing.filter(|p| !ex.results.contains_key(p)) {
                let op = sv(&nodes[&p], "op").to_string();
                state["steps"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"id": p, "op": op, "status": "failed", "error": message}));
            }
            state["status"] = json!("failed");
            state["error"] = json!(message);
            if let Some(st) = status {
                state["error_status"] = json!(st);
            }
            self.save(&state)?;
        }
        Ok(state)
    }
}

/// Ошибка шага: BuilderError (текст показывается) или прочее исключение (виден только его вид).
pub enum Invoke {
    Builder(BuilderError),
    Other(String),
}

impl From<BuilderError> for Invoke {
    fn from(e: BuilderError) -> Self {
        Invoke::Builder(e)
    }
}

struct Exec<'a> {
    b: &'a Builder,
    rid: &'a str,
    inputs: &'a Value,
    nodes: &'a HashMap<String, Value>,
    plan: &'a [Value],
    output: &'a str,
    results: HashMap<String, Value>,
    preparing: Option<String>,
    invoke: &'a mut InvokeFn<'a>,
}

impl Exec<'_> {
    fn resolve(&mut self, nid: &str, r: &Value, state: &mut Value) -> Result<Value, Invoke> {
        if let Some(n) = r.get("node").and_then(Value::as_str) {
            self.evaluate(n, state)?;
        }
        self.preparing = Some(nid.to_string());
        Ok(resolve(r, self.inputs, &self.results)?)
    }

    fn evaluate(&mut self, nid: &str, state: &mut Value) -> Result<(), Invoke> {
        if self.results.contains_key(nid) {
            return Ok(());
        }
        self.preparing = Some(nid.to_string());
        let node = self.nodes[nid].clone();
        let op = sv(&node, "op").to_string();
        let refs = args_of(&node);
        let mut args = Map::new();
        if op == "choose" {
            let cond = self.resolve(nid, &refs["condition"], state)?;
            check_arg_type("choose", "condition", Some(kind(&cond)))?;
            let selected = if truthy(Some(&cond)) { "yes" } else { "no" };
            args.insert("condition".into(), cond);
            args.insert("yes".into(), Value::Null);
            args.insert("no".into(), Value::Null);
            let v = self.resolve(nid, &refs[selected], state)?;
            args.insert(selected.into(), v);
        } else {
            for (k, r) in &refs {
                let v = self.resolve(nid, r, state)?;
                args.insert(k.clone(), v);
            }
        }
        for (k, v) in &args {
            check_arg_type(&op, k, Some(kind(v)))?;
        }
        let step_key = uuid5_hex(self.rid, nid);
        state["steps"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": nid, "op": op, "key": step_key, "status": "running"}));
        self.b.save(state)?;
        let value = (self.invoke)(&op, &args, &step_key)?;
        encoded(&value, 16384)?;
        self.results.insert(nid.to_string(), value.clone());
        {
            let step = state["steps"].as_array_mut().unwrap().last_mut().unwrap();
            step["status"] = json!("done");
            step["result"] = value.clone();
        }
        if nid == self.output {
            for skipped in self.plan {
                let sid = sv(skipped, "id");
                if !self.results.contains_key(sid) {
                    state["steps"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"id": sid, "op": skipped["op"], "status": "skipped"}));
                }
            }
            state["status"] = json!("done");
            state["result"] = value;
        }
        self.b.save(state)?;
        Ok(())
    }
}

// ---- маршруты -------------------------------------------------------------------------------------------------------

fn service(app: &App) -> Result<&'static Builder, String> {
    static S: OnceLock<Mutex<Option<(std::path::PathBuf, &'static Builder)>>> = OnceLock::new();
    let mut g = S
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((d, b)) = g.as_ref() {
        if *d == app.data_dir {
            return Ok(b);
        }
    }
    let b: &'static Builder = Box::leak(Box::new(Builder::open(&app.data_dir)?));
    *g = Some((app.data_dir.clone(), b));
    Ok(b)
}

/// Владелец запусков и черновиков: учётная запись, иначе сессия, иначе адрес и устройство (`_builder_owner`).
pub(crate) fn request_owner(c: &Ctx<'_>) -> String {
    let session = c.app.request_session(c.req, false).unwrap_or(Value::Null);
    if let Some(uid) = session.get("user_id").filter(|v| truthy(Some(v))) {
        return format!("account:{}", crate::util::py_str(uid));
    }
    let (token, _) = App::session_token(c.req);
    if !token.is_empty() {
        return format!("session:{}", crate::work::sha_hex(&token));
    }
    let (cid, _) = c.app.request_identity(c.req, Some(&c.client));
    format!("host:{}/{}", c.ip(), cid)
}

/// `studioeng.local_url(url, host_trusted)`: адрес внутри своей сети.
pub(crate) fn local_url(app: &App, url: &str) -> bool {
    let host = crate::nodes::endpoint_host(url);
    let host = host.trim_end_matches('.');
    if host.ends_with(".ts.net") {
        return crate::net::host_trusted(Some(host), &app.settings(), &app.hostname);
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".lan")
        || (!host.is_empty() && !host.contains('.') && !host.contains(':'))
    {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            let o = ip.octets();
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || ip.is_unspecified()
                || o[0] == 0
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113)
                || o[0] >= 240
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            let s = ip.segments();
            ip.is_loopback()
                || ip.is_unspecified()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v4| local_url(app, &format!("http://{v4}/")))
        }
        Err(_) => false,
    }
}

fn local_node(app: &App, key: &Value) -> bool {
    let Some(k) = key.as_str() else {
        return false;
    };
    let node = app.cfg().nodes.get(k).cloned().unwrap_or(Value::Null);
    node.get("enabled").is_none_or(|v| truthy(Some(v)))
        && truthy(node.get("endpoint"))
        && local_url(app, sv(&node, "endpoint"))
}

fn builder_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => serde_json::to_string(v).unwrap_or_default(),
    }
}

fn call_work(c: &mut Ctx<'_>, body: Value) -> (u16, Value) {
    let r = crate::work::r_work(c, &body);
    (
        r.status,
        serde_json::from_slice(&r.body).unwrap_or(Value::Null),
    )
}

fn other(kind: &str) -> Invoke {
    Invoke::Other(kind.into())
}

fn tool(e: crate::program_tools::ToolError) -> Invoke {
    Invoke::Other(e.0.into())
}

fn loads(v: &Value) -> Result<Value, Invoke> {
    match v {
        Value::String(s) => serde_json::from_str(&crate::util::py_json_compat(s, false))
            .map_err(|_| other("JSONDecodeError")),
        _ => Ok(v.clone()),
    }
}

fn builder_invoke(
    c: &mut Ctx<'_>,
    op: &str,
    a: &Map<String, Value>,
    step_key: &str,
) -> Result<Value, Invoke> {
    let arg = |k: &str| a.get(k).cloned().unwrap_or(Value::Null);
    match op {
        "value" => Ok(arg("value")),
        "join" => Ok(json!(format!(
            "{}{}{}",
            builder_text(&arg("first")),
            builder_text(a.get("separator").unwrap_or(&json!(""))),
            builder_text(&arg("second"))
        ))),
        "equals" => {
            let (x, y) = (arg("first"), arg("second"));
            let same_type = kind(&x) == kind(&y) && (!x.is_number() || x.is_f64() == y.is_f64());
            Ok(json!(same_type && x == y))
        }
        "choose" => {
            let cond = arg("condition");
            let Some(b) = cond.as_bool() else {
                return Err(other("ValueError"));
            };
            Ok(arg(if b { "yes" } else { "no" }))
        }
        "search" => {
            let docs = loads(&arg("documents"))?;
            crate::program_tools::execute(
                "search",
                &json!({"documents": docs, "query": arg("query")}),
            )
            .map_err(tool)
        }
        "aggregate" => {
            let data = arg("data");
            let raw = builder_text(&data);
            let group = a
                .get("group")
                .filter(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or(json!([]));
            let filters = loads(
                &a.get("filters")
                    .filter(|v| truthy(Some(v)))
                    .cloned()
                    .unwrap_or(json!([])),
            )?;
            let format = a
                .get("format")
                .filter(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or_else(|| {
                    json!(if raw.trim_start().starts_with('[') {
                        "json"
                    } else {
                        "csv"
                    })
                });
            let column = a.get("column").filter(|v| truthy(Some(v))).cloned();
            let metric = a
                .get("metric")
                .filter(|v| truthy(Some(v)))
                .cloned()
                .unwrap_or_else(|| json!(if column.is_some() { "sum" } else { "count" }));
            let group_by = if group.is_string() {
                json!([group])
            } else {
                group
            };
            crate::program_tools::execute(
                "aggregate",
                &json!({"format": format, "data": raw, "metric": metric, "field": column.unwrap_or(json!("")),
                    "group_by": group_by, "filters": filters}),
            )
            .map_err(tool)
        }
        "nodes" => {
            let cfg = c.app.cfg();
            Ok(json!(cfg
                .nodes
                .iter()
                .map(|(k, n)| json!({"id": k, "name": n.get("name").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!(k)),
                    "enabled": n.get("enabled").cloned().unwrap_or(json!(true))}))
                .collect::<Vec<_>>()))
        }
        "node_add" | "enroll_node" => {
            if c.app
                .require_super(c.req, true, "Мастер узла конструктора")
                .is_some()
            {
                return Err(Invoke::Builder(BuilderError(
                    403,
                    "Для настройки узла требуется подтверждение DevAdmin".into(),
                )));
            }
            Ok(json!({"ui_action": op}))
        }
        "work_task" | "work_run" => {
            if crate::exec::halted(c.app) {
                return Err(other("ValueError"));
            }
            let (status, reply, field) = if op == "work_task" {
                if !local_node(c.app, &arg("node")) {
                    return Err(other("ValueError"));
                }
                let mut body = Value::Object(a.clone());
                body["action"] = json!("create");
                body["request_key"] = json!(step_key);
                let (s, r) = call_work(c, body);
                (s, r, "task")
            } else {
                let mut task = arg("task");
                if task.is_object() {
                    task = task.get("id").cloned().unwrap_or(Value::Null);
                }
                let (s, detail) = call_work(c, json!({"action": "task_detail", "id": task}));
                if s != 200 || !local_node(c.app, &detail["task"]["node"]) {
                    return Err(other("ValueError"));
                }
                let (s, r) = call_work(
                    c,
                    json!({"action": "run", "id": task, "revision": arg("revision"), "request_key": step_key}),
                );
                (s, r, "run")
            };
            if status >= 400 {
                return Err(other("ValueError"));
            }
            let item = &reply[field];
            let mut out = Map::new();
            for k in ["id", "title", "revision", "state", "task_id", "node"] {
                if let Some(v) = item.get(k) {
                    out.insert(k.into(), v.clone());
                }
            }
            Ok(Value::Object(out))
        }
        _ => Err(other("ValueError")),
    }
}

fn berr(c: &Ctx<'_>, e: BuilderError) -> Resp {
    if e.0 == 500 {
        return Resp::json(500, &c.app.internal_error(c.req, &e.1, "r_builder"));
    }
    Resp::json(e.0, &json!({"error": e.1}))
}

/// GET /api/builder: список, приложение (`id`, `draft=1`) или запуск (`run_id`).
pub fn get_builder(c: &mut Ctx<'_>) -> Resp {
    let svc = match service(c.app) {
        Ok(s) => s,
        Err(e) => {
            return Resp::json(
                503,
                &json!({"error": format!("Конструктор недоступен: {e}")}),
            )
        }
    };
    let owner = request_owner(c);
    let can_edit = is_admin_role(c.app.client_role(c.req).as_deref());
    let run_id = c.req.q("run_id");
    let id = c.req.q("id");
    let r = if let Some(r) = run_id.first() {
        svc.get_run(&owner, r).map(|run| json!({"run": run}))
    } else if let Some(i) = id.first() {
        let draft = c.req.q("draft") == vec!["1".to_string()];
        svc.get(&owner, i, draft, can_edit)
            .map(|app| json!({"app": app}))
    } else {
        svc.list(&owner, can_edit)
            .map(|apps| json!({"apps": apps, "can_edit": can_edit, "operations": operations()}))
    };
    match r {
        Ok(v) => Resp::json(200, &v),
        Err(e) => berr(c, e),
    }
}

/// POST /api/builder/edit (администратор) и /api/builder/run.
pub fn r_builder(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let svc = match service(c.app) {
        Ok(s) => s,
        Err(e) => {
            return Resp::json(
                503,
                &json!({"error": format!("Конструктор недоступен: {e}")}),
            )
        }
    };
    let owner = request_owner(c);
    let role = c.app.client_role(c.req);
    let can_edit = is_admin_role(role.as_deref());
    if c.req.path == "/api/builder/edit" {
        if !can_edit {
            return Resp::json(
                403,
                &json!({"error": "Для публикации функций требуется роль администратора"}),
            );
        }
        return match svc.edit(&owner, body) {
            Ok(app) => {
                c.app.audit(
                    "builder_edit",
                    c.ip(),
                    &format!(
                        "{} {} rev {}",
                        body.get("action")
                            .map(crate::util::py_str)
                            .unwrap_or_else(|| "None".into()),
                        sv(&app, "id"),
                        app["revision"]
                    ),
                    role.as_deref().unwrap_or(""),
                );
                Resp::json(200, &json!({"app": app}))
            }
            Err(e) => berr(c, e),
        };
    }
    if crate::exec::halted(c.app) {
        return Resp::json(409, &json!({"error": "Исполнение остановлено на хабе"}));
    }
    if !body.is_object() {
        return Resp::json(400, &json!({"error": "Ожидается объект запуска"}));
    }
    let mut inv = |op: &str, a: &Map<String, Value>, k: &str| builder_invoke(c, op, a, k);
    let r = svc.run(&owner, body, can_edit, &mut inv);
    match r {
        Ok(state) => {
            if let Some(st) = state.get("error_status").and_then(Value::as_u64) {
                return Resp::json(st as u16, &json!({"run": state, "error": state["error"]}));
            }
            Resp::json(200, &json!({"run": state}))
        }
        Err(e) => berr(c, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Value {
        json!({"title": "T", "pages": [{"id": "home", "title": "H", "fields": [{"id": "p", "label": "P", "type": "text", "required": true}],
            "buttons": [{"label": "Go", "graph": "job"}]}],
            "graphs": [{"id": "job", "title": "G", "output": "j", "nodes": [
                {"id": "v", "op": "value", "args": {"value": {"value": "a"}}},
                {"id": "j", "op": "join", "args": {"first": {"node": "v"}, "second": {"field": "p"}}}]}]})
    }

    #[test]
    fn publish_run_replay() {
        let d = tempfile::tempdir().unwrap();
        let b = Builder::open(d.path()).unwrap();
        let saved = b
            .edit(
                "o",
                &json!({"action": "save", "id": "app1", "base_revision": 0, "spec": spec()}),
            )
            .unwrap();
        assert_eq!(saved["revision"], 1);
        let p = b
            .edit(
                "o",
                &json!({"action": "publish", "id": "app1", "base_revision": 1}),
            )
            .unwrap();
        assert_eq!(p["published_revision"], 2);
        assert_eq!(b.list("x", false).unwrap().len(), 1);
        let body = json!({"id": "app1", "revision": 2, "page": "home", "graph": "job", "request_key": "k1", "inputs": {"p": "b"}});
        let mut calls = 0;
        let mut inv = |op: &str, a: &Map<String, Value>, _k: &str| -> Result<Value, Invoke> {
            calls += 1;
            Ok(match op {
                "value" => a["value"].clone(),
                _ => json!(format!(
                    "{}{}",
                    sv(&Value::Object(a.clone()), "first"),
                    sv(&Value::Object(a.clone()), "second")
                )),
            })
        };
        let s = b.run("u", &body, false, &mut inv).unwrap();
        assert_eq!(s["status"], "done");
        assert_eq!(s["result"], "ab");
        let again = b.run("u", &body, false, &mut inv).unwrap();
        assert_eq!(again["result"], "ab");
        assert_eq!(calls, 2);
        assert_eq!(
            uuid5_hex("6ba7b8109dad11d180b400c04fd430c8", "python.org"),
            "886313e13b8a53729b900c9aee199e5d"
        );
    }

    #[test]
    fn graph_validation() {
        let mut s = spec();
        s["graphs"][0]["nodes"][0]["args"]["value"] = json!({"node": "j"});
        assert_eq!(validate(&s).unwrap_err().1, "Цикл в графе");
    }
}
