//! Раздел «Данные» (hub_toolbox/tools_data.py): таблицы CSV, JSON, XML, TOML и INI, SQL по CSV, диаграммы.
//!
//! Числа считаются точно ([`dec::Dec`]): суммы денег не «плывут», а коды вроде «00007» остаются текстом.

mod chart;
mod csv;
mod dec;
mod ini;
mod json;
mod sql;
mod toml;
mod xml;

use std::collections::{BTreeMap, HashSet};

use serde_json::{json, Value};
use unicode_general_category::{get_general_category, GeneralCategory as G};

use crate::{Out, Res, A};
use csv::{thousands, Table, MAX_COLS, MAX_ROWS};
use dec::Dec;
use json::{dumps, loads, plain, J};

const MAX_GROUPS: usize = 20_000;
/// Рекурсия сравнения: глубже Python не идёт.
const MAX_DIFF_DEPTH: usize = 990;

/// Разбор вложенных данных рекурсивен: свой стек, чтобы глубокий документ не уронил поток хаба.
const STACK: usize = 64 << 20;

pub fn run(id: &str, a: &A) -> Option<Res> {
    let tool: fn(&A) -> Res = match id {
        "data.csv_overview" => csv_overview,
        "data.csv_to_json" => csv_to_json,
        "data.json_to_csv" => json_to_csv,
        "data.sql" => sql_query,
        "data.filter" => filter,
        "data.group" => group,
        "data.json_format" => json_format,
        "data.json_query" => json_query,
        "data.json_diff" => json_diff,
        "data.xml_format" => xml_format,
        "data.config_to_json" => config_to_json,
        "data.chart" => chart_svg,
        _ => return None,
    };
    Some(std::thread::scope(|s| {
        let work = std::thread::Builder::new().stack_size(STACK).spawn_scoped(s, || tool(a));
        let work = work.map_err(|e| format!("Не удалось запустить поток: {e}"))?;
        work.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }))
}

// ---- общие помощники ---------------------------------------------------------------------------------------------

/// `str.isspace()`: кроме пробелов Юникода — разделители U+001C…U+001F.
fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `_clip`: не длиннее `limit` символов, обрыв — многоточием.
fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_string()
    } else {
        crate::py::clip(text, limit - 1) + "…"
    }
}

/// `repr(str)`.
fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in s.chars() {
        let code = c as u32;
        let hidden = matches!(
            get_general_category(c),
            G::Control | G::Format | G::Surrogate | G::PrivateUse | G::Unassigned | G::LineSeparator
                | G::ParagraphSeparator | G::SpaceSeparator
        );
        match c {
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\\' => out.push_str("\\\\"),
            _ if c == quote => out.extend(['\\', c]),
            _ if c == ' ' || !hidden => out.push(c),
            _ if code < 0x100 => out.push_str(&format!("\\x{code:02x}")),
            _ if code < 0x1_0000 => out.push_str(&format!("\\u{code:04x}")),
            _ => out.push_str(&format!("\\U{code:08x}")),
        }
    }
    out.push(quote);
    out
}

/// `_source_text`: данные из файла или из вставленного текста, что-то одно.
fn source_text(a: &A, what: &str) -> Result<String, String> {
    let text = a.str("text");
    match a.file("file") {
        Some(f) if !text.is_empty() => {
            Err(format!("Передайте что-то одно: файл «{}» или текст в поле ниже", f.name))
        }
        Some(f) => f.text(),
        None if text.is_empty() => {
            Err(format!("Данные не получены ({what}): приложите файл или вставьте текст"))
        }
        None => Ok(text.to_string()),
    }
}

fn source_table(a: &A) -> Result<Table, String> {
    csv::read(&source_text(a, "таблица")?, a.str("delimiter"), MAX_ROWS)
}

fn need_col(header: &[String], name: &str) -> Result<usize, String> {
    header.iter().position(|h| h == name).ok_or_else(|| {
        format!("Столбца «{name}» нет в таблице. Есть: {}", header[..header.len().min(12)].join(", "))
    })
}

/// Имена через запятую без пустых.
fn names(list: &str) -> Vec<&str> {
    list.split(',').map(strip).filter(|n| !n.is_empty()).collect()
}

fn values<S: AsRef<str>>(row: &[S]) -> Vec<Value> {
    row.iter().map(|c| c.as_ref().into()).collect()
}

/// `dict(zip(header, row))`.
fn record(header: &[String], row: &[String]) -> Value {
    Value::Object(header.iter().cloned().zip(values(row)).collect())
}

// ---- CSV ---------------------------------------------------------------------------------------------------------

