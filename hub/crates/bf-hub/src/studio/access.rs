//! Управляемый доступ (studio_access.ManagedAccess): разрешение владельца, привязанное к учётной записи DevAdmin,
//! чату, месту участника, подключению модели и личности цели. Цели — «Этот хаб» и узлы с личностью v2.
//! Таблицы bf-db: `managed_grants` (id) и `managed_audit` (ikey(seq)). Триггеры SQLite (смена состава чата и удаление
//! чата отзывают разрешения) — функции [`membership_changed`] и [`chat_deleted`] в тех же транзакциях хранилища.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use bf_db::{ikey, Read, Tx};
use serde_json::{json, Map, Value};

use super::managed::{self as mp, digest, is_file_op, is_mutation};
use super::managed_host::{device_fingerprint, HostTarget};
use super::store::{s, txe};
use super::turn::{Seat, Turn};
use super::{sv, SCtx, SErr, SResult, Studio};
use crate::app::App;
use crate::util::now;

fn aerr(msg: &str) -> SErr {
    SErr::new(msg, 403)
}

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ошибка отправки цели: known — цель явно отказала (действие не исполнялось).
pub struct SendErr {
    pub err: SErr,
    pub known: bool,
}

impl From<SErr> for SendErr {
    fn from(err: SErr) -> SendErr {
        SendErr { err, known: false }
    }
}

/// `account(ctx)`: действующая учётная запись DevAdmin с подтверждённой сессией -> владелец разрешений.
pub fn account(app: &App, ctx: &SCtx) -> SResult<String> {
    let identity = ctx.v.get("account_actor").cloned().unwrap_or(Value::Null);
    let owner = ctx.get("managed_actor");
    if ctx.role() != "dev_admin"
        || sv(&identity, "role") != "dev_admin"
        || sv(&identity, "account").is_empty()
        || owner.is_empty()
        || !ctx.has_guard()
        || !ctx.guard(app, "stepup")
    {
        return Err(aerr("Войдите под действующей учётной записью DevAdmin"));
    }
    Ok(owner)
}

// ---- хранилище ----------------------------------------------------------------------------------------------------

/// При открытии Студии: незавершённые выдачи считаются отозванными на хабе.
pub fn recover(studio_store: &super::store::Store) -> SResult<()> {
    studio_store.write(|w| {
        for (k, mut v) in w.scan("managed_grants")? {
            if s(&v, "state") == "issuing" {
                v["state"] = json!("revoked_local");
                w.put("managed_grants", &k, &v)?;
            }
        }
        Ok(())
    })
}

/// Триггер managed_membership: участник разрешения больше не тот (id, движок, модель) — разрешение отозвано.
pub fn membership_changed(
    w: &mut Tx<'_>,
    cid: &str,
    old: &Value,
    new: &Value,
) -> bf_db::Result<()> {
    if old.get("participants") == new.get("participants") {
        return Ok(());
    }
    let members: Vec<Value> = new["participants"].as_array().cloned().unwrap_or_default();
    for (k, mut g) in w.scan("managed_grants")? {
        if s(&g, "chat") != cid || !matches!(s(&g, "state").as_str(), "issuing" | "active") {
            continue;
        }
        let kept = members.iter().any(|m| {
            s(m, "id") == s(&g, "seat")
                && s(m, "engine") == s(&g, "engine")
                && s(m, "model") == s(&g, "selected")
        });
        if !kept {
            g["state"] = json!("revoked_local");
            w.put("managed_grants", &k, &g)?;
        }
    }
    Ok(())
}

/// Триггер managed_chat_delete.
pub fn chat_deleted(w: &mut Tx<'_>, cid: &str) -> bf_db::Result<()> {
    for (k, mut g) in w.scan("managed_grants")? {
        if s(&g, "chat") == cid && matches!(s(&g, "state").as_str(), "issuing" | "active") {
            g["state"] = json!("revoked_local");
            w.put("managed_grants", &k, &g)?;
        }
    }
    Ok(())
}

pub fn row(studio: &Studio, gid: &str) -> Option<Value> {
    if gid.is_empty() {
        return None;
    }
    studio
        .store
        .read(|r| r.get("managed_grants", gid))
        .ok()
        .flatten()
}

fn set_state(studio: &Studio, gid: &str, value: &str) -> SResult<()> {
    studio.store.write(|w| {
        if let Some(mut g) = w.get("managed_grants", gid)? {
            g["state"] = json!(value);
            w.put("managed_grants", gid, &g)?;
        }
        Ok(())
    })
}

fn audit(studio: &Studio, app: &App, g: &Value, op: &str, outcome: &str) {
    let _ = studio.store.write(|w| {
        let seq = w.next_id("managed_audit")?;
        w.put(
            "managed_audit",
            &ikey(seq),
            &json!({"seq": seq, "actor": g["actor"], "chat": g["chat"], "grant_id": g["id"], "seat": g["seat"],
                "target": g["target"], "op": op, "outcome": outcome, "at": now()}),
        )
    });
    let gid: String = s(g, "id").chars().take(12).collect();
    app.audit(
        "managed_access",
        "",
        &format!("{gid} {} {} {op} {outcome}", s(g, "seat"), s(g, "target")),
        "dev_admin",
    );
}

fn ops_of(g: &Value) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(&s(g, "operations")).unwrap_or_default()
}

fn public(g: &Value) -> Value {
    let mut out = Map::new();
    for k in [
        "id", "seat", "engine", "model", "target", "profile", "scope", "expires", "state",
    ] {
        out.insert(k.into(), g.get(k).cloned().unwrap_or(Value::Null));
    }
    out.insert("operations".into(), json!(ops_of(g)));
    if out["state"] == json!("active") && g["expires"].as_f64().unwrap_or(0.0) <= now() {
        out.insert("state".into(), json!("expired"));
    }
    Value::Object(out)
}

/// `snapshot(ctx, chat)`: действующие разрешения владельца для очереди (место -> разрешение).
pub fn snapshot(studio: &Studio, app: &App, ctx: &SCtx, chat: &Value) -> Value {
    if ctx.role() != "dev_admin" {
        return json!({});
    }
    let Ok(owner) = account(app, ctx) else {
        return json!({});
    };
    let cid = sv(chat, "id");
    let t = now();
    let rows = studio
        .store
        .read(|r| r.scan("managed_grants"))
        .unwrap_or_default();
    let mut out = Map::new();
    for (_, g) in rows {
        if s(&g, "actor") == owner
            && s(&g, "chat") == cid
            && s(&g, "state") == "active"
            && g["expires"].as_f64().unwrap_or(0.0) > t
        {
            out.insert(s(&g, "seat"), g["id"].clone());
        }
    }
    Value::Object(out)
}

