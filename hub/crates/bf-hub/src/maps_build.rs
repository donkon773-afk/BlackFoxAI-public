//! Карты: сборка и обновление (Planetiler, выгрузка Geofabrik), приём готового архива при первом запуске,
//! планировщик обновлений, учёт сборки в общем бюджете памяти и маршруты GraphHopper через менеджер
//! веб-приложений. Python: hub_maps.py — `Maps.build`, `_build`, `_run_planetiler`, `_download`, `cancel`, `close`,
//! `schedule`, `start_scheduler`, `_schedule_loop`, `_adopt_local`, `tick`, `check`, `_log`, `graphhopper_config`,
//! `route`, `planetiler_command`, `check_planetiler`, `MapsSupervisor._reserved_mb`; hub_parts/31_toolbox.py —
//! `r_maps` (routing_start, route), `r_security_halt` и `mode_set` («Игра»): `_MAPS.cancel()`.
//!
//! Planetiler запускается без оболочки в собственной группе процессов (procs.rs: Job Object на Windows); отмена,
//! выключатель безопасности, режим «Игра» и закрытие снимают всё дерево. Опубликованное поколение не меняется:
//! сборка пишет в свою папку `<регион>/<задание>`, каталог переключается одной записью вместе с индексом названий.

use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::maps::{
    atomic_json, clean_geojson, maps_err, plain_resolve, point, region, AppErr, Maps, Res,
};
use crate::maps_osm::{check_pmtiles, extract_places, json_bytes};
use crate::procs::{Host, HubHost, Job};

/// `PLANETILER` относительно домашней папки.
const PLANETILER_REL: [&str; 5] = [
    ".blackfox",
    "downloads",
    "planetiler-win",
    "x",
    "planetiler.exe",
];
const GEOFABRIK: &str = "https://download.geofabrik.de/";
/// Порт GraphHopper из записи реестра и `graphhopper_config` (запрос `route` идёт только сюда).
const ROUTE_PORT: u16 = 8990;
/// Память сборки Planetiler (`--memory=6g` и запас), МБ.
const BUILD_MB: f64 = 8192.0;
/// Период проверки расписания (`closed.wait(30)`).
const SCHEDULE_PERIOD: Duration = Duration::from_secs(30);
const STOPPED: &str = "Действие остановлено выключателем безопасности или пользователем";
const GAME: &str = "Сборка остановлена: включён режим «Игра»";
const HELP_KEYS: [&str; 9] = [
    "Planetiler 0.11.0",
    "--osm-path",
    "--output",
    "--download-dir",
    "--offline",
    "--tmpdir",
    "--memory",
    "--force",
    "--threads",
];
const ENCODED_VALUES: &str = "car_access,car_average_speed,bike_access,bike_average_speed,foot_access,foot_average_speed,road_class,road_environment,roundabout,road_access,max_speed,surface,bike_priority,foot_priority,bike_road_access,foot_road_access,hike_rating,mtb_rating,country";

/// `self.job`: задание сборки (без `proc`, `group` и `cancel` уходит в `status()`).
pub struct BuildJob {
    id: String,
    region: String,
    state: String,
    stage: String,
    progress: u64,
    log: Vec<String>,
    download_bytes: Option<u64>,
    cancel: Arc<AtomicBool>,
    pid: Option<u32>,
}

impl BuildJob {
    fn new(region: &str, stage: &str) -> BuildJob {
        BuildJob {
            id: crate::util::uuid_hex(),
            region: region.into(),
            state: "running".into(),
            stage: stage.into(),
            progress: 0,
            log: vec![],
            download_bytes: None,
            cancel: Arc::new(AtomicBool::new(false)),
            pid: None,
        }
    }

    /// Поля задания для `status()` в порядке словаря Python.
    fn view(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), json!(self.id));
        m.insert("region".into(), json!(self.region));
        m.insert("state".into(), json!(self.state));
        m.insert("stage".into(), json!(self.stage));
        m.insert("progress".into(), json!(self.progress));
        m.insert("log".into(), json!(self.log));
        if let Some(n) = self.download_bytes {
            m.insert("download_bytes".into(), json!(n));
        }
        Value::Object(m)
    }
}

/// Подмена командной строки в тестах: argv Planetiler → argv подставной программы.
#[cfg(test)]
type Launcher = Box<dyn Fn(Vec<String>) -> Vec<String> + Send + Sync>;
/// Подмена `self.build` в `tick` (как monkeypatch теста Python).
#[cfg(test)]
type BuildHook = Box<dyn Fn(&str, bool) + Send + Sync>;

/// Состояние сборки одного `Maps`: задание, поток сборки, планировщик, программа Planetiler.
pub struct BuildState {
    job: Mutex<Option<BuildJob>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    scheduler: AtomicBool,
    closed: AtomicBool,
    pub planetiler: PathBuf,
    pub threads: Option<i64>,
    geofabrik: String,
    pub route_port: u16,
    #[cfg(test)]
    launcher: Mutex<Option<Launcher>>,
    #[cfg(test)]
    build_hook: Mutex<Option<BuildHook>>,
}

/// `int(text)` Python для десятичной записи: пробелы по краям, знак, одиночные `_` между цифрами.
fn py_int(text: &str) -> Option<i64> {
    let t = text.trim();
    let (neg, digits) = match t.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let ok = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.chars().all(|c| c.is_ascii_digit() || c == '_');
    if !ok {
        return None;
    }
    let n: i64 = digits.replace('_', "").parse().ok()?;
    Some(if neg { -n } else { n })
}

impl BuildState {
    pub fn new(planetiler: PathBuf, threads: Option<i64>) -> BuildState {
        BuildState {
            job: Mutex::new(None),
            worker: Mutex::new(None),
            scheduler: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            planetiler,
            threads,
            geofabrik: GEOFABRIK.into(),
            route_port: ROUTE_PORT,
            #[cfg(test)]
            launcher: Mutex::new(None),
            #[cfg(test)]
            build_hook: Mutex::new(None),
        }
    }

    /// Параметры `Maps.__init__`: BLACKFOX_PLANETILER, иначе `~/.blackfox/downloads/…/planetiler.exe`;
    /// BLACKFOX_PLANETILER_THREADS — целое (иначе ValueError, как `int()` Python).
    pub fn from_env() -> Res<BuildState> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let planetiler = match var("BLACKFOX_PLANETILER") {
            Some(p) => PathBuf::from(p),
            None => PLANETILER_REL
                .iter()
                .fold(crate::maps::home_dir(), |p, c| p.join(c)),
        };
        let threads = match var("BLACKFOX_PLANETILER_THREADS") {
            Some(t) => Some(py_int(&t).ok_or(AppErr::other("ValueError"))?),
            None => None,
        };
        Ok(BuildState::new(planetiler, threads))
    }

    fn job(&self) -> MutexGuard<'_, Option<BuildJob>> {
        self.job.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `self.worker and self.worker.is_alive()`.
    fn worker_alive(&self) -> bool {
        self.worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|h| !h.is_finished())
    }

    #[cfg(test)]
    fn launch(&self, argv: Vec<String>) -> Vec<String> {
        match self.launcher.lock().unwrap().as_ref() {
            Some(f) => f(argv),
            None => argv,
        }
    }

    #[cfg(not(test))]
    fn launch(&self, argv: Vec<String>) -> Vec<String> {
        argv
    }
}

/// Среда хаба для карт: как у графики, а запас других программ — весь запас менеджера веб-приложений
/// (`MapsSupervisor` с радио и сборкой карт) плюс графика (`_RadioBudgetSupervisor._reserved_mb`).
pub struct MapsHost;

impl Host for MapsHost {
    fn blocked(&self) -> bool {
        HubHost.blocked()
    }
    fn audit(&self, action: &str, detail: &str) {
        HubHost.audit(action, detail)
    }
    fn ensure(&self, ram_mb: f64) -> Result<(), String> {
        HubHost.ensure(ram_mb)
    }
    fn snapshot(&self, fresh: bool) -> Value {
        HubHost.snapshot(fresh)
    }
    fn mode(&self) -> String {
        HubHost.mode()
    }
    fn reserved_mb(&self) -> f64 {
        crate::supervisor::reserved_mb_now() + crate::graphics_jobs::reserved_mb()
    }
}

fn budget_err(e: String) -> AppErr {
    AppErr::shown("BudgetError", e)
}

/// `str.strip()` Python: пробельные символы Unicode и разделители \x1c–\x1f.
fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

/// `str[-n:]`: последние n символов.
fn tail_chars(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}

/// `PurePath.suffix`.
fn py_suffix(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => name[i..].to_string(),
        _ => String::new(),
    }
}

