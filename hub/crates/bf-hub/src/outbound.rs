//! Исходящие запросы хаба: к агентам узлов, LLM-серверам и облачным API (hub_parts/06_stepup.py `http_*_json`,
//! 08_node_identity.py `node_urlopen`).
//!
//! Безопасность не слабее Python-хаба: агенту узла с личностью запрос подписывается v2 и ответ без верной подписи
//! отбрасывается; режим v2_only, привязка к устройству Tailscale и «только через контур» отказывают. Узлу с
//! сертификатом контура запрос уходит по контуру Shield (mTLS 1.3, `shield_net::open`), а не открытым HTTP.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;

use crate::app::App;
use crate::util::{now, truthy};

pub const UA: &str = "BlackFoxHub/3";

/// Ответ: код, заголовки (имена строчными), тело.
pub struct Reply {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Result<Value, String> {
        serde_json::from_slice(&self.body).map_err(|e| format!("ответ не JSON: {e}"))
    }
}

fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        crate::tls_out::agent_config()
            .http_status_as_error(false)
            .user_agent(UA)
            .build()
            .new_agent()
    })
}

/// Агент Легиона (`_legion_opener`): без прокси из окружения и без переходов по перенаправлениям.
fn agent_direct() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        crate::tls_out::agent_config()
            .http_status_as_error(false)
            .proxy(None)
            .max_redirects(0)
            .user_agent(UA)
            .build()
            .new_agent()
    })
}

/// Открытый ответ: тело читается потоком.
pub struct Open {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Box<dyn Read + Send>,
}

/// Сырой запрос без правил узлов; тело ответа не читается.
pub fn open(
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<Open, String> {
    open_with(agent(), method, url, body, headers, timeout)
}

fn open_with(
    agent: &ureq::Agent,
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<Open, String> {
    let mut b = ureq::http::Request::builder().method(method).uri(url);
    for (k, v) in headers {
        b = b.header(k.as_str(), v.as_str());
    }
    let req = b
        .body(body.map(|x| x.to_vec()).unwrap_or_default())
        .map_err(|e| e.to_string())?;
    let req = agent
        .configure_request(req)
        .timeout_global(Some(timeout))
        .build();
    let resp = agent.run(req).map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let mut hs = HashMap::new();
    for (k, v) in resp.headers() {
        hs.insert(
            k.as_str().to_ascii_lowercase(),
            String::from_utf8_lossy(v.as_bytes()).into_owned(),
        );
    }
    Ok(Open {
        status,
        headers: hs,
        body: Box::new(resp.into_body().into_reader()),
    })
}

/// Запрос по маршруту `node_guard`: через контур (адрес порта контура узла и его личность) или напрямую.
pub(crate) fn open_routed(
    app: &App,
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    timeout: Duration,
    route: &Option<(String, String)>,
) -> Result<Open, String> {
    match route {
        Some((surl, identity)) => {
            crate::shield_net::open(app, method, surl, body, headers, timeout, identity)
        }
        None => open(method, url, body, headers, timeout),
    }
}

/// Как `raw`, но по маршруту `node_guard`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn raw_routed(
    app: &App,
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    timeout: Duration,
    limit: u64,
    route: &Option<(String, String)>,
) -> Result<Reply, String> {
    let o = open_routed(app, method, url, body, headers, timeout, route)?;
    let mut out = vec![];
    o.body
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(Reply {
        status: o.status,
        headers: o.headers,
        body: out,
    })
}

/// Сырой запрос без правил узлов, тело ответа до `limit` байт.
pub fn raw(
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    timeout: Duration,
    limit: u64,
) -> Result<Reply, String> {
    let o = open(method, url, body, headers, timeout)?;
    let mut out = vec![];
    o.body
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(Reply {
        status: o.status,
        headers: o.headers,
        body: out,
    })
}

/// Как `urllib`: код ответа 4xx/5xx — ошибка «HTTP Error N: …».
fn ok_or_http_error(r: Reply) -> Result<Reply, String> {
    if r.status >= 400 {
        return Err(format!(
            "HTTP Error {}: {}",
            r.status,
            crate::http::reason(r.status).0
        ));
    }
    Ok(r)
}

pub(crate) fn host_port(url: &str) -> Option<(String, u16, String, String)> {
    let uri: ureq::http::Uri = url.parse().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let host = uri
        .host()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let port = uri
        .port_u16()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    let target = uri
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    Some((
        host,
        port,
        scheme,
        if target.is_empty() {
            "/".into()
        } else {
            target
        },
    ))
}

fn is_loopback_host(h: &str) -> bool {
    h == "localhost" || crate::net::is_loopback_str(h)
}

/// `_is_tailnet_or_lan`.
fn tailnet_or_lan(host: &str) -> bool {
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => {
            let cgnat = matches!(ip, std::net::IpAddr::V4(v) if (u32::from(v) & 0xffc0_0000) == 0x6440_0000);
            !ip.is_loopback() && (crate::net::is_private(&ip.to_string()) || cgnat)
        }
        Err(_) => host.ends_with(".ts.net") || !host.contains('.'),
    }
}

