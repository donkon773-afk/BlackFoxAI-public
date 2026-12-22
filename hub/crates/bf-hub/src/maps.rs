//! Карты: POST /api/maps, личные слои, раздача PMTiles по Range (GET /maps/data/…) и спутниковые тайлы
//! (GET /maps/sat/…, /api/maps/sat/…). Python: hub_maps.py, hub_satellite.py, hub_parts/31_toolbox.py (`r_maps`,
//! `maps_data`, `maps_satellite_tile`, `_maps_owner`, `_owner_home`).
//!
//! Проверки внутри обработчика перенесены 1:1: владелец — по сессии, изменяющие действия — супер-админ с
//! подтверждённым паролем (step-up), kill-switch, danger_gate. Сборка и обновление карт (Planetiler, Geofabrik,
//! бюджет памяти, планировщик) и маршруты GraphHopper — в maps_build.rs, чтение OSM PBF и PMTiles — в maps_osm.rs.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::{is_super_admin_role, App};
use crate::exec::DangerCtx;
use crate::http::{Req, Resp};
use crate::util::dumps;

// ---- общее для программ хаба (карты, радио, графика) --------------------------------------------------------

/// Ошибка действия: `shown` — текст для человека (MapsError/RadioError/GraphicsError), иначе — общий текст.
#[derive(Debug)]
pub struct AppErr {
    pub kind: &'static str,
    pub msg: String,
    pub shown: bool,
}

impl AppErr {
    pub fn shown(kind: &'static str, msg: impl Into<String>) -> AppErr {
        AppErr {
            kind,
            msg: msg.into(),
            shown: true,
        }
    }
    pub fn other(kind: &'static str) -> AppErr {
        AppErr {
            kind,
            msg: String::new(),
            shown: false,
        }
    }
}

impl From<std::io::Error> for AppErr {
    fn from(e: std::io::Error) -> AppErr {
        AppErr::other(match e.kind() {
            std::io::ErrorKind::NotFound => "FileNotFoundError",
            std::io::ErrorKind::PermissionDenied => "PermissionError",
            std::io::ErrorKind::AlreadyExists => "FileExistsError",
            _ => "OSError",
        })
    }
}

impl From<serde_json::Error> for AppErr {
    fn from(_: serde_json::Error) -> AppErr {
        AppErr::other("JSONDecodeError")
    }
}

pub type Res<T> = Result<T, AppErr>;

pub(crate) fn maps_err(msg: impl Into<String>) -> AppErr {
    AppErr::shown("MapsError", msg)
}

/// `_owner_home(name, env)`: папка данных программы хаба. Владельческая ~/.blackfox/<name> — только у хаба с
/// обычной data/; тесты и копии работают в DATA_DIR/<name>.
pub fn owner_home(app: &App, name: &str, env: &str) -> PathBuf {
    if let Ok(v) = std::env::var(env) {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    let data = resolve(&app.data_dir);
    if data == resolve(&app.base.join("data")) {
        return home_dir().join(".blackfox").join(name);
    }
    app.data_dir.join(name)
}

/// `Path.home()`: в Windows — USERPROFILE (HOME Python там не читает), иначе HOMEDRIVE+HOMEPATH; в других системах —
/// HOME.
pub(crate) fn home_dir() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    if cfg!(windows) {
        if let Some(p) = var("USERPROFILE") {
            return PathBuf::from(p);
        }
        if let (Some(d), Some(p)) = (var("HOMEDRIVE"), var("HOMEPATH")) {
            let mut s = d;
            s.push(p);
            return PathBuf::from(s);
        }
    } else if let Some(p) = var("HOME") {
        return PathBuf::from(p);
    }
    PathBuf::from(".")
}

/// `Path.resolve()` (не строгий): абсолютный путь, `..` свёрнуты, ссылки существующей части раскрыты.
pub fn resolve(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(p)
    };
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => {
                out.push(other.as_os_str());
                if let Ok(real) = std::fs::canonicalize(&out) {
                    out = real;
                }
            }
        }
    }
    out
}

/// `Path.resolve()` как строка Python: без префикса `\\?\` расширенной длины Windows.
pub fn plain_resolve(p: &Path) -> PathBuf {
    let s = resolve(p).to_string_lossy().into_owned();
    PathBuf::from(match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s),
    })
}

/// `_maps_owner(h)`: учётная запись общая для её устройств, старый вход по роли — только своя сессия.
pub fn maps_owner(app: &App, req: &Req) -> Res<String> {
    let Some(s) = app.request_session(req, false) else {
        return Err(maps_err("Для карт требуется вход в хаб"));
    };
    let uid = crate::util::str_or_empty(s.get("user_id"));
    if !uid.is_empty() {
        return Ok(format!("account:{uid}"));
    }
    Ok(format!(
        "session:{}",
        crate::util::py_str(s.get("key").unwrap_or(&Value::Null))
    ))
}

pub fn sha_hex(s: &str) -> String {
    bf_proto::util::sha256_hex(s.as_bytes())
}

/// Роль запроса как в Python: `getattr(h, 'role', None) or client_role(h)`.
pub fn role_of(c: &Ctx<'_>) -> String {
    if !c.role.is_empty() {
        return c.role.clone();
    }
    c.app.client_role(c.req).unwrap_or_default()
}

/// Ответ отказа `denied` как (код, тело) с добавленным `ok: false`.
pub fn with_ok_false(r: Resp) -> Resp {
    let mut v: Value = serde_json::from_slice(&r.body).unwrap_or_else(|_| json!({}));
    if let Some(m) = v.as_object_mut() {
        m.insert("ok".into(), false.into());
    }
    Resp::json(r.status, &v)
}

/// `require_super(h, stepup=True, …)` и затем обязательный step-up самой сессии супер-админа.
pub fn require_stepup(c: &Ctx<'_>, role: &str, what: &str, message: &str) -> Option<Resp> {
    if let Some(r) = c.app.require_super(c.req, true, what) {
        return Some(with_ok_false(r));
    }
    let tok = App::session_token(c.req).0;
    if !is_super_admin_role(Some(role)) || !c.app.sec().stepup_ok(&tok) {
        return Some(Resp::json(
            403,
            &json!({"ok": false, "error": "stepup_required", "message": message}),
        ));
    }
    None
}

pub fn gate(c: &Ctx<'_>, role: &str, owner: &str, action: String, args: Value) -> Option<Resp> {
    let ctx = DangerCtx {
        channel: "toolbox".into(),
        node: "hub".into(),
        action,
        args,
        who: owner.to_string(),
        role: Some(role.to_string()),
        ip: c.ip().to_string(),
        ..Default::default()
    };
    crate::exec::danger_gate(c.app, &ctx).map(|(code, v)| Resp::json(code, &v))
}

pub fn halted_resp(app: &App) -> Resp {
    crate::extra::halted_reply(&app.settings())
}

