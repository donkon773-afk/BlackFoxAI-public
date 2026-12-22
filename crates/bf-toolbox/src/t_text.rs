//! Раздел «Текст» (hub_toolbox/tools_text.py).

mod codec;
mod diff;
mod html5;
pub mod pyre;
pub mod uni;

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Duration;

use serde_json::{json, Map, Value};
use sha2::Digest;

use crate::{Out, Res, A};
use pyre::{Bad, Rx};

pub fn run(id: &str, a: &A) -> Option<Res> {
    Some(match id {
        "text.stats" => stats(a),
        "text.diff" => diff_texts(a),
        "text.regex" => regex(a),
        "text.lines" => lines(a),
        "text.case" => case(a),
        "text.translit" => translit(a),
        "text.encode" => encode(a),
        "text.hash" => hash(a),
        "text.password" => password(a),
        "text.uuid" => uuid(a),
        "text.markdown_toc" => toc(a),
        "text.extract" => extract(a),
        "text.compare_lists" => compare_lists(a),
        _ => return None,
    })
}

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

/// Без повторов, в порядке первого появления.
fn unique<T: Eq + std::hash::Hash + Clone>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut seen = HashSet::new();
    items.into_iter().filter(|x| seen.insert(x.clone())).collect()
}

fn stats(a: &A) -> Res {
    let text = a.str("text");
    let count = |f: fn(char) -> bool| text.chars().filter(|c| f(*c)).count();
    let words = uni::split(text).count();
    // абзацы разделяет пустая строка: в промежутке между словами два перевода строки и больше
    let gaps = uni::strip(text).split(|c| !uni::is_space(c));
    let paragraphs = if words == 0 { 0 } else { 1 + gaps.filter(|g| g.matches('\n').count() > 1).count() };
    let rows = [
        ("chars", "Символов всего", text.chars().count()),
        ("chars_no_spaces", "Символов без пробелов", count(|c| !uni::is_space(c))),
        ("letters", "Букв", count(uni::is_alpha)),
        ("digits", "Цифр", count(uni::is_digit)),
        ("words", "Слов", words),
        ("lines", "Строк", uni::splitlines(text).len()),
        ("paragraphs", "Абзацев", paragraphs),
    ];
    let out = rows.map(|(_, label, n)| format!("{label}: {n}")).join("\n");
    Ok(Out::text(out)
        .table(&["Показатель", "Значение"], rows.iter().map(|r| vec![json!(r.1), json!(r.2)]).collect())
        .data(rows.iter().map(|r| (r.0.to_string(), json!(r.2))).collect::<Map<_, _>>().into()))
}

fn diff_texts(a: &A) -> Res {
    let (old, new) = (uni::splitlines(a.str("old_text")), uni::splitlines(a.str("new_text")));
    let (mut added, mut removed, mut same) = (0, 0, 0);
    for (tag, i1, i2, j1, j2) in diff::opcodes(&old, &new, false) {
        if tag == "equal" {
            same += i2 - i1;
        } else {
            removed += i2 - i1;
            added += j2 - j1;
        }
    }
    let equal = added + removed == 0;
    let rows = [("Добавлено строк", added), ("Удалено строк", removed), ("Строк без изменений", same)];
    let mut data = json!({"added": added, "removed": removed, "unchanged": same, "equal": equal});
    let text = if equal {
        format!("Тексты одинаковые: {same} строк без изменений.")
    } else {
        let diff = diff::unified(&old, &new);
        let text = format!("Добавлено строк: {added}, удалено: {removed}, без изменений: {same}.\n\n{diff}");
        data["diff"] = diff.into();
        text
    };
    let rows = rows.iter().map(|r| vec![json!(r.0), json!(r.1)]).collect();
    Ok(Out::text(text).table(&["Показатель", "Значение"], rows).data(data))
}

