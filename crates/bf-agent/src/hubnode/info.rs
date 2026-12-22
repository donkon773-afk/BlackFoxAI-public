//! Телеметрия и сведения о машине для хаба: `Telemetry`, `sample_ram`, `nvidia_gpus`, `sysinfo`,
//! `tailscale_status`, `disks`, `local_ips`, `default_gateway`, `wifi_ssid`, `public_ip`, `lms_*`,
//! `llama_processes`, `models_dir_listing` (node_agent.py стр. ~222–520, ~1514–1860).
//!
//! Ключи ответов — те же, что читает хаб (`cpu.percent/name/cores`, `ram.percent/used_gb/total_gb`,
//! `gpus[].util_percent/mem_*`, `version`, `build`). Глубокие датчики и нагрузка дисков — модуль `sensors`
//! (только Windows; на других системах `/sensors` отвечает `available: false`).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::{HubNode, sensors};

pub(super) fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn platform() -> String {
    let os = if cfg!(windows) { "Windows" } else if cfg!(target_os = "macos") { "Darwin" } else { "Linux" };
    format!(
        "{os} {} ({})",
        sysinfo::System::os_version().unwrap_or_default(),
        if cfg!(target_arch = "x86_64") { "AMD64" } else { std::env::consts::ARCH }
    )
}

/// `sample_ram`.
pub fn ram(s: &sysinfo::System) -> Value {
    let total = s.total_memory() as f64;
    let used = total - s.available_memory() as f64;
    let gb = 1024f64.powi(3);
    let st = s.total_swap() as f64;
    json!({"percent": ((used / total.max(1.0)) * 100.0) as i64, "used_gb": r1(used / gb), "total_gb": r1(total / gb),
           "swap": {"percent": if st > 0.0 { ((s.used_swap() as f64 / st) * 100.0) as i64 } else { 0 },
                    "used_gb": r1(s.used_swap() as f64 / gb), "total_gb": r1(st / gb)}})
}

/// `nvidia_gpus` по nvidia-smi.
pub fn gpus(node: &HubNode) -> Value {
    gpus_with(&*node.host)
}

