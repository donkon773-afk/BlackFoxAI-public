//! Состояние хаба и общие ворота запроса: роль клиента, сессия, Host, сеть, CSRF, step-up
//! (hub_parts/04_security.py, 05_sessions.py, 06_stepup.py, 17_http.py `_gate`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Map, Value};

use crate::config::Config;
use crate::http::{Req, Resp};
use crate::net;
use crate::routes::Routes;
use crate::security::Security;
use crate::util::{now, truthy};

pub const SESSION_COOKIE_TLS: &str = "__Host-bf_s";
pub const SESSION_COOKIE: &str = "bf_s";
pub const MCP_ENDPOINT: &str = "/api/mcp";
pub const STEPUP_S: i64 = 300;
pub const LOGIN_ENFORCE_DAYS: f64 = 7.0;
pub const CSRF_FREE: [&str; 6] = [
    "/api/auth/status",
    "/api/auth/login",
    "/api/auth/setup",
    MCP_ENDPOINT,
    "/api/users/accept",
    "/api/users/invite_info",
];

/// (вид счётчика, адрес) замка перебора паролей.
type GateKey = (String, String);
/// Замок ключа и сколько запросов его держат или ждут.
type GateSlot = (Arc<Mutex<()>>, usize);

pub struct App {
    pub base: PathBuf,
    pub web_dir: PathBuf,
    pub data_dir: PathBuf,
    pub port: u16,
    pub tls: bool,
    pub hostname: String,
    pub routes: Routes,
    pub mime: crate::statics::Mime,
    cfg: Mutex<Config>,
    sec: Mutex<Security>,
    pub clients: Mutex<crate::clients::Clients>,
    gates: Mutex<HashMap<GateKey, GateSlot>>,
    host_denied: Mutex<HashMap<(String, String), f64>>,
    pub peer: Mutex<crate::peer::PeerState>,
    pub gzip: crate::statics::GzipCache,
    pub stopping: std::sync::atomic::AtomicBool,
    pub threads: crate::threads::ThreadStore,
    pub runner: crate::runner::Runner,
}

impl App {
    pub fn new(
        base: PathBuf,
        web_dir: PathBuf,
        data_dir: PathBuf,
        port: u16,
    ) -> Result<App, String> {
        let mut cfg = Config::load(&data_dir)?;
        cfg.settings["connection"]["port"] = json!(port);
        let sec = Security::load(&data_dir)?;
        let peer = crate::peer::PeerState::load(&data_dir);
        let threads = crate::threads::ThreadStore::load(&data_dir)?;
        Ok(App {
            base,
            web_dir,
            hostname: net::hostname(),
            routes: Routes::embedded(),
            mime: crate::statics::Mime::embedded(),
            tls: false,
            port,
            cfg: Mutex::new(cfg),
            sec: Mutex::new(sec),
            clients: Mutex::new(crate::clients::Clients::default()),
            gates: Mutex::new(HashMap::new()),
            host_denied: Mutex::new(HashMap::new()),
            peer: Mutex::new(peer),
            gzip: crate::statics::GzipCache::default(),
            stopping: std::sync::atomic::AtomicBool::new(false),
            threads,
            runner: Default::default(),
            data_dir,
        })
    }

