//! Личность узла v2 (`creds.v2.json`) и файлы контура Shield (`shield\`) — те же имена, форматы и места, что
//! у `node_agent.py` и `shield.py`, поэтому уже зарегистрированный узел переходит на bf-agent без повторной
//! регистрации.
//!
//! `creds.v2.json` (`load_node_creds`, `save_node_creds`, стр. ~5370–5600): `{"v": 2, "node_id", "kver",
//! "k_node": hex, "v1_disabled", ["kver_prev", "k_node_prev", "prev_until"]}`; на Windows — DPAPI учётной
//! записи с меткой `BlackFox node creds v2`: `{"v": 2, "protected": "dpapi", "node_id", "blob": base64}`.
//! `shield\` (`shield.NodeCreds`): `ca.crt`, `node.crt`, `node.key` (PKCS#8, зашифрованный паролем из
//! `node.key.pass`, если он есть), `node.json`.

use std::path::{Path, PathBuf};

use base64::Engine;
use serde_json::{Value, json};

pub const CREDS_FILE_NAME: &str = "creds.v2.json";
const ENTROPY: &[u8] = b"BlackFox node creds v2";

/// Личность узла (`NODE_CREDS`).
#[derive(Debug, Clone, PartialEq)]
pub struct Creds {
    pub node_id: String,
    pub kver: i64,
    pub k_node: Vec<u8>,
    /// Прежний ключ на срок ротации: (kver_prev, k_node_prev, prev_until).
    pub prev: Option<(i64, Vec<u8>, f64)>,
    pub v1_disabled: bool,
}

pub fn node_id_ok(s: &str) -> bool {
    bf_proto::sign_v2::valid_node_id(s)
}

fn as_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

impl Creds {
    pub fn proto(&self) -> bf_proto::sign_v2::NodeCreds {
        bf_proto::sign_v2::NodeCreds {
            node_id: self.node_id.clone(),
            kver: self.kver,
            k_node: self.k_node.clone(),
            prev: self.prev.as_ref().map(|(k, key, until)| bf_proto::sign_v2::PrevKey {
                kver: *k,
                k_node: key.clone(),
                until: *until,
            }),
        }
    }

    /// Разобрать открытый JSON личности.
    pub fn from_value(raw: &Value) -> Result<Self, String> {
        let bad = || "файл личности узла: нужен объект v=2 с node_id".to_string();
        let o = raw.as_object().ok_or_else(bad)?;
        let node_id = o.get("node_id").and_then(Value::as_str).unwrap_or("");
        if o.get("v").and_then(as_i64) != Some(2) || !node_id_ok(node_id) {
            return Err(bad());
        }
        let kver = o.get("kver").and_then(as_i64).ok_or("файл личности узла: нет kver")?;
        let k_node = hex::decode(o.get("k_node").and_then(Value::as_str).unwrap_or(""))
            .map_err(|_| "файл личности узла: k_node — 32 байта в hex".to_string())?;
        if k_node.len() != 32 {
            return Err("файл личности узла: k_node — 32 байта в hex".into());
        }
        let prev = match o.get("k_node_prev").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            Some(h) => Some((
                o.get("kver_prev").and_then(as_i64).ok_or("kver_prev")?,
                hex::decode(h).map_err(|e| e.to_string())?,
                o.get("prev_until").and_then(Value::as_f64).unwrap_or(0.0),
            )),
            None => None,
        };
        Ok(Self {
            node_id: node_id.to_string(),
            kver,
            k_node,
            prev,
            v1_disabled: o.get("v1_disabled").is_some_and(|v| v.as_bool().unwrap_or(false)),
        })
    }

    /// Запись личности (`stored` в `rotate_key` и `finalize_v2`).
    pub fn to_value(&self) -> Value {
        let mut v = json!({"v": 2, "node_id": self.node_id, "kver": self.kver, "k_node": hex::encode(&self.k_node),
                           "v1_disabled": self.v1_disabled});
        if let Some((k, key, until)) = &self.prev {
            v["kver_prev"] = json!(k);
            v["k_node_prev"] = json!(hex::encode(key));
            v["prev_until"] = json!(until);
        }
        v
    }

    /// `load_node_creds`.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
        let mut raw: Value = serde_json::from_slice(text).map_err(|e| e.to_string())?;
        if raw.get("protected").and_then(Value::as_str) == Some("dpapi") {
            let blob = base64::engine::general_purpose::STANDARD
                .decode(raw.get("blob").and_then(Value::as_str).unwrap_or(""))
                .map_err(|e| e.to_string())?;
            let plain = bf_core::vault::unprotect(&blob, ENTROPY).map_err(|e| {
                format!("файл личности узла защищён DPAPI и не расшифровывается под этой учётной записью: {e}")
            })?;
            raw = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
        }
        Self::from_value(&raw)
    }
}

