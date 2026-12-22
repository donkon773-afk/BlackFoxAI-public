//! Загрузки моделей и движков на узел: `Downloads` (node_agent.py стр. ~2016–2323), `safe_model_dest`,
//! `check_download_url` (~1900–2000), `install_engine` и `_fetch_pinned` (~3260–3500).
//!
//! Под финальным именем файл появляется только целиком: размер сверяется с Content-Length/Content-Range,
//! при заданном sha256 — и хэш; оборванная загрузка оставляет `.part` (и `.part.src` с адресом), повтор
//! с той же ссылкой докачивает запросом Range. Каждое перенаправление проходит ту же проверку адреса.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{HubNode, VERSION};

struct Job {
    data: Mutex<Value>,
    cancel: AtomicBool,
    pid: Mutex<Option<u32>>,
}

impl Job {
    fn set(&self, k: &str, v: Value) {
        self.data.lock().unwrap()[k] = v;
    }
    fn log(&self, line: impl Into<String>) {
        let mut d = self.data.lock().unwrap();
        let mut log: Vec<Value> = d["log"].as_array().cloned().unwrap_or_default();
        log.push(json!(line.into().chars().take(200).collect::<String>()));
        if log.len() > 200 {
            log.drain(..log.len() - 120);
        }
        d["log"] = Value::Array(log);
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
pub struct Downloads {
    jobs: Mutex<HashMap<String, Arc<Job>>>,
}

fn public(j: &Job) -> Value {
    let mut d = j.data.lock().unwrap().clone();
    let log: Vec<Value> = d["log"].as_array().cloned().unwrap_or_default();
    d["log"] = json!(log[log.len().saturating_sub(12)..]);
    d
}

fn re(s: &str) -> Regex {
    Regex::new(s).unwrap()
}

impl Downloads {
    pub fn list(&self) -> Vec<Value> {
        let jobs = self.jobs.lock().unwrap();
        let mut v: Vec<&Arc<Job>> = jobs.values().collect();
        v.sort_by(|a, b| {
            let t = |j: &Job| j.data.lock().unwrap()["started"].as_f64().unwrap_or(0.0);
            t(b).partial_cmp(&t(a)).unwrap_or(std::cmp::Ordering::Equal)
        });
        v.into_iter().take(30).map(|j| public(j)).collect()
    }

    /// `Downloads.start`. Источник: `engine:<движок>` (только engine_install), `url:`/`http(s)://`,
    /// `ollama:<имя>`, `hf:автор/репо[@ветка]`, `lms:<имя>` или имя для `lms get`.
    pub fn start(&self, node: &Arc<HubNode>, source: &str, dest_subdir: &str, sha256: &str) -> Value {
        let source = source.trim().to_string();
        if source.is_empty() {
            return json!({"error": "empty source"});
        }
        let engine_install = source.starts_with("engine:");
        let sha256 = sha256.trim().to_lowercase();
        if !sha256.is_empty() && !re(r"^[0-9a-f]{64}$").is_match(&sha256) {
            return json!({"error": "sha256: 64 шестнадцатеричных знака или пусто"});
        }
        let check = (|| -> Result<(), String> {
            if engine_install {
                if super::engines::engine(&source[7..]).is_none() {
                    return Err("неизвестный движок".into());
                }
                let busy = self.jobs.lock().unwrap().values().any(|j| {
                    let d = j.data.lock().unwrap();
                    d["source"] == source.as_str() && (d["status"] == "queued" || d["status"] == "running")
                });
                if busy {
                    return Err("этот движок уже устанавливается".into());
                }
            } else if let Some(u) = source.strip_prefix("url:") {
                safe_model_dest(node.models_dir(), u.trim(), dest_subdir)?;
            } else if source.starts_with("http://") || source.starts_with("https://") {
                safe_model_dest(node.models_dir(), &source, dest_subdir)?;
            } else if let Some(n) = source.strip_prefix("ollama:") {
                if !re(r"^(?:hf\.co/\w[\w.\-]*/\w[\w.\-]*|(?:\w[\w\-]*/)?\w[\w.\-]*)(?::[\w.\-]+)?$").is_match(n) {
                    return Err("недопустимое имя модели Ollama".into());
                }
            } else if let Some(r) = source.strip_prefix("hf:") {
                if !re(r"^[A-Za-z0-9_][\w.\-]*/[A-Za-z0-9_][\w.\-]*(@[\w\-][\w.\-]*)?$").is_match(r) {
                    return Err("ожидается hf:автор/репозиторий[@ветка]".into());
                }
            } else if !super::engines::lms_arg_ok(source.strip_prefix("lms:").unwrap_or(&source)) {
                return Err("имя модели для lms не может быть пустым или начинаться с '-'".into());
            }
            Ok(())
        })();
        if let Err(e) = check {
            return json!({"error": e});
        }
        let mut raw = [0u8; 4];
        let _ = getrandom::fill(&mut raw);
        let id = hex::encode(raw);
        let job = Arc::new(Job {
            data: Mutex::new(json!({"id": id, "source": source, "status": "queued", "progress": null, "speed_mbps": null,
                "done_bytes": 0, "total_bytes": null, "started": bf_proto::unix_now(), "finished": null, "error": "",
                "log": [], "dest": "", "sha256": sha256})),
            cancel: AtomicBool::new(false),
            pid: Mutex::new(None),
        });
        self.jobs.lock().unwrap().insert(id, job.clone());
        let (n, j, sub) = (node.clone(), job.clone(), dest_subdir.to_string());
        std::thread::spawn(move || worker(&n, &j, &sub));
        public(&job)
    }

    pub fn cancel(&self, id: &str) -> bool {
        let Some(j) = self.jobs.lock().unwrap().get(id).cloned() else {
            return false;
        };
        j.cancel.store(true, Ordering::SeqCst);
        true
    }

    /// Ставится ли сейчас движок (переустановка удаляет каталог из-под работающего сервера).
    pub fn busy(&self) -> bool {
        self.jobs
            .lock()
            .unwrap()
            .values()
            .any(|j| j.data.lock().unwrap()["status"] == "running")
    }
}

fn worker(node: &Arc<HubNode>, job: &Arc<Job>, dest_subdir: &str) {
    let src = job.data.lock().unwrap()["source"].as_str().unwrap_or("").to_string();
    let sha = job.data.lock().unwrap()["sha256"].as_str().unwrap_or("").to_string();
    job.set("status", json!("running"));
    let r = if let Some(e) = src.strip_prefix("engine:") {
        install_engine(node, job, e)
    } else if let Some(n) = src.strip_prefix("lms:") {
        lms_get(node, job, n.trim())
    } else if let Some(n) = src.strip_prefix("ollama:") {
        ollama_pull(node, job, n.trim())
    } else if let Some(r) = src.strip_prefix("hf:") {
        hf_repo(node, job, r.trim())
    } else if let Some(u) = src.strip_prefix("url:") {
        url_job(node, job, u.trim(), dest_subdir, &sha)
    } else if src.starts_with("http://") || src.starts_with("https://") {
        url_job(node, job, &src, dest_subdir, &sha)
    } else {
        lms_get(node, job, &src)
    };
    {
        let mut d = job.data.lock().unwrap();
        match r {
            Err(e) => {
                d["status"] = json!("error");
                d["error"] = json!(e);
            }
            Ok(()) if d["status"] == "running" => {
                if job.cancelled() {
                    d["status"] = json!("cancelled");
                } else {
                    d["status"] = json!("done");
                    d["progress"] = json!(100);
                }
            }
            Ok(()) => {}
        }
        d["finished"] = json!(bf_proto::unix_now());
    }
    node.uncache("lms_ls");
}

// ---------------------------------------------------------------- проверки адреса и пути

fn safe_segment(name: &str, rx: &Regex, what: &str) -> Result<(), String> {
    const RESERVED: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    let bad = || format!("недопустимое {what}: '{name}'");
    if name.is_empty() || name.contains('\0') || name.contains("..") || name.contains(['/', '\\', ':']) {
        return Err(bad());
    }
    let stem = name.split('.').next().unwrap_or("").trim_end_matches([' ', '.']).to_uppercase();
    let com = re(r"^(COM|LPT)[1-9¹²³]$").is_match(&stem);
    if name.ends_with(['.', ' ']) || RESERVED.contains(&stem.as_str()) || com || !rx.is_match(name) {
        return Err(bad());
    }
    Ok(())
}

fn is_link(p: &Path) -> bool {
    match std::fs::symlink_metadata(p) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return true;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                return m.file_attributes() & 0x400 != 0;
            }
            #[allow(unreachable_code)]
            false
        }
        Err(_) => false,
    }
}