// ---- цели ---------------------------------------------------------------------------------------------------------

static HOST: OnceLock<HostTarget> = OnceLock::new();
/// self.lock Python (RLock): выдача, отзыв и действия не пересекаются; смена состава чата ждёт его.
static LOCK: Mutex<()> = Mutex::new(());

pub fn lock() -> MutexGuard<'static, ()> {
    lk(&LOCK)
}

fn host(app: &App) -> &'static HostTarget {
    HOST.get_or_init(|| {
        let data = &app.data_dir;
        let resolved = std::fs::canonicalize(data).unwrap_or_else(|_| data.clone());
        let resolved = resolved
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string();
        let (dev, ino) = super::managed_fs::path_meta(data)
            .map(|m| (m.dev, m.ino))
            .unwrap_or((0, 0));
        let salt = digest(&json!(["managed-hub-v1", resolved, dev, ino]));
        let identity = format!("@hub:{}", device_fingerprint(&salt));
        let workspace = std::env::var_os("BLACKFOX_MANAGED_WORKSPACE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                    .map(PathBuf::from)
                    .unwrap_or_default()
                    .join("BlackFoxExchange")
            });
        HostTarget::new(
            identity,
            data.join("managed-access"),
            workspace,
            &[app.base.clone(), data.clone()],
            Box::new(|| crate::app::global().is_some_and(|a| crate::exec::halted(&a))),
        )
    })
}

