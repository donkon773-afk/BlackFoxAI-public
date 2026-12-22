//! Службы старта и остановки хаба (hub_server.py `start_server` и его фоновые потоки):
//!
//! - `resolve_bind`: bind=tailscale ждёт адрес Tailscale до `security.network.bind_wait_s` (120 с), не дождавшись —
//!   слушает только 127.0.0.1 (`bind_fallback_loopback`), а `tailscale_watch_loop` открывает порт на адресе
//!   Tailscale, когда он появится (`bind_tailscale_late`);
//! - `ensure_tunnel_host`: пустой `connection.tunnel_host` — имя машины в тейлнете (`tunnel_host_auto`);
//! - `open_setup_loopback`: первичная настройка при bind=tailscale — порт и на 127.0.0.1;
//! - `tls_renew_loop`: `tailscale cert` раз в 12 ч и подхват нового сертификата без перезапуска;
//! - `node_rotation_loop` (плановая смена ключей узлов и `enroll_sweep`), `peer_filter_loop` (audit → enforce);
//! - мост NeuroLaB с момента старта (`lab_bridge().start()`);
//! - `graceful_shutdown`: до 20 с ждём идущие ответы, потом отменяем.
//!
//! Программа `tailscale` — `net::tailscale_cmd()` (для проверок её подменяет `BLACKFOX_TAILSCALE`).

use std::net::TcpListener as StdListener;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use crate::app::App;
use crate::util::{as_int, now, str_or_empty, truthy};

/// Шаг ожидания адреса Tailscale при старте, с (`BIND_RETRY_S`).
const BIND_RETRY_S: f64 = 5.0;
/// Шаг фонового ожидания Tailscale после старта, с (`TAILSCALE_WATCH_S`).
const TAILSCALE_WATCH_S: u64 = 15;
/// Штатная остановка: столько ждём идущие ответы, потом отменяем (`STOP_GRACE_S`).
pub const STOP_GRACE_S: u64 = 20;
/// Наблюдение старого хаба до перехода фильтра пиров в enforce, суток (`PEER_FILTER_DAYS`).
const PEER_FILTER_DAYS: f64 = 7.0;
/// Продление сертификата Tailscale (`tls_renew_loop`).
const TLS_RENEW_S: u64 = 12 * 3600;

// ---- выбор адреса (BIND_STATE) ---------------------------------------------------------------------------------

#[derive(Default, Clone)]
pub struct BindState {
    pub mode: String,
    pub addr: String,
    pub fallback: bool,
}

fn bind_state() -> &'static Mutex<BindState> {
    static B: OnceLock<Mutex<BindState>> = OnceLock::new();
    B.get_or_init(Default::default)
}

pub fn bind_info() -> BindState {
    bind_state().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_bind(f: impl FnOnce(&mut BindState)) {
    f(&mut bind_state().lock().unwrap_or_else(|e| e.into_inner()));
}

/// `tailscale_bind_addr`: IPv4 этой машины в тейлнете, на котором уже можно слушать ("" — Tailscale ещё не готов).
/// Адрес — из `tailscale status` (Self.TailscaleIPs), без CLI — интерфейс в 100.64/10; «готов» — bind проходит.
pub fn tailscale_bind_addr() -> String {
    let ts = crate::net::tailscale_status();
    let mut cands: Vec<String> = if truthy(ts.get("error")) {
        vec![]
    } else {
        ts.pointer("/self/ips")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(crate::util::py_str)
                    .filter(|ip| !ip.contains(':'))
                    .collect()
            })
            .unwrap_or_default()
    };
    if cands.is_empty() {
        let nets = crate::net::tailnet_nets();
        cands = crate::nodes::local_ips()
            .into_iter()
            .filter(|ip| crate::net::ip_in(ip, &nets))
            .collect();
    }
    cands
        .into_iter()
        .find(|ip| StdListener::bind((ip.as_str(), 0)).is_ok())
        .unwrap_or_default()
}

