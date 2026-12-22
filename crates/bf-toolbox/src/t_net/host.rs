//! Имя узла: адрес, домен или домен в IDNA 2003, как его кодирует Python.

use unicode_general_category::{get_general_category, GeneralCategory as G};
use unicode_normalization::UnicodeNormalization;

use crate::t_dev::{ip, is_space, strip};

/// `_host`: проверенное имя, пригодное для подключения и для командной строки.
pub fn host(value: &str) -> Result<String, String> {
    let value = strip(value);
    if value.is_empty() || value.starts_with('-') || value.chars().any(|c| is_space(c) || c < ' ') {
        return Err("Имя узла пустое или содержит недопустимые символы".into());
    }
    if let Some(ip) = ip::address(value) {
        return Ok(ip.to_string());
    }
    let value = value.strip_suffix('.').unwrap_or(value);
    let host = to_ascii(value).ok_or("Имя узла не удалось преобразовать в IDNA")?;
    let label = |s: &str| {
        (1..=63).contains(&s.len())
            && !s.starts_with('-')
            && !s.ends_with('-')
            && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    };
    if host.len() > 253 || !host.split('.').all(label) {
        return Err("Неверное имя узла: проверьте длину и метки домена".into());
    }
    Ok(host)
}

/// `str.encode("idna")`; `None` — UnicodeError.
pub fn to_ascii(s: &str) -> Option<String> {
    let mut labels: Vec<&str> = if s.is_ascii() { s.split('.').collect() } else { s.split(['.', '。', '．', '｡']).collect() };
    let last = labels.pop()?;
    let mut out = String::new();
    for l in labels {
        out += &label(l)?;
        out.push('.');
    }
    Some(if last.is_empty() { out } else { out + &label(last)? })
}

fn label(s: &str) -> Option<String> {
    let short = |s: String| (1..=63).contains(&s.len()).then_some(s);
    if s.is_ascii() {
        return short(s.into());
    }
    let s = nameprep(s)?;
    if s.is_ascii() {
        return short(s);
    }
    if s.starts_with("xn--") {
        return None;
    }
    short(format!("xn--{}", punycode(&s)?))
}

fn fold(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            'ß' => vec!['s', 's'],
            'ς' => vec!['σ'],
            c => c.to_lowercase().collect(),
        })
        .collect()
}

/// RFC 3491: свёртка регистра, NFKC, запрещённые знаки, направление письма.
fn nameprep(s: &str) -> Option<String> {
    let gone = |c: &char| matches!(c, '\u{ad}' | '\u{34f}' | '\u{1806}' | '\u{180b}'..='\u{180d}' | '\u{200b}'..='\u{200d}'
        | '\u{2060}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}');
    let kept: String = s.chars().filter(|c| !gone(c)).collect();
    let first: String = fold(&kept).nfkc().collect();
    let out: String = fold(&first).nfkc().collect();
    let bad = |c: char| {
        !c.is_ascii()
            && (matches!(get_general_category(c), G::SpaceSeparator | G::LineSeparator | G::ParagraphSeparator
                | G::Control | G::Format | G::PrivateUse | G::Unassigned)
                || matches!(c, '\u{340}' | '\u{341}' | '\u{2ff0}'..='\u{2ffb}' | '\u{fffc}' | '\u{fffd}'))
    };
    if out.chars().any(bad) {
        return None;
    }
    // справа налево: иврит, арабское письмо, сирийское, тана и их формы показа
    let rtl = |c: char| {
        matches!(c, '\u{5be}' | '\u{5c0}' | '\u{5c3}' | '\u{5d0}'..='\u{5f4}' | '\u{61b}'..='\u{64a}' | '\u{66d}'..='\u{66f}'
            | '\u{671}'..='\u{6d5}' | '\u{6dd}' | '\u{6e5}' | '\u{6e6}' | '\u{6fa}'..='\u{710}' | '\u{712}'..='\u{72c}'
            | '\u{780}'..='\u{7a5}' | '\u{7b1}' | '\u{fb1d}' | '\u{fb1f}'..='\u{fb28}' | '\u{fb2a}'..='\u{fd3d}'
            | '\u{fd50}'..='\u{fdfc}' | '\u{fe70}'..='\u{fefc}')
    };
    let mixed = |c: char| c.is_alphabetic() && !rtl(c) && get_general_category(c) != G::NonspacingMark;
    let ends = |f: fn(&mut std::str::Chars) -> Option<char>| f(&mut out.chars()).is_some_and(rtl);
    if out.chars().any(rtl) && (out.chars().any(mixed) || !ends(|c| c.next()) || !ends(|c| c.next_back())) {
        return None;
    }
    Some(out)
}

/// RFC 3492.
fn punycode(s: &str) -> Option<String> {
    let mut out: String = s.chars().filter(char::is_ascii).collect();
    let basic = out.len() as u32;
    if basic > 0 {
        out.push('-');
    }
    let total = s.chars().count() as u32;
    let (mut n, mut delta, mut bias, mut done) = (128u32, 0u32, 72u32, basic);
    while done < total {
        let next = s.chars().map(|c| c as u32).filter(|c| *c >= n).min()?;
        delta = delta.checked_add((next - n).checked_mul(done + 1)?)?;
        n = next;
        for c in s.chars().map(|c| c as u32) {
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c != n {
                continue;
            }
            let (mut q, mut k) = (delta, 36);
            loop {
                let t = k.max(bias + 1).saturating_sub(bias).clamp(1, 26);
                let digit = if q < t { q } else { t + (q - t) % (36 - t) };
                out.push((if digit < 26 { b'a' + digit as u8 } else { b'0' + digit as u8 - 26 }) as char);
                if q < t {
                    break;
                }
                q = (q - t) / (36 - t);
                k += 36;
            }
            delta /= if done == basic { 700 } else { 2 };
            delta += delta / (done + 1);
            let mut k = 0;
            while delta > 455 {
                delta /= 35;
                k += 36;
            }
            bias = k + 36 * delta / (delta + 38);
            delta = 0;
            done += 1;
        }
        delta += 1;
        n += 1;
    }
    Some(out)
}
