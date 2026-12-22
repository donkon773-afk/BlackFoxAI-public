//! Раздел «Разработка» (hub_toolbox/tools_dev.py).

pub mod ip;
mod py_expr;
mod py_lit;
pub(crate) mod py_parse;
mod py_tok;
mod sources;
pub mod url;
pub mod when;

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::OnceLock;

use base64::Engine;
use bf_proto::pyjson;
use indexmap::IndexMap;
use num_bigint::BigUint;
use regex::Regex;
use serde_json::{json, Map, Value};
use unicode_general_category::{get_general_category, GeneralCategory};

use crate::py::{clip, py_str};
use crate::{catalog, Out, Res, A};
use ip::Ip;
use py_parse::{Def, Fail, Kind, Node};
use sources::text_sources;

const MAX_MATCHES: usize = 2000;

pub fn run(id: &str, a: &A) -> Option<Res> {
    Some(match id {
        "dev.python_check" => python_check(a),
        "dev.python_outline" => python_outline(a),
        "dev.count_lines" => count_lines(a),
        "dev.find_todos" => find_todos(a),
        "dev.secrets_scan" => secrets_scan(a),
        "dev.jwt_decode" => jwt_decode(a),
        "dev.url_parse" => url_parse(a),
        "dev.timestamp" => timestamp(a),
        "dev.version_compare" => version_compare(a),
        "dev.color" => color(a),
        "dev.subnet" => subnet(a),
        _ => return None,
    })
}

/// `str.isspace()`: у Python пробельные ещё и разделители \x1c–\x1f.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `str.strip()`.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// Значение десятичной цифры любой письменности: цифры идут в Unicode подряд, десятками.
fn digit(c: char) -> Option<u32> {
    if c.is_ascii() {
        return c.to_digit(10);
    }
    let decimal = |c: u32| char::from_u32(c).is_some_and(|c| get_general_category(c) == GeneralCategory::DecimalNumber);
    let c = c as u32;
    decimal(c).then(|| (1..).take_while(|i| decimal(c - i)).count() as u32 % 10)
}

/// Цифры других письменностей — обычными.
fn ascii_digits(s: &str) -> String {
    s.chars().map(|c| digit(c).and_then(|d| char::from_digit(d, 10)).unwrap_or(c)).collect()
}

/// `round(x, 2)`.
fn round2(x: f64) -> f64 {
    format!("{x:.2}").parse().unwrap_or(x)
}

