//! Смена адреса хаба командой самого хаба (`POST /hub-address`, по контуру и с подписью v2): узел переходит с Tailscale
//! на домашнюю сеть основного ПК и обратно.
//!
//! `{hub_url: "https://<IPv4>:<порт>", hub_ip: "<IPv4>"}` — домашняя сеть: правило брандмауэра на порт агента ровно для
//! адреса хаба, пробный hello по новому адресу (тот же ЦС, CN `hub`), и только потом запись. `{previous: true}` —
//! вернуться на адрес, который был до перехода; его узел помнит сам, из команды он не берётся. Любая неудача
//! оставляет прежний адрес и прежнее правило.

use std::net::Ipv4Addr;
use std::time::Duration;

use serde_json::{Value, json};

use super::{HubNode, enroll, py_str, shield, truthy};

pub const RULE: &str = "BlackFox hub node LAN";
const PROBE_TRIES: u32 = 4;

/// Частный IPv4 из адреса контура хаба — признак, что узел уже в домашней сети.
fn lan_ip(url: &str) -> Option<Ipv4Addr> {
    shield::split_url(url)?.0.parse::<Ipv4Addr>().ok().filter(Ipv4Addr::is_private)
}

/// Правило уже добавил администратор: узел из автозапуска работает без его прав и сам добавить не может. Вывод netsh
/// переведён на язык Windows, поэтому сверяются только значения; действует ли правило, покажет проверка связи хабом.
fn rule_ready(shown: &str, ip: Ipv4Addr, port: u16) -> bool {
    let has = |want: &str| shown.lines().any(|l| l.split_whitespace().last() == Some(want));
    (has(&format!("{ip}/32")) || has(&ip.to_string())) && has(&port.to_string())
}

/// Правило входа на порт агента: ровно для адреса `ip`; None — убрать.
fn firewall(node: &HubNode, ip: Option<Ipv4Addr>) -> Result<(), String> {
    let run = |args: Vec<String>| {
        let argv: Vec<String> = ["netsh", "advfirewall", "firewall"].iter().map(ToString::to_string).chain(args).collect();
        node.host.run(&argv, Duration::from_secs(15), None, None, None)
    };
    let name = format!("name={RULE}");
    run(vec!["delete".into(), "rule".into(), name.clone()]); // правила могло не быть
    let Some(ip) = ip else { return Ok(()) };
    let o = run(vec![
        "add".into(),
        "rule".into(),
        name,
        "dir=in".into(),
        "action=allow".into(),
        "protocol=TCP".into(),
        format!("localport={}", node.port()),
        "profile=any".into(),
        format!("remoteip={ip}"),
    ]);
    if o.code == 0 || rule_ready(&run(vec!["show".into(), "rule".into(), format!("name={RULE}")]).out(), ip, node.port()) {
        return Ok(());
    }
    let why: String = format!("{} {}", o.out().trim(), o.err().trim()).trim().chars().take(200).collect();
    Err(format!("правило брандмауэра для {ip} не добавлено — узлу нужны права администратора; добавьте правило «{RULE}» вручную: TCP {}, только с {ip} ({why})", node.port()))
}

fn probe(node: &HubNode, url: &str) -> Result<(), String> {
    let mut last = String::new();
    for i in 0..PROBE_TRIES {
        if i > 0 {
            std::thread::sleep(Duration::from_secs(1)); // хаб мог ещё не открыть вход
        }
        match enroll::hello_to(node, url, Duration::from_secs(5)) {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => return Err("у узла нет личности контура".into()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn apply(node: &HubNode, body: &Value) -> Result<Value, String> {
    let files = enroll::shield_files(node).filter(|f| f.present()).ok_or("у узла нет сертификата контура")?;
    let _one = node.update_lock.try_lock().map_err(|_| "узел занят обновлением или другой сменой адреса")?;
    let (current, meta) = (files.hub_url(), files.meta());
    let stored = meta["hub_url_prev"].as_str().map(String::from);
    let was_lan = lan_ip(&current);

    if body.get("previous").is_some_and(truthy) {
        let back = stored.ok_or("прежний адрес хаба узлу неизвестен")?;
        probe(node, &back).map_err(|e| format!("хаб не отвечает по прежнему адресу {back}: {e}"))?;
        files.set_hub_url(&back, None)?;
        let _ = firewall(node, None);
        return Ok(json!({"hub_url": back}));
    }

    let s = |k: &str| py_str(body.get(k).unwrap_or(&Value::Null));
    let ip: Ipv4Addr = s("hub_ip").parse().map_err(|_| "hub_ip — нужен IPv4")?;
    if !(ip.is_private() || ip.is_loopback()) {
        return Err("hub_ip — нужен адрес домашней сети (10.x, 172.16–31.x, 192.168.x)".into());
    }
    let url = s("hub_url");
    let port = shield::split_url(&url).map(|u| u.1).filter(|p| *p != 0);
    if port.is_none_or(|p| url != format!("https://{ip}:{p}")) {
        return Err("hub_url — нужен адрес вида https://<hub_ip>:<порт контура>".into());
    }
    let open = (!ip.is_loopback()).then_some(ip); // хаб на этой же машине — брандмауэр ни при чём
    let undo = |e: String| {
        if open.is_some() {
            let _ = firewall(node, was_lan);
        }
        e
    };
    if open.is_some() {
        firewall(node, open).map_err(undo)?;
    }
    probe(node, &url).map_err(|e| undo(format!("хаб не отвечает по адресу {url}: {e}")))?;
    // прежний адрес — тот, что был до домашней сети, а не промежуточный домашний
    let prev = if was_lan.is_some() || current == url { stored } else { Some(current) };
    files.set_hub_url(&url, prev.as_deref()).map_err(undo)?;
    Ok(json!({"hub_url": url}))
}

/// Ответ на `POST /hub-address`.
pub fn change(node: &HubNode, body: &Value) -> Value {
    match apply(node, body) {
        Ok(out) => {
            println!("[*] адрес хаба сменён: {}", py_str(&out["hub_url"]));
            node.audit(&format!("hub-node адрес хаба сменён: {}", py_str(&out["hub_url"])));
            json!({"ok": true, "output": out})
        }
        Err(e) => {
            node.audit(&format!("hub-node адрес хаба не сменён: {e}"));
            json!({"ok": false, "error": e})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ready_rule_must_match_address_and_port() {
        let ip = "192.168.7.5".parse().unwrap();
        let shown = |remote: &str, port: &str| {
            format!("\r\nИмя правила:   {RULE}\r\n---\r\nУдаленный IP-адрес:   {remote}\r\nПротокол:   TCP\r\nЛокальный порт:   {port}\r\nУдаленный порт:   Любой\r\n")
        };
        assert!(rule_ready(&shown("192.168.7.5/32", "8766"), ip, 8766));
        assert!(!rule_ready(&shown("192.168.7.50/32", "8766"), ip, 8766));
        assert!(!rule_ready(&shown("192.168.7.5/24", "8766"), ip, 8766));
        assert!(!rule_ready(&shown("192.168.7.5/32", "18766"), ip, 8766));
        assert!(!rule_ready("Правила, соответствующие указанным условиям, не найдены.", ip, 8766));
    }
}
