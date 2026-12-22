//! Коды зачисления узлов `BFX-XXXX-XXXX-XXXX` (`enroll.new_code`, `normalize`, `code_hash`).
//!
//! 12 знаков алфавита Crockford base32 (без I, L, O, U) — 60 бит. В `enroll_codes.json` лежит не код,
//! а `sha256("bfx-enroll/" + нормализованный код)`.

use crate::util::sha256_hex;

pub const ALPHABET: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
pub const PREFIX: &str = "BFX";
pub const CODE_CHARS: usize = 12;

/// Код из 12 случайных байт: от каждого берутся младшие 5 бит (алфавит — ровно 32 знака, перекоса нет).
pub fn code_from_bytes(random: &[u8; CODE_CHARS]) -> String {
    let body: Vec<u8> = random
        .iter()
        .map(|b| ALPHABET.as_bytes()[usize::from(b & 31)])
        .collect();
    let body = std::str::from_utf8(&body).expect("алфавит — ASCII");
    format!("{PREFIX}-{}-{}-{}", &body[..4], &body[4..8], &body[8..])
}

/// Новый код зачисления из случайных байт ОС.
pub fn new_code() -> Result<String, getrandom::Error> {
    let mut random = [0u8; CODE_CHARS];
    getrandom::fill(&mut random)?;
    Ok(code_from_bytes(&random))
}

/// Код в канонический вид: 12 знаков без префикса и дефисов, либо `None`. Прощает регистр, пробелы,
/// разделители и похожие буквы (O → 0, I и L → 1): код диктуют голосом и набирают с телефона.
pub fn normalize(code: &str) -> Option<String> {
    let raw: String = code
        .to_uppercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    let raw = raw.strip_prefix(PREFIX).unwrap_or(&raw);
    let raw: String = raw
        .chars()
        .map(|c| match c {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        })
        .collect();
    (raw.len() == CODE_CHARS && raw.chars().all(|c| ALPHABET.contains(c))).then_some(raw)
}

/// Хэш кода для хранения и поиска, либо `None` для кода неверной формы.
pub fn code_hash(code: &str) -> Option<String> {
    normalize(code).map(|norm| sha256_hex(format!("bfx-enroll/{norm}").as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_code_has_the_documented_shape() {
        for _ in 0..200 {
            let code = new_code().unwrap();
            let groups: Vec<&str> = code.split('-').collect();
            assert_eq!(groups.len(), 4, "{code}");
            assert_eq!(groups[0], PREFIX);
            assert!(
                groups[1..]
                    .iter()
                    .all(|g| g.len() == 4 && g.chars().all(|c| ALPHABET.contains(c))),
                "{code}"
            );
            assert_eq!(
                normalize(&code).as_deref(),
                Some(code.replace("BFX-", "").replace('-', "").as_str())
            );
        }
    }

    #[test]
    fn every_alphabet_symbol_is_reachable() {
        let mut random = [0u8; CODE_CHARS];
        let mut seen = String::new();
        for start in (0u8..36).step_by(12) {
            random
                .iter_mut()
                .enumerate()
                .for_each(|(i, b)| *b = (start + i as u8) | 0xe0);
            seen.push_str(&normalize(&code_from_bytes(&random)).unwrap());
        }
        assert!(ALPHABET.chars().all(|c| seen.contains(c)));
    }
}
