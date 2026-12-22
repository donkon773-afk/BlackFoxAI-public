//! POST /api/security/tls (hub_parts/19_auth_security.py `r_security_tls`; 18_post_handlers.py `find_openssl`,
//! `hub_san_names`, `make_self_signed`): сертификат Tailscale, самоподписанный сертификат, свои файлы, статус.
//! Самоподписанный выпускает сам хаб на чистом Rust (rcgen на ring) — в Python это делала внешняя программа openssl.
//! Пути получения сертификата (решение пользователя: без сторонних провайдеров, Tailscale — исключение): свой
//! самоподписанный, `tailscale cert` (*.ts.net) и `set` — файлы, уже лежащие на диске хаба (хаб сам ничего не скачивает).
//! ЦС Shield выпускает сертификаты контура (shield.rs). ACME и внешних УЦ в хабе нет.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

use crate::api::Ctx;
use crate::http::Resp;
use crate::net::{run_timeout, tailscale_cmd, tailscale_status};

/// `find_openssl()`.
pub(crate) fn find_openssl() -> Option<String> {
    let cands = [
        "openssl",
        r"C:\Program Files\Git\usr\bin\openssl.exe",
        r"C:\Program Files\Git\mingw64\bin\openssl.exe",
        "/usr/bin/openssl",
        "/opt/homebrew/bin/openssl",
        "/usr/local/opt/openssl/bin/openssl",
    ];
    for c in cands {
        if Path::new(c).exists() {
            return Some(c.into());
        }
        if !c.contains(['/', '\\']) {
            if let Some(paths) = std::env::var_os("PATH") {
                for d in std::env::split_paths(&paths) {
                    for ext in ["", ".exe"] {
                        if d.join(format!("{c}{ext}")).is_file() {
                            return Some(c.into());
                        }
                    }
                }
            }
        }
    }
    None
}

/// `_run(cmd, timeout)` -> (код, stdout, stderr); не падает.
fn run(prog: &str, args: &[&str], secs: u64) -> (i32, String, String) {
    let mut c = Command::new(prog);
    c.args(args);
    match run_timeout(c, Duration::from_secs(secs)) {
        Some(o) => (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into(),
            String::from_utf8_lossy(&o.stderr).into(),
        ),
        None => (-1, String::new(), format!("timeout: {prog}")),
    }
}

fn ts_dns_name(ts: &Value) -> String {
    ts.pointer("/self/dns_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim_end_matches('.')
        .to_string()
}

fn is_ipish(s: &str) -> bool {
    (!s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '.')) || s.contains(':')
}

/// `hub_san_names()`: все имена и адреса хаба для сертификата. -> (dns по порядку, ips по возрастанию).
/// Имя туннеля, не являющееся адресом, Python добавлял в список через `.add` и падал; здесь оно идёт в dns.
fn hub_san_names(app: &crate::app::App) -> (Vec<String>, Vec<String>) {
    let mut dns = vec![crate::net::hostname().to_lowercase(), "localhost".into()];
    let mut ips = std::collections::BTreeSet::new();
    let ts = tailscale_status();
    let name = ts_dns_name(&ts);
    if !name.is_empty() {
        dns.push(name.clone());
        dns.push(name.split('.').next().unwrap_or("").to_string());
    }
    for ip in ts
        .pointer("/self/ips")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        ips.insert(ip.to_string());
    }
    ips.extend(crate::nodes::host_ips());
    ips.insert("127.0.0.1".to_string());
    ips.insert("::1".to_string());
    let tunnel = crate::util::str_or_empty(app.cfg().settings.pointer("/connection/tunnel_host"));
    if !tunnel.is_empty() {
        if is_ipish(&tunnel) {
            ips.insert(tunnel);
        } else {
            dns.push(tunnel);
        }
    }
    let mut seen = std::collections::HashSet::new();
    dns.retain(|d| !d.is_empty() && seen.insert(d.clone()));
    (dns, ips.into_iter().collect())
}

