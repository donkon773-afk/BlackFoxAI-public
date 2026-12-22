//! Сверка bf-proto с золотыми векторами `hub-rs/vectors/*.json`.
//!
//! Векторы снимает `tools/rust_vectors.py` с настоящих функций Python-хаба. Тест падает на первом же
//! расхождении в байте. Обновить векторы: `python tools/rust_vectors.py` из корня репозитория.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use bf_proto::{
    audit, enroll, password, pyjson, release, shield, sign_v1, sign_v2, token, NonceCache,
};
use serde_json::Value;

fn vectors(name: &str) -> Value {
    let path = format!("{}/../../vectors/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn list<'a>(v: &'a Value, key: &str) -> &'a Vec<Value> {
    v[key]
        .as_array()
        .unwrap_or_else(|| panic!("в векторах нет списка {key}"))
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key]
        .as_str()
        .unwrap_or_else(|| panic!("в векторе нет строки {key}: {v}"))
}

fn int(v: &Value, key: &str) -> i64 {
    v[key]
        .as_i64()
        .unwrap_or_else(|| panic!("в векторе нет целого {key}: {v}"))
}

fn unhex(v: &Value, key: &str) -> Vec<u8> {
    hex::decode(text(v, key)).unwrap()
}

fn unb64(v: &Value, key: &str) -> Vec<u8> {
    STANDARD.decode(text(v, key)).unwrap()
}

fn header(v: &Value, name: &str) -> String {
    v["headers"][name].as_str().unwrap_or("").to_owned()
}

/// Итог проверки подписи в виде Python: `(ok, reason)`.
fn outcome(result: Result<(), bf_proto::SigError>) -> (bool, String) {
    match result {
        Ok(()) => (true, String::new()),
        Err(e) => (false, e.to_string()),
    }
}

#[test]
fn passwords_hash() {
    let v = vectors("passwords");
    assert_eq!(v["pbkdf2_iterations"], password::PBKDF2_ITERATIONS);
    for case in list(&v, "hash") {
        let record = password::hash_password_with(
            text(case, "password"),
            int(case, "iterations") as u32,
            &unhex(case, "salt_hex"),
            text(&case["record"], "set_at"),
        );
        assert_eq!(
            serde_json::to_value(&record).unwrap(),
            case["record"],
            "{case}"
        );
        // и текст записи в файле — с тем же порядком ключей, что у Python
        assert_eq!(
            pyjson::to_string(&record).unwrap(),
            pyjson::to_string(&case["record"]).unwrap()
        );
    }
}

#[test]
fn passwords_verify() {
    let v = vectors("passwords");
    for case in list(&v, "verify") {
        let ok = password::verify_password(text(case, "password"), &case["record"]);
        assert_eq!(ok, case["ok"].as_bool().unwrap(), "{}", text(case, "name"));
    }
}

