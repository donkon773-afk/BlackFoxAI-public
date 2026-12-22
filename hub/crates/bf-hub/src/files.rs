//! Приложенные файлы: хранилище `<data>/files` (hub_files.py `FileStore`, `files_block`) и маршруты
//! POST /api/files/upload|list|delete, GET /api/files/get (18_post_handlers.py, 17_http.py), права на вложения
//! (12_threads.py `can_view_file`, `attachment_metas`).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::api::{Ctx, Handler};
use crate::app::{is_super_admin_role, App};
use crate::files_extract as fx;
use crate::http::Resp;
use crate::threads as th;
use crate::util::{now, now_iso, truthy};

const OWNER_NAME_MAX: usize = 120;
const PART_TTL: f64 = 3600.0;

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/files/upload" => r_files_upload,
        "/api/files/list" => r_files_list,
        "/api/files/delete" => r_files_delete,
        _ => return None,
    })
}

pub fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    Some(match path {
        "/api/files/get" => get_file,
        _ => return None,
    })
}

// ---- хранилище -----------------------------------------------------------------------------------------------------

pub struct FileStore {
    root: PathBuf,
    index: Map<String, Value>,
    /// записи чужой формы: хаб их не читает, при записи индекса они возвращаются в файл как есть
    foreign: Map<String, Value>,
    next_cleanup: f64,
}

#[derive(Debug)]
pub struct UploadError(pub u16, pub String);

fn plain_meta(m: &Value) -> bool {
    m.is_object()
        && ["id", "name", "ext", "kind"]
            .iter()
            .all(|k| m.get(*k).is_some_and(Value::is_string))
        && m.get("thread_id").is_none_or(Value::is_string)
}

fn s<'a>(m: &'a Value, k: &str) -> &'a str {
    m.get(k).and_then(Value::as_str).unwrap_or("")
}

static STORE: OnceLock<Result<Mutex<FileStore>, String>> = OnceLock::new();
static UPLOAD_LOCKS: [Mutex<()>; 32] = [const { Mutex::new(()) }; 32];

/// Хранилище хаба (открывается при первом обращении). Err — индекс не читается: файлы недоступны, пока его не
/// восстановят из копии (Python в этом случае не запускает хаб).
pub fn store(app: &App) -> Result<MutexGuard<'static, FileStore>, String> {
    match STORE.get_or_init(|| FileStore::open(&app.data_dir.join("files")).map(Mutex::new)) {
        Ok(m) => Ok(m.lock().unwrap_or_else(|e| e.into_inner())),
        Err(e) => Err(e.clone()),
    }
}

fn store_resp(app: &App) -> Result<MutexGuard<'static, FileStore>, Resp> {
    store(app).map_err(|e| {
        println!("[!] {e}");
        Resp::json(500, &json!({"error": e}))
    })
}

impl FileStore {
    pub fn open(root: &Path) -> Result<FileStore, String> {
        std::fs::create_dir_all(root).map_err(|e| format!("files: {e}"))?;
        let path = root.join("index.json");
        let index = match bf_store::read_json(&path) {
            Ok(None) => Map::new(),
            Ok(Some(Value::Object(m))) => m,
            _ => return Err(
                "files/index.json unreadable; restore a verified backup before starting the hub"
                    .into(),
            ),
        };
        let (mut plain, mut foreign) = (Map::new(), Map::new());
        for (k, v) in index {
            if plain_meta(&v) {
                plain.insert(k, v);
            } else {
                foreign.insert(k, v);
            }
        }
        if !foreign.is_empty() {
            println!(
                "[!] files/index.json: {} записей чужой формы оставлены как есть, в списке файлов их нет",
                foreign.len()
            );
        }
        let mut st = FileStore {
            root: root.to_path_buf(),
            index: plain,
            foreign,
            next_cleanup: 0.0,
        };
        let mut long = false;
        for m in st.index.values_mut() {
            let name = crate::util::str_or_empty(m.get("owner_name"));
            if name.chars().count() > OWNER_NAME_MAX {
                m["owner_name"] = json!(crate::util::clip(&name, OWNER_NAME_MAX));
                long = true;
            }
        }
        if long {
            st.save()?;
        }
        st.clean_uploads();
        Ok(st)
    }