fn identity_rec(app: &App, key: &str) -> Value {
    let data = bf_store::read_json(&app.data_dir.join("node_identity.json"))
        .ok()
        .flatten()
        .unwrap_or(json!({}));
    let nodes = data.get("nodes").cloned().unwrap_or(data);
    nodes.get(key).cloned().unwrap_or(Value::Null)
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

/// `_managed_peer_ip`: адрес цели — IP-литерал, localhost или единственный узел тейлнета с этим именем.
fn peer_ip(host: &str) -> Option<std::net::IpAddr> {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = h.parse() {
        return Some(ip);
    }
    if h == "localhost" {
        return "127.0.0.1".parse().ok();
    }
    let name = h.trim_end_matches('.').to_lowercase();
    let st = crate::net::tailscale_cached();
    let peers = st
        .get("peers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let matches: Vec<&Value> = peers
        .iter()
        .filter(|p| {
            sv(p, "dns_name").to_lowercase() == name || sv(p, "hostname").to_lowercase() == name
        })
        .collect();
    if matches.len() != 1 {
        return None;
    }
    let nets = crate::net::tailnet_nets();
    matches[0]["ips"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|ip| ip.parse::<std::net::IpAddr>().ok())
        .find(|ip| nets.iter().any(|n| n.contains(ip)))
}

fn whois_stable(ip: &str) -> String {
    crate::net::tailscale_whois(ip)
        .and_then(|d| {
            d.pointer("/Node/StableID")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_default()
}

/// `_managed_destination`: цель — личность реестра. Машина никогда не определяется из аргументов модели.
fn destination(app: &App, key: &str, cfg: &Value) -> Option<Value> {
    let truthy = |v: Option<&Value>| crate::util::truthy(v);
    if node_auth_mode(app) == "legacy"
        || !cfg.get("enabled").is_none_or(|v| truthy(Some(v)))
        || sv(&identity_rec(app, key), "status") != "active"
        || !truthy(cfg.get("exec_enabled"))
    {
        return None;
    }
    let settings = app.settings();
    let tel = crate::nodes::resolve_telemetry(cfg, &settings);
    let base = sv(&tel, "url").trim_end_matches('/').to_string();
    let uri: ureq::http::Uri = base.parse().ok()?;
    let scheme = uri.scheme_str().unwrap_or("");
    let host = uri.host().unwrap_or("").to_string();
    let auth = uri
        .authority()
        .map(|a| a.as_str().to_string())
        .unwrap_or_default();
    if !matches!(scheme, "http" | "https")
        || host.is_empty()
        || auth.contains('@')
        || !matches!(uri.path(), "" | "/")
        || uri.query().is_some()
        || base.contains('#')
        || base.ends_with('/')
        || crate::outbound::node_for_url(app, &base) != key
    {
        return None;
    }
    let mut url = format!("{base}/managed-access");
    let route = crate::shield_net::route(app, &url);
    let bound = identity_rec(app, key)
        .get("ts")
        .cloned()
        .unwrap_or(Value::Null);
    let stable = sv(&bound, "stable_id");
    if let Some((rurl, peer)) = &route {
        let pinned = cfg
            .pointer("/shield/identity")
            .and_then(Value::as_str)
            .unwrap_or("");
        let path_ok = rurl
            .parse::<ureq::http::Uri>()
            .is_ok_and(|u| u.path() == "/managed-access");
        if peer != pinned || !path_ok {
            return None;
        }
    } else {
        let address = peer_ip(&host)?;
        if !address.is_loopback() {
            let strict = app.shield_on() && truthy(settings.pointer("/security/shield/strict"));
            let tailnet = crate::net::tailnet_nets()
                .iter()
                .any(|n| n.contains(&address));
            if truthy(cfg.pointer("/shield/required"))
                || strict
                || !tailnet
                || stable.is_empty()
                || whois_stable(&address.to_string()) != stable
            {
                return None;
            }
        }
        if host.trim_start_matches('[').trim_end_matches(']') != address.to_string() {
            // HTTP-агент по имени MagicDNS — только по проверенному адресу тейлнета.
            if scheme != "http" {
                return None;
            }
            let literal = if address.is_ipv6() {
                format!("[{address}]")
            } else {
                address.to_string()
            };
            let port = uri.port_u16().map(|p| format!(":{p}")).unwrap_or_default();
            url = format!("http://{literal}{port}/managed-access");
        }
    }
    let kver = identity_rec(app, key)
        .get("kver")
        .cloned()
        .unwrap_or(Value::Null);
    let route_v = route
        .as_ref()
        .map(|(a, b)| json!([a, b]))
        .unwrap_or(Value::Null);
    let stable_v = if bound.is_null() {
        Value::Null
    } else {
        bound.get("stable_id").cloned().unwrap_or(Value::Null)
    };
    let stamp = digest(&json!([key, base, route_v, stable_v, kver, Value::Null]));
    let name = cfg
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .unwrap_or(key);
    Some(json!({"name": name, "stamp": stamp, "url": url, "route": route_v}))
}

pub fn target(app: &App, t: &str) -> Option<Value> {
    if t == "hub" {
        return Some(json!({"name": "Этот хаб", "stamp": host(app).identity}));
    }
    let key = t.strip_prefix("node:")?;
    let cfg = app.cfg().nodes.get(key).cloned()?;
    destination(app, key, &cfg)
}

pub fn targets(app: &App) -> Vec<(String, Value)> {
    let keys: Vec<String> = app.cfg().nodes.keys().cloned().collect();
    std::iter::once("hub".to_string())
        .chain(keys.into_iter().map(|k| format!("node:{k}")))
        .filter_map(|k| target(app, &k).map(|v| (k, v)))
        .collect()
}

fn http_agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        crate::tls_out::agent_config()
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .build()
            .new_agent()
    })
}

type Dispatch<'a> = Option<&'a mut dyn FnMut() -> SResult<()>>;

/// `_studio_managed_send`: подписанная команда цели. Ответ узла принимается только с верной подписью.
fn deliver(
    app: &App,
    t: &str,
    stamp: &str,
    envelope: &Value,
    dispatch: Dispatch<'_>,
) -> SResult<Value> {
    if t == "hub" {
        let h = host(app);
        if stamp != h.identity {
            return Err(aerr("Идентичность хоста изменилась"));
        }
        if envelope["method"] == json!("issue")
            && envelope["operations"].as_array().is_some_and(|ops| {
                ops.iter()
                    .any(|o| matches!(o.as_str(), Some("list" | "read" | "write")))
            })
        {
            // Политика файлов Студии сверх независимой границы цели.
            let scope = sv(envelope, "scope");
            let area = mp::area_of(&scope);
            let kind = area.as_ref().map(|a| sv(a, "kind")).unwrap_or_default();
            let wide = area
                .as_ref()
                .is_some_and(|a| a.get("wide") == Some(&json!(true)));
            if area.is_none() || (matches!(kind.as_str(), "exchange" | "directory") && !wide) {
                let checked = (|| -> Result<(), String> {
                    let root = if kind == "directory" {
                        h.folder(&scope, &[]).map_err(|_| String::new())?
                    } else {
                        h.folder("", &[]).map_err(|_| String::new())?
                    };
                    if (area.is_none() || kind == "exchange") && !root.exists() {
                        std::fs::create_dir(&root).map_err(|e| e.to_string())?;
                    }
                    let folder = h.folder(&scope, &[]).map_err(|_| String::new())?;
                    let protected = [app.base.clone(), app.data_dir.clone()];
                    super::scope::file_scope(&folder.to_string_lossy(), &protected, Some(&root))?;
                    Ok(())
                })();
                if checked.is_err() {
                    return Err(aerr("Недоступная рабочая область хоста"));
                }
            }
        }
        if let Some(d) = dispatch {
            d()?;
        }
        let mut env = envelope.clone();
        env["target"] = json!(h.identity);
        return Ok(h.handle(&env));
    }
    let key = t.strip_prefix("node:").unwrap_or(t).to_string();
    let cfg = app.cfg().nodes.get(&key).cloned().unwrap_or(json!({}));
    let dest = destination(app, &key, &cfg);
    let ident = dest
        .as_ref()
        .and_then(|_| crate::outbound::identity_active(app, &key));
    let (Some(dest), Some((kver, k_node))) = (dest, ident) else {
        return Err(aerr(
            "Зарегистрированный узел отключён или его личность изменилась",
        ));
    };
    if sv(&dest, "stamp") != stamp || device_mismatch(app, &key, &sv(&dest, "url")) {
        return Err(aerr(
            "Зарегистрированный узел отключён или его личность изменилась",
        ));
    }
    let mut env = envelope.clone();
    env["target"] = json!(key);
    let payload = serde_json::to_vec(&env).unwrap_or_default();
    let url = sv(&dest, "url");
    let path = url
        .parse::<ureq::http::Uri>()
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| "/managed-access".into());
    let signed = bf_proto::sign_v2::sign_headers(
        &k_node,
        &key,
        kver,
        "POST",
        &path,
        &payload,
        bf_proto::sign_v2::Direction::H2n,
    )
    .map_err(|_| aerr("Не удалось подписать команду"))?;
    let nonce = signed.nonce.clone();
    let headers: Vec<(String, String)> = vec![
        ("Content-Type".into(), "application/json".into()),
        ("X-BF-Node".into(), signed.node),
        ("X-BF-Kver".into(), signed.kver),
        ("X-BF-Ts".into(), signed.ts),
        ("X-BF-Nonce".into(), signed.nonce),
        ("X-BF-Sig2".into(), signed.sig),
    ];
    if let Some(d) = dispatch {
        d()?;
    }
    let cmd = envelope.get("args").cloned().unwrap_or(json!({}));
    let timeout = if cmd["op"] == json!("system_command") {
        (cmd["timeout"].as_i64().unwrap_or(0) + 15).clamp(12, 1815)
    } else {
        12
    } as u64;
    let lost = || SErr::new("Не удалось подтвердить ответ управляемого узла", 409);
    let limit = 192 * 1024;
    let (status, ctype, sig, raw) = match dest["route"].as_array() {
        Some(r) => {
            let (rurl, peer) = (r[0].as_str().unwrap_or(""), r[1].as_str().unwrap_or(""));
            let o = crate::shield_net::open(
                app,
                "POST",
                rurl,
                Some(&payload),
                &headers,
                Duration::from_secs(timeout),
                peer,
            )
            .map_err(|_| lost())?;
            let mut buf = vec![];
            std::io::Read::read_to_end(&mut std::io::Read::take(o.body, limit + 1), &mut buf)
                .map_err(|_| lost())?;
            (
                o.status,
                o.headers.get("content-type").cloned().unwrap_or_default(),
                o.headers.get("x-bf-resp-sig").cloned().unwrap_or_default(),
                buf,
            )
        }
        None => {
            let agent = http_agent();
            let mut b = ureq::http::Request::builder()
                .method("POST")
                .uri(url.as_str());
            for (k, v) in &headers {
                b = b.header(k.as_str(), v.as_str());
            }
            let req = b.body(payload.clone()).map_err(|_| lost())?;
            let req = agent
                .configure_request(req)
                .timeout_global(Some(Duration::from_secs(timeout)))
                .build();
            let resp = agent.run(req).map_err(|_| lost())?;
            let status = resp.status().as_u16();
            let h = |n: &str| {
                resp.headers()
                    .get(n)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string()
            };
            let (ct, sg) = (h("content-type"), h("x-bf-resp-sig"));
            let mut buf = vec![];
            std::io::Read::read_to_end(
                &mut std::io::Read::take(resp.into_body().into_reader(), limit + 1),
                &mut buf,
            )
            .map_err(|_| lost())?;
            (status, ct, sg, buf)
        }
    };
    if status == 404 {
        return Err(SErr::new(
            "На узле отсутствует управляемый доступ. Обновите Node Agent.",
            409,
        ));
    }
    if !(200..300).contains(&status) {
        return Err(SErr::new(
            &format!("Узел отклонил подписанный запрос (HTTP {status})"),
            409,
        ));
    }
    let base_type = ctype.split(';').next().unwrap_or("").trim().to_lowercase();
    let want = bf_proto::sign_v2::resp_signature(&k_node, &nonce, status, Some(&raw));
    if raw.len() as u64 > limit
        || base_type != "application/json"
        || !bf_proto::util::ct_eq(sig.as_bytes(), want.as_bytes())
    {
        return Err(aerr("Узел не подтвердил подпись результата"));
    }
    let decoded: Value = serde_json::from_slice(&raw).map_err(|_| lost())?;
    if !decoded.is_object() {
        return Err(aerr("Агент вернул неподдерживаемый ответ"));
    }
    Ok(decoded)
}