/// Узел, чей агент слушает этот host:port (`node_for_url`).
pub fn node_for_url(app: &App, url: &str) -> String {
    let Some((host, port, _, _)) = host_port(url) else {
        return String::new();
    };
    let (nodes, settings) = {
        let c = app.cfg();
        (c.nodes.clone(), c.settings.clone())
    };
    for (key, cfg) in &nodes {
        let tel = crate::nodes::resolve_telemetry(cfg, &settings);
        let turl = tel.get("url").and_then(Value::as_str).unwrap_or("");
        if tel.get("type").and_then(Value::as_str) != Some("agent") || turl.is_empty() {
            continue;
        }
        if let Some((h, p, _, _)) = host_port(turl) {
            if h == host && p == port {
                return key.clone();
            }
        }
    }
    String::new()
}

/// Личность узла: (kver, K_node) для статуса active/migrating (node_identity.Registry.active).
pub fn identity_active(app: &App, node: &str) -> Option<(i64, [u8; 32])> {
    let rec = read_identity(app, node)?;
    if !matches!(
        rec.get("status").and_then(Value::as_str),
        Some("active" | "migrating")
    ) {
        return None;
    }
    let kver = rec
        .get("kver")
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))?;
    let master = app.sec().node_master();
    Some((kver, bf_proto::sign_v2::derive_k_node(&master, node, kver)))
}

fn read_identity(app: &App, node: &str) -> Option<Value> {
    let data = bf_store::read_json(&app.data_dir.join("node_identity.json")).ok()??;
    let nodes = data.get("nodes").unwrap_or(&data);
    nodes.get(node).cloned()
}