    fn save(&self) -> Result<(), String> {
        let mut all = self.foreign.clone();
        for (k, v) in &self.index {
            all.insert(k.clone(), v.clone());
        }
        bf_store::write_json(
            &self.root.join("index.json"),
            &Value::Object(all),
            bf_store::Layout::Indent(1),
            false,
        )
        .map_err(|e| e.to_string())
    }

    fn extracted(&self, fid: &str) -> PathBuf {
        self.root.join(format!("{fid}.extracted.txt"))
    }

    pub fn get(&self, fid: &str) -> Option<Value> {
        self.index.get(fid).cloned()
    }

    pub fn path(&self, fid: &str) -> Option<PathBuf> {
        self.index
            .get(fid)
            .map(|m| self.root.join(format!("{fid}{}", s(m, "ext"))))
    }

    /// Текст файла; limit — предел символов (читается только начало файла).
    pub fn text(&self, fid: &str, limit: Option<usize>) -> String {
        text_at(&self.root, fid, limit)
    }

    pub fn image_data_url(&self, fid: &str) -> String {
        let Some(m) = self.get(fid) else {
            return String::new();
        };
        if s(&m, "kind") != "image" {
            return String::new();
        }
        let Some(p) = self.path(fid) else {
            return String::new();
        };
        let mime = match m.get("image_mime").and_then(Value::as_str) {
            Some(x) if !x.is_empty() => x.to_string(),
            _ => fx::image_mime(s(&m, "ext"))
                .unwrap_or("image/png")
                .to_string(),
        };
        match std::fs::read(p) {
            Ok(b) => format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(b)
            ),
            Err(_) => String::new(),
        }
    }

    pub fn list(&self, thread_id: Option<&str>) -> Vec<Value> {
        let mut items: Vec<Value> = self
            .index
            .values()
            .filter(|m| thread_id.is_none_or(|t| s(m, "thread_id") == t))
            .cloned()
            .collect();
        items.sort_by_key(|m| std::cmp::Reverse(crate::util::str_or_empty(m.get("ts"))));
        items
    }

    pub fn delete(&mut self, fid: &str) -> bool {
        let Some(m) = self.index.remove(fid) else {
            return false;
        };
        let _ = self.save();
        for p in [
            self.root.join(format!("{fid}{}", s(&m, "ext"))),
            self.extracted(fid),
            self.root.join(format!("{fid}.txt")),
        ] {
            let _ = std::fs::remove_file(p);
        }
        true
    }

    fn clean_uploads(&mut self) {
        let t = now();
        if t < self.next_cleanup {
            return;
        }
        self.next_cleanup = t + 300.0;
        let Ok(rd) = std::fs::read_dir(&self.root) else {
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let key = name
                .strip_prefix(".part-")
                .or_else(|| name.strip_prefix(".upload-receipt-"));
            let Some(key) = key else { continue };
            let hex = key.split('.').next().unwrap_or("");
            let lock = (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| UPLOAD_LOCKS[lock_slot(hex)].try_lock().ok())
                .flatten();
            if hex.len() == 64 && lock.is_none() {
                continue;
            }
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|d| d.as_secs_f64() > PART_TTL);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
            drop(lock);
        }
    }

    pub fn public(m: &Value) -> Value {
        let mut out = Map::new();
        for k in [
            "id",
            "name",
            "size",
            "kind",
            "chars",
            "note",
            "ts",
            "owner_name",
        ] {
            out.insert(k.into(), m.get(k).cloned().unwrap_or(Value::Null));
        }
        Value::Object(out)
    }
}

fn lock_slot(key: &str) -> usize {
    let h = Sha256::digest(key.as_bytes());
    usize::from(h[0]) % UPLOAD_LOCKS.len()
}

