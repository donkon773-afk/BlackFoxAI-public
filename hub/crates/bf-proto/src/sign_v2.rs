//! Личность узла и подпись v2 (`node_agent`: Bastion Э2, ADR L2/L3/M5).
//!
//! `K_node = HMAC(master, "bfx2/node/<id>/<kver>")`, ключ направления `HMAC(K_node, "h2n" | "n2h")`,
//! каноническая строка из 9 строк с полным target (query входит в подпись), подпись ответа `BFX2R`.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

use crate::util::{
    check_drift, ct_eq, hmac_sha256, py_int, sha256_hex, unix_now, NonceCache, SigError,
};

pub const HEADER_NODE: &str = "X-BF-Node";
pub const HEADER_KVER: &str = "X-BF-Kver";
pub const HEADER_TS: &str = "X-BF-Ts";
pub const HEADER_NONCE: &str = "X-BF-Nonce";
pub const HEADER_SIG: &str = "X-BF-Sig2";
pub const HEADER_RESP_SIG: &str = "X-BF-Resp-Sig";
/// Случайных байт в nonce v2; в заголовке ровно [`NONCE_LEN`] знаков base64url.
pub const NONCE_BYTES: usize = 16;
pub const NONCE_LEN: usize = 22;

/// Направление подписи: запрос хаба нельзя предъявить хабу же как запрос узла.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Хаб → узел.
    H2n,
    /// Узел → хаб.
    N2h,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::H2n => "h2n",
            Direction::N2h => "n2h",
        }
    }
}

