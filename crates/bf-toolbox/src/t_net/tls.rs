//! TLS-соединение с проверкой сертификата системным хранилищем доверия и описание сертификата.

use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::client::danger::ServerCertVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::ServerName;
use rustls::{CertificateError, ClientConfig, ClientConnection, StreamOwned};
use serde_json::json;
use x509_parser::prelude::*;

use crate::t_dev::when;
use crate::{Out, Res};

pub type Stream = StreamOwned<ClientConnection, TcpStream>;

pub enum Failure {
    Certificate(String),
    Other(String),
}

impl Failure {
    pub fn text(self) -> String {
        match self {
            Failure::Certificate(e) => format!("сертификат не прошёл проверку: {e}"),
            Failure::Other(e) => e,
        }
    }
}

pub fn provider() -> Arc<CryptoProvider> {
    #[allow(deprecated)]
    Arc::new(rustls::crypto::ring::default_provider())
}

/// `ssl.create_default_context()`: доверие — системное.
pub fn config() -> Result<ClientConfig, String> {
    let system = rustls_platform_verifier::Verifier::new(provider()).map_err(|e| reason(&e))?;
    config_with(Arc::new(system))
}

pub fn config_with(verifier: Arc<dyn ServerCertVerifier>) -> Result<ClientConfig, String> {
    Ok(ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| reason(&e))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth())
}

pub fn reason(e: &rustls::Error) -> String {
    use rustls::Error as E;
    match e {
        E::InvalidCertificate(e) => match e {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => "срок действия истёк".into(),
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                "срок действия ещё не начался".into()
            }
            CertificateError::UnknownIssuer => "издатель неизвестен или сертификат самоподписан".into(),
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                "сертификат выдан для другого имени".into()
            }
            CertificateError::Revoked => "сертификат отозван".into(),
            CertificateError::BadEncoding => "сертификат повреждён".into(),
            CertificateError::InvalidPurpose | CertificateError::InvalidPurposeContext { .. } => {
                "сертификат не предназначен для сервера".into()
            }
            e => e.to_string(),
        },
        E::NoCertificatesPresented => "сервер не прислал сертификат".into(),
        E::InvalidMessage(_) => "сервер ответил не по протоколу TLS".into(),
        E::AlertReceived(a) => format!("сервер прервал соединение: {a:?}"),
        E::PeerIncompatible(e) => format!("нет общей версии или шифра TLS: {e:?}"),
        e => e.to_string(),
    }
}

/// Рукопожатие с общим сроком: медленный сервер не удержит соединение дольше.
pub fn handshake(host: &str, mut sock: TcpStream, timeout: Duration, config: ClientConfig) -> Result<Stream, Failure> {
    let other = |s: &str| Failure::Other(s.into());
    let name = ServerName::try_from(host.to_string())
        .map_err(|_| other("такое имя узла нельзя сверить с сертификатом"))?;
    let mut conn = ClientConnection::new(Arc::new(config), name).map_err(|e| Failure::Other(reason(&e)))?;
    let end = Instant::now() + timeout;
    while conn.is_handshaking() || conn.wants_write() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(other("timed out"));
        }
        let _ = sock.set_read_timeout(Some(left));
        let _ = sock.set_write_timeout(Some(left));
        let done = if conn.wants_write() { conn.write_tls(&mut sock) } else { conn.read_tls(&mut sock) };
        let read = done.map_err(|e| Failure::Other(super::reason(&e)))?;
        if read == 0 {
            return Err(other("сервер закрыл соединение во время рукопожатия"));
        }
        if let Err(e) = conn.process_new_packets() {
            // серверу уходит причина отказа
            let _ = conn.write_tls(&mut sock);
            let text = reason(&e);
            return Err(match e {
                rustls::Error::InvalidCertificate(_) => Failure::Certificate(text),
                _ => Failure::Other(text),
            });
        }
    }
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));
    Ok(StreamOwned::new(conn, sock))
}

