//! Запуск приёма радио, разбор потоков, установка программ и OpenWebRX+ в мастерской
//! (hub_radio.py `scan_range`, `parse_rtl_power`, `event_433`, `aircraft_geojson`, `AIS`, `match_radiopulse`,
//! `radiopulse_records`, `endpoint`, `Radio`, `OpenWebRXSupervisor`; hub_parts/31_toolbox.py `_radio_openwebrx`).
//!
//! Только приём (RX): произвольные команды и передача в эфир запрещены; установка — только с проверенным SHA-256
//! и фиксированным URL официального релиза GitHub, без прокси и без выхода за пределы официальных хостов.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::app::App;
use crate::supervisor::{Lease, SupErr, Supervisor, SR};
use crate::toolbox::vm::workshop::{self, WErr};

/// Ошибка радио с типом исключения Python (для журнала и кода ответа 400/409).
#[derive(Debug)]
pub enum RadioErr {
    Radio(String),
    Vm(String),
    App(String),
    Budget(String),
    Other(&'static str),
}

pub type RRes<T> = Result<T, RadioErr>;

impl RadioErr {
    pub fn kind(&self) -> &'static str {
        match self {
            RadioErr::Radio(_) => "RadioError",
            RadioErr::Vm(_) => "VMError",
            RadioErr::App(_) => "AppError",
            RadioErr::Budget(_) => "BudgetError",
            RadioErr::Other(k) => k,
        }
    }

    pub fn status(&self) -> u16 {
        if matches!(self, RadioErr::Budget(_)) {
            409
        } else {
            400
        }
    }

    pub fn message(&self) -> String {
        match self {
            RadioErr::Radio(m) | RadioErr::Vm(m) | RadioErr::App(m) | RadioErr::Budget(m) => {
                m.clone()
            }
            RadioErr::Other(_) => "Не удалось выполнить действие радио".into(),
        }
    }
}

impl From<WErr> for RadioErr {
    fn from(e: WErr) -> Self {
        match e {
            WErr::Vm(m) => RadioErr::Vm(m),
            WErr::Budget(m) => RadioErr::Budget(m),
            WErr::Value => RadioErr::Other("ValueError"),
            WErr::Os => RadioErr::Other("OSError"),
        }
    }
}

fn rerr<T>(msg: impl Into<String>) -> RRes<T> {
    Err(RadioErr::Radio(msg.into()))
}

// ---- разбор чисел, диапазона, CSV, 433 МГц, ADS-B, AIS, RadioPulse, адресов ---------------------------------------

fn fmt_bound(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// `number(value, low, high, title)`: целое или вещественное (не bool), конечное и в пределах.
pub fn number(value: Option<&Value>, low: f64, high: f64, title: &str) -> RRes<f64> {
    let n = value
        .filter(|v| v.is_number() && !v.is_boolean())
        .and_then(Value::as_f64);
    match n {
        Some(x) if x.is_finite() && (low..=high).contains(&x) => Ok(x),
        _ => rerr(format!(
            "{title}: укажите число от {} до {}",
            fmt_bound(low),
            fmt_bound(high)
        )),
    }
}

/// Проверенный диапазон `rtl_power`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanRange {
    pub start_hz: i64,
    pub stop_hz: i64,
    pub step_hz: i64,
    pub seconds: i64,
    pub threshold_db: f64,
}

/// `scan_range(value)`.
pub fn scan_range(value: Option<&Value>) -> RRes<ScanRange> {
    let Some(obj) = value.and_then(Value::as_object) else {
        return rerr("Диапазон: начало, конец, шаг в Гц и время в секундах");
    };
    const ALLOWED: [&str; 5] = ["start_hz", "stop_hz", "step_hz", "seconds", "threshold_db"];
    if obj.keys().any(|k| !ALLOWED.contains(&k.as_str())) {
        return rerr("Диапазон: начало, конец, шаг в Гц и время в секундах");
    }
    let start = number(obj.get("start_hz"), 24_000_000.0, 1_766_000_000.0, "Начало, Гц")?;
    let stop = number(obj.get("stop_hz"), 24_000_000.0, 1_766_000_000.0, "Конец, Гц")?;
    let step = number(obj.get("step_hz"), 1_000.0, 1_000_000.0, "Шаг, Гц")?;
    let def_sec = json!(10);
    let def_thr = json!(8);
    let seconds = number(
        Some(obj.get("seconds").unwrap_or(&def_sec)),
        1.0,
        600.0,
        "Время, с",
    )?;
    let threshold = number(
        Some(obj.get("threshold_db").unwrap_or(&def_thr)),
        3.0,
        60.0,
        "Порог над шумом, дБ",
    )?;
    if stop <= start || stop - start > 100_000_000.0 || ((stop - start) / step).ceil() > 4096.0 {
        return rerr("Конец должен быть выше начала; ширина до 100 МГц, не больше 4096 отсчётов");
    }
    Ok(ScanRange {
        start_hz: start as i64,
        stop_hz: stop as i64,
        step_hz: step as i64,
        seconds: seconds as i64,
        threshold_db: threshold,
    })
}

/// Простой разбор строк CSV (как `csv.reader` для вывода `rtl_power`).
fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let mut rows = vec![];
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let mut row = vec![];
        let mut field = String::new();
        let mut in_quotes = false;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if in_quotes {
                if c == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        field.push('"');
                    } else {
                        in_quotes = false;
                    }
                } else {
                    field.push(c);
                }
            } else if c == '"' && field.is_empty() {
                in_quotes = true;
            } else if c == ',' {
                row.push(std::mem::take(&mut field));
            } else {
                field.push(c);
            }
        }
        row.push(field);
        rows.push(row);
    }
    rows
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn median(values: &[f64]) -> f64 {
    let mut s = values.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    }
}

/// `parse_rtl_power(text, threshold_db=8)`: CSV `rtl_power` → спектр max-hold, водопад и пики над шумом.
pub fn parse_rtl_power(text: &str, threshold_db: f64) -> RRes<Value> {
    number(Some(&json!(threshold_db)), 3.0, 60.0, "Порог")?;
    if text.len() > 16 * 1024 * 1024 {
        return rerr("CSV обзора больше 16 МБ");
    }
    let mut sweeps: BTreeMap<String, HashMap<u64, f64>> = BTreeMap::new();
    let mut cells: usize = 0;
    for row in csv_rows(text) {
        if row.is_empty() || row[0].trim_start().starts_with('#') {
            continue;
        }
        if row.len() < 7 {
            return rerr("В CSV обзора не хватает столбцов");
        }
        let parse_f = |s: &str| -> RRes<f64> {
            s.trim()
                .parse::<f64>()
                .map_err(|_| RadioErr::Radio("Не удалось разобрать CSV обзора".into()))
        };
        let (start, stop, step) = (parse_f(&row[2])?, parse_f(&row[3])?, parse_f(&row[4])?);
        if !start.is_finite()
            || !stop.is_finite()
            || !step.is_finite()
            || !(step > 0.0 && step <= stop - start)
            || start < 0.0
        {
            return rerr("В CSV неверные границы частот");
        }
        if row.len() - 6 > 8192 {
            return rerr("В строке CSV слишком много отсчётов");
        }
        let stamp = format!("{} {}", row[0].trim(), row[1].trim());
        let sweep = sweeps.entry(stamp).or_default();
        for (index, raw) in row[6..].iter().enumerate() {
            let power = parse_f(raw)?;
            let hz = start + step * (index as f64 + 0.5);
            if !power.is_finite() || !(-300.0..=200.0).contains(&power) || hz > stop + step / 2.0 {
                return rerr("В CSV неверный отсчёт мощности");
            }
            sweep.insert(hz.to_bits(), power);
            cells += 1;
        }
        if cells > 500_000 || sweeps.len() > 240 {
            return rerr("Слишком большой обзор: уменьшите время или число отсчётов");
        }
    }
    if sweeps.is_empty() {
        return rerr("В обзоре пока нет отсчётов");
    }
    let mut freq_set: Vec<f64> = sweeps
        .values()
        .flat_map(|s| s.keys().copied())
        .map(f64::from_bits)
        .collect();
    freq_set.sort_by(|a, b| a.total_cmp(b));
    freq_set.dedup_by(|a, b| a.to_bits() == b.to_bits());
    if freq_set.len() > 8192 {
        return rerr("В обзоре слишком много частот");
    }
    let spectrum: Vec<f64> = freq_set
        .iter()
        .map(|f| {
            let key = f.to_bits();
            sweeps
                .values()
                .filter_map(|s| s.get(&key).copied())
                .fold(f64::NEG_INFINITY, f64::max)
        })
        .collect();
    let noise = median(&spectrum);
    let mut peaks: Vec<Value> = vec![];
    let mut group: Vec<(f64, f64)> = vec![];
    let flush = |group: &mut Vec<(f64, f64)>, peaks: &mut Vec<Value>| {
        if let Some(&(hz, db)) = group
            .iter()
            .reduce(|best, item| if item.1 > best.1 { item } else { best })
        {
            peaks.push(json!({"hz": hz, "db": db, "above_noise_db": round2(db - noise)}));
        }
        group.clear();
    };
    for (&hz, &power) in freq_set.iter().zip(spectrum.iter()) {
        if power > noise + threshold_db {
            group.push((hz, power));
        } else if !group.is_empty() {
            flush(&mut group, &mut peaks);
        }
    }
    if !group.is_empty() {
        flush(&mut group, &mut peaks);
    }
    let waterfall: Vec<Value> = sweeps
        .iter()
        .map(|(t, s)| {
            let db: Vec<Value> = freq_set
                .iter()
                .map(|f| match s.get(&f.to_bits()) {
                    Some(v) => json!(v),
                    None => Value::Null,
                })
                .collect();
            json!({"time": t, "db": db})
        })
        .collect();
    Ok(json!({
        "frequencies_hz": freq_set,
        "spectrum_db": spectrum,
        "noise_db": noise,
        "active": peaks,
        "waterfall": waterfall,
    }))
}

/// `event_433(line)`.
pub fn event_433(line: &str) -> RRes<Value> {
    if line.chars().count() > 16384 {
        return rerr("Событие датчика слишком большое");
    }
    let value: Value = serde_json::from_str(line)
        .map_err(|_| RadioErr::Radio("Ожидается JSON датчика rtl_433".into()))?;
    let Some(obj) = value.as_object() else {
        return rerr("В событии нет модели датчика");
    };
    if !obj
        .get("model")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return rerr("В событии нет модели датчика");
    }
    let mut out = Map::new();
    for (k, v) in obj.iter().take(64) {
        let key = crate::util::clip(k, 64);
        match v {
            Value::String(s) => {
                out.insert(key, json!(crate::util::clip(s, 300)));
            }
            Value::Bool(b) => {
                out.insert(key, json!(b));
            }
            Value::Number(n) => {
                if n.as_f64()
                    .is_some_and(|x| x.is_finite() && (-1e15..=1e15).contains(&x))
                {
                    out.insert(key, Value::Number(n.clone()));
                }
            }
            _ => {}
        }
    }
    Ok(Value::Object(out))
}

/// `feature(lon, lat, ident, kind)`.
pub fn feature(lon: Option<&Value>, lat: Option<&Value>, ident: &str, kind: &str) -> RRes<Value> {
    let lon = number(lon, -180.0, 180.0, "Долгота")?;
    let lat = number(lat, -90.0, 90.0, "Широта")?;
    Ok(json!({
        "type": "Feature",
        "geometry": {"type": "Point", "coordinates": [lon, lat]},
        "properties": {"name": crate::util::clip(ident, 80), "kind": kind},
    }))
}