/// `Path(text)` Windows: прямые косые — обратные, повторные разделители и «.» схлопнуты (как `str(Path(...))`).
pub fn py_path(text: &str) -> PathBuf {
    if !cfg!(windows) || text.is_empty() {
        return PathBuf::from(text);
    }
    let t = text.replace('/', "\\");
    let (lead, rest) = if let Some(r) = t.strip_prefix("\\\\") {
        ("\\\\", r)
    } else if let Some(r) = t.strip_prefix('\\') {
        ("\\", r)
    } else {
        ("", t.as_str())
    };
    let parts: Vec<&str> = rest
        .split('\\')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let mut out = format!("{lead}{}", parts.join("\\"));
    // «C:» без разделителя после диска, но с частями — `C:\x`; «C:» один — как есть
    if out.len() == 2 && out.ends_with(':') && t.len() > 2 && t.as_bytes()[2] == b'\\' {
        out.push('\\');
    }
    if out.is_empty() {
        out.push('.');
    }
    PathBuf::from(out)
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `planetiler_command(executable, osm, output, scratch, sources, threads)`.
pub fn planetiler_command(
    executable: &Path,
    osm: &Path,
    output: &Path,
    scratch: &Path,
    sources: &Path,
    threads: Option<i64>,
) -> Res<Vec<String>> {
    if py_suffix(output).to_lowercase() != ".pmtiles" {
        return Err(maps_err(
            "Выходной файл Planetiler должен иметь расширение .pmtiles",
        ));
    }
    let mut command = vec![
        path_str(executable),
        format!("--osm-path={}", path_str(osm)),
        format!("--download-dir={}", path_str(sources)),
        "--offline".into(),
        format!("--tmpdir={}", path_str(scratch)),
        format!("--output={}", path_str(output)),
        "--memory=6g".into(),
        "--force".into(),
    ];
    if let Some(t) = threads {
        if t < 1 {
            return Err(maps_err(
                "Число потоков Planetiler должно быть положительным целым",
            ));
        }
        command.push(format!("--threads={t}"));
    }
    Ok(command)
}

/// Ошибка ввода-вывода как имя исключения Python.
fn io_kind(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NotFound => "FileNotFoundError",
        K::PermissionDenied => "PermissionError",
        K::AlreadyExists => "FileExistsError",
        K::TimedOut => "TimeoutError",
        K::ConnectionRefused => "ConnectionRefusedError",
        K::ConnectionReset => "ConnectionResetError",
        K::ConnectionAborted => "ConnectionAbortedError",
        _ => "OSError",
    }
}

/// Прочитать весь поток в своём потоке; результат — через канал.
fn drain(mut r: impl Read + Send + 'static) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = vec![];
        let _ = r.read_to_end(&mut out);
        let _ = tx.send(out);
    });
    rx
}

/// `check_planetiler(executable)`: `openmaptiles --help` (срок 60 с) должен назвать версию 0.11.0 и все параметры
/// сборки. Нет программы — FileNotFoundError, срок вышел — TimeoutExpired.
pub fn check_planetiler(argv: &[String]) -> Res<()> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| AppErr::other(io_kind(&e)))?;
    let out = drain(child.stdout.take().unwrap());
    let err = drain(child.stderr.take().unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    let timeout = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
        AppErr::other("TimeoutExpired")
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => return Err(timeout(&mut child)),
            Err(e) => return Err(AppErr::other(io_kind(&e))),
        }
    };
    let left = deadline.saturating_duration_since(Instant::now());
    let mut text = out.recv_timeout(left).map_err(|_| timeout(&mut child))?;
    let left = deadline.saturating_duration_since(Instant::now());
    text.extend(err.recv_timeout(left).map_err(|_| timeout(&mut child))?);
    let help = String::from_utf8_lossy(&text).replace('_', "-");
    if status.code() != Some(0) || !HELP_KEYS.iter().all(|k| help.contains(k)) {
        return Err(maps_err(
            "Planetiler не подтвердил параметры сборки через --help; проверьте версию программы",
        ));
    }
    Ok(())
}

// ---- выгрузка Geofabrik ------------------------------------------------------------------------------------------

/// MD5 (RFC 1321): контрольная сумма выгрузки источника, не средство авторизации.
struct Md5 {
    state: [u32; 4],
    buf: Vec<u8>,
    len: u64,
}

impl Md5 {
    fn new() -> Md5 {
        Md5 {
            state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476],
            buf: Vec::with_capacity(64),
            len: 0,
        }
    }

    fn block(&mut self, chunk: &[u8]) {
        const S: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20,
            5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        let m: Vec<u32> = chunk
            .chunks(4)
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect();
        let [mut a, mut b, mut c, mut d] = self.state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let k = ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32;
            let f = f.wrapping_add(a).wrapping_add(k).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        for (s, v) in self.state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if !self.buf.is_empty() {
            let take = (64 - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == 64 {
                let b = std::mem::take(&mut self.buf);
                self.block(&b);
            }
        }
        while data.len() >= 64 {
            self.block(&data[..64]);
            data = &data[64..];
        }
        self.buf.extend_from_slice(data);
    }

    fn hexdigest(mut self) -> String {
        let bits = self.len.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        while (self.buf.len() + pad.len()) % 64 != 56 {
            pad.push(0);
        }
        pad.extend(bits.to_le_bytes());
        let len = self.len;
        self.update(&pad);
        self.len = len;
        self.state
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// `urljoin(base, location)` для перенаправления.
fn join_url(base: &str, loc: &str) -> String {
    let has_scheme = loc.split_once(':').is_some_and(|(s, _)| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
            && s.as_bytes()[0].is_ascii_alphabetic()
    });
    if has_scheme {
        return loc.to_string();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    if let Some(r) = loc.strip_prefix("//") {
        return format!("{scheme}://{r}");
    }
    let host_end = rest.find('/').unwrap_or(rest.len());
    let origin = format!("{scheme}://{}", &rest[..host_end]);
    if loc.starts_with('/') {
        return format!("{origin}{loc}");
    }
    let path = rest[host_end..].split(['?', '#']).next().unwrap_or("");
    let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
    let dir = if dir.is_empty() { "/" } else { dir };
    format!("{origin}{dir}{loc}")
}

/// `_GeofabrikRedirect.redirect_request`: только https://download.geofabrik.de (порт 443 или без порта).
fn redirect_ok(url: &str) -> Res<()> {
    let bad = || maps_err("Выгрузка перенаправлена за пределы Geofabrik");
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(bad());
    };
    let netloc = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let hostport = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    let (host, port) = if let Some(r) = hostport.strip_prefix('[') {
        match r.split_once(']') {
            Some((h, p)) => (h, p.strip_prefix(':')),
            None => (r, None),
        }
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        }
    };
    // `urlsplit(...).port`: пустой порт — None, не число или вне 0..65535 — ValueError
    let port = match port.filter(|p| !p.is_empty()) {
        None => None,
        Some(p) => match p.parse::<u32>() {
            Ok(n) if n <= 65535 && p.bytes().all(|c| c.is_ascii_digit()) => Some(n),
            _ => return Err(AppErr::other("ValueError")),
        },
    };
    if !scheme.eq_ignore_ascii_case("https")
        || !host.eq_ignore_ascii_case("download.geofabrik.de")
        || !matches!(port, None | Some(443))
    {
        return Err(bad());
    }
    Ok(())
}

fn ureq_kind(e: &ureq::Error) -> &'static str {
    match e {
        ureq::Error::Timeout(_) => "TimeoutError",
        _ => "URLError",
    }
}

/// `opener.open(url, timeout=30)`: без прокси, перенаправления — только внутри Geofabrik (не больше 10), ответ
/// не 2xx — HTTPError. Срок 30 с — на подключение и на каждое чтение, как тайм-аут сокета Python.
fn geofabrik_open(url: &str) -> Res<ureq::BodyReader<'static>> {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = A.get_or_init(|| {
        // корни из системного хранилища (tls_out), как ssl.create_default_context() у urllib
        crate::tls_out::agent_config()
            .proxy(None)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .timeout_per_write(Some(Duration::from_secs(30)))
            .user_agent("BlackFox-hub/maps")
            .build()
            .new_agent()
    });
    let mut current = url.to_string();
    let mut redirects = 0;
    loop {
        let resp = agent
            .get(&current)
            .call()
            .map_err(|e| AppErr::other(ureq_kind(&e)))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = resp
                .headers()
                .get("location")
                .or_else(|| resp.headers().get("uri"))
                .and_then(|v| v.to_str().ok())
                .ok_or(AppErr::other("HTTPError"))?;
            let next = join_url(&current, loc);
            redirect_ok(&next)?;
            redirects += 1;
            if redirects > 10 {
                return Err(AppErr::other("HTTPError"));
            }
            current = next;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(AppErr::other("HTTPError"));
        }
        return Ok(resp.into_body().into_reader());
    }
}

/// `HTTPResponse.read(n)`: до n байт, меньше — только в конце ответа.
fn read_chunk(r: &mut impl Read, n: usize) -> Res<Vec<u8>> {
    let mut out = vec![];
    r.take(n as u64)
        .read_to_end(&mut out)
        .map_err(|e| AppErr::other(io_kind(&e)))?;
    Ok(out)
}

/// `GET http://127.0.0.1:<port><path>` (http.client с таймаутом 25 с): код и тело не больше 4 МБ + 1 байт.
pub fn local_get(port: u16, path: &str) -> Res<(u16, Vec<u8>)> {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = A.get_or_init(|| {
        ureq::Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(25)))
            .timeout_per_read(Some(Duration::from_secs(25)))
            .timeout_per_write(Some(Duration::from_secs(25)))
            .build()
            .new_agent()
    });
    let resp = agent
        .get(format!("http://127.0.0.1:{port}{path}"))
        .call()
        .map_err(|e| {
            AppErr::other(match &e {
                ureq::Error::Timeout(_) => "TimeoutError",
                ureq::Error::Io(io) => io_kind(io),
                ureq::Error::ConnectionFailed => "ConnectionRefusedError",
                ureq::Error::Protocol(_) => "RemoteDisconnected",
                _ => "OSError",
            })
        })?;
    let status = resp.status().as_u16();
    let mut reader = resp.into_body().into_reader();
    Ok((status, read_chunk(&mut reader, 4 * 1024 * 1024 + 1)?))
}

/// `urllib.parse.quote_plus` (безопасны буквы, цифры и `_.-~`, пробел — `+`).
fn quote_plus(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Срок изменения файла в наносекундах (`st_mtime_ns`).
fn mtime_ns(p: &Path) -> Res<i128> {
    let t = std::fs::metadata(p)?.modified()?;
    Ok(match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    })
}

/// `self.supervisor` для `route`: аренда приложения и запрос к нему (в хабе — менеджер веб-приложений).
pub type RouteGet<'a> = dyn FnMut(&str) -> Res<(u16, Vec<u8>)> + 'a;

impl Maps {
    /// `Maps.check()` вне потока сборки.
    pub fn check(&self) -> Res<()> {
        if self.build.closed.load(Ordering::SeqCst) || self.host.blocked() {
            return Err(maps_err(STOPPED));
        }
        Ok(())
    }

