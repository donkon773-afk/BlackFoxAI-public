//! Путь хаба к узлу: Tailscale или домашняя сеть основного ПК (`node_route` в `POST /api/security/shield`).
//!
//! Узел в домашней сети работает по тому же контуру (TLS 1.3, сертификаты кластера, подписи v2), меняются только
//! адреса: хаб ходит на `<IPv4 узла>`, узел — на адрес хаба в той же сети, где открыт один порт контура и только для
//! перечисленных узлов (`security.shield.lan_peers`). Веб-порт хаба в домашнюю сеть не открывается.
//!
//! Сам хаб на Tailscale не возвращается: пропала домашняя сеть — узел недоступен, пока владелец не переключит его.

use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

use crate::app::App;
use crate::util::{clip, truthy};
use crate::{nodes, shield, shield_net};

/// Обмен с узлом и вход хаба (в тестах — поддельные).
trait Link {
    /// `POST <адрес агента>/hub-address`.
    fn command(&self, app: &App, agent: &str, body: &Value) -> Result<(), String>;
    /// Телеметрия по этому адресу: контур, личность узла и подпись ответа проверяются.
    fn probe(&self, app: &App, agent: &str) -> Result<(), String>;
    /// Адрес хаба в сети узла.
    fn hub_ip(&self, peer: Ipv4Addr) -> Option<Ipv4Addr>;
    /// Открыть вход заново с новым списком узлов.
    fn relisten(&self, app: &App);
}

struct Net;

impl Link for Net {
    fn command(&self, app: &App, agent: &str, body: &Value) -> Result<(), String> {
        let raw = crate::util::dumps(body).into_bytes();
        let mut h = crate::outbound::agent_headers(app, "POST", "/hub-address", &raw);
        h.insert(0, ("Content-Type".into(), "application/json".into()));
        // узел пробует новый адрес до 4 раз по 5 с и меняет правило брандмауэра
        let r = crate::outbound::node_request_any(app, "POST", &format!("{agent}/hub-address"), Some(&raw), h, Duration::from_secs(60), true)?;
        if r.status == 404 {
            return Err("агент узла старый и не умеет менять сеть — сначала обновите агента".into());
        }
        if r.status >= 400 {
            return Err(crate::exec::agent_http_error(r.status, &r.body));
        }
        let v = r.json()?;
        if truthy(v.get("ok")) {
            return Ok(());
        }
        Err(Some(crate::util::str_or_empty(v.get("error"))).filter(|e| !e.is_empty()).unwrap_or_else(|| "узел не принял адрес".into()))
    }

