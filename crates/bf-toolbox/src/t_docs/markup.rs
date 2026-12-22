//! Markdown → HTML и HTML → текст (tools_docs.py `_md_body`, `_TextParser`; правила `html.parser` и `html.unescape`
//! из Python 3.12).

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

use super::arc::{py_isspace, py_strip, py_word};

/// `html.escape(quote=True)`.
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

fn ltrim(s: &str) -> &str {
    s.trim_start_matches(py_isspace)
}

// ---- Markdown --------------------------------------------------------------------------------------------------------

/// «## Заголовок» -> (уровень, текст).
pub fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|&b| b == b'#').count();
    let rest = &line[level..];
    ((1..=6).contains(&level) && rest.starts_with(py_isspace)).then(|| (level, py_strip(rest)))
}

/// «- пункт», «* пункт», «+ пункт».
pub fn item(line: &str) -> Option<&str> {
    let rest = line.strip_prefix(['-', '*', '+'])?;
    rest.starts_with(py_isspace).then(|| py_strip(rest))
}

/// «1. пункт», «1) пункт».
fn numbered(line: &str) -> Option<&str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^\d+[.)]").unwrap());
    let rest = &line[re.find(line)?.end()..];
    rest.starts_with(py_isspace).then(|| py_strip(rest))
}

fn rule(line: &str) -> bool {
    line.len() >= 3 && ["-", "*", "_"].iter().any(|c| line.trim_start_matches(c).is_empty())
}

/// Пары `mark…mark` без `mark` внутри, не примыкающие к слову: содержимое — в тег.
fn wrap(s: &str, mark: &str, tag: &str) -> String {
    let edge = mark.chars().next().unwrap_or('*');
    let glued = |c: Option<char>| c.is_some_and(|c| py_word(c) || c == edge);
    let mut out = String::with_capacity(s.len());
    let (mut pos, mut from) = (0, 0);
    while let Some(i) = s[from..].find(mark).map(|i| i + from) {
        let inner = i + mark.len();
        let end = s[inner..].find([edge, '\n']).map(|n| inner + n);
        let close = end.filter(|&e| e > inner && s[e..].starts_with(mark));
        match close {
            Some(e) if !glued(s[..i].chars().next_back()) && !glued(s[e + mark.len()..].chars().next()) => {
                out += &format!("{}<{tag}>{}</{tag}>", &s[pos..i], &s[inner..e]);
                (pos, from) = (e + mark.len(), e + mark.len());
            }
            _ => from = i + 1,
        }
    }
    out + &s[pos..]
}

/// `**жирный**`: до ближайшей закрывающей пары, внутри хотя бы один знак.
fn strong(s: &str) -> String {
    let (mut out, mut pos) = (String::with_capacity(s.len()), 0);
    while let Some(i) = s[pos..].find("**").map(|i| i + pos) {
        let first = s[i + 2..].chars().next().map_or(0, char::len_utf8);
        let Some(n) = s[i + 2 + first..].find("**").filter(|_| first > 0) else { break };
        let end = i + 2 + first + n;
        out += &format!("{}<strong>{}</strong>", &s[pos..i], &s[i + 2..end]);
        pos = end + 2;
    }
    out + &s[pos..]
}

/// Код `…` откладывается в сторону, чтобы разметка внутри него не сработала.
fn stash_code(s: &str, stash: &mut Vec<String>) -> String {
    let (mut out, mut pos) = (String::with_capacity(s.len()), 0);
    while let Some(i) = s[pos..].find('`').map(|i| i + pos) {
        let Some(n) = s[i + 1..].find('`') else { break };
        if n == 0 {
            out += &s[pos..=i];
            pos = i + 1;
            continue;
        }
        out += &format!("{}\0{}\0", &s[pos..i], stash.len());
        stash.push(s[i + 1..i + 1 + n].to_string());
        pos = i + n + 2;
    }
    out + &s[pos..]
}

fn link(label: &str, url: &str) -> String {
    let low = url.to_lowercase();
    let safe = ["http://", "https://", "mailto:", "/", "#", "./", "../"];
    if safe.iter().any(|p| low.starts_with(p)) {
        format!("<a href=\"{url}\">{label}</a>")
    } else if low.starts_with("www.") {
        format!("<a href=\"http://{url}\">{label}</a>")
    } else {
        label.to_string() // небезопасные ссылки (javascript: и другие) — просто текст
    }
}

