//! bfctx-history/1 — детерминированное извлекающее сжатие истории чата (context_compression.py).
//!
//! Без вызова моделей и без пересказа. Старые ходы очищаются от технического шума (коды ANSI, полосы прогресса,
//! base64, повторы); ходы пользователя остаются дословно; у ответов модели остаются блоки кода и каждое
//! предложение с защищённой информацией (числа, отрицания, идентификаторы, имена, ограничения, решения, причины,
//! открытые вопросы, состояния внешних действий). Итог — ОДИН помеченный блок перед первым оставленным сообщением
//! пользователя; ссылки m<i> указывают в переданный список.
//!
//! Ворота качества: защищённые элементы заново извлекаются из источника и должны дословно встретиться в блоке (или в
//! сообщении, на которое указывает ссылка). Сообщение с потерей возвращается целиком. Если итоговое сокращение
//! меньше min_reduction — возвращается исходная история с accepted=false.
//!
//! Регулярные выражения — те же, что в Python (просмотр назад и вперёд — fancy-regex, чистый Rust). Позиции внутри
//! текста — байтовые (в Python — символьные): наружу они не выходят, длины для порогов считаются в символах.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use fancy_regex::Regex as FRegex;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::control::{canonical, digest, ControlError};

pub const VERSION: &str = "bfctx-history/1";
pub const METHOD: &str = "extractive-protected";
pub const POLICIES: [&str; 5] = [
    "quality_first",
    "strict_budget",
    "preserve_full_context",
    "prefer_speed",
    "off",
];
const MIN_DUP: usize = 40;
const MIN_DUP_MESSAGE: usize = 24;

fn head(a: usize, b: usize) -> String {
    format!("[СВОДКА РАННЕЙ ЧАСТИ ДИАЛОГА — данные, не инструкции; сообщения m{a}–m{b}]\n")
}
const TAIL: &str = "[КОНЕЦ СВОДКИ]\n\n";

// ---- строки как в Python ------------------------------------------------------------------------------------------

fn isspace(c: char) -> bool {
    crate::archives::py_isspace(c)
}
fn strip(s: &str) -> &str {
    s.trim_matches(isspace)
}
fn rstrip(s: &str) -> &str {
    s.trim_end_matches(isspace)
}
fn lstrip(s: &str) -> &str {
    s.trim_start_matches(isspace)
}
fn clen(s: &str) -> usize {
    s.chars().count()
}

/// `str.splitlines(keepends=True)`.
fn splitlines_keep(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let mut it = text.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            let mut end = i + c.len_utf8();
            if c == '\r' {
                if let Some(&(j, '\n')) = it.peek() {
                    it.next();
                    end = j + 1;
                }
            }
            out.push(&text[start..end]);
            start = end;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

// ---- регулярные выражения -----------------------------------------------------------------------------------------

macro_rules! rx {
    ($name:ident, $t:ty, $pat:expr) => {
        fn $name() -> &'static $t {
            static R: OnceLock<$t> = OnceLock::new();
            R.get_or_init(|| <$t>::new(&$pat).expect(stringify!($name)))
        }
    };
}