/// `make_self_signed(days)` -> (cert, key, info). Выпуск — на чистом Rust (rcgen на ring), без внешнего openssl:
/// ключ ECDSA P-256 (в Python — RSA 2048 через openssl), те же имена, `keyUsage=digitalSignature,keyEncipherment`,
/// `extendedKeyUsage=serverAuth`. Сертификат выпускает сам хаб — внешних УЦ нет. ЦС Shield для этого не годится
/// намеренно: он ограничен адресами тейлнета/LAN и зоной `.blackfox.internal` (nameConstraints), а у веб-сертификата
/// хаба — имя ПК, `localhost` и имя туннеля.
fn make_self_signed(app: &crate::app::App, days: u32) -> Result<(String, String, Value), String> {
    use rcgen::{
        CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
        KeyUsagePurpose, SanType, PKCS_ECDSA_P256_SHA256,
    };
    use sha2::{Digest, Sha256};
    let certs = app.data_dir.join("certs");
    let _ = std::fs::create_dir_all(&certs);
    let (dns, ips) = hub_san_names(app);
    let cn = dns
        .first()
        .cloned()
        .unwrap_or_else(|| "blackfox-hub".into());
    let (crt, key) = (
        certs.join("hub-selfsigned.crt"),
        certs.join("hub-selfsigned.key"),
    );
    let (crt_s, key_s) = (
        crt.to_string_lossy().to_string(),
        key.to_string_lossy().to_string(),
    );
    let kp =
        KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|e| format!("ключ P-256: {e}"))?;
    let mut params = CertificateParams::new(Vec::<String>::new()).map_err(|e| e.to_string())?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, cn.as_str());
    dn.push(DnType::OrganizationName, "BlackFox AI Workstation");
    params.distinguished_name = dn;
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    for d in &dns {
        if let Ok(name) = d.clone().try_into() {
            params.subject_alt_names.push(SanType::DnsName(name));
        }
    }
    for i in &ips {
        if let Ok(a) = i.parse() {
            params.subject_alt_names.push(SanType::IpAddress(a));
        }
    }
    let t = time::OffsetDateTime::now_utc();
    params.not_before = t;
    params.not_after = t + time::Duration::days(i64::from(days));
    let mut serial = crate::util::random_bytes(16);
    serial[0] = (serial[0] & 0x7f).max(1);
    params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
    let cert = params
        .self_signed(&kp)
        .map_err(|e| format!("выпуск сертификата: {e}"))?;
    let pem = crate::shield::lf(cert.pem());
    let kpem = crate::shield::lf(kp.serialize_pem());
    bf_store::write_atomic(&key, kpem.as_bytes(), true).map_err(|e| format!("{key_s}: {e}"))?;
    let _ = crate::shield::restrict(&key);
    bf_store::write_atomic(&crt, pem.as_bytes(), false).map_err(|e| format!("{crt_s}: {e}"))?;
    let fingerprint = Sha256::digest(cert.der())
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    Ok((
        crt_s,
        key_s,
        json!({"cn": cn, "dns": dns, "ips": ips, "fingerprint": fingerprint, "days": days}),
    ))
}

/// `pem_file_has(path, marker)`: начало файла содержит метку PEM.
fn pem_file_has(path: &str, marker: &[u8]) -> bool {
    use std::io::Read;
    let mut buf = vec![0u8; 65536];
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let n = f.read(&mut buf).unwrap_or(0);
    buf[..n].windows(marker.len()).any(|w| w == marker)
}

fn port(app: &crate::app::App) -> String {
    crate::util::py_str(
        app.cfg()
            .settings
            .pointer("/connection/port")
            .unwrap_or(&Value::Null),
    )
}

