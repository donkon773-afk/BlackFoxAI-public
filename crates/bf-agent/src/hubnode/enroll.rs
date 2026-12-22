//! Личность узла v2 и связь узла с хабом по контуру: `enroll_node` (зачисление по коду), `enroll_v2`
//! (перевод работающего узла командой хаба), `finalize_v2`, `rotate_key`, `revoke_self`, `hello_once`,
//! `hello_loop`, `renew_cert` (node_agent.py стр. ~7452–7720, ~8039–8100; shield.py `fetch_info`,
//! `enroll_client`, `enroll_complete`, `_post_json`).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::{Value, json};

use super::creds::{self, Creds, ShieldFiles};
use super::shield::{self as sh, HubError};
use super::HubNode;

pub const ROTATE_GRACE_S: f64 = 24.0 * 3600.0;
const RENEW_AFTER: f64 = 2.0 / 3.0;
const HELLO_EVERY_S: u64 = 60;

/// Заголовки подписи v2 узла хабу (направление n2h).
fn n2h_headers(c: &Creds, path: &str, raw: &[u8]) -> Vec<(String, String)> {
    let h = bf_proto::sign_v2::sign_headers(&c.k_node, &c.node_id, c.kver, "POST", path, raw, bf_proto::sign_v2::Direction::N2h)
        .expect("случайные байты");
    vec![
        (bf_proto::sign_v2::HEADER_NODE.into(), h.node),
        (bf_proto::sign_v2::HEADER_KVER.into(), h.kver),
        (bf_proto::sign_v2::HEADER_TS.into(), h.ts),
        (bf_proto::sign_v2::HEADER_NONCE.into(), h.nonce),
        (bf_proto::sign_v2::HEADER_SIG.into(), h.sig),
    ]
}

fn creds_path(node: &HubNode) -> std::path::PathBuf {
    node.creds_path
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| node.cfg.dir.join(creds::CREDS_FILE_NAME))
}

/// `rotate_key`: новый ключ — текущий, прежний действует ещё сутки; повтор той же ротации безвреден.
pub fn rotate_key(node: &HubNode, new_kver: Option<&Value>, k_node: Option<&Value>) -> (bool, String) {
    let (Some(kver), Ok(key)) = (
        new_kver.and_then(super::py_int),
        hex::decode(super::py_str(k_node.unwrap_or(&Value::Null))),
    ) else {
        return (false, "new_kver и k_node заданы неверно".into());
    };
    let Some(cur) = node.creds() else {
        return (false, "у узла нет личности v2".into());
    };
    if key.len() != 32 {
        return (false, "k_node — 32 байта в hex".into());
    }
    if kver == cur.kver && bf_proto::ct_eq(&key, &cur.k_node) {
        return (true, String::new());
    }
    if kver != cur.kver + 1 {
        return (false, format!("ожидается версия ключа {}", cur.kver + 1));
    }
    let updated = Creds {
        kver,
        k_node: key,
        prev: Some((cur.kver, cur.k_node.clone(), bf_proto::unix_now() + ROTATE_GRACE_S)),
        ..cur
    };
    if node.creds_path.lock().unwrap().is_some()
        && let Err(e) = creds::save(&creds_path(node), &updated.to_value(), Some(&creds::restrict))
    {
        return (false, format!("ключ не сохранён: {e}"));
    }
    *node.creds.write().unwrap() = Some(updated);
    println!("[*] ключ узла сменён: версия {kver} (прежняя действует ещё сутки)");
    node.audit(&format!("hub-node ключ узла сменён: версия {kver}"));
    (true, String::new())
}

/// `revoke_self`: ключи стираются, исполнение выключается. Процесс bf-agent не завершается — в нём же
/// работает узел OnePC/Link; узел хаба остаётся без личности (`not_enrolled`).
pub fn revoke_self(node: &HubNode, reason: &str) {
    std::thread::sleep(Duration::from_secs(1));
    super::state::actions_log(node.actions_log.as_deref(), "revoked_by_hub", &json!({"reason": reason}), &json!({"ok": true}));
    println!(
        "[!] узел отозван хабом{}: ключи стираются",
        if reason.is_empty() { String::new() } else { format!(" ({})", reason.chars().take(120).collect::<String>()) }
    );
    node.audit(&format!("hub-node отозван хабом: {reason}"));
    if let Some(sd) = node.shield_dir.read().unwrap().clone() {
        ShieldFiles::new(&sd).clear();
    }
    ShieldFiles::new(&node.cfg.dir).clear();
    for p in [creds_path(node), node.cfg.dir.join(creds::CREDS_FILE_NAME)] {
        let _ = std::fs::remove_file(p);
    }
    *node.creds.write().unwrap() = None;
    *node.secret.write().unwrap() = String::new();
    *node.shield.write().unwrap() = None;
    node.revoked.store(true, Ordering::SeqCst);
}