/// `aircraft_geojson(value, max_age=15)`.
pub fn aircraft_geojson(value: &Value, max_age: f64) -> RRes<Value> {
    let Some(rows) = value.get("aircraft").and_then(Value::as_array) else {
        return rerr("Ожидается aircraft.json от readsb");
    };
    let mut features = vec![];
    let def_age = json!(max_age + 1.0);
    for row in rows.iter().take(2000) {
        let Some(obj) = row.as_object() else {
            continue;
        };
        let Ok(age) = number(
            Some(obj.get("seen_pos").unwrap_or(&def_age)),
            0.0,
            86400.0,
            "Возраст позиции",
        ) else {
            continue;
        };
        if age > max_age {
            continue;
        }
        let ident = match obj.get("flight") {
            Some(v) if crate::util::truthy(Some(v)) => crate::util::py_str(v),
            _ => obj
                .get("hex")
                .map(crate::util::py_str)
                .unwrap_or_default(),
        };
        if let Ok(f) = feature(obj.get("lon"), obj.get("lat"), &ident, "aircraft") {
            features.push(f);
        }
    }
    Ok(json!({"type": "FeatureCollection", "features": features}))
}

/// `AIS`: позиционные AIS 1/2/3/18/19/27, checksum и составные NMEA. Данные живут в памяти.
#[derive(Default)]
pub struct Ais {
    parts: HashMap<(String, String, String), (Instant, usize, Vec<String>)>,
}

impl Ais {
    pub fn parse(&mut self, line: &str) -> RRes<Option<Value>> {
        if line.chars().count() > 16384 {
            return rerr("Слишком длинное сообщение судна");
        }
        if line.trim_start().starts_with('{') {
            let row: Value = serde_json::from_str(line)
                .map_err(|_| RadioErr::Radio("В JSON судна нет верной позиции".into()))?;
            let Some(obj) = row.as_object() else {
                return rerr("В JSON судна нет верной позиции");
            };
            let mmsi = obj
                .get("mmsi")
                .map(crate::util::py_str)
                .unwrap_or_default();
            return feature(obj.get("lon"), obj.get("lat"), &mmsi, "ship")
                .map(Some)
                .map_err(|_| RadioErr::Radio("В JSON судна нет верной позиции".into()));
        }
        self.parse_nmea(line)
            .map_err(|_| RadioErr::Radio("Не удалось разобрать позицию AIS".into()))
    }

    fn parse_nmea(&mut self, line: &str) -> RRes<Option<Value>> {
        let trimmed = line.trim();
        let parts: Vec<&str> = trimmed.split('*').collect();
        if parts.len() != 2 {
            return rerr("bad");
        }
        let (payload, checksum) = (parts[0], parts[1]);
        if payload.is_empty() || checksum.len() != 2 {
            return rerr("bad");
        }
        let expected = u8::from_str_radix(checksum, 16).map_err(|_| RadioErr::Radio("bad".into()))?;
        let actual = payload.as_bytes()[1..].iter().fold(0u8, |acc, &b| acc ^ b);
        if actual != expected {
            return rerr("Не совпала контрольная сумма NMEA");
        }
        let fields: Vec<&str> = payload.split(',').collect();
        if fields.len() != 7 {
            return rerr("bad");
        }
        let (tag, total_s, part_s, seq, channel, data_s, fill_s) = (
            fields[0], fields[1], fields[2], fields[3], fields[4], fields[5], fields[6],
        );
        let total: usize = total_s.parse().map_err(|_| RadioErr::Radio("bad".into()))?;
        let part: usize = part_s.parse().map_err(|_| RadioErr::Radio("bad".into()))?;
        let fill: usize = fill_s.parse().map_err(|_| RadioErr::Radio("bad".into()))?;
        if !matches!(tag, "!AIVDM" | "!AIVDO")
            || !(1..=total).contains(&part)
            || total > 9
            || fill > 5
        {
            return rerr("Неверный заголовок AIS");
        }
        let now = Instant::now();
        self.parts
            .retain(|_, (stamp, _, _)| now.duration_since(*stamp) < Duration::from_secs(5));
        let data = if total > 1 {
            let key = (tag.to_string(), seq.to_string(), channel.to_string());
            if part == 1 {
                if self.parts.len() >= 32 {
                    self.parts.clear();
                }
                self.parts.insert(key, (now, total, vec![data_s.to_string()]));
                return Ok(None);
            }
            let Some(prev) = self.parts.get_mut(&key) else {
                return rerr("Не хватает частей AIS");
            };
            if prev.1 != total || prev.2.len() != part - 1 {
                return rerr("Не хватает частей AIS");
            }
            prev.2.push(data_s.to_string());
            if part != total {
                return Ok(None);
            }
            self.parts.remove(&key).unwrap().2.concat()
        } else {
            data_s.to_string()
        };
        let mut bits: Vec<u8> = Vec::with_capacity(data.len() * 6);
        for c in data.chars() {
            let mut n = c as i32 - 48;
            if n > 40 {
                n -= 8;
            }
            if !(0..=63).contains(&n) {
                return rerr("Неверные биты AIS");
            }
            for shift in (0..6).rev() {
                bits.push(((n >> shift) & 1) as u8);
            }
        }
        if fill > 0 {
            if bits.len() < fill {
                return rerr("bad");
            }
            bits.truncate(bits.len() - fill);
        }
        let unsigned = |start: usize, width: usize| -> RRes<u64> {
            if bits.len() < start + width {
                return rerr("Укороченное сообщение AIS");
            }
            let mut v = 0u64;
            for &b in &bits[start..start + width] {
                v = (v << 1) | u64::from(b);
            }
            Ok(v)
        };
        let signed = |start: usize, width: usize| -> RRes<i64> {
            let n = unsigned(start, width)?;
            let sign_bit = 1u64 << (width - 1);
            if n & sign_bit != 0 {
                Ok((n as i64) - ((1u64 << width) as i64))
            } else {
                Ok(n as i64)
            }
        };
        let kind = unsigned(0, 6)?;
        let (lon, lat) = match kind {
            1..=3 => (
                signed(61, 28)? as f64 / 600_000.0,
                signed(89, 27)? as f64 / 600_000.0,
            ),
            18 | 19 => (
                signed(57, 28)? as f64 / 600_000.0,
                signed(85, 27)? as f64 / 600_000.0,
            ),
            27 => (
                signed(44, 18)? as f64 / 600.0,
                signed(62, 17)? as f64 / 600.0,
            ),
            _ => return Ok(None),
        };
        let mmsi = unsigned(8, 30)?.to_string();
        Ok(Some(feature(Some(&json!(lon)), Some(&json!(lat)), &mmsi, "ship")?))
    }
}

const GSM_BANDS: &[(f64, f64)] = &[(925.0, 960.0), (1805.0, 1880.0)];
const UMTS_BANDS: &[(f64, f64)] = &[(2110.0, 2170.0), (925.0, 960.0)];
const LTE_BANDS: &[(f64, f64)] = &[
    (791.0, 821.0),
    (925.0, 960.0),
    (1805.0, 1880.0),
    (2110.0, 2170.0),
    (2620.0, 2690.0),
    (2570.0, 2620.0),
    (2300.0, 2400.0),
];

fn cell_bands(tech: &str) -> Option<&'static [(f64, f64)]> {
    match tech {
        "GSM" => Some(GSM_BANDS),
        "UMTS" => Some(UMTS_BANDS),
        "LTE" => Some(LTE_BANDS),
        _ => None,
    }
}

/// `match_radiopulse(active, records)`: явный список полей на выходе (координаты/текст не возвращаются).
pub fn match_radiopulse(active: &[Value], records: &[Value]) -> RRes<Value> {
    let mut matches = vec![];
    for peak in active {
        let hz = number(peak.get("hz"), 0.0, 10_000_000_000.0, "Частота")?;
        for (index, row) in records.iter().take(5000).enumerate() {
            let tech = row
                .get("radio_type")
                .map(crate::util::py_str)
                .unwrap_or_default()
                .to_uppercase();
            let Some(default_bands) = cell_bands(&tech) else {
                continue;
            };
            let num = |v: Option<&Value>| {
                v.filter(|x| x.is_number() && !x.is_boolean())
                    .and_then(Value::as_f64)
            };
            let (mut low, mut high) = (num(row.get("start_hz")), num(row.get("stop_hz")));
            if let Some(center) = num(row.get("frequency_hz")) {
                let width = match row.get("bandwidth_hz") {
                    Some(v) => match num(Some(v)) {
                        Some(w) => w,
                        None => continue,
                    },
                    None => {
                        if tech == "GSM" {
                            200_000.0
                        } else {
                            5_000_000.0
                        }
                    }
                };
                if !(width > 0.0 && width <= 100_000_000.0) {
                    continue;
                }
                low = Some(center - width / 2.0);
                high = Some(center + width / 2.0);
            }
            let explicit = low.is_some() && high.is_some();
            let hit = if let (Some(a), Some(b)) = (low, high) {
                a.is_finite() && b.is_finite() && a <= hz && hz <= b
            } else {
                default_bands
                    .iter()
                    .any(|&(a, b)| a * 1e6 <= hz && hz <= b * 1e6)
            };
            if hit {
                matches.push(json!({
                    "hz": hz,
                    "radio_type": tech,
                    "record": index + 1,
                    "basis": if explicit { "частота в записи" } else { "возможный диапазон технологии" },
                }));
            }
        }
    }
    matches.truncate(2000);
    Ok(json!({
        "matches": matches,
        "note": "Совпадение диапазона — предположение, а не опознание передатчика",
    }))
}

/// `radiopulse_records(root)`: читаем только `reports/*.txt`. Зашифрованный `archive.db` не открываем.
pub fn radiopulse_records(root: Option<&Path>) -> Vec<Value> {
    static RE_TECH: OnceLock<Regex> = OnceLock::new();
    static RE_FREQ: OnceLock<Regex> = OnceLock::new();
    let re_tech = RE_TECH.get_or_init(|| Regex::new(r"(?i)\b(LTE|GSM|UMTS)\b").expect("regex"));
    let re_freq = RE_FREQ
        .get_or_init(|| Regex::new(r"(?i)(\d{2,4}(?:[.,]\d+)?)\s*(?:MHz|МГц)\b").expect("regex"));
    let root = match root {
        Some(p) => p.to_path_buf(),
        None => std::env::var_os("RADIOPULSE_DATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(crate::pc_apps::expanduser("~/RadioPulsePC"))),
    };
    let root = crate::maps::resolve(&root);
    let reports = root.join("reports");
    let mut files: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(&reports)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .filter_map(|p| {
            let md = std::fs::metadata(&p).ok()?;
            Some((md.modified().unwrap_or(SystemTime::UNIX_EPOCH), p))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let mut records = vec![];
    for (_, path) in files.into_iter().take(30) {
        let resolved = crate::maps::resolve(&path);
        let Ok(md) = std::fs::metadata(&path) else {
            continue;
        };
        if !resolved.starts_with(&root) || md.len() > 1024 * 1024 {
            continue;
        }
        let Ok(raw) = std::fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&raw);
        for line in text.lines() {
            let Some(tech) = re_tech.captures(line) else {
                continue;
            };
            let mut row = Map::new();
            row.insert("radio_type".into(), json!(tech[1].to_uppercase()));
            if let Some(freq) = re_freq.captures(line) {
                if let Ok(mhz) = freq[1].replace(',', ".").parse::<f64>() {
                    row.insert("frequency_hz".into(), json!(mhz * 1e6));
                }
            }
            records.push(Value::Object(row));
            if records.len() >= 5000 {
                return records;
            }
        }
    }
    records
}

fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 100 && (64..=127).contains(&o[1])
        }
        IpAddr::V6(_) => false,
    }
}

/// `endpoint(value)`: без DNS и произвольного URL — только литерал loopback или Tailscale и явный порт.
pub fn endpoint(value: &str) -> RRes<(String, String, u16)> {
    let bad = || {
        RadioErr::Radio(
            "Адрес приёмника: tcp://127.0.0.1:1234 или tcp://100.x.x.x:1234 в Tailscale".into(),
        )
    };
    let (scheme, rest) = value.split_once("://").ok_or_else(bad)?;
    if !matches!(scheme, "tcp" | "soapy") {
        return Err(bad());
    }
    if rest.is_empty() || rest.contains(['/', '?', '#', '@', '\\', ' ', '\t', '\r', '\n']) {
        return Err(bad());
    }
    let (host, port_s) = if let Some(after) = rest.strip_prefix('[') {
        let (h, p) = after.split_once("]:").ok_or_else(bad)?;
        (h, p)
    } else {
        rest.rsplit_once(':').ok_or_else(bad)?
    };
    if port_s.is_empty() || !port_s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let port: u16 = port_s.parse().map_err(|_| bad())?;
    if port == 0 {
        return Err(bad());
    }
    let ip: IpAddr = host.parse().map_err(|_| bad())?;
    if !(ip.is_loopback() || is_tailscale_ip(ip)) {
        return Err(bad());
    }
    Ok((scheme.to_string(), ip.to_string(), port))
}

