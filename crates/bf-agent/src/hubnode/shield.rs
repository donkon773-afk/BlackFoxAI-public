//! Контур Shield узла (`shield.py`, `node_agent.start_shield`): mTLS 1.3 с ЦС кластера, сигнатура `BFX1\n`
//! перед TLS, личность стороны — CN сертификата (`hub`, `node:<ключ>`), а не адрес из тейлнета.
//!
//! Сервер узла принимает только клиента с сертификатом `hub` от ЦС кластера; клиент узла (hello, продление,
//! зачисление) доверяет только этому ЦС и ждёт CN `hub`. Ключ узла хранится зашифрованным (PKCS#8, пароль
//! в `node.key.pass`). Тот же код, что у хаба в `hub/crates/bf-hub/src/shield.rs` и `shield_net.rs`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use serde_json::{Value, json};

use super::creds::ShieldFiles;

const TLS13_ONLY: &[&rustls::SupportedProtocolVersion] = &[&rustls::version::TLS13];

pub const MAGIC: &[u8] = bf_proto::shield::MAGIC;
pub const HUB_IDENTITY: &str = bf_proto::shield::HUB_IDENTITY;

#[allow(deprecated)]
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// CN субъекта сертификата (DER) или "".
pub fn identity_of(der: &[u8]) -> String {
    x509_parser::parse_x509_certificate(der)
        .ok()
        .and_then(|(_, c)| {
            c.subject()
                .iter_common_name()
                .next()
                .and_then(|cn| cn.as_str().ok().map(String::from))
        })
        .unwrap_or_default()
}

/// Срок действия сертификата (DER): (not_before, not_after), время Unix.
pub fn cert_times(der: &[u8]) -> Option<(i64, i64)> {
    let (_, c) = x509_parser::parse_x509_certificate(der).ok()?;
    Some((
        c.validity().not_before.timestamp(),
        c.validity().not_after.timestamp(),
    ))
}

pub fn pem_certs(pem: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let certs: Vec<_> = rustls_pemfile::certs(&mut pem.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if certs.is_empty() {
        return Err("сертификата нет".into());
    }
    Ok(certs)
}

/// Закрытый ключ из PEM: открытый (PKCS#8 / SEC1) или зашифрованный PKCS#8 с паролем.
pub fn private_key(pem: &[u8], pass: Option<&str>) -> Result<PrivateKeyDer<'static>, String> {
    use pkcs8::der::Decode;
    if let Ok((label, der)) = pkcs8::der::pem::decode_vec(pem)
        && label == "ENCRYPTED PRIVATE KEY"
    {
        let pass = pass.ok_or("ключ узла зашифрован, а пароля (node.key.pass) нет")?;
        let enc = pkcs8::EncryptedPrivateKeyInfo::from_der(&der).map_err(|e| e.to_string())?;
        let doc = enc.decrypt(pass).map_err(|e| format!("ключ узла не расшифрован: {e}"))?;
        return Ok(PrivateKeyDer::Pkcs8(doc.as_bytes().to_vec().into()));
    }
    rustls_pemfile::private_key(&mut &pem[..])
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "закрытого ключа нет".to_string())
}

fn roots(ca_pem: &str) -> Result<Arc<rustls::RootCertStore>, String> {
    let mut store = rustls::RootCertStore::empty();
    for c in pem_certs(ca_pem).map_err(|e| format!("ca.crt: {e}"))? {
        store.add(c).map_err(|e| format!("ca.crt: {e}"))?;
    }
    Ok(Arc::new(store))
}

fn chain(files: &ShieldFiles) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let crt = std::fs::read_to_string(files.crt()).map_err(|e| format!("node.crt: {e}"))?;
    let key = std::fs::read(files.key()).map_err(|e| format!("node.key: {e}"))?;
    Ok((
        pem_certs(&crt).map_err(|e| format!("node.crt: {e}"))?,
        private_key(&key, files.password().as_deref())?,
    ))
}

/// `NodeCreds.server_ctx`: TLS 1.3, сертификат клиента обязателен и только от ЦС кластера.
pub fn server_config(files: &ShieldFiles) -> Result<Arc<rustls::ServerConfig>, String> {
    let prov = provider();
    let ca = std::fs::read_to_string(files.ca()).map_err(|e| format!("ca.crt: {e}"))?;
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(roots(&ca)?, prov.clone())
        .build()
        .map_err(|e| e.to_string())?;
    let (certs, key) = chain(files)?;
    let cfg = rustls::ServerConfig::builder_with_provider(prov)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)
        .map_err(|e| e.to_string())?;
    Ok(Arc::new(cfg))
}