fn csv_overview(a: &A) -> Res {
    let (header, rows) = source_table(a)?;
    let (mut lines, mut table, mut columns) = (vec![], vec![], vec![]);
    for (i, name) in header.iter().enumerate() {
        let filled: Vec<&str> = rows.iter().map(|r| strip(&r[i])).filter(|c| !c.is_empty()).collect();
        let empty = rows.len() - filled.len();
        let numbers: Vec<Dec> = filled.iter().filter_map(|c| Dec::from_cell(c)).collect();
        let count = numbers.len();
        let (kind, low, high, sum) = if count > 0 && count == filled.len() {
            // из равных чисел Python берёт первое по порядку
            let low = numbers.iter().min().expect("числа есть");
            let high = numbers.iter().reduce(|m, n| if n > m { n } else { m }).expect("числа есть");
            let zero = Dec::parse("0").expect("число");
            let sum = numbers.iter().fold(zero, |s, n| s.add(n, 64)).fixed();
            let (low, high) = (low.fixed(), high.fixed());
            lines.push(format!("«{name}» — число: от {low} до {high}, сумма {sum}"));
            ("число", Some(low), Some(high), Some(sum))
        } else if count > 0 {
            lines.push(format!("«{name}» — числа и текст: чисел {count} из {} заполненных", filled.len()));
            ("числа и текст", None, None, None)
        } else if let (Some(low), Some(high)) = (filled.iter().min(), filled.iter().max()) {
            lines.push(format!("«{name}» — текст: от «{}» до «{}»", clip(low, 20), clip(high, 20)));
            ("текст", Some(low.to_string()), Some(high.to_string()), None)
        } else {
            lines.push(format!("«{name}» — столбец пустой"));
            ("пусто", None, None, None)
        };
        let cell = |v: &Option<String>, limit| v.as_ref().map_or("—".into(), |v| clip(v, limit));
        table.push(vec![
            json!(name),
            json!(kind),
            json!(empty),
            json!(count),
            json!(cell(&low, 24)),
            json!(cell(&high, 24)),
            json!(cell(&sum, 28)),
        ]);
        columns.push(json!({"name": name, "empty": empty, "numbers": count, "type": kind,
                            "min": low, "max": high, "sum": sum}));
    }
    let text = format!("Столбцов: {}, строк: {}.\n{}", header.len(), rows.len(), lines.join("\n"));
    Ok(Out::text(text)
        .table(&["Столбец", "Тип", "Пустых", "Числовых", "Мин", "Макс", "Сумма"], table)
        .data(json!({"rows": rows.len(), "columns": columns})))
}

fn csv_to_json(a: &A) -> Res {
    let (header, rows) = source_table(a)?;
    let items: Value = rows.iter().map(|r| record(&header, r)).collect();
    let body = bf_proto::pyjson::to_string_indent(&items, 2).map_err(|e| e.to_string())?;
    let text = format!(
        "Готово: строк {}, столбцов {}. Значения остаются строками, нули в кодах не теряются.\n\n{body}",
        rows.len(),
        header.len()
    );
    Ok(Out::text(text)
        .table(&header, rows.iter().take(5).map(|r| values(r)).collect())
        .file("данные.json", body.into_bytes())
        .data(items))
}

/// `_cell`: значение JSON в ячейку таблицы, вложенное — компактным JSON.
fn cell(value: Option<&J>) -> Result<String, String> {
    match value {
        None | Some(J::Null) => Ok(String::new()),
        Some(J::Str(s)) => Ok(s.clone()),
        Some(v) => dumps(v, 0, false),
    }
}

fn json_to_csv(a: &A) -> Res {
    let data = match loads(&source_text(a, "JSON")?)? {
        J::List(items) => items,
        item @ J::Dict(_) => vec![item],
        _ => vec![],
    };
    if data.is_empty() {
        return Err("Нужен JSON-массив объектов (или один объект), а не пустые данные".into());
    }
    let mut items = vec![];
    for (i, item) in data.iter().enumerate() {
        let J::Dict(d) = item else {
            return Err(format!("Элемент {} — не объект. Нужен массив объектов с одинаковыми полями", i + 1));
        };
        items.push(d);
    }
    let columns: indexmap::IndexSet<String> = items.iter().flat_map(|d| d.keys().cloned()).collect();
    let columns: Vec<String> = columns.into_iter().collect();
    if columns.is_empty() {
        return Err("В объектах нет ни одного поля".into());
    }
    if columns.len() > MAX_COLS {
        return Err(format!("В данных {} разных полей — допустимо до {MAX_COLS}", columns.len()));
    }
    if items.len() > MAX_ROWS {
        return Err(format!("В массиве {} строк — допустимо до {MAX_ROWS}", thousands(items.len())));
    }
    let mut rows = vec![columns.clone()];
    for d in &items {
        rows.push(columns.iter().map(|k| cell(d.get(k))).collect::<Result<_, _>>()?);
    }
    let text = format!(
        "Готово: строк {}, столбцов {}. CSV — в файле «данные.csv»; текст, похожий на формулу (начинается с = + - @), \
         помечен апострофом.",
        items.len(),
        columns.len()
    );
    Ok(Out::text(text)
        .table(&columns, rows.iter().skip(1).take(5).map(|r| values(r)).collect())
        .file("данные.csv", csv::write(&rows))
        .data(json!({"rows": items.len(), "columns": columns})))
}