/// `node_device_check`: по адресу узла отвечает закреплённое устройство Tailscale.
fn device_mismatch(app: &App, key: &str, url: &str) -> bool {
    let stable = sv(
        &identity_rec(app, key)
            .get("ts")
            .cloned()
            .unwrap_or(Value::Null),
        "stable_id",
    );
    if stable.is_empty() {
        return false;
    }
    let host = url
        .parse::<ureq::http::Uri>()
        .ok()
        .and_then(|u| u.host().map(String::from))
        .unwrap_or_default();
    let h = host.trim_start_matches('[').trim_end_matches(']');
    if h.is_empty() || h == "localhost" || crate::net::is_loopback_str(h) {
        return false;
    }
    let seen = whois_stable(h);
    !seen.is_empty() && seen != stable
}

/// `send(row, method, values, dispatch)`.
fn send(
    app: &App,
    g: &Value,
    method: &str,
    values: Value,
    dispatch: Dispatch<'_>,
) -> Result<Value, SendErr> {
    let mut env = json!({"method": method, "grant": g["id"], "owner": digest(&g["actor"]), "subject": g["subject"]});
    if let Some(m) = values.as_object() {
        for (k, v) in m {
            env[k.as_str()] = v.clone();
        }
    }
    let out = deliver(app, &s(g, "target"), &s(g, "stamp"), &env, dispatch)?;
    if out.get("ok") != Some(&json!(true)) {
        let msg = match out.get("error") {
            Some(e) if crate::util::truthy(Some(e)) => crate::util::py_str(e),
            _ => "Агент не подтвердил действие".into(),
        };
        return Err(SendErr {
            err: SErr::new(&msg.chars().take(260).collect::<String>(), 409),
            known: out.get("denied") == Some(&json!(true)),
        });
    }
    Ok(out.get("result").cloned().unwrap_or(json!({})))
}

fn capabilities(app: &App, t: &Value) -> SResult<(Value, Value)> {
    let Some(t) = t.as_str() else {
        return Err(SErr::new("Выберите машину", 400));
    };
    let Some(dest) = target(app, t) else {
        return Err(aerr(
            "Нужен зарегистрированный управляемый узел с личностью v2 или хост хаба",
        ));
    };
    let reply = deliver(
        app,
        t,
        &sv(&dest, "stamp"),
        &json!({"method": "describe"}),
        None,
    )?;
    let info = reply.get("result").cloned().unwrap_or(Value::Null);
    let Some(listed) = info
        .get("operations")
        .and_then(Value::as_array)
        .filter(|_| info.get("protocol") == Some(&json!(1)))
    else {
        return Err(SErr::new(
            "Агент не подтвердил перечень операций. Нужен совместимый Node Agent.",
            409,
        ));
    };
    let available: Vec<&str> = mp::OPS
        .iter()
        .map(|x| x.0)
        .filter(|op| listed.iter().any(|l| l == op))
        .collect();
    let volumes: Vec<String> = info["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|v| {
            *v == "/" || (v.len() == 3 && v.as_bytes()[0].is_ascii_alphabetic() && &v[1..] == ":/")
        })
        .take(26)
        .map(String::from)
        .collect();
    let clip = |k: &str| {
        crate::util::py_str(info.get(k).unwrap_or(&json!("")))
            .chars()
            .take(32)
            .collect::<String>()
    };
    let agent = if crate::util::truthy(info.get("agent")) {
        clip("agent")
    } else {
        String::new()
    };
    let platform = if crate::util::truthy(info.get("platform")) {
        clip("platform")
    } else {
        String::new()
    };
    Ok((
        dest,
        json!({"operations": available, "agent": agent, "volumes": volumes,
            "confirmation_policy": info.get("confirmation_policy") == Some(&json!(true)),
            "platform": platform, "elevated": info.get("elevated") == Some(&json!(true))}),
    ))
}

// ---- подключение участника ----------------------------------------------------------------------------------------

fn sky_source(agent: &Value) -> Value {
    json!(["provider", "base_url", "project", "location", "region"]
        .iter()
        .map(|k| agent.get(*k).cloned().unwrap_or(Value::Null))
        .collect::<Vec<_>>())
}

/// `require_source`: подключение и модель не изменились с выдачи.
pub fn require_source(g: &Value, model: &str, source: &Value) -> SResult<()> {
    let fingerprint = digest(&json!([g["engine"], g["selected"], model, source]));
    if s(g, "model") != model
        || s(g, "subject") != digest(&json!([g["actor"], g["chat"], g["seat"], fingerprint]))
    {
        return Err(aerr(
            "Подключение или модель изменились до отправки. Требуется новое разрешение.",
        ));
    }
    Ok(())
}

pub fn sky_require(app: &App, g: &Value, model: &str, aid: &str) -> SResult<()> {
    let agent = crate::sky::of(app).agent(app, aid).unwrap_or(json!({}));
    require_source(g, model, &sky_source(&agent))
}

