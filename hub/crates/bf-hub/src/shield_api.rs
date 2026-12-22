//! Маршруты контура Shield: `POST /api/security/shield` (hub_parts/19_auth_security.py `r_security_shield`,
//! `shield_status`, `tailscale_hardening`), `GET /shield/info` и `GET /shield/ca.crt` (17_http.py).

use std::sync::Mutex;

use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::App;
use crate::http::Resp;
use crate::shield;
use crate::shield_net;
use crate::util::{now, truthy};

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/security/shield" => r_security_shield,
        _ => return None,
    })
}

pub fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    Some(match path {
        "/shield/info" => get_shield_info,
        "/shield/ca.crt" => get_shield_ca,
        _ => return None,
    })
}

/// Запуск хаба: контур включён в настройках — поднять его порт.
pub fn on_start(app: &App) {
    if truthy(shield::cfg(app).get("enabled")) {
        shield_net::start(app);
    }
}

fn err(code: u16, msg: &str) -> Resp {
    Resp::json(code, &json!({"error": msg}))
}

/// `int(body.get(k) or default)`.
fn int_or(v: Option<&Value>, d: i64) -> Result<i64, Resp> {
    if !truthy(v) {
        return Ok(d);
    }
    crate::util::as_int(v).ok_or_else(|| err(400, "порт: нужно целое число"))
}