#[test]
fn tokens() {
    let v = vectors("tokens");
    for case in list(&v, "new_token") {
        assert_eq!(
            token::token_from_bytes(&unhex(case, "random_hex")),
            text(case, "token")
        );
    }
    for case in list(&v, "token_hash") {
        assert_eq!(token::token_hash(text(case, "token")), text(case, "hash"));
    }
    let fresh = token::new_token().unwrap();
    assert_eq!(fresh.len(), 43, "32 байта в base64url без «=»");
    assert!(fresh
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    assert_ne!(fresh, token::new_token().unwrap());
}

#[test]
fn sign_v1_canonical_and_headers() {
    let v = vectors("sign_v1");
    for case in list(&v, "canonical") {
        let got = sign_v1::canonical_request(
            text(case, "method"),
            text(case, "path"),
            &unb64(case, "body_b64"),
            text(case, "ts"),
            text(case, "nonce"),
        );
        assert_eq!(String::from_utf8(got).unwrap(), text(case, "canonical"));
    }
    for case in list(&v, "sign_headers") {
        let (ts, nonce) = (header(case, "X-BF-Ts"), header(case, "X-BF-Nonce"));
        assert_eq!(ts, (case["now"].as_f64().unwrap() as i64).to_string());
        let sig = sign_v1::signature(
            text(case, "secret"),
            text(case, "method"),
            text(case, "path"),
            &unb64(case, "body_b64"),
            &ts,
            &nonce,
        );
        assert_eq!(sig, header(case, "X-BF-Sig"), "{case}");
    }
}

#[test]
fn sign_v1_verify() {
    let v = vectors("sign_v1");
    assert_eq!(v["window_s"].as_f64().unwrap(), bf_proto::SIG_WINDOW_S);
    let (now, body) = (v["now"].as_f64().unwrap(), unb64(&v, "body_b64"));
    let mut cache = NonceCache::new();
    for case in list(&v, "verify") {
        let headers = sign_v1::Headers {
            ts: header(case, "X-BF-Ts"),
            nonce: header(case, "X-BF-Nonce"),
            sig: header(case, "X-BF-Sig"),
        };
        let method = if text(case, "name") == "метод в другом регистре" {
            "post"
        } else {
            text(&v, "method")
        };
        let got = outcome(sign_v1::verify_signature(
            text(&v, "secret"),
            method,
            text(&v, "path"),
            &body,
            &headers,
            now,
            Some((&mut cache, 0.0)),
        ));
        assert_eq!(
            got,
            (
                case["ok"].as_bool().unwrap(),
                text(case, "reason").to_owned()
            ),
            "{}",
            text(case, "name")
        );
    }
}

#[test]
fn sign_v1_fresh_headers_verify() {
    let headers = sign_v1::sign_headers("секрет", "POST", "/control", b"{}").unwrap();
    assert_eq!(headers.nonce.len(), 16);
    let check = sign_v1::verify_signature(
        "секрет",
        "post",
        "/control",
        b"{}",
        &headers,
        bf_proto::unix_now(),
        None,
    );
    assert_eq!(check, Ok(()));
}

fn direction(v: &Value) -> sign_v2::Direction {
    match text(v, "direction") {
        "h2n" => sign_v2::Direction::H2n,
        "n2h" => sign_v2::Direction::N2h,
        other => panic!("направление {other}"),
    }
}

#[test]
fn sign_v2_keys_and_canonical() {
    let v = vectors("sign_v2");
    for case in list(&v, "derive") {
        let k_node = sign_v2::derive_k_node(
            &unhex(case, "master_hex"),
            text(case, "node_id"),
            int(case, "kver"),
        );
        assert_eq!(hex::encode(k_node), text(case, "k_node_hex"), "{case}");
        assert_eq!(
            hex::encode(sign_v2::k_dir(&k_node, sign_v2::Direction::H2n)),
            text(case, "k_h2n_hex")
        );
        assert_eq!(
            hex::encode(sign_v2::k_dir(&k_node, sign_v2::Direction::N2h)),
            text(case, "k_n2h_hex")
        );
    }
    for case in list(&v, "canonical") {
        let got = sign_v2::canonical_v2(
            direction(case),
            text(case, "node_id"),
            int(case, "kver"),
            text(case, "method"),
            text(case, "target"),
            text(case, "ts"),
            text(case, "nonce"),
            &unb64(case, "body_b64"),
        );
        let got = String::from_utf8(got).unwrap();
        assert_eq!(got, text(case, "canonical"));
        assert_eq!(
            got.split('\n').count(),
            9,
            "каноническая строка BFX2 — девять строк"
        );
    }
}

#[test]
fn sign_v2_headers() {
    let v = vectors("sign_v2");
    for case in list(&v, "sign_headers") {
        let (ts, nonce) = (header(case, "X-BF-Ts"), header(case, "X-BF-Nonce"));
        if !text(case, "random_hex").is_empty() {
            let random: [u8; 16] = unhex(case, "random_hex").try_into().unwrap();
            assert_eq!(sign_v2::nonce_from_bytes(&random), nonce);
            assert_eq!(ts, (case["now"].as_f64().unwrap() as i64).to_string());
        }
        let got = sign_v2::sign_headers_with(
            &unhex(case, "k_node_hex"),
            text(case, "node_id"),
            int(case, "kver"),
            text(case, "method"),
            text(case, "target"),
            &unb64(case, "body_b64"),
            direction(case),
            &ts,
            &nonce,
        );
        let want = sign_v2::Headers {
            node: header(case, sign_v2::HEADER_NODE),
            kver: header(case, sign_v2::HEADER_KVER),
            ts,
            nonce,
            sig: header(case, sign_v2::HEADER_SIG),
        };
        assert_eq!(got, want, "{case}");
    }
}

#[test]
fn sign_v2_verify() {
    let v = vectors("sign_v2");
    let (now, body) = (v["now"].as_f64().unwrap(), unb64(&v, "body_b64"));
    let mut cache = NonceCache::new();
    for case in list(&v, "verify") {
        let creds = case["creds"].as_object().map(|c| {
            let c = Value::Object(c.clone());
            sign_v2::NodeCreds {
                node_id: text(&c, "node_id").to_owned(),
                kver: int(&c, "kver"),
                k_node: unhex(&c, "k_node_hex"),
                prev: c["k_node_prev_hex"].as_str().map(|k| sign_v2::PrevKey {
                    kver: int(&c, "kver_prev"),
                    k_node: hex::decode(k).unwrap(),
                    until: c["prev_until"].as_f64().unwrap(),
                }),
            }
        });
        let headers = sign_v2::Headers {
            node: header(case, sign_v2::HEADER_NODE),
            kver: header(case, sign_v2::HEADER_KVER),
            ts: header(case, sign_v2::HEADER_TS),
            nonce: header(case, sign_v2::HEADER_NONCE),
            sig: header(case, sign_v2::HEADER_SIG),
        };
        let nonces = case["remember"]
            .as_bool()
            .unwrap()
            .then_some((&mut cache, 0.0));
        let got = outcome(sign_v2::verify_signature(
            creds.as_ref(),
            text(&v, "method"),
            text(&v, "target"),
            &body,
            &headers,
            direction(case),
            now,
            nonces,
        ));
        assert_eq!(
            got,
            (
                case["ok"].as_bool().unwrap(),
                text(case, "reason").to_owned()
            ),
            "{}",
            text(case, "name")
        );
    }
}

#[test]
fn resp_v2() {
    let v = vectors("resp_v2");
    for case in list(&v, "cases") {
        let body = case["body_b64"]
            .as_str()
            .map(|b| STANDARD.decode(b).unwrap());
        let (k_node, status) = (unhex(case, "k_node_hex"), int(case, "status") as u16);
        let got = sign_v2::resp_signature(&k_node, text(case, "nonce"), status, body.as_deref());
        assert_eq!(got, text(case, "signature"), "{case}");
        assert!(sign_v2::verify_resp_signature(
            &k_node,
            text(case, "nonce"),
            status,
            body.as_deref(),
            &got
        ));
        assert!(!sign_v2::verify_resp_signature(
            &k_node,
            text(case, "nonce"),
            status + 1,
            body.as_deref(),
            &got
        ));
    }
}

#[test]
fn audit_entries_and_log_bytes() {
    let v = vectors("audit");
    assert_eq!(text(&v, "mac_sep"), audit::MAC_SEP);
    assert_eq!(v["max_bytes"], audit::MAX_BYTES);
    assert_eq!(v["keep"], audit::KEEP);
    let key = audit::audit_key(&unhex(&v, "master_hex"));
    assert_eq!(hex::encode(key), text(&v, "audit_key_hex"));

    let (mut prev, mut log) = (String::new(), String::new());
    for case in list(&v, "entries") {
        assert_eq!(prev, text(case, "prev"));
        let limit = int(case, "limit") as usize;
        let body = audit::body(
            text(case, "ts"),
            text(case, "event"),
            text(case, "ip"),
            text(case, "role"),
            text(case, "detail"),
            limit,
        );
        assert_eq!(body, text(case, "body"), "{}", text(case, "event"));
        let mac = audit::mac(&key, &prev, &body);
        assert_eq!(mac, text(case, "mac"), "{}", text(case, "event"));
        let (line, entry_mac) = audit::entry(
            &key,
            &prev,
            text(case, "ts"),
            text(case, "event"),
            text(case, "ip"),
            text(case, "role"),
            text(case, "detail"),
            limit,
        );
        assert_eq!(line, text(case, "line"));
        assert_eq!(entry_mac, mac);
        log.push_str(&line);
        log.push('\n');
        prev = mac;
    }
    // журнал, собранный Rust, совпадает с файлом, который записал Python, до байта
    assert_eq!(log.into_bytes(), unb64(&v, "log_lf_b64"));
}

#[test]
fn audit_split() {
    let v = vectors("audit");
    for case in list(&v, "split") {
        let (body, mac) = audit::split(text(case, "line"));
        assert_eq!(body, text(case, "body"), "{case}");
        assert_eq!(mac, case["mac"].as_str(), "{case}");
    }
}

#[test]
fn audit_verify() {
    let v = vectors("audit");
    let key = unhex(&v, "audit_key_hex");
    for case in list(&v, "verify") {
        let files: Vec<(String, Vec<u8>)> = list(case, "files")
            .iter()
            .map(|f| (text(f, "name").to_owned(), unb64(f, "bytes_b64")))
            .collect();
        let parts: Vec<audit::Part> = files
            .iter()
            .map(|(name, bytes)| audit::Part {
                name,
                bytes,
                current: name == "security.log",
            })
            .collect();
        let report = audit::verify(&key, &parts, 20);
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            case["result"],
            "{}",
            text(case, "name")
        );
    }
}