/// `connection(member)` -> (модель, отпечаток маршрута).
fn connection(studio: &Studio, app: &App, member: &Value) -> SResult<(String, String)> {
    let engine = sv(member, "engine");
    let selected = sv(member, "model");
    let (kind, key) = engine.split_once(':').unwrap_or((engine.as_str(), ""));
    let (source, model): (Value, Value) = match kind {
        "own" => {
            let c = studio.own.get(key).unwrap_or(json!({}));
            (
                json!([c.get("url").cloned().unwrap_or(Value::Null)]),
                c.get("model").cloned().unwrap_or(Value::Null),
            )
        }
        "node" => {
            let c = app.cfg().nodes.get(key).cloned().unwrap_or(json!({}));
            if !c
                .get("enabled")
                .is_none_or(|v| crate::util::truthy(Some(v)))
            {
                return Err(aerr("Узел исполнителя отключён"));
            }
            (
                json!([c.get("endpoint").cloned().unwrap_or(Value::Null)]),
                c.get("model").cloned().unwrap_or(Value::Null),
            )
        }
        "sky" => {
            let c = crate::sky::of(app).agent(app, key).unwrap_or(json!({}));
            if !crate::util::truthy(c.get("enabled")) {
                return Err(aerr("Подключение Sky отключено"));
            }
            let m = if selected.is_empty() {
                c.get("model").cloned().unwrap_or(Value::Null)
            } else {
                json!(selected)
            };
            (sky_source(&c), m)
        }
        "cli" if matches!(key, "codex" | "claude") => (
            json!([crate::sky::net::resolve_cli(key).unwrap_or_default()]),
            json!(selected),
        ),
        _ => {
            return Err(aerr(
                "Для этого подключения нет обработчика инструментов BlackFox",
            ))
        }
    };
    let model_s = model.as_str().unwrap_or("").to_string();
    if matches!(kind, "own" | "node") && !selected.is_empty() && selected != model_s {
        return Err(aerr(
            "Модель участника отличается от модели активного подключения",
        ));
    }
    let first = source.get(0).is_some_and(|v| crate::util::truthy(Some(v)));
    if !first
        || !model.is_string()
        || model_s.trim().is_empty()
        || matches!(
            model_s.to_lowercase().as_str(),
            "default" | "auto" | "latest"
        )
    {
        return Err(aerr(
            "Для исполнителя нужен определённый идентификатор модели и настроенное подключение",
        ));
    }
    let route = digest(&json!([engine, selected, model_s, source]));
    Ok((model_s, route))
}

fn allowed(studio: &Studio, app: &App, ctx: &SCtx, engine: &str) -> bool {
    super::actions::engine_allowed(studio, app, ctx, engine)
}

// ---- действие managed_access ----------------------------------------------------------------------------------------

pub fn api(studio: &Studio, app: &App, body: &Value, ctx: &SCtx) -> SResult<Value> {
    let owner = account(app, ctx)?;
    let cid = crate::util::py_str(body.get("chat_id").unwrap_or(&json!("")));
    let cid = if body
        .get("chat_id")
        .is_some_and(|v| crate::util::truthy(Some(v)))
    {
        cid
    } else {
        String::new()
    };
    let chat = studio.store.chat(&ctx.owner(), &cid)?;
    let op = body
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .to_string();
    if op == "list" {
        let all = studio
            .store
            .read(|r| Ok((r.scan("managed_grants")?, r.scan("managed_audit")?)))?;
        let mut rows: Vec<Value> = all
            .0
            .into_iter()
            .map(|x| x.1)
            .filter(|g| s(g, "actor") == owner && s(g, "chat") == cid)
            .collect();
        rows.sort_by(|a, b| {
            b["created"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&a["created"].as_f64().unwrap_or(0.0))
        });
        rows.truncate(100);
        let mut events: Vec<Value> = all
            .1
            .into_iter()
            .map(|x| x.1)
            .filter(|e| s(e, "actor") == owner && s(e, "chat") == cid)
            .collect();
        events.sort_by_key(|e| -e["seq"].as_i64().unwrap_or(0));
        events.truncate(30);
        let tlist = targets(app);
        let members: Vec<Value> = chat["participants"].as_array().cloned().unwrap_or_default();
        let mut grants = vec![];
        for g in &rows {
            let mut p = public(g);
            if p["state"] == json!("active") {
                let (model, route) = members
                    .iter()
                    .find(|m| s(m, "id") == s(g, "seat"))
                    .and_then(|m| connection(studio, app, m).ok())
                    .unwrap_or_default();
                let stamp = tlist
                    .iter()
                    .find(|(k, _)| *k == s(g, "target"))
                    .map(|(_, v)| sv(v, "stamp"));
                if s(g, "model") != model
                    || s(g, "subject") != digest(&json!([owner, cid, g["seat"], route]))
                    || stamp.as_deref() != Some(s(g, "stamp").as_str())
                    || !allowed(studio, app, ctx, &s(g, "engine"))
                {
                    p["state"] = json!("changed");
                }
            }
            grants.push(p);
        }
        let audit: Vec<Value> = events
            .iter()
            .map(|e| json!({"seat": e["seat"], "target": e["target"], "op": e["op"], "outcome": e["outcome"], "at": e["at"]}))
            .collect();
        let mut confirm: Vec<&str> = mp::MUTATIONS.to_vec();
        confirm.sort();
        return Ok(json!({"grants": grants, "audit": audit,
            "owner_scope": if owner.starts_with("session:") { "session" } else { "account" },
            "operations": mp::ops_map(), "confirm": confirm,
            "targets": tlist.iter().map(|(k, v)| json!({"id": k, "name": v["name"]})).collect::<Vec<_>>()}));
    }
    if op == "describe" {
        return Ok(capabilities(app, body.get("target").unwrap_or(&Value::Null))?.1);
    }
    let _g = lock();
    if op == "issue" {
        let chat = studio.store.chat(&ctx.owner(), &cid)?;
        return issue(studio, app, body, ctx, &chat, &owner);
    }
    if op != "revoke" {
        return Err(SErr::new("Неизвестная операция с разрешением", 400));
    }
    let gid = crate::util::py_str(body.get("id").unwrap_or(&json!("")));
    let g = row(
        studio,
        if crate::util::truthy(body.get("id")) {
            &gid
        } else {
            ""
        },
    );
    let Some(g) = g.filter(|g| s(g, "actor") == owner && s(g, "chat") == cid) else {
        return Err(SErr::new("Разрешение не найдено", 404));
    };
    let gid = s(&g, "id");
    set_state(studio, &gid, "revoked_local")?;
    let sent = (|| -> Result<Value, SendErr> {
        let dest = target(app, &s(&g, "target")).unwrap_or(json!({}));
        if sv(&dest, "stamp") != s(&g, "stamp") {
            return Err(aerr("Прежняя личность узла недоступна").into());
        }
        send(app, &g, "revoke", json!({}), None)
    })();
    if sent.is_err() {
        audit(studio, app, &g, "revoke", "revoked_local");
        return Ok(
            json!({"state": "revoked_local", "note": "Доступ на хабе отозван. Узел пока не подтвердил отзыв."}),
        );
    }
    set_state(studio, &gid, "revoked")?;
    audit(studio, app, &g, "revoke", "revoked");
    Ok(json!({"state": "revoked"}))
}