    fn probe(&self, app: &App, agent: &str) -> Result<(), String> {
        let mut last = String::new();
        for i in 0..3 {
            if i > 0 {
                std::thread::sleep(Duration::from_secs(1));
            }
            let h = crate::outbound::agent_headers(app, "GET", "/telemetry", b"");
            match crate::outbound::get_json(app, &format!("{agent}/telemetry"), 5.0, h) {
                Ok(_) => return Ok(()),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn hub_ip(&self, peer: Ipv4Addr) -> Option<Ipv4Addr> {
        shield_net::local_toward(peer, 9)
    }

    fn relisten(&self, app: &App) {
        if shield::shield_on(app) {
            shield_net::stop();
            std::thread::sleep(Duration::from_millis(300));
            shield_net::start(app);
        }
    }
}

/// Тот же адрес с другим хостом (IPv4); чужой хост не трогается.
fn with_host(url: &str, old: &str, new: &str) -> String {
    if nodes::endpoint_host(url) != old {
        return url.to_string();
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let (netloc, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let after = netloc.rfind(']').map_or(netloc, |i| &netloc[i..]);
    let port = after.rfind(':').map_or("", |i| &after[i..]);
    format!("{scheme}://{new}{port}{tail}")
}

/// Записать узлу другие адреса; прежняя запись узла целиком — для отката.
fn save_node(app: &App, key: &str, f: impl FnOnce(&mut Value)) -> Result<Value, String> {
    let mut c = app.cfg();
    let n = c.nodes.get_mut(key).ok_or("узла больше нет")?;
    let before = n.clone();
    f(n);
    if let Err(e) = c.save() {
        c.nodes.insert(key.to_string(), before);
        return Err(format!("настройки не сохранены: {e}"));
    }
    Ok(before)
}

/// Вернуть узлу прежние адреса, не затирая остального, что могло измениться за это время.
fn restore(app: &App, key: &str, before: &Value) {
    let r = save_node(app, key, |n| {
        for (path, field) in [("telemetry", Some("url")), ("endpoint", None), ("shield", Some("route")), ("shield", Some("route_prev"))] {
            let old = match field {
                Some(f) => before.get(path).and_then(|v| v.get(f)),
                None => before.get(path),
            }
            .cloned();
            let Some(m) = (match field {
                Some(_) => n.get_mut(path).and_then(Value::as_object_mut),
                None => n.as_object_mut(),
            }) else {
                continue;
            };
            let k = field.unwrap_or(path);
            match old {
                Some(v) => {
                    m.insert(k.into(), v);
                }
                None => {
                    m.shift_remove(k);
                }
            }
        }
    });
    if let Err(e) = r {
        println!("[!] Сеть узла {key}: прежние адреса не вернулись: {e}");
    }
}

fn set_peers(app: &App, link: &dyn Link, list: &[Ipv4Addr]) -> Result<(), String> {
    let list: Vec<String> = list.iter().map(ToString::to_string).collect();
    app.update_settings(&json!({"security": {"shield": {"lan_peers": list}}}))?;
    link.relisten(app);
    Ok(())
}

fn agent_url(app: &App, key: &str) -> String {
    let c = app.cfg();
    c.nodes.get(key).map(|n| nodes::agent_url_for(n, &c.settings)).unwrap_or_default()
}

/// "lan" — узел переведён в домашнюю сеть.
pub fn route_of(node: &Value) -> &'static str {
    if node.pointer("/shield/route").and_then(Value::as_str) == Some("lan") {
        "lan"
    } else {
        "tailscale"
    }
}

fn to_lan(app: &App, link: &dyn Link, key: &str, ip: &str) -> Result<(), String> {
    let list = json!([ip]);
    let Some(&peer) = shield::parse_lan_peers(Some(&list)).first() else {
        return Err("нужен адрес узла в домашней сети (10.x, 172.16–31.x, 192.168.x)".into());
    };
    let ip = peer.to_string();
    let (taken, before_host) = {
        let c = app.cfg();
        let host = |n: &Value| nodes::endpoint_host(&nodes::agent_url_for(n, &c.settings));
        (
            c.nodes.iter().find(|(k, n)| *k != key && host(n) == ip).map(|(k, _)| k.clone()),
            c.nodes.get(key).map(host).unwrap_or_default(),
        )
    };
    if let Some(k) = taken {
        return Err(format!("адрес {ip} уже занят узлом {k}"));
    }
    if nodes::host_ips().contains(&ip) {
        return Err(format!("{ip} — адрес этого ПК, а не узла"));
    }
    if before_host.is_empty() {
        return Err("у узла нет адреса агента".into());
    }
    let hub_ip = link.hub_ip(peer).filter(Ipv4Addr::is_private).ok_or(format!("этот ПК не в одной домашней сети с {ip}"))?;
    let old_agent = agent_url(app, key);
    let old_peers = shield::lan_peers(app);
    let mut peers = old_peers.clone();
    if !peers.contains(&peer) {
        peers.push(peer);
    }
    set_peers(app, link, &peers)?;
    let body = json!({"hub_url": format!("https://{hub_ip}:{}", shield::hub_port(app)), "hub_ip": hub_ip.to_string()});
    let undo_peers = |e: String| {
        if let Err(x) = set_peers(app, link, &old_peers) {
            println!("[!] Сеть узла {key}: список входа не вернулся: {x}");
        }
        e
    };
    link.command(app, &old_agent, &body).map_err(undo_peers)?;
    let undo_node = |e: String| {
        // узел уже перешёл — вернуть и его, по прежнему адресу; вход закрывается после этого
        match link.command(app, &old_agent, &json!({"previous": true})) {
            Ok(()) => e,
            Err(x) => format!("{e}; узел не вернулся на прежний адрес хаба: {x}"),
        }
    };
    let before = save_node(app, key, |n| {
        let prev = json!({"telemetry_url": n.pointer("/telemetry/url"), "endpoint": n.get("endpoint")});
        for p in ["/telemetry/url", "/endpoint"] {
            if let Some(v) = n.pointer_mut(p) {
                if let Some(s) = v.as_str().map(String::from) {
                    *v = json!(with_host(&s, &before_host, &ip));
                }
            }
        }
        n["shield"]["route"] = json!("lan");
        n["shield"]["route_prev"] = prev;
    })
    .map_err(|e| undo_peers(undo_node(e)))?;
    link.probe(app, &agent_url(app, key)).map_err(|e| {
        restore(app, key, &before);
        undo_peers(undo_node(format!("узел не отвечает по адресу {ip}: {e}")))
    })
}

fn to_tailscale(app: &App, link: &dyn Link, key: &str) -> Result<(), String> {
    let (node, lan_host) = {
        let c = app.cfg();
        let n = c.nodes.get(key).cloned().unwrap_or(Value::Null);
        let h = nodes::endpoint_host(&nodes::agent_url_for(&n, &c.settings));
        (n, h)
    };
    // прежний хост; порты движков за это время могли смениться, поэтому меняется только хост
    let host = ["/shield/route_prev/telemetry_url", "/shield/route_prev/endpoint"]
        .iter()
        .filter_map(|p| node.pointer(p).and_then(Value::as_str))
        .map(nodes::endpoint_host)
        .find(|h| !h.is_empty())
        .ok_or("прежний адрес узла в Tailscale не сохранён — задайте его в настройках узла")?;
    let host = if host.contains(':') { format!("[{host}]") } else { host };
    let before = save_node(app, key, |n| {
        for p in ["/telemetry/url", "/endpoint"] {
            if let Some(v) = n.pointer_mut(p) {
                if let Some(s) = v.as_str().map(String::from) {
                    *v = json!(with_host(&s, &lan_host, &host));
                }
            }
        }
        if let Some(m) = n.get_mut("shield").and_then(Value::as_object_mut) {
            m.shift_remove("route");
            m.shift_remove("route_prev");
        }
    })?;
    let agent = agent_url(app, key);
    link.probe(app, &agent)
        .map_err(|e| format!("узел не отвечает по Tailscale: {e}"))
        .and_then(|()| link.command(app, &agent, &json!({"previous": true})))
        .inspect_err(|_| restore(app, key, &before))?;
    let left: Vec<Ipv4Addr> = shield::lan_peers(app).into_iter().filter(|p| p.to_string() != lan_host).collect();
    set_peers(app, link, &left)
}

fn switch(app: &App, link: &dyn Link, key: &str, via: &str, ip: &str) -> Result<(), String> {
    static ONE: Mutex<()> = Mutex::new(());
    let _g = ONE.try_lock().map_err(|_| "сеть другого узла уже переключается — подождите")?;
    let Some(node) = app.cfg().nodes.get(key).cloned() else {
        return Err("нет такого узла".into());
    };
    if !shield::shield_on(app) {
        return Err("сначала включите контур".into());
    }
    if !truthy(node.pointer("/shield/identity")) || crate::outbound::identity_active(app, key).is_none() {
        return Err("у узла нет своих ключей контура — сначала переведите его на контур".into());
    }
    match (via, route_of(&node)) {
        ("lan", "lan") => Err("узел уже в домашней сети".into()),
        ("tailscale", "tailscale") => Err("узел уже работает через Tailscale".into()),
        ("lan", _) => to_lan(app, link, key, ip.trim()),
        ("tailscale", _) => to_tailscale(app, link, key),
        _ => Err("via: lan|tailscale".into()),
    }
}

/// `node_route` {node, via, ip}: переключить путь к узлу. Err — всё осталось как было.
pub fn change(app: &App, key: &str, via: &str, ip: &str, who: &str) -> Result<(), String> {
    let r = switch(app, &Net, key, via, ip).map_err(|e| clip(&e, 400));
    match &r {
        Ok(()) => app.audit("shield_node_route", who, &format!("{key}: {via} {ip}"), "super_admin"),
        Err(e) => app.audit("shield_node_route_failed", who, &format!("{key}: {via}: {}", clip(e, 200)), "super_admin"),
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const TS: &str = "100.64.0.7";
    const LAN: &str = "192.168.77.5";

    /// Поддельная сеть: журнал обменов и что из них ломается.
    #[derive(Default)]
    struct Fake {
        log: RefCell<Vec<String>>,
        fail: RefCell<Vec<&'static str>>,
    }
    impl Fake {
        fn act(&self, what: String) -> Result<(), String> {
            let bad = self.fail.borrow().iter().any(|f| what.starts_with(f));
            self.log.borrow_mut().push(what);
            if bad { Err("сбой".into()) } else { Ok(()) }
        }
    }
    impl Link for Fake {
        fn command(&self, _: &App, agent: &str, body: &Value) -> Result<(), String> {
            let what = body["hub_url"].as_str().unwrap_or("previous");
            self.act(format!("command {agent} {what}"))
        }
        fn probe(&self, _: &App, agent: &str) -> Result<(), String> {
            self.act(format!("probe {agent}"))
        }
        fn hub_ip(&self, _: Ipv4Addr) -> Option<Ipv4Addr> {
            Some("192.168.77.1".parse().unwrap())
        }
        fn relisten(&self, app: &App) {
            let p: Vec<String> = shield::lan_peers(app).iter().map(ToString::to_string).collect();
            self.log.borrow_mut().push(format!("listen {}", p.join(",")));
        }
    }

    fn app(dir: &std::path::Path) -> App {
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let a = App::new(dir.to_path_buf(), dir.join("web"), dir.join("data"), 19751).expect("app");
        let mut c = a.cfg();
        c.nodes.insert("pc".into(), json!({
            "name": "pc", "endpoint": format!("http://{TS}:1234/v1/chat/completions"),
            "telemetry": {"type": "agent", "url": format!("http://{TS}:8766")},
            "shield": {"identity": "node:pc", "port": 8766},
        }));
        c.save().unwrap();
        drop(c);
        a
    }
    fn urls(a: &App) -> (String, String, &'static str) {
        let n = a.cfg().nodes["pc"].clone();
        (n["telemetry"]["url"].as_str().unwrap().into(), n["endpoint"].as_str().unwrap().into(), route_of(&n))
    }

    #[test]
    fn host_replaced_only_where_it_matches() {
        assert_eq!(with_host("http://100.64.0.7:1234/v1?x=1", TS, LAN), "http://192.168.77.5:1234/v1?x=1");
        assert_eq!(with_host("http://[fd7a::1]:8766", "fd7a::1", LAN), "http://192.168.77.5:8766");
        assert_eq!(with_host("http://100.64.0.7", TS, LAN), "http://192.168.77.5");
        assert_eq!(with_host("http://10.0.0.1:80/", TS, LAN), "http://10.0.0.1:80/");
    }

    #[test]
    fn lan_and_back() {
        let d = tempfile::tempdir().unwrap();
        let a = app(d.path());
        let f = Fake::default();
        let was = urls(&a);
        to_lan(&a, &f, "pc", LAN).unwrap();
        assert_eq!(urls(&a), (format!("http://{LAN}:8766"), format!("http://{LAN}:1234/v1/chat/completions"), "lan"));
        let port = shield::hub_port(&a);
        // вход открыт до команды узлу, команда — по прежнему адресу, проверка — по новому
        assert_eq!(*f.log.borrow(), [format!("listen {LAN}"), format!("command http://{TS}:8766 https://192.168.77.1:{port}"), format!("probe http://{LAN}:8766")]);
        // порт движка сменился, пока узел был в домашней сети: обратно меняется только хост
        save_node(&a, "pc", |n| n["endpoint"] = json!(format!("http://{LAN}:8080/v1/chat/completions"))).unwrap();
        f.log.borrow_mut().clear();
        to_tailscale(&a, &f, "pc").unwrap();
        assert_eq!(urls(&a), (was.0, format!("http://{TS}:8080/v1/chat/completions"), "tailscale"));
        assert_eq!(*f.log.borrow(), [format!("probe http://{TS}:8766"), format!("command http://{TS}:8766 previous"), "listen ".to_string()]);
        assert!(a.cfg().nodes["pc"]["shield"].get("route_prev").is_none());
    }

    #[test]
    fn failures_leave_everything_as_it_was() {
        let d = tempfile::tempdir().unwrap();
        let a = app(d.path());
        let was = a.cfg().nodes["pc"].clone();
        for (fail, node_back) in [("command", false), ("probe", true)] {
            let f = Fake::default();
            f.fail.borrow_mut().push(fail);
            assert!(to_lan(&a, &f, "pc", LAN).is_err());
            assert_eq!(a.cfg().nodes["pc"], was, "{fail}");
            assert!(shield::lan_peers(&a).is_empty(), "{fail}: вход закрыт");
            assert_eq!(f.log.borrow().iter().any(|l| l.ends_with("previous")), node_back, "{fail}");
        }
        // обратный путь не работает — узел остаётся в домашней сети, вход для него открыт
        to_lan(&a, &Fake::default(), "pc", LAN).unwrap();
        let lan = a.cfg().nodes["pc"].clone();
        for fail in ["command", "probe"] {
            let f = Fake::default();
            f.fail.borrow_mut().push(fail);
            assert!(to_tailscale(&a, &f, "pc").is_err());
            assert_eq!(a.cfg().nodes["pc"], lan, "{fail}");
            assert_eq!(shield::lan_peers(&a).len(), 1);
        }
    }

    #[test]
    fn wrong_requests_refused_before_any_exchange() {
        let d = tempfile::tempdir().unwrap();
        let a = app(d.path());
        let f = Fake::default();
        for ip in ["", "8.8.8.8", "100.64.0.9", "127.0.0.1", "pc.local", "192.168.77.0/24"] {
            assert!(to_lan(&a, &f, "pc", ip).is_err(), "{ip}");
        }
        let mut other = a.cfg().nodes["pc"].clone();
        other["telemetry"]["url"] = json!(format!("http://{LAN}:8766"));
        a.cfg().nodes.insert("other".into(), other);
        assert!(to_lan(&a, &f, "pc", LAN).unwrap_err().contains("занят"));
        assert!(switch(&a, &f, "pc", "lan", "192.168.77.6").unwrap_err().contains("контур"), "контур выключен");
        assert!(switch(&a, &f, "нет", "lan", LAN).is_err());
        assert!(f.log.borrow().is_empty(), "{:?}", f.log.borrow());
        assert!(shield::lan_peers(&a).is_empty());
    }
}