/// Хост, порт и путь ссылки http(s).
fn split_url(url: &str) -> Option<(String, String, u16, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (auth, path) = (&rest[..end], &rest[end..]);
    let hostport = auth.rsplit('@').next().unwrap_or("");
    let def = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
        let (h, p) = h.split_once(']')?;
        (h.to_string(), p.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(def))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().ok()?),
            None => (hostport.to_string(), def),
        }
    };
    if host.is_empty() {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or("").to_string();
    Some((scheme, host.to_lowercase(), port, path))
}

/// `safe_model_dest`: путь файла загрузки внутри каталога моделей; обход пути и ссылки в цепочке — отказ.
pub fn safe_model_dest(models: &Path, url: &str, dest_subdir: &str) -> Result<PathBuf, String> {
    let base = models.canonicalize().unwrap_or_else(|_| models.to_path_buf());
    let Some((_, _, _, path)) = split_url(url) else {
        return Err("нужен адрес http:// или https://".into());
    };
    let last = if path.trim_matches('/').is_empty() { "" } else { path.trim_end_matches('/').rsplit('/').next().unwrap_or("") };
    let fname = super::http::unquote(last);
    let fname = if fname.is_empty() { "model.bin".to_string() } else { fname };
    if fname.contains(['/', '\\']) {
        return Err(format!("недопустимое имя файла: '{fname}'"));
    }
    safe_segment(&fname, &re(r"^[A-Za-z0-9][\w.\- ()]{0,199}$"), "имя файла")?;
    let sub = dest_subdir.trim().trim_end_matches('/');
    let segs: Vec<&str> = if sub.is_empty() { vec!["downloads"] } else { sub.split('/').collect() };
    if segs.len() > 3 {
        return Err("подкаталог — не больше трёх уровней".into());
    }
    let seg_re = re(r"^[A-Za-z0-9_][\w.\-]{0,99}$");
    for s in &segs {
        safe_segment(s, &seg_re, "имя подкаталога")?;
    }
    let mut cur = base.clone();
    for s in segs.iter().copied().chain([fname.as_str()]) {
        cur = cur.join(s);
        if is_link(&cur) {
            return Err(format!("в пути загрузки ссылка (symlink/junction): {}", cur.display()));
        }
    }
    Ok(cur)
}

