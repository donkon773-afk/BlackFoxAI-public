//! Раздел «Сеть» (hub_toolbox/tools_net.py): короткие проверки без оболочки и без чтения тела ответов.

mod host;
mod http;
mod tls;

use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::py::clip;
use crate::t_dev::strip;
use crate::{catalog, proc, Out, Res, A};
use host::host;

pub fn run(id: &str, a: &A) -> Option<Res> {
    Some(match id {
        "net.dns" => dns(a),
        "net.tcp_check" => tcp_check(a),
        "net.tls_certificate" => tls_certificate(a),
        "net.http_head" => http::head(a),
        "net.ping" => ping(a),
        _ => return None,
    })
}

fn seconds(a: &A) -> Duration {
    Duration::from_secs_f64(a.float("timeout").unwrap_or(10.0))
}

fn port(a: &A) -> u16 {
    a.int("port").and_then(|p| p.try_into().ok()).unwrap_or(0)
}

/// `round((perf_counter() - started) * 1000, 1)`.
fn elapsed(started: Instant) -> f64 {
    format!("{:.1}", started.elapsed().as_secs_f64() * 1000.0).parse().unwrap_or(0.0)
}

/// Текст системной ошибки, как его печатает Python.
fn reason(e: &io::Error) -> String {
    if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) {
        return "timed out".into();
    }
    if let Some(e) = e.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) {
        return tls::reason(e);
    }
    let text = e.to_string();
    let Some(code) = e.raw_os_error() else { return text };
    let text = text.strip_suffix(&format!(" (os error {code})")).unwrap_or(&text);
    if cfg!(windows) {
        format!("[WinError {code}] {}", text.trim_end_matches(|c| c <= ' ' || c == '.'))
    } else {
        format!("[Errno {code}] {text}")
    }
}

fn lookup(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    match (host, port).to_socket_addrs() {
        Ok(found) => Ok(found.collect()),
        Err(e) => Err(match e.raw_os_error() {
            Some(code) => format!("[Errno {code}] getaddrinfo failed"),
            None => e.to_string(),
        }),
    }
}

/// `socket.create_connection`: адреса по очереди, ошибка — последняя.
fn connect(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, String> {
    let mut error = "getaddrinfo returns an empty list".to_string();
    for address in lookup(host, port)? {
        match TcpStream::connect_timeout(&address, timeout) {
            Ok(s) => {
                let _ = s.set_read_timeout(Some(timeout));
                let _ = s.set_write_timeout(Some(timeout));
                return Ok(s);
            }
            Err(e) => error = reason(&e),
        }
    }
    Err(error)
}

fn dns(a: &A) -> Res {
    let host = host(a.str("host"))?;
    let answers =
        lookup(&host, 0).map_err(|e| format!("DNS не смог разрешить «{host}»: {}", clip(&e, 240)))?;
    let mut found: Vec<(String, &str)> = vec![];
    for address in answers {
        let item = match address {
            SocketAddr::V4(v) => (v.ip().to_string(), "IPv4"),
            SocketAddr::V6(v) if v.scope_id() != 0 => (format!("{}%{}", v.ip(), v.scope_id()), "IPv6"),
            SocketAddr::V6(v) => (v.ip().to_string(), "IPv6"),
        };
        if !found.contains(&item) {
            found.push(item);
        }
    }
    if found.is_empty() {
        return Err(format!("DNS не вернул адресов IPv4 или IPv6 для «{host}»"));
    }
    let list = found.iter().map(|(ip, _)| ip.as_str()).collect::<Vec<_>>().join(", ");
    let items: Vec<_> = found.iter().map(|(ip, family)| json!({"address": ip, "family": family})).collect();
    Ok(Out::text(format!("DNS для «{host}»: {list}"))
        .table(&["Адрес", "Семейство"], found.iter().map(|(ip, family)| vec![json!(ip), json!(family)]).collect())
        .data(json!({"host": host, "addresses": items})))
}

fn tcp_check(a: &A) -> Res {
    let host = host(a.str("host"))?;
    let port = port(a);
    let started = Instant::now();
    let done = connect(&host, port, seconds(a));
    let ms = elapsed(started);
    Ok(match done {
        Ok(_) => Out::text(format!("Порт {port} на «{host}» доступен. Подключение заняло {ms:.1} мс."))
            .data(json!({"host": host, "port": port, "reachable": true, "elapsed_ms": ms})),
        Err(e) => {
            let e = clip(&e, 240);
            Out::text(format!("Порт {port} на «{host}» недоступен: {e}. Время: {ms:.1} мс."))
                .data(json!({"host": host, "port": port, "reachable": false, "elapsed_ms": ms, "error": e}))
        }
    })
}

fn tls_certificate(a: &A) -> Res {
    let host = host(a.str("host"))?;
    let (port, timeout) = (port(a), seconds(a));
    let failed = |e: String| format!("Не удалось установить TLS-соединение: {}", clip(&e, 240));
    let sock = connect(&host, port, timeout).map_err(failed)?;
    let stream = tls::handshake(&host, sock, timeout, tls::config().map_err(failed)?).map_err(|e| match e {
        tls::Failure::Certificate(e) => format!("Сертификат не прошёл проверку: {}", clip(&e, 240)),
        tls::Failure::Other(e) => failed(e),
    })?;
    tls::describe(&host, port, &stream.conn)
}

fn ping_host(value: &str) -> Result<String, String> {
    if strip(value).starts_with('-') {
        return Err("Имя узла не может начинаться с дефиса".into());
    }
    let host = host(value)?;
    let good = |c: u8| c.is_ascii_alphanumeric() || c == b'.' || c == b'-';
    if host.len() > 253 || !host.bytes().all(good) || host.contains("..") {
        return Err("Для ping укажите доменное имя или IPv4 без дополнительных параметров".into());
    }
    Ok(host)
}

fn ping_command(program: String, host: &str, count: i64, timeout: i64) -> Vec<String> {
    let (count, ms) = (count.to_string(), (timeout * 1000).to_string());
    let options = if cfg!(windows) {
        vec!["-n".into(), count, "-w".into(), ms]
    } else {
        let wait = if cfg!(target_os = "macos") { ms } else { timeout.to_string() };
        vec!["-n".into(), "-c".into(), count, "-W".into(), wait]
    };
    [vec![program], options, vec![host.into()]].concat()
}

/// Вывод консольной программы: UTF-8 или кодировка консоли Windows.
fn console_text(raw: &[u8]) -> String {
    let text = match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => oem_text(raw),
    };
    text.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(windows)]