fn regex(a: &A) -> Res {
    let explain = |what: &str, e: Bad| match e {
        Bad::Re(m) => format!("{what}: {m}"),
        Bad::Other(m) => m,
    };
    let mut flags = 0;
    for (name, flag) in [("ignore_case", pyre::IGNORECASE), ("multiline", pyre::MULTILINE), ("dotall", pyre::DOTALL)] {
        if a.bool(name) {
            flags |= flag;
        }
    }
    let rx = Rx::new(a.str("pattern"), flags).map_err(|e| explain("Неверное регулярное выражение", e))?;
    let limit = a.int("limit").unwrap_or(1000) as usize;
    let text = chars(a.str("text"));
    // срок чуть меньше, чем у вызывающего: ответ с причиной лучше снятого процесса
    let mut finder = rx.find_iter(&text).limit(Duration::from_secs(19));
    let mut found = vec![];
    while let Some(m) = finder.next().map_err(|_| "Инструмент не уложился в 20 с и остановлен")? {
        if found.len() >= limit {
            return Err(format!("Совпадений больше {limit} — уточните выражение или поднимите предел"));
        }
        found.push(m);
    }
    let count = found.len();
    if a.str("mode") == "replace" {
        let with = pyre::template(&rx, a.str("replacement")).map_err(|e| explain("Неверная строка замены", e))?;
        let new = pyre::replace(&text, &found, &with);
        return Ok(Out::text(format!("Заменено совпадений: {count}.\n\nНовый текст:\n{new}"))
            .data(json!({"mode": "replace", "count": count, "text": new})));
    }
    let (mut rows, mut matches, mut out) = (vec![], vec![], format!("Найдено совпадений: {count}."));
    for (i, m) in (1..).zip(&found) {
        let whole = m.get(&text, 0).unwrap_or_default();
        let groups = (1..=rx.groups).map(|g| {
            m.get(&text, g).ok_or_else(|| {
                format!(
                    "В совпадении № {i} группа {g} ничего не поймала, поэтому список групп не составить. Уберите \
                     лишние скобки или замените их на (?:…)"
                )
            })
        });
        let groups = groups.collect::<Result<Vec<_>, _>>()?.join(", ");
        out += &format!("\n{i}. {whole}");
        rows.push(vec![json!(i), json!(whole), json!(groups)]);
        matches.push(whole);
    }
    if count == 0 {
        out = "Совпадений не найдено.".into();
    }
    Ok(Out::text(out)
        .table(&["№", "Совпадение", "Группы"], rows)
        .data(json!({"mode": "find", "count": count, "matches": matches})))
}

fn lines(a: &A) -> Res {
    if !["trim", "counts", "unique", "sort", "reverse", "number"].iter().any(|k| a.bool(k)) {
        return Err("Выберите хотя бы одно действие со строками".into());
    }
    let mut lines = uni::splitlines(a.str("text"));
    if a.bool("trim") {
        lines.iter_mut().for_each(|l| *l = uni::strip(l));
    }
    let mut duplicates: Vec<(&str, usize)> = vec![];
    let counts = a.bool("counts");
    if counts {
        let mut times: indexmap::IndexMap<&str, usize> = Default::default();
        for l in &lines {
            *times.entry(l).or_default() += 1;
        }
        duplicates = times.into_iter().filter(|d| d.1 > 1).collect();
        duplicates.sort_by_key(|d| std::cmp::Reverse(d.1));
    }
    if a.bool("unique") {
        lines = unique(lines);
    }
    if a.bool("sort") {
        lines.sort_unstable();
    }
    if a.bool("reverse") {
        lines.reverse();
    }
    let lines: Vec<String> = if a.bool("number") {
        (1..).zip(&lines).map(|(i, l)| format!("{i}. {l}")).collect()
    } else {
        lines.iter().map(ToString::to_string).collect()
    };
    let mut text = String::new();
    if counts && duplicates.is_empty() {
        text += "Повторяющихся строк нет.\n";
    } else if counts {
        let shown: Vec<String> = duplicates.iter().take(20).map(|(l, n)| format!("«{l}» — {n} раз")).collect();
        let more = if duplicates.len() > 20 { "…" } else { "" };
        text += &format!("Повторяющиеся строки: {}{more}\n", shown.join(", "));
    }
    text += &format!("Строк после обработки: {}\n{}", lines.len(), lines.join("\n"));
    let map: Map<_, _> = duplicates.iter().map(|(l, n)| (l.to_string(), json!(n))).collect();
    let mut out = Out::text(text).data(json!({"count": lines.len(), "lines": lines, "duplicates": map}));
    if counts {
        out = out.table(&["Строка", "Раз"], duplicates.iter().map(|(l, n)| vec![json!(l), json!(n)]).collect());
    }
    Ok(out)
}

