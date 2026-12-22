//! Цель управляемого доступа «Этот хаб» (agentlib.ManagedTarget в процессе хаба): свой журнал разрешений и правила,
//! независимые от проверок хаба. Журнал — `<data>/managed-access/grants.redb` (у Python — grants.sqlite3: разрешения
//! недолговечны, после перехода прежние честно считаются отсутствующими).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use base64::Engine;
use bf_db::{Db, Read};
use serde_json::{json, Map, Value};

use super::managed::{self as mp, digest, is_file_op, is_hex, is_mutation};
use super::managed_fs::{self as mfs, not_found, verr, Dir, MErr, Meta, R};
use super::sv;
use crate::util::now;

type FileKey = (u64, u64, u64, i128, i128);

pub struct HostTarget {
    pub identity: String,
    state: PathBuf,
    device: String,
    workspace: PathBuf,
    protected: Vec<PathBuf>,
    blocked: Box<dyn Fn() -> bool + Send + Sync>,
    lock: Mutex<()>,
    cache: Mutex<HashMap<FileKey, String>>,
    db: Mutex<Option<Db>>,
}

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `device_fingerprint(salt)`: отпечаток машины (machine-id / MachineGuid) с солью.
pub fn device_fingerprint(salt: &str) -> String {
    let mut mid = String::new();
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("reg");
        c.args([
            "query",
            r"HKLM\SOFTWARE\Microsoft\Cryptography",
            "/v",
            "MachineGuid",
        ]);
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        if let Some(out) = crate::net::run_timeout(c, std::time::Duration::from_secs(5)) {
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            if let Some(line) = text.lines().find(|l| l.contains("MachineGuid")) {
                mid = line.split_whitespace().last().unwrap_or("").to_string();
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("ioreg");
        c.args(["-rd1", "-c", "IOPlatformExpertDevice"]);
        if let Some(out) = crate::net::run_timeout(c, std::time::Duration::from_secs(5)) {
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            if let Some(i) = text.find("\"IOPlatformUUID\"") {
                mid = text[i..].split('"').nth(3).unwrap_or("").to_string();
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for p in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
            if let Ok(s) = std::fs::read_to_string(p) {
                mid = s.trim().to_string();
                break;
            }
        }
    }
    if mid.is_empty() {
        mid = format!("node-{}", crate::net::hostname());
    }
    mp::sha_hex(format!("{mid}|{salt}").as_bytes())
}

fn home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn resolved(p: &Path) -> PathBuf {
    std::fs::canonicalize(p)
        .map(strip_verbatim)
        .unwrap_or_else(|_| absolute(p))
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `\\?\C:\x` -> `C:\x` (как Path.resolve).
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}

fn unc(p: &Path) -> bool {
    let s = p.to_string_lossy();
    s.starts_with(r"\\") || s.starts_with("//")
}

/// Части пути без корня (Path.parts[1:]).
fn tail_parts(p: &Path) -> Vec<String> {
    p.components()
        .filter(|c| {
            matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::ParentDir
            )
        })
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect()
}

fn anchor(p: &Path) -> String {
    let mut out = String::new();
    for c in p.components() {
        match c {
            std::path::Component::Prefix(x) => out.push_str(&x.as_os_str().to_string_lossy()),
            std::path::Component::RootDir => {
                out.push(std::path::MAIN_SEPARATOR);
                break;
            }
            _ => break,
        }
    }
    out
}

fn private(part: &str) -> bool {
    part.starts_with('.') || mp::PRIVATE.contains(&part.to_lowercase().as_str())
}

fn ident_of(v: &Value) -> Vec<u64> {
    v.as_array()
        .map(|a| a.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default()
}

impl HostTarget {
    pub fn new(
        identity: String,
        state: PathBuf,
        workspace: PathBuf,
        protected: &[PathBuf],
        blocked: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> HostTarget {
        let mut prot: Vec<PathBuf> = protected.iter().map(|p| resolved(p)).collect();
        prot.push(resolved(&state));
        HostTarget {
            device: device_fingerprint(&format!("managed-target-v1:{identity}")),
            identity,
            state,
            workspace: absolute(&workspace),
            protected: prot,
            blocked,
            lock: Mutex::new(()),
            cache: Mutex::new(HashMap::new()),
            db: Mutex::new(None),
        }
    }

    fn protected_hit(&self, p: &Path) -> bool {
        self.protected.iter().any(|x| mfs::under(p, x))
    }

    fn with_db<T>(&self, f: impl FnOnce(&Db) -> R<T>) -> R<T> {
        let mut g = lk(&self.db);
        if g.is_none() {
            std::fs::create_dir_all(&self.state)?;
            *g = Some(
                Db::open(self.state.join("grants.redb"))
                    .map_err(|e| MErr::Io(std::io::Error::other(e.to_string())))?,
            );
        }
        f(g.as_ref().unwrap())
    }

    fn get(&self, table: &str, key: &str) -> R<Option<Value>> {
        self.with_db(|db| db.read(|r| r.get(table, key)).map_err(dberr))
    }

    fn put(&self, table: &str, key: &str, v: &Value) -> R<()> {
        self.with_db(|db| db.write(|w| w.put(table, key, v)).map_err(dberr))
    }

    /// `folder(scope, path)`: папка разрешения.
    pub fn folder(&self, scope: &str, path: &[String]) -> R<PathBuf> {
        if let Some(raw) = scope.strip_prefix("area:") {
            let Ok(area) = serde_json::from_str::<Value>(raw) else {
                return verr("Некорректная область разрешения");
            };
            if !mp::area_shape_ok(&area) {
                return verr("Некорректная область разрешения");
            }
            let kind = area["kind"].as_str().unwrap_or("");
            if kind == "exchange" {
                let Some(p) = area["path"].as_str() else {
                    return verr("Недопустимый путь в рабочей области");
                };
                return self.folder(p, path);
            }
            if kind != "directory" {
                return verr("Некорректная область разрешения");
            }
            let Some(value) = area["path"]
                .as_str()
                .filter(|v| !v.is_empty() && v.chars().count() <= 1024)
            else {
                return verr("Выберите существующую абсолютную папку");
            };
            let root = PathBuf::from(value);
            if !root.is_absolute() || unc(&root) || tail_parts(&root).iter().any(|p| p == "..") {
                return verr("Нужен абсолютный локальный путь без ссылок");
            }
            if self.protected_hit(&root) {
                return verr("Защищённые данные агента недоступны");
            }
            let wide = area.get("wide") == Some(&json!(true));
            if !wide && tail_parts(&root).iter().any(|p| private(p)) {
                return verr("Эта папка закрыта для инструментов");
            }
            if !wide
                && self
                    .protected
                    .iter()
                    .any(|p| mfs::under(&root, p) || mfs::under(p, &root))
            {
                return verr("Эта папка пересекается с защищёнными данными");
            }
            let mut out = root;
            out.extend(path);
            return Ok(out);
        }
        let root = self.workspace.clone();
        let temp = resolved(&std::env::temp_dir());
        let export: Vec<String> = if !mfs::same_path(&root, &temp) && mfs::under(&root, &temp) {
            tail_parts(&root).split_off(tail_parts(&temp).len())
        } else {
            tail_parts(&root)
        };
        let parts = tail_parts(&root);
        let system_dir = !cfg!(windows)
            && parts.first().is_some_and(|p| {
                [
                    "bin", "boot", "dev", "etc", "lib", "lib64", "proc", "run", "sbin", "sys",
                    "usr", "System", "Library",
                ]
                .contains(&p.as_str())
            });
        let h = home();
        let bad = system_dir
            || mfs::same_path(&root, &temp)
            || parts.len() < 2
            || unc(&root)
            || mfs::same_path(&root, &h)
            || h.ancestors().skip(1).any(|a| mfs::same_path(&root, a))
            || self
                .protected
                .iter()
                .any(|p| mfs::under(&root, p) || mfs::under(p, &root))
            || export.iter().any(|s| private(s));
        if bad {
            return verr(
                "Владелец машины должен выбрать отдельную рабочую папку вне системных путей",
            );
        }
        let sub = mp::parts(&json!(scope), true).map_err(MErr::Value)?;
        let mut out = root;
        out.extend(sub);
        out.extend(path);
        Ok(out)
    }

    /// `policy_load` агента машины хаба (agent.json рядом с агентом): «llama» в restrict закрывает загрузчик моделей.
    fn loader_restricted(&self) -> bool {
        let Some(data) = self.state.parent() else {
            return false;
        };
        let Ok(text) = std::fs::read_to_string(data.join("local_agent").join("agent.json")) else {
            return false;
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(v) => v
                .get("restrict")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|x| x == "llama")),
            Err(_) => true,
        }
    }

    pub fn available_ops(&self) -> Vec<&'static str> {
        if (self.blocked)() {
            return vec![];
        }
        let no_shell = std::env::var_os("BLACKFOX_NO_SHELL").is_some_and(|v| !v.is_empty());
        let restricted_loader = self.loader_restricted();
        mp::OPS
            .iter()
            .map(|(k, _)| *k)
            .filter(|k| !(no_shell && *k == "system_command"))
            .filter(|k| !(restricted_loader && matches!(*k, "load_model" | "stop_model")))
            .collect()
    }

    /// `handle(body)`: ответ {"ok", "result"} или {"ok": false, "error", "denied"}.
    pub fn handle(&self, body: &Value) -> Value {
        let mut guard = Some(lk(&self.lock));
        let out = self.handle_locked(body, &mut guard);
        drop(guard);
        match out {
            Ok(v) => v,
            Err(MErr::Unknown(m)) => json!({"ok": false, "error": m, "denied": false}),
            Err(MErr::Value(m)) => {
                json!({"ok": false, "error": crate::util::clip(&m, 260), "denied": true})
            }
            Err(MErr::Io(_)) => {
                json!({"ok": false, "error": "Файл, область или хранилище недоступны", "denied": false})
            }
        }
    }

    fn handle_locked<'a>(
        &'a self,
        body: &Value,
        guard: &mut Option<MutexGuard<'a, ()>>,
    ) -> R<Value> {
        if !body.is_object() || body.get("target") != Some(&json!(self.identity)) {
            return verr("Подписанная команда адресована другой машине");
        }
        let method = body.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "describe" {
            return Ok(
                json!({"ok": true, "result": {"protocol": 1, "agent": mp::AGENT_VERSION,
                "operations": self.available_ops(), "volumes": mfs::volumes(), "confirmation_policy": true,
                "platform": platform(), "elevated": mfs::elevated()}}),
            );
        }
        let gid = body
            .get("grant")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !matches!(method, "issue" | "revoke" | "use") || !is_hex(&gid, 32) {
            return verr("Недействительное разрешение");
        }
        let owner = body
            .get("owner")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let subject = body
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !is_hex(&owner, 64) || !is_hex(&subject, 64) {
            return verr("Отсутствует удостоверенная учётная запись или исполнитель");
        }
        if method != "revoke" && (self.blocked)() {
            return verr("Управление выключено владельцем машины");
        }
        let row = self.get("grants", &gid)?;
        if let Some(r) = &row {
            if (r["owner"].as_str(), r["subject"].as_str())
                != (Some(owner.as_str()), Some(subject.as_str()))
            {
                return verr("Разрешение принадлежит другому аккаунту или исполнителю");
            }
        }
        if method == "revoke" {
            let mut rec = row
                .clone()
                .unwrap_or(json!({"owner": owner, "subject": subject, "body": "{}"}));
            rec["revoked"] = json!(1);
            self.put("grants", &gid, &rec)?;
            let pending: Vec<String> = self.with_db(|db| {
                db.write(|w| {
                    let mut ids = vec![];
                    for (k, mut v) in w.scan("uploads")? {
                        if v["grant_id"] == json!(gid)
                            && matches!(v["state"].as_str(), Some("initializing" | "receiving"))
                        {
                            v["state"] = json!("revoked");
                            w.put("uploads", &k, &v)?;
                            ids.push(k);
                        }
                    }
                    Ok(ids)
                })
                .map_err(dberr)
            })?;
            for id in pending {
                let _ = std::fs::remove_file(self.state.join("uploads").join(format!("{id}.part")));
            }
            return Ok(json!({"ok": true}));
        }
        if method == "issue" {
            return self.issue(body, &gid, &owner, &subject, row.as_ref());
        }
        let Some(row) = row.filter(|r| r["revoked"] != json!(1)) else {
            return verr("Разрешение отозвано или отсутствует на этой машине");
        };
        let spec: Value =
            serde_json::from_str(row["body"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
        let scope = spec["scope"].as_str().unwrap_or("").to_string();
        let area = mp::area_of(&scope);
        let machine = area
            .as_ref()
            .is_some_and(|a| matches!(a["kind"].as_str(), Some("machine" | "volume")));
        let args =
            mp::args(body.get("args").unwrap_or(&Value::Null), machine).map_err(MErr::Value)?;
        let op = args["op"].as_str().unwrap_or("").to_string();
        if spec["device"] != json!(self.device) {
            return verr("Разрешение выдано на другой машине. Требуется новая выдача.");
        }
        let ops: Vec<String> = spec["ops"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let file_any = ops.iter().any(|o| is_file_op(o));
        if spec["expires"].as_i64().unwrap_or(0) as f64 <= now()
            || (!ops.contains(&op) && !(op == "file_hash" && file_any))
        {
            return verr("Срок истёк или операция выходит за пределы разрешения");
        }
        let rid = body
            .get("request")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let at = body
            .get("at")
            .and_then(|v| v.as_i64().filter(|_| v.is_i64() || v.is_u64()));
        if !is_hex(&rid, 32) || at.is_none_or(|a| (now() - a as f64).abs() > 45.0) {
            return verr("Команда устарела");
        }
        let mut confirm =
            is_mutation(&op) || (machine && matches!(op.as_str(), "list" | "read" | "file_read"));
        if let Some(c) = area.as_ref().and_then(|a| a.get("confirm")) {
            confirm = c
                .as_array()
                .is_some_and(|l| l.iter().any(|x| x == &json!(op)));
        }
        let args_v = Value::Object(args.clone());
        if confirm {
            let proof = digest(&json!([self.identity, gid, owner, subject, rid, args_v]));
            let got = body
                .get("confirmation")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !bf_proto::util::ct_eq(proof.as_bytes(), got.as_bytes()) {
                return verr("Нет подтверждения владельца для этой операции");
            }
        }
        let tracked = confirm || is_mutation(&op);
        if tracked {
            if self.get("uses", &rid)?.is_some() {
                return Err(MErr::Unknown(
                    "Эта команда уже была принята. Сверьте её результат.".into(),
                ));
            }
            self.put(
                "uses",
                &rid,
                &json!({"grant_id": gid, "op": op, "state": "started"}),
            )?;
        }
        let no_shell = std::env::var_os("BLACKFOX_NO_SHELL").is_some_and(|v| !v.is_empty());
        if op == "system_command"
            && (area.as_ref().is_none_or(|a| a["kind"] != json!("machine")) || no_shell)
        {
            return verr("Системные команды отключены владельцем узла");
        }
        let result = if op == "file_hash" {
            let data = base64::engine::general_purpose::STANDARD
                .decode(args["data"].as_str().unwrap_or(""))
                .map_err(|_| MErr::Value("Некорректный блок".into()))?;
            json!({"sha256": mp::sha_hex(&data)})
        } else if op == "owner_action" {
            json!({"status": "owner_acknowledged", "message": "Владелец подтвердил получение запроса. Исполнение и результат нужно проверить отдельно."})
        } else if op == "system_command" {
            // Принятая команда может пережить разрешение, но отзыв остаётся доступен и закрывает следующие запросы.
            *guard = None;
            let out = crate::exec::run_shell(
                args["shell"].as_str().unwrap_or(""),
                args["command"].as_str().unwrap_or(""),
                args["timeout"].as_i64().unwrap_or(120),
            );
            *guard = Some(lk(&self.lock));
            out
        } else if matches!(
            op.as_str(),
            "status" | "disk" | "model_catalog" | "load_model" | "stop_model"
        ) {
            self.runtime(&args)?
        } else {
            self.file_op(&spec, &scope, area.as_ref(), machine, &args, &gid)?
        };
        if tracked {
            self.put(
                "uses",
                &rid,
                &json!({"grant_id": gid, "op": op, "state": "done"}),
            )?;
        }
        Ok(json!({"ok": true, "result": result}))
    }

    fn issue(
        &self,
        body: &Value,
        gid: &str,
        owner: &str,
        subject: &str,
        row: Option<&Value>,
    ) -> R<Value> {
        let ops: Option<Vec<String>> =
            body.get("operations")
                .and_then(Value::as_array)
                .and_then(|a| {
                    a.iter()
                        .map(|x| x.as_str().filter(|s| mp::is_op(s)).map(String::from))
                        .collect()
                });
        let expires = body.get("expires").and_then(|v| {
            if v.is_i64() || v.is_u64() {
                v.as_i64()
            } else {
                None
            }
        });
        let t = now();
        let (Some(ops), Some(expires)) = (ops, expires) else {
            return verr("Некорректные операции или срок разрешения");
        };
        if ops.is_empty()
            || ops.len() > mp::OPS.len()
            || !(t < expires as f64 && expires as f64 <= t + 86410.0)
        {
            return verr("Некорректные операции или срок разрешения");
        }
        let avail = self.available_ops();
        if !ops.iter().all(|o| avail.contains(&o.as_str())) {
            return verr("Владелец машины ограничил выбранные операции");
        }
        let scope_v = body.get("scope").cloned().unwrap_or(Value::Null);
        let scope = scope_v.as_str().unwrap_or("").to_string();
        let mut area: Option<Value> = None;
        if let Some(raw) = scope_v.as_str().and_then(|s| s.strip_prefix("area:")) {
            let Ok(a) = serde_json::from_str::<Value>(raw) else {
                return verr("Некорректная область разрешения");
            };
            let kind = a.get("kind").and_then(Value::as_str).unwrap_or("");
            if !mp::area_shape_ok(&a)
                || !matches!(kind, "exchange" | "directory" | "volume" | "machine")
                || !a["path"].is_string()
            {
                return verr("Некорректная область разрешения");
            }
            if a.get("wide").is_some_and(|w| w != &json!(true)) {
                return verr("Некорректная область файлов");
            }
            if let Some(c) = a.get("confirm") {
                let ok = c.as_array().is_some_and(|l| {
                    l.iter()
                        .all(|x| x.as_str().is_some_and(|s| ops.iter().any(|o| o == s)))
                        && (!ops.iter().any(|o| o == "owner_action")
                            || l.iter().any(|x| x == "owner_action"))
                });
                if !ok {
                    return verr("Некорректная политика подтверждений");
                }
            }
            if kind == "machine" && a["path"] != json!("") {
                return verr("Некорректная область машины");
            }
            if kind == "exchange" {
                mp::parts(&a["path"], true).map_err(MErr::Value)?;
            }
            if kind == "volume" {
                let v = PathBuf::from(a["path"].as_str().unwrap_or(""));
                let s = a["path"].as_str().unwrap_or("");
                if !v.is_absolute()
                    || unc(&v)
                    || !anchor_eq(s, &anchor(&v))
                    || !v.is_dir()
                    || !mfs::local_volume(&anchor(&v))
                {
                    return verr("Выберите существующий локальный том");
                }
            }
            area = Some(a);
        } else {
            mp::parts(&scope_v, true).map_err(MErr::Value)?;
        }
        if ops.iter().any(|o| is_file_op(o))
            && area
                .as_ref()
                .is_none_or(|a| a.get("wide") != Some(&json!(true)))
        {
            return verr("Поблочный доступ не был явно разрешён");
        }
        if ops.iter().any(|o| o == "system_command")
            && area.as_ref().is_none_or(|a| a["kind"] != json!("machine"))
        {
            return verr("Системные команды доступны только для области всей машины");
        }
        let mut sorted_ops = ops.clone();
        sorted_ops.sort();
        sorted_ops.dedup();
        let mut spec =
            json!({"ops": sorted_ops, "scope": scope, "expires": expires, "device": self.device});
        let kind = area
            .as_ref()
            .and_then(|a| a["kind"].as_str())
            .unwrap_or("")
            .to_string();
        if kind == "volume" {
            let p = PathBuf::from(area.as_ref().unwrap()["path"].as_str().unwrap_or(""));
            let dir = mfs::pin(&p, None)?;
            let m = dir.meta()?;
            spec["volume_identity"] = json!([m.dev, m.ino]);
        }
        let files = ops
            .iter()
            .any(|o| matches!(o.as_str(), "read" | "write" | "list") || is_file_op(o));
        if files && !matches!(kind.as_str(), "machine" | "volume") {
            let root = self.folder(&scope, &[])?;
            // Создаётся только отдельная папка обмена по умолчанию; вложенные выбираются из существующих.
            if !self.workspace.exists() {
                let _ = std::fs::create_dir(&self.workspace);
            }
            let dir = mfs::pin(&root, None)?;
            let m = dir.meta()?;
            spec["directory"] = json!([m.dev, m.ino]);
        }
        let encoded = mp::dumps_sorted(&spec);
        if let Some(r) = row {
            if r["revoked"] == json!(1) || r["body"] != json!(encoded) {
                return verr("Разрешение уже отозвано или было выдано с другими условиями");
            }
            return Ok(json!({"ok": true}));
        }
        self.put(
            "grants",
            gid,
            &json!({"owner": owner, "subject": subject, "body": encoded, "revoked": 0}),
        )?;
        Ok(json!({"ok": true}))
    }

    fn installed_models(&self) -> Vec<Value> {
        let root = home().join(".lmstudio").join("models");
        let mut rows = vec![];
        let mut stack = vec![root.clone()];
        let mut seen = 0;
        let shard_re = regex::Regex::new(r"-\d{5}-of-\d{5}\.gguf$").ok();
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    stack.push(p);
                    continue;
                }
                seen += 1;
                if seen > 400 {
                    break;
                }
                let Ok(rel) = p.strip_prefix(&root) else {
                    continue;
                };
                let rel = rel.to_string_lossy().replace('\\', "/");
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let shard = shard_re.as_ref().is_none_or(|r| r.is_match(&name));
                if !name.ends_with(".gguf") || shard || mp::parts(&json!(rel), false).is_err() {
                    continue;
                }
                let Some(parent) = p.parent() else { continue };
                let Ok(dir) = mfs::pin(parent, None) else {
                    continue;
                };
                let Some(fname) = p.file_name().map(|n| n.to_string_lossy().to_string()) else {
                    continue;
                };
                let Ok(m) = dir.stat_nofollow(&fname) else {
                    continue;
                };
                if !m.is_reg || m.nlink != 1 || m.reparse {
                    continue;
                }
                let version = digest(&json!([rel, m.dev, m.ino, m.size, (m.mtime_ns as i64)]));
                rows.push(json!({"model": rel, "version": version, "bytes": m.size}));
            }
        }
        rows
    }

    fn runtime(&self, args: &Map<String, Value>) -> R<Value> {
        let op = args["op"].as_str().unwrap_or("");
        match op {
            "model_catalog" => Ok(json!({"models": self.installed_models()})),
            "load_model" => self.load_model(args),
            "disk" => {
                let sample = if self.workspace.is_dir() {
                    &self.workspace
                } else {
                    &self.state
                };
                let (total, free) = mfs::disk(sample)?;
                Ok(json!({"total_bytes": total, "free_bytes": free}))
            }
            "stop_model" => self.stop_model(args),
            _ => {
                // status: запущенные экземпляры загрузчика моделей машины хаба
                let models = self.runtime_runs()?;
                Ok(json!({"agent": mp::AGENT_VERSION, "os": platform(),
                    "cores": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1), "models": models}))
            }
        }
    }

    /// узел хаба (агент машины хаба в процессе хаба) для действий загрузчика моделей
    fn local_app(&self) -> R<Arc<crate::app::App>> {
        crate::app::global().ok_or_else(|| MErr::Value("хаб не запущен".into()))
    }

    /// `runtime_start`/`runtime_status`/`runtime_stop` агента машины хаба (node_agent.tiered_* с local=True).
    fn agent_runtime(&self, action: &str, args: &Value, timeout: f64) -> R<Value> {
        let app = self.local_app()?;
        let out = crate::local_agent::run_action(&app, action, args, timeout);
        if !crate::util::truthy(out.get("ok")) {
            let msg = crate::util::py_str(out.get("error").unwrap_or(&Value::Null));
            return verr(&msg.chars().take(260).collect::<String>());
        }
        Ok(out.get("output").cloned().unwrap_or(json!({})))
    }

    /// Запущенные экземпляры загрузчика (status): id экземпляра хранится в журнале разрешений, как managed_instance в Python.
    fn runtime_runs(&self) -> R<Vec<Value>> {
        let out = self.agent_runtime("runtime_status", &json!({}), 30.0)?;
        let runs = out
            .get("runs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut models = vec![];
        for run in runs {
            let state = sv(&run, "state");
            if state == "stopped" || state == "error" {
                continue;
            }
            let port = crate::util::as_int(run.get("port")).unwrap_or(0);
            let instance = self.instance_of(port)?;
            let model = {
                let m = sv(&run, "model");
                let fallback = crate::util::py_str(
                    run.pointer("/plan/profile/model_path").unwrap_or(&Value::Null),
                );
                let src = if m.is_empty() { fallback } else { m };
                std::path::Path::new(&src)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or(src)
            };
            models.push(json!({"instance": instance, "model": model, "port": port, "state": state}));
        }
        Ok(models)
    }

    /// `managed_instance` экземпляра на порту: einmal созданный id не меняется.
    fn instance_of(&self, port: i64) -> R<String> {
        let key = format!("minst:{port}");
        if let Some(v) = self.get("minst", &key)? {
            return Ok(sv(&v, "id"));
        }
        let id = crate::util::uuid_hex();
        self.put("minst", &key, &json!({"id": id}))?;
        Ok(id)
    }

    /// `runtime` op=load_model: один файл GGUF из каталога ~/.lmstudio/models в штатный загрузчик на 127.0.0.1:1237.
    fn load_model(&self, args: &Map<String, Value>) -> R<Value> {
        let item = self
            .installed_models()
            .into_iter()
            .find(|m| m["model"] == args["model"] && m["version"] == args["version"]);
        let Some(item) = item else {
            return verr("Файл модели отсутствует или изменился. Обновите каталог.");
        };
        // Only the node's configured loader and its existing GGUF catalog: сначала проверка find_llama_server().
        let status = self.agent_runtime("runtime_status", &json!({}), 30.0)?;
        if !crate::util::truthy(status.get("engine_found")) {
            return verr("На машине отсутствует штатный загрузчик GGUF");
        }
        let root = home().join(".lmstudio").join("models");
        let parts = mp::parts(&item["model"], false).map_err(MErr::Value)?;
        let model_path = parts
            .iter()
            .fold(root, |p, c| p.join(c))
            .to_string_lossy()
            .to_string();
        let profile = json!({"model_path": model_path, "port": 1237, "context": 2048, "alias": "blackfox-managed"});
        let started = self.agent_runtime("runtime_start", &profile, 120.0)?;
        let port = started.get("port").and_then(Value::as_i64).unwrap_or(1237);
        Ok(json!({"model": item["model"], "state": "loading", "port": port}))
    }

    /// `runtime` op=stop_model: остановка экземпляра загрузчика по id из status.
    fn stop_model(&self, args: &Map<String, Value>) -> R<Value> {
        let want = crate::util::py_str(args.get("instance").unwrap_or(&Value::Null));
        let runs = self.runtime_runs()?;
        let port = runs
            .iter()
            .find(|r| sv(r, "instance") == want)
            .and_then(|r| r.get("port").and_then(Value::as_i64));
        let Some(port) = port else {
            return verr("Этот экземпляр модели уже остановлен или заменён");
        };
        self.agent_runtime("runtime_stop", &json!({"port": port}), 30.0)
    }

    fn file_op(
        &self,
        spec: &Value,
        scope: &str,
        area: Option<&Value>,
        machine: bool,
        args: &Map<String, Value>,
        gid: &str,
    ) -> R<Value> {
        let op = args["op"].as_str().unwrap_or("");
        let path = args.get("path").and_then(Value::as_str).unwrap_or("");
        let (parent, root, ident): (PathBuf, Option<PathBuf>, Vec<u64>) = if machine {
            let area = area.unwrap();
            let selected = PathBuf::from(path);
            if !selected.is_absolute() || unc(&selected) {
                return verr("Путь не принадлежит этой машине");
            }
            if cfg!(windows) && !mfs::local_volume(&anchor(&selected)) {
                return verr("Сетевой том недоступен");
            }
            if area["kind"] == json!("volume")
                && !anchor_eq(
                    &anchor(&PathBuf::from(area["path"].as_str().unwrap_or(""))),
                    &anchor(&selected),
                )
            {
                return verr("Путь находится на другом томе");
            }
            if self.protected_hit(&selected) {
                return verr("Защищённая папка недоступна");
            }
            let parent = if op == "list" {
                selected.clone()
            } else {
                selected
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or(selected.clone())
            };
            if area["kind"] == json!("volume") {
                (
                    parent,
                    Some(PathBuf::from(area["path"].as_str().unwrap_or(""))),
                    ident_of(&spec["volume_identity"]),
                )
            } else {
                (parent, None, vec![])
            }
        } else {
            let root = self.folder(scope, &[])?;
            let ps = if is_file_op(op) {
                mp::file_parts(&json!(path), op == "list")
            } else {
                mp::parts(&json!(path), op == "list")
            }
            .map_err(MErr::Value)?;
            let take = if op == "list" {
                ps.len()
            } else {
                ps.len().saturating_sub(1)
            };
            let mut parent = root.clone();
            parent.extend(&ps[..take]);
            (parent, Some(root), ident_of(&spec["directory"]))
        };
        let name = path.rsplit('/').next().unwrap_or("").to_string();
        if is_file_op(op) && self.protected_hit(&parent.join(&name)) {
            return verr("Защищённые данные агента недоступны");
        }
        let grant = root.as_deref().map(|r| (r, ident.as_slice()));
        let dir = mfs::pin(&parent, grant)?;
        match op {
            "file_read" => self.file_read(&dir, &name, args),
            "file_create" | "file_change" => self.upload(&dir, &name, args, gid),
            "file_delete" => file_delete(&dir, &name, args),
            _ => doc_op(&dir, &name, op, args),
        }
    }

    fn file_read(&self, dir: &Dir, name: &str, args: &Map<String, Value>) -> R<Value> {
        use std::io::{Seek, SeekFrom};
        let (mut f, before) = dir.open_read(name, false)?;
        let key = before.key();
        let cached = lk(&self.cache).get(&key).cloned();
        let version = match cached {
            Some(v) => v,
            None => {
                let v = mfs::hash_file(&mut f)?;
                let mut c = lk(&self.cache);
                if c.len() >= 64 {
                    c.clear();
                }
                c.insert(key, v.clone());
                v
            }
        };
        let want = args["version"].as_str().unwrap_or("");
        if !want.is_empty() && want != version {
            return verr("Файл изменился. Начните чтение заново.");
        }
        let offset = args["offset"].as_u64().unwrap_or(0);
        f.seek(SeekFrom::Start(offset))?;
        let block = mfs::read_up_to(&mut f, args["length"].as_u64().unwrap_or(16384) as usize)?;
        let after = mfs::fmeta(&f)?;
        if after.key() != key {
            lk(&self.cache).remove(&key);
            return verr("Файл изменился во время чтения");
        }
        Ok(
            json!({"data": base64::engine::general_purpose::STANDARD.encode(&block), "offset": offset,
            "next_offset": offset + block.len() as u64, "size": before.size, "version": version,
            "chunk_sha256": mp::sha_hex(&block)}),
        )
    }

    /// `_managed_file_upload`: блоки во временный файл состояния, затем атомарная публикация в папке.
    fn upload(&self, dir: &Dir, name: &str, args: &Map<String, Value>, gid: &str) -> R<Value> {
        use std::io::{Seek, SeekFrom, Write};
        let up = args["upload"].as_str().unwrap_or("").to_string();
        let expected = args
            .get("expected")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let ident = json!([
            gid,
            args["path"],
            args["op"],
            args["total"],
            args["sha256"],
            expected
        ]);
        let uploads = self.state.join("uploads");
        std::fs::create_dir_all(&uploads)?;
        let spool = uploads.join(format!("{up}.part"));
        let mut row = self.get("uploads", &up)?;
        if row.is_none() {
            if args["offset"].as_i64() != Some(0) {
                return verr("Начните передачу с нулевого смещения");
            }
            let r = json!({"grant_id": gid, "path": args["path"], "op": args["op"], "total": args["total"],
                "digest": args["sha256"], "expected": expected, "state": "initializing", "result": "", "commit_input": ""});
            self.put("uploads", &up, &r)?;
            row = Some(r);
        }
        let mut row = row.unwrap();
        let have = json!([
            row["grant_id"],
            row["path"],
            row["op"],
            row["total"],
            row["digest"],
            row["expected"]
        ]);
        if have != ident {
            return verr("Передача принадлежит другому разрешению или файлу");
        }
        let args_v = Value::Object(args.clone());
        if row["state"] == json!("done") {
            if args["finish"] != json!(true) || row["commit_input"] != json!(digest(&args_v)) {
                return verr("Передача уже завершена");
            }
            let res = row["result"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or(args["sha256"].as_str().unwrap_or("").to_string());
            return Ok(
                json!({"upload": up, "state": "done", "next_offset": args["total"], "sha256": res}),
            );
        }
        if row["state"] == json!("initializing") {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&spool)
            {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let m = mfs::path_meta(&spool)?;
                    if !m.is_reg || m.size != 0 || m.nlink != 1 {
                        return Err(MErr::Unknown(
                            "Не удалось безопасно восстановить начало передачи.".into(),
                        ));
                    }
                }
                Err(e) => return Err(e.into()),
            }
            row["state"] = json!("receiving");
            self.put("uploads", &up, &row)?;
        }
        if row["state"] != json!("receiving") {
            return Err(MErr::Unknown(
                "Исход завершения передачи неизвестен. Проверьте файл перед повтором.".into(),
            ));
        }
        let chunk = base64::engine::general_purpose::STANDARD
            .decode(args["data"].as_str().unwrap_or(""))
            .map_err(|_| MErr::Value("Некорректный блок файла".into()))?;
        let offset = args["offset"].as_u64().unwrap_or(0);
        let mut stream = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&spool)?;
        let mut size = stream.seek(SeekFrom::End(0))?;
        if offset > size {
            return verr("Передача прервана: продолжите с последнего подтверждённого смещения");
        }
        if offset < size {
            stream.seek(SeekFrom::Start(offset))?;
            let existing = mfs::read_up_to(&mut stream, chunk.len())?;
            if !chunk.starts_with(&existing) {
                return verr("Повторный блок отличается от ранее принятого");
            }
            if existing.len() < chunk.len() {
                stream.seek(SeekFrom::Start(size))?;
                mfs::write_all_sync(&mut stream, &chunk[existing.len()..])?;
                size += (chunk.len() - existing.len()) as u64;
            }
        } else {
            mfs::write_all_sync(&mut stream, &chunk)?;
            size += chunk.len() as u64;
        }
        if args["finish"] != json!(true) {
            return Ok(json!({"upload": up, "state": "receiving", "next_offset": size}));
        }
        let actual = mfs::hash_file(&mut stream)?;
        let want = args["sha256"].as_str().unwrap_or("");
        if Some(size) != args["total"].as_u64() || (!want.is_empty() && actual != want) {
            return verr("Размер или контрольная сумма переданного файла не совпадают");
        }
        drop(stream);
        let is_change = args["op"] == json!("file_change");
        let mut source: Option<(std::fs::File, Meta)> = None;
        if is_change {
            let (mut f, before) = dir.open_read(name, false)?;
            if mfs::hash_file(&mut f)? != expected {
                return verr("Исходный файл изменился");
            }
            source = Some((f, before));
        } else {
            match dir.open_read(name, false) {
                Ok(_) => return verr("Файл уже существует"),
                Err(e) if not_found(&e) => {}
                Err(e) => return Err(e),
            }
        }
        row["state"] = json!("committing");
        row["commit_input"] = json!(digest(&args_v));
        self.put("uploads", &up, &row)?;
        let temp = format!(".blackfox-upload-{up}");
        let publish = (|| -> R<()> {
            let mut target = dir.create_excl(&temp)?;
            let mut src = std::fs::File::open(&spool)?;
            std::io::copy(&mut src, &mut target)?;
            if let Some((sf, before)) = &source {
                mfs::copy_owner(&target, sf, before)?;
            }
            target.flush()?;
            target.sync_all()?;
            drop(target);
            {
                let (mut check, _) = dir.open_read(&temp, false)?;
                if mfs::hash_file(&mut check)? != actual {
                    return verr("Контрольная сумма подготовленного файла не совпадает");
                }
            }
            if is_change {
                let (mut cur, _) = dir.open_read(name, false)?;
                if mfs::hash_file(&mut cur)? != expected {
                    return verr("Исходный файл изменился во время передачи");
                }
                drop(cur);
                drop(source.take());
                dir.replace_keep(&temp, name)
            } else {
                dir.publish_new(&temp, name)
            }
        })();
        match dir.unlink(&temp) {
            Err(e) if !not_found(&e) && publish.is_ok() => return Err(e),
            _ => {}
        }
        publish?;
        row["state"] = json!("done");
        row["result"] = json!(actual);
        self.put("uploads", &up, &row)?;
        let _ = std::fs::remove_file(&spool);
        Ok(json!({"upload": up, "state": "done", "next_offset": size, "sha256": actual}))
    }
}