#[test]
fn pyjson_matches_json_dumps() {
    let v = vectors("pyjson");
    for case in list(&v, "cases") {
        let value = &case["value"];
        assert_eq!(
            pyjson::to_string(value).unwrap(),
            text(case, "default"),
            "{value}"
        );
        assert_eq!(
            pyjson::to_string_indent(value, 2).unwrap(),
            text(case, "indent2"),
            "{value}"
        );
        assert_eq!(
            pyjson::to_string_indent(value, 1).unwrap(),
            text(case, "indent1"),
            "{value}"
        );
    }
}

#[test]
fn enroll_codes() {
    let v = vectors("enroll_codes");
    assert_eq!(text(&v, "alphabet"), enroll::ALPHABET);
    assert_eq!(text(&v, "prefix"), enroll::PREFIX);
    assert_eq!(v["code_chars"], enroll::CODE_CHARS);
    for case in list(&v, "cases") {
        let code = text(case, "code");
        // Python возвращает "" для кода неверной формы, Rust — None
        assert_eq!(
            enroll::normalize(code).unwrap_or_default(),
            text(case, "norm"),
            "{code:?}"
        );
        assert_eq!(
            enroll::code_hash(code).unwrap_or_default(),
            text(case, "hash"),
            "{code:?}"
        );
    }
}