fn sql_query(a: &A) -> Res {
    let files = a.files("files");
    if files.len() > 5 {
        return Err(format!("Допустимо не больше 5 CSV-файлов, передано {}", files.len()));
    }
    let query = strip(a.str("query"));
    if query.is_empty() {
        return Err("Введите SQL-запрос, например: SELECT * FROM t1 LIMIT 10".into());
    }
    let word: String = query.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
    if !["select", "with", "explain"].contains(&word.to_ascii_lowercase().as_str()) {
        return Err("Поддерживаются только читающие запросы SELECT и WITH".into());
    }
    sql::check_single(query)?;
    let sql::Answer { columns, rows, more } = sql::run(files, query, a.str("delimiter"), sql::SQL_TIME)?;
    let (count, note) = if more {
        (format!("{}+", sql::MAX_RESULT), " Показаны первые 2000 строк — есть ещё.")
    } else {
        (rows.len().to_string(), "")
    };
    let text = format!("Запрос вернул {count} строк{note}.\n\nСтолбцы: {}", columns.join(", "));
    let as_text = |v: &Value| if v.is_null() { String::new() } else { crate::py::py_str(v) };
    let lines = std::iter::once(columns.clone()).chain(rows.iter().map(|r| r.iter().map(as_text).collect()));
    let file = csv::write(lines);
    let data = json!({"columns": columns, "rows": rows});
    Ok(Out::text(text).table(&columns, rows).file("результат.csv", file).data(data))
}

// ---- фильтр и группировка ----------------------------------------------------------------------------------------

fn matches(cell: &str, op: &str, value: &str, target: Option<&Dec>) -> bool {
    let text = strip(cell);
    match op {
        "eq" => return text == value,
        "ne" => return text != value,
        "contains" => return text.contains(value),
        "starts" => return text.starts_with(value),
        "ends" => return text.ends_with(value),
        "empty" => return text.is_empty(),
        "not_empty" => return !text.is_empty(),
        _ => {}
    }
    let (Some(number), Some(target)) = (Dec::from_cell(cell), target) else { return false };
    match op {
        "gt" => number > *target,
        "gte" => number >= *target,
        "lt" => number < *target,
        "lte" => number <= *target,
        _ => number == *target,
    }
}

fn filter(a: &A) -> Res {
    let (header, rows) = source_table(a)?;
    let (op, value) = (a.str("op"), strip(a.str("value")));
    let mut picked: Vec<&Vec<String>> = rows.iter().collect();
    if a.get("column").is_some() {
        let index = need_col(&header, a.str("column"))?;
        let label = match op {
            "gt" => "больше, чем число",
            "gte" => "не меньше, чем число",
            "lt" => "меньше, чем число",
            "lte" => "не больше, чем число",
            "num_eq" => "равно числу",
            _ => "",
        };
        let target = Dec::from_cell(value).filter(|_| !label.is_empty());
        if !label.is_empty() && target.is_none() {
            let shown = crate::py::clip(value, 40);
            return Err(format!("Для условия «{label}» нужно число, а получено «{shown}»"));
        }
        picked.retain(|row| matches(&row[index], op, value, target.as_ref()));
    } else if !value.is_empty() {
        return Err("Укажите столбец, по которому фильтровать".into());
    }
    let sort = strip(a.str("sort"));
    let descending = a.str("order") == "desc";
    if !sort.is_empty() {
        let index = need_col(&header, sort)?;
        let (mut filled, empty): (Vec<_>, Vec<_>) = picked.into_iter().partition(|r| !strip(&r[index]).is_empty());
        // равные строки сохраняют порядок и при сортировке по убыванию
        let numbers: Option<Vec<Dec>> = filled.iter().map(|r| Dec::from_cell(&r[index])).collect();
        if let Some(numbers) = numbers {
            let mut pairs: Vec<_> = numbers.into_iter().zip(filled).collect();
            pairs.sort_by(|(x, _), (y, _)| if descending { y.cmp(x) } else { x.cmp(y) });
            filled = pairs.into_iter().map(|(_, r)| r).collect();
        } else {
            filled.sort_by(|x, y| if descending { y[index].cmp(&x[index]) } else { x[index].cmp(&y[index]) });
        }
        picked = filled.into_iter().chain(empty).collect();
    }
    let wanted = strip(a.str("columns"));
    let keep: Vec<usize> = if wanted.is_empty() {
        (0..header.len()).collect()
    } else {
        names(wanted).into_iter().map(|n| need_col(&header, n)).collect::<Result<_, _>>()?
    };
    let limit = a.int("limit").unwrap_or(100) as usize;
    let shown = &picked[..picked.len().min(limit)];
    let mut summary = format!("Из {} строк подошло {}, показано {}.", rows.len(), picked.len(), shown.len());
    if !sort.is_empty() {
        summary += &format!(" Порядок: {}.", if descending { "по убыванию" } else { "по возрастанию" });
    }
    summary += " Файл «выборка.csv» содержит то же, что таблица.";
    let cut = |row: &Vec<String>| keep.iter().map(|i| row[*i].clone()).collect::<Vec<String>>();
    let columns = cut(&header);
    let cells: Vec<Vec<String>> = shown.iter().map(|r| cut(r)).collect();
    let file = csv::write(std::iter::once(&columns).chain(&cells));
    Ok(Out::text(summary)
        .table(&columns, cells.iter().map(|r| values(r)).collect())
        .file("выборка.csv", file)
        .data(shown.iter().map(|r| record(&header, r)).collect()))
}

