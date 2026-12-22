//! Подпись команд узлам v1: общий секрет кластера (`node_agent.canonical_request`, `sign_headers`,
//! `verify_signature`). Ключ HMAC — UTF-8 **строки** секрета; путь входит в подпись без query.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

use crate::util::{
    check_drift, ct_eq, hmac_sha256, py_int, sha256_hex, unix_now, NonceCache, SigError,
};

pub const HEADER_TS: &str = "X-BF-Ts";
pub const HEADER_NONCE: &str = "X-BF-Nonce";
pub const HEADER_SIG: &str = "X-BF-Sig";
/// Случайных байт в nonce v1 (в заголовке — 16 знаков base64url).
pub const NONCE_BYTES: usize = 12;

/// Заголовки подписи v1. Пустая строка — заголовка нет.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    pub ts: String,
    pub nonce: String,
    pub sig: String,
}

/// `METHOD\nPATH\nTS\nNONCE\nsha256(body)`.
pub fn canonical_request(method: &str, path: &str, body: &[u8], ts: &str, nonce: &str) -> Vec<u8> {
    [
        method.to_uppercase().as_str(),
        path,
        ts,
        nonce,
        sha256_hex(body).as_str(),
    ]
    .join("\n")
    .into_bytes()
}

pub fn signature(
    secret: &str,
    method: &str,
    path: &str,
    body: &[u8],
    ts: &str,
    nonce: &str,
) -> String {
    hex::encode(hmac_sha256(
        secret.as_bytes(),
        &canonical_request(method, path, body, ts, nonce),
    ))
}

/// Подпись с заданными временем и случайными байтами nonce.
pub fn sign_headers_with(
    secret: &str,
    method: &str,
    path: &str,
    body: &[u8],
    ts: i64,
    random: &[u8],
) -> Headers {
    let (ts, nonce) = (ts.to_string(), URL_SAFE_NO_PAD.encode(random));
    let sig = signature(secret, method, path, body, &ts, &nonce);
    Headers { ts, nonce, sig }
}

/// Подпись запроса: текущее время и 12 случайных байт ОС.
pub fn sign_headers(
    secret: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<Headers, getrandom::Error> {
    let mut random = [0u8; NONCE_BYTES];
    getrandom::fill(&mut random)?;
    Ok(sign_headers_with(
        secret,
        method,
        path,
        body,
        unix_now() as i64,
        &random,
    ))
}

/// Проверка подписи v1. `now` — время Unix, с. `nonces` — кэш повторов и монотонное время; `None` — без
/// защиты от повтора. Порядок отказов — как в Python: наличие, метка времени, окно, подпись, повтор.
pub fn verify_signature(
    secret: &str,
    method: &str,
    path: &str,
    body: &[u8],
    headers: &Headers,
    now: f64,
    nonces: Option<(&mut NonceCache, f64)>,
) -> Result<(), SigError> {
    if headers.ts.is_empty() || headers.nonce.is_empty() || headers.sig.is_empty() {
        return Err(SigError::Missing);
    }
    let ts = py_int(&headers.ts).ok_or(SigError::BadTimestamp)?;
    check_drift(now, ts)?;
    let expect = signature(secret, method, path, body, &headers.ts, &headers.nonce);
    if !ct_eq(expect.as_bytes(), headers.sig.as_bytes()) {
        return Err(SigError::Mismatch);
    }
    if let Some((cache, mono)) = nonces {
        if !cache.remember(&headers.nonce, mono) {
            return Err(SigError::Replay);
        }
    }
    Ok(())
}