/// `check_download_url`: не на служебные адреса (loopback — только записанный числом в самой команде).
pub fn check_download_url(url: &str, from: Option<&str>) -> Result<(), String> {
    let Some((_, host, port, _)) = split_url(url) else {
        return Err("нужен адрес http:// или https://".into());
    };
    let literal_loop = |h: &str| h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    let loop_ok = literal_loop(&host) && from.is_none_or(|f| split_url(f).is_some_and(|x| literal_loop(&x.1)));
    let addrs = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|_| format!("адрес загрузки не найден: {host}"))?;
    for a in addrs {
        let ip = super::guard::canon(a.ip());
        let link_local = match ip {
            IpAddr::V4(v) => v.is_link_local(),
            IpAddr::V6(v) => (v.segments()[0] & 0xffc0) == 0xfe80,
        };
        if link_local || ip.is_unspecified() || ip.is_multicast() || (ip.is_loopback() && !loop_ok) {
            return Err(format!("загрузка с адреса {host} ({ip}) запрещена: служебный адрес"));
        }
    }
    Ok(())
}

pub fn agent(timeout: Duration, verify: bool) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .disable_verification(!verify)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(timeout))
        .user_agent(format!("BlackFoxAgent/{VERSION}"))
        .build()
        .into()
}

/// GET с проверкой адреса на каждом перенаправлении (не больше 10). -> ответ 2xx.
fn get_checked(url: &str, range: u64, timeout: Duration) -> Result<(String, ureq::http::Response<ureq::Body>), String> {
    let a = agent(timeout, true);
    let mut cur = url.to_string();
    check_download_url(&cur, None)?;
    for _ in 0..10 {
        let mut req = a.get(&cur);
        if range > 0 {
            req = req.header("Range", format!("bytes={range}-"));
        }
        let resp = req.call().map_err(|e| e.to_string())?;
        let code = resp.status().as_u16();
        if (300..400).contains(&code) {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or("перенаправление без адреса")?
                .to_string();
            let next = if loc.starts_with("http://") || loc.starts_with("https://") {
                loc
            } else {
                let (scheme, rest) = cur.split_once("://").unwrap();
                let host_end = rest.find('/').unwrap_or(rest.len());
                format!("{scheme}://{}{}", &rest[..host_end], if loc.starts_with('/') { loc } else { format!("/{loc}") })
            };
            check_download_url(&next, Some(&cur))?;
            cur = next;
            continue;
        }
        if code >= 400 {
            return Err(format!("HTTP Error {code}"));
        }
        return Ok((cur, resp));
    }
    Err("слишком много перенаправлений".into())
}

