//! «Синапс» (synapse_proxy.py, ADR «Синапс»): площадка NeuroLaB за входом хаба.
//!
//! * `/lab/api/*` — ворота хаба (сеть, строгий контур, сессия, бан, CSRF), матрица ролей площадки, подпись личности
//!   ключом синапса (X-Synapse-*), Host площадки, тело ≤ 2 МБ, ответ буфером. Исполнение на площадке — супер-админ по
//!   каналу loopback с повторным паролем, kill-switch 423 и событие danger_exec (канал synapse_lab).
//! * `/lab/` и `/lab/<файл>` — статика площадки: только GET, без подписи.
//! * `POST /api/synapse/exec` — команда агента площадки: только loopback, подпись ключом синапса (user neurolab,
//!   role service, channel loopback), окно 60 с, одноразовый nonce; проверки — политика "synapse" (узел, флаги,
//!   kill-switch с событием danger_exec до исполнения, запрет установщика агента), исполнение — run_node_shell.
//! * `POST /api/security/synapse` — статус, адрес площадки и файл ключа, включение, выключение, смена ключа.
//!
//! Площадка на этой машине поднимается автоматически (PC2, `ensure_running`): при старте хаба и когда `/lab/`
//! получил отказ в соединении; не поднялась — 502.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};

use crate::api::{Ctx, Handler};
use crate::app::App;
use crate::exec::DangerCtx;
use crate::http::{BodyError, Req, Resp};
use crate::util::{clip, now, truthy};

pub const SERVICE_PATH: &str = "/api/synapse/exec";
const SERVICE_USER: &str = "neurolab";
const SERVICE_ROLE: &str = "service";
const SERVICE_CHANNEL: &str = "loopback";
const SHELLS: [&str; 5] = ["powershell", "pwsh", "cmd", "bash", "sh"];
const WINDOW: f64 = 60.0;
const MAX_BODY: usize = 2 * 1024 * 1024;
const TIMEOUT_S: u64 = 30;
const DEFAULT_UPSTREAM: &str = "http://127.0.0.1:5800";
const KEY_NAME: &str = "synapse.key";
const PASS_RESPONSE: [&str; 8] = [
    "content-type",
    "cache-control",
    "x-frame-options",
    "content-security-policy",
    "x-content-type-options",
    "referrer-policy",
    "last-modified",
    "etag",
];
const PASS_REQUEST: [&str; 4] = [
    "content-type",
    "accept",
    "if-none-match",
    "if-modified-since",
];

/// `signature`: HMAC-SHA256 по «метод \n цель \n ts \n nonce \n user \n role \n channel \n sha256(тело)», hex.
#[allow(clippy::too_many_arguments)]
pub fn signature(
    key: &[u8],
    method: &str,
    target: &str,
    ts: &str,
    nonce: &str,
    user: &str,
    role: &str,
    channel: &str,
    body: &[u8],
) -> String {
    let msg = [
        method,
        target,
        ts,
        nonce,
        user,
        role,
        channel,
        &bf_proto::util::sha256_hex(body),
    ]
    .join("\n");
    hex::encode(bf_proto::util::hmac_sha256(key, msg.as_bytes()))
}

fn settings_of(app: &App) -> Value {
    let mut s = json!({"enabled": false, "upstream": DEFAULT_UPSTREAM, "key_file": ""});
    if let Some(o) = app.settings().get("synapse").and_then(Value::as_object) {
        for (k, v) in o {
            s[k] = v.clone();
        }
    }
    s
}

fn sv(s: &Value, k: &str) -> String {
    match s.get(k) {
        Some(v) if truthy(Some(v)) => crate::util::py_str(v),
        _ => String::new(),
    }
}

fn upstream_of(s: &Value) -> String {
    let u = sv(s, "upstream");
    if u.is_empty() {
        DEFAULT_UPSTREAM.into()
    } else {
        u
    }
}

/// `_sky_lab_conf` (03_endpoints.py): площадка этой машины и ключ синапса — только при включённой лаборатории.
/// -> (upstream, ключ) | None.
pub fn lab_conf(app: &App) -> Option<(String, String)> {
    let s = settings_of(app);
    let key = app.sec().synapse_key();
    if truthy(s.get("enabled")) && !key.is_empty() {
        Some((upstream_of(&s), key))
    } else {
        None
    }
}

/// netloc адреса (`urlparse(url).netloc`).
pub fn netloc_of(url: &str) -> String {
    url_parts(url).map(|p| p.1).unwrap_or_default()
}

/// (схема, netloc, путь, query) как у `urlparse`.
fn url_parts(url: &str) -> Option<(String, String, String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let rest = rest.split('#').next().unwrap_or("");
    let cut = rest.find(['/', '?']).unwrap_or(rest.len());
    let (netloc, tail) = rest.split_at(cut);
    let (path, query) = match tail.split_once('?') {
        Some((p, q)) => (p, q),
        None => (tail, ""),
    };
    Some((
        scheme.to_lowercase(),
        netloc.to_string(),
        path.to_string(),
        query.to_string(),
    ))
}

fn hostname(netloc: &str) -> String {
    let hp = netloc.rsplit('@').next().unwrap_or("");
    let h = if let Some(r) = hp.strip_prefix('[') {
        r.split(']').next().unwrap_or("")
    } else {
        hp.split(':').next().unwrap_or("")
    };
    h.to_lowercase()
}