/// `finalize_v2`: узел перестаёт принимать общий секрет кластера.
pub fn finalize_v2(node: &HubNode) -> Value {
    let Some(mut c) = node.creds() else {
        return json!({"ok": false, "error": "у узла нет личности v2"});
    };
    c.v1_disabled = true;
    if let Err(e) = creds::save(&creds_path(node), &c.to_value(), Some(&creds::restrict)) {
        return json!({"ok": false, "error": format!("личность не сохранена: {e}")});
    }
    let id = c.node_id.clone();
    *node.creds.write().unwrap() = Some(c);
    *node.secret.write().unwrap() = String::new();
    println!("[*] миграция завершена: узел принимает только подпись своим ключом");
    node.audit("hub-node миграция завершена: только подпись v2");
    json!({"ok": true, "output": {"node_id": id, "v1_disabled": true}})
}

/// Отпечаток устройства (`device_fingerprint`): хэш MachineGuid с солью (отпечатком ЦС хаба).
pub(super) fn device_fingerprint(salt: &str) -> String {
    let mut mid = String::new();
    #[cfg(windows)]
    {
        let (rc, out) = crate::machine::winops::run(
            &["reg", "query", r"HKLM\SOFTWARE\Microsoft\Cryptography", "/v", "MachineGuid"],
            Duration::from_secs(5),
            None,
        );
        if rc == 0 {
            mid = out.split_whitespace().last().unwrap_or("").to_string();
        }
    }
    if mid.is_empty() {
        mid = format!("node-{}", super::guard::hostname());
    }
    bf_proto::sha256_hex(format!("{mid}|{salt}").as_bytes())
}

fn own_address_towards(host: &str, port: u16) -> String {
    use std::net::ToSocketAddrs;
    let Some(a) = (host, port).to_socket_addrs().ok().and_then(|mut i| i.next()) else {
        return String::new();
    };
    let bind = if a.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    std::net::UdpSocket::bind(bind)
        .and_then(|u| u.connect(a).and_then(|_| u.local_addr()))
        .map(|l| l.ip().to_string())
        .unwrap_or_default()
}

/// Параметры зачисления: адрес контура хаба, код, отпечаток ЦС, порт агента, перевод работающего узла.
pub struct EnrollParams {
    pub shield: String,
    pub code: String,
    pub ca_pin: String,
    pub agent_port: u16,
    pub migrate: bool,
}