/// Текст по адресу (внешний IP и т. п.).
pub fn http_get_text(url: &str, timeout: Duration) -> Result<String, String> {
    let (_, mut r) = get_checked(url, 0, timeout)?;
    r.body_mut().with_config().limit(1 << 20).read_to_string().map_err(|e| e.to_string())
}

/// Байты по адресу (обновление агента): `verify` — проверять сертификат сервера.
pub fn http_get_bytes(url: &str, timeout: Duration, verify: bool, limit: u64) -> Result<Vec<u8>, String> {
    let resp = agent(timeout, verify).get(url).call().map_err(|e| e.to_string())?;
    let code = resp.status().as_u16();
    if code >= 400 {
        return Err(format!("HTTP Error {code}"));
    }
    let mut resp = resp;
    resp.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| e.to_string())
}

fn free_space(dir: &Path) -> Option<u64> {
    let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
    let d = dir.canonicalize().ok()?;
    disks
        .iter()
        .filter(|k| d.starts_with(k.mount_point()))
        .max_by_key(|k| k.mount_point().as_os_str().len())
        .map(|k| k.available_space())
}

const SPACE_STEP: u64 = 64 * 1024 * 1024;

/// `_url`: загрузка по ссылке с докачкой и сверкой размера и sha256.
fn url_job(node: &HubNode, job: &Job, url: &str, dest_subdir: &str, sha256: &str) -> Result<(), String> {
    let base = node.models_dir().canonicalize().unwrap_or_else(|_| node.models_dir().to_path_buf());
    let dest = safe_model_dest(node.models_dir(), url, dest_subdir)?;
    std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
    let dest = safe_model_dest(node.models_dir(), url, dest_subdir)?;
    let name = dest.file_name().unwrap().to_string_lossy().into_owned();
    let part = dest.with_file_name(format!("{name}.part"));
    let src_note = dest.with_file_name(format!("{name}.part.src"));
    for p in [&part, &src_note] {
        if is_link(p) {
            return Err(format!("в пути загрузки ссылка (symlink/junction): {}", p.display()));
        }
    }
    let mut have = 0u64;
    if part.exists() {
        if std::fs::read_to_string(&src_note).is_ok_and(|s| s.trim() == url) {
            have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        } else {
            std::fs::remove_file(&part).map_err(|e| e.to_string())?;
        }
    }
    job.set("dest", json!(dest.to_string_lossy()));
    let (_, mut resp) = get_checked(url, have, Duration::from_secs(30))?;
    let hdr = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(String::from);
    let crange = hdr("content-range").unwrap_or_default();
    let body_len = hdr("content-length").and_then(|v| v.parse::<u64>().ok());
    let resumed = have > 0 && resp.status().as_u16() == 206 && crange.starts_with(&format!("bytes {have}-"));
    let total = if resumed {
        job.log(format!("докачка с {have} байт"));
        crange.rsplit('/').next().and_then(|t| t.parse::<u64>().ok()).or(body_len.map(|b| have + b))
    } else {
        if have > 0 {
            job.log("сервер не поддерживает докачку — загрузка заново");
            let _ = std::fs::remove_file(&part);
        }
        have = 0;
        body_len
    };
    job.set("total_bytes", json!(total));
    if let Some(t) = total {
        let need = t - have;
        if let Some(free) = free_space(dest.parent().unwrap())
            && need > free
        {
            return Err(format!("мало места на диске: нужно {:.1} ГБ, свободно {:.1} ГБ", need as f64 / 1e9, free as f64 / 1e9));
        }
    } else {
        job.log(format!(
            "сервер не сообщил размер — целостность проверяется {}",
            if sha256.is_empty() { "только по обрыву соединения" } else { "по sha256" }
        ));
    }
    let mut digest = (!sha256.is_empty()).then(Sha256::new);
    if let Some(d) = digest.as_mut()
        && have > 0
    {
        let mut f = std::fs::File::open(&part).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            d.update(&buf[..n]);
        }
    }
    std::fs::write(&src_note, url).map_err(|e| e.to_string())?;
    let mut f = if resumed {
        std::fs::OpenOptions::new().append(true).open(&part)
    } else {
        std::fs::OpenOptions::new().write(true).create_new(true).open(&part)
    }
    .map_err(|e| e.to_string())?;
    let mut rd = resp.body_mut().with_config().limit(u64::MAX).reader();
    let (mut done, mut last_b, mut next_check) = (have, have, have);
    let mut last = Instant::now();
    let mut buf = vec![0u8; 256 * 1024];
    let mut no_space = String::new();
    loop {
        let n = rd.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        if total.is_none() && done >= next_check {
            next_check = done + SPACE_STEP;
            if let Some(free) = free_space(dest.parent().unwrap())
                && free < SPACE_STEP
            {
                no_space = format!(
                    "мало места на диске: сервер не сообщил размер, получено {:.1} ГБ, свободно {:.2} ГБ — загрузка остановлена, файл удалён",
                    done as f64 / 1e9,
                    free as f64 / 1e9
                );
                break;
            }
        }
        f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        if let Some(d) = digest.as_mut() {
            d.update(&buf[..n]);
        }
        done += n as u64;
        job.set("done_bytes", json!(done));
        if last.elapsed() >= Duration::from_secs(1) {
            let mbps = (done - last_b) as f64 * 8.0 / last.elapsed().as_secs_f64() / 1e6;
            job.set("speed_mbps", json!((mbps * 10.0).round() / 10.0));
            last = Instant::now();
            last_b = done;
        }
        if let Some(t) = total.filter(|t| *t > 0) {
            job.set("progress", json!((done as f64 / t as f64 * 1000.0).round() / 10.0));
        }
        if job.cancelled() {
            break;
        }
    }
    let _ = f.sync_all();
    drop(f);
    if !no_space.is_empty() {
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&src_note);
        return Err(no_space);
    }
    if job.cancelled() {
        let _ = std::fs::remove_file(&part);
        let _ = std::fs::remove_file(&src_note);
        return Ok(());
    }
    if let Some(t) = total
        && done != t
    {
        return Err(format!(
            "загрузка оборвалась: получено {done} из {t} байт; .part сохранён — повторный запуск с той же ссылкой докачает"
        ));
    }
    if let Some(d) = digest {
        let got = hex::encode(d.finalize());
        if got != sha256 {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(&src_note);
            return Err(format!("контрольная сумма не совпала ({}…) — файл удалён", &got[..12]));
        }
    }
    let parent_ok = dest.parent().and_then(|p| p.canonicalize().ok()).is_some_and(|p| p.starts_with(&base));
    if is_link(&dest) || !parent_ok {
        let _ = std::fs::remove_file(&part);
        return Err("путь загрузки изменился во время скачивания — файл не сохранён".into());
    }
    std::fs::rename(&part, &dest).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&src_note);
    job.log(format!("saved to {}{}", dest.display(), if sha256.is_empty() { "" } else { " (sha256 сверен)" }));
    Ok(())
}

