//! Статика web/ (hub_parts/17_http.py `send_head`): ETag/304, gzip, переезд каталога со слешем, без листинга.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::http::{send_error, Req, Resp};

const MIME: &str = include_str!("../../../defaults/mime.json");
const GZIP_EXTS: [&str; 9] = [
    "js",
    "mjs",
    "css",
    "html",
    "htm",
    "svg",
    "json",
    "webmanifest",
    "map",
];
const GZIP_MIN: u64 = 1024;

pub struct Mime {
    types: HashMap<String, String>,
    default: String,
}

impl Mime {
    pub fn embedded() -> Mime {
        let v: Value = serde_json::from_str(MIME).expect("вшитая таблица типов");
        let v = &v["value"];
        let types = v["types"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, t)| (k.clone(), t.as_str().unwrap_or("").to_string()))
            .collect();
        Mime {
            types,
            default: v["default"]
                .as_str()
                .unwrap_or("application/octet-stream")
                .to_string(),
        }
    }

    /// `guess_type(path)`: расширение как есть, потом в нижнем регистре.
    pub fn guess(&self, path: &Path) -> String {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let ext = match name.rfind('.') {
            Some(i) if i > 0 || !name.starts_with('.') => &name[i..],
            _ => "",
        };
        let ext = if name.starts_with('.') && name.matches('.').count() == 1 {
            ""
        } else {
            ext
        };
        if ext.is_empty() {
            return self.default.clone();
        }
        self.types
            .get(ext)
            .or_else(|| self.types.get(&ext.to_lowercase()))
            .cloned()
            .unwrap_or_else(|| self.default.clone())
    }
}

/// Кэш сжатых копий: (путь, mtime_ns, размер) -> gzip.
#[derive(Default)]
pub struct GzipCache(Mutex<HashMap<GzipKey, Arc<Vec<u8>>>>);

type GzipKey = (PathBuf, i128, u64);

pub fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(
        Vec::with_capacity(data.len() / 3 + 64),
        flate2::Compression::new(6),
    );
    let _ = e.write_all(data);
    e.finish().unwrap_or_default()
}

/// `_accepts_gzip`: токен gzip не выключен q=0 (последний встреченный решает).
pub fn accepts_gzip(req: &Req) -> bool {
    let mut accept = false;
    for part in req.h("Accept-Encoding").split(',') {
        let seg: Vec<&str> = part.split(';').map(str::trim).collect();
        if seg.first().is_some_and(|s| s.eq_ignore_ascii_case("gzip")) {
            let mut q = 1.0f64;
            for s in &seg[1..] {
                if s.to_lowercase().starts_with("q=") {
                    q = s[2..].trim().parse().unwrap_or(0.0);
                }
            }
            accept = q > 0.0;
        }
    }
    accept
}

/// `desktop_updates.matches_etag(values, revision)` — слабое сравнение списка ETag.
pub fn matches_etag(values: &[&str], revision: &str) -> bool {
    let value = values.join(",");
    if value.trim_matches([' ', '\t']) == "*" {
        return true;
    }
    let current = format!("\"{revision}\"");
    let b = value.as_bytes();
    let mut pos = 0usize;
    let mut matched = false;
    loop {
        let mut i = pos;
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
        let mut tag: Option<&str> = None;
        let mut j = i;
        if b[j..].starts_with(b"W/\"") {
            j += 2;
        }
        if j < b.len() && b[j] == b'"' {
            let start = j;
            let mut k = j + 1;
            while k < b.len()
                && b[k] != b'"'
                && (b[k] == b'!' || (b'#'..=b'~').contains(&b[k]) || b[k] >= 0x80)
            {
                k += 1;
            }
            if k < b.len() && b[k] == b'"' {
                tag = Some(&value[start..=k]);
                i = k + 1;
                while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
                    i += 1;
                }
            }
        }
        if let Some(t) = tag {
            matched |= t == current;
        }
        if i >= b.len() {
            return matched;
        }
        if b[i] != b',' {
            return false;
        }
        pos = i + 1;
    }
}