/// Проверка сертификата хаба клиентом узла: цепочка — к ЦС кластера (системные корни не загружаются),
/// имя хоста не проверяется (его выдаёт Tailscale), CN должен совпасть с ожидаемым.
#[derive(Debug)]
struct PinnedPeer {
    roots: Option<Arc<rustls::RootCertStore>>,
    expect: String,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for PinnedPeer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let Some(roots) = &self.roots else {
            // fetch_info: ответу не верят, пока отпечаток ЦС не сверен с командой установки
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        };
        let cert = rustls::server::ParsedCertificate::try_from(end_entity)?;
        rustls::client::verify_server_cert_signed_by_trust_anchor(
            &cert,
            roots,
            intermediates,
            now,
            self.provider.signature_verification_algorithms.all,
        )?;
        let got = identity_of(end_entity.as_ref());
        if self.expect.is_empty() || got != self.expect {
            return Err(rustls::Error::General(format!(
                "защищённый канал: собеседник «{got}», ожидался «{}»",
                self.expect
            )));
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Клиент к хабу: доверие только ЦС `ca_pem` (None — без проверки, только для /shield/info), CN `hub`,
/// свой сертификат — если задан.
pub fn client_config(
    ca_pem: Option<&str>,
    client: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
) -> Result<Arc<rustls::ClientConfig>, String> {
    client_config_for(ca_pem, client, HUB_IDENTITY)
}

/// То же с ожидаемой личностью собеседника (хаб к узлу ждёт `node:<id>`; так узел проверяется в тестах).
pub fn client_config_for(
    ca_pem: Option<&str>,
    client: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
    expect: &str,
) -> Result<Arc<rustls::ClientConfig>, String> {
    let prov = provider();
    let verifier = Arc::new(PinnedPeer {
        roots: ca_pem.map(roots).transpose()?,
        expect: expect.into(),
        provider: prov.clone(),
    });
    let b = rustls::ClientConfig::builder_with_provider(prov)
        .with_protocol_versions(if ca_pem.is_some() { TLS13_ONLY } else { rustls::DEFAULT_VERSIONS })
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    let cfg = match client {
        Some((certs, key)) => b.with_client_auth_cert(certs, key).map_err(|e| e.to_string())?,
        None => b.with_no_client_auth(),
    };
    Ok(Arc::new(cfg))
}

/// Клиент узла к хабу по контуру: свой сертификат, ожидается CN `hub` (`NodeCreds.opener`).
pub fn node_client(files: &ShieldFiles) -> Result<Arc<rustls::ClientConfig>, String> {
    let ca = std::fs::read_to_string(files.ca()).map_err(|e| format!("ca.crt: {e}"))?;
    client_config(Some(&ca), Some(chain(files)?))
}

/// Отказ обращения к хабу (`shield.EnrollError`): машинный код и текст.
#[derive(Debug, Clone)]
pub struct HubError {
    pub code: String,
    pub message: String,
    pub status: u16,
}

impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn unreachable(e: impl std::fmt::Display) -> HubError {
    HubError {
        code: "unreachable".into(),
        message: format!("контур хаба недоступен: {}", e.to_string().chars().take(160).collect::<String>()),
        status: 0,
    }
}

pub(super) fn split_url(url: &str) -> Option<(String, u16, String)> {
    let rest = url.strip_prefix("https://")?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
        let (h, p) = h.split_once(']')?;
        (h.to_string(), p.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(443))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().ok()?),
            None => (hostport.to_string(), 443),
        }
    };
    (!host.is_empty()).then_some((host, port, path))
}

/// HTTPS-запрос к хабу: кадр `BFX1\n` (если `magic`), TLS, HTTP/1.1 с `Connection: close`, без
/// перенаправлений. -> (код, тело).
pub fn request(
    cfg: Arc<rustls::ClientConfig>,
    magic: bool,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    timeout: Duration,
) -> Result<(u16, Vec<u8>), HubError> {
    let (host, port, path) = split_url(url).ok_or_else(|| unreachable(format!("неверный адрес {url}")))?;
    let addr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(unreachable)?
        .next()
        .ok_or_else(|| unreachable("нет адреса"))?;
    let mut sock = TcpStream::connect_timeout(&addr, timeout).map_err(unreachable)?;
    sock.set_read_timeout(Some(timeout)).ok();
    sock.set_write_timeout(Some(timeout)).ok();
    sock.set_nodelay(true).ok();
    if magic {
        sock.write_all(MAGIC).map_err(unreachable)?;
    }
    let name = match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ServerName::IpAddress(ip.into()),
        Err(_) => ServerName::try_from(host.clone()).map_err(unreachable)?,
    };
    let conn = rustls::ClientConnection::new(cfg, name).map_err(unreachable)?;
    let mut tls = rustls::StreamOwned::new(conn, sock);
    let hh = if host.contains(':') { format!("[{host}]") } else { host.clone() };
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {hh}:{port}\r\nUser-Agent: BlackFoxShield/1\r\nAccept-Encoding: identity\r\nConnection: close\r\n"
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if method != "GET" {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    tls.write_all(&out).map_err(unreachable)?;
    tls.flush().map_err(unreachable)?;
    let mut rd = BufReader::new(tls);
    let mut line = String::new();
    rd.read_line(&mut line).map_err(unreachable)?;
    let status: u16 = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| unreachable("ответ не HTTP"))?;
    let mut length = None;
    let mut chunked = false;
    loop {
        let mut h = String::new();
        if rd.read_line(&mut h).map_err(unreachable)? == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            if k == "content-length" {
                length = v.trim().parse::<usize>().ok();
            } else if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    let mut data = vec![];
    if chunked {
        super::llm::read_chunked(&mut rd, &mut data, 2_000_000).map_err(unreachable)?;
    } else if let Some(n) = length {
        rd.by_ref().take(n.min(2_000_000) as u64).read_to_end(&mut data).ok();
    } else {
        rd.by_ref().take(2_000_000).read_to_end(&mut data).ok();
    }
    Ok((status, data))
}

/// `shield._post_json`: JSON-ответ хаба; ошибка HTTP — `HubError` с кодом из тела.
pub fn post_json(
    cfg: Arc<rustls::ClientConfig>,
    url: &str,
    raw: &[u8],
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<Value, HubError> {
    let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
    h.extend(headers.iter().cloned());
    let (status, body) = request(cfg, true, "POST", url, &h, raw, timeout)?;
    if status >= 400 {
        let v: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
        let code = v
            .get("error")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("http_{status}"));
        let message = v
            .get("message")
            .or(v.get("error"))
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("хаб: HTTP {status}"));
        return Err(HubError { code, message, status });
    }
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    serde_json::from_slice(&body).map_err(unreachable)
}