/// `[текст](адрес)` с позиции `[` -> (замена, конец записи).
fn link_at(s: &str, at: usize) -> Option<(String, usize)> {
    let close = at + 1 + s[at + 1..].find(']').filter(|&n| n > 0)?;
    let rest = ltrim(s[close + 1..].strip_prefix('(')?);
    let url = &rest[..rest.find(|c| c == ')' || py_isspace(c))?];
    let tail = ltrim(&rest[url.len()..]).strip_prefix(')').filter(|_| !url.is_empty())?;
    Some((link(&s[at + 1..close], url), s.len() - tail.len()))
}

fn links(s: &str) -> String {
    let last = s.rfind(']').unwrap_or(0);
    let (mut out, mut pos, mut from) = (String::with_capacity(s.len()), 0, 0);
    while let Some(i) = s[from..].find('[').map(|i| i + from).filter(|&i| i < last) {
        match link_at(s, i) {
            Some((html, end)) => {
                out += &s[pos..i];
                out += &html;
                (pos, from) = (end, end);
            }
            None => from = i + 1,
        }
    }
    out + &s[pos..]
}

fn inline(text: &str) -> String {
    let mut stash = vec![];
    let s = stash_code(&escape(text), &mut stash);
    let s = wrap(&strong(&s), "*", "em");
    let s = links(&wrap(&wrap(&s, "__", "strong"), "_", "em"));
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new("\0([0-9]+)\0").unwrap());
    let code = |c: &regex::Captures| match c[1].parse::<usize>().ok().and_then(|i| stash.get(i)) {
        Some(code) => format!("<code>{code}</code>"),
        None => c[0].to_string(), // нулевые байты из самого текста
    };
    re.replace_all(&s, code).into_owned()
}

/// `_md_body`.
pub fn markdown(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let line = |i: usize| lines.get(i).map(|l| py_strip(l));
    let (mut out, mut i) = (vec![], 0);
    while let Some(cur) = line(i) {
        if cur.is_empty() {
            i += 1;
        } else if let Some(lang) = cur.strip_prefix("```") {
            let lang = py_strip(lang);
            let from = i + 1;
            i = from;
            while line(i).is_some_and(|l| !l.starts_with("```")) {
                i += 1;
            }
            let known = |b: u8| b.is_ascii_alphanumeric() || b"+#_-".contains(&b);
            let class = if (1..=24).contains(&lang.len()) && lang.bytes().all(known) {
                format!(" class=\"language-{lang}\"")
            } else {
                String::new()
            };
            out.push(format!("<pre><code{class}>{}</code></pre>", escape(&lines[from..i].join("\n"))));
            i += 1; // закрывающие ```
        } else if let Some((level, title)) = heading(cur) {
            out.push(format!("<h{level}>{}</h{level}>", inline(title)));
            i += 1;
        } else if rule(cur) {
            out.push("<hr>".into());
            i += 1;
        } else if cur.starts_with('>') {
            let mut quote = vec![];
            while let Some(q) = line(i).and_then(|l| l.strip_prefix('>')) {
                quote.push(inline(ltrim(q)));
                i += 1;
            }
            out.push(format!("<blockquote>{}</blockquote>", quote.join("<br>")));
        } else if item(cur).is_some() || numbered(cur).is_some() {
            let (tag, next): (_, fn(&str) -> Option<&str>) =
                if item(cur).is_some() { ("ul", item) } else { ("ol", numbered) };
            let mut entries = String::new();
            while let Some(e) = line(i).and_then(next) {
                entries += &format!("<li>{}</li>", inline(e));
                i += 1;
            }
            out.push(format!("<{tag}>{entries}</{tag}>"));
        } else {
            // первая строка — всегда текст абзаца: «#тег» без пробела не заголовок, но и не конец абзаца
            let mut paragraph = vec![inline(cur)];
            i += 1;
            let stop = |l: &str| {
                l.is_empty()
                    || ["```", "#", ">"].iter().any(|p| l.starts_with(p))
                    || item(l).is_some()
                    || numbered(l).is_some()
            };
            while let Some(l) = line(i).filter(|l| !stop(l)) {
                paragraph.push(inline(l));
                i += 1;
            }
            out.push(format!("<p>{}</p>", paragraph.join("<br>")));
        }
    }
    out.join("\n")
}