/// `bind_wait_s` из настроек: целое 0…600, иначе 120.
fn bind_wait_s(app: &App) -> f64 {
    let s = app.sec_settings();
    match s.get("network").and_then(|n| n.get("bind_wait_s")) {
        Some(v) => match as_int(Some(v)) {
            Some(w) if (0..=600).contains(&w) => w as f64,
            _ => 120.0,
        },
        None => 120.0,
    }
}

/// `resolve_bind(mode, wait_s)`: 0.0.0.0 | tailscale (ждём адрес, не дождались — только 127.0.0.1) | 127.0.0.1;
/// непонятное значение — только эта машина. `addr` — опрос адреса Tailscale (подменяется в тестах).
pub fn resolve_bind_with(
    app: &App,
    mode: &str,
    wait_s: Option<f64>,
    retry_s: f64,
    addr: &dyn Fn() -> String,
) -> String {
    if mode == "0.0.0.0" {
        return "0.0.0.0".into();
    }
    if mode != "tailscale" {
        if mode != "127.0.0.1" {
            println!(
                "[!] security.bind={} не распознан — слушаю только 127.0.0.1 (0.0.0.0 | tailscale | 127.0.0.1)",
                crate::archives::py_repr(mode)
            );
        }
        return "127.0.0.1".into();
    }
    let wait_s = wait_s.unwrap_or_else(|| bind_wait_s(app));
    let t0 = Instant::now();
    let mut said: Option<Instant> = None;
    loop {
        let ip = addr();
        if !ip.is_empty() {
            if said.is_some() {
                println!("[*] bind=tailscale: адрес Tailscale {ip} готов");
            }
            return ip;
        }
        let left = wait_s - t0.elapsed().as_secs_f64();
        if left <= 0.0 {
            break;
        }
        if said.is_none_or(|s| s.elapsed() >= Duration::from_secs(30)) {
            said = Some(Instant::now());
            println!(
                "[!] bind=tailscale: адрес Tailscale ещё не готов (служба не запущена или нет входа) — жду и повторяю, осталось до {} с",
                (left + 0.999) as i64
            );
        }
        std::thread::sleep(Duration::from_secs_f64(retry_s.min(left.max(0.05))));
    }
    set_bind(|b| b.fallback = true);
    let w = wait_s as i64;
    println!(
        "[!] bind=tailscale: адрес Tailscale не появился за {w} с — слушаю ТОЛЬКО 127.0.0.1 (не все интерфейсы). Хаб ждёт Tailscale дальше и откроет порт на его адресе сам; все интерфейсы — только явной настройкой security.bind=0.0.0.0"
    );
    app.audit(
        "bind_fallback_loopback",
        "",
        &format!("адреса Tailscale нет {w} с — слушаю 127.0.0.1"),
        "",
    );
    "127.0.0.1".into()
}

/// Выбор адреса при старте (`resolve_bind` + `BIND_STATE.update(mode=…, addr=…)`).
pub fn resolve_bind(app: &App, mode: &str) -> String {
    let bind = resolve_bind_with(app, mode, None, BIND_RETRY_S, &tailscale_bind_addr);
    set_bind(|b| {
        b.mode = mode.to_string();
        b.addr = bind.clone();
    });
    bind
}

// ---- имя в тейлнете (H11) -----------------------------------------------------------------------------------------

/// `tailscale_dns_name`: Self.DNSName без завершающей точки ("" — нет CLI или Tailscale ещё не готов).
pub fn tailscale_dns_name() -> String {
    let ts = crate::net::tailscale_status();
    let state_ok = match ts.get("backend_state") {
        None | Some(Value::Null) => true,
        Some(v) => v.as_str() == Some("Running"),
    };
    if !truthy(ts.get("available")) || truthy(ts.get("error")) || !state_ok {
        return String::new();
    }
    match ts.pointer("/self/dns_name") {
        Some(Value::String(n)) => n.trim().trim_end_matches('.').to_string(),
        Some(v) if truthy(Some(v)) => crate::util::py_str(v).trim().trim_end_matches('.').to_string(),
        _ => String::new(),
    }
}