fn group(a: &A) -> Res {
    let (header, rows) = source_table(a)?;
    let metric = a.str("metric");
    let keys = names(a.str("group_by"));
    if keys.len() > 3 {
        return Err("Группировать можно не больше чем по 3 столбцам".into());
    }
    if keys.iter().collect::<HashSet<_>>().len() != keys.len() {
        return Err("Столбец группировки указан дважды".into());
    }
    let key_index = keys.iter().map(|n| need_col(&header, n)).collect::<Result<Vec<_>, _>>()?;
    let field = strip(a.str("field"));
    let (label, of) = match metric {
        "sum" => ("Сумма", "суммы"),
        "min" => ("Минимум", "минимума"),
        "max" => ("Максимум", "максимума"),
        _ => ("Строк", ""),
    };
    let value_index = if metric == "count" {
        None
    } else if field.is_empty() {
        return Err(format!("Укажите столбец со значениями для «{of}»"));
    } else {
        Some(need_col(&header, field)?)
    };
    let mut groups: BTreeMap<Vec<&str>, (usize, Option<Dec>)> = BTreeMap::new();
    let (mut skipped, mut first_skipped) = (0, String::new());
    for (i, row) in rows.iter().enumerate() {
        let key: Vec<&str> = key_index.iter().map(|k| row[*k].as_str()).collect();
        let Some(index) = value_index else {
            groups.entry(key).or_default().0 += 1;
            continue;
        };
        let Some(value) = Dec::from_cell(&row[index]) else {
            let shown = strip(&row[index]);
            if !shown.is_empty() {
                if skipped == 0 {
                    first_skipped = format!("строка {}, «{}»", i + 1, crate::py::clip(shown, 30));
                }
                skipped += 1;
            }
            continue;
        };
        if groups.len() >= MAX_GROUPS && !groups.contains_key(&key) {
            return Err(format!("Получилось больше {} групп — сузьте группировку", thousands(MAX_GROUPS)));
        }
        let (count, best) = groups.entry(key).or_default();
        *count += 1;
        *best = Some(match best.take() {
            None => value,
            Some(old) if metric == "sum" => old.add(&value, 64),
            Some(old) if (metric == "min" && old <= value) || (metric == "max" && old >= value) => old,
            Some(_) => value,
        });
    }
    if groups.is_empty() && keys.is_empty() {
        groups.insert(vec![], (0, Dec::parse("0").filter(|_| metric == "sum")));
    }
    let mut columns = [keys.as_slice(), &["Строк"]].concat();
    if metric != "count" {
        columns.push(label);
    }
    let (mut table, mut data) = (vec![], vec![]);
    for (key, (count, value)) in &groups {
        let mut cells = values(key);
        cells.push(json!(count));
        let shown = value.as_ref().map(Dec::fixed);
        if metric != "count" {
            cells.push(json!(shown.as_deref().unwrap_or("—")));
        }
        table.push(cells);
        let key: Value = Value::Object(keys.iter().map(|k| k.to_string()).zip(values(key)).collect());
        data.push(json!({"key": key, "count": count,
                         "value": if metric == "count" { json!(count) } else { json!(shown) }}));
    }
    let mut text = format!("Групп: {}, строк всего: {}.", groups.len(), rows.len());
    if skipped > 0 {
        text += &format!("\nПропущено {skipped} строк, где «{field}» — не число (первая: {first_skipped})");
    }
    Ok(Out::text(text).table(&columns, table).data(json!({"groups": data, "rows": rows.len()})))
}

// ---- JSON --------------------------------------------------------------------------------------------------------