// ---- сущности HTML -----------------------------------------------------------------------------------------------------

/// Имя -> (значение, действует ли без точки с запятой). Таблица снята с `html.entities.html5`.
fn entities() -> &'static HashMap<&'static str, (String, bool)> {
    static T: OnceLock<HashMap<&'static str, (String, bool)>> = OnceLock::new();
    T.get_or_init(|| {
        let row = |line: &'static str| {
            let (name, codes) = line.split_once(' ')?;
            let value = codes.split(' ').filter_map(|c| char::from_u32(u32::from_str_radix(c, 16).ok()?)).collect();
            let bare = name.strip_suffix('*');
            Some((bare.unwrap_or(name), (value, bare.is_some())))
        };
        include_str!("entities.txt").lines().filter_map(row).collect()
    })
}

fn numeric(digits: &str, radix: u32) -> Option<char> {
    let n = digits.chars().fold(0u32, |n, c| n.saturating_mul(radix).saturating_add(c.to_digit(radix).unwrap_or(0)));
    match n {
        0x0d => Some('\r'),
        // 80–9F — на деле windows-1252
        0x80..=0x9f => encoding_rs::WINDOWS_1252.decode_without_bom_handling(&[n as u8]).0.chars().next(),
        1..=8 | 0x0b | 0x0e..=0x1f | 0x7f | 0xfdd0..=0xfdef => None,
        0xfffe.. if n <= 0x10ffff && n & 0xfffe == 0xfffe => None,
        _ => Some(char::from_u32(n).filter(|&c| c != '\0').unwrap_or('\u{fffd}')),
    }
}

/// `html.unescape`.
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        let number = rest.strip_prefix('#').map(|d| match d.strip_prefix(['x', 'X']) {
            Some(h) => (h, 16, 2),
            None => (d, 10, 1),
        });
        if let Some((digits, radix, skip)) = number {
            let n = digits.chars().take_while(|c| c.is_digit(radix)).count();
            if n == 0 {
                out.push('&');
                continue;
            }
            out.extend(numeric(&digits[..n], radix));
            let end = skip + n;
            rest = &rest[end + usize::from(rest[end..].starts_with(';'))..];
            continue;
        }
        let stop = |c: char| matches!(c, '\t' | '\n' | '\x0c' | ' ' | '<' | '&' | '#' | ';');
        let end = rest.char_indices().take(32).find(|&(_, c)| stop(c)).map(|(i, _)| i);
        let end = end.unwrap_or_else(|| rest.char_indices().nth(32).map_or(rest.len(), |(i, _)| i));
        let (name, closed) = (&rest[..end], rest[end..].starts_with(';'));
        let full = entities().get(name).filter(|e| closed || e.1);
        if let Some((value, _)) = full {
            out.push_str(value);
            rest = &rest[end + usize::from(closed)..];
            continue;
        }
        // самое длинное начало, которое действует без точки с запятой: «&notit» → «¬it»
        let known = |n: &usize| name.is_char_boundary(*n) && entities().get(&name[..*n]).is_some_and(|e| e.1);
        match (2..=name.len()).rev().find(known) {
            Some(n) => {
                out.push_str(&entities()[&name[..n]].0);
                rest = &rest[n..];
            }
            None => out.push('&'),
        }
    }
    out + rest
}

// ---- HTML → текст --------------------------------------------------------------------------------------------------------

const BLOCK: [&str; 29] = [
    "p", "div", "li", "tr", "table", "section", "article", "header", "footer", "blockquote", "pre", "ul", "ol", "dl",
    "dd", "dt", "h1", "h2", "h3", "h4", "h5", "h6", "figure", "figcaption", "main", "nav", "aside", "address", "hr",
];

struct Parser<'a> {
    raw: &'a str,
    /// внутри <script> или <style>
    raw_tag: Option<String>,
    skip: usize,
    out: String,
}

/// Конец разбора знака: позиция после него или None — запись не закончена.
type Step = Result<Option<usize>, String>;

