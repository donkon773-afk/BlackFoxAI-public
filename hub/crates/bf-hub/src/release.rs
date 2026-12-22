//! POST /api/release — подписанные релизы агента (hub_parts/20_enroll.py `r_release`, `release_publish`,
//! `release_for_head`, `release_file`, `_toolbox_bundle_files`; release_sign.py `Releases`; enroll_boot.py `bundle_zip`).
//!
//! Ключ релиза — RSA-3072, файл зашифрован фразой релиза. Как и в Python, ключ создаёт и подписывает внешняя
//! программа openssl: фраза уходит ей через stdin и нигде не сохраняется (ни в настройках, ни в журнале).
//! Проверка подписи — чистый Rust (bf_proto::release). Маршрут — супер-админ с повторным паролем (ворота).
//!
//! Два вида выпуска с общей нумерацией: Python-агент (node_agent.py, shield.py, необязательный архив инструментов)
//! и bf-agent (один файл bf-agent.exe). Узел с Python-агентом принимает только свой состав файлов, bf-agent — только
//! свой; поэтому они подписываются отдельными манифестами. bf-agent.exe хаб берёт рядом с bf-hub.exe (`agent_exe`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::api::{Ctx, Handler};
use crate::app::App;
use crate::http::Resp;

/// Файлы пакета: (имя, содержимое).
type Files = Vec<(String, Vec<u8>)>;

const KEY_BITS: usize = 3072;
const E: u64 = 65537;
const FILES: [&str; 2] = ["node_agent.py", "shield.py"];
const BUNDLE: &str = "hub_toolbox.zip";
/// Агент узла на Rust: раздаётся узлам Windows вместо node_agent.py.
pub const AGENT_EXE: &str = "bf-agent.exe";

/// Вид агента узла и его выпуска.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// node_agent.py (+ shield.py, архив инструментов).
    Python,
    /// bf-agent.exe.
    Agent,
}

impl Kind {
    /// Вид по полю `agent` телеметрии или hello узла: `bf-agent` — Rust, остальное — Python-агент.
    pub fn of_agent(agent: &str) -> Kind {
        if agent == "bf-agent" {
            Kind::Agent
        } else {
            Kind::Python
        }
    }

    /// Обязательные файлы выпуска этого вида.
    fn files(self) -> &'static [&'static str] {
        match self {
            Kind::Python => &FILES,
            Kind::Agent => &[AGENT_EXE],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Python => "node_agent.py",
            Kind::Agent => "bf-agent",
        }
    }
}

/// Вид выпуска, в который входит файл.
pub fn kind_of_file(name: &str) -> Kind {
    if name == AGENT_EXE {
        Kind::Agent
    } else {
        Kind::Python
    }
}

/// Вид записи выпуска по составу файлов манифеста (у прежних записей — только Python-агент).
fn kind_of_rec(rec: &Value) -> Kind {
    let agent = rec
        .pointer("/manifest/files")
        .and_then(Value::as_array)
        .is_some_and(|f| f.iter().any(|x| x.get("name").and_then(Value::as_str) == Some(AGENT_EXE)));
    if agent {
        Kind::Agent
    } else {
        Kind::Python
    }
}

/// Где хаб берёт bf-agent.exe: `BLACKFOX_AGENT_EXE`, рядом с bf-hub.exe, в корне хаба.
fn agent_exe_path(app: &App) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("BLACKFOX_AGENT_EXE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let near = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join(AGENT_EXE)));
    near.into_iter()
        .chain(std::iter::once(app.base.join(AGENT_EXE)))
        .find(|p| p.is_file())
}

/// Содержимое bf-agent.exe, который хаб раздаёт узлам; пусто — файла нет. Кэш по (путь, время, размер).
pub fn agent_exe(app: &App) -> Vec<u8> {
    type Cached = (PathBuf, std::time::SystemTime, u64, std::sync::Arc<Vec<u8>>);
    static CACHE: Mutex<Option<Cached>> = Mutex::new(None);
    let Some(path) = agent_exe_path(app) else {
        return vec![];
    };
    let Ok(md) = std::fs::metadata(&path) else {
        return vec![];
    };
    let (mt, size) = (
        md.modified().unwrap_or(std::time::UNIX_EPOCH),
        md.len(),
    );
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, m, sz, data)) = g.as_ref() {
        if *p == path && *m == mt && *sz == size {
            return data.to_vec();
        }
    }
    match std::fs::read(&path) {
        Ok(d) if d.len() as u64 == size => {
            *g = Some((path, mt, size, std::sync::Arc::new(d.clone())));
            d
        }
        Ok(d) => d,
        Err(_) => vec![],
    }
}

/// Сборка раздаваемого bf-agent.exe — первые 12 знаков sha256 (так bf-agent называет свою сборку); пусто — файла нет.
pub fn agent_exe_build(app: &App) -> String {
    let d = agent_exe(app);
    if d.is_empty() {
        String::new()
    } else {
        hex::encode(Sha256::digest(&d))[..12].to_string()
    }
}
const BUNDLE_DIR: &str = "hub_toolbox";
const BUNDLE_MAX_FILES: usize = 64;