/// Слова — подряд идущие буквы; `split` дополнительно делит «двеЧасти» на стыке регистров.
fn words(text: &str, split: bool) -> Vec<String> {
    let small = |c: char| matches!(c, 'a'..='z' | 'а'..='я' | 'ё' | '0'..='9');
    let big = |c: char| matches!(c, 'A'..='Z' | 'А'..='Я' | 'Ё');
    let (mut out, mut word, mut last) = (vec![], String::new(), ' ');
    for c in text.chars().chain([' ']) {
        let letter = is_letter(c);
        if (!letter || (split && small(last) && big(c))) && !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
        if letter {
            word.push(c);
        }
        last = c;
    }
    out
}

/// `[^\W\d_]`.
fn is_letter(c: char) -> bool {
    uni::is_alnum(c) && !uni::is_decimal(c)
}

fn case(a: &A) -> Res {
    let (text, mode) = (a.str("text"), a.str("mode"));
    let out = match mode {
        "upper" => text.to_uppercase(),
        "lower" => text.to_lowercase(),
        "title" => {
            let (mut out, mut rest) = (String::new(), text);
            while let Some(i) = rest.find(is_letter) {
                let end = rest[i..].find(|c| !is_letter(c)).map_or(rest.len(), |n| i + n);
                out += &rest[..i];
                out += &uni::capitalize(&rest[i..end]);
                rest = &rest[end..];
            }
            out + rest
        }
        _ => {
            let words = words(text, true);
            if words.is_empty() {
                return Err("В тексте нет слов из букв — не к чему применять регистр".into());
            }
            let lower = || words.iter().map(|w| w.to_lowercase());
            match mode {
                "camel" => lower().take(1).chain(words[1..].iter().map(|w| uni::capitalize(w))).collect(),
                "snake" => lower().collect::<Vec<_>>().join("_"),
                _ => lower().collect::<Vec<_>>().join("-"),
            }
        }
    };
    Ok(Out::text(out.clone()).data(json!({"text": out, "mode": mode})))
}

const RU: [(&str, &str); 33] = [
    ("а", "a"), ("б", "b"), ("в", "v"), ("г", "g"), ("д", "d"), ("е", "e"), ("ё", "yo"), ("ж", "zh"), ("з", "z"),
    ("и", "i"), ("й", "y"), ("к", "k"), ("л", "l"), ("м", "m"), ("н", "n"), ("о", "o"), ("п", "p"), ("р", "r"),
    ("с", "s"), ("т", "t"), ("у", "u"), ("ф", "f"), ("х", "kh"), ("ц", "ts"), ("ч", "ch"), ("ш", "sh"),
    ("щ", "shch"), ("ъ", ""), ("ы", "y"), ("ь", ""), ("э", "e"), ("ю", "yu"), ("я", "ya"),
];
const UK: [(&str, &str); 4] = [("ґ", "g"), ("є", "ye"), ("і", "i"), ("ї", "yi")];

fn translit(a: &A) -> Res {
    let (text, direction, lang) = (a.str("text"), a.str("direction"), a.str("lang"));
    let table = || RU.iter().chain(UK.iter().filter(|_| lang == "uk"));
    let mut out = String::new();
    if direction == "ru2lat" {
        let map: HashMap<&str, &str> = table().copied().collect();
        for c in text.chars() {
            match map.get(c.to_lowercase().to_string().as_str()) {
                Some(t) if c.is_uppercase() && !t.is_empty() => {
                    out += &t[..1].to_ascii_uppercase();
                    out += &t[1..];
                }
                Some(t) => out += t,
                None => out.push(c),
            }
        }
    } else {
        // при одинаковой латинице («e», «y», «i») выигрывает буква, что раньше в таблице
        let mut keys: Vec<(Vec<char>, &str)> = vec![];
        for (ru, lat) in table().filter(|t| !t.1.is_empty()) {
            if !keys.iter().any(|k| k.0 == chars(lat)) {
                keys.push((chars(lat), ru));
            }
        }
        keys.sort_by_key(|k| std::cmp::Reverse(k.0.len()));
        // места в тексте и в его строчном виде считаются одинаковыми, как в Python: «İ» их сдвигает
        let (text, low, mut i) = (chars(text), chars(&text.to_lowercase()), 0);
        while i < text.len() {
            match keys.iter().find(|k| low.get(i..).is_some_and(|l| l.starts_with(&k.0))) {
                Some((lat, ru)) => {
                    out += &if text[i].is_uppercase() { ru.to_uppercase() } else { ru.to_string() };
                    i += lat.len();
                }
                None => {
                    out.push(text[i]);
                    i += 1;
                }
            }
        }
    }
    Ok(Out::text(out.clone()).data(json!({"text": out, "direction": direction, "lang": lang})))
}