/// `enroll_node` + `shield.enroll_client` + `enroll_complete`: сверить ЦС хаба с отпечатком из команды
/// установки, предъявить код, сохранить личность и сертификат, подтвердить их хабу новым сертификатом.
pub fn enroll_node(params: &EnrollParams, data_dir: &Path, hw: Value) -> Result<Value, HubError> {
    let bad = |code: &str, m: &str| HubError { code: code.into(), message: m.into(), status: 0 };
    let url = params.shield.trim_end_matches('/').to_string();
    let host_port = url.strip_prefix("https://").map(|r| r.split('/').next().unwrap_or("").to_string());
    let Some(hp) = host_port.filter(|h| !h.is_empty()) else {
        return Err(bad("bad_params", "нужен адрес контура хаба вида https://<хаб>:8767"));
    };
    let (host, port) = match hp.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => (h.trim_matches(['[', ']']).to_string(), p.parse().unwrap_or(8767)),
        _ => (hp.clone(), 8767),
    };
    let pin = bf_proto::shield::normalise_pin(&params.ca_pin).unwrap_or_default();
    if pin.len() != 64 {
        return Err(bad("ca_pin_required", "нужен полный отпечаток ЦС хаба (64 знака) из команды установки"));
    }
    // fetch_info: без проверки канала — ответу не верят, пока отпечаток не сверен
    let unverified = sh::client_config(None, None).map_err(|e| bad("unreachable", &e))?;
    let (st, body) = sh::request(unverified, false, "GET", &format!("{url}/shield/info"), &[], b"", Duration::from_secs(10))
        .map_err(|e| HubError { code: "unreachable".into(), message: format!("контур хаба {url} недоступен: {}", e.message), status: 0 })?;
    let info: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
    let ca_pem = info["ca_pem"].as_str().unwrap_or("").to_string();
    if st != 200 || !ca_pem.starts_with("-----BEGIN CERTIFICATE-----") {
        return Err(bad("unreachable", "хаб не отдал сертификат ЦС (защищённый контур выключен?)"));
    }
    let got = bf_proto::shield::cert_pin_pem(&ca_pem).unwrap_or_default();
    if !bf_proto::shield::pin_matches(&params.ca_pin, &got) {
        return Err(bad("mitm_suspected", "отпечаток ЦС хаба не совпал с командой установки — подключение небезопасно, сообщите владельцу"));
    }
    let payload = json!({"code": params.code, "hostname": super::guard::hostname(),
        "platform": format!("{}-{}", if cfg!(windows) { "windows" } else { std::env::consts::OS }, if cfg!(target_arch = "x86_64") { "amd64" } else { std::env::consts::ARCH }),
        "ts_ip": own_address_towards(&host, port), "device_fp": device_fingerprint(&pin), "hw": hw,
        "agent_port": params.agent_port, "mux": true, "migrate": params.migrate, "llm": super::llm::detect(&[]),
        "agent_version": super::VERSION, "py": {"version": "", "tls13": true}, "agent": "bf-agent"});
    let claim_cfg = sh::client_config(Some(&ca_pem), None).map_err(|e| bad("unreachable", &e))?;
    let data = sh::post_json(claim_cfg, &format!("{url}/api/enroll/claim"), &serde_json::to_vec(&payload).unwrap(), &[], Duration::from_secs(30))?;
    if bf_proto::shield::cert_pin_pem(data["ca_pem"].as_str().unwrap_or("")).as_deref() != Some(got.as_str())
        || data["cert_pem"].as_str().unwrap_or("").is_empty()
        || data["key_pem_enc"].as_str().unwrap_or("").is_empty()
    {
        return Err(bad("bad_reply", "хаб прислал неполный ответ или другой ЦС, чем проверенный"));
    }
    let node_id = data["node_id"].as_str().unwrap_or("").to_string();
    let c = data["creds"].clone();
    std::fs::create_dir_all(data_dir).map_err(|e| bad("io", &e.to_string()))?;
    let files = ShieldFiles::new(data_dir);
    let creds_file = data_dir.join(creds::CREDS_FILE_NAME);
    let r = (|| -> Result<&'static str, HubError> {
        let bundle = json!({"ca_pem": data["ca_pem"], "cert_pem": data["cert_pem"], "key_pem": data["key_pem_enc"],
                            "key_pass": data["key_pass"], "identity": data["identity"], "node_port": params.agent_port});
        files.save(&bundle, &url, &creds::restrict).map_err(|e| bad("io", &e))?;
        let protection = creds::save(&creds_file, &c, Some(&creds::restrict)).map_err(|e| bad("io", &e))?;
        if let Some(n) = data["release_pub"]["n"].as_str().filter(|n| !n.is_empty()) {
            let _ = std::fs::write(data_dir.join("release_pub.json"), serde_json::to_vec(&json!({"n": n, "e": 65537})).unwrap());
            let _ = std::fs::write(data_dir.join("release_seq"), super::py_int(&data["release_seq"]).unwrap_or(0).to_string());
        }
        let me = Creds::from_value(&c).map_err(|e| bad("bad_reply", &e))?;
        let body = json!({"node_id": node_id, "code_id": data["code_id"], "kver": c["kver"], "probe": data["probe"]});
        let raw = serde_json::to_vec(&body).unwrap();
        let headers = n2h_headers(&me, "/api/enroll/complete", &raw);
        let cfg = sh::node_client(&files).map_err(|e| bad("io", &e))?;
        sh::post_json(cfg, &format!("{url}/api/enroll/complete"), &raw, &headers, Duration::from_secs(30))?;
        Ok(protection)
    })();
    match r {
        Ok(protection) => Ok(json!({"node_id": node_id, "creds_file": creds_file.to_string_lossy(), "trust": data.get("trust"),
                                    "profile": data.get("profile"), "creds_protection": protection})),
        Err(e) => {
            let _ = std::fs::remove_file(&creds_file);
            files.clear();
            Err(e)
        }
    }
}