/// `shield_status()`.
pub fn status(app: &App) -> Value {
    let cfg = shield::cfg(app);
    let exists = shield::ca_exists(app);
    let reg = if exists {
        shield::registry(app)
    } else {
        json!({"certs": {}})
    };
    let certs = reg
        .get("certs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let pin = shield::pin(app);
    let (nodes_cfg, settings) = {
        let c = app.cfg();
        (c.nodes.clone(), c.settings.clone())
    };
    let mut nodes = vec![];
    for (key, n) in &nodes_cfg {
        let sh = n.get("shield").cloned().unwrap_or(json!({}));
        let ident = sh
            .get("identity")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let revoked = certs.get(&ident).is_some_and(|r| truthy(r.get("revoked")));
        nodes.push(json!({
            "key": key, "name": n.get("name").cloned().unwrap_or(Value::Null),
            "local": crate::nodes::is_local_endpoint(n.get("endpoint").and_then(Value::as_str).unwrap_or("")),
            "shielded": !ident.is_empty() && !revoked, "identity": sh.get("identity").cloned().unwrap_or(json!("")),
            "port": sh.get("port").cloned().unwrap_or(Value::Null), "issued": sh.get("issued").cloned().unwrap_or(json!("")),
            "v2": crate::nodes_life::id_status(app, key),
            "route": crate::shield_route::route_of(n),
            "host": crate::nodes::endpoint_host(&crate::nodes::agent_url_for(n, &settings)),
        }));
    }
    let revoked: Vec<&String> = certs
        .iter()
        .filter(|(_, r)| truthy(r.get("revoked")))
        .map(|(k, _)| k)
        .collect();
    json!({
        "enabled": truthy(cfg.get("enabled")), "active": shield::shield_on(app), "running": shield_net::running(),
        "port": shield::hub_port(app), "node_port": shield::node_port(app), "strict": truthy(cfg.get("strict")),
        "ca_exists": exists, "pin": pin, "pin_pretty": bf_proto::shield::pretty_pin(&pin, None),
        "pin_short": bf_proto::shield::pretty_pin(&pin, Some(5)),
        // выпуск сертификатов — встроенный (rcgen), openssl хабу не нужен
        "openssl": true, "error": shield_net::last_error(), "nodes": nodes, "revoked": revoked,
        "lan_peers": shield::lan_peers(app).iter().map(ToString::to_string).collect::<Vec<_>>(),
    })
}

/// `tailscale_hardening(force)`: что Tailscale на этой машине может сделать сам (кэш 5 минут).
pub fn tailscale_hardening(force: bool) -> Value {
    static CACHE: Mutex<Option<(f64, Value)>> = Mutex::new(None);
    if !force {
        if let Some((at, v)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if now() - at < 300.0 {
                return v.clone();
            }
        }
    }
    let cmd = crate::net::tailscale_cmd();
    let mut out = Map::new();
    out.insert("available".into(), json!(cmd.is_some()));
    let mut checks = vec![];
    if let Some(cmd) = cmd {
        let run = |args: &[&str]| -> (i32, String, String) {
            let mut c = std::process::Command::new(&cmd);
            c.args(args);
            match crate::net::run_timeout(c, std::time::Duration::from_secs(10)) {
                Some(o) => (
                    o.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&o.stdout).to_string(),
                    String::from_utf8_lossy(&o.stderr).to_string(),
                ),
                None => (-1, String::new(), "timeout".into()),
            }
        };
        let mut check = |id: &str, ok: Value, title: &str, hint: &str| {
            checks.push(json!({"id": id, "ok": ok, "title": title, "hint": hint}));
        };
        let (_, txt, e) = run(&["lock", "status"]);
        let t = if txt.is_empty() { e } else { txt };
        let lock = if t.trim().is_empty() {
            Value::Null
        } else {
            json!(!t.contains("NOT enabled") && t.to_lowercase().contains("is enabled"))
        };
        check("tailnet_lock", lock, "Tailnet Lock",
              "Без него координационный сервер Tailscale может добавить в тейлнет узел или подменить ключ. \
               Включите: tailscale lock init <tlpub-ключи 2–3 доверенных машин> (docs/SHIELD.md §5).");
        let (rc, txt, _) = run(&["debug", "prefs"]);
        let prefs: Value = if rc == 0 {
            serde_json::from_str(&txt).unwrap_or(json!({}))
        } else {
            json!({})
        };
        if prefs.as_object().is_some_and(|m| !m.is_empty()) {
            check("auto_update", json!(!truthy(prefs.pointer("/AutoUpdate/Apply"))),
                  "Автообновление клиента Tailscale выключено",
                  "Клиент работает с правами SYSTEM; автообновление — канал доставки кода от Tailscale. \
                   tailscale set --auto-update=false, обновлять вручную после проверки.");
            check(
                "ssh",
                json!(!truthy(prefs.get("RunSSH"))),
                "Tailscale SSH выключен",
                "tailscale set --ssh=false",
            );
            check(
                "webclient",
                json!(!truthy(prefs.get("RunWebClient"))),
                "Веб-клиент Tailscale выключен",
                "tailscale set --webclient=false",
            );
        }
        let (rc, txt, _) = run(&["version"]);
        let ver = if rc == 0 {
            txt.lines().next().unwrap_or("").trim().to_string()
        } else {
            String::new()
        };
        out.insert("checks".into(), Value::Array(checks));
        out.insert("version".into(), json!(ver));
    } else {
        out.insert("checks".into(), Value::Array(checks));
    }
    let v = Value::Object(out);
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((now(), v.clone()));
    v
}

fn host_ips() -> Vec<String> {
    crate::nodes::host_ips().into_iter().collect()
}

/// Убрать отметку контура у узлов (`n.pop("shield")`), у которых личность `ident` (или у всех — `None`).
fn drop_node_shield(app: &App, ident: Option<&str>) -> Result<(), String> {
    let mut c = app.cfg();
    let mut changed = false;
    for n in c.nodes.values_mut() {
        let hit = match ident {
            None => n.get("shield").is_some(),
            Some(i) => n.pointer("/shield/identity").and_then(Value::as_str) == Some(i),
        };
        if hit {
            if let Some(m) = n.as_object_mut() {
                m.shift_remove("shield");
                changed = true;
            }
        }
    }
    if changed || ident.is_none() {
        c.save()?;
    }
    Ok(())
}

