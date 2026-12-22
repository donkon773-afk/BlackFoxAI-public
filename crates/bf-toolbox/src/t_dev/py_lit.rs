//! Значения литералов Python: числа и строки с их escape-последовательностями.

use num_bigint::BigUint;

use super::py_expr::{Const, RAW};

/// `sys.get_int_max_str_digits()` по умолчанию.
const MAX_DIGITS: usize = 4300;

pub fn number(text: &str) -> Result<Const, String> {
    let text = text.replace('_', "");
    let lower = text.to_ascii_lowercase();
    let radix = [("0x", 16), ("0o", 8), ("0b", 2)].into_iter().find(|(p, _)| lower.starts_with(p));
    if let Some((_, radix)) = radix {
        let n = BigUint::parse_bytes(&lower.as_bytes()[2..], radix).unwrap_or_default();
        // короче предела заведомо; иначе Python не переведёт число в десятичную запись
        let text = (n.bits() < 20_000).then(|| n.to_string()).filter(|s| s.len() <= MAX_DIGITS);
        return Ok(Const::Int(text));
    }
    if let Some(v) = lower.strip_suffix('j') {
        return Ok(Const::Imag(v.parse().unwrap_or(0.0)));
    }
    if lower.contains(['.', 'e']) {
        return Ok(Const::Float(lower.parse().unwrap_or(0.0)));
    }
    let digits = text.trim_start_matches('0');
    if digits.len() > MAX_DIGITS {
        return Err(format!(
            "Exceeds the limit ({MAX_DIGITS} digits) for integer string conversion: value has {} digits; use \
             sys.set_int_max_str_digits() to increase the limit - Consider hexadecimal for huge integer literals to \
             avoid decimal conversion limits.",
            digits.len()
        ));
    }
    Ok(Const::Int(Some(if digits.is_empty() { "0" } else { digits }.into())))
}

pub struct Decoded {
    pub text: Vec<u32>,
    /// Встретилось `\N{имя}`: существует ли такое имя, не проверялось.
    pub named: bool,
}

/// Строка с escape-последовательностями; ошибка — как у кодека `unicodeescape`.
pub fn unicode(body: &str, raw: bool) -> Result<Decoded, String> {
    if raw || !body.contains('\\') {
        return Ok(Decoded { text: body.chars().map(|c| c as u32).collect(), named: false });
    }
    // CPython сперва заменяет знаки вне ASCII на \UXXXXXXXX: места в сообщениях считаются по этой записи
    let mut buf: Vec<u8> = vec![];
    let mut it = body.chars().peekable();
    let wide = |buf: &mut Vec<u8>, c: char| buf.extend(format!("\\U{:08x}", c as u32).bytes());
    while let Some(c) = it.next() {
        if c == '\\' {
            buf.push(b'\\');
            match it.peek() {
                Some(n) if n.is_ascii() => buf.push(it.next().unwrap() as u8),
                _ => buf.extend(b"u005c"),
            }
        } else if c.is_ascii() {
            buf.push(c as u8);
        } else {
            wide(&mut buf, c);
        }
    }
    let (mut text, mut named, mut i) = (vec![], false, 0);
    while i < buf.len() {
        if buf[i] != b'\\' {
            text.push(buf[i].into());
            i += 1;
            continue;
        }
        let start = i;
        let fail = |end: usize, what: &str| {
            Err(format!(
                "(unicode error) 'unicodeescape' codec can't decode bytes in position {start}-{}: {what}",
                end - 1
            ))
        };
        let c = buf[i + 1];
        i += 2;
        let simple = match c {
            b'\n' => continue,
            b'\\' | b'\'' | b'"' => c,
            b'b' => 8,
            b'f' => 12,
            b't' => 9,
            b'n' => 10,
            b'r' => 13,
            b'v' => 11,
            b'a' => 7,
            b'0'..=b'7' => {
                let mut v = u32::from(c - b'0');
                for _ in 0..2 {
                    match buf.get(i) {
                        Some(d @ b'0'..=b'7') => v = v * 8 + u32::from(d - b'0'),
                        _ => break,
                    }
                    i += 1;
                }
                text.push(v);
                continue;
            }
            b'x' | b'u' | b'U' => {
                let (count, what) = match c {
                    b'x' => (2, "truncated \\xXX escape"),
                    b'u' => (4, "truncated \\uXXXX escape"),
                    _ => (8, "truncated \\UXXXXXXXX escape"),
                };
                let mut v = 0u32;
                for _ in 0..count {
                    match buf.get(i).and_then(|d| (*d as char).to_digit(16)) {
                        Some(d) => v = v << 4 | d,
                        None => return fail(i, what),
                    }
                    i += 1;
                }
                if v > 0x10ffff {
                    return fail(i, "illegal Unicode character");
                }
                text.push(v);
                continue;
            }
            b'N' => {
                let bad = "malformed \\N character escape";
                if buf.get(i) != Some(&b'{') {
                    return fail(i, bad);
                }
                let Some(len) = buf[i + 1..].iter().position(|c| *c == b'}') else {
                    return fail(buf.len(), bad);
                };
                i += 1 + len;
                if len == 0 {
                    return fail(i, bad);
                }
                i += 1;
                let name = &buf[start + 3..i - 1];
                if !name.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b' ' | b'-' | b'(' | b')')) {
                    return fail(i, "unknown Unicode character name");
                }
                named = true;
                text.extend(buf[start..i].iter().map(|c| RAW + u32::from(*c)));
                continue;
            }
            _ => {
                text.push(92);
                c
            }
        };
        text.push(simple.into());
    }
    Ok(Decoded { text, named })
}

/// Тело байтовой строки: только ASCII.
pub fn bytes(body: &[u8], raw: bool) -> Result<Vec<u8>, String> {
    if raw || !body.contains(&b'\\') {
        return Ok(body.into());
    }
    let (mut out, mut i) = (vec![], 0);
    while i < body.len() {
        let c = body[i];
        i += 1;
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let c = body[i];
        i += 1;
        match c {
            b'\n' => {}
            b'\\' | b'\'' | b'"' => out.push(c),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b't' => out.push(9),
            b'n' => out.push(10),
            b'r' => out.push(13),
            b'v' => out.push(11),
            b'a' => out.push(7),
            b'0'..=b'7' => {
                let mut v = u32::from(c - b'0');
                for _ in 0..2 {
                    match body.get(i) {
                        Some(d @ b'0'..=b'7') => v = v * 8 + u32::from(d - b'0'),
                        _ => break,
                    }
                    i += 1;
                }
                out.push(v as u8);
            }
            b'x' => {
                let digit = |i: usize| body.get(i).and_then(|d| (*d as char).to_digit(16));
                let (Some(a), Some(b)) = (digit(i), digit(i + 1)) else {
                    return Err(format!("(value error) invalid \\x escape at position {}", i - 2));
                };
                out.push((a * 16 + b) as u8);
                i += 2;
            }
            _ => out.extend([b'\\', c]),
        }
    }
    Ok(out)
}