/// `loopback_upstream`: площадка — только на этой машине (подписанные заголовки не уходят в сеть).
pub fn loopback_upstream(url: &Value) -> bool {
    let Some(u) = url.as_str() else {
        return false;
    };
    let Some((scheme, netloc, path, query)) = url_parts(u) else {
        return false;
    };
    scheme == "http"
        && matches!(
            hostname(&netloc).as_str(),
            "127.0.0.1" | "localhost" | "::1"
        )
        && path.trim_matches('/').is_empty()
        && query.is_empty()
}

/// `valid_key_file`: строго synapse.key в существующей папке — маршрут не пишет в произвольный путь.
pub fn valid_key_file(path: &Value) -> bool {
    let Some(p) = path.as_str().filter(|p| !p.is_empty()) else {
        return false;
    };
    let p = Path::new(p);
    p.file_name().is_some_and(|n| n == KEY_NAME) && p.parent().is_some_and(|d| d.is_dir())
}

fn read_key_file(path: &str) -> Option<String> {
    let raw = std::fs::read(path).ok()?;
    let raw = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
    Some(String::from_utf8_lossy(raw).trim().to_string())
}

fn ensure_key(app: &App) -> String {
    let sec = app.sec();
    let k = sec.synapse_key();
    if !k.is_empty() {
        return k;
    }
    drop(sec);
    rotate_key(app)
}

fn rotate_key(app: &App) -> String {
    let key = crate::util::new_token(32);
    let mut sec = app.sec();
    sec.data.insert("synapse_key".into(), json!(key));
    sec.save_quiet();
    key
}

/// `sync_key_file`: копия ключа площадке (settings.synapse.key_file), только если содержимое другое.
fn sync_key_file(app: &App) -> bool {
    let s = settings_of(app);
    let path = sv(&s, "key_file");
    if !truthy(s.get("enabled")) || !valid_key_file(&json!(path)) {
        return false;
    }
    let key = ensure_key(app);
    if read_key_file(&path).as_deref() == Some(key.as_str()) {
        return true;
    }
    if std::fs::write(&path, format!("{key}\n")).is_err() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    true
}

/// При запуске хаба: ключ синапса — площадке (если его сменили, пока хаб стоял); площадка NeuroLaB поднимается
/// вместе с хабом, если она на этой машине и ещё не запущена (PC2).
pub fn on_start(app: &App) {
    let s = settings_of(app);
    if truthy(s.get("enabled")) {
        sync_key_file(app);
        let _ = std::thread::Builder::new()
            .name("neurolab-autostart".into())
            .spawn(move || {
                if let Some(app) = crate::app::global() {
                    ensure_running(&app, &s, 0.0, "");
                }
            });
    }
}

// ---- PC2: автозапуск площадки ---------------------------------------------------------------------------------
// Хаб при запуске (и когда /lab/ не достучался до площадки) запускает neurolab_hub.py из папки площадки — той, где
// лежит её ключ синапса (<папка>/data/synapse.key). Только для площадки на этой машине (upstream — loopback) и только
// если синапс включён; settings.synapse.autostart=false — выключить. Процесс отдельный, без окна, переживает хаб.

const NEUROLAB_SCRIPT: &str = "neurolab_hub.py";
const AUTOSTART_EVERY_S: f64 = 30.0;
static AUTOSTART_AT: Mutex<f64> = Mutex::new(0.0);

/// `neurolab_dir`: папка площадки по пути её ключа синапса; None — там нет neurolab_hub.py.
fn neurolab_dir(s: &Value) -> Option<std::path::PathBuf> {
    let kf = sv(s, "key_file");
    if kf.is_empty() {
        return None;
    }
    let p = Path::new(&kf);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(p)
    };
    let d = abs.parent()?.parent()?.to_path_buf();
    d.join(NEUROLAB_SCRIPT).is_file().then_some(d)
}

fn port_open(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(500),
    )
    .is_ok()
}