fn oem_text(raw: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{GetOEMCP, MultiByteToWideChar};
    let len = raw.len().min(1 << 20) as i32;
    let mut wide = vec![0u16; len as usize];
    // SAFETY: длины входа и выхода переданы точно; знаков UTF-16 не больше, чем байтов
    let n = unsafe { MultiByteToWideChar(GetOEMCP(), 0, raw.as_ptr(), len, wide.as_mut_ptr(), len) };
    String::from_utf16_lossy(&wide[..n.max(0) as usize])
}

#[cfg(not(windows))]
fn oem_text(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

fn ping(a: &A) -> Res {
    let host = ping_host(a.str("host"))?;
    let program = catalog::find_program("ping").ok_or("Системная программа ping не найдена")?;
    let (count, timeout) = (a.int("count").unwrap_or(4), a.int("timeout").unwrap_or(5));
    let limit = Duration::from_secs((count * timeout + 10) as u64);
    let done = proc::run_tree(&ping_command(program, &host, count, timeout), limit, None, None);
    let done = done.map_err(|e| match e {
        proc::RunErr::Timeout => "ping не завершился за отведённое время".to_string(),
        proc::RunErr::Spawn(e) => format!("Не удалось запустить ping: {}", clip(&reason(&e), 240)),
    })?;
    let (mut output, errors) = (console_text(&done.stdout), console_text(&done.stderr));
    if !errors.is_empty() {
        output += &format!("\n{errors}");
    }
    Ok(ping_answer(&host, done.code.unwrap_or(-1), strip(&output), count))
}

fn ping_answer(host: &str, code: i32, output: &str, count: i64) -> Out {
    let cut = clip(output, 12_000);
    let output = if cut.len() < output.len() { cut + "\n… (вывод обрезан)" } else { cut };
    let mut text = if code == 0 {
        format!("Узел «{host}» отвечает на ping.")
    } else {
        format!("Узел «{host}» не ответил на ping (код {code}).")
    };
    if !output.is_empty() {
        text += &format!("\n{output}");
    }
    Out::text(text)
        .data(json!({"host": host, "success": code == 0, "returncode": code, "output": output, "count": count}))
}

#[cfg(test)]
mod tests;