/// POST /api/security/shield {action: status|enable|disable|strict|lan_peers|node_route|revoke|reset_ca} — только супер-админ.
fn r_security_shield(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let ip = c.ip().to_string();
    let action = body
        .get("action")
        .filter(|v| truthy(Some(v)))
        .map(crate::util::py_str)
        .unwrap_or_else(|| "status".into());
    match action.as_str() {
        "status" => Resp::json(
            200,
            &json!({"shield": status(app), "tailscale": tailscale_hardening(truthy(body.get("refresh")))}),
        ),
        "enable" => {
            let port = match int_or(body.get("port"), shield::hub_port(app)) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let node_port = match int_or(body.get("node_port"), shield::node_port(app)) {
                Ok(p) => p,
                Err(r) => return r,
            };
            if !(1..=65535).contains(&port) || !(1..=65535).contains(&node_port) {
                return err(400, "порт: целое от 1 до 65535");
            }
            if let Err(e) = shield::ensure(app, &host_ips()) {
                return err(400, &e);
            }
            if let Err(e) = app.update_settings(
                &json!({"security": {"shield": {"enabled": true, "port": port, "node_port": node_port}}}),
            ) {
                return Resp::json(500, &app.internal_error(c.req, &format!("config: {e}"), ""));
            }
            app.audit(
                "shield_enabled",
                &ip,
                &format!("port {port}"),
                "super_admin",
            );
            let started = shield_net::start(app);
            Resp::json(
                200,
                &json!({"status": "ok", "shield": status(app), "started": started,
                        "note": "Контур включён. Узлы, спаренные раньше, работают по-старому, пока их не спарить заново с отпечатком ЦС."}),
            )
        }
        "disable" => {
            if let Err(e) = app.update_settings(
                &json!({"security": {"shield": {"enabled": false, "strict": false}}}),
            ) {
                return Resp::json(500, &app.internal_error(c.req, &format!("config: {e}"), ""));
            }
            shield_net::stop();
            app.audit("shield_disabled", &ip, "", "super_admin");
            Resp::json(
                200,
                &json!({"status": "ok", "shield": status(app),
                        "note": "Узлы с сертификатом контура слушают агент только на 127.0.0.1 — до повторного включения они недоступны."}),
            )
        }
        "lan_peers" => {
            // вход в контур по локальной сети для перечисленных узлов (без Tailscale): точные частные IPv4
            let raw = body.get("peers").cloned().unwrap_or_else(|| json!([]));
            let given = raw.as_array().map_or(0, Vec::len);
            let peers = shield::parse_lan_peers(Some(&raw));
            if !raw.is_array() || peers.len() != given {
                return err(400, "peers: список частных IPv4 (10.x, 172.16–31.x, 192.168.x) без повторов");
            }
            let list: Vec<String> = peers.iter().map(ToString::to_string).collect();
            if let Err(e) = app.update_settings(&json!({"security": {"shield": {"lan_peers": list}}})) {
                return Resp::json(500, &app.internal_error(c.req, &format!("config: {e}"), ""));
            }
            app.audit("shield_lan_peers", &ip, &list.join(", "), "super_admin");
            let restarted = shield::shield_on(app) && {
                shield_net::stop();
                std::thread::sleep(std::time::Duration::from_millis(300));
                shield_net::start(app)
            };
            Resp::json(200, &json!({"status": "ok", "lan_peers": list, "restarted": restarted, "shield": status(app)}))
        }
        "node_route" => {
            // путь к узлу: домашняя сеть основного ПК или Tailscale; при неудаче всё остаётся как было
            let s = |k: &str| crate::util::str_or_empty(body.get(k));
            match crate::shield_route::change(app, &s("node"), &s("via"), &s("ip"), &ip) {
                Ok(()) => Resp::json(200, &json!({"status": "ok", "shield": status(app)})),
                Err(e) => err(409, &e),
            }
        }
        "strict" => {
            let on = truthy(body.get("on"));
            if on && !shield::shield_on(app) {
                return err(400, "сначала включите контур");
            }
            if on {
                // Э4: с узлом без сертификата контура строгий режим оборвал бы связь
                let bare: Vec<String> = {
                    let c = app.cfg();
                    let mut v: Vec<String> = c
                        .nodes
                        .iter()
                        .filter(|(_, n)| {
                            n.get("enabled").is_none_or(|e| truthy(Some(e)))
                                && crate::nodes::resolve_telemetry(n, &c.settings)
                                    .get("type")
                                    .and_then(Value::as_str)
                                    == Some("agent")
                                && !truthy(n.pointer("/shield/identity"))
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    v.sort();
                    v
                };
                if !bare.is_empty() {
                    return Resp::json(
                        409,
                        &json!({"error": format!("строгий режим нельзя включить: у узлов нет сертификата контура — {}", bare.join(", ")),
                                "nodes": bare}),
                    );
                }
            }
            if let Err(e) = app.update_settings(&json!({"security": {"shield": {"strict": on}}})) {
                return Resp::json(500, &app.internal_error(c.req, &format!("config: {e}"), ""));
            }
            app.audit(
                "shield_strict",
                &ip,
                if on { "on" } else { "off" },
                "super_admin",
            );
            Resp::json(200, &json!({"status": "ok", "shield": status(app)}))
        }
        "revoke" => {
            let ident = crate::util::str_or_empty(body.get("identity"));
            match shield::revoke(app, &ident) {
                Ok(true) => {}
                Ok(false) => return err(404, "нет такого сертификата"),
                Err(e) => {
                    return Resp::json(500, &app.internal_error(c.req, &format!("shield: {e}"), ""))
                }
            }
            if let Err(e) = drop_node_shield(app, Some(&ident)) {
                return Resp::json(500, &app.internal_error(c.req, &format!("config: {e}"), ""));
            }
            app.audit("shield_revoked", &ip, &ident, "super_admin");
            Resp::json(200, &json!({"status": "ok", "shield": status(app)}))
        }
        "reset_ca" => {
            if body.get("confirm") != Some(&json!("RESET")) {
                return err(
                    400,
                    "подтвердите: confirm=RESET — все узлы придётся спарить заново",
                );
            }
            shield_net::stop();
            if let Err(e) = shield::reset(app) {
                return Resp::json(500, &app.internal_error(c.req, &format!("shield: {e}"), ""));
            }
            if let Err(e) = drop_node_shield(app, None) {
                return Resp::json(500, &app.internal_error(c.req, &format!("config: {e}"), ""));
            }
            app.audit("shield_ca_reset", &ip, "", "super_admin");
            if truthy(shield::cfg(app).get("enabled")) {
                if let Err(e) = shield::ensure(app, &host_ips()) {
                    println!("[!] Контур: новый ЦС не выпущен: {e}");
                }
                // порт закрывается асинхронно: подождать, пока прежний слушатель отпустит его
                for _ in 0..20 {
                    if shield_net::start(app) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
            Resp::json(200, &json!({"status": "ok", "shield": status(app)}))
        }
        _ => err(400, "action: status|enable|disable|strict|lan_peers|node_route|revoke|reset_ca"),
    }
}

/// GET /shield/info — публично: сертификат ЦС не секрет; доверие к нему клиент устанавливает сверкой отпечатка
/// из приглашения, а не по этому ответу.
fn get_shield_info(c: &mut Ctx<'_>) -> Resp {
    let app = c.app;
    if !shield::shield_on(app) {
        return Resp::json(404, &json!({"enabled": false}));
    }
    Resp::json(
        200,
        &json!({"enabled": true, "ca_pem": shield::ca_pem(app), "port": shield::hub_port(app),
                "node_port": shield::node_port(app), "identity": shield::HUB_IDENTITY}),
    )
}

fn get_shield_ca(c: &mut Ctx<'_>) -> Resp {
    if !shield::shield_on(c.app) {
        return err(404, "контур выключен");
    }
    Resp::bytes(
        200,
        "application/x-x509-ca-cert",
        shield::ca_pem(c.app).into_bytes(),
    )
}