fn text_at(root: &Path, fid: &str, limit: Option<usize>) -> String {
    use std::io::Read;
    let read = |p: PathBuf, bytes: Option<usize>| -> Option<Vec<u8>> {
        let mut f = std::fs::File::open(p).ok()?;
        let mut buf = vec![];
        match bytes {
            None => f.read_to_end(&mut buf).ok()?,
            Some(n) => (&mut f).take(n as u64).read_to_end(&mut buf).ok()?,
        };
        Some(buf)
    };
    if let Some(raw) = read(
        root.join(format!("{fid}.extracted.txt")),
        limit.map(|l| l * 4),
    ) {
        let t = String::from_utf8_lossy(&raw).into_owned();
        return match limit {
            None => t,
            Some(l) => t.chars().take(l).collect(),
        };
    }
    // файл, загруженный до разделения имён
    match read(root.join(format!("{fid}.txt")), None) {
        Some(raw) => match String::from_utf8(raw) {
            Ok(t) => match limit {
                None => t,
                Some(l) => t.chars().take(l).collect(),
            },
            Err(_) => String::new(),
        },
        None => String::new(),
    }
}

/// `SAFE_NAME.sub("_", basename(name))[:120] or "file"`.
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let base = if base.is_empty() && name.is_empty() {
        "file"
    } else {
        base
    };
    let ok = |c: char| {
        c.is_alphanumeric()
            || c == '_'
            || ".-() ".contains(c)
            || ('\u{400}'..='\u{4ff}').contains(&c)
    };
    let mut out = String::new();
    let mut bad = false;
    for c in base.chars() {
        if ok(c) {
            if bad {
                out.push('_');
                bad = false;
            }
            out.push(c);
        } else {
            bad = true;
        }
    }
    if bad {
        out.push('_');
    }
    let out: String = out.chars().take(120).collect();
    if out.is_empty() {
        "file".into()
    } else {
        out
    }
}

/// `os.path.splitext(name)[1].lower()`.
pub fn ext_of(name: &str) -> String {
    let lead = name.len() - name.trim_start_matches('.').len();
    match name[lead..].rfind('.') {
        Some(i) => name[lead + i..].to_lowercase(),
        None => String::new(),
    }
}

/// Запись нового файла: байты на диск, текст извлекается без замка хранилища.
#[allow(clippy::too_many_arguments)]
fn add(
    app: &App,
    max_bytes: usize,
    name: &str,
    data: &[u8],
    thread_id: &str,
    owner_id: &str,
    owner_name: &str,
    reserved: Option<&str>,
    upload_key: &str,
) -> Result<Value, UploadError> {
    let root = {
        let mut st = store(app).map_err(|e| UploadError(500, e))?;
        st.clean_uploads();
        st.root.clone()
    };
    let name = safe_name(name);
    if data.len() > max_bytes {
        return Err(UploadError(
            413,
            format!("файл больше {} МБ", max_bytes / (1024 * 1024)),
        ));
    }
    let ext = ext_of(&name);
    let fid = reserved
        .map(String::from)
        .unwrap_or_else(|| crate::util::uuid_hex()[..12].to_string());
    let path = root.join(format!("{fid}{ext}"));
    std::fs::write(&path, data).map_err(|e| UploadError(500, format!("файл не записан: {e}")))?;
    let (text, kind, note) = fx::extract_text(&path, &ext, &name);
    if !text.is_empty() {
        let _ = std::fs::write(root.join(format!("{fid}.extracted.txt")), text.as_bytes());
    }
    let mut meta = json!({"id": fid, "name": name, "ext": ext, "size": data.len(), "kind": kind, "chars": text.chars().count(),
        "note": note, "preview_version": 2, "thread_id": thread_id, "owner_id": owner_id, "owner_name": owner_name, "ts": now_iso()});
    if kind == "image" {
        let mime = fx::image_mime(fx::image_format(&data[..data.len().min(32)]))
            .or_else(|| fx::image_mime(&ext))
            .unwrap_or("image/png");
        meta["image_mime"] = json!(mime);
    }
    if !upload_key.is_empty() {
        meta["upload_key"] = json!(upload_key);
    }
    let mut st = store(app).map_err(|e| UploadError(500, e))?;
    st.index.insert(fid, meta.clone());
    st.save().map_err(|e| UploadError(500, e))?;
    Ok(meta)
}

