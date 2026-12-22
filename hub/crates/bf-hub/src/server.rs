//! Сетевой слой: слушатель, TLS по первому байту (ClientHello) или ответ 307 на https для простого http
//! (`HubServer.finish_request`), HTTP/1.1 с keep-alive и таймаутом 120 с, штатная остановка.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::app::App;
use crate::http::{BodyError, Req, Resp, MAX_BODY};

pub const SERVER_VERSION: &str = "BlackFoxHub/3.0";

/// Заголовки как у Python: байты значения — latin-1.
fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

async fn to_req(
    r: hyper::Request<Incoming>,
    peer: SocketAddr,
    tls: bool,
    shield: Option<&crate::shield_net::Peer>,
) -> Req {
    let method = r.method().as_str().to_string();
    let target = r
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| r.uri().to_string());
    let headers: Vec<(String, String)> = r
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), latin1(v.as_bytes())))
        .collect();
    let mut req = Req::new(&method, &target, headers, crate::net::peer_str(&peer), tls);
    if let Some(p) = shield {
        req.shield = true;
        req.shield_der = p.der.clone();
        req.shield_peer = p.identity.clone();
    }
    let te = req.header("Transfer-Encoding").is_some();
    let lengths: Vec<String> = req
        .header_all("Content-Length")
        .iter()
        .map(|s| s.to_string())
        .collect();
    let body = r.into_body();
    if te {
        req.body_error = Some(BodyError::TransferEncoding);
        return req;
    }
    if lengths.len() > 1 {
        req.body_error = Some(BodyError::DuplicateLength);
        return req;
    }
    let n: u64 = match lengths.first() {
        None => 0,
        Some(s) => match s.trim().parse::<i64>() {
            Ok(n) if n >= 0 => n as u64,
            _ => {
                req.body_error = Some(BodyError::BadLength);
                return req;
            }
        },
    };
    if n > MAX_BODY {
        req.body_error = Some(BodyError::TooLarge);
        return req;
    }
    if n > 0 {
        match Limited::new(body, MAX_BODY as usize).collect().await {
            Ok(b) => {
                req.body = b.to_bytes().to_vec();
                if req.body.len() as u64 != n {
                    req.body_error = Some(BodyError::Incomplete);
                }
            }
            Err(_) => req.body_error = Some(BodyError::Incomplete),
        }
    }
    req
}

/// Тело ответа: целиком в памяти или отрезок файла, который читается кусками по 256 КБ.
pub(crate) enum HubBody {
    Full(Full<Bytes>),
    File(FileBody),
    Stream(tokio::sync::mpsc::Receiver<std::io::Result<Bytes>>),
}

/// Поток тела читается в отдельном потоке ОС порциями по 64 КБ (ответ приложения может идти долго: SSE).
fn stream_body(mut reader: Box<dyn std::io::Read + Send>) -> HubBody {
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let _ = std::thread::Builder::new()
        .name("resp-stream".into())
        .spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => {
                        if tx
                            .blocking_send(Ok(Bytes::copy_from_slice(&buf[..n])))
                            .is_err()
                        {
                            return; // клиент ушёл
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = tx.blocking_send(Err(e));
                        return;
                    }
                }
            }
        });
    HubBody::Stream(rx)
}

pub(crate) struct FileBody {
    remaining: u64,
    file: tokio::fs::File,
    buf: Vec<u8>,
}