// ---- проверка URL релиза и безопасная распаковка архива ----------------------------------------------------------

/// Проверка URL официального релиза GitHub (без userinfo, query, fragment).
fn validate_release_url(url: &str, repo: &str) -> RRes<()> {
    let bad = || RadioErr::Radio("Нужен фиксированный адрес официального релиза GitHub".into());
    let rest = url.strip_prefix("https://").ok_or_else(bad)?;
    if rest.contains(['?', '#', '@', '\\']) {
        return Err(bad());
    }
    let (host, path) = rest.split_once('/').ok_or_else(bad)?;
    let path = format!("/{path}");
    if !host.eq_ignore_ascii_case("github.com")
        || !path.contains("/releases/download/")
        || !path.starts_with(&format!("/{repo}/"))
    {
        return Err(bad());
    }
    Ok(())
}

/// Проверка URL перенаправления (`_ReleaseRedirect`).
fn validate_redirect_url(url: &str) -> RRes<()> {
    let bad = || RadioErr::Radio("Загрузка перенаправлена за пределы официальных релизов".into());
    let rest = url.strip_prefix("https://").ok_or_else(bad)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err(bad());
    }
    let host = authority.split(':').next().unwrap_or("").to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "github.com" | "release-assets.githubusercontent.com"
    ) {
        return Err(bad());
    }
    Ok(())
}

/// Проверка пути внутри архива (`Radio._unpack` `path_for`).
fn unpack_path(
    target: &Path,
    target_resolved: &Path,
    name: &str,
    size: u64,
    total: &mut u64,
    check: &dyn Fn() -> RRes<()>,
) -> RRes<PathBuf> {
    check()?;
    if name.is_empty()
        || name.starts_with('/')
        || name.contains(['\\', ':', '\0'])
        || name.split('/').any(|p| p == "..")
    {
        return rerr("Небезопасный путь в архиве");
    }
    let joined = target.join(name);
    // Нормализация без требования существования файла
    let mut norm = target_resolved.to_path_buf();
    for comp in Path::new(name).components() {
        match comp {
            Component::Normal(c) => norm.push(c),
            Component::CurDir => {}
            _ => return rerr("Небезопасный путь в архиве"),
        }
    }
    if !norm.starts_with(target_resolved) {
        return rerr("Архив выходит за папку установки");
    }
    *total = total.saturating_add(size);
    if *total > 1024 * 1024 * 1024 {
        return rerr("Распакованный архив больше 1 ГБ");
    }
    if let Some(parent) = joined.parent() {
        std::fs::create_dir_all(parent).map_err(|_| RadioErr::Other("OSError"))?;
    }
    Ok(joined)
}

fn copy_checked(
    src: &mut dyn Read,
    dst: &mut File,
    total: &mut u64,
    limit: u64,
    check: &dyn Fn() -> RRes<()>,
) -> RRes<()> {
    let mut buf = [0u8; 65536];
    loop {
        check()?;
        let n = src
            .read(&mut buf)
            .map_err(|_| RadioErr::Other("OSError"))?;
        if n == 0 {
            break;
        }
        *total = total.saturating_add(n as u64);
        if *total > limit {
            return rerr("Распакованный архив больше 1 ГБ");
        }
        dst.write_all(&buf[..n])
            .map_err(|_| RadioErr::Other("OSError"))?;
    }
    Ok(())
}

/// Безопасная распаковка ZIP (stored / deflate) с запретом ссылок, `..`, >10000 файлов и >1 ГБ.
fn unpack_zip(archive: &Path, target: &Path, check: &dyn Fn() -> RRes<()>) -> RRes<()> {
    let raw = std::fs::read(archive).map_err(|_| RadioErr::Other("OSError"))?;
    let bad = || RadioErr::Other("BadZipFile");
    let u16_at = |p: usize| raw.get(p..p + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |p: usize| {
        raw.get(p..p + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let eocd = (0..=raw.len().saturating_sub(22))
        .rev()
        .find(|&p| u32_at(p) == Some(0x0605_4b50))
        .ok_or_else(bad)?;
    let count = u16_at(eocd + 10).ok_or_else(bad)? as usize;
    if count > 10_000 {
        return rerr("В архиве слишком много файлов");
    }
    let mut p = u32_at(eocd + 16).ok_or_else(bad)? as usize;
    let target_resolved = crate::maps::resolve(target);
    let mut total_declared = 0u64;
    let mut total_written = 0u64;
    for _ in 0..count {
        check()?;
        if u32_at(p) != Some(0x0201_4b50) {
            return Err(bad());
        }
        let method = u16_at(p + 10).ok_or_else(bad)?;
        let csize = u32_at(p + 20).ok_or_else(bad)? as usize;
        let usize_uncomp = u32_at(p + 24).ok_or_else(bad)? as u64;
        let nlen = u16_at(p + 28).ok_or_else(bad)? as usize;
        let elen = u16_at(p + 30).ok_or_else(bad)? as usize;
        let clen = u16_at(p + 32).ok_or_else(bad)? as usize;
        let ext_attr = u32_at(p + 38).ok_or_else(bad)?;
        let loff = u32_at(p + 42).ok_or_else(bad)? as usize;
        let name = std::str::from_utf8(raw.get(p + 46..p + 46 + nlen).ok_or_else(bad)?)
            .map_err(|_| bad())?;
        p += 46 + nlen + elen + clen;
        if name.ends_with('/') {
            continue;
        }
        if ((ext_attr >> 16) & 0o170000) == 0o120000 {
            return rerr("Ссылки в архиве запрещены");
        }
        let dest = unpack_path(
            target,
            &target_resolved,
            name,
            usize_uncomp,
            &mut total_declared,
            check,
        )?;
        let l_nlen = u16_at(loff + 26).ok_or_else(bad)? as usize;
        let l_elen = u16_at(loff + 28).ok_or_else(bad)? as usize;
        let lstart = loff
            .checked_add(30)
            .and_then(|v| v.checked_add(l_nlen))
            .and_then(|v| v.checked_add(l_elen))
            .ok_or_else(bad)?;
        let comp = raw
            .get(lstart..lstart.checked_add(csize).ok_or_else(bad)?)
            .ok_or_else(bad)?;
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|_| RadioErr::Other("OSError"))?;
        match method {
            0 => {
                let mut cur = std::io::Cursor::new(comp);
                copy_checked(&mut cur, &mut out, &mut total_written, 1024 * 1024 * 1024, check)?;
            }
            8 => {
                let mut dec = flate2::read::DeflateDecoder::new(comp);
                copy_checked(&mut dec, &mut out, &mut total_written, 1024 * 1024 * 1024, check)?;
            }
            _ => return Err(bad()),
        }
    }
    Ok(())
}

/// Безопасная распаковка TAR (plain / gz / bz2 / xz) с запретом ссылок, спецфайлов, `..`, >10000 записей и >1 ГБ.
fn unpack_tar(archive: &Path, target: &Path, check: &dyn Fn() -> RRes<()>) -> RRes<()> {
    let mut f = File::open(archive).map_err(|_| RadioErr::Other("OSError"))?;
    let mut magic = [0u8; 6];
    let n = f.read(&mut magic).map_err(|_| RadioErr::Other("OSError"))?;
    f.seek(SeekFrom::Start(0))
        .map_err(|_| RadioErr::Other("OSError"))?;
    let mut stream: Box<dyn Read> = if n >= 2 && magic[0] == 0x1f && magic[1] == 0x8b {
        Box::new(flate2::read::GzDecoder::new(f))
    } else if n >= 3 && &magic[..3] == b"BZh" {
        Box::new(bzip2::read::BzDecoder::new(f))
    } else if n >= 6 && magic == [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00] {
        Box::new(lzma_rust2::XzReader::new(f, true))
    } else {
        Box::new(f)
    };
    let target_resolved = crate::maps::resolve(target);
    let mut header = [0u8; 512];
    let mut index = 0usize;
    let mut total_declared = 0u64;
    let mut total_written = 0u64;
    let mut next_name: Option<String> = None;
    loop {
        check()?;
        let mut got = 0usize;
        while got < 512 {
            let r = stream
                .read(&mut header[got..])
                .map_err(|_| RadioErr::Other("TarError"))?;
            if r == 0 {
                break;
            }
            got += r;
        }
        if got == 0 || header.iter().all(|&b| b == 0) {
            break;
        }
        if got < 512 {
            return Err(RadioErr::Other("TarError"));
        }
        let size_field = &header[124..136];
        let size: u64 = if size_field[0] & 0x80 != 0 {
            // GNU base-256
            let mut v = 0u64;
            for &b in &size_field[4..12] {
                v = (v << 8) | u64::from(b);
            }
            v
        } else {
            let s = std::str::from_utf8(size_field)
                .map_err(|_| RadioErr::Other("TarError"))?
                .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
            if s.is_empty() {
                0
            } else {
                u64::from_str_radix(s, 8).map_err(|_| RadioErr::Other("TarError"))?
            }
        };
        let typeflag = header[156];
        let pad = ((512 - (size % 512)) % 512) as usize;
        if typeflag == b'L' {
            // GNU longname
            if size > 65536 {
                return Err(RadioErr::Other("TarError"));
            }
            let mut buf = vec![0u8; size as usize];
            stream
                .read_exact(&mut buf)
                .map_err(|_| RadioErr::Other("TarError"))?;
            if pad > 0 {
                let mut skip = vec![0u8; pad];
                let _ = stream.read_exact(&mut skip);
            }
            let s = String::from_utf8_lossy(&buf)
                .trim_end_matches('\0')
                .to_string();
            next_name = Some(s);
            continue;
        }
        if typeflag == b'x' || typeflag == b'g' {
            // PAX extended header
            if size > 65536 {
                return Err(RadioErr::Other("TarError"));
            }
            let mut buf = vec![0u8; size as usize];
            stream
                .read_exact(&mut buf)
                .map_err(|_| RadioErr::Other("TarError"))?;
            if pad > 0 {
                let mut skip = vec![0u8; pad];
                let _ = stream.read_exact(&mut skip);
            }
            if typeflag == b'x' {
                for line in String::from_utf8_lossy(&buf).lines() {
                    if let Some((_, kv)) = line.split_once(' ') {
                        if let Some(p) = kv.strip_prefix("path=") {
                            next_name = Some(p.to_string());
                        }
                    }
                }
            }
            continue;
        }
        if index > 10_000 || !matches!(typeflag, 0 | b'0' | b'5') {
            return rerr("Ссылки и специальные файлы в архиве запрещены");
        }
        index += 1;
        let name = if let Some(n) = next_name.take() {
            n
        } else {
            let base = String::from_utf8_lossy(
                header[0..100].split(|&b| b == 0).next().unwrap_or(&[]),
            )
            .into_owned();
            let prefix = String::from_utf8_lossy(
                header[345..500].split(|&b| b == 0).next().unwrap_or(&[]),
            )
            .into_owned();
            if prefix.is_empty() {
                base
            } else {
                format!("{prefix}/{base}")
            }
        };
        if typeflag == b'5' {
            if size > 0 {
                let _ = std::io::copy(&mut (&mut stream).take(size), &mut std::io::sink());
            }
        } else {
            let dest = unpack_path(
                target,
                &target_resolved,
                &name,
                size,
                &mut total_declared,
                check,
            )?;
            let mut out = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)
                .map_err(|_| RadioErr::Other("OSError"))?;
            let mut limited = (&mut stream).take(size);
            copy_checked(
                &mut limited,
                &mut out,
                &mut total_written,
                1024 * 1024 * 1024,
                check,
            )?;
        }
        if pad > 0 {
            let mut skip = vec![0u8; pad];
            let _ = stream.read_exact(&mut skip);
        }
    }
    Ok(())
}

/// `Radio._unpack(archive, target)`.
pub fn unpack_archive(archive: &Path, target: &Path, check: &dyn Fn() -> RRes<()>) -> RRes<()> {
    let mut head = [0u8; 4];
    let is_zip = File::open(archive)
        .and_then(|mut f| f.read(&mut head))
        .is_ok_and(|n| n == 4 && (&head == b"PK\x03\x04" || &head == b"PK\x05\x06"));
    if is_zip {
        unpack_zip(archive, target, check)
    } else {
        unpack_tar(archive, target, check)
    }
}

/// Загрузка релиза с ручной проверкой перенаправлений (только `github.com` и `release-assets.githubusercontent.com`).
fn download_release(
    url: &str,
    archive: &Path,
    check: &dyn Fn() -> RRes<()>,
) -> RRes<String> {
    let agent = crate::tls_out::agent_config()
        .http_status_as_error(false)
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(600)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(15)))
        .user_agent(crate::outbound::UA)
        .build()
        .new_agent();
    let mut current = url.to_string();
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut response = None;
    for _ in 0..10 {
        check()?;
        let resp = agent
            .get(&current)
            .call()
            .map_err(|_| RadioErr::Other("OSError"))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            validate_redirect_url(&loc)?;
            current = loc;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(RadioErr::Other("HTTPError"));
        }
        response = Some(resp);
        break;
    }
    let Some(resp) = response else {
        return Err(RadioErr::Other("HTTPError"));
    };
    let mut reader = resp.into_body().into_reader();
    let mut output = File::create(archive).map_err(|_| RadioErr::Other("OSError"))?;
    let mut hasher = Sha256::new();
    let mut size: u64 = 0;
    let mut buf = [0u8; 65536];
    loop {
        check()?;
        let n = reader
            .read(&mut buf)
            .map_err(|_| RadioErr::Other("OSError"))?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > 512 * 1024 * 1024 || Instant::now() > deadline {
            return rerr("Превышен предел загрузки: 512 МБ или 10 минут");
        }
        hasher.update(&buf[..n]);
        output
            .write_all(&buf[..n])
            .map_err(|_| RadioErr::Other("OSError"))?;
    }
    Ok(hex::encode(hasher.finalize()))
}