fn encode(a: &A) -> Res {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let (text, codec, direction) = (a.str("text"), a.str("codec"), a.str("direction"));
    let out = match (codec, direction == "encode") {
        ("base64", true) => Ok(STANDARD.encode(text)),
        ("base64", false) => codec::base64(uni::strip(text)).and_then(codec::utf8),
        ("url", true) => Ok(codec::url_quote(text)),
        ("url", false) => codec::url_unquote(text),
        ("html", true) => Ok(codec::html_escape(text)),
        ("html", false) => codec::html_unescape(text),
        (_, true) => Ok(hex::encode(text)),
        (_, false) => codec::hex(uni::strip(text)).and_then(codec::utf8),
    };
    let out = out.map_err(|e| format!("Не удалось раскодировать ({codec}): {e}"))?;
    Ok(Out::text(out.clone()).data(json!({"text": out, "codec": codec, "direction": direction})))
}

fn hash(a: &A) -> Res {
    let (text, algorithm) = (a.str("text"), a.str("algorithm"));
    let (data, source) = match a.file("file") {
        Some(_) if !text.is_empty() => return Err("Укажите что-то одно: текст или файл".into()),
        Some(f) => (f.data.as_slice(), format!("файл «{}»", f.name)),
        None if text.is_empty() => return Err("Нужен текст или файл, чтобы посчитать хеш".into()),
        None => (text.as_bytes(), "переданный текст".to_string()),
    };
    let digest = match algorithm {
        "md5" => codec::md5(data),
        "sha1" => hex::encode(sha1::Sha1::digest(data)),
        "sha512" => hex::encode(sha2::Sha512::digest(data)),
        "blake2b" => hex::encode(blake2::Blake2b::<sha2::digest::consts::U32>::digest(data)),
        _ => hex::encode(sha2::Sha256::digest(data)),
    };
    let mut rows = vec![
        vec![json!("Алгоритм"), json!(algorithm)],
        vec![json!("Источник"), json!(source)],
        vec![json!("Хеш"), json!(digest)],
    ];
    let mut out = format!("Хеш ({algorithm}): {digest}");
    let expected = a.str("expected");
    let matched = (!expected.is_empty()).then(|| digest == uni::strip(expected).to_lowercase());
    if let Some(ok) = matched {
        let (short, long) = if ok {
            ("совпадает", "совпадает — данные не менялись.")
        } else {
            ("НЕ совпадает", "НЕ совпадает — содержимое другое.")
        };
        rows.push(vec![json!("Сверка с ожидаемым хешем"), json!(short)]);
        out += &format!("\nСверка с ожидаемым: {long}");
    }
    Ok(Out::text(out)
        .table(&["Поле", "Значение"], rows)
        .data(json!({"algorithm": algorithm, "hexdigest": digest, "match": matched})))
}

const PASSWORD_WORDS: &str = "ветер река гора солнце луна звезда небо море озеро лес поле луг дом сад окно дверь \
    книга страница ручка карандаш стол стул лампа чашка тарелка ложка вилка хлеб молоко вода сок огонь искра камень \
    песок глина снег дождь град гроза молния радуга туман птица рыба кот собака конь волк лиса заяц медведь олень ёж \
    бабочка пчела муравей цветок трава лист ветка корень семя мост дорога город улица площадь парк музей театр школа \
    ручей гнездо перо крыло хвост";
const UPPER: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const LOWER: &str = "abcdefghijklmnopqrstuvwxyz";
const DIGITS: &str = "0123456789";
const SYMBOLS: &str = "!@#$%^&*()-_=+[]{}:,.?";

/// Случайное число меньше `n` (до 256) из системного источника, без перекоса к малым.
fn below(n: usize) -> Result<usize, String> {
    loop {
        let mut b = [0u8];
        getrandom::fill(&mut b).map_err(|e| format!("Система не дала случайных чисел: {e}"))?;
        if (b[0] as usize) < 256 / n * n {
            return Ok(b[0] as usize % n);
        }
    }
}