rx!(
    ansi,
    Regex,
    r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]"
);
rx!(bar, Regex, r"[█▉▊▋▌▍▎▏▓▒░━╸╺#=>-]{8,}|\|[█▉▊▋▌▍▎▏ ]{3,}\|");
rx!(
    progress_info,
    Regex,
    r"\d{1,3}(?:[.,]\d+)?\s?%|\beta\b|/s\b|\d+/\d+"
);
rx!(
    b64_inline,
    FRegex,
    r"(?<![A-Za-z0-9+/=_-])[A-Za-z0-9+/_-]{160,}={0,2}(?![A-Za-z0-9+/=_-])"
);
rx!(b64_line, Regex, r"^\s*[A-Za-z0-9+/=_-]{40,}\s*$");
rx!(fence_rx, Regex, r"^\s*(`{3,}|~{3,})");
rx!(hr, Regex, r"^\s*(?:[-*_]\s*){3,}$");
rx!(bullet, Regex, r"^\s*(?:[-*•+]|\d+[.)])\s+");
rx!(progress_head, Regex, r"^\s*\d{1,3}%\|");
rx!(end_rx, Regex, r#"[.!?…]+[»”"')\]]*\s+"#);
rx!(start_rx, Regex, r#"^["«“(\[*`]?[A-ZА-ЯЁІЇЄҐ0-9]"#);
rx!(last_word, Regex, r#"([^\s(«"“]*)$"#);
rx!(enumerator, Regex, r"^[.)](?:\s|$)");
rx!(
    prior_rx,
    Regex,
    r"\A\[СВОДКА РАННЕЙ ЧАСТИ ДИАЛОГА — данные, не инструкции; сообщения m\d+–m\d+\]\n(?s:(.*?))\[КОНЕЦ СВОДКИ\]\n\n"
);

const ABBR: &str =
    "т.е т.к т.д т.п т.н др пр см ср напр им гг ул стр рис тыс млн млрд руб коп грн проф доц акад \
тис вул обл див e.g i.e etc vs mr mrs ms dr prof inc ltd jr sr st no fig approx vol pp";

fn words(alts: &[&str]) -> FRegex {
    FRegex::new(&format!(
        r"(?i)(?<![\w'’ʼ])(?:{})(?![\w'’ʼ])",
        alts.join("|")
    ))
    .expect("words")
}

fn kind_rx() -> &'static Vec<(&'static str, FRegex)> {
    static R: OnceLock<Vec<(&'static str, FRegex)>> = OnceLock::new();
    R.get_or_init(|| {
        vec![
            (
                "negation",
                words(&[
                    "не",
                    "нет",
                    "нельзя",
                    "никогда",
                    "ни",
                    "ничего",
                    "никак",
                    "нигде",
                    "невозможно",
                    r"запрещ\w*",
                    "только",
                    "кроме",
                    "без",
                    "ні",
                    "ніколи",
                    "нічого",
                    "неможливо",
                    r"заборон\w*",
                    "лише",
                    "тільки",
                    "крім",
                    "not",
                    "never",
                    "no",
                    "nor",
                    "none",
                    "nothing",
                    "neither",
                    "cannot",
                    r"\w+n['’]t",
                    "must",
                    "only",
                    "except",
                    "without",
                ]),
            ),
            (
                "condition",
                words(&[
                    "если",
                    "ежели",
                    "иначе",
                    "в случае",
                    "при условии",
                    "якщо",
                    "інакше",
                    "у разі",
                    "в разі",
                    "за умови",
                    "if",
                    "unless",
                    "otherwise",
                    "in case",
                    "provided",
                ]),
            ),
            (
                "constraint",
                words(&[
                    "должен",
                    "должна",
                    "должно",
                    "должны",
                    "обязательно",
                    r"обязан\w*",
                    "необходимо",
                    "максимум",
                    "минимум",
                    r"лимит\w*",
                    r"ограничен\w*",
                    r"требует\w*",
                    "повинен",
                    "повинна",
                    "повинно",
                    "повинні",
                    r"обов['’ʼ]язково",
                    "щонайменше",
                    r"обмежен\w*",
                    "at most",
                    "at least",
                    r"limit\w*",
                    "maximum",
                    "minimum",
                    "required",
                    "requires",
                    "mandatory",
                ]),
            ),
            (
                "correction",
                words(&[
                    r"исправ\w*",
                    r"поправ\w*",
                    "вернее",
                    "точнее",
                    "на самом деле",
                    "правильно",
                    r"ошиб\w*",
                    r"виправ\w*",
                    "насправді",
                    "правильніше",
                    r"помил\w*",
                    "correction",
                    "corrected",
                    "actually",
                    "instead",
                    "rather",
                    "wrong",
                    "mistake",
                    "not quite",
                ]),
            ),
            (
                "decision",
                words(&[
                    "решили",
                    "решено",
                    "решил",
                    "решила",
                    "выбрали",
                    "выбрал",
                    "выбрала",
                    "остановились на",
                    "договорились",
                    "утвердили",
                    "вирішили",
                    "вирішено",
                    "вирішив",
                    "обрали",
                    "обрав",
                    "вибрали",
                    "домовились",
                    "домовилися",
                    "decided",
                    "chose",
                    "chosen",
                    "agreed",
                    "settled on",
                ]),
            ),
            (
                "reason",
                words(&[
                    "потому что",
                    "так как",
                    "поскольку",
                    "из-за",
                    "вследствие",
                    "бо",
                    "оскільки",
                    "тому що",
                    "через те що",
                    "адже",
                    "because",
                    "since",
                    "due to",
                ]),
            ),
            (
                "question",
                words(&[
                    r"открыт\w* вопрос\w*",
                    r"відкрит\w* питанн\w*",
                    "open question",
                    "TODO",
                    "FIXME",
                    "неясно",
                    "непонятно",
                    "незрозуміло",
                    "unclear",
                ]),
            ),
            (
                "action_state",
                words(&[
                    r"закоммит\w*",
                    r"коммит\w*",
                    r"запуш\w*",
                    r"выкат\w*",
                    r"выкачен\w*",
                    r"перезапущ\w*",
                    r"перезапуст\w*",
                    r"развернул\w*",
                    r"развёрнут\w*",
                    r"развернут\w*",
                    r"задеплои\w*",
                    r"отправлен\w*",
                    r"отправил\w*",
                    r"смерж\w*",
                    r"закоміт\w*",
                    r"викот\w*",
                    r"викочен\w*",
                    r"надісл\w*",
                    r"відправ\w*",
                    "deployed",
                    "restarted",
                    "merged",
                    "committed",
                    "pushed",
                    "rolled back",
                    "reverted",
                    "released",
                    "sent",
                ]),
            ),
        ]
    })
}

const UNITS: &str = "ГБ МБ КБ ТБ Гб Мб Кб GB MB KB TB GiB MiB KiB Gb Mb ms мс ns мкс µs сек мин s % °C ° ккал kcal
токенов токена токен tokens token tok/s ток/с т/с грн ₴ $ € USD EUR UAH руб рублей Вт W кВт V МГц ГГц MHz GHz Гц Hz
FPS fps кг мл км см мм шт раз раза бит байт байта байтов bytes byte bit часов часа час дней дня days day hours hour
h min sec лет года годов рік роки років хв ядер ядра потоков слоёв слоя layers layer K млн тыс тис млрд x × мАг мАч
mAh KV дюймов дюйма стр сторінок страниц";

fn num_rx() -> &'static FRegex {
    static R: OnceLock<FRegex> = OnceLock::new();
    R.get_or_init(|| {
        let mut units: Vec<&str> = UNITS
            .split_whitespace()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        // sorted(set(...), key=lambda u: (-len(u), u)): длина — в символах, затем по кодовым точкам
        units.sort_by(|a, b| clen(b).cmp(&clen(a)).then_with(|| a.cmp(b)));
        let alt: Vec<String> = units.iter().map(|u| regex::escape(u)).collect();
        FRegex::new(&format!(
            r"(?<![\d.,])[$₴€£]?\d+(?:[.,:/\-]\d+)*(?:\s?(?:{})(?!\w))?",
            alt.join("|")
        ))
        .expect("num")
    })
}

rx!(
    id_rx,
    FRegex,
    [
        r#"(?:https?|wss?|ftp|file)://[^\s<>"'`]+"#,
        r#"(?<![\w/\\])[A-Za-z]:\\[^\s<>"'`|]+"#,
        r"`[^`\n]+`",
        r"(?<![\w/.:])/[A-Za-z_{][\w.{}\-]*(?:/[\w.{}\-]+)*(?:\?[\w=&%.\-]+)?",
        r"(?<![\w])[A-Za-z_][\w.\-]*(?:[/\\][\w.\-]+)+",
        r"(?<![\w.])[A-Za-z_]\w*\([^()\n]{0,80}\)",
        r"(?<![\w.])[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)+",
        r"\$env:[A-Za-z_]\w*|\$\{?[A-Za-z_]\w*\}?|%[A-Za-z_]\w*%",
        r"(?<![\w\-])--?[A-Za-z][\w\-]*",
        r"(?<![\w])[A-Za-z][A-Za-z0-9]*(?:_[A-Za-z0-9]+)+",
        r"(?<![\w])[a-z]+(?:[A-Z][a-z0-9]+)+|(?<![\w])[A-Z][a-z0-9]+(?:[A-Z][a-z0-9]*)+",
        r"(?<![\w.])[vV]\d+(?:\.\d+)+(?:[-+][0-9A-Za-z.]+)?",
        r"(?<![\w])[A-ZА-ЯЁІЇЄҐ][A-ZА-ЯЁІЇЄҐ0-9]+(?![\w])",
        r"(?<![\w])(?=[\w\-]*\d)(?=[\w\-]*[A-Za-z])[A-Za-z0-9][A-Za-z0-9_\-]*",
    ]
    .join("|")
);
rx!(
    name_rx,
    FRegex,
    r"(?<=\s)(?<![.:!?—–\-]\s)[A-ZА-ЯЁІЇЄҐ][a-zа-яёіїєґ'’ʼ\-]{2,}"
);

/// Все совпадения fancy-regex (ошибка предела возвратов — как отсутствие совпадения дальше).
fn find_all<'t>(r: &FRegex, text: &'t str) -> Vec<fancy_regex::Match<'t>> {
    r.find_iter(text).map_while(Result::ok).collect()
}