pub fn r_security_tls(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let action = body
        .get("action")
        .map(crate::util::py_str)
        .unwrap_or_else(|| "status".into());
    let ip = c.ip().to_string();
    match action.as_str() {
        "tailscale_cert" => {
            let name = ts_dns_name(&tailscale_status());
            if name.is_empty() {
                return c.ok(
                    400,
                    json!({"error": "Не удалось определить DNS-имя Tailscale (MagicDNS выключен?)"}),
                );
            }
            let Some(cmd) = tailscale_cmd() else {
                return c.ok(400, json!({"error": "tailscale CLI не найден"}));
            };
            let certs = c.app.data_dir.join("certs");
            let _ = std::fs::create_dir_all(&certs);
            let (crt, key) = (
                certs.join(format!("{name}.crt")),
                certs.join(format!("{name}.key")),
            );
            let (crt_s, key_s) = (
                crt.to_string_lossy().to_string(),
                key.to_string_lossy().to_string(),
            );
            let (rc, out, err) = run(
                &cmd,
                &["cert", "--cert-file", &crt_s, "--key-file", &key_s, &name],
                120,
            );
            if rc != 0 || !crt.exists() {
                let raw = if !err.is_empty() { err } else { out };
                let raw = raw.trim();
                let mut msg = crate::util::clip(
                    if raw.is_empty() {
                        "tailscale cert не выполнен"
                    } else {
                        raw
                    },
                    400,
                );
                if msg.contains("does not support") || msg.to_lowercase().contains("not enabled") {
                    msg = "Tailscale: для этого тейлнета не включены HTTPS-сертификаты".into();
                }
                return c.ok(
                    400,
                    json!({"error": msg, "hint": "Откройте https://login.tailscale.com/admin/dns и включите HTTPS Certificates для тейлнета, \
затем повторите. Пока это не включено — используйте самоподписанный сертификат.",
                        "admin_url": "https://login.tailscale.com/admin/dns", "dns_name": name, "can_self_sign": true}),
                );
            }
            if let Err(e) = c.app.update_settings(
                &json!({"security": {"tls": {"enabled": true, "cert": crt_s, "key": key_s}}}),
            ) {
                return c.ok(500, json!({"error": e}));
            }
            c.app.audit("tls_cert_issued", &ip, &name, "super_admin");
            let url = format!("https://{name}:{}", port(c.app));
            c.ok(
                200,
                json!({"status": "ok", "dns_name": name, "cert": crt_s, "restart_required": true, "url": url}),
            )
        }
        "self_signed" => {
            let (crt, key, info) = match make_self_signed(c.app, 825) {
                Ok(x) => x,
                Err(e) => return c.ok(400, json!({"error": e})),
            };
            if let Err(e) = c.app.update_settings(
                &json!({"security": {"tls": {"enabled": true, "cert": crt, "key": key}}}),
            ) {
                return c.ok(500, json!({"error": e}));
            }
            c.app.audit(
                "tls_self_signed",
                &ip,
                info["cn"].as_str().unwrap_or(""),
                "super_admin",
            );
            let p = port(c.app);
            let mut urls: Vec<String> = info["dns"]
                .as_array()
                .into_iter()
                .flatten()
                .take(3)
                .filter_map(Value::as_str)
                .map(|d| format!("https://{d}:{p}"))
                .collect();
            urls.extend(
                info["ips"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|i| !i.contains(':'))
                    .take(3)
                    .map(|i| format!("https://{i}:{p}")),
            );
            c.ok(
                200,
                json!({"status": "ok", "self_signed": true, "cert": crt, "info": info, "restart_required": true, "urls": urls,
                    "note": "Сертификат самоподписанный: канал шифруется, но браузер предупредит о доверии, пока сертификат не установлен на устройстве."}),
            )
        }
        "download_cert" => {
            let cert = crate::util::str_or_empty(
                c.app.sec_settings().get("tls").and_then(|t| t.get("cert")),
            );
            if cert.is_empty() || !Path::new(&cert).is_file() {
                return c.ok(404, json!({"error": "Сертификат не найден"}));
            }
            if !pem_file_has(&cert, b"-----BEGIN CERTIFICATE-----") {
                return c.ok(
                    400,
                    json!({"error": "Файл по пути сертификата не похож на сертификат PEM"}),
                );
            }
            let Ok(pem) = std::fs::read_to_string(&cert) else {
                return Resp::json(500, &json!({"error": "internal_error"}));
            };
            let filename = Path::new(&cert)
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_default();
            c.ok(
                200,
                json!({"status": "ok", "filename": filename, "pem": pem}),
            )
        }
        "set" => {
            if let Some(denied) = c.app.require_super(c.req, true, "настройки TLS") {
                return denied;
            }
            let field = |k: &str| crate::util::str_or_empty(body.get(k)).trim().to_string();
            let (cert, key) = (field("cert"), field("key"));
            if !cert.is_empty() && !Path::new(&cert).is_file() {
                return c.ok(400, json!({"error": "Файл сертификата не найден"}));
            }
            if !key.is_empty() && !Path::new(&key).is_file() {
                return c.ok(400, json!({"error": "Файл ключа не найден"}));
            }
            if !cert.is_empty() && !pem_file_has(&cert, b"-----BEGIN CERTIFICATE-----") {
                return c.ok(
                    400,
                    json!({"error": "Файл сертификата не похож на сертификат PEM"}),
                );
            }
            if !key.is_empty() && !pem_file_has(&key, b"PRIVATE KEY-----") {
                return c.ok(
                    400,
                    json!({"error": "Файл ключа не похож на закрытый ключ PEM"}),
                );
            }
            let enabled = crate::util::truthy(body.get("enabled"));
            if let Err(e) = c.app.update_settings(
                &json!({"security": {"tls": {"enabled": enabled, "cert": cert, "key": key}}}),
            ) {
                return c.ok(500, json!({"error": e}));
            }
            c.app.audit("tls_settings", &ip, &cert, "super_admin");
            c.ok(200, json!({"status": "ok", "restart_required": true}))
        }
        _ => {
            let (dns, ips) = hub_san_names(c.app);
            let tls = c
                .app
                .sec_settings()
                .get("tls")
                .filter(|t| t.is_object())
                .cloned()
                .unwrap_or(json!({}));
            c.ok(
                200,
                json!({"tls": tls, "tailscale_dns": ts_dns_name(&tailscale_status()),
                    "openssl": true, "names": dns, "ips": ips}),
            )
        }
    }
}