fn sha_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// `json.dumps(v, ensure_ascii=True)`.
fn dumps_ascii(v: &Value) -> String {
    let text = crate::util::dumps(v);
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

fn age(p: &Path) -> f64 {
    p.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.elapsed().ok())
        .map_or(0.0, |d| d.as_secs_f64())
}

fn write_sync(p: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(p)?;
    f.write_all(data)?;
    f.flush()?;
    f.sync_all()
}

/// `FileStore.add_chunk` -> (запись или None, создана ли).
#[allow(clippy::too_many_arguments)]
fn add_chunk(
    app: &App,
    max_bytes: usize,
    name: &str,
    raw: &[u8],
    thread_id: &str,
    owner_id: &str,
    owner_name: &str,
    body: &Value,
) -> Result<(Option<Value>, bool), UploadError> {
    let e = |code: u16, t: &str| Err(UploadError(code, t.to_string()));
    if owner_id.is_empty() {
        return e(
            403,
            "для загрузки частями нужен идентификатор авторизованного устройства",
        );
    }
    let uid = body.get("upload_id").and_then(Value::as_str).unwrap_or("");
    let uid_ok = (16..=32).contains(&uid.len())
        && uid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let (index, total) = (
        crate::util::as_int(body.get("index")),
        crate::util::as_int(body.get("total")),
    );
    let (Some(index), Some(total)) = (index, total) else {
        return e(400, "проверьте upload_id, index и total загрузки частями");
    };
    if !uid_ok || !(0 <= index && index < total && total <= 1000) {
        return e(400, "проверьте upload_id, index и total загрузки частями");
    }
    let file_size = match body.get("file_size") {
        None | Some(Value::Null) => None,
        v => match crate::util::as_int(v) {
            Some(n) if n >= 0 => Some(n as usize),
            _ => return e(400, "некорректный размер файла"),
        },
    };
    let mb = max_bytes / (1024 * 1024);
    if raw.len().max(file_size.unwrap_or(0)) > max_bytes {
        return Err(UploadError(413, format!("файл больше {mb} МБ")));
    }
    let key = sha_hex(format!("{owner_id}\0{uid}").as_bytes());
    let identity = sha_hex(
        dumps_ascii(&json!([
            name,
            thread_id,
            total,
            file_size.map_or(Value::Null, |n| json!(n))
        ]))
        .as_bytes(),
    );
    let digest = sha_hex(raw);
    let root = {
        let mut st = store(app).map_err(|e| UploadError(500, e))?;
        if index == 0 {
            st.next_cleanup = 0.0;
            st.clean_uploads();
        }
        st.root.clone()
    };
    let part = root.join(format!(".part-{key}.raw"));
    let progress = root.join(format!(".part-{key}.json"));
    let receipt = root.join(format!(".upload-receipt-{key}.json"));
    let _guard = UPLOAD_LOCKS[lock_slot(&key)]
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let io = |e: std::io::Error| UploadError(500, format!("частичная загрузка: {e}"));
    let mut complete = receipt.is_file();
    let mut manifest = if complete {
        receipt.clone()
    } else {
        progress.clone()
    };
    if manifest.is_file() && age(&manifest) > PART_TTL {
        let _ = std::fs::remove_file(&manifest);
        let _ = std::fs::remove_file(&part);
        complete = false;
        manifest = progress.clone();
    }
    let mut state = if manifest.is_file() {
        let st: Value = std::fs::read(&manifest)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(json!({}));
        if s(&st, "identity") != identity {
            return e(400, "параметры загрузки изменились: начните заново");
        }
        st
    } else if index == 0 {
        json!({"identity": identity, "hashes": [], "size": 0, "id": &crate::util::uuid_hex()[..12]})
    } else {
        return e(400, "загрузка частями прервана: начните заново");
    };
    let hashes: Vec<String> = state["hashes"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|h| h.as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default();
    let have = hashes.len() as i64;
    let done_size = state["size"].as_u64().unwrap_or(0) as usize;
    if index > have {
        return Err(UploadError(
            409,
            format!("ожидается часть с индексом {have}"),
        ));
    }
    if index < have {
        if digest != hashes[index as usize] {
            return e(409, "уже полученная часть отличается по содержимому");
        }
    } else {
        let size = done_size + raw.len();
        if size > max_bytes {
            return Err(UploadError(413, format!("файл больше {mb} МБ")));
        }
        if let Some(fs) = file_size {
            if size > fs || (index == total - 1 && size != fs) {
                return e(400, "размер частей не совпадает с размером файла");
            }
        }
        // сбой между дозаписью и заменой манифеста оставляет незакреплённый хвост: дозапись идёт с последнего
        // закреплённого смещения
        let part_len = part.metadata().map(|m| m.len() as usize).ok();
        if done_size > 0 && part_len.is_none_or(|l| l < done_size) {
            return e(400, "частичная загрузка повреждена: начните заново");
        }
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&part)
                .map_err(io)?;
            f.seek(SeekFrom::Start(done_size as u64)).map_err(io)?;
            f.set_len(done_size as u64).map_err(io)?;
            f.write_all(raw).map_err(io)?;
            f.flush().map_err(io)?;
            f.sync_all().map_err(io)?;
        }
        let mut hs = hashes.clone();
        hs.push(digest);
        state["hashes"] = json!(hs);
        state["size"] = json!(size);
        let tmp = progress.with_extension("tmp");
        write_sync(&tmp, crate::util::dumps(&state).as_bytes()).map_err(io)?;
        std::fs::rename(&tmp, &progress).map_err(io)?;
    }
    if index < total - 1 {
        return Ok((None, false));
    }
    let fid = s(&state, "id").to_string();
    let existing = store(app).map_err(|e| UploadError(500, e))?.get(&fid);
    let mut created = false;
    let meta = match existing {
        Some(m) => {
            if s(&m, "owner_id") != owner_id || s(&m, "upload_key") != key {
                return e(409, "идентификатор файла уже занят: начните заново");
            }
            m
        }
        None => {
            if complete {
                return e(410, "ранее загруженный файл удалён");
            }
            let want = state["size"].as_u64().unwrap_or(0);
            if part.metadata().map(|m| m.len()).ok() != Some(want) {
                return e(409, "размер временного файла изменился: начните заново");
            }
            let data = std::fs::read(&part).map_err(io)?;
            created = true;
            add(
                app,
                max_bytes,
                name,
                &data,
                thread_id,
                owner_id,
                owner_name,
                Some(&fid),
                &key,
            )?
        }
    };
    if !complete {
        std::fs::rename(&progress, &receipt).map_err(io)?;
    }
    let _ = std::fs::remove_file(&part);
    Ok((Some(meta), created))
}

