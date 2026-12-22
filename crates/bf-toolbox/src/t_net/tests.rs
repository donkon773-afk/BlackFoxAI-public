//! Проверки на своём сервере 127.0.0.1: наружу ничего не уходит.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{json, Value};

use super::{host::host, http, tls, *};

const WAIT: Duration = Duration::from_secs(5);

/// Сервер на заданные ответы; возвращает порт и полученные запросы.
fn server(answers: Vec<&'static str>) -> (u16, JoinHandle<Vec<String>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let serve = |answer: &str| {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(WAIT)).unwrap();
            let mut got = vec![];
            let mut buf = [0; 4096];
            while !got.ends_with(b"\r\n\r\n") {
                match s.read(&mut buf) {
                    Ok(n) if n > 0 => got.extend(&buf[..n]),
                    _ => break,
                }
            }
            let _ = s.write_all(answer.as_bytes());
            String::from_utf8_lossy(&got).into_owned()
        };
        answers.into_iter().map(serve).collect()
    });
    (port, h)
}

fn no_tls() -> Result<rustls::ClientConfig, String> {
    Err("TLS здесь не нужен".into())
}

fn head(url: &str, redirects: usize) -> Result<Value, String> {
    http::head_with(url, WAIT, redirects, &no_tls).map(|o| o.data)
}

#[test]
fn head_reads_headers_only() {
    let (port, h) = server(vec!["HTTP/1.1 200 OK\r\nX-A: 1\r\nx-long: a\r\n  b\r\nX-A: 2\r\n\r\nтело"]);
    let d = head(&format!("http://127.0.0.1:{port}/p?q=1#f"), 5).unwrap();
    assert_eq!(d["status"], 200);
    assert_eq!(d["headers"], json!({"X-A": "1, 2", "x-long": "a    b"}));
    assert_eq!(d["body_read"], false);
    let want = format!(
        "HEAD /p?q=1 HTTP/1.1\r\nAccept-Encoding: identity\r\nHost: 127.0.0.1:{port}\r\nUser-Agent: \
         BlackFox-Toolbox/1.0\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    assert_eq!(h.join().unwrap(), [want]);
}

#[test]
fn head_follows_redirects() {
    let (port, h) = server(vec!["HTTP/1.1 302 F\r\nLocation: ../b?x=1\r\n\r\n", "HTTP/1.0 404 N\r\n\r\n"]);
    let d = head(&format!("http://127.0.0.1:{port}/a/c"), 5).unwrap();
    assert_eq!(d["statuses"], json!([302, 404]));
    assert_eq!(d["final_url"], format!("http://127.0.0.1:{port}/b?x=1"));
    assert_eq!(d["redirects"][0]["location"], "../b?x=1");
    assert!(h.join().unwrap()[1].starts_with("HEAD /b?x=1 "));
}

/// Перенаправление проходит ту же проверку, что и исходный адрес.
#[test]
fn head_refuses_bad_redirects() {
    let only = "Разрешены только абсолютные адреса http:// и https://";
    let login = "Логин и пароль в URL не поддерживаются";
    for (answer, limit, want) in [
        ("HTTP/1.1 301 M\r\nLocation: file:///c:/windows/win.ini\r\n\r\n", 5, only),
        ("HTTP/1.1 301 M\r\nLocation: ftp://127.0.0.1/\r\n\r\n", 5, only),
        ("HTTP/1.1 307 M\r\nLocation: http://user:pass@127.0.0.1/\r\n\r\n", 5, login),
        ("HTTP/1.1 308 M\r\nLocation: //user@127.0.0.1/\r\n\r\n", 5, login),
        ("HTTP/1.1 302 M\r\nLocation: /next\r\n\r\n", 0, "Число перенаправлений больше разрешённого (0)"),
        ("HTTP/1.1 302 M\r\nLocation: http://[::1/\r\n\r\n", 5, "HEAD-запрос не выполнен: Invalid IPv6 URL"),
        ("", 5, "HEAD-запрос не выполнен: Remote end closed connection without response"),
        ("SSH-2.0-x\r\n", 5, "HEAD-запрос не выполнен: сервер ответил не по протоколу HTTP"),
    ] {
        let (port, h) = server(vec![answer]);
        assert_eq!(head(&format!("http://127.0.0.1:{port}/"), limit).unwrap_err(), want, "{answer}");
        h.join().unwrap();
    }
}

#[test]
fn head_limits_headers_and_time() {
    let many: &'static str = format!("HTTP/1.1 200 OK\r\n{}\r\n", "A: 1\r\n".repeat(150)).leak();
    let (port, h) = server(vec![many]);
    let e = head(&format!("http://127.0.0.1:{port}/"), 5).unwrap_err();
    assert!(e.ends_with("сервер прислал слишком много заголовков"), "{e}");
    h.join().unwrap();
    // соединение принято системой, но никто не отвечает
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/", l.local_addr().unwrap().port());
    let e = http::head_with(&url, Duration::from_millis(300), 5, &no_tls).unwrap_err();
    assert_eq!(e, "HEAD-запрос не выполнен: timed out");
}

struct Site {
    port: u16,
    cert: CertificateDer<'static>,
    thread: JoinHandle<()>,
}

fn tls_site(names: &[&str], until: i32, version: &'static rustls::SupportedProtocolVersion) -> Site {
    let mut p = rcgen::CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).unwrap();
    p.not_before = rcgen::date_time_ymd(2020, 1, 2);
    p.not_after = rcgen::date_time_ymd(until, 1, 2);
    p.distinguished_name = rcgen::DistinguishedName::new();
    p.distinguished_name.push(rcgen::DnType::CommonName, "Проверка");
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = p.self_signed(&key).unwrap().der().clone();
    let config = rustls::ServerConfig::builder_with_provider(tls::provider())
        .with_protocol_versions(&[version])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], PrivateKeyDer::Pkcs8(key.serialize_der().into()))
        .unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let thread = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(WAIT)).unwrap();
        let mut conn = rustls::ServerConnection::new(Arc::new(config)).unwrap();
        let mut tls = rustls::Stream::new(&mut conn, &mut s);
        if tls.read(&mut [0; 4096]).is_ok_and(|n| n > 0) {
            let _ = tls.write_all(b"HTTP/1.1 204 No\r\nX: y\r\n\r\n");
        }
    });
    Site { port, cert, thread }
}