/// `_lms_get`: `lms get <имя> -y`, прогресс — из его вывода.
fn lms_get(node: &HubNode, job: &Job, name: &str) -> Result<(), String> {
    let p = super::engines::lms_path(node).ok_or("lms CLI not found on this node")?;
    if !super::engines::lms_arg_ok(name) {
        return Err("имя модели для lms не может начинаться с '-'".into());
    }
    job.set("dest", json!(node.models_dir().to_string_lossy()));
    let log = std::env::temp_dir().join(format!("bf-lms-get-{}.log", job.data.lock().unwrap()["id"].as_str().unwrap_or("x")));
    let _ = std::fs::remove_file(&log);
    let pid = node
        .host
        .spawn(&[p.to_string_lossy().into_owned(), "get".into(), name.into(), "-y".into()], None, &log, None)
        .map_err(|e| e.to_string())?;
    *job.pid.lock().unwrap() = Some(pid);
    let pct = re(r"(\d{1,3}(?:\.\d+)?)\s*%");
    let rate = re(r"(?i)(?:^|[^\d.])([\d.]+)\s*(MB|GB|KB)/s");
    let ansi = re(r"\x1b\[[0-9;]*[A-Za-z]");
    let mut seen = 0usize;
    loop {
        let alive = node.host.alive(pid);
        let text = std::fs::read(&log).map(|b| super::sys::decode(&b)).unwrap_or_default();
        let lines: Vec<String> = text
            .split(['\r', '\n'])
            .map(|l| ansi.replace_all(l, "").trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        for line in lines.iter().skip(seen) {
            job.log(line.clone());
            if let Some(m) = pct.captures(line) {
                job.set("progress", json!(m[1].parse::<f64>().unwrap_or(0.0).min(100.0)));
            }
            if let Some(m) = rate.captures(line) {
                let v: f64 = m[1].parse().unwrap_or(0.0);
                let k = match m[2].to_uppercase().as_str() {
                    "GB" => 1000.0,
                    "MB" => 1.0,
                    _ => 0.001,
                };
                job.set("speed_mbps", json!((v * 8.0 * k * 10.0).round() / 10.0));
            }
        }
        seen = seen.max(lines.len());
        if job.cancelled() {
            node.host.kill_tree(pid);
            break;
        }
        if !alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let _ = std::fs::remove_file(&log);
    let rc = node.host.exit_code(pid).unwrap_or(0);
    if rc != 0 && !job.cancelled() {
        let d = job.data.lock().unwrap();
        let tail: Vec<String> = d["log"]
            .as_array()
            .map(|a| a.iter().rev().take(3).rev().map(|x| x.as_str().unwrap_or("").to_string()).collect())
            .unwrap_or_default();
        return Err(format!("lms get exited with code {rc}: {}", tail.join(" | ")));
    }
    Ok(())
}

/// `_ollama_pull`: поток JSON-строк `/api/pull`.
fn ollama_pull(node: &HubNode, job: &Job, name: &str) -> Result<(), String> {
    use std::io::BufRead;
    job.set("dest", json!("Ollama"));
    let port = node.cfg.ollama_url.rsplit(':').next().and_then(|p| p.trim_end_matches('/').parse().ok()).unwrap_or(11434);
    let mut s = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(5))
        .map_err(|e| format!("Ollama: {e}"))?;
    s.set_read_timeout(Some(Duration::from_secs(600))).ok();
    let body = serde_json::to_vec(&json!({"model": name, "stream": true})).unwrap();
    write!(s, "POST /api/pull HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
        .and_then(|_| s.write_all(&body))
        .map_err(|e| e.to_string())?;
    let mut rd = std::io::BufReader::new(s);
    let (code, hdrs) = super::llm::read_head(&mut rd).map_err(|e| e.to_string())?;
    if code >= 400 {
        return Err(format!("Ollama: HTTP Error {code}"));
    }
    let mut data = vec![];
    // поток читается построчно: chunked раскрывается по ходу
    let chunked = hdrs.iter().any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.to_lowercase().contains("chunked"));
    let mut last_status = String::new();
    let (mut last_t, mut last_b) = (Instant::now(), 0u64);
    let mut handle = |line: &[u8], job: &Job| -> Result<(), String> {
        let Ok(row) = serde_json::from_slice::<Value>(line) else { return Ok(()) };
        if let Some(e) = row.get("error").filter(|e| super::truthy(e)) {
            return Err(super::py_str(e));
        }
        let status = super::py_str(row.get("status").unwrap_or(&Value::Null));
        if !status.is_empty() && status != last_status {
            job.log(status.clone());
            last_status = status;
        }
        if let Some(total) = row.get("total").and_then(Value::as_u64).filter(|t| *t > 0) {
            let done = row.get("completed").and_then(Value::as_u64).unwrap_or(0);
            job.set("total_bytes", json!(total));
            job.set("done_bytes", json!(done));
            job.set("progress", json!((done as f64 / total as f64 * 1000.0).round() / 10.0));
            if last_t.elapsed() >= Duration::from_secs(1) {
                let mbps = done.saturating_sub(last_b) as f64 * 8.0 / last_t.elapsed().as_secs_f64() / 1e6;
                job.set("speed_mbps", json!((mbps * 10.0).round() / 10.0));
                last_t = Instant::now();
                last_b = done;
            }
        }
        Ok(())
    };
    loop {
        if job.cancelled() {
            return Ok(());
        }
        let mut piece = vec![];
        if chunked {
            let mut l = String::new();
            if rd.read_line(&mut l).map_err(|e| e.to_string())? == 0 {
                break;
            }
            let n = usize::from_str_radix(l.trim(), 16).unwrap_or(0);
            if n == 0 {
                break;
            }
            piece.resize(n + 2, 0);
            rd.read_exact(&mut piece).map_err(|e| e.to_string())?;
            piece.truncate(n);
        } else {
            let mut l = vec![];
            if rd.read_until(b'\n', &mut l).map_err(|e| e.to_string())? == 0 {
                break;
            }
            piece = l;
        }
        data.extend_from_slice(&piece);
        while let Some(i) = data.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = data.drain(..=i).collect();
            handle(&line, job)?;
        }
    }
    if !data.is_empty() {
        handle(&data, job)?;
    }
    if last_status != "success" {
        return Err("Ollama не подтвердила загрузку".into());
    }
    Ok(())
}