fn json_format(a: &A) -> Res {
    let data = loads(&source_text(a, "JSON")?)?;
    let pretty = a.str("mode") == "pretty";
    let body = dumps(&data, if pretty { 2 } else { 0 }, a.bool("sort_keys"))?;
    let head = if pretty { "Оформленный вид" } else { "Сжатый вид" };
    Ok(Out::text(format!("JSON корректен. {head}:\n\n{body}")).file("данные.json", body.into_bytes()))
}

enum Step {
    Name(String),
    /// Номер элемента, отрицательный — с конца.
    Index(i64),
    All,
}

fn parse_path(path: &str) -> Result<Vec<Step>, String> {
    let mut steps = vec![];
    let mut rest = path;
    while let Some(c) = rest.chars().next() {
        if c == '.' {
            rest = &rest[1..];
        } else if c == '[' {
            let end = rest.find(']').ok_or("В пути не закрыта скобка ]")?;
            let inner = strip(&rest[1..end]);
            steps.push(if inner == "*" { Step::All } else { Step::Index(index_number(inner)?) });
            rest = &rest[end + 1..];
        } else {
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            let name = &rest[..end];
            steps.push(if name == "*" { Step::All } else { Step::Name(name.into()) });
            rest = &rest[end..];
        }
    }
    Ok(steps)
}

/// `int()` для номера в скобках; число длиннее 64 бит — просто заведомо отсутствующий элемент.
fn index_number(s: &str) -> Result<i64, String> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    let plain = crate::catalog::strip_underscores(digits).filter(|d| {
        !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())
    });
    let plain = plain.ok_or("В скобках должен быть номер элемента или *")?;
    let n = plain.parse::<i64>().unwrap_or(i64::MAX);
    Ok(if s.starts_with('-') { -n } else { n })
}

fn walk<'a>(value: &'a J, steps: &[Step]) -> Vec<&'a J> {
    let mut current = vec![value];
    for step in steps {
        let mut found = vec![];
        for item in current {
            match (step, item) {
                (Step::Name(n), J::Dict(d)) => found.extend(d.get(n)),
                (Step::Index(i), J::List(l)) => {
                    let i = if *i < 0 { i + l.len() as i64 } else { *i };
                    found.extend(usize::try_from(i).ok().and_then(|i| l.get(i)));
                }
                (Step::All, J::Dict(d)) => found.extend(d.values()),
                (Step::All, J::List(l)) => found.extend(l),
                _ => {}
            }
        }
        current = found;
    }
    current
}

fn json_query(a: &A) -> Res {
    let data = loads(&source_text(a, "JSON")?)?;
    let path = strip(a.str("path"));
    if path.is_empty() {
        return Err("Укажите путь, например: a.b[0] или items[*].name".into());
    }
    let found = walk(&data, &parse_path(path)?);
    let text = match found.as_slice() {
        [] => format!(
            "По пути «{path}» ничего не найдено. Путь читается так: имя поля, [номер], * — все элементы."
        ),
        [one] => format!("Найдено одно значение по пути «{path}»:\n\n{}", dumps(one, 2, false)?),
        many => {
            let mut lines = vec![];
            for (i, item) in many.iter().take(50).enumerate() {
                lines.push(format!("{}) {}", i + 1, clip(&dumps(item, 0, false)?, 200)));
            }
            if many.len() > 50 {
                lines.push(format!("… и ещё {}", many.len() - 50));
            }
            format!("Найдено {} значений по пути «{path}»:\n{}", many.len(), lines.join("\n"))
        }
    };
    Ok(Out::text(text).data(found.into_iter().map(plain).collect()))
}

fn kind(value: &J) -> &'static str {
    match value {
        J::Null => "пусто",
        J::Bool(_) => "да/нет",
        J::Int(_) | J::Dec(_) | J::Float(_) => "число",
        J::Str(_) => "текст",
        J::List(_) => "список",
        J::Dict(_) => "объект",
    }
}

fn number(value: &J) -> Option<Dec> {
    match value {
        J::Int(n) => Dec::parse(n),
        J::Dec(d) => Some(d.clone()),
        _ => None,
    }
}

