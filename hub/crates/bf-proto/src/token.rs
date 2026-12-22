//! Токены сессий и их ключ на диске (`security_store.new_token`, `token_hash`).

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

use crate::util::sha256_hex;

/// Длина токена сессии в байтах до кодирования.
pub const TOKEN_BYTES: usize = 32;

/// base64url без `=` — так Python пишет токен из случайных байт.
pub fn token_from_bytes(random: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(random)
}

/// Новый токен из `nbytes` случайных байт ОС.
pub fn new_token_n(nbytes: usize) -> Result<String, getrandom::Error> {
    let mut random = vec![0u8; nbytes];
    getrandom::fill(&mut random)?;
    Ok(token_from_bytes(&random))
}

/// Новый токен сессии: 32 случайных байта.
pub fn new_token() -> Result<String, getrandom::Error> {
    new_token_n(TOKEN_BYTES)
}

/// Ключ сессии в `secrets.json`: `sha256_hex(token)`. Сам токен знает только браузер.
pub fn token_hash(token: &str) -> String {
    sha256_hex(token.as_bytes())
}