/// `str.splitlines()`.
fn splitlines(s: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            out.push(&s[start..i]);
            start = i + c.len_utf8();
            if c == '\r' && it.peek().is_some_and(|(_, n)| *n == '\n') {
                it.next();
                start += 1;
            }
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

// ---- код Python ----------------------------------------------------------------------------------------------------

/// Имена из `\N{…}` сверить не с чем: таблицы имён Unicode здесь нет.
const NAMED: &str = "Имена символов вида \\N{…} не проверялись: они есть в коде, но справочника имён Unicode здесь нет.";

fn python_source(a: &A) -> Result<String, String> {
    match (a.json("code"), a.file("file")) {
        (Some(code), None) => Ok(code.as_str().unwrap_or("").into()),
        (None, Some(file)) => file.text(),
        _ => Err("Вставьте код Python или приложите один .py-файл".into()),
    }
}

fn python_check(a: &A) -> Res {
    let source = python_source(a)?;
    Ok(py_parse::with_tree(&source, |tree| match tree {
        Ok(tree) => {
            let lines = splitlines(&source).len();
            let mut text = format!("Синтаксис Python верный. Код не запускался. Строк: {lines}.");
            if tree.named {
                text = format!("{text}\n{NAMED}");
            }
            Out::text(text).data(json!({"valid": true, "lines": lines, "executed": false}))
        }
        Err(Fail::Syntax(e)) => {
            Out::text(format!("Ошибка синтаксиса в строке {}, позиции {}: {}.", e.line, e.offset, e.msg))
                .data(json!({"valid": false, "line": e.line, "offset": e.offset, "error": e.msg}))
        }
        Err(Fail::Deep) => {
            let message = "код содержит недопустимые символы или слишком глубокую вложенность";
            Out::text(format!("Не удалось проверить код: {message}"))
                .data(json!({"valid": false, "line": null, "offset": null, "error": message}))
        }
    }))
}

struct Item {
    name: String,
    kind: Kind,
    line: u32,
    end_line: u32,
    signature: String,
    depth: usize,
}

fn outline(nodes: &[Node], parents: &str, depth: usize, out: &mut Vec<Item>) {
    for node in nodes {
        if out.len() >= MAX_MATCHES {
            return;
        }
        match node {
            Node::Block(body) => outline(body, parents, depth, out),
            Node::Def(def) => {
                let Def { kind, name, params, line, end_line, body, .. } = &**def;
                let name = format!("{parents}{name}");
                let inner = format!("{name}.");
                let signature = if *kind == Kind::Class { String::new() } else { py_expr::params(params) };
                out.push(Item { name, kind: *kind, line: *line, end_line: *end_line, signature, depth });
                outline(body, &inner, depth + 1, out);
            }
        }
    }
}

fn python_outline(a: &A) -> Res {
    let source = python_source(a)?;
    let items = py_parse::with_tree(&source, |tree| match tree {
        Ok(tree) => {
            let mut items = vec![];
            outline(&tree.body, "", 0, &mut items);
            Ok(items)
        }
        Err(Fail::Syntax(e)) => Err(format!("Код не разобран: ошибка в строке {}: {}", e.line, e.msg)),
        Err(Fail::Deep) => Err("Код содержит недопустимые символы или слишком глубокую вложенность".into()),
    })?;
    if items.is_empty() {
        return Ok(Out::text("Классы и функции не найдены.").data(json!({"items": [], "count": 0})));
    }
    let (mut text, mut rows, mut data) = (String::from("Структура кода (классы и функции):"), vec![], vec![]);
    for x in &items {
        let Item { name, line, signature, depth, .. } = x;
        let (kind, title, shown) = match x.kind {
            Kind::Class => ("class", "Класс", format!("class {name}")),
            Kind::Function => ("function", "Функция", format!("def {name}({signature})")),
            Kind::Async => ("async_function", "Асинхронная функция", format!("async def {name}({signature})")),
        };
        text += &format!("\n{line:5}  {}{shown}", "  ".repeat(*depth));
        rows.push(vec![json!(line), json!(title), json!(name), json!(signature)]);
        data.push(json!({"name": name, "kind": kind, "line": line, "end_line": x.end_line, "signature": signature,
                         "depth": depth}));
    }
    if items.len() >= MAX_MATCHES {
        text += &format!("\nПоказаны первые {MAX_MATCHES} элементов.");
    }
    let count = data.len();
    let data: Value = json!({"items": data, "count": count});
    Ok(Out::text(text).table(&["Строка", "Тип", "Имя", "Аргументы"], rows).data(data))
}

// ---- текст и файлы -------------------------------------------------------------------------------------------------

const C_LIKE: (&[&str], Option<(&str, &str)>) = (&["//"], Some(("/*", "*/")));

/// Язык по имени файла.
fn language(name: &str) -> &'static str {
    let base = name.rsplit('/').next().unwrap_or("").rsplit(':').next().unwrap_or("").to_lowercase();
    match base.as_str() {
        "dockerfile" => return "Dockerfile",
        "makefile" => return "Makefile",
        "rakefile" | "gemfile" => return "Текст",
        _ => {}
    }
    // точки в начале имени расширением не считаются
    let ext = base.trim_start_matches('.').rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        "py" | "pyw" => "Python",
        "js" | "mjs" | "cjs" | "jsx" => "JavaScript",
        "ts" | "tsx" => "TypeScript",
        "java" => "Java",
        "c" => "C",
        "h" => "C/C++",
        "cpp" | "cc" | "cxx" | "hpp" => "C++",
        "cs" => "C#",
        "go" => "Go",
        "rs" => "Rust",
        "php" => "PHP",
        "swift" => "Swift",
        "kt" | "kts" => "Kotlin",
        "css" => "CSS",
        "scss" => "SCSS",
        "sql" => "SQL",
        "sh" | "bash" => "Shell",
        "ps1" => "PowerShell",
        "html" | "htm" => "HTML",
        "xml" => "XML",
        "yaml" | "yml" => "YAML",
        "json" => "JSON",
        "md" => "Markdown",
        "toml" => "TOML",
        "ini" | "cfg" => "INI",
        "txt" => "Текст",
        _ => "Другие",
    }
}

/// Начала строчных комментариев и границы блочных.
fn comments(language: &str) -> (&'static [&'static str], Option<(&'static str, &'static str)>) {
    match language {
        "Python" | "Shell" | "YAML" | "TOML" => (&["#"], None),
        "PowerShell" => (&["#"], Some(("<#", "#>"))),
        "INI" => (&["#", ";"], None),
        "JavaScript" | "TypeScript" | "Java" | "C" | "C/C++" | "C++" | "C#" | "Go" | "Rust" | "Swift" | "Kotlin"
        | "SCSS" => C_LIKE,
        "PHP" => (&["//", "#"], C_LIKE.1),
        "CSS" => (&[], C_LIKE.1),
        "SQL" => (&["--"], C_LIKE.1),
        "HTML" | "XML" => (&[], Some(("<!--", "-->"))),
        _ => (&[], None),
    }
}

/// Строк всего, с кодом, с комментариями, пустых.
fn line_counts(text: &str, language: &str) -> [usize; 4] {
    let (markers, block) = comments(language);
    let mut n = [0; 4];
    let mut inside = false;
    for line in splitlines(text) {
        n[0] += 1;
        let line = strip(line);
        // остаток строки после блочного комментария — уже код
        let after = |rest: &str| if strip(rest).is_empty() { 2 } else { 1 };
        let (open, close) = block.unwrap_or(("", ""));
        let kind = if line.is_empty() {
            3
        } else if inside {
            match line.split_once(close) {
                Some((_, rest)) => {
                    inside = false;
                    after(rest)
                }
                None => 2,
            }
        } else if markers.iter().any(|m| line.starts_with(m)) {
            2
        } else if let Some(rest) = line.strip_prefix(open).filter(|_| block.is_some()) {
            match rest.split_once(close) {
                Some((_, rest)) => after(rest),
                None => {
                    inside = true;
                    2
                }
            }
        } else {
            1
        };
        n[kind] += 1;
    }
    n
}