/// `_spawn`: площадка отдельным процессом, журнал — в её data/; переменные BLACKFOX_* не передаются.
fn spawn_lab(d: &Path, port: u16) -> std::io::Result<u32> {
    use std::process::{Command, Stdio};
    std::fs::create_dir_all(d.join("data"))?;
    let py = crate::toolbox::python()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "Python не найден"))?;
    let open = |n: &str| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(d.join("data").join(n))
    };
    let mut cmd = Command::new(py);
    cmd.arg("-u")
        .arg(d.join(NEUROLAB_SCRIPT))
        .arg(port.to_string())
        .current_dir(d)
        .stdin(Stdio::null())
        .stdout(open("hub.log")?)
        .stderr(open("hub.err.log")?);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("BLACKFOX_") {
            cmd.env_remove(k);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        const NEW_GROUP: u32 = 0x0000_0200;
        const BREAKAWAY: u32 = 0x0100_0000;
        if let Ok(c) = Command::new(cmd.get_program())
            .args(cmd.get_args())
            .current_dir(d)
            .stdin(Stdio::null())
            .stdout(open("hub.log")?)
            .stderr(open("hub.err.log")?)
            .creation_flags(NO_WINDOW | NEW_GROUP | BREAKAWAY)
            .spawn()
        {
            return Ok(c.id());
        }
        cmd.creation_flags(NO_WINDOW | NEW_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    Ok(cmd.spawn()?.id())
}

/// `ensure_running(s, wait_s, audit)` -> "up" | "started" | "starting" | "off" | "nodir" | "error".
pub fn ensure_running(app: &App, s: &Value, wait_s: f64, ip: &str) -> &'static str {
    if !truthy(s.get("enabled")) || s.get("autostart") == Some(&json!(false)) {
        return "off";
    }
    let upstream = upstream_of(s);
    if !loopback_upstream(&json!(upstream)) {
        return "off";
    }
    let port = url_parts(&upstream)
        .and_then(|(_, netloc, _, _)| {
            netloc
                .rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
        })
        .unwrap_or(80);
    if port_open(port) {
        return "up";
    }
    let Some(d) = neurolab_dir(s) else {
        return "nodir";
    };
    let mut started = false;
    {
        let mut at = AUTOSTART_AT.lock().unwrap_or_else(|e| e.into_inner());
        if now() - *at >= AUTOSTART_EVERY_S && !port_open(port) {
            *at = now();
            match spawn_lab(&d, port) {
                Err(e) => {
                    let detail: String =
                        format!("{}: {e}", d.display()).chars().take(300).collect();
                    app.audit("neurolab_autostart_failed", ip, &detail, "hub");
                    return "error";
                }
                Ok(pid) => {
                    started = true;
                    app.audit(
                        "neurolab_autostart",
                        ip,
                        &format!("площадка NeuroLaB запущена хабом: порт {port}, PID {pid}"),
                        "hub",
                    );
                }
            }
        }
    }
    let deadline = std::time::Instant::now() + Duration::from_secs_f64(wait_s.max(0.0));
    while std::time::Instant::now() < deadline {
        if port_open(port) {
            return if started { "started" } else { "up" };
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    if started && port_open(port) {
        "started"
    } else {
        "starting"
    }
}

/// Клиент к площадке: без системного прокси — подписанные заголовки не должны уйти стороннему прокси.
fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        crate::tls_out::agent_config()
            .http_status_as_error(false)
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(TIMEOUT_S)))
            .build()
            .new_agent()
    })
}