    /// `Maps.check()` в потоке сборки: ещё отмена задания и режим «Игра».
    fn check_worker(&self, cancel: &AtomicBool) -> Res<()> {
        if self.build.closed.load(Ordering::SeqCst)
            || self.host.blocked()
            || cancel.load(Ordering::SeqCst)
        {
            return Err(maps_err(STOPPED));
        }
        if self.host.mode() == "game" {
            return Err(maps_err(GAME));
        }
        Ok(())
    }

    /// `_log(message, stage)`: последние 100 строк, каждая — последние 2000 символов.
    fn log(&self, message: &str, stage: Option<&str>) {
        if let Some(job) = self.build.job().as_mut() {
            job.log.push(tail_chars(message, 2000));
            if job.log.len() > 100 {
                let extra = job.log.len() - 100;
                job.log.drain(..extra);
            }
            if let Some(s) = stage.filter(|s| !s.is_empty()) {
                job.stage = s.into();
            }
        }
    }

    /// Задание для `status()`: `{}` — сборки ещё не было.
    pub(crate) fn job_view(&self) -> Value {
        self.build
            .job()
            .as_ref()
            .map_or_else(|| json!({}), BuildJob::view)
    }

    /// `MapsSupervisor._reserved_mb` (часть сборки): 8 ГБ идущей сборки минус уже занятое процессом Planetiler.
    pub fn build_reserved_mb(&self) -> f64 {
        match self.build.job().as_ref() {
            Some(j) if j.state == "running" => {
                let used = j.pid.and_then(crate::procs::process_memory).unwrap_or(0);
                (BUILD_MB - used as f64 / 1_048_576.0).max(0.0)
            }
            _ => 0.0,
        }
    }

    /// `build(ident, update)`: фоновая сборка региона из каталога.
    pub fn build(self: &Arc<Self>, ident: &Value, update: bool) -> Res<Value> {
        let Some(id) = ident.as_str().filter(|i| region(i).is_some()) else {
            return Err(maps_err("Выберите регион из списка"));
        };
        // запас других программ — до своей блокировки (менеджер веб-приложений под своей спрашивает запас карт)
        let others = self.host.reserved_mb();
        let _g = self.guard();
        self.build_locked(id, update, others)
    }

    fn build_locked(self: &Arc<Self>, id: &str, update: bool, others: f64) -> Res<Value> {
        #[cfg(test)]
        if let Some(hook) = self.build.build_hook.lock().unwrap().as_ref() {
            hook(id, update);
            return Ok(json!({}));
        }
        if region(id).is_none() {
            return Err(maps_err("Выберите регион из списка"));
        }
        if self.build.worker_alive() {
            return Err(maps_err(
                "Уже идёт сборка карты. Дождитесь завершения или остановите её",
            ));
        }
        // завершённая отменённая задача не блокирует следующий запуск
        if self.build.closed.load(Ordering::SeqCst) || self.host.blocked() {
            return Err(maps_err("Сборка запрещена выключателем безопасности"));
        }
        self.host.ensure(BUILD_MB + others).map_err(budget_err)?;
        let cat = self.catalog()?;
        let Some(entry) = cat["regions"].get(id) else {
            return Err(maps_err("Сначала добавьте регион в каталог"));
        };
        if !update {
            let osm = match entry {
                Value::Object(e) => match e.get("osm") {
                    None => String::new(),
                    Some(Value::String(s)) => s.clone(),
                    Some(_) => return Err(AppErr::other("TypeError")),
                },
                _ => return Err(AppErr::other("AttributeError")),
            };
            if !py_path(&osm).is_file() || osm.is_empty() {
                return Err(maps_err(
                    "Выгрузки региона нет. Используйте «Обновить и собрать» при наличии сети",
                ));
            }
        }
        let job = BuildJob::new(id, "Проверка Planetiler");
        let (jid, cancel) = (job.id.clone(), job.cancel.clone());
        *self.build.job() = Some(job);
        self.spawn_worker("maps-build", id, update, false, cancel, &jid)?;
        self.host.audit(
            "maps_build",
            &format!(
                "{id}{}",
                if update {
                    ": обновление"
                } else {
                    ": локальная выгрузка"
                }
            ),
        );
        Ok(json!({"job": jid}))
    }