fn count_lines(a: &A) -> Res {
    let (sources, skipped) = text_sources(a)?;
    // последнее число — файлов
    let mut languages: IndexMap<&str, [usize; 5]> = IndexMap::new();
    let mut total = [0; 5];
    for (name, text) in &sources {
        let language = language(name);
        let [lines, code, comments, blank] = line_counts(text, language);
        let counts = languages.entry(language).or_default();
        for (i, n) in [lines, code, comments, blank, 1].into_iter().enumerate() {
            counts[i] += n;
            total[i] += n;
        }
    }
    // Python считает файлы в итоге дважды: списком и по языкам. Ответ сохранён, ошибка названа в отчёте переноса
    total[4] += sources.len();
    let mut sorted: Vec<_> = languages.iter().collect();
    sorted.sort_by_key(|(name, n)| (std::cmp::Reverse(n[0]), **name));
    let row = |name: &str, n: &[usize; 5]| vec![json!(name), json!(n[4]), json!(n[0]), json!(n[1]), json!(n[2]), json!(n[3])];
    let mut rows: Vec<_> = sorted.into_iter().map(|(name, n)| row(name, n)).collect();
    rows.push(row("Всего", &total));
    let mut text = format!(
        "Всего строк: {}; код: {}; комментарии: {}; пустые: {}. Текстовых файлов: {}.",
        total[0], total[1], total[2], total[3], total[4]
    );
    if skipped > 0 {
        text += &format!(" Пропущено бинарных файлов: {skipped}.");
    }
    let named = |n: &[usize; 5]| json!({"lines": n[0], "code": n[1], "comments": n[2], "blank": n[3], "files": n[4]});
    let by_language: Map<String, Value> = languages.iter().map(|(k, n)| (k.to_string(), named(n))).collect();
    Ok(Out::text(text)
        .table(&["Язык", "Файлов", "Строк", "Код", "Комментарии", "Пустые"], rows)
        .data(json!({"total": named(&total), "languages": by_language, "skipped": skipped})))
}

/// `\w` и `\s` Python отличаются от крейта regex: сюда входят все числовые знаки и разделители \x1c–\x1f.
const W: &str = r"[\p{L}\p{N}_]";
const S: &str = r"\s\x1c-\x1f";

fn find_todos(a: &A) -> Res {
    let (sources, skipped) = text_sources(a)?;
    let markers: Vec<&str> = a.str("markers").split(',').map(strip).filter(|m| !m.is_empty()).collect();
    if markers.is_empty() || markers.len() > 20 || markers.iter().any(|m| m.chars().count() > 30) {
        return Err("Укажите от 1 до 20 коротких меток через запятую".into());
    }
    let any = markers.iter().map(|m| regex::escape(m)).collect::<Vec<_>>().join("|");
    let bad = |e: String| format!("Не удалось составить поиск по меткам: {e}");
    let quick = Regex::new(&format!("(?i){any}")).map_err(|e| bad(e.to_string()))?;
    let exact = fancy_regex::Regex::new(&format!("(?i)(?<!{W})({any})(?!{W})")).map_err(|e| bad(e.to_string()))?;
    let (mut found, mut rows, mut truncated) = (vec![], vec![], false);
    'files: for (name, text) in &sources {
        for (i, line) in splitlines(text).into_iter().enumerate() {
            if !quick.is_match(line) {
                continue;
            }
            let Ok(Some(m)) = exact.captures(line) else { continue };
            if found.len() >= MAX_MATCHES {
                truncated = true;
                break 'files;
            }
            let marker = m.get(1).map_or("", |m| m.as_str()).to_uppercase();
            let shown = clip(strip(line), 500);
            rows.push(vec![json!(name), json!(i + 1), json!(marker), json!(shown)]);
            found.push(json!({"file": name, "line": i + 1, "marker": marker, "text": shown}));
        }
    }
    let text = if found.is_empty() {
        format!("Метки {} не найдены.", markers.join(", "))
    } else {
        let part = if truncated { format!(" (показаны первые {MAX_MATCHES})") } else { String::new() };
        let bin = if skipped > 0 { format!(" Бинарных файлов пропущено: {skipped}.") } else { String::new() };
        format!("Найдено меток: {}{part}.{bin}", found.len())
    };
    Ok(Out::text(text)
        .table(&["Файл", "Строка", "Метка", "Текст"], rows)
        .data(json!({"count": found.len(), "items": found, "truncated": truncated, "skipped": skipped})))
}