fn issue(
    studio: &Studio,
    app: &App,
    body: &Value,
    ctx: &SCtx,
    chat: &Value,
    owner: &str,
) -> SResult<Value> {
    if crate::exec::halted(app) {
        return Err(SErr::new("Управление остановлено общим выключателем", 423));
    }
    let seat_v = body.get("seat").cloned().unwrap_or(Value::Null);
    let Some(member) = chat["participants"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m.get("id") == Some(&seat_v))
        .cloned()
    else {
        return Err(SErr::new("Участник отсутствует в этом чате", 404));
    };
    if !allowed(studio, app, ctx, &sv(&member, "engine")) {
        return Err(aerr("Поставщик недоступен по действующим правилам хаба"));
    }
    let tname = crate::util::py_str(body.get("target").unwrap_or(&json!("")));
    let tname = if crate::util::truthy(body.get("target")) {
        tname
    } else {
        String::new()
    };
    let (dest, caps) = capabilities(app, &json!(tname))?;
    let profile = body.get("profile").and_then(Value::as_str).unwrap_or("");
    if !matches!(profile, "partial" | "full") {
        return Err(SErr::new("Выберите профиль доступа", 400));
    }
    let cap_ops: Vec<String> = caps["operations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect();
    let yes = |k: &str| body.get(k) == Some(&json!(true));
    let operations: Value = if profile == "full" {
        json!(cap_ops
            .iter()
            .filter(
                |op| (op.as_str() != "system_command" || yes("allow_system"))
                    && (!is_file_op(op) || yes("allow_files"))
            )
            .collect::<Vec<_>>())
    } else {
        body.get("operations").cloned().unwrap_or(Value::Null)
    };
    let ops: Vec<String> = match operations.as_array() {
        Some(a)
            if (1..=mp::OPS.len()).contains(&a.len())
                && a.iter()
                    .all(|o| o.as_str().is_some_and(|o| cap_ops.iter().any(|c| c == o))) =>
        {
            a.iter()
                .filter_map(|o| o.as_str().map(String::from))
                .collect()
        }
        _ => return Err(SErr::new("Узел не разрешает выбранные операции", 400)),
    };
    let area = body.get("area").cloned();
    let area_kind = area
        .as_ref()
        .and_then(|a| a.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if ops.iter().any(|o| o == "system_command")
        && (!yes("allow_system")
            || !area.as_ref().is_some_and(Value::is_object)
            || area_kind != "machine")
    {
        return Err(SErr::new(
            "Системные команды требуют явного разрешения и области всей машины",
            400,
        ));
    }
    if ops.iter().any(|o| is_file_op(o))
        && (!yes("allow_files")
            || !area.as_ref().is_some_and(Value::is_object)
            || area.as_ref().and_then(|a| a.get("wide")) != Some(&json!(true)))
    {
        return Err(SErr::new(
            "Для поблочных файловых действий нужно явно выбрать файловые права и область",
            400,
        ));
    }
    let mut scope = if profile == "full" {
        json!("")
    } else {
        body.get("scope").cloned().unwrap_or(json!(""))
    };
    if let Some(a) = area.as_ref().filter(|a| !a.is_null()) {
        let path = a.get("path").and_then(Value::as_str);
        let shape = mp::area_shape_ok(a)
            && matches!(area_kind, "exchange" | "directory" | "volume" | "machine")
            && path.is_some_and(|p| p.chars().count() <= 1024)
            && !(matches!(area_kind, "directory" | "volume") && path == Some(""))
            && !(area_kind == "machine" && path != Some(""));
        if !shape {
            return Err(SErr::new(
                "Выберите корректную область на целевой машине",
                400,
            ));
        }
        if a.get("wide").is_some_and(|w| w != &json!(true)) {
            return Err(SErr::new("Некорректный формат файлового доступа", 400));
        }
        if let Some(c) = a.get("confirm") {
            let ok = c.as_array().is_some_and(|l| {
                l.iter()
                    .all(|x| x.as_str().is_some_and(|x| ops.iter().any(|o| o == x)))
                    && (!ops.iter().any(|o| o == "owner_action")
                        || l.iter().any(|x| x == "owner_action"))
            });
            if !ok {
                return Err(SErr::new("Некорректная политика подтверждений", 400));
            }
            if caps["confirmation_policy"] != json!(true) {
                return Err(SErr::new(
                    "На этой машине агент не поддерживает выбор подтверждений",
                    409,
                ));
            }
        }
        if area_kind == "exchange" {
            mp::parts(&a["path"], true).map_err(|e| SErr::new(&e, 400))?;
        }
        scope = json!(format!("area:{}", mp::dumps_sorted(a)));
    } else {
        mp::parts(&scope, true).map_err(|e| SErr::new(&e, 400))?;
    }
    let ttl = if body.get("minutes").is_some() {
        body["minutes"]
            .as_i64()
            .filter(|_| body["minutes"].is_i64())
    } else {
        Some(60)
    };
    let Some(ttl) = ttl.filter(|t| (1..=1440).contains(t)) else {
        return Err(SErr::new("Срок должен быть от 1 до 1440 минут", 400));
    };
    let (model, route) = connection(studio, app, &member)?;
    let cid = sv(chat, "id");
    let subject = digest(&json!([owner, cid, member["id"], route]));
    let mut sorted_ops = ops.clone();
    sorted_ops.sort();
    sorted_ops.dedup();
    let data = json!({"id": crate::util::uuid_hex(), "actor": owner, "chat": cid, "seat": member["id"], "engine": member["engine"],
        "selected": sv(&member, "model"), "model": model, "subject": subject, "target": tname, "stamp": dest["stamp"],
        "profile": profile, "scope": scope, "operations": serde_json::to_string(&sorted_ops).unwrap_or_default(),
        "expires": now() as i64 + 60 * ttl, "state": "issuing", "created": now()});
    let gid = s(&data, "id");
    let seat = s(&data, "seat");
    studio.store.write(|w| {
        let t = now();
        let mut live = false;
        for (k, mut g) in w.scan("managed_grants")? {
            if s(&g, "state") == "active" && g["expires"].as_f64().unwrap_or(0.0) <= t {
                g["state"] = json!("expired");
                w.put("managed_grants", &k, &g)?;
                continue;
            }
            if s(&g, "chat") == cid
                && s(&g, "actor") == owner
                && s(&g, "seat") == seat
                && matches!(s(&g, "state").as_str(), "issuing" | "active")
            {
                live = true;
            }
        }
        if live {
            return Err(txe(
                "Для этого исполнителя уже есть разрешение. Сначала отзовите его.",
                409,
            ));
        }
        w.put("managed_grants", &gid, &data)
    })?;
    let done = (|| -> SResult<()> {
        send(
            app,
            &data,
            "issue",
            json!({"operations": sorted_ops, "scope": data["scope"], "expires": data["expires"]}),
            None,
        )
        .map_err(|e| e.err)?;
        account(app, ctx)?;
        let ok = studio
            .store
            .write(|w| match w.get("managed_grants", &gid)? {
                Some(mut g) if s(&g, "state") == "issuing" => {
                    g["state"] = json!("active");
                    w.put("managed_grants", &gid, &g)?;
                    Ok(true)
                }
                _ => Ok(false),
            })?;
        if !ok {
            return Err(SErr::new("Состав чата изменился во время выдачи", 409));
        }
        Ok(())
    })();
    if let Err(e) = done {
        let _ = set_state(studio, &gid, "revoked_local");
        audit(studio, app, &data, "issue", "denied");
        return Err(e);
    }
    audit(studio, app, &data, "issue", "active");
    let mut active = data.clone();
    active["state"] = json!("active");
    Ok(json!({"grant": public(&active)}))
}

// ---- проверка и действие из хода ----------------------------------------------------------------------------------

/// `check(t, seat, row)`: разрешение действует для этой попытки, участника и подключения.
pub fn check(studio: &Studio, t: &Turn, seat: &Seat, g: Option<&Value>) -> SResult<Value> {
    let app = &t.app;
    let owner = account(app, &t.ctx)?;
    let denied = || aerr("Доступ отсутствует, отозван или истёк");
    let Some(g) = g else {
        return Err(denied());
    };
    if t.stopped()
        || crate::exec::halted(app)
        || s(g, "state") != "active"
        || g["expires"].as_f64().unwrap_or(0.0) <= now()
        || (
            s(g, "actor"),
            s(g, "chat"),
            s(g, "seat"),
            s(g, "engine"),
            s(g, "selected"),
        ) != (
            owner.clone(),
            t.cid.clone(),
            seat.pid.clone(),
            seat.engine.clone(),
            seat.model.clone(),
        )
    {
        return Err(denied());
    }
    let actor = t
        .ctx
        .v
        .pointer("/account_actor/account")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let job = studio
        .store
        .read(|r| super::queue::TurnQueue::target(r, &t.owner, &s(g, "chat"), &t.job_id()));
    let ok = job.is_ok_and(|j| {
        s(&j, "state") == "running" && s(&j, "attempt") == t.id() && s(&j, "actor") == actor
    });
    if !ok {
        return Err(aerr(
            "Эта попытка очереди больше не вправе обращаться к машине",
        ));
    }
    let current = studio.store.chat(&t.owner, &s(g, "chat"))?;
    let member = current["participants"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| s(m, "id") == seat.pid)
        .cloned();
    let Some(member) = member.filter(|_| allowed(studio, app, &t.ctx, &seat.engine)) else {
        return Err(aerr(
            "Участник удалён или поставщик закрыт текущими правилами хаба",
        ));
    };
    let (model, route) = connection(studio, app, &member)?;
    let stamp = target(app, &s(g, "target")).map(|d| sv(&d, "stamp"));
    if s(g, "subject") != digest(&json!([owner, s(g, "chat"), seat.pid, route]))
        || s(g, "model") != model
        || stamp.as_deref() != Some(s(g, "stamp").as_str())
    {
        return Err(aerr(
            "Модель, подключение или личность цели изменились. Выдайте новое разрешение.",
        ));
    }
    Ok(g.clone())
}

/// Квитанция очереди одного вызова инструмента (studio_runtime.ToolDelivery).
pub struct Delivery<'a> {
    pub studio: &'a Studio,
    pub t: &'a Turn,
    pub seat: String,
    pub name: String,
    pub effect: Option<String>,
    pub not_sent: bool,
    pub confirmed: bool,
}

impl<'a> Delivery<'a> {
    pub fn new(studio: &'a Studio, t: &'a Turn, seat: &str, name: &str) -> Delivery<'a> {
        Delivery {
            studio,
            t,
            seat: seat.into(),
            name: name.into(),
            effect: None,
            not_sent: false,
            confirmed: false,
        }
    }

    pub fn dispatch(&mut self) -> SResult<()> {
        if self.effect.is_none() {
            self.effect = Some(
                self.studio
                    .queue
                    .begin_effect(self.t, "tool", &self.seat, &self.name, None)?,
            );
        } else if self.t.stopped() {
            return Err(SErr::new("Попытка остановлена", 409));
        } else if !self.t.guard_ok() {
            return Err(SErr::new("Права сессии изменились.", 403));
        }
        Ok(())
    }

    pub fn observe(&mut self, result: &Value) {
        self.not_sent = result.get("not_dispatched") == Some(&json!(true));
        self.confirmed = result.get("effect_confirmed") == Some(&json!(true));
    }

    pub fn finish(&mut self, success: bool) {
        if let Some(e) = self.effect.take() {
            let _ =
                self.studio
                    .queue
                    .end_effect(self.t, &e, self.confirmed || success, self.not_sent);
        }
    }
}

