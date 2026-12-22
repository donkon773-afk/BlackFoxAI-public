//! Строки по правилам Python: классы символов, `split`, `strip`, `splitlines`, `repr`, `capitalize`, `int(s, base)`.

use num_bigint::BigInt;
use unicode_general_category::{get_general_category as category, GeneralCategory as G};

/// `str.isspace` и `\s`: свойство White_Space и ещё U+001C–U+001F.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

pub fn is_alpha(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphabetic();
    }
    use G::*;
    matches!(category(c), UppercaseLetter | LowercaseLetter | TitlecaseLetter | ModifierLetter | OtherLetter)
}

/// `str.isdecimal` и `\d`.
pub fn is_decimal(c: char) -> bool {
    c.is_ascii_digit() || (!c.is_ascii() && category(c) == G::DecimalNumber)
}

/// `str.isalnum`: буквы и числа всех видов, в том числе ², ½ и Ⅷ.
pub fn is_alnum(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric();
    }
    is_alpha(c) || matches!(category(c), G::DecimalNumber | G::LetterNumber | G::OtherNumber)
}

/// `\w`.
pub fn is_word(c: char) -> bool {
    c == '_' || is_alnum(c)
}

/// `str.isdigit`: десятичные цифры и знаки с Numeric_Type=Digit (надстрочные, в кружках и т. п.).
pub fn is_digit(c: char) -> bool {
    const EXTRA: [(u32, u32); 20] = [
        (0xb2, 0xb3), (0xb9, 0xb9), (0x1369, 0x1371), (0x19da, 0x19da), (0x2070, 0x2070), (0x2074, 0x2079),
        (0x2080, 0x2089), (0x2460, 0x2468), (0x2474, 0x247c), (0x2488, 0x2490), (0x24ea, 0x24ea), (0x24f5, 0x24fd),
        (0x24ff, 0x24ff), (0x2776, 0x277e), (0x2780, 0x2788), (0x278a, 0x2792), (0x10a40, 0x10a43), (0x10e60, 0x10e68),
        (0x11052, 0x1105a), (0x1f100, 0x1f10a),
    ];
    is_decimal(c) || EXTRA.iter().any(|&(a, b)| (a..=b).contains(&(c as u32)))
}

/// Значение десятичной цифры любой письменности: цифры идут в Юникоде подряд, десятками от нуля.
pub fn digit_value(c: char) -> Option<u32> {
    if c.is_ascii() {
        return c.to_digit(10);
    }
    if !is_decimal(c) {
        return None;
    }
    let mut start = c as u32;
    while char::from_u32(start - 1).is_some_and(is_decimal) {
        start -= 1;
    }
    Some((c as u32 - start) % 10)
}

/// Десятичные цифры других письменностей — цифрами ASCII.
pub fn ascii_digits(s: &str) -> String {
    s.chars().map(|c| digit_value(c).and_then(|d| char::from_digit(d, 10)).unwrap_or(c)).collect()
}

pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

pub fn split(s: &str) -> impl Iterator<Item = &str> {
    s.split(is_space).filter(|w| !w.is_empty())
}

/// `str.splitlines()`.
pub fn splitlines(s: &str) -> Vec<&str> {
    let (mut out, mut start) = (vec![], 0);
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if !matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            continue;
        }
        out.push(&s[start..i]);
        start = i + c.len_utf8();
        if c == '\r' && it.next_if(|n| n.1 == '\n').is_some() {
            start += 1;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn is_printable(c: char) -> bool {
    use G::*;
    c == ' '
        || !matches!(
            category(c),
            Control | Format | Surrogate | PrivateUse | Unassigned | LineSeparator | ParagraphSeparator | SpaceSeparator
        )
}

/// `repr(str)`.
pub fn repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\n' => out += "\\n",
            '\r' => out += "\\r",
            '\t' => out += "\\t",
            '\\' => out += "\\\\",
            _ if c == q => out.extend(['\\', c]),
            _ if is_printable(c) => out.push(c),
            _ => {
                out += &match c as u32 {
                    n @ 0..=0xff => format!("\\x{n:02x}"),
                    n @ 0..=0xffff => format!("\\u{n:04x}"),
                    n => format!("\\U{n:08x}"),
                }
            }
        }
    }
    out.push(q);
    out
}

pub fn printable(c: char) -> bool {
    is_printable(c)
}

/// Заглавный вид первой буквы слова (Titlecase_Mapping): у части букв он не совпадает с прописным.
fn title(c: char, out: &mut String) {
    let n = c as u32;
    let up: Vec<char> = c.to_uppercase().collect();
    match n {
        // Ǆ ǅ ǆ → ǅ: у диграфов своя «титульная» форма
        0x1c4..=0x1cc => out.extend(char::from_u32(0x1c5 + (n - 0x1c4) / 3 * 3)),
        0x1f1..=0x1f3 => out.push('\u{1f2}'),
        // грузинское письмо заглавных в начале слова не знает
        0x10d0..=0x10ff => out.push(c),
        // греческие с подписной йотой: она остаётся при букве
        0x1f80..=0x1faf => out.extend(char::from_u32(n | 8)),
        0x1fb3 | 0x1fc3 | 0x1ff3 => out.extend(char::from_u32(n + 9)),
        0x1fbc | 0x1fcc | 0x1ffc => out.push(c),
        0x1fb2..=0x1ff7 if up.last() == Some(&'\u{399}') && up.len() > 1 => {
            out.extend(&up[..up.len() - 1]);
            out.push('\u{345}');
        }
        // лигатуры: ß → Ss, ﬃ → Ffi
        0xdf | 0x587 | 0xfb00..=0xfb17 => {
            out.push(up[0]);
            out.extend(up[1..].iter().flat_map(|c| c.to_lowercase()));
        }
        _ => out.extend(up),
    }
}

/// `str.capitalize()`.
pub fn capitalize(s: &str) -> String {
    let mut out = String::new();
    if let Some(c) = s.chars().next() {
        title(c, &mut out);
        // нижний регистр — от всего слова: вид «ς/σ» зависит от соседей
        out.extend(s.to_lowercase().chars().skip(c.to_lowercase().count()));
    }
    out
}

/// `int(s, base)`; None — ValueError.
pub fn int(s: &str, base: u32) -> Option<BigInt> {
    let s = ascii_digits(strip(s)).to_ascii_lowercase();
    let (neg, body) = match s.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, s.strip_prefix('+').unwrap_or(&s)),
    };
    let prefix = match base {
        16 => "0x",
        8 => "0o",
        2 => "0b",
        _ => "\0",
    };
    let body = body.strip_prefix(prefix).map(|b| b.strip_prefix('_').unwrap_or(b)).unwrap_or(body);
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    let digits = body.replace('_', "");
    if !digits.chars().all(|c| c.is_digit(base)) || (!base.is_power_of_two() && digits.len() > 4300) {
        return None;
    }
    let n = BigInt::parse_bytes(digits.as_bytes(), base)?;
    Some(if neg { -n } else { n })
}