/// Известные виды секретов; `<b>` — граница слова `\b`.
const SECRETS: [(&str, &str); 9] = [
    ("GitHub", r"<b>(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,255}<b>|<b>github_pat_[A-Za-z0-9_]{20,255}<b>"),
    ("AWS", r"<b>(?:AKIA|ASIA)[0-9A-Z]{16}<b>"),
    ("Google API", r"<b>AIza[0-9A-Za-z_-]{35}<b>"),
    ("Slack", r"<b>xox[baprs]-[0-9A-Za-z-]{10,}<b>"),
    ("OpenAI или похожий ключ", r"<b>sk-[A-Za-z0-9_-]{16,}<b>"),
    ("JWT", r"<b>eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{2,}\.[A-Za-z0-9_-]{2,}<b>"),
    ("Bearer-токен", r"(?i)<b>Bearer[<s>]+[A-Za-z0-9._~+/=-]{8,}"),
    ("Закрытый ключ", r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP )?PRIVATE KEY-----"),
    (
        "Ключ, токен или пароль",
        concat!(
            r"(?i)<b>(?:api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|secret|password|passwd|pwd)<b>",
            r#"[<s>]*[:=][<s>]*(?:"([^"\r\n]{3,})"|'([^'\r\n]{3,})'|([^<s>,;"']{3,}))"#
        ),
    ),
];

struct Secrets {
    /// Быстрый отбор строк: те же выражения без границ слов.
    quick: regex::RegexSet,
    exact: Vec<fancy_regex::Regex>,
}

fn secrets() -> &'static Secrets {
    static ALL: OnceLock<Secrets> = OnceLock::new();
    ALL.get_or_init(|| {
        let edge = format!("(?:(?<={W})(?!{W})|(?<!{W})(?={W}))");
        let quick = SECRETS.iter().map(|(_, p)| p.replace("<b>", "").replace("<s>", S));
        let exact = SECRETS.iter().map(|(_, p)| {
            let mut b = fancy_regex::RegexBuilder::new(&p.replace("<b>", &edge).replace("<s>", S));
            b.backtrack_limit(100_000_000).build().expect("выражение проверено тестом")
        });
        Secrets { quick: regex::RegexSet::new(quick).expect("выражение проверено тестом"), exact: exact.collect() }
    })
}

fn mask(value: &str) -> String {
    let v: Vec<char> = strip(value).chars().collect();
    if v.len() > 8 {
        let part = |v: &[char]| v.iter().collect::<String>();
        return format!("{}…{}", part(&v[..4]), part(&v[v.len() - 4..]));
    }
    "••••".into()
}

fn secrets_scan(a: &A) -> Res {
    let (sources, skipped) = text_sources(a)?;
    let all = secrets();
    let (mut found, mut rows, mut truncated) = (vec![], vec![], false);
    let mut seen = HashSet::new();
    'files: for (name, text) in &sources {
        for (i, line) in splitlines(text).into_iter().enumerate() {
            for k in all.quick.matches(line) {
                for m in all.exact[k].captures_iter(line).map_while(Result::ok) {
                    let Some(value) = (1..m.len()).find_map(|g| m.get(g)).or(m.get(0)) else { continue };
                    if !seen.insert((name, i, value.start(), value.end())) {
                        continue;
                    }
                    if found.len() >= MAX_MATCHES {
                        truncated = true;
                        break 'files;
                    }
                    let (kind, masked) = (SECRETS[k].0, mask(value.as_str()));
                    rows.push(vec![json!(name), json!(i + 1), json!(kind), json!(masked)]);
                    found.push(json!({"file": name, "line": i + 1, "type": kind, "masked": masked}));
                }
            }
        }
    }
    let mut text = if found.is_empty() {
        "Известные ключи, токены и пароли не найдены. Это не гарантирует отсутствие секретов неизвестного формата."
            .to_string()
    } else {
        format!(
            "Найдено возможных секретов: {}. Значения замаскированы; проверьте файлы и отзовите раскрытые ключи.",
            found.len()
        )
    };
    if truncated {
        text += &format!(" Показаны первые {MAX_MATCHES} совпадений.");
    }
    if skipped > 0 {
        text += &format!(" Бинарных файлов пропущено: {skipped}.");
    }
    Ok(Out::text(text)
        .table(&["Файл", "Строка", "Тип", "Замаскированное значение"], rows)
        .data(json!({"count": found.len(), "items": found, "truncated": truncated, "skipped": skipped})))
}

// ---- JWT, URL, время -----------------------------------------------------------------------------------------------

fn jwt_part(part: &str, label: &str) -> Result<Map<String, Value>, String> {
    if part.is_empty() || !part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
        return Err(format!("JWT повреждён: неверные символы в части «{label}»"));
    }
    // лишние биты последнего знака Python не проверяет
    let lenient = base64::engine::GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireNone);
    let raw = base64::engine::GeneralPurpose::new(&base64::alphabet::URL_SAFE, lenient).decode(part);
    match raw.ok().and_then(|raw| serde_json::from_slice(&raw).ok()) {
        Some(Value::Object(o)) => Ok(o),
        Some(_) => Err(format!("JWT повреждён: {label} должна быть JSON-объектом")),
        None => Err(format!("JWT повреждён: не удалось прочитать {label}")),
    }
}

