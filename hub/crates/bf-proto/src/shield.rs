//! Контур Shield: отпечаток сертификата и постоянные протокола (`shield.py`).
//!
//! Отпечаток (пин) — SHA-256 от DER сертификата, 64 знака hex в верхнем регистре. Человек может ввести
//! его с любыми разделителями и не целиком: годится начало не короче 20 знаков (80 бит).
//! Разбор самого сертификата (CN собеседника) — задача этапа 3, здесь его нет.

use sha2::{Digest, Sha256};

use crate::util::{ct_eq, is_py_space, py_b64decode};

/// Кадр контура: 5 байт перед TLS-рукопожатием, чтобы TLS-сканеры не подменяли сертификат.
pub const MAGIC: &[u8] = b"BFX1\n";
/// CN сертификата хаба.
pub const HUB_IDENTITY: &str = "hub";
/// CN сертификата узла: `node:<ключ узла>`.
pub const NODE_PREFIX: &str = "node:";
/// Наименьшая длина отпечатка при ручном вводе, знаков hex.
pub const PIN_MIN_HEX: usize = 20;
pub const PIN_HEX: usize = 64;

const PEM_HEADER: &str = "-----BEGIN CERTIFICATE-----";
const PEM_FOOTER: &str = "-----END CERTIFICATE-----";

/// CN сертификата узла.
pub fn node_identity(node_key: &str) -> String {
    format!("{NODE_PREFIX}{node_key}")
}

/// Ключ узла из CN его сертификата; `None` — это не сертификат узла.
pub fn node_key_of(identity: &str) -> Option<&str> {
    identity.strip_prefix(NODE_PREFIX)
}

/// PEM одного сертификата → DER (`ssl.PEM_cert_to_DER_cert`). Пробелы по краям отбрасываются; текст должен
/// начинаться строкой BEGIN CERTIFICATE и кончаться строкой END CERTIFICATE; внутри — только ASCII.
pub fn pem_to_der(pem: &str) -> Option<Vec<u8>> {
    let pem = pem.trim_matches(is_py_space);
    if !pem.starts_with(PEM_HEADER) || !pem.ends_with(PEM_FOOTER) {
        return None;
    }
    py_b64decode(pem.get(PEM_HEADER.len()..pem.len() - PEM_FOOTER.len())?)
}

/// Отпечаток сертификата в DER.
pub fn cert_pin_der(der: &[u8]) -> String {
    hex::encode_upper(Sha256::digest(der))
}

/// Отпечаток сертификата в PEM. `None` — текст не разбирается как PEM-сертификат.
pub fn cert_pin_pem(pem: &str) -> Option<String> {
    pem_to_der(pem).map(|der| cert_pin_der(&der))
}

/// Отпечаток сертификата, заданного байтами (`shield.cert_pin` для `bytes`): начинается с `-----` — это PEM,
/// иначе байты считаются DER как есть.
pub fn cert_pin(pem_or_der: &[u8]) -> Option<String> {
    if !pem_or_der.starts_with(b"-----") {
        return Some(cert_pin_der(pem_or_der));
    }
    if !pem_or_der.is_ascii() {
        return None;
    }
    cert_pin_pem(std::str::from_utf8(pem_or_der).ok()?)
}

/// Отпечаток из ввода человека: hex с любыми разделителями → hex в верхнем регистре; `None` — короче
/// 20 знаков или длиннее 64.
pub fn normalise_pin(value: &str) -> Option<String> {
    let pin: String = value
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (PIN_MIN_HEX..=PIN_HEX).contains(&pin.len()).then_some(pin)
}

/// Ожидаемый отпечаток (полный или его начало не короче 20 знаков) совпадает с настоящим. `actual` должен
/// быть полным. Сравнение за постоянное время.
pub fn pin_matches(expected: &str, actual: &str) -> bool {
    match (normalise_pin(expected), normalise_pin(actual)) {
        (Some(e), Some(a)) if a.len() == PIN_HEX => ct_eq(e.as_bytes(), &a.as_bytes()[..e.len()]),
        _ => false,
    }
}

/// Отпечаток для показа человеку: группы по 4 знака через дефис. `groups` — сколько первых групп
/// показать (`None` или 0 — все).
pub fn pretty_pin(pin: &str, groups: Option<usize>) -> String {
    let pin = normalise_pin(pin).unwrap_or_default();
    let shown = match groups {
        Some(n) if n > 0 => &pin[..pin.len().min(n * 4)],
        _ => &pin[..],
    };
    shown
        .as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).expect("hex — ASCII"))
        .collect::<Vec<_>>()
        .join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_identity_round_trip() {
        assert_eq!(node_identity("pc_3070"), "node:pc_3070");
        assert_eq!(node_key_of("node:pc_3070"), Some("pc_3070"));
        assert_eq!(node_key_of(HUB_IDENTITY), None);
    }

    #[test]
    fn several_certificates_in_one_pem_are_rejected() {
        // Python посчитал бы отпечаток от мусора, причём разного в 3.12 и 3.13; Rust отказывает.
        let one = "-----BEGIN CERTIFICATE-----\nZm9vYg==\n-----END CERTIFICATE-----\n";
        assert_eq!(pem_to_der(one).as_deref(), Some(&b"foob"[..]));
        assert_eq!(pem_to_der(&format!("{one}{one}")), None);
        assert_eq!(cert_pin(format!("{one}{one}").as_bytes()), None);
    }
}
