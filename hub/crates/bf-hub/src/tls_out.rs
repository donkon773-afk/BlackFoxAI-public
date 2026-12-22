//! Исходящий HTTPS хаба: одна настройка TLS для всех клиентов ureq.
//!
//! Python ходит наружу через `urllib` и `http.client` с `ssl.create_default_context()`: корневые сертификаты — из
//! системного хранилища Windows. Здесь то же самое: цепочку проверяет система (`rustls-platform-verifier`, признак
//! `platform-verifier` у ureq) — CryptoAPI на Windows, Security.framework на macOS, системный набор корней на Linux.
//! Криптопровайдер — ring, как у сервера хаба; он задан явно, поэтому клиент не зависит от `install_default` в main
//! (unit-тесты, потоки до старта) и не падает паникой «WebPki is disabled» или «No CryptoProvider».
//! Ошибка рукопожатия или проверки сертификата — обычная `ureq::Error`, которую место вызова переводит в ответ Python
//! (`URLError` и т. п.), а не паника потока.

use std::sync::Arc;

/// TLS исходящих запросов (`ssl.create_default_context()`).
pub fn tls_config() -> ureq::tls::TlsConfig {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider)
        .build()
}

/// Настройка агента ureq с TLS хаба: каждый клиент хаба строится отсюда, а не с `Agent::config_builder()`.
pub fn agent_config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    ureq::Agent::config_builder().tls_config(tls_config())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::time::Duration;

    /// Сервер TLS на 127.0.0.1 с самоподписанным сертификатом: принимает одно соединение и отвечает 200.
    fn self_signed_server() -> (u16, std::thread::JoinHandle<()>) {
        let ck = rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
            .expect("сертификат");
        let cert = ck.cert.der().clone();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(ck.signing_key.serialize_der().into());
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("версии")
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .expect("ключ");
        let cfg = Arc::new(cfg);
        let l = TcpListener::bind("127.0.0.1:0").expect("порт");
        let port = l.local_addr().expect("адрес").port();
        let h = std::thread::spawn(move || {
            let Ok((mut sock, _)) = l.accept() else {
                return;
            };
            let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
            let mut conn = rustls::ServerConnection::new(cfg).expect("соединение");
            let mut tls = rustls::Stream::new(&mut conn, &mut sock);
            let mut buf = [0u8; 1024];
            if tls.read(&mut buf).is_ok() {
                let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            }
        });
        (port, h)
    }

    /// Самоподписанный сертификат: ответ — ошибка проверки, а не паника (прежде — «WebPki is disabled»).
    #[test]
    fn untrusted_cert_is_error_not_panic() {
        let (port, h) = self_signed_server();
        let agent = super::agent_config()
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .new_agent();
        let url = format!("https://127.0.0.1:{port}/v1/models");
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| agent.get(&url).call()));
        let err = match r {
            Ok(Err(e)) => e,
            Ok(Ok(_)) => panic!("самоподписанный сертификат принят"),
            Err(_) => panic!("исходящий HTTPS упал паникой"),
        };
        let text = err.to_string().to_lowercase();
        assert!(
            text.contains("certificate") || text.contains("issuer") || text.contains("tls"),
            "{text}"
        );
        let _ = h.join();
    }

    /// Публичный HTTPS: цепочку принимает системное хранилище. Нужна сеть — запуск вручную (`--ignored`).
    #[test]
    #[ignore]
    fn public_https_trusted() {
        let agent = super::agent_config()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(20)))
            .build()
            .new_agent();
        let r = agent
            .get("https://www.google.com/generate_204")
            .call()
            .expect("HTTPS с публичным сертификатом");
        assert_eq!(r.status().as_u16(), 204);
    }

    /// Нет сервера на порту: обычная ошибка соединения (тот же путь `URLError`, что у Python).
    #[test]
    fn refused_is_error() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").expect("порт");
            l.local_addr().expect("адрес").port()
        };
        let agent = super::agent_config()
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .new_agent();
        let r = agent.get(&format!("https://127.0.0.1:{port}/")).call();
        assert!(r.is_err());
    }
}