/// `sort_keys=True`: ключи по порядку на всех уровнях.
fn sorted(v: &Value) -> Value {
    match v {
        Value::Array(a) => a.iter().map(sorted).collect(),
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|k| (k.clone(), sorted(&o[k]))).collect())
        }
        v => v.clone(),
    }
}

fn jwt_decode(a: &A) -> Res {
    let parts: Vec<&str> = strip(a.str("token")).split('.').collect();
    let [header, payload, signature] = parts[..] else {
        return Err("JWT должен состоять из трёх частей, разделённых точками".into());
    };
    let header = jwt_part(header, "заголовок")?;
    let payload = jwt_part(payload, "полезная нагрузка")?;
    let mut dates = Map::new();
    for claim in ["iat", "exp", "nbf"] {
        if let Some(t) = payload.get(claim).and_then(Value::as_f64) {
            let date = when::from_unix(t).map_or("Некорректная дата".into(), |t| when::iso(&t));
            dates.insert(claim.into(), json!(date));
        }
    }
    let warning = "Внимание: подпись НЕ проверена. Эти данные мог подделать кто угодно; для входа и прав доступа их \
                   использовать нельзя.";
    let payload = Value::Object(payload);
    let mut text = format!(
        "{warning}\nАлгоритм: {}.\nПолезная нагрузка:\n{}",
        header.get("alg").map_or("не указан".into(), py_str),
        pyjson::to_string_indent(&sorted(&payload), 2).unwrap_or_default()
    );
    for (claim, date) in &dates {
        text += &format!("\n{claim}: {}", py_str(date));
    }
    Ok(Out::text(text).data(json!({"header": header, "payload": payload, "dates": dates,
        "signature_present": !signature.is_empty(), "signature_verified": false, "warning": warning})))
}

fn url_parse(a: &A) -> Res {
    let value = strip(a.str("url"));
    if value.chars().any(|c| (c as u32) < 32) {
        return Err("URL содержит служебные символы".into());
    }
    let bad = |e: String| format!("Неверный URL: {}", clip(&e, 160));
    let u = url::split(value, "").map_err(bad)?;
    let port = u.port().map_err(bad)?;
    let host = u.host().filter(|_| !u.scheme.is_empty());
    let host = host.ok_or("Нужен абсолютный URL со схемой и именем узла, например https://example.com/path")?;
    if u.query.matches('&').count() >= 1000 {
        return Err("В запросе URL больше 1000 параметров".into());
    }
    let pairs = url::query_pairs(&u.query);
    let count = pairs.len();
    let mut query: IndexMap<String, Vec<String>> = IndexMap::new();
    for (k, v) in pairs {
        query.entry(k).or_default().push(v);
    }
    let query = json!(query.into_iter().map(|(k, v)| (k, json!(v))).collect::<Map<_, _>>());
    let path = if u.path.is_empty() { "/" } else { &u.path };
    let (username, password) = u.login().map_or((None, None), |(name, password)| (Some(name), password));
    let dash = |s: &str| json!(if s.is_empty() { "—" } else { s });
    let shown_port = port.map_or(json!("по умолчанию"), |p| json!(p));
    let mut text = format!(
        "Схема: {}\nУзел: {host}\nПорт: {}\nПуть: {path}\nПараметров запроса: {count}",
        u.scheme,
        py_str(&shown_port)
    );
    if password.is_some() {
        text += "\nПароль из адреса скрыт.";
    }
    let rows = vec![
        vec![json!("Схема"), json!(u.scheme)],
        vec![json!("Узел"), json!(host)],
        vec![json!("Порт"), shown_port],
        vec![json!("Путь"), json!(path)],
        vec![json!("Параметры запроса"), json!(pyjson::to_string(&query).unwrap_or_default())],
        vec![json!("Фрагмент"), dash(&u.fragment)],
        vec![json!("Пользователь"), dash(username.unwrap_or(""))],
        vec![json!("Пароль в URL"), json!(if password.is_some() { "есть (скрыт)" } else { "нет" })],
    ];
    Ok(Out::text(text).table(&["Часть URL", "Значение"], rows).data(json!({"scheme": u.scheme, "host": host,
        "port": port, "path": path, "query": query, "fragment": u.fragment, "username": username,
        "has_password": password.is_some()})))
}

/// Число с точкой или без неё, без порядка.
fn is_plain_number(s: &str) -> bool {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (whole, part) = body.split_once('.').unwrap_or((body, ""));
    whole.len() + part.len() > 0 && whole.chars().chain(part.chars()).all(|c| c.is_ascii_digit())
}

