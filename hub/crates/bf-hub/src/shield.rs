//! Контур Shield: ЦС кластера, выпуск и отзыв сертификатов, TLS-настройки (shield.py `ShieldCA`, `server_context`,
//! `client_context`, `identity_of`; docs/SHIELD.md).
//!
//! Файлы — те же, что у Python-хаба: `<data>/shield/{ca.key, ca.crt, hub.key, hub.crt, registry.json}`; Python и Rust
//! читают ЦС друг друга. Выпуск — на чистом Rust (rcgen на ring) вместо openssl CLI, с теми же расширениями:
//! ЦС — ECDSA P-256, `basicConstraints=critical,CA:TRUE,pathlen:0`, `keyUsage=critical,keyCertSign,cRLSign`,
//! `nameConstraints=critical` (сети тейлнета, частные, loopback, `.blackfox.internal`); лист — P-256,
//! `basicConstraints=critical,CA:FALSE`, `keyUsage=critical,digitalSignature`, `extendedKeyUsage=serverAuth,clientAuth`,
//! CN — личность (`hub`, `node:<ключ>`). Ключ узла выдаётся зашифрованным (PKCS#8 PBES2: PBKDF2-SHA256 + AES-256-CBC,
//! как `openssl genpkey -aes-256-cbc`) и на хабе не остаётся.
//!
//! Реестр выданных сертификатов — список отзыва: сервер контура сверяет сертификат клиента с ним на каждом
//! соединении и (строже Python) на каждом запросе.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    NameConstraints, SanType, SerialNumber, PKCS_ECDSA_P256_SHA256,
};
use serde_json::{json, Value};

use crate::app::App;
use crate::util::{as_int, now, now_iso, truthy};

pub use bf_proto::shield::{HUB_IDENTITY, MAGIC};

pub const DEFAULT_HUB_PORT: i64 = 8767;
pub const DEFAULT_NODE_PORT: i64 = 8768;
pub const CA_DAYS: i64 = 3650;
pub const LEAF_DAYS: i64 = 825;
/// Сертификат узла (Bastion Э4): узел сам продлевает его после 2/3 срока.
pub const NODE_LEAF_DAYS: i64 = 90;
/// Итерации PBKDF2 зашифрованного ключа узла — как у `openssl genpkey -aes-256-cbc` (пароль — 256 случайных бит).
const KEY_PBKDF2_ITERS: u32 = 2048;

/// Операции с ЦС и реестром — по одной (`ShieldCA.lock`).
static CA_LOCK: Mutex<()> = Mutex::new(());

fn ca_lock() -> std::sync::MutexGuard<'static, ()> {
    CA_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- пути и состояние -----------------------------------------------------------------------------------------

pub struct Paths {
    pub dir: PathBuf,
    pub ca_key: PathBuf,
    pub ca_crt: PathBuf,
    pub hub_key: PathBuf,
    pub hub_crt: PathBuf,
    pub reg: PathBuf,
}

pub fn paths(app: &App) -> Paths {
    let dir = app.data_dir.join("shield");
    Paths {
        ca_key: dir.join("ca.key"),
        ca_crt: dir.join("ca.crt"),
        hub_key: dir.join("hub.key"),
        hub_crt: dir.join("hub.crt"),
        reg: dir.join("registry.json"),
        dir,
    }
}