struct Upstream {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn forward(
    upstream: &str,
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<Upstream, String> {
    use std::io::Read;
    let url = format!("{}{}", upstream.trim_end_matches('/'), target);
    let mut b = ureq::http::Request::builder()
        .method(method)
        .uri(url.as_str());
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("host") {
            continue; // Host ставит клиент по адресу площадки (тот же netloc)
        }
        b = b.header(k.as_str(), v.as_str());
    }
    let data = if matches!(method, "POST" | "PUT") {
        body.to_vec()
    } else {
        vec![]
    };
    let req = b.body(data).map_err(|e| e.to_string())?;
    let resp = agent().run(req).map_err(|e| net_err(&e))?;
    let status = resp.status().as_u16();
    let hs: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let mut out = vec![];
    resp.into_body()
        .into_reader()
        .take(64 * 1024 * 1024)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(Upstream {
        status,
        headers: hs,
        body: out,
    })
}

/// Текст ошибки сети с машинным признаком в начале: на Windows сообщение ОС локализовано («…отверг запрос на
/// подключение», os error 10061), и поиск слова «refused» в нём не срабатывал — площадка не поднималась.
fn net_err(e: &ureq::Error) -> String {
    use std::io::ErrorKind as K;
    if let ureq::Error::Io(io) = e {
        let tag = match io.kind() {
            K::ConnectionRefused => "connection refused: ",
            K::ConnectionReset => "connection reset: ",
            K::ConnectionAborted => "connection aborted: ",
            _ => "",
        };
        return format!("{tag}{io}");
    }
    e.to_string()
}

fn lab_reply(
    ip: &str,
    upstream: &str,
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Resp {
    let first = match forward(upstream, method, target, headers, body) {
        Ok(u) => Ok(u),
        Err(e) => {
            // PC2: площадка не отвечает — хаб поднимает её сам и повторяет запрос один раз (ждёт до 20 с).
            // Отказ в соединении — запрос не дошёл, повтор безопасен; сброс мог оборвать принятый запрос — только GET/HEAD
            let low = e.to_lowercase();
            let refused = low.contains("refused")
                || ((low.contains("reset") || low.contains("aborted"))
                    && matches!(method, "GET" | "HEAD"));
            let state = match (refused, crate::app::global()) {
                (true, Some(app)) => ensure_running(&app, &settings_of(&app), 20.0, ip),
                _ => "",
            };
            if !matches!(state, "up" | "started") {
                let msg = if state == "starting" {
                    "площадка NeuroLaB запускается — обновите страницу через несколько секунд"
                } else {
                    "площадка NeuroLaB недоступна (URLError) — запустите NeuroLaB (neurolab_hub.py) на машине хаба"
                };
                return Resp::json(502, &json!({"error": msg}));
            }
            forward(upstream, method, target, headers, body)
        }
    };
    match first {
        Err(_) => Resp::json(
            502,
            &json!({"error": "площадка NeuroLaB недоступна (URLError) — запустите NeuroLaB (neurolab_hub.py) на машине хаба"}),
        ),
        Ok(u) => {
            let mut r = Resp::new(u.status);
            for (k, v) in &u.headers {
                if PASS_RESPONSE.contains(&k.to_lowercase().as_str()) {
                    r.add(k, v.clone());
                }
            }
            r.add("Content-Length", u.body.len().to_string());
            if method != "HEAD" {
                r.body = u.body;
            }
            r
        }
    }
}

fn pass_headers(req: &Req, host: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = req
        .headers()
        .iter()
        .filter(|(k, _)| PASS_REQUEST.contains(&k.to_lowercase().as_str()))
        .cloned()
        .collect();
    out.push(("Host".into(), host.into()));
    out
}

/// `is_exec`: запрос исполняет код на площадке или меняет, как и где он исполняется (ADR §3.1, §3.1.1).
fn is_exec(method: &str, path: &str, body: &Value) -> bool {
    let seg: Vec<&str> = path.split('/').skip(2).collect();
    let head = seg.first().copied().unwrap_or("");
    let n = seg.len();
    let has = |k: &str| body.get(k).is_some();
    (method == "POST" && head == "runs")
        || (method == "POST" && head == "commands" && n == 3 && seg[2] == "approve")
        || (method == "PUT" && matches!(path, "/api/hub/dispatcher" | "/api/hub/auto-approve"))
        || (method == "POST" && path == "/api/models/switch")
        || (method == "PUT" && head == "agents" && n == 3 && seg[2] == "route")
        || (method == "PUT" && head == "agents" && has("runner"))
        || (matches!(method, "POST" | "PUT") && head == "branches" && has("workdir"))
        || (method == "DELETE" && head == "agents")
}

/// `allowed`: матрица ролей ADR §3.1 (+ §3.1.1). None — можно.
fn allowed(
    method: &str,
    path: &str,
    body: &Value,
    role: &str,
    channel: &str,
) -> Option<(u16, &'static str)> {
    if !matches!(role, "admin" | "super_admin" | "dev_admin") {
        return Some((403, "Лаборатория доступна административным ролям"));
    }
    let seg: Vec<&str> = path.split('/').skip(2).collect();
    let head = seg.first().copied().unwrap_or("");
    let n = seg.len();
    let sup = matches!(role, "super_admin" | "dev_admin");
    if is_exec(method, path, body) {
        if !sup || !matches!(channel, "shield" | "loopback") {
            return Some((
                403,
                "Исполнение кода на площадке — только супер-админ по защищённому контуру или с машины хаба",
            ));
        }
        return None;
    }
    if method == "GET" {
        return None;
    }
    let comment_only = body
        .as_object()
        .is_some_and(|o| o.keys().all(|k| k == "comment" || k == "by") && truthy(o.get("comment")));
    if (method == "POST" && matches!(path, "/api/inbox" | "/api/inbox/read"))
        || (method == "PUT" && head == "tasks" && n == 2 && comment_only)
    {
        return None;
    }
    if sup
        && ((matches!(method, "POST" | "PUT") && matches!(head, "tasks" | "branches"))
            || (method == "POST" && matches!(path, "/api/logs" | "/api/orchestrate/run"))
            || (method == "DELETE" && matches!(head, "tasks" | "branches") && n == 2)
            || (method == "POST" && head == "agents")
            || (method == "PUT" && head == "agents" && n == 2))
    {
        return None;
    }
    Some((403, "Это действие в лаборатории не разрешено вашей роли"))
}

/// `user_of`: имя для X-Synapse-User — [\w.@-]{1,36}.
fn user_of(uid: &str, name: &str, role: &str) -> String {
    let src = if !name.is_empty() { name } else { uid };
    let cleaned: String = src
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '.' || c == '@' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(36)
        .collect();
    let u = cleaned.trim_matches('_');
    if u.is_empty() {
        role.into()
    } else {
        u.into()
    }
}

/// `urllib.parse.quote(s, safe="")`.
fn quote(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// CSRF для /lab/api/*: Python проверяет его по пути без префикса /lab (как у собственного /api/*).
fn lab_csrf_missing(app: &App, req: &Req) -> bool {
    if !matches!(req.method.as_str(), "POST" | "PUT" | "DELETE")
        || req.header("Authorization").is_some_and(|v| !v.is_empty())
    {
        return false;
    }
    let (tok, src) = App::session_token(req);
    if src != "cookie" {
        return false;
    }
    let mut sec = app.sec();
    if sec.session(&tok, false).is_none() {
        return false;
    }
    !sec.csrf_ok(&tok, req.h("X-BF-CSRF"))
}

/// Исполнение на площадке через /lab — опасный запуск человеком (L7): kill-switch 423, повторный пароль, danger_exec.
fn lab_exec_gate(
    app: &App,
    req: &Req,
    method: &str,
    rest: &str,
    obj: &Value,
    role: &str,
) -> Option<Resp> {
    let ctx = DangerCtx {
        channel: "synapse_lab".into(),
        node: "hub".into(),
        action: clip(&format!("{method} {rest}"), 60),
        args: if obj.is_object() {
            obj.clone()
        } else {
            json!({})
        },
        who: app.request_identity(req, None).1,
        role: Some(role.into()),
        ip: req.peer.clone(),
        ..Default::default()
    };
    let gate = |ctx: &DangerCtx| crate::exec::danger_gate(app, ctx).map(|(c, v)| Resp::json(c, &v));
    if crate::exec::halted(app) {
        return gate(&ctx);
    }
    if let Some(r) = app.require_super(
        req,
        true,
        "исполнение на площадке NeuroLaB — нажмите 🔐 Подтвердить пароль в хабе и повторите (подтверждение действует 5 минут)",
    ) {
        return Some(r);
    }
    gate(&ctx)
}

/// /lab и /lab/* (`_lab` + `synapse_proxy.handle`). Маршрут из таблицы уже проверен вызывающим.
pub fn lab(app: &App, req: &Req) -> Resp {
    let method = req.method.as_str();
    if matches!(method, "POST" | "PUT" | "DELETE") {
        if !crate::handler::origin_ok(app, req) {
            app.audit(
                "origin_denied",
                &req.peer,
                &format!(
                    "{} Origin={}",
                    clip(&req.target, 120),
                    clip(req.h("Origin"), 80)
                ),
                "",
            );
            return Resp::json(
                403,
                &json!({"error": "Запрос с чужого сайта (Origin) отклонён"}),
            )
            .closing();
        }
        if !crate::handler::json_ct(req) {
            return Resp::json(
                415,
                &json!({"error": "Нужен Content-Type: application/json"}),
            )
            .closing();
        }
    }
    let s = settings_of(app);
    if !truthy(s.get("enabled")) {
        return Resp::json(404, &json!({"error": "Лаборатория (синапс) выключена"}));
    }
    if req.path == "/lab" {
        let mut r = Resp::new(301);
        r.add("Location", "/lab/");
        r.add("Content-Length", "0");
        return r;
    }
    let rest = &req.path["/lab".len()..];
    let plain = crate::routes::unquote(rest);
    if plain.contains('\\')
        || plain.contains('\0')
        || plain.contains("//")
        || plain.split('/').any(|seg| seg == "." || seg == "..")
    {
        return Resp::json(400, &json!({"error": "недопустимый путь"}));
    }
    let upstream = upstream_of(&s);
    if !loopback_upstream(&json!(upstream)) {
        return Resp::json(
            500,
            &json!({"error": "settings.synapse.upstream — только http://127.0.0.1:<порт>"}),
        );
    }
    let target = if req.query.is_empty() {
        rest.to_string()
    } else {
        format!("{rest}?{}", req.query)
    };
    let host = url_parts(&upstream).map(|p| p.1).unwrap_or_default();
    if !rest.starts_with("/api/") {
        if method != "GET"
            || plain
                .trim_start_matches('/')
                .to_lowercase()
                .starts_with("api")
        {
            return Resp::json(405, &json!({"error": "только GET для страниц лаборатории"}));
        }
        if let Err(r) = app.gate(req, &req.path) {
            return r;
        }
        return lab_reply(
            &req.peer,
            &upstream,
            "GET",
            &target,
            &pass_headers(req, &host),
            b"",
        );
    }
    if lab_csrf_missing(app, req) {
        app.audit("csrf_denied", &req.peer, &clip(rest, 120), "");
        return Resp::json(
            403,
            &json!({"error": "csrf_required", "message": "Нет заголовка X-BF-CSRF для запроса с cookie сессии — обновите вкладку"}),
        );
    }
    let role = match app.gate(req, rest) {
        Ok(r) => r,
        Err(r) => return r,
    };
    match req.body_error {
        Some(BodyError::TooLarge) => {
            return Resp::json(413, &json!({"error": "слишком большой запрос"})).closing()
        }
        Some(_) => return Resp::json(400, &json!({"error": "неверный Content-Length"})).closing(),
        None => {}
    }
    if req.body.len() > MAX_BODY {
        return Resp::json(413, &json!({"error": "слишком большой запрос"}));
    }
    let body: &[u8] = if matches!(method, "POST" | "PUT") {
        &req.body
    } else {
        b""
    };
    let obj: Value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(body).unwrap_or(Value::Null)
    };
    if !obj.is_object() {
        return Resp::json(400, &json!({"error": "тело запроса — JSON-объект"}));
    }
    let ch = if req.shield {
        "shield"
    } else if crate::net::is_loopback_str(&req.peer) {
        "loopback"
    } else {
        "net"
    };
    let ip = req.peer.as_str();
    if let Some((code, msg)) = allowed(method, rest, &obj, &role, ch) {
        app.audit("synapse_denied", ip, &format!("{method} {rest}"), &role);
        return Resp::json(code, &json!({"error": msg}));
    }
    let exec = is_exec(method, rest, &obj);
    if exec {
        if let Some(r) = lab_exec_gate(app, req, method, rest, &obj, &role) {
            app.audit(
                "synapse_denied",
                ip,
                &format!("{method} {rest}: {}", r.status),
                &role,
            );
            return r;
        }
    }
    let key = app.sec().synapse_key();
    if key.is_empty() {
        return Resp::json(
            503,
            &json!({"error": "нет ключа синапса — выключите и включите лабораторию"}),
        );
    }
    let (uid, name) = app.request_identity(req, None);
    let user = quote(&user_of(&uid, &name, &role));
    let ts = (now() as i64).to_string();
    let nonce = crate::util::token_hex(16);
    let up_role = if role == "dev_admin" {
        "super_admin"
    } else {
        role.as_str()
    };
    let mut hdrs = pass_headers(req, &host);
    let sig = signature(
        key.as_bytes(),
        method,
        &target,
        &ts,
        &nonce,
        &user,
        up_role,
        ch,
        body,
    );
    for (k, v) in [
        ("X-Synapse-User", user.as_str()),
        ("X-Synapse-Role", up_role),
        ("X-Synapse-Channel", ch),
        ("X-Synapse-Ts", ts.as_str()),
        ("X-Synapse-Nonce", nonce.as_str()),
        ("X-Synapse-Sig", sig.as_str()),
    ] {
        hdrs.push((k.into(), v.into()));
    }
    if exec {
        app.audit(
            "synapse_exec",
            ip,
            &format!("{method} {rest} as {user}"),
            &role,
        );
    }
    lab_reply(&req.peer, &upstream, method, &target, &hdrs, body)
}

// ---- POST /api/synapse/exec ----------------------------------------------------------------------------------

/// Одноразовые nonce служебных запросов площадки в пределах окна подписи.
fn nonce_use(nonce: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashMap<String, f64>>> = OnceLock::new();
    const CAP: usize = 20000;
    let mut seen = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let t = now();
    if seen.len() >= CAP / 2 {
        seen.retain(|_, exp| *exp >= t);
    }
    if seen.contains_key(nonce) || seen.len() >= CAP {
        return false;
    }
    seen.insert(nonce.to_string(), t + 2.0 * WINDOW);
    true
}

fn ok_false(code: u16, error: &str) -> Resp {
    Resp::json(code, &json!({"ok": false, "error": error}))
}

/// `node_shell_prepare(..., "synapse")`: узел из реестра → включён (409) → exec_enabled (403) → kill-switch (423 и
/// событие danger_exec до исполнения) → запрет установщика агента.
fn synapse_check(app: &App, node: &str, command: &str) -> Option<(u16, String)> {
    let cfg = app.cfg().nodes.get(node).cloned();
    let Some(cfg) = cfg else {
        return Some((404, format!("узла «{node}» нет в реестре хаба")));
    };
    if !cfg.get("enabled").is_none_or(|v| truthy(Some(v))) {
        return Some((409, format!("узел «{node}» выключен в хабе")));
    }
    if !truthy(cfg.get("exec_enabled")) {
        return Some((
            403,
            format!("на узле «{node}» выполнение команд выключено (exec_enabled)"),
        ));
    }
    if crate::exec::halted(app) {
        let ctx = DangerCtx {
            channel: "synapse".into(),
            node: node.into(),
            action: "shell".into(),
            args: json!({"command": command}),
            ..Default::default()
        };
        crate::exec::danger_event(app, &ctx, "отказ 423 (kill-switch)");
        return Some((423, "halted".into()));
    }
    let why = crate::exec::tool_block_reason(command);
    if !why.is_empty() {
        return Some((403, why));
    }
    None
}

fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

/// POST /api/synapse/exec от площадки (`service_exec`).
pub fn service_exec(app: &App, req: &Req) -> Resp {
    let s = settings_of(app);
    if !truthy(s.get("enabled")) {
        return ok_false(404, "синапс выключен");
    }
    let ip = req.peer.as_str();
    if !crate::net::is_loopback_str(ip) || req.shield {
        app.audit("synapse_exec_denied", ip, "не loopback", "");
        return ok_false(403, "только с этой машины");
    }
    let n: i64 = match req.body_error {
        Some(BodyError::TooLarge) => i64::MAX,
        Some(_) => -1,
        None => req
            .header("Content-Length")
            .map(|v| v.trim().parse::<i64>().unwrap_or(-1))
            .unwrap_or(0),
    };
    if !(1..=64 * 1024).contains(&n) || req.body.len() as i64 != n {
        return ok_false(if n > 0 { 413 } else { 400 }, "тело 1 Б – 64 КБ").closing();
    }
    let body = &req.body;
    let key = app.sec().synapse_key();
    let hv = |k: &str| req.h(k).to_string();
    let (user, role, ch, ts, nonce, sig) = (
        hv("X-Synapse-User"),
        hv("X-Synapse-Role"),
        hv("X-Synapse-Channel"),
        hv("X-Synapse-Ts"),
        hv("X-Synapse-Nonce"),
        hv("X-Synapse-Sig"),
    );
    let ts_ok = (9..=11).contains(&ts.len()) && ts.bytes().all(|b| b.is_ascii_digit());
    let good = !key.is_empty()
        && (user.as_str(), role.as_str(), ch.as_str())
            == (SERVICE_USER, SERVICE_ROLE, SERVICE_CHANNEL)
        && ts_ok
        && (now() - ts.parse::<f64>().unwrap_or(0.0)).abs() <= WINDOW
        && (8..=128).contains(&nonce.chars().count())
        && bf_proto::util::ct_eq(
            signature(
                key.as_bytes(),
                "POST",
                &req.target,
                &ts,
                &nonce,
                &user,
                &role,
                &ch,
                body,
            )
            .as_bytes(),
            sig.trim().to_lowercase().as_bytes(),
        );
    if !good || !nonce_use(&nonce) {
        app.audit("synapse_exec_denied", ip, "подпись/окно/повтор", "");
        return ok_false(401, "неверная подпись синапса");
    }
    let bad = || ok_false(400, "нужно {node, shell, command, timeout?}");
    let Ok(obj) = serde_json::from_slice::<Value>(body) else {
        return bad();
    };
    let (Some(node), Some(command)) = (obj.get("node"), obj.get("command")) else {
        return bad();
    };
    let node = crate::util::py_str(node);
    let command = crate::util::py_str(command);
    let shell = match obj.get("shell") {
        Some(v) if truthy(Some(v)) => crate::util::py_str(v),
        _ => "powershell".into(),
    };
    let timeout = match obj.get("timeout") {
        Some(v) if truthy(Some(v)) => match py_int(v) {
            Some(t) => t,
            None => return bad(),
        },
        _ => 120,
    }
    .clamp(1, 600);
    if !SHELLS.contains(&shell.as_str()) || command.trim().is_empty() {
        return ok_false(
            400,
            &format!("shell: {}; command не пустая", SHELLS.join(" | ")),
        );
    }
    let field = |k: &str, n: usize| -> String {
        obj.get(k)
            .filter(|v| truthy(Some(v)))
            .map(crate::util::py_str)
            .unwrap_or_default()
            .chars()
            .take(n)
            .collect()
    };
    let approved = {
        let a = field("approved_by", 60);
        if a.is_empty() {
            "?".to_string()
        } else {
            a
        }
    };
    let mut who = format!("{} подтвердил {approved}", field("ref", 40));
    let cmd_sha = bf_proto::util::sha256_hex(command.as_bytes());
    let approval = field("approval_id", 60);
    if !approval.is_empty() {
        if field("approval_node", usize::MAX) != node
            || field("approval_sha256", usize::MAX).to_lowercase() != cmd_sha
        {
            app.audit(
                "synapse_exec_denied",
                ip,
                &format!("{node} [{shell}] {who}: подтверждение {approval} выдано для другой команды или узла"),
                SERVICE_USER,
            );
            return ok_false(409, "подтверждение выдано для другой команды или узла");
        }
        who += &format!(" (подтверждение {approval})");
    } else {
        who += " (без привязки подтверждения)";
    }
    who += &format!(" sha256 {}", &cmd_sha[..12]);
    if let Some((code, why)) = synapse_check(app, &node, &command) {
        app.audit(
            "synapse_exec_denied",
            ip,
            &format!("{node} [{shell}] {who}: {}", clip(&why, 120)),
            SERVICE_USER,
        );
        return ok_false(code, &why);
    }
    app.audit(
        "synapse_node_exec",
        ip,
        &format!("{node} [{shell}] {who}: {}", clip(&command, 300)),
        SERVICE_USER,
    );
    let ctx = DangerCtx {
        channel: "synapse".into(),
        ip: ip.into(),
        ..Default::default()
    };
    let run = crate::exec::run_node_shell(
        app,
        &node,
        &shell,
        &command,
        &json!(timeout),
        ctx,
        None,
        None,
    );
    let result = if run.result.is_object() {
        run.result
    } else {
        json!({"ok": false, "error": "timeout"})
    };
    Resp::json(200, &result)
}

// ---- POST /api/security/synapse ------------------------------------------------------------------------------

fn upstream_alive(upstream: &str) -> bool {
    use std::io::Read;
    let url = format!("{}/api/status", upstream.trim_end_matches('/'));
    let Ok(req) = ureq::http::Request::builder()
        .method("GET")
        .uri(url.as_str())
        .body(Vec::<u8>::new())
    else {
        return false;
    };
    let a = agent();
    let req = a
        .configure_request(req)
        .timeout_global(Some(Duration::from_secs(2)))
        .build();
    match a.run(req) {
        Ok(r) => {
            let ok = r.status().as_u16() == 200;
            let _ = r
                .into_body()
                .into_reader()
                .take(64 * 1024)
                .read_to_end(&mut vec![]);
            ok
        }
        Err(_) => false,
    }
}

fn status(app: &App) -> Value {
    let s = settings_of(app);
    let up = s.get("upstream").cloned().unwrap_or(json!(""));
    let enabled = truthy(s.get("enabled"));
    let alive = enabled && loopback_upstream(&up) && upstream_alive(up.as_str().unwrap_or(""));
    let kf = s.get("key_file").cloned().unwrap_or(json!(""));
    let key = app.sec().synapse_key();
    let synced = !key.is_empty()
        && valid_key_file(&kf)
        && read_key_file(kf.as_str().unwrap_or("")).as_deref() == Some(key.as_str());
    let kf_out = if truthy(Some(&kf)) { kf } else { json!("") };
    let up_out = if truthy(Some(&up)) { up } else { json!("") };
    json!({"enabled": enabled, "upstream": up_out, "key_file": kf_out, "key_set": !key.is_empty(),
        "key_synced": synced, "upstream_alive": alive, "path": "/lab/"})
}

/// POST /api/security/synapse (супер-админ): status | configure | enable | disable | rotate.
pub fn r_security_synapse(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let action = match body.get("action") {
        Some(v) if truthy(Some(v)) => crate::util::py_str(v),
        _ => "status".into(),
    };
    let app = c.app;
    let ip = c.ip().to_string();
    if action == "status" {
        return Resp::json(200, &json!({"synapse": status(app)}));
    }
    if matches!(action.as_str(), "configure" | "enable" | "rotate") {
        if let Some(r) = app.require_super(c.req, true, "ключ синапса") {
            return r;
        }
    }
    let fail = |e: String| Resp::json(500, &json!({"error": e}));
    match action.as_str() {
        "configure" => {
            let mut upd = serde_json::Map::new();
            let mut shown = vec![];
            if let Some(u) = body.get("upstream") {
                if !loopback_upstream(u) {
                    return Resp::json(
                        400,
                        &json!({"error": "upstream: только http://127.0.0.1:<порт> (площадка на этой машине)"}),
                    );
                }
                let u = u.as_str().unwrap_or("").trim_end_matches('/').to_string();
                shown.push(format!("upstream={u}"));
                upd.insert("upstream".into(), json!(u));
            }
            if let Some(k) = body.get("key_file") {
                if !valid_key_file(k) {
                    return Resp::json(
                        400,
                        &json!({"error": "key_file: путь к synapse.key в существующей папке (NeuroLaB/data/synapse.key)"}),
                    );
                }
                let k = k.as_str().unwrap_or("").to_string();
                shown.push(format!("key_file={k}"));
                upd.insert("key_file".into(), json!(k));
            }
            if let Err(e) = app.update_settings(&json!({"synapse": upd})) {
                return fail(e);
            }
            app.audit("synapse_configured", &ip, &shown.join(", "), "super_admin");
            sync_key_file(app);
            Resp::json(200, &json!({"status": "ok", "synapse": status(app)}))
        }
        "enable" => {
            if !valid_key_file(settings_of(app).get("key_file").unwrap_or(&Value::Null)) {
                return Resp::json(
                    400,
                    &json!({"error": "сначала укажите файл ключа площадки: action=configure, key_file=…/NeuroLaB/data/synapse.key"}),
                );
            }
            ensure_key(app);
            if let Err(e) = app.update_settings(&json!({"synapse": {"enabled": true}})) {
                return fail(e);
            }
            let ok = sync_key_file(app);
            app.audit(
                "synapse_enabled",
                &ip,
                if ok {
                    "ключ передан площадке"
                } else {
                    "ключ площадке НЕ записан"
                },
                "super_admin",
            );
            Resp::json(
                200,
                &json!({"status": "ok", "synapse": status(app),
                "note": "Лаборатория открыта по адресу хаба /lab/ — ролям admin и super_admin; исполнение кода — только супер-админу по контуру или с этой машины."}),
            )
        }
        "disable" => {
            if let Err(e) = app.update_settings(&json!({"synapse": {"enabled": false}})) {
                return fail(e);
            }
            app.audit("synapse_disabled", &ip, "", "super_admin");
            Resp::json(200, &json!({"status": "ok", "synapse": status(app)}))
        }
        "rotate" => {
            rotate_key(app);
            let ok = sync_key_file(app);
            app.audit(
                "synapse_key_rotated",
                &ip,
                if ok {
                    "ключ передан площадке"
                } else {
                    "площадка выключена или без файла ключа"
                },
                "super_admin",
            );
            Resp::json(200, &json!({"status": "ok", "synapse": status(app)}))
        }
        _ => Resp::json(
            400,
            &json!({"error": "action: status|configure|enable|disable|rotate"}),
        ),
    }
}

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/security/synapse" => r_security_synapse,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_and_matrix() {
        assert!(loopback_upstream(&json!("http://127.0.0.1:5800")));
        assert!(loopback_upstream(&json!("http://localhost:5800/")));
        assert!(!loopback_upstream(&json!("http://10.0.0.1:5800")));
        assert!(!loopback_upstream(&json!("https://127.0.0.1:5800")));
        assert!(!loopback_upstream(&json!("http://127.0.0.1:5800/x")));
        assert!(!loopback_upstream(&json!("http://127.0.0.1.evil:5800")));
        assert!(is_exec("POST", "/api/runs", &json!({})));
        assert!(allowed("POST", "/api/runs", &json!({}), "admin", "loopback").is_some());
        assert!(allowed("POST", "/api/runs", &json!({}), "super_admin", "net").is_some());
        assert!(allowed("POST", "/api/runs", &json!({}), "super_admin", "loopback").is_none());
        assert!(allowed("GET", "/api/tasks", &json!({}), "admin", "net").is_none());
        assert!(allowed("GET", "/api/tasks", &json!({}), "user", "loopback").is_some());
        assert_eq!(user_of("", "Иван Петров!", "admin"), "Иван_Петров");
        assert_eq!(quote("a@b"), "a%40b");
    }

    #[test]
    fn signature_matches_python() {
        // python3 -c "import synapse_proxy as s; print(s.signature(b'k','POST','/api/synapse/exec','1','n','u','r','c',b'{}'))"
        let sig = signature(
            b"k",
            "POST",
            "/api/synapse/exec",
            "1",
            "n",
            "u",
            "r",
            "c",
            b"{}",
        );
        assert_eq!(
            sig,
            "b12f81cf1003e9c170f3587bcc49fa9d68fd42f0201201d4e21607ad8e94f4fc"
        );
    }
}