/// `atomic_json(path, value)`: временный файл, fsync, замена.
pub fn atomic_json(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = path.with_file_name(format!("{name}.{}.tmp", crate::util::uuid_hex()));
    let res = (|| {
        let mut f = std::fs::File::create(&temp)?;
        f.write_all(dumps(value).as_bytes())?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&temp, path)
    })();
    let _ = std::fs::remove_file(&temp);
    res
}

// ---- hub_maps ---------------------------------------------------------------------------------------------------

const REGIONS: [(&str, &str, &str); 9] = [
    ("ukraine", "Украина", "europe/ukraine"),
    ("poland", "Польша", "europe/poland"),
    ("moldova", "Молдова", "europe/moldova"),
    ("romania", "Румыния", "europe/romania"),
    ("slovakia", "Словакия", "europe/slovakia"),
    ("hungary", "Венгрия", "europe/hungary"),
    ("germany", "Германия", "europe/germany"),
    ("czech-republic", "Чехия", "europe/czech-republic"),
    ("baltics", "Страны Балтии", "europe/baltics"),
];
const RADIUS: f64 = 6371008.8;
const MAX_LAYER_BYTES: usize = 2 * 1024 * 1024;
/// Больше этого ответ PMTiles целиком в памяти не собирается (Range клиента карт — десятки КБ).
const MAX_RANGE_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) fn region(ident: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    REGIONS.iter().find(|r| r.0 == ident)
}