/// Настройки контура (`shield_cfg()`).
pub fn cfg(app: &App) -> Value {
    app.cfg()
        .settings
        .pointer("/security/shield")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// `int(shield_cfg().get(k, d))`.
pub fn cfg_port(app: &App, k: &str, d: i64) -> i64 {
    let c = cfg(app);
    match c.get(k) {
        None => d,
        Some(v) => as_int(Some(v)).unwrap_or(d),
    }
}

/// Узлы локальной сети с отдельным входом в контур (`security.shield.lan_peers`): точные частные IPv4 машин,
/// которым Tailscale не ставится. Для них хаб открывает порт контура ещё и на своём адресе в их сети, пускает на
/// него только эти адреса и только по TLS контура; фильтр сети хаба пропускает их только на порту контура.
pub fn lan_peers(app: &App) -> Vec<std::net::Ipv4Addr> {
    parse_lan_peers(cfg(app).get("lan_peers"))
}

/// Разбор списка: только частные IPv4 (10/8, 172.16/12, 192.168/16), без повторов; прочее отбрасывается.
pub fn parse_lan_peers(v: Option<&Value>) -> Vec<std::net::Ipv4Addr> {
    let mut out = Vec::new();
    for s in v.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if let Ok(ip) = s.trim().parse::<std::net::Ipv4Addr>() {
            if ip.is_private() && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

/// Адрес — узел локальной сети с отдельным входом.
pub fn is_lan_peer(app: &App, ip: &str) -> bool {
    crate::net::plain_ip(ip)
        .parse::<std::net::Ipv4Addr>()
        .is_ok_and(|ip| lan_peers(app).contains(&ip))
}

pub fn hub_port(app: &App) -> i64 {
    cfg_port(app, "port", DEFAULT_HUB_PORT)
}

pub fn node_port(app: &App) -> i64 {
    cfg_port(app, "node_port", DEFAULT_NODE_PORT)
}

/// `ShieldCA.exists()`: ключ и сертификат ЦС на диске.
pub fn ca_exists(app: &App) -> bool {
    let p = paths(app);
    p.ca_key.is_file() && p.ca_crt.is_file()
}

/// `shield_on()`: контур включён в настройках, ЦС и сертификат хаба на диске.
pub fn shield_on(app: &App) -> bool {
    truthy(cfg(app).get("enabled")) && ca_exists(app) && paths(app).hub_crt.is_file()
}

pub fn ca_pem(app: &App) -> String {
    lf(std::fs::read_to_string(paths(app).ca_crt).unwrap_or_default())
}

/// PEM с концами строк `\n`, как у Python-хаба. rcgen на Windows пишет `\r\n`, а узел сохраняет PEM в текстовом
/// режиме — получалось `\r\r\n`, и OpenSSL узла не находил сертификат («no start line»).
pub fn lf(pem: String) -> String {
    if pem.contains('\r') {
        pem.replace("\r\n", "\n")
    } else {
        pem
    }
}

/// Отпечаток ЦС (SHA-256 DER, 64 hex) или "".
pub fn pin(app: &App) -> String {
    let pem = ca_pem(app);
    if pem.is_empty() {
        return String::new();
    }
    bf_proto::shield::cert_pin(pem.as_bytes()).unwrap_or_default()
}

pub fn cert_pin_pem(pem: &str) -> String {
    bf_proto::shield::cert_pin(pem.as_bytes()).unwrap_or_default()
}

/// Реестр выданных сертификатов; не читается — пустой (`ShieldCA.registry`).
pub fn registry(app: &App) -> Value {
    match bf_store::read_json(&paths(app).reg) {
        Ok(Some(v)) if v.is_object() => v,
        _ => json!({"certs": {}}),
    }
}

fn save_registry(app: &App, reg: &Value) -> Result<(), String> {
    bf_store::write_json(&paths(app).reg, reg, bf_store::Layout::Indent(2), false)
        .map_err(|e| e.to_string())
}

// ---- права на секретные файлы (shield._restrict) ---------------------------------------------------------------

#[cfg(windows)]
pub(crate) fn current_sid() -> Result<String, String> {
    static SID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(s) = SID.get() {
        return Ok(s.clone());
    }
    let mut c = std::process::Command::new("whoami");
    c.args(["/user", "/fo", "csv", "/nh"]);
    let out = crate::net::run_timeout(c, std::time::Duration::from_secs(10))
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    let sid = out
        .trim()
        .rsplit(',')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"')
        .to_string();
    if !sid.starts_with("S-1-") {
        return Err("не удалось определить SID текущей учётной записи (whoami /user)".into());
    }
    let _ = SID.set(sid.clone());
    Ok(sid)
}

/// Доступ к секретному файлу — только текущей учётной записи (в Windows — по SID эффективного токена, а не по
/// USERNAME). Ошибка — отказ: оставить ключ с унаследованными правами хуже, чем не включить контур.
pub fn restrict(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let sid = current_sid()?;
        let mut c = std::process::Command::new("icacls");
        c.arg(path)
            .args(["/inheritance:r", "/grant:r", &format!("*{sid}:F")]);
        let out = crate::net::run_timeout(c, std::time::Duration::from_secs(10));
        match out {
            Some(o) if o.status.success() => Ok(()),
            Some(o) => Err(format!(
                "icacls не ограничил доступ к {}: {}",
                path.file_name().unwrap_or_default().to_string_lossy(),
                crate::util::clip(
                    format!(
                        "{}{}",
                        String::from_utf8_lossy(&o.stdout),
                        String::from_utf8_lossy(&o.stderr)
                    )
                    .trim(),
                    200
                )
            )),
            None => Err(format!(
                "icacls не ограничил доступ к {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )),
        }
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// Записать секретный файл: сразу с правами только владельца (Unix), затем `restrict`.
fn write_secret(path: &Path, text: &str) -> Result<(), String> {
    bf_store::write_atomic(path, text.as_bytes(), true).map_err(|e| e.to_string())?;
    restrict(path)
}

// ---- адреса и имена ----------------------------------------------------------------------------------------------

/// `_ip_ok`: адрес из сетей, разрешённых ЦС (тейлнет, частные, loopback).
pub fn ip_ok(ip: &str) -> bool {
    let Ok(a) = ip.parse::<std::net::IpAddr>() else {
        return false;
    };
    match a {
        std::net::IpAddr::V4(v) => {
            let n = u32::from(v);
            [
                (0x6440_0000u32, 10u32),
                (0x0a00_0000, 8),
                (0xac10_0000, 12),
                (0xc0a8_0000, 16),
                (0x7f00_0000, 8),
            ]
            .iter()
            .any(|&(net, bits)| (n >> (32 - bits)) == (net >> (32 - bits)))
        }
        std::net::IpAddr::V6(v) => {
            let s = v.segments();
            v.is_loopback() || (s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0)
        }
    }
}

fn permitted() -> Vec<GeneralSubtree> {
    let v4 = |a: [u8; 4], m: [u8; 4]| GeneralSubtree::IpAddress(CidrSubnet::V4(a, m));
    let mut ts6 = [0u8; 16];
    ts6[..6].copy_from_slice(&[0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0]);
    let mut ts6m = [0u8; 16];
    ts6m[..6].copy_from_slice(&[0xff; 6]);
    let mut one = [0u8; 16];
    one[15] = 1;
    vec![
        v4([100, 64, 0, 0], [255, 192, 0, 0]),
        v4([10, 0, 0, 0], [255, 0, 0, 0]),
        v4([172, 16, 0, 0], [255, 240, 0, 0]),
        v4([192, 168, 0, 0], [255, 255, 0, 0]),
        v4([127, 0, 0, 0], [255, 0, 0, 0]),
        GeneralSubtree::IpAddress(CidrSubnet::V6(ts6, ts6m)),
        GeneralSubtree::IpAddress(CidrSubnet::V6(one, [0xff; 16])),
        GeneralSubtree::DnsName("blackfox.internal".into()),
    ]
}

fn identity_ok(identity: &str) -> bool {
    !identity.is_empty()
        && identity.len() <= 64
        && identity
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

fn serial() -> SerialNumber {
    let mut b = crate::util::random_bytes(16);
    b[0] &= 0x7f; // положительное число
    if b[0] == 0 {
        b[0] = 0x01;
    }
    SerialNumber::from_slice(&b)
}

fn dn(cn: &str) -> DistinguishedName {
    let mut d = DistinguishedName::new();
    d.push(DnType::OrganizationName, "BlackFox");
    d.push(DnType::CommonName, cn);
    d
}

fn new_key() -> Result<KeyPair, String> {
    KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|e| format!("ключ P-256: {e}"))
}

/// Закрытый ключ, зашифрованный паролем (PKCS#8 PBES2, «ENCRYPTED PRIVATE KEY»): читается `ssl.load_cert_chain(password=)`
/// и `openssl pkey -passin`.
fn encrypt_key(key: &KeyPair, pass: &str) -> Result<String, String> {
    use pkcs8::der::Decode;
    if pass.is_empty() || pass.contains(['\n', '\r']) {
        return Err("пароль ключа: непустая строка без переводов строки".into());
    }
    let der = key.serialize_der();
    let pki = pkcs8::PrivateKeyInfo::from_der(&der).map_err(|e| e.to_string())?;
    let salt = crate::util::random_bytes(16);
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&crate::util::random_bytes(16));
    let params =
        pkcs8::pkcs5::pbes2::Parameters::pbkdf2_sha256_aes256cbc(KEY_PBKDF2_ITERS, &salt, &iv)
            .map_err(|e| e.to_string())?;
    let enc = pki
        .encrypt_with_params(params, pass.as_bytes())
        .map_err(|e| e.to_string())?;
    enc.to_pem("ENCRYPTED PRIVATE KEY", pkcs8::LineEnding::LF)
        .map(|p| p.to_string())
        .map_err(|e| e.to_string())
}

fn days_from_now(days: i64) -> (time::OffsetDateTime, time::OffsetDateTime) {
    let t = time::OffsetDateTime::now_utc();
    (t, t + time::Duration::days(days))
}

// ---- выпуск -----------------------------------------------------------------------------------------------------

/// Выпустить новый ЦС (ключ и самоподписанный сертификат).
fn make_ca(p: &Paths) -> Result<(), String> {
    let key = new_key()?;
    let mut params = CertificateParams::new(Vec::<String>::new()).map_err(|e| e.to_string())?;
    params.distinguished_name = dn(&format!(
        "BlackFox Cluster CA {}",
        crate::util::token_hex(4)
    ));
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: permitted(),
        excluded_subtrees: vec![],
    });
    (params.not_before, params.not_after) = days_from_now(CA_DAYS);
    params.serial_number = Some(serial());
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    write_secret(&p.ca_key, &lf(key.serialize_pem()))?;
    bf_store::write_atomic(&p.ca_crt, lf(cert.pem()).as_bytes(), false).map_err(|e| e.to_string())
}

/// Адреса листа хаба (`ShieldCA.ensure`: `want`): адреса машины из сетей контура и 127.0.0.1, без повторов,
/// по порядку строк (`sorted`).
pub fn hub_want_ips(hub_ips: &[String]) -> Vec<String> {
    let mut want: Vec<String> = hub_ips
        .iter()
        .filter(|ip| ip_ok(ip))
        .cloned()
        .chain(["127.0.0.1".to_string()])
        .collect();
    want.sort();
    want.dedup();
    want
}

/// Лист хаба из реестра ещё годен (`ShieldCA.ensure`: `meta.get("ips") != want or expires < now + 30 дней` —
/// перевыпуск): те же адреса и срок дальше 30 дней. Адреса сравниваются как множество IP, а не как строки:
/// registry.json мог записать Python-хаб, и одинаковые адреса в другом порядке или другой записи (IPv6 Tailscale
/// заглавными, без сокращения нулей) не должны перевыпускать лист при первом запуске Rust-хаба.
fn hub_leaf_current(meta: &Value, want: &[String], now: f64) -> bool {
    let parse = |v: &Value| -> Option<std::collections::BTreeSet<std::net::IpAddr>> {
        v.as_array()?
            .iter()
            .map(|ip| ip.as_str()?.parse().ok())
            .collect()
    };
    let want_set: Option<std::collections::BTreeSet<std::net::IpAddr>> =
        want.iter().map(|ip| ip.parse().ok()).collect();
    let same = match (meta.get("ips").and_then(parse), want_set) {
        (Some(a), Some(b)) => a == b,
        _ => meta.get("ips") == Some(&json!(want)),
    };
    same && crate::util::float_or0(meta.get("expires")) >= now + 30.0 * 86400.0
}

/// `ShieldCA.ensure`: ЦС (однократно) и сертификат хаба. -> выпущено ли что-то.
pub fn ensure(app: &App, hub_ips: &[String]) -> Result<bool, String> {
    let _g = ca_lock();
    let p = paths(app);
    std::fs::create_dir_all(&p.dir).map_err(|e| format!("{}: {e}", p.dir.display()))?;
    let mut made = false;
    if !(p.ca_key.is_file() && p.ca_crt.is_file()) {
        make_ca(&p)?;
        save_registry(app, &json!({"certs": {}, "created": now_iso()}))?;
        made = true;
    }
    let want = hub_want_ips(hub_ips);
    let meta = registry(app).get("hub").cloned().unwrap_or(json!({}));
    if made || !p.hub_crt.is_file() || !hub_leaf_current(&meta, &want, now()) {
        // Bastion L1: ключ хаба стабилен — смена адреса или срока перевыпускает только сертификат
        let keep = (p.hub_key.is_file() && !made).then(|| p.hub_key.clone());
        let (pem, key) = issue_locked(
            app,
            HUB_IDENTITY,
            &want,
            &["hub.blackfox.internal".to_string()],
            None,
            keep.as_deref(),
            None,
            false,
        )?;
        if keep.is_none() {
            write_secret(&p.hub_key, &key)?;
        }
        bf_store::write_atomic(&p.hub_crt, pem.as_bytes(), false).map_err(|e| e.to_string())?;
        let mut reg = registry(app);
        reg["hub"] = json!({"ips": want, "expires": now() + LEAF_DAYS as f64 * 86400.0, "sha256": cert_pin_pem(&pem)});
        save_registry(app, &reg)?;
        made = true;
    }
    Ok(made)
}

/// `ShieldCA.issue`: листовой сертификат (serverAuth+clientAuth). -> (сертификат PEM, ключ PEM). С `key_pass` ключ
/// создаётся и возвращается зашифрованным; `reuse_key` — выпустить сертификат на существующий ключ (ключ хаба).
#[allow(clippy::too_many_arguments)]
pub fn issue(
    app: &App,
    identity: &str,
    ips: &[String],
    dns: &[String],
    key_pass: Option<&str>,
    reuse_key: Option<&Path>,
    days: Option<i64>,
    keep_prev: bool,
) -> Result<(String, String), String> {
    let _g = ca_lock();
    issue_locked(
        app, identity, ips, dns, key_pass, reuse_key, days, keep_prev,
    )
}

#[allow(clippy::too_many_arguments)]
fn issue_locked(
    app: &App,
    identity: &str,
    ips: &[String],
    dns: &[String],
    key_pass: Option<&str>,
    reuse_key: Option<&Path>,
    days: Option<i64>,
    keep_prev: bool,
) -> Result<(String, String), String> {
    if !identity_ok(identity) {
        return Err("недопустимая личность сертификата".into());
    }
    if key_pass.is_some() && reuse_key.is_some() {
        return Err("key_pass и reuse_key вместе не задаются".into());
    }
    let p = paths(app);
    let ca_key_pem = std::fs::read_to_string(&p.ca_key).map_err(|e| format!("ca.key: {e}"))?;
    let ca_pem = std::fs::read_to_string(&p.ca_crt).map_err(|e| format!("ca.crt: {e}"))?;
    let ca_key = KeyPair::from_pem(&ca_key_pem).map_err(|e| format!("ca.key: {e}"))?;
    let issuer = Issuer::from_ca_cert_pem(&ca_pem, &ca_key).map_err(|e| format!("ca.crt: {e}"))?;
    let key = match reuse_key {
        Some(path) => {
            let pem =
                std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            KeyPair::from_pem(&pem).map_err(|e| format!("{}: {e}", path.display()))?
        }
        None => new_key()?,
    };
    let mut params = CertificateParams::new(Vec::<String>::new()).map_err(|e| e.to_string())?;
    params.distinguished_name = dn(identity);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    params.use_authority_key_identifier_extension = true;
    for ip in ips.iter().filter(|ip| ip_ok(ip)) {
        if let Ok(a) = ip.parse() {
            params.subject_alt_names.push(SanType::IpAddress(a));
        }
    }
    for d in dns.iter().filter(|d| d.ends_with("blackfox.internal")) {
        let name = d.clone().try_into().map_err(|_| format!("DNS-имя {d}"))?;
        params.subject_alt_names.push(SanType::DnsName(name));
    }
    (params.not_before, params.not_after) =
        days_from_now(days.filter(|d| *d > 0).unwrap_or(LEAF_DAYS));
    params.serial_number = Some(serial());
    let cert = params
        .signed_by(&key, &issuer)
        .map_err(|e| format!("выпуск сертификата: {e}"))?;
    let pem = lf(cert.pem());
    let kpem = match key_pass {
        Some(pass) => encrypt_key(&key, pass)?,
        None if reuse_key.is_some() => String::new(),
        None => lf(key.serialize_pem()),
    };
    if identity != HUB_IDENTITY {
        let mut reg = registry(app);
        if !reg.get("certs").is_some_and(Value::is_object) {
            reg["certs"] = json!({});
        }
        let old = reg["certs"].get(identity).cloned().unwrap_or(json!({}));
        let mut rec = json!({"sha256": cert_pin_pem(&pem), "issued": now_iso(), "revoked": false});
        if keep_prev && truthy(old.get("sha256")) && !truthy(old.get("revoked")) {
            // продление: прежний сертификат действует, пока узел не подтвердит новый
            rec["prev_sha256"] = old["sha256"].clone();
        }
        reg["certs"][identity] = rec;
        save_registry(app, &reg)?;
    }
    Ok((pem, kpem))
}

/// `ShieldCA.revoke`. -> была ли такая запись.
pub fn revoke(app: &App, identity: &str) -> Result<bool, String> {
    let _g = ca_lock();
    let mut reg = registry(app);
    let Some(rec) = reg
        .get_mut("certs")
        .and_then(|c| c.get_mut(identity))
        .filter(|r| r.is_object())
    else {
        return Ok(false);
    };
    rec["revoked"] = json!(true);
    rec["revoked_at"] = json!(now_iso());
    save_registry(app, &reg)?;
    Ok(true)
}

/// `ShieldCA.is_active`: сертификат клиента (ЦС уже проверен рукопожатием) — не отозван и выдан этой личности.
pub fn is_active(app: &App, identity: &str, der: &[u8]) -> bool {
    if identity == HUB_IDENTITY || identity.is_empty() {
        return false; // хаб не бывает клиентом собственного сервера
    }
    let reg = registry(app);
    let Some(rec) = reg.pointer("/certs").and_then(|c| c.get(identity)) else {
        return false;
    };
    if !rec.is_object() || truthy(rec.get("revoked")) {
        return false;
    }
    let pin = bf_proto::shield::cert_pin_der(der);
    let eq = |k: &str| {
        rec.get(k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty() && bf_proto::util::ct_eq(s.as_bytes(), pin.as_bytes()))
    };
    eq("sha256") || eq("prev_sha256")
}

/// `ShieldCA.confirm_renewal`: узел пришёл с новым сертификатом — прежний отзывается.
pub fn confirm_renewal(app: &App, identity: &str, der: &[u8]) -> Result<bool, String> {
    let _g = ca_lock();
    let mut reg = registry(app);
    let pin = bf_proto::shield::cert_pin_der(der);
    let Some(rec) = reg
        .get_mut("certs")
        .and_then(|c| c.get_mut(identity))
        .and_then(Value::as_object_mut)
    else {
        return Ok(false);
    };
    let cur = rec.get("sha256").and_then(Value::as_str).unwrap_or("");
    if truthy(rec.get("revoked"))
        || der.is_empty()
        || !bf_proto::util::ct_eq(cur.as_bytes(), pin.as_bytes())
    {
        return Ok(false);
    }
    if rec.remove("prev_sha256").is_some() {
        save_registry(app, &reg)?;
    }
    Ok(true)
}

/// `ShieldCA.reset`: папка контура переименовывается (`shield.old-<время>`) — все узлы спариваются заново.
pub fn reset(app: &App) -> Result<(), String> {
    let _g = ca_lock();
    let p = paths(app);
    if p.dir.exists() {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let to = p.dir.with_file_name(format!("shield.old-{stamp}"));
        std::fs::rename(&p.dir, &to).map_err(|e| format!("{}: {e}", p.dir.display()))?;
    }
    Ok(())
}

// ---- сертификаты: личность ---------------------------------------------------------------------------------------

/// `identity_of`: первый CN субъекта сертификата (DER) или "".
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

fn pem_certs(pem: &str) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, String> {
    let certs: Vec<_> = rustls_pemfile::certs(&mut pem.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if certs.is_empty() {
        return Err("сертификата нет".into());
    }
    Ok(certs)
}

fn roots(app: &App) -> Result<Arc<rustls::RootCertStore>, String> {
    let mut store = rustls::RootCertStore::empty();
    for c in pem_certs(&ca_pem(app)).map_err(|e| format!("ca.crt: {e}"))? {
        store.add(c).map_err(|e| format!("ca.crt: {e}"))?;
    }
    Ok(Arc::new(store))
}

fn hub_chain(
    app: &App,
) -> Result<
    (
        Vec<rustls::pki_types::CertificateDer<'static>>,
        rustls::pki_types::PrivateKeyDer<'static>,
    ),
    String,
> {
    let p = paths(app);
    let crt = std::fs::read_to_string(&p.hub_crt).map_err(|e| format!("hub.crt: {e}"))?;
    let key = std::fs::read(&p.hub_key).map_err(|e| format!("hub.key: {e}"))?;
    let certs = pem_certs(&crt).map_err(|e| format!("hub.crt: {e}"))?;
    let key = rustls_pemfile::private_key(&mut key.as_slice())
        .map_err(|e| format!("hub.key: {e}"))?
        .ok_or("hub.key: закрытого ключа нет")?;
    Ok((certs, key))
}

#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// `server_context(hub.crt, hub.key, ca, require_client=False)`: TLS 1.3, сертификат клиента необязателен (браузер,
/// новый узел), но если предъявлен — только от ЦС кластера.
pub fn server_config(app: &App) -> Result<Arc<rustls::ServerConfig>, String> {
    let prov = provider();
    let verifier =
        rustls::server::WebPkiClientVerifier::builder_with_provider(roots(app)?, prov.clone())
            .allow_unauthenticated()
            .build()
            .map_err(|e| e.to_string())?;
    let (certs, key) = hub_chain(app)?;
    let cfg = rustls::ServerConfig::builder_with_provider(prov)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)
        .map_err(|e| e.to_string())?;
    Ok(Arc::new(cfg))
}

/// Проверка сертификата собеседника для хаба-клиента (`client_context` + `ShieldHTTPSConnection.connect`): цепочка —
/// только к ЦС кластера (системные корни не загружаются), имя хоста не проверяется (его выдаёт Tailscale), личность —
/// CN, и он должен совпасть с ожидаемым.
#[derive(Debug)]
struct PinnedPeer {
    roots: Arc<rustls::RootCertStore>,
    expect: String,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for PinnedPeer {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let cert = rustls::server::ParsedCertificate::try_from(end_entity)?;
        rustls::client::verify_server_cert_signed_by_trust_anchor(
            &cert,
            &self.roots,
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
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("контур — только TLS 1.3".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Клиент хаба к узлу по контуру: свой сертификат `hub`, доверие только ЦС кластера, ожидается CN `expect`.
pub fn client_config(app: &App, expect: &str) -> Result<Arc<rustls::ClientConfig>, String> {
    let prov = provider();
    let verifier = Arc::new(PinnedPeer {
        roots: roots(app)?,
        expect: expect.to_string(),
        provider: prov.clone(),
    });
    let (certs, key) = hub_chain(app)?;
    let cfg = rustls::ClientConfig::builder_with_provider(prov)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(certs, key)
        .map_err(|e| e.to_string())?;
    Ok(Arc::new(cfg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_ok_matches_python_networks() {
        for ip in [
            "100.64.0.1",
            "100.127.255.255",
            "10.1.2.3",
            "172.31.0.1",
            "192.168.1.1",
            "127.0.0.1",
            "::1",
            "fd7a:115c:a1e0::5",
        ] {
            assert!(ip_ok(ip), "{ip}");
        }
        for ip in [
            "100.128.0.1",
            "8.8.8.8",
            "172.32.0.1",
            "fd7a:115c:a1e1::1",
            "",
            "hub",
        ] {
            assert!(!ip_ok(ip), "{ip}");
        }
    }

    /// Первый запуск Rust-хаба на данных Python-хаба при доступном Tailscale: реестр, записанный Python
    /// (`sorted(host_ips())` с IPv4 и IPv6 Tailscale, срок float), совпадает с тем, что соберёт Rust, — лист не
    /// перевыпускается; другой порядок или запись тех же адресов — тоже. Без IPv6 (Tailscale CLI недоступен, как на
    /// репетиции), с новым адресом или с истекающим сроком — перевыпуск, как в Python.
    #[test]
    fn hub_leaf_kept_for_python_registry() {
        let now = 1_800_000_000.0;
        let py = json!({"ips": ["100.64.0.10", "127.0.0.1", "192.168.1.64", "fd7a:115c:a1e0::1234:5678"],
            "expires": now + 700.0 * 86400.0 + 0.938, "sha256": "65E6"});
        // host_ips(): IPv4 машины (ipconfig, без 127.0.0.1) и адреса Tailscale (status --json), порядок множества
        let host: Vec<String> = [
            "fd7a:115c:a1e0::1234:5678",
            "192.168.1.64",
            "100.64.0.10",
            "100.64.0.10",
            "169.254.10.1",
            "8.8.8.8",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let want = hub_want_ips(&host);
        assert_eq!(json!(want), py["ips"], "тот же список, что sorted() Python");
        assert!(hub_leaf_current(&py, &want, now));
        let mut other = py.clone();
        other["ips"] = json!([
            "FD7A:115C:A1E0:0:0:0:1234:5678",
            "192.168.1.64",
            "127.0.0.1",
            "100.64.0.10"
        ]);
        assert!(
            hub_leaf_current(&other, &want, now),
            "та же сеть адресов в другой записи"
        );
        let no_v6 = hub_want_ips(&host[1..]);
        assert!(
            !hub_leaf_current(&py, &no_v6, now),
            "без адреса IPv6 Tailscale — перевыпуск"
        );
        let more = hub_want_ips(&[host.clone(), vec!["10.0.0.5".into()]].concat());
        assert!(!hub_leaf_current(&py, &more, now));
        assert!(
            !hub_leaf_current(&py, &want, now + 680.0 * 86400.0),
            "меньше 30 дней — перевыпуск"
        );
        assert!(!hub_leaf_current(&json!({}), &want, now));
        let mut bad = py.clone();
        bad["ips"] = json!(["100.64.0.10", "hub"]);
        assert!(!hub_leaf_current(&bad, &want, now));
    }

    /// Хост на этой машине (Tailscale доступен): какие адреса Rust-хаб положит в лист. Сверка с Python —
    /// `sorted({ip for ip in host_ips() if _ip_ok(ip)} | {"127.0.0.1"})`; только чтение (ipconfig, tailscale status).
    #[test]
    #[ignore]
    fn print_hub_want_ips_here() {
        let ips: Vec<String> = crate::nodes::host_ips().into_iter().collect();
        println!("[shield] want = {}", json!(hub_want_ips(&ips)));
    }

    #[test]
    fn identity_rule() {
        assert!(identity_ok("node:pc_1"));
        assert!(identity_ok("hub"));
        assert!(!identity_ok(""));
        assert!(!identity_ok("node pc"));
        assert!(!identity_ok(&"a".repeat(65)));
    }

    #[test]
    fn encrypted_key_round_trip() {
        use pkcs8::der::Decode;
        let k = new_key().unwrap();
        let pem = encrypt_key(&k, "pw-123").unwrap();
        assert!(pem.starts_with("-----BEGIN ENCRYPTED PRIVATE KEY-----"));
        let (label, der) = pkcs8::der::pem::decode_vec(pem.as_bytes()).unwrap();
        assert_eq!(label, "ENCRYPTED PRIVATE KEY");
        let enc = pkcs8::EncryptedPrivateKeyInfo::from_der(&der).unwrap();
        let plain = enc.decrypt("pw-123").unwrap();
        assert_eq!(plain.as_bytes(), k.serialize_der().as_slice());
        assert!(enc.decrypt("wrong").is_err());
        assert!(encrypt_key(&k, "a\nb").is_err());
    }
}