static LOCK: Mutex<()> = Mutex::new(());

pub fn post_handler(path: &str) -> Option<Handler> {
    match path {
        "/api/release" => Some(r_release),
        _ => None,
    }
}

struct Releases {
    root: PathBuf,
    key: PathBuf,
    pub_path: PathBuf,
    index: PathBuf,
}

fn releases(app: &App) -> Releases {
    let root = app.data_dir.join("releases");
    Releases {
        key: root.join("release.key"),
        pub_path: root.join("release_pub.json"),
        index: root.join("releases.json"),
        root,
    }
}

/// `state_files.read_json(path, dict)`: нет файла — None; битый или не объект — копия в карантин, None.
fn read_dict(path: &Path) -> Option<Map<String, Value>> {
    let raw = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(m)) => Some(m),
        _ => {
            crate::security::quarantine(path);
            None
        }
    }
}

/// `_pass(passphrase)`: не короче 8 байт, одной строкой.
fn pass(p: &str) -> Result<Vec<u8>, String> {
    if p.len() < 8 || p.contains(['\n', '\r']) {
        return Err("фраза релиза: не короче 8 знаков, одной строкой".into());
    }
    let mut v = p.as_bytes().to_vec();
    v.push(b'\n');
    Ok(v)
}

/// `_ossl(openssl, args, stdin)`: stdout или ReleaseError с текстом stderr.
fn ossl(openssl: Option<&str>, args: &[&str], stdin: &[u8]) -> Result<Vec<u8>, String> {
    let Some(prog) = openssl else {
        return Err("openssl не найден: он нужен хабу для подписи релизов".into());
    };
    let mut c = Command::new(prog);
    c.args(args)
        .env("MSYS_NO_PATHCONV", "1")
        .env("MSYS2_ARG_CONV_EXCL", "*")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let mut child = c.spawn().map_err(|e| format!("openssl: {e}"))?;
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(stdin);
    }
    let id = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let out = match rx.recv_timeout(Duration::from_secs(120)) {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(format!("openssl: {e}")),
        Err(_) => {
            #[cfg(unix)]
            let _ = Command::new("kill").args(["-9", &id.to_string()]).status();
            #[cfg(windows)]
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &id.to_string()])
                .status();
            return Err("openssl: timeout".into());
        }
    };
    if !out.status.success() {
        let raw = if out.stderr.is_empty() {
            &out.stdout
        } else {
            &out.stderr
        };
        let text: String = String::from_utf8_lossy(raw)
            .trim()
            .chars()
            .take(200)
            .collect();
        return Err(format!("openssl: {text}"));
    }
    Ok(out.stdout)
}

impl Releases {
    fn has_key(&self) -> bool {
        self.key.is_file() && self.pub_path.is_file()
    }

    fn public_key(&self) -> Option<Map<String, Value>> {
        let d = read_dict(&self.pub_path)?;
        let n_ok = d.get("n").is_some_and(|n| crate::util::truthy(Some(n)));
        (n_ok && d.get("e").and_then(Value::as_f64) == Some(E as f64)).then_some(d)
    }