fn file_delete(dir: &Dir, name: &str, args: &Map<String, Value>) -> R<Value> {
    let (mut f, before) = dir.open_read(name, true)?;
    if mfs::hash_file(&mut f)? != args["expected"].as_str().unwrap_or("") {
        return verr("Файл изменился. Обновите его версию перед удалением.");
    }
    let after = mfs::fmeta(&f)?;
    if (before.dev, before.ino, before.size, before.mtime_ns)
        != (after.dev, after.ino, after.size, after.mtime_ns)
    {
        return verr("Файл изменился во время проверки");
    }
    dir.delete_open(name, &f, &before)?;
    Ok(json!({"deleted": true, "sha256": args["expected"]}))
}

/// `_managed_file`: list, read, write.
fn doc_op(dir: &Dir, name: &str, op: &str, args: &Map<String, Value>) -> R<Value> {
    if op == "list" {
        let mut rows: Vec<Value> = vec![];
        for item in dir.names()? {
            if mp::parts(&json!(item), false).is_err() {
                continue;
            }
            let Ok(m) = dir.stat_nofollow(&item) else {
                continue;
            };
            if m.reparse {
                continue;
            }
            if m.is_dir || (m.is_reg && m.nlink == 1) {
                rows.push(json!({"name": item, "dir": m.is_dir}));
            }
            if rows.len() == 200 {
                break;
            }
        }
        rows.sort_by_key(|r| r["name"].as_str().unwrap_or("").to_lowercase());
        return Ok(json!({"entries": rows}));
    }
    let raw = match dir.open_read(name, false) {
        Ok((mut f, _)) => {
            let data = mfs::read_up_to(&mut f, 32769)?;
            if data.len() > 32768 {
                return verr("Документ превышает 32 КиБ");
            }
            Some(data)
        }
        Err(e) if not_found(&e) => {
            if op == "read" {
                return verr("Файл не найден");
            }
            None
        }
        Err(e) => return Err(e),
    };
    let fingerprint = raw.as_deref().map(mp::sha_hex).unwrap_or_default();
    if op == "read" {
        let raw = raw.unwrap_or_default();
        let body = raw.strip_prefix(b"\xef\xbb\xbf".as_slice()).unwrap_or(&raw);
        if let Ok(text) = std::str::from_utf8(body) {
            if !text.contains('\0') {
                return Ok(json!({"text": text, "sha256": fingerprint, "bytes": raw.len()}));
            }
        }
        return Ok(
            json!({"hex": hex::encode(&raw[..raw.len().min(2048)]), "sha256": fingerprint, "bytes": raw.len()}),
        );
    }
    if args["expected"].as_str().unwrap_or("") != fingerprint {
        return verr("Версия файла изменилась. Прочитайте его заново.");
    }
    let data = args["text"].as_str().unwrap_or("").as_bytes().to_vec();
    let tmp = format!(".blackfox-{}", crate::util::uuid_hex());
    let done = (|| -> R<()> {
        let mut f = dir.create_excl(&tmp)?;
        mfs::write_all_sync(&mut f, &data)?;
        drop(f);
        if raw.is_none() {
            dir.publish_new(&tmp, name)
        } else {
            dir.replace(&tmp, name)
        }
    })();
    match dir.unlink(&tmp) {
        Err(e) if !not_found(&e) && done.is_ok() => return Err(e),
        _ => {}
    }
    done?;
    Ok(json!({"bytes": data.len(), "sha256": mp::sha_hex(&data)}))
}

fn anchor_eq(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").to_lowercase();
    if cfg!(windows) {
        norm(a) == norm(b)
    } else {
        a == b
    }
}

fn platform() -> &'static str {
    if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "Darwin"
    } else {
        "Linux"
    }
}

fn dberr(e: bf_db::DbError) -> MErr {
    MErr::Io(std::io::Error::other(e.to_string()))
}
