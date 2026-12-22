//! Хранилище безопасности (`security_store.py`, SecurityStore): `data/secrets.json`, `security.log`, `lockout.json`.
//! Формат файлов тот же, что у Python: откат на Python-хаб читает их без переделки.
//!
//! Методы зовутся под замком хаба (`App::sec`). Проверка пароля (PBKDF2) идёт вне замка: копия записи и
//! [`bf_proto::password::verify_password`].

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::util::{as_num, clip, now, now_iso, token_hash, truthy};

pub const LOCK_KINDS: [&str; 5] = ["login", "stepup", "enroll", "setup", "account_log"];
pub const USER_ROLES: [&str; 4] = ["user", "admin", "super_admin", "dev_admin"];
pub const PAIR_ALPHABET: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub const SESSION_NAME_MAX: usize = 120;
const IP_CIDS_MAX: usize = 200;
const IP_MAX: usize = 2000;
const SESSIONS_PER_ORIGIN: usize = 64;
pub const USERS_MAX: usize = 200;

/// `clip_name(value)`: только строка, без пробелов по краям, не длиннее 120 знаков.
pub fn clip_name(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => clip(py_strip(s), SESSION_NAME_MAX),
        _ => String::new(),
    }
}

/// `str.strip()` Python (пробельные символы Unicode).
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || bf_proto::util::is_py_space(c))
}

fn is_hash(k: &str) -> bool {
    k.len() == 64
        && k.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn number_ok(r: &Map<String, Value>, k: &str) -> bool {
    match r.get(k) {
        None => true,
        Some(Value::Number(_)) => true,
        Some(Value::Bool(_)) => true, // isinstance(True, int)
        _ => false,
    }
}

fn timed(r: &Value) -> bool {
    r.as_object().is_some_and(|o| {
        matches!(o.get("expires"), Some(Value::Number(_) | Value::Bool(_)))
            && o.get("created").is_some_and(Value::is_string)
    })
}

fn section_fits(section: &str, r: &Value) -> bool {
    match section {
        "passwords" => r.is_object(),
        "sessions" => r.as_object().is_some_and(|o| {
            ["role", "ip", "created", "last"]
                .iter()
                .all(|k| o.get(*k).is_some_and(Value::is_string))
                && matches!(o.get("expires"), Some(Value::Number(_) | Value::Bool(_)))
                && number_ok(o, "created_ts")
                && number_ok(o, "last_ts")
        }),
        "install_tokens" => timed(r) && r.as_object().is_some_and(|o| number_ok(o, "uses_left")),
        "pair_codes" => timed(r),
        "ip_clients" => r
            .as_object()
            .is_some_and(|o| o.get("cids").is_some_and(Value::is_array)),
        _ => true,
    }
}

pub fn ban_ip_ok(ip: &str) -> bool {
    let ip = ip.trim();
    !ip.is_empty()
        && !(ip.starts_with("127.")
            || ip == "::1"
            || ip == "localhost"
            || ip.starts_with("::ffff:127."))
}

pub(crate) fn restrict(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(windows)]
    {
        // по SID эффективного токена (whoami /user), а не по USERNAME: так же, как в Python и в контуре Shield
        if let Err(e) = crate::shield::restrict(path) {
            println!("[!] {e}");
        }
    }
}

pub fn hash_password(pw: &str) -> Value {
    let rec = bf_proto::password::hash_password(pw, &now_iso()).expect("генератор случайных чисел");
    serde_json::to_value(rec).expect("запись пароля")
}

pub fn verify_password(pw: &str, rec: Option<&Value>) -> bool {
    match rec {
        Some(r) if truthy(Some(r)) => bf_proto::password::verify_password(pw, r),
        _ => false,
    }
}

static DUMMY: std::sync::OnceLock<Value> = std::sync::OnceLock::new();

/// NS4-2: запись-пустышка — проверка для неизвестного имени занимает то же время.
pub fn dummy_password_record() -> &'static Value {
    DUMMY.get_or_init(|| {
        use base64::Engine;
        hash_password(
            &base64::engine::general_purpose::STANDARD.encode(crate::util::random_bytes(24)),
        )
    })
}

pub struct Security {
    pub path: PathBuf,
    pub audit_path: PathBuf,
    lockout_path: PathBuf,
    pub data: Map<String, Value>,
    fails: Map<String, Value>,
    setup_code: Option<(String, f64)>,
    touched: HashMap<String, f64>,
    /// (простой, абсолютный срок) сессии, с — хаб подставляет свои из security.web
    pub limits: (f64, f64),
    audit_n: u64,
    audit_last: Option<((u64, i128), String)>,
    audit_k: Option<[u8; 32]>,
    lockout_writable: bool,
}

impl Security {
    pub fn load(data_dir: &Path) -> Result<Self, String> {
        let mut data = Map::new();
        for (k, v) in [
            ("passwords", json!({})),
            ("agent_secret", json!("")),
            ("sessions", json!({})),
            ("install_tokens", json!({})),
            ("bans", json!({})),
        ] {
            data.insert(k.into(), v);
        }
        data.insert("created_at".into(), now_iso().into());
        let mut s = Security {
            path: data_dir.join("secrets.json"),
            audit_path: data_dir.join("security.log"),
            lockout_path: data_dir.join("lockout.json"),
            data,
            fails: LOCK_KINDS
                .iter()
                .map(|k| (k.to_string(), json!({})))
                .collect(),
            setup_code: None,
            touched: HashMap::new(),
            limits: (12.0 * 3600.0, 168.0 * 3600.0),
            audit_n: 0,
            audit_last: None,
            audit_k: None,
            lockout_writable: true,
        };
        s.read()?;
        s.load_lockout();
        Ok(s)
    }