/// Видеокарты NVIDIA через `nvidia-smi` (`sample_gpus`).
pub fn gpus_with(host: &dyn super::sys::NodeHost) -> Value {
    let argv: Vec<String> = [
        "nvidia-smi",
        "--query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,clocks.sm,fan.speed",
        "--format=csv,noheader,nounits",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let o = host.run(&argv, Duration::from_secs(3), None, None, None);
    if o.code != 0 {
        return json!([]);
    }
    let num = |v: &str| v.trim().parse::<f64>().unwrap_or(0.0);
    let mut out = vec![];
    for line in o.out().trim().lines() {
        let p: Vec<&str> = line.split(',').map(str::trim).collect();
        if p.len() < 7 {
            continue;
        }
        let (used, total) = (num(p[3]) as i64, num(p[4]) as i64);
        out.push(json!({"index": num(p[0]) as i64, "name": p[1], "util_percent": num(p[2]) as i64,
            "mem_used_mb": used, "mem_total_mb": total, "mem_percent": r1(used as f64 / total.max(1) as f64 * 100.0),
            "temp_c": num(p[5]) as i64, "power_w": r1(num(p[6])),
            "clock_mhz": p.get(7).map_or(0, |v| num(v) as i64), "fan_percent": p.get(8).map_or(0, |v| num(v) as i64)}));
    }
    Value::Array(out)
}

/// `nvidia_gpus` из полного набора датчиков: одного `nvidia-smi` на замер хватает и сводке, и датчикам.
fn gpus_brief(detailed: &[Value]) -> Value {
    let n = |g: &Value, k: &str| g[k].as_f64().unwrap_or(0.0);
    detailed
        .iter()
        .map(|g| {
            let i = |k: &str| n(g, k) as i64;
            json!({"index": g["index"], "name": g["name"], "util_percent": i("util_percent"), "mem_used_mb": i("mem_used_mb"),
                   "mem_total_mb": i("mem_total_mb"), "mem_percent": n(g, "mem_percent"), "temp_c": i("temp_c"),
                   "power_w": n(g, "power_w"), "clock_mhz": i("core_clock_mhz"), "fan_percent": i("fan_percent")})
        })
        .collect()
}

/// Один замер (`Telemetry.sample_once`). `disk_io` — нагрузка дисков между замерами, null — сравнивать не с чем.
pub fn sample(node: &HubNode, s: &mut sysinfo::System, disk_io: Value) -> Value {
    s.refresh_cpu_usage();
    s.refresh_memory();
    let cpu = json!({"percent": s.global_cpu_usage().round() as i64,
                     "name": s.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
                     "cores": s.cpus().len()});
    let (_, detailed) = node.sensors.gpus(&*node.host, Duration::ZERO);
    // старый драйвер может не знать части полей полного запроса — тогда короткий
    let gpus = if detailed.is_empty() { gpus(node) } else { gpus_brief(&detailed) };
    json!({"version": super::VERSION, "build": node.build, "hostname": super::guard::hostname(), "platform": platform(),
           "agent": "bf-agent", "agent_version": crate::VERSION,
           "cpu": cpu, "ram": ram(s), "gpus": gpus, "disk_io": disk_io, "sensors": deep(node), "sdr": [],
           "ts": bf_proto::unix_now()})
}

/// Последний снимок датчиков для `/telemetry` и `/sysinfo`.
fn deep(node: &HubNode) -> Value {
    if cfg!(windows) { node.sensors.get(&*node.host) } else { json!({}) }
}

/// Фоновый сборщик: замер раз в 1,5 с; вместе с ним — опрос датчиков.
pub fn start_telemetry(node: &Arc<HubNode>) {
    sensors::start(node);
    let w = Arc::downgrade(node);
    std::thread::Builder::new()
        .name("hub-telemetry".into())
        .spawn(move || {
            let Ok(mut s) = sysinfo::System::new() else { return };
            s.refresh_cpu_all();
            let mut disk = sensors::DiskIo::default();
            loop {
                std::thread::sleep(Duration::from_millis(1500));
                let Some(node) = w.upgrade() else { return };
                if node.stopped() {
                    return;
                }
                let d = sample(&node, &mut s, disk.sample());
                *node.telemetry.lock().unwrap() = d;
            }
        })
        .expect("поток телеметрии");
}

/// `telemetry.get()`: последний замер; без фонового сборщика — замер на месте.
pub fn telemetry(node: &HubNode) -> Value {
    let cur = node.telemetry.lock().unwrap().clone();
    if cur.as_object().is_some_and(|o| !o.is_empty()) {
        return cur;
    }
    match sysinfo::System::new() {
        Ok(mut s) => {
            s.refresh_cpu_all();
            sample(node, &mut s, Value::Null)
        }
        Err(e) => json!({"version": super::VERSION, "hostname": super::guard::hostname(), "error": e.to_string()}),
    }
}

/// `/sensors`.
pub fn sensors(node: &HubNode) -> Value {
    if cfg!(windows) {
        return node.sensors.get(&*node.host);
    }
    json!({"available": false, "error": "глубокие датчики в bf-agent есть только для Windows", "gpus": gpus(node)})
}

fn tailscale_cmd(node: &HubNode) -> Option<String> {
    if let Some(p) = node.host.which("tailscale") {
        return Some(p.to_string_lossy().into_owned());
    }
    let p = r"C:\Program Files\Tailscale\tailscale.exe";
    std::path::Path::new(p).is_file().then(|| p.to_string())
}

/// `tailscale_status`.
pub fn tailscale(node: &HubNode) -> Value {
    if let Some(v) = node.ts_override.lock().unwrap().clone() {
        return v;
    }
    let Some(cmd) = tailscale_cmd(node) else {
        return json!({"available": false});
    };
    let o = node.host.run(&[cmd, "status".into(), "--json".into()], Duration::from_secs(8), None, None, None);
    if o.code != 0 {
        let e = o.err();
        return json!({"available": true, "error": if e.trim().is_empty() { o.out().trim().to_string() } else { e.trim().to_string() }});
    }
    let d: Value = match serde_json::from_str(&o.out()) {
        Ok(d) => d,
        Err(e) => return json!({"available": true, "error": e.to_string()}),
    };
    let peer = |p: &Value| {
        json!({"hostname": p.get("HostName"), "dns_name": p.get("DNSName").and_then(Value::as_str).unwrap_or("").trim_end_matches('.'),
               "os": p.get("OS"), "ips": p.get("TailscaleIPs").cloned().unwrap_or(json!([])), "online": p.get("Online"),
               "relay": p.get("Relay"), "last_seen": p.get("LastSeen"), "cur_addr": p.get("CurAddr"),
               "exit_node": p.get("ExitNode"), "rx_bytes": p.get("RxBytes"), "tx_bytes": p.get("TxBytes")})
    };
    let peers: Vec<Value> = d
        .get("Peer")
        .and_then(Value::as_object)
        .map(|m| m.values().map(peer).collect())
        .unwrap_or_default();
    json!({"available": true, "self": peer(d.get("Self").unwrap_or(&json!({}))), "magic_dns": d.get("MagicDNSSuffix"),
           "peers": peers, "backend_state": d.get("BackendState")})
}

pub fn tailscale_cached(node: &HubNode) -> Value {
    node.cached("ts", Duration::from_secs(20), || tailscale(node))
}

/// `disks`.
pub fn disks(node: &HubNode) -> Value {
    let Ok(list) = sysinfo::Disks::new_with_refreshed_list() else {
        return json!([]);
    };
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    let gb = 1024f64.powi(3);
    let models = node.models_dir().to_path_buf();
    let mut ds: Vec<_> = list.iter().collect();
    // каталог моделей — первым, как в Python
    ds.sort_by_key(|d| !models.starts_with(d.mount_point()));
    for d in ds {
        let (t, f) = (d.total_space(), d.available_space());
        if t == 0 || !seen.insert((t, f)) {
            continue;
        }
        out.push(json!({"path": d.mount_point().to_string_lossy(), "total_gb": r1(t as f64 / gb), "free_gb": r1(f as f64 / gb),
                        "used_percent": r1((t - f) as f64 / t.max(1) as f64 * 100.0)}));
    }
    Value::Array(out)
}

fn local_ips() -> Value {
    let Ok(nets) = sysinfo::Networks::new_with_refreshed_list() else {
        return json!([]);
    };
    let mut ips: Vec<String> = nets
        .values()
        .flat_map(|n| n.ip_networks().iter().map(|i| i.addr))
        .filter(|a| a.is_ipv4() && !a.is_loopback())
        .map(|a| a.to_string())
        .collect();
    ips.sort();
    ips.dedup();
    json!(ips)
}

fn default_gateway(node: &HubNode) -> String {
    let o = node.host.run(&["ipconfig".to_string()], Duration::from_secs(5), None, None, None);
    let text = o.out();
    let re = regex::Regex::new(r"(?:Default Gateway|Основной шлюз)[^:\n]{0,100}:\s*([\d.]+)").unwrap();
    re.captures(&text).map(|c| c[1].to_string()).unwrap_or_default()
}

fn wifi_ssid(node: &HubNode) -> String {
    let argv: Vec<String> = ["netsh", "wlan", "show", "interfaces"].iter().map(|s| s.to_string()).collect();
    let o = node.host.run(&argv, Duration::from_secs(5), None, None, None);
    let re = regex::Regex::new(r"(?m)^\s*SSID\s*:\s*(.+)$").unwrap();
    re.captures(&o.out()).map(|c| c[1].trim().to_string()).unwrap_or_default()
}

fn public_ip(node: &HubNode) -> String {
    if !node.cfg.public_ip {
        return String::new();
    }
    for url in ["https://api.ipify.org", "https://ifconfig.me/ip", "https://icanhazip.com"] {
        if let Ok(body) = super::downloads::http_get_text(url, Duration::from_secs(5))
            && regex::Regex::new(r"^\d+\.\d+\.\d+\.\d+$").unwrap().is_match(body.trim())
        {
            return body.trim().to_string();
        }
    }
    String::new()
}

fn uptime() -> u64 {
    sysinfo::System::uptime().unwrap_or(0)
}

/// `/sysinfo`.
pub fn sysinfo(node: &HubNode, light: bool) -> Value {
    node.sensors.viewed();
    let tel = telemetry(node);
    let mut s = sysinfo::System::new().ok();
    if let Some(s) = s.as_mut() {
        s.refresh_memory();
    }
    let cpu_name = tel["cpu"]["name"].clone();
    let mut info = json!({
        "version": super::VERSION, "hostname": super::guard::hostname(), "platform": platform(),
        "os_detail": sysinfo::System::long_os_version().unwrap_or_default(),
        "user": std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default(),
        "python": "", "agent": "bf-agent", "agent_version": crate::VERSION,
        "cpu": {"name": cpu_name, "cores": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)},
        "ram": if super::truthy(&tel["ram"]) { tel["ram"].clone() } else { s.as_ref().map(ram).unwrap_or(json!({})) },
        "gpus": if super::truthy(&tel["gpus"]) { tel["gpus"].clone() } else { gpus(node) },
        "uptime_s": uptime(), "ts": bf_proto::unix_now(), "sensors": deep(node), "sdr": [],
    });
    info["network"] = json!({
        "local_ips": node.cached("local_ips", Duration::from_secs(60), local_ips),
        "gateway": node.cached("gateway", Duration::from_secs(120), || json!(default_gateway(node))),
        "wifi_ssid": node.cached("wifi", Duration::from_secs(60), || json!(wifi_ssid(node))),
        "public_ip": node.cached("public_ip", Duration::from_secs(600), || json!(public_ip(node))),
        "tailscale": tailscale_cached(node),
    });
    if light {
        return info;
    }
    info["disks"] = node.cached("disks", Duration::from_secs(60), || disks(node));
    let md = node.models_dir();
    let mut lms = json!({"path": super::engines::lms_path(node).map(|p| p.to_string_lossy().into_owned()),
                         "models_dir": md.to_string_lossy(), "models_dir_exists": md.exists()});
    let ls = node.cached("lms_ls", Duration::from_secs(30), || {
        let (v, e) = super::engines::lms_json(node, &["ls"], 40);
        json!([v, e])
    });
    lms["models"] = if ls[0].is_array() { ls[0].clone() } else { json!([]) };
    lms["error"] = ls[1].clone();
    let ps = node.cached("lms_ps", Duration::from_secs(5), || {
        let (v, e) = super::engines::lms_json(node, &["ps"], 20);
        json!([v, e])
    });
    lms["loaded"] = if ps[0].is_array() { ps[0].clone() } else { json!([]) };
    info["lms"] = lms;
    info["processes"] = node.cached("procs", Duration::from_secs(10), || super::engines::llama_processes(node));
    info["downloads"] = json!(node.downloads.list());
    info
}