// ---- права и вложения ----------------------------------------------------------------------------------------------

/// `can_view_file`.
pub fn can_view_file(app: &App, meta: Option<&Value>, role: &str, user_id: &str) -> bool {
    let Some(m) = meta else { return false };
    let tid = s(m, "thread_id");
    let linked = if tid.is_empty() {
        None
    } else {
        app.threads.get(tid)
    };
    is_super_admin_role(Some(role))
        || match linked {
            Some(t) => th::can_view(Some(&t), role, user_id),
            None => !user_id.is_empty() && s(m, "owner_id") == user_id,
        }
}

/// `attachment_metas`: недоверенные id или записи -> записи хранилища, к которым у пользователя есть доступ.
/// Err((код, текст)): 400 — неверная форма, 403 — нет доступа.
pub fn attachment_metas(
    app: &App,
    values: Option<&Value>,
    role: &str,
    user_id: &str,
) -> Result<Vec<Value>, (u16, String)> {
    let empty = vec![];
    let list = match values {
        v if !truthy(v) => &empty,
        Some(Value::Array(a)) if a.len() <= 12 => a,
        _ => return Err((400, "attachments must be a list of at most 12 files".into())),
    };
    let st = store(app).map_err(|e| (500, e))?;
    let mut out = vec![];
    for v in list {
        let fid = match v {
            Value::Object(o) => o.get("id"),
            other => Some(other),
        };
        let Some(Value::String(fid)) = fid else {
            return Err((400, "invalid attachment id".into()));
        };
        let meta = st.get(fid);
        if !can_view_file(app, meta.as_ref(), role, user_id) {
            return Err((403, "Нет доступа к приложенному файлу".into()));
        }
        out.push(FileStore::public(meta.as_ref().unwrap()));
    }
    Ok(out)
}

