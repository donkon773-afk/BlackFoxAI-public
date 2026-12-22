//! Google Vertex AI (Gemini): адрес и вход (vertex_auth.py).
//!
//! Ключ карточки Sky:
//! - JSON ключа служебного аккаунта (роль «Vertex AI User»): JWT RS256 меняется на OAuth-токен на час; проект — из
//!   ключа, если в адресе карточки не указан свой. Подпись — `ring` (RSASSA-PKCS1-v1_5, SHA-256), без openssl;
//! - ключ API Vertex (экспресс-режим): заголовок `x-goog-api-key`, никогда не в адресе;
//! - ключа нет — вход gcloud на машине хаба (ADC): файл `GOOGLE_APPLICATION_CREDENTIALS` или
//!   `%APPDATA%\gcloud\application_default_credentials.json` (`~/.config/gcloud/...` вне Windows); у ADC пользователя
//!   токен берётся по refresh_token, проект квоты — заголовок `x-goog-user-project`.
//!
//! Подписанный запрос за токеном уходит только штатной службе Google (`token_uri` из файла ключа другим быть не может).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};

use super::SkyError;

pub const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const DEFAULT_BASE: &str = "https://aiplatform.googleapis.com/v1";
pub const DEFAULT_MODEL: &str = "gemini-2.5-pro";

/// Учётные данные Vertex (`parse_credential` / `load_adc`).
pub enum Cred {
    /// Служебный аккаунт: e-mail, ключ PKCS#8 DER, проект.
    Service {
        email: String,
        pkcs8: Vec<u8>,
        project: String,
    },
    /// ADC пользователя gcloud.
    User {
        client_id: String,
        client_secret: String,
        refresh_token: String,
        project: String,
    },
    /// Ключ API Vertex.
    ApiKey(String),
}

impl Cred {
    fn project(&self) -> &str {
        match self {
            Cred::Service { project, .. } | Cred::User { project, .. } => project,
            Cred::ApiKey(_) => "",
        }
    }
}

fn verr(m: impl Into<String>) -> SkyError {
    SkyError::new(m)
}

// ---- ключ -------------------------------------------------------------------------------------------------------

/// Длина и начало содержимого элемента DER: -> (тег, содержимое, остаток).
fn der_item(d: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = d.split_first()?;
    let (&l0, mut rest) = rest.split_first()?;
    let len = if l0 & 0x80 == 0 {
        usize::from(l0)
    } else {
        let nb = usize::from(l0 & 0x7f);
        if nb == 0 || nb > 4 || rest.len() < nb {
            return None;
        }
        let n = rest[..nb]
            .iter()
            .fold(0usize, |a, b| (a << 8) | usize::from(*b));
        rest = &rest[nb..];
        n
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

fn der_len(n: usize) -> Vec<u8> {
    if n < 0x80 {
        vec![n as u8]
    } else {
        let b: Vec<u8> = n
            .to_be_bytes()
            .iter()
            .copied()
            .skip_while(|x| *x == 0)
            .collect();
        let mut out = vec![0x80 | b.len() as u8];
        out.extend(b);
        out
    }
}

/// PKCS#1 RSAPrivateKey -> PKCS#8 PrivateKeyInfo (rsaEncryption, NULL).
fn pkcs1_to_pkcs8(pkcs1: &[u8]) -> Vec<u8> {
    const ALG: [u8; 15] = [
        0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
    ];
    let mut body = vec![0x02, 0x01, 0x00];
    body.extend(ALG);
    body.push(0x04);
    body.extend(der_len(pkcs1.len()));
    body.extend(pkcs1);
    let mut out = vec![0x30];
    out.extend(der_len(body.len()));
    out.extend(body);
    out
}

/// `rsa_private_key(pem)`: PEM PKCS#8 «PRIVATE KEY» или PKCS#1 «RSA PRIVATE KEY» -> PKCS#8 DER, проверенный `ring`.
pub fn rsa_private_key(pem: &str) -> Result<Vec<u8>, SkyError> {
    let text = pem.replace("\\n", "\n");
    let found = ["", "RSA "].iter().find_map(|kind| {
        let begin = format!("-----BEGIN {kind}PRIVATE KEY-----");
        let end = format!("-----END {kind}PRIVATE KEY-----");
        let i = text.find(&begin)? + begin.len();
        let j = text[i..].find(&end)? + i;
        Some((kind.is_empty(), text[i..j].to_string()))
    });
    let Some((pkcs8, b64)) = found else {
        return Err(verr("в ключе нет блока PRIVATE KEY"));
    };
    let clean: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(clean)
        .map_err(|_| verr("ключ: не base64"))?;
    match der_item(&der) {
        Some((0x30, _, _)) => {}
        _ => return Err(verr("ключ: ожидалась последовательность DER")),
    }
    let der = if pkcs8 { der } else { pkcs1_to_pkcs8(&der) };
    ring::signature::RsaKeyPair::from_pkcs8(&der)
        .map_err(|e| verr(format!("ключ RSA не принят: {e}")))?;
    Ok(der)
}

/// `parse_credential(secret)`: JSON служебного аккаунта, иначе ключ API; пусто -> None.
pub fn parse_credential(secret: &str) -> Result<Option<Cred>, SkyError> {
    let raw = secret.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    if !raw.starts_with('{') {
        return Ok(Some(Cred::ApiKey(raw.to_string())));
    }
    let data: Value = serde_json::from_str(raw).map_err(|_| {
        verr("ключ Vertex похож на JSON, но не разбирается (вставьте файл ключа целиком)")
    })?;
    let st = |k: &str| data.get(k).map(crate::util::py_str).unwrap_or_default();
    if !data.is_object()
        || !crate::util::truthy(data.get("private_key"))
        || !crate::util::truthy(data.get("client_email"))
    {
        return Err(verr(
            "это не ключ служебного аккаунта: нет private_key / client_email",
        ));
    }
    let token_uri = if crate::util::truthy(data.get("token_uri")) {
        st("token_uri")
    } else {
        TOKEN_URL.to_string()
    };
    if token_uri.trim() != TOKEN_URL {
        return Err(verr(format!(
            "в ключе Vertex указан нештатный адрес выдачи токена (token_uri): допускается только {TOKEN_URL}"
        )));
    }
    Ok(Some(Cred::Service {
        email: st("client_email"),
        pkcs8: rsa_private_key(&st("private_key"))?,
        project: if crate::util::truthy(data.get("project_id")) {
            st("project_id")
        } else {
            String::new()
        },
    }))
}

// ---- ADC --------------------------------------------------------------------------------------------------------

/// `adc_path()`.
pub fn adc_path() -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS").filter(|p| !p.is_empty()) {
        return Some(p.into());
    }
    if cfg!(windows) {
        std::env::var_os("APPDATA")
            .filter(|p| !p.is_empty())
            .map(|b| {
                std::path::PathBuf::from(b)
                    .join("gcloud")
                    .join("application_default_credentials.json")
            })
    } else {
        let home = std::env::var_os("HOME").filter(|p| !p.is_empty())?;
        Some(
            std::path::PathBuf::from(home)
                .join(".config")
                .join("gcloud")
                .join("application_default_credentials.json"),
        )
    }
}