/// `translate_path`: путь запроса -> файл в web/ (без «..», с сохранением косой в конце).
pub fn translate_path(web_dir: &Path, path: &str) -> (PathBuf, bool) {
    let p = crate::routes::unquote(path);
    let trailing = p.trim_end().ends_with('/');
    let mut out = web_dir.to_path_buf();
    for word in p.split('/') {
        if word.is_empty()
            || word == "."
            || word == ".."
            || word.contains(['\\', ':']) && cfg!(windows)
        {
            continue;
        }
        out.push(word);
    }
    (out, trailing)
}

fn mtime_ns(md: &std::fs::Metadata) -> i128 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

/// Путь запроса во вшитом интерфейсе — как `translate_path`: без «.», «..» и пустых частей.
fn embedded_rel(path: &str) -> (String, bool) {
    let p = crate::routes::unquote(path);
    let trailing = p.trim_end().ends_with('/');
    let words: Vec<&str> = p
        .split('/')
        .filter(|w| {
            !(w.is_empty() || *w == "." || *w == ".." || w.contains(['\\', ':']) && cfg!(windows))
        })
        .collect();
    (words.join("/"), trailing)
}

/// Статика из вшитой копии интерфейса: те же коды, ETag/304, gzip и заголовки, что с диска.
fn serve_embedded(app: &crate::app::App, req: &Req) -> Resp {
    let (mut rel, trailing) = embedded_rel(&req.path);
    let mut file = crate::embedded::web_file(&rel);
    if file.is_none() && crate::embedded::web_dir_exists(&rel) {
        if !req.path.ends_with('/') {
            let mut loc = format!("{}/", req.path);
            if !req.query.is_empty() {
                loc = format!("{loc}?{}", req.query);
            }
            let mut r = Resp::new(301);
            r.add("Location", loc);
            r.add("Content-Length", "0");
            return r;
        }
        let dir = rel.clone();
        match ["index.html", "index.htm"].iter().find_map(|i| {
            let p = if dir.is_empty() {
                i.to_string()
            } else {
                format!("{dir}/{i}")
            };
            crate::embedded::web_file(&p).map(|f| (p, f))
        }) {
            Some((p, f)) => {
                rel = p;
                file = Some(f);
            }
            None => return send_error(404, Some("Not found")),
        }
    } else if trailing {
        return send_error(404, Some("File not found"));
    }
    let Some(f) = file else {
        return send_error(404, Some("File not found"));
    };
    let key = PathBuf::from("<web>").join(&rel);
    let ctype = app.mime.guess(&key);
    let ext = Path::new(&rel)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    respond(
        app,
        req,
        Meta {
            key,
            ctype,
            ext,
            size: f.data.len() as u64,
            mt: f.mtime_ns,
            modified: f.modified(),
        },
        || Ok(f.data.to_vec()),
    )
}

/// Что нужно ответу о файле статики (с диска или вшитом).
struct Meta {
    key: PathBuf,
    ctype: String,
    ext: String,
    size: u64,
    mt: i128,
    modified: std::time::SystemTime,
}