fn int_setting(app: &App, key: &str, d: i64) -> i64 {
    app.cfg()
        .settings
        .pointer(&format!("/files/{key}"))
        .and_then(|v| crate::util::as_num(Some(v)))
        .map_or(d, |x| x as i64)
}

/// `files_block`: текст приложенных файлов для промпта.
pub fn files_block(app: &App, files: &[Value], per_file: usize, total: usize) -> String {
    let Ok(st) = store(app) else {
        return String::new();
    };
    let mut parts: Vec<String> = vec![];
    let mut used = 0usize;
    for f in files {
        if !f.is_object() {
            continue;
        }
        let fid = s(f, "id").to_string();
        let mut m = st.get(&fid).unwrap_or_else(|| f.clone());
        let name = match m.get("name") {
            Some(v) if truthy(Some(v)) => crate::util::py_str(v),
            _ => "файл".into(),
        };
        if s(&m, "kind") == "image" {
            let size = m.get("size").and_then(Value::as_i64).unwrap_or(0);
            let desc = if fid.is_empty() {
                String::new()
            } else {
                st.text(&fid, Some(240))
            };
            parts.push(format!(
                "--- {name} — изображение ({} КБ) ---{}",
                size.div_euclid(1024),
                if desc.is_empty() {
                    String::new()
                } else {
                    format!("\n{desc}")
                }
            ));
            continue;
        }
        let limit = per_file.min(total.saturating_sub(used));
        let text = if fid.is_empty() {
            String::new()
        } else {
            st.text(&fid, Some(limit + 1))
        };
        if !fid.is_empty() && s(&m, "kind") == "binary" {
            if let Some(x) = st.get(&fid) {
                m = x;
            }
        }
        if text.is_empty() {
            let note = match m.get("note") {
                Some(v) if truthy(Some(v)) => crate::util::py_str(v),
                _ => "текст не извлечён".into(),
            };
            parts.push(format!("--- {name} — {note} ---"));
            continue;
        }
        let cut: String = text.chars().take(limit).collect();
        let cut_len = cut.chars().count();
        let text_len = text.chars().count();
        used += cut_len;
        let chars = crate::util::as_int(m.get("chars")).unwrap_or(0).max(0) as usize;
        let whole = chars.max(text_len);
        let tail = if text_len > cut_len {
            format!("\n… (обрезано: показано {cut_len} из {whole} символов)")
        } else {
            String::new()
        };
        let detail = match m.get("note") {
            Some(v) if truthy(Some(v)) => format!("\n{}", crate::util::py_str(v)),
            _ => String::new(),
        };
        parts.push(format!(
            "--- {name} ({whole} симв.) ---{detail}\n{cut}{tail}"
        ));
        if used >= total {
            parts.push("… (общий лимит контекста файлов исчерпан)".into());
            break;
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("=== ПРИЛОЖЕННЫЕ ФАЙЛЫ ===\n{}", parts.join("\n\n"))
    }
}

/// Блок файлов к сообщению первого этапа (настройки files.per_file_chars / total_chars).
pub fn turn_block(app: &App, files: &[Value]) -> String {
    let per = int_setting(app, "per_file_chars", 40000).max(0) as usize;
    let total = int_setting(app, "total_chars", 120000).max(0) as usize;
    files_block(app, files, per, total)
}

/// Блок файлов сообщения из истории (files.history_chars).
pub fn history_block(app: &App, files: &[Value]) -> String {
    let hc = int_setting(app, "history_chars", 6000).max(0) as usize;
    files_block(app, files, hc, hc * 3)
}

/// Изображения вложений как data URL (для узлов с vision).
pub fn image_urls(app: &App, files: &[Value]) -> Vec<String> {
    let Ok(st) = store(app) else { return vec![] };
    files
        .iter()
        .filter(|f| s(f, "kind") == "image")
        .map(|f| st.image_data_url(s(f, "id")))
        .filter(|u| !u.is_empty())
        .collect()
}

// ---- маршруты ------------------------------------------------------------------------------------------------------

fn err(code: u16, text: &str) -> Resp {
    Resp::json(code, &json!({"error": text}))
}

fn decode_b64(data: &str) -> Option<Vec<u8>> {
    let mut data = data;
    if data.starts_with("data:") {
        let (header, rest) = data.split_once(',')?;
        if !header.to_lowercase().ends_with(";base64") {
            return None;
        }
        data = rest;
    }
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireCanonical),
    );
    engine.decode(data).ok()
}