fn timestamp(a: &A) -> Res {
    let raw = strip(a.str("value"));
    let value = ascii_digits(raw);
    let read = || -> Option<(f64, chrono::DateTime<chrono::Utc>, &str)> {
        if !is_plain_number(&value) {
            let iso = match raw.strip_suffix(['Z', 'z']) {
                Some(s) => when::parse_iso(&format!("{s}+00:00")),
                None => when::parse_iso(raw),
            }?;
            return Some((when::unix(&iso), iso, "datetime"));
        }
        let number: f64 = value.parse().ok()?;
        let milli = a.str("unit") == "milliseconds" || a.str("unit") == "auto" && number.abs() >= 1e11;
        let number = if milli { number / 1000.0 } else { number };
        Some((number, when::from_unix(number)?, if milli { "milliseconds" } else { "seconds" }))
    };
    let (number, moment, source) = read().ok_or(
        "Укажите Unix-время в секундах или дату в формате ISO, например 2026-11-30T12:00:00Z",
    )?;
    let unix = if number.fract() == 0.0 { json!(number as i64) } else { json!(number) };
    let milliseconds = (number * 1000.0).round_ties_even() as i64;
    let iso = when::iso(&moment);
    let text =
        format!("Unix-время: {} с\nВ миллисекундах: {milliseconds}\nДата и время UTC: {iso}", py_str(&unix));
    let rows = vec![
        vec![json!("Unix, секунды"), unix.clone()],
        vec![json!("Unix, миллисекунды"), json!(milliseconds)],
        vec![json!("ISO 8601, UTC"), json!(iso)],
    ];
    Ok(Out::text(text)
        .table(&["Формат", "Значение"], rows)
        .data(json!({"unix": unix, "milliseconds": milliseconds, "iso_utc": iso, "source": source})))
}

// ---- версии --------------------------------------------------------------------------------------------------------

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Token {
    Number(BigUint),
    Word(String),
}

/// Порядок вариантов — порядок версий: 1.0-rc1 < 1.0 < 1.0.post1.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Pre(i8, Vec<BigUint>, Vec<Token>),
    Final,
    Post(Vec<BigUint>, Vec<Token>),
}

fn version(value: &str) -> Result<(Vec<BigUint>, Phase), String> {
    static WHOLE: OnceLock<[Regex; 3]> = OnceLock::new();
    let [whole, tail, token] = WHOLE.get_or_init(|| {
        [
            r"\A(\d+(?:[._-]\d+)*)([A-Za-z0-9._-]*)\z",
            r"\A[._-]*[A-Za-z0-9]+(?:[._-]+[A-Za-z0-9]+)*\z",
            r"[a-z]+|\d+",
        ]
        .map(|p| Regex::new(p).expect("выражение проверено тестом"))
    });
    let value = strip(value);
    if value.is_empty() || value.chars().any(|c| is_space(c) || (c as u32) < 32) {
        return Err("Версия должна быть одной непустой строкой без пробелов".into());
    }
    let value = value.strip_prefix(['v', 'V']).unwrap_or(value);
    // сведения о сборке после плюса не влияют на порядок версий
    let value = value.split('+').next().unwrap_or("");
    let m = whole
        .captures(value)
        .ok_or_else(|| format!("Неверная версия «{}»: нужна форма вроде 1.2.3 или 2.0-rc1", clip(value, 80)))?;
    let number = |s: &str| ascii_digits(s).parse::<BigUint>().unwrap_or_default();
    let release = m[1].split(['.', '_', '-']).map(number).collect();
    let suffix = m[2].to_ascii_lowercase();
    if suffix.is_empty() {
        return Ok((release, Phase::Final));
    }
    if !tail.is_match(&suffix) {
        return Err(format!("Неверная версия «{}»", clip(value, 80)));
    }
    let mut tokens = token.find_iter(&suffix).map(|t| t.as_str());
    let first = tokens.next().unwrap_or("");
    let (mut numbers, mut generic) = (vec![], vec![]);
    for t in tokens {
        if t.starts_with(|c: char| c.is_ascii_digit()) {
            numbers.push(number(t));
            generic.push(Token::Number(number(t)));
        } else {
            generic.push(Token::Word(t.into()));
        }
    }
    if numbers.is_empty() {
        numbers.push(BigUint::default());
    }
    let rank = match first {
        "post" | "rev" | "r" => return Ok((release, Phase::Post(numbers, generic))),
        "dev" => 0,
        "a" | "alpha" => 1,
        "b" | "beta" => 2,
        "rc" | "pre" | "preview" => 3,
        _ => -1,
    };
    Ok((release, Phase::Pre(rank, numbers, generic)))
}

fn version_compare(a: &A) -> Res {
    let (first, second) = (a.str("first"), a.str("second"));
    let (mut left, left_phase) = version(first)?;
    let (mut right, right_phase) = version(second)?;
    let size = left.len().max(right.len());
    left.resize(size, BigUint::default());
    right.resize(size, BigUint::default());
    let order = left.cmp(&right).then(left_phase.cmp(&right_phase));
    let relation = match order {
        Ordering::Less => "меньше",
        Ordering::Greater => "больше",
        Ordering::Equal => "равна",
    };
    Ok(Out::text(format!("Версия «{first}» {relation} версии «{second}»."))
        .data(json!({"first": first, "second": second, "comparison": order as i8, "relation": relation})))
}

// ---- цвет ----------------------------------------------------------------------------------------------------------

struct Color {
    rgb: [u8; 3],
    alpha: f64,
}

fn number(s: &str) -> Option<f64> {
    catalog::py_float(&ascii_digits(s)).filter(|v| v.is_finite())
}

