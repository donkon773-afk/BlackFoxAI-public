//! Подписанные выпуски агента (`release_sign`; Bastion Э5, ADR L5).
//!
//! Манифест подписывается в каноническом виде JSON (отсортированные ключи, без пробелов, без экранирования
//! Unicode). Подпись — RSASSA-PKCS1-v1_5 с SHA-256, открытый показатель только 65537, модуль не короче
//! 2048 бит (ключ выпуска — RSA-3072). Здесь только проверка: подписывает хаб, и это задача этапа 5.

use rsa::{BigUint, Pkcs1v15Sign, RsaPublicKey};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const KEY_BITS: usize = 3072;
pub const E: u64 = 65537;
/// Наименьшая длина модуля, с которой подпись вообще проверяется.
pub const MIN_KEY_BITS: usize = 2048;
/// Наибольшая длина модуля. У Python верхней границы нет; Rust не принимает ключи длиннее.
pub const MAX_KEY_BITS: usize = 16384;
/// Файлы выпуска и необязательный архив пакета «Инструменты».
pub const FILES: [&str; 2] = ["node_agent.py", "shield.py"];
pub const BUNDLE: &str = "hub_toolbox.zip";

/// Канонический вид манифеста — то, что подписывается и проверяется.
pub fn canonical<T: Serialize + ?Sized>(manifest: &T) -> serde_json::Result<Vec<u8>> {
    crate::pyjson::to_canonical(manifest).map(String::into_bytes)
}

/// Открытый ключ выпуска: модуль RSA. Показатель всегда 65537.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseKey {
    key: RsaPublicKey,
}

impl ReleaseKey {
    /// Ключ из модуля в hex (`release_pub.json`, поле `n`). `None` — не hex или модуль не той длины.
    pub fn from_hex(n_hex: &str) -> Option<Self> {
        let n = BigUint::parse_bytes(n_hex.as_bytes(), 16)?;
        if n.bits() < MIN_KEY_BITS {
            return None;
        }
        RsaPublicKey::new_with_max_size(n, BigUint::from(E), MAX_KEY_BITS)
            .ok()
            .map(|key| Self { key })
    }

    /// Ключ из `release_pub.json`: `{"n": "<hex>", "e": 65537, ...}`. Другой показатель — ключа нет.
    pub fn from_json(public: &Value) -> Option<Self> {
        if public.get("e")?.as_u64()? != E {
            return None;
        }
        Self::from_hex(public.get("n")?.as_str()?)
    }

    /// Длина модуля в байтах — ровно такой длины должна быть подпись.
    pub fn size(&self) -> usize {
        rsa::traits::PublicKeyParts::size(&self.key)
    }

    /// Подпись RSASSA-PKCS1-v1_5 / SHA-256 над `data` верна.
    pub fn verify(&self, data: &[u8], sig: &[u8]) -> bool {
        if sig.len() != self.size()
            || &BigUint::from_bytes_be(sig) >= rsa::traits::PublicKeyParts::n(&self.key)
        {
            return false;
        }
        self.key
            .verify(Pkcs1v15Sign::new::<Sha256>(), &Sha256::digest(data), sig)
            .is_ok()
    }

    /// Подпись манифеста (hex, как в `releases.json`) верна.
    pub fn verify_manifest(&self, manifest: &Value, sig_hex: &str) -> bool {
        if !manifest.is_object() {
            return false;
        }
        let (Ok(canon), Ok(sig)) = (canonical(manifest), hex::decode(sig_hex)) else {
            return false;
        };
        self.verify(&canon, &sig)
    }
}

/// `release_sign.rsa_pkcs1_verify(n, data, sig)`: модуль задан hex-строкой.
pub fn rsa_pkcs1_verify(n_hex: &str, data: &[u8], sig: &[u8]) -> bool {
    ReleaseKey::from_hex(n_hex).is_some_and(|key| key.verify(data, sig))
}