/// Отличия двух значений — готовыми строками.
fn diff(a: &J, b: &J, path: &str, depth: usize, out: &mut Vec<String>) -> Result<(), String> {
    if depth > MAX_DIFF_DEPTH {
        return Err("Слишком глубокая вложенность JSON".into());
    }
    let short = |v: &J, limit| dumps(v, 0, false).map(|s| clip(&s, limit));
    let place = if path.is_empty() { "(в корне)" } else { path };
    let field = |key: &str| if path.is_empty() { key.to_string() } else { format!("{path}.{key}") };
    if kind(a) != kind(b) {
        let (x, y) = (short(a, 20)?, short(b, 20)?);
        out.push(format!("тип {place}: {} ({x}) → {} ({y})", kind(a), kind(b)));
        return Ok(());
    }
    match (a, b) {
        (J::Str(x), J::Str(y)) => {
            if x != y {
                out.push(format!("изменено {place}: {} → {}", clip(x, 60), clip(y, 60)));
            }
        }
        (J::List(x), J::List(y)) => {
            for (i, (v, w)) in x.iter().zip(y).enumerate() {
                diff(v, w, &format!("{path}[{i}]"), depth + 1, out)?;
            }
            for (i, v) in x.iter().enumerate().skip(y.len()) {
                out.push(format!("удалено {path}[{i}]: {}", short(v, 60)?));
            }
            for (i, v) in y.iter().enumerate().skip(x.len()) {
                out.push(format!("добавлено {path}[{i}]: {}", short(v, 60)?));
            }
        }
        (J::Dict(x), J::Dict(y)) => {
            for (k, v) in x.iter().filter(|(k, _)| !y.contains_key(*k)) {
                out.push(format!("удалено {}: {}", field(k), short(v, 60)?));
            }
            for (k, w) in y {
                match x.get(k) {
                    None => out.push(format!("добавлено {}: {}", field(k), short(w, 60)?)),
                    Some(v) => diff(v, w, &field(k), depth + 1, out)?,
                }
            }
        }
        _ => {
            let same = match (a, b) {
                (J::Bool(x), J::Bool(y)) => x == y,
                _ => number(a) == number(b),
            };
            if !same {
                out.push(format!("изменено {place}: {} → {}", short(a, 60)?, short(b, 60)?));
            }
        }
    }
    Ok(())
}

fn json_diff(a: &A) -> Res {
    let (first, second) = (a.str("first"), a.str("second"));
    let (x, y) = if a.get("files").is_some() {
        if !first.is_empty() || !second.is_empty() {
            return Err("Передайте либо два файла, либо два текста — не всё сразу".into());
        }
        let [x, y] = a.files("files") else {
            return Err("Нужно ровно два файла для сравнения".into());
        };
        (x.text()?, y.text()?)
    } else {
        if first.is_empty() || second.is_empty() {
            return Err("Вставьте оба текста или приложите два JSON-файла".into());
        }
        (first.to_string(), second.to_string())
    };
    let (x, y) = (loads(&x)?, loads(&y)?);
    let mut changes = vec![];
    diff(&x, &y, "", 0, &mut changes)?;
    let count = changes.len();
    if count == 0 {
        return Ok(Out::text("Данные одинаковы. Числа сравниваются по значению: 1.0 и 1.00 — одно и то же.")
            .data(json!({"same": true, "changes": 0})));
    }
    if count > 400 {
        changes.truncate(400);
        changes.push(format!("… и ещё {} отличий", count - 400));
    }
    Ok(Out::text(format!("Отличий: {count}.\n{}", changes.join("\n")))
        .data(json!({"same": false, "changes": count})))
}

// ---- XML и конфигурации ------------------------------------------------------------------------------------------

/// Есть ли `<!DOCTYPE` или `<!ENTITY`, хотя бы с пробелами после «<!».
fn has_dtd(text: &str) -> bool {
    text.match_indices("<!").any(|(i, _)| {
        let word: String = text[i + 2..].trim_start_matches(is_space).chars().take(7).collect();
        let word = word.to_ascii_uppercase();
        word == "DOCTYPE" || word.starts_with("ENTITY")
    })
}

fn xml_format(a: &A) -> Res {
    let text = source_text(a, "XML")?;
    if has_dtd(&text) {
        return Err("В XML есть объявление DOCTYPE или ENTITY — из безопасности такие документы не разбираются".into());
    }
    // первое <?xml …?> снимается до разбора: кодировка в нём к уже прочитанному тексту не относится
    let start = text.trim_start_matches(is_space);
    let after = start.strip_prefix("<?xml").and_then(|r| r.find("?>").map(|i| &r[i + 2..]));
    let out = xml::parse(after.unwrap_or(&text))?.render(a.str("mode") == "pretty")?;
    let head = if after.is_some() { "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n" } else { "" };
    let result = format!("{head}{out}");
    Ok(Out::text(result.clone()).file("документ.xml", result.into_bytes()))
}

fn read_toml(text: &str) -> Result<J, String> {
    toml::loads(text).map_err(|e| {
        if e.starts_with("Слишком глубокая") {
            e
        } else {
            format!("Ошибка TOML: {}", crate::py::clip(&e, 300))
        }
    })
}

fn read_ini(text: &str) -> Result<J, String> {
    ini::loads(text).map_err(|e| format!("Не удалось разобрать INI: {e}"))
}