fn hls_to_rgb(h: f64, l: f64, s: f64) -> [f64; 3] {
    if s == 0.0 {
        return [l; 3];
    }
    let m2 = if l <= 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let m1 = 2.0 * l - m2;
    const THIRD: f64 = 1.0 / 3.0;
    [h + THIRD, h, h - THIRD].map(|hue| {
        let hue = hue.rem_euclid(1.0);
        if hue < 1.0 / 6.0 {
            m1 + (m2 - m1) * hue * 6.0
        } else if hue < 0.5 {
            m2
        } else if hue < 2.0 / 3.0 {
            m1 + (m2 - m1) * (2.0 / 3.0 - hue) * 6.0
        } else {
            m1
        }
    })
}

/// Тон, светлота, насыщенность.
fn rgb_to_hls([r, g, b]: [f64; 3]) -> [f64; 3] {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (sum, range) = (max + min, max - min);
    let l = sum / 2.0;
    if min == max {
        return [0.0, l, 0.0];
    }
    let s = if l <= 0.5 { range / sum } else { range / (2.0 - max - min) };
    let part = |c| (max - c) / range;
    let h = if r == max {
        part(b) - part(g)
    } else if g == max {
        2.0 + part(r) - part(b)
    } else {
        4.0 + part(g) - part(r)
    };
    [(h / 6.0).rem_euclid(1.0), l, s]
}

fn parse_color(value: &str) -> Result<Color, String> {
    static FUNCTION: OnceLock<Regex> = OnceLock::new();
    let value = strip(value);
    let digits = value.strip_prefix('#').unwrap_or(value);
    if (3..=8).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_hexdigit()) {
        let digits = if digits.len() < 5 { digits.chars().flat_map(|c| [c, c]).collect() } else { digits.to_string() };
        if digits.len() != 6 && digits.len() != 8 {
            return Err("HEX-цвет должен содержать 3, 4, 6 или 8 цифр".into());
        }
        let byte = |i: usize| u8::from_str_radix(&digits[i..i + 2], 16).unwrap_or(0);
        let alpha = if digits.len() == 8 { f64::from(byte(6)) / 255.0 } else { 1.0 };
        return Ok(Color { rgb: [byte(0), byte(2), byte(4)], alpha });
    }
    let function = FUNCTION
        .get_or_init(|| Regex::new(r"(?i)\A(rgba?|hsla?)\((.*)\)\z").expect("выражение проверено тестом"));
    let m = function
        .captures(value)
        .ok_or("Цвет должен быть в формате #RRGGBB, rgb(255, 0, 0) или hsl(0, 100%, 50%)")?;
    let split = |c: char| c == ',' || c == '/' || is_space(c);
    let parts: Vec<&str> = m[2].split(split).filter(|p| !p.is_empty()).collect();
    if parts.len() != 3 && parts.len() != 4 {
        return Err("В цвете должно быть три компонента и, при необходимости, прозрачность".into());
    }
    let read = || -> Option<Color> {
        let alpha = match parts.get(3) {
            None => 1.0,
            Some(p) => match p.strip_suffix('%') {
                Some(p) => number(p)? / 100.0,
                None => number(p)?,
            },
        };
        if !(0.0..=1.0).contains(&alpha) {
            return None;
        }
        let mut rgb = [0; 3];
        if m[1].to_lowercase().starts_with("rgb") {
            for (c, p) in rgb.iter_mut().zip(&parts) {
                *c = number(p).filter(|v| (0.0..=255.0).contains(v))?.round_ties_even() as u8;
            }
            return Some(Color { rgb, alpha });
        }
        let hue = number(parts[0].strip_suffix("deg").unwrap_or(parts[0]))?;
        let percent = |p: &str| number(p.strip_suffix('%')?).filter(|v| (0.0..=100.0).contains(v));
        let (saturation, lightness) = (percent(parts[1])?, percent(parts[2])?);
        let color = hls_to_rgb(hue.rem_euclid(360.0) / 360.0, lightness / 100.0, saturation / 100.0);
        Some(Color { rgb: color.map(|c| (c * 255.0).round_ties_even() as u8), alpha })
    };
    read().ok_or("Неверные числа в цвете: RGB — от 0 до 255, HSL — H в градусах, S и L от 0% до 100%".into())
}

impl Color {
    fn hex(&self) -> String {
        let [r, g, b] = self.rgb;
        let alpha = (self.alpha * 255.0).round_ties_even() as u8;
        format!("#{r:02X}{g:02X}{b:02X}") + &if self.alpha < 1.0 { format!("{alpha:02X}") } else { String::new() }
    }

    fn hsl(&self) -> [f64; 3] {
        let [h, l, s] = rgb_to_hls(self.rgb.map(|c| f64::from(c) / 255.0));
        [h * 360.0, s * 100.0, l * 100.0].map(round2)
    }

    fn describe(&self) -> Map<String, Value> {
        let (hex, rgb, alpha, hsl) = (self.hex(), self.rgb, self.alpha, self.hsl());
        let Value::Object(o) = json!({"hex": hex, "rgb": rgb, "alpha": alpha, "hsl": hsl}) else { unreachable!() };
        o
    }