/// `load_adc()`: учётные данные ADC (пользователь или служебный аккаунт) или None.
pub fn load_adc() -> Option<Cred> {
    let path = adc_path()?;
    let data: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let st = |k: &str| data.get(k).map(crate::util::py_str).unwrap_or_default();
    let t = |k: &str| crate::util::truthy(data.get(k));
    match data.get("type").and_then(Value::as_str) {
        Some("authorized_user") if t("refresh_token") && t("client_id") => Some(Cred::User {
            client_id: st("client_id"),
            client_secret: if t("client_secret") {
                st("client_secret")
            } else {
                String::new()
            },
            refresh_token: st("refresh_token"),
            project: if t("quota_project_id") {
                st("quota_project_id")
            } else {
                String::new()
            },
        }),
        Some("service_account") => parse_credential(&data.to_string()).ok().flatten(),
        _ => None,
    }
}

pub fn adc_available() -> bool {
    load_adc().is_some()
}

/// `credential(secret)`: ключ карточки, иначе вход gcloud; None — нечем войти.
pub fn credential(secret: &str) -> Result<Option<Cred>, SkyError> {
    Ok(parse_credential(secret)?.or_else(load_adc))
}

// ---- токен ------------------------------------------------------------------------------------------------------

fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// `assertion(cred, now)`: JWT RS256 служебного аккаунта для обмена на токен.
pub fn assertion(email: &str, pkcs8: &[u8], now: i64) -> Result<String, SkyError> {
    let head = b64url(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims =
        json!({"iss": email, "scope": SCOPE, "aud": TOKEN_URL, "iat": now, "exp": now + 3600});
    let claims = b64url(claims.to_string().as_bytes());
    let msg = format!("{head}.{claims}");
    let kp = ring::signature::RsaKeyPair::from_pkcs8(pkcs8)
        .map_err(|e| verr(format!("ключ RSA: {e}")))?;
    let mut sig = vec![0u8; kp.public().modulus_len()];
    kp.sign(
        &ring::signature::RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        msg.as_bytes(),
        &mut sig,
    )
    .map_err(|_| verr("подпись RS256 не удалась"))?;
    Ok(format!("{msg}.{}", b64url(&sig)))
}

static TOKENS: Mutex<Option<HashMap<String, (String, f64)>>> = Mutex::new(None);

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                percent_encoding::utf8_percent_encode(k, percent_encoding::NON_ALPHANUMERIC),
                percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// `access_token(cred)`: OAuth-токен; за минуту до истечения — новый, иначе из кэша.
pub fn access_token(cred: &Cred) -> Result<String, SkyError> {
    use sha2::{Digest, Sha256};
    let (ck, body) = match cred {
        Cred::Service { email, pkcs8, .. } => {
            let jwt = assertion(email, pkcs8, crate::util::now() as i64)?;
            (
                format!("{email}|{TOKEN_URL}"),
                form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                    ("assertion", &jwt),
                ]),
            )
        }
        Cred::User {
            client_id,
            client_secret,
            refresh_token,
            ..
        } => {
            let h = hex::encode(Sha256::digest(format!("{client_id}|{refresh_token}")));
            (
                format!("user:{}", &h[..24]),
                form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", client_id),
                    ("client_secret", client_secret),
                    ("refresh_token", refresh_token),
                ]),
            )
        }
        Cred::ApiKey(_) => return Err(verr("ключу API Vertex токен не нужен")),
    };
    {
        let g = TOKENS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((tok, exp)) = g.as_ref().and_then(|m| m.get(&ck)) {
            if *exp > crate::util::now() + 60.0 {
                return Ok(tok.clone());
            }
        }
    }
    let (status, raw, _) = super::net::exchange(
        "POST",
        TOKEN_URL,
        Some(body.into_bytes()),
        vec![(
            "Content-Type".into(),
            "application/x-www-form-urlencoded".into(),
        )],
        Duration::from_secs(20),
        1 << 20,
    )
    .map_err(|e| verr(format!("вход Google: {}", crate::util::clip(&e, 200))))?;
    let data: Value = serde_json::from_slice(&raw).unwrap_or(json!({}));
    if status >= 300 {
        let why = ["error_description", "error"]
            .iter()
            .find_map(|k| data.get(*k).filter(|v| crate::util::truthy(Some(v))))
            .map(crate::util::py_str)
            .unwrap_or_default();
        return Err(verr(format!(
            "вход Google HTTP {status}: {}",
            why.chars().take(200).collect::<String>()
        )));
    }
    let tok = data
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| verr("вход Google: нет access_token"))?
        .to_string();
    let ttl = data
        .get("expires_in")
        .and_then(Value::as_f64)
        .filter(|x| *x > 0.0)
        .unwrap_or(3600.0);
    TOKENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(ck, (tok.clone(), crate::util::now() + ttl));
    Ok(tok)
}