/// `tunnel_host_auto_needed`: tunnel_host пуст или прежнее умолчание localhost.
pub fn tunnel_host_auto_needed(app: &App) -> bool {
    let h = app.cfg().tunnel_host();
    matches!(h.trim().to_lowercase().as_str(), "" | "localhost")
}

/// `ensure_tunnel_host` (H11, ADR L6): пустой tunnel_host — имя машины в тейлнете, событие tunnel_host_auto.
/// Явно заданное имя не трогаем. -> имя ("" — Tailscale пока не готов).
pub fn ensure_tunnel_host(app: &App) -> String {
    if !tunnel_host_auto_needed(app) {
        return app.cfg().tunnel_host();
    }
    let name = tailscale_dns_name();
    if !name.is_empty() {
        if let Err(e) = app.update_settings(&json!({"connection": {"tunnel_host": name}})) {
            println!("[!] tunnel_host не записан: {e}");
            return name;
        }
        app.audit("tunnel_host_auto", "", &name, "");
        println!("[*] tunnel_host не задан — взят из Tailscale: {name}");
    }
    name
}

// ---- слушатели ------------------------------------------------------------------------------------------------

/// Общие части слушателей хаба: среда исполнения, TLS и сигнал остановки основного порта.
#[derive(Clone)]
pub struct Listen {
    pub rt: tokio::runtime::Handle,
    pub port: u16,
    pub tls: Option<tokio_rustls::TlsAcceptor>,
    pub stop: tokio::sync::watch::Receiver<bool>,
}

impl Listen {
    /// Ещё один слушатель хаба на `ip:port` (тот же обработчик, TLS и остановка). -> Err(текст OSError).
    pub fn serve_on(&self, app: Arc<App>, ip: &str) -> Result<(), String> {
        let l = StdListener::bind((ip, self.port)).map_err(|e| e.to_string())?;
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        let (tls, stop) = (self.tls.clone(), self.stop.clone());
        let _ = self.rt.spawn(async move {
            match tokio::net::TcpListener::from_std(l) {
                Ok(l) => crate::server::run(app, l, tls, stop).await,
                Err(e) => println!("[!] слушатель: {e}"),
            }
        });
        Ok(())
    }
}

/// `open_setup_loopback`: без пароля владельца при bind=tailscale хаб слушает и 127.0.0.1 (до перезапуска) —
/// иначе первичную настройку не пройти и на своей машине. -> открыт ли порт.
pub fn open_setup_loopback(app: &Arc<App>, l: &Listen) -> bool {
    if let Err(e) = l.serve_on(app.clone(), "127.0.0.1") {
        println!(
            "[!] Первичная настройка: не удалось слушать 127.0.0.1:{} ({}) — задайте security.bind=127.0.0.1 в data/config.json и перезапустите хаб",
            l.port,
            crate::util::clip(&e, 80)
        );
        return false;
    }
    app.audit("bind_setup_loopback", "", &format!("127.0.0.1:{}", l.port), "");
    println!(
        "[*] Первичная настройка: слушаю и 127.0.0.1:{} (до перезапуска хаба)",
        l.port
    );
    true
}

/// Один проход `tailscale_watch_loop` -> продолжать ли ожидание.
pub fn tailscale_watch_once(app: &Arc<App>, l: &Listen, addr: &dyn Fn() -> String) -> bool {
    let need_bind = bind_info().fallback;
    let need_name = tunnel_host_auto_needed(app) && crate::net::tailscale_cmd().is_some();
    if !(need_bind || need_name) {
        return false;
    }
    if need_name {
        ensure_tunnel_host(app);
    }
    let ip = if need_bind { addr() } else { String::new() };
    if ip.is_empty() {
        return true;
    }
    if let Err(e) = l.serve_on(app.clone(), &ip) {
        println!(
            "[!] Ожидание Tailscale: OSError: {}",
            crate::util::clip(&e, 120)
        );
        return true;
    }
    set_bind(|b| {
        b.addr = ip.clone();
        b.fallback = false;
    });
    app.audit("bind_tailscale_late", "", &format!("{ip}:{}", l.port), "");
    println!(
        "[*] bind=tailscale: Tailscale готов — слушаю и {ip}:{}",
        l.port
    );
    crate::shield_net::set_bind(&ip);
    if crate::shield_net::running() {
        crate::shield_net::stop();
        crate::shield_net::start(app);
    }
    true
}