/// `node_agent.py enroll`: параметры — одной строкой JSON (stdin), личность и контур — в `data_dir`.
/// Узел потом запускается `bf-agent --hub` без секретов: всё найдёт в этой папке.
pub fn enroll_cli(params: &Value, data_dir: &Path) -> Result<Value, HubError> {
    let s = |k: &str| super::py_str(params.get(k).unwrap_or(&Value::Null));
    let p = EnrollParams {
        shield: s("shield"),
        code: s("code"),
        ca_pin: s("ca_pin"),
        agent_port: params.get("agent_port").and_then(Value::as_u64).and_then(|v| u16::try_from(v).ok()).unwrap_or(8766),
        migrate: params.get("migrate").is_some_and(super::truthy),
    };
    let (ram, cpu) = match sysinfo::System::new() {
        Ok(mut sy) => {
            sy.refresh_memory();
            sy.refresh_cpu_all();
            let name = sy.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default();
            (super::info::ram(&sy), json!({"name": name, "cores": sy.cpus().len()}))
        }
        Err(_) => (json!({}), json!({})),
    };
    let host = super::sys::RealNodeHost::default();
    let hw = json!({"cpu": cpu, "ram": ram, "gpus": super::info::gpus_with(&host)});
    enroll_node(&p, data_dir, hw)
}

fn hw(node: &HubNode) -> Value {
    let t = super::info::telemetry(node);
    json!({"cpu": t["cpu"], "ram": t["ram"], "gpus": t["gpus"]})
}

/// `enroll_v2`: перевод работающего узла на свои ключи командой хаба; затем перезапуск bf-agent.
pub fn enroll_v2(node: &Arc<HubNode>, args: &Value, _peer: Option<std::net::IpAddr>) -> Value {
    if let Some(c) = node.creds() {
        return json!({"ok": true, "output": {"node_id": c.node_id, "already": true}});
    }
    let s = |k: &str| super::py_str(args.get(k).unwrap_or(&Value::Null));
    let p = EnrollParams { shield: s("shield"), code: s("code"), ca_pin: s("ca_pin"), agent_port: node.port(), migrate: true };
    match enroll_node(&p, &node.cfg.dir, hw(node)) {
        Ok(res) => {
            let n = node.clone();
            std::thread::spawn(move || restart_self(&n));
            json!({"ok": true, "output": {"node_id": res["node_id"], "restart": "агент перезапускается с личностью узла и одним портом"}})
        }
        Err(e) => json!({"ok": false, "error": format!("зачисление не выполнено [{}]: {}", e.code, e.message.chars().take(400).collect::<String>())}),
    }
}

/// Перезапуск bf-agent той же командой (новая копия найдёт личность и контур в папке сама).
pub fn restart_self(node: &HubNode) {
    std::thread::sleep(Duration::from_secs(1));
    node.audit("hub-node перезапуск агента");
    // секрет из окружения агент убрал у себя (H8: дочерние процессы его не наследуют) — новой копии его надо вернуть
    let secret = node.secret();
    let env: Vec<(String, String)> = if node.cfg.secret_from_env && !secret.is_empty() {
        vec![("BLACKFOX_SECRET".into(), secret)]
    } else {
        vec![]
    };
    if node.host.restart_self(&node.cfg.exe, &node.cfg.args, &env).is_ok() {
        node.host.exit(0);
    }
}

/// Сертификат пора продлевать: прошло больше 2/3 срока (истёкший сам не продлевается).
pub fn renew_due(cert: &Path, now: f64) -> bool {
    let Some(der) = std::fs::read_to_string(cert).ok().and_then(|p| sh::pem_certs(&p).ok()).and_then(|c| c.into_iter().next()) else {
        return false;
    };
    let Some((start, end)) = sh::cert_times(der.as_ref()) else {
        return false;
    };
    let (start, end) = (start as f64, end as f64);
    start + (end - start) * RENEW_AFTER <= now && now < end
}

pub(super) fn shield_files(node: &HubNode) -> Option<ShieldFiles> {
    let sd = node.shield_dir.read().unwrap().clone()?;
    Some(ShieldFiles::new(&sd))
}

