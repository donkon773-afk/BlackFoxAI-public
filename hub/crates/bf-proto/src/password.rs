//! Пароли: PBKDF2-HMAC-SHA256 (`security_store.hash_password`, `verify_password`).

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;

use crate::util::{ct_eq, py_b64decode, py_int};

pub const PBKDF2_ITERATIONS: u32 = 240_000;
pub const SALT_BYTES: usize = 16;
pub const ALGO: &str = "pbkdf2_sha256";

/// Запись пароля в `secrets.json`. Порядок полей — как у Python.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordRecord {
    pub algo: String,
    pub iterations: u32,
    pub salt: String,
    pub hash: String,
    pub set_at: String,
}

fn derive(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut out);
    out
}

/// Запись пароля с заданной солью и временем. `set_at` — местное время `ГГГГ-ММ-ДДTЧЧ:ММ:СС`.
pub fn hash_password_with(
    password: &str,
    iterations: u32,
    salt: &[u8],
    set_at: &str,
) -> PasswordRecord {
    assert!(
        iterations > 0,
        "PBKDF2: число итераций должно быть положительным"
    );
    PasswordRecord {
        algo: ALGO.to_owned(),
        iterations,
        salt: STANDARD.encode(salt),
        hash: STANDARD.encode(derive(password, salt, iterations)),
        set_at: set_at.to_owned(),
    }
}

/// Запись пароля со случайной солью 16 байт и 240 000 итераций.
pub fn hash_password(password: &str, set_at: &str) -> Result<PasswordRecord, getrandom::Error> {
    let mut salt = [0u8; SALT_BYTES];
    getrandom::fill(&mut salt)?;
    Ok(hash_password_with(
        password,
        PBKDF2_ITERATIONS,
        &salt,
        set_at,
    ))
}

/// Проверка пароля по записи из файла. Число итераций берётся из самой записи. Запись принимается
/// как произвольный JSON: Python читает её без схемы, и любое отклонение формы — это «пароль не подошёл».
pub fn verify_password(password: &str, record: &Value) -> bool {
    if password.is_empty() {
        return false;
    }
    let Some(record) = record.as_object() else {
        return false;
    };
    let (Some(salt), Some(expected)) =
        (field_b64(record.get("salt")), field_b64(record.get("hash")))
    else {
        return false;
    };
    let Some(iterations) = record.get("iterations").and_then(iterations) else {
        return false;
    };
    ct_eq(&derive(password, &salt, iterations), &expected)
}

fn field_b64(value: Option<&Value>) -> Option<Vec<u8>> {
    py_b64decode(value?.as_str()?)
}

/// `int(record["iterations"])`: число, дробное число (отбрасывается дробная часть), строка, bool.
fn iterations(value: &Value) -> Option<u32> {
    let n = match value {
        Value::Number(n) => match n.as_i64() {
            Some(i) => i,
            None => {
                let f = n.as_f64()?.trunc();
                if !(1.0..=f64::from(u32::MAX)).contains(&f) {
                    return None;
                }
                f as i64
            }
        },
        Value::String(s) => py_int(s)?,
        Value::Bool(b) => i64::from(*b),
        _ => return None,
    };
    u32::try_from(n).ok().filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_record_verifies() {
        let record = hash_password("пароль", "2026-12-11T10:00:00").unwrap();
        assert_eq!(record.iterations, PBKDF2_ITERATIONS);
        assert_eq!(STANDARD.decode(&record.salt).unwrap().len(), SALT_BYTES);
        let value = serde_json::to_value(&record).unwrap();
        assert!(verify_password("пароль", &value));
        assert!(!verify_password("пароль ", &value));
    }
}