impl hyper::body::Body for HubBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, std::io::Error>>> {
        use std::task::Poll;
        match self.get_mut() {
            HubBody::Full(f) => std::pin::Pin::new(f)
                .poll_frame(cx)
                .map_err(|never| match never {}),
            HubBody::Stream(rx) => rx
                .poll_recv(cx)
                .map(|o| o.map(|r| r.map(hyper::body::Frame::data))),
            HubBody::File(fb) => {
                if fb.remaining == 0 {
                    return Poll::Ready(None);
                }
                let want = fb.remaining.min(256 * 1024) as usize;
                if fb.buf.len() < want {
                    fb.buf.resize(want, 0);
                }
                let mut rb = tokio::io::ReadBuf::new(&mut fb.buf[..want]);
                match tokio::io::AsyncRead::poll_read(std::pin::Pin::new(&mut fb.file), cx, &mut rb)
                {
                    Poll::Pending => Poll::Pending,
                    Poll::Ready(Err(e)) => Poll::Ready(Some(Err(e))),
                    Poll::Ready(Ok(())) => {
                        let n = rb.filled().len();
                        if n == 0 {
                            // файл стал короче, чем обещал Content-Length: обрываем соединение, а не тянем время
                            return Poll::Ready(Some(Err(std::io::Error::new(
                                std::io::ErrorKind::UnexpectedEof,
                                "файл укоротился во время выдачи",
                            ))));
                        }
                        fb.remaining -= n as u64;
                        Poll::Ready(Some(Ok(hyper::body::Frame::data(Bytes::copy_from_slice(
                            rb.filled(),
                        )))))
                    }
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            HubBody::Full(f) => f.is_end_stream(),
            HubBody::File(fb) => fb.remaining == 0,
            HubBody::Stream(_) => false,
        }
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        match self {
            HubBody::Full(f) => f.size_hint(),
            HubBody::File(fb) => hyper::body::SizeHint::with_exact(fb.remaining),
            HubBody::Stream(_) => hyper::body::SizeHint::default(),
        }
    }
}

fn to_hyper(mut r: Resp) -> hyper::Response<HubBody> {
    let mut b = hyper::Response::builder().status(r.status);
    b = b.header("Server", SERVER_VERSION);
    for (k, v) in &r.headers {
        // значения — latin-1 (как пишет Python); не-latin-1 символы уходят как UTF-8 байты
        let bytes: Vec<u8> = if v.chars().all(|c| (c as u32) < 256) {
            v.chars().map(|c| c as u8).collect()
        } else {
            v.as_bytes().to_vec()
        };
        if let Ok(hv) = hyper::header::HeaderValue::from_bytes(&bytes) {
            b = b.header(k.as_str(), hv);
        }
    }
    if let Some(reader) = r.stream.take() {
        return b
            .body(stream_body(reader))
            .unwrap_or_else(|_| hyper::Response::new(HubBody::Full(Full::new(Bytes::new()))));
    }
    let body = match r.file.map(|b| *b) {
        Some((mut f, start, len)) => {
            use std::io::Seek;
            match f.seek(std::io::SeekFrom::Start(start)) {
                Ok(_) => HubBody::File(FileBody {
                    remaining: len,
                    file: tokio::fs::File::from_std(f),
                    buf: Vec::new(),
                }),
                // заголовки уже обещали длину: пустое тело оборвёт соединение у клиента, а не подсунет чужие байты
                Err(_) => HubBody::Full(Full::new(Bytes::new())),
            }
        }
        None => HubBody::Full(Full::new(Bytes::from(r.body))),
    };
    b.body(body)
        .unwrap_or_else(|_| hyper::Response::new(HubBody::Full(Full::new(Bytes::new()))))
}

pub(crate) async fn serve_conn<S>(
    app: Arc<App>,
    io: S,
    peer: SocketAddr,
    tls: bool,
    shield: Option<crate::shield_net::Peer>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let shield = shield.map(Arc::new);
    let svc = service_fn(move |r: hyper::Request<Incoming>| {
        let app = app.clone();
        let shield = shield.clone();
        async move {
            let mut r = r;
            let on_upgrade = r
                .headers()
                .get(hyper::header::UPGRADE)
                .is_some()
                .then(|| hyper::upgrade::on(&mut r));
            let req = to_req(r, peer, tls, shield.as_deref()).await;
            let resp = tokio::task::spawn_blocking(move || {
                let app2 = app.clone();
                // контур: отзыв сертификата действует и на уже открытом соединении (строже Python — там только
                // при рукопожатии)
                if let Some(r) = crate::shield_net::recheck(&app2, &req) {
                    return r;
                }
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::handler::handle(&app2, &req)
                })) {
                    Ok(r) => r,
                    Err(p) => {
                        let what = p
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                            .unwrap_or_default();
                        let body = app.internal_error(
                            &req,
                            &format!("panic: {}", crate::util::clip(&what, 160)),
                            "",
                        );
                        let mut r = Resp::json(500, &body);
                        crate::handler::end_headers(&app, &req, &mut r);
                        r
                    }
                }
            })
            .await
            .unwrap_or_else(|_| {
                Resp::json(500, &serde_json::json!({"error": "Внутренняя ошибка хаба"}))
            });
            let mut resp = resp;
            if let (Some(t), Some(up)) = (resp.tunnel.take(), on_upgrade) {
                if resp.status == 101 {
                    tokio::spawn(tunnel(up, *t));
                }
            }
            Ok::<_, Infallible>(to_hyper(resp))
        }
    });
    let mut b = http1::Builder::new();
    // Имена заголовков ответа как у Python (`Content-Type`, `Cache-Control`); hyper иначе пишет строчными.
    b.timer(TokioTimer::new())
        .title_case_headers(true)
        .keep_alive(true)
        .header_read_timeout(Duration::from_secs(120))
        .max_buf_size(1 << 20);
    let _ = b
        .serve_connection(TokioIo::new(io), svc)
        .with_upgrades()
        .await;
}