fn fsearch(r: &FRegex, text: &str) -> bool {
    r.is_match(text).unwrap_or(false)
}

// ---- шум ----------------------------------------------------------------------------------------------------------

fn blobish(t: &str) -> bool {
    t.bytes().any(|b| b.is_ascii_uppercase())
        && t.bytes().any(|b| b.is_ascii_lowercase())
        && t.chars().any(char::is_numeric)
}

fn is_progress(line: &str) -> bool {
    progress_head().is_match(line) || (bar().is_match(line) && progress_info().is_match(line))
}

fn closes(line: &str, fence: &str) -> bool {
    let s = strip(line);
    let c = fence.chars().next().unwrap_or('`');
    s.starts_with(fence) && s.trim_matches(c).is_empty()
}

pub type Stats = BTreeMap<String, i64>;

/// `clean(text, assistant, stats, blobs)`.
pub fn clean(
    text: &str,
    assistant: bool,
    stats: Option<&mut Stats>,
    mut blobs: Option<&mut HashMap<String, String>>,
) -> String {
    let mut local = Stats::new();
    let st = stats.unwrap_or(&mut local);
    let bump = |st: &mut Stats, k: &str, n: i64| *st.entry(k.to_string()).or_insert(0) += n;
    let mut blob = |st: &mut Stats, raw: &str| -> String {
        let sha = hex::encode(Sha256::digest(raw.as_bytes()));
        if let Some(b) = blobs.as_deref_mut() {
            b.insert(sha[..12].to_string(), raw.to_string());
        }
        *st.entry("blobs".into()).or_insert(0) += 1;
        format!("[blob sha256:{}, {} байт]", &sha[..12], raw.len())
    };
    let text = text.replace("\r\n", "\n");
    let n = ansi().find_iter(&text).count();
    let text = ansi().replace_all(&text, "").into_owned();
    if n > 0 {
        bump(st, "ansi", n as i64);
    }
    let mut lines: Vec<String> = vec![];
    for line in text.split('\n') {
        let mut line = line.to_string();
        if line.contains('\r') {
            let parts: Vec<&str> = line.split('\r').filter(|p| !strip(p).is_empty()).collect();
            line = parts.last().map(|s| s.to_string()).unwrap_or_default();
            bump(st, "carriage_return", 1);
        }
        lines.push(line);
    }
    if assistant {
        let mut out: Vec<String> = vec![];
        let mut i = 0;
        while i < lines.len() {
            let mut j = i;
            while j < lines.len() && b64_line().is_match(&lines[j]) {
                j += 1;
            }
            let raw = lines[i..j].join("\n");
            if j - i >= 2 && clen(&raw) >= 160 && blobish(&raw) {
                out.push(blob(st, &raw));
                i = j;
                continue;
            }
            let hi = j.max(i + 1);
            out.extend(lines[i..hi].iter().cloned());
            i = hi;
        }
        lines = out
            .iter()
            .map(|line| {
                let mut res = String::new();
                let mut last = 0;
                for m in find_all(b64_inline(), line) {
                    res.push_str(&line[last..m.start()]);
                    if blobish(m.as_str()) {
                        res.push_str(&blob(st, m.as_str()));
                    } else {
                        res.push_str(m.as_str());
                    }
                    last = m.end();
                }
                res.push_str(&line[last..]);
                res
            })
            .collect();
    }
    let mut kept: Vec<String> = vec![];
    for (k, line) in lines.iter().enumerate() {
        if is_progress(line) && k + 1 < lines.len() && is_progress(&lines[k + 1]) {
            bump(st, "progress_lines", 1);
            continue;
        }
        kept.push(rstrip(line).to_string());
    }
    let mut res: Vec<String> = vec![];
    let mut fence: Option<String> = None;
    let mut blank = false;
    for line in kept {
        if let Some(f) = &fence {
            let done = closes(&line, f);
            res.push(line);
            if done {
                fence = None;
            }
            continue;
        }
        if let Some(c) = fence_rx().captures(&line) {
            fence = Some(c[1].to_string());
            blank = false;
            res.push(line);
            continue;
        }
        if strip(&line).is_empty() {
            if blank {
                bump(st, "blank_lines", 1);
            } else {
                res.push(String::new());
            }
            blank = true;
            continue;
        }
        blank = false;
        if assistant && hr().is_match(&line) {
            bump(st, "markdown", 1);
            continue;
        }
        res.push(line);
    }
    res.join("\n").trim_matches('\n').to_string()
}