/// `(?:\s|/(?!>))*`.
fn skip_gap(s: &str, mut p: usize) -> usize {
    while let Some(c) = s[p..].chars().next() {
        if !(py_isspace(c) || (c == '/' && !s[p + 1..].starts_with('>'))) {
            break;
        }
        p += c.len_utf8();
    }
    p
}

fn until(s: &str, from: usize, stop: impl Fn(char) -> bool) -> usize {
    s[from..].find(stop).map_or(s.len(), |i| from + i)
}

/// Имя тега с позиции p (`tagfind_tolerant`): конец имени и конец пробелов за ним.
fn tag_name(s: &str, p: usize) -> Option<(usize, usize)> {
    s[p..].starts_with(|c: char| c.is_ascii_alphabetic()).then(|| {
        let end = until(s, p, |c| matches!(c, '\t' | '\n' | '\r' | '\x0c' | ' ' | '/' | '>' | '\0'));
        (end, skip_gap(s, end))
    })
}

/// Один атрибут с позиции p (`attrfind_tolerant`) -> позиция после него.
fn attribute(s: &str, p: usize) -> Option<usize> {
    let before = s[..p].chars().next_back()?;
    let first = s[p..].chars().next()?;
    let open = matches!(before, '\'' | '"' | '/') || py_isspace(before);
    if !open || py_isspace(first) || matches!(first, '/' | '>') {
        return None;
    }
    let end = until(s, p + first.len_utf8(), |c| py_isspace(c) || matches!(c, '/' | '=' | '>'));
    Some(skip_gap(s, value_end(s, end).unwrap_or(end)))
}

/// `\s*=+\s*(значение)`: незакрытая кавычка — не значение.
fn value_end(s: &str, p: usize) -> Option<usize> {
    let ltrim_at = |p: usize| s.len() - ltrim(&s[p..]).len();
    let eq = ltrim_at(p);
    let after = until(s, eq, |c| c != '=');
    if after == eq {
        return None;
    }
    let bare = |p: usize| until(s, p, |c| c == '>' || py_isspace(c));
    let open = ltrim_at(after);
    match s[open..].chars().next() {
        Some(q @ ('"' | '\'')) => match s[open + 1..].find(q) {
            Some(n) => Some(open + 1 + n + 1),
            None if open > after => Some(open), // пустое значение, кавычка начинает следующее имя
            None if after - eq > 1 => Some(bare(after - 1)),
            None => None,
        },
        _ => Some(bare(open)),
    }
}