/// `ts_whois`: устройство тейлнета за адресом, кэш 5 минут.
fn ts_whois(ip: &str) -> Option<(String, String)> {
    type Seen = (f64, Option<(String, String)>);
    static CACHE: OnceLock<Mutex<HashMap<String, Seen>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((t, v)) = cache.lock().unwrap().get(ip) {
        if now() - t < 300.0 {
            return v.clone();
        }
    }
    let out = crate::net::tailscale_whois(ip).and_then(|d| {
        let n = d.get("Node")?;
        let sid = n
            .get("StableID")?
            .as_str()
            .filter(|s| !s.is_empty())?
            .to_string();
        let name = n
            .get("ComputedName")
            .or_else(|| n.get("Name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Some((sid, name))
    });
    cache
        .lock()
        .unwrap()
        .insert(ip.into(), (now(), out.clone()));
    out
}

/// `node_device_check`: личность закреплена за устройством Tailscale (ADR L2).
fn device_check(app: &App, node: &str, host: &str) -> Result<(), String> {
    // привязка лежит в поле "ts" (node_identity.py bind_device)
    let bound = read_identity(app, node).and_then(|r| r.get("ts").cloned());
    let Some(sid) = bound
        .as_ref()
        .and_then(|b| b.get("stable_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    if host.is_empty() || is_loopback_host(host) {
        return Ok(());
    }
    let Some((seen, name)) = ts_whois(host) else {
        return Ok(());
    };
    if seen == sid {
        return Ok(());
    }
    // одно событие на новое несовпадение (как flag_mismatch), а не на каждую команду
    static FLAGGED: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let new = FLAGGED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(node.to_string(), seen.clone())
        .as_deref()
        != Some(seen.as_str());
    if new {
        let bound_host = bound
            .as_ref()
            .and_then(|b| b.get("hostname"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("?");
        let seen_host = if name.is_empty() { "?" } else { &name };
        app.audit("ts_whois_mismatch", host, &format!("{node}: вместо устройства {bound_host} ({sid}) отвечает {seen_host} ({seen}) — команды узлу остановлены до подтверждения"), "");
    }
    Err(format!("по адресу узла «{node}» отвечает другое устройство Tailscale ({}) — команды не отправляются. Если устройство сменили вы: bf-hub.exe --confirm-node-device {node}",
        if name.is_empty() { &seen } else { &name }))
}

fn node_auth_mode(app: &App) -> String {
    let m = app
        .cfg()
        .settings
        .pointer("/security/node_auth/mode")
        .and_then(Value::as_str)
        .unwrap_or("dual")
        .to_string();
    if matches!(m.as_str(), "legacy" | "dual" | "v2_only") {
        m
    } else {
        "dual".into()
    }
}

/// Узел за контуром Shield по этому адресу (`shield_route` без построения URL контура).
fn shield_node(app: &App, host: &str) -> Option<String> {
    if !app.shield_on() || host.is_empty() || is_loopback_host(host) {
        return None;
    }
    let c = app.cfg();
    for (key, cfg) in &c.nodes {
        if !truthy(cfg.pointer("/shield/identity")) {
            continue;
        }
        let tel = cfg
            .pointer("/telemetry/url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let ep = cfg.get("endpoint").and_then(Value::as_str).unwrap_or("");
        if host == crate::nodes::endpoint_host(ep) || host == crate::nodes::endpoint_host(tel) {
            return Some(key.clone());
        }
    }
    None
}

/// `node_urlopen`: запрос к узлу по правилам кластера. expect_json — тело разберут как JSON, подпись ответа узла
/// сверяется при любом Content-Type (NS9).
/// Подписанные заголовки, узел, его личность (для проверки ответа) и маршрут через контур (адрес, личность узла).
pub(crate) type Guarded = (
    Vec<(String, String)>,
    String,
    Option<(i64, [u8; 32])>,
    Option<(String, String)>,
);

/// Правила кластера для запроса к узлу: подпись, отказы. -> заголовки и личность узла (для проверки ответа).
pub(crate) fn node_guard(
    app: &App,
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    mut headers: Vec<(String, String)>,
) -> Result<Guarded, String> {
    let (host, _, _, target) = host_port(url).ok_or_else(|| format!("неверный адрес: {url}"))?;
    let mode = node_auth_mode(app);
    let node = if mode != "legacy" {
        node_for_url(app, url)
    } else {
        String::new()
    };
    let mut ident = None;
    if !node.is_empty() {
        ident = identity_active(app, &node);
        if let Some((kver, k_node)) = ident {
            device_check(app, &node, &host)?;
            headers.retain(|(k, _)| {
                !matches!(
                    k.to_ascii_lowercase().as_str(),
                    "x-bf-ts" | "x-bf-nonce" | "x-bf-sig" | "x-bf-token"
                )
            });
            let h = bf_proto::sign_v2::sign_headers(
                &k_node,
                &node,
                kver,
                method,
                &target,
                // тело /upload — мусор для замера скорости: узел сверяет подпись с пустым телом
                if target == "/upload" { b"" } else { body.unwrap_or(b"") },
                bf_proto::sign_v2::Direction::H2n,
            )
            .map_err(|e| e.to_string())?;
            headers.extend([
                ("X-BF-Node".into(), h.node),
                ("X-BF-Kver".into(), h.kver),
                ("X-BF-Ts".into(), h.ts),
                ("X-BF-Nonce".into(), h.nonce),
                ("X-BF-Sig2".into(), h.sig),
            ]);
        } else if mode == "v2_only" {
            return Err(format!(
                "режим v2_only: у узла «{node}» нет личности — команды ему не отправляются"
            ));
        }
    }
    if let Some(route) = crate::shield_net::route(app, url) {
        return Ok((headers, node, ident, Some(route)));
    }
    if let Some(sn) = shield_node(app, &host) {
        // контур включён в настройках, но ЦС или сертификата хаба нет: открытым HTTP узлу с сертификатом не шлём
        return Err(format!("узел «{sn}» за защищённым контуром, а контур не готов (нет ЦС или сертификата хаба) — открытым HTTP команды не отправляются"));
    }
    if ident.is_some()
        && !is_loopback_host(&host)
        && truthy(
            app.cfg()
                .nodes
                .get(&node)
                .and_then(|c| c.pointer("/shield/required")),
        )
    {
        return Err(format!("узлу «{node}» команды отправляются только через защищённый контур, а он выключен или недоступен"));
    }
    if app.shield_on()
        && truthy(app.cfg().settings.pointer("/security/shield/strict"))
        && tailnet_or_lan(&host)
    {
        return Err(format!(
            "строгий режим контура: {host} без защищённого канала — спарьте узел заново"
        ));
    }
    Ok((headers, node, ident, None))
}

/// Запрос к узлу с телом ответа целиком.
pub fn node_request(
    app: &App,
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: Vec<(String, String)>,
    timeout: Duration,
    expect_json: bool,
) -> Result<Reply, String> {
    ok_or_http_error(node_request_any(
        app,
        method,
        url,
        body,
        headers,
        timeout,
        expect_json,
    )?)
}

/// Как `node_request`, но ответ с кодом ошибки возвращается как есть (подпись ответа сверяется только у 2xx/3xx,
/// как в Python: HTTPError поднимается до проверки подписи).
pub fn node_request_any(
    app: &App,
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: Vec<(String, String)>,
    timeout: Duration,
    expect_json: bool,
) -> Result<Reply, String> {
    let (headers, node, ident, route) = node_guard(app, method, url, body, headers)?;
    let r = raw_routed(app, method, url, body, &headers, timeout, 64 << 20, &route)?;
    verified(app, r, &headers, &node, ident, expect_json)
}

/// `legion_node_urlopen`: запрос Легиона к узлу — только HTTP(S), без прокси, по закреплённому контуру
/// (`_legion_check_required`); подпись ответа узла с личностью сверяется как в `node_request_any`.
pub(crate) fn legion_request_any(
    app: &App,
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: Vec<(String, String)>,
    timeout: Duration,
    limit: u64,
) -> Result<Reply, String> {
    let (headers, node, ident, route) = legion_guard(app, method, url, body, headers)?;
    let o = match &route {
        Some(_) => open_routed(app, method, url, body, &headers, timeout, &route)?,
        None => open_with(agent_direct(), method, url, body, &headers, timeout)?,
    };
    let mut out = vec![];
    o.body
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    let r = Reply {
        status: o.status,
        headers: o.headers,
        body: out,
    };
    verified(app, r, &headers, &node, ident, false)
}

/// Как `node_open`, но для Легиона (`legion_node_urlopen`).
pub(crate) fn legion_open(
    app: &App,
    url: &str,
    body: &[u8],
    headers: Vec<(String, String)>,
    timeout: Duration,
) -> Result<Open, String> {
    let (headers, node, ident, route) = legion_guard(app, "POST", url, Some(body), headers)?;
    let o = match &route {
        Some(_) => open_routed(app, "POST", url, Some(body), &headers, timeout, &route)?,
        None => open_with(agent_direct(), "POST", url, Some(body), &headers, timeout)?,
    };
    if ident.is_some()
        && o.headers
            .get("content-type")
            .is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json"))
    {
        return Err(format!(
            "ответ узла «{node}» JSON без проверки подписи — используйте node_request"
        ));
    }
    Ok(o)
}

fn legion_guard(
    app: &App,
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    headers: Vec<(String, String)>,
) -> Result<Guarded, String> {
    let scheme = url
        .split_once("://")
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();
    if scheme != "http" && scheme != "https" {
        return Err("Легион поддерживает только HTTP(S) для узлов".into());
    }
    let g = node_guard(app, method, url, body, headers)?;
    crate::legion::check_required(app, url, g.3.as_ref())?;
    Ok(g)
}

fn verified(
    app: &App,
    r: Reply,
    headers: &[(String, String)],
    node: &str,
    ident: Option<(i64, [u8; 32])>,
    expect_json: bool,
) -> Result<Reply, String> {
    if r.status >= 400 {
        return Ok(r);
    }
    if let Some((_, k_node)) = ident {
        let ctype = r
            .headers
            .get("content-type")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if expect_json || ctype.starts_with("application/json") {
            let nonce = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("X-BF-Nonce"))
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let got = r.headers.get("x-bf-resp-sig").cloned().unwrap_or_default();
            let want = bf_proto::sign_v2::resp_signature(&k_node, &nonce, r.status, Some(&r.body));
            if !bf_proto::util::ct_eq(got.as_bytes(), want.as_bytes()) {
                app.audit(
                    "node_resp_sig_bad",
                    "",
                    &format!("{node}: ответ без верной подписи узла отброшен"),
                    "",
                );
                return Err(format!("ответ узла «{node}» без верной подписи — отброшен"));
            }
        }
    }
    Ok(r)
}

pub fn get_json(
    app: &App,
    url: &str,
    timeout: f64,
    headers: Vec<(String, String)>,
) -> Result<Value, String> {
    node_request(
        app,
        "GET",
        url,
        None,
        headers,
        Duration::from_secs_f64(timeout),
        true,
    )?
    .json()
}

pub fn post_json(
    app: &App,
    url: &str,
    raw_body: &[u8],
    timeout: f64,
    mut headers: Vec<(String, String)>,
) -> Result<Value, String> {
    headers.insert(0, ("Content-Type".into(), "application/json".into()));
    node_request(
        app,
        "POST",
        url,
        Some(raw_body),
        headers,
        Duration::from_secs_f64(timeout),
        true,
    )?
    .json()
}

/// `agent_auth_headers`: подпись v1 общим секретом или прежний токен.
pub fn agent_headers(app: &App, method: &str, path: &str, body: &[u8]) -> Vec<(String, String)> {
    let secret = app.sec().agent_secret();
    let (sign, token) = {
        let c = app.cfg();
        (
            c.settings
                .pointer("/security/sign_agents")
                .is_none_or(|v| truthy(Some(v))),
            c.settings
                .pointer("/telemetry/agent_token")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )
    };
    if !secret.is_empty() && sign {
        if let Ok(h) = bf_proto::sign_v1::sign_headers(&secret, method, path, body) {
            return vec![
                ("X-BF-Ts".into(), h.ts),
                ("X-BF-Nonce".into(), h.nonce),
                ("X-BF-Sig".into(), h.sig),
            ];
        }
    }
    if token.is_empty() {
        vec![]
    } else {
        vec![("X-BF-Token".into(), token)]
    }
}

/// `node_base_url`: схема и хост адреса.
pub fn node_base_url(endpoint: &str) -> String {
    let e = endpoint.trim();
    let lower = e.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let start = e.find("://").unwrap() + 3;
        let end = e[start..].find('/').map_or(e.len(), |i| start + i);
        if end > start {
            return e[..end].to_string();
        }
    }
    endpoint.trim_end_matches('/').to_string()
}

/// `tcp_reachable`: None — порт отвечает, иначе причина.
/// `tcp_reachable` хаба: узел за контуром проверяется по порту контура (`shield_route`), а не по адресу LLM —
/// тот слушает только 127.0.0.1 узла и снаружи закрыт.
pub fn tcp_reachable_node(app: &App, url: &str, timeout: f64) -> Option<String> {
    let routed = crate::shield_net::route(app, url);
    tcp_reachable(routed.as_ref().map_or(url, |r| r.0.as_str()), timeout)
}

pub fn tcp_reachable(url: &str, timeout: f64) -> Option<String> {
    use std::net::ToSocketAddrs;
    let (host, port, _, _) = host_port(url)?;
    let addrs = match (host.as_str(), port).to_socket_addrs() {
        Ok(a) => a.collect::<Vec<_>>(),
        Err(e) => return Some(e.to_string()),
    };
    let mut last = "no address".to_string();
    for a in addrs {
        match std::net::TcpStream::connect_timeout(&a, Duration::from_secs_f64(timeout)) {
            Ok(_) => return None,
            Err(e) => last = e.to_string(),
        }
    }
    Some(last)
}

/// Запрос к узлу, ответ потоком (`node_urlopen` для LLM: подпись ответа JSON сверяется, поток — нет, как в Python).
pub fn node_open(
    app: &App,
    url: &str,
    body: &[u8],
    headers: Vec<(String, String)>,
    timeout: Duration,
) -> Result<Open, String> {
    let (headers, node, ident, route) = node_guard(app, "POST", url, Some(body), headers)?;
    let o = open_routed(app, "POST", url, Some(body), &headers, timeout, &route)?;
    if ident.is_some()
        && o.headers
            .get("content-type")
            .is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json"))
    {
        return Err(format!(
            "ответ узла «{node}» JSON без проверки подписи — используйте node_request"
        ));
    }
    Ok(o)
}