fn password(a: &A) -> Res {
    if a.str("mode") == "passphrase" {
        let all: Vec<&str> = PASSWORD_WORDS.split_whitespace().collect();
        let count = a.int("words").unwrap_or(5);
        let phrase = (0..count).map(|_| Ok(all[below(all.len())?])).collect::<Result<Vec<_>, String>>()?.join("-");
        let text = format!("Парольная фраза из {count} слов: {phrase}\nЗапишите её — восстановить нельзя.");
        return Ok(Out::text(text).data(json!({"password": phrase, "mode": "passphrase"})));
    }
    let length = a.int("length").unwrap_or(16) as usize;
    let alphabet = [LOWER, UPPER, DIGITS, SYMBOLS].concat();
    let classes = [UPPER, LOWER, DIGITS, SYMBOLS].into_iter();
    let mut chars = classes
        .chain(std::iter::repeat(alphabet.as_str()))
        .take(length)
        .map(|set| Ok(set.as_bytes()[below(set.len())?] as char))
        .collect::<Result<Vec<_>, String>>()?;
    for i in (1..length).rev() {
        chars.swap(i, below(i + 1)?);
    }
    let password: String = chars.into_iter().collect();
    let text = format!(
        "Новый пароль ({length} символов): {password}\nВ нём есть заглавные и строчные буквы, цифры и знаки."
    );
    Ok(Out::text(text).data(json!({"password": password, "mode": "password"})))
}

fn uuid(a: &A) -> Res {
    let mut ids = vec![];
    for _ in 0..a.int("count").unwrap_or(1) {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).map_err(|e| format!("Система не дала случайных чисел: {e}"))?;
        b[6] = b[6] & 0x0f | 0x40;
        b[8] = b[8] & 0x3f | 0x80;
        let h = hex::encode(b);
        ids.push([&h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]].join("-"));
    }
    let rows = ids.iter().map(|u| vec![json!(u)]).collect();
    Ok(Out::text(ids.join("\n")).table(&["UUID"], rows).data(json!({"uuids": ids})))
}

fn toc(a: &A) -> Res {
    static HEADING: LazyLock<Rx> = LazyLock::new(|| Rx::fixed(r"^(#{1,6})\s+(.+?)\s*#*\s*$"));
    let (mut used, mut next) = (HashSet::new(), HashMap::<String, usize>::new());
    let (mut out, mut rows, mut toc, mut in_code) = (String::from("Оглавление:"), vec![], vec![], false);
    for (number, line) in (1..).zip(uni::splitlines(a.str("text"))) {
        if uni::strip(line).starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code || !line.starts_with('#') {
            continue;
        }
        let line = chars(line);
        let Some(m) = HEADING.match_start(&line) else { continue };
        let level = m.span(1).map_or(1, |s| s.1 - s.0);
        let title = uni::strip(&m.get(&line, 2).unwrap_or_default()).to_string();
        let base: String = title.chars().filter(|c| uni::is_word(*c) || matches!(c, '-' | ' ')).collect();
        let mut base = uni::strip(&base).to_lowercase().replace(' ', "-");
        if base.is_empty() {
            base = "razdel".into();
        }
        let mut anchor = base.clone();
        let i = next.entry(base.clone()).or_insert(1);
        while used.contains(&anchor) {
            *i += 1;
            anchor = format!("{base}-{i}");
        }
        used.insert(anchor.clone());
        out += &format!("\n{}- [{title}](#{anchor})", "  ".repeat(level - 1));
        rows.push(vec![json!(level), json!(title), json!(number)]);
        toc.push(json!({"level": level, "title": title, "anchor": anchor, "line": number}));
    }
    if toc.is_empty() {
        return Ok(Out::text("Заголовков вида «# Заголовок» не найдено.").data(json!({"toc": []})));
    }
    Ok(Out::text(out).table(&["Уровень", "Заголовок", "Строка"], rows).data(json!({"toc": toc})))
}

fn number(s: &str) -> u32 {
    s.chars().filter_map(uni::digit_value).fold(0, |n, d| n * 10 + d)
}

fn valid_date(s: &str) -> bool {
    let parts: Vec<&str> = s.split(['.', '/', '-']).collect();
    let (month, day) = if parts[0].chars().count() == 4 { (parts[1], parts[2]) } else { (parts[1], parts[0]) };
    (1..=12).contains(&number(month)) && (1..=31).contains(&number(day))
}