/// `renew_cert`: новая пара по контуру со старым сертификатом, подтверждение — уже новым.
pub fn renew_cert(node: &HubNode) -> Result<bool, String> {
    let (Some(c), Some(files)) = (node.creds(), shield_files(node)) else { return Ok(false) };
    let hub = files.hub_url();
    if !files.present() || hub.is_empty() {
        return Ok(false);
    }
    let call = |path: &str, extra: Value| -> Result<Value, String> {
        let mut body = json!({"node_id": c.node_id, "kver": c.kver, "time": bf_proto::unix_now() as i64});
        if let (Some(b), Some(e)) = (body.as_object_mut(), extra.as_object()) {
            b.extend(e.clone());
        }
        let raw = serde_json::to_vec(&body).unwrap();
        let cfg = sh::node_client(&files)?;
        sh::post_json(cfg, &format!("{hub}{path}"), &raw, &n2h_headers(&c, path, &raw), Duration::from_secs(30)).map_err(|e| e.message)
    };
    let data = call("/api/node/renew", json!({}))?;
    if data["cert_pem"].as_str().unwrap_or("").is_empty() || data["key_pem_enc"].as_str().unwrap_or("").is_empty() {
        return Ok(false);
    }
    let meta = files.meta();
    let ca = std::fs::read_to_string(files.ca()).map_err(|e| e.to_string())?;
    files.save(&json!({"ca_pem": ca, "cert_pem": data["cert_pem"], "key_pem": data["key_pem_enc"], "key_pass": data["key_pass"],
                       "identity": meta["identity"], "node_port": meta["node_port"]}), &hub, &creds::restrict)?;
    if let Some(prev) = meta["hub_url_prev"].as_str() {
        files.set_hub_url(&hub, Some(prev))?; // прежний адрес нужен, чтобы вернуться из домашней сети
    }
    *node.shield.write().unwrap() = Some(sh::server_config(&files)?);
    call("/api/node/renew/confirm", json!({"sha256": data["sha256"]}))?;
    println!("[*] сертификат узла продлён");
    Ok(true)
}

/// `hello_once`: «я жив», найденные LLM-серверы, версия агента; в ответе — состояние kill-switch.
pub fn hello_once(node: &HubNode) -> Result<Option<Value>, String> {
    let Some(files) = shield_files(node) else { return Ok(None) };
    hello_to(node, &files.hub_url(), Duration::from_secs(20))
}

/// hello по указанному адресу контура хаба (им же проверяется новый адрес до его записи).
pub(super) fn hello_to(node: &HubNode, hub: &str, timeout: Duration) -> Result<Option<Value>, String> {
    let (Some(c), Some(files)) = (node.creds(), shield_files(node)) else { return Ok(None) };
    if !files.present() || hub.is_empty() {
        return Ok(None);
    }
    let owners: Vec<(u16, String)> = super::engines::llm_port_owners(node).into_iter().collect();
    let llm = super::llm::detect(&owners);
    {
        let mut ports = node.llm_ports.lock().unwrap();
        for i in &llm {
            if let Some(p) = i["port"].as_u64() {
                ports.insert(p as u16);
            }
        }
    }
    let h = node.halt.lock().unwrap().clone();
    let body = json!({"node_id": c.node_id, "kver": c.kver, "agent_version": super::VERSION, "build": node.build, "llm": llm,
                      "halt": {"active": h.active, "by": h.by}, "time": bf_proto::unix_now() as i64, "agent": "bf-agent"});
    let raw = serde_json::to_vec(&body).unwrap();
    let cfg = sh::node_client(&files)?;
    let res = sh::post_json(cfg, &format!("{hub}/api/node/hello"), &raw, &n2h_headers(&c, "/api/node/hello", &raw), timeout)
        .map_err(|e| e.message)?;
    if let Some(want) = res.get("halt").and_then(Value::as_bool) {
        let mut h = node.halt.lock().unwrap();
        if want != h.active && (want || h.by == "hub" || h.by == "agent") {
            h.set(want, "hub", &super::py_str(res.get("halt_reason").unwrap_or(&Value::Null)));
        }
    }
    Ok(Some(res))
}

/// `hello_loop`: раз в минуту или сразу после смены движка.
pub fn start_hello(node: &Arc<HubNode>) {
    let w = Arc::downgrade(node);
    std::thread::Builder::new()
        .name("hub-hello".into())
        .spawn(move || loop {
            let Some(n) = w.upgrade() else { return };
            if n.stopped() || n.revoked.load(Ordering::SeqCst) {
                return;
            }
            if let Err(e) = hello_once(&n) {
                eprintln!("[~] hello: хаб не ответил ({})", e.chars().take(120).collect::<String>());
            }
            if let Some(f) = shield_files(&n)
                && renew_due(&f.crt(), bf_proto::unix_now())
                && let Err(e) = renew_cert(&n)
            {
                eprintln!("[~] продление сертификата не удалось ({})", e.chars().take(120).collect::<String>());
            }
            let (lock, cv) = (&n.hello_now.0, &n.hello_now.1);
            let mut g = lock.lock().unwrap();
            if !*g {
                g = cv.wait_timeout(g, Duration::from_secs(HELLO_EVERY_S)).unwrap().0;
            }
            *g = false;
        })
        .expect("поток hello");
}