    /// Непрозрачный цвет на этом фоне.
    fn over(&self, background: [u8; 3]) -> [u8; 3] {
        let mix = |i: usize| f64::from(self.rgb[i]) * self.alpha + f64::from(background[i]) * (1.0 - self.alpha);
        [0, 1, 2].map(|i| mix(i).round_ties_even() as u8)
    }
}

fn luminance(rgb: [u8; 3]) -> f64 {
    let [r, g, b] = rgb.map(|c| f64::from(c) / 255.0).map(|c| {
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn color(a: &A) -> Res {
    let foreground = parse_color(a.str("color"))?;
    let background = parse_color(a.str("background"))?;
    let under = background.over([255; 3]);
    let (x, y) = (luminance(foreground.over(under)), luminance(under));
    let ratio = (x.max(y) + 0.05) / (x.min(y) + 0.05);
    let ([r, g, b], [h, s, l], hex) = (foreground.rgb, foreground.hsl(), foreground.hex());
    let enough = |least| if ratio >= least { "достаточно" } else { "недостаточно" };
    let text = format!(
        "Цвет: {hex}; RGB({r}, {g}, {b}); HSL({h:.2}°, {s:.2}%, {l:.2}%).\nКонтраст с {}: {ratio:.2}:1. Обычный текст: \
         {}; крупный текст: {}.",
        background.hex(),
        enough(4.5),
        enough(3.0)
    );
    let mut data = foreground.describe();
    data.insert("background".into(), json!(background.describe()));
    data.insert("contrast".into(), json!(round2(ratio)));
    data.insert("normal_text".into(), json!(ratio >= 4.5));
    data.insert("large_text".into(), json!(ratio >= 3.0));
    let rows = vec![
        vec![json!("HEX"), json!(hex)],
        vec![json!("RGB"), json!(foreground.rgb)],
        vec![json!("HSL"), json!([h, s, l])],
        vec![json!("Контраст"), json!(format!("{ratio:.2}:1"))],
    ];
    Ok(Out::text(text).table(&["Показатель", "Значение"], rows).data(Value::Object(data)))
}

// ---- подсеть -------------------------------------------------------------------------------------------------------

/// Целое любой величины: больше u64 в JSON этого пакета — только дробным числом.
fn big(n: &BigUint) -> Value {
    u64::try_from(n).map_or_else(|_| json!(n.to_string().parse::<f64>().unwrap_or(f64::MAX)), |n| json!(n))
}

fn subnet(a: &A) -> Res {
    let value = strip(a.str("network"));
    let net = ip::network(value).ok_or_else(|| {
        let e = format!("{} does not appear to be an IPv4 or IPv6 network", py_expr::repr(value));
        format!("Неверная подсеть: {}", clip(&e, 180))
    })?;
    let p = net.prefix;
    let (last, mask, wildcard, total) = match &net.address {
        Ip::V4(v) => {
            let mask = ip::mask_v4(p);
            (Ip::V4(v | !mask), Ip::V4(mask), Some(Ip::V4(!mask)), BigUint::from(1u8) << (32 - p))
        }
        Ip::V6(v, _) => {
            let mask = ip::mask_v6(p);
            (Ip::V6(v | !mask, None), Ip::V6(mask, None), None, BigUint::from(1u8) << (128 - p))
        }
    };
    let (first_host, last_host, usable) = match (&net.address, &last) {
        (Ip::V4(a), Ip::V4(b)) if p < 31 => (Ip::V4(a + 1), Ip::V4(b - 1), &total - 2u8),
        _ => (net.address.clone(), last.clone(), total.clone()),
    };
    let version = if wildcard.is_some() { 4 } else { 6 };
    let [network, mask, first_host, last_host] = [&net.address, &mask, &first_host, &last_host].map(Ip::to_string);
    let wildcard = wildcard.map(|w| w.to_string());
    let broadcast = wildcard.as_ref().map(|_| last.to_string());
    let cidr = format!("{network}/{p}");
    let text = format!(
        "Сеть: {cidr}\nМаска: {mask}\nДиапазон: {first_host} — {last_host}\nВсего адресов: {total}; доступно узлам: \
         {usable}"
    );
    let mut rows = vec![
        vec![json!("Сеть"), json!(cidr)],
        vec![json!("Маска"), json!(mask)],
        vec![json!("Первый адрес"), json!(first_host)],
        vec![json!("Последний адрес"), json!(last_host)],
        vec![json!("Всего адресов"), big(&total)],
        vec![json!("Доступно узлам"), big(&usable)],
    ];
    for (name, v) in [("Обратная маска", &wildcard), ("Широковещательный", &broadcast)] {
        rows.extend(v.as_ref().map(|v| vec![json!(name), json!(v)]));
    }
    Ok(Out::text(text).table(&["Показатель", "Значение"], rows).data(json!({"network": network, "prefix": p,
        "cidr": cidr, "version": version, "netmask": mask, "wildcard": wildcard, "broadcast": broadcast,
        "first_host": first_host, "last_host": last_host, "total_addresses": big(&total),
        "usable_hosts": big(&usable)})))
}