impl Parser<'_> {
    fn data(&mut self, text: &str) {
        if self.skip == 0 {
            self.out.push_str(text);
        }
    }

    /// Текст между тегами: сущности раскрываются, кроме содержимого <script> и <style>.
    fn text(&mut self, from: usize, to: usize) {
        let piece = &self.raw[from..to];
        if self.raw_tag.is_some() {
            self.data(piece);
        } else {
            self.data(&unescape(piece));
        }
    }

    fn start(&mut self, tag: &str) {
        match tag {
            "script" | "style" => self.skip += 1,
            "br" => self.out.push('\n'),
            "li" => self.out.push_str("\n• "),
            "td" | "th" => self.out.push('\t'),
            _ if BLOCK.contains(&tag) => self.out.push('\n'),
            _ => {}
        }
    }

    fn end(&mut self, tag: &str) {
        match tag {
            "script" | "style" => self.skip = self.skip.saturating_sub(1),
            _ if BLOCK.contains(&tag) => self.out.push('\n'),
            _ => {}
        }
    }

    /// `goahead(end)`: вернуть позицию, с которой данные ещё не разобраны.
    fn run(&mut self, mut i: usize, end: bool) -> Result<usize, String> {
        let s = self.raw;
        while i < s.len() {
            let next = match &self.raw_tag {
                None => match s[i..].find('<') {
                    Some(n) => i + n,
                    None => {
                        // сущность в самом конце может быть ещё не дописана
                        let tail = s.char_indices().rev().nth(33).map_or(0, |(p, _)| p).max(i);
                        let cut = s[tail..].rfind('&').map(|p| &s[tail + p..]);
                        if cut.is_some_and(|t| !t.contains(|c| c == ';' || py_isspace(c))) {
                            break;
                        }
                        s.len()
                    }
                },
                Some(tag) => match closing(s, i, tag) {
                    Some(n) => n,
                    None => break,
                },
            };
            if i < next {
                self.text(i, next);
            }
            i = next;
            if i == s.len() {
                break;
            }
            let rest = &s[i..];
            let step = if rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
                self.start_tag(i)
            } else if rest.starts_with("</") {
                self.end_tag(i)
            } else if rest.starts_with("<!--") {
                Ok(close_after(s, i + 4, "--"))
            } else if rest.starts_with("<?") {
                Ok(s[i + 2..].find('>').map(|n| i + 2 + n + 1))
            } else if rest.starts_with("<!") {
                declaration(s, i)
            } else if rest.len() > 1 {
                self.data("<");
                Ok(Some(i + 1))
            } else {
                break;
            }?;
            i = match step {
                Some(k) => k,
                None if !end => break,
                None => {
                    // незаконченная разметка в конце страницы — обычный текст
                    let k = match (s[i + 1..].find('>'), s[i + 1..].find('<')) {
                        (Some(n), _) => i + 1 + n + 1,
                        (None, Some(n)) => i + 1 + n,
                        (None, None) => i + 1,
                    };
                    self.text(i, k);
                    k
                }
            };
        }
        if end && i < s.len() && self.raw_tag.is_none() {
            self.text(i, s.len());
            i = s.len();
        }
        Ok(i)
    }

    fn start_tag(&mut self, i: usize) -> Step {
        let s = self.raw;
        let Some((name, gap)) = tag_name(s, i + 1) else { return Ok(None) };
        // locatestarttagend_tolerant: имя, пробелы и «/», атрибуты
        let mut j = until(s, name, |c| !(py_isspace(c) || c == '/'));
        while let Some(k) = attribute(s, j) {
            j = k;
        }
        let rest = ltrim(&s[j..]);
        j = s.len() - rest.len();
        let stop = match rest.chars().next() {
            Some('>') => j + 1,
            Some('/') if rest.starts_with("/>") => j + 2,
            None | Some('/' | '=') => return Ok(None),
            Some(c) if c.is_ascii_alphabetic() => return Ok(None),
            Some(_) => j,
        };
        let mut k = gap;
        while k < stop {
            match attribute(s, k) {
                Some(n) => k = n,
                None => break,
            }
        }
        let tag = s[i + 1..name].to_lowercase();
        match py_strip(s.get(k..stop).unwrap_or("")) {
            ">" => {
                self.start(&tag);
                if tag == "script" || tag == "style" {
                    self.raw_tag = Some(tag);
                }
            }
            "/>" => {
                self.start(&tag);
                self.end(&tag);
            }
            _ => self.data(&s[i..stop]),
        }
        Ok(Some(stop))
    }

    fn end_tag(&mut self, i: usize) -> Step {
        let s = self.raw;
        let Some(gt) = s[i + 1..].find('>').map(|n| i + 1 + n + 1) else { return Ok(None) };
        let body = ltrim(&s[i + 2..gt - 1]);
        let ok = |c: char| c.is_ascii_alphanumeric() || "-._:".contains(c);
        let name = &body[..body.find(|c| !ok(c)).unwrap_or(body.len())];
        if name.starts_with(|c: char| c.is_ascii_alphabetic()) && ltrim(&body[name.len()..]).is_empty() {
            let tag = name.to_lowercase();
            if self.raw_tag.as_ref().is_some_and(|t| *t != tag) {
                self.data(&s[i..gt]);
            } else {
                self.end(&tag);
                self.raw_tag = None;
            }
            return Ok(Some(gt));
        }
        if self.raw_tag.is_some() {
            self.data(&s[i..gt]);
            return Ok(Some(gt));
        }
        Ok(match tag_name(s, i + 2) {
            Some((name, gap)) => {
                self.end(&s[i + 2..name].to_lowercase());
                s[gap..].find('>').map(|n| gap + n + 1)
            }
            None => s[i + 2..].find('>').map(|n| i + 2 + n + 1),
        })
    }
}

/// Начало `</script >` нужного тега без учёта регистра.
fn closing(s: &str, from: usize, tag: &str) -> Option<usize> {
    let mut at = from;
    while let Some(i) = s[at..].find("</").map(|n| at + n) {
        let rest = ltrim(&s[i + 2..]);
        let same = rest.get(..tag.len()).is_some_and(|t| t.eq_ignore_ascii_case(tag));
        if same && ltrim(&rest[tag.len()..]).starts_with('>') {
            return Some(i);
        }
        at = i + 2;
    }
    None
}