// ---- адрес ------------------------------------------------------------------------------------------------------

/// `location_of(base_url)`.
pub fn location_of(base: &str) -> String {
    if let Some(i) = base.find("/locations/") {
        let r: String = base[i + 11..]
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
            .collect();
        if !r.is_empty() {
            return r;
        }
    }
    for pre in ["https://", "http://"] {
        if let Some(rest) = base.strip_prefix(pre) {
            if let Some(i) = rest.find("-aiplatform.googleapis.com") {
                let reg = &rest[..i];
                if !reg.is_empty()
                    && reg
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                {
                    return reg.to_string();
                }
            }
        }
    }
    "global".into()
}

fn quote(s: &str) -> String {
    super::net::quote(s, "")
}

/// `model_base(base_url, model, cred)`: адрес модели без `:generateContent`.
pub fn model_base(base_url: &str, model: &str, cred: &Cred) -> Result<String, SkyError> {
    let base = if base_url.is_empty() {
        DEFAULT_BASE
    } else {
        base_url
    }
    .trim_end_matches('/');
    let mq = quote(if model.is_empty() {
        DEFAULT_MODEL
    } else {
        model
    });
    if base.contains("/projects/") || matches!(cred, Cred::ApiKey(_)) {
        return Ok(format!("{base}/publishers/google/models/{mq}"));
    }
    if cred.project().is_empty() {
        return Err(verr("не указан проект Google Cloud: укажите его в адресе карточки (…/v1/projects/<проект>/locations/<регион>)"));
    }
    Ok(format!(
        "{base}/projects/{}/locations/{}/publishers/google/models/{mq}",
        super::net::quote(cred.project(), "/"),
        location_of(base)
    ))
}

fn project_in(url: &str) -> Option<String> {
    let i = url.find("/projects/")? + 10;
    let p: String = url[i..].chars().take_while(|c| *c != '/').collect();
    (!p.is_empty()).then(|| {
        percent_encoding::percent_decode_str(&p)
            .decode_utf8_lossy()
            .into_owned()
    })
}