/// Имя узла: `^[a-z0-9_]{1,32}$`.
pub fn valid_node_id(node_id: &str) -> bool {
    (1..=32).contains(&node_id.len())
        && node_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Nonce v2: `^[A-Za-z0-9_-]{22}$`.
pub fn valid_nonce(nonce: &str) -> bool {
    nonce.len() == NONCE_LEN
        && nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn nonce_from_bytes(random: &[u8; NONCE_BYTES]) -> String {
    URL_SAFE_NO_PAD.encode(random)
}

/// Ключ узла, выведенный из мастер-ключа хаба.
pub fn derive_k_node(master: &[u8], node_id: &str, kver: i64) -> [u8; 32] {
    hmac_sha256(master, format!("bfx2/node/{node_id}/{kver}").as_bytes())
}

/// Ключ направления.
pub fn k_dir(k_node: &[u8], direction: Direction) -> [u8; 32] {
    hmac_sha256(k_node, direction.as_str().as_bytes())
}

/// Каноническая строка `BFX2`. `target` — путь и запрос ровно как в строке запроса.
#[allow(clippy::too_many_arguments)]
pub fn canonical_v2(
    direction: Direction,
    node_id: &str,
    kver: i64,
    method: &str,
    target: &str,
    ts: &str,
    nonce: &str,
    body: &[u8],
) -> Vec<u8> {
    let (kver, method, digest) = (kver.to_string(), method.to_uppercase(), sha256_hex(body));
    [
        "BFX2",
        direction.as_str(),
        node_id,
        &kver,
        &method,
        target,
        ts,
        nonce,
        &digest,
    ]
    .join("\n")
    .into_bytes()
}

#[allow(clippy::too_many_arguments)]
pub fn signature(
    k_node: &[u8],
    direction: Direction,
    node_id: &str,
    kver: i64,
    method: &str,
    target: &str,
    ts: &str,
    nonce: &str,
    body: &[u8],
) -> String {
    let canonical = canonical_v2(direction, node_id, kver, method, target, ts, nonce, body);
    hex::encode(hmac_sha256(&k_dir(k_node, direction), &canonical))
}

/// Заголовки подписи v2. Пустая строка — заголовка нет.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    pub node: String,
    pub kver: String,
    pub ts: String,
    pub nonce: String,
    pub sig: String,
}

/// Подпись с заданными меткой времени и nonce.
#[allow(clippy::too_many_arguments)]
pub fn sign_headers_with(
    k_node: &[u8],
    node_id: &str,
    kver: i64,
    method: &str,
    target: &str,
    body: &[u8],
    direction: Direction,
    ts: &str,
    nonce: &str,
) -> Headers {
    Headers {
        node: node_id.to_owned(),
        kver: kver.to_string(),
        ts: ts.to_owned(),
        nonce: nonce.to_owned(),
        sig: signature(
            k_node, direction, node_id, kver, method, target, ts, nonce, body,
        ),
    }
}

/// Подпись запроса: текущее время и 16 случайных байт ОС.
pub fn sign_headers(
    k_node: &[u8],
    node_id: &str,
    kver: i64,
    method: &str,
    target: &str,
    body: &[u8],
    direction: Direction,
) -> Result<Headers, getrandom::Error> {
    let mut random = [0u8; NONCE_BYTES];
    getrandom::fill(&mut random)?;
    let (ts, nonce) = ((unix_now() as i64).to_string(), nonce_from_bytes(&random));
    Ok(sign_headers_with(
        k_node, node_id, kver, method, target, body, direction, &ts, &nonce,
    ))
}

/// Прежний ключ узла: действует до `until` (время Unix, с), пока идёт ротация.
#[derive(Debug, Clone, PartialEq)]
pub struct PrevKey {
    pub kver: i64,
    pub k_node: Vec<u8>,
    pub until: f64,
}

/// Личность узла для проверки подписи (`NODE_CREDS`).
#[derive(Debug, Clone, PartialEq)]
pub struct NodeCreds {
    pub node_id: String,
    pub kver: i64,
    pub k_node: Vec<u8>,
    pub prev: Option<PrevKey>,
}

/// Проверка подписи v2. `now` — время Unix, с. `nonces` — кэш повторов и монотонное время; `None` — не
/// запоминать nonce (`remember=False`). Порядок отказов — как в Python: наличие, имя узла, разбор чисел,
/// версия ключа, окно времени, форма nonce, подпись, повтор.
#[allow(clippy::too_many_arguments)]
pub fn verify_signature(
    creds: Option<&NodeCreds>,
    method: &str,
    target: &str,
    body: &[u8],
    headers: &Headers,
    direction: Direction,
    now: f64,
    nonces: Option<(&mut NonceCache, f64)>,
) -> Result<(), SigError> {
    let h = headers;
    if h.node.is_empty()
        || h.kver.is_empty()
        || h.ts.is_empty()
        || h.nonce.is_empty()
        || h.sig.is_empty()
    {
        return Err(SigError::MissingV2);
    }
    let creds = creds
        .filter(|c| c.node_id == h.node)
        .ok_or(SigError::OtherNode)?;
    let (Some(kver), Some(ts)) = (py_int(&h.kver), py_int(&h.ts)) else {
        return Err(SigError::BadKverOrTimestamp);
    };
    let key: &[u8] = if kver == creds.kver {
        &creds.k_node
    } else {
        match &creds.prev {
            Some(prev) if kver == prev.kver && !prev.k_node.is_empty() && now < prev.until => {
                &prev.k_node
            }
            _ => return Err(SigError::KeyVersionInactive(kver)),
        }
    };
    check_drift(now, ts)?;
    if !valid_nonce(&h.nonce) {
        return Err(SigError::BadNonce);
    }
    let expect = signature(
        key, direction, &h.node, kver, method, target, &h.ts, &h.nonce, body,
    );
    if !ct_eq(expect.as_bytes(), h.sig.as_bytes()) {
        return Err(SigError::Mismatch);
    }
    if let Some((cache, mono)) = nonces {
        if !cache.remember(&h.nonce, mono) {
            return Err(SigError::Replay);
        }
    }
    Ok(())
}

/// Подпись ответа узла: `HMAC(K_n2h, "BFX2R\n<nonce запроса>\n<status>\n<sha256 тела>")`.
/// `body = None` — потоковый ответ: вместо хэша тела слово `stream`.
pub fn resp_signature(k_node: &[u8], nonce: &str, status: u16, body: Option<&[u8]>) -> String {
    let tail = body.map_or_else(|| "stream".to_owned(), sha256_hex);
    let msg = ["BFX2R", nonce, &status.to_string(), &tail].join("\n");
    hex::encode(hmac_sha256(&k_dir(k_node, Direction::N2h), msg.as_bytes()))
}

/// Проверка подписи ответа узла за постоянное время.
pub fn verify_resp_signature(
    k_node: &[u8],
    nonce: &str,
    status: u16,
    body: Option<&[u8]>,
    got: &str,
) -> bool {
    ct_eq(
        resp_signature(k_node, nonce, status, body).as_bytes(),
        got.as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_signature_verifies_once() {
        let k = derive_k_node(&[7u8; 32], "node_1", 1);
        let creds = NodeCreds {
            node_id: "node_1".into(),
            kver: 1,
            k_node: k.to_vec(),
            prev: None,
        };
        let headers = sign_headers(
            &k,
            "node_1",
            1,
            "POST",
            "/control?a=1",
            b"{}",
            Direction::H2n,
        )
        .unwrap();
        assert!(valid_nonce(&headers.nonce));
        let mut cache = NonceCache::new();
        let now = unix_now();
        let check = |c: &mut NonceCache| {
            verify_signature(
                Some(&creds),
                "POST",
                "/control?a=1",
                b"{}",
                &headers,
                Direction::H2n,
                now,
                Some((c, 0.0)),
            )
        };
        assert_eq!(check(&mut cache), Ok(()));
        assert_eq!(check(&mut cache), Err(SigError::Replay));
    }

    #[test]
    fn node_id_and_nonce_forms() {
        assert!(valid_node_id("pc_3070") && valid_node_id(&"a".repeat(32)));
        assert!(
            !valid_node_id("")
                && !valid_node_id("PC")
                && !valid_node_id("a-b")
                && !valid_node_id(&"a".repeat(33))
        );
        assert!(
            valid_nonce(&"-_".repeat(11))
                && !valid_nonce(&"A".repeat(21))
                && !valid_nonce(&("A".repeat(21) + "+"))
        );
    }
}