    fn keygen(
        &self,
        openssl: Option<&str>,
        passphrase: &str,
    ) -> Result<Map<String, Value>, String> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if self.key.exists() {
            return Err("ключ релиза уже создан".into());
        }
        let _ = std::fs::create_dir_all(&self.root);
        let tmp = self.root.join("release.key.new");
        let tmp_s = tmp.to_string_lossy().to_string();
        let bits = format!("rsa_keygen_bits:{KEY_BITS}");
        let pw = pass(passphrase)?;
        ossl(
            openssl,
            &[
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                &bits,
                "-aes-256-cbc",
                "-pass",
                "stdin",
                "-out",
                &tmp_s,
            ],
            &pw,
        )?;
        crate::security::restrict(&tmp);
        let out = ossl(
            openssl,
            &[
                "rsa", "-in", &tmp_s, "-passin", "stdin", "-noout", "-modulus",
            ],
            &pass(passphrase)?,
        )?;
        let text = String::from_utf8_lossy(&out);
        let text = text.trim();
        let n = text
            .split_once('=')
            .map(|x| x.1)
            .unwrap_or(text)
            .to_lowercase();
        if n.len() < KEY_BITS / 4 - 2 {
            return Err("не удалось прочитать модуль ключа".into());
        }
        std::fs::rename(&tmp, &self.key).map_err(|e| e.to_string())?;
        let created = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        let text = bf_proto::pyjson::to_string(&json!({"n": n, "e": E, "created": created}))
            .unwrap_or_default();
        bf_store::write_atomic(&self.pub_path, text.as_bytes(), false)
            .map_err(|e| e.to_string())?;
        self.public_key()
            .ok_or_else(|| "не удалось прочитать модуль ключа".to_string())
    }

    fn sign(
        &self,
        openssl: Option<&str>,
        data: &[u8],
        passphrase: &str,
    ) -> Result<Vec<u8>, String> {
        let td = std::env::temp_dir().join(format!("bf-release-{}", crate::util::token_hex(8)));
        std::fs::create_dir_all(&td).map_err(|e| e.to_string())?;
        let src = td.join("m.bin");
        let sig = td.join("m.sig");
        let res = (|| {
            std::fs::write(&src, data).map_err(|e| e.to_string())?;
            let key = self.key.to_string_lossy().to_string();
            let sig_s = sig.to_string_lossy().to_string();
            let src_s = src.to_string_lossy().to_string();
            ossl(
                openssl,
                &[
                    "dgst", "-sha256", "-sign", &key, "-passin", "stdin", "-out", &sig_s, &src_s,
                ],
                &pass(passphrase)?,
            )?;
            std::fs::read(&sig).map_err(|e| e.to_string())
        })();
        let _ = std::fs::remove_dir_all(&td);
        let raw = res?;
        let ok = self
            .public_key()
            .and_then(|p| p.get("n").and_then(Value::as_str).map(String::from))
            .is_some_and(|n| bf_proto::release::rsa_pkcs1_verify(&n, data, &raw));
        if !ok {
            return Err("подпись не прошла собственную проверку".into());
        }
        Ok(raw)
    }

    fn load(&self) -> Vec<Value> {
        read_dict(&self.index)
            .and_then(|d| d.get("releases").and_then(Value::as_array).cloned())
            .unwrap_or_default()
    }

    fn save(&self, rows: &[Value]) -> Result<(), String> {
        let text = bf_store::render(
            &json!({"v": 1, "releases": rows}),
            bf_store::Layout::Indent(1),
        );
        bf_store::write_atomic(&self.index, text.as_bytes(), false).map_err(|e| e.to_string())
    }

    fn list(&self) -> Vec<Value> {
        self.load()
            .iter()
            .map(|r| {
                let mut m = Map::new();
                for k in ["seq", "build", "created", "notes", "revoked"] {
                    m.insert(k.into(), r.get(k).cloned().unwrap_or(Value::Null));
                }
                m.insert("kind".into(), json!(kind_of_rec(r).name()));
                Value::Object(m)
            })
            .collect()
    }

    /// Последний неотозванный релиз этого вида: (запись, файлы) или None.
    fn current(&self, kind: Kind) -> Option<(Value, Files)> {
        for rec in self.load().into_iter().rev() {
            if crate::util::truthy(rec.get("revoked")) || kind_of_rec(&rec) != kind {
                continue;
            }
            let d = self
                .root
                .join(crate::util::py_str(rec.get("seq").unwrap_or(&Value::Null)));
            let mut files = vec![];
            for name in kind.files() {
                files.push((name.to_string(), std::fs::read(d.join(name)).ok()?));
            }
            let b = d.join(BUNDLE);
            if kind == Kind::Python && b.is_file() {
                files.push((BUNDLE.to_string(), std::fs::read(&b).ok()?));
            }
            return Some((rec, files));
        }
        None
    }

    fn publish(
        &self,
        openssl: Option<&str>,
        kind: Kind,
        files: &[(String, Vec<u8>)],
        passphrase: &str,
        build: &str,
        notes: &str,
    ) -> Result<Value, String> {
        if !self.has_key() {
            return Err("ключ релиза не создан".into());
        }
        let get = |n: &str| files.iter().find(|(k, _)| k == n).map(|(_, v)| v);
        let mut names: Vec<&str> = kind.files().to_vec();
        if kind == Kind::Python && get(BUNDLE).is_some() {
            names.push(BUNDLE);
        }
        let bad = kind.files().iter().any(|n| get(n).is_none_or(|v| v.is_empty()))
            || files.iter().any(|(k, _)| !names.contains(&k.as_str()));
        if bad {
            return Err(match kind {
                Kind::Python => format!(
                    "в релиз входят файлы: {} и необязательный {BUNDLE}",
                    FILES.join(", ")
                ),
                Kind::Agent => format!("в релиз bf-agent входит один файл: {AGENT_EXE}"),
            });
        }
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows = self.load();
        let seq = rows
            .iter()
            .map(|r| crate::util::as_int(r.get("seq")).unwrap_or(0))
            .max()
            .unwrap_or(0)
            + 1;
        let build: String = build.chars().take(40).collect();
        let created = crate::util::now() as i64;
        let flist: Vec<Value> = names
            .iter()
            .map(|n| {
                let d = get(n).unwrap();
                json!({"name": n, "sha256": hex::encode(Sha256::digest(d)), "size": d.len()})
            })
            .collect();
        let manifest = json!({"v": 1, "channel": "stable", "seq": seq, "build": build, "created": created,
            "next_release_pub": null, "files": flist});
        let canon = bf_proto::release::canonical(&manifest).map_err(|e| e.to_string())?;
        let sig = self.sign(openssl, &canon, passphrase)?;
        let d = self.root.join(seq.to_string());
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        for n in &names {
            std::fs::write(d.join(n), get(n).unwrap()).map_err(|e| e.to_string())?;
        }
        let rec = json!({"seq": seq, "build": build, "created": created,
            "notes": notes.chars().take(300).collect::<String>(), "revoked": false, "manifest": manifest,
            "sig": hex::encode(sig)});
        rows.push(rec.clone());
        self.save(&rows)?;
        Ok(rec)
    }

    fn revoke(&self, seq: i64) -> bool {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows = self.load();
        let Some(rec) = rows.iter_mut().find(|r| {
            r.get("seq")
                .is_some_and(|s| s.as_i64() == Some(seq) || s.as_f64() == Some(seq as f64))
                && !crate::util::truthy(r.get("revoked"))
        }) else {
            return false;
        };
        rec["revoked"] = json!(true);
        self.save(&rows).is_ok()
    }
}