fn config_to_json(a: &A) -> Res {
    let text = source_text(a, "конфигурация")?;
    let name = a.file("file").map(|f| f.name.to_lowercase()).unwrap_or_default();
    let format = match a.str("format") {
        "auto" if name.ends_with(".toml") => "toml",
        "auto" if [".ini", ".cfg", ".conf"].iter().any(|e| name.ends_with(e)) => "ini",
        other => other,
    };
    let (value, kind) = match format {
        "toml" => (read_toml(&text)?, "TOML"),
        "ini" => (read_ini(&text)?, "INI"),
        _ => match read_toml(&text) {
            Ok(v) => (v, "TOML"),
            Err(toml) => match read_ini(&text) {
                Ok(v) => (v, "INI"),
                Err(ini) => {
                    let short = |e: &str| crate::py::clip(e, 120);
                    return Err(format!(
                        "Не удалось разобрать ни как TOML ({}), ни как INI ({})",
                        short(&toml),
                        short(&ini)
                    ));
                }
            },
        },
    };
    let body = dumps(&value, 2, a.bool("sort_keys"))?;
    let top = if let J::Dict(d) = &value { d.len() } else { 0 };
    let text = format!("Разобрано как {kind}. Разделов верхнего уровня: {top}.\n\n{body}");
    Ok(Out::text(text).file("конфиг.json", body.into_bytes()).data(plain(&value)))
}

// ---- диаграммы ---------------------------------------------------------------------------------------------------

