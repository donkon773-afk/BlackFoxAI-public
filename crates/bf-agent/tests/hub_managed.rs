//! Управляемый доступ узла (`/managed-access`): случаи tests/test_managed_target.py и часть tests/test_managed_access.py,
//! а также отказы, которых там нет. Все команды идут как от хаба: HTTP на 127.0.0.1, подпись v2, проверка подписи ответа.
//! Папки — временные, движок моделей и процессы — поддельные, настоящие команды — только echo и копия файла в своей папке.
#![cfg(windows)]

mod common;

use std::collections::HashSet;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use bf_agent::hubnode::managed::Target;
use bf_agent::hubnode::managed::proto::{self, digest};
use bf_agent::hubnode::sys::{Call, Env, Output, Proc};
use bf_agent::hubnode::{Config, FakeNodeHost, HubNode, NodeHost};
use bf_proto::sha256_hex;
use common::{NODE_ID, Req, Resp, SECRET, Sign, k_node, raw, write_creds};
use serde_json::{Value, json};

const ALL_DOC: [&str; 9] = ["status", "list", "read", "write", "disk", "model_catalog", "load_model", "stop_model", "owner_action"];
const FILES: [&str; 4] = ["file_read", "file_create", "file_change", "file_delete"];

fn now() -> i64 {
    bf_proto::unix_now() as i64
}

fn id() -> String {
    bf_agent::hubnode::managed::new_id()
}

/// Папка для стенда без закрытых имён в пути: системная временная лежит в AppData, выбирать её владельцу нельзя.
fn stand_root() -> PathBuf {
    let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let open = |p: &Path| p.components().skip(2).all(|c| !proto::is_private(&c.as_os_str().to_string_lossy()));
    if open(&target) { target } else { PathBuf::from(std::env::var_os("USERPROFILE").unwrap()) }
}

/// Журнал загрузчика моделей пишется в %LOCALAPPDATA% — в тестах это своя папка, а не журналы живого узла.
fn own_local_data() {
    static DIR: OnceLock<()> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = std::env::temp_dir().join(format!("bf-managed-test-{}", std::process::id()));
        // SAFETY: на Windows менять окружение безопасно и при нескольких потоках.
        unsafe { std::env::set_var("LOCALAPPDATA", d) };
    });
}

struct Lab {
    node: Arc<HubNode>,
    host: Arc<dyn NodeHost>,
    fake: Arc<FakeNodeHost>,
    /// `agent\` — папка узла, `exchange\` — папка обмена, `selected\` — выбранная владельцем.
    base: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.node.shutdown();
    }
}

/// Выданное разрешение: поля пакета issue.
#[derive(Clone)]
struct Grant(Value);

impl Lab {
    fn new() -> Self {
        Self::with(Arc::new(FakeNodeHost::real_commands()), None)
    }

