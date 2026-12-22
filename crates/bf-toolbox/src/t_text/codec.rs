//! base64, URL, HTML и hex: раскодирование с теми же текстами ошибок, что у Python, и MD5.

use std::collections::HashMap;
use std::sync::OnceLock;

/// `bytes.decode("utf-8")`.
pub fn utf8(b: Vec<u8>) -> Result<String, String> {
    String::from_utf8(b).map_err(|e| {
        let (err, b) = (e.utf8_error(), e.as_bytes());
        let from = err.valid_up_to();
        let to = err.error_len().map_or(b.len(), |n| from + n);
        let why = match (err.error_len(), b[from]) {
            (None, _) => "unexpected end of data",
            (_, 0x80..=0xc1 | 0xf5..=0xff) => "invalid start byte",
            _ => "invalid continuation byte",
        };
        let what = if to == from + 1 {
            format!("byte 0x{:02x} in position {from}", b[from])
        } else {
            format!("bytes in position {from}-{}", to - 1)
        };
        format!("'utf-8' codec can't decode {what}: {why}")
    })
}

/// `base64.b64decode(s, validate=True)`.
pub fn base64(s: &str) -> Result<Vec<u8>, String> {
    let fail = |m: &str| Err(m.to_string());
    if !s.is_ascii() {
        return fail("string argument should contain only ASCII characters");
    }
    if s.starts_with('=') {
        return fail("Leading padding not allowed");
    }
    let (mut out, mut acc, mut quad, mut pads) = (vec![], 0u32, 0, 0);
    for (i, c) in s.bytes().enumerate() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                pads += 1;
                if quad >= 2 && quad + pads >= 4 {
                    if i + 1 < s.len() {
                        return fail("Excess data after padding");
                    }
                    return Ok(out);
                }
                continue;
            }
            _ => return fail("Only base64 data is allowed"),
        };
        if pads > 0 {
            return fail("Discontinuous padding not allowed");
        }
        acc = acc << 6 | v as u32;
        if quad > 0 {
            out.push((acc >> (6 - 2 * quad)) as u8);
        }
        quad = (quad + 1) % 4;
    }
    match quad {
        0 => Ok(out),
        1 => Err(format!(
            "Invalid base64-encoded string: number of data characters ({}) cannot be 1 more than a multiple of 4",
            out.len() / 3 * 4 + 1
        )),
        _ => fail("Incorrect padding"),
    }
}

/// `bytes.fromhex(s)`.
pub fn hex(s: &str) -> Result<Vec<u8>, String> {
    let fail = |i: usize| Err(format!("non-hexadecimal number found in fromhex() arg at position {i}"));
    if let Some(i) = s.chars().position(|c| !c.is_ascii()) {
        return fail(i);
    }
    let digit = |i: usize| s.as_bytes().get(i).and_then(|b| (*b as char).to_digit(16)).ok_or(i);
    let (mut out, mut i) = (vec![], 0);
    while i < s.len() {
        if matches!(s.as_bytes()[i], b' ' | b'\t'..=b'\r') {
            i += 1;
            continue;
        }
        match (digit(i), digit(i + 1)) {
            (Ok(a), Ok(b)) => out.push((a * 16 + b) as u8),
            (Err(i), _) | (_, Err(i)) => return fail(i),
        }
        i += 2;
    }
    Ok(out)
}

/// `urllib.parse.quote(s, safe="")`.
pub fn url_quote(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

/// `urllib.parse.unquote(s, errors="strict")`: каждый кусок ASCII раскодируется сам по себе.
pub fn url_unquote(s: &str) -> Result<String, String> {
    let (mut out, mut run) = (String::new(), vec![]);
    let mut b = s.char_indices();
    while let Some((i, c)) = b.next() {
        if !c.is_ascii() {
            out += &utf8(std::mem::take(&mut run))?;
            out.push(c);
            continue;
        }
        let code = s.as_bytes().get(i + 1..i + 3).filter(|h| c == '%' && h.iter().all(u8::is_ascii_hexdigit));
        match code.and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(v) => {
                run.push(v);
                b.nth(1);
            }
            None => run.push(c as u8),
        }
    }
    Ok(out + &utf8(run)?)
}

/// `html.escape(s, quote=True)`.
pub fn html_escape(s: &str) -> String {
    let s = s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    s.replace('"', "&quot;").replace('\'', "&#x27;")
}