/// Чем защищён файл личности на этой системе.
pub fn protection() -> &'static str {
    if cfg!(windows) { "dpapi" } else { "file" }
}

/// `save_node_creds`: атомарно; на Windows — DPAPI, иначе открытым файлом с правами владельца.
/// `restrict` — ограничение прав (icacls) на пустой файл до записи. -> "dpapi" | "file".
pub fn save(path: &Path, creds: &Value, restrict: Option<&dyn Fn(&Path) -> Result<(), String>>) -> Result<&'static str, String> {
    let plain = serde_json::to_vec(creds).map_err(|e| e.to_string())?;
    let (method, payload) = if protection() == "dpapi" {
        match bf_core::vault::protect(&plain, ENTROPY) {
            Ok(blob) => (
                "dpapi",
                serde_json::to_vec(&json!({"v": 2, "protected": "dpapi", "node_id": creds.get("node_id"),
                                          "blob": base64::engine::general_purpose::STANDARD.encode(blob)}))
                .unwrap(),
            ),
            Err(e) => {
                eprintln!("[!] DPAPI недоступен ({e}) — личность узла сохранена файлом с правами владельца");
                ("file", plain)
            }
        }
    } else {
        ("file", plain)
    };
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".new");
    let tmp = PathBuf::from(tmp);
    let io = |e: std::io::Error| e.to_string();
    std::fs::write(&tmp, b"").map_err(io)?;
    if let Some(r) = restrict {
        r(&tmp)?;
    }
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp).map_err(io)?;
        f.write_all(&payload).map_err(io)?;
        f.sync_all().map_err(io)?;
    }
    std::fs::rename(&tmp, path).map_err(io)?;
    if let Some(r) = restrict {
        r(path)?;
    }
    Ok(method)
}

/// Файлы контура узла: `<папка>\shield\{ca.crt,node.crt,node.key,node.json,node.key.pass}`.
#[derive(Debug, Clone)]
pub struct ShieldFiles {
    pub dir: PathBuf,
}