fn extract(a: &A) -> Res {
    const KINDS: [(&str, &str, &str); 5] = [
        ("email", "Почты", r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)*\.[A-Za-z]{2,}"),
        ("url", "Ссылки", r#"https?://[^\s<>()\[\]{}"'«;,]+"#),
        ("phone", "Телефоны", r"(?:\+7|8|\+\d{1,3})[\s\-().]?\(?\d{3}\)?[\s\-.]?\d{3}[\s\-.]?\d{2}[\s\-.]?\d{2}"),
        ("ip", "IP-адреса", r"\b(?:\d{1,3}\.){3}\d{1,3}\b"),
        ("date", "Даты", r"\b(?:\d{4}-\d{1,2}-\d{1,2}|\d{1,2}[./-]\d{1,2}[./-]\d{2,4})\b"),
    ];
    let (text, what) = (chars(a.str("text")), a.str("what"));
    let (mut found, mut rows, mut out) = (Map::new(), vec![], vec![]);
    for (kind, label, pattern) in KINDS.iter().filter(|k| what == "all" || what == k.0) {
        let ok = |v: &String| match *kind {
            "phone" => (8..=15).contains(&v.chars().filter(|c| uni::is_digit(*c)).count()),
            "ip" => v.split('.').all(|p| number(p) <= 255),
            "date" => valid_date(v),
            _ => true,
        };
        let values = unique(Rx::fixed(pattern).find_all(&text).into_iter().filter(ok));
        if !values.is_empty() {
            out.push(format!("{label} ({}): {}", values.len(), values.join(", ")));
        }
        rows.extend(values.iter().map(|v| vec![json!(label), json!(v)]));
        found.insert(kind.to_string(), json!(values));
    }
    if rows.is_empty() {
        out.push("Ничего не найдено.".into());
    }
    Ok(Out::text(out.join("\n")).table(&["Тип", "Значение"], rows).data(Value::Object(found)))
}

fn compare_lists(a: &A) -> Res {
    let items = |k: &str| {
        let all = uni::splitlines(a.str(k)).into_iter().map(|l| uni::strip(l).to_string());
        unique(all.filter(|l| !l.is_empty()))
    };
    let (first, second, mode) = (items("list_a"), items("list_b"), a.str("mode"));
    let (in_first, in_second): (HashSet<_>, HashSet<_>) = (first.iter().collect(), second.iter().collect());
    let only_second = second.iter().filter(|x| !in_first.contains(x));
    let (label, result): (_, Vec<&String>) = match mode {
        "intersect" => ("Есть в обоих списках", first.iter().filter(|x| in_second.contains(x)).collect()),
        "only_a" => ("Только в первом списке", first.iter().filter(|x| !in_second.contains(x)).collect()),
        "only_b" => ("Только во втором списке", only_second.collect()),
        _ => ("Все уникальные значения", first.iter().chain(only_second).collect()),
    };
    let shown = if result.is_empty() {
        "— пусто —".to_string()
    } else {
        result.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
    };
    Ok(Out::text(format!("{label}: {}\n{shown}", result.len()))
        .table(&["Значение"], result.iter().map(|x| vec![json!(x)]).collect())
        .data(json!({"mode": mode, "count": result.len(), "items": result})))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(tool: &str, args: serde_json::Value) -> serde_json::Value {
        crate::answer(&json!({"tool": tool, "args": args}))["data"].clone()
    }

    #[test]
    fn password_has_every_class() {
        for length in [8, 24, 128] {
            let d = data("text.password", json!({"length": length}));
            let p = d["password"].as_str().unwrap();
            assert_eq!(p.len(), length);
            for set in [LOWER, UPPER, DIGITS, SYMBOLS] {
                assert!(p.chars().any(|c| set.contains(c)), "нет знака из {set}");
            }
        }
        let d = data("text.password", json!({"mode": "passphrase", "words": 5}));
        let words: Vec<&str> = d["password"].as_str().unwrap().split('-').collect();
        assert_eq!(words.len(), 5);
        assert!(words.iter().all(|w| PASSWORD_WORDS.split_whitespace().any(|x| x == *w)));
    }

    #[test]
    fn uuid_is_random_v4() {
        let d = data("text.uuid", json!({"count": 100}));
        let ids: HashSet<&str> = d["uuids"].as_array().unwrap().iter().map(|u| u.as_str().unwrap()).collect();
        assert_eq!(ids.len(), 100);
        for u in ids {
            assert_eq!(u.split('-').map(str::len).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
            assert!(u.as_bytes()[14] == b'4' && b"89ab".contains(&u.as_bytes()[19]), "{u}");
        }
    }

    /// Шаблон с перебором 2ⁿ останавливается сам, а не висит.
    #[test]
    fn endless_regex_stops() {
        let a = json!({"tool": "text.regex", "args": {"text": "a".repeat(40) + "!", "pattern": "(a+)+$"}});
        assert_eq!(crate::answer(&a)["error"], "Инструмент не уложился в 20 с и остановлен");
    }
}