/// `_hf_repo`: файлы корня репозитория Hugging Face по одному.
fn hf_repo(node: &HubNode, job: &Job, spec: &str) -> Result<(), String> {
    let (repo, rev) = spec.split_once('@').unwrap_or((spec, ""));
    let rev = if rev.is_empty() { "main" } else { rev };
    let quoted: String = rev.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let text = http_get_text(&format!("https://huggingface.co/api/models/{repo}/revision/{quoted}"), Duration::from_secs(30))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let names: Vec<String> = v["siblings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["rfilename"].as_str().map(String::from))
        .filter(|n| !n.is_empty() && !n.contains('/') && !n.starts_with('.'))
        .collect();
    if names.is_empty() || names.len() > 200 {
        return Err("в репозитории нет файлов в корне или их больше 200".into());
    }
    let (author, model) = repo.split_once('/').unwrap_or((repo, ""));
    let subdir = if rev == "main" { format!("{author}/{model}") } else { format!("{author}/{model}-{rev}") };
    for (i, name) in names.iter().enumerate() {
        if job.cancelled() {
            return Ok(());
        }
        job.log(format!("файл {} из {}: {name}", i + 1, names.len()));
        job.set("done_bytes", json!(0));
        job.set("total_bytes", Value::Null);
        job.set("progress", Value::Null);
        let q: String = name.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        url_job(node, job, &format!("https://huggingface.co/{repo}/resolve/{quoted}/{q}"), &subdir, "")?;
    }
    Ok(())
}

// ---------------------------------------------------------------- установка движков

fn file_sha256(p: &Path) -> Option<String> {
    let mut f = std::fs::File::open(p).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(hex::encode(h.finalize()))
}

/// `_fetch_pinned`: файл из зашитого списка — под своим именем только после сверки sha256.
fn fetch_pinned(job: &Job, url: &str, sha: &str, size: u64, dest: &Path) -> Result<(), String> {
    if dest.is_file() && file_sha256(dest).as_deref() == Some(sha) {
        return Ok(());
    }
    let part = dest.with_extension("part");
    let (_, mut resp) = get_checked(url, 0, Duration::from_secs(60))?;
    let mut f = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut rd = resp.body_mut().with_config().limit(size + 1).reader();
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        if job.cancelled() {
            drop(f);
            let _ = std::fs::remove_file(&part);
            return Err("отменено".into());
        }
        let n = rd.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        h.update(&buf[..n]);
        done += n as u64;
        job.set("done_bytes", json!(done));
        job.set("total_bytes", json!(size));
        job.set("progress", json!((done as f64 / size.max(1) as f64 * 1000.0).round() / 10.0));
    }
    drop(f);
    if hex::encode(h.finalize()) != sha {
        let _ = std::fs::remove_file(&part);
        return Err(format!("{}: контрольная сумма не совпала", url.rsplit('/').next().unwrap_or(url)));
    }
    std::fs::rename(&part, dest).map_err(|e| e.to_string())
}