/// Адрес модели и заголовки входа.
pub type Target = (String, Vec<(&'static str, String)>);

/// `target(agent, secret)`: (адрес модели, заголовки входа).
pub fn target(base_url: &str, model: &str, secret: &str) -> Result<Target, SkyError> {
    let Some(cred) = credential(secret)? else {
        return Err(verr("нет ключа Vertex AI: вставьте JSON служебного аккаунта или ключ API Vertex в карточку, \
либо выполните на машине хаба: gcloud auth application-default login"));
    };
    let base = model_base(base_url, model, &cred)?;
    if let Cred::ApiKey(k) = &cred {
        return Ok((base, vec![("x-goog-api-key", k.clone())]));
    }
    let mut h = vec![("Authorization", format!("Bearer {}", access_token(&cred)?))];
    if matches!(cred, Cred::User { .. }) {
        let project = project_in(&format!("{base}/")).unwrap_or_else(|| cred.project().to_string());
        if !project.is_empty() {
            h.push(("x-goog-user-project", project));
        }
    }
    Ok((base, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_and_base() {
        assert_eq!(
            location_of("https://aiplatform.googleapis.com/v1"),
            "global"
        );
        assert_eq!(
            location_of("https://europe-west4-aiplatform.googleapis.com/v1"),
            "europe-west4"
        );
        assert_eq!(
            location_of("https://x/v1/projects/p/locations/us-central1"),
            "us-central1"
        );
        let c = Cred::User {
            client_id: "c".into(),
            client_secret: String::new(),
            refresh_token: "r".into(),
            project: "proj".into(),
        };
        assert_eq!(
            model_base("", "gemini-2.5-flash", &c).unwrap(),
            "https://aiplatform.googleapis.com/v1/projects/proj/locations/global/publishers/google/models/gemini-2.5-flash"
        );
        assert_eq!(
            model_base(
                "https://h/v1/projects/a/locations/b",
                "m",
                &Cred::ApiKey("k".into())
            )
            .unwrap(),
            "https://h/v1/projects/a/locations/b/publishers/google/models/m"
        );
        assert_eq!(
            project_in("https://h/v1/projects/a%20b/locations/x/"),
            Some("a b".into())
        );
    }

    #[test]
    fn bad_credentials() {
        assert!(parse_credential("{not json").is_err());
        let e = parse_credential(r#"{"client_email":"a@b"}"#).err().unwrap();
        assert!(e.msg.contains("private_key"));
        let e = parse_credential(
            r#"{"client_email":"a@b","private_key":"x","token_uri":"https://evil.example/token"}"#,
        )
        .err()
        .unwrap();
        assert!(e.msg.contains("token_uri"), "{}", e.msg);
        assert!(
            matches!(parse_credential("  AIzaKEY  ").unwrap(), Some(Cred::ApiKey(k)) if k == "AIzaKEY")
        );
        assert!(parse_credential("").unwrap().is_none());
    }

    /// Подпись JWT проверяется открытым ключом. Ключ RSA создаёт openssl на время теста (PKCS#8 и PKCS#1): в репозитории
    /// закрытых ключей нет. Без openssl тест пропускается.
    #[test]
    fn rs256_signature_verifies() {
        let Some(ossl) = crate::security_tls::find_openssl() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let k8 = dir.path().join("k8.pem");
        let k1 = dir.path().join("k1.pem");
        let ok = std::process::Command::new(&ossl)
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
                "-out",
            ])
            .arg(&k8)
            .output()
            .is_ok_and(|o| o.status.success());
        if !ok {
            return;
        }
        let _ = std::process::Command::new(&ossl)
            .args(["rsa", "-traditional", "-in"])
            .arg(&k8)
            .arg("-out")
            .arg(&k1)
            .output();
        for path in [&k8, &k1] {
            let Ok(pem) = std::fs::read_to_string(path) else {
                continue;
            };
            // в JSON ключа переводы строк — «\n»
            let sa = json!({"type": "service_account", "client_email": "bot@p.iam.gserviceaccount.com",
                "private_key": pem, "project_id": "proj"});
            let Some(Cred::Service {
                email,
                pkcs8,
                project,
            }) = parse_credential(&sa.to_string()).unwrap()
            else {
                panic!("не служебный аккаунт");
            };
            assert_eq!(project, "proj");
            let jwt = assertion(&email, &pkcs8, 1_700_000_000).unwrap();
            let parts: Vec<&str> = jwt.split('.').collect();
            assert_eq!(parts.len(), 3);
            let claims: Value = serde_json::from_slice(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(parts[1])
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(claims["aud"], TOKEN_URL);
            assert_eq!(claims["exp"], 1_700_003_600);
            let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(parts[2])
                .unwrap();
            let kp = ring::signature::RsaKeyPair::from_pkcs8(&pkcs8).unwrap();
            use ring::signature::KeyPair;
            ring::signature::UnparsedPublicKey::new(
                &ring::signature::RSA_PKCS1_2048_8192_SHA256,
                kp.public_key().as_ref(),
            )
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
            .expect("подпись RS256 сходится");
        }
    }
}