fn trusting(cert: &CertificateDer<'static>) -> Result<rustls::ClientConfig, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    tls::config_with(WebPkiServerVerifier::builder_with_provider(Arc::new(roots), tls::provider()).build().unwrap())
}

fn certificate(site: &Site, host: &str) -> Result<crate::Out, String> {
    let sock = connect("127.0.0.1", site.port, WAIT)?;
    let s = tls::handshake(host, sock, WAIT, trusting(&site.cert)?).map_err(tls::Failure::text)?;
    tls::describe(host, site.port, &s.conn)
}

#[test]
fn certificate_is_described() {
    for (version, name, cipher) in [
        (&rustls::version::TLS13, "TLSv1.3", "TLS_AES_256_GCM_SHA384"),
        (&rustls::version::TLS12, "TLSv1.2", "ECDHE-ECDSA-AES256-GCM-SHA384"),
    ] {
        let site = tls_site(&["localhost", "127.0.0.1", "::1"], 2900, version);
        let o = certificate(&site, "localhost").unwrap();
        assert!(o.text.starts_with("Сертификат «Проверка» проверен и действует. Действует до 2900-01-02T00:00:00Z"), "{}", o.text);
        assert_eq!(o.data["names"], json!(["localhost", "127.0.0.1", "0:0:0:0:0:0:0:1"]));
        assert_eq!((o.data["tls_version"].as_str(), o.data["cipher"].as_str()), (Some(name), Some(cipher)));
        assert_eq!((&o.data["issuer"], &o.data["not_before"]), (&json!("Проверка"), &json!("2020-01-02T00:00:00Z")));
        site.thread.join().unwrap();
    }
}

#[test]
fn bad_certificates_are_refused() {
    let v = &rustls::version::TLS13;
    let e = certificate(&tls_site(&["localhost"], 2021, v), "localhost").err().unwrap();
    assert!(e.ends_with("срок действия истёк"), "{e}");
    let e = certificate(&tls_site(&["example.com"], 2900, v), "localhost").err().unwrap();
    assert!(e.ends_with("сертификат выдан для другого имени"), "{e}");
    // системное хранилище самоподписанный сертификат не знает
    let site = tls_site(&["localhost"], 2900, v);
    let r = crate::answer(&json!({"tool": "net.tls_certificate", "args": {"host": "127.0.0.1", "port": site.port}}));
    let e = r["error"].as_str().unwrap();
    assert!(e.starts_with("Сертификат не прошёл проверку: "), "{e}");
    // сервер без TLS
    let (port, _h) = server(vec!["HTTP/1.1 400 Bad\r\n\r\n"]);
    let r = crate::answer(&json!({"tool": "net.tls_certificate", "args": {"host": "127.0.0.1", "port": port, "timeout": 1}}));
    assert!(r["error"].as_str().unwrap().starts_with("Не удалось установить TLS-соединение: "), "{r}");
}

#[test]
fn head_over_tls() {
    let site = tls_site(&["localhost"], 2900, &rustls::version::TLS13);
    let url = format!("https://localhost:{}/", site.port);
    let cert = site.cert.clone();
    let d = http::head_with(&url, WAIT, 5, &move || trusting(&cert)).unwrap().data;
    assert_eq!((&d["status"], &d["headers"]), (&json!(204), &json!({"X": "y"})));
}

#[test]
fn tcp_open_and_closed() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let ask = || crate::answer(&json!({"tool": "net.tcp_check", "args": {"host": "127.0.0.1", "port": port, "timeout": 3}}));
    assert_eq!(ask()["data"]["reachable"], true);
    drop(l);
    let r = ask();
    assert_eq!(r["data"]["reachable"], false);
    if cfg!(windows) {
        assert!(r["data"]["error"].as_str().unwrap().starts_with("[WinError 10061] "), "{r}");
    }
}

#[test]
fn hosts() {
    for (from, to) in [
        ("пример.рф", "xn--e1afmkfd.xn--p1ai"),
        ("Bücher.example.", "xn--bcher-kva.example"),
        ("faß.de", "fass.de"),
        ("例え。テスト", "xn--r8jz45g.xn--zckzah"),
        ("مثال.إختبار", "xn--mgbh0fb.xn--kgbechtv"),
        ("Example.COM", "Example.COM"),
        ("::0001", "::1"),
    ] {
        assert_eq!(host(from).unwrap(), to);
    }
}

#[test]
fn ping_takes_no_options() {
    for bad in ["-t", " -n 100", "a b", "a;b", "a&b", "$(x)", "a|b", "::1", "/t", "a\nb", ""] {
        assert!(ping_host(bad).is_err(), "{bad}");
    }
    let argv = ping_command("ping".into(), "a.b", 2, 3);
    assert_eq!(argv.last().unwrap(), "a.b");
    if cfg!(windows) {
        assert_eq!(argv, ["ping", "-n", "2", "-w", "3000", "a.b"]);
    }
    let o = ping_answer("a", 1, &"я".repeat(12_001), 1);
    assert!(o.text.ends_with("я\n… (вывод обрезан)"));
    assert_eq!(console_text("ответ\r\n".as_bytes()), "ответ\n");
}