    fn with(fake: Arc<FakeNodeHost>, host: Option<Arc<dyn NodeHost>>) -> Self {
        own_local_data();
        let dir = tempfile::Builder::new().prefix("bf-managed-").tempdir_in(stand_root()).unwrap();
        let base = dir.path().canonicalize().unwrap();
        let base = PathBuf::from(base.to_string_lossy().trim_start_matches(r"\\?\"));
        for d in ["agent", "selected", r"exchange\notes"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        std::fs::write(base.join(r"exchange\notes\hello.txt"), "marker").unwrap();
        std::fs::write(base.join(r"exchange\outside.txt"), "other").unwrap();
        write_creds(&base.join("agent"), false);
        let host = host.unwrap_or_else(|| fake.clone());
        Self { node: Self::start(&base, host.clone()), host, fake, base, _dir: dir }
    }

    fn start(base: &Path, host: Arc<dyn NodeHost>) -> Arc<HubNode> {
        let mut cfg = Config::test(&base.join("agent"), SECRET);
        cfg.managed_workspace = base.join("exchange");
        let node = HubNode::start_with(cfg, host, None).unwrap();
        *node.ts_override.lock().unwrap() = Some(json!({"available": false}));
        node
    }

    fn restart(&mut self) {
        self.node.shutdown();
        self.node = Self::start(&self.base, self.host.clone());
    }

    fn selected(&self) -> PathBuf {
        self.base.join("selected")
    }
    fn notes(&self) -> PathBuf {
        self.base.join(r"exchange\notes")
    }
    fn state(&self) -> PathBuf {
        self.base.join(r"agent\managed-access")
    }

    fn send(&self, req: Req) -> Resp {
        raw(self.node.port(), &req.bytes(self.node.port()))
    }

    /// Как `deliver()` хаба: подпись v2, ответ принимается только с верной подписью узла.
    fn call(&self, body: &Value) -> Value {
        let payload = serde_json::to_vec(body).unwrap();
        let headers = common::sign_headers(Sign::V2, "POST", "/managed-access", &payload);
        let nonce = headers.iter().find(|(k, _)| k == "X-BF-Nonce").unwrap().1.clone();
        let mut req = Req::new("POST", "/managed-access").body(payload);
        for (k, v) in &headers {
            req = req.header(k, v);
        }
        let r = self.send(req);
        let want = bf_proto::sign_v2::resp_signature(&k_node(), &nonce, r.status, Some(&r.body));
        assert_eq!((r.status, r.header("X-BF-Resp-Sig")), (200, Some(want.as_str())));
        assert!(r.header("Content-Type").unwrap().starts_with("application/json") && r.body.len() <= 192 * 1024);
        r.json()
    }

    fn try_issue(&self, scope: &str, ops: &[&str]) -> (Grant, Value) {
        let g = json!({"target": NODE_ID, "grant": id(), "owner": "1".repeat(64), "subject": "2".repeat(64), "method": "issue",
                       "scope": scope, "operations": ops, "expires": now() + 600});
        let r = self.call(&g);
        (Grant(g), r)
    }
    fn issue(&self, scope: &str, ops: &[&str]) -> Grant {
        let (g, r) = self.try_issue(scope, ops);
        assert_eq!(r, json!({"ok": true}), "{scope} {ops:?}");
        g
    }
    /// Разрешение по умолчанию из test_managed_target.py: всё, кроме команд и файловых операций, в `notes`.
    fn notes_grant(&self) -> Grant {
        self.issue("notes", &ALL_DOC)
    }
    /// Файловые операции без подтверждений в папке `selected`.
    fn files_grant(&self, ops: &[&str]) -> Grant {
        self.issue(&area("directory", &self.selected(), json!({"wide": true, "confirm": []})), ops)
    }
    fn describe(&self) -> Value {
        self.call(&json!({"target": NODE_ID, "method": "describe"}))["result"].clone()
    }
    fn run(&self, g: &Grant, args: Value) -> Value {
        self.call(&g.packet(args, false))
    }
    fn confirmed(&self, g: &Grant, args: Value) -> Value {
        self.call(&g.packet(args, true))
    }
    #[track_caller]
    fn refused(&self, r: Value) {
        assert!(r["ok"] == false && r["denied"] == true && r.get("result").is_none(), "{r}");
    }

    fn halt(&self, path: &str) {
        let r = self.send(Req::new("POST", path).json(&json!({"reason": "тест"})).sign(Sign::V2));
        assert_eq!(r.status, 200);
    }
    /// Поддельная система знает настоящий powershell.
    fn with_powershell(&self) {
        let p = bf_agent::hubnode::sys::which("powershell").expect("powershell");
        self.fake.paths.lock().unwrap().insert("powershell".into(), p);
    }
    fn restrict(&self, items: &[&str]) {
        // время изменения файла — признак перечитать его
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(self.base.join(r"agent\agent.json"), json!({"v": 2, "restrict": items}).to_string()).unwrap();
    }

    /// Исправить последнюю запись журнала, как после сбоя между шагами (узел при этом выключен).
    fn amend(&mut self, table: &str, key: &str, change: impl Fn(&mut Value)) {
        self.node.shutdown();
        let path = self.state().join("grants.jsonl");
        let mut text = std::fs::read_to_string(&path).unwrap();
        let mut last = text.lines().rev().map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|l| l["t"] == table && l["id"] == key).expect("запись журнала");
        change(&mut last["v"]);
        text.push_str(&format!("{last}\n"));
        std::fs::write(&path, text).unwrap();
        self.node = Self::start(&self.base, self.host.clone());
    }
}

impl Grant {
    fn with(&self, changes: Value) -> Value {
        let mut v = self.0.clone();
        for (k, x) in changes.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    }
    fn revoke(&self) -> Value {
        self.with(json!({"method": "revoke"}))
    }
    fn packet(&self, args: Value, confirm: bool) -> Value {
        let g = &self.0;
        let rid = id();
        let mut p = json!({"target": g["target"], "grant": g["grant"], "owner": g["owner"], "subject": g["subject"], "method": "use",
                           "request": rid, "at": now(), "args": args});
        if confirm {
            p["confirmation"] = json!(digest(&json!([g["target"], g["grant"], g["owner"], g["subject"], rid, p["args"]])));
        }
        p
    }
}

fn area(kind: &str, path: &Path, more: Value) -> String {
    let mut a = json!({"kind": kind, "path": path.to_string_lossy()});
    for (k, v) in more.as_object().unwrap() {
        a[k] = v.clone();
    }
    format!("area:{a}")
}

fn posix(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn b64(d: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(d)
}

fn read_args(path: &str) -> Value {
    json!({"op": "file_read", "path": path, "offset": 0, "length": 16384, "version": ""})
}

/// Блок передачи файла целиком (`finish`) или частично.
fn upload(op: &str, path: &str, whole: &[u8], part: std::ops::Range<usize>, expected: Option<&[u8]>) -> Value {
    let block = &whole[part.clone()];
    let mut a = json!({"op": op, "path": path, "upload": id(), "offset": part.start, "data": b64(block), "chunk_sha256": sha256_hex(block),
                       "total": whole.len(), "sha256": sha256_hex(whole), "finish": part.end == whole.len()});
    if let Some(e) = expected {
        a["expected"] = json!(sha256_hex(e));
    }
    a
}

fn set(mut v: Value, k: &str, x: impl Into<Value>) -> Value {
    v[k] = x.into();
    v
}

/// Точка соединения (`mklink /J`): прав администратора не требует.
fn junction(link: &Path, to: &Path) {
    let o = std::process::Command::new("cmd").args(["/d", "/c", "mklink", "/J"]).arg(link).arg(to).output().unwrap();
    assert!(o.status.success(), "{o:?}");
}

/// Короткое имя 8.3, если том их создаёт.
fn short_name(p: &Path) -> Option<String> {
    let o = std::process::Command::new("cmd").args(["/d", "/c", "dir", "/x", "/ad"]).arg(p.parent()?).output().ok()?;
    let name = p.file_name()?.to_string_lossy().into_owned();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let line = text.lines().find(|l| l.trim_end().ends_with(&name))?;
    line.split_whitespace().find(|w| w.contains('~')).map(String::from)
}

// ------------------------------------------------------------------ подпись, повтор, пределы

#[test]
fn route_needs_the_personal_signature_and_never_repeats_a_packet() {
    let lab = Lab::new();
    let body = json!({"target": NODE_ID, "method": "describe"});
    for sign in [Sign::None, Sign::V1(SECRET), Sign::V1("wrong")] {
        let r = lab.send(Req::new("POST", "/managed-access").json(&body).sign(sign));
        assert!(r.status == 403 && r.json()["error"] == "forbidden", "{}", r.json());
    }
    let req = Req::new("POST", "/managed-access").json(&body).sign(Sign::V2).bytes(lab.node.port());
    assert_eq!(raw(lab.node.port(), &req).status, 200);
    assert_eq!(raw(lab.node.port(), &req).status, 403, "тот же nonce");
    let forged = String::from_utf8(Req::new("POST", "/managed-access").json(&body).sign(Sign::V2).bytes(lab.node.port())).unwrap();
    assert_eq!(raw(lab.node.port(), forged.replace("describe", "DESCRIBE").as_bytes()).status, 403, "тело изменено после подписи");
    let big = Req::new("POST", "/managed-access").body(vec![b' '; lab.node.cfg.limits.exec_max_body + 1]).sign(Sign::V2);
    assert_eq!(lab.send(big).status, 413);
    // общий секрет без личности v2 управляемого доступа не даёт
    let plain = common::agent();
    let r = Req::new("POST", "/managed-access").json(&body).sign(Sign::V1(SECRET)).send(&plain);
    assert_eq!(r.status, 403);
}

#[test]
fn describe_reports_what_the_hub_expects() {
    let lab = Lab::new();
    let d = lab.describe();
    assert!(d["protocol"] == 1 && d["agent"] == "2.4" && d["confirmation_policy"] == true && d["platform"] == "Windows", "{d}");
    assert_eq!(d["operations"].as_array().unwrap().len(), 14);
    let drive = posix(&lab.base)[..3].to_uppercase();
    assert!(d["elevated"].is_boolean() && d["volumes"].as_array().unwrap().contains(&json!(drive)), "{d}");
    for bad in [json!({}), json!({"method": "describe"}), json!({"target": "other", "method": "describe"}), json!([1])] {
        lab.refused(lab.call(&bad));
    }
    assert!(!lab.state().exists(), "описание ничего не создаёт");
}

#[test]
fn journal_names_the_operation_but_not_its_contents() {
    let lab = Lab::new();
    let g = lab.notes_grant();
    let args = json!({"op": "write", "path": "new.txt", "text": "СОДЕРЖИМОЕ-ДОКУМЕНТА", "expected": ""});
    assert_eq!(lab.confirmed(&g, args)["ok"], true);
    lab.refused(lab.run(&g, json!({"op": "ПОДДЕЛКА"})));
    let log = std::fs::read_to_string(lab.base.join(r"agent\actions.log")).unwrap();
    let rows: Vec<Value> = log.lines().map(|l| serde_json::from_str(l).unwrap()).filter(|r: &Value| r["action"] == "managed_access").collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["args"]["method"], "issue");
    assert!(rows[1]["args"]["op"] == "write" && rows[1]["ok"] == true);
    assert!(rows[2]["args"]["op"] == "" && rows[2]["ok"] == false);
    assert_eq!(rows[1]["args"]["grant"], g.0["grant"].as_str().unwrap()[..12]);
    assert!(!log.contains("СОДЕРЖИМОЕ") && !log.contains("ПОДДЕЛКА") && !log.contains("new.txt"));
}

// ------------------------------------------------------------------ разрешение: привязка, отзыв, срок

#[test]
fn bindings_revoke_and_durable_single_delivery() {
    let mut lab = Lab::new();
    let g = lab.notes_grant();
    let read = g.packet(json!({"op": "read", "path": "hello.txt"}), false);
    let data = lab.call(&read)["result"].clone();
    assert_eq!(data["text"], "marker");
    for (k, v) in [("subject", json!("3".repeat(64))), ("owner", json!("4".repeat(64))), ("target", json!("different")), ("at", json!(0)),
                   ("at", json!(now() + 60)), ("at", json!(now() as f64 + 0.5)), ("at", json!(true)), ("request", json!("x")), ("grant", json!(id())), ("grant", json!("../x")),
                   ("method", json!("exec")), ("owner", json!(""))] {
        lab.refused(lab.call(&set(read.clone(), k, v)));
    }
    let args = json!({"op": "write", "path": "hello.txt", "text": "second", "expected": data["sha256"]});
    let write = g.packet(args.clone(), true);
    lab.refused(lab.call(&set(write.clone(), "confirmation", "")));
    lab.refused(lab.call(&set(write.clone(), "args", set(args.clone(), "text", "unapproved"))));
    lab.refused(lab.call(&set(write.clone(), "request", id())));
    assert_eq!(lab.call(&write)["ok"], true);
    lab.restart();
    let again = lab.call(&write);
    assert!(again["ok"] == false && again["denied"] == false, "{again}");
    assert_eq!(lab.call(&read)["result"]["text"], "second");
    lab.refused(lab.confirmed(&g, set(args, "text", "stale")));
    assert_eq!(std::fs::read_to_string(lab.notes().join("hello.txt")).unwrap(), "second");
    assert_eq!(lab.call(&g.0)["ok"], true, "повтор той же выдачи");
    lab.refused(lab.call(&g.with(json!({"operations": ["read"]}))));
    // чужой отзыв не действует, свой переживает перезапуск
    lab.refused(lab.call(&set(g.revoke(), "owner", "4".repeat(64))));
    assert_eq!(lab.call(&g.revoke())["ok"], true);
    lab.restart();
    lab.refused(lab.call(&read));
    lab.refused(lab.call(&g.0));
    // отзыв, пришедший раньше выдачи, её закрывает
    let early = Grant(g.with(json!({"grant": id()})));
    assert_eq!(lab.call(&early.revoke())["ok"], true);
    lab.refused(lab.call(&early.0));
}

#[test]
fn interrupted_command_is_unknown_after_restart_not_repeated() {
    let mut lab = Lab::new();
    let g = lab.notes_grant();
    let write = g.packet(json!({"op": "write", "path": "new.txt", "text": "a", "expected": ""}), true);
    assert_eq!(lab.call(&write)["ok"], true);
    // сбой между действием и отметкой «готово»
    lab.amend("uses", write["request"].as_str().unwrap(), |v| {
        assert_eq!(v["state"], "done");
        v["state"] = json!("started");
    });
    std::fs::remove_file(lab.notes().join("new.txt")).unwrap();
    let r = lab.call(&write);
    assert!(r["ok"] == false && r["denied"] == false && r["error"].as_str().unwrap().contains("уже была принята"), "{r}");
    assert!(!lab.notes().join("new.txt").exists());
}

#[test]
fn damaged_ledger_refuses_instead_of_forgetting_revocations() {
    let mut lab = Lab::new();
    let g = lab.notes_grant();
    assert_eq!(lab.call(&g.revoke())["ok"], true);
    lab.node.shutdown();
    let path = lab.state().join("grants.jsonl");
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&path, [b"{broken\n", &good[..]].concat()).unwrap();
    lab.restart();
    for body in [g.with(json!({"grant": id()})), g.packet(json!({"op": "status"}), false), g.revoke()] {
        let r = lab.call(&body);
        assert!(r["ok"] == false && r["denied"] == false && !r["error"].as_str().unwrap().contains('\\'), "{r}");
    }
}

#[test]
fn expiry_is_enforced_even_with_a_fresh_signed_command() {
    let lab = Lab::new();
    let g = lab.notes_grant();
    for bad in [json!(now() + 2 * 86400), json!(now() - 1), json!(now() as f64 + 60.5), json!("600"), json!(null)] {
        lab.refused(lab.call(&g.with(json!({"grant": id(), "expires": bad}))));
    }
    let short = Grant(g.with(json!({"grant": id(), "expires": now() + 3})));
    assert_eq!(lab.call(&short.0)["ok"], true);
    assert_eq!(lab.run(&short, json!({"op": "status"}))["ok"], true);
    std::thread::sleep(Duration::from_millis(3200));
    lab.refused(lab.run(&short, json!({"op": "status"})));
    assert_eq!(lab.call(&short.revoke())["ok"], true);
}

#[test]
fn copied_ledger_does_not_transfer_a_grant() {
    let lab = Lab::new();
    let g = lab.notes_grant();
    let status = g.packet(json!({"op": "status"}), false);
    assert_eq!(lab.call(&status)["ok"], true);
    lab.node.shutdown();
    let copy = |device: Option<&str>| {
        let mut t = Target::new(NODE_ID, &lab.state(), &lab.base.join("exchange"), &[]);
        if let Some(d) = device {
            t.device = d.into();
        }
        t.handle(&lab.node, &status)
    };
    lab.refused(copy(Some("stand-second-machine")));
    assert_eq!(copy(None)["ok"], true);
}

#[test]
fn issue_rejects_malformed_or_excessive_conditions() {
    let lab = Lab::new();
    let sel = lab.selected();
    let dir = |more: Value| area("directory", &sel, more);
    let machine = |more: Value| area("machine", Path::new(""), more);
    for (scope, ops) in [
        ("notes".to_string(), &[][..]),
        ("notes".into(), &["read", "format_disk"]),
        ("notes".into(), &["file_hash"]),
        ("notes".into(), &["system_command"]),
        ("notes".into(), &["file_read"]),
        ("../notes".into(), &["read"]),
        ("missing/.git".into(), &["status"]),
        ("area:{".into(), &["read"]),
        ("area:[]".into(), &["read"]),
        (r#"area:{"kind":"directory"}"#.into(), &["read"]),
        (r#"area:{"kind":"planet","path":""}"#.into(), &["read"]),
        (r#"area:{"kind":"machine","path":1}"#.into(), &["read"]),
        (r#"area:{"kind":"machine","path":"C:/"}"#.into(), &["read"]),
        (r#"area:{"kind":"exchange","path":"../x"}"#.into(), &["status"]),
        (machine(json!({"extra": 1})), &["read"]),
        (machine(json!({"wide": 1})), &["file_read"]),
        (machine(json!({"wide": false})), &["read"]),
        (machine(json!({"confirm": "read"})), &["read"]),
        (machine(json!({"confirm": ["write"]})), &["read"]),
        (machine(json!({"confirm": [1]})), &["read"]),
        (machine(json!({"confirm": []})), &["owner_action"]), // test_grant_rejects_unconfirmed_manual_owner_action
        (machine(json!({"confirm": []})), &["file_read"]),
        (dir(json!({})), &["file_read"]),
        (dir(json!({"wide": true})), &["system_command"]),
        (area("volume", &sel, json!({})), &["read"]),
        (area("volume", Path::new(r"\\localhost\c$\"), json!({})), &["read"]),
    ] {
        let (_, r) = lab.try_issue(&scope, ops);
        assert!(r["ok"] == false && r["denied"] == true, "{scope} {ops:?} {r}");
    }
    let g = lab.notes_grant();
    for bad in [json!({"operations": "read"}), json!({"operations": [1]}), json!({"operations": vec!["read"; 15]}), json!({"scope": 5}), json!({"scope": null})] {
        let mut v = g.with(bad);
        v["grant"] = json!(id());
        lab.refused(lab.call(&v));
    }
}

// ------------------------------------------------------------------ папка обмена и документы

#[test]
fn closed_operations_and_folder() {
    let lab = Lab::new();
    let g = lab.notes_grant();
    std::fs::write(lab.notes().join("node.key"), "stand-only").unwrap();
    for args in [json!({"op": "read", "path": "../outside.txt"}), json!({"op": "read", "path": "/outside.txt"}), json!({"op": "read", "path": "secret.txt"}),
                 json!({"op": "read", "path": "C:/data.txt"}), json!({"op": "list", "path": ".ssh"}), json!({"op": "read", "path": "id_ed25519"}),
                 json!({"op": "status", "target": "other"}), json!({"op": "unknown"}), json!({"op": "write", "path": "file.txt", "text": "text"}),
                 json!({"op": "read", "path": "node.key"}), json!({"op": "read", "path": "hello.txt."}), json!({"op": "read", "path": "hello.txt:s"}),
                 json!({"op": "read", "path": "nul"}), json!({"op": "read", "path": "HELLO~1.TXT"}), json!({"op": "read", "path": r"..\outside.txt"}),
                 json!({"op": "read", "path": ""}), json!({"op": "read", "path": 7}), json!({"op": "list", "path": "AppData"}),
                 json!({"op": "system_command", "shell": "cmd", "command": "echo x"}), read_args("hello.txt"), json!(null), json!([])] {
        let r = lab.run(&g, args.clone());
        assert!(r["ok"] == false && r["denied"] == true, "{args} {r}");
        lab.refused(lab.confirmed(&g, args));
    }
}

#[test]
fn reads_source_and_binary_but_changes_only_documents() {
    let lab = Lab::new();
    let g = lab.notes_grant();
    let n = lab.notes();
    std::fs::write(n.join("fixture.py"), "example = 42").unwrap();
    std::fs::write(n.join("sample.bin"), vec![0xffu8; 3050]).unwrap();
    std::fs::write(n.join("bom.txt"), b"\xef\xbb\xbftext").unwrap();
    std::fs::write(n.join("huge.txt"), vec![b'a'; 32769]).unwrap();
    assert_eq!(lab.run(&g, json!({"op": "read", "path": "fixture.py"}))["result"]["text"], "example = 42");
    assert_eq!(lab.run(&g, json!({"op": "read", "path": "bom.txt"}))["result"], json!({"text": "text", "sha256": sha256_hex(b"\xef\xbb\xbftext"), "bytes": 7}));
    let bin = lab.run(&g, json!({"op": "read", "path": "sample.bin"}))["result"].clone();
    assert!(bin["bytes"] == 3050 && bin["hex"] == "ff".repeat(2048));
    lab.refused(lab.run(&g, json!({"op": "read", "path": "huge.txt"})));
    lab.refused(lab.run(&g, json!({"op": "read", "path": "missing.txt"})));
    let new = |path: &str, text: &str| json!({"op": "write", "path": path, "expected": "", "text": text});
    for (path, text) in [("exec.py", "# note"), ("run.bat", "x"), ("a.txt.lnk", "x"), ("hello.txt", "без версии"), ("zero.txt", "a\0b")] {
        lab.refused(lab.confirmed(&g, new(path, text)));
    }
    lab.refused(lab.confirmed(&g, new("long.txt", &"я".repeat(16385))));
    lab.refused(lab.run(&g, new("ok.txt", "x")));
    assert_eq!(lab.confirmed(&g, new("ok.txt", &"я".repeat(16384)))["result"]["bytes"], 32768);
    assert_eq!(std::fs::read_to_string(n.join("hello.txt")).unwrap(), "marker");
    let rows = lab.run(&g, json!({"op": "list"}))["result"]["entries"].clone();
    let names: Vec<&str> = rows.as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["bom.txt", "fixture.py", "hello.txt", "huge.txt", "ok.txt", "sample.bin"], "временных файлов не осталось");
    let disk = lab.run(&g, json!({"op": "disk"}))["result"].clone();
    assert!(0 < disk["free_bytes"].as_u64().unwrap() && disk["free_bytes"].as_u64() <= disk["total_bytes"].as_u64());
}

#[test]
fn document_open_elsewhere_is_not_overwritten() {
    let lab = Lab::new();
    let g = lab.notes_grant();
    let path = lab.notes().join("hello.txt");
    let write = json!({"op": "write", "path": "hello.txt", "text": "new", "expected": sha256_hex(b"marker")});
    let editor = std::fs::OpenOptions::new().read(true).write(true).share_mode(7).open(&path).unwrap();
    let r = lab.confirmed(&g, write.clone());
    assert!(r["ok"] == false && !r["error"].as_str().unwrap().contains(":\\"), "{r}");
    drop(editor);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "marker");
    assert_eq!(lab.confirmed(&g, write)["ok"], true);
}

#[test]
fn hardlinks_and_replaced_folder() {
    let lab = Lab::new();
    let g = lab.notes_grant();
    let p = lab.notes();
    std::fs::hard_link(lab.base.join(r"exchange\outside.txt"), p.join("link.txt")).unwrap();
    lab.refused(lab.run(&g, json!({"op": "read", "path": "link.txt"})));
    let rows = lab.run(&g, json!({"op": "list"}))["result"]["entries"].to_string();
    assert!(rows.contains("hello.txt") && !rows.contains("link.txt"), "{rows}");
    std::fs::rename(&p, p.with_file_name("previous")).unwrap();
    std::fs::create_dir(&p).unwrap();
    std::fs::write(p.join("hello.txt"), "different").unwrap();
    lab.refused(lab.run(&g, json!({"op": "read", "path": "hello.txt"})));
}

#[test]
fn unsuitable_exchange_folder_is_refused() {
    let lab = Lab::new();
    let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
    let at = |ws: &Path| {
        let t = Target::new(NODE_ID, &lab.base.join("other-state"), ws, &[lab.base.join("agent")]);
        t.handle(&lab.node, &json!({"target": NODE_ID, "grant": id(), "owner": "1".repeat(64), "subject": "2".repeat(64), "method": "issue",
                                    "scope": "", "operations": ["read"], "expires": now() + 60}))
    };
    let drive = posix(&lab.base)[..3].to_string();
    for bad in [home.clone(), home.parent().unwrap().into(), drive.clone().into(), format!("{drive}one").into(), std::env::temp_dir(), lab.base.join("agent"),
                lab.base.join(r"agent\inner"), lab.base.clone(), lab.base.join("Data"), lab.base.join(".hidden"), lab.base.join("a:b"),
                PathBuf::from(r"\\localhost\share\exchange")] {
        lab.refused(at(&bad));
    }
    assert!(!lab.base.join("Data").exists() && !lab.base.join(".hidden").exists() && !lab.base.join(r"agent\inner").exists());
    // отдельная папка обмена создаётся при первой выдаче, в том числе внутри временной папки системы
    let fresh = lab.base.join("fresh");
    assert_eq!(at(&fresh)["ok"], true);
    assert!(fresh.is_dir());
    let temp = tempfile::Builder::new().prefix("bf-exchange-").tempdir().unwrap();
    assert_eq!(at(temp.path())["ok"], true);
}

// ------------------------------------------------------------------ выбранная папка, том, вся машина

#[test]
fn explicit_folder_outside_exchange_is_bound_and_revocable() {
    let lab = Lab::new();
    let note = lab.selected().join("note.txt");
    std::fs::write(&note, "before").unwrap();
    let g = lab.issue(&area("directory", &lab.selected(), json!({})), &["read", "write"]);
    let read = g.packet(json!({"op": "read", "path": "note.txt"}), false);
    let previous = lab.call(&read)["result"].clone();
    assert_eq!(previous["text"], "before");
    let write = g.packet(json!({"op": "write", "path": "note.txt", "text": "after", "expected": previous["sha256"]}), true);
    lab.refused(lab.call(&set(write.clone(), "confirmation", "")));
    assert_eq!(lab.call(&write)["ok"], true);
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "after");
    lab.refused(lab.run(&g, json!({"op": "list", "path": ""})));
    lab.refused(lab.run(&g, json!({"op": "read", "path": "../exchange/note.txt"})));
    assert_eq!(lab.call(&g.revoke())["ok"], true);
    lab.refused(lab.call(&read));
}

#[test]
fn closed_and_protected_folders_cannot_be_selected() {
    let lab = Lab::new();
    for d in [r"selected\AppData\x", r"selected\.ssh", r"selected\Backups"] {
        std::fs::create_dir_all(lab.base.join(d)).unwrap();
    }
    std::fs::create_dir_all(lab.state()).unwrap();
    junction(&lab.base.join("door"), &lab.selected());
    let sel = |s: &str| lab.base.join(s);
    for bad in [sel(r"selected\AppData\x"), sel(r"selected\.ssh"), sel(r"selected\backups"), sel("agent"), sel(r"agent\managed-access"), lab.base.clone(),
                sel("agent."), sel("AGENT "), sel(r"selected\..\selected"), sel("selected:stream"), sel("door"), PathBuf::from("selected"),
                PathBuf::from(r"\\localhost\share"), PathBuf::from(format!(r"\\?\{}", lab.selected().display())), PathBuf::new()] {
        let (_, r) = lab.try_issue(&area("directory", &bad, json!({})), &["read"]);
        assert!(r["ok"] == false && r["denied"] == true, "{} {r}", bad.display());
    }
    let (_, r) = lab.try_issue(&area("directory", &sel("missing"), json!({})), &["read"]);
    assert_eq!(r["ok"], false);
    // даже явный поблочный доступ не открывает данные агента
    for bad in [sel("agent"), sel(r"agent\managed-access"), sel("agent.")] {
        let (_, r) = lab.try_issue(&area("directory", &bad, json!({"wide": true})), &["file_read"]);
        assert!(r["ok"] == false && r["denied"] == true, "{} {r}", bad.display());
    }
    if let Some(short) = short_name(&sel(r"agent\managed-access")) {
        let (_, r) = lab.try_issue(&area("directory", &sel("agent").join(short), json!({"wide": true})), &["file_read"]);
        assert!(r["ok"] == false && r["denied"] == true, "короткое имя {r}");
    }
}

#[test]
fn machine_and_volume_require_each_read_confirmation() {
    let lab = Lab::new();
    let file = lab.selected().join("note.txt");
    std::fs::write(&file, "outside").unwrap();
    let drive = PathBuf::from(&posix(&file)[..3]);
    for kind in ["machine", "volume"] {
        let root = if kind == "volume" { drive.as_path() } else { Path::new("") };
        let g = lab.issue(&area(kind, root, json!({})), &["read", "write"]);
        let args = json!({"op": "read", "path": posix(&file)});
        lab.refused(lab.run(&g, args.clone()));
        let confirmed = g.packet(args.clone(), true);
        assert_eq!(lab.call(&confirmed)["result"]["text"], "outside");
        assert_eq!(lab.call(&confirmed)["ok"], false);
        for bad in [json!({"op": "list", "path": posix(&lab.selected())}), json!({"op": "read", "path": posix(&file) + "/../note.txt"}),
                    json!({"op": "read", "path": "selected/note.txt"}), json!({"op": "read", "path": posix(&file)[2..]}),
                    json!({"op": "read", "path": "//localhost/c$/note.txt"}), json!({"op": "read", "path": file.to_string_lossy()})] {
            let r = lab.confirmed(&g, bad.clone());
            assert!(r["ok"] == false && r["denied"] == true, "{bad} {r}");
        }
        if kind == "volume" {
            let other = if posix(&file).to_uppercase().starts_with('C') { "Z:/note.txt" } else { "C:/note.txt" };
            lab.refused(lab.confirmed(&g, json!({"op": "read", "path": other})));
        }
        assert_eq!(lab.call(&g.revoke())["ok"], true);
        lab.refused(lab.confirmed(&g, args));
    }
}

#[test]
fn machine_scope_denies_protected_directory_links_and_aliases() {
    let lab = Lab::new();
    let agent = lab.base.join("agent");
    std::fs::write(agent.join("note.txt"), "hidden").unwrap();
    junction(&lab.base.join("linked"), &agent);
    junction(&lab.selected().join("inner"), &agent);
    let linked_file = std::os::windows::fs::symlink_file(agent.join("note.txt"), lab.selected().join("soft.txt")).is_ok();
    let machine = lab.issue(&area("machine", Path::new(""), json!({"wide": true, "confirm": []})), &[&FILES[..], &["read", "list", "write"]].concat());
    let b = posix(&lab.base);
    let mut paths = vec![format!("{b}/agent/note.txt"), format!("{b}/AGENT/note.txt"), format!("{b}/linked/note.txt"), format!("{b}/selected/inner/note.txt")];
    // псевдонимы, которые Windows привела бы к той же папке
    let mut aliases = vec![format!("{b}/agent./note.txt"), format!("{b}/agent /note.txt"), format!("{b}/agent::$INDEX_ALLOCATION/note.txt"),
                           format!("{b}/selected/../agent/note.txt")];
    if linked_file {
        paths.push(format!("{b}/selected/soft.txt"));
    }
    if let Some(short) = short_name(&lab.base) {
        aliases.push(format!("{}/{short}/agent/note.txt", posix(lab.base.parent().unwrap())));
    }
    for p in paths.iter().chain(&aliases) {
        for args in [read_args(p), json!({"op": "file_delete", "path": p, "expected": sha256_hex(b"hidden")}), json!({"op": "read", "path": p}),
                     upload("file_change", p, b"x", 0..1, Some(b"hidden")), json!({"op": "write", "path": p, "text": "x", "expected": sha256_hex(b"hidden")})] {
            let r = lab.run(&machine, args.clone());
            assert!(r["ok"] == false && r["denied"] == true, "{args} {r}");
        }
        lab.refused(lab.run(&machine, upload("file_create", &p.replace("note.txt", "new.txt").replace("soft.txt", "inner/new.txt"), b"x", 0..1, None)));
    }
    lab.refused(lab.run(&machine, json!({"op": "list", "path": format!("{b}/agent")})));
    lab.refused(lab.run(&machine, json!({"op": "list", "path": format!("{b}/linked")})));
    let rows = lab.run(&machine, json!({"op": "list", "path": format!("{b}/selected")}))["result"]["entries"].clone();
    assert_eq!(rows, json!([]), "ссылки не показываются");
    assert_eq!(std::fs::read_to_string(agent.join("note.txt")).unwrap(), "hidden");
    assert!(!agent.join("new.txt").exists());
    // широкая папка, внутри которой лежат данные агента: закрыты и файловые операции, и документы
    let wide = lab.issue(&area("directory", &lab.base, json!({"wide": true, "confirm": []})), &["file_read", "read", "list", "write"]);
    for args in [read_args("agent/note.txt"), json!({"op": "read", "path": "agent/note.txt"}), json!({"op": "list", "path": "agent"}),
                 json!({"op": "write", "path": "agent/new.txt", "text": "x", "expected": ""}), read_args("linked/note.txt")] {
        lab.refused(lab.run(&wide, args));
    }
}

#[test]
fn folder_swapped_for_a_link_after_issue_is_refused() {
    let lab = Lab::new();
    let g = lab.files_grant(&FILES);
    std::fs::create_dir(lab.selected().join("sub")).unwrap();
    std::fs::write(lab.selected().join(r"sub\a.txt"), "one").unwrap();
    assert_eq!(lab.run(&g, read_args("sub/a.txt"))["ok"], true);
    // вложенная папка подменена точкой соединения на папку вне области
    std::fs::rename(lab.selected().join("sub"), lab.base.join("was")).unwrap();
    junction(&lab.selected().join("sub"), &lab.base.join("was"));
    for args in [read_args("sub/a.txt"), upload("file_create", "sub/b.txt", b"x", 0..1, None), json!({"op": "file_delete", "path": "sub/a.txt", "expected": sha256_hex(b"one")})] {
        lab.refused(lab.run(&g, args));
    }
    // корень области подменён: сначала точкой соединения, затем новой папкой
    std::fs::rename(lab.selected(), lab.base.join("moved")).unwrap();
    junction(&lab.selected(), &lab.base.join("moved"));
    lab.refused(lab.run(&g, read_args("a.txt")));
    std::fs::remove_dir(lab.selected()).unwrap();
    std::fs::create_dir(lab.selected()).unwrap();
    std::fs::write(lab.selected().join("a.txt"), "x").unwrap();
    lab.refused(lab.run(&g, read_args("a.txt")));
    assert_eq!(std::fs::read_dir(lab.base.join("was")).unwrap().count(), 1);
}

#[test]
fn stream_device_and_trailing_names_are_refused_for_files() {
    let lab = Lab::new();
    let g = lab.files_grant(&FILES);
    let f = lab.selected().join("f.txt");
    std::fs::write(&f, "main").unwrap();
    std::fs::write(format!("{}:st", f.display()), "STREAM").unwrap();
    for name in ["f.txt:st", "f.txt::$DATA", "f.txt.", "f.txt ", "nul", "NUL.txt", "con", "com1", "sub/aux.txt", "f?.txt", "*", "a\tb", ".", "..",
                 "a//b", "/f.txt", r"a\b", "", "C:/f.txt", "f.txt/"] {
        for args in [read_args(name), upload("file_create", name, b"x", 0..1, None), upload("file_change", name, b"x", 0..1, Some(b"main")),
                     json!({"op": "file_delete", "path": name, "expected": sha256_hex(b"main")})] {
            let r = lab.run(&g, args.clone());
            assert!(r["ok"] == false && r["denied"] == true, "{name:?} {args} {r}");
        }
    }
    assert_eq!(std::fs::read_dir(lab.selected()).unwrap().count(), 1);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "main");
}

// ------------------------------------------------------------------ подтверждения

#[test]
fn manual_request_is_acknowledgement_only() {
    let lab = Lab::new();
    let g = lab.notes_grant();
    let args = json!({"op": "owner_action", "description": "  Вручную проверьте состояние службы примера.  "});
    lab.refused(lab.run(&g, args.clone()));
    // отпечаток считается от очищенных аргументов, как у хаба
    let clean = json!({"op": "owner_action", "description": args["description"].as_str().unwrap().trim()});
    let confirmed = g.packet(clean, true);
    let r = lab.call(&set(confirmed.clone(), "args", args))["result"].clone();
    assert!(r["status"] == "owner_acknowledged" && r["message"].as_str().unwrap().contains("проверить отдельно"));
    assert_eq!(lab.call(&confirmed)["ok"], false);
    for bad in [json!(" "), json!("я".repeat(2001)), json!(1), json!("a\0")] {
        lab.refused(lab.confirmed(&g, json!({"op": "owner_action", "description": bad})));
    }
    assert!(lab.fake.calls().is_empty(), "ничего не запускалось");
}

#[test]
fn explicit_confirmation_policy_preserves_single_delivery() {
    let lab = Lab::new();
    let g = lab.issue(&area("directory", &lab.selected(), json!({"confirm": ["read"]})), &["read", "write"]);
    let write = g.packet(json!({"op": "write", "path": "note.txt", "text": "created", "expected": ""}), false);
    assert_eq!(lab.call(&write)["ok"], true);
    assert_eq!(lab.call(&write)["denied"], false);
    assert_eq!(std::fs::read_to_string(lab.selected().join("note.txt")).unwrap(), "created");
    let read = json!({"op": "read", "path": "note.txt"});
    lab.refused(lab.run(&g, read.clone()));
    assert_eq!(lab.confirmed(&g, read)["result"]["text"], "created");
    // то же для папки обмена
    let g = lab.issue(r#"area:{"kind":"exchange","path":"notes","confirm":[]}"#, &["write"]);
    let write = g.packet(json!({"op": "write", "path": "new.txt", "text": "ok", "expected": ""}), false);
    assert_eq!(lab.call(&write)["ok"], true);
    assert_eq!(lab.call(&write)["ok"], false);
    assert_eq!(std::fs::read_to_string(lab.notes().join("new.txt")).unwrap(), "ok");
}

// ------------------------------------------------------------------ системные команды

fn command(shell: &str, text: &str) -> Value {
    json!({"op": "system_command", "shell": shell, "command": text, "timeout": 20})
}

#[test]
fn system_command_respects_selected_policy() {
    let lab = Lab::new();
    lab.with_powershell();
    for (ask, shell) in [(true, "powershell"), (false, "cmd")] {
        let g = lab.issue(&area("machine", Path::new(""), json!({"confirm": if ask { vec!["system_command"] } else { vec![] }})), &["system_command"]);
        let args = command(shell, "echo blackfox_fixture");
        if ask {
            lab.refused(lab.run(&g, args.clone()));
            let mut other = g.packet(args.clone(), true);
            other["args"]["command"] = json!("echo other");
            lab.refused(lab.call(&other));
        }
        let action = g.packet(args.clone(), ask);
        let r = lab.call(&action);
        assert!(r["ok"] == true && r["result"]["ok"] == true && r["result"]["output"]["exit_code"] == 0, "{r}");
        assert!(r["result"]["output"]["stdout"].as_str().unwrap().contains("blackfox_fixture"));
        let runs = lab.fake.ran().len();
        assert_eq!(lab.call(&action)["denied"], false);
        for bad in [set(args.clone(), "timeout", 4), set(args.clone(), "timeout", 1801), set(args.clone(), "timeout", "20"), set(args.clone(), "shell", "zsh"),
                    set(args.clone(), "command", " "), set(args.clone(), "command", "echo\0"), set(args.clone(), "cwd", "C:/")] {
            lab.refused(lab.call(&g.packet(bad, true)));
        }
        assert_eq!(lab.call(&g.revoke())["ok"], true);
        lab.refused(lab.call(&g.packet(args, ask)));
        assert_eq!(lab.fake.ran().len(), runs, "ни один отказ не запустил команду");
    }
}

#[test]
fn system_command_works_with_large_binary_outside_exchange() {
    let lab = Lab::new();
    let g = lab.issue(r#"area:{"kind":"machine","path":"","confirm":[]}"#, &["system_command"]);
    let (from, to) = (lab.selected().join("large.bin"), lab.base.join("copy.bin"));
    std::fs::write(&from, vec![7u8; 1048704]).unwrap();
    lab.with_powershell();
    let quoted = |p: &Path| p.display().to_string().replace('\'', "''");
    let script = format!("$b=[IO.File]::ReadAllBytes('{}'); $b[0]=123; [IO.File]::WriteAllBytes('{}',$b); Write-Output $b.Length", quoted(&from), quoted(&to));
    let r = lab.run(&g, command("powershell", &script));
    assert_eq!(r["result"]["ok"], true, "{r}");
    assert!(r["result"]["output"]["stdout"].as_str().unwrap().contains("1048704"));
    let got = std::fs::read(&to).unwrap();
    assert!(got.len() == 1048704 && got[0] == 123 && got[1] == 7);
}

/// Поддельная система, в которой команда идёт, пока её не отпустят.
struct SlowHost {
    fake: Arc<FakeNodeHost>,
    state: Mutex<(bool, bool)>,
    changed: Condvar,
}

impl SlowHost {
    fn set(&self, f: impl Fn(&mut (bool, bool))) {
        f(&mut self.state.lock().unwrap());
        self.changed.notify_all();
    }
    fn wait(&self, f: impl Fn(&(bool, bool)) -> bool) {
        let g = self.state.lock().unwrap();
        let (_g, t) = self.changed.wait_timeout_while(g, Duration::from_secs(20), |s| !f(s)).unwrap();
        assert!(!t.timed_out());
    }
}

impl NodeHost for SlowHost {
    fn run(&self, _: &[String], _: Duration, _: Option<&Path>, _: Env, _: Option<&[u8]>) -> Output {
        self.set(|s| s.0 = true);
        self.wait(|s| s.1);
        Output { stdout: b"done".to_vec(), ..Default::default() }
    }
    fn spawn(&self, a: &[String], b: Option<&Path>, c: &Path, d: Env) -> std::io::Result<u32> {
        self.fake.spawn(a, b, c, d)
    }
    fn alive(&self, pid: u32) -> bool {
        self.fake.alive(pid)
    }
    fn kill_tree(&self, pid: u32) -> (bool, String) {
        self.fake.kill_tree(pid)
    }
    fn processes(&self) -> Vec<Proc> {
        vec![]
    }
    fn which(&self, name: &str) -> Option<PathBuf> {
        self.fake.which(name)
    }
    fn gui(&self, a: &str, b: &Value) -> Value {
        self.fake.gui(a, b)
    }
    fn keep_awake(&self, on: bool) -> Result<&'static str, String> {
        self.fake.keep_awake(on)
    }
    fn restart_self(&self, a: &Path, b: &[String], c: &[(String, String)]) -> std::io::Result<()> {
        self.fake.restart_self(a, b, c)
    }
    fn exit(&self, code: i32) {
        self.fake.exit(code)
    }
}

#[test]
fn revoke_and_halt_are_not_blocked_by_a_running_command() {
    let fake = Arc::new(FakeNodeHost::new());
    let slow = Arc::new(SlowHost { fake: fake.clone(), state: Default::default(), changed: Condvar::new() });
    let lab = Lab::with(fake, Some(slow.clone()));
    let g = lab.issue(r#"area:{"kind":"machine","path":"","confirm":[]}"#, &["system_command"]);
    let first = g.packet(command("cmd", "echo test"), false);
    std::thread::scope(|s| {
        let running = s.spawn(|| lab.call(&first));
        slow.wait(|s| s.0);
        let t = Instant::now();
        assert_eq!(lab.call(&first)["denied"], false, "принятая команда не запускается второй раз");
        lab.halt("/halt");
        lab.refused(lab.run(&g, command("cmd", "echo test")));
        lab.halt("/resume");
        assert_eq!(lab.call(&g.revoke())["ok"], true);
        lab.refused(lab.run(&g, command("cmd", "echo test")));
        assert!(t.elapsed() < Duration::from_secs(15));
        slow.set(|s| s.1 = true);
        let r = running.join().unwrap();
        assert!(r["ok"] == true && r["result"]["output"]["stdout"] == "done", "{r}");
    });
}

#[test]
fn timed_out_command_is_reported_as_such() {
    let fake = Arc::new(FakeNodeHost::new());
    fake.replies.lock().unwrap().push(("cmd.exe".into(), Output { code: -1, timed_out: true, stdout: b"part".to_vec(), ..Default::default() }));
    let lab = Lab::with(fake, None);
    let g = lab.issue(r#"area:{"kind":"machine","path":"","confirm":[]}"#, &["system_command"]);
    let r = lab.run(&g, command("cmd", "echo x"));
    assert!(r["ok"] == true && r["result"]["ok"] == false && r["result"]["output"]["timed_out"] == true && r["result"]["output"]["stdout"] == "part", "{r}");
}

// ------------------------------------------------------------------ файлы блоками

#[test]
fn binary_blocks_resume_and_separate_permissions() {
    let mut lab = Lab::new();
    let g = lab.files_grant(&["file_create", "file_read"]);
    let content: Vec<u8> = (0..256 * 1025).map(|i| (i % 256) as u8).collect();
    let up = id();
    let file = lab.selected().join(".example.bin");
    let spool = lab.state().join("uploads").join(format!("{up}.part"));
    let block = |at: usize| set(upload("file_create", ".example.bin", &content, at..(at + 16384).min(content.len()), None), "upload", up.clone());
    lab.refused(lab.run(&g, block(16384)));
    for at in (0..content.len()).step_by(16384) {
        let args = block(at);
        let r = lab.run(&g, args.clone());
        assert_eq!(r["ok"], true, "{r}");
        if at > 0 {
            continue;
        }
        let other = Grant(g.with(json!({"grant": id(), "subject": "3".repeat(64)})));
        assert_eq!(lab.call(&other.0)["ok"], true);
        lab.refused(lab.run(&other, args.clone()));
        lab.refused(lab.run(&g, set(args.clone(), "path", "other.bin")));
        lab.refused(lab.run(&g, set(args.clone(), "total", content.len() + 1)));
        lab.refused(lab.run(&g, block(32768)));
        // сбой до первого блока: запись есть, файл пуст
        std::fs::write(&spool, b"").unwrap();
        lab.amend("uploads", &up, |v| v["state"] = json!("initializing"));
        assert_eq!(lab.run(&g, args.clone())["ok"], true);
        // сбой посреди блока
        std::fs::OpenOptions::new().write(true).open(&spool).unwrap().set_len(100).unwrap();
        let again = lab.run(&g, args.clone());
        assert!(again["ok"] == true && again["result"]["next_offset"] == 16384, "{again}");
        let altered = set(set(args, "data", b64(&[b'x'; 16384])), "chunk_sha256", sha256_hex(&[b'x'; 16384]));
        lab.refused(lab.run(&g, altered));
        // непустой файл на месте неначатой передачи — исход неизвестен
        lab.amend("uploads", &up, |v| v["state"] = json!("initializing"));
        assert_eq!(lab.run(&g, block(0))["denied"], false);
        lab.amend("uploads", &up, |v| v["state"] = json!("receiving"));
    }
    assert!(std::fs::read(&file).unwrap() == content && !spool.exists());
    let whole = sha256_hex(&content);
    let first = lab.run(&g, read_args(".example.bin"))["result"].clone();
    assert!(first["version"] == whole && first["size"] == content.len() && first["next_offset"] == 16384);
    let at = |offset: usize, version: &str| set(set(read_args(".example.bin"), "offset", offset), "version", version);
    let second = lab.run(&g, at(16384, &whole))["result"].clone();
    assert!(second["data"] == b64(&content[16384..32768]) && second["chunk_sha256"] == sha256_hex(&content[16384..32768]));
    assert_eq!(lab.run(&g, at(content.len() + 5, &whole))["result"]["data"], "");
    // правка с возвращённым временем изменения тоже замечается
    let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
    let mut changed = content.clone();
    changed[40000] ^= 1;
    std::fs::write(&file, &changed).unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(mtime).unwrap();
    lab.refused(lab.run(&g, at(32768, &whole)));
    std::fs::write(&file, &content).unwrap();
    lab.refused(lab.run(&g, json!({"op": "file_delete", "path": ".example.bin", "expected": whole})));
    assert_eq!(lab.call(&g.revoke())["ok"], true);
    lab.refused(lab.run(&g, read_args(".example.bin")));
}

#[test]
fn binary_change_and_delete_require_exact_version() {
    let lab = Lab::new();
    let file = lab.selected().join("sample.bin");
    let (old, new) = (&b"before\0"[..], &b"after\xff"[..]);
    std::fs::write(&file, old).unwrap();
    std::fs::write(format!("{}:note", file.display()), "поток").unwrap();
    let g = lab.files_grant(&["file_change", "file_delete"]);
    lab.refused(lab.run(&g, upload("file_change", "sample.bin", new, 0..new.len(), Some(b"wrong"))));
    let missing = lab.run(&g, upload("file_change", "missing.bin", new, 0..new.len(), Some(old)));
    assert_eq!(missing["ok"], false);
    let r = lab.run(&g, upload("file_change", "sample.bin", new, 0..new.len(), Some(old)));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), new);
    assert_eq!(std::fs::read_to_string(format!("{}:note", file.display())).unwrap(), "поток", "замена сохраняет потоки и права");
    let delete = |v: &[u8]| json!({"op": "file_delete", "path": "sample.bin", "expected": sha256_hex(v)});
    lab.refused(lab.run(&g, delete(old)));
    assert_eq!(std::fs::read(&file).unwrap(), new);
    assert_eq!(lab.run(&g, delete(new))["result"], json!({"deleted": true, "sha256": sha256_hex(new)}));
    assert!(std::fs::read_dir(lab.selected()).unwrap().next().is_none());
    std::fs::create_dir(lab.selected().join("folder")).unwrap();
    assert_eq!(lab.run(&g, json!({"op": "file_delete", "path": "folder", "expected": "0".repeat(64)}))["ok"], false);
    assert!(lab.selected().join("folder").is_dir());
}

#[test]
fn upload_can_calculate_hash_without_shell() {
    let lab = Lab::new();
    let g = lab.files_grant(&["file_create"]);
    let payload = b"fixture\0\xff";
    lab.refused(lab.run(&g, read_args("file.bin")));
    let sha = lab.run(&g, json!({"op": "file_hash", "data": b64(payload)}))["result"]["sha256"].clone();
    assert_eq!(sha, sha256_hex(payload));
    for bad in [json!("###"), json!(b64(&[0; 16385])), json!(1)] {
        lab.refused(lab.run(&g, json!({"op": "file_hash", "data": bad})));
    }
    let args = set(set(upload("file_create", "file.bin", payload, 0..9, None), "sha256", ""), "chunk_sha256", sha);
    for (k, v) in [("chunk_sha256", json!("0".repeat(64))), ("total", json!(3)), ("total", json!(-1)), ("offset", json!(i64::MAX)), ("finish", json!(1)),
                   ("upload", json!("../../x")), ("sha256", json!("zz")), ("data", json!("не base64"))] {
        lab.refused(lab.run(&g, set(args.clone(), k, v)));
    }
    let r = lab.run(&g, args.clone());
    assert!(r["ok"] == true && r["result"]["sha256"] == sha256_hex(payload), "{r}");
    assert_eq!(lab.run(&g, args.clone())["result"], r["result"], "повтор завершения сообщает тот же итог");
    lab.refused(lab.run(&g, set(args, "finish", false)));
    lab.refused(lab.run(&g, upload("file_create", "file.bin", b"other", 0..5, None)));
    assert_eq!(std::fs::read(lab.selected().join("file.bin")).unwrap(), payload);
    // без файловых прав хэш недоступен
    lab.refused(lab.run(&lab.notes_grant(), json!({"op": "file_hash", "data": ""})));
}

#[test]
fn revocation_cancels_partial_upload() {
    let lab = Lab::new();
    let g = lab.files_grant(&["file_create"]);
    let args = set(upload("file_create", "file.bin", b"first-part", 0..5, None), "sha256", "");
    assert_eq!(lab.run(&g, args.clone())["ok"], true);
    let spool = lab.state().join("uploads").join(format!("{}.part", args["upload"].as_str().unwrap()));
    assert!(spool.exists());
    assert_eq!(lab.call(&g.revoke())["ok"], true);
    assert!(!spool.exists() && !lab.selected().join("file.bin").exists());
    lab.refused(lab.run(&g, args));
}

#[test]
fn create_confirmation_binds_exact_block() {
    let lab = Lab::new();
    let g = lab.issue(&area("directory", &lab.selected(), json!({"wide": true, "confirm": ["file_create"]})), &["file_create"]);
    let args = upload("file_create", "file.bin", b"fixture", 0..7, None);
    lab.refused(lab.run(&g, args.clone()));
    let approved = g.packet(args.clone(), true);
    lab.refused(lab.call(&set(approved.clone(), "args", set(args, "path", "other.bin"))));
    assert_eq!(lab.call(&approved)["ok"], true);
    assert_eq!(std::fs::read(lab.selected().join("file.bin")).unwrap(), b"fixture");
    assert_eq!(std::fs::read_dir(lab.selected()).unwrap().count(), 1);
}

#[test]
fn change_does_not_overwrite_concurrent_edit() {
    let lab = Lab::new();
    let file = lab.selected().join("file.bin");
    std::fs::write(&file, b"original").unwrap();
    let g = lab.files_grant(&["file_change"]);
    let first = upload("file_change", "file.bin", b"replacement", 0..5, Some(b"original"));
    assert_eq!(lab.run(&g, first.clone())["ok"], true);
    std::fs::write(&file, b"concurrent edit").unwrap();
    let last = set(upload("file_change", "file.bin", b"replacement", 5..11, Some(b"original")), "upload", first["upload"].clone());
    lab.refused(lab.run(&g, last));
    assert_eq!(std::fs::read(&file).unwrap(), b"concurrent edit");
}

#[test]
fn unknown_outcome_of_finalization_is_not_replayed() {
    let mut lab = Lab::new();
    let g = lab.files_grant(&["file_create"]);
    let args = set(upload("file_create", "file.bin", b"fixture", 0..7, None), "finish", false);
    assert_eq!(lab.run(&g, args.clone())["ok"], true);
    lab.amend("uploads", args["upload"].as_str().unwrap(), |v| v["state"] = json!("committing"));
    let r = lab.run(&g, set(args, "finish", true));
    assert!(r["ok"] == false && r["denied"] == false, "{r}");
    assert!(!lab.selected().join("file.bin").exists());
}

#[test]
fn file_rights_do_not_reach_agent_state() {
    let lab = Lab::new();
    let g = lab.issue(r#"area:{"kind":"machine","path":"","wide":true,"confirm":[]}"#, &FILES);
    let exe = std::env::current_exe().unwrap();
    for file in [lab.state().join("grants.jsonl"), lab.base.join(r"agent\creds.v2.json"), lab.base.join(r"agent\agent.json"), exe] {
        let p = posix(&file);
        lab.refused(lab.run(&g, read_args(&p)));
        lab.refused(lab.run(&g, json!({"op": "file_delete", "path": p, "expected": "0".repeat(64)})));
        lab.refused(lab.run(&g, upload("file_create", &p, b"x", 0..1, None)));
    }
    assert!(lab.base.join(r"agent\creds.v2.json").exists());
}

// ------------------------------------------------------------------ модели

/// Наименьший GGUF, который принимает планировщик загрузчика.
fn gguf(path: &Path, note: &str) {
    let s = |t: &str| [&(t.len() as u64).to_le_bytes()[..], t.as_bytes()].concat();
    let mut b = [&b"GGUF"[..], &3u32.to_le_bytes(), &0u64.to_le_bytes(), &3u64.to_le_bytes()].concat();
    b.extend([s("general.architecture"), 8u32.to_le_bytes().to_vec(), s("llama")].concat());
    b.extend([s("general.name"), 8u32.to_le_bytes().to_vec(), s(note)].concat());
    b.extend([s("llama.block_count"), 4u32.to_le_bytes().to_vec(), 2u32.to_le_bytes().to_vec()].concat());
    b.resize(b.len().max(1 << 20), 0);
    std::fs::write(path, b).unwrap();
}

fn model_stand() -> (Lab, PathBuf) {
    let fake = Arc::new(FakeNodeHost::new());
    fake.reply("llama-server", 0, "--port --host --no-mmap --mlock --load-mode");
    let lab = Lab::with(fake, None);
    let engine = lab.base.join(r"agent\lmstudio\extensions\backends\llama-server.exe");
    std::fs::create_dir_all(engine.parent().unwrap()).unwrap();
    std::fs::write(&engine, b"").unwrap();
    let models = lab.node.cfg.models_dir.clone();
    std::fs::create_dir_all(&models).unwrap();
    (lab, models)
}

#[test]
fn loads_only_confirmed_installed_version_and_stops_exact_instance() {
    let (lab, models) = model_stand();
    let g = lab.notes_grant();
    let file = models.join("fixture.gguf");
    gguf(&file, "one");
    gguf(&models.join("split-00001-of-00002.gguf"), "part");
    std::fs::hard_link(&file, models.join("linked.gguf")).unwrap();
    assert_eq!(lab.run(&g, json!({"op": "model_catalog"}))["result"]["models"], json!([]), "файл с жёсткой ссылкой не предлагается");
    std::fs::remove_file(models.join("linked.gguf")).unwrap();
    let catalog = lab.run(&g, json!({"op": "model_catalog"}))["result"]["models"].clone();
    assert!(catalog.as_array().unwrap().len() == 1 && catalog[0]["model"] == "fixture.gguf", "{catalog}");
    let args = json!({"op": "load_model", "model": "fixture.gguf", "version": catalog[0]["version"]});
    lab.refused(lab.run(&g, args.clone()));
    for bad in [set(args.clone(), "port", 1238), set(args.clone(), "model", "other.gguf"), set(args.clone(), "model", "../fixture.gguf"),
                set(args.clone(), "version", "0".repeat(64)), set(args.clone(), "model", "split-00001-of-00002.gguf")] {
        lab.refused(lab.confirmed(&g, bad));
    }
    assert!(lab.fake.spawned().is_empty());
    let load = g.packet(args.clone(), true);
    let r = lab.call(&load)["result"].clone();
    assert!(r["state"] == "loading" && r["model"] == "fixture.gguf" && r["port"].as_u64().unwrap() >= 1237, "{r}");
    assert_eq!(lab.call(&load)["denied"], false);
    let cmd = lab.fake.spawned();
    assert_eq!(cmd.len(), 1);
    let flag = |name: &str| cmd[0].iter().position(|a| a == name).map(|i| cmd[0][i + 1].clone()).unwrap_or_default();
    assert!(cmd[0][0].ends_with("llama-server.exe") && flag("--host") == "127.0.0.1" && flag("--alias") == "blackfox-managed", "{cmd:?}");
    assert!(cmd[0].iter().any(|a| a.ends_with("fixture.gguf")));

    // остановка — только этого запуска
    let running = |lab: &Lab| lab.run(&g, json!({"op": "status"}))["result"]["models"].clone();
    let one = running(&lab)[0].clone();
    assert!(one["model"] == "blackfox-managed" && one["port"] == r["port"] && one["state"] == "loading", "{one}");
    assert_eq!(running(&lab)[0]["instance"], one["instance"]);
    let stop = |i: &Value| json!({"op": "stop_model", "instance": i});
    lab.refused(lab.confirmed(&g, stop(&json!(id()))));
    lab.refused(lab.run(&g, stop(&one["instance"])));
    assert!(!lab.fake.calls().iter().any(|c| matches!(c, Call::Kill(_))));
    let first_stop = g.packet(stop(&one["instance"]), true);
    let late_stop = g.packet(stop(&one["instance"]), true);
    let stopped = lab.call(&first_stop);
    assert_eq!(stopped["result"], json!({"port": r["port"], "state": "stopped"}), "{stopped}");
    assert_eq!(running(&lab), json!([]));
    // новая модель на том же порту — другой запуск: старое подтверждение её не остановит
    assert_eq!(lab.confirmed(&g, args.clone())["ok"], true);
    let two = running(&lab)[0].clone();
    assert!(two["port"] == one["port"] && two["instance"] != one["instance"], "{one} {two}");
    lab.refused(lab.call(&late_stop));
    assert_eq!(running(&lab)[0]["instance"], two["instance"]);

    // файл изменился — прежнее подтверждение версии не действует
    std::thread::sleep(Duration::from_millis(20));
    gguf(&file, "two");
    lab.refused(lab.confirmed(&g, args));
    assert_eq!(lab.fake.spawned().len(), 2);
}

#[test]
fn load_without_engine_is_refused() {
    let lab = Lab::with(Arc::new(FakeNodeHost::new()), None);
    let g = lab.notes_grant();
    std::fs::create_dir_all(&lab.node.cfg.models_dir).unwrap();
    gguf(&lab.node.cfg.models_dir.join("fixture.gguf"), "one");
    let m = lab.run(&g, json!({"op": "model_catalog"}))["result"]["models"][0].clone();
    let r = lab.confirmed(&g, json!({"op": "load_model", "model": m["model"], "version": m["version"]}));
    assert!(r["denied"] == true && r["error"].as_str().unwrap().contains("загрузчик"), "{r}");
    assert!(lab.fake.spawned().is_empty());
}

// ------------------------------------------------------------------ запреты владельца узла

#[test]
fn halt_stops_everything_except_revoke() {
    let mut lab = Lab::new();
    let g = lab.notes_grant();
    let files = lab.files_grant(&["file_create"]);
    let partial = set(upload("file_create", "f.bin", b"abc", 0..1, None), "finish", false);
    assert_eq!(lab.run(&files, partial.clone())["ok"], true);
    lab.halt("/halt");
    assert_eq!(lab.describe()["operations"], json!([]));
    let stopped = |lab: &Lab| {
        for r in [lab.run(&g, json!({"op": "status"})), lab.run(&g, json!({"op": "read", "path": "hello.txt"})), lab.run(&files, partial.clone()),
                  lab.confirmed(&g, json!({"op": "write", "path": "new.txt", "text": "x", "expected": ""})), lab.try_issue("notes", &["read"]).1] {
            assert!(r["denied"] == true && r["error"].as_str().unwrap().contains("выключено"), "{r}");
        }
    };
    stopped(&lab);
    // остановка, включённая человеком на узле файлом, действует так же
    lab.halt("/resume");
    assert_eq!(lab.run(&g, json!({"op": "status"}))["ok"], true);
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(lab.base.join(format!(r"agent\halt.{}.json", lab.node.port())), r#"{"active": true, "by": "human"}"#).unwrap();
    stopped(&lab);
    assert_eq!(lab.call(&g.revoke())["ok"], true);
    lab.halt("/resume");
    lab.refused(lab.run(&g, json!({"op": "status"})));
    assert_eq!(lab.run(&files, partial)["ok"], true);
    assert!(!lab.notes().join("new.txt").exists());
    lab.restart();
    lab.refused(lab.run(&g, json!({"op": "status"})));
}

#[test]
fn owner_restrictions_apply_to_issued_grants() {
    let (lab, models) = model_stand();
    gguf(&models.join("fixture.gguf"), "one");
    let g = lab.notes_grant();
    let shell = lab.issue(r#"area:{"kind":"machine","path":"","confirm":[]}"#, &["system_command"]);
    let m = lab.run(&g, json!({"op": "model_catalog"}))["result"]["models"][0].clone();
    let load = json!({"op": "load_model", "model": m["model"], "version": m["version"]});
    let ops = || -> HashSet<String> { serde_json::from_value(lab.describe()["operations"].clone()).unwrap() };

    lab.restrict(&["llama"]);
    assert!(ops().contains("read") && !ops().contains("load_model") && !ops().contains("stop_model"));
    lab.refused(lab.try_issue("notes", &ALL_DOC).1);
    lab.refused(lab.confirmed(&g, load.clone()));
    lab.refused(lab.confirmed(&g, json!({"op": "stop_model", "instance": id()})));
    lab.restrict(&["shell"]);
    assert!(ops().contains("load_model") && !ops().contains("system_command"));
    lab.refused(lab.run(&shell, command("cmd", "echo x")));
    lab.refused(lab.try_issue(r#"area:{"kind":"machine","path":""}"#, &["system_command"]).1);
    lab.restrict(&[]);
    lab.node.set_no_shell(true);
    assert!(!ops().contains("system_command"));
    lab.refused(lab.run(&shell, command("cmd", "echo x")));
    lab.node.set_no_shell(false);
    lab.restrict(&["managed"]);
    assert!(ops().is_empty());
    lab.refused(lab.run(&g, json!({"op": "status"})));
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(lab.base.join(r"agent\agent.json"), "{не читается").unwrap();
    lab.refused(lab.run(&g, json!({"op": "status"})));
    assert!(lab.fake.spawned().is_empty() && lab.fake.ran().is_empty(), "{:?}", lab.fake.calls());
    assert_eq!(lab.call(&g.revoke())["ok"], true);
}

/// Отпечаток совпадает с `node_agent.managed_digest` (значение посчитано Python-агентом).
#[test]
fn digest_matches_python() {
    let v = json!(["узел", {"b": 1, "a": "x\"\n\u{2028}\u{7f}/\\", "я": [true, null]}]);
    assert_eq!(digest(&v), "8d2fa02bcbe4b8e24749c85191b0828e6442ee02b474bd321eeade036d5c923f");
}
