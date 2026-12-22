//! Перенос `tests/test_agent_failclosed.py` и `tests/test_agent_no_cors.py` (H9, H2): без секрета узел ничего
//! не исполняет; подпись обязательна, чужая и повторная — отказ; нет CORS; Host проверяется (DNS-rebinding).
mod common;
use common::*;
use serde_json::json;

#[test]
fn exec_without_secret_is_not_enrolled() {
    let a = bare();
    for (action, args) in [("shell", json!({"command": "echo x"})), ("disk_usage", json!({})), ("lms_load", json!({"model": "x"})),
        ("delete_model", json!({"path": "a.gguf"})), ("download", json!({"source": "url:https://example.com/m.gguf"})),
        ("self_update", json!({"url": "http://x/y", "sha256": "0".repeat(64)})), ("llama_server_start", json!({"model_path": "m.gguf"})),
        ("gui_click", json!({"x": 1, "y": 1}))] {
        let (st, r) = exec(&a, action, args, Sign::None);
        assert_eq!((st, r["error"].as_str()), (403, Some("not_enrolled")), "{action} {r}");
    }
    assert!(a.host.calls().is_empty(), "ничего не исполнено");
}

#[test]
fn other_posts_without_secret_are_not_enrolled() {
    let a = bare();
    for (path, body) in [("/download", br#"{"source": "url:https://example.com/m.gguf"}"#.to_vec()),
                         ("/download/cancel", br#"{"id": "x"}"#.to_vec()), ("/upload", vec![0u8; 1000])] {
        let r = Req::new("POST", path).body(body).send(&a);
        assert_eq!((r.status, r.json()["error"].clone()), (403, json!("not_enrolled")), "{path}");
        assert_eq!(r.header("Connection"), Some("close"));
    }
    assert!(a.node.downloads.list().is_empty());
}

#[test]
fn token_alone_does_not_enroll() {
    let a = agent_with("", |c| c.token = "tok".into(), bf_agent::hubnode::FakeNodeHost::new());
    let r = Req::new("POST", "/exec").json(&json!({"action": "disk_usage", "args": {}})).header("X-BF-Token", "tok").send(&a);
    assert_eq!((r.status, r.json()["error"].clone()), (403, json!("not_enrolled")));
}

#[test]
fn reads_without_secret_kept() {
    let a = bare();
    for path in ["/telemetry", "/health", "/sysinfo?light=1", "/downloads", "/actions"] {
        assert_eq!(get(&a, path, Sign::None).status, 200, "{path}");
    }
    let r = get(&a, "/health", Sign::None).json();
    assert_eq!((r["ok"].clone(), r["enrolled"].clone(), r["version"].clone()), (json!(true), json!(false), json!("2.4")));
}

#[test]
fn with_secret_unsigned_wrong_and_replayed_rejected() {
    let a = agent();
    let (st, r) = exec(&a, "disk_usage", json!({}), Sign::None);
    assert_eq!((st, r["reason"].as_str()), (403, Some("нет подписи")));
    let (st, r) = exec(&a, "disk_usage", json!({}), Sign::V1("not-the-secret"));
    assert!(st == 403 && r["reason"].as_str().unwrap().contains("подпись"), "{r}");
    let body = serde_json::to_vec(&json!({"action": "disk_usage", "args": {}})).unwrap();
    let h = sign_headers(Sign::V1(SECRET), "POST", "/exec", &body);
    let mut req = Req::new("POST", "/exec").body(body.clone());
    req.headers = h.clone();
    let r = req.send(&a);
    assert!(r.status == 200 && r.json()["ok"] == true, "{}", r.json());
    let r = req.send(&a);
    assert!(r.status == 403 && r.json()["reason"].as_str().unwrap().contains("повтор"), "{}", r.json());
    let mut stale = h.clone();
    for (k, v) in stale.iter_mut() {
        if k == "X-BF-Ts" {
            *v = (v.parse::<i64>().unwrap() - 3600).to_string();
        }
        if k == "X-BF-Nonce" {
            *v = "fresh-nonce-123".into();
        }
    }
    req.headers = stale;
    let r = req.send(&a);
    assert!(r.status == 403 && r.json()["reason"].as_str().unwrap().contains("устарела"), "{}", r.json());
}

#[test]
fn insecure_test_flag_only_on_loopback() {
    let a = agent_with("", |c| c.insecure_test = true, bf_agent::hubnode::FakeNodeHost::new());
    let (st, r) = exec(&a, "disk_usage", json!({}), Sign::None);
    assert!(st == 200 && r["ok"] == true, "{r}");
    let r = Req::new("POST", "/exec").json(&json!({"action": "disk_usage"})).header("Origin", "https://evil.example").send(&a);
    assert_eq!(r.status, 403);
    // не на loopback — флаг не действует
    let b = agent_with("", |c| { c.insecure_test = true; c.bind = "0.0.0.0".parse().unwrap(); }, bf_agent::hubnode::FakeNodeHost::new());
    assert!(!b.node.insecure_test());
}

#[test]
fn no_acao_anywhere_and_preflight_not_answered() {
    let a = agent();
    for (m, p, s) in [("GET", "/telemetry", Sign::V1(SECRET)), ("GET", "/health", Sign::V1(SECRET)), ("GET", "/nope", Sign::V1(SECRET)),
                      ("GET", "/sysinfo", Sign::None), ("POST", "/exec", Sign::V1(SECRET)), ("POST", "/exec", Sign::None)] {
        let mut req = Req::new(m, p).sign(s);
        if m == "POST" {
            req = req.json(&json!({"action": "disk_usage", "args": {}}));
        }
        let r = req.send(&a);
        assert!(!r.headers.iter().any(|(k, _)| k.to_lowercase().starts_with("access-control-")), "{m} {p}");
        assert_eq!(r.header("Cache-Control"), Some("no-store"), "{m} {p}");
    }
    let r = Req::new("OPTIONS", "/exec").header("Origin", "https://evil.example").header("Access-Control-Request-Method", "POST").send(&a);
    assert!(r.status >= 400 && r.header("Access-Control-Allow-Origin").is_none());
}

#[test]
fn rebinding_hosts_get_421() {
    let a = agent();
    for host in ["evil.example", "evil.example:8766", "attacker.tail9999.ts.net", "other-node.tail1234.ts.net", "127.0.0.1.nip.io", "localhost.evil.example"] {
        assert_eq!(get(&a, "/telemetry", Sign::None).status, 200);
        assert_eq!(Req::new("GET", "/telemetry").host(host).send(&a).status, 421, "{host}");
        let r = Req::new("POST", "/exec").json(&json!({"action": "disk_usage", "args": {}})).host(host).send(&a);
        assert_eq!((r.status, r.header("Connection")), (421, Some("close")), "{host}");
        assert_eq!(Req::new("GET", "/sysinfo").host(host).send(&a).status, 421, "{host}");
    }
}

#[test]
fn signed_request_with_unknown_host_kept() {
    let a = agent();
    for host in ["desktop-x.lan", "my-node.lan:8766", "evil.example", "other-node.corp.example"] {
        assert_eq!(Req::new("GET", "/telemetry").host(host).sign(Sign::V1(SECRET)).send(&a).status, 200, "{host}");
        assert_eq!(Req::new("GET", "/sysinfo?light=1").host(host).sign(Sign::V1(SECRET)).send(&a).status, 200, "{host}");
        let r = Req::new("POST", "/exec").json(&json!({"action": "disk_usage", "args": {}})).host(host).sign(Sign::V1(SECRET)).send(&a);
        assert!(r.status == 200 && r.json()["ok"] == true, "{host}");
        let bad = |r: Req<'static>| r.header("X-BF-Ts", "1").header("X-BF-Nonce", "abcdefgh12").header("X-BF-Sig", &"0".repeat(64));
        assert_eq!(bad(Req::new("GET", "/sysinfo")).host(host).send(&a).status, 421);
        assert_eq!(bad(Req::new("POST", "/exec")).json(&json!({"action": "disk_usage"})).host(host).send(&a).status, 403);
    }
}

#[test]
fn router_dns_name_reads_telemetry_without_signature() {
    let a = agent();
    for host in ["my-node.lan", "MY-NODE.fritz.box:8766", "my-node.corp.example"] {
        assert_eq!(Req::new("GET", "/telemetry").host(host).send(&a).status, 200, "{host}");
        assert_eq!(Req::new("GET", "/health").host(host).send(&a).status, 200, "{host}");
        assert_eq!(Req::new("POST", "/exec").json(&json!({"action": "disk_usage"})).host(host).send(&a).status, 421, "{host}");
        assert_eq!(Req::new("GET", "/sysinfo").host(host).send(&a).status, 421, "{host}");
    }
    let r = get(&a, "/health", Sign::V1(SECRET)).json();
    assert!(r["rejected_hosts"].as_array().unwrap().iter().any(|x| x["host"] == "my-node.corp.example"), "{r}");
}

#[test]
fn own_names_allowed_and_override() {
    let a = agent();
    for host in ["127.0.0.1", "127.0.0.1:8766", "[::1]:8766", "100.101.102.103:8766", "192.168.1.5", "localhost", "localhost:8766",
                 "my-node.tail1234.ts.net", "my-node.tail1234.ts.net:8766", "my-node", "MY-NODE:8766", ""] {
        assert_eq!(Req::new("GET", "/telemetry").host(host).sign(Sign::V1(SECRET)).send(&a).status, 200, "{host}");
    }
    let name = bf_agent::machine::winops::hostname();
    assert_eq!(Req::new("GET", "/telemetry").host(&name).send(&a).status, 200);
    assert_eq!(Req::new("GET", "/telemetry").host("agent.lan").send(&a).status, 421);
    let b = agent_with(SECRET, |c| c.allowed_hosts = vec!["agent.lan".into(), "other.example".into()], bf_agent::hubnode::FakeNodeHost::new());
    assert_eq!(Req::new("GET", "/telemetry").host("agent.lan").send(&b).status, 200);
}

#[test]
fn failed_tailscale_is_not_cached_for_long() {
    let a = agent();
    *a.node.ts_override.lock().unwrap() = Some(json!({"available": false}));
    a.node.forget_names();
    assert_eq!(Req::new("GET", "/sysinfo").host("late-node.tail1234.ts.net").send(&a).status, 421);
    *a.node.ts_override.lock().unwrap() = Some(json!({"available": true, "self": {"dns_name": "late-node.tail1234.ts.net", "hostname": "late-node"}}));
    a.node.forget_names();
    assert_eq!(Req::new("GET", "/telemetry").host("late-node.tail1234.ts.net").send(&a).status, 200);
}