    fn read(&mut self) -> Result<(), String> {
        let data =
            match bf_store::read_json(&self.path) {
                Ok(None) => return Ok(()),
                Ok(Some(Value::Object(m))) => m,
                _ => return Err(
                    "secrets.json unreadable; restore a verified backup before starting the hub"
                        .into(),
                ),
            };
        self.data = data;
        let mut migrated = self.settle();
        self.data.entry("agent_secret").or_insert_with(|| "".into());
        if let Some(old) = self.data.remove("device_ips") {
            migrated = true;
            if let Value::Object(old) = old {
                for (ocid, orec) in old {
                    for oip in orec
                        .get("ips")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                    {
                        if let Some(oip) = oip.as_str().filter(|x| ban_ip_ok(x)) {
                            let byip = self.data.entry("ip_clients").or_insert_with(|| json!({}));
                            let rec = byip
                                .as_object_mut()
                                .unwrap()
                                .entry(oip)
                                .or_insert_with(|| json!({"cids": []}));
                            let cids = rec
                                .as_object_mut()
                                .unwrap()
                                .entry("cids")
                                .or_insert_with(|| json!([]))
                                .as_array_mut()
                                .unwrap();
                            if !cids.iter().any(|c| c.as_str() == Some(&ocid))
                                && cids.len() < IP_CIDS_MAX
                            {
                                cids.push(ocid.clone().into());
                            }
                        }
                    }
                }
            }
        }
        migrated = self.migrate_sessions() || migrated;
        migrated = self.trim_sessions() || migrated;
        if migrated {
            self.save().map_err(|e| format!("secrets.json: {e}"))?;
        }
        Ok(())
    }

    fn set_aside(&mut self, section: &str, key: &str, record: Value) {
        println!(
            "[!] secrets.json: запись раздела {section} чужой формы ({}) отложена",
            py_type(&record)
        );
        if !self.data.get("foreign").is_some_and(Value::is_object) {
            self.data.insert("foreign".into(), json!({}));
        }
        let f = self.data["foreign"].as_object_mut().unwrap();
        f.entry(section)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .map(|m| m.insert(key.into(), record));
    }

    fn settle(&mut self) -> bool {
        let mut changed = false;
        for section in [
            "passwords",
            "sessions",
            "install_tokens",
            "pair_codes",
            "ip_clients",
            "bans",
        ] {
            let mut value = self.data.get(section).cloned();
            if let Some(v) = &value {
                if !v.is_null() && !v.is_object() {
                    let v = v.clone();
                    self.set_aside(section, "*", v);
                    value = None;
                    changed = true;
                }
            }
            let mut m = match value {
                Some(Value::Object(m)) => m,
                _ => Map::new(),
            };
            let bad: Vec<String> = m
                .iter()
                .filter(|(_, r)| !section_fits(section, r))
                .map(|(k, _)| k.clone())
                .collect();
            for k in bad {
                let r = m.remove(&k).unwrap();
                self.set_aside(section, &k, r);
                changed = true;
            }
            self.data.insert(section.into(), Value::Object(m));
        }
        for key in ["agent_secret", "synapse_key"] {
            if self.data.get(key).is_some_and(|v| !v.is_string()) {
                let v = self.data.remove(key).unwrap();
                self.set_aside("keys", key, v);
                changed = true;
            }
        }
        self.settle_bans() || changed
    }