/// `tailscale_watch_loop`: фоновое ожидание Tailscale после старта — адрес для bind=tailscale и имя для пустого
/// tunnel_host. Без CLI имя не появится — тогда ждём только адрес.
fn tailscale_watch_loop(app: Arc<App>, l: Listen) {
    loop {
        let need = bind_info().fallback
            || (tunnel_host_auto_needed(&app) && crate::net::tailscale_cmd().is_some());
        if !need {
            return;
        }
        std::thread::sleep(Duration::from_secs(TAILSCALE_WATCH_S));
        if !tailscale_watch_once(&app, &l, &tailscale_bind_addr) {
            return;
        }
    }
}

// ---- TLS: сертификат, который можно заменить на ходу (TLS_CTX) --------------------------------------------------

/// Сертификат сервера хаба: новые соединения берут текущий, `reload` подменяет его без перезапуска
/// (как `TLS_CTX.load_cert_chain` у Python).
#[derive(Debug)]
pub struct HubCert(RwLock<Arc<rustls::sign::CertifiedKey>>);

impl rustls::server::ResolvesServerCert for HubCert {
    fn resolve(
        &self,
        _hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(self.0.read().unwrap_or_else(|e| e.into_inner()).clone())
    }
}

#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn load_certified(cert: &str, key: &str) -> Result<rustls::sign::CertifiedKey, String> {
    let certs: Vec<_> = rustls_pemfile::certs(&mut std::io::BufReader::new(
        std::fs::File::open(cert).map_err(|e| format!("{cert}: {e}"))?,
    ))
    .collect::<Result<_, _>>()
    .map_err(|e| format!("{cert}: {e}"))?;
    if certs.is_empty() {
        return Err(format!("{cert}: сертификатов нет"));
    }
    let key = rustls_pemfile::private_key(&mut std::io::BufReader::new(
        std::fs::File::open(key).map_err(|e| format!("{key}: {e}"))?,
    ))
    .map_err(|e| format!("{key}: {e}"))?
    .ok_or_else(|| format!("{key}: закрытого ключа нет"))?;
    rustls::sign::CertifiedKey::from_der(certs, key, &provider()).map_err(|e| e.to_string())
}

impl HubCert {
    pub fn load(cert: &str, key: &str) -> Result<Arc<HubCert>, String> {
        Ok(Arc::new(HubCert(RwLock::new(Arc::new(load_certified(
            cert, key,
        )?)))))
    }

    /// `ctx.load_cert_chain(crt, key)`: новые соединения — с новым сертификатом.
    pub fn reload(&self, cert: &str, key: &str) -> Result<(), String> {
        let ck = load_certified(cert, key)?;
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(ck);
        Ok(())
    }

    /// Отпечаток текущего листа (для проверок).
    pub fn leaf_der(&self) -> Vec<u8> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).cert[0]
            .as_ref()
            .to_vec()
    }
}

static TLS_CTX: OnceLock<Arc<HubCert>> = OnceLock::new();