// ---- менеджер RX-процессов (hub_radio.py `Radio`) ----------------------------------------------------------------

fn kill_child(child: &mut Child) {
    #[cfg(unix)]
    {
        if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
    #[cfg(windows)]
    crate::toolbox::kill_tree(child.id());
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct RadioRec {
    id: String,
    owner: String,
    program: String,
    receiver: String,
    state: String,
    error: String,
    ram_mb: f64,
    options: Option<ScanRange>,
    child: Option<Child>,
    pump_done: Arc<AtomicBool>,
    csv: Vec<String>,
    csv_size: usize,
    events: VecDeque<Value>,
    ships: HashMap<String, (Instant, Value)>,
    ships_order: VecDeque<String>,
    ais: Ais,
    result: Option<Value>,
    deadline: Instant,
    seq: u64,
}

impl RadioRec {
    fn view(&self) -> Value {
        json!({
            "id": self.id,
            "program": self.program,
            "receiver": self.receiver,
            "state": self.state,
            "error": self.error,
        })
    }

    fn stop_proc(&mut self) {
        if let Some(mut c) = self.child.take() {
            kill_child(&mut c);
        }
        self.state = "stopped".into();
    }
}

struct RadioState {
    records: HashMap<String, RadioRec>,
    leases: HashMap<String, String>,
    installs: HashMap<String, Value>,
    web_leases: HashMap<String, String>,
    next_seq: u64,
    closed: bool,
}

impl Default for RadioState {
    fn default() -> Self {
        Self {
            records: HashMap::new(),
            leases: HashMap::new(),
            installs: HashMap::new(),
            web_leases: HashMap::new(),
            next_seq: 1,
            closed: false,
        }
    }
}

pub struct Radio {
    runtime: PathBuf,
    root: PathBuf,
    st: Mutex<RadioState>,
}

static RADIO: OnceLock<Arc<Radio>> = OnceLock::new();

pub fn manager(app: &App) -> Arc<Radio> {
    RADIO
        .get_or_init(|| {
            let root =
                crate::maps::resolve(&crate::maps::owner_home(app, "radio", "BLACKFOX_RADIO"));
            let r = Arc::new(Radio {
                runtime: app.data_dir.join("radio-runtime"),
                root,
                st: Mutex::new(RadioState::default()),
            });
            let weak = Arc::downgrade(&r);
            let _ = std::thread::Builder::new()
                .name("radio-watch".into())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(200));
                    let Some(r) = weak.upgrade() else { return };
                    if let Some(app) = crate::app::global() {
                        r.watch(&app);
                    }
                });
            r
        })
        .clone()
}

pub fn existing() -> Option<Arc<Radio>> {
    RADIO.get().cloned()
}

/// Резерв памяти активных RX-задач и загрузки релиза (для общего менеджера веб-приложений).
pub fn reserved_mb() -> f64 {
    existing().map(|r| r.reserved_mb()).unwrap_or(0.0)
}

/// Kill-switch (`_RADIO.stop_all()`).
pub fn stop_all(app: &App) {
    if let Some(r) = existing() {
        r.stop_all(app);
    }
}

fn re_csv_date() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2},").expect("regex"))
}

fn re_sha256() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[0-9a-fA-F]{64}$").expect("regex"))
}

fn re_version() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.-]{1,64}$").expect("regex"))
}

