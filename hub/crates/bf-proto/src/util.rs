use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Окно метки времени подписи, с (`node_agent.SIG_WINDOW_S`). Nonce помнятся два окна.
pub const SIG_WINDOW_S: f64 = 600.0;

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC принимает ключ любой длины");
    mac.update(msg);
    mac.finalize().into_bytes().into()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Сравнение за постоянное время (`hmac.compare_digest`). Разная длина — сразу «не равно».
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

/// Текущее время Unix, с (`time.time()`).
pub fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Пробельный знак по правилам `str.strip()` Python: пробелы Unicode и разделители `\x1c`–`\x1f`.
pub fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `int(str)` Python для десятичной записи: пробелы по краям, знак, `_` между цифрами.
/// Цифры только ASCII; число вне `i64` считается нечисловым (Python принял бы и его — Rust строже).
pub(crate) fn py_int(text: &str) -> Option<i64> {
    let text = text.trim_matches(is_py_space);
    let (negative, digits) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let mut value: i64 = 0;
    let mut prev_digit = false;
    for b in digits.bytes() {
        match b {
            b'0'..=b'9' => {
                let d = i64::from(b - b'0');
                value = value.checked_mul(10)?;
                value = if negative {
                    value.checked_sub(d)?
                } else {
                    value.checked_add(d)?
                };
                prev_digit = true;
            }
            b'_' if prev_digit => prev_digit = false,
            _ => return None,
        }
    }
    prev_digit.then_some(value)
}

/// `base64.b64decode(str)` Python без `validate`: знаки вне алфавита пропускаются, дополнение `=`
/// обязательно. Строка не из ASCII — ошибка.
///
/// Данные после полного дополнения (`"Zm9vYg==Zm9v"`) — отказ. Python здесь зависит от версии: до 3.12
/// хвост молча отбрасывается, с 3.13 разбирается дальше и даёт другие байты. Хаб таких строк не пишет,
/// поэтому Rust их не принимает вовсе.
pub(crate) fn py_b64decode(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii() {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut quad_pos, mut pads, mut left) = (0u8, 0u8, 0u8);
    let mut padded = false;
    for byte in text.bytes() {
        if byte == b'=' {
            if quad_pos >= 2 {
                pads += 1;
                padded = padded || quad_pos + pads >= 4;
            }
            continue;
        }
        let v = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        if padded {
            return None;
        }
        pads = 0;
        match quad_pos {
            0 => left = v,
            1 => {
                out.push((left << 2) | (v >> 4));
                left = v & 0x0f;
            }
            2 => {
                out.push((left << 4) | (v >> 2));
                left = v & 0x03;
            }
            _ => out.push((left << 6) | v),
        }
        quad_pos = (quad_pos + 1) % 4;
    }
    (quad_pos == 0 || padded).then_some(out)
}

/// Отказ проверки подписи. Текст (`Display`) совпадает с причиной, которую возвращает Python.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SigError {
    #[error("нет подписи")]
    Missing,
    #[error("нет подписи v2")]
    MissingV2,
    #[error("некорректная метка времени")]
    BadTimestamp,
    #[error("некорректные версия ключа или метка времени")]
    BadKverOrTimestamp,
    #[error("запрос подписан для другого узла")]
    OtherNode,
    #[error("версия ключа {0} не действует")]
    KeyVersionInactive(i64),
    #[error("метка времени устарела на {0} с (проверьте часы)")]
    Stale(i64),
    #[error("некорректный nonce")]
    BadNonce,
    #[error("подпись не совпадает")]
    Mismatch,
    #[error("повтор запроса (nonce уже использован)")]
    Replay,
}

/// Кэш использованных nonce (в Python — `_nonce_seen`, общий для подписей v1 и v2). Только память:
/// запись nonce на диск (агент узла) сюда не входит.
#[derive(Debug, Default)]
pub struct NonceCache {
    seen: HashMap<String, f64>,
}

impl NonceCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Запомнить nonce. `mono` — монотонное время, с. Записи старше двух окон забываются.
    /// `false` — такой nonce уже был (повтор запроса).
    pub fn remember(&mut self, nonce: &str, mono: f64) -> bool {
        self.seen
            .retain(|_, seen| mono - *seen <= SIG_WINDOW_S * 2.0);
        if self.seen.contains_key(nonce) {
            return false;
        }
        self.seen.insert(nonce.to_owned(), mono);
        true
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

/// Проверка метки времени: `drift = abs(now - ts)`, отказ при `drift > окна`.
pub(crate) fn check_drift(now: f64, ts: i64) -> Result<(), SigError> {
    let drift = (now - ts as f64).abs();
    if drift > SIG_WINDOW_S {
        return Err(SigError::Stale(drift as i64));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64_like_python() {
        assert_eq!(py_b64decode("").as_deref(), Some(&b""[..]));
        assert_eq!(py_b64decode("Zm9vYg==").as_deref(), Some(&b"foob"[..]));
        assert_eq!(py_b64decode("Zm9v\nYg==\n").as_deref(), Some(&b"foob"[..]));
        assert_eq!(py_b64decode("Zm9vYmE=").as_deref(), Some(&b"fooba"[..]));
        assert_eq!(py_b64decode("Zm9vYg===\n").as_deref(), Some(&b"foob"[..]));
        assert_eq!(py_b64decode("Zm9v=Yg==").as_deref(), Some(&b"foob"[..]));
        assert_eq!(py_b64decode("Zm9vYg=x=").as_deref(), Some(&b"foob\x0c"[..]));
        for after_padding in ["Zm9vYg==Zm9v", "Zm9vYg==Zm9vYg==", "Zm9vYmE=Z", "Zm==9v"] {
            assert_eq!(
                py_b64decode(after_padding),
                None,
                "{after_padding}: данные после дополнения"
            );
        }
        assert_eq!(
            py_b64decode("Zm9vYh==").as_deref(),
            Some(&b"foob"[..]),
            "лишние биты последнего знака не проверяются"
        );
        assert_eq!(py_b64decode("Zm9vYg"), None);
        assert_eq!(py_b64decode("Zm9vYg="), None);
        assert_eq!(py_b64decode("Z"), None);
        assert_eq!(py_b64decode("Zm9vёё"), None);
    }

    #[test]
    fn py_int_like_python() {
        assert_eq!(py_int("1797000000"), Some(1_797_000_000));
        assert_eq!(py_int(" 1000\n"), Some(1000));
        assert_eq!(py_int("+7"), Some(7));
        assert_eq!(py_int("-7"), Some(-7));
        assert_eq!(py_int("002"), Some(2));
        assert_eq!(py_int("1_000"), Some(1000));
        assert_eq!(py_int("-9223372036854775808"), Some(i64::MIN));
        for bad in [
            "",
            " ",
            "+",
            "1000.0",
            "1__0",
            "_1",
            "1_",
            "0x10",
            "1 0",
            "два",
            "9223372036854775808",
        ] {
            assert_eq!(py_int(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn nonce_cache_forgets_after_two_windows() {
        let mut cache = NonceCache::new();
        assert!(cache.remember("a", 0.0));
        assert!(!cache.remember("a", 1200.0));
        assert!(cache.remember("b", 1200.5));
        assert_eq!(cache.len(), 1, "«a» старше двух окон и забыт");
        assert!(cache.remember("a", 1201.0));
    }
}