    fn settle_bans(&mut self) -> bool {
        let mut changed = false;
        let bans = self
            .data
            .get_mut("bans")
            .and_then(Value::as_object_mut)
            .unwrap();
        for (key, record) in bans.iter_mut() {
            if !record.is_object() {
                *record = json!({"foreign": record.clone()});
                changed = true;
            }
            let r = record.as_object_mut().unwrap();
            let ips = r.get("ips").cloned().unwrap_or(json!([]));
            let all_str = ips
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string));
            if !all_str {
                let kept: Vec<Value> = ips
                    .as_array()
                    .map(|a| a.iter().filter(|x| x.is_string()).cloned().collect())
                    .unwrap_or_default();
                r.insert("foreign_ips".into(), ips);
                r.insert("ips".into(), Value::Array(kept));
                changed = true;
            }
            if r.get("at").is_some_and(|v| !v.is_string()) {
                r.insert("at".into(), "".into());
                changed = true;
            }
            r.entry("id").or_insert_with(|| key.clone().into());
        }
        changed
    }

    fn trim_sessions(&mut self) -> bool {
        let mut changed = false;
        for sess in self.sessions_mut().values_mut() {
            let Some(o) = sess.as_object_mut() else {
                continue;
            };
            let name = clip_name(o.get("name"));
            let ua = clip(&crate::util::str_or_empty(o.get("ua")), 180);
            let cid = clip(&crate::util::str_or_empty(o.get("client_id")), 80);
            for (k, clean) in [("name", name), ("ua", ua), ("client_id", cid)] {
                if o.get(k)
                    .map(|v| v.as_str() != Some(clean.as_str()))
                    .unwrap_or(!clean.is_empty())
                {
                    o.insert(k.into(), clean.into());
                    changed = true;
                }
            }
        }
        changed
    }

    fn migrate_sessions(&mut self) -> bool {
        let t = now();
        let mut out = Map::new();
        let mut changed = false;
        let old = std::mem::take(self.sessions_mut());
        for (key, mut sess) in old {
            let Some(o) = sess.as_object_mut() else {
                changed = true;
                continue;
            };
            let key = if is_hash(&key) {
                key
            } else {
                changed = true;
                token_hash(&key)
            };
            if !truthy(o.get("csrf")) {
                o.insert("csrf".into(), crate::util::new_token(18).into());
                changed = true;
            }
            for k in ["created_ts", "last_ts"] {
                if !o.contains_key(k) {
                    o.insert(k.into(), json!(t));
                    changed = true;
                }
            }
            out.insert(key, sess);
        }
        *self.sessions_mut() = out;
        changed
    }

    pub fn sessions_mut(&mut self) -> &mut Map<String, Value> {
        self.data
            .entry("sessions")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap()
    }

    pub fn sessions_map(&self) -> &Map<String, Value> {
        crate::util::obj(self.data.get("sessions"))
    }

    pub fn save(&mut self) -> Result<(), String> {
        let text = bf_proto::pyjson::to_string_indent(&Value::Object(self.data.clone()), 2)
            .map_err(|e| e.to_string())?;
        bf_store::write_atomic(&self.path, text.as_bytes(), true).map_err(|e| e.to_string())?;
        restrict(&self.path);
        Ok(())
    }

    /// Сохранение «по возможности»: ошибка — в консоль (Python в этих местах тоже не останавливает ответ).
    pub fn save_quiet(&mut self) {
        if let Err(e) = self.save() {
            println!("[!] secrets.json: запись не удалась: {e}");
        }
    }

    // ---- журнал безопасности с цепочкой (Bastion Э7, ADR L9) -------------------------------------------------
    fn audit_key(&mut self) -> [u8; 32] {
        if let Some(k) = self.audit_k {
            return k;
        }
        let k = bf_proto::audit::audit_key(&self.node_master());
        self.audit_k = Some(k);
        k
    }

    fn audit_files(&self) -> Vec<PathBuf> {
        let name = self
            .audit_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let mut parts: Vec<PathBuf> = (1..=bf_proto::audit::KEEP)
            .rev()
            .map(|i| self.audit_path.with_file_name(format!("{name}.{i}")))
            .collect();
        parts.push(self.audit_path.clone());
        parts.into_iter().filter(|p| p.exists()).collect()
    }

    fn audit_mark(&self) -> Option<(u64, i128)> {
        let md = std::fs::metadata(&self.audit_path).ok()?;
        let mt = md
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos() as i128;
        Some((md.len(), mt))
    }

    fn audit_prev(&self) -> String {
        let mark = self.audit_mark();
        if let (Some(c), Some(m)) = (&self.audit_last, mark) {
            if c.0 == m {
                return c.1.clone();
            }
        }
        for p in self.audit_files().iter().rev() {
            if let Some(last) = tail_lines(p, 1).last() {
                return bf_proto::audit::split(last).1.unwrap_or("").to_string();
            }
        }
        String::new()
    }

    pub fn audit(&mut self, event: &str, ip: &str, detail: &str, role: &str) {
        self.audit_limit(event, ip, detail, role, bf_proto::audit::DETAIL_LIMIT);
    }

    pub fn audit_limit(&mut self, event: &str, ip: &str, detail: &str, role: &str, limit: usize) {
        self.audit_n += 1;
        if self.audit_n % 200 == 1 {
            rotate(
                &self.audit_path,
                bf_proto::audit::MAX_BYTES,
                bf_proto::audit::KEEP,
            );
        }
        let key = self.audit_key();
        let prev = self.audit_prev();
        let (line, mac) =
            bf_proto::audit::entry(&key, &prev, &now_iso(), event, ip, role, detail, limit);
        let ok = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.audit_path)
            .and_then(|mut f| {
                f.write_all(format!("{line}{}", bf_proto::audit::LINE_ENDING).as_bytes())
            });
        if ok.is_ok() {
            self.audit_last = self.audit_mark().map(|m| (m, mac));
        } else {
            self.audit_last = None;
        }
    }

    /// `audit_tail(n)`: последние n событий, новые первыми (`out.reverse()` в Python).
    pub fn audit_tail(&self, n: usize) -> Vec<Value> {
        let mut out = Vec::new();
        for p in self.audit_files().iter().rev() {
            let lines = tail_lines(p, n.saturating_sub(out.len()).max(1));
            let mut part: Vec<Value> = lines
                .iter()
                .filter_map(|l| {
                    let (body, _) = bf_proto::audit::split(l);
                    serde_json::from_str::<Value>(&body).ok()
                })
                .collect();
            part.extend(out);
            out = part;
            if out.len() >= n {
                break;
            }
        }
        let skip = out.len().saturating_sub(n);
        out.into_iter().skip(skip).rev().collect()
    }

    /// Проверка цепочки журнала (`audit_verify`).
    pub fn audit_verify(&mut self, max_report: usize) -> bf_proto::audit::Report {
        let key = self.audit_key();
        let files = self.audit_files();
        let current = self.audit_path.clone();
        let blobs: Vec<(String, Vec<u8>, bool)> = files
            .iter()
            .map(|p| {
                (
                    p.file_name().unwrap().to_string_lossy().to_string(),
                    std::fs::read(p).unwrap_or_default(),
                    *p == current,
                )
            })
            .collect();
        let parts: Vec<bf_proto::audit::Part<'_>> = blobs
            .iter()
            .map(|(n, b, c)| bf_proto::audit::Part {
                name: n.as_str(),
                bytes: b.as_slice(),
                current: *c,
            })
            .collect();
        bf_proto::audit::verify(&key, &parts, max_report)
    }

    // ---- первичная настройка ---------------------------------------------------------------------------------
    pub fn needs_setup(&self) -> bool {
        !truthy(self.passwords().get("super_admin"))
    }

    pub fn passwords(&self) -> &Map<String, Value> {
        crate::util::obj(self.data.get("passwords"))
    }

    pub fn new_setup_code(&mut self, minutes: f64) -> String {
        let raw = crate::util::random_choice(PAIR_ALPHABET, 8);
        let code = format!("BFS-{}-{}", &raw[..4], &raw[4..]);
        self.setup_code = Some((token_hash(&code), now() + minutes * 60.0));
        code
    }

    pub fn setup_code_active(&self) -> bool {
        self.setup_code
            .as_ref()
            .is_some_and(|(_, exp)| *exp > now())
    }

    pub fn check_setup_code(&self, code: Option<&Value>) -> bool {
        let raw = crate::util::str_or_empty(code);
        let raw: String = py_strip(&raw).to_uppercase().replace([' ', '-'], "");
        let raw = if raw.starts_with("BFS") && raw.chars().count() == 11 {
            raw[3..].to_string()
        } else {
            raw
        };
        let code = if raw.chars().count() == 8 {
            let c: Vec<char> = raw.chars().collect();
            format!(
                "BFS-{}-{}",
                c[..4].iter().collect::<String>(),
                c[4..].iter().collect::<String>()
            )
        } else {
            String::new()
        };
        match &self.setup_code {
            Some((h, exp)) if !code.is_empty() => {
                *exp > now() && bf_proto::util::ct_eq(h.as_bytes(), token_hash(&code).as_bytes())
            }
            _ => false,
        }
    }

    pub fn clear_setup_code(&mut self) {
        self.setup_code = None;
    }

    pub fn has_password(&self, which: &str) -> bool {
        truthy(self.passwords().get(which))
    }

    /// `set_password` с готовой записью (PBKDF2 посчитан вне замка). None — убрать пароль.
    pub fn set_password_record(&mut self, which: &str, rec: Option<Value>) -> Result<(), String> {
        let pw = self
            .data
            .entry("passwords")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap();
        match rec {
            Some(r) => {
                pw.insert(which.into(), r);
            }
            None => {
                pw.remove(which);
            }
        }
        let kill: &[&str] = if which == "dev_admin" {
            &["dev_admin"]
        } else if which == "admin" || which == "super_admin" {
            &["admin", "super_admin", "dev_admin"]
        } else {
            &["user"]
        };
        self.sessions_mut()
            .retain(|_, s| !kill.contains(&s.get("role").and_then(Value::as_str).unwrap_or("")));
        self.save()
    }

    // ---- учётные записи ----------------------------------------------------------------------------------------
    pub fn user_key(name: &str) -> String {
        name.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    }

    pub fn users_map(&self) -> &Map<String, Value> {
        crate::util::obj(self.data.get("users"))
    }

    pub fn user_find(&self, name: Option<&Value>) -> Option<(String, Value)> {
        let key = Self::user_key(&crate::util::str_or_empty(name));
        if key.is_empty() {
            return None;
        }
        self.users_map()
            .iter()
            .find(|(_, r)| {
                Self::user_key(r.get("name").and_then(Value::as_str).unwrap_or("")) == key
            })
            .map(|(u, r)| (u.clone(), r.clone()))
    }

    pub fn user_public(uid: &str, rec: &Value) -> Value {
        let t = now();
        let grants: Map<String, Value> = crate::util::obj(rec.get("grants"))
            .iter()
            .filter(|(_, v)| v.is_null() || as_num(Some(v)).is_some_and(|x| x > t))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let name = rec.get("name").cloned().unwrap_or("".into());
        json!({"id": uid, "name": name, "role": rec.get("role").cloned().unwrap_or("user".into()), "created": rec.get("created").cloned().unwrap_or("".into()),
            "disabled": truthy(rec.get("disabled")), "last_login": rec.get("last_login").cloned().unwrap_or("".into()),
            "alias": if truthy(rec.get("alias")) { rec["alias"].clone() } else { name },
            "pending": truthy(rec.get("pending")), "phone_ip": rec.get("phone_ip").cloned().unwrap_or("".into()),
            "gender": rec.get("gender").cloned().unwrap_or("".into()), "age": rec.get("age").cloned().unwrap_or(Value::Null),
            "grants": grants})
    }

    pub fn user_grants(&self, uid: &str) -> Map<String, Value> {
        match self.users_map().get(uid) {
            Some(r) if !truthy(r.get("disabled")) && !truthy(r.get("pending")) => {
                Self::user_public(uid, r)["grants"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default()
            }
            _ => Map::new(),
        }
    }

    pub fn user_get(&self, uid: &str) -> Option<Value> {
        self.users_map().get(uid).cloned()
    }

    pub fn owner_cid_taken(&self, cid: &str) -> bool {
        !cid.is_empty()
            && self
                .users_map()
                .values()
                .any(|r| r.get("owner_cid").and_then(Value::as_str) == Some(cid))
    }

    pub fn super_accounts(&self, without: &str) -> usize {
        self.users_map()
            .iter()
            .filter(|(u, r)| {
                u.as_str() != without
                    && matches!(
                        r.get("role").and_then(Value::as_str),
                        Some("super_admin" | "dev_admin")
                    )
                    && !truthy(r.get("disabled"))
                    && !truthy(r.get("pending"))
            })
            .count()
    }

    pub fn password_error(role: &str, pw: Option<&Value>) -> String {
        let need = if role == "user" { 6 } else { 8 };
        match pw.and_then(Value::as_str) {
            Some(p) if p.chars().count() >= need => {
                if p.chars().count() > 200 {
                    "Пароль слишком длинный".into()
                } else {
                    String::new()
                }
            }
            _ => format!("Минимальная длина пароля: {need} символов"),
        }
    }

    /// `_insert_user` с готовым хэшем пароля.
    pub fn insert_user(
        &mut self,
        name: &str,
        role: &str,
        pw: Value,
        owner_cid: &str,
        profile: Map<String, Value>,
    ) -> Result<String, String> {
        if self.users_map().len() >= USERS_MAX {
            return Err("Слишком много учётных записей".into());
        }
        if self.user_find(Some(&Value::from(name))).is_some() {
            return Err("Этот логин уже занят".into());
        }
        let mut cid = clip(owner_cid, 80);
        if cid.is_empty()
            || self
                .users_map()
                .values()
                .any(|r| r.get("owner_cid").and_then(Value::as_str) == Some(cid.as_str()))
        {
            cid = format!("u_{}", crate::util::token_hex(8));
        }
        let uid = format!("u_{}", crate::util::token_hex(6));
        let mut rec = json!({"name": name, "role": role, "pw": pw, "owner_cid": cid, "created": now_iso(), "disabled": false, "last_login": ""});
        for (k, v) in profile {
            rec[k] = v;
        }
        self.data
            .entry("users")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap()
            .insert(uid.clone(), rec);
        Ok(uid)
    }

    /// Вторая половина `user_check`: учётка не изменилась, пока шла проверка пароля. -> (uid, копия записи).
    pub fn user_login_mark(&mut self, uid: &str, pw: &Value) -> Option<(String, Value)> {
        let users = self.data.get_mut("users")?.as_object_mut()?;
        let live = users.get_mut(uid)?;
        if truthy(live.get("pending")) || truthy(live.get("disabled")) || live.get("pw") != Some(pw)
        {
            return None;
        }
        live["last_login"] = now_iso().into();
        Some((uid.to_string(), live.clone()))
    }

    pub fn drop_user_sessions(&mut self, uid: &str) {
        let gone: Vec<String> = self
            .sessions_map()
            .iter()
            .filter(|(_, s)| s.get("user_id").and_then(Value::as_str) == Some(uid))
            .map(|(k, _)| k.clone())
            .collect();
        for k in gone {
            self.sessions_mut().remove(&k);
            self.touched.remove(&k);
        }
    }

    // ---- блокировки перебора (lockout.json) --------------------------------------------------------------------
    fn load_lockout(&mut self) {
        let raw = match bf_store::read_json(&self.lockout_path) {
            Ok(Some(v)) if v.is_object() => v,
            Ok(None) => return,
            _ => {
                self.lockout_writable = quarantine(&self.lockout_path);
                return;
            }
        };
        let t = now();
        for kind in LOCK_KINDS {
            let Some(recs) = raw.get(kind).and_then(Value::as_object) else {
                continue;
            };
            for (ip, rec) in recs {
                let Some(r) = rec.as_object() else { continue };
                let until = crate::util::float_or0(r.get("until"));
                let n = crate::util::float_or0(r.get("n")) as i64;
                if until > t || n > 0 {
                    let at = if truthy(r.get("at")) {
                        crate::util::float_or0(r.get("at"))
                    } else {
                        t
                    };
                    self.fails[kind]
                        .as_object_mut()
                        .unwrap()
                        .insert(clip(ip, 64), json!({"n": n, "until": num(until), "at": at}));
                }
            }
        }
    }

    fn save_lockout(&mut self) {
        let t = now();
        for kind in LOCK_KINDS {
            if let Some(m) = self.fails.get_mut(kind).and_then(Value::as_object_mut) {
                m.retain(|_, r| {
                    let until = crate::util::float_or0(r.get("until"));
                    let at = r
                        .get("at")
                        .map(|v| crate::util::float_or0(Some(v)))
                        .unwrap_or(t);
                    !(until <= t && t - at > 86400.0)
                });
            }
        }
        if !self.lockout_writable {
            return;
        }
        if let Ok(text) = bf_proto::pyjson::to_string_indent(&Value::Object(self.fails.clone()), 1)
        {
            let _ = bf_store::write_atomic(&self.lockout_path, text.as_bytes(), false);
        }
    }

    pub fn locked_for(&mut self, ip: &str, kind: &str) -> i64 {
        let rec = self.fails.get(kind).and_then(|m| m.get(ip));
        let until = rec
            .map(|r| crate::util::float_or0(r.get("until")))
            .unwrap_or(0.0);
        let t = now();
        if until > t {
            (until - t) as i64
        } else {
            0
        }
    }

    pub fn note_fail(&mut self, ip: &str, max_fails: i64, minutes: i64, kind: &str) -> bool {
        let t = now();
        let m = self
            .fails
            .entry(kind)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap();
        let rec = m
            .entry(ip)
            .or_insert_with(|| json!({"n": 0, "until": 0}))
            .as_object_mut()
            .unwrap();
        if t - crate::util::float_or0(rec.get("at")) > (minutes * 60) as f64 {
            rec.insert("n".into(), 0.into());
        }
        let n = crate::util::float_or0(rec.get("n")) as i64 + 1;
        rec.insert("n".into(), n.into());
        rec.insert("at".into(), json!(t));
        let locked = n >= max_fails;
        if locked {
            rec.insert("until".into(), json!(t + (minutes * 60) as f64));
            rec.insert("n".into(), 0.into());
        }
        self.save_lockout();
        locked
    }

    pub fn note_success(&mut self, ip: &str, kind: &str) {
        let gone = self
            .fails
            .get_mut(kind)
            .and_then(Value::as_object_mut)
            .and_then(|m| m.remove(ip))
            .is_some();
        if gone {
            self.save_lockout();
        }
    }

    // ---- сессии ----------------------------------------------------------------------------------------------
    fn evict_sessions(&mut self, role: &str, ip: &str) -> Map<String, Value> {
        let mut same: Vec<(String, f64)> = self
            .sessions_map()
            .iter()
            .filter(|(_, s)| {
                s.get("role").and_then(Value::as_str) == Some(role)
                    && s.get("ip").and_then(Value::as_str) == Some(ip)
            })
            .map(|(k, s)| (k.clone(), crate::util::float_or0(s.get("last_ts"))))
            .collect();
        same.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let drop_n = (same.len() + 1).saturating_sub(SESSIONS_PER_ORIGIN);
        let mut gone = Map::new();
        for (k, _) in same.into_iter().take(drop_n) {
            if let Some(v) = self.sessions_mut().remove(&k) {
                gone.insert(k.clone(), v);
            }
            self.touched.remove(&k);
        }
        gone
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_session(
        &mut self,
        role: &str,
        ip: &str,
        name: &str,
        ua: &str,
        hours: f64,
        client_id: &str,
        user_id: &str,
        device_id: &str,
        credential: Option<&Value>,
    ) -> Result<String, String> {
        let token = crate::util::new_token(32);
        let mut churn = String::new();
        if !user_id.is_empty() {
            if let Some(cred) = credential {
                let rec = self.users_map().get(user_id).cloned().unwrap_or(json!({}));
                if rec.get("role").and_then(Value::as_str) != Some(role)
                    || truthy(rec.get("pending"))
                    || truthy(rec.get("disabled"))
                    || rec.get("pw") != Some(cred)
                {
                    return Ok(String::new());
                }
            }
        }
        let evicted = self.evict_sessions(role, ip);
        let known = self.data.get("ip_clients").and_then(|m| m.get(ip)).cloned();
        let cid = clip(client_id, 80);
        if !cid.is_empty() && role != "super_admin" && role != "dev_admin" && ban_ip_ok(ip) {
            let byip = self
                .data
                .entry("ip_clients")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap();
            if !byip.contains_key(ip) && byip.len() < IP_MAX {
                byip.insert(ip.into(), json!({"cids": []}));
            }
            if let Some(rec) = byip.get_mut(ip).and_then(Value::as_object_mut) {
                let has = rec
                    .get("cids")
                    .and_then(Value::as_array)
                    .is_some_and(|c| c.iter().any(|x| x.as_str() == Some(cid.as_str())));
                if !has {
                    let n = rec
                        .get("cids")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    if n < IP_CIDS_MAX {
                        rec.entry("cids")
                            .or_insert_with(|| json!([]))
                            .as_array_mut()
                            .unwrap()
                            .push(cid.clone().into());
                    } else if !truthy(rec.get("overflow")) {
                        rec.insert("overflow".into(), true.into());
                        churn = ip.to_string();
                    }
                }
                rec.insert("at".into(), now_iso().into());
            }
        }
        let t = now();
        let key = token_hash(&token);
        let sess = json!({"role": role, "ip": ip, "name": clip_name(Some(&Value::from(name))), "ua": clip(ua, 180),
            "client_id": clip(client_id, 80), "user_id": clip(user_id, 40), "created": now_iso(), "last": now_iso(),
            "created_ts": t, "last_ts": t, "expires": t + hours * 3600.0, "csrf": crate::util::new_token(18), "device_id": clip(device_id, 80)});
        self.sessions_mut().insert(key.clone(), sess);
        self.touched.insert(key.clone(), t);
        if let Err(e) = self.save() {
            self.sessions_mut().remove(&key);
            self.touched.remove(&key);
            for (k, v) in evicted {
                self.touched.insert(k.clone(), now());
                self.sessions_mut().insert(k, v);
            }
            let byip = self
                .data
                .entry("ip_clients")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap();
            match known {
                None => {
                    byip.remove(ip);
                }
                Some(k) => {
                    if byip.contains_key(ip) {
                        byip.insert(ip.into(), k);
                    }
                }
            }
            return Err(e);
        }
        if !churn.is_empty() {
            self.audit(
                "client_id_churn",
                &churn,
                &format!("больше {IP_CIDS_MAX} client_id с одного адреса — новых не запоминаем; бан — по адресу"),
                "",
            );
        }
        Ok(token)
    }

    fn dead(&self, sess: &Value, t: f64) -> bool {
        let (idle_s, max_s) = self.limits;
        crate::util::float_or0(sess.get("expires")) < t
            || crate::util::float_or0(sess.get("created_ts")) + max_s < t
            || crate::util::float_or0(sess.get("last_ts")) + idle_s < t
    }

    /// `session(token, touch)` -> копия записи с полями token и key | None.
    pub fn session(&mut self, token: &str, touch: bool) -> Option<Value> {
        if token.is_empty() {
            return None;
        }
        let key = token_hash(token);
        let sess = self.sessions_map().get(&key)?.clone();
        let t = now();
        let mut flush = false;
        let out = if self.dead(&sess, t) {
            self.sessions_mut().remove(&key);
            flush = true;
            None
        } else {
            let mut s = sess;
            if touch {
                s["last"] = now_iso().into();
                s["last_ts"] = json!(t);
                self.sessions_mut().insert(key.clone(), s.clone());
                flush = t - self.touched.get(&key).copied().unwrap_or(0.0) > 600.0;
                if flush {
                    self.touched.insert(key.clone(), t);
                }
            }
            s["token"] = token.into();
            s["key"] = key.clone().into();
            Some(s)
        };
        if flush {
            self.save_quiet();
        }
        out
    }

    pub fn csrf_ok(&self, token: &str, value: &str) -> bool {
        if token.is_empty() {
            return false;
        }
        let want = self
            .sessions_map()
            .get(&token_hash(token))
            .and_then(|s| s.get("csrf"))
            .and_then(Value::as_str)
            .unwrap_or("");
        !want.is_empty()
            && !value.is_empty()
            && bf_proto::util::ct_eq(want.as_bytes(), value.as_bytes())
    }

    pub fn set_stepup(&mut self, token: &str, seconds: i64) -> bool {
        if token.is_empty() {
            return false;
        }
        let key = token_hash(token);
        let t = now();
        match self.sessions_map().get(&key) {
            Some(s) if !self.dead(s, t) => {}
            _ => return false,
        }
        self.sessions_mut().get_mut(&key).unwrap()["stepup_until"] =
            json!(t + seconds.max(1) as f64);
        self.save_quiet();
        true
    }

    pub fn stepup_ok(&self, token: &str) -> bool {
        if token.is_empty() {
            return false;
        }
        let t = now();
        self.sessions_map()
            .get(&token_hash(token))
            .is_some_and(|s| !self.dead(s, t) && crate::util::float_or0(s.get("stepup_until")) > t)
    }

    pub fn revoke(&mut self, token: &str) -> bool {
        !token.is_empty() && self.revoke_key(&token_hash(token))
    }

    pub fn revoke_key(&mut self, key: &str) -> bool {
        let existed = self.sessions_mut().remove(key).is_some();
        self.touched.remove(key);
        if existed {
            self.save_quiet();
        }
        existed
    }

    pub fn revoke_all(&mut self, keep_token: Option<&str>) {
        let kk = keep_token
            .filter(|t| !t.is_empty())
            .map(token_hash)
            .unwrap_or_default();
        let keep = if kk.is_empty() {
            None
        } else {
            self.sessions_map().get(&kk).cloned()
        };
        let mut m = Map::new();
        if let Some(k) = keep.filter(|k| truthy(Some(k))) {
            m.insert(kk, k);
        }
        *self.sessions_mut() = m;
        self.save_quiet();
    }

    pub fn sessions_list(&mut self) -> Vec<Value> {
        let t = now();
        let stale: Vec<String> = self
            .sessions_map()
            .iter()
            .filter(|(_, s)| self.dead(s, t))
            .map(|(k, _)| k.clone())
            .collect();
        for k in stale {
            self.sessions_mut().remove(&k);
        }
        let max_s = self.limits.1;
        let mut items: Vec<(&String, &Value)> = self.sessions_map().iter().collect();
        items.sort_by(|a, b| {
            b.1.get("last")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(a.1.get("last").and_then(Value::as_str).unwrap_or(""))
        });
        items
            .into_iter()
            .map(|(k, s)| {
                let created_ts = if truthy(s.get("created_ts")) { crate::util::float_or0(s.get("created_ts")) } else { t };
                let exp = crate::util::float_or0(s.get("expires")).min(created_ts + max_s);
                json!({"id": &k[..8.min(k.len())], "key": k, "role": s["role"], "ip": s["ip"], "name": s.get("name").cloned().unwrap_or("".into()),
                    "ua": s.get("ua").cloned().unwrap_or("".into()), "created": s["created"], "last": s["last"],
                    "expires_in_h": py_round1((exp - t) / 3600.0)})
            })
            .collect()
    }

    // ---- баны --------------------------------------------------------------------------------------------------
    pub fn bans_map(&self) -> &Map<String, Value> {
        crate::util::obj(self.data.get("bans"))
    }

    pub fn bans(&self) -> Vec<Value> {
        let mut v: Vec<Value> = self.bans_map().values().cloned().collect();
        v.sort_by(|a, b| {
            b.get("at")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(a.get("at").and_then(Value::as_str).unwrap_or(""))
        });
        v
    }

    /// Адреса устройства, с которых входил участник (память банов ip_clients).
    pub fn ips_of(&self, client_id: &str) -> Vec<String> {
        if client_id.is_empty() {
            return vec![];
        }
        let mut out: Vec<String> = crate::util::obj(self.data.get("ip_clients"))
            .iter()
            .filter(|(_, r)| {
                r.get("cids")
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(client_id)))
            })
            .map(|(ip, _)| ip.clone())
            .collect();
        out.sort();
        out
    }

    /// Бан по идентификатору клиента и адресам его устройства (B20); сессии участника закрываются сразу.
    pub fn ban(
        &mut self,
        client_id: &str,
        name: &str,
        reason: &str,
        by: &str,
        ips: &[String],
    ) -> Option<Value> {
        let cid = py_strip(client_id).to_string();
        if cid.is_empty() {
            return None;
        }
        let protected = |s: &Value| {
            matches!(
                s.get("role").and_then(Value::as_str),
                Some("super_admin" | "dev_admin")
            )
        };
        let mut found: std::collections::BTreeSet<String> =
            ips.iter().filter(|x| ban_ip_ok(x)).cloned().collect();
        for sess in crate::util::obj(self.data.get("sessions")).values() {
            if sess.get("client_id").and_then(Value::as_str) == Some(cid.as_str())
                && !protected(sess)
            {
                if let Some(ip) = sess
                    .get("ip")
                    .and_then(Value::as_str)
                    .filter(|i| ban_ip_ok(i))
                {
                    found.insert(ip.to_string());
                }
            }
        }
        found.extend(self.ips_of(&cid));
        let rec = json!({"id": cid, "name": name.chars().take(80).collect::<String>(), "reason": reason.chars().take(200).collect::<String>(),
            "by": by, "at": crate::util::now_iso(), "ips": found.into_iter().take(16).collect::<Vec<_>>()});
        if !self.data.get("bans").is_some_and(Value::is_object) {
            self.data.insert("bans".into(), json!({}));
        }
        self.data["bans"]
            .as_object_mut()
            .unwrap()
            .insert(cid.clone(), rec.clone());
        if let Some(Value::Object(sessions)) = self.data.get_mut("sessions") {
            sessions.retain(|_, s| {
                !(s.get("client_id").and_then(Value::as_str) == Some(cid.as_str()) && !protected(s))
            });
        }
        self.save_quiet();
        Some(rec)
    }

    pub fn unban(&mut self, client_id: &str) -> bool {
        let existed = match self.data.get_mut("bans") {
            Some(Value::Object(b)) => b.shift_remove(client_id).is_some(),
            _ => false,
        };
        if existed {
            self.save_quiet();
        }
        existed
    }

    pub fn is_banned(&self, client_id: &str, ip: Option<&str>) -> bool {
        if !client_id.is_empty() && self.bans_map().contains_key(client_id) {
            return true;
        }
        if let Some(ip) = ip.filter(|i| !i.is_empty() && ban_ip_ok(i)) {
            return self.bans_map().values().any(|b| {
                b.get("ips")
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(ip)))
            });
        }
        false
    }

    // ---- ключи -------------------------------------------------------------------------------------------------
    pub fn agent_secret(&self) -> String {
        self.data
            .get("agent_secret")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    pub fn rotate_agent_secret(&mut self) -> String {
        let s = crate::util::new_token(24);
        self.data.insert("agent_secret".into(), s.clone().into());
        self.save_quiet();
        s
    }

    pub fn ensure_agent_secret(&mut self) -> String {
        let s = self.agent_secret();
        if s.is_empty() {
            self.rotate_agent_secret()
        } else {
            s
        }
    }

    pub fn node_master(&mut self) -> Vec<u8> {
        let mut key = self
            .data
            .get("node_master_v2")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if key.is_empty() {
            key = hex::encode(crate::util::random_bytes(32));
            self.data
                .insert("node_master_v2".into(), key.clone().into());
            self.save_quiet();
        }
        hex::decode(&key).unwrap_or_default()
    }

    pub fn synapse_key(&self) -> String {
        self.data
            .get("synapse_key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    pub fn install_token_valid(&self, tok: &str) -> bool {
        if tok.is_empty() {
            return false;
        }
        let rec = crate::util::obj(self.data.get("install_tokens"))
            .get(&token_hash(tok))
            .or_else(|| crate::util::obj(self.data.get("install_tokens")).get(tok));
        rec.is_some_and(|r| {
            crate::util::float_or0(r.get("expires")) > now()
                && crate::util::float_or0(r.get("uses_left")) > 0.0
        })
    }
}

fn num(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

/// `round(x, 1)` Python (банковское округление на границе — пренебрежимо).
pub fn py_round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

pub fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `state_files.tail_lines(path, n)`.
pub fn tail_lines(path: &Path, n: usize) -> Vec<String> {
    let Ok(data) = std::fs::read(path) else {
        return vec![];
    };
    let text = String::from_utf8_lossy(&data);
    let lines: Vec<String> = text
        .split('\n')
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
        .collect();
    let skip = lines.len().saturating_sub(n.max(1));
    lines.into_iter().skip(skip).collect()
}

/// `state_files.rotate(path, max_bytes, keep)`.
pub fn rotate(path: &Path, max_bytes: u64, keep: usize) -> bool {
    let Ok(md) = std::fs::metadata(path) else {
        return false;
    };
    if md.len() <= max_bytes {
        return false;
    }
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    for i in (1..=keep).rev() {
        let src = if i > 1 {
            path.with_file_name(format!("{name}.{}", i - 1))
        } else {
            path.to_path_buf()
        };
        let dst = path.with_file_name(format!("{name}.{i}"));
        if src.exists() && std::fs::rename(&src, &dst).is_err() {
            return false;
        }
    }
    true
}

/// `state_files.quarantine(path)`: копия нечитаемого файла рядом. -> можно ли писать в файл.
pub fn quarantine(path: &Path) -> bool {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    let mut target = path.with_file_name(format!("{name}.unreadable-{stamp}"));
    let mut n = 1;
    while target.exists() {
        target = path.with_file_name(format!("{name}.unreadable-{stamp}-{n}"));
        n += 1;
    }
    match std::fs::copy(path, &target) {
        Ok(_) => {
            println!(
                "[!] {name}: файл не читается; копия сохранена как {}, работа продолжается с пустым набором",
                target.file_name().unwrap().to_string_lossy()
            );
            true
        }
        Err(e) => {
            println!("[!] {name}: файл не читается, и копию сделать не удалось ({e}) — запись в него отключена до перезапуска");
            false
        }
    }
}