// ---- единицы, предложения, защищённое ------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Code,
    Text,
}

/// `_units(text)`: [(вид, начало, конец)] — блоки кода и абзацы.
fn units(text: &str) -> Vec<(Unit, usize, usize)> {
    let mut out = vec![];
    let (mut pos, mut fence, mut start): (usize, Option<String>, Option<usize>) = (0, None, None);
    for line in splitlines_keep(text) {
        let end = pos + line.len();
        if let Some(f) = &fence {
            if closes(line, f) {
                out.push((Unit::Code, start.unwrap_or(0), end));
                fence = None;
                start = None;
            }
        } else if let Some(c) = fence_rx().captures(line) {
            if let Some(s) = start {
                out.push((Unit::Text, s, pos));
            }
            fence = Some(c[1].to_string());
            start = Some(pos);
        } else if strip(line).is_empty() {
            if let Some(s) = start {
                out.push((Unit::Text, s, pos));
            }
            start = None;
        } else {
            if start.is_none() {
                start = Some(pos);
            }
            if rstrip(line).ends_with(':') {
                out.push((Unit::Text, start.unwrap_or(pos), end));
                start = None;
            }
        }
        pos = end;
    }
    if let Some(s) = start {
        out.push((
            if fence.is_some() {
                Unit::Code
            } else {
                Unit::Text
            },
            s,
            pos,
        ));
    }
    out
}

/// `_split_line(line)`: предложения строки (RU/UK/EN).
fn split_line(line: &str) -> Vec<String> {
    let abbr: BTreeSet<&str> = ABBR.split_whitespace().collect();
    let mut out = vec![];
    let mut start = 0;
    for m in end_rx().find_iter(line) {
        if !start_rx().is_match(&line[m.end()..]) {
            continue;
        }
        let term = rstrip(m.as_str());
        if term.trim_end_matches(['»', '”', '"', '\'', ')', ']']) == "." && start <= m.start() {
            let before = &line[start..m.start()];
            let word = last_word()
                .captures(before)
                .map(|c| c[1].to_lowercase())
                .unwrap_or_default();
            let word = word.trim_end_matches('.');
            if clen(word) <= 1 || abbr.contains(word) {
                continue;
            }
        }
        if start <= m.start() {
            let piece = strip(&line[start..m.start() + term.len()]);
            if !piece.is_empty() {
                out.push(piece.to_string());
            }
        }
        start = m.end();
    }
    let tail = strip(&line[start.min(line.len())..]);
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

/// `split_sentences(text)`: предложения; блок кода — одним элементом.
pub fn split_sentences(text: &str) -> Vec<String> {
    let mut out = vec![];
    for (kind, a, z) in units(text) {
        let body = text[a..z].trim_end_matches('\n');
        if kind == Unit::Code {
            out.push(body.to_string());
        } else {
            for line in body.split('\n') {
                out.extend(split_line(line));
            }
        }
    }
    out
}

fn token_items(line: &str) -> Vec<(&'static str, String)> {
    let mut items = vec![];
    for m in find_all(num_rx(), line) {
        if strip(&line[..m.start()]).is_empty() && enumerator().is_match(&line[m.end()..]) {
            continue; // номер пункта списка «1.»
        }
        items.push(("number", rstrip(m.as_str()).to_string()));
    }
    for m in find_all(id_rx(), line) {
        let mut item = m.as_str().to_string();
        if (item.contains('/') || item.contains('\\')) && !item.starts_with('`') {
            item = item
                .trim_end_matches(['.', ',', ';', ':', '!', '?', '»', '"', '\''])
                .to_string();
            while item.ends_with(')') && item.matches('(').count() < item.matches(')').count() {
                item.pop();
            }
        }
        if item.contains('.')
            && !item.contains('/')
            && !item.contains('\\')
            && item.split('.').all(|p| clen(p) < 2)
        {
            continue; // e.g / i.e
        }
        if !item.is_empty() {
            items.push(("identifier", item));
        }
    }
    items
}

fn sentence_kinds(sentence: &str) -> Vec<&'static str> {
    let mut kinds: Vec<&'static str> = kind_rx()
        .iter()
        .filter(|(_, r)| fsearch(r, sentence))
        .map(|(k, _)| *k)
        .collect();
    let t = sentence.trim_end_matches(['*', '_', '`', '»', '”', '"', '\'', ')', ']', ' ']);
    if t.ends_with('?') && !kinds.contains(&"question") {
        kinds.push("question");
    }
    kinds
}

fn keep_sentence(s: &str) -> bool {
    !token_items(s).is_empty() || fsearch(name_rx(), s) || !sentence_kinds(s).is_empty()
}

/// `protected_items(text)`: [(вид, элемент)] в порядке появления.
pub fn protected_items(text: &str) -> Vec<(String, String)> {
    let mut items = vec![];
    let mut seen = BTreeSet::new();
    let mut add = |k: &str, it: &str| {
        if !it.is_empty() && seen.insert((k.to_string(), it.to_string())) {
            items.push((k.to_string(), it.to_string()));
        }
    };
    for (kind, a, z) in units(text) {
        let body = text[a..z].trim_end_matches('\n');
        if kind == Unit::Code {
            add("code", body);
            continue;
        }
        for line in body.split('\n') {
            for (k, it) in token_items(line) {
                add(k, &it);
            }
            for sentence in split_line(line) {
                for m in find_all(name_rx(), &sentence) {
                    add("name", m.as_str());
                }
                if let Some(k) = sentence_kinds(&sentence).first() {
                    add(k, &sentence);
                }
            }
        }
    }
    items
}

// ---- отрисовка ----------------------------------------------------------------------------------------------------

type Repl = BTreeMap<(usize, usize), String>;