/// TLS основного порта: TLS 1.2–1.3, сертификат из файлов с подменой на ходу.
pub fn tls_acceptor(cert: &str, key: &str) -> Result<tokio_rustls::TlsAcceptor, String> {
    let hc = HubCert::load(cert, key)?;
    let cfg = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_cert_resolver(hc.clone());
    let _ = TLS_CTX.set(hc);
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(cfg)))
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Один проход `tls_renew_loop`: `tailscale cert` (сама решает, пора ли продлевать); файлы обновились — подхват.
/// -> Some(true) — сертификат продлён и перечитан, Some(false) — продлевать нечего/не пора, None — сбой.
pub fn tls_renew_once(app: &App, ctx: Option<&HubCert>, ts: Option<String>) -> Option<bool> {
    let tls = app
        .sec_settings()
        .get("tls")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let (crt, key) = (str_or_empty(tls.get("cert")), str_or_empty(tls.get("key")));
    if !(truthy(tls.get("enabled")) && !crt.is_empty() && !key.is_empty() && Path::new(&crt).is_file())
    {
        return Some(false);
    }
    let file = Path::new(&crt)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let name: String = {
        let n: Vec<char> = file.chars().collect();
        n[..n.len().saturating_sub(4)].iter().collect()
    };
    if !name.ends_with(".ts.net") {
        return Some(false); // самоподписанный или свой сертификат — продлевать нечем
    }
    let Some(cmd) = ts else {
        return Some(false);
    };
    let before = mtime(Path::new(&crt));
    let mut c = std::process::Command::new(&cmd);
    c.args(["cert", "--cert-file", &crt, "--key-file", &key, &name]);
    let Some(out) = crate::net::run_timeout(c, Duration::from_secs(180)) else {
        app.audit("tls_renew_failed", "", "timeout after 180s", ""); // agentlib._run: rc 124
        return None;
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let txt = if err.is_empty() {
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        } else {
            err
        };
        app.audit("tls_renew_failed", "", &crate::util::clip(&txt, 200), "");
        return None;
    }
    let after = mtime(Path::new(&crt));
    let (Some(ctx), true) = (ctx, after > before) else {
        return Some(false);
    };
    if let Err(e) = ctx.reload(&crt, &key) {
        app.audit("tls_renew_failed", "", &crate::util::clip(&e, 200), "");
        return None;
    }
    app.audit("tls_renewed", "", &name, "");
    println!("[*] Сертификат {name} продлён и перечитан");
    Some(true)
}

// ---- узлы: плановая смена ключей, уборка зачислений -------------------------------------------------------------

/// `node_rotation_once`: ключи старше `security.node_auth.rotate_days` меняются у узлов, которые сейчас в сети.
pub fn node_rotation_once(app: &App, at: Option<f64>) -> Vec<String> {
    let s = app.sec_settings();
    let days = match s.get("node_auth").and_then(|n| n.get("rotate_days")) {
        None => Some(90),
        Some(v) => as_int(Some(v)),
    };
    let Some(days) = days.filter(|d| *d > 0) else {
        return vec![];
    };
    if crate::exec::halted(app) {
        return vec![];
    }
    let snap = crate::telemetry::snapshot();
    let t = at.unwrap_or_else(now);
    let mut done = vec![];
    for (node, rec) in crate::nodes_life::id_nodes(app) {
        let Some(key_at) = rec.get("key_at").filter(|v| truthy(Some(*v))) else {
            continue;
        };
        let age = t - crate::util::float_or0(Some(key_at));
        let online = snap
            .pointer(&format!("/nodes/{}/online", node.replace('~', "~0").replace('/', "~1")))
            .is_some_and(|v| truthy(Some(v)));
        if age < (days * 86400) as f64 || !online {
            continue;
        }
        if crate::nodes_life::node_rotate_key(app, &node).is_ok() {
            done.push(node);
        }
    }
    done
}

fn node_rotation_loop(app: Arc<App>) {
    std::thread::sleep(Duration::from_secs(120));
    loop {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            node_rotation_once(&app, None);
            let _ = crate::nodes_life::enroll_sweep(&app);
        }));
        std::thread::sleep(Duration::from_secs(3600));
    }
}

// ---- фильтр пиров: audit → enforce (§6.1) -----------------------------------------------------------------------