#[test]
fn release_canonical_json() {
    let v = vectors("release");
    assert_eq!(v["key_bits"], release::KEY_BITS);
    assert_eq!(v["e"], release::E);
    assert_eq!(v["files"], serde_json::json!(release::FILES));
    assert_eq!(text(&v, "bundle"), release::BUNDLE);
    for case in list(&v, "canonical") {
        let got = String::from_utf8(release::canonical(&case["manifest"]).unwrap()).unwrap();
        assert_eq!(got, text(case, "canonical"));
        assert_eq!(pyjson::to_canonical(&case["manifest"]).unwrap(), got);
    }
}

#[test]
fn release_signature_verify() {
    let v = vectors("release");
    for case in list(&v, "verify") {
        let (name, want) = (text(case, "name"), case["ok"].as_bool().unwrap());
        assert_eq!(
            case["ok_agent"], case["ok"],
            "{name}: копия проверки в node_agent расходится с release_sign"
        );
        let got = release::rsa_pkcs1_verify(
            text(case, "n_hex"),
            &unb64(case, "data_b64"),
            &unhex(case, "sig_hex"),
        );
        assert_eq!(got, want, "{name}");
    }
    assert!(
        list(&v, "verify")
            .iter()
            .filter(|c| c["ok"] == true)
            .count()
            >= 4,
        "в векторах есть верные подписи"
    );
}