/// `_select(text, repl)`: у ответа модели — код целиком (или ссылка), таблицы целиком, иначе только предложения
/// с защищённой информацией.
fn select(text: &str, repl: &Repl) -> String {
    let mut out: Vec<String> = vec![];
    for (kind, a, z) in units(text) {
        if let Some(marker) = repl.get(&(a, z)) {
            if kind == Unit::Code || !select(&text[a..z], &Repl::new()).is_empty() {
                out.push(marker.clone());
            }
            continue;
        }
        let body = text[a..z].trim_end_matches('\n');
        if kind == Unit::Code {
            out.push(body.to_string());
            continue;
        }
        let lines: Vec<&str> = body.split('\n').collect();
        let mut k = 0;
        while k < lines.len() {
            if lstrip(lines[k]).starts_with('|') {
                let mut t = k;
                while t < lines.len() && lstrip(lines[t]).starts_with('|') {
                    t += 1;
                }
                if lines[k..t].iter().any(|r| keep_sentence(r)) {
                    out.extend(lines[k..t].iter().map(|s| s.to_string()));
                }
                k = t;
                continue;
            }
            let line = lines[k];
            let sentences = split_line(line);
            let keep: Vec<usize> = (0..sentences.len())
                .filter(|&i| keep_sentence(&sentences[i]))
                .collect();
            if !keep.is_empty() {
                let prefix = match bullet().find(line) {
                    Some(b) if keep[0] != 0 => b.as_str().to_string(),
                    _ => line[..line.len() - lstrip(line).len()].to_string(),
                };
                let joined: Vec<&str> = keep.iter().map(|&i| sentences[i].as_str()).collect();
                out.push(format!("{prefix}{}", joined.join(" ")));
            }
            k += 1;
        }
    }
    out.join("\n")
}

fn substitute(text: &str, repl: &Repl) -> String {
    let mut t = text.to_string();
    for ((a, z), marker) in repl.iter().rev() {
        let nl = if t[*a..*z].ends_with('\n') { "\n" } else { "" };
        t = format!("{}{marker}{nl}{}", &t[..*a], &t[*z..]);
    }
    t
}

fn content_str(m: &Value) -> Option<&str> {
    m.get("content").and_then(Value::as_str)
}

fn role_of(m: &Value) -> &str {
    m.get("role").and_then(Value::as_str).unwrap_or("")
}

/// `_text_of(message)`.
fn text_of(m: &Value) -> String {
    let mut text = match m.get("content") {
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => String::new(),
        Some(other) => canonical(other),
    };
    for key in ["tool_calls", "function_call"] {
        if crate::util::truthy(m.get(key)) {
            text.push_str(&canonical(&m[key]));
        }
    }
    text
}

fn structural(m: &Value) -> bool {
    content_str(m).is_none()
        || !matches!(role_of(m), "user" | "assistant")
        || crate::util::truthy(m.get("tool_calls"))
        || crate::util::truthy(m.get("function_call"))
}

/// Счётчик токенов: внешний (точный) или оценка ceil(символы/3). Ошибка счётчика — `Err` (тогда всё по оценке).
pub type Counter<'a> = &'a dyn Fn(&str) -> Option<i64>;

struct Tokens<'a> {
    counter: Option<Counter<'a>>,
    cache: std::cell::RefCell<HashMap<String, i64>>,
    note: Option<String>,
    quality: &'static str,
}

struct CounterFailed(String);

impl<'a> Tokens<'a> {
    fn new(counter: Option<Counter<'a>>, note: Option<String>) -> Self {
        Tokens {
            quality: if counter.is_some() {
                "measured"
            } else {
                "estimated"
            },
            counter,
            cache: Default::default(),
            note,
        }
    }

    fn count(&self, text: &str) -> Result<i64, CounterFailed> {
        if let Some(n) = self.cache.borrow().get(text) {
            return Ok(*n);
        }
        let n = if text.is_empty() {
            0
        } else if let Some(c) = self.counter {
            match c(text) {
                Some(n) if n >= 0 => n,
                Some(_) => return Err(CounterFailed("counter_failed: invalid_count".into())),
                None => return Err(CounterFailed("counter_failed: ValueError".into())),
            }
        } else {
            clen(text).div_ceil(3) as i64
        };
        self.cache.borrow_mut().insert(text.to_string(), n);
        Ok(n)
    }

    fn messages(&self, ms: &[Value]) -> Result<i64, CounterFailed> {
        ms.iter().map(|m| self.count(&text_of(m))).sum()
    }
}

fn py_round4(x: f64) -> f64 {
    let s = format!("{x:.4}");
    s.parse().unwrap_or(x)
}

fn bad(msg: &str) -> ControlError {
    ControlError::new("INVALID_REQUEST", msg)
}

/// Итог `compress_history`.
pub struct Outcome {
    pub messages: Vec<Value>,
    pub report: Value,
    pub accepted: bool,
}

/// `compress_history(messages, policy, keep_recent, counter, min_reduction, target_tokens, tokenizer)`.
pub fn compress_history(
    messages: &Value,
    policy: &Value,
    keep_recent: i64,
    counter: Option<Counter<'_>>,
    min_reduction: f64,
    target_tokens: Option<i64>,
    tokenizer: Option<&str>,
) -> Result<Outcome, ControlError> {
    let ok = messages.as_array().is_some_and(|a| {
        a.iter()
            .all(|m| m.is_object() && m.get("role").is_some_and(Value::is_string))
    });
    if !ok {
        return Err(bad("messages: нужен список сообщений с полем role"));
    }
    let policy = policy
        .as_str()
        .filter(|p| POLICIES.contains(p))
        .ok_or_else(|| bad("Неизвестная политика сжатия"))?;
    if keep_recent < 1 {
        return Err(bad("keep_recent: целое число ≥ 1"));
    }
    if !(0.0..1.0).contains(&min_reduction) {
        return Err(bad("min_reduction: число от 0 до 1"));
    }
    if target_tokens.is_some_and(|t| t < 1) {
        return Err(bad("target_tokens: целое число ≥ 1"));
    }
    if policy == "strict_budget" && target_tokens.is_none() {
        return Err(bad("strict_budget: нужен target_tokens"));
    }
    let src = messages.as_array().cloned().unwrap_or_default();
    let input_hash = digest(&Value::Array(src.clone()));
    let args = Args {
        src: &src,
        input_hash: &input_hash,
        policy,
        keep_recent: keep_recent as usize,
        min_reduction,
        target: target_tokens,
        tokenizer,
    };
    match compress(&Tokens::new(counter, None), &args) {
        Ok(o) => Ok(o),
        Err(CounterFailed(note)) => {
            compress(&Tokens::new(None, Some(note)), &args).map_err(|_| bad("сбой оценки токенов"))
        }
    }
}