/// `peer_filter_tick`: 7 суток наблюдения без срабатываний — enforce сам и событие peer_filter_enforced;
/// срабатывания были — остаётся audit. -> переключён ли фильтр.
pub fn peer_filter_tick(app: &App, at: Option<f64>) -> bool {
    let t = at.unwrap_or_else(now);
    let audit_mode = crate::net::peer_filter_mode(&app.sec_settings()) == "audit";
    let migrated = app.cfg().peer_filter_migrated;
    {
        let mut st = app.peer.lock().unwrap_or_else(|e| e.into_inner());
        if !audit_mode {
            if st.auto {
                st.auto = false;
                st.save();
            }
            return false;
        }
        if st.since == 0.0 {
            st.since = t;
            st.auto = migrated;
            st.save();
            return false;
        }
        if !st.auto || t - st.since < PEER_FILTER_DAYS * 86400.0 || !st.hits.is_empty() {
            return false;
        }
        st.auto = false;
        st.save();
    }
    if let Err(e) =
        app.update_settings(&json!({"security": {"network": {"peer_filter": "enforce"}}}))
    {
        println!("[!] Фильтр пиров: {e}");
        return false;
    }
    let d = PEER_FILTER_DAYS as i64;
    app.audit(
        "peer_filter_enforced",
        "",
        &format!("{d} суток наблюдения без срабатываний — фильтр пиров включён"),
        "",
    );
    println!(
        "[*] Фильтр пиров: {d} суток без срабатываний — включён (security.network.peer_filter=enforce)"
    );
    true
}

fn peer_filter_loop(app: Arc<App>) {
    loop {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| peer_filter_tick(&app, None)))
            .is_err()
        {
            println!("[!] Фильтр пиров: сбой");
        }
        std::thread::sleep(Duration::from_secs(600));
    }
}

// ---- старт фоновых служб ----------------------------------------------------------------------------------------

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        println!("[!] поток {name} не запущен: {e}");
    }
}

/// Фоновые службы после `hub_start` (порядок как у `start_server`).
pub fn spawn_background(app: &Arc<App>, l: &Listen) {
    let tls_cert = str_or_empty(app.sec_settings().get("tls").and_then(|t| t.get("cert")));
    if l.tls.is_some() && tls_cert.ends_with(".ts.net.crt") {
        let a = app.clone();
        spawn("tls-renew", move || loop {
            std::thread::sleep(Duration::from_secs(TLS_RENEW_S));
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                tls_renew_once(&a, TLS_CTX.get().map(|c| &**c), crate::net::tailscale_cmd())
            }));
        });
    }
    if bind_info().fallback
        || (tunnel_host_auto_needed(app) && crate::net::tailscale_cmd().is_some())
    {
        let (a, l) = (app.clone(), l.clone());
        spawn("tailscale-wait", move || tailscale_watch_loop(a, l));
    }
    let a = app.clone();
    spawn("peer-filter", move || peer_filter_loop(a));
    let a = app.clone();
    spawn("node-rotation", move || node_rotation_loop(a));
    crate::lab_tasks::bridge(app).start(); // F4: итоги задач NeuroLaB — на доску
}

// ---- штатная остановка (R3) -------------------------------------------------------------------------------------