#[test]
fn release_signed_manifests() {
    let v = vectors("release");
    for case in list(&v, "signed_manifests") {
        let public =
            serde_json::json!({"n": case["n_hex"], "e": 65537, "created": "2026-12-11T10:00:00"});
        let key = release::ReleaseKey::from_json(&public).unwrap();
        assert_eq!(key.size() * 8, release::KEY_BITS);
        let (manifest, sig) = (&case["manifest"], text(case, "sig_hex"));
        assert!(key.verify_manifest(manifest, sig), "{manifest}");
        // порядок ключей в файле не влияет: подписан канонический вид
        let reordered: serde_json::Map<String, Value> = manifest
            .as_object()
            .unwrap()
            .iter()
            .rev()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert!(key.verify_manifest(&Value::Object(reordered), sig));
        // любое изменение манифеста рвёт подпись
        let mut changed = manifest.clone();
        changed["seq"] = serde_json::json!(999);
        assert!(!key.verify_manifest(&changed, sig));
        assert!(!key.verify_manifest(manifest, &sig[2..]));
        assert!(!key.verify_manifest(manifest, "не hex"));
        assert!(!key.verify_manifest(&serde_json::json!([manifest]), sig));
        let other_e = serde_json::json!({"n": case["n_hex"], "e": 3});
        assert!(
            release::ReleaseKey::from_json(&other_e).is_none(),
            "показатель только 65537"
        );
    }
}

#[test]
fn shield_cert_pin() {
    let v = vectors("shield_pins");
    assert_eq!(unb64(&v, "magic_b64"), shield::MAGIC);
    assert_eq!(text(&v, "hub_identity"), shield::HUB_IDENTITY);
    assert_eq!(text(&v, "node_prefix"), shield::NODE_PREFIX);
    assert_eq!(v["pin_min_hex"], shield::PIN_MIN_HEX);
    assert_eq!(
        shield::pem_to_der(text(&v, "ca_pem")),
        Some(unb64(&v, "ca_der_b64"))
    );
    for case in list(&v, "cert_pin") {
        let input = unb64(case, "input_b64");
        let got = match text(case, "kind") {
            "bytes" => shield::cert_pin(&input),
            _ => shield::cert_pin_pem(std::str::from_utf8(&input).unwrap()),
        };
        // null в векторе — Python отверг сертификат исключением
        assert_eq!(
            got.as_deref(),
            case["pin"].as_str(),
            "{}",
            text(case, "name")
        );
    }
}

#[test]
fn shield_pin_forms() {
    let v = vectors("shield_pins");
    for case in list(&v, "normalise_pin") {
        assert_eq!(
            shield::normalise_pin(text(case, "value")).unwrap_or_default(),
            text(case, "pin"),
            "{case}"
        );
    }
    for case in list(&v, "pin_matches") {
        assert_eq!(
            shield::pin_matches(text(case, "expected"), text(case, "actual")),
            case["ok"].as_bool().unwrap(),
            "{case}"
        );
    }
    for case in list(&v, "pretty_pin") {
        let groups = case["groups"].as_u64().map(|g| g as usize);
        assert_eq!(
            shield::pretty_pin(text(case, "pin"), groups),
            text(case, "text"),
            "{case}"
        );
    }
}