/// Туннель после 101 (WebSocket за шлюзом /x/): байты в обе стороны, пока `alive()` разрешает; потом оба конца
/// закрываются (`_app_tunnel`).
async fn tunnel(up: hyper::upgrade::OnUpgrade, t: crate::http::Tunnel) {
    let Ok(upgraded) = up.await else {
        return;
    };
    let mut client = TokioIo::new(upgraded);
    if t.upstream.set_nonblocking(true).is_err() {
        return;
    }
    let Ok(mut upstream) = TcpStream::from_std(t.upstream) else {
        return;
    };
    if !t.pending.is_empty() && client.write_all(&t.pending).await.is_err() {
        return;
    }
    let alive = t.alive.clone();
    let watch = async move {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let a = alive.clone();
            if !tokio::task::spawn_blocking(move || a())
                .await
                .unwrap_or(false)
            {
                return;
            }
        }
    };
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
        _ = watch => {}
    }
    let _ = upstream.shutdown().await;
    let _ = client.shutdown().await;
}

/// Простой http на TLS-порт: 307 на https-адрес хаба.
async fn redirect_plain(app: Arc<App>, mut s: TcpStream) {
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(10), s.read(&mut buf))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(0);
    let line = latin1(&buf[..n]);
    let line = line.split("\r\n").next().unwrap_or("");
    let parts: Vec<&str> = line.split(' ').collect();
    let path = if parts.len() > 1 && parts[1].starts_with('/') {
        parts[1]
    } else {
        "/"
    };
    let target = format!("{}{path}", app.hub_public_url(""));
    let body = format!("Хаб работает по HTTPS: {target}");
    let head = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes()).await;
    let _ = s.write_all(body.as_bytes()).await;
    let _ = s.shutdown().await;
}

pub fn tls_acceptor(cert: &str, key: &str) -> Result<tokio_rustls::TlsAcceptor, String> {
    let certs: Vec<_> = rustls_pemfile::certs(&mut std::io::BufReader::new(
        std::fs::File::open(cert).map_err(|e| format!("{cert}: {e}"))?,
    ))
    .collect::<Result<_, _>>()
    .map_err(|e| format!("{cert}: {e}"))?;
    let key = rustls_pemfile::private_key(&mut std::io::BufReader::new(
        std::fs::File::open(key).map_err(|e| format!("{key}: {e}"))?,
    ))
    .map_err(|e| format!("{key}: {e}"))?
    .ok_or_else(|| format!("{key}: закрытого ключа нет"))?;
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| e.to_string())?;
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(cfg)))
}

pub async fn run(
    app: Arc<App>,
    listener: TcpListener,
    tls: Option<tokio_rustls::TlsAcceptor>,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        let (sock, peer) = tokio::select! {
            r = listener.accept() => match r {
                Ok(x) => x,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
            _ = stop.changed() => return,
        };
        let _ = sock.set_nodelay(true);
        let app = app.clone();
        let tls = tls.clone();
        tokio::spawn(async move {
            match tls {
                None => serve_conn(app, sock, peer, false, None).await,
                Some(acc) => {
                    let mut first = [0u8; 1];
                    let peeked =
                        tokio::time::timeout(Duration::from_secs(10), sock.peek(&mut first)).await;
                    match peeked {
                        Ok(Ok(1)) if first[0] == 0x16 => {
                            match tokio::time::timeout(Duration::from_secs(10), acc.accept(sock))
                                .await
                            {
                                Ok(Ok(s)) => serve_conn(app, s, peer, true, None).await,
                                Ok(Err(e)) => println!(
                                    "[~] {}: TLS: {}",
                                    peer.ip(),
                                    crate::util::clip(&e.to_string(), 90)
                                ),
                                Err(_) => {}
                            }
                        }
                        Ok(Ok(1)) => redirect_plain(app, sock).await,
                        _ => {}
                    }
                }
            }
        });
    }
}