fn is_num(v: &Value) -> bool {
    v.is_number()
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

/// `point(value)`: [долгота, широта(, высота)] в градусах.
pub fn point(value: &Value) -> Res<Value> {
    let bad = || maps_err("Координаты: [долгота, широта], в градусах");
    let a = value.as_array().ok_or_else(bad)?;
    if !(2..=3).contains(&a.len()) || a.iter().any(|v| !is_num(v) || !f(v).is_finite()) {
        return Err(bad());
    }
    if !(-180.0..=180.0).contains(&f(&a[0])) || !(-90.0..=90.0).contains(&f(&a[1])) {
        return Err(bad());
    }
    Ok(Value::Array(a.clone()))
}

/// `measure(points)`: длина ломаной (гаверсинус) и площадь сферического многоугольника.
pub fn measure(points: &Value) -> Res<Value> {
    let Some(a) = points.as_array().filter(|a| (2..=20000).contains(&a.len())) else {
        return Err(maps_err("Нужно от 2 до 20000 точек"));
    };
    let ps: Vec<(f64, f64)> = a
        .iter()
        .map(|p| point(p).map(|v| (f(&v[0]), f(&v[1]))))
        .collect::<Res<_>>()?;
    let mut distance = 0.0;
    for w in ps.windows(2) {
        let (a, b) = (w[0], w[1]);
        let (lat1, lat2) = (a.1.to_radians(), b.1.to_radians());
        let h = ((lat2 - lat1) / 2.0).sin().powi(2)
            + lat1.cos() * lat2.cos() * ((b.0 - a.0).to_radians() / 2.0).sin().powi(2);
        distance += 2.0 * RADIUS * h.min(1.0).sqrt().asin();
    }
    let area = if ps.len() >= 3 {
        let mut area = 0.0;
        for i in 0..ps.len() {
            let (a, b) = (ps[i], ps[(i + 1) % ps.len()]);
            let tau = 2.0 * std::f64::consts::PI;
            let delta = ((b.0 - a.0).to_radians() + std::f64::consts::PI).rem_euclid(tau)
                - std::f64::consts::PI;
            area += delta * (2.0 + a.1.to_radians().sin() + b.1.to_radians().sin());
        }
        let area = area.abs() * RADIUS.powi(2) / 2.0;
        json!(area.min(4.0 * std::f64::consts::PI * RADIUS.powi(2) - area))
    } else {
        json!(0)
    };
    Ok(json!({"distance_m": distance, "area_m2": area}))
}

fn coords(v: &Value, depth: u8, count: &mut usize) -> Res<Value> {
    if depth == 0 {
        *count += 1;
        if *count > 20000 {
            return Err(maps_err("Не больше 20000 точек в слое"));
        }
        return point(v);
    }
    let Some(a) = v.as_array().filter(|a| !a.is_empty()) else {
        return Err(maps_err("Пустая или неверная геометрия"));
    };
    Ok(Value::Array(
        a.iter()
            .map(|c| coords(c, depth - 1, count))
            .collect::<Res<_>>()?,
    ))
}

fn same_point(a: &Value, b: &Value) -> bool {
    match (a.as_array(), b.as_array()) {
        (Some(x), Some(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| f(p) == f(q)),
        _ => false,
    }
}

/// `clean_geojson(value)`: пересобираются только геометрия и короткое имя.
pub fn clean_geojson(value: &Value) -> Res<Value> {
    let Some(m) = value.as_object() else {
        return Err(maps_err("Ожидается GeoJSON"));
    };
    if dumps(value).len() > MAX_LAYER_BYTES {
        return Err(maps_err("Слой больше 2 МБ"));
    }
    let single = [value.clone()];
    let features: &[Value] = if m.get("type").and_then(Value::as_str) == Some("FeatureCollection") {
        match m.get("features").and_then(Value::as_array) {
            Some(a) if a.len() <= 2000 => a,
            _ => return Err(maps_err("Не больше 2000 объектов в слое")),
        }
    } else {
        &single
    };
    let mut count = 0usize;
    let mut out = vec![];
    for item in features {
        let Some(im) = item.as_object() else {
            return Err(maps_err("Неверный объект слоя"));
        };
        let geom = if im.get("type").and_then(Value::as_str) == Some("Feature") {
            im.get("geometry").unwrap_or(&Value::Null)
        } else {
            item
        };
        let kind = geom.get("type").and_then(Value::as_str).unwrap_or("");
        let depth = match (geom.is_object(), kind) {
            (true, "Point") => 0,
            (true, "MultiPoint" | "LineString") => 1,
            (true, "MultiLineString" | "Polygon") => 2,
            (true, "MultiPolygon") => 3,
            _ => return Err(maps_err("Поддерживаются точки, линии и многоугольники")),
        };
        let cs = coords(
            geom.get("coordinates").unwrap_or(&Value::Null),
            depth,
            &mut count,
        )?;
        let lines: Vec<&Value> = match kind {
            "LineString" => vec![&cs],
            "MultiLineString" => cs
                .as_array()
                .map(|a| a.iter().collect())
                .unwrap_or_default(),
            _ => vec![],
        };
        for line in lines {
            if line.as_array().map_or(0, Vec::len) < 2 {
                return Err(maps_err("Линия должна содержать хотя бы две точки"));
            }
        }
        let polygons: Vec<&Value> = match kind {
            "Polygon" => vec![&cs],
            "MultiPolygon" => cs
                .as_array()
                .map(|a| a.iter().collect())
                .unwrap_or_default(),
            _ => vec![],
        };
        for polygon in polygons {
            for ring in polygon.as_array().into_iter().flatten() {
                let r = ring.as_array().cloned().unwrap_or_default();
                if r.len() < 4 || !same_point(&r[0], &r[r.len() - 1]) {
                    return Err(maps_err(
                        "Кольцо многоугольника должно быть замкнуто и содержать хотя бы 4 точки",
                    ));
                }
            }
        }
        let props = im
            .get("properties")
            .filter(|p| crate::util::truthy(Some(p)));
        let name = match props {
            Some(Value::Object(p)) => p.get("name").map(crate::util::py_str).unwrap_or_default(),
            _ => String::new(),
        };
        out.push(
            json!({"type": "Feature", "properties": {"name": crate::util::clip(&name, 160)},
            "geometry": {"type": kind, "coordinates": cs}}),
        );
    }
    Ok(json!({"type": "FeatureCollection", "features": out}))
}

/// `byte_range(header, size)` -> (начало, конец, код) | ошибка (416).
pub fn byte_range(header: Option<&str>, size: u64) -> Result<(u64, u64, u16), ()> {
    let Some(h) = header.filter(|h| !h.is_empty()) else {
        return Ok((0, size.saturating_sub(1), 200));
    };
    let spec = h.strip_prefix("bytes=").ok_or(())?;
    let (a, b) = spec.split_once('-').ok_or(())?;
    let digits = |s: &str| s.bytes().all(|c| c.is_ascii_digit());
    if !digits(a) || !digits(b) || (a.is_empty() && b.is_empty()) || size == 0 {
        return Err(());
    }
    let num = |s: &str| -> u128 {
        s.bytes().fold(0u128, |n, c| {
            n.saturating_mul(10).saturating_add((c - b'0') as u128)
        })
    };
    if a.is_empty() {
        let length = num(b);
        if length == 0 {
            return Err(());
        }
        let start = (size as u128).saturating_sub(length) as u64;
        return Ok((start, size - 1, 206));
    }
    let start = num(a);
    let end = if b.is_empty() {
        size as u128 - 1
    } else {
        num(b).min(size as u128 - 1)
    };
    if start >= size as u128 || end < start {
        return Err(());
    }
    Ok((start as u64, end as u64, 206))
}

/// `Maps`: каталог регионов, личные слои, сборка и маршруты одной папки карт. Блокировка `lock` — каталог и
/// публикация (RLock Python); задание сборки — своя короткая блокировка в `build`.
pub struct Maps {
    pub root: PathBuf,
    pub(crate) lock: Mutex<()>,
    pub(crate) host: Arc<dyn crate::procs::Host>,
    pub(crate) build: crate::maps_build::BuildState,
}

impl Maps {
    /// `Maps(root, blocked=halted, audit=…, supervisor=webapps_supervisor())` хаба; Planetiler — из окружения.
    pub fn new(root: &Path) -> Res<Maps> {
        Ok(Maps::with(
            root,
            Arc::new(crate::maps_build::MapsHost),
            crate::maps_build::BuildState::from_env()?,
        ))
    }

    pub fn with(
        root: &Path,
        host: Arc<dyn crate::procs::Host>,
        build: crate::maps_build::BuildState,
    ) -> Maps {
        Maps {
            root: plain_resolve(root),
            lock: Mutex::new(()),
            host,
            build,
        }
    }

    pub(crate) fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn catalog(&self) -> Res<Value> {
        let raw = match std::fs::read_to_string(self.root.join("catalog.json")) {
            Ok(t) => serde_json::from_str::<Value>(&t)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({
                "regions": {"ukraine": {"osm": self.root.join("osm").join("ukraine-latest.osm.pbf").to_string_lossy()}},
                "schedule": {"enabled": false, "days": 7, "next": 0}}),
            Err(e) => return Err(e.into()),
        };
        if !raw.get("regions").is_some_and(Value::is_object) {
            return Err(maps_err("Каталог карт повреждён; перезапись запрещена"));
        }
        Ok(raw)
    }

    pub(crate) fn save(&self, raw: &Value) -> Res<()> {
        Ok(atomic_json(&self.root.join("catalog.json"), raw)?)
    }

    pub(crate) fn inside(&self, relative: &str) -> Res<PathBuf> {
        let path = plain_resolve(&self.root.join(relative));
        if !path.starts_with(&self.root) {
            return Err(maps_err("Файл вне папки карт"));
        }
        Ok(path)
    }

    pub fn status(&self) -> Res<Value> {
        let _g = self.guard();
        let cat = self.catalog()?;
        let mut rows = vec![];
        for (ident, entry) in cat["regions"].as_object().unwrap() {
            let Some(r) = region(ident) else { continue };
            let pm = entry
                .get("pmtiles")
                .filter(|v| crate::util::truthy(Some(v)));
            let ready = match pm {
                Some(p) => self.inside(&crate::util::py_str(p))?.is_file(),
                None => false,
            };
            let g = |k: &str| entry.get(k).cloned().unwrap_or(Value::Null);
            rows.push(
                json!({"id": ident, "title": r.1, "ready": ready, "date": g("date"),
                "osm": g("osm"), "pmtiles": g("pmtiles")}),
            );
        }
        let available: Vec<Value> = REGIONS
            .iter()
            .map(|r| json!({"id": r.0, "title": r.1, "geofabrik": r.2}))
            .collect();
        let schedule = cat
            .get("schedule")
            .cloned()
            .ok_or(AppErr::other("KeyError"))?;
        Ok(
            json!({"regions": rows, "available": available, "schedule": schedule, "job": self.job_view()}),
        )
    }

    pub fn pmtiles(&self, ident: &str) -> Res<PathBuf> {
        if region(ident).is_none() {
            return Err(maps_err("Регион не найден"));
        }
        let _g = self.guard();
        let cat = self.catalog()?;
        let entry = cat["regions"].get(ident).cloned().unwrap_or(json!({}));
        match entry
            .get("pmtiles")
            .filter(|v| crate::util::truthy(Some(v)))
        {
            Some(p) => self.inside(&crate::util::py_str(p)),
            None => Err(maps_err("Карта региона ещё не собрана")),
        }
    }

    pub(crate) fn add(&self, ident: &Value) -> Res<Value> {
        let Some(id) = ident.as_str().filter(|i| region(i).is_some()) else {
            return Err(maps_err("Выберите регион из списка Geofabrik"));
        };
        {
            let _g = self.guard();
            self.check()?;
            let mut cat = self.catalog()?;
            let regions = cat["regions"].as_object_mut().unwrap();
            if !regions.contains_key(id) {
                regions.insert(id.into(), json!({}));
            }
            self.save(&cat)?;
            self.host.audit("maps_add", id);
        }
        self.status()
    }

    pub(crate) fn search(&self, name: &Value) -> Res<Value> {
        let Some(name) = name
            .as_str()
            .filter(|n| (1..=120).contains(&n.trim().chars().count()))
        else {
            return Err(maps_err(
                "Введите название населённого пункта (до 120 символов)",
            ));
        };
        let query = name.to_lowercase().trim().to_string();
        let entries: Vec<(String, Value)> = {
            let _g = self.guard();
            self.catalog()?["regions"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        let mut found = vec![];
        for (ident, entry) in entries {
            let Some(places) = entry.get("places").filter(|v| crate::util::truthy(Some(v))) else {
                continue;
            };
            let text = std::fs::read_to_string(self.inside(&crate::util::py_str(places))?)?;
            let list: Value = serde_json::from_str(&text)?;
            for p in list.as_array().ok_or(AppErr::other("TypeError"))? {
                let names = p
                    .get("names")
                    .and_then(Value::as_array)
                    .ok_or(AppErr::other("KeyError"))?;
                if names
                    .iter()
                    .any(|n| crate::util::py_str(n).to_lowercase().contains(&query))
                {
                    let mut row = p.clone();
                    if let Some(m) = row.as_object_mut() {
                        m.insert("region".into(), ident.clone().into());
                    }
                    found.push(row);
                    if found.len() >= 30 {
                        return Ok(
                            json!({"places": found, "note": "Первые 30 совпадений; уточните название"}),
                        );
                    }
                }
            }
        }
        Ok(json!({"places": found, "note": "Поиск по индексу населённых пунктов собранных карт"}))
    }

    pub fn layers(&self, owner: &str, value: Option<&Value>) -> Res<Value> {
        if owner.is_empty() {
            return Err(maps_err("Для личных слоёв требуется вход"));
        }
        let path = self
            .root
            .join("layers")
            .join(format!("{}.json", sha_hex(owner)));
        let _g = self.guard();
        if let Some(v) = value {
            self.check()?;
            let v = clean_geojson(v)?;
            atomic_json(&path, &v)?;
            self.host.audit("maps_layer_save", "Личный слой");
        }
        match std::fs::read_to_string(&path) {
            Ok(t) => Ok(serde_json::from_str(&t)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(json!({"type": "FeatureCollection", "features": []}))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub(crate) fn show(&self, owner: &str, geojson: &Value) -> Res<Value> {
        let incoming = clean_geojson(geojson)?;
        let mut old = self.layers(owner, None)?;
        let mut feats = old
            .get("features")
            .and_then(Value::as_array)
            .cloned()
            .ok_or(AppErr::other("KeyError"))?;
        feats.extend(incoming["features"].as_array().cloned().unwrap_or_default());
        if let Some(m) = old.as_object_mut() {
            m.insert("features".into(), Value::Array(feats));
        }
        self.layers(owner, Some(&old))
    }
}

static MAPS: OnceLock<Mutex<HashMap<PathBuf, Arc<Maps>>>> = OnceLock::new();

/// `toolbox_maps()`: один `Maps` на папку карт хаба; при создании — менеджер веб-приложений (общий бюджет и
/// маршруты) и `start_scheduler()` (приём готовой карты, расписание обновлений).
fn toolbox_maps(app: &App) -> Res<Arc<Maps>> {
    let root = owner_home(app, "maps", "BLACKFOX_MAPS");
    let fresh = {
        let mut reg = MAPS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match reg.get(&root) {
            Some(m) => return Ok(m.clone()),
            None => {
                crate::supervisor::manager(app);
                let m = Arc::new(Maps::new(&root)?);
                reg.insert(root, m.clone());
                m
            }
        }
    };
    // реестр уже отпущен: приём карты спрашивает общий бюджет, а тот — запас всех `Maps`
    fresh.start_scheduler()?;
    Ok(fresh)
}

/// Действие карты модели Студии после карточки (`_maps_studio_attempt`): маршрут сразу ложится слоем на карту
/// владельца, показ — в его личный слой.
pub(crate) fn model_call(app: &App, owner: &str, action: &str, body: &Value) -> Res<Value> {
    let maps = toolbox_maps(app)?;
    let null = Value::Null;
    let arg = |k: &str| body.get(k).unwrap_or(&null);
    Ok(match action {
        "route" => {
            let manager = crate::supervisor::manager(app);
            let port = maps.build.route_port;
            let profile = body.get("profile").cloned().unwrap_or(json!("car"));
            maps.route(arg("from"), arg("to"), &profile, Some(owner), &mut |path| {
                let _lease = manager.lease(app, "graphhopper").map_err(sup_err)?;
                crate::maps_build::local_get(port, path)
            })?
        }
        "show" => json!({"geojson": maps.show(owner, arg("geojson"))?}),
        "search" => maps.search(arg("name"))?,
        _ => measure(arg("points"))?,
    })
}

/// Уже созданные `Maps` (бюджет памяти и выключатель безопасности — только то, что открывалось).
pub(crate) fn existing_maps() -> Vec<Arc<Maps>> {
    MAPS.get()
        .map(|m| {
            m.lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

// ---- hub_satellite ------------------------------------------------------------------------------------------------

const SOURCE: &str = "https://tiles.maps.eox.at/wmts/1.0.0/s2cloudless-{year}_3857/default/GoogleMapsCompatible/{z}/{y}/{x}.jpg";
const YEARS: [(&str, &str); 2] = [
    ("2025", "CC BY-NC-SA 4.0 (некоммерческое использование)"),
    ("2017", "CC BY 4.0"),
];
const LATEST: &str = "2025";
const MAX_ZOOM: i64 = 14;
const WIDE_ZOOM: i64 = 6;
const REGION: (f64, f64, f64, f64) = (14.0, 43.0, 42.0, 56.0);
const MAX_TILE: usize = 512 * 1024;
const MAX_CACHE: u64 = 4 * 1024 * 1024 * 1024;
const MAX_AREA_TILES: usize = 4000;
const PAUSE: Duration = Duration::from_millis(250);

fn sat_err(msg: impl Into<String>) -> AppErr {
    AppErr::shown("SatelliteError", msg)
}

pub fn tile_of(lon: f64, lat: f64, z: i64) -> (i64, i64) {
    let n = 2f64.powi(z as i32);
    let lat = lat.clamp(-85.0511, 85.0511);
    let x = ((lon + 180.0) / 360.0 * n) as i64;
    let y = ((1.0 - lat.to_radians().tan().asinh() / std::f64::consts::PI) / 2.0 * n) as i64;
    let top = n as i64 - 1;
    (x.max(0).min(top), y.max(0).min(top))
}

pub fn allowed(z: i64, x: i64, y: i64) -> bool {
    if !(0..=MAX_ZOOM).contains(&z) || !(0..1i64 << z).contains(&x) || !(0..1i64 << z).contains(&y)
    {
        return false;
    }
    if z <= WIDE_ZOOM {
        return true;
    }
    let (left, top) = tile_of(REGION.0, REGION.3, z);
    let (right, bottom) = tile_of(REGION.2, REGION.1, z);
    left <= x && x <= right && top <= y && y <= bottom
}

pub fn area_tiles(bounds: &Value, max_zoom: &Value) -> Res<Vec<(i64, i64, i64)>> {
    let b = bounds
        .as_array()
        .filter(|a| a.len() == 4 && a.iter().all(|v| v.is_number() && f(v).is_finite()))
        .ok_or_else(|| sat_err("Район: [запад, юг, восток, север] в градусах"))?;
    let (west, south, east, north) = (f(&b[0]), f(&b[1]), f(&b[2]), f(&b[3]));
    if !(REGION.0 <= west && west < east && east <= REGION.2)
        || !(REGION.1 <= south && south < north && north <= REGION.3)
    {
        return Err(sat_err(
            "Приблизьте карту: район должен лежать внутри Украины и соседних стран",
        ));
    }
    let mz = match max_zoom {
        Value::Number(n) if n.is_i64() || n.is_u64() => n.as_i64().unwrap_or(i64::MAX),
        _ => i64::MIN,
    };
    if !(WIDE_ZOOM < mz && mz <= MAX_ZOOM) {
        return Err(sat_err(format!(
            "Подробность: масштаб от {} до {MAX_ZOOM}",
            WIDE_ZOOM + 1
        )));
    }
    let mut ranges = vec![];
    let mut total = 0i64;
    for z in WIDE_ZOOM..=mz {
        let (left, top) = tile_of(west, north, z);
        let (right, bottom) = tile_of(east, south, z);
        total += (right - left + 1) * (bottom - top + 1);
        if total > MAX_AREA_TILES as i64 {
            return Err(sat_err(format!("Район слишком большой для этой подробности (больше {MAX_AREA_TILES} тайлов). Приблизьте карту или уменьшите подробность")));
        }
        ranges.push((z, left, right, top, bottom));
    }
    Ok(ranges
        .into_iter()
        .flat_map(|(z, l, r, t, b)| (l..=r).flat_map(move |x| (t..=b).map(move |y| (z, x, y))))
        .collect())
}

/// `fetch_tile(url)`: адрес зашит в SOURCE, перенаправления запрещены, тело — не больше MAX_TILE+1 байт.
fn fetch_tile(url: &str) -> Result<Vec<u8>, String> {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = A.get_or_init(|| {
        crate::tls_out::agent_config()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(20)))
            .user_agent("BlackFox-hub/maps")
            .build()
            .new_agent()
    });
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("net:{}", short_kind(&e)))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("http:{status}"));
    }
    let mut out = vec![];
    resp.into_body()
        .into_reader()
        .take(MAX_TILE as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| "net:OSError".to_string())?;
    Ok(out)
}

fn short_kind(e: &ureq::Error) -> &'static str {
    match e {
        ureq::Error::Timeout(_) => "TimeoutError",
        ureq::Error::Io(_) => "OSError",
        _ => "URLError",
    }
}

#[derive(Default)]
struct SatState {
    usage: Option<(u64, u64)>,
    fetched: u64,
    failed: u64,
    last_error: String,
    last_error_at: f64,
    job: Map<String, Value>,
    running: bool,
}

pub struct Satellite {
    root: PathBuf,
    state: Mutex<SatState>,
    slots: (Mutex<usize>, Condvar),
    cancel: AtomicBool,
}

impl Satellite {
    fn new(root: PathBuf) -> Satellite {
        Satellite {
            root,
            state: Mutex::default(),
            slots: (Mutex::new(6), Condvar::new()),
            cancel: AtomicBool::new(false),
        }
    }

    fn online(&self) -> bool {
        std::fs::read_to_string(self.root.join("settings.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .map(|v| match v.as_object() {
                Some(m) => m.get("online") != Some(&Value::Bool(false)),
                None => true,
            })
            .unwrap_or(true)
    }

    fn set_online(&self, online: &Value) -> Res<Value> {
        let Some(on) = online.as_bool() else {
            return Err(sat_err("Укажите, разрешена ли загрузка из интернета"));
        };
        std::fs::create_dir_all(&self.root)?;
        std::fs::write(
            self.root.join("settings.json"),
            dumps(&json!({"online": on})),
        )?;
        Ok(self.status())
    }

    fn path(&self, year: &str, z: i64, x: i64, y: i64) -> PathBuf {
        self.root
            .join(year)
            .join(z.to_string())
            .join(x.to_string())
            .join(format!("{y}.jpg"))
    }

    fn usage(&self) -> (u64, u64) {
        let mut st = self.state.lock().unwrap();
        if st.usage.is_none() {
            let (mut n, mut size) = (0u64, 0u64);
            for (year, _) in YEARS {
                for_each_jpg(&self.root.join(year), &mut |len| {
                    n += 1;
                    size += len;
                });
            }
            st.usage = Some((n, size));
        }
        st.usage.unwrap()
    }

    fn status(&self) -> Value {
        let (tiles, size) = self.usage();
        let st = self.state.lock().unwrap();
        let years: Map<String, Value> = YEARS
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        json!({"online": self.online(), "tiles": tiles, "bytes": size, "limit": MAX_CACHE,
            "max_zoom": MAX_ZOOM, "max_area_tiles": MAX_AREA_TILES, "years": years, "latest": LATEST,
            "job": st.job, "failed": st.failed, "fetched": st.fetched,
            "last_error": if crate::util::now() - st.last_error_at < 120.0 { st.last_error.clone() } else { String::new() }})
    }

    fn fail(&self, reason: String) {
        let mut st = self.state.lock().unwrap();
        st.failed += 1;
        st.last_error = reason;
        st.last_error_at = crate::util::now();
    }

    fn acquire_slot(&self) -> bool {
        let (m, cv) = &self.slots;
        let guard = m.lock().unwrap();
        let (mut g, _) = cv
            .wait_timeout_while(guard, Duration::from_secs(15), |n| *n == 0)
            .unwrap();
        if *g == 0 {
            return false;
        }
        *g -= 1;
        true
    }

    fn release_slot(&self) {
        let (m, cv) = &self.slots;
        *m.lock().unwrap() += 1;
        cv.notify_one();
    }

    /// `tile(z, x, y, year)`: JPEG из кеша или источника; None — тайла нет.
    pub fn tile(&self, app: &App, z: i64, x: i64, y: i64, year: &str) -> Option<Vec<u8>> {
        if !YEARS.iter().any(|(k, _)| *k == year) || !allowed(z, x, y) {
            return None;
        }
        let path = self.path(year, z, x, y);
        if let Ok(d) = std::fs::read(&path) {
            return Some(d);
        }
        if crate::exec::halted(app) || !self.online() {
            return None;
        }
        if !self.acquire_slot() {
            return None;
        }
        let url = SOURCE
            .replace("{year}", year)
            .replace("{z}", &z.to_string())
            .replace("{y}", &y.to_string())
            .replace("{x}", &x.to_string());
        let res = fetch_tile(&url);
        self.release_slot();
        let data = match res {
            Ok(d) => d,
            Err(e) => {
                if let Some(code) = e.strip_prefix("http:") {
                    self.fail(format!("источник снимков ответил кодом {code}"));
                } else {
                    self.fail(format!(
                        "нет связи с источником снимков ({})",
                        e.trim_start_matches("net:")
                    ));
                }
                return None;
            }
        };
        if data.is_empty() || data.len() > MAX_TILE || !data.starts_with(b"\xff\xd8\xff") {
            self.fail("источник прислал не снимок".into());
            return None;
        }
        self.state.lock().unwrap().fetched += 1;
        self.store(&path, &data);
        Some(data)
    }

    fn store(&self, path: &Path, data: &[u8]) {
        if self.usage().1 + data.len() as u64 > MAX_CACHE {
            return;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let temp = path.with_file_name(format!("{name}.{}.tmp", crate::util::uuid_hex()));
        let _ = (|| -> std::io::Result<()> {
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&temp, data)?;
            let mut st = self.state.lock().unwrap();
            let fresh = !path.exists();
            std::fs::rename(&temp, path)?;
            if fresh {
                if let Some(u) = st.usage.as_mut() {
                    u.0 += 1;
                    u.1 += data.len() as u64;
                }
            }
            Ok(())
        })();
        let _ = std::fs::remove_file(&temp);
    }

    fn download(
        self: &Arc<Self>,
        app: &App,
        bounds: &Value,
        zoom: &Value,
        year: &str,
    ) -> Res<Value> {
        if !YEARS.iter().any(|(k, _)| *k == year) {
            let mut ys: Vec<&str> = YEARS.iter().map(|y| y.0).collect();
            ys.sort();
            return Err(sat_err(format!("Снимки есть за {}", ys.join(", "))));
        }
        let tiles = area_tiles(bounds, zoom)?;
        if crate::exec::halted(app) {
            return Err(sat_err("Загрузка остановлена выключателем безопасности"));
        }
        if !self.online() {
            return Err(sat_err("Загрузка из интернета выключена"));
        }
        {
            let mut st = self.state.lock().unwrap();
            if st.running {
                return Err(sat_err("Дождитесь окончания текущей загрузки района"));
            }
            self.cancel.store(false, Ordering::SeqCst);
            st.running = true;
            st.job = json!({"state": "running", "total": tiles.len(), "done": 0, "failed": 0})
                .as_object()
                .cloned()
                .unwrap();
        }
        let me = self.clone();
        let year = year.to_string();
        crate::app::spawn_bg("sat-download", move |app| {
            me.run_download(app, tiles, &year)
        });
        Ok(self.status())
    }

    fn bump(&self, key: &str) {
        let mut st = self.state.lock().unwrap();
        let n = st.job.get(key).and_then(Value::as_u64).unwrap_or(0);
        st.job.insert(key.into(), json!(n + 1));
    }

    fn run_download(&self, app: &App, tiles: Vec<(i64, i64, i64)>, year: &str) {
        let mut state = "done";
        let mut streak = 0;
        for (z, x, y) in tiles {
            if self.cancel.load(Ordering::SeqCst) || crate::exec::halted(app) || !self.online() {
                state = "stopped";
                break;
            }
            let cached = self.path(year, z, x, y).is_file();
            if !cached {
                if self.usage().1 >= MAX_CACHE {
                    state = "full";
                    break;
                }
                if self.tile(app, z, x, y, year).is_none() {
                    self.bump("failed");
                    streak += 1;
                    if streak >= 20 {
                        state = "error";
                        break;
                    }
                } else {
                    streak = 0;
                }
            }
            self.bump("done");
            if !cached {
                std::thread::sleep(PAUSE);
                if self.cancel.load(Ordering::SeqCst) {
                    state = "stopped";
                    break;
                }
            }
        }
        let detail = {
            let mut st = self.state.lock().unwrap();
            st.job.insert("state".into(), state.into());
            st.running = false;
            format!(
                "{} из {}",
                st.job.get("done").and_then(Value::as_u64).unwrap_or(0),
                st.job.get("total").and_then(Value::as_u64).unwrap_or(0)
            )
        };
        app.audit(
            &format!("maps_satellite_{state}"),
            "",
            &detail,
            "super_admin",
        );
    }

    fn stop(&self) -> Value {
        self.cancel.store(true, Ordering::SeqCst);
        self.status()
    }
}

fn for_each_jpg(dir: &Path, f: &mut dyn FnMut(u64)) {
    // glob("*/*/*.jpg") от папки года
    let Ok(zs) = std::fs::read_dir(dir) else {
        return;
    };
    for z in zs.flatten() {
        let Ok(xs) = std::fs::read_dir(z.path()) else {
            continue;
        };
        for x in xs.flatten() {
            let Ok(ys) = std::fs::read_dir(x.path()) else {
                continue;
            };
            for y in ys.flatten() {
                if y.file_name().to_string_lossy().ends_with(".jpg") {
                    if let Ok(m) = y.metadata() {
                        f(m.len());
                    }
                }
            }
        }
    }
}

fn toolbox_satellite(app: &App) -> Arc<Satellite> {
    static S: OnceLock<Mutex<HashMap<PathBuf, Arc<Satellite>>>> = OnceLock::new();
    let root = owner_home(app, "maps", "BLACKFOX_MAPS").join("satellite");
    S.get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(root.clone())
        .or_insert_with(|| Arc::new(Satellite::new(root)))
        .clone()
}

// ---- маршруты --------------------------------------------------------------------------------------------------

pub fn post_handler(path: &str) -> Option<Handler> {
    match path {
        "/api/maps" => Some(r_maps),
        _ => None,
    }
}

pub fn get_handler(path: &str) -> Option<fn(&mut Ctx<'_>) -> Resp> {
    if path.starts_with("/maps/data/") {
        return Some(get_maps_data);
    }
    if path.starts_with("/maps/sat/") || path.starts_with("/api/maps/sat/") {
        return Some(get_satellite_tile);
    }
    None
}

const MAPS_ACTIONS: [&str; 17] = [
    "status",
    "layers",
    "save",
    "route",
    "search",
    "measure",
    "show",
    "add",
    "build",
    "update",
    "schedule",
    "cancel",
    "routing_start",
    "sat_status",
    "sat_download",
    "sat_online",
    "sat_cancel",
];
const MAPS_DANGEROUS: [&str; 9] = [
    "add",
    "build",
    "update",
    "schedule",
    "cancel",
    "routing_start",
    "sat_download",
    "sat_online",
    "sat_cancel",
];

/// Отказ менеджера веб-приложений: BudgetError (ответ 409) или AppError с текстом для человека.
fn sup_err(e: crate::supervisor::SupErr) -> AppErr {
    AppErr::shown(if e.1 { "BudgetError" } else { "AppError" }, e.0)
}

fn r_maps(c: &mut Ctx<'_>, body: &Value) -> Resp {
    if !body.is_object() {
        return Resp::json(
            400,
            &json!({"ok": false, "error": "Ожидается объект запроса"}),
        );
    }
    let role = role_of(c);
    let ip = c.ip().to_string();
    match maps_inner(c, body, &role) {
        Ok(r) => r,
        Err(e) => {
            c.app.audit("maps_denied", &ip, e.kind, &role);
            // Текст SatelliteError в Python не показывается: в перечне — только MapsError, BudgetError и AppError.
            let msg = if e.shown && matches!(e.kind, "MapsError" | "BudgetError" | "AppError") {
                e.msg
            } else {
                "Не удалось выполнить действие с картой".into()
            };
            let code = if e.kind == "BudgetError" { 409 } else { 400 };
            Resp::json(code, &json!({"ok": false, "error": msg}))
        }
    }
}

fn maps_inner(c: &mut Ctx<'_>, body: &Value, role: &str) -> Res<Resp> {
    let app = c.app;
    let owner = maps_owner(app, c.req)?;
    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    if !MAPS_ACTIONS.contains(&action) {
        return Err(maps_err("Выберите действие карты"));
    }
    let dangerous = MAPS_DANGEROUS.contains(&action);
    if dangerous {
        if let Some(r) = require_stepup(
            c,
            role,
            "Обновление карт и запуск маршрутов",
            "Повторите пароль супер-админа",
        ) {
            return Ok(r);
        }
    }
    let halted = crate::exec::halted(app);
    if !matches!(
        action,
        "status" | "layers" | "search" | "measure" | "cancel" | "sat_status" | "sat_cancel"
    ) && halted
    {
        return Ok(halted_resp(app));
    }
    if dangerous && action != "cancel" && action != "sat_cancel" {
        let mut args = Map::new();
        for k in ["id", "enabled", "days", "online", "zoom", "year"] {
            if let Some(v) = body.get(k) {
                args.insert(k.into(), v.clone());
            }
        }
        if let Some(r) = gate(
            c,
            role,
            &owner,
            format!("maps_{action}"),
            Value::Object(args),
        ) {
            return Ok(r);
        }
    }
    let ip = c.ip().to_string();
    let mut result = if let Some(sat) = action.strip_prefix("sat_") {
        let satellite = toolbox_satellite(app);
        let mut result = match sat {
            "status" => {
                let s = satellite.status();
                if !is_super_admin_role(Some(role)) {
                    let mut m = Map::new();
                    for k in [
                        "online",
                        "max_zoom",
                        "years",
                        "latest",
                        "failed",
                        "fetched",
                        "last_error",
                    ] {
                        m.insert(k.into(), s[k].clone());
                    }
                    Value::Object(m)
                } else {
                    s
                }
            }
            "download" => {
                let year = crate::util::str_or_empty(body.get("year"));
                let year = if year.is_empty() {
                    LATEST.to_string()
                } else {
                    year
                };
                satellite.download(
                    app,
                    body.get("bounds").unwrap_or(&Value::Null),
                    body.get("zoom").unwrap_or(&Value::Null),
                    &year,
                )?
            }
            "online" => satellite.set_online(body.get("online").unwrap_or(&Value::Null))?,
            _ => satellite.stop(),
        };
        if dangerous {
            app.audit(&format!("maps_{action}"), &ip, "спутниковый слой", role);
        }
        result["ok"] = true.into();
        result["owner"] = owner.clone().into();
        return Ok(Resp::json(200, &result));
    } else {
        let maps = toolbox_maps(app)?;
        let null = Value::Null;
        let arg = |k: &str| body.get(k).unwrap_or(&null);
        match action {
            "status" => {
                let mut r = maps.status()?;
                // пути хоста и вывод Planetiler доступны владельцу; участнику — только готовность и дата
                if !is_super_admin_role(Some(role)) {
                    let rows: Vec<Value> = r["regions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|x| json!({"id": x["id"], "title": x["title"], "date": x["date"], "ready": x["ready"]}))
                        .collect();
                    r["regions"] = Value::Array(rows);
                    let job: Map<String, Value> = r["job"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter(|(k, _)| *k != "log")
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    r["job"] = Value::Object(job);
                }
                r
            }
            "layers" => json!({"geojson": maps.layers(&owner, None)?}),
            "save" => {
                let v = clean_geojson(arg("geojson"))?;
                json!({"geojson": maps.layers(&owner, Some(&v))?})
            }
            "show" => json!({"geojson": maps.show(&owner, arg("geojson"))?}),
            "measure" => measure(arg("points"))?,
            "search" => maps.search(arg("name"))?,
            "route" => {
                let manager = crate::supervisor::manager(app);
                let port = maps.build.route_port;
                let profile = body.get("profile").cloned().unwrap_or(json!("car"));
                maps.route(arg("from"), arg("to"), &profile, None, &mut |path| {
                    let _lease = manager.lease(app, "graphhopper").map_err(sup_err)?;
                    crate::maps_build::local_get(port, path)
                })?
            }
            "add" => maps.add(arg("id"))?,
            "build" | "update" => maps.build(arg("id"), action == "update")?,
            "schedule" => maps.schedule(arg("enabled"), body.get("days"))?,
            "cancel" => maps.cancel(),
            _ => {
                // routing_start: конфигурация GraphHopper из каталога и запуск через менеджер веб-приложений
                let manager = crate::supervisor::manager(app);
                let target = manager.runtime().join("graphhopper").join("config.yml");
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let source = maps.graphhopper_config()?;
                if target.exists() && std::fs::read(&target)? != std::fs::read(&source)? {
                    manager.stop(app, "graphhopper").map_err(sup_err)?;
                }
                std::fs::copy(&source, &target)?;
                // первая подготовка графа Украины занимает больше обычного запуска приложения
                manager
                    .timeout
                    .fetch_max(3600, std::sync::atomic::Ordering::SeqCst);
                json!({"app": manager.start(app, "graphhopper").map_err(sup_err)?})
            }
        }
    };
    app.audit(&format!("maps_{action}"), &ip, "карты", role);
    result["ok"] = true.into();
    result["owner"] = sha_hex(&owner).into();
    Ok(Resp::json(200, &result))
}

/// `maps_data(h, path)`: Range без gzip, ETag одного поколения файла.
fn get_maps_data(c: &mut Ctx<'_>) -> Resp {
    let app = c.app;
    if app.request_session(c.req, false).is_none() {
        return Resp::json(401, &json!({"error": "Для карт требуется вход"}));
    }
    let path = c.req.path.as_str();
    let ident = path
        .strip_prefix("/maps/data/")
        .and_then(|r| r.strip_suffix(".pmtiles"))
        .filter(|id| {
            let mut ch = id.chars();
            ch.next().is_some_and(|c| c.is_ascii_lowercase())
                && id.len() <= 40
                && ch.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        });
    let Some(ident) = ident else {
        return Resp::json(404, &json!({"error": "Карта не найдена"}));
    };
    let not_built = || Resp::json(404, &json!({"error": "Карта ещё не собрана"}));
    let Ok(file) = toolbox_maps(app).and_then(|m| m.pmtiles(ident)) else {
        return not_built();
    };
    let Ok(mut f) = std::fs::File::open(&file) else {
        return not_built();
    };
    let Ok(meta) = f.metadata() else {
        return not_built();
    };
    if !meta.is_file() {
        return not_built();
    }
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let etag = format!("\"{mtime_ns:x}-{size:x}\"");
    let if_range = c.req.header("If-Range").unwrap_or(&etag);
    let header = if if_range == etag {
        c.req.header("Range")
    } else {
        None
    };
    let (start, end, code) = match byte_range(header, size) {
        Ok(r) => r,
        Err(()) => {
            let mut r = Resp::new(416);
            r.add("Content-Range", format!("bytes */{size}"));
            r.add("Content-Length", "0");
            return r;
        }
    };
    let length = if size == 0 { 0 } else { end - start + 1 };
    let mut r = if length > MAX_RANGE_BYTES {
        // большой отрезок — потоком из открытого файла, без чтения в память
        Resp::file_range(code, "application/vnd.pmtiles", f, start, length)
    } else {
        let mut body = vec![0u8; length as usize];
        if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut body).is_err() {
            return not_built();
        }
        Resp::bytes(code, "application/vnd.pmtiles", body)
    };
    r.add("Accept-Ranges", "bytes");
    r.add("ETag", etag);
    r.add("Cache-Control", "private, no-cache");
    if code == 206 {
        r.add("Content-Range", format!("bytes {start}-{end}/{size}"));
    }
    r
}

/// Разбор `(?:/api)?/maps/sat/(20[0-9]{2})/([0-9]{1,2})/([0-9]{1,5})/([0-9]{1,5})\.jpg`.
fn sat_path(path: &str) -> Option<(String, i64, i64, i64)> {
    let rest = path
        .strip_prefix("/api/maps/sat/")
        .or_else(|| path.strip_prefix("/maps/sat/"))?
        .strip_suffix(".jpg")?;
    let parts: Vec<&str> = rest.split('/').collect();
    let [year, z, x, y] = parts.as_slice() else {
        return None;
    };
    let digits =
        |s: &str, n: usize| (1..=n).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit());
    if year.len() != 4 || !year.starts_with("20") || !digits(year, 4) {
        return None;
    }
    if !digits(z, 2) || !digits(x, 5) || !digits(y, 5) {
        return None;
    }
    Some((
        year.to_string(),
        z.parse().ok()?,
        x.parse().ok()?,
        y.parse().ok()?,
    ))
}

/// `maps_satellite_tile(h, path)`: из запроса берутся только числа; адрес источника зашит.
fn get_satellite_tile(c: &mut Ctx<'_>) -> Resp {
    let app = c.app;
    if app.request_session(c.req, false).is_none() {
        return Resp::json(401, &json!({"error": "Для карт требуется вход"}));
    }
    let data = sat_path(&c.req.path)
        .and_then(|(year, z, x, y)| toolbox_satellite(app).tile(app, z, x, y, &year));
    match data {
        Some(d) => {
            let mut r = Resp::new(200);
            r.add("Content-Type", "image/jpeg");
            r.add("Cache-Control", "private, max-age=2592000");
            r.add("Content-Length", d.len().to_string());
            r.body = d;
            r
        }
        None => {
            let mut r = Resp::new(404);
            r.add("Content-Length", "0");
            r
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(byte_range(None, 100), Ok((0, 99, 200)));
        assert_eq!(byte_range(Some("bytes=0-7"), 100), Ok((0, 7, 206)));
        assert_eq!(byte_range(Some("bytes=-4"), 100), Ok((96, 99, 206)));
        assert_eq!(byte_range(Some("bytes=90-"), 100), Ok((90, 99, 206)));
        assert_eq!(byte_range(Some("bytes=-1000"), 100), Ok((0, 99, 206)));
        assert_eq!(
            byte_range(Some("bytes=5-999999999999999999999999"), 100),
            Ok((5, 99, 206))
        );
        for bad in [
            "bytes=99999-",
            "bytes=1-2,5-6",
            "bytes=-",
            "bytes=-0",
            "items=0-1",
            "bytes=5-2",
        ] {
            assert!(byte_range(Some(bad), 100).is_err(), "{bad}");
        }
    }

    #[test]
    fn measure_numbers() {
        let r = measure(&json!([[30, 50], [31, 50]])).unwrap();
        let d = r["distance_m"].as_f64().unwrap();
        assert!((d - 71545.0).abs() < 100.0, "{d}");
        assert_eq!(r["area_m2"], json!(0));
        assert!(measure(&json!([[30, 50]])).is_err());
        assert!(measure(&json!([[200, 50], [0, 0]])).is_err());
        let sq = measure(&json!([[0, 0], [1, 0], [1, 1], [0, 1]])).unwrap();
        let a = sq["area_m2"].as_f64().unwrap();
        assert!((a / 1.2364e10 - 1.0).abs() < 0.01, "{a}");
    }

    #[test]
    fn geojson_clean() {
        let v =
            clean_geojson(&json!({"type": "Point", "coordinates": [30, 50], "x": "<b>"})).unwrap();
        assert_eq!(
            v,
            json!({"type": "FeatureCollection", "features": [{"type": "Feature", "properties": {"name": ""}, "geometry": {"type": "Point", "coordinates": [30, 50]}}]})
        );
        assert!(clean_geojson(
            &json!({"type": "Polygon", "coordinates": [[[0, 0], [1, 0], [1, 1]]]})
        )
        .is_err());
        assert!(clean_geojson(&json!({"type": "LineString", "coordinates": [[0, 0]]})).is_err());
        assert!(clean_geojson(&json!({"type": "Circle", "coordinates": [0, 0]})).is_err());
        let f = clean_geojson(&json!({"type": "Feature", "properties": {"name": "Дом"}, "geometry": {"type": "Polygon", "coordinates": [[[0, 0], [1, 0], [1, 1], [0.0, 0]]]}})).unwrap();
        assert_eq!(f["features"][0]["properties"]["name"], "Дом");
    }

    #[test]
    fn satellite_tiles() {
        let (x, y) = tile_of(30.52, 50.45, 13);
        assert!(allowed(13, x, y));
        let (tx, ty) = tile_of(139.7, 35.7, 13);
        assert!(!allowed(13, tx, ty));
        assert!(!allowed(15, 0, 0) && !allowed(-1, 0, 0) && !allowed(3, 8, 0));
        assert!(allowed(3, 7, 3));
        assert!(area_tiles(&json!([30.45, 50.40, 30.60, 50.48]), &json!(15)).is_err());
        assert!(area_tiles(&json!([22, 44, 40, 52]), &json!(14)).is_err());
        let n = area_tiles(&json!([30.45, 50.40, 30.60, 50.48]), &json!(12))
            .unwrap()
            .len();
        assert!(3 < n && n < 100);
        assert_eq!(
            sat_path("/maps/sat/2025/12/1/1.jpg"),
            Some(("2025".into(), 12, 1, 1))
        );
        assert_eq!(
            sat_path("/api/maps/sat/2017/3/7/3.jpg"),
            Some(("2017".into(), 3, 7, 3))
        );
        for bad in [
            "/maps/sat/../secrets.json",
            "/maps/sat/2025/12/1/1.png",
            "/maps/sat/2025/12/1/1.jpg/..",
            "/maps/sat/12/1/1.jpg",
            "/maps/sat/2025/123/1/1.jpg",
            "/maps/sat/1925/1/1/1.jpg",
        ] {
            assert!(sat_path(bad).is_none(), "{bad}");
        }
    }
}