fn html_names() -> &'static HashMap<String, String> {
    static MAP: OnceLock<HashMap<String, String>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map = HashMap::new();
        for (name, codes) in super::html5::NAMES.split(' ').filter_map(|w| w.split_once(':')) {
            let text: String =
                codes.split('.').filter_map(|c| u32::from_str_radix(c, 16).ok().and_then(char::from_u32)).collect();
            if let Some(old) = name.strip_suffix('*') {
                map.insert(old.to_string(), text.clone());
            }
            map.insert(format!("{};", name.trim_end_matches('*')), text);
        }
        map
    })
}

/// Символ по номеру: 0x80–0x9F читаются как cp1252, недопустимые коды пропадают.
fn html_code(n: u32) -> String {
    const CP1252: [u32; 32] = [
        0x20ac, 0x81, 0x201a, 0x192, 0x201e, 0x2026, 0x2020, 0x2021, 0x2c6, 0x2030, 0x160, 0x2039, 0x152, 0x8d, 0x17d,
        0x8f, 0x90, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x2dc, 0x2122, 0x161, 0x203a, 0x153, 0x9d,
        0x17e, 0x178,
    ];
    let n = match n {
        0 => 0xfffd,
        0x80..=0x9f => CP1252[n as usize - 0x80],
        1..=8 | 0xb | 0xe..=0x1f | 0x7f | 0xfdd0..=0xfdef => return String::new(),
        _ if n <= 0x10ffff && n & 0xfffe == 0xfffe => return String::new(),
        _ => n,
    };
    char::from_u32(n).unwrap_or('\u{fffd}').into()
}

/// `html.unescape(s)`.
pub fn html_unescape(s: &str) -> Result<String, String> {
    let (mut out, mut rest) = (String::new(), s);
    while let Some(i) = rest.find('&') {
        out += &rest[..i];
        rest = &rest[i + 1..];
        let hex = rest.starts_with("#x") || rest.starts_with("#X");
        let from = if hex { 2 } else { 1 };
        let is_digit = |c: &char| if hex { c.is_ascii_hexdigit() } else { c.is_ascii_digit() };
        let digits = rest.strip_prefix('#').map_or(0, |_| rest[from..].chars().take_while(is_digit).count());
        if digits > 0 {
            if !hex && digits > 4300 {
                return Err(format!(
                    "Exceeds the limit (4300 digits) for integer string conversion: value has {digits} digits; use \
                     sys.set_int_max_str_digits() to increase the limit"
                ));
            }
            let radix = if hex { 16 } else { 10 };
            let n = rest[from..from + digits].chars().filter_map(|c| c.to_digit(radix));
            out += &html_code(n.fold(0, |n, d| (n * radix + d).min(0x110000)));
            rest = &rest[from + digits..];
            rest = rest.strip_prefix(';').unwrap_or(rest);
            continue;
        }
        let stop = |c: &char| matches!(c, '\t' | '\n' | '\x0c' | ' ' | '<' | '&' | '#' | ';');
        let mut end: usize = rest.chars().take(32).take_while(|c| !stop(c)).map(char::len_utf8).sum();
        if end > 0 && rest[end..].starts_with(';') {
            end += 1;
        }
        // самое длинное известное имя в начале; короче двух букв имён не бывает
        let known = |n: usize| rest.get(..n).and_then(|name| html_names().get(name)).map(|t| (n, t));
        match (2..=end).rev().find_map(known) {
            Some((n, text)) => {
                out += text;
                out += &rest[n..end];
            }
            None => {
                out.push('&');
                out += &rest[..end];
            }
        }
        rest = &rest[end..];
    }
    Ok(out + rest)
}

pub fn md5(data: &[u8]) -> String {
    const SHIFT: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let k: Vec<u32> = (1..=64).map(|i| ((i as f64).sin().abs() * 4_294_967_296.0) as u32).collect();
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut tail = data[data.len() / 64 * 64..].to_vec();
    tail.push(0x80);
    while tail.len() % 64 != 56 {
        tail.push(0);
    }
    tail.extend((data.len() as u64 * 8).to_le_bytes());
    for block in data.as_chunks::<64>().0.iter().chain(tail.as_chunks::<64>().0) {
        let w = |i: usize| u32::from_le_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => (b & c | !b & d, i),
                1 => (d & b | !d & c, (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), 7 * i % 16),
            };
            let x = a.wrapping_add(f).wrapping_add(k[i]).wrapping_add(w(g)).rotate_left(SHIFT[i / 16][i % 4]);
            (a, d, c, b) = (d, c, b, b.wrapping_add(x));
        }
        for (h, x) in h.iter_mut().zip([a, b, c, d]) {
            *h = h.wrapping_add(x);
        }
    }
    hex::encode(h.map(u32::to_le_bytes).concat())
}
