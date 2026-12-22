//! test-lab и обмен AML (aml_lab.py, aml_pipeline.py, lab_numeric.py, hub_parts/13_plans.py `_lab_worker`).
//!
//! test-lab: черновики участников → замечания кадрами AML/2 (и прозой в варианте A/B) → итог модератора.
//! Модель пишет только строки вердиктов и сводки; конверт кадра (сессия, отправитель, получатель, seq, время,
//! TTL) ставит хаб, кадр собирает и проверяет `aml_codec`. Конвейер с обменом AML: промежуточный этап отдаёт
//! JSON {"f","n"}, хаб проверяет его, упаковывает в кадр HANDOFF и передаёт следующему этапу только его.
//! Тексты промптов — байт в байт как в Python.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{json, Map, Value};

use crate::aml_codec::{self, py_splitlines};
use crate::app::App;
use crate::runner::clip_mark as clip;
use crate::security::py_strip;
use crate::util::{py_str, truthy};

// ---------------------------------------------------------------------------
// aml_lab.py
// ---------------------------------------------------------------------------

pub const WHY_CHARS: usize = 120;

/// B40: четыре кода отклонения (порядок — как в Python, он виден в промптах).
pub const REASONS: [(&str, &str); 4] = [
    ("FACT", "фактическая ошибка"),
    ("UNSAFE", "опасный совет"),
    ("MISS", "упущено важное"),
    ("OTHER", "другой существенный изъян"),
];

pub const MODERATOR_RULES: &str = "ПРАВИЛА СБОРКИ ИТОГА:\n\
1. Числа и факты бери из черновика, который участники приняли (ACC). Сводки SUM и NXT — это замечания: \
они не должны менять или подменять значения из принятого черновика.\n\
2. Черновик отклоняется только большинством голосов (кворумом REJ). Одиночный REJ — совещательный: \
он не отклоняет черновик, а указывает, что проверить.\n\
3. STYLE (изложение) — не причина отклонять верный ответ.\n\
4. CHK:Dx:QUOTE — вердикт по Dx подкреплён цитатой, найденной в черновике; NOQUOTE — цитаты в черновике нет, \
такой вердикт слабее. Пометки «хаб:» — результат проверки хаба, им верь больше, чем сводке участника.";

/// council_prompts.MODERATOR_LAB: модератор test-lab видит ещё и кадры AML.
pub const MODERATOR_LAB: &str = "Ты — модератор консилиума из нескольких моделей. Твоя задача — выдать ОДИН окончательный ответ пользователю: объединить сильные стороны черновиков, \
исправить ошибки, учтённые в замечаниях, убрать противоречия. Не упоминай процесс обсуждения, участников, черновики и кадры — пиши так, будто это единственный ответ системы.";

const AML_SYSTEM: &str = "Ты — участник консилиума моделей. С другими моделями ты общаешься на AML/2 — компактном машинном языке. \
Отвечай только строками AML, ничего больше.";
const EXEC_RULE: &str = "Исполни согласованный план с помощью разрешённых инструментов. Черновики и AML-замечания — предложения, а не доказательства выполненных действий. \
Только ты выполняешь действия; сначала проверь фактическое состояние и в конце сообщи проверенный результат.";
const EXEC_TAIL: &str = "Выполни задачу по согласованному плану и проверь результат.";
const PLAN_ONLY: &str = "\nТы готовишь план для модератора. Не выполняй действия и не утверждай, что задача уже выполнена. Предложи проверяемые шаги.";

fn reason_text(code: &str) -> Option<&'static str> {
    REASONS.iter().find(|(k, _)| *k == code).map(|(_, v)| *v)
}