/// `graceful_shutdown` до `server.shutdown()`: идущим ответам — до `STOP_GRACE_S` с, оставшиеся отменяются (их
/// сообщения получают статус «остановлено», а не «Сервер был перезапущен»).
pub fn drain(app: &App, grace: Duration) {
    let deadline = Instant::now() + grace;
    while app.runner.is_busy() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
    }
    if app.runner.is_busy() {
        println!("[*] Остановка: задачи не успели — отменяем");
        app.runner.cancel(None, None);
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.runner.is_busy() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Состояние выбора адреса — общее для процесса: тесты с ним идут по одному.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn test_app(dir: &Path) -> App {
        std::fs::create_dir_all(dir.join("data")).unwrap();
        App::new(dir.to_path_buf(), dir.join("web"), dir.join("data"), 19749).expect("app")
    }

    fn events(dir: &Path, name: &str) -> usize {
        std::fs::read_to_string(dir.join("data").join("security.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(&format!("\"{name}\"")))
            .count()
    }

    #[test]
    fn explicit_modes_and_fallback() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let d = tempfile::tempdir().unwrap();
        let app = test_app(d.path());
        let never = || -> String { panic!("Tailscale не опрашивается") };
        assert_eq!(resolve_bind_with(&app, "0.0.0.0", None, 0.05, &never), "0.0.0.0");
        assert_eq!(resolve_bind_with(&app, "127.0.0.1", None, 0.05, &never), "127.0.0.1");
        assert_eq!(resolve_bind_with(&app, "всё подряд", None, 0.05, &never), "127.0.0.1");
        let t0 = Instant::now();
        assert_eq!(resolve_bind_with(&app, "tailscale", Some(0.4), 0.05, &String::new), "127.0.0.1");
        assert!(t0.elapsed() >= Duration::from_millis(350), "сначала ждёт и повторяет");
        assert!(bind_info().fallback);
        assert_eq!(events(d.path(), "bind_fallback_loopback"), 1);
        let n = std::sync::atomic::AtomicUsize::new(0);
        let addr = || {
            if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 3 {
                "100.101.102.103".to_string()
            } else {
                String::new()
            }
        };
        assert_eq!(resolve_bind_with(&app, "tailscale", Some(30.0), 0.05, &addr), "100.101.102.103");
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), 4);
        assert_eq!(events(d.path(), "bind_fallback_loopback"), 1);
    }

    #[test]
    fn peer_filter_switches_after_quiet_week() {
        let d = tempfile::tempdir().unwrap();
        let app = test_app(d.path());
        app.update_settings(&json!({"security": {"network": {"peer_filter": "audit"}}}))
            .unwrap();
        app.cfg().peer_filter_migrated = true;
        assert!(!peer_filter_tick(&app, Some(1000.0))); // начало наблюдения
        assert_eq!(app.peer.lock().unwrap().since, 1000.0);
        assert!(!peer_filter_tick(&app, Some(1000.0 + 6.0 * 86400.0)));
        assert!(peer_filter_tick(&app, Some(1000.0 + 7.0 * 86400.0)));
        assert_eq!(crate::net::peer_filter_mode(&app.sec_settings()), "enforce");
        assert_eq!(events(d.path(), "peer_filter_enforced"), 1);
        // срабатывания были — остаётся audit
        let d2 = tempfile::tempdir().unwrap();
        let app = test_app(d2.path());
        app.update_settings(&json!({"security": {"network": {"peer_filter": "audit"}}}))
            .unwrap();
        app.cfg().peer_filter_migrated = true;
        peer_filter_tick(&app, Some(1000.0));
        app.peer.lock().unwrap().note("192.168.1.5");
        assert!(!peer_filter_tick(&app, Some(1000.0 + 8.0 * 86400.0)));
        assert_eq!(crate::net::peer_filter_mode(&app.sec_settings()), "audit");
        // audit выбран владельцем (не миграция) — сам не переключается
        let d3 = tempfile::tempdir().unwrap();
        let app = test_app(d3.path());
        app.update_settings(&json!({"security": {"network": {"peer_filter": "audit"}}}))
            .unwrap();
        app.cfg().peer_filter_migrated = false;
        peer_filter_tick(&app, Some(1000.0));
        assert!(!peer_filter_tick(&app, Some(1000.0 + 30.0 * 86400.0)));
    }

    /// Сертификат с именем `*.ts.net.crt`; поддельный `tailscale cert` кладёт новый — хаб берёт его без перезапуска.
    #[cfg(windows)]
    #[test]
    fn tls_renew_reloads_without_restart() {
        let d = tempfile::tempdir().unwrap();
        let app = test_app(d.path());
        let mk = || rcgen::generate_simple_self_signed(vec!["hub.tail0.ts.net".into()]).unwrap();
        let (first, second) = (mk(), mk());
        let crt = d.path().join("hub.tail0.ts.net.crt");
        let key = d.path().join("hub.tail0.ts.net.key");
        std::fs::write(&crt, first.cert.pem()).unwrap();
        std::fs::write(&key, first.signing_key.serialize_pem()).unwrap();
        let (new_crt, new_key) = (d.path().join("new.crt"), d.path().join("new.key"));
        std::fs::write(&new_crt, second.cert.pem()).unwrap();
        std::fs::write(&new_key, second.signing_key.serialize_pem()).unwrap();
        app.update_settings(&json!({"security": {"tls": {"enabled": true,
            "cert": crt.to_string_lossy(), "key": key.to_string_lossy()}}}))
            .unwrap();
        let hc = HubCert::load(&crt.to_string_lossy(), &key.to_string_lossy()).unwrap();
        assert_eq!(hc.leaf_der(), first.cert.der().to_vec());
        // поддельный tailscale: аргументы — в файл, новый сертификат — на место прежнего
        let args_log = d.path().join("args.txt");
        let fake = d.path().join("tailscale.cmd");
        std::fs::write(
            &fake,
            format!(
                "@echo off\r\necho %* > \"{}\"\r\nping -n 2 127.0.0.1 > nul\r\ntype \"{}\" > \"{}\"\r\ntype \"{}\" > \"{}\"\r\n",
                args_log.display(),
                new_crt.display(),
                crt.display(),
                new_key.display(),
                key.display()
            ),
        )
        .unwrap();
        let ts = Some(fake.to_string_lossy().to_string());
        assert_eq!(tls_renew_once(&app, Some(&hc), ts.clone()), Some(true));
        assert_eq!(hc.leaf_der(), second.cert.der().to_vec());
        assert_eq!(events(d.path(), "tls_renewed"), 1);
        let args = std::fs::read_to_string(&args_log).unwrap();
        assert!(args.starts_with("cert --cert-file"), "{args}");
        assert!(args.trim_end().ends_with("hub.tail0.ts.net"), "{args}");
        // tailscale отказал — событие tls_renew_failed, сертификат прежний
        std::fs::write(&fake, "@echo off\r\necho no login 1>&2\r\nexit /b 1\r\n").unwrap();
        assert_eq!(tls_renew_once(&app, Some(&hc), ts.clone()), None);
        assert_eq!(events(d.path(), "tls_renew_failed"), 1);
        assert_eq!(hc.leaf_der(), second.cert.der().to_vec());
        // свой сертификат (не *.ts.net) — продлевать нечем, tailscale не зовётся
        let own = d.path().join("own.crt");
        std::fs::copy(&crt, &own).unwrap();
        app.update_settings(&json!({"security": {"tls": {"cert": own.to_string_lossy()}}}))
            .unwrap();
        assert_eq!(tls_renew_once(&app, Some(&hc), ts), Some(false));
        assert_eq!(events(d.path(), "tls_renew_failed"), 1);
    }

    #[test]
    fn setup_loopback_and_late_bind_serve() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let d = tempfile::tempdir().unwrap();
        let app = Arc::new(test_app(d.path()));
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let port = StdListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let l = Listen {
            rt: rt.handle().clone(),
            port,
            tls: None,
            stop: rx,
        };
        // Tailscale ещё не готов — ждём; готов — слушатель на его адресе (здесь — 127.0.0.1)
        app.update_settings(&json!({"connection": {"tunnel_host": "hub.example"}})).unwrap();
        set_bind(|b| {
            b.mode = "tailscale".into();
            b.addr = "127.0.0.1".into();
            b.fallback = true;
        });
        assert!(tailscale_watch_once(&app, &l, &String::new));
        assert!(bind_info().fallback);
        assert!(tailscale_watch_once(&app, &l, &|| "127.0.0.1".to_string()));
        assert!(!bind_info().fallback);
        assert_eq!(events(d.path(), "bind_tailscale_late"), 1);
        assert!(!tailscale_watch_once(&app, &l, &String::new), "ждать больше нечего");
        let get = |path: &str| -> String {
            use std::io::{Read, Write};
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        assert!(get("/api/auth/status").starts_with("HTTP/1.1 200"));
        // порт занят — первичная настройка сообщает и не падает
        assert!(!open_setup_loopback(&app, &l));
        let _ = tx.send(true);
        rt.shutdown_timeout(Duration::from_secs(2));
        // свободный порт — открыт, событие bind_setup_loopback
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (_tx2, rx2) = tokio::sync::watch::channel(false);
        let port2 = StdListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let l2 = Listen { rt: rt.handle().clone(), port: port2, tls: None, stop: rx2 };
        assert!(open_setup_loopback(&app, &l2));
        assert_eq!(events(d.path(), "bind_setup_loopback"), 1);
        rt.shutdown_timeout(Duration::from_secs(2));
    }
}