fn chart_svg(a: &A) -> Res {
    let (header, rows) = source_table(a)?;
    let (kind, values_name) = (a.str("chart_type"), a.str("values"));
    let labels_name = strip(a.str("labels"));
    let value_index = need_col(&header, values_name)?;
    let label_index = if labels_name.is_empty() { None } else { Some(need_col(&header, labels_name)?) };
    let limit = a.int("limit").unwrap_or(20) as usize;
    let (mut items, mut skipped) = (Vec::<chart::Item>::new(), 0);
    for (i, row) in rows.iter().enumerate() {
        if items.len() >= limit {
            break;
        }
        let raw = &row[value_index];
        let Some(value) = Dec::from_cell(raw) else {
            if !strip(raw).is_empty() {
                let shown = crate::py::clip(strip(raw), 40);
                return Err(format!("В строке {} столбец «{values_name}» — не число: «{shown}»", i + 2));
            }
            skipped += 1;
            continue;
        };
        let label = label_index.map_or_else(|| (i + 1).to_string(), |l| strip(&row[l]).to_string());
        items.push((clip(&label, 40), value));
    }
    if items.is_empty() {
        return Err(format!("В столбце «{values_name}» нет ни одного числа"));
    }
    if kind == "pie" {
        if items.iter().any(|(_, v)| v.is_negative()) {
            return Err("Для круговой диаграммы числа должны быть нулём или положительными".into());
        }
        if items.iter().all(|(_, v)| v.is_zero()) {
            return Err("Сумма столбца равна нулю — круговая диаграмма не получится".into());
        }
    }
    let svg = chart::svg(kind, strip(a.str("title")), &items);
    let label = match kind {
        "line" => "Линейная",
        "pie" => "Круговая",
        _ => "Столбчатая",
    };
    let mut text = format!("{label} диаграмма из {} строк.", items.len());
    if skipped > 0 {
        text += &format!(" Пропущено пустых строк: {skipped}.");
    }
    let rest = rows.len() - items.len() - skipped;
    if rest > 0 {
        text += &format!(" Ещё не вошло строк: {rest}.");
    }
    text += " Файл «диаграмма.svg» открывается в браузере.";
    let data: Vec<Value> = items.iter().map(|(l, v)| json!({"label": l, "value": v.fixed()})).collect();
    Ok(Out::text(text)
        .table(&["Метка", "Значение"], items.iter().map(|(l, v)| vec![json!(l), json!(v.fixed())]).collect())
        .file("диаграмма.svg", svg.into_bytes())
        .data(json!({"chart": kind, "items": data})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::FileArg;
    use std::time::{Duration, Instant};

    fn call(tool: &str, args: Value) -> Value {
        crate::answer(&json!({"tool": format!("data.{tool}"), "args": args}))
    }

    fn error(tool: &str, args: Value) -> String {
        let a = call(tool, args);
        a["error"].as_str().unwrap_or_else(|| panic!("ошибки нет: {a}")).to_string()
    }

    fn sql(csv: &str, query: &str) -> Value {
        let file = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, csv);
        call("sql", json!({"files": [{"__file__": "t.csv", "b64": file}], "query": query}))
    }

    /// Срок SQL — 25 с, поэтому здесь свой, короткий.
    #[test]
    fn long_query_is_stopped() {
        let file = FileArg { name: "t.csv".into(), data: b"a\n1\n".to_vec() };
        let query = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";
        let start = Instant::now();
        let e = sql::run(&[file], query, "auto", Duration::from_millis(200)).err();
        assert_eq!(e.as_deref(), Some("Запрос не уложился в 0 с и остановлен"));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// Разрешено только чтение, каким бы путём запрос ни пытался писать.
    #[test]
    fn sql_only_reads() {
        for q in [
            "WITH x AS (SELECT 1) INSERT INTO t1 SELECT 5 FROM x",
            "WITH x AS (SELECT 1) REPLACE INTO t1 VALUES (1)",
            "SELECT * FROM pragma_journal_mode",
            "SELECT writefile('x', 'y')",
            "SELECT readfile('x')",
            "SELECT zeroblob(1000000000)",
        ] {
            let a = sql("a\n1\n", q);
            assert_eq!(a["ok"], false, "{q}: {a}");
        }
        assert_eq!(sql("a\n1\n", "SELECT load_extension('x')")["error"], "Запрос отклонён: функция load_extension отключена");
    }

    /// Того, что не помещается в JSON, в ответе нет: бесконечность — словом, чужие байты — ошибкой.
    #[test]
    fn sql_values_outside_json() {
        assert_eq!(sql("a\n1\n", "SELECT 1e999, -1e999, 1e999 - 1e999")["data"]["rows"], json!([["inf", "-inf", null]]));
        let e = sql("a\n1\n", "SELECT CAST(x'ff' AS TEXT) AS b")["error"].to_string();
        assert!(e.contains("в столбце «b» не текст UTF-8"), "{e}");
        let e = sql("a,A\n1,2\n", "SELECT 1")["error"].to_string();
        assert!(e.contains("Файл «t.csv»: таблица не загружена в SQLite: duplicate column name: A"), "{e}");
    }

    /// Целое длиннее 64 бит в `data` — точной строкой, а не приближённым числом.
    #[test]
    fn huge_integers_stay_exact() {
        let a = call("json_query", json!({"text": "[123456789012345678901234567890, 18446744073709551615]", "path": "[*]"}));
        assert_eq!(a["data"], json!(["123456789012345678901234567890", 18446744073709551615u64]));
        let e = error("json_format", json!({"text": format!("[{}]", "1".repeat(4301))}));
        assert!(e.starts_with("Некорректный JSON: Exceeds the limit (4300 digits)"), "{e}");
    }

    /// «1e999999999» в развёрнутом виде — гигабайт: ошибка до того, как память занята.
    #[test]
    fn giant_exponents_are_refused() {
        for n in ["1e999999999", "1e-999999999", "1e99999999999999999999"] {
            let e = error("json_format", json!({"text": format!("[{n}]")}));
            assert_eq!(e, format!("В JSON есть число со слишком большой степенью: {n}"));
        }
    }

    #[test]
    fn half_of_surrogate_pair_is_refused() {
        let e = error("json_format", json!({"text": "[\"\\ud83d\"]"}));
        assert!(e.starts_with("Ошибка JSON на строке 1, столбце 3: \\ud83d — половина"), "{e}");
    }

    /// Вложенность — понятной ошибкой, а не переполнением стека.
    #[test]
    fn deep_nesting_is_an_error() {
        let list = |n: usize| "[".repeat(n) + &"]".repeat(n);
        let xml = |n: usize| "<a>".repeat(n) + &"</a>".repeat(n);
        let json_error = "Слишком глубокая вложенность JSON";
        assert_eq!(call("json_format", json!({"text": list(490)}))["ok"], true);
        assert_eq!(error("json_format", json!({"text": list(600)})), json_error);
        assert_eq!(error("json_format", json!({"text": list(100_000)})), json_error);
        assert_eq!(call("json_diff", json!({"first": list(900), "second": list(900)}))["data"]["same"], true);
        assert_eq!(error("json_diff", json!({"first": list(999), "second": list(999)})), json_error);
        assert_eq!(call("xml_format", json!({"text": xml(900)}))["ok"], true);
        assert_eq!(error("xml_format", json!({"text": xml(100_000)})), "Слишком глубокая вложенность XML");
        for n in [600, 100_000] {
            let e = error("config_to_json", json!({"text": format!("a = {}", list(n)), "format": "toml"}));
            assert_eq!(e, "Слишком глубокая вложенность TOML");
        }
    }

    /// Дерево сущностей («миллиард смехов») и внешние файлы отклоняются до разбора.
    #[test]
    fn xml_entities_are_refused() {
        for text in ["<!DOCTYPE a><a/>", "<! \n doctype a><a/>", "<a><!ENTITY x SYSTEM 'file:///x'></a>"] {
            let e = error("xml_format", json!({"text": text}));
            assert!(e.contains("из безопасности такие документы не разбираются"), "{e}");
        }
    }
}