/// ETag/304, gzip и тело — общие для диска и вшитой копии.
fn respond(
    app: &crate::app::App,
    req: &Req,
    m: Meta,
    read: impl FnOnce() -> std::io::Result<Vec<u8>>,
) -> Resp {
    let Meta {
        key,
        ctype,
        ext,
        size,
        mt,
        modified,
    } = m;
    let etag_hex = format!("{mt:x}-{size:x}");
    let etag = format!("W/\"{etag_hex}\"");
    let inm = req.header_all("If-None-Match");
    if !inm.is_empty() && matches_etag(&inm, &etag_hex) {
        let mut r = Resp::new(304);
        r.add("ETag", etag);
        r.add("Last-Modified", httpdate::fmt_http_date(modified));
        return r;
    }
    let compressible = GZIP_EXTS.contains(&ext.as_str());
    let data = if req.method == "HEAD" && !(compressible && accepts_gzip(req) && size > GZIP_MIN) {
        None
    } else {
        match read() {
            Ok(d) => Some(d),
            Err(_) => return send_error(404, Some("File not found")),
        }
    };
    let gz = if compressible && accepts_gzip(req) && size > GZIP_MIN {
        let key = (key, mt, size);
        let cached = app.gzip.0.lock().unwrap().get(&key).cloned();
        Some(match cached {
            Some(c) => c,
            None => {
                let c = Arc::new(gzip_bytes(data.as_deref().unwrap_or(&[])));
                let mut g = app.gzip.0.lock().unwrap();
                if g.len() > 512 {
                    g.clear();
                }
                g.insert(key, c.clone());
                c
            }
        })
    } else {
        None
    };
    let mut r = Resp::new(200);
    r.add("Content-Type", ctype);
    if compressible {
        r.add("Vary", "Accept-Encoding");
    }
    match &gz {
        Some(g) => {
            r.add("Content-Encoding", "gzip");
            r.add("Content-Length", g.len().to_string());
        }
        None => r.add("Content-Length", size.to_string()),
    }
    r.add("ETag", etag);
    r.add("Last-Modified", httpdate::fmt_http_date(modified));
    if req.method != "HEAD" {
        r.body = match gz {
            Some(g) => g.to_vec(),
            None => data.unwrap_or_default(),
        };
    }
    r
}

/// Ответ на GET/HEAD статики (заголовки безопасности добавит общий слой). Папки интерфейса нет — вшитая копия.
pub fn serve(app: &crate::app::App, req: &Req) -> Resp {
    if !crate::embedded::web_on_disk(&app.web_dir) {
        return serve_embedded(app, req);
    }
    let (mut path, trailing) = translate_path(&app.web_dir, &req.path);
    if path.is_dir() {
        if !req.path.ends_with('/') {
            let mut loc = format!("{}/", req.path);
            if !req.query.is_empty() {
                loc = format!("{loc}?{}", req.query);
            }
            let mut r = Resp::new(301);
            r.add("Location", loc);
            r.add("Content-Length", "0");
            return r;
        }
        match ["index.html", "index.htm"]
            .iter()
            .map(|i| path.join(i))
            .find(|p| p.exists())
        {
            Some(p) => path = p,
            None => return send_error(404, Some("Not found")),
        }
    } else if trailing {
        return send_error(404, Some("File not found"));
    }
    let ctype = app.mime.guess(&path);
    let md = match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => m,
        _ => return send_error(404, Some("File not found")),
    };
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let meta = Meta {
        key: path.clone(),
        ctype,
        ext,
        size: md.len(),
        mt: mtime_ns(&md),
        modified: md.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
    };
    respond(app, req, meta, || std::fs::read(&path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_lists() {
        assert!(matches_etag(&["W/\"a-1\""], "a-1"));
        assert!(matches_etag(&["\"x\", W/\"a-1\""], "a-1"));
        assert!(matches_etag(&["\"x\"", "\"a-1\""], "a-1"));
        assert!(matches_etag(&[" * "], "zz"));
        assert!(!matches_etag(&["\"x\""], "a-1"));
        assert!(!matches_etag(&["garbage \"a-1\""], "a-1"));
        assert!(!matches_etag(&["a-1"], "a-1"));
    }

    #[test]
    fn mime_guess() {
        let m = Mime::embedded();
        assert_eq!(m.guess(Path::new("/w/app.JS")), "text/javascript");
        assert_eq!(
            m.guess(Path::new("/w/m.webmanifest")),
            "application/manifest+json"
        );
        assert_eq!(m.guess(Path::new("/w/index.html")), "text/html");
        assert_eq!(
            m.guess(Path::new("/w/x.unknownext")),
            "application/octet-stream"
        );
        assert_eq!(m.guess(Path::new("/w/.hidden")), "application/octet-stream");
    }
}