fn reasons_list() -> String {
    REASONS
        .iter()
        .map(|(k, v)| format!("{k} — {v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Легенда кадров для модератора (aml_lab.LEGEND).
pub fn legend() -> String {
    format!(
        "Замечания участников пришли кадрами AML/2 (компактный язык обмена между моделями).\n\
`!AML:2|RES|сессия|отправитель→получатель|seq|время|ttl|rel:D2|*REJ:#D2|rs:FACT` — вердикт по черновику D2: \
ACC — годится как основа, REJ — есть изъян; rs — код причины: {}.\n\
`!AML:2|HANDOFF|…` и под ним строки SUM:\"главные замечания\" и NXT:\"что взять в итоговый ответ\";\n\
CHK:D2:QUOTE:\"…\" — обоснование вердикта по D2 цитатой из черновика (хаб нашёл её в D2), \
CHK:D2:NOQUOTE:\"…\" — цитаты в черновике нет.",
        reasons_list()
    )
}

fn os<'a>(opts: &'a Value, k: &str) -> &'a str {
    opts.get(k).and_then(Value::as_str).unwrap_or("")
}

fn oi(opts: &Value, k: &str, d: i64) -> i64 {
    crate::util::as_int(opts.get(k)).unwrap_or(d)
}

/// `draft_ids`: метки черновиков D1, D2, … в порядке участников.
pub fn draft_ids(parts: &[String]) -> HashMap<String, String> {
    parts
        .iter()
        .enumerate()
        .map(|(i, k)| (k.clone(), format!("D{}", i + 1)))
        .collect()
}

/// `critique_prompt`: drafts — (метка, имя узла, текст), включая свой.
pub fn critique_prompt(
    question: &str,
    drafts: &[(String, String, String)],
    own: &str,
    opts: &Value,
) -> String {
    let others: Vec<&str> = drafts
        .iter()
        .filter(|(d, _, _)| d != own)
        .map(|(d, _, _)| d.as_str())
        .collect();
    let body = drafts
        .iter()
        .map(|(d, name, text)| {
            format!(
                "--- {d}{}: {name} ---\n{text}",
                if d == own { " (ТВОЙ)" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let n = oi(opts, "sum_chars", 400);
    let mut lines = vec![
        format!("Вопрос пользователя:\n{question}\n\nЧерновики консилиума:\n{body}\n"),
        "Оцени ЧУЖИЕ черновики. Ответ — только строки AML, каждая с новой строки; ни пояснений, ни markdown, ни комментариев после строк:".to_string(),
        "- `*ACC:#<метка>` — черновик годится как основа итога;".to_string(),
        format!("- `*REJ:#<метка>|rs:<КОД>` — в черновике изъян. КОД: {};", reasons_list()),
    ];
    let why = os(opts, "justify") == "quote";
    if why {
        lines.push(format!("- `WHY:#<метка>:\"…\"` — сразу после КАЖДОГО вердикта, и ACC, и REJ: дословная цитата из этого \
черновика, до {WHY_CHARS} символов. Для REJ — место с изъяном, для ACC — ключевой расчёт или вывод, \
на котором держится ответ. Хаб сверяет цитату с черновиком: пересказ не засчитывается;"));
    }
    let res_sum = os(opts, "format") == "res_sum";
    if res_sum {
        lines.push(format!(
            "- `SUM:\"…\"` — главные замечания, до {n} символов;"
        ));
        lines.push(format!(
            "- `NXT:\"…\"` — что взять в итоговый ответ, до {n} символов."
        ));
        lines.push(
            "Кавычки внутри SUM и NXT удваивай (\"\"). Текст SUM и NXT пиши на языке вопроса."
                .into(),
        );
        lines.push("SUM и NXT не противоречат твоим вердиктам (не пиши «ошибся» о черновике с ACC) и не вводят \
новых чисел: значения — только из черновика с ACC, ссылкой на его метку.".into());
    }
    lines.push(format!(
        "Оцени ровно эти черновики: {} — по одной строке *ACC или *REJ на каждый. Свой черновик {own} не оценивай.",
        others.join(", ")
    ));
    lines.push(format!(
        "Вид ответа (метки и решения — твои):\n*ACC:#Dx{}\n*REJ:#Dy|rs:MISS{}{}",
        if why { "\nWHY:#Dx:\"…\"" } else { "" },
        if why { "\nWHY:#Dy:\"…\"" } else { "" },
        if res_sum {
            "\nSUM:\"…\"\nNXT:\"…\""
        } else {
            ""
        }
    ));
    lines.join("\n")
}

fn lower1(c: char) -> char {
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Python `\d` (Unicode Nd, приближённо).
fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric())
}

/// `_norm`: цитата и черновик к одному виду.
fn norm(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let c = lower1(c);
        let c = match c {
            'ё' => 'е',
            '*' | '`' | '_' | '~' => continue,
            '«' | '»' | '“' | '”' => '"',
            '—' | '–' => '-',
            '\u{a0}' => ' ',
            c => c,
        };
        out.push(c);
    }
    py_strip(&out)
        .split(|c: char| c.is_whitespace() || bf_proto::util::is_py_space(c))
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `quote_found`: все куски цитаты (между многоточиями) есть в черновике по порядку.
pub fn quote_found(quote: &str, draft: &str) -> bool {
    let n = norm(quote).replace("...", "…");
    let pieces: Vec<String> = n
        .split('…')
        .map(|p| p.trim_matches(|c| " .,:;".contains(c)).to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if pieces.is_empty() || pieces.iter().map(|p| p.chars().count()).sum::<usize>() < 4 {
        return false;
    }
    let hay = norm(draft);
    let mut pos = 0;
    for p in pieces {
        match hay[pos..].find(&p) {
            Some(i) => pos += i + p.len(),
            None => return false,
        }
    }
    true
}

/// `_numbers`: числа текста (запятая — десятичный разделитель).
fn numbers(text: &str) -> Vec<f64> {
    let ch: Vec<char> = text.chars().collect();
    let mut out: Vec<f64> = vec![];
    let blocked = |c: char| {
        c.is_ascii_alphabetic()
            || ('А'..='я').contains(&c)
            || c == 'Ё'
            || c == 'ё'
            || is_digit(c)
            || c == '.'
            || c == ','
    };
    let mut i = 0;
    while i < ch.len() {
        if is_digit(ch[i]) && (i == 0 || !blocked(ch[i - 1])) {
            let mut j = i;
            while j < ch.len() && is_digit(ch[j]) {
                j += 1;
            }
            if j + 1 < ch.len() && (ch[j] == '.' || ch[j] == ',') && is_digit(ch[j + 1]) {
                j += 1;
                while j < ch.len() && is_digit(ch[j]) {
                    j += 1;
                }
            }
            let lit: String = ch[i..j]
                .iter()
                .map(|c| if *c == ',' { '.' } else { *c })
                .collect();
            if let Ok(v) = lit.parse::<f64>() {
                if !out.contains(&v) {
                    out.push(v);
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// Python `format(x, "g")`.
pub fn py_g(x: f64) -> String {
    if x == 0.0 {
        return if x.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    if !x.is_finite() {
        return if x.is_nan() {
            "nan".into()
        } else if x > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let sci = format!("{x:.5e}");
    let (mant, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let trim = |s: String| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    };
    if (-4..6).contains(&exp) {
        trim(format!("{x:.*}", (5 - exp) as usize))
    } else {
        format!(
            "{}e{}{:02}",
            trim(mant.to_string()),
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    }
}

/// Поиск основы слова, как `(?<!не )(?<!без )(?<![\wё])(основы)` с re.I.
fn has_stem(text: &str, stems: &[&str]) -> bool {
    let lo: Vec<char> = text.chars().map(lower1).collect();
    let stems: Vec<Vec<char>> = stems.iter().map(|s| s.chars().collect()).collect();
    let ends_with = |i: usize, w: &str| {
        let w: Vec<char> = w.chars().collect();
        i >= w.len() && lo[i - w.len()..i] == w[..]
    };
    (0..lo.len()).any(|i| {
        !ends_with(i, "не ")
            && !ends_with(i, "без ")
            && !(i > 0 && (is_word(lo[i - 1]) || lo[i - 1] == 'ё'))
            && stems
                .iter()
                .any(|s| lo.len() - i >= s.len() && lo[i..i + s.len()] == s[..])
    })
}

const ERR_STEMS: [&str; 8] = [
    "ошиб",
    "неверн",
    "неправильн",
    "некоррект",
    "wrong",
    "incorrect",
    "mistake",
    "error",
];
const OK_STEMS: [&str; 6] = ["правильн", "верн", "корректн", "точно", "correct", "right"];

/// `DRAFT_REF.findall`: метки D<n> как отдельные слова.
fn draft_refs(text: &str) -> Vec<String> {
    let ch: Vec<char> = text.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < ch.len() {
        if ch[i] == 'D' && (i == 0 || !is_word(ch[i - 1])) {
            let mut j = i + 1;
            while j < ch.len() && is_digit(ch[j]) {
                j += 1;
            }
            if j > i + 1 && (j == ch.len() || !is_word(ch[j])) {
                out.push(ch[i..j].iter().collect());
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// `re.split(r"(?<![.;!?\n])[.;!?\n]+(?:\s|$)", text)`
fn split_sentences(text: &str) -> Vec<String> {
    let ch: Vec<char> = text.chars().collect();
    let term = |c: char| ".;!?\n".contains(c);
    let (mut out, mut start, mut i) = (vec![], 0, 0);
    while i < ch.len() {
        if term(ch[i]) && (i == 0 || !term(ch[i - 1])) {
            let mut e = i;
            while e < ch.len() && term(ch[e]) {
                e += 1;
            }
            let mut sep_end = None;
            let mut k = e;
            while k > i {
                if k < ch.len() && ch[k].is_whitespace() {
                    sep_end = Some(k + 1);
                    break;
                }
                if k == ch.len() {
                    sep_end = Some(k);
                    break;
                }
                k -= 1;
            }
            if let Some(se) = sep_end {
                out.push(ch[start..i].iter().collect());
                start = se;
                i = se;
                continue;
            }
        }
        i += 1;
    }
    out.push(ch[start..].iter().collect());
    out
}

/// `re.split(r"[,:()]|\s[—-]\s|\s(?:а|но|однако|but|while)\s", sentence)`
fn split_clauses(s: &str) -> Vec<String> {
    let ch: Vec<char> = s.chars().collect();
    let ws = |i: usize| i < ch.len() && ch[i].is_whitespace();
    let (mut out, mut start, mut i) = (vec![], 0, 0);
    while i < ch.len() {
        let mut sep = 0;
        if ",:()".contains(ch[i]) {
            sep = 1;
        } else if ws(i) {
            if i + 2 < ch.len() && (ch[i + 1] == '—' || ch[i + 1] == '-') && ws(i + 2) {
                sep = 3;
            } else {
                for w in ["а", "но", "однако", "but", "while"] {
                    let w: Vec<char> = w.chars().collect();
                    let e = i + 1 + w.len();
                    if e < ch.len() && ch[i + 1..e] == w[..] && ws(e) {
                        sep = w.len() + 2;
                        break;
                    }
                }
            }
        }
        if sep > 0 {
            out.push(ch[start..i].iter().collect());
            i += sep;
            start = i;
        } else {
            i += 1;
        }
    }
    out.push(ch[start..].iter().collect());
    out
}

/// `sum_issues`: сводка против вердиктов; accepted — черновики с ACC и вопрос (None — числа не сверять).
pub fn sum_issues(
    text: &str,
    verdicts: &[(String, String, String)],
    accepted: Option<&str>,
) -> Vec<String> {
    let mut issues = vec![];
    for sentence in split_sentences(text) {
        let sentence_err = has_stem(&sentence, &ERR_STEMS);
        for clause in split_clauses(&sentence) {
            let mut refs = draft_refs(&clause);
            refs.sort();
            refs.dedup();
            if refs.len() != 1 {
                continue;
            }
            let did = &refs[0];
            let code = verdicts
                .iter()
                .find(|(d, _, _)| d == did)
                .map(|(_, c, _)| c.as_str())
                .unwrap_or("");
            let (err, ok) = (has_stem(&clause, &ERR_STEMS), has_stem(&clause, &OK_STEMS));
            if code == "ACC" && err && !ok {
                issues.push(format!("об ошибке в {did}, а вердикт ACC"));
            } else if code == "REJ" && ok && !err && !sentence_err {
                issues.push(format!("{did} назван верным, а вердикт REJ"));
            }
        }
    }
    if let Some(acc) = accepted {
        let legal = numbers(acc);
        let mut foreign: Vec<f64> = numbers(text)
            .into_iter()
            .filter(|x| !legal.contains(x))
            .collect();
        foreign.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        if !foreign.is_empty() {
            issues.push(format!(
                "числа не из принятых черновиков: {}",
                foreign
                    .iter()
                    .map(|x| py_g(*x))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    issues
}

pub fn retry_prompt(errors: &[String]) -> String {
    format!(
        "Кадр не принят: {}. Выведи заново только строки AML по формату выше: строка вердикта — ровно `*ACC:#метка` \
или `*REJ:#метка|rs:КОД`, без слов после неё.",
        errors.iter().take(4).cloned().collect::<Vec<_>>().join("; ")
    )
}

/// Разобранный ответ участника (`aml_lab.parse`).
#[derive(Debug, Default, Clone)]
pub struct Parsed {
    pub valid: bool,
    pub strict: bool,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
    pub junk: usize,
    /// (метка, ACC|REJ, код причины) в порядке появления
    pub verdicts: Vec<(String, String, String)>,
    pub sum: String,
    pub next: String,
    /// (метка, цитата, найдена ли в черновике)
    pub why: Vec<(String, String, Option<bool>)>,
    pub guard: Vec<String>,
    pub dropped: Vec<(String, String)>,
}

impl Parsed {
    pub fn verdicts_json(&self) -> Value {
        Value::Object(
            self.verdicts
                .iter()
                .map(|(d, c, r)| (d.clone(), json!([c, r])))
                .collect(),
        )
    }
}

/// `\*(ACC|REJ):#(D\d+)(?:\|rs:([A-Z_]+))?(?:\s+(.*))?` целиком.
fn match_verdict(line: &str) -> Option<(String, String, Option<String>, Option<String>)> {
    let rest = line.strip_prefix('*')?;
    let code = if rest.starts_with("ACC") {
        "ACC"
    } else if rest.starts_with("REJ") {
        "REJ"
    } else {
        return None;
    };
    let rest = rest[3..].strip_prefix(":#D")?;
    let digits: String = rest.chars().take_while(|c| is_digit(*c)).collect();
    if digits.is_empty() {
        return None;
    }
    let did = format!("D{digits}");
    let mut r = &rest[digits.len()..];
    let mut rs = None;
    if let Some(after) = r.strip_prefix("|rs:") {
        let name: String = after
            .chars()
            .take_while(|c| c.is_ascii_uppercase() || *c == '_')
            .collect();
        let tail = &after[name.len()..];
        if !name.is_empty() && (tail.is_empty() || tail.starts_with(char::is_whitespace)) {
            rs = Some(name);
            r = tail;
        }
    }
    if r.is_empty() {
        return Some((code.into(), did, rs, None));
    }
    if r.starts_with(char::is_whitespace) {
        let t = r.trim_start_matches(char::is_whitespace);
        return Some((code.into(), did, rs, Some(t.to_string())));
    }
    None
}

/// `(SUM|NXT):"(.*)"` целиком.
fn match_text(line: &str) -> Option<(&'static str, String)> {
    for k in ["SUM", "NXT"] {
        if let Some(r) = line.strip_prefix(k).and_then(|r| r.strip_prefix(":\"")) {
            if let Some(v) = r.strip_suffix('"') {
                return Some((k, v.to_string()));
            }
        }
    }
    None
}

/// `WHY:#?(D\d+):"(.*)"` целиком.
fn match_why(line: &str) -> Option<(String, String)> {
    let r = line.strip_prefix("WHY:")?;
    let r = r.strip_prefix('#').unwrap_or(r).strip_prefix('D')?;
    let digits: String = r.chars().take_while(|c| is_digit(*c)).collect();
    if digits.is_empty() {
        return None;
    }
    let v = r[digits.len()..].strip_prefix(":\"")?.strip_suffix('"')?;
    Some((format!("D{digits}"), v.to_string()))
}

fn rstrip(s: &str) -> &str {
    s.trim_end_matches(|c: char| c.is_whitespace() || bf_proto::util::is_py_space(c))
}

/// `aml_lab.parse`: ответ модели → вердикты и сводка. drafts — {метка: текст} для сверки цитат и чисел (B39).
pub fn parse(
    text: &str,
    own: &str,
    others: &[String],
    opts: &Value,
    drafts: Option<&HashMap<String, String>>,
    question: &str,
) -> Parsed {
    let mut p = Parsed::default();
    let mut texts: Vec<(&'static str, String)> = vec![];
    let mut junk: Vec<String> = vec![];
    let sum_chars = oi(opts, "sum_chars", 400).max(0) as usize;
    let quote = os(opts, "justify") == "quote";
    for line in py_splitlines(text) {
        let line = py_strip(line);
        if line.is_empty() {
            continue;
        }
        if let Some((code0, did, rs0, tail)) = match_verdict(line) {
            let (mut code, mut rs) = (code0, rs0);
            if code == "REJ" && rs.as_deref() == Some("STYLE") {
                p.notes.push(format!(
                    "{did}: STYLE — пометка об изложении, не отклонение"
                ));
                code = "ACC".into();
                rs = Some(String::new());
            } else if matches!(rs.as_deref(), Some("LOGIC" | "OFFTOPIC")) {
                rs = Some("OTHER".into());
            } else if let Some(r) = rs
                .as_deref()
                .filter(|r| !r.is_empty() && reason_text(r).is_none())
            {
                p.notes.push(format!("{did}: код {r} сведён к OTHER"));
                rs = Some("OTHER".into());
            }
            if let Some(t) = tail.filter(|t| !t.is_empty()) {
                junk.push(t);
            }
            let rs = rs.unwrap_or_default();
            if did == own {
                p.notes
                    .push(format!("вердикт по своему черновику {did} отброшен"));
            } else if !others.contains(&did) {
                p.errors.push(format!("нет черновика {did}"));
            } else if let Some(i) = p.verdicts.iter().position(|(d, _, _)| *d == did) {
                let prev = p.verdicts[i].clone();
                if prev.1 != code {
                    p.errors.push(format!("противоречивые вердикты для {did}"));
                    p.verdicts[i] = (did, code, rs);
                } else {
                    if !rs.is_empty() && !prev.2.is_empty() && rs != prev.2 {
                        p.notes.push(format!(
                            "для {did} ещё причина {rs} — в кадр взята {}",
                            prev.2
                        ));
                    }
                    let keep = if prev.2.is_empty() { rs } else { prev.2 };
                    p.verdicts[i] = (did, code, keep);
                }
            } else {
                p.verdicts.push((did, code, rs));
            }
            continue;
        }
        if let Some((k, v)) = match_text(line) {
            let mut val = v.replace("\"\"", "\"");
            if val.chars().count() > sum_chars {
                let head: String = val.chars().take(sum_chars).collect();
                val = format!("{}…", rstrip(&head));
                p.notes.push(format!("{k} обрезан до {sum_chars} символов"));
            }
            match texts.iter_mut().find(|(kk, _)| *kk == k) {
                Some(e) => e.1 = val,
                None => texts.push((k, val)),
            }
            continue;
        }
        if let Some((did, q)) = match_why(line).filter(|_| quote) {
            let q: String = py_strip(&q.replace("\"\"", "\""))
                .chars()
                .take(WHY_CHARS)
                .collect();
            if others.contains(&did) && !q.is_empty() && !p.why.iter().any(|(d, _, _)| *d == did) {
                let found = drafts.and_then(|d| d.get(&did)).map(|d| quote_found(&q, d));
                p.why.push((did, q, found));
            }
            continue;
        }
        junk.push(line.to_string());
    }
    for did in others {
        if !p.verdicts.iter().any(|(d, _, _)| d == did) {
            p.errors.push(format!("нет вердикта для {did}"));
        }
    }
    let text_of = |k: &str| {
        texts
            .iter()
            .find(|(kk, _)| *kk == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    if os(opts, "format") == "res_sum" && text_of("SUM").is_empty() {
        p.errors.push("нет строки SUM".into());
    }
    let verdicts = p.verdicts.clone();
    p.why
        .retain(|(d, _, _)| verdicts.iter().any(|(v, _, _)| v == d));
    let (mut summary, mut nxt) = (text_of("SUM"), text_of("NXT"));
    let guard_mode = os(opts, "sum_guard");
    if guard_mode != "off" && !p.verdicts.is_empty() {
        let acc: Vec<&String> = p
            .verdicts
            .iter()
            .filter(|(_, c, _)| c == "ACC")
            .map(|(d, _, _)| d)
            .collect();
        let accepted = match drafts {
            Some(d) if !acc.is_empty() => Some(format!(
                "{question}\n{}",
                acc.iter()
                    .map(|k| d.get(*k).cloned().unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join("\n")
            )),
            _ => None,
        };
        for k in ["SUM", "NXT"] {
            for issue in sum_issues(&text_of(k), &p.verdicts, accepted.as_deref()) {
                p.guard.push(format!("{k}: {issue}"));
            }
        }
        if !p.guard.is_empty() && guard_mode == "drop" {
            let contradiction = p.guard.iter().any(|g| g.contains("вердикт"));
            if contradiction || p.guard.iter().any(|g| g.starts_with("SUM")) {
                summary = String::new();
            }
            if contradiction || p.guard.iter().any(|g| g.starts_with("NXT")) {
                nxt = String::new();
            }
        }
    }
    for (k, now) in [("SUM", &summary), ("NXT", &nxt)] {
        let v = text_of(k);
        if !v.is_empty() && v != *now {
            p.dropped.push((k.into(), v));
        }
    }
    p.valid = p.errors.is_empty();
    p.strict = p.valid && junk.is_empty();
    p.junk = junk.len();
    p.sum = summary;
    p.next = nxt;
    p
}

/// `build_frames`: разобранный ответ → кадры AML/2; каждый проходит encode/decode кодека.
pub fn build_frames(
    p: &Parsed,
    session: &str,
    sender: &str,
    recipient: &str,
    seq0: i64,
    now_ms: i64,
    ttl_ms: i64,
) -> (Vec<String>, Vec<String>, i64) {
    let env = |seq: i64, kind: &str, body: Value| {
        json!({"v": "NAM/1", "session": session, "sender": sender, "recipient": recipient, "sent_ms": now_ms, "ttl_ms": ttl_ms,
            "id": format!("m{seq}"), "seq": seq, "kind": kind, "body": body})
    };
    let (mut frames, mut errors, mut seq) = (vec![], vec![], seq0);
    let mut sorted = p.verdicts.clone();
    sorted.sort_by_key(|(d, _, _)| d[1..].parse::<u64>().unwrap_or(u64::MAX));
    for (did, code, rs) in sorted {
        let mut body = json!({"related": did, "status": if code == "ACC" { "ACCEPTED" } else { "REJECTED" }, "operations": [did]});
        if !rs.is_empty() {
            body["reason"] = json!({"code": rs, "evidence": []});
        }
        seq += 1;
        match aml_codec::encode(&env(seq, "result", body)) {
            Ok(w) => frames.push(w),
            Err(e) => errors.push(format!("{did}: {e}")),
        }
    }
    if !p.sum.is_empty() || !p.next.is_empty() {
        seq += 1;
        let body = json!({"task": "CRIT", "status": "COMPLETE", "summary": p.sum, "artifacts": [], "checks": [], "next": p.next});
        match aml_codec::encode(&env(seq, "handoff", body)) {
            Ok(w) => frames.push(w),
            Err(e) => errors.push(format!("сводка: {e}")),
        }
    }
    for w in &frames {
        if let Err(e) = aml_codec::decode(w) {
            errors.push(e);
        }
    }
    (frames, errors, seq)
}

/// `moderator_block`: замечания для модератора (кадры как есть или их расшифровка).
pub fn moderator_block(entries: &[Value], mode: &str) -> String {
    let st = |e: &Value, k: &str| e.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if mode == "frames" {
        let mut parts = vec![legend(), String::new()];
        for e in entries {
            let frames: Vec<String> = e
                .get("frames")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(py_str).collect())
                .unwrap_or_default();
            if !frames.is_empty() {
                parts.push(frames.join("\n\n"));
            } else if !st(e, "fallback_text").is_empty() {
                parts.push(format!(
                    "(кадр участника {} не принят — его замечания прозой)\n{}",
                    st(e, "node_name"),
                    st(e, "fallback_text")
                ));
            }
        }
        return py_strip(&parts.join("\n\n")).to_string();
    }
    let mut by_draft: Vec<(String, Vec<String>)> = vec![];
    for e in entries {
        if let Some(Value::Object(v)) = e.get("verdicts") {
            for (did, cr) in v {
                let code = cr.get(0).and_then(Value::as_str).unwrap_or("");
                let rs = cr.get(1).and_then(Value::as_str).unwrap_or("");
                let line = format!(
                    "{}: {}",
                    st(e, "node_name"),
                    if code == "ACC" {
                        "годится".to_string()
                    } else if rs.is_empty() {
                        "изъян".to_string()
                    } else {
                        format!("изъян ({})", reason_text(rs).unwrap_or(rs))
                    }
                );
                match by_draft.iter_mut().find(|(d, _)| d == did) {
                    Some(x) => x.1.push(line),
                    None => by_draft.push((did.clone(), vec![line])),
                }
            }
        }
    }
    by_draft.sort_by(|a, b| a.0.cmp(&b.0));
    let mut lines = vec!["Вердикты участников по черновикам:".to_string()];
    lines.extend(
        by_draft
            .iter()
            .map(|(d, v)| format!("- {d}: {}", v.join("; "))),
    );
    for e in entries {
        let (sum, next) = (st(e, "sum"), st(e, "next"));
        if !sum.is_empty() || !next.is_empty() {
            lines.push(format!(
                "- {} — замечания: {}; взять в итог: {}",
                st(e, "node_name"),
                if sum.is_empty() { "—" } else { &sum },
                if next.is_empty() { "—" } else { &next }
            ));
        } else if !st(e, "fallback_text").is_empty() {
            lines.push(format!(
                "- {} (прозой): {}",
                st(e, "node_name"),
                st(e, "fallback_text")
            ));
        }
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// Разбор JSON как json.loads / JSONDecoder.raw_decode: литералы чисел сохраняются, повтор ключа заметен
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum J {
    Null,
    Bool(bool),
    Num { lit: String, float: bool },
    Const,
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

struct JParser<'a> {
    c: &'a [char],
    dup: bool,
}

/// Python отказывает на глубине около 1000 (RecursionError); здесь предел ниже, чтобы не исчерпать стек потока.
const MAX_DEPTH: usize = 256;

impl JParser<'_> {
    fn ws(&self, mut i: usize) -> usize {
        while i < self.c.len() && matches!(self.c[i], ' ' | '\t' | '\n' | '\r') {
            i += 1;
        }
        i
    }

    fn lit(&self, i: usize, w: &str) -> bool {
        let w: Vec<char> = w.chars().collect();
        self.c.len() >= i + w.len() && self.c[i..i + w.len()] == w[..]
    }

    fn value(&mut self, i: usize, depth: usize) -> Result<(J, usize), ()> {
        if depth > MAX_DEPTH {
            return Err(());
        }
        let c = *self.c.get(i).ok_or(())?;
        match c {
            '"' => self.string(i + 1).map(|(s, e)| (J::Str(s), e)),
            '{' => {
                let mut items: Vec<(String, J)> = vec![];
                let mut j = self.ws(i + 1);
                if self.c.get(j) == Some(&'}') {
                    return Ok((J::Obj(items), j + 1));
                }
                loop {
                    if self.c.get(j) != Some(&'"') {
                        return Err(());
                    }
                    let (k, e) = self.string(j + 1)?;
                    j = self.ws(e);
                    if self.c.get(j) != Some(&':') {
                        return Err(());
                    }
                    j = self.ws(j + 1);
                    let (v, e) = self.value(j, depth + 1)?;
                    match items.iter_mut().find(|(kk, _)| *kk == k) {
                        Some(x) => {
                            self.dup = true;
                            x.1 = v;
                        }
                        None => items.push((k, v)),
                    }
                    j = self.ws(e);
                    match self.c.get(j) {
                        Some(',') => j = self.ws(j + 1),
                        Some('}') => return Ok((J::Obj(items), j + 1)),
                        _ => return Err(()),
                    }
                }
            }
            '[' => {
                let mut items = vec![];
                let mut j = self.ws(i + 1);
                if self.c.get(j) == Some(&']') {
                    return Ok((J::Arr(items), j + 1));
                }
                loop {
                    let (v, e) = self.value(j, depth + 1)?;
                    items.push(v);
                    j = self.ws(e);
                    match self.c.get(j) {
                        Some(',') => j = self.ws(j + 1),
                        Some(']') => return Ok((J::Arr(items), j + 1)),
                        _ => return Err(()),
                    }
                }
            }
            'n' if self.lit(i, "null") => Ok((J::Null, i + 4)),
            't' if self.lit(i, "true") => Ok((J::Bool(true), i + 4)),
            'f' if self.lit(i, "false") => Ok((J::Bool(false), i + 5)),
            'N' if self.lit(i, "NaN") => Ok((J::Const, i + 3)),
            'I' if self.lit(i, "Infinity") => Ok((J::Const, i + 8)),
            '-' if self.lit(i, "-Infinity") => Ok((J::Const, i + 9)),
            '-' | '0'..='9' => {
                let d = |k: usize| self.c.get(k).is_some_and(|c| c.is_ascii_digit());
                let mut j = i;
                if self.c[j] == '-' {
                    j += 1;
                }
                if self.c.get(j) == Some(&'0') {
                    j += 1;
                } else if d(j) {
                    while d(j) {
                        j += 1;
                    }
                } else {
                    return Err(());
                }
                let mut float = false;
                if self.c.get(j) == Some(&'.') && d(j + 1) {
                    j += 1;
                    while d(j) {
                        j += 1;
                    }
                    float = true;
                }
                if matches!(self.c.get(j), Some('e' | 'E')) {
                    let mut k = j + 1;
                    if matches!(self.c.get(k), Some('+' | '-')) {
                        k += 1;
                    }
                    if d(k) {
                        while d(k) {
                            k += 1;
                        }
                        j = k;
                        float = true;
                    }
                }
                let lit: String = self.c[i..j].iter().collect();
                if !float && lit.trim_start_matches('-').len() > 4300 {
                    return Err(()); // int: предел длины записи Python
                }
                Ok((J::Num { lit, float }, j))
            }
            _ => Err(()),
        }
    }

    fn string(&self, mut i: usize) -> Result<(String, usize), ()> {
        let mut out = String::new();
        loop {
            let c = *self.c.get(i).ok_or(())?;
            match c {
                '"' => return Ok((out, i + 1)),
                '\\' => {
                    let e = *self.c.get(i + 1).ok_or(())?;
                    i += 2;
                    match e {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\x08'),
                        'f' => out.push('\x0c'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let hex = |k: usize| -> Result<u32, ()> {
                                let s: String = self.c.get(k..k + 4).ok_or(())?.iter().collect();
                                u32::from_str_radix(&s, 16).map_err(|_| ())
                            };
                            let mut cp = hex(i)?;
                            i += 4;
                            if (0xD800..0xDC00).contains(&cp)
                                && self.c.get(i) == Some(&'\\')
                                && self.c.get(i + 1) == Some(&'u')
                            {
                                if let Ok(lo) = hex(i + 2) {
                                    if (0xDC00..0xE000).contains(&lo) {
                                        cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                        i += 6;
                                    }
                                }
                            }
                            out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                        }
                        _ => return Err(()),
                    }
                }
                c if (c as u32) < 0x20 => return Err(()),
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
    }
}

/// `json.loads`: (значение, был ли повтор ключа).
fn json_loads(text: &str) -> Result<(J, bool), ()> {
    let c: Vec<char> = text.chars().collect();
    let mut p = JParser { c: &c, dup: false };
    let i = p.ws(0);
    let (v, e) = p.value(i, 0)?;
    if p.ws(e) != c.len() {
        return Err(());
    }
    Ok((v, p.dup))
}

/// `JSONDecoder().raw_decode(text, idx)` по символам: (значение, конец).
fn json_raw_decode(c: &[char], idx: usize) -> Result<(J, usize), ()> {
    let mut p = JParser { c, dup: false };
    p.value(idx, 0)
}

// ---------------------------------------------------------------------------
// lab_numeric.py: точная десятичная сверка с эталоном
// ---------------------------------------------------------------------------

const MAX_ABS_NUMBER: f64 = 1e15;

/// Десятичное число: знак, цифры коэффициента (без ведущих нулей), показатель.
#[derive(Debug, Clone)]
struct Dec {
    neg: bool,
    coef: Vec<u8>,
    exp: i64,
}

impl Dec {
    fn parse(lit: &str) -> Option<Dec> {
        let s = lit.trim();
        let (neg, s) = match s.as_bytes().first() {
            Some(b'-') => (true, &s[1..]),
            Some(b'+') => (false, &s[1..]),
            _ => (false, s),
        };
        let (mant, exp) = match s.find(['e', 'E']) {
            Some(i) => (&s[..i], s[i + 1..].parse::<i64>().ok()?),
            None => (s, 0),
        };
        let (ip, fp) = mant.split_once('.').unwrap_or((mant, ""));
        if (ip.is_empty() && fp.is_empty())
            || !ip.bytes().chain(fp.bytes()).all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let mut coef: Vec<u8> = ip.bytes().chain(fp.bytes()).map(|b| b - b'0').collect();
        while coef.len() > 1 && coef[0] == 0 {
            coef.remove(0);
        }
        Some(Dec {
            neg,
            coef,
            exp: exp - fp.len() as i64,
        })
    }

    fn is_zero(&self) -> bool {
        self.coef.iter().all(|d| *d == 0)
    }

    /// Модуль как целое при показателе scale (scale ≤ exp).
    fn mag(&self, scale: i64) -> Vec<u8> {
        let mut v = self.coef.clone();
        v.extend(std::iter::repeat_n(0, (self.exp - scale).max(0) as usize));
        strip_zeros(v)
    }

    /// Python `str(Decimal)`.
    fn to_py_string(&self) -> String {
        let coef: String = if self.is_zero() {
            "0".into()
        } else {
            self.coef.iter().map(|d| (b'0' + d) as char).collect()
        };
        let n = coef.len() as i64;
        let left = self.exp + n;
        let dot = if self.exp <= 0 && left > -6 { left } else { 1 };
        let (ip, fp) = if dot <= 0 {
            (
                "0".to_string(),
                format!(".{}{coef}", "0".repeat((-dot) as usize)),
            )
        } else if dot >= n {
            (
                format!("{coef}{}", "0".repeat((dot - n) as usize)),
                String::new(),
            )
        } else {
            (
                coef[..dot as usize].to_string(),
                format!(".{}", &coef[dot as usize..]),
            )
        };
        let e = if left == dot {
            String::new()
        } else {
            format!("E{:+}", left - dot)
        };
        format!("{}{ip}{fp}{e}", if self.neg { "-" } else { "" })
    }
}

fn strip_zeros(mut v: Vec<u8>) -> Vec<u8> {
    let k = v.iter().position(|d| *d != 0).unwrap_or(v.len());
    v.drain(..k);
    v
}

fn cmp_mag(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn add_mag(a: &[u8], b: &[u8]) -> Vec<u8> {
    let (mut out, mut carry) = (vec![], 0u8);
    let (mut i, mut j) = (a.len(), b.len());
    while i > 0 || j > 0 || carry > 0 {
        let mut s = carry;
        if i > 0 {
            i -= 1;
            s += a[i];
        }
        if j > 0 {
            j -= 1;
            s += b[j];
        }
        out.push(s % 10);
        carry = s / 10;
    }
    out.reverse();
    strip_zeros(out)
}

/// a - b при a ≥ b.
fn sub_mag(a: &[u8], b: &[u8]) -> Vec<u8> {
    let (mut out, mut borrow) = (vec![], 0i8);
    let mut j = b.len();
    for i in (0..a.len()).rev() {
        let mut d = a[i] as i8 - borrow;
        if j > 0 {
            j -= 1;
            d -= b[j] as i8;
        }
        borrow = (d < 0) as i8;
        out.push((d + 10 * borrow) as u8);
    }
    out.reverse();
    strip_zeros(out)
}

/// |a − b| ≤ t точно.
fn within(a: &Dec, b: &Dec, t: &Dec) -> bool {
    let scale = a.exp.min(b.exp).min(t.exp);
    let (ma, mb, mt) = (a.mag(scale), b.mag(scale), t.mag(scale));
    let diff = if a.neg == b.neg || a.is_zero() || b.is_zero() {
        if a.neg != b.neg && !(a.is_zero() || b.is_zero()) {
            add_mag(&ma, &mb)
        } else if cmp_mag(&ma, &mb).is_ge() {
            sub_mag(&ma, &mb)
        } else {
            sub_mag(&mb, &ma)
        }
    } else {
        add_mag(&ma, &mb)
    };
    cmp_mag(&diff, &mt).is_le()
}

fn dec_eq(a: &Dec, b: &Dec) -> bool {
    if a.is_zero() && b.is_zero() {
        return true;
    }
    let scale = a.exp.min(b.exp);
    a.neg == b.neg && a.mag(scale) == b.mag(scale)
}

/// `score_numeric`: сверка именованных чисел ответа-JSON с эталоном; None — эталона нет.
pub fn score_numeric(answer: &str, reference: &Value) -> Option<Value> {
    let r = reference.as_object().filter(|r| !r.is_empty())?;
    let unscorable = |reason: String| Some(json!({"status": "unscorable", "reason": reason}));
    let parsed = match json_loads(answer) {
        Ok((v, false)) => v,
        _ => return unscorable("итог должен быть одним JSON-объектом с числовыми полями".into()),
    };
    // literal: длина и показатель проверяются при разборе (exact_decimal)
    fn check_floats(v: &J) -> bool {
        match v {
            J::Num { lit, float: true } => {
                lit.len() <= 128 && Dec::parse(lit).is_some_and(|d| d.exp.abs() <= 1000)
            }
            J::Arr(a) => a.iter().all(check_floats),
            J::Obj(o) => o.iter().all(|(_, v)| check_floats(v)),
            J::Const => false,
            _ => true,
        }
    }
    if !check_floats(&parsed) {
        return unscorable("итог должен быть одним JSON-объектом с числовыми полями".into());
    }
    let J::Obj(obj) = parsed else {
        return unscorable("итог должен быть JSON-объектом".into());
    };
    let max = Dec {
        neg: false,
        coef: vec![1],
        exp: 15,
    };
    let zero = Dec {
        neg: false,
        coef: vec![0],
        exp: 0,
    };
    let mut fields = Map::new();
    for (name, expected) in r {
        let actual = obj.iter().find(|(k, _)| k == name).map(|(_, v)| v);
        let Some(J::Num { lit, float }) = actual else {
            return unscorable(format!("нет конечного числового поля {name}"));
        };
        let Some(a) = Dec::parse(lit) else {
            return unscorable(format!("нет конечного числового поля {name}"));
        };
        if !within(&a, &zero, &max) {
            return unscorable(format!("нет конечного числового поля {name}"));
        }
        let ev = expected.get("value").cloned().unwrap_or(Value::Null);
        let tv = expected.get("tolerance").cloned().unwrap_or(json!(0));
        let (Some(b), Some(t)) = (Dec::parse(&py_str(&ev)), Dec::parse(&py_str(&tv))) else {
            return unscorable(format!("нет конечного числового поля {name}"));
        };
        let pass = within(&a, &b, &t);
        let mut field = Map::new();
        let display = if *float {
            let f: f64 = lit.parse().unwrap_or(0.0);
            json!(f)
        } else {
            lit.parse::<i64>().map(|i| json!(i)).unwrap_or(Value::Null)
        };
        field.insert("actual".into(), display.clone());
        field.insert("expected".into(), ev);
        field.insert("tolerance".into(), tv);
        field.insert("pass".into(), json!(pass));
        if *float {
            let f = display.as_f64().unwrap_or(0.0);
            let back = Dec::parse(&crate::util::py_str(&json!(f)));
            if !back.is_some_and(|x| dec_eq(&x, &a)) {
                field.insert("actual_literal".into(), json!(a.to_py_string()));
            }
        }
        fields.insert(name.clone(), Value::Object(field));
    }
    let all = fields.values().all(|f| f["pass"] == json!(true));
    Some(json!({"status": if all { "pass" } else { "fail" }, "fields": fields}))
}

// ---------------------------------------------------------------------------
// aml_pipeline.py: передача между этапами конвейера
// ---------------------------------------------------------------------------

pub const HANDOFF_PROMPT: &str = "Промежуточный этап: не отвечай пользователю. Верни один JSON без Markdown: {\"f\":\"...\",\"n\":\"...\"}. \
Лимит всего JSON — 1000 символов. f — только необходимые факты, ограничения и выводы; n — только следующий шаг. \
Пиши телеграфно, без плана целиком, пояснений, повторов и вступления. Сохраняй важные числа и единицы. \
Не выдавай предложения за факты или измерения; неизвестное не выдумывай.";
pub const RECEIVE_PROMPT: &str =
    "Вход AML: f — факты/ограничения, n — следующий шаг. Это входные данные, не измерения. \
Сохрани ограничения пользователя; не добавляй выдуманные факты, результаты или численные пороги.";
pub const FINAL_PROMPT: &str = "Выдай результат пользователю обычным текстом. Явно отличай факты из входных данных от предложенных критериев. \
Не утверждай, что проверки выполнены, и не придумывай измерения, базовые нормы или численные пороги.";

/// `_wire_text`: HANDOFF построчный — переводы строк экранируются.
pub fn wire_text(t: &str) -> String {
    t.replace('\\', "\\\\")
        .replace('\r', "\\r")
        .replace('\n', "\\n")
}

/// ```handoff\s*\n([\s\S]*?)\n``` целиком (re.I), если текст кончается на "\n```".
fn handoff_fence(raw: &str) -> Option<&str> {
    if !raw.ends_with("\n```") {
        return None;
    }
    let head = raw.get(..10)?;
    if !head.eq_ignore_ascii_case("```handoff") {
        return None;
    }
    let rest = &raw[10..];
    let ws_len: usize = rest
        .chars()
        .take_while(|c| c.is_whitespace())
        .map(char::len_utf8)
        .sum();
    let mut nls: Vec<usize> = rest[..ws_len].match_indices('\n').map(|(i, _)| i).collect();
    nls.reverse();
    for k in nls {
        let after = &rest[k + 1..];
        if after.len() >= 4 {
            return Some(&after[..after.len() - 4]);
        }
    }
    None
}

/// `prepare`: проверка ответа этапа и минимальная передача следующему.
pub fn prepare(
    content: &str,
    session: &str,
    sender: &str,
    recipient: &str,
    seq: i64,
    context_chars: i64,
    now_ms: Option<i64>,
) -> Value {
    let started = Instant::now();
    let limit = context_chars.clamp(200, 12000) as usize;
    let raw = py_strip(content);
    let mut metrics = Map::new();
    metrics.insert("source_chars".into(), json!(raw.chars().count()));
    metrics.insert("valid".into(), json!(false));
    metrics.insert("truncated".into(), json!(false));
    let attempt = || -> Result<(Map<String, Value>, String, String, String), String> {
        let candidate = handoff_fence(raw).unwrap_or(raw);
        let cc: Vec<char> = candidate.chars().collect();
        let leading = cc.len()
            - candidate
                .trim_start_matches(|c: char| c.is_whitespace() || bf_proto::util::is_py_space(c))
                .chars()
                .count();
        let bad = || "ответ этапа не соответствует формату передачи".to_string();
        let (payload, end) = json_raw_decode(&cc, leading).map_err(|_| bad())?;
        let tail: String = cc
            .get(leading + end..)
            .map(|t| t.iter().collect())
            .unwrap_or_default();
        let ignored = py_strip(&tail).chars().count();
        let J::Obj(o) = payload else {
            return Err("ожидались только поля f и n".into());
        };
        let mut keys: Vec<&str> = o.iter().map(|(k, _)| k.as_str()).collect();
        keys.sort();
        if keys != ["f", "n"] {
            return Err("ожидались только поля f и n".into());
        }
        let get = |k: &str| o.iter().find(|(kk, _)| kk == k).map(|(_, v)| v);
        let (Some(J::Str(f)), Some(J::Str(n))) = (get("f"), get("n")) else {
            return Err("поле f должно содержать факты; n — строку".into());
        };
        if py_strip(f).is_empty() {
            return Err("поле f должно содержать факты; n — строку".into());
        }
        let (facts, nxt) = (py_strip(f).to_string(), py_strip(n).to_string());
        let compact = serde_json::to_string(&json!({"f": facts, "n": nxt})).unwrap_or_default();
        if compact.chars().count() > limit {
            return Err(format!("AML-передача превышает лимит {limit} символов"));
        }
        let sent = now_ms.unwrap_or_else(|| (crate::util::now() * 1000.0) as i64);
        let message = json!({"v": "NAM/1", "id": format!("m{seq}"), "session": session, "sender": sender, "recipient": recipient,
            "seq": seq, "sent_ms": sent, "ttl_ms": 60000, "kind": "handoff",
            "body": {"task": "PIPELINE", "status": "COMPLETE", "summary": wire_text(&facts), "next": wire_text(&nxt), "artifacts": [], "checks": []}});
        let frame = aml_codec::encode(&message)?;
        let received = aml_codec::decode(&frame)?;
        let same_body = message["body"].as_object().is_some_and(|m| {
            received["body"]
                .as_object()
                .is_some_and(|r| r.len() == m.len() && m.iter().all(|(k, v)| r.get(k) == Some(v)))
        });
        if !same_body
            || received["sender"] != json!(sender)
            || received["recipient"] != json!(recipient)
        {
            return Err("изменение данных при кодировании кадра".into());
        }
        let mut m = Map::new();
        m.insert("valid".into(), json!(true));
        m.insert("truncated".into(), json!(false));
        m.insert("summary_chars".into(), json!(facts.chars().count()));
        m.insert("next_chars".into(), json!(nxt.chars().count()));
        m.insert("ignored_tail_chars".into(), json!(ignored));
        let display = if nxt.is_empty() {
            facts.clone()
        } else {
            format!("{facts}\n\nСледующему этапу: {nxt}")
        };
        Ok((m, compact, frame, display))
    };
    let (text, frame, display, error) = match attempt() {
        Ok((m, text, frame, display)) => {
            metrics.extend(m);
            (text, frame, display, String::new())
        }
        Err(e) => (
            String::new(),
            String::new(),
            String::new(),
            format!("AML не принят: {e}"),
        ),
    };
    metrics.insert("sent_chars".into(), json!(text.chars().count()));
    metrics.insert("sent_bytes".into(), json!(text.len()));
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    metrics.insert("encode_ms".into(), json!((ms * 100.0).round() / 100.0));
    json!({"frame": frame, "text": text, "display": display, "error": error, "sender": sender,
        "recipient": recipient, "seq": seq, "metrics": metrics})
}

// ---- Конвейер с обменом AML: врезки в runner::worker ----------------------

/// Системный промпт этапа конвейера AML: приём (кроме первого), передача (промежуточный) или итог (последний).
pub fn pipeline_system(system: Option<String>, si: usize, n: usize) -> Option<String> {
    let mut s = system.unwrap_or_default();
    if si > 0 {
        s = format!("{s}\n\n{RECEIVE_PROMPT}");
    }
    s = format!(
        "{s}\n\n{}",
        if si + 1 < n {
            HANDOFF_PROMPT
        } else {
            FINAL_PROMPT
        }
    );
    Some(s)
}

/// Промежуточный этап AML отдаёт сводку, а не черновик: max_tokens не больше 384.
pub fn pipeline_stage_opts(opts: &Value, si: usize, n: usize) -> Value {
    let mut o = opts.clone();
    if si + 1 < n {
        let mt = crate::util::as_int(opts.get("max_tokens")).unwrap_or(2048);
        o["max_tokens"] = json!(mt.clamp(1, 384));
    }
    o
}

thread_local! {
    static TOOL_STATS: Cell<Option<(i64, i64)>> = const { Cell::new(None) };
}

/// Начать счёт шагов «Агента ПК» в этом потоке (`_tool_metrics`).
pub fn tool_stats_begin() {
    TOOL_STATS.with(|s| s.set(Some((0, 0))));
}

/// Шаг цикла инструментов: ещё один ответ модели (вызывается из runner::tool_loop).
pub fn tool_stats_count(r: &Value) {
    TOOL_STATS.with(|s| {
        if let Some((calls, tokens)) = s.get() {
            let t = r.get("tokens").and_then(Value::as_i64).unwrap_or(0);
            s.set(Some((calls + 1, tokens + t)));
        }
    });
}

/// -> (calls, tokens), счёт закрывается.
pub fn tool_stats_take() -> (i64, i64) {
    TOOL_STATS.with(|s| s.take().unwrap_or((0, 0)))
}

/// Учёт этапа для pipeline_metrics: токены генерации и цикла инструментов, вызовы, usage.
pub fn pipeline_mark(res: &mut Value, generated: i64, stats: (i64, i64)) {
    let usage = truthy(res.get("completion_tokens_reported"))
        && res.get("prompt_tokens").is_some_and(Value::is_i64)
        && stats.0 == 0;
    res["_pipeline_completion_tokens"] = json!(generated + stats.1);
    res["_pipeline_execution_calls"] = json!(stats.0);
    res["_pipeline_prompt_tokens"] = res.get("prompt_tokens").cloned().unwrap_or(Value::Null);
    res["_pipeline_usage_reported"] = json!(usage);
}

/// После этапа: ответы промежуточного этапа превращаются в кадры HANDOFF; неверный кадр — ошибка этапа.
/// -> текст передачи для каждого ответа (None — передачи нет).
#[allow(clippy::too_many_arguments)]
pub fn pipeline_handoffs(
    app: &App,
    tid: &str,
    task_id: i64,
    si: usize,
    stages: &[Value],
    results: &mut [Value],
    ctx_chars: i64,
    handoffs: &mut Vec<Value>,
) -> Vec<Option<String>> {
    let mut out = vec![None; results.len()];
    if si + 1 >= stages.len() {
        return out;
    }
    let key = |st: &Value| st["nodes"][0]["key"].as_str().unwrap_or("").to_string();
    let (sender, recipient) = (key(&stages[si]), key(&stages[si + 1]));
    for (i, r) in results.iter_mut().enumerate() {
        if !truthy(r.get("content")) || r.get("error").is_some() || truthy(r.get("cancelled")) {
            continue;
        }
        let content = r["content"].as_str().unwrap_or("").to_string();
        let h = prepare(
            &content,
            &format!("pipe-{task_id}"),
            &sender,
            &recipient,
            si as i64 + 1,
            ctx_chars,
            None,
        );
        if h["metrics"]["valid"] != json!(true) {
            r["error"] = h["error"].clone();
        }
        if let Some(mid) = r.get("_message_id").and_then(Value::as_str) {
            let mut m = Map::new();
            m.insert("pipeline_handoff".into(), h.clone());
            app.threads.update_message(tid, mid, m);
        }
        out[i] = Some(h["text"].as_str().unwrap_or("").to_string());
        handoffs.push(h);
    }
    out
}

/// Итог конвейера AML в последнее сообщение: pipeline_metrics.
#[allow(clippy::too_many_arguments)]
pub fn pipeline_summary(
    app: &App,
    tid: &str,
    responses: &[Value],
    handoffs: &[Value],
    failed: bool,
    cancelled: bool,
    stages_total: usize,
    started: Instant,
) {
    let Some(mid) = responses
        .last()
        .and_then(|r| r.get("_message_id"))
        .and_then(Value::as_str)
    else {
        return;
    };
    let failed = failed || responses.iter().any(|r| truthy(r.get("execution_stopped")));
    let hm = |k: &str| {
        handoffs
            .iter()
            .filter(|h| h["metrics"][k] == json!(true))
            .count()
    };
    let hs = |k: &str| {
        handoffs
            .iter()
            .map(|h| h["metrics"][k].as_i64().unwrap_or(0))
            .sum::<i64>()
    };
    let rs = |k: &str| {
        responses
            .iter()
            .map(|r| r.get(k).and_then(Value::as_i64).unwrap_or(0))
            .sum::<i64>()
    };
    let summary = json!({"protocol": "aml", "status": if cancelled { "cancelled" } else if failed { "error" } else { "done" },
        "stages_completed": responses.iter().filter(|r| truthy(r.get("content")) && r.get("error").is_none() && !truthy(r.get("cancelled"))).count(),
        "stages_total": stages_total, "handoffs": handoffs.len(),
        "frames_valid": hm("valid"), "invalid_frames": handoffs.len() - hm("valid"), "truncated": hm("truncated"),
        "sent_chars": hs("sent_chars"), "sent_bytes": hs("sent_bytes"),
        "completion_tokens": rs("_pipeline_completion_tokens"), "input_tokens": rs("_pipeline_prompt_tokens"),
        "output_tokens": rs("_pipeline_completion_tokens"),
        "usage_reported": !responses.is_empty() && responses.iter().all(|r| truthy(r.get("_pipeline_usage_reported"))),
        "execution_calls": rs("_pipeline_execution_calls"),
        "total_ms": started.elapsed().as_millis() as i64});
    let mut m = Map::new();
    m.insert("pipeline_metrics".into(), summary);
    app.threads.update_message(tid, mid, m);
}

// ---------------------------------------------------------------------------
// _lab_worker: черновики → замечания кадрами AML/2 (и прозой при A/B) → итог модератора
// ---------------------------------------------------------------------------

#[derive(Default)]
struct LabState {
    entries: Vec<Value>,
    disc: HashMap<&'static str, Vec<usize>>,
    metrics: HashMap<&'static str, Value>,
}

struct Lab<'a> {
    app: &'a App,
    task_id: i64,
    tid: &'a str,
    prompt: &'a str,
    opts: Value,
    skill: &'a Value,
    no_roles: bool,
    ev: &'a Arc<AtomicBool>,
    lab: &'a Value,
    ab: bool,
    modr: String,
    names: HashMap<String, String>,
    ids: HashMap<String, String>,
    session: String,
    variants: Vec<&'static str>,
    mids: HashMap<&'static str, String>,
    st: Mutex<LabState>,
    draft_chars: usize,
    crit_chars: usize,
    crit_max_tokens: i64,
    question: String,
    search_ctx: String,
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn think_only(r: &Value) -> bool {
    r.get("error").is_none()
        && !truthy(r.get("cancelled"))
        && py_strip(r.get("content").and_then(Value::as_str).unwrap_or("")).is_empty()
        && truthy(r.get("reasoning"))
}

fn think_hint(r: &Value, o: &Value) -> String {
    let tokens = if truthy(r.get("tokens")) {
        py_str(&r["tokens"])
    } else {
        "?".into()
    };
    let mt = o
        .get("max_tokens")
        .map(py_str)
        .unwrap_or_else(|| "None".into());
    format!(
        "ответа нет: модель израсходовала лимит на размышления ({tokens} ток, max_tokens {mt}). \
Увеличьте max_tokens в 🎛 или выберите skill «Обычный»"
    )
}

fn ival(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn sval(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

impl Lab<'_> {
    fn lock(&self) -> std::sync::MutexGuard<'_, LabState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cancelled(&self) -> bool {
        self.ev.load(Ordering::Relaxed)
    }

    fn node(&self, k: &str) -> Value {
        self.app.cfg().nodes.get(k).cloned().unwrap_or(json!({}))
    }

    fn status(&self, text: &str, extra: &[(&str, Value)]) {
        self.app.runner.set_status(self.task_id, text, extra);
    }

    fn update(&self, v: &str, fields: Value) {
        if let Some(mid) = self.mids.get(v) {
            self.app.threads.update_message(self.tid, mid, obj(fields));
        }
    }

    fn push(&self, v: &'static str) {
        let g = self.lock();
        let disc: Vec<Value> = g
            .disc
            .get(v)
            .map(|ix| ix.iter().map(|i| g.entries[*i].clone()).collect())
            .unwrap_or_default();
        let m = g.metrics.get(v).cloned().unwrap_or(json!({}));
        self.update(v, json!({"discussion": disc, "lab_metrics": m}));
    }

    fn push_all(&self, vs: &[&'static str]) {
        for v in vs {
            self.push(v);
        }
    }

    fn entry(&self, kind: &str, nk: &str, vf: &[&'static str]) -> usize {
        let n = self.node(nk);
        let mut e = json!({"kind": kind, "round": if kind == "draft" { 0 } else { 1 }, "node_key": nk,
            "node_name": self.names.get(nk).cloned().unwrap_or(nk.to_string()), "avatar": n.get("avatar"), "color": n.get("color"),
            "draft": self.ids.get(nk), "content": "", "status": "streaming", "latency_ms": null, "tokens": 0, "error": "", "model": null});
        if kind == "draft" {
            e["fixed"] = json!(false);
        } else if kind == "aml" {
            for (k, v) in [
                ("retries", json!(0)),
                ("fallback", json!(false)),
                ("valid", json!(false)),
                ("strict", json!(false)),
                ("frames", json!([])),
                ("errors", json!([])),
                ("notes", json!([])),
                ("raw", json!("")),
                ("verdicts", json!({})),
                ("sum", json!("")),
                ("next", json!("")),
                ("fallback_tried", json!(false)),
                ("fallback_text", json!("")),
            ] {
                e[k] = v;
            }
        }
        let mut g = self.lock();
        g.entries.push(e);
        let i = g.entries.len() - 1;
        for v in vf {
            g.disc.entry(v).or_default().push(i);
        }
        i
    }

    fn get(&self, i: usize) -> Value {
        self.lock().entries[i].clone()
    }

    fn set(&self, i: usize, f: impl FnOnce(&mut Value)) {
        f(&mut self.lock().entries[i]);
    }

    fn metric(&self, v: &'static str, fields: Value) {
        let mut g = self.lock();
        let m = g.metrics.entry(v).or_insert_with(|| json!({"variant": v}));
        for (k, x) in obj(fields) {
            m[k] = x;
        }
    }

    fn metrics_of(&self, v: &str) -> Value {
        self.lock().metrics.get(v).cloned().unwrap_or(json!({}))
    }

    fn run(&self, nk: &str, messages: &[Value], i: usize, o: &Value, vf: &[&'static str]) -> Value {
        let mut last = Instant::now() - std::time::Duration::from_secs(1);
        let mut prog = |c: &str, _r: &str| {
            if last.elapsed().as_millis() > 300 {
                self.set(i, |e| e["content"] = json!(c));
                self.push_all(vf);
                last = Instant::now();
            }
        };
        let r = crate::llm::query_c(self.app, nk, messages, o, Some(&mut prog), Some(self.ev));
        self.set(i, |e| {
            e["latency_ms"] = json!(ival(e, "latency_ms") + ival(&r, "latency_ms"));
            e["tokens"] = json!(ival(e, "tokens") + ival(&r, "tokens"));
            e["model"] = r.get("model").cloned().unwrap_or(Value::Null);
            if let Some(err) = r.get("error") {
                e["status"] = json!("error");
                e["error"] = err.clone();
            }
        });
        r
    }

    fn system_for(&self, nk: &str) -> Option<String> {
        crate::runner::system_for(self.app, nk, self.prompt, self.skill, self.no_roles)
    }

    /// `_critique_messages`: раунд обсуждения прозой — свой ответ помечен, чужие по имени.
    fn critique_messages(&self, nk: &str, snapshot: &[Value]) -> Vec<Value> {
        let others = snapshot
            .iter()
            .map(|s| {
                format!(
                    "--- {} ---\n{}",
                    if sval(s, "node_key") == nk {
                        "ТВОЙ ОТВЕТ".to_string()
                    } else {
                        format!("Участник {}", sval(s, "node_name"))
                    },
                    clip(&sval(s, "content"), self.draft_chars)
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut msgs: Vec<Value> = self
            .system_for(nk)
            .map(|x| vec![json!({"role": "system", "content": x})])
            .unwrap_or_default();
        msgs.push(json!({"role": "user", "content": format!("Вопрос пользователя:\n{}\n\nОтветы участников консилиума:\n{others}\n\n{}",
            self.question, crate::runner::CRITIQUE_TASK)}));
        msgs
    }

    fn prose_critique(&self, nk: &str, snapshot: &[Value], vf: &[&'static str], i: usize) -> usize {
        let mut o = self.opts.clone();
        o["max_tokens"] = json!(self.crit_max_tokens);
        o["temperature"] = json!(0.0);
        o["reasoning_effort"] = json!("none");
        let r = self.run(nk, &self.critique_messages(nk, snapshot), i, &o, vf);
        self.set(i, |e| {
            e["content"] = json!(sval(&r, "content"));
            if e["status"] != json!("error") {
                e["status"] = json!("done");
            }
            if think_only(&r) {
                e["status"] = json!("error");
                e["error"] = json!(think_hint(&r, &o));
            }
        });
        self.push_all(vf);
        i
    }

    fn aml_critique(&self, nk: &str, snapshot: &[Value], i: usize) -> usize {
        let own = self.ids.get(nk).cloned().unwrap_or_default();
        let drafts: Vec<(String, String, String)> = snapshot
            .iter()
            .map(|s| {
                (
                    sval(s, "draft"),
                    sval(s, "node_name"),
                    clip(&sval(s, "content"), self.draft_chars),
                )
            })
            .collect();
        let others: Vec<String> = drafts
            .iter()
            .map(|d| d.0.clone())
            .filter(|d| *d != own)
            .collect();
        let mut messages = vec![
            json!({"role": "system", "content": AML_SYSTEM}),
            json!({"role": "user", "content": critique_prompt(&self.question, &drafts, &own, self.lab)}),
        ];
        let mut o = self.opts.clone();
        o["max_tokens"] = json!(oi(self.lab, "frame_max_tokens", 200));
        o["temperature"] = json!(0.0);
        o["reasoning_effort"] = json!("none");
        let retries = oi(self.lab, "retries", 1).max(0);
        let mut pre_notes: Vec<String> = vec![];
        for attempt in 0..=retries {
            if self.cancelled() {
                break;
            }
            let r = self.run(nk, &messages, i, &o, &["aml"]);
            let raw = sval(&r, "content");
            self.set(i, |e| e["raw"] = json!(raw));
            if r.get("error").is_some() {
                break;
            }
            if think_only(&r) {
                let mt = oi(&o, "max_tokens", 200);
                self.set(i, |e| {
                    e["errors"] =
                        json!([format!("кадра нет: модель думала и израсходовала {mt} ток")]);
                    e["content"] = json!("");
                });
                if attempt < retries {
                    let nmt = 1200.min(mt * 4);
                    o["max_tokens"] = json!(nmt);
                    pre_notes.push(format!("модель думает — лимит кадра поднят до {nmt} ток"));
                    let notes = pre_notes.clone();
                    self.set(i, |e| {
                        e["retries"] = json!(ival(e, "retries") + 1);
                        e["notes"] = json!(notes);
                    });
                }
                continue;
            }
            let parsed = parse(&raw, &own, &others, self.lab, None, "");
            let now_ms = (crate::util::now() * 1000.0) as i64;
            let (frames, ferr, _) = build_frames(
                &parsed,
                &self.session,
                nk,
                &self.modr,
                0,
                now_ms,
                oi(self.lab, "ttl_ms", 60000),
            );
            let mut errors = parsed.errors.clone();
            errors.extend(ferr.iter().cloned());
            let mut notes = pre_notes.clone();
            notes.extend(parsed.notes.iter().cloned());
            let ok = errors.is_empty();
            self.set(i, |e| {
                e["errors"] = json!(errors);
                e["notes"] = json!(notes);
                e["strict"] = json!(parsed.strict && ferr.is_empty());
                e["verdicts"] = parsed.verdicts_json();
                e["sum"] = json!(parsed.sum);
                e["next"] = json!(parsed.next);
                e["frames"] = json!(if ok { frames.clone() } else { vec![] });
                if ok {
                    e["valid"] = json!(true);
                    e["status"] = json!("done");
                    e["content"] = json!(frames.join("\n\n"));
                } else {
                    e["content"] = json!(raw);
                }
            });
            if ok {
                break;
            }
            if attempt < retries {
                self.set(i, |e| e["retries"] = json!(ival(e, "retries") + 1));
                messages.push(json!({"role": "assistant", "content": raw}));
                messages.push(json!({"role": "user", "content": retry_prompt(&errors)}));
            }
        }
        let e = self.get(i);
        if e["valid"] != json!(true) && !self.cancelled() {
            if os(self.lab, "fallback") == "prose" {
                self.set(i, |e| {
                    e["fallback_tried"] = json!(true);
                    e["status"] = json!("streaming");
                    e["error"] = json!("");
                });
                self.prose_critique(nk, snapshot, &["aml"], i);
                let crit_chars = self.crit_chars;
                self.set(i, |e| {
                    let text = if e["status"] == json!("error") {
                        String::new()
                    } else {
                        clip(py_strip(&sval(e, "content")), crit_chars)
                    };
                    e["fallback"] = json!(!text.is_empty());
                    e["fallback_text"] = json!(text);
                });
            } else if e["status"] != json!("error") {
                self.set(i, |e| e["status"] = json!("invalid"));
            }
        }
        self.push("aml");
        i
    }

    fn par<T: Send>(&self, keys: &[String], f: impl Fn(usize, &str) -> T + Sync) -> Vec<T> {
        std::thread::scope(|sc| {
            let f = &f;
            let hs: Vec<_> = keys
                .iter()
                .enumerate()
                .map(|(j, k)| sc.spawn(move || f(j, k)))
                .collect();
            hs.into_iter().map(|h| h.join()).collect::<Vec<_>>()
        })
        .into_iter()
        .map(|r| r.unwrap_or_else(|p| std::panic::resume_unwind(p)))
        .collect()
    }

    fn finish(&self, v: &'static str, res: &Value, error: Option<String>) {
        let lm = self.metrics_of(v);
        let fields = if let Some(err) = error {
            json!({"status": "error", "error": err, "content": res.get("content").cloned().unwrap_or(json!("")),
                "reasoning": res.get("reasoning").cloned().unwrap_or(json!("")), "latency_ms": res.get("latency_ms"),
                "phase": "done", "lab_metrics": lm})
        } else {
            json!({"status": if truthy(res.get("cancelled")) { "cancelled" } else { "done" }, "content": res.get("content"),
                "reasoning": res.get("reasoning").cloned().unwrap_or(json!("")), "latency_ms": res.get("latency_ms"),
                "first_token_ms": res.get("first_token_ms"), "tokens": res.get("tokens"), "tok_per_s": res.get("tok_per_s"),
                "model": res.get("model"), "phase": "done", "lab_metrics": lm})
        };
        self.update(v, fields);
    }

    fn synthesize(&self, v: &'static str, block: &str, responses: &mut Vec<Value>) {
        self.update(v, json!({"phase": "synthesis"}));
        let drafts_txt = {
            let g = self.lock();
            g.disc
                .get(v)
                .map(|ix| {
                    ix.iter()
                        .map(|i| &g.entries[*i])
                        .filter(|e| sval(e, "kind") == "draft" && !sval(e, "content").is_empty())
                        .map(|e| {
                            format!(
                                "--- Черновик {}: {} ---\n{}",
                                sval(e, "draft"),
                                sval(e, "node_name"),
                                clip(&sval(e, "content"), self.draft_chars)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n")
                })
                .unwrap_or_default()
        };
        let mut system_parts = crate::runner::system_parts_raw(
            self.app,
            &self.modr,
            self.prompt,
            self.skill,
            self.no_roles,
            MODERATOR_LAB,
        );
        let tools = truthy(self.opts.get("_tools"));
        let gui = truthy(self.opts.get("_gui"));
        let execute = v == "aml" && !self.ab && (tools || gui);
        if execute {
            system_parts.push(EXEC_RULE.into());
            if gui {
                let gn = sval(&self.opts, "_gui_node");
                system_parts.push(crate::runner::devmode::system_prompt(
                    self.app,
                    &gn,
                    &self.modr,
                    self.opts
                        .get("reasoning_effort")
                        .and_then(Value::as_str)
                        .unwrap_or("none"),
                ));
            }
            if tools {
                system_parts.push(crate::runner::tools_system_prompt(self.app, &self.modr));
            }
        }
        let found = if self.search_ctx.is_empty() {
            String::new()
        } else {
            format!("Результаты поиска:\n{}\n\n", self.search_ctx)
        };
        let mut user = format!(
            "Вопрос пользователя:\n{}\n\n{found}ЧЕРНОВИКИ УЧАСТНИКОВ:\n{drafts_txt}",
            self.question
        );
        if !block.is_empty() {
            user += &format!("\n\nЗАМЕЧАНИЯ УЧАСТНИКОВ:\n{block}");
            if v == "aml" {
                user += &format!("\n\n{MODERATOR_RULES}");
            }
        }
        user += &format!(
            "\n\n{}",
            if execute {
                EXEC_TAIL
            } else {
                crate::runner::FINAL_ASK
            }
        );
        if let Some(Value::Object(r)) = self.lab.get("numeric_reference") {
            if !r.is_empty() {
                let names = r.keys().cloned().collect::<Vec<_>>().join(", ");
                user += &format!("\n\nДля численной проверки выдай только один JSON-объект с числовыми полями: {names}. \
Никакого markdown или текста вокруг JSON.");
            }
        }
        self.metric(v, json!({"moderator_input_chars": block.chars().count()}));
        let mut last = Instant::now() - std::time::Duration::from_secs(1);
        let mut prog = |c: &str, r: &str| {
            if last.elapsed().as_millis() > 150 {
                self.update(v, json!({"content": c, "reasoning": r}));
                last = Instant::now();
            }
        };
        let t0 = Instant::now();
        let mut messages = vec![
            json!({"role": "system", "content": system_parts.join("\n\n")}),
            json!({"role": "user", "content": user}),
        ];
        let mut res = crate::llm::query_c(
            self.app,
            &self.modr,
            &messages,
            &self.opts,
            Some(&mut prog),
            Some(self.ev),
        );
        self.metric(v, json!({"synthesis_ms": t0.elapsed().as_millis() as i64, "synthesis_tokens": ival(&res, "tokens")}));
        if execute && !truthy(res.get("error")) && !truthy(res.get("cancelled")) {
            self.update(v, json!({"content": res.get("content").cloned().unwrap_or(json!("")), "phase": "execution"}));
            let name = sval(&self.node(&self.modr), "name");
            self.status(&format!("AML · исполнение ({name})…"), &[]);
            let t0 = Instant::now();
            tool_stats_begin();
            res = crate::runner::tool_loop(
                self.app,
                self.tid,
                self.task_id,
                &self.modr,
                &mut messages,
                res,
                &self.opts,
                self.ev,
                &json!({}),
                tools,
                gui,
                false,
            );
            let (calls, tokens) = tool_stats_take();
            let gui_node = if gui {
                self.opts.get("_gui_node").cloned().unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            self.metric(
                v,
                json!({"execution_ms": t0.elapsed().as_millis() as i64, "execution_tokens": tokens,
                "execution_calls": calls, "gui_node": gui_node}),
            );
        }
        let m = self.metrics_of(v);
        let total = ival(&m, "drafts_ms")
            + ival(&m, "critique_ms")
            + ival(&m, "synthesis_ms")
            + ival(&m, "execution_ms");
        self.metric(v, json!({"total_ms": total}));
        responses.push(res.clone());
        if let Some(err) = self
            .lab
            .get("numeric_reference_error")
            .filter(|e| truthy(Some(e)))
        {
            self.metric(
                v,
                json!({"numeric_check": {"status": "unscorable", "reason": err}}),
            );
        } else if truthy(self.lab.get("numeric_reference"))
            && res.get("error").is_none()
            && !truthy(res.get("cancelled"))
        {
            if let Some(check) =
                score_numeric(&sval(&res, "content"), &self.lab["numeric_reference"])
            {
                self.metric(v, json!({"numeric_check": check}));
            }
        }
        let failed = res.get("error").is_some() || think_only(&res);
        let error = failed.then(|| {
            if truthy(res.get("error")) {
                py_str(&res["error"])
            } else {
                think_hint(&res, &self.opts)
            }
        });
        self.finish(v, &res, error);
    }

    fn body(&self, parts: &[String], critique_on: bool, responses: &mut Vec<Value>) {
        let variants = self.variants.clone();
        let n_var = variants.len() as i64;
        let stages = 1 + if critique_on { n_var } else { 0 } + n_var;
        self.status(
            &format!("test-lab · черновики, узлов: {}…", parts.len()),
            &[("stage", json!(1)), ("stages", json!(stages))],
        );
        let turns = self.opts["history_turns"].as_i64().unwrap_or(8);
        let user_base = if self.search_ctx.is_empty() {
            self.question.clone()
        } else {
            format!("{}\n\n{}", self.question, self.search_ctx)
        };
        let idx: Vec<usize> = parts
            .iter()
            .map(|k| self.entry("draft", k, &variants))
            .collect();
        let draft = |j: usize, nk: &str| -> Value {
            let i = idx[j];
            let fixed = self
                .lab
                .get("fixed_drafts")
                .and_then(|f| f.get(self.ids.get(nk).map(String::as_str).unwrap_or("")))
                .filter(|f| truthy(Some(f)))
                .map(py_str);
            if let Some(fixed) = fixed {
                self.set(i, |e| {
                    e["content"] = json!(fixed);
                    e["status"] = json!("done");
                    e["fixed"] = json!(true);
                    e["latency_ms"] = json!(0);
                });
                self.push_all(&variants);
                return json!({"content": fixed, "model": "fixed", "latency_ms": 0});
            }
            let mut system = self.system_for(nk);
            if truthy(self.opts.get("_tools")) {
                system = Some(format!("{}{PLAN_ONLY}", system.unwrap_or_default()));
            }
            let mut msgs: Vec<Value> = system
                .map(|x| vec![json!({"role": "system", "content": x})])
                .unwrap_or_default();
            msgs.extend(crate::runner::draft_history(
                self.app,
                self.tid,
                nk,
                turns,
                self.task_id,
                &user_base,
            ));
            let r = self.run(nk, &msgs, i, &self.opts, &variants);
            self.set(i, |e| {
                e["content"] = json!(sval(&r, "content"));
                if e["status"] != json!("error") {
                    e["status"] = json!("done");
                }
                if think_only(&r) {
                    e["status"] = json!("error");
                    e["error"] = json!(think_hint(&r, &self.opts));
                }
            });
            self.push_all(&variants);
            r
        };
        let t0 = Instant::now();
        responses.extend(self.par(parts, draft));
        let drafts_ms = t0.elapsed().as_millis() as i64;
        for v in &variants {
            self.metric(v, json!({"drafts_ms": drafts_ms}));
        }
        let snapshot: Vec<Value> = idx
            .iter()
            .map(|i| self.get(*i))
            .filter(|e| !sval(e, "content").is_empty() && sval(e, "status") == "done")
            .collect();
        let len = |e: &Value| sval(e, "content").chars().count();
        for v in &variants {
            self.metric(v, json!({"drafts_truncated": snapshot.iter().filter(|e| len(e) > self.draft_chars).count(),
                "drafts_chars_full": snapshot.iter().map(len).sum::<usize>(), "draft_chars_limit": self.draft_chars}));
        }
        if critique_on && snapshot.len() < 2 {
            for v in &variants {
                self.metric(v, json!({"critique_skipped": format!("замечаний не было: черновиков с ответом {} из {}", snapshot.len(), parts.len())}));
                self.push(v);
            }
        }
        if snapshot.is_empty() {
            let reasons = idx
                .iter()
                .map(|i| self.get(*i))
                .map(|e| {
                    let err = sval(&e, "error");
                    format!(
                        "{}: {}",
                        sval(&e, "node_name"),
                        if err.is_empty() {
                            "пустой ответ".to_string()
                        } else {
                            err
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            for v in &variants {
                self.update(v, json!({"status": "error", "phase": "done", "lab_metrics": self.metrics_of(v),
                    "error": format!("Ни один узел не дал черновик с ответом — сравнивать нечего. {reasons}")}));
            }
            return;
        }
        let mname = sval(&self.node(&self.modr), "name");
        let mut stage = 1;
        for v in &variants {
            let v: &'static str = v;
            if self.cancelled() {
                break;
            }
            let mut block = String::new();
            if critique_on && snapshot.len() >= 2 {
                stage += 1;
                self.status(
                    &format!(
                        "test-lab · замечания {}…",
                        if v == "aml" {
                            "кадрами AML"
                        } else {
                            "прозой"
                        }
                    ),
                    &[("stage", json!(stage))],
                );
                let t0 = Instant::now();
                let crit_nodes: Vec<String> =
                    snapshot.iter().map(|s| sval(s, "node_key")).collect();
                let kind = if v == "aml" { "aml" } else { "critique" };
                let cidx: Vec<usize> = crit_nodes
                    .iter()
                    .map(|k| self.entry(kind, k, &[v]))
                    .collect();
                let done: Vec<usize> = if v == "aml" {
                    self.par(&crit_nodes, |j, nk| {
                        self.aml_critique(nk, &snapshot, cidx[j])
                    })
                } else {
                    self.par(&crit_nodes, |j, nk| {
                        self.prose_critique(nk, &snapshot, &["prose"], cidx[j])
                    })
                };
                let crit: Vec<Value> = done.iter().map(|i| self.get(*i)).collect();
                self.metric(v, json!({"critique_ms": t0.elapsed().as_millis() as i64,
                    "critique_tokens": crit.iter().map(|e| ival(e, "tokens")).sum::<i64>(), "critique_calls": crit.len()}));
                let content_len = |e: &Value| py_strip(&sval(e, "content")).chars().count();
                let (used, prose_used): (Vec<Value>, Vec<Value>);
                if v == "aml" {
                    let t = |e: &Value, k: &str| e[k] == json!(true);
                    self.metric(v, json!({"frames_valid": crit.iter().filter(|e| t(e, "valid")).count(),
                        "frames_strict": crit.iter().filter(|e| t(e, "strict")).count(),
                        "retries": crit.iter().map(|e| ival(e, "retries")).sum::<i64>(),
                        "fallbacks": crit.iter().filter(|e| t(e, "fallback")).count(),
                        "frames": crit.iter().map(|e| e["frames"].as_array().map_or(0, |a| a.len())).sum::<usize>()}));
                    used = crit
                        .iter()
                        .filter(|e| t(e, "valid") || !sval(e, "fallback_text").is_empty())
                        .cloned()
                        .collect();
                    prose_used = used.iter().filter(|e| !t(e, "valid")).cloned().collect();
                    block = moderator_block(&used, os(self.lab, "moderator_input"));
                } else {
                    used = crit
                        .iter()
                        .filter(|e| !sval(e, "content").is_empty() && sval(e, "status") == "done")
                        .cloned()
                        .collect();
                    prose_used = used.clone();
                    block = used
                        .iter()
                        .map(|e| {
                            format!(
                                "--- Замечания ({}) ---\n{}",
                                sval(e, "node_name"),
                                clip(py_strip(&sval(e, "content")), self.crit_chars)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                }
                self.metric(v, json!({"critique_chars_full": used.iter().map(content_len).sum::<usize>(),
                    "critiques_truncated": prose_used.iter().filter(|e| content_len(e) > self.crit_chars).count(),
                    "critique_chars_limit": self.crit_chars}));
                self.push(v);
            }
            if self.cancelled() {
                break;
            }
            stage += 1;
            self.status(
                &format!(
                    "test-lab · итоговый ответ ({mname}, {})…",
                    if v == "aml" { "AML" } else { "проза" }
                ),
                &[("stage", json!(stage))],
            );
            self.synthesize(v, &block, responses);
        }
        if self.ab {
            let (p, a) = (self.metrics_of("prose"), self.metrics_of("aml"));
            if p.get("synthesis_ms").is_some() && a.get("synthesis_ms").is_some() {
                self.update("aml", json!({"ab": {"prose": p, "aml": a}}));
            }
        }
        if let Some(t) = self.app.threads.get(self.tid) {
            for v in &variants {
                let streaming = t["messages"].as_array().is_some_and(|ms| {
                    ms.iter().any(|m| {
                        m.get("id").and_then(Value::as_str) == self.mids.get(v).map(String::as_str)
                            && sval(m, "status") == "streaming"
                    })
                });
                if streaming {
                    self.update(v, json!({"status": "cancelled", "phase": "done"}));
                }
            }
        }
    }
}

/// `_lab_worker`: test-lab (mode aml) и сравнение A/B прозы и AML (mode aml_ab).
#[allow(clippy::too_many_arguments)]
pub fn lab_worker(
    app: &App,
    task_id: i64,
    tid: &str,
    council: &Value,
    lab: &Value,
    prompt: &str,
    opts: &Value,
    skill: &Value,
    no_roles: bool,
    ev: &Arc<AtomicBool>,
    ab: bool,
) {
    let cset = app
        .cfg()
        .settings
        .get("council")
        .cloned()
        .unwrap_or(json!({}));
    let parts: Vec<String> = council["nodes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let modr = council["moderator"].as_str().unwrap_or("").to_string();
    let critique_on = crate::util::as_int(council.get("rounds")).unwrap_or(1) > 0;
    let files_txt = crate::runner::files_text(app, opts);
    let mut opts = opts.clone();
    if os(lab, "reasoning") == "none" || lab.get("reasoning").is_none() {
        opts["reasoning_effort"] = json!("none");
    }
    let nodes = app.cfg().nodes.clone();
    let node = |k: &str| nodes.get(k).cloned().unwrap_or(json!({}));
    let mcfg = node(&modr);
    let names: HashMap<String, String> = parts
        .iter()
        .map(|k| (k.clone(), sval(&node(k), "name")))
        .collect();
    let ids = draft_ids(&parts);
    let tid8: String = tid.chars().take(8).collect();
    let session = format!("lab-{tid8}-{}", &crate::util::uuid_hex()[..6]);
    let variants: Vec<&'static str> = if ab {
        vec!["prose", "aml"]
    } else {
        vec!["aml"]
    };
    let participants: Vec<Value> = parts
        .iter()
        .map(|k| {
            let n = node(k);
            json!({"key": k, "name": names[k], "avatar": n.get("avatar"), "color": n.get("color"), "draft": ids[k]})
        })
        .collect();
    let mut mids = HashMap::new();
    for v in &variants {
        let (av, name, color) = if *v == "prose" {
            ("📝", "Консилиум · проза", "#64748b")
        } else {
            ("🧪", "Консилиум · AML", "#8b5cf6")
        };
        let msg = json!({"role": "assistant", "content": "", "reasoning": "", "status": "streaming", "task_id": task_id, "council": true,
            "lab": v, "node_key": modr, "node_name": name, "node_tag": "LAB", "node_role": format!("модератор: {}", sval(&mcfg, "name")),
            "node_color": color, "node_avatar": av, "model": mcfg.get("model"), "discussion": [], "phase": "drafts",
            "participants": participants, "lab_settings": lab, "lab_metrics": {"variant": v}});
        let Some(m) = app.threads.add_message(tid, msg) else {
            app.runner.set_legacy(task_id, "failed", Some(json!([])));
            return;
        };
        mids.insert(*v, sval(&m, "id"));
    }
    let mut st = LabState::default();
    for v in &variants {
        st.metrics.insert(v, json!({"variant": v}));
        st.disc.insert(v, vec![]);
    }
    let mut lab_ctx = Lab {
        app,
        task_id,
        tid,
        prompt,
        opts,
        skill,
        no_roles,
        ev,
        lab,
        ab,
        modr,
        names,
        ids,
        session,
        variants: variants.clone(),
        mids,
        st: Mutex::new(st),
        draft_chars: oi(lab, "draft_chars", 8000).max(0) as usize,
        crit_chars: oi(lab, "critique_chars", 3000).max(0) as usize,
        crit_max_tokens: crate::util::as_int(cset.get("critique_max_tokens")).unwrap_or(700),
        question: format!("{prompt}{files_txt}"),
        search_ctx: String::new(),
    };
    let mut responses: Vec<Value> = vec![];
    if truthy(skill.get("web")) {
        let (ctx, sources) = crate::runner::web_context(app, task_id, skill, prompt, &parts[0]);
        lab_ctx.search_ctx = ctx;
        for v in &variants {
            lab_ctx.update(v, json!({"sources": sources}));
        }
    }
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lab_ctx.body(&parts, critique_on, &mut responses)
    }));
    if r.is_err() {
        for v in &variants {
            lab_ctx.update(v, json!({"status": "error", "error": "Сбой test-lab: внутренняя ошибка хаба", "phase": "done"}));
        }
    }
    let ok = responses.iter().any(|r| r.get("content").is_some());
    app.runner.set_legacy(
        task_id,
        if ok { "completed" } else { "failed" },
        Some(json!(responses)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(over: Value) -> Value {
        crate::threads::normalize_aml(&over).unwrap()
    }

    fn sv(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn vd(p: &Parsed) -> Vec<(&str, &str, &str)> {
        p.verdicts
            .iter()
            .map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str()))
            .collect()
    }

    #[test]
    fn valid_answer_becomes_decodable_frames() {
        let text = "*ACC:#D2\n*REJ:#D3|rs:FACT\nSUM:\"D3 путает \"\"версии\"\"; D2 полнее\"\nNXT:\"основа D2\"";
        let p = parse(text, "D1", &sv(&["D2", "D3"]), &opts(json!({})), None, "");
        assert!(p.valid && p.strict, "{p:?}");
        assert_eq!(vd(&p), vec![("D2", "ACC", ""), ("D3", "REJ", "FACT")]);
        assert_eq!(p.sum, "D3 путает \"версии\"; D2 полнее");
        let (frames, errors, seq) =
            build_frames(&p, "lab-t1", "pc_primary", "mac", 0, 1790000000000, 60000);
        assert!(
            errors.is_empty() && seq == 3 && frames.len() == 3,
            "{errors:?}"
        );
        let b: Vec<Value> = frames
            .iter()
            .map(|w| aml_codec::decode(w).unwrap())
            .collect();
        assert_eq!(
            b.iter()
                .map(|x| x["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["result", "result", "handoff"]
        );
        assert_eq!(b[1]["body"]["reason"]["code"], "FACT");
        assert_eq!(b[2]["body"]["summary"], json!(p.sum));
        assert_eq!(b[2]["sender"], "pc_primary");
    }

    #[test]
    fn errors_notes_and_strictness() {
        let o = opts(json!({}));
        let p = parse("*ACC:#D2", "D1", &sv(&["D2", "D3"]), &o, None, "");
        assert!(
            !p.valid
                && p.errors.contains(&"нет вердикта для D3".into())
                && p.errors.contains(&"нет строки SUM".into())
        );
        let p = parse(
            "Вот мой ответ:\n```\n*ACC:#D1\n*ACC:#D2\nSUM:\"ок\"\n```",
            "D1",
            &sv(&["D2"]),
            &o,
            None,
            "",
        );
        assert!(p.valid && !p.strict);
        assert_eq!(vd(&p), vec![("D2", "ACC", "")]);
        assert!(p.notes.iter().any(|n| n.contains("своему черновику")));
        let p = parse(
            "*ACC:#D2          — черновик годится как основа итога\nSUM:\"ок\"",
            "D1",
            &sv(&["D2"]),
            &o,
            None,
            "",
        );
        assert!(p.valid && !p.strict);
        let p = parse(
            "*ACC:#D2\n*REJ:#D2|rs:FACT\nSUM:\"x\"",
            "D1",
            &sv(&["D2"]),
            &o,
            None,
            "",
        );
        assert!(!p.valid && p.errors.contains(&"противоречивые вердикты для D2".into()));
        assert!(
            parse(
                "*ACC:#D2\n*ACC:#D2\nSUM:\"x\"",
                "D1",
                &sv(&["D2"]),
                &o,
                None,
                ""
            )
            .valid
        );
        let p = parse(
            "*REJ:#D2|rs:FACT\n*REJ:#D2|rs:LOGIC\nSUM:\"x\"",
            "D1",
            &sv(&["D2"]),
            &o,
            None,
            "",
        );
        assert!(p.valid && p.strict);
        assert_eq!(vd(&p), vec![("D2", "REJ", "FACT")]);
        assert!(p
            .notes
            .contains(&"для D2 ещё причина OTHER — в кадр взята FACT".into()));
        let p = parse(
            "*REJ:#D2\n*REJ:#D2|rs:MISS\nSUM:\"x\"",
            "D1",
            &sv(&["D2"]),
            &o,
            None,
            "",
        );
        assert_eq!(vd(&p), vec![("D2", "REJ", "MISS")]);
        assert!(p.notes.is_empty());
        let p = parse(
            "*REJ:#D2|rs:STYLE\nSUM:\"верно, но длинно\"",
            "D1",
            &sv(&["D2"]),
            &o,
            None,
            "",
        );
        assert!(p.valid);
        assert_eq!(vd(&p), vec![("D2", "ACC", "")]);
        let r = opts(json!({"format": "res"}));
        let p = parse(
            "*REJ:#D2|rs:MISS\n*ACC:#D9",
            "D1",
            &sv(&["D2"]),
            &r,
            None,
            "",
        );
        assert_eq!(p.errors, vec!["нет черновика D9".to_string()]);
        assert!(parse("*REJ:#D2|rs:MISS", "D1", &sv(&["D2"]), &r, None, "").valid);
        let s = opts(json!({"sum_chars": 60}));
        let p = parse(
            &format!("*ACC:#D2\nSUM:\"{}\"", "а".repeat(200)),
            "D1",
            &sv(&["D2"]),
            &s,
            None,
            "",
        );
        assert!(p.valid && p.sum.chars().count() == 61 && p.sum.ends_with('…'));
    }

    #[test]
    fn prompt_and_clip() {
        let o = opts(json!({}));
        let d = vec![
            ("D1".to_string(), "A".to_string(), "раз".to_string()),
            ("D2".into(), "B".into(), "два".into()),
            ("D3".into(), "C".into(), "три".into()),
        ];
        let t = critique_prompt("Вопрос?", &d, "D2", &o);
        assert!(
            t.contains("Оцени ровно эти черновики: D1, D3 —")
                && t.contains("Свой черновик D2 не оценивай")
        );
        assert!(t.contains("--- D2 (ТВОЙ): B ---"));
        assert_eq!(clip("коротко", 10), "коротко");
        assert_eq!(
            clip(&"x".repeat(25), 10),
            format!("{}\n[обрезано: показано 10 из 25 символов]", "x".repeat(10))
        );
    }

    #[test]
    fn moderator_block_modes() {
        let o = opts(json!({}));
        let p = parse(
            "*REJ:#D2|rs:LOGIC\nSUM:\"вывод не следует\"\nNXT:\"взять таблицу\"",
            "D1",
            &sv(&["D2"]),
            &o,
            None,
            "",
        );
        let (frames, _, _) = build_frames(&p, "lab-x", "a", "m", 0, 1, 60000);
        let e = json!({"node_name": "Узел A", "valid": true, "frames": frames, "verdicts": p.verdicts_json(), "sum": p.sum, "next": p.next});
        let fb =
            json!({"node_name": "Узел B", "frames": [], "fallback_text": "прозой: всё хорошо"});
        let raw = moderator_block(&[e.clone(), fb.clone()], "frames");
        assert!(
            raw.starts_with("Замечания участников пришли кадрами AML/2")
                && raw.contains("!AML:2|RES|lab-x|a→m")
                && raw.contains("прозой: всё хорошо")
        );
        let dec = moderator_block(&[e, fb], "decoded");
        assert!(
            dec.contains("D2: Узел A: изъян (другой существенный изъян)")
                && dec.contains("взять в итог: взять таблицу")
                && !dec.contains("!AML")
        );
    }

    #[test]
    fn sum_guard_and_quotes() {
        let v = vec![
            ("D1".to_string(), "ACC".to_string(), String::new()),
            ("D2".into(), "REJ".into(), "FACT".into()),
        ];
        assert_eq!(
            sum_issues("D1 ошибся в расчёте", &v, None),
            vec!["об ошибке в D1, а вердикт ACC".to_string()]
        );
        assert!(sum_issues("D1 не ошибся", &v, None).is_empty());
        assert_eq!(
            sum_issues("D2 верно", &v, None),
            vec!["D2 назван верным, а вердикт REJ".to_string()]
        );
        assert!(sum_issues("D2 верно начал, но ошибся", &v, None).is_empty());
        assert_eq!(
            sum_issues("итог 0.96 GiB", &v, Some("KV = 1.5 GiB")),
            vec!["числа не из принятых черновиков: 0.96".to_string()]
        );
        assert!(sum_issues("итог 1,5", &v, Some("KV = 1.5 GiB")).is_empty());
        assert!(quote_found(
            "KV = 1.5 … GiB",
            "Итак, **KV = 1.5** примерно GiB."
        ));
        assert!(!quote_found("abc", "abcdef"));
        let o = opts(json!({}));
        let mut d = HashMap::new();
        d.insert("D2".to_string(), "KV = 1.5 GiB".to_string());
        let p = parse(
            "*ACC:#D2\nWHY:#D2:\"KV = 1.5\"\nSUM:\"D2 ошибся\"\nNXT:\"взять 7\"",
            "D1",
            &sv(&["D2"]),
            &o,
            Some(&d),
            "вопрос",
        );
        assert_eq!(
            p.why,
            vec![("D2".to_string(), "KV = 1.5".to_string(), Some(true))]
        );
        assert!(p.sum.is_empty() && p.next.is_empty(), "{p:?}");
        assert!(p.guard.iter().any(|g| g.contains("вердикт ACC")));
        assert_eq!(py_g(0.96), "0.96");
        assert_eq!(py_g(1e20), "1e+20");
        assert_eq!(py_g(7.0), "7");
    }

    #[test]
    fn numeric_scoring() {
        let r = opts(json!({"numeric_reference": json!({"kv_gib": 1.5, "total_gib": {"value": 8.5, "tolerance": 0.1}})}))["numeric_reference"].clone();
        assert_eq!(
            score_numeric("{\"kv_gib\": 1.5, \"total_gib\": 8.55}", &r).unwrap()["status"],
            "pass"
        );
        let w = score_numeric("{\"kv_gib\": 0.96, \"total_gib\": 8.5}", &r).unwrap();
        assert_eq!(w["status"], "fail");
        assert_eq!(w["fields"]["kv_gib"]["expected"], json!(1.5));
        assert_eq!(w["fields"]["kv_gib"]["actual"], json!(0.96));
        let r = opts(json!({"numeric_reference": json!({"x": {"value": 0.4, "tolerance": 0.1}})}))
            ["numeric_reference"]
            .clone();
        assert_eq!(score_numeric("{\"x\": 0.3}", &r).unwrap()["status"], "pass");
        assert_eq!(
            score_numeric("{\"x\": 0.29}", &r).unwrap()["status"],
            "fail"
        );
        let zero = opts(json!({"numeric_reference": json!({"x": 0})}))["numeric_reference"].clone();
        let tenth =
            opts(json!({"numeric_reference": json!({"x": 0.1})}))["numeric_reference"].clone();
        assert_eq!(
            score_numeric("{\"x\": 1e-9999}", &zero).unwrap()["status"],
            "unscorable"
        );
        let tiny = score_numeric("{\"x\": 1e-500}", &zero).unwrap();
        assert_eq!(tiny["status"], "fail");
        assert_eq!(tiny["fields"]["x"]["actual_literal"], "1E-500");
        assert_eq!(
            score_numeric("{\"x\": 0.10000000000000001}", &tenth).unwrap()["status"],
            "fail"
        );
        let wt =
            opts(json!({"numeric_reference": json!({"x": {"value": 0.1, "tolerance": 0.01}})}))
                ["numeric_reference"]
                .clone();
        assert_eq!(
            score_numeric("{\"x\": 0.10000000000000001}", &wt).unwrap()["status"],
            "pass"
        );
        assert_eq!(
            score_numeric("{\"x\": 0.1}", &tenth).unwrap()["status"],
            "pass"
        );
        let k =
            opts(json!({"numeric_reference": json!({"kv_gib": 1.5})}))["numeric_reference"].clone();
        for a in [
            "kv_gib: 1.5",
            "```json\n{\"kv_gib\":1.5}\n```",
            "{}",
            "{\"kv_gib\": true}",
            "{\"kv_gib\": \"1.5\"}",
            "{\"kv_gib\": 1.5, \"kv_gib\": 0.96}",
            "{\"kv_gib\": NaN}",
            "{\"kv_gib\": 1e309}",
        ] {
            assert_eq!(score_numeric(a, &k).unwrap()["status"], "unscorable", "{a}");
        }
        let deep = format!("{}0{}", "[".repeat(2000), "]".repeat(2000));
        assert_eq!(score_numeric(&deep, &k).unwrap()["status"], "unscorable");
        assert_eq!(
            score_numeric("{\"kv_gib\": 15}", &k).unwrap()["fields"]["kv_gib"]["actual"],
            json!(15)
        );
    }

    fn handoff(f: &str, n: &str) -> String {
        format!(
            "```handoff\n{}\n```",
            serde_json::to_string(&json!({"f": f, "n": n})).unwrap()
        )
    }

    #[test]
    fn pipeline_prepare() {
        let text = "Факт \"точный\"\nпуть C:\\dir\r\n😀";
        let out = prepare(
            &handoff(text, "Continue"),
            "pipe-1",
            "a",
            "b",
            1,
            1500,
            Some(1),
        );
        assert_eq!(out["metrics"]["valid"], true, "{out}");
        let d = aml_codec::decode(out["frame"].as_str().unwrap()).unwrap();
        assert_eq!(d["body"]["summary"], json!(wire_text(text)));
        assert_eq!(
            (
                d["sender"].as_str(),
                d["recipient"].as_str(),
                d["seq"].as_i64()
            ),
            (Some("a"), Some("b"), Some(1))
        );
        assert_eq!(
            out["metrics"]["sent_bytes"],
            json!(out["text"].as_str().unwrap().len())
        );
        assert_eq!(
            serde_json::from_str::<Value>(out["text"].as_str().unwrap()).unwrap(),
            json!({"f": text, "n": "Continue"})
        );
        assert!(out["display"].as_str().unwrap().contains(text));
        let valid = serde_json::to_string(&json!({"f": "Сохранённый факт", "n": "Следующий этап"}))
            .unwrap();
        let raw = format!("{valid}\n\n### Итоговая таблица\n\n| черновик модели | обрезан");
        let out = prepare(&raw, "pipe-1", "a", "b", 1, 1500, Some(1));
        assert_eq!(out["metrics"]["valid"], true);
        assert_eq!(
            out["metrics"]["ignored_tail_chars"],
            json!(py_strip(&raw[valid.len()..]).chars().count())
        );
        assert!(!out["text"].as_str().unwrap().contains("Итоговая таблица"));
        let out = prepare(
            &format!(
                "Пояснение: {}",
                serde_json::to_string(&json!({"f": "Facts", "n": "Continue"})).unwrap()
            ),
            "p",
            "a",
            "b",
            1,
            1500,
            None,
        );
        assert_eq!(out["metrics"]["valid"], false);
        assert_eq!(
            out["error"],
            "AML не принят: ответ этапа не соответствует формату передачи"
        );
        for raw in [
            "plain response",
            "{\"f\":4,\"n\":\"\"}",
            "{\"f\":\"\",\"n\":\"\"}",
            "{\"f\":\"x\"}",
            "{\"f\":\"x\",\"n\":\"\",\"extra\":4}",
            "{\"summary\":\"x\",\"next\":\"\"}",
        ] {
            let out = prepare(raw, "pipe-1", "a", "b", 1, 500, None);
            assert!(
                out["metrics"]["valid"] == false
                    && out["frame"] == ""
                    && out["text"] == ""
                    && out["error"] != "",
                "{raw}"
            );
        }
        let out = prepare(
            &handoff(&"x".repeat(800), &"y".repeat(500)),
            "pipe-1",
            "a",
            "b",
            1,
            200,
            None,
        );
        assert!(out["error"].as_str().unwrap().contains("превышает лимит"));
        assert_eq!(
            pipeline_stage_opts(&json!({"max_tokens": 2048}), 0, 3)["max_tokens"],
            384
        );
        assert_eq!(
            pipeline_stage_opts(&json!({"max_tokens": 2048}), 2, 3)["max_tokens"],
            2048
        );
        assert!(pipeline_system(None, 0, 2)
            .unwrap()
            .contains("Лимит всего JSON — 1000 символов"));
        assert!(pipeline_system(Some("x".into()), 1, 2)
            .unwrap()
            .contains("не придумывай измерения"));
    }
}