/// `invoke(t, seat, gid, raw, observed, delivery)`: одно действие модели на назначенной машине.
pub fn invoke(
    studio: &Studio,
    t: &Turn,
    seat: &Seat,
    gid: &str,
    raw: &Value,
    observed: &str,
    delivery: &mut Option<Delivery<'_>>,
) -> SResult<String> {
    let app = t.app.clone();
    let g = row(studio, gid);
    let result = invoke_inner(studio, t, seat, gid, g.as_ref(), raw, observed, delivery);
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            if let Some(g) = &g {
                let op = raw
                    .get("op")
                    .and_then(Value::as_str)
                    .filter(|o| mp::is_op(o))
                    .unwrap_or("invalid")
                    .to_string();
                let unknown = delivery
                    .as_ref()
                    .is_some_and(|d| d.effect.is_some() && !d.not_sent);
                audit(
                    studio,
                    &app,
                    g,
                    &op,
                    if unknown { "unknown" } else { "denied" },
                );
            }
            Err(SErr::new(&e.msg, 409))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn invoke_inner(
    studio: &Studio,
    t: &Turn,
    seat: &Seat,
    gid: &str,
    g: Option<&Value>,
    raw: &Value,
    observed: &str,
    delivery: &mut Option<Delivery<'_>>,
) -> SResult<String> {
    let app = t.app.clone();
    let g = check(studio, t, seat, g)?;
    let scope = s(&g, "scope");
    let machine = mp::machine_scope(&scope);
    let args = mp::args(raw, machine).map_err(|e| SErr::new(&e, 400))?;
    if observed != s(&g, "model") {
        return Err(aerr(
            "Подключение не подтвердило выбранную модель. Действие остановлено.",
        ));
    }
    let op = args["op"].as_str().unwrap_or("").to_string();
    let allowed_ops = ops_of(&g);
    if !allowed_ops.contains(&op)
        && !(op == "file_hash" && allowed_ops.iter().any(|o| is_file_op(o)))
    {
        return Err(aerr("Операция отсутствует в выданном профиле"));
    }
    let rid = crate::util::uuid_hex();
    let change = is_mutation(&op);
    if change && delivery.is_none() {
        return Err(aerr("Для изменения нужна квитанция серверной очереди"));
    }
    let mut confirm = change || (machine && matches!(op.as_str(), "list" | "read" | "file_read"));
    if let Some(policy) = mp::area_of(&scope) {
        if let Some(c) = policy.get("confirm") {
            confirm = c
                .as_array()
                .is_some_and(|l| l.iter().any(|x| x == &json!(op)));
        }
    }
    let args_v = Value::Object(args.clone());
    if confirm {
        if delivery.is_none() {
            return Err(aerr("Для изменения нужна квитанция серверной очереди"));
        }
        let mut shown = args.clone();
        if matches!(op.as_str(), "file_create" | "file_change") {
            shown.remove("data");
            shown.insert(
                "Содержимое блока".into(),
                json!("Представлено контрольной суммой chunk_sha256"),
            );
        }
        let mut data = json!({"Исполнитель": format!("{} / {}", s(&g, "engine"), s(&g, "model")), "Цель": g["target"],
            "Папка": if scope.is_empty() { "/".to_string() } else { scope.clone() }, "Действие": mp::op_title(&op),
            "Аргументы": shown, "Запрос": rid});
        if op == "owner_action" {
            data["Порядок"] = json!("Системное действие выполняется владельцем вручную. Подтверждение означает получение запроса, а не проверенное выполнение.");
        }
        let card = bf_proto::pyjson::to_string_indent(&data, 2).unwrap_or_default();
        if !t.ask_full(
            studio,
            "Разовое действие на машине",
            mp::op_title(&op),
            &card,
            "",
            None,
            &s(&g, "actor"),
        ) {
            return Err(aerr("Владелец отклонил действие или ожидание завершено"));
        }
    }
    let mut guard = Some(lock());
    let g2 = row(studio, gid);
    check(studio, t, seat, g2.as_ref())?;
    super::actions::gate_pub(
        &app,
        &t.ctx,
        &format!("managed_{op}"),
        json!({"target": g["target"], "grant": gid.chars().take(12).collect::<String>()}),
    )?;
    let mut values = json!({"request": rid, "at": now() as i64, "args": args_v});
    if confirm {
        let tgt = if s(&g, "target") == "hub" {
            s(&g, "stamp")
        } else {
            s(&g, "target")
                .split_once(':')
                .map(|x| x.1.to_string())
                .unwrap_or_default()
        };
        values["confirmation"] = json!(digest(&json!([
            tgt,
            gid,
            digest(&g["actor"]),
            g["subject"],
            rid,
            args_v
        ])));
    }
    audit(studio, &app, &g, &op, "dispatch");
    let sent = {
        let mut before = || -> SResult<()> {
            let cur = row(studio, gid);
            check(studio, t, seat, cur.as_ref())?;
            if change {
                if let Some(d) = delivery.as_mut() {
                    d.dispatch()?;
                }
            }
            if op == "system_command" {
                // Долгая команда не держит блокировку: отзыв остаётся доступен.
                guard = None;
            }
            Ok(())
        };
        send(&app, &g, "use", values, Some(&mut before))
    };
    drop(guard);
    let result = match sent {
        Ok(r) => r,
        Err(e) => {
            if change && e.known {
                if let Some(d) = delivery.as_mut() {
                    d.observe(&json!({"not_dispatched": true}));
                }
            }
            return Err(e.err);
        }
    };
    if op == "system_command"
        && result.get("ok") != Some(&json!(true))
        && (!result.get("output").is_some_and(Value::is_object)
            || crate::util::truthy(result.pointer("/output/timed_out")))
    {
        audit(studio, &app, &g, &op, "unknown");
        return Err(SErr::new("Результат системной команды не подтверждён. Проверьте состояние машины перед повтором.", 409));
    }
    if change {
        if let Some(d) = delivery.as_mut() {
            d.observe(&json!({"effect_confirmed": true}));
        }
    }
    let failed = op == "system_command" && result.get("ok") != Some(&json!(true));
    audit(studio, &app, &g, &op, if failed { "failed" } else { "ok" });
    let text = serde_json::to_string(&result).unwrap_or_default();
    if op == "file_read" {
        return Ok(text);
    }
    // Тот же вычищающий фильтр хаба, что у консоли, до того как данные попадут к модели.
    Ok(super::turn::redact_cloud(&app, &text))
}

/// Описание инструмента для подсказки модели.
pub fn grant_lines(g: &Value) -> Vec<String> {
    let mut out = vec![format!(
        "Назначенная машина: {}. Разрешённые операции: {}. Пути отсчитываются от назначенной папки.",
        s(g, "target"),
        ops_of(g).join(", ")
    )];
    if mp::machine_scope(&s(g, "scope")) {
        out.push("Для файлов указывай абсолютный локальный путь машины через /, например C:/Users/Public/note.txt или /home/user/note.txt. Каждый просмотр и чтение подтверждает владелец.".into());
    }
    out
}

pub fn grant_ops(g: &Value) -> Vec<String> {
    ops_of(g)
}

pub fn shared(studio: &Arc<Studio>) -> &Studio {
    studio
}