/// Первое место `mark\s*>` не раньше from -> позиция после него.
fn close_after(s: &str, from: usize, mark: &str) -> Option<usize> {
    let mut at = from;
    while let Some(i) = s.get(at..)?.find(mark).map(|n| at + n) {
        let rest = ltrim(&s[i + mark.len()..]);
        if rest.starts_with('>') {
            return Some(s.len() - rest.len() + 1);
        }
        at = i + 1;
    }
    None
}

/// `<!…>`: DOCTYPE, `<![CDATA[…]]>`, `<![if …]>` и прочее.
fn declaration(s: &str, i: usize) -> Step {
    let rest = &s[i..];
    let Some(section) = rest.strip_prefix("<![") else {
        return Ok(rest.find('>').map(|n| i + n + 1));
    };
    let name = &section[..section.find(|c: char| !(c.is_ascii_alphanumeric() || "-_.".contains(c))).unwrap_or(section.len())];
    if section.is_empty() || (!name.is_empty() && ltrim(&section[name.len()..]).is_empty()) {
        return Ok(None);
    }
    match name.to_lowercase().as_str() {
        "temp" | "cdata" | "ignore" | "include" | "rcdata" => {
            // ]\s*]\s*>
            let mut at = i + 3;
            while let Some(k) = s[at..].find(']').map(|n| at + n) {
                if let Some(r) = ltrim(&s[k + 1..]).strip_prefix(']').map(ltrim).filter(|r| r.starts_with('>')) {
                    return Ok(Some(s.len() - r.len() + 1));
                }
                at = k + 1;
            }
            Ok(None)
        }
        "if" | "else" | "endif" => Ok(close_after(s, i + 3, "]")),
        _ => Err(format!("Страница HTML не разобрана: неизвестная разметка «{}»", rest.chars().take(20).collect::<String>())),
    }
}

/// Читаемый текст страницы.
pub fn html_text(page: &str) -> Result<String, String> {
    let mut p = Parser { raw: page, raw_tag: None, skip: 0, out: String::new() };
    let rest = p.run(0, false)?;
    // close(): остаток разбирается заново как законченный
    let mut last = Parser { raw: &page[rest..], raw_tag: p.raw_tag, skip: p.skip, out: p.out };
    last.run(0, true)?;
    let lines: Vec<String> = last.out.split('\n').map(|l| py_strip(&squeeze(l)).to_string()).collect();
    let mut text = lines.join("\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    Ok(py_strip(&text).to_string())
}

/// `re.sub(r"[ \t]{2,}", " ", line)`.
fn squeeze(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(i) = rest.find([' ', '\t']) {
        let gap = rest[i..].bytes().take_while(|b| matches!(b, b' ' | b'\t')).count();
        out.push_str(&rest[..i]);
        out.push_str(if gap > 1 { " " } else { &rest[i..i + 1] });
        rest = &rest[i + gap..];
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Python на такой строке зацикливался: не заголовок, но и абзац с неё не начинался.
    #[test]
    fn hash_without_space_is_text() {
        assert_eq!(markdown("#тег\nтекст"), "<p>#тег<br>текст</p>");
        assert_eq!(markdown("####### семь"), "<p>####### семь</p>");
    }

    #[test]
    fn stray_nul_marker_is_kept() {
        assert_eq!(markdown("a \0 9\0 \x009\0"), "<p>a \0 9\0 \x009\0</p>");
    }

    #[test]
    fn entities_table() {
        assert_eq!(entities().len(), 2125);
        assert_eq!(unescape("&amp;lt; &notit; &notin; &#1055;&#x41 &#x80; &#0; &#1; &foo; & &#; &#xZ"),
                   "&lt; ¬it; ∉ ПA € \u{fffd}  &foo; & &#; &#xZ");
        assert_eq!(unescape("&#99999999999999999999;"), "\u{fffd}");
    }

    #[test]
    fn unknown_section_is_an_error() {
        assert!(html_text("a<![foo[x]]>").unwrap_err().contains("неизвестная разметка"));
    }
}