    fn spawn_worker(
        self: &Arc<Self>,
        name: &str,
        id: &str,
        update: bool,
        adopt: bool,
        cancel: Arc<AtomicBool>,
        jid: &str,
    ) -> Res<()> {
        let (me, id, jid) = (self.clone(), id.to_string(), jid.to_string());
        let handle = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || me.run_build(&id, update, adopt, &cancel, &jid))?;
        *self.build.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        Ok(())
    }

    /// `_build(ident, update, adopt)` в потоке сборки: любой сбой — «error», прежнее поколение остаётся.
    fn run_build(
        self: &Arc<Self>,
        ident: &str,
        update: bool,
        adopt: bool,
        cancel: &AtomicBool,
        jid: &str,
    ) {
        let folder = self.root.join(ident).join(jid);
        if let Err(e) = self.build_steps(ident, update, adopt, cancel, &folder) {
            let text = if e.shown && matches!(e.kind, "MapsError" | "BudgetError") {
                e.msg.clone()
            } else {
                format!("Ошибка чтения или сборки карты: {}", e.kind)
            };
            self.log(&text, None);
            {
                let _g = self.guard();
                if let Some(job) = self.build.job().as_mut() {
                    job.state = "error".into();
                    job.stage = "Сборка остановлена".into();
                }
                // неудачный приём: вернуть перенесённый архив в корень, чтобы следующая попытка его нашла
                let moved = folder.join("map.pmtiles");
                if adopt && moved.is_file() {
                    if let Ok(back) = self.inside("ukraine.pmtiles") {
                        if !back.exists() {
                            let _ = std::fs::rename(&moved, &back);
                        }
                    }
                }
            }
            self.host
                .audit("maps_build_error", &format!("{ident}: {}", e.kind));
        }
        // только временные файлы собственной задачи; опубликованные поколения остаются для Range
        let scratch = plain_resolve(&folder.join("tmp"));
        if scratch.starts_with(&self.root) && scratch.is_dir() {
            let _ = std::fs::remove_dir_all(&scratch);
        }
    }

    fn build_steps(
        self: &Arc<Self>,
        ident: &str,
        update: bool,
        adopt: bool,
        cancel: &AtomicBool,
        folder: &Path,
    ) -> Res<()> {
        let check = || self.check_worker(cancel);
        check()?;
        if !adopt {
            let argv = vec![
                path_str(&self.build.planetiler),
                "openmaptiles".into(),
                "--help".into(),
            ];
            check_planetiler(&self.build.launch(argv))?;
        }
        if let Some(parent) = folder.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::create_dir(folder)?;
        let mut source = {
            let _g = self.guard();
            let cat = self.catalog()?;
            match cat["regions"].get(ident) {
                None => return Err(AppErr::other("KeyError")),
                Some(Value::Object(e)) => match e.get("osm") {
                    None => py_path(""),
                    Some(Value::String(s)) => py_path(s),
                    Some(_) => return Err(AppErr::other("TypeError")),
                },
                Some(_) => return Err(AppErr::other("AttributeError")),
            }
        };
        let map = folder.join("map.pmtiles");
        if adopt {
            source = self.inside("osm/ukraine-latest.osm.pbf")?;
            let archive = self.inside("ukraine.pmtiles")?;
            check_pmtiles(&archive)?;
            self.log(
                "Принимаю готовый архив без пересборки",
                Some("Приём готовой карты"),
            );
            // перенос, а не копия: поколение остаётся неизменным; другой том — тогда копия
            if std::fs::rename(&archive, &map).is_err() {
                std::fs::copy(&archive, &map)?;
            }
        }
        if update {
            source = folder.join("source.osm.pbf");
            self.download(ident, &source, cancel)?;
        }
        check()?;
        if !adopt {
            self.run_planetiler(&source, folder, cancel)?;
        }
        check_pmtiles(&map)?;
        self.log(
            "Тайлы готовы. Читаю названия населённых пунктов",
            Some("Индекс названий"),
        );
        if let Some(job) = self.build.job().as_mut() {
            job.progress = 80;
        }
        let places = extract_places(&source, &check)?;
        atomic_json(&folder.join("places.json"), &Value::Array(places))?;
        // одна смена каталога публикует сразу тайлы и соответствующий индекс
        let _g = self.guard();
        check()?;
        let mut cat = self.catalog()?;
        let published = cat["regions"]
            .get(ident)
            .and_then(|e| e.get("pmtiles"))
            .is_some_and(|p| crate::util::truthy(Some(p)));
        if adopt && published {
            return Err(maps_err(
                "Поколение уже опубликовано; автоматическая замена запрещена",
            ));
        }
        let rel = Path::new(ident).join(folder.file_name().unwrap_or_default());
        let modified = std::fs::metadata(&source)?.modified()?;
        let date = chrono::DateTime::<chrono::Utc>::from(modified)
            .format("%Y-%m-%d")
            .to_string();
        cat["regions"][ident] = json!({
            "osm": path_str(&plain_resolve(&source)),
            "pmtiles": path_str(&rel.join("map.pmtiles")),
            "places": path_str(&rel.join("places.json")),
            "date": date,
        });
        self.save(&cat)?;
        if let Some(job) = self.build.job().as_mut() {
            job.state = "done".into();
            job.stage = "Карта готова".into();
            job.progress = 100;
        }
        self.host
            .audit(if adopt { "maps_adopted" } else { "maps_ready" }, ident);
        Ok(())
    }

    /// `_download(ident, path)`: выгрузка Geofabrik с проверкой MD5; не больше 16 ГБ.
    fn download(&self, ident: &str, path: &Path, cancel: &AtomicBool) -> Res<()> {
        self.log("Загрузка выгрузки Geofabrik", Some("Загрузка"));
        let base = format!(
            "{}{}-latest.osm.pbf",
            self.build.geofabrik,
            region(ident).map_or("", |r| r.2)
        );
        let raw = read_chunk(&mut geofabrik_open(&format!("{base}.md5"))?, 1025)?;
        if !raw.is_ascii() {
            return Err(AppErr::other("UnicodeDecodeError"));
        }
        let text = String::from_utf8_lossy(&raw);
        let checksum = py_strip(&text);
        let re = regex::Regex::new(r"\A([0-9a-fA-F]{32})(?:\s+\*?[^\r\n]+)?\z").unwrap();
        let Some(m) = re.captures(checksum) else {
            return Err(maps_err("Geofabrik прислал неверную контрольную сумму"));
        };
        let expected = m[1].to_lowercase();
        let mut body = geofabrik_open(&base)?;
        let mut dst = std::fs::File::create(path)?;
        let (mut digest, mut total) = (Md5::new(), 0u64);
        loop {
            self.check_worker(cancel)?;
            let chunk = read_chunk(&mut body, 1024 * 1024)?;
            if chunk.is_empty() {
                break;
            }
            total += chunk.len() as u64;
            if total > 16 * 1024 * 1024 * 1024 {
                return Err(maps_err("Выгрузка больше допустимых 16 ГБ"));
            }
            dst.write_all(&chunk)?;
            digest.update(&chunk);
            if let Some(job) = self.build.job().as_mut() {
                job.download_bytes = Some(total);
            }
        }
        if digest.hexdigest() != expected {
            return Err(maps_err(
                "Контрольная сумма OSM не совпала; старая карта сохранена",
            ));
        }
        Ok(())
    }

    fn set_pid(&self, pid: Option<u32>) {
        if let Some(job) = self.build.job().as_mut() {
            job.pid = pid;
        }
    }

    /// `_run_planetiler(source, folder)`: вывод Planetiler — в журнал задания; отмена не ждёт перевода строки.
    fn run_planetiler(
        self: &Arc<Self>,
        source: &Path,
        folder: &Path,
        cancel: &AtomicBool,
    ) -> Res<()> {
        self.log(
            "Сборка тайлов; подробный вывод Planetiler ниже",
            Some("Сборка тайлов"),
        );
        let argv = planetiler_command(
            &self.build.planetiler,
            source,
            &folder.join("map.pmtiles"),
            &folder.join("tmp"),
            &self.root.join("sources"),
            self.build.threads,
        )?;
        let argv = self.build.launch(argv);
        let (mut child, mut group, reader) = {
            let _g = self.guard();
            self.check_worker(cancel)?;
            self.host.ensure(BUILD_MB).map_err(budget_err)?;
            // stdout и stderr — в один канал (stderr=STDOUT)
            let (reader, writer) = std::io::pipe()?;
            let writer2 = writer.try_clone()?;
            let mut cmd = Command::new(&argv[0]);
            cmd.args(&argv[1..])
                .env_clear()
                .envs(crate::toolbox::clean_env_pub())
                .stdin(Stdio::null())
                .stdout(writer)
                .stderr(writer2)
                .current_dir(folder);
            let spawned = Job::spawn(&mut cmd);
            // свои концы канала записи закрываются, иначе чтение не дождётся конца вывода
            drop(cmd);
            let (child, group) = spawned?;
            self.set_pid(Some(child.id()));
            (child, group, reader)
        };
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let me = self.clone();
        let _ = std::thread::Builder::new()
            .name("maps-planetiler-log".into())
            .spawn(move || {
                let mut r = std::io::BufReader::new(reader);
                let mut line = vec![];
                loop {
                    line.clear();
                    match r.read_until(b'\n', &mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => me.log(py_strip(&String::from_utf8_lossy(&line)), None),
                    }
                }
                let _ = done_tx.send(());
            });
        let result = (|| -> Res<()> {
            let code = loop {
                match child.try_wait() {
                    Ok(Some(st)) => break st.code(),
                    Ok(None) => {}
                    Err(e) => return Err(e.into()),
                }
                self.check_worker(cancel)?;
                if self.host.mode() == "game" {
                    return Err(maps_err(GAME));
                }
                std::thread::sleep(Duration::from_millis(250));
            };
            let _ = done_rx.recv_timeout(Duration::from_secs(3));
            if code != Some(0) {
                return Err(maps_err("Planetiler завершился с ошибкой. Проверьте журнал и локальные источники OpenMapTiles в maps/sources"));
            }
            Ok(())
        })();
        group.close();
        if matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
        }
        let _ = child.wait();
        self.set_pid(None);
        result
    }

    /// `cancel()`: идущая сборка останавливается при следующей проверке.
    pub fn cancel(&self) -> Value {
        let region = {
            let g = self.build.job();
            g.as_ref().filter(|j| j.state == "running").map(|j| {
                j.cancel.store(true, Ordering::SeqCst);
                j.region.clone()
            })
        };
        if let Some(r) = region {
            self.host.audit("maps_cancel", &r);
        }
        json!({"message": "Сборка останавливается"})
    }

    /// `close()`: запретить новые сборки, отменить идущую и дождаться её до 12 с.
    pub fn close(&self) {
        self.build.closed.store(true, Ordering::SeqCst);
        self.cancel();
        let handle = self
            .build
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = handle {
            let end = Instant::now() + Duration::from_secs(12);
            while !h.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }

    /// Дождаться потока сборки (тесты; `worker.join(timeout)`).
    #[cfg(test)]
    pub fn join_worker(&self, secs: u64) {
        let end = Instant::now() + Duration::from_secs(secs);
        while self.build.worker_alive() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `schedule(enabled, days=7)`: периодическое обновление всех регионов каталога.
    pub fn schedule(self: &Arc<Self>, enabled: &Value, days: Option<&Value>) -> Res<Value> {
        let days = days.cloned().unwrap_or(json!(7));
        let d = days.as_i64().filter(|_| days.is_i64() || days.is_u64());
        let (Some(on), Some(d)) = (enabled.as_bool(), d.filter(|d| (1..=90).contains(d))) else {
            return Err(maps_err("Обновления: флаг да/нет и период от 1 до 90 дней"));
        };
        {
            let _g = self.guard();
            self.check()?;
            let mut cat = self.catalog()?;
            cat["schedule"] = json!({"enabled": on, "days": d,
                "next": crate::util::now() + d as f64 * 86400.0, "pending": []});
            self.save(&cat)?;
            self.host.audit(
                "maps_schedule",
                if on {
                    "включено"
                } else {
                    "выключено"
                },
            );
        }
        self.start_scheduler()?;
        self.status()
    }

    /// `start_scheduler()`: приём готовой карты и фоновая проверка расписания раз в 30 с.
    pub fn start_scheduler(self: &Arc<Self>) -> Res<()> {
        self.adopt_local()?;
        let _g = self.guard();
        if !self.build.closed.load(Ordering::SeqCst)
            && !self.build.scheduler.swap(true, Ordering::SeqCst)
        {
            let me = self.clone();
            std::thread::Builder::new()
                .name("maps-updates".into())
                .spawn(move || me.schedule_loop())?;
        }
        Ok(())
    }

    /// `_schedule_loop()`: OSError и ValueError — запись «обновление отложено»; другая ошибка завершает поток,
    /// как необработанное исключение в потоке Python.
    fn schedule_loop(self: &Arc<Self>) {
        loop {
            let end = Instant::now() + SCHEDULE_PERIOD;
            while Instant::now() < end {
                if self.build.closed.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            if self.build.closed.load(Ordering::SeqCst) {
                return;
            }
            if let Err(e) = self.adopt_local().and_then(|()| self.tick(None)) {
                if matches!(
                    e.kind,
                    "KeyError" | "TypeError" | "AttributeError" | "IndexError" | "StopIteration"
                ) {
                    return;
                }
                self.host
                    .audit("maps_schedule_error", "Обновление отложено");
            }
        }
    }

    /// `_adopt_local()`: первый запуск — готовый архив `ukraine.pmtiles` и локальная выгрузка, без Planetiler и
    /// сети. Архив переносится в собственную папку поколения: замена файла в корне не меняет опубликованное.
    pub fn adopt_local(self: &Arc<Self>) -> Res<()> {
        let _g = self.guard();
        if self.build.job().is_some()
            || self.build.closed.load(Ordering::SeqCst)
            || self.host.blocked()
        {
            return Ok(());
        }
        let cat = self.catalog()?;
        let ready = match cat["regions"].get("ukraine") {
            None => false,
            Some(Value::Object(e)) => e
                .get("pmtiles")
                .is_some_and(|p| crate::util::truthy(Some(p))),
            Some(_) => return Err(AppErr::other("AttributeError")),
        };
        if ready {
            return Ok(());
        }
        if !(self.inside("ukraine.pmtiles")?.is_file()
            && self.inside("osm/ukraine-latest.osm.pbf")?.is_file())
        {
            return Ok(());
        }
        let reserve = self.host.reserved_mb();
        if self.host.ensure(BUILD_MB + reserve).is_err() {
            // повтор после освобождения бюджета; запуск хаба не блокируется
            return Ok(());
        }
        let job = BuildJob::new("ukraine", "Приём готовой карты");
        let (jid, cancel) = (job.id.clone(), job.cancel.clone());
        *self.build.job() = Some(job);
        self.spawn_worker("maps-adopt", "ukraine", false, true, cancel, &jid)
    }

    /// `tick(now)`: срок расписания — все регионы в очередь; по одному региону за проход, пока нет сборки.
    pub fn tick(self: &Arc<Self>, now: Option<f64>) -> Res<()> {
        let now = now.unwrap_or_else(crate::util::now);
        let others = self.host.reserved_mb();
        let _g = self.guard();
        let mut cat = self.catalog()?;
        let schedule = cat.get("schedule").ok_or(AppErr::other("KeyError"))?;
        if !schedule.is_object() {
            return Err(AppErr::other("AttributeError"));
        }
        if !crate::util::truthy(schedule.get("enabled"))
            || self.host.blocked()
            || self.build.closed.load(Ordering::SeqCst)
        {
            return Ok(());
        }
        if self.build.worker_alive() {
            return Ok(());
        }
        self.host.ensure(BUILD_MB).map_err(budget_err)?;
        let next = match schedule.get("next") {
            None => 0.0,
            Some(v) if v.is_number() => v.as_f64().unwrap_or(0.0),
            Some(Value::Bool(b)) => *b as u8 as f64,
            Some(_) => return Err(AppErr::other("TypeError")),
        };
        if now >= next {
            let days = match schedule.get("days") {
                None => return Err(AppErr::other("KeyError")),
                Some(v) if v.is_number() => v.as_f64().unwrap_or(0.0),
                Some(_) => return Err(AppErr::other("TypeError")),
            };
            let regions: Vec<Value> = cat["regions"]
                .as_object()
                .map(|m| m.keys().map(|k| json!(k)).collect())
                .unwrap_or_default();
            let s = &mut cat["schedule"];
            s["pending"] = Value::Array(regions);
            s["next"] = json!(now + days * 86400.0);
        }
        let pending = cat["schedule"].get("pending").cloned().unwrap_or(json!([]));
        if crate::util::truthy(Some(&pending)) {
            let Some(list) = pending.as_array() else {
                return Err(AppErr::other("AttributeError"));
            };
            let ident = list[0].clone();
            cat["schedule"]["pending"] = Value::Array(list[1..].to_vec());
            self.save(&cat)?;
            let id = ident.as_str().unwrap_or("");
            if region(id).is_none() {
                return Err(maps_err("Выберите регион из списка"));
            }
            self.build_locked(id, true, others)?;
        }
        Ok(())
    }

    /// `graphhopper_config()`: конфигурация только для выгрузки Украины; пути формирует хаб, а не HTTP.
    pub fn graphhopper_config(&self) -> Res<PathBuf> {
        let cat = self.catalog()?;
        let fallback = || path_str(&self.root.join("osm").join("ukraine-latest.osm.pbf"));
        let source = match cat["regions"].get("ukraine") {
            None => fallback(),
            Some(Value::Object(e)) => match e.get("osm") {
                None => fallback(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return Err(AppErr::other("TypeError")),
            },
            Some(_) => return Err(AppErr::other("AttributeError")),
        };
        let file = py_path(&source);
        if source.is_empty() || !file.is_file() {
            return Err(maps_err("Для маршрутов сначала нужна выгрузка Украины"));
        }
        let fingerprint = crate::maps::sha_hex(&format!("{source}{}", mtime_ns(&file)?));
        let folder = self.root.join("graphhopper");
        std::fs::create_dir_all(&folder)?;
        let profiles: Vec<Value> = ["car", "foot", "bike"]
            .iter()
            .map(|p| json!({"name": p, "custom_model_files": [format!("{p}.json")]}))
            .collect();
        let config = json!({
            "graphhopper": {
                "datareader.file": source,
                "graph.location": path_str(&folder.join(&fingerprint[..16]).join("graph")),
                "graph.encoded_values": ENCODED_VALUES,
                "profiles": profiles,
                "profiles_ch": [{"profile": "car"}, {"profile": "foot"}, {"profile": "bike"}],
            },
            "server": {"application_connectors": [{"type": "http", "port": ROUTE_PORT, "bind_host": "127.0.0.1"}],
                       "admin_connectors": []},
            "logging": {"level": "INFO"},
        });
        // JSON — подмножество YAML, понимается загрузчиком config.yml GraphHopper
        let path = folder.join("config.yml");
        atomic_json(&path, &config)?;
        Ok(path)
    }

    /// `route(start, end, profile, owner)`: маршрут GraphHopper; с владельцем — ещё и слой на его карте.
    pub fn route(
        &self,
        start: &Value,
        end: &Value,
        profile: &Value,
        owner: Option<&str>,
        get: &mut RouteGet<'_>,
    ) -> Res<Value> {
        let (start, end) = (point(start)?, point(end)?);
        let Some(profile) = profile
            .as_str()
            .filter(|p| matches!(*p, "car" | "foot" | "bike"))
        else {
            return Err(maps_err("Маршрут: авто, пешком или велосипед"));
        };
        self.check()?;
        let mut query: Vec<(String, String)> = [&start, &end]
            .iter()
            .map(|p| {
                (
                    "point".to_string(),
                    format!(
                        "{},{}",
                        crate::util::py_str(&p[1]),
                        crate::util::py_str(&p[0])
                    ),
                )
            })
            .collect();
        for (k, v) in [
            ("profile", profile),
            ("points_encoded", "false"),
            ("instructions", "false"),
            ("locale", "ru"),
        ] {
            query.push((k.into(), v.into()));
        }
        let query: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v)))
            .collect();
        let (status, raw) = get(&format!("/route?{}", query.join("&")))?;
        if status != 200 || raw.len() > 4 * 1024 * 1024 {
            return Err(maps_err(
                "Маршрут не найден. Проверьте точки и выбранный способ движения",
            ));
        }
        let payload = json_bytes(&raw)?;
        let paths = match &payload {
            Value::Object(m) => m.get("paths").ok_or(AppErr::other("KeyError"))?,
            _ => return Err(AppErr::other("TypeError")),
        };
        let path = match paths {
            Value::Array(a) => a.first().ok_or(AppErr::other("IndexError"))?,
            Value::Object(_) => return Err(AppErr::other("KeyError")),
            _ => return Err(AppErr::other("TypeError")),
        };
        let field = |k: &str| match path {
            Value::Object(m) => m.get(k).cloned().ok_or(AppErr::other("KeyError")),
            _ => Err(AppErr::other("TypeError")),
        };
        let layer = clean_geojson(
            &json!({"type": "Feature", "properties": {"name": "Маршрут"}, "geometry": field("points")?}),
        )?;
        let result =
            json!({"geojson": layer, "distance_m": field("distance")?, "time_ms": field("time")?});
        if let Some(owner) = owner.filter(|o| !o.is_empty()) {
            self.show(owner, &layer)?;
        }
        self.host.audit("maps_route", profile);
        Ok(result)
    }
}