impl ShieldFiles {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("shield"),
        }
    }
    pub fn ca(&self) -> PathBuf {
        self.dir.join("ca.crt")
    }
    pub fn crt(&self) -> PathBuf {
        self.dir.join("node.crt")
    }
    pub fn key(&self) -> PathBuf {
        self.dir.join("node.key")
    }
    pub fn meta_path(&self) -> PathBuf {
        self.dir.join("node.json")
    }
    pub fn pass_path(&self) -> PathBuf {
        self.dir.join("node.key.pass")
    }
    pub fn present(&self) -> bool {
        self.ca().is_file() && self.crt().is_file() && self.key().is_file()
    }
    pub fn password(&self) -> Option<String> {
        std::fs::read_to_string(self.pass_path())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    pub fn meta(&self) -> Value {
        std::fs::read(self.meta_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| json!({}))
    }
    pub fn hub_url(&self) -> String {
        self.meta()
            .get("hub_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string()
    }

    /// `NodeCreds.save`: ключ с паролем — пароль рядом в node.key.pass с правами владельца.
    pub fn save(
        &self,
        bundle: &Value,
        hub_url: &str,
        restrict: &dyn Fn(&Path) -> Result<(), String>,
    ) -> Result<Value, String> {
        let io = |e: std::io::Error| e.to_string();
        let s = |k: &str| bundle.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        std::fs::create_dir_all(&self.dir).map_err(io)?;
        std::fs::write(self.ca(), s("ca_pem")).map_err(io)?;
        std::fs::write(self.crt(), s("cert_pem")).map_err(io)?;
        let pass = s("key_pass");
        if !pass.is_empty() {
            std::fs::write(self.pass_path(), b"").map_err(io)?;
            restrict(&self.pass_path())?;
            std::fs::write(self.pass_path(), &pass).map_err(io)?;
        } else if self.pass_path().exists() {
            std::fs::remove_file(self.pass_path()).map_err(io)?;
        }
        std::fs::write(self.key(), s("key_pem")).map_err(io)?;
        restrict(&self.key())?;
        let pin = bf_proto::shield::cert_pin_pem(&s("ca_pem")).unwrap_or_default();
        let port = bundle.get("node_port").and_then(as_i64).filter(|p| *p != 0).unwrap_or(8768);
        let meta = json!({"identity": s("identity"), "hub_url": hub_url, "hub_identity": "hub", "node_port": port,
                          "ca_sha256": pin, "tofu": false, "saved_at": crate::machine::winops::local_time()});
        std::fs::write(self.meta_path(), serde_json::to_vec_pretty(&meta).unwrap()).map_err(io)?;
        Ok(meta)
    }

    /// Сменить адрес контура хаба, не трогая ключи: `prev` — адрес, на который можно вернуться.
    pub fn set_hub_url(&self, hub_url: &str, prev: Option<&str>) -> Result<(), String> {
        let mut meta = self.meta();
        let m = meta.as_object_mut().filter(|m| !m.is_empty()).ok_or("node.json узла не читается")?;
        m.insert("hub_url".into(), json!(hub_url));
        match prev {
            Some(p) => m.insert("hub_url_prev".into(), json!(p)),
            None => m.remove("hub_url_prev"),
        };
        let tmp = self.dir.join("node.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&meta).unwrap())
            .and_then(|()| std::fs::rename(&tmp, self.meta_path()))
            .map_err(|e| format!("node.json: {e}"))
    }

    pub fn clear(&self) {
        for p in [self.ca(), self.crt(), self.key(), self.meta_path(), self.pass_path()] {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Ограничение доступа к секретному файлу — только текущей учётной записи (`shield._restrict`).
pub fn restrict(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let sid = current_sid()?;
        let o = crate::machine::winops::run(
            &["icacls", &path.to_string_lossy(), "/inheritance:r", "/grant:r", &format!("*{sid}:F")],
            std::time::Duration::from_secs(10),
            None,
        );
        if o.0 != 0 {
            return Err(format!(
                "icacls не ограничил доступ к {}: {}",
                path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                o.1.trim().chars().take(200).collect::<String>()
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(windows)]
fn current_sid() -> Result<String, String> {
    static SID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(s) = SID.get() {
        return Ok(s.clone());
    }
    let (_, out) = crate::machine::winops::run(
        &["whoami", "/user", "/fo", "csv", "/nh"],
        std::time::Duration::from_secs(10),
        None,
    );
    let sid = out
        .trim()
        .rsplit(',')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"')
        .to_string();
    if !sid.starts_with("S-1-") {
        return Err("не удалось определить SID текущей учётной записи (whoami /user)".into());
    }
    Ok(SID.get_or_init(|| sid).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_with_dpapi_and_prev_key() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(CREDS_FILE_NAME);
        let c = Creds {
            node_id: "pc_1".into(),
            kver: 3,
            k_node: vec![7; 32],
            prev: Some((2, vec![9; 32], 1.5e9)),
            v1_disabled: true,
        };
        assert_eq!(save(&p, &c.to_value(), None).unwrap(), protection());
        let raw: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        if cfg!(windows) {
            assert_eq!(raw["protected"], "dpapi");
            assert!(raw.get("k_node").is_none(), "ключ не лежит открытым");
        }
        assert_eq!(Creds::load(&p).unwrap(), c);
        // открытый файл старого образца (Unix или без DPAPI) тоже читается
        std::fs::write(&p, serde_json::to_vec(&c.to_value()).unwrap()).unwrap();
        assert_eq!(Creds::load(&p).unwrap(), c);
        for bad in [json!({"v": 1, "node_id": "x", "kver": 1, "k_node": "00"}),
                    json!({"v": 2, "node_id": "Bad Id", "kver": 1, "k_node": hex::encode([1u8; 32])}),
                    json!({"v": 2, "node_id": "ok", "kver": 1, "k_node": "0011"})] {
            assert!(Creds::from_value(&bad).is_err(), "{bad}");
        }
    }
}