    /// Настройки и узлы. Порядок замков: сначала `cfg`, потом `sec`; под замком `sec` не звать `cfg()`.
    pub fn cfg(&self) -> MutexGuard<'_, Config> {
        self.cfg.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Хранилище безопасности со сроками сессий из текущих настроек.
    pub fn sec(&self) -> MutexGuard<'_, Security> {
        let limits = self.session_limits();
        let mut g = self.sec.lock().unwrap_or_else(|e| e.into_inner());
        g.limits = limits;
        g
    }

    pub fn settings(&self) -> Value {
        self.cfg().settings.clone()
    }

    pub fn sec_settings(&self) -> Map<String, Value> {
        self.cfg().sec().clone()
    }

    pub fn audit(&self, event: &str, ip: &str, detail: &str, role: &str) {
        self.sec().audit(event, ip, detail, role);
    }

    pub fn update_settings(&self, body: &Value) -> Result<(), String> {
        self.cfg().update_settings(body)
    }

    // ---- сроки, вход -------------------------------------------------------------------------------------------
    pub fn session_limits(&self) -> (f64, f64) {
        let c = self.cfg.lock().unwrap_or_else(|e| e.into_inner());
        let web = crate::util::obj(c.sec().get("web"));
        let hours = |k: &str, d: i64, hi: i64| match crate::util::as_int(web.get(k)) {
            Some(v) if (1..=hi).contains(&v) => v,
            _ if web.contains_key(k) => d,
            _ => d,
        };
        (
            (hours("session_idle_h", 12, 720) * 3600) as f64,
            (hours("session_max_h", 168, 720) * 3600) as f64,
        )
    }

    pub fn login_enabled(&self) -> bool {
        truthy(self.cfg().sec().get("enabled"))
    }

    pub fn login_enforce_at(&self) -> f64 {
        let raw = self
            .cfg()
            .settings
            .pointer("/security/web/login_enforce_at")
            .cloned();
        match raw {
            Some(v) if truthy(Some(&v)) => {
                crate::util::ts_from_iso(&crate::util::py_str(&v)).unwrap_or(0.0)
            }
            _ => 0.0,
        }
    }

    pub fn setup_pending(&self) -> bool {
        self.sec().needs_setup()
    }

    /// `ensure_login_enforce()`.
    pub fn ensure_login_enforce(&self) {
        if self.login_enabled() {
            return;
        }
        let at = self.login_enforce_at();
        if at == 0.0 {
            let due = crate::util::iso_from_ts(now() + LOGIN_ENFORCE_DAYS * 86400.0);
            if self
                .update_settings(&json!({"security": {"web": {"login_enforce_at": due}}}))
                .is_ok()
            {
                self.audit("login_enforce_scheduled", "", &due, "");
            }
            return;
        }
        if now() >= at
            && !self.setup_pending()
            && self
                .update_settings(&json!({"security": {"enabled": true}}))
                .is_ok()
        {
            self.audit(
                "login_enforced",
                "",
                "срок login_enforce_at истёк — вход включён",
                "",
            );
            println!(
                "[*] Срок перехода истёк: вход по паролю включён (security.web.login_enforce_at)"
            );
        }
    }

    /// `login_enforce_info()`: баннер, пока вход выключен.
    pub fn login_enforce_info(&self) -> Value {
        if self.login_enabled() {
            return Value::Null;
        }
        let at = self.login_enforce_at();
        if at == 0.0 {
            return Value::Null;
        }
        let left = (at - now()).max(0.0);
        json!({"at": crate::util::iso_from_ts(at), "left_s": left as i64, "days": (left / 86400.0).ceil() as i64, "setup_required": self.setup_pending()})
    }

    /// `issue_setup_code(why)`: новый код первичной настройки — в консоль; в журнал — факт и code_id.
    pub fn issue_setup_code(&self, why: &str) -> String {
        let tls = truthy(self.cfg().settings.pointer("/security/tls/enabled"));
        let port = self.cfg().port();
        let code = self.sec().new_setup_code(10.0);
        let url = if tls {
            format!("https://localhost:{port}")
        } else {
            format!("http://127.0.0.1:{port}")
        };
        println!(
            "[!] ПЕРВИЧНАЯ НАСТРОЙКА: пароль владельца (супер-админа) не задан. Код настройки: {code} (10 минут). Откройте интерфейс на этой машине ({url}) и задайте пароль. Новый код — при открытии интерфейса с этой машины после истечения срока."
        );
        let id = &bf_proto::util::sha256_hex(code.as_bytes())[..6];
        self.audit("setup_code_issued", "", &format!("{why}, code_id={id}"), "");
        code
    }

    // ---- сессия и роль -----------------------------------------------------------------------------------------
    /// `session_token(h)` -> (токен, источник 'header' | 'cookie' | '').
    pub fn session_token(req: &Req) -> (String, &'static str) {
        let tok = crate::security::py_strip(req.h("X-BF-Auth")).to_string();
        if !tok.is_empty() {
            return (tok, "header");
        }
        for part in req.h("Cookie").split(';') {
            let part = part.trim();
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            if (k == SESSION_COOKIE_TLS || k == SESSION_COOKIE) && !v.trim().is_empty() {
                return (v.trim().trim_matches('"').to_string(), "cookie");
            }
        }
        (String::new(), "")
    }

    pub fn request_session(&self, req: &Req, touch: bool) -> Option<Value> {
        let (tok, _) = Self::session_token(req);
        if tok.is_empty() {
            return None;
        }
        self.sec().session(&tok, touch)
    }

    pub fn host_trusted(&self, req: &Req) -> bool {
        let s = self.settings();
        net::host_trusted(req.header("Host"), &s, &self.hostname)
    }

    /// `client_role(handler)` -> роль | None.
    pub fn client_role(&self, req: &Req) -> Option<String> {
        if let Some(s) = self.request_session(req, true) {
            return s.get("role").and_then(Value::as_str).map(String::from);
        }
        if self.login_enabled() {
            return None;
        }
        Some(
            if net::is_loopback_str(&req.peer) && self.host_trusted(req) {
                "super_admin"
            } else {
                "user"
            }
            .into(),
        )
    }

    pub fn stepup_missing(&self, req: &Req) -> bool {
        let (tok, _) = Self::session_token(req);
        let sess = if tok.is_empty() {
            None
        } else {
            self.sec().session(&tok, false)
        };
        if sess
            .as_ref()
            .and_then(|s| s.get("role"))
            .and_then(Value::as_str)
            == Some("dev_admin")
        {
            return false;
        }
        if !self.login_enabled() && sess.is_none() {
            return false;
        }
        !self.sec().stepup_ok(&tok)
    }

    pub fn stepup_status(&self, req: &Req) -> Value {
        let sess = self.request_session(req, false).unwrap_or(Value::Null);
        let until = crate::util::float_or0(sess.get("stepup_until"));
        let left = (until - now()).max(0.0) as i64;
        json!({"stepup_until": if left > 0 { crate::util::iso_from_ts(until) } else { String::new() }, "stepup_left_s": left})
    }

    /// `require_super(h, stepup, what)` -> None (можно) | ответ отказа.
    pub fn require_super(&self, req: &Req, stepup: bool, what: &str) -> Option<Resp> {
        let role = self.client_role(req);
        if !is_super_admin_role(role.as_deref()) {
            let detail = if what.is_empty() {
                req.path.clone()
            } else {
                format!("{} {what}", req.path)
            };
            self.audit(
                "denied_danger",
                &req.peer,
                &crate::util::clip(&detail, 200),
                role.as_deref().unwrap_or(""),
            );
            return Some(Resp::json(
                403,
                &json!({"error": format!("Доступно только супер-админу{}", if what.is_empty() { String::new() } else { format!(": {what}") })}),
            ));
        }
        if stepup && self.stepup_missing(req) {
            return Some(Resp::json(
                403,
                &json!({"error": "stepup_required",
                    "message": format!("Повторите пароль супер-админа для опасного действия{}", if what.is_empty() { String::new() } else { format!(": {what}") }),
                    "stepup": true}),
            ));
        }
        None
    }

    /// `request_identity(handler, client)` -> (идентификатор владельца, имя).
    pub fn request_identity(&self, req: &Req, client: Option<&Value>) -> (String, String) {
        let fallback = crate::security::clip_name(client.and_then(|c| c.get("name")));
        let cid = client
            .and_then(|c| c.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(s) = self.request_session(req, false) {
            let id = s
                .get("client_id")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .map(String::from)
                .unwrap_or(cid);
            let name = crate::security::clip_name(s.get("name"));
            return (id, if name.is_empty() { fallback } else { name });
        }
        (cid, fallback)
    }

    pub fn csrf_missing(&self, req: &Req) -> bool {
        if !matches!(req.method.as_str(), "POST" | "PUT" | "DELETE")
            || !req.path.starts_with("/api/")
            || CSRF_FREE.contains(&req.path.as_str())
            || req.header("Authorization").is_some_and(|v| !v.is_empty())
        {
            return false;
        }
        let (tok, src) = Self::session_token(req);
        if src != "cookie" {
            return false;
        }
        let mut sec = self.sec();
        if sec.session(&tok, false).is_none() {
            return false;
        }
        !sec.csrf_ok(&tok, req.h("X-BF-CSRF"))
    }

    pub fn session_cookie(&self, req: &Req, token: &str, max_age: i64) -> String {
        let name = if req.tls {
            SESSION_COOKIE_TLS
        } else {
            SESSION_COOKIE
        };
        format!(
            "{name}={token}; Path=/; Max-Age={}; HttpOnly;{} SameSite=Strict",
            max_age.max(0),
            if req.tls { " Secure;" } else { "" }
        )
    }

    pub fn clear_cookie(&self, req: &Req) -> String {
        let name = if req.tls {
            SESSION_COOKIE_TLS
        } else {
            SESSION_COOKIE
        };
        format!(
            "{name}=; Path=/; Max-Age=0; HttpOnly;{} SameSite=Strict",
            if req.tls { " Secure;" } else { "" }
        )
    }

    // ---- ворота сети и Host ------------------------------------------------------------------------------------
    pub fn network_allowed(&self, ip: &str, path: &str) -> bool {
        let s = self.sec_settings();
        if !s
            .get("restrict_network")
            .map(|v| truthy(Some(v)))
            .unwrap_or(true)
        {
            return true;
        }
        if net::peer_ok(&s, ip) {
            return true;
        }
        let plain = net::plain_ip(ip);
        if net::is_private(&plain) && net::peer_filter_mode(&s) == "audit" {
            if self.peer.lock().unwrap().note(&plain) {
                self.audit(
                    "peer_filter_would_block",
                    &plain,
                    &format!(
                        "{} (режим audit: пропущено; в enforce — 403)",
                        crate::util::clip(path, 120)
                    ),
                    "",
                );
            }
            return true;
        }
        false
    }

    /// `check_host(handler)`: True — пропустить.
    pub fn check_host(&self, req: &Req) -> bool {
        if self.host_trusted(req) {
            return true;
        }
        req.path == MCP_ENDPOINT && req.h("Authorization").starts_with("Bearer ")
    }

    pub fn host_denied_note(&self, ip: &str, host: &str) {
        let host = crate::util::clip(host, 80);
        let key = (ip.to_string(), host.clone());
        let t = now();
        {
            let mut seen = self.host_denied.lock().unwrap();
            if t - seen.get(&key).copied().unwrap_or(0.0) < 600.0 {
                return;
            }
            if seen.len() > 500 {
                seen.clear();
            }
            seen.insert(key, t);
        }
        self.audit("host_denied", ip, &format!("Host={host}"), "");
    }

    // ---- замок перебора паролей (NS4-1) ------------------------------------------------------------------------
    /// Один запрос за раз на (вид, адрес): пакет одновременных запросов выстраивается в очередь.
    pub fn password_gate<R>(&self, kind: &str, key: &str, f: impl FnOnce() -> R) -> R {
        let mut slot_key = (kind.to_string(), crate::util::clip(key, 64));
        let lock = {
            let mut g = self.gates.lock().unwrap();
            if !g.contains_key(&slot_key) && g.len() >= 4096 {
                slot_key = (kind.to_string(), String::new());
            }
            let e = g
                .entry(slot_key.clone())
                .or_insert_with(|| (Arc::new(Mutex::new(())), 0));
            e.1 += 1;
            e.0.clone()
        };
        let out = {
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            f()
        };
        let mut g = self.gates.lock().unwrap();
        if let Some(e) = g.get_mut(&slot_key) {
            e.1 -= 1;
            if e.1 == 0 {
                g.remove(&slot_key);
            }
        }
        out
    }

    /// `lock_params()` -> (попыток, минут).
    pub fn lock_params(&self) -> (i64, i64) {
        let s = self.sec_settings();
        let f = crate::util::as_int(s.get("lockout_fails"))
            .filter(|v| (3..=20).contains(v))
            .unwrap_or(8);
        let m = crate::util::as_int(s.get("lockout_minutes"))
            .filter(|v| (1..=1440).contains(v))
            .unwrap_or(15);
        (
            if s.contains_key("lockout_fails") {
                f
            } else {
                8
            },
            if s.contains_key("lockout_minutes") {
                m
            } else {
                15
            },
        )
    }

    pub fn hub_public_url(&self, host_header: &str) -> String {
        let s = self.settings();
        let https = truthy(s.pointer("/security/tls/enabled"))
            && truthy(s.pointer("/security/tls/cert"))
            && truthy(s.pointer("/security/tls/key"));
        let scheme = if https { "https" } else { "http" };
        let tunnel = s
            .pointer("/connection/tunnel_host")
            .map(|v| crate::util::str_or_empty(Some(v)))
            .unwrap_or_default();
        let tunnel = crate::security::py_strip(&tunnel).to_string();
        let port = s
            .pointer("/connection/port")
            .map(crate::util::py_str)
            .unwrap_or_else(|| self.port.to_string());
        if !tunnel.is_empty() {
            return format!("{scheme}://{tunnel}:{port}");
        }
        format!(
            "{scheme}://{}",
            if host_header.is_empty() {
                format!("127.0.0.1:{port}")
            } else {
                host_header.to_string()
            }
        )
    }

    pub fn shield_on(&self) -> bool {
        truthy(self.cfg().settings.pointer("/security/shield/enabled"))
    }

    pub fn is_banned(&self, cid: &str, ip: Option<&str>) -> bool {
        self.sec().is_banned(cid, ip)
    }

    /// `_gate(path)` -> роль ("anon" — без роли на открытых путях) или готовый ответ отказа.
    pub fn gate(&self, req: &Req, path: &str) -> Result<String, Resp> {
        let ip = req.peer.as_str();
        // узел локальной сети с отдельным входом (`security.shield.lan_peers`) — только по порту контура
        let lan_gate = req.shield && crate::shield::is_lan_peer(self, ip);
        if !lan_gate && !self.network_allowed(ip, path) {
            self.audit("blocked_network", ip, path, "");
            return Err(Resp::json(
                403,
                &json!({"error": "Подключение из этой сети запрещено настройками безопасности"}),
            ));
        }
        let shield = self
            .cfg()
            .settings
            .pointer("/security/shield")
            .cloned()
            .unwrap_or(Value::Null);
        if path.starts_with("/api/")
            && !req.shield
            && !net::is_loopback_str(ip)
            && truthy(shield.get("enabled"))
            && truthy(shield.get("strict"))
        {
            self.audit("shield_strict_block", ip, path, "");
            let port = crate::util::as_int(shield.get("port")).unwrap_or(8767);
            return Err(Resp::json(
                403,
                &json!({"error": format!("Хаб принимает API только по защищённому контуру (порт {port})"), "shield_required": true, "shield_port": port}),
            ));
        }
        let api = path.starts_with("/api/") || path == "/lab" || path.starts_with("/lab/");
        if api && !self.login_enabled() {
            let at = self.login_enforce_at();
            if at > 0.0 && now() >= at {
                self.ensure_login_enforce();
            }
        }
        if api && !net::is_loopback_str(ip) && path != "/api/auth/status" && self.setup_pending() {
            return Err(Resp::json(
                503,
                &json!({"error": "setup_required", "setup_required": true,
                    "message": "Хаб ждёт первичной настройки: владелец задаёт пароль на машине хаба по коду BFS-… из консоли запуска"}),
            ));
        }
        if self.csrf_missing(req) {
            self.audit("csrf_denied", ip, &crate::util::clip(path, 120), "");
            return Err(Resp::json(
                403,
                &json!({"error": "csrf_required", "message": "Нет заголовка X-BF-CSRF для запроса с cookie сессии — обновите вкладку"}),
            ));
        }
        if !path.starts_with("/api/") || self.routes.auth_free.contains(path) {
            return Ok(self.client_role(req).unwrap_or_else(|| "anon".into()));
        }
        let Some(role) = self.client_role(req) else {
            return Err(Resp::json(
                401,
                &json!({"error": "Требуется вход", "auth_required": true}),
            ));
        };
        if !is_super_admin_role(Some(&role)) && path != "/api/auth/logout" {
            let sess = self.request_session(req, false);
            let cid = sess
                .as_ref()
                .and_then(|s| s.get("client_id"))
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .map(String::from)
                .unwrap_or_else(|| req.h("X-BF-Client-Id").to_string());
            if self.is_banned(&cid, Some(ip)) {
                self.audit("banned_request", ip, path, &role);
                return Err(Resp::json(
                    403,
                    &json!({"error": "Доступ к хабу закрыт администратором", "banned": true}),
                ));
            }
        }
        Ok(role)
    }

    /// Права учётной записи на отдельные админские маршруты (`account_feature_allows`).
    pub fn account_features(&self, req: &Req) -> Vec<String> {
        let uid = self
            .request_session(req, false)
            .and_then(|s| s.get("user_id").and_then(Value::as_str).map(String::from))
            .unwrap_or_default();
        if uid.is_empty() {
            return vec![];
        }
        let mut k: Vec<String> = self.sec().user_grants(&uid).keys().cloned().collect();
        k.sort();
        k
    }

    pub fn account_feature_allows(&self, req: &Req, method: &str, path: &str) -> bool {
        self.account_features(req).iter().any(|f| {
            matches!(
                (f.as_str(), method, path),
                ("agents", "POST", "/api/agents")
                    | ("usage", "GET", "/api/usage")
                    | ("requests", "GET", "/api/requests")
            )
        })
    }

    /// `_route_denied`: класс маршрута — ворота роли. Some — отказ.
    pub fn route_denied(
        &self,
        req: &Req,
        method: &str,
        path: &str,
        role: &str,
        cls: &str,
    ) -> Option<Resp> {
        use crate::routes::{R_ADMIN, R_STEPUP, R_SUPER};
        if (cls == R_SUPER || cls == R_STEPUP) && !is_super_admin_role(Some(role)) {
            self.audit("denied_super_admin_route", &req.peer, path, role);
            return Some(Resp::json(
                403,
                &json!({"error": "Доступно только супер-админу"}),
            ));
        }
        if cls == R_ADMIN
            && !is_admin_role(Some(role))
            && !self.account_feature_allows(req, method, path)
        {
            if method == "GET" {
                return Some(Resp::json(403, &json!({"error": "admin only"})));
            }
            self.audit("denied_admin_route", &req.peer, path, role);
            return Some(Resp::json(
                403,
                &json!({"error": "Доступно только администратору"}),
            ));
        }
        None
    }

    /// Ответ 500 без текста исключения (ADR L6).
    pub fn internal_error(&self, req: &Req, what: &str, where_: &str) -> Value {
        let eid = &crate::util::uuid_hex()[..8];
        let path = crate::util::clip(&req.path, 120);
        println!(
            "[!] 500 {eid} {path}{}: {what}",
            if where_.is_empty() {
                String::new()
            } else {
                format!(" {where_}")
            }
        );
        self.audit("http_500", &req.peer, &format!("{eid} {path} {what}"), "");
        json!({"error": format!("Внутренняя ошибка хаба (id {eid}). Подробности — в журнале хаба."), "error_id": eid})
    }
}

static GLOBAL: std::sync::OnceLock<Arc<App>> = std::sync::OnceLock::new();

/// Хаб для фоновых потоков, которые переживают запрос (пинг узла, ход модели).
pub fn set_global(app: Arc<App>) {
    let _ = GLOBAL.set(app);
}

pub fn global() -> Option<Arc<App>> {
    GLOBAL.get().cloned()
}

/// Фоновая работа с хабом в отдельном потоке.
pub fn spawn_bg(name: &str, f: impl FnOnce(&App) + Send + 'static) {
    if let Some(app) = global() {
        let _ = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || f(&app));
    }
}

pub fn is_admin_role(role: Option<&str>) -> bool {
    matches!(role, Some("admin" | "super_admin" | "dev_admin"))
}

pub fn is_super_admin_role(role: Option<&str>) -> bool {
    matches!(role, Some("super_admin" | "dev_admin"))
}