impl Radio {
    fn lock(&self) -> MutexGuard<'_, RadioState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn check_state(app: &App, closed: bool) -> RRes<()> {
        if crate::exec::halted(app) || closed {
            return rerr("Действие остановлено выключателем безопасности");
        }
        Ok(())
    }

    fn reserved_mb_locked(g: &RadioState) -> f64 {
        let rx: f64 = g
            .records
            .values()
            .filter(|r| r.state == "ready")
            .map(|r| r.ram_mb.max(0.0))
            .sum();
        let inst = if g
            .installs
            .values()
            .any(|v| v.get("state").and_then(Value::as_str) == Some("installing"))
        {
            256.0
        } else {
            0.0
        };
        rx + inst
    }

    pub fn reserved_mb(&self) -> f64 {
        Self::reserved_mb_locked(&self.lock())
    }

    fn webapps_reserve() -> f64 {
        crate::supervisor::existing()
            .map(|s| s.webapps_reserved_mb())
            .unwrap_or(0.0)
    }

    fn entry(app: &App, ident: &str) -> RRes<Value> {
        crate::radio::catalog_pub(app)
            .into_iter()
            .find(|r| r["id"].as_str() == Some(ident))
            .ok_or_else(|| RadioErr::Radio("Программа радио не найдена в каталоге".into()))
    }

    fn executable(&self, app: &App, program: &str) -> RRes<String> {
        let row = Self::entry(app, program)?;
        let rel = row.get("release").cloned().unwrap_or(json!({}));
        let version = crate::util::str_or_empty(rel.get("version"));
        let exe = crate::util::str_or_empty(rel.get("executable"));
        if version.is_empty() || exe.is_empty() {
            return rerr(
                "Программа ещё не установлена: куратор должен сверить релиз и SHA256 в каталоге радио",
            );
        }
        let base = crate::maps::resolve(&self.root.join(program).join(&version));
        let path = crate::maps::resolve(&base.join(&exe));
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !path.starts_with(&base)
            || !path.is_file()
            || matches!(ext.as_str(), "bat" | "cmd" | "ps1")
        {
            return rerr("Программа ещё не установлена. Нажмите «Установить»");
        }
        Ok(path.to_string_lossy().into_owned())
    }

    pub fn receivers(&self, app: &App) -> Value {
        let mut reports = crate::radio::raw_reports_pub(app);
        let g = self.lock();
        for rep in reports.iter_mut() {
            if let Some(rows) = rep["receivers"].as_array_mut() {
                for row in rows {
                    let id = row["id"].as_str().unwrap_or("");
                    let rec = g.leases.get(id).and_then(|jid| g.records.get(jid));
                    row["busy"] = json!(rec.is_some());
                    row["program"] = json!(rec.map(|r| r.program.as_str()).unwrap_or(""));
                    row["note"] = json!(if rec.is_some() { "Занят" } else { "Свободен" });
                }
            }
        }
        json!({"sources": reports})
    }

    fn find_receiver(&self, app: &App, ident: &str) -> RRes<Value> {
        let sources = self.receivers(app);
        let rows: Vec<Value> = sources["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|s| s["receivers"].as_array().into_iter().flatten())
            .cloned()
            .collect();
        let Some(row) = rows.iter().find(|r| r["id"].as_str() == Some(ident)).cloned() else {
            return rerr("Приёмник не найден. Подключите SDR и нажмите «Обновить приёмники»");
        };
        let src = row["source"].as_str().unwrap_or("");
        let serial = row["serial"].as_str().unwrap_or("");
        if !serial.is_empty()
            && rows
                .iter()
                .filter(|r| r["source"].as_str() == Some(src) && r["serial"].as_str() == Some(serial))
                .count()
                > 1
        {
            return rerr(
                "У нескольких приёмников одинаковый серийный номер. Задайте уникальные номера перед запуском",
            );
        }
        if !serial.is_empty()
            && serial.bytes().all(|b| b.is_ascii_digit())
            && rows
                .iter()
                .filter(|r| r["source"].as_str() == Some(src))
                .count()
                > 1
        {
            return rerr(
                "Числовой серийный номер может быть принят драйвером за номер устройства. Для нескольких SDR задайте уникальные номера с буквами",
            );
        }
        Ok(row)
    }

    pub fn programs(&self, app: &App) -> Value {
        let g = self.lock();
        let rows: Vec<Value> = crate::radio::catalog_pub(app)
            .into_iter()
            .map(|mut row| {
                let id = crate::util::str_or_empty(row.get("id"));
                let inst = self.executable(app, &id).is_ok();
                let st = g
                    .installs
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| json!({"state": "idle"}));
                if let Some(m) = row.as_object_mut() {
                    m.insert("installed".into(), json!(inst));
                    m.insert("installation".into(), st);
                }
                row
            })
            .collect();
        json!({"programs": rows})
    }

    pub fn install(self: &Arc<Self>, app: &App, ident: &str) -> RRes<Value> {
        let row = Self::entry(app, ident)?;
        let rel = row.get("release").cloned().unwrap_or(json!({}));
        let sha = crate::util::str_or_empty(rel.get("sha256"));
        if !re_sha256().is_match(&sha) {
            return rerr(
                "Нет проверенной суммы SHA256. Установка запрещена; куратор должен заполнить каталог",
            );
        }
        let repo = crate::util::str_or_empty(row.get("repository"));
        let url = crate::util::str_or_empty(rel.get("url"));
        validate_release_url(&url, &repo)?;
        let version = crate::util::str_or_empty(rel.get("version"));
        if !re_version().is_match(&version) || matches!(version.as_str(), "." | "..") {
            return rerr("Не указана версия релиза");
        }
        let mut g = self.lock();
        if crate::exec::halted(app) || g.closed {
            return rerr("Установка остановлена выключателем безопасности");
        }
        if g.installs
            .values()
            .any(|v| v.get("state").and_then(Value::as_str) == Some("installing"))
        {
            return rerr("Дождитесь текущей установки радио");
        }
        let need = 256.0 + Self::reserved_mb_locked(&g) + Self::webapps_reserve();
        crate::toolbox::budget_ensure(app, need.ceil() as u64).map_err(RadioErr::Budget)?;
        let state = json!({"state": "installing", "error": ""});
        g.installs.insert(ident.to_string(), state.clone());
        drop(g);
        let me = self.clone();
        let row_clone = row.clone();
        let _ = std::thread::Builder::new()
            .name("radio-install".into())
            .spawn(move || {
                if let Some(app) = crate::app::global() {
                    me.install_release(&app, &row_clone);
                }
            });
        Ok(state)
    }

    fn install_release(&self, app: &App, row: &Value) {
        let ident = crate::util::str_or_empty(row.get("id"));
        let res = (|| -> RRes<()> {
            let rel = &row["release"];
            let url = crate::util::str_or_empty(rel.get("url"));
            let sha = crate::util::str_or_empty(rel.get("sha256")).to_lowercase();
            let version = crate::util::str_or_empty(rel.get("version"));
            let executable = crate::util::str_or_empty(rel.get("executable"));
            std::fs::create_dir_all(&self.root).map_err(|_| RadioErr::Other("OSError"))?;
            let temp = self
                .root
                .join(format!(".install-{}", crate::util::uuid_hex()));
            std::fs::create_dir_all(&temp).map_err(|_| RadioErr::Other("OSError"))?;
            let cleanup = || {
                let _ = std::fs::remove_dir_all(&temp);
            };
            let inner = (|| -> RRes<()> {
                let archive = temp.join("release");
                let files = temp.join("files");
                std::fs::create_dir(&files).map_err(|_| RadioErr::Other("OSError"))?;
                let check = || Self::check_state(app, self.lock().closed);
                let got_sha = download_release(&url, &archive, &check)?;
                if got_sha.to_lowercase() != sha {
                    return rerr("Не совпала сумма SHA256; программа не установлена");
                }
                unpack_archive(&archive, &files, &check)?;
                let files_res = crate::maps::resolve(&files);
                let exe = crate::maps::resolve(&files.join(&executable));
                if !exe.starts_with(&files_res) || !exe.is_file() {
                    return rerr("В архиве нет заявленного исполняемого файла");
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Ok(md) = std::fs::metadata(&exe) {
                        let mut p = md.permissions();
                        p.set_mode(p.mode() | 0o100);
                        let _ = std::fs::set_permissions(&exe, p);
                    }
                }
                let destination = self.root.join(&ident).join(&version);
                let mut g = self.lock();
                Self::check_state(app, g.closed)?;
                if destination.exists() {
                    return rerr(
                        "Эта версия уже установлена; замена файлов работающей программы запрещена",
                    );
                }
                if let Some(parent) = destination.parent() {
                    std::fs::create_dir_all(parent).map_err(|_| RadioErr::Other("OSError"))?;
                }
                std::fs::rename(&files, &destination).map_err(|_| RadioErr::Other("OSError"))?;
                g.installs
                    .insert(ident.clone(), json!({"state": "done", "error": ""}));
                Ok(())
            })();
            cleanup();
            inner
        })();
        match res {
            Ok(()) => app.audit("radio_install_done", "", &ident, "super_admin"),
            Err(e) => {
                let msg = match &e {
                    RadioErr::Radio(m) => m.clone(),
                    _ => "Не удалось установить релиз".into(),
                };
                self.lock()
                    .installs
                    .insert(ident.clone(), json!({"state": "error", "error": msg}));
                app.audit("radio_install_error", "", &ident, "super_admin");
            }
        }
    }

    pub fn start_rx(
        self: &Arc<Self>,
        app: &App,
        owner: &str,
        program: &str,
        receiver_id: &str,
        value: Option<&Value>,
        bind: &str,
    ) -> RRes<Value> {
        if !matches!(
            program,
            "rtl_power" | "rtl_433" | "rtl_tcp" | "readsb" | "ais-catcher"
        ) {
            return rerr("Выберите программу приёма. Произвольные команды и передача в эфир запрещены");
        }
        let receiver = self.find_receiver(app, receiver_id)?;
        if receiver["source"].as_str() != Some("host") {
            return rerr(
                "Приёмник на узле: используйте его rtl_tcp в Tailscale во вкладке OpenWebRX+. Обзор rtl_power запускается на хосте",
            );
        }
        let serial = receiver["serial"].as_str().unwrap_or("");
        if receiver["family"].as_str() != Some("RTL-SDR") || serial.is_empty() {
            return rerr(
                "Для этой команды нужен RTL-SDR с однозначным серийным номером. Для других приёмников используйте OpenWebRX+",
            );
        }
        if matches!(program, "ais-catcher" | "readsb") {
            let sources = self.receivers(app);
            let host_count = sources["sources"]
                .as_array()
                .and_then(|arr| arr.iter().find(|s| s["source"].as_str() == Some("host")))
                .and_then(|s| s["receivers"].as_array())
                .map(Vec::len)
                .unwrap_or(0);
            if host_count != 1 {
                return rerr(
                    "Для самолётов и судов пока подключите к хосту один SDR: выбор нескольких устройств требует проверки драйвера",
                );
            }
        }
        let options = if program == "rtl_power" {
            Some(scan_range(value)?)
        } else {
            None
        };
        let exe = self.executable(app, program)?;
        let ident = crate::util::uuid_hex();
        let folder = self.runtime.join(&ident);
        let _b = crate::toolbox::vm::BUDGET_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut g = self.lock();
        Self::check_state(app, g.closed)?;
        let need = 256.0 + Self::reserved_mb_locked(&g) + Self::webapps_reserve();
        crate::toolbox::budget_ensure(app, need.ceil() as u64).map_err(RadioErr::Budget)?;
        if g.leases.contains_key(receiver_id) {
            return rerr("Приёмник занят другой программой. Сначала остановите её");
        }
        g.leases.insert(receiver_id.to_string(), ident.clone());
        let start_res = (|| -> RRes<Value> {
            std::fs::create_dir_all(&folder).map_err(|_| RadioErr::Other("OSError"))?;
            let argv: Vec<String> = match program {
                "rtl_power" => {
                    let o = options.as_ref().unwrap();
                    let interval = ((o.seconds as f64) / 120.0).ceil().max(1.0) as i64;
                    vec![
                        exe,
                        "-d".into(),
                        serial.into(),
                        "-f".into(),
                        format!("{}:{}:{}", o.start_hz, o.stop_hz, o.step_hz),
                        "-i".into(),
                        interval.to_string(),
                        "-e".into(),
                        format!("{}s", o.seconds),
                        "-".into(),
                    ]
                }
                "rtl_433" => vec![
                    exe,
                    "-d".into(),
                    format!(":{serial}"),
                    "-F".into(),
                    "json".into(),
                ],
                "rtl_tcp" => {
                    let (_, address, port) = endpoint(&format!("tcp://{bind}:1234"))?;
                    if address != "127.0.0.1" {
                        return rerr(
                            "Сервис хоста слушает только 127.0.0.1; узел настраивается в его Tailscale",
                        );
                    }
                    let listeners = crate::supervisor::listener_pids(port)
                        .map_err(RadioErr::App)?;
                    if !listeners.is_empty() {
                        return rerr("Порт 1234 уже занят; чужой процесс не используется");
                    }
                    vec![
                        exe,
                        "-d".into(),
                        serial.into(),
                        "-a".into(),
                        address,
                        "-p".into(),
                        port.to_string(),
                    ]
                }
                "readsb" => vec![
                    exe,
                    "--device-type".into(),
                    "rtlsdr".into(),
                    "--device".into(),
                    serial.into(),
                    "--write-json".into(),
                    folder.to_string_lossy().into_owned(),
                    "--write-json-every".into(),
                    "2".into(),
                ],
                _ => vec![exe, "-d".into(), serial.into(), "-o".into(), "5".into()],
            };
            let mut cmd = Command::new(&argv[0]);
            cmd.args(&argv[1..])
                .env_clear()
                .envs(crate::toolbox::clean_env_pub())
                .env_remove("PYTHONPATH")
                .env_remove("PYTHONHOME")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .current_dir(&folder);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let mut child = cmd.spawn().map_err(|_| RadioErr::Other("OSError"))?;
            let stdout = child.stdout.take();
            let pump_done = Arc::new(AtomicBool::new(stdout.is_none()));
            let limit_s = options
                .as_ref()
                .map(|o| (o.seconds + 10).min(600))
                .unwrap_or(600) as u64;
            let seq = g.next_seq;
            g.next_seq += 1;
            let rec = RadioRec {
                id: ident.clone(),
                owner: owner.to_string(),
                program: program.to_string(),
                receiver: receiver_id.to_string(),
                state: "ready".into(),
                error: String::new(),
                ram_mb: 256.0,
                options,
                child: Some(child),
                pump_done: pump_done.clone(),
                csv: vec![],
                csv_size: 0,
                events: VecDeque::with_capacity(500),
                ships: HashMap::new(),
                ships_order: VecDeque::new(),
                ais: Ais::default(),
                result: None,
                deadline: Instant::now() + Duration::from_secs(limit_s),
                seq,
            };
            let view = rec.view();
            g.records.insert(ident.clone(), rec);
            if let Some(mut out) = stdout {
                let me = self.clone();
                let jid = ident.clone();
                let done = pump_done;
                let _ = std::thread::Builder::new()
                    .name("radio-pump".into())
                    .spawn(move || {
                        let mut pending: Vec<u8> = vec![];
                        let mut buf = [0u8; 4096];
                        let mut failed = false;
                        loop {
                            match out.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    pending.extend_from_slice(&buf[..n]);
                                    if pending.len() > 32768 {
                                        failed = true;
                                        break;
                                    }
                                    while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                                        let line_bytes: Vec<u8> =
                                            pending.drain(..=pos).collect();
                                        let line = String::from_utf8_lossy(
                                            &line_bytes[..line_bytes.len() - 1],
                                        )
                                        .trim_end_matches('\r')
                                        .to_string();
                                        me.ingest(&jid, &line);
                                    }
                                }
                                Err(_) => {
                                    failed = true;
                                    break;
                                }
                            }
                        }
                        if !failed && !pending.is_empty() {
                            let line = String::from_utf8_lossy(&pending)
                                .trim_end_matches('\r')
                                .to_string();
                            me.ingest(&jid, &line);
                        }
                        if failed {
                            if let Some(rec) = me.lock().records.get_mut(&jid) {
                                rec.error = "Не удалось разобрать поток приёма".into();
                            }
                        }
                        done.store(true, Ordering::SeqCst);
                    });
            }
            Self::check_state(app, g.closed)?;
            app.audit("radio_start", "", program, "super_admin");
            Ok(view)
        })();
        if start_res.is_err() {
            if let Some(mut rec) = g.records.remove(&ident) {
                rec.stop_proc();
            }
            g.leases.remove(receiver_id);
        }
        start_res
    }

    pub fn ingest(&self, ident: &str, line: &str) {
        let mut g = self.lock();
        let Some(rec) = g.records.get_mut(ident) else {
            return;
        };
        if rec.state != "ready" {
            return;
        }
        match rec.program.as_str() {
            "rtl_power" if re_csv_date().is_match(line) => {
                rec.csv_size += line.len();
                if rec.csv_size > 16 * 1024 * 1024 {
                    rec.error = "Обзор больше 16 МБ".into();
                    return;
                }
                rec.csv.push(line.to_string());
            }
            "rtl_433" if line.trim_start().starts_with('{') => {
                if let Ok(ev) = event_433(line) {
                    if rec.events.len() >= 500 {
                        rec.events.pop_front();
                    }
                    rec.events.push_back(ev);
                }
            }
            "ais-catcher"
                if line.trim_start().starts_with('!') || line.trim_start().starts_with('{') =>
            {
                if let Ok(Some(f)) = rec.ais.parse(line) {
                    let name = f["properties"]["name"].as_str().unwrap_or("").to_string();
                    let existed = rec.ships.insert(name.clone(), (Instant::now(), f)).is_some();
                    if !existed {
                        rec.ships_order.push_back(name);
                        while rec.ships.len() > 2000 {
                            if let Some(oldest) = rec.ships_order.pop_front() {
                                rec.ships.remove(&oldest);
                            } else {
                                break;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn watch(&self, app: &App) {
        let halted = crate::exec::halted(app);
        let game = crate::toolbox::budget_settings(app)["mode"] == "game";
        let now = Instant::now();
        let mut audits: Vec<(&'static str, String)> = vec![];
        {
            let mut g = self.lock();
            let ids: Vec<String> = g.records.keys().cloned().collect();
            for id in ids {
                let mut release_rx = None;
                if let Some(rec) = g.records.get_mut(&id) {
                    if rec.state != "ready" {
                        continue;
                    }
                    let exit = rec
                        .child
                        .as_mut()
                        .and_then(|c| c.try_wait().ok().flatten());
                    if halted || game || now > rec.deadline || !rec.error.is_empty() {
                        rec.stop_proc();
                        release_rx = Some(rec.receiver.clone());
                        audits.push(("radio_auto_stop", rec.program.clone()));
                    } else if let Some(st) = exit {
                        if rec.pump_done.load(Ordering::SeqCst) {
                            let code = st.code().unwrap_or(-1);
                            if rec.program == "rtl_power" && code == 0 {
                                let thr = rec
                                    .options
                                    .as_ref()
                                    .map(|o| o.threshold_db)
                                    .unwrap_or(8.0);
                                match parse_rtl_power(&rec.csv.join("\n"), thr) {
                                    Ok(v) => rec.result = Some(v),
                                    Err(RadioErr::Radio(m)) => rec.error = m,
                                    Err(_) => {
                                        rec.error = "Не удалось разобрать CSV обзора".into()
                                    }
                                }
                            } else if code != 0 {
                                rec.error = "Программа приёма завершилась с ошибкой; проверьте драйвер и приёмник".into();
                            }
                            rec.stop_proc();
                            rec.state = if rec.error.is_empty() {
                                "done".into()
                            } else {
                                "error".into()
                            };
                            rec.csv.clear();
                            release_rx = Some(rec.receiver.clone());
                            audits.push(("radio_finished", rec.program.clone()));
                        }
                    }
                }
                if let Some(rx) = release_rx {
                    g.leases.remove(&rx);
                }
            }
            // Ограниченная история: последние 24 завершённые записи
            let mut ended: Vec<(u64, String)> = g
                .records
                .values()
                .filter(|r| r.state != "ready")
                .map(|r| (r.seq, r.id.clone()))
                .collect();
            if ended.len() > 24 {
                ended.sort_by_key(|x| x.0);
                let drop_n = ended.len() - 24;
                for (_, id) in ended.into_iter().take(drop_n) {
                    g.records.remove(&id);
                }
            }
        }
        for (action, prog) in audits {
            app.audit(action, "", &prog, "super_admin");
        }
    }

    pub fn stop_all(&self, app: &App) {
        let mut stopped = vec![];
        {
            let mut g = self.lock();
            for rec in g.records.values_mut() {
                if rec.state == "ready" {
                    rec.stop_proc();
                    stopped.push(rec.program.clone());
                }
            }
            g.leases.clear();
            g.web_leases.clear();
        }
        for p in stopped {
            app.audit("radio_stop", "", &p, "super_admin");
        }
    }

    fn status_owner(&self, owner: &str) -> Value {
        let g = self.lock();
        let mut jobs: Vec<(u64, Value)> = g
            .records
            .values()
            .filter(|r| r.owner == owner)
            .map(|r| (r.seq, r.view()))
            .collect();
        jobs.sort_by_key(|x| x.0);
        json!({"jobs": jobs.into_iter().map(|x| x.1).collect::<Vec<_>>()})
    }

    fn stop_owner(&self, app: &App, owner: &str, ident: Option<&str>) -> RRes<Value> {
        let Some(ident) = ident else {
            return rerr("Обзор или поток не найден в вашей сессии");
        };
        let mut g = self.lock();
        let (view, rx, prog) = {
            let Some(rec) = g.records.get_mut(ident).filter(|r| r.owner == owner) else {
                return rerr("Обзор или поток не найден в вашей сессии");
            };
            rec.stop_proc();
            (rec.view(), rec.receiver.clone(), rec.program.clone())
        };
        if g.leases.get(&rx).map(String::as_str) == Some(ident) {
            g.leases.remove(&rx);
        }
        drop(g);
        app.audit("radio_stop", "", &prog, "super_admin");
        Ok(view)
    }

    fn traffic(&self, owner: &str, kind: &str) -> RRes<Value> {
        if !matches!(kind, "all" | "aircraft" | "ships") {
            return rerr("Выберите самолёты, суда или всё вместе");
        }
        let mut features = vec![];
        let g = self.lock();
        let now = Instant::now();
        for rec in g
            .records
            .values()
            .filter(|r| r.owner == owner && r.state == "ready")
        {
            if rec.program == "readsb" && kind != "ships" {
                let path = self.runtime.join(&rec.id).join("aircraft.json");
                if let Ok(md) = std::fs::metadata(&path) {
                    let fresh = md
                        .modified()
                        .ok()
                        .and_then(|t| SystemTime::now().duration_since(t).ok())
                        .is_some_and(|d| d < Duration::from_secs(15));
                    if md.len() <= 2 * 1024 * 1024 && fresh {
                        if let Ok(text) = std::fs::read_to_string(&path) {
                            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                                if let Ok(geo) = aircraft_geojson(&v, 15.0) {
                                    if let Some(arr) = geo["features"].as_array() {
                                        features.extend(arr.iter().cloned());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if rec.program == "ais-catcher" && kind != "aircraft" {
                for (stamp, f) in rec.ships.values() {
                    if now.duration_since(*stamp) < Duration::from_secs(30) {
                        features.push(f.clone());
                    }
                }
            }
        }
        features.truncate(2000);
        Ok(json!({"type": "FeatureCollection", "features": features}))
    }

    pub fn call(self: &Arc<Self>, app: &App, owner: &str, action: &str, body: &Value) -> RRes<Value> {
        match action {
            "receivers" => Ok(self.receivers(app)),
            "catalog" => Ok(self.programs(app)),
            "status" => Ok(self.status_owner(owner)),
            "scan" => {
                let rx = body.get("receiver").and_then(Value::as_str).unwrap_or("");
                let scan = self.start_rx(app, owner, "rtl_power", rx, body.get("range"), "127.0.0.1")?;
                Ok(json!({"scan": scan}))
            }
            "start" => {
                let prog = body.get("program").and_then(Value::as_str).unwrap_or("");
                let rx = body.get("receiver").and_then(Value::as_str).unwrap_or("");
                let job = self.start_rx(app, owner, prog, rx, None, "127.0.0.1")?;
                Ok(json!({"job": job}))
            }
            "stop" => {
                let job = self.stop_owner(app, owner, body.get("id").and_then(Value::as_str))?;
                Ok(json!({"job": job}))
            }
            "install" => {
                let prog = body.get("program").and_then(Value::as_str).unwrap_or("");
                let inst = self.install(app, prog)?;
                Ok(json!({"install": inst}))
            }
            "traffic" => {
                let kind = body.get("kind").cloned().unwrap_or(json!("all"));
                let kind = kind
                    .as_str()
                    .ok_or_else(|| RadioErr::Radio("Выберите самолёты, суда или всё вместе".into()))?;
                Ok(json!({"geojson": self.traffic(owner, kind)?}))
            }
            "events_433" => {
                let limit_v = body.get("limit").cloned().unwrap_or(json!(50));
                let limit = match limit_v
                    .as_i64()
                    .filter(|_| limit_v.is_i64() || limit_v.is_u64())
                {
                    Some(n) if (1..=500).contains(&n) => n as usize,
                    _ => return rerr("Число событий — от 1 до 500"),
                };
                let g = self.lock();
                let mut recs: Vec<&RadioRec> =
                    g.records.values().filter(|r| r.owner == owner).collect();
                recs.sort_by_key(|r| r.seq);
                let all: Vec<Value> = recs
                    .into_iter()
                    .flat_map(|r| r.events.iter().cloned())
                    .collect();
                let start = all.len().saturating_sub(limit);
                Ok(json!({"events": all[start..]}))
            }
            "active" | "match_radiopulse" => {
                let scan_id = body.get("scan_id").and_then(Value::as_str);
                let result = {
                    let g = self.lock();
                    let Some(rec) = scan_id
                        .and_then(|id| g.records.get(id))
                        .filter(|r| r.owner == owner)
                    else {
                        return rerr("Обзор или поток не найден в вашей сессии");
                    };
                    match &rec.result {
                        Some(v) => v.clone(),
                        None => {
                            let msg = if rec.error.is_empty() {
                                "Обзор ещё не завершён или был остановлен".into()
                            } else {
                                rec.error.clone()
                            };
                            return rerr(msg);
                        }
                    }
                };
                if action == "active" {
                    return Ok(result);
                }
                let records = radiopulse_records(None);
                let active = result["active"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                let mut out = match_radiopulse(active, &records)?;
                out["records"] = json!(records.len());
                if records.is_empty() {
                    out["note"] = json!(
                        "В локальных отчётах РадиоПульса нет записей LTE/GSM/UMTS; зашифрованный архив не открывается"
                    );
                }
                Ok(out)
            }
            _ => rerr("Неизвестное действие радио"),
        }
    }
}

// ---- OpenWebRX+ в мастерской (hub_radio.py `OpenWebRXSupervisor`, 31_toolbox.py `_radio_openwebrx`) --------------

static OPENWEBRX_READY: AtomicBool = AtomicBool::new(false);

pub fn openwebrx_rec_ready() -> bool {
    OPENWEBRX_READY.load(Ordering::SeqCst)
}

pub fn openwebrx_stop_all() {
    OPENWEBRX_READY.store(false, Ordering::SeqCst);
}

/// `OpenWebRXSupervisor.status('openwebrx')`.
pub fn openwebrx_sup_status(app: &App) -> Value {
    let fallback = || json!({"id": "openwebrx", "state": "stopped", "installed": false});
    let Ok(w) = workshop::get(app) else {
        return fallback();
    };
    if !w.owned(app).unwrap_or(false) {
        return fallback();
    }
    let Ok(result) = w.rpc(
        app,
        "tools/call",
        json!({"name": "radio_status", "arguments": {}}),
    ) else {
        return fallback();
    };
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str);
    let Some(mut data) = text
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|v| v.as_object().cloned())
    else {
        return fallback();
    };
    let state = if crate::util::truthy(data.get("running")) {
        "ready"
    } else {
        "stopped"
    };
    data.insert("id".into(), json!("openwebrx"));
    data.insert("state".into(), json!(state));
    Value::Object(data)
}

/// Действия менеджера веб-приложений для `openwebrx`; другие записи — None.
pub fn sup_call(app: &App, op: &str, ident: &str) -> Option<SR<Value>> {
    if ident != "openwebrx" {
        return None;
    }
    Some(match op {
        "status" => Ok(openwebrx_sup_status(app)),
        "start" => Err(SupErr(
            "Откройте приёмник кнопкой «OpenWebRX+» во вкладке «Радио» и выберите источник".into(),
            false,
            "RadioError",
        )),
        "install" => Err(SupErr(
            "Используйте кнопку «Установить радио в Мастерской»".into(),
            false,
            "RadioError",
        )),
        "stop" => {
            if !crate::exec::halted(app) {
                if let Ok(w) = workshop::get(app) {
                    if w.owned(app).unwrap_or(false) {
                        if let Err(e) = w.call(app, "radio_stop", json!({})) {
                            return Some(Err(workshop::sup_err(e)));
                        }
                    }
                }
            }
            OPENWEBRX_READY.store(false, Ordering::SeqCst);
            Ok(json!({"id": "openwebrx", "state": "stopped"}))
        }
        _ => Err(SupErr::from("Неизвестное действие")),
    })
}

/// Аренда шлюза для `openwebrx` (`OpenWebRXSupervisor.lease`). Отказ — ValueError (код 400).
pub fn sup_lease(sup: &Arc<Supervisor>, app: &App, ident: &str) -> Option<SR<Lease>> {
    if ident != "openwebrx" {
        return None;
    }
    let res = (|| -> SR<Lease> {
        if openwebrx_sup_status(app)["state"] != "ready" {
            return Err(SupErr(
                "OpenWebRX+ не готов. Откройте его во вкладке «Радио»".into(),
                true,
                "RadioError",
            ));
        }
        let lease_err = |e| {
            let e = workshop::sup_err(e);
            SupErr(e.0, true, e.2)
        };
        let w = workshop::get(app).map_err(lease_err)?;
        let mut row = sup.entry(app, ident).map_err(|e| SupErr(e, true, "AppError"))?;
        w.acquire(app).map_err(lease_err)?;
        // Шлюз передаёт ключ гостевого сервера как `Authorization: token …`, не из браузера.
        row["install"] = json!("jupyter-venv");
        if w.row.get("mcp_port").and_then(Value::as_u64).is_some_and(|p| p > 0) {
            row["port"] = w.row["mcp_port"].clone();
        }
        let token = w.token(app);
        OPENWEBRX_READY.store(true, Ordering::SeqCst);
        Ok(Lease::external(sup.clone(), ident, token, row))
    })();
    Some(res)
}

/// `_radio_openwebrx(action, body, owner)`.
pub fn openwebrx_action(app: &App, action: &str, body: &Value, owner: &str) -> RRes<Value> {
    if action == "openwebrx_status" {
        return Ok(json!({"app": openwebrx_sup_status(app)}));
    }
    let w = workshop::get(app)?;
    if action == "openwebrx_stop" {
        if !crate::exec::halted(app) {
            w.call(app, "radio_stop", json!({}))?;
        }
        OPENWEBRX_READY.store(false, Ordering::SeqCst);
        if let Some(radio) = existing() {
            let ident = radio.lock().web_leases.remove(owner);
            if let Some(id) = ident {
                radio.stop_owner(app, owner, Some(&id))?;
            }
        }
        return Ok(json!({"app": {"state": "stopped"}}));
    }
    if action == "openwebrx_install" {
        w.call(app, "radio_install", json!({}))?;
        return Ok(json!({"app": {"state": "installing"}}));
    }
    let radio = manager(app);
    {
        let mut g = radio.lock();
        let keys: Vec<(String, String)> = g
            .web_leases
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (other, ident) in keys {
            let live = g
                .records
                .get(&ident)
                .is_some_and(|r| r.state == "ready");
            if !live {
                g.web_leases.remove(&other);
            } else if other != owner {
                return rerr("Веб-приёмник занят другой сессией. Дождитесь её окончания");
            }
        }
    }
    let rx_id = body.get("receiver").and_then(Value::as_str).unwrap_or("");
    let receiver = radio.find_receiver(app, rx_id)?;
    if receiver["family"].as_str() == Some("HackRF") {
        return rerr(
            "HackRF через общий SoapyRemote может передавать в эфир. В этом этапе такой сервер не используется",
        );
    }
    let receiver_id = receiver["id"].as_str().unwrap_or("").to_string();
    let mut created = false;
    let (lease, address) = if receiver["source"].as_str() == Some("host") {
        let existing_lease = {
            let g = radio.lock();
            if let Some(lid) = g.leases.get(&receiver_id) {
                let Some(rec) = g.records.get(lid).filter(|r| r.owner == owner) else {
                    return rerr("Обзор или поток не найден в вашей сессии");
                };
                if rec.program != "rtl_tcp" {
                    return rerr("Приёмник занят. Остановите другую программу");
                }
                Some(lid.clone())
            } else {
                None
            }
        };
        let lease = match existing_lease {
            Some(l) => l,
            None => {
                let rec = radio.start_rx(app, owner, "rtl_tcp", &receiver_id, None, "127.0.0.1")?;
                created = true;
                rec["id"].as_str().unwrap_or("").to_string()
            }
        };
        (lease, "tcp://127.0.0.1:1234".to_string())
    } else {
        let addr_raw = body.get("endpoint").and_then(Value::as_str).unwrap_or("");
        let (scheme, host, port) = endpoint(addr_raw)?;
        if scheme != "tcp" {
            return rerr(
                "Сейчас подключается приёмный rtl_tcp; общий сервер SoapyRemote не гарантирует запрет передачи",
            );
        }
        if port != 1234 {
            return rerr(
                "В Мастерскую разрешён только порт rtl_tcp 1234; произвольные службы узла недоступны",
            );
        }
        if receiver["family"].as_str() != Some("RTL-SDR") {
            return rerr(
                "Поток rtl_tcp предназначен для RTL-SDR. Этот тип приёмника пока доступен только в обнаружении",
            );
        }
        let src = receiver["source"].as_str().unwrap_or("");
        let node_key = src.strip_prefix("node:").unwrap_or("");
        let expected_host = {
            let c = app.cfg();
            let tel = c
                .nodes
                .get(node_key)
                .map(|cfg| crate::nodes::resolve_telemetry(cfg, &c.settings))
                .unwrap_or(json!({}));
            url_hostname(crate::util::str_or_empty(tel.get("url")).as_str())
        };
        if expected_host.as_deref() != Some(host.as_str()) {
            return rerr("Адрес потока должен совпадать с адресом выбранного узла в Tailscale");
        }
        let mut g = radio.lock();
        let lease = if let Some(lid) = g.leases.get(&receiver_id).cloned() {
            if !g.records.get(&lid).is_some_and(|r| r.owner == owner) {
                return rerr("Обзор или поток не найден в вашей сессии");
            }
            lid
        } else {
            if crate::exec::halted(app) || g.closed {
                return rerr("Радио остановлено выключателем безопасности");
            }
            let lid = crate::util::uuid_hex();
            g.leases.insert(receiver_id.clone(), lid.clone());
            let seq = g.next_seq;
            g.next_seq += 1;
            g.records.insert(
                lid.clone(),
                RadioRec {
                    id: lid.clone(),
                    owner: owner.to_string(),
                    program: "rtl_tcp".into(),
                    receiver: receiver_id.clone(),
                    state: "ready".into(),
                    error: String::new(),
                    ram_mb: 1.0,
                    options: None,
                    child: None,
                    pump_done: Arc::new(AtomicBool::new(true)),
                    csv: vec![],
                    csv_size: 0,
                    events: VecDeque::new(),
                    ships: HashMap::new(),
                    ships_order: VecDeque::new(),
                    ais: Ais::default(),
                    result: None,
                    deadline: Instant::now() + Duration::from_secs(600),
                    seq,
                },
            );
            created = true;
            lid
        };
        (lease, addr_raw.to_string())
    };
    if let Err(e) = w.call(app, "radio_start", json!({"endpoint": address})) {
        if created {
            let _ = radio.stop_owner(app, owner, Some(&lease));
        }
        return Err(e.into());
    }
    let old = radio
        .lock()
        .web_leases
        .insert(owner.to_string(), lease.clone());
    if let Some(old_id) = old.filter(|id| id != &lease) {
        let _ = radio.stop_owner(app, owner, Some(&old_id));
    }
    Ok(json!({"app": openwebrx_sup_status(app)}))
}

fn url_hostname(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?;
    if let Some(after) = hostport.strip_prefix('[') {
        after.split_once(']').map(|(h, _)| h.to_ascii_lowercase())
    } else {
        Some(
            hostport
                .split(':')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase(),
        )
        .filter(|h| !h.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSV: &str = "2026-12-01, 12:00:00, 88000000, 89000000, 100000, 20, -80,-81,-80,-50,-45,-81,-80,-80,-80,-80\n";

    fn nmea_position(lon: f64, lat: f64) -> (String, (String, String)) {
        let mut bits = [0u8; 168];
        let mut put = |start: usize, width: usize, value: i64| {
            let mask = (1u64 << width) - 1;
            let v = (value as u64) & mask;
            for i in 0..width {
                bits[start + i] = ((v >> (width - 1 - i)) & 1) as u8;
            }
        };
        put(0, 6, 1);
        put(8, 30, 123_456_789);
        put(61, 28, (lon * 600_000.0).round() as i64);
        put(89, 27, (lat * 600_000.0).round() as i64);
        let mut encoded = String::new();
        for i in (0..168).step_by(6) {
            let mut n = 0u8;
            for j in 0..6 {
                n = (n << 1) | bits[i + j];
            }
            let c = n + 48 + if n >= 40 { 8 } else { 0 };
            encoded.push(c as char);
        }
        let sentence = |data: &str, total: usize, index: usize, seq: &str| {
            let val = format!("!AIVDM,{total},{index},{seq},A,{data},0");
            let csum = val.as_bytes()[1..].iter().fold(0u8, |a, &b| a ^ b);
            format!("{val}*{csum:02X}")
        };
        (
            sentence(&encoded, 1, 1, ""),
            (
                sentence(&encoded[..14], 2, 1, "1"),
                sentence(&encoded[14..], 2, 2, "1"),
            ),
        )
    }

    #[test]
    fn csv_spectrum_waterfall_and_limits() {
        let second = CSV.replace("12:00:00", "12:00:01").replace("-45", "-48");
        let res = parse_rtl_power(&format!("{CSV}{second}"), 8.0).unwrap();
        assert_eq!(res["waterfall"].as_array().unwrap().len(), 2);
        assert_eq!(res["frequencies_hz"].as_array().unwrap().len(), 10);
        assert_eq!(
            res["active"],
            json!([{"hz": 88_450_000.0, "db": -45.0, "above_noise_db": 35.0}])
        );
        assert_eq!(res["noise_db"], json!(-80.0));
        // Два частотных сегмента одного прохода собираются в одну строку водопада
        let seg2 = CSV
            .replace("88000000", "90000000")
            .replace("89000000", "91000000");
        let merged = parse_rtl_power(&format!("{CSV}{seg2}"), 8.0).unwrap();
        assert_eq!(merged["waterfall"].as_array().unwrap().len(), 1);
        for bad in [
            "",
            "bad,csv",
            &CSV.replace("-45", "nan"),
            &CSV.replace("100000, 20", "0, 20"),
        ] {
            assert!(parse_rtl_power(bad, 8.0).is_err(), "{bad}");
        }
        let base = json!({"start_hz": 88_000_000, "stop_hz": 89_000_000, "step_hz": 100_000, "seconds": 1});
        assert!(scan_range(Some(&base)).is_ok());
        for bad in [
            json!({"start_hz": 88_000_000, "stop_hz": 89_000_000, "step_hz": 100_000, "seconds": 601}),
            json!({"start_hz": 88_000_000, "stop_hz": 89_000_000, "step_hz": 0, "seconds": 1}),
            json!({"start_hz": 88_000_000, "stop_hz": 80_000_000, "step_hz": 100_000, "seconds": 1}),
            json!({"start_hz": 88_000_000, "stop_hz": 89_000_000, "step_hz": 100_000, "seconds": true}),
            json!({"start_hz": 88_000_000, "stop_hz": 89_000_000, "step_hz": 100_000, "seconds": 1, "shell": "x"}),
        ] {
            assert!(scan_range(Some(&bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn sensor_433_aircraft_and_ais_multipart() {
        let ev = event_433(r#"{"model":"Погода","temperature_C":5,"nested":{"x":1}}"#).unwrap();
        assert_eq!(ev["temperature_C"], 5);
        assert!(ev.get("nested").is_none());
        assert!(event_433("{broken").is_err());
        assert!(event_433(r#"{"temperature_C":1}"#).is_err());

        let aircraft = json!({"aircraft": [
            {"flight": "Тест", "hex": "abc", "lat": 50, "lon": 30, "seen_pos": 2},
            {"lat": 50, "lon": 30, "seen_pos": 60},
            {"lat": 91, "lon": 30, "seen_pos": 1},
        ]});
        let geo = aircraft_geojson(&aircraft, 15.0).unwrap();
        assert_eq!(geo["features"].as_array().unwrap().len(), 1);
        assert_eq!(geo["features"][0]["properties"]["name"], "Тест");

        let (line, (p1, p2)) = nmea_position(-10.25, 50.4);
        let mut ais = Ais::default();
        let f = ais.parse(&line).unwrap().unwrap();
        let coords = f["geometry"]["coordinates"].as_array().unwrap();
        assert!((coords[0].as_f64().unwrap() - (-10.25)).abs() < 1e-4);
        assert!((coords[1].as_f64().unwrap() - 50.4).abs() < 1e-4);
        assert!(ais.parse(&p1).unwrap().is_none());
        let mf = ais.parse(&p2).unwrap().unwrap();
        assert_eq!(mf["properties"]["name"], "123456789");
        let bad_csum = format!("{}FF", &line[..line.len() - 2]);
        assert!(ais.parse(&bad_csum).is_err());
    }

    #[test]
    fn radiopulse_privacy_and_endpoints() {
        let dir = tempfile::tempdir().unwrap();
        let reports = dir.path().join("reports");
        std::fs::create_dir(&reports).unwrap();
        std::fs::write(
            reports.join("sample.txt"),
            "LTE 800 MHz координаты 50.123456 30.654321\nGSM источник секрет\nUMTS 2150 МГц\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("archive.db"), "не читать").unwrap();
        let recs = radiopulse_records(Some(dir.path()));
        assert_eq!(
            recs,
            vec![
                json!({"radio_type": "LTE", "frequency_hz": 800e6}),
                json!({"radio_type": "GSM"}),
                json!({"radio_type": "UMTS", "frequency_hz": 2150e6}),
            ]
        );
        let res = match_radiopulse(
            &[json!({"hz": 800e6}), json!({"hz": 950e6}), json!({"hz": 2150e6})],
            &recs,
        )
        .unwrap();
        assert_eq!(res["matches"].as_array().unwrap().len(), 3);
        let raw = res.to_string();
        for secret in ["50.123456", "30.654321", "координаты", "секрет"] {
            assert!(!raw.contains(secret));
        }

        assert!(endpoint("tcp://127.0.0.1:1234").is_ok());
        assert!(endpoint("tcp://100.65.1.1:1234").is_ok());
        for bad in [
            "tcp://8.8.8.8:1234",
            "tcp://localhost:1234",
            "tcp://100.65.1.1:1234/path",
            "tcp://a@100.65.1.1:1234",
            "http://127.0.0.1:1234",
            "tcp://192.168.1.2:1234",
        ] {
            assert!(endpoint(bad).is_err(), "{bad}");
        }
    }

    /// Простой ZIP (stored) для тестов распаковки, без зависимости от других модулей.
    fn make_zip(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut out = vec![];
        let mut cd = vec![];
        for &(name, data, ext_attr) in entries {
            let nb = name.as_bytes();
            let loff = out.len() as u32;
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend(20u16.to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(0u32.to_le_bytes());
            out.extend(0u32.to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((nb.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(nb);
            out.extend(data);

            cd.extend(0x0201_4b50u32.to_le_bytes());
            cd.extend(0x031eu16.to_le_bytes());
            cd.extend(20u16.to_le_bytes());
            cd.extend(0u16.to_le_bytes());
            cd.extend(0u16.to_le_bytes());
            cd.extend(0u32.to_le_bytes());
            cd.extend(0u32.to_le_bytes());
            cd.extend((data.len() as u32).to_le_bytes());
            cd.extend((data.len() as u32).to_le_bytes());
            cd.extend((nb.len() as u16).to_le_bytes());
            cd.extend(0u16.to_le_bytes());
            cd.extend(0u16.to_le_bytes());
            cd.extend(0u16.to_le_bytes());
            cd.extend(0u16.to_le_bytes());
            cd.extend(ext_attr.to_le_bytes());
            cd.extend(loff.to_le_bytes());
            cd.extend(nb);
        }
        let cd_off = out.len() as u32;
        out.extend(&cd);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((cd.len() as u32).to_le_bytes());
        out.extend(cd_off.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    /// Простой TAR для тестов распаковки.
    fn make_tar(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut out = vec![];
        for &(name, typeflag, data) in entries {
            let mut h = [0u8; 512];
            let nb = name.as_bytes();
            h[..nb.len()].copy_from_slice(nb);
            let sz = format!("{:011o}\0", data.len());
            h[124..136].copy_from_slice(sz.as_bytes());
            h[148..156].fill(b' ');
            h[156] = typeflag;
            h[257..263].copy_from_slice(b"ustar\0");
            let csum: u32 = h.iter().map(|&b| u32::from(b)).sum();
            let cs = format!("{csum:06o}\0 ");
            h[148..156].copy_from_slice(cs.as_bytes());
            out.extend(h);
            out.extend(data);
            let pad = (512 - (data.len() % 512)) % 512;
            out.extend(std::iter::repeat_n(0u8, pad));
        }
        out.extend([0u8; 1024]);
        out
    }

    #[test]
    fn unpack_rejects_traversal_symlinks_and_extracts_valid() {
        let dir = tempfile::tempdir().unwrap();
        let bad_zip = dir.path().join("bad.zip");
        std::fs::write(&bad_zip, make_zip(&[("../escape.exe", b"x", 0)])).unwrap();
        let dest = dir.path().join("unpack");
        std::fs::create_dir(&dest).unwrap();
        assert!(unpack_archive(&bad_zip, &dest, &|| Ok(())).is_err());
        assert!(!dir.path().join("escape.exe").exists());

        // Ссылки в ZIP запрещены
        let link_zip = dir.path().join("link.zip");
        std::fs::write(&link_zip, make_zip(&[("sym", b"/etc/passwd", 0o120777 << 16)])).unwrap();
        let dest_link = dir.path().join("unpack_link");
        std::fs::create_dir(&dest_link).unwrap();
        assert!(unpack_archive(&link_zip, &dest_link, &|| Ok(())).is_err());

        // Корректный ZIP
        let ok_zip = dir.path().join("ok.zip");
        std::fs::write(
            &ok_zip,
            make_zip(&[("bin/receiver.exe", b"fake receiver", 0)]),
        )
        .unwrap();
        let dest2 = dir.path().join("unpack2");
        std::fs::create_dir(&dest2).unwrap();
        unpack_archive(&ok_zip, &dest2, &|| Ok(())).unwrap();
        assert_eq!(
            std::fs::read(dest2.join("bin/receiver.exe")).unwrap(),
            b"fake receiver"
        );

        // TAR: ссылки запрещены, обычный файл распаковывается
        let link_tar = dir.path().join("link.tar");
        std::fs::write(&link_tar, make_tar(&[("sym", b'2', b"")])).unwrap();
        let dest_tl = dir.path().join("unpack_tl");
        std::fs::create_dir(&dest_tl).unwrap();
        assert!(unpack_archive(&link_tar, &dest_tl, &|| Ok(())).is_err());

        let ok_tar = dir.path().join("ok.tar");
        std::fs::write(&ok_tar, make_tar(&[("bin/rx", b'0', b"tar payload")])).unwrap();
        let dest_t = dir.path().join("unpack_t");
        std::fs::create_dir(&dest_t).unwrap();
        unpack_archive(&ok_tar, &dest_t, &|| Ok(())).unwrap();
        assert_eq!(
            std::fs::read(dest_t.join("bin/rx")).unwrap(),
            b"tar payload"
        );

        // Проверка URL релиза и перенаправлений
        assert!(validate_release_url(
            "https://github.com/merbanan/rtl_433/releases/download/25.12/rtl.zip",
            "merbanan/rtl_433"
        )
        .is_ok());
        assert!(validate_release_url(
            "https://evil.example/merbanan/rtl_433/releases/download/1/a.zip",
            "merbanan/rtl_433"
        )
        .is_err());
        assert!(validate_release_url(
            "https://github.com/other/repo/releases/download/1/a.zip",
            "merbanan/rtl_433"
        )
        .is_err());
        assert!(validate_redirect_url("https://release-assets.githubusercontent.com/a/b").is_ok());
        assert!(validate_redirect_url("https://evil.invalid/a").is_err());
        assert!(validate_redirect_url("http://github.com/a").is_err());
    }

    #[test]
    fn radio_ingest_events_ships_and_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let radio = Radio {
            runtime: dir.path().join("rt"),
            root: dir.path().join("root"),
            st: Mutex::new(RadioState::default()),
        };
        let insert = |id: &str, owner: &str, program: &str, rx: &str| {
            let mut g = radio.lock();
            let seq = g.next_seq;
            g.next_seq += 1;
            g.records.insert(
                id.into(),
                RadioRec {
                    id: id.into(),
                    owner: owner.into(),
                    program: program.into(),
                    receiver: rx.into(),
                    state: "ready".into(),
                    error: String::new(),
                    ram_mb: 256.0,
                    options: None,
                    child: None,
                    pump_done: Arc::new(AtomicBool::new(true)),
                    csv: vec![],
                    csv_size: 0,
                    events: VecDeque::new(),
                    ships: HashMap::new(),
                    ships_order: VecDeque::new(),
                    ais: Ais::default(),
                    result: None,
                    deadline: Instant::now() + Duration::from_secs(60),
                    seq,
                },
            );
        };
        insert("j433", "one", "rtl_433", "host:r1");
        for n in 0..6 {
            radio.ingest(
                "j433",
                &json!({"model": "Погода", "temperature_C": n, "nested": {"x": 1}}).to_string(),
            );
        }
        radio.ingest("j433", "{broken");
        {
            let g = radio.lock();
            let evs = &g.records["j433"].events;
            assert_eq!(evs.len(), 6);
            assert!(evs[0].get("nested").is_none());
        }

        // readsb + ais-catcher трафик изолирован по владельцу
        insert("jair", "one", "readsb", "host:r2");
        let air_dir = dir.path().join("rt").join("jair");
        std::fs::create_dir_all(&air_dir).unwrap();
        std::fs::write(
            air_dir.join("aircraft.json"),
            json!({"aircraft": [{"flight": "Тест", "lat": 50, "lon": 30, "seen_pos": 2}]}).to_string(),
        )
        .unwrap();
        assert_eq!(
            radio.traffic("one", "all").unwrap()["features"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            radio.traffic("two", "all").unwrap()["features"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        insert("jship", "one", "ais-catcher", "host:r3");
        let (nmea, _) = nmea_position(-10.25, 50.4);
        radio.ingest("jship", &nmea);
        assert_eq!(
            radio.traffic("one", "all").unwrap()["features"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            radio.traffic("one", "ships").unwrap()["features"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            radio.traffic("one", "aircraft").unwrap()["features"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        // Истечение возраста судна (30 с)
        {
            let mut g = radio.lock();
            let ship = g.records.get_mut("jship").unwrap();
            let entry = ship.ships.get_mut("123456789").unwrap();
            entry.0 = Instant::now() - Duration::from_secs(31);
        }
        assert_eq!(
            radio.traffic("one", "ships").unwrap()["features"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        // Учёт резерва памяти
        assert_eq!(radio.reserved_mb(), 768.0);
    }

    #[test]
    fn curated_catalog_sums_and_ais_extended() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../registry/radio");
        let mut by_id: HashMap<String, Value> = HashMap::new();
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "json") {
                let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
                by_id.insert(v["id"].as_str().unwrap().to_string(), v);
            }
        }
        assert_eq!(by_id.len(), 6);
        for id in ["rtl_433", "ais-catcher", "rtl_tcp", "rtl_power"] {
            let row = &by_id[id];
            let rel = &row["release"];
            let sha = rel["sha256"].as_str().unwrap();
            let url = rel["url"].as_str().unwrap();
            let repo = row["repository"].as_str().unwrap();
            assert!(re_sha256().is_match(sha), "{id}");
            assert!(validate_release_url(url, repo).is_ok(), "{id}");
            assert!(rel["executable"].as_str().unwrap().ends_with(".exe"), "{id}");
        }
        for id in ["readsb", "soapyremote"] {
            assert_eq!(by_id[id]["release"]["sha256"].as_str().unwrap(), "");
        }
        // JSON-формат AIS и сжатый tar.gz
        let mut ais = Ais::default();
        let ship = ais
            .parse(r#"{"lon": 30.5, "lat": 50.4, "mmsi": 999888777}"#)
            .unwrap()
            .unwrap();
        assert_eq!(ship["properties"]["kind"], "ship");
        assert_eq!(ship["properties"]["name"], "999888777");
        assert!(ais.parse(r#"{"lon": 999, "lat": 50}"#).is_err());

        let td = tempfile::tempdir().unwrap();
        let tar_bytes = make_tar(&[("sub/tool.exe", b'0', b"gz-payload")]);
        let gz_path = td.path().join("rel.tar.gz");
        {
            let f = File::create(&gz_path).unwrap();
            let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
            enc.write_all(&tar_bytes).unwrap();
            enc.finish().unwrap();
        }
        let out = td.path().join("out");
        std::fs::create_dir(&out).unwrap();
        unpack_archive(&gz_path, &out, &|| Ok(())).unwrap();
        assert_eq!(std::fs::read(out.join("sub/tool.exe")).unwrap(), b"gz-payload");
    }
}