fn git(app: &App, args: &[&str]) -> Option<std::process::Output> {
    let mut c = Command::new("git");
    c.arg("-C").arg(&app.base).args(args);
    crate::net::run_timeout(c, Duration::from_secs(20))
}

/// `_toolbox_module_portable`: нет top-level `import hub_…`/`from hub_…`, кроме hub_toolbox.
fn module_portable(data: &[u8]) -> bool {
    let text = String::from_utf8_lossy(data);
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if i == 0 || chars[i - 1] == '\n' {
            for kw in ["import", "from"] {
                let k: Vec<char> = kw.chars().collect();
                if chars[i..].starts_with(&k) {
                    let mut j = i + k.len();
                    let ws = j;
                    while j < chars.len() && chars[j].is_whitespace() {
                        j += 1;
                    }
                    if j > ws && chars[j..].starts_with(&['h', 'u', 'b', '_']) {
                        let rest = &chars[j + 4..];
                        let toolbox = rest.starts_with(&['t', 'o', 'o', 'l', 'b', 'o', 'x'])
                            && !rest
                                .get(7)
                                .is_some_and(|c| c.is_alphanumeric() || *c == '_');
                        if !toolbox {
                            return false;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    true
}

/// `_toolbox_bundle_files()`: {путь: bytes} из HEAD:hub_toolbox/*.py, у хаба без git — с диска.
fn toolbox_bundle_files(app: &App) -> Vec<(String, Vec<u8>)> {
    let mut names = vec![];
    if let Some(o) = git(
        app,
        &["ls-tree", "-r", "--name-only", "HEAD", "hub_toolbox/"],
    ) {
        if o.status.success() {
            names = String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|n| {
                    n.starts_with("hub_toolbox/")
                        && n.ends_with(".py")
                        && !n.contains("__pycache__")
                })
                .map(String::from)
                .collect();
        }
    }
    let mut out = vec![];
    for n in names {
        if let Some(o) = git(app, &["show", &format!("HEAD:{n}")]) {
            if o.status.success() && !o.stdout.is_empty() && module_portable(&o.stdout) {
                out.push((n, o.stdout));
            }
        }
    }
    if out.is_empty() {
        let folder = app.base.join("hub_toolbox");
        let mut found = vec![];
        walk_py(&folder, &mut found);
        found.sort();
        for p in found {
            if let Ok(data) = std::fs::read(&p) {
                if module_portable(&data) {
                    let rel = p
                        .strip_prefix(&app.base)
                        .map(|r| r.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_default();
                    out.push((rel, data));
                }
            }
        }
    }
    out
}

fn walk_py(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.file_name().is_some_and(|n| n == "__pycache__") {
            continue;
        }
        if p.is_dir() {
            walk_py(&p, out);
        } else if p.extension().is_some_and(|x| x == "py") {
            out.push(p);
        }
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// `bootlib.bundle_zip(files)`: детерминированный zip (deflate, дата 1980-01-01, права 0644).
fn bundle_zip(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut norm: Vec<(String, &Vec<u8>)> = files
        .iter()
        .map(|(n, v)| (n.replace('\\', "/"), v))
        .collect();
    norm.sort_by(|a, b| a.0.cmp(&b.0));
    if norm.is_empty() || norm.len() > BUNDLE_MAX_FILES {
        return vec![];
    }
    for (n, _) in &norm {
        let parts: Vec<&str> = n.split('/').collect();
        if parts.len() < 2
            || parts[0] != BUNDLE_DIR
            || parts.iter().any(|p| matches!(*p, "" | "." | ".."))
        {
            return vec![];
        }
    }
    let mut out = vec![];
    let mut central = vec![];
    for (name, data) in &norm {
        let mut enc = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::new(6));
        let _ = enc.write_all(data);
        let comp = enc.finish().unwrap_or_default();
        let crc = crc32(data);
        let off = out.len() as u32;
        let nb = name.as_bytes();
        let date: u16 = 1 << 5 | 1; // 1980-01-01
        let mut local = vec![];
        local.extend(0x0403_4b50u32.to_le_bytes());
        local.extend(20u16.to_le_bytes());
        local.extend(0u16.to_le_bytes());
        local.extend(8u16.to_le_bytes());
        local.extend(0u16.to_le_bytes());
        local.extend(date.to_le_bytes());
        local.extend(crc.to_le_bytes());
        local.extend((comp.len() as u32).to_le_bytes());
        local.extend((data.len() as u32).to_le_bytes());
        local.extend((nb.len() as u16).to_le_bytes());
        local.extend(0u16.to_le_bytes());
        local.extend(nb);
        out.extend(&local);
        out.extend(&comp);
        central.extend(0x0201_4b50u32.to_le_bytes());
        central.extend(0x0314u16.to_le_bytes());
        central.extend(20u16.to_le_bytes());
        central.extend(0u16.to_le_bytes());
        central.extend(8u16.to_le_bytes());
        central.extend(0u16.to_le_bytes());
        central.extend(date.to_le_bytes());
        central.extend(crc.to_le_bytes());
        central.extend((comp.len() as u32).to_le_bytes());
        central.extend((data.len() as u32).to_le_bytes());
        central.extend((nb.len() as u16).to_le_bytes());
        central.extend([0u8; 8]);
        central.extend((0o644u32 << 16).to_le_bytes());
        central.extend(off.to_le_bytes());
        central.extend(nb);
    }
    let cd_off = out.len() as u32;
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((norm.len() as u16).to_le_bytes());
    out.extend((norm.len() as u16).to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(cd_off.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

/// Содержимое zip: [(имя, данные)] по центральному каталогу (stored/deflate). None — архив не читается.
pub(crate) fn zip_entries(raw: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let u16_at = |p: usize| raw.get(p..p + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |p: usize| {
        raw.get(p..p + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let eocd = (0..raw.len().saturating_sub(21))
        .rev()
        .find(|&p| u32_at(p) == Some(0x0605_4b50))?;
    let count = u16_at(eocd + 10)? as usize;
    let mut p = u32_at(eocd + 16)? as usize;
    let mut out = vec![];
    for _ in 0..count {
        if u32_at(p)? != 0x0201_4b50 {
            return None;
        }
        let method = u16_at(p + 10)?;
        let csize = u32_at(p + 20)? as usize;
        let nlen = u16_at(p + 28)? as usize;
        let elen = u16_at(p + 30)? as usize;
        let clen = u16_at(p + 32)? as usize;
        let loff = u32_at(p + 42)? as usize;
        let name = String::from_utf8_lossy(raw.get(p + 46..p + 46 + nlen)?).to_string();
        let lstart = loff + 30 + u16_at(loff + 26)? as usize + u16_at(loff + 28)? as usize;
        let comp = raw.get(lstart..lstart + csize)?;
        let data = match method {
            0 => comp.to_vec(),
            8 => {
                let mut d = vec![];
                std::io::Read::read_to_end(&mut flate2::read::DeflateDecoder::new(comp), &mut d)
                    .ok()?;
                d
            }
            _ => return None,
        };
        out.push((name, data));
        p += 46 + nlen + elen + clen;
    }
    Some(out)
}

/// `release_file(name)`: то, что хаб раздаёт узлам (HEAD, у хаба без git — файл с диска; bf-agent.exe — рядом с
/// bf-hub.exe).
fn release_file(app: &App, name: &str) -> Vec<u8> {
    if name == AGENT_EXE {
        return agent_exe(app);
    }
    if name == "node_agent.py" {
        return crate::nodes_life::agent_release(app).data;
    }
    if name == BUNDLE {
        let files = toolbox_bundle_files(app);
        return if files.is_empty() {
            vec![]
        } else {
            bundle_zip(&files)
        };
    }
    if let Some(o) = git(app, &["show", &format!("HEAD:{name}")]) {
        if o.status.success() && !o.stdout.is_empty() {
            return o.stdout;
        }
    }
    std::fs::read(app.base.join(name)).unwrap_or_default()
}

/// Файл релиза совпадает с тем, что хаб раздаёт сейчас. Архив пакета сравнивается по содержимому: сжатие
/// deflate у Python (zlib) и у Rust даёт разные байты при одинаковом составе.
fn same_file(app: &App, name: &str, data: &[u8]) -> bool {
    let cur = release_file(app, name);
    if cur == data {
        return true;
    }
    name == BUNDLE
        && match (zip_entries(data), zip_entries(&cur)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
}

/// `release_for_head()` -> запись релиза этого вида, совпадающего с тем, что хаб раздаёт, или None.
fn release_for_head(app: &App, rel: &Releases, kind: Kind) -> Option<Value> {
    let (rec, files) = rel.current(kind)?;
    for (name, data) in &files {
        if !same_file(app, name, data) {
            return None;
        }
    }
    Some(rec)
}

/// `release_publish(passphrase, notes)`: подписать то, что хаб раздаёт: выпуск Python-агента (если node_agent.py
/// есть) и выпуск bf-agent (если есть bf-agent.exe). -> опубликованные записи (сначала Python-агент).
fn release_publish(
    app: &App,
    rel: &Releases,
    passphrase: &str,
    notes: &str,
) -> Result<Vec<Value>, String> {
    let py = crate::nodes_life::agent_release(app);
    let exe = agent_exe(app);
    if py.data.is_empty() && exe.is_empty() {
        return Err(format!(
            "на хабе нет файлов агента: ни node_agent.py, ни {AGENT_EXE} рядом с bf-hub.exe"
        ));
    }
    // незакоммиченная правка Python-агента в рабочей копии — только когда он и берётся из git
    if !py.data.is_empty() && py.source == "git" {
        let mut args = vec!["diff", "--quiet", "HEAD", "--"];
        args.extend(FILES);
        args.push("hub_toolbox/");
        let mut c = Command::new("git");
        c.arg("-C").arg(&app.base).args(&args);
        let dirty = match c
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .stdin(Stdio::null())
            .status()
        {
            Ok(s) => !s.success(),
            Err(_) => false,
        };
        if dirty {
            return Err(
                "файлы агента изменены и не закоммичены — сначала коммит, потом публикация".into(),
            );
        }
    }
    let openssl = crate::security_tls::find_openssl();
    let mut out = vec![];
    if !py.data.is_empty() {
        let mut files: Vec<(String, Vec<u8>)> = FILES
            .iter()
            .map(|n| (n.to_string(), release_file(app, n)))
            .collect();
        let bundle = release_file(app, BUNDLE);
        if !bundle.is_empty() {
            files.push((BUNDLE.into(), bundle));
        }
        let build: String = hex::encode(Sha256::digest(&files[0].1))
            .chars()
            .take(12)
            .collect();
        out.push(rel.publish(
            openssl.as_deref(),
            Kind::Python,
            &files,
            passphrase,
            &build,
            notes,
        )?);
    }
    if !exe.is_empty() {
        let build = hex::encode(Sha256::digest(&exe))[..12].to_string();
        out.push(rel.publish(
            openssl.as_deref(),
            Kind::Agent,
            &[(AGENT_EXE.to_string(), exe)],
            passphrase,
            &build,
            notes,
        )?);
    }
    for rec in &out {
        let notes = crate::util::str_or_empty(rec.get("notes"));
        app.audit(
            "release_published",
            "",
            &format!(
                "релиз №{} ({}), сборка {}{}",
                rec["seq"],
                kind_of_rec(rec).name(),
                crate::util::str_or_empty(rec.get("build")),
                if notes.is_empty() {
                    String::new()
                } else {
                    format!(": {notes}")
                }
            ),
            "",
        );
    }
    Ok(out)
}

fn r_release(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let action = {
        let a = body.get("action");
        if crate::util::truthy(a) {
            crate::util::py_str(a.unwrap())
        } else {
            "status".into()
        }
    };
    let s = |k: &str| {
        let v = body.get(k);
        if crate::util::truthy(v) {
            crate::util::py_str(v.unwrap())
        } else {
            String::new()
        }
    };
    let rel = releases(c.app);
    let res: Result<Option<Resp>, String> = (|| match action.as_str() {
        "keygen" => {
            let openssl = crate::security_tls::find_openssl();
            let p = rel.keygen(openssl.as_deref(), &s("passphrase"))?;
            c.app.audit(
                "release_key_created",
                c.ip(),
                "ключ релиза создан",
                "super_admin",
            );
            let n = crate::util::str_or_empty(p.get("n"));
            let head: String = n.chars().take(16).collect();
            Ok(Some(Resp::json(
                200,
                &json!({"status": "ok", "release_pub": {"n": format!("{head}…"), "e": p.get("e")}}),
            )))
        }
        "publish" => {
            let recs = release_publish(c.app, &rel, &s("passphrase"), &s("notes"))?;
            let short = |rec: &Value| {
                let mut r = Map::new();
                for k in ["seq", "build", "created", "notes"] {
                    r.insert(k.into(), rec.get(k).cloned().unwrap_or(Value::Null));
                }
                r.insert("kind".into(), json!(kind_of_rec(rec).name()));
                Value::Object(r)
            };
            // «release» — как раньше (первый: Python-агент, если он есть); все выпуски — в «releases_published»
            Ok(Some(Resp::json(
                200,
                &json!({"status": "ok", "release": recs.first().map(short),
                        "releases_published": recs.iter().map(short).collect::<Vec<_>>()}),
            )))
        }
        "revoke" => {
            let seq = body
                .get("seq")
                .filter(|v| v.is_i64() || v.is_u64())
                .and_then(Value::as_i64);
            let Some(seq) = seq.filter(|&q| rel.revoke(q)) else {
                return Ok(Some(Resp::json(
                    404,
                    &json!({"error": "нет такого действующего релиза"}),
                )));
            };
            c.app.audit(
                "release_revoked",
                c.ip(),
                &format!("релиз №{seq} отозван"),
                "super_admin",
            );
            Ok(None)
        }
        "status" => Ok(None),
        _ => Ok(Some(Resp::json(
            400,
            &json!({"error": "action: status | keygen | publish | revoke"}),
        ))),
    })();
    match res {
        Err(e) => Resp::json(400, &json!({"error": e})),
        Ok(Some(r)) => r,
        Ok(None) => {
            let head = release_for_head(c.app, &rel, Kind::Python);
            let agent = release_for_head(c.app, &rel, Kind::Agent);
            Resp::json(
                200,
                &json!({"status": "ok", "has_key": rel.has_key(), "releases": rel.list(),
                    "head_published": head.is_some(), "head_seq": head.as_ref().and_then(|h| h.get("seq")).cloned(),
                    "agent_exe": !agent_exe(c.app).is_empty(), "agent_head_published": agent.is_some(),
                    "agent_head_seq": agent.as_ref().and_then(|h| h.get("seq")).cloned()}),
            )
        }
    }
}

// ---- для обновления агентов (agent_update.rs) и раздачи /e/release, /e/bundle (boot.rs) -------------------------

/// `release_for_head()`: опубликованный релиз этого вида, совпадающий с тем, что хаб раздаёт.
pub(crate) fn head_release(app: &App, kind: Kind) -> Option<Value> {
    release_for_head(app, &releases(app), kind)
}

/// Файлы выпуска: (имя, содержимое).
pub(crate) type ReleaseFiles = Vec<(String, Vec<u8>)>;

/// `RELEASES.current()`: последний неотозванный релиз этого вида (запись, файлы).
pub(crate) fn current_release_of(app: &App, kind: Kind) -> Option<(Value, ReleaseFiles)> {
    releases(app).current(kind)
}

/// `release_file(name)`: то, что хаб раздаёт узлам.
pub(crate) fn served_file(app: &App, name: &str) -> Vec<u8> {
    release_file(app, name)
}

/// `release_update_args(url, sha256)`: аргументы команды self_update для Python-агента. Узел старого образца берёт
/// url и sha256 (и файлы пакета), узел с закреплённым ключом релиза — только подписанный манифест.
pub(crate) fn release_update_args(app: &App, url: &str, sha256: &str) -> Value {
    let mut args = json!({"url": url, "sha256": sha256});
    let base = url.split("/node_agent.py").next().unwrap_or("").to_string();
    let ticket = match url.split_once("?u=") {
        Some((_, t)) => t.to_string(),
        None => crate::nodes_life::agent_ticket(900.0),
    };
    let rel = releases(app);
    if let Some(rec) = release_for_head(app, &rel, Kind::Python) {
        let names: Vec<String> = rel
            .current(Kind::Python)
            .map(|(_, f)| f.into_iter().map(|(n, _)| n).collect())
            .unwrap_or_default();
        let mut urls = Map::new();
        for n in names {
            urls.insert(n.clone(), json!(format!("{base}/e/release/{n}?u={ticket}")));
        }
        args["manifest"] = rec.get("manifest").cloned().unwrap_or(Value::Null);
        args["sig"] = rec.get("sig").cloned().unwrap_or(Value::Null);
        args["urls"] = Value::Object(urls);
    } else {
        let mut files = Map::new();
        for name in ["shield.py", BUNDLE] {
            let data = release_file(app, name);
            if !data.is_empty() {
                files.insert(
                    name.into(),
                    json!({"url": format!("{base}/e/bundle/{name}?u={ticket}"), "sha256": hex::encode(Sha256::digest(&data))}),
                );
            }
        }
        if !files.is_empty() {
            args["files"] = Value::Object(files);
        }
    }
    args
}

/// Аргументы self_update для узла с bf-agent: `url` (по билету) и `sha256` раздаваемого bf-agent.exe; если
/// опубликован выпуск bf-agent с тем же файлом — его подписанный манифест и адрес файла выпуска. Узел с закреплённым
/// ключом релиза принимает только манифест (sha256 из команды для него ничего не решает), как и Python-агент.
pub(crate) fn agent_update_args(app: &App, base: &str, ticket: &str, data: &[u8]) -> Value {
    let base = base.trim_end_matches('/');
    let mut args = json!({"agent": "bf-agent",
        "url": format!("{base}/e/bundle/{AGENT_EXE}?u={ticket}"),
        "sha256": hex::encode(Sha256::digest(data))});
    if let Some(rec) = release_for_head(app, &releases(app), Kind::Agent) {
        args["manifest"] = rec.get("manifest").cloned().unwrap_or(Value::Null);
        args["sig"] = rec.get("sig").cloned().unwrap_or(Value::Null);
        args["urls"] = json!({AGENT_EXE: format!("{base}/e/release/{AGENT_EXE}?u={ticket}")});
    }
    args
}

// ---- командная строка (hub_server.py `release_cli`) --------------------------------------------------------------

/// `release_cli(argv)`: `--releases` — список, `--release-revoke <№>` — отзыв, `--release-keygen` — ключ,
/// `--release-publish` — подписать и опубликовать. Фраза релиза — одна строка из stdin (`phrase()`), читается только
/// для ключа и публикации. Выпуск bf-agent опубликуется вместе с выпуском Python-агента — по строке на каждый.
pub(crate) fn cli(app: &App, argv: &[String], phrase: impl FnOnce() -> String) -> i32 {
    let has = |f: &str| argv.iter().any(|a| a == f);
    let rel = releases(app);
    let res: Result<i32, String> = (|| {
        if has("--releases") {
            let head = release_for_head(app, &rel, Kind::Python);
            let state = match head.as_ref().and_then(|h| h.get("seq")) {
                Some(seq) => format!("опубликована (№{})", crate::util::py_str(seq)),
                None => "не опубликована".into(),
            };
            let key = if rel.has_key() { "создан" } else { "нет" };
            println!("ключ релиза: {key}; текущая сборка {state}");
            if !agent_exe(app).is_empty() {
                let agent = release_for_head(app, &rel, Kind::Agent);
                let state = match agent.as_ref().and_then(|h| h.get("seq")) {
                    Some(seq) => format!("опубликована (№{})", crate::util::py_str(seq)),
                    None => "не опубликована".into(),
                };
                println!("{AGENT_EXE}: сборка {state}");
            }
            for r in rel.list() {
                let f = |k: &str| crate::util::py_str(r.get(k).unwrap_or(&Value::Null));
                let revoked = if crate::util::truthy(r.get("revoked")) { "отозван  " } else { "" };
                println!("  №{:<4} {}  {revoked}{}", f("seq"), f("build"), crate::util::str_or_empty(r.get("notes")));
            }
            return Ok(0);
        }
        if has("--release-revoke") {
            let arg = argv
                .iter()
                .position(|a| a == "--release-revoke")
                .and_then(|i| argv.get(i + 1))
                .cloned()
                .unwrap_or_default();
            let seq = if !arg.is_empty() && arg.bytes().all(|b| b.is_ascii_digit()) {
                arg.parse::<i64>().unwrap_or(0)
            } else {
                0
            };
            if !rel.revoke(seq) {
                println!("[!] нет такого действующего релиза");
                return Ok(2);
            }
            app.audit("release_revoked", "local", &format!("релиз №{seq} отозван"), "");
            println!("[*] релиз №{seq} отозван");
            return Ok(0);
        }
        let phrase = phrase();
        if has("--release-keygen") {
            let openssl = crate::security_tls::find_openssl();
            rel.keygen(openssl.as_deref(), &phrase)?;
            app.audit("release_key_created", "local", "ключ релиза создан", "");
            println!("[*] ключ релиза создан. Фразу хаб не хранит: без неё релиз не подписать — запишите её отдельно.");
            return Ok(0);
        }
        for rec in release_publish(app, &rel, &phrase, "")? {
            println!(
                "[*] релиз №{} опубликован (сборка {}). Узлы с закреплённым ключом получат его сами.",
                crate::util::py_str(rec.get("seq").unwrap_or(&Value::Null)),
                crate::util::str_or_empty(rec.get("build"))
            );
        }
        Ok(0)
    })();
    res.unwrap_or_else(|e| {
        println!("[!] {e}");
        2
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_modules() {
        assert!(module_portable(
            b"import os\nfrom hub_toolbox import core\n"
        ));
        assert!(!module_portable(b"import hub_files\n"));
        assert!(!module_portable(b"x=1\nfrom  hub_maps import y\n"));
        assert!(module_portable(b"  import hub_files\n"));
        assert!(!module_portable(b"import hub_toolboxes\n"));
    }

    #[test]
    fn zip_roundtrip() {
        let files = vec![
            ("hub_toolbox/b.py".to_string(), b"print(2)\n".repeat(50)),
            ("hub_toolbox/a.py".to_string(), b"print(1)\n".to_vec()),
        ];
        let z = bundle_zip(&files);
        let e = zip_entries(&z).unwrap();
        assert_eq!(e[0].0, "hub_toolbox/a.py");
        assert_eq!(e[1].1, files[0].1);
        assert!(bundle_zip(&[("x/a.py".into(), vec![1])]).is_empty());
    }

    #[test]
    fn crc_known() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }
}