/// `MapsSupervisor._reserved_mb` (добавка карт) для общего бюджета: только уже созданные `Maps`.
pub fn reserved_mb() -> f64 {
    crate::maps::existing_maps()
        .iter()
        .map(|m| m.build_reserved_mb())
        .sum()
}

/// `_MAPS.cancel()` при включении выключателя безопасности и режима «Игра»: только если карты уже открывались.
pub fn cancel_all() {
    for m in crate::maps::existing_maps() {
        m.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maps_osm::tests::{tiny_osm, tiny_pmtiles};
    use crate::procs::TestHost;
    use std::io::BufReader;
    use std::net::TcpListener;

    struct Env {
        _dir: tempfile::TempDir,
        tmp: PathBuf,
        host: Arc<TestHost>,
        m: Arc<Maps>,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let tmp = PathBuf::from(crate::graphics_scene::plain_path(dir.path()));
        let host = Arc::new(TestHost::default());
        // программа Planetiler, которой нет: настоящая никогда не запускается
        let state = BuildState::new(tmp.join("no-planetiler.exe"), None);
        let m = Arc::new(Maps::with(&tmp.join("maps"), host.clone(), state));
        Env {
            _dir: dir,
            tmp,
            host,
            m,
        }
    }

    fn audits(e: &Env) -> Vec<(String, String)> {
        e.host.audits.lock().unwrap().clone()
    }

    fn job(e: &Env) -> Value {
        e.m.job_view()
    }

    fn publish(m: &Maps, ident: &str, generation: &str, places: Value) -> Vec<u8> {
        let path = m.root.join(ident).join(generation).join("map.pmtiles");
        let raw = tiny_pmtiles(&path);
        atomic_json(&path.with_file_name("places.json"), &places).unwrap();
        let mut cat = m.catalog().unwrap();
        cat["regions"][ident] = json!({"pmtiles": format!("{ident}/{generation}/map.pmtiles"),
            "places": format!("{ident}/{generation}/places.json"), "date": "2026-11-20"});
        m.save(&cat).unwrap();
        raw
    }

    fn set_osm(m: &Maps, source: &Path) {
        let mut cat = m.catalog().unwrap();
        cat["regions"]["ukraine"]["osm"] = json!(path_str(source));
        m.save(&cat).unwrap();
    }

    /// Команда оболочки: Windows — PowerShell, иначе sh.
    fn shell(ps: &str, sh: &str) -> Vec<String> {
        if cfg!(windows) {
            [
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                ps,
            ]
            .iter()
            .map(|s| s.to_string())
            .collect()
        } else {
            vec!["sh".into(), "-c".into(), sh.into()]
        }
    }

    const HELP: &str = "Planetiler 0.11.0 --osm_path --output --download_dir --offline --tmpdir --memory --force --threads";

    /// Подставной Planetiler: `--help` печатает справку, сборка ждёт `secs` с, печатает строку и кладёт PMTiles.
    fn fake_planetiler(e: &Env, secs: u32, code: i32, seen: Arc<Mutex<Vec<Vec<String>>>>) {
        let stock = e.tmp.join("stock.pmtiles");
        tiny_pmtiles(&stock);
        *e.m.build.launcher.lock().unwrap() = Some(Box::new(move |argv: Vec<String>| {
            seen.lock().unwrap().push(argv.clone());
            if argv[1] == "openmaptiles" {
                return shell(&format!("Write-Output '{HELP}'"), &format!("echo '{HELP}'"));
            }
            let out = argv
                .iter()
                .find_map(|a| a.strip_prefix("--output="))
                .unwrap()
                .to_string();
            shell(
                &format!("Start-Sleep -Seconds {secs}; Write-Output 'tiles ready'; Copy-Item -LiteralPath '{}' -Destination '{out}'; exit {code}", stock.display()),
                &format!("sleep {secs}; echo 'tiles ready'; cp '{}' '{out}'; exit {code}", stock.display()),
            )
        }));
    }

    fn wait_state(e: &Env, want: &str) {
        let end = Instant::now() + Duration::from_secs(30);
        while job(e)["state"] != want && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(job(e)["state"], want, "{}", job(e));
    }

    /// tests/test_hub_maps.py::test_game_budget_and_killswitch
    #[test]
    fn game_budget_and_killswitch() {
        let e = env();
        *e.host.budget_error.lock().unwrap() = Some("В режиме «Игра» новые тяжёлые программы не запускаются. Переключите режим на «Работа» или «Ночь».".into());
        let err = e.m.build(&json!("ukraine"), false).unwrap_err();
        assert_eq!(err.kind, "BudgetError");
        assert!(err.msg.contains("Игра"));
        assert!(e.m.build.worker.lock().unwrap().is_none());
        assert_eq!(job(&e), json!({}));
        e.host.blocked.store(true, Ordering::SeqCst);
        assert!(e
            .m
            .add(&json!("poland"))
            .unwrap_err()
            .msg
            .contains("безопасности"));
        assert!(e
            .m
            .layers(
                "one",
                Some(&json!({"type": "Point", "coordinates": [0, 0]}))
            )
            .is_err());
        assert_eq!(
            e.m.build(&json!("ukraine"), false).unwrap_err().msg,
            "Сборка запрещена выключателем безопасности"
        );
        // неверные значения — до проверок
        assert_eq!(
            e.m.build(&json!("mars"), false).unwrap_err().msg,
            "Выберите регион из списка"
        );
        assert_eq!(
            e.m.build(&json!(1), true).unwrap_err().msg,
            "Выберите регион из списка"
        );
    }

    /// tests/test_hub_maps.py::test_common_supervisor_reservation
    #[test]
    fn common_supervisor_reservation() {
        let e = env();
        *e.m.build.job() = Some(BuildJob::new("ukraine", "x"));
        assert_eq!(e.m.build_reserved_mb(), 8192.0);
        e.m.build.job().as_mut().unwrap().state = "done".into();
        assert_eq!(e.m.build_reserved_mb(), 0.0);
    }

    /// tests/test_hub_maps.py::test_weekly_schedule_persistent_disabled_and_deferred
    #[test]
    fn weekly_schedule_persistent_disabled_and_deferred() {
        let e = env();
        let called: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
        let c2 = called.clone();
        *e.m.build.build_hook.lock().unwrap() = Some(Box::new(move |id, update| {
            c2.lock().unwrap().push((id.into(), update))
        }));
        e.m.tick(Some(1e12)).unwrap();
        assert!(called.lock().unwrap().is_empty());
        e.m.schedule(&json!(true), Some(&json!(7))).unwrap();
        e.m.add(&json!("poland")).unwrap();
        let future = e.m.catalog().unwrap()["schedule"]["next"].as_f64().unwrap();
        assert!((future - crate::util::now() - 7.0 * 86400.0).abs() < 60.0);
        let again = Maps::with(
            &e.m.root,
            e.host.clone(),
            BuildState::new(e.tmp.join("x"), None),
        );
        assert_eq!(again.catalog().unwrap()["schedule"]["days"], 7);
        e.host.blocked.store(true, Ordering::SeqCst);
        e.m.tick(Some(future + 1.0)).unwrap();
        assert!(called.lock().unwrap().is_empty());
        e.host.blocked.store(false, Ordering::SeqCst);
        e.m.tick(Some(future + 1.0)).unwrap();
        e.m.tick(Some(future + 2.0)).unwrap();
        assert_eq!(
            *called.lock().unwrap(),
            vec![("ukraine".to_string(), true), ("poland".to_string(), true)]
        );
        let cat = e.m.catalog().unwrap();
        assert_eq!(cat["schedule"]["pending"], json!([]));
        // следующий срок — от момента срабатывания
        assert_eq!(
            cat["schedule"]["next"].as_f64().unwrap(),
            future + 1.0 + 7.0 * 86400.0
        );
        e.m.schedule(&json!(false), Some(&json!(7))).unwrap();
        e.m.tick(Some(future + 1e7)).unwrap();
        assert_eq!(called.lock().unwrap().len(), 2);
        // проверки значений
        for (en, days) in [
            (json!(1), json!(7)),
            (json!(true), json!(0)),
            (json!(true), json!(91)),
            (json!(true), json!(7.0)),
            (json!(true), json!(true)),
        ] {
            assert_eq!(
                e.m.schedule(&en, Some(&days)).unwrap_err().msg,
                "Обновления: флаг да/нет и период от 1 до 90 дней"
            );
        }
        let rec = audits(&e);
        assert!(rec.contains(&("maps_schedule".into(), "включено".into())));
        assert!(rec.contains(&("maps_schedule".into(), "выключено".into())));
        // бюджет: отказ откладывает обновление
        e.m.schedule(&json!(true), Some(&json!(1))).unwrap();
        *e.host.budget_error.lock().unwrap() = Some("мало памяти".into());
        let next = e.m.catalog().unwrap()["schedule"]["next"].as_f64().unwrap();
        assert_eq!(e.m.tick(Some(next + 1.0)).unwrap_err().kind, "BudgetError");
        assert_eq!(called.lock().unwrap().len(), 2);
        e.m.close();
    }

    /// tests/test_hub_maps.py::test_native_planetiler_flags_and_help
    #[test]
    fn native_planetiler_flags_and_help() {
        let exe = PathBuf::from("planetiler.exe");
        let args = planetiler_command(
            &exe,
            Path::new("input.osm.pbf"),
            Path::new("map.pmtiles"),
            Path::new("tmp"),
            Path::new("sources"),
            None,
        )
        .unwrap();
        assert_eq!(
            args,
            [
                "planetiler.exe",
                "--osm-path=input.osm.pbf",
                "--download-dir=sources",
                "--offline",
                "--tmpdir=tmp",
                "--output=map.pmtiles",
                "--memory=6g",
                "--force"
            ]
        );
        let args = planetiler_command(
            &exe,
            Path::new("in"),
            Path::new("out.pmtiles"),
            Path::new("tmp"),
            Path::new("src"),
            Some(4),
        )
        .unwrap();
        assert_eq!(args.last().unwrap(), "--threads=4");
        let e = planetiler_command(
            &exe,
            Path::new("in"),
            Path::new("out.tmp"),
            Path::new("tmp"),
            Path::new("src"),
            None,
        )
        .unwrap_err();
        assert!(e.msg.contains(".pmtiles"));
        let e = planetiler_command(
            &exe,
            Path::new("in"),
            Path::new("out.pmtiles"),
            Path::new("tmp"),
            Path::new("src"),
            Some(0),
        )
        .unwrap_err();
        assert!(e.msg.contains("потоков"));
        // справка без нужных параметров
        let bad = shell(
            "Write-Output 'incompatible help'",
            "echo 'incompatible help'",
        );
        assert!(check_planetiler(&bad)
            .unwrap_err()
            .msg
            .contains("параметры"));
        let good = shell(&format!("Write-Output '{HELP}'"), &format!("echo '{HELP}'"));
        check_planetiler(&good).unwrap();
        let failing = shell(
            &format!("Write-Output '{HELP}'; exit 3"),
            &format!("echo '{HELP}'; exit 3"),
        );
        assert!(check_planetiler(&failing).is_err());
        let missing = vec![
            "F:/definitely/missing/planetiler.exe".to_string(),
            "openmaptiles".into(),
            "--help".into(),
        ];
        assert_eq!(
            check_planetiler(&missing).unwrap_err().kind,
            "FileNotFoundError"
        );
        // переменные окружения: путь и число потоков
        assert_eq!(py_int(" 3 "), Some(3));
        assert_eq!(py_int("1_0"), Some(10));
        assert_eq!(py_int("-2"), Some(-2));
        assert_eq!(py_int("3.0"), None);
        assert_eq!(py_int("_1"), None);
    }

    /// tests/test_hub_maps.py::test_failed_build_keeps_previous_generation
    #[test]
    fn failed_build_keeps_previous_generation() {
        let e = env();
        let raw = publish(&e.m, "ukraine", "first", json!([]));
        let source = e.m.root.join("tiny.osm.pbf");
        std::fs::write(&source, b"not-used").unwrap();
        set_osm(&e.m, &source);
        *e.m.build.launcher.lock().unwrap() = Some(Box::new(|_| {
            shell("Write-Output 'Unsuitable'", "echo Unsuitable")
        }));
        let r = e.m.build(&json!("ukraine"), false).unwrap();
        assert_eq!(r["job"].as_str().unwrap().len(), 32);
        e.m.join_worker(30);
        assert_eq!(job(&e)["state"], "error");
        assert_eq!(job(&e)["stage"], "Сборка остановлена");
        assert_eq!(std::fs::read(e.m.pmtiles("ukraine").unwrap()).unwrap(), raw);
        let log = job(&e)["log"].clone();
        assert!(
            log.as_array()
                .unwrap()
                .iter()
                .any(|l| l.as_str().unwrap().contains("Planetiler не подтвердил")),
            "{log}"
        );
        let rec = audits(&e);
        assert!(rec.contains(&("maps_build".into(), "ukraine: локальная выгрузка".into())));
        assert!(rec.contains(&("maps_build_error".into(), "ukraine: MapsError".into())));
        // нет программы Planetiler: имя исключения в журнале
        *e.m.build.launcher.lock().unwrap() = None;
        e.m.build(&json!("ukraine"), false).unwrap();
        e.m.join_worker(30);
        assert_eq!(
            job(&e)["log"],
            json!(["Ошибка чтения или сборки карты: FileNotFoundError"])
        );
        // без выгрузки локальная сборка не начинается
        set_osm(&e.m, &e.tmp.join("absent.pbf"));
        assert!(e
            .m
            .build(&json!("ukraine"), false)
            .unwrap_err()
            .msg
            .starts_with("Выгрузки региона нет"));
        assert_eq!(
            e.m.build(&json!("poland"), false).unwrap_err().msg,
            "Сначала добавьте регион в каталог"
        );
    }

    /// tests/test_hub_maps.py::test_successful_build_publishes_tiles_and_index_together
    #[test]
    fn successful_build_publishes_tiles_and_index_together() {
        let e = env();
        let source = e.tmp.join("tiny.osm.pbf");
        tiny_osm(&source);
        set_osm(&e.m, &source);
        let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        fake_planetiler(&e, 0, 0, seen.clone());
        e.m.build(&json!("ukraine"), false).unwrap();
        e.m.join_worker(30);
        assert_eq!(job(&e)["state"], "done", "{}", job(&e));
        assert_eq!(job(&e)["progress"], 100);
        assert_eq!(job(&e)["stage"], "Карта готова");
        check_pmtiles(&e.m.pmtiles("ukraine").unwrap()).unwrap();
        let found = e.m.search(&json!("Киев")).unwrap();
        let p = &found["places"][0]["point"];
        assert!((p[0].as_f64().unwrap() - 30.52).abs() < 1e-9);
        let argv = seen.lock().unwrap()[1].clone();
        assert!(
            argv.contains(&"--offline".to_string()) && argv.contains(&"--memory=6g".to_string())
        );
        assert!(!argv.iter().any(|a| a.starts_with("--threads=")));
        assert_eq!(argv[1], format!("--osm-path={}", path_str(&source)));
        let log = job(&e)["log"].clone();
        assert!(
            log.as_array().unwrap().iter().any(|l| l == "tiles ready"),
            "{log}"
        );
        let entry = &e.m.catalog().unwrap()["regions"]["ukraine"];
        let jid = job(&e)["id"].as_str().unwrap().to_string();
        assert_eq!(
            entry["pmtiles"],
            path_str(&Path::new("ukraine").join(&jid).join("map.pmtiles"))
        );
        assert_eq!(entry["osm"], path_str(&plain_resolve(&source)));
        assert!(audits(&e).contains(&("maps_ready".into(), "ukraine".into())));
        // папка tmp задания убрана, поколение осталось
        assert!(!e.m.root.join("ukraine").join(&jid).join("tmp").exists());
        assert!(e
            .m
            .root
            .join("ukraine")
            .join(&jid)
            .join("places.json")
            .is_file());
        assert_eq!(e.m.build_reserved_mb(), 0.0);
        // ошибка Planetiler
        fake_planetiler(&e, 0, 2, Arc::default());
        e.m.build(&json!("ukraine"), false).unwrap();
        e.m.join_worker(30);
        assert_eq!(job(&e)["state"], "error");
        assert!(job(&e)["log"]
            .to_string()
            .contains("Planetiler завершился с ошибкой"));
    }

    /// Отмена, выключатель безопасности и режим «Игра» снимают идущую сборку вместе с деревом процессов.
    #[test]
    fn cancel_halt_and_game_stop_running_planetiler() {
        for how in ["cancel", "halt", "game", "close"] {
            let e = env();
            let source = e.tmp.join("tiny.osm.pbf");
            tiny_osm(&source);
            set_osm(&e.m, &source);
            fake_planetiler(&e, 60, 0, Arc::default());
            e.m.build(&json!("ukraine"), false).unwrap();
            let end = Instant::now() + Duration::from_secs(30);
            while e.m.build.job().as_ref().unwrap().pid.is_none() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            let pid =
                e.m.build
                    .job()
                    .as_ref()
                    .unwrap()
                    .pid
                    .expect("Planetiler запущен");
            assert_eq!(e.m.build_reserved_mb() > 0.0, true);
            assert_eq!(
                e.m.build(&json!("ukraine"), false).unwrap_err().msg,
                "Уже идёт сборка карты. Дождитесь завершения или остановите её"
            );
            let started = Instant::now();
            match how {
                "cancel" => assert_eq!(e.m.cancel(), json!({"message": "Сборка останавливается"})),
                "halt" => e.host.blocked.store(true, Ordering::SeqCst),
                "game" => *e.host.mode.lock().unwrap() = "game".into(),
                _ => e.m.close(),
            }
            e.m.join_worker(30);
            assert!(started.elapsed() < Duration::from_secs(20), "{how}");
            assert_eq!(job(&e)["state"], "error", "{how}");
            let log = job(&e)["log"].to_string();
            let want = if how == "game" { GAME } else { STOPPED };
            assert!(log.contains(want), "{how}: {log}");
            // объект завершённого процесса Windows может держать чужой дескриптор (рабочий набор у него 0)
            let alive = || crate::procs::process_memory(pid).is_some_and(|m| m > 0);
            let end = Instant::now() + Duration::from_secs(10);
            while alive() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(!alive(), "{how}: Planetiler жив");
            assert_eq!(e.m.build_reserved_mb(), 0.0);
            if how == "cancel" {
                assert!(audits(&e).contains(&("maps_cancel".into(), "ukraine".into())));
                // отменённая завершённая задача не мешает следующей
                assert_eq!(e.m.cancel(), json!({"message": "Сборка останавливается"}));
                assert_eq!(
                    audits(&e).iter().filter(|a| a.0 == "maps_cancel").count(),
                    1
                );
            }
        }
    }

    /// tests/test_hub_maps.py::test_graphhopper_configuration_is_local_and_complete
    #[test]
    fn graphhopper_configuration_is_local_and_complete() {
        let e = env();
        assert_eq!(
            e.m.graphhopper_config().unwrap_err().msg,
            "Для маршрутов сначала нужна выгрузка Украины"
        );
        let source = e.tmp.join("tiny.osm.pbf");
        tiny_osm(&source);
        set_osm(&e.m, &source);
        let path = e.m.graphhopper_config().unwrap();
        assert_eq!(path, e.m.root.join("graphhopper").join("config.yml"));
        let config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config["server"]["admin_connectors"], json!([]));
        assert_eq!(
            config["server"]["application_connectors"],
            json!([{"type": "http", "port": 8990, "bind_host": "127.0.0.1"}])
        );
        let names: Vec<&str> = config["graphhopper"]["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["car", "foot", "bike"]);
        assert!(config["graphhopper"]["graph.encoded_values"]
            .as_str()
            .unwrap()
            .contains("foot_road_access"));
        let loc = PathBuf::from(config["graphhopper"]["graph.location"].as_str().unwrap());
        assert!(loc.starts_with(e.m.root.join("graphhopper")));
        assert_eq!(config["graphhopper"]["datareader.file"], path_str(&source));
        let fp = crate::maps::sha_hex(&format!(
            "{}{}",
            path_str(&source),
            mtime_ns(&source).unwrap()
        ));
        assert_eq!(
            loc,
            e.m.root.join("graphhopper").join(&fp[..16]).join("graph")
        );
    }

    /// tests/test_hub_maps.py::test_route_uses_owned_supervisor_and_shows_only_owner
    #[test]
    fn route_uses_owned_supervisor_and_shows_only_owner() {
        let e = env();
        let mut called = vec![];
        let body = br#"{"paths":[{"distance":1000,"time":60000,"points":{"type":"LineString","coordinates":[[30,50],[30.01,50.01]]}}]}"#;
        let r =
            e.m.route(
                &json!([30, 50]),
                &json!([30.01, 50.01]),
                &json!("foot"),
                Some("one"),
                &mut |path| {
                    called.push(path.to_string());
                    Ok((200, body.to_vec()))
                },
            )
            .unwrap();
        assert_eq!(called, ["/route?point=50%2C30&point=50.01%2C30.01&profile=foot&points_encoded=false&instructions=false&locale=ru"]);
        assert_eq!(r["distance_m"], 1000);
        assert_eq!(r["time_ms"], 60000);
        assert_eq!(r["geojson"]["features"][0]["properties"]["name"], "Маршрут");
        assert_eq!(
            e.m.layers("one", None).unwrap()["features"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(e.m.layers("two", None).unwrap()["features"], json!([]));
        assert!(audits(&e).contains(&("maps_route".into(), "foot".into())));
        // без владельца — только ответ
        e.m.route(
            &json!([30, 50]),
            &json!([30.01, 50.01]),
            &json!("car"),
            None,
            &mut |_| Ok((200, body.to_vec())),
        )
        .unwrap();
        assert_eq!(
            e.m.layers("one", None).unwrap()["features"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let nf =
            e.m.route(
                &json!([30, 50]),
                &json!([31, 51]),
                &json!("car"),
                None,
                &mut |_| Ok((400, b"{}".to_vec())),
            )
            .unwrap_err();
        assert_eq!(
            nf.msg,
            "Маршрут не найден. Проверьте точки и выбранный способ движения"
        );
        assert_eq!(
            e.m.route(
                &json!([30, 50]),
                &json!([31, 51]),
                &json!("plane"),
                None,
                &mut |_| unreachable!()
            )
            .unwrap_err()
            .msg,
            "Маршрут: авто, пешком или велосипед"
        );
        assert_eq!(
            e.m.route(
                &json!([300, 50]),
                &json!([31, 51]),
                &json!("car"),
                None,
                &mut |_| unreachable!()
            )
            .unwrap_err()
            .msg,
            "Координаты: [долгота, широта], в градусах"
        );
        assert_eq!(
            e.m.route(
                &json!([30, 50]),
                &json!([31, 51]),
                &json!("car"),
                None,
                &mut |_| Ok((200, b"nope".to_vec()))
            )
            .unwrap_err()
            .kind,
            "JSONDecodeError"
        );
        assert_eq!(
            e.m.route(
                &json!([30, 50]),
                &json!([31, 51]),
                &json!("car"),
                None,
                &mut |_| Ok((200, b"{\"paths\":[]}".to_vec()))
            )
            .unwrap_err()
            .kind,
            "IndexError"
        );
        e.host.blocked.store(true, Ordering::SeqCst);
        assert_eq!(
            e.m.route(
                &json!([30, 50]),
                &json!([31, 51]),
                &json!("car"),
                None,
                &mut |_| unreachable!()
            )
            .unwrap_err()
            .msg,
            STOPPED
        );
        // дробные координаты — как str(float) Python
        assert_eq!(quote_plus("1e-05,30.5"), "1e-05%2C30.5");
    }

    /// tests/test_hub_maps.py::test_first_start_adopts_prebuilt_archive_and_indexes_without_planetiler
    #[test]
    fn first_start_adopts_prebuilt_archive_and_indexes_without_planetiler() {
        let e = env();
        *e.m.build.launcher.lock().unwrap() = Some(Box::new(|_| {
            panic!("Принятие карты не запускает Planetiler")
        }));
        let raw = tiny_pmtiles(&e.m.root.join("ukraine.pmtiles"));
        let source = e.m.root.join("osm").join("ukraine-latest.osm.pbf");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        tiny_osm(&source);
        e.m.start_scheduler().unwrap();
        e.m.join_worker(30);
        assert_eq!(job(&e)["state"], "done", "{}", job(&e));
        assert_eq!(job(&e)["region"], "ukraine");
        let cat = e.m.catalog().unwrap();
        let entry = &cat["regions"]["ukraine"];
        assert_eq!(entry["osm"], path_str(&plain_resolve(&source)));
        assert!(entry["pmtiles"]
            .as_str()
            .unwrap()
            .replace('\\', "/")
            .starts_with("ukraine/"));
        assert_eq!(std::fs::read(e.m.pmtiles("ukraine").unwrap()).unwrap(), raw);
        assert_ne!(
            e.m.pmtiles("ukraine").unwrap(),
            e.m.root.join("ukraine.pmtiles")
        );
        assert!(!e.m.search(&json!("Киев")).unwrap()["places"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(audits(&e).contains(&("maps_adopted".into(), "ukraine".into())));
        e.m.close();
        // перезапуск не копирует и не индексирует уже принятое поколение
        let again = Arc::new(Maps::with(
            &e.m.root,
            e.host.clone(),
            BuildState::new(e.tmp.join("x"), None),
        ));
        again.start_scheduler().unwrap();
        assert!(again.build.worker.lock().unwrap().is_none());
        assert_eq!(again.catalog().unwrap(), cat);
        std::fs::write(e.m.root.join("ukraine.pmtiles"), b"replaced externally").unwrap();
        assert_eq!(
            std::fs::read(again.pmtiles("ukraine").unwrap()).unwrap(),
            raw
        );
        again.close();
    }

    /// tests/test_hub_maps.py::test_failed_adoption_does_not_publish_partial_generation и
    /// test_failed_adoption_puts_archive_back
    #[test]
    fn failed_adoption_does_not_publish_partial_generation() {
        for broken in ["header", "index"] {
            let e = env();
            let raw = tiny_pmtiles(&e.m.root.join("ukraine.pmtiles"));
            let source = e.m.root.join("osm").join("ukraine-latest.osm.pbf");
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            tiny_osm(&source);
            if broken == "header" {
                std::fs::write(e.m.root.join("ukraine.pmtiles"), b"broken").unwrap();
            } else {
                std::fs::write(&source, b"not a pbf").unwrap();
            }
            e.m.start_scheduler().unwrap();
            e.m.join_worker(30);
            assert_eq!(job(&e)["state"], "error");
            assert!(!e.m.root.join("catalog.json").exists());
            assert_eq!(e.m.status().unwrap()["regions"][0]["ready"], false);
            if broken == "index" {
                // архив возвращён в корень
                assert_eq!(
                    std::fs::read(e.m.root.join("ukraine.pmtiles")).unwrap(),
                    raw
                );
            }
            // приём только при первом задании процесса
            e.m.adopt_local().unwrap();
            assert_eq!(job(&e)["state"], "error");
            e.m.close();
        }
    }

    /// Пробный HTTP-сервер: ответы по пути запроса, (код, заголовки, тело).
    fn serve(routes: Vec<(&'static str, u16, Vec<(&'static str, String)>, Vec<u8>)>) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut first = String::new();
                let _ = r.read_line(&mut first);
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                let (code, headers, body) = routes
                    .iter()
                    .find(|(p, ..)| *p == path)
                    .map(|(_, c, h, b)| (*c, h.clone(), b.clone()))
                    .unwrap_or((404, vec![], vec![]));
                let mut s = s;
                let mut head = format!(
                    "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&body);
            }
        });
        port
    }

    /// tests/test_hub_maps.py::test_download_md5_failure_keeps_catalog и выгрузка с верной суммой
    #[test]
    fn download_md5_and_redirects() {
        let data = b"osm bytes".to_vec();
        let mut md5 = Md5::new();
        md5.update(&data);
        let good = md5.hexdigest();
        let port = serve(vec![
            (
                "/europe/ukraine-latest.osm.pbf.md5",
                200,
                vec![],
                format!("{}  ukraine-latest.osm.pbf", "0".repeat(32)).into_bytes(),
            ),
            (
                "/europe/ukraine-latest.osm.pbf",
                200,
                vec![],
                b"wrong bytes".to_vec(),
            ),
            (
                "/europe/poland-latest.osm.pbf.md5",
                200,
                vec![],
                format!("{good}  poland-latest.osm.pbf\n").into_bytes(),
            ),
            (
                "/europe/poland-latest.osm.pbf",
                302,
                vec![("Location", "/files/poland.pbf".into())],
                vec![],
            ),
            (
                "/europe/moldova-latest.osm.pbf.md5",
                302,
                vec![("Location", "https://evil.example/x.md5".into())],
                vec![],
            ),
            (
                "/europe/romania-latest.osm.pbf.md5",
                200,
                vec![],
                b"not a checksum".to_vec(),
            ),
            ("/europe/hungary-latest.osm.pbf.md5", 500, vec![], vec![]),
        ]);
        let mut e = env();
        let raw = publish(&e.m, "ukraine", "first", json!([]));
        let mut state = BuildState::new(e.tmp.join("x"), None);
        state.geofabrik = format!("http://127.0.0.1:{port}/");
        e.m = Arc::new(Maps::with(&e.m.root, e.host.clone(), state));
        let cancel = AtomicBool::new(false);
        let target = e.tmp.join("download.pbf");
        let err = e.m.download("ukraine", &target, &cancel).unwrap_err();
        assert!(err.msg.contains("сумма"), "{}", err.msg);
        assert_eq!(std::fs::read(e.m.pmtiles("ukraine").unwrap()).unwrap(), raw);
        // перенаправление на http://127.0.0.1 — уже не Geofabrik
        assert_eq!(
            e.m.download("poland", &target, &cancel).unwrap_err().msg,
            "Выгрузка перенаправлена за пределы Geofabrik"
        );
        assert_eq!(
            e.m.download("moldova", &target, &cancel).unwrap_err().msg,
            "Выгрузка перенаправлена за пределы Geofabrik"
        );
        assert_eq!(
            e.m.download("romania", &target, &cancel).unwrap_err().msg,
            "Geofabrik прислал неверную контрольную сумму"
        );
        assert_eq!(
            e.m.download("hungary", &target, &cancel).unwrap_err().kind,
            "HTTPError"
        );
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(
            e.m.download("ukraine", &target, &cancel).unwrap_err().msg,
            STOPPED
        );
        // проверка пути перенаправления
        redirect_ok("https://download.geofabrik.de/europe/x.pbf").unwrap();
        redirect_ok("https://DOWNLOAD.geofabrik.de:443/x").unwrap();
        assert!(redirect_ok("http://download.geofabrik.de/x").is_err());
        assert!(redirect_ok("https://download.geofabrik.de:8443/x").is_err());
        assert!(redirect_ok("https://download.geofabrik.de.evil/x").is_err());
        assert_eq!(
            redirect_ok("https://download.geofabrik.de:x/")
                .unwrap_err()
                .kind,
            "ValueError"
        );
        assert_eq!(join_url("https://a.b/europe/x.md5", "/y"), "https://a.b/y");
        assert_eq!(
            join_url("https://a.b/europe/x.md5", "y"),
            "https://a.b/europe/y"
        );
        assert_eq!(
            join_url("https://a.b/europe/x.md5", "//c.d/z"),
            "https://c.d/z"
        );
    }

    #[test]
    fn md5_vectors() {
        for (input, want) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            (
                "The quick brown fox jumps over the lazy dog",
                "9e107d9d372bb6826bd81d3542a419d6",
            ),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ] {
            let mut m = Md5::new();
            for chunk in input.as_bytes().chunks(7) {
                m.update(chunk);
            }
            assert_eq!(m.hexdigest(), want, "{input}");
        }
    }

    #[test]
    fn windows_like_paths() {
        if cfg!(windows) {
            assert_eq!(py_path("C:/a//b/./c.pbf"), PathBuf::from(r"C:\a\b\c.pbf"));
            assert_eq!(py_path(r"\\srv\share/x"), PathBuf::from(r"\\srv\share\x"));
        }
        assert_eq!(py_strip(" \x1cline\r\n"), "line");
        assert_eq!(tail_chars("абв", 2), "бв");
        assert_eq!(py_suffix(Path::new("map.PMTiles")), ".PMTiles");
        assert_eq!(py_suffix(Path::new(".pmtiles")), "");
    }
}
