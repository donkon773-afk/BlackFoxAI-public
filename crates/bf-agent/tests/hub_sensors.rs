//! Датчики узла по HTTP: `/sensors`, `/telemetry` и `/sysinfo` отдают последний снимок фонового опроса; один опрос на
//! узел; без фоновой телеметрии (все остальные тесты с `FakeNodeHost`) опрос не идёт. WMI и nvidia-smi подставные,
//! счётчики PDH — этого ПК, только чтение.
#![cfg(windows)]

mod common;

use std::time::{Duration, Instant};

use bf_agent::hubnode::{Config, FakeNodeHost, HubNode, sensors};
use common::*;
use serde_json::{Value, json};

fn host() -> FakeNodeHost {
    let h = FakeNodeHost::new();
    let wmi = json!({"cpu_name": "Тестовый процессор", "cpu_base_mhz": 3000, "cpu_cores": 6, "cpu_threads": 12,
                     "ram": [{"gb": 16, "speed": 3600, "configured": 3200, "part": "TEST "}]});
    h.reply("powershell", 0, &wmi.to_string());
    h.reply("nvidia-smi", 0, "0, Test GPU, 47, [N/A], 1807, 1822, 7300, 1620, 88.44, 170.00, 41, 63, 22, 6144, 12288, P2\n");
    h
}

fn count(h: &FakeNodeHost, program: &str) -> usize {
    h.ran().iter().filter(|a| a[0] == program).count()
}

fn wait(what: &str, mut ready: impl FnMut() -> Option<Value>) -> Value {
    let t = Instant::now();
    loop {
        if let Some(v) = ready() {
            return v;
        }
        assert!(t.elapsed() < Duration::from_secs(20), "{what}: не дождались");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn sensors_and_telemetry_share_one_background_poll() {
    let a = agent_with(SECRET, |c| { c.telemetry = true; c.sensors = true; }, host());
    let s = wait("/sensors", || Some(get(&a, "/sensors", Sign::None).json()).filter(|s| s["source"] == "windows"));
    assert_eq!((&s["cpu"]["name"], &s["cpu"]["cores"], &s["available"]), (&json!("Тестовый процессор"), &json!(6), &json!(true)));
    assert!(s["cpu"]["effective_mhz"].as_i64().unwrap() > 0, "{s}");
    assert_eq!((&s["ram"]["speed_mhz"], &s["ram"]["rated_mhz"]), (&json!(3200.0), &json!(3600.0)));
    assert_eq!((&s["gpus"][0]["power_w"], &s["power"]["gpu_w"]), (&json!(88.4), &json!(88.4)));

    let t = wait("/telemetry", || Some(get(&a, "/telemetry", Sign::None).json()).filter(|t| t["disk_io"].is_object() && t["sensors"]["source"] == "windows"));
    assert!(t["disk_io"]["read_mb_s"].is_number() && t["disk_io"]["write_mb_s"].is_number(), "{t}");
    assert_eq!(t["sensors"]["cpu"]["name"], "Тестовый процессор");
    // сводка по видеокартам — прежний вид, из того же замера
    assert_eq!(t["gpus"], json!([{"index": 0, "name": "Test GPU", "util_percent": 63, "mem_used_mb": 6144, "mem_total_mb": 12288,
        "mem_percent": 50.0, "temp_c": 47, "power_w": 88.4, "clock_mhz": 1822, "fan_percent": 41}]));
    assert_eq!(get(&a, "/sysinfo?light=1", Sign::V1(SECRET)).json()["sensors"]["source"], "windows");

    assert!(!sensors::start(&a.node), "второй опрос на том же узле не запускается");
    assert_eq!(count(&a.host, "powershell"), 1);
}

#[test]
fn no_background_poll_unless_asked() {
    let a = agent_with(SECRET, |_| {}, host());
    let s = get(&a, "/sensors", Sign::None).json();
    assert_eq!((&s["source"], &s["gpus"][0]["name"]), (&json!("nvml"), &json!("Test GPU")));
    assert_eq!(get(&a, "/telemetry", Sign::None).json()["disk_io"], Value::Null);
    assert!(!sensors::start(&a.node), "Config::sensors = false (BLACKFOX_NO_SENSORS)");
    assert_eq!(count(&a.host, "powershell"), 0);
}

/// Узел машины хаба (`local`) сам опрос не начинает: его включает хаб вызовом `start_telemetry`.
#[test]
fn local_node_polls_once_when_hub_starts_telemetry() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::test(dir.path(), "");
    cfg.telemetry = true;
    cfg.sensors = true;
    let h = std::sync::Arc::new(host());
    let n = HubNode::local(cfg, h.clone()).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(h.ran().is_empty(), "{:?}", h.ran());
    bf_agent::hubnode::info::start_telemetry(&n);
    assert!(!sensors::start(&n));
    let t = wait("замер", || Some(bf_agent::hubnode::info::telemetry(&n)).filter(|t| t["sensors"]["source"] == "windows"));
    assert_eq!(t["sensors"]["cpu"]["cores"], 6);
    assert_eq!(count(&h, "powershell"), 1);
    // узел отпущен — поток опроса его не держит и завершается
    let weak = std::sync::Arc::downgrade(&n);
    drop(n);
    wait("остановка", || weak.upgrade().is_none().then_some(Value::Null));
}
