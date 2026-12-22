//! Контракты хаба BlackFox, которые Rust обязан повторять байт в байт (docs/MIGRATION_PLAN.md §1.4).
//!
//! Здесь нет ввода-вывода и состояния на диске: только чистые функции. Каждая сверяется с золотыми
//! векторами `hub-rs/vectors/*.json`, которые `tools/rust_vectors.py` снимает с настоящих функций
//! Python-хаба (`security_store`, `node_agent`, `enroll`, `release_sign`, `shield`, `json.dumps`).
//!
//! | Модуль | Python-источник |
//! |---|---|
//! | [`password`] | `security_store.hash_password`, `verify_password` |
//! | [`token`] | `security_store.new_token`, `token_hash` |
//! | [`sign_v1`] | `node_agent.canonical_request`, `sign_headers`, `verify_signature` |
//! | [`sign_v2`] | `node_agent.derive_k_node`, `k_dir`, `canonical_v2`, `sign_headers_v2`, `verify_signature_v2`, `resp_signature` |
//! | [`audit`] | `SecurityStore._audit_key`, `_audit_mac`, `_audit_split`, `audit`, `audit_verify` |
//! | [`enroll`] | `enroll.new_code`, `normalize`, `code_hash` |
//! | [`release`] | `release_sign.canonical`, `rsa_pkcs1_verify` (и её копия в `node_agent`) |
//! | [`shield`] | `shield.cert_pin`, `pem_to_der`, `normalise_pin`, `pin_matches`, `pretty_pin` |
//! | [`pyjson`] | `json.dumps(..., ensure_ascii=False[, indent=N])`, канонический вид с `sort_keys` |

pub mod audit;
pub mod enroll;
pub mod password;
pub mod pyjson;
pub mod release;
pub mod shield;
pub mod sign_v1;
pub mod sign_v2;
pub mod token;
pub mod util;

pub use util::{ct_eq, hmac_sha256, sha256_hex, unix_now, NonceCache, SigError, SIG_WINDOW_S};