fn tid_value(body: &Value) -> Result<String, ()> {
    match body.get("thread_id") {
        v if !truthy(v) => Ok(String::new()),
        Some(Value::String(t)) => Ok(t.clone()),
        _ => Err(()),
    }
}

pub fn r_files_upload(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (Some(Value::String(name)), Some(Value::String(data))) =
        (body.get("name"), body.get("data"))
    else {
        return err(400, "нужны name и data (base64)");
    };
    let name = crate::security::py_strip(name).to_string();
    if name.is_empty() {
        return err(400, "нужны name и data (base64)");
    }
    let Some(raw) = decode_b64(data) else {
        return err(400, "data не base64");
    };
    let max_bytes = (int_setting(c.app, "max_mb", 100).max(0) as usize) * 1024 * 1024;
    let role = c.role.clone();
    let (user_id, user_name) = c.app.request_identity(c.req, Some(&c.client));
    let Ok(tid) = tid_value(body) else {
        return err(403, "Нет доступа к чату");
    };
    if !tid.is_empty() && !th::can_view(c.app.threads.get(&tid).as_ref(), &role, &user_id) {
        return err(403, "Нет доступа к чату");
    }
    let chunked = body.get("total").is_some_and(|t| t.as_f64() != Some(1.0))
        || body.get("upload_id").is_some();
    let res = if chunked {
        add_chunk(
            c.app, max_bytes, &name, &raw, &tid, &user_id, &user_name, body,
        )
    } else {
        add(
            c.app, max_bytes, &name, &raw, &tid, &user_id, &user_name, None, "",
        )
        .map(|m| (Some(m), true))
    };
    let (meta, created) = match res {
        Ok((Some(m), created)) => (m, created),
        Ok((None, _)) => {
            return c.ok(
                200,
                json!({"part": body["index"], "total": body["total"], "chunk_version": 2}),
            );
        }
        Err(UploadError(code, text)) => return err(code, &text),
    };
    let fid = s(&meta, "id").to_string();
    if created {
        c.app.audit(
            "file_upload",
            c.ip(),
            &format!(
                "{} ({} б, {})",
                s(&meta, "name"),
                meta["size"],
                s(&meta, "kind")
            ),
            &role,
        );
    }
    let Ok(st) = store_resp(c.app) else {
        return err(500, "хранилище файлов недоступно");
    };
    let preview = st.text(&fid, Some(400));
    let current = st.get(&fid).unwrap_or(meta);
    c.ok(
        200,
        json!({"file": FileStore::public(&current), "preview": preview}),
    )
}