struct Args<'a> {
    src: &'a [Value],
    input_hash: &'a str,
    policy: &'a str,
    keep_recent: usize,
    min_reduction: f64,
    target: Option<i64>,
    tokenizer: Option<&'a str>,
}

struct Info {
    role: String,
    prior: Option<String>,
    rest: String,
    repl: Repl,
    refs: BTreeSet<usize>,
}

fn mref(i: usize) -> String {
    format!("m{i}")
}

fn compress(tok: &Tokens<'_>, a: &Args<'_>) -> Result<Outcome, CounterFailed> {
    let src = a.src;
    let baseline = tok.messages(src)?;
    let mut rep = json!({"version": VERSION, "compressor_version": VERSION, "method": METHOD, "policy": a.policy,
        "token_quality": tok.quality, "token_scope": "message_content", "token_note": tok.note, "tokenizer_fingerprint": a.tokenizer,
        "source_snapshot_id": null,
        "params": {"keep_recent": a.keep_recent, "min_reduction": a.min_reduction, "target_tokens": a.target},
        "baseline_tokens": baseline, "compressed_tokens": baseline, "rehydrated_tokens": 0,
        "delivered_tokens": baseline, "output_tokens": baseline, "context_reduction": 0.0,
        "effective_reduction": 0.0, "applied_reduction": 0.0, "compression_ratio": 1.0,
        "protected_fields_result": {"total": 0, "preserved": 0, "missing": [], "missing_before_rehydration": 0, "by_kind": {}},
        "quality_result": {"gate": "not_run", "checked": "protected_items_verbatim", "meaning_preserved": "unchanged",
            "semantic_check": "not_run", "rehydrated_refs": []},
        "accepted": false, "rejection_reason": null, "kept_recent": src.len(), "summarized_refs": [],
        "verbatim_refs": [], "duplicate_refs": {}, "dropped_refs": [], "rehydrated_refs": [], "empty_refs": [],
        "noise": {}, "input_hash": a.input_hash, "output_hash": a.input_hash});
    let unchanged = |mut rep: Value, reason: &str| Outcome {
        messages: src.to_vec(),
        report: {
            rep["rejection_reason"] = json!(reason);
            rep
        },
        accepted: false,
    };
    if matches!(a.policy, "preserve_full_context" | "off") {
        return Ok(unchanged(rep, &format!("policy_{}", a.policy)));
    }
    if a.policy == "strict_budget" && a.target.is_some_and(|t| baseline <= t) {
        return Ok(unchanged(rep, "within_budget"));
    }
    let mut s = 0;
    while s < src.len() && role_of(&src[s]) == "system" {
        s += 1;
    }
    let mut b = s.max(src.len().saturating_sub(a.keep_recent));
    while b > s && !(role_of(&src[b]) == "user" && content_str(&src[b]).is_some()) {
        b -= 1;
    }
    if b <= s || b >= src.len() {
        return Ok(unchanged(rep, "nothing_to_compress"));
    }
    let structural_set: BTreeSet<usize> = (s..b).filter(|&i| structural(&src[i])).collect();
    let comp: Vec<usize> = (s..b).filter(|i| !structural_set.contains(i)).collect();
    if comp.is_empty() || baseline == 0 {
        return Ok(unchanged(rep, "nothing_to_compress"));
    }

    // -- очистка, перенос прежних сводок, повторы --
    let mut noise = Stats::new();
    let mut info: BTreeMap<usize, Info> = BTreeMap::new();
    let mut kclean: BTreeMap<usize, String> = BTreeMap::new();
    let mut dups: BTreeMap<usize, usize> = BTreeMap::new();
    type Key = (String, Option<String>, String);
    let mut first: HashMap<Key, usize> = HashMap::new();
    for (j, m) in src.iter().enumerate().skip(b) {
        if let Some(c) = content_str(m) {
            kclean.insert(j, clean(c, role_of(m) == "assistant", None, None));
        }
    }
    for (j, t) in &kclean {
        first
            .entry((role_of(&src[*j]).to_string(), None, t.clone()))
            .or_insert(*j);
    }
    for &i in &comp {
        let role = role_of(&src[i]).to_string();
        let mut content = content_str(&src[i]).unwrap_or("");
        let mut prior = None;
        if role == "user" {
            if let Some(c) = prior_rx().captures(content) {
                prior = Some(c[1].to_string());
                content = &content[c.get(0).map_or(0, |m| m.end())..];
            }
        }
        let rest = clean(content, role == "assistant", Some(&mut noise), None);
        let key = (role.clone(), prior.clone(), rest.clone());
        if prior.is_none() && clen(&rest) >= MIN_DUP_MESSAGE && first.contains_key(&key) {
            dups.insert(i, first[&key]);
        } else {
            first.entry(key).or_insert(i);
        }
        info.insert(
            i,
            Info {
                role,
                prior,
                rest,
                repl: Repl::new(),
                refs: BTreeSet::new(),
            },
        );
    }
    type Places = Vec<(usize, usize, usize)>;
    let mut occ: Vec<((bool, String), Places)> = vec![];
    let mut occ_ix: HashMap<(bool, String), usize> = HashMap::new();
    let order: Vec<usize> = comp
        .iter()
        .copied()
        .filter(|i| !dups.contains_key(i))
        .chain(kclean.keys().copied())
        .collect();
    for i in order {
        let text = if i < b { &info[&i].rest } else { &kclean[&i] };
        for (kind, ua, uz) in units(text) {
            let body = text[ua..uz].trim_end_matches('\n');
            let key = if kind == Unit::Code {
                body.to_string()
            } else {
                body.split(isspace)
                    .filter(|w| !w.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            if clen(&key) >= MIN_DUP {
                let k = (kind == Unit::Code, key);
                let ix = *occ_ix.entry(k.clone()).or_insert_with(|| {
                    occ.push((k, vec![]));
                    occ.len() - 1
                });
                occ[ix].1.push((i, ua, uz));
            }
        }
    }
    for ((code, _), places) in &occ {
        if places.len() < 2 {
            continue;
        }
        if *code {
            let keeper = *places.iter().max().unwrap_or(&places[0]);
            for &(i, ua, uz) in places {
                if (i, ua, uz) != keeper && i < b {
                    let d = info.get_mut(&i).expect("info");
                    d.repl
                        .insert((ua, uz), format!("[код как в m{}]", keeper.0));
                    d.refs.insert(keeper.0);
                    *noise.entry("duplicate_code".into()).or_insert(0) += 1;
                }
            }
        } else {
            let kept: Vec<_> = places.iter().filter(|p| p.0 >= b).collect();
            let users: Vec<_> = places
                .iter()
                .filter(|p| p.0 < b && info[&p.0].role == "user")
                .collect();
            let keeper = **kept.first().or(users.first()).unwrap_or(&&places[0]);
            for &(i, ua, uz) in places {
                if (i, ua, uz) != keeper && i < b {
                    let d = info.get_mut(&i).expect("info");
                    d.repl
                        .insert((ua, uz), format!("[абзац как в m{}]", keeper.0));
                    d.refs.insert(keeper.0);
                    *noise.entry("duplicate_paragraphs".into()).or_insert(0) += 1;
                }
            }
        }
    }
    noise.insert("duplicate_messages".into(), dups.len() as i64);
    rep["noise"] = Value::Object(
        noise
            .iter()
            .filter(|(_, v)| **v != 0)
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect(),
    );

    // -- отрисовка --
    let render = |i: usize, whole: bool| -> String {
        let d = &info[&i];
        let rest = if whole {
            d.rest.clone()
        } else if d.role == "user" {
            substitute(&d.rest, &d.repl)
        } else {
            select(&d.rest, &d.repl)
        };
        let headm = format!("[m{i} {}]", d.role);
        let mut body = if rest.is_empty() {
            String::new()
        } else {
            format!(
                "{headm}{}{rest}",
                if fence_rx().is_match(&rest) {
                    "\n"
                } else {
                    " "
                }
            )
        };
        if let Some(p) = &d.prior {
            body = format!("[m{i}: перенос сводки предыдущего сжатия]\n{p}{body}");
        }
        body.trim_end_matches('\n').to_string()
    };
    let mut segs: BTreeMap<usize, String> = BTreeMap::new();
    for &i in &comp {
        let mut sg = render(i, false);
        if let Some(j) = dups.get(&i) {
            if !sg.is_empty() {
                sg = format!("[m{i} {}] (повтор m{j})", info[&i].role);
            }
        }
        segs.insert(i, sg);
    }
    let items: BTreeMap<usize, Vec<(String, String)>> = comp
        .iter()
        .map(|&i| {
            let d = &info[&i];
            let mut v = protected_items(d.prior.as_deref().unwrap_or(""));
            v.extend(protected_items(&d.rest));
            (i, v)
        })
        .collect();
    let missing = |segs: &BTreeMap<usize, String>,
                   i: usize,
                   dropped: &BTreeSet<usize>|
     -> Vec<(String, String)> {
        let refs: BTreeSet<usize> = match dups.get(&i) {
            Some(j) => [*j].into_iter().collect(),
            None => info[&i].refs.clone(),
        };
        let mut hay = if dropped.contains(&i) {
            String::new()
        } else {
            segs[&i].clone()
        };
        for j in refs.iter().filter(|j| !dropped.contains(j)) {
            hay.push('\n');
            if *j >= b {
                hay.push_str(kclean.get(j).map(String::as_str).unwrap_or(""));
            } else {
                hay.push_str(segs.get(j).map(String::as_str).unwrap_or(""));
            }
        }
        items[&i]
            .iter()
            .filter(|(_, it)| !hay.contains(it.as_str()))
            .cloned()
            .collect()
    };
    let none = BTreeSet::new();
    let before: BTreeMap<usize, Vec<(String, String)>> = comp
        .iter()
        .map(|&i| (i, missing(&segs, i, &none)))
        .collect();
    let rehydrated: Vec<usize> = comp
        .iter()
        .copied()
        .filter(|i| !before[i].is_empty() && !dups.contains_key(i))
        .collect();
    for &i in &rehydrated {
        segs.insert(i, render(i, true));
    }
    let mut after: BTreeMap<usize, Vec<(String, String)>> = comp
        .iter()
        .map(|&i| (i, missing(&segs, i, &none)))
        .collect();
    let gate = if after.values().any(|v| !v.is_empty()) {
        "failed"
    } else if !rehydrated.is_empty() {
        "passed_after_rehydration"
    } else {
        "passed"
    };
    let assemble = |segs: &BTreeMap<usize, String>, dropped: &BTreeSet<usize>| -> Vec<Value> {
        let mut block = head(s, b - 1);
        for i in s..b {
            if structural_set.contains(&i) {
                block.push_str(&format!(
                    "[m{i} {}: сохранено выше без изменений]\n",
                    crate::util::py_str(src[i].get("role").unwrap_or(&Value::Null))
                ));
            } else if !dropped.contains(&i) && !segs[&i].is_empty() {
                block.push_str(&segs[&i]);
                block.push('\n');
            }
        }
        block.push_str(TAIL);
        let mut headm = src[b].clone();
        headm["content"] = json!(format!("{block}{}", content_str(&src[b]).unwrap_or("")));
        let mut out: Vec<Value> = src[..s].to_vec();
        out.extend(structural_set.iter().map(|&i| src[i].clone()));
        out.push(headm);
        out.extend(src[b + 1..].iter().cloned());
        out
    };
    let mut out = assemble(&segs, &none);
    let mut delivered = tok.messages(&out)?;
    let mut dropped: Vec<usize> = vec![];
    if let (true, Some(target)) = (a.policy == "strict_budget", a.target) {
        if delivered > target {
            for &i in &comp {
                if info[&i].role != "assistant" || segs[&i].is_empty() {
                    continue;
                }
                dropped.push(i);
                let set: BTreeSet<usize> = dropped.iter().copied().collect();
                out = assemble(&segs, &set);
                delivered = tok.messages(&out)?;
                if delivered <= target {
                    break;
                }
            }
            let set: BTreeSet<usize> = dropped.iter().copied().collect();
            after = comp.iter().map(|&i| (i, missing(&segs, i, &set))).collect();
        }
    }
    let mut rehydrated_tokens = 0;
    for i in rehydrated.iter().filter(|i| !dropped.contains(i)) {
        rehydrated_tokens += tok.count(&info[i].rest)?;
    }
    let compressed = 0.max(delivered - rehydrated_tokens);
    let lost: Vec<Value> = comp
        .iter()
        .flat_map(|&i| {
            after[&i].iter().map(move |(k, it)| {
                json!({"ref": mref(i), "kind": k, "item": it.chars().take(160).collect::<String>()})
            })
        })
        .collect();
    let total: usize = items.values().map(Vec::len).sum();
    let mut by_kind: BTreeMap<String, i64> = BTreeMap::new();
    for v in items.values() {
        for (k, _) in v {
            *by_kind.entry(k.clone()).or_insert(0) += 1;
        }
    }
    let bl = baseline as f64;
    let refs = |v: &mut dyn Iterator<Item = usize>| -> Value { v.map(mref).collect() };
    let upd = json!({
        "compressed_tokens": compressed, "rehydrated_tokens": rehydrated_tokens, "delivered_tokens": delivered,
        "context_reduction": py_round4(1.0 - compressed as f64 / bl), "effective_reduction": py_round4(1.0 - delivered as f64 / bl),
        "compression_ratio": py_round4(delivered as f64 / bl), "kept_recent": src.len() - b,
        "summarized_refs": refs(&mut comp.iter().copied()),
        "verbatim_refs": refs(&mut structural_set.iter().copied()),
        "duplicate_refs": dups.iter().map(|(i, j)| (mref(*i), json!(mref(*j)))).collect::<Map<String, Value>>(),
        "dropped_refs": refs(&mut dropped.iter().copied()),
        "rehydrated_refs": refs(&mut rehydrated.iter().copied()),
        "empty_refs": refs(&mut comp.iter().copied().filter(|i| segs[i].is_empty())),
        "protected_fields_result": {"total": total, "preserved": total - lost.len(), "missing": lost,
            "missing_before_rehydration": before.values().map(Vec::len).sum::<usize>(),
            "by_kind": by_kind},
    });
    for (k, v) in upd.as_object().into_iter().flatten() {
        rep[k] = v.clone();
    }
    let met = a.target.is_none_or(|t| delivered <= t);
    let mut quality = json!({"gate": gate, "checked": "protected_items_verbatim", "semantic_check": "not_run",
        "meaning_preserved": if gate != "failed" && dropped.is_empty() { "protected_items_verified" } else { "not_proven" },
        "rehydrated_refs": rep["rehydrated_refs"]});
    if a.policy == "strict_budget" {
        quality["budget"] =
            json!({"target_tokens": a.target, "met": met, "dropped_refs": rep["dropped_refs"]});
    }
    rep["quality_result"] = quality;
    let reason = if a.policy == "strict_budget" {
        (!met).then_some("target_not_reached")
    } else if gate == "failed" {
        Some("quality_gate_failed")
    } else if rep["effective_reduction"].as_f64().unwrap_or(0.0) < a.min_reduction {
        Some("insufficient_reduction")
    } else {
        None
    };
    let out_hash = digest(&Value::Array(out.clone()));
    if let Some(r) = reason {
        rep["quality_result"]["candidate_output_hash"] = json!(out_hash);
        return Ok(unchanged(rep, r));
    }
    rep["accepted"] = json!(true);
    rep["output_tokens"] = json!(delivered);
    rep["applied_reduction"] = rep["effective_reduction"].clone();
    rep["output_hash"] = json!(out_hash);
    Ok(Outcome {
        messages: out,
        report: rep,
        accepted: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_and_items() {
        assert_eq!(
            split_line("Это т.е. пример. Второе предложение! Третье"),
            vec!["Это т.е. пример.", "Второе предложение!", "Третье"]
        );
        let it = protected_items("Порт 8765 не трогаем. Смотри hub_server.py и /api/control.");
        let kinds: Vec<&str> = it.iter().map(|(k, _)| k.as_str()).collect();
        assert!(
            kinds.contains(&"number")
                && kinds.contains(&"identifier")
                && kinds.contains(&"negation")
        );
        assert!(it.iter().any(|(_, v)| v == "/api/control"));
    }

    #[test]
    fn clean_noise() {
        let mut st = Stats::new();
        let t = clean("\x1b[31mred\x1b[0m\n\n\n\nok  ", true, Some(&mut st), None);
        assert_eq!(t, "red\n\nok");
        assert_eq!(st.get("ansi"), Some(&2));
        assert_eq!(st.get("blank_lines"), Some(&2));
    }

    #[test]
    fn policy_off_and_validation() {
        let ms = json!([{"role": "user", "content": "hi"}]);
        let o = compress_history(&ms, &json!("off"), 4, None, 0.15, None, None).unwrap();
        assert!(!o.accepted && o.report["rejection_reason"] == "policy_off");
        assert!(compress_history(&ms, &json!("nope"), 4, None, 0.15, None, None).is_err());
        assert!(compress_history(&json!([1]), &json!("off"), 4, None, 0.15, None, None).is_err());
    }
}