/// Имя набора шифров, как его называет OpenSSL.
pub fn cipher_name(suite: &str) -> String {
    if let Some(s) = suite.strip_prefix("TLS13_") {
        return format!("TLS_{s}");
    }
    let s = suite.trim_start_matches("TLS_").replace("_WITH_", "_").replace("AES_", "AES").replace('_', "-");
    if s.contains("CHACHA20") { s.trim_end_matches("-SHA256").into() } else { s }
}

fn common_name(name: &X509Name) -> Option<String> {
    let v = name.iter_common_name().last()?.attr_value();
    Some(match v.tag().0 {
        30 => String::from_utf16_lossy(&v.data.as_chunks().0.iter().map(|c| u16::from_be_bytes(*c)).collect::<Vec<_>>()),
        20 => v.data.iter().map(|c| *c as char).collect(),
        _ => String::from_utf8_lossy(v.data).into_owned(),
    })
}

fn ip_name(b: &[u8]) -> String {
    match b.len() {
        4 => b.iter().map(u8::to_string).collect::<Vec<_>>().join("."),
        16 => {
            let part = |c: &[u8; 2]| format!("{:X}", u16::from_be_bytes(*c));
            b.as_chunks().0.iter().map(part).collect::<Vec<_>>().join(":")
        }
        _ => "<invalid>".into(),
    }
}

pub fn describe(host: &str, port: u16, conn: &ClientConnection) -> Res {
    let absent = "Сервер не предоставил проверяемый сертификат";
    let der = conn.peer_certificates().and_then(|c| c.first()).ok_or(absent)?;
    let (_, cert) = X509Certificate::from_der(der).map_err(|_| absent)?;
    let date = |t: &ASN1Time| when::from_unix(t.timestamp() as f64);
    let validity = cert.validity();
    let dates = date(&validity.not_before).zip(date(&validity.not_after));
    let (not_before, not_after) = dates.ok_or("В сертификате указаны нечитаемые даты действия")?;
    let now = chrono::Utc::now();
    let days_left = (not_after - now).num_milliseconds().div_euclid(86_400_000);
    let valid = not_before <= now && now <= not_after;
    let (subject, issuer) = (common_name(cert.subject()), common_name(cert.issuer()));
    let mut names = vec![];
    if let Ok(Some(alt)) = cert.subject_alternative_name() {
        for name in &alt.value.general_names {
            match name {
                GeneralName::DNSName(s) => names.push(s.to_string()),
                GeneralName::IPAddress(b) => names.push(ip_name(b)),
                _ => {}
            }
        }
    }
    let version = conn.protocol_version().map(|v| match v {
        rustls::ProtocolVersion::TLSv1_3 => "TLSv1.3".to_string(),
        rustls::ProtocolVersion::TLSv1_2 => "TLSv1.2".to_string(),
        v => format!("{v:?}"),
    });
    let cipher = conn.negotiated_cipher_suite().map(|s| cipher_name(&format!("{:?}", s.suite())));
    let (not_before, not_after) = (when::iso(&not_before), when::iso(&not_after));
    let dash = |s: &str| json!(if s.is_empty() { "—" } else { s });
    let shown = |s: &Option<String>| dash(s.as_deref().unwrap_or(""));
    let rows = vec![
        vec![json!("Владелец"), shown(&subject)],
        vec![json!("Издатель"), shown(&issuer)],
        vec![json!("Действует с"), json!(not_before)],
        vec![json!("Действует до"), json!(not_after)],
        vec![json!("Осталось дней"), json!(days_left)],
        vec![json!("DNS и IP в сертификате"), dash(&names.join(", "))],
        vec![json!("TLS"), shown(&version)],
    ];
    let text = format!(
        "Сертификат «{}» {}. Действует до {not_after}, осталось дней: {days_left}.",
        subject.as_deref().filter(|s| !s.is_empty()).unwrap_or(host),
        if valid { "проверен и действует" } else { "не действует" }
    );
    Ok(Out::text(text).table(&["Свойство", "Значение"], rows).data(json!({"host": host, "port": port,
        "subject": subject, "issuer": issuer, "not_before": not_before, "not_after": not_after,
        "days_left": days_left, "valid": valid, "names": names, "tls_version": version, "cipher": cipher,
        "verified": true})))
}