pub fn r_files_list(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let role = c.role.clone();
    let (user_id, _) = c.app.request_identity(c.req, Some(&c.client));
    let tid = match tid_value(body) {
        Ok(t) => t,
        Err(()) => return err(403, "Нет доступа к чату"),
    };
    if !tid.is_empty() && !th::can_view(c.app.threads.get(&tid).as_ref(), &role, &user_id) {
        return err(403, "Нет доступа к чату");
    }
    let items = match store_resp(c.app) {
        Ok(st) => st.list(if tid.is_empty() { None } else { Some(&tid) }),
        Err(r) => return r,
    };
    let sup = is_super_admin_role(Some(&role));
    let visible: Vec<Value> = items
        .iter()
        .filter(|m| {
            let t = s(m, "thread_id");
            let linked = if t.is_empty() {
                None
            } else {
                c.app.threads.get(t)
            };
            sup || match linked {
                Some(l) => th::can_view(Some(&l), &role, &user_id),
                None => s(m, "owner_id") == user_id,
            }
        })
        .map(FileStore::public)
        .collect();
    c.ok(200, json!({"files": visible}))
}

pub fn r_files_delete(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let fid = crate::util::str_or_empty(body.get("id"));
    let mut st = match store_resp(c.app) {
        Ok(st) => st,
        Err(r) => return r,
    };
    let Some(m) = st.get(&fid) else {
        return err(404, "нет такого файла");
    };
    let role = c.role.clone();
    let (user_id, _) = c.app.request_identity(c.req, Some(&c.client));
    let owner = s(&m, "owner_id");
    if !is_super_admin_role(Some(&role)) && (owner.is_empty() || owner != user_id) {
        return err(403, "чужой файл может удалить только супер-администратор");
    }
    st.delete(s(&m, "id"));
    c.ok(200, json!({"status": "ok"}))
}

const QUOTE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~')
    .remove(b'/');

pub fn get_file(c: &mut Ctx<'_>) -> Resp {
    let id = c.req.q("id").into_iter().next().unwrap_or_default();
    let (meta, path) = match store_resp(c.app) {
        Ok(st) => (st.get(&id), st.path(&id)),
        Err(r) => return r,
    };
    let (Some(m), Some(p)) = (meta, path) else {
        return err(404, "нет такого файла");
    };
    if !p.exists() {
        return err(404, "нет такого файла");
    }
    let role = c.role.clone();
    let (user_id, _) = c.app.request_identity(c.req, Some(&c.client));
    if !can_view_file(c.app, Some(&m), &role, &user_id) {
        return err(403, "Нет доступа к файлу");
    }
    let data = match std::fs::read(&p) {
        Ok(d) => d,
        Err(_) => return err(404, "нет такого файла"),
    };
    let ctype = fx::image_mime(s(&m, "ext")).unwrap_or("application/octet-stream");
    Resp::bytes(200, ctype, data).header(
        "Content-Disposition",
        format!(
            "attachment; filename*=UTF-8''{}",
            percent_encoding::utf8_percent_encode(s(&m, "name"), QUOTE)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_like_python() {
        assert_eq!(safe_name("../a b/отчёт?.txt"), "отчёт_.txt");
        assert_eq!(safe_name(""), "file");
        assert_eq!(ext_of(".bashrc"), "");
        assert_eq!(ext_of("A.TXT"), ".txt");
        assert_eq!(ext_of("x.tar.gz"), ".gz");
    }

    #[test]
    fn base64_strict() {
        assert_eq!(decode_b64(""), Some(vec![]));
        assert_eq!(
            decode_b64("data:application/octet-stream;base64,"),
            Some(vec![])
        );
        assert_eq!(decode_b64("bad*base64"), None);
        assert_eq!(decode_b64("data:text/plain,raw"), None);
        assert_eq!(decode_b64("eA=="), Some(b"x".to_vec()));
    }

    #[test]
    fn store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let st = FileStore::open(dir.path()).unwrap();
        assert!(st.list(None).is_empty());
        std::fs::write(dir.path().join("abc.extracted.txt"), "строка").unwrap();
        assert_eq!(st.text("abc", Some(3)), "стр");
    }
}