/// Распаковать zip в каталог (пути из архива — только внутрь).
pub fn unzip(data: &Path, out: &Path) -> Result<(), String> {
    let f = std::fs::File::open(data).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = e.enclosed_name() else {
            return Err(format!("архив: недопустимый путь {}", e.name().unwrap_or_default()));
        };
        let p = out.join(rel);
        if e.is_dir() {
            std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        let mut w = std::fs::File::create(&p).map_err(|e| e.to_string())?;
        std::io::copy(&mut e, &mut w).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `install_engine` для готовых сборок (`_install_binaries`).
fn install_engine(node: &HubNode, job: &Job, engine: &str) -> Result<(), String> {
    let home = node.cfg.runtimes.clone();
    let cache = home.parent().map(|p| p.join("downloads")).unwrap_or_else(|| home.join("downloads"));
    std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    job.set("dest", json!(home.to_string_lossy()));
    let plan = super::engines::install_plan(node, engine);
    if plan["supported"] != true {
        return Err(super::py_str(&plan["reason"]));
    }
    if node.runtime.engine_busy(node, engine) {
        return Err("этим движком сейчас загружена модель: сначала выгрузите её".into());
    }
    let need = plan["download_mb"].as_u64().unwrap_or(0) * 3 + 1000;
    if free_space(&home).is_some_and(|f| f / 1_000_000 < need) {
        return Err(format!("мало места на диске: нужно примерно {need} МБ"));
    }
    let (dir, files) = super::engines::pins(engine, super::engines::has_nvidia(node)).ok_or("для этой системы готовой сборки нет")?;
    let stage = home.join(format!(".{dir}.stage"));
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
    for (url, sha, size, name) in files {
        let fname = url.rsplit('/').next().unwrap_or("file");
        job.log(format!("скачивание {fname}"));
        let local = cache.join(fname);
        fetch_pinned(job, url, sha, *size, &local)?;
        if name.is_empty() {
            unzip(&local, &stage)?;
        } else {
            std::fs::copy(&local, stage.join(name)).map_err(|e| e.to_string())?;
        }
    }
    let final_dir = home.join(dir);
    if final_dir.exists() {
        std::fs::remove_dir_all(&final_dir).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&stage, &final_dir).map_err(|e| e.to_string())?;
    // в архивах llama.cpp файлы лежат в корне или в одной папке — поднимаем её содержимое
    if let Some(spec) = super::engines::engine(engine) {
        let exe = if cfg!(windows) { format!("{}.exe", spec.bin) } else { spec.bin.to_string() };
        if !final_dir.join(&exe).is_file()
            && let Ok(rd) = std::fs::read_dir(&final_dir)
        {
            let dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.join(&exe).is_file()).collect();
            if let [inner] = dirs.as_slice() {
                for e in std::fs::read_dir(inner).map_err(|e| e.to_string())?.flatten() {
                    let _ = std::fs::rename(e.path(), final_dir.join(e.file_name()));
                }
            }
        }
    }
    let found = super::engines::find_engine(node, engine).ok_or("установка прошла, но исполняемый файл не найден")?;
    job.set("dest", json!(found.to_string_lossy()));
    job.log(format!("готово: {}", found.display()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dest_inside_models_dir() {
        let d = tempfile::tempdir().unwrap();
        let ok = safe_model_dest(d.path(), "https://h/x/model.gguf", "").unwrap();
        assert!(ok.ends_with("downloads/model.gguf") || ok.ends_with("downloads\\model.gguf"));
        assert!(safe_model_dest(d.path(), "https://h/a/b/m.gguf", "pub/repo").is_ok());
        for (u, s) in [
            ("https://h/..%2F..%2Fevil.exe", ""),
            ("https://h/%2e%2e%5cevil.dll", ""),
            ("https://h/C:%5Cwin.exe", ""),
            ("https://h/m.gguf", "../up"),
            ("https://h/m.gguf", "/abs"),
            ("https://h/m.gguf", "a/b/c/d"),
            ("https://h/CON", ""),
            ("https://h/nul.txt", ""),
            ("ftp://h/m.gguf", ""),
        ] {
            assert!(safe_model_dest(d.path(), u, s).is_err(), "{u} {s}");
        }
    }

    #[test]
    fn service_addresses_refused() {
        assert!(check_download_url("http://169.254.169.254/latest", None).is_err());
        assert!(check_download_url("http://0.0.0.0/x", None).is_err());
        assert!(check_download_url("http://127.0.0.1:9/x", None).is_ok());
        assert!(check_download_url("http://localhost:9/x", None).is_err());
        assert!(check_download_url("http://127.0.0.1:9/x", Some("http://example.invalid/")).is_err());
        assert!(check_download_url("http://10.1.2.3/x", None).is_ok());
    }
}
