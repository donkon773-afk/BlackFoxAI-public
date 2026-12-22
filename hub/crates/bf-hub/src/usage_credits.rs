//! Учёт и журналы вкладки «Терминал»: счётчик моделей (usage_stats.py, `/api/usage*`), кредиты поставщиков
//! (credits.py, `/api/credits*`), лента запросов (request_feed.py, `/api/requests`), лента «Логи» (`/api/logs*`)
//! и логи хаба (`/api/hublog`, hub_parts/22_terminal.py `hublog_read`).
//!
//! Лимиты подписок Claude Code и Codex — `credits_cli.rs`. Запись расходов и баланс DeepSeek от самого
//! поставщика — в accounting.rs (общий учёт всех путей вызова моделей).

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use chrono::{Datelike, Duration as CDur, Local, NaiveDateTime};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use crate::api::Ctx;
use crate::app::App;
use crate::http::Resp;
use crate::util::truthy;

fn local_now() -> NaiveDateTime {
    Local::now().naive_local()
}

fn iso(t: &NaiveDateTime) -> String {
    t.format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn who_name(c: &Ctx<'_>) -> String {
    let n = c
        .client
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if n.is_empty() {
        c.ip().to_string()
    } else {
        n
    }
}

fn role_or_admin(c: &Ctx<'_>) -> String {
    if c.role.is_empty() {
        "admin".into()
    } else {
        c.role.clone()
    }
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ---- учёт использования моделей (usage_stats.UsageStats) ---------------------------------------------------------

const HOURLY_DAYS: i64 = 8;
const FLUSH_S: u64 = 10;
const SNAPSHOTS_MAX: usize = 100;
pub const PERIODS: [&str; 5] = ["day", "week", "month", "year", "all"];
const F: [&str; 5] = ["calls", "ok", "tokens_in", "tokens_out", "est"];

type Row = [i64; 5];
/// Порядок вставки, как у dict Python: он виден в `/api/usage` (`all_time`) и в usage.json.
type Bucket = IndexMap<String, IndexMap<String, Row>>;

#[derive(Default)]
struct Usage {
    path: PathBuf,
    hours: IndexMap<String, Bucket>,
    days: IndexMap<String, Bucket>,
    total: IndexMap<String, Row>,
    names: IndexMap<String, (String, String)>,
    snapshots: Vec<Value>,
    dirty: bool,
    timer: bool,
    writable: bool,
}

fn add_row(dst: &mut Row, src: &Row) {
    for i in 0..5 {
        dst[i] += src[i];
    }
}

fn as_dict(r: &Row) -> Value {
    let mut m = Map::new();
    for (i, k) in F.iter().enumerate() {
        m.insert((*k).into(), json!(r[i]));
    }
    Value::Object(m)
}

fn parse_row(v: &Value) -> Option<Row> {
    let a = v.as_array().filter(|a| a.len() == 5)?;
    let mut r = [0; 5];
    for (i, x) in a.iter().enumerate() {
        r[i] = x
            .as_i64()
            .filter(|n| *n >= 0 && x.is_i64() || x.is_u64())
            .unwrap_or(0);
    }
    Some(r)
}

/// `state_files.read_json(path, dict)` -> (данные, можно ли писать).
fn read_json_dict(path: &Path) -> (Option<Map<String, Value>>, bool) {
    let raw = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (None, true),
        Err(_) => return (None, crate::security::quarantine(path)),
    };
    let raw = raw.strip_prefix(b"\xef\xbb\xbf".as_slice()).unwrap_or(&raw);
    match serde_json::from_slice::<Value>(raw) {
        Ok(Value::Object(m)) => (Some(m), true),
        _ => (None, crate::security::quarantine(path)),
    }
}

impl Usage {
    fn load(path: PathBuf) -> Usage {
        let mut u = Usage {
            path,
            writable: true,
            ..Default::default()
        };
        let (raw, ok) = read_json_dict(&u.path);
        u.writable = ok;
        let Some(raw) = raw else {
            return u;
        };
        for (name, dst) in [("hours", &mut u.hours), ("days", &mut u.days)] {
            let Some(Value::Object(src)) = raw.get(name) else {
                continue;
            };
            for (key, bucket) in src {
                let Value::Object(bucket) = bucket else {
                    continue;
                };
                for (nid, models) in bucket {
                    let Value::Object(models) = models else {
                        continue;
                    };
                    for (model, row) in models {
                        if let Some(r) = parse_row(row) {
                            dst.entry(key.clone())
                                .or_default()
                                .entry(nid.clone())
                                .or_default()
                                .insert(model.clone(), r);
                        }
                    }
                }
            }
        }
        if let Some(Value::Object(t)) = raw.get("total") {
            for (nid, row) in t {
                if let Some(r) = parse_row(row) {
                    u.total.insert(nid.clone(), r);
                }
            }
        }
        if let Some(Value::Object(n)) = raw.get("names") {
            for (nid, v) in n {
                if let Value::Object(v) = v {
                    let name = v
                        .get("name")
                        .filter(|x| truthy(Some(x)))
                        .map(crate::util::py_str)
                        .unwrap_or(nid.clone());
                    let side = if v.get("side").and_then(Value::as_str) == Some("cloud") {
                        "cloud"
                    } else {
                        "local"
                    };
                    u.names.insert(nid.clone(), (clip(&name, 80), side.into()));
                }
            }
        }
        if let Some(Value::Array(s)) = raw.get("snapshots") {
            let ok: Vec<Value> = s
                .iter()
                .filter(|x| x.get("id").is_some_and(Value::is_string))
                .cloned()
                .collect();
            let skip = ok.len().saturating_sub(SNAPSHOTS_MAX);
            u.snapshots = ok.into_iter().skip(skip).collect();
        }
        u
    }

    fn to_json(&self) -> String {
        let bucket = |b: &IndexMap<String, Bucket>| -> Value {
            let mut m = Map::new();
            for (k, nb) in b {
                let mut n = Map::new();
                for (nid, models) in nb {
                    let mut mm = Map::new();
                    for (model, r) in models {
                        mm.insert(model.clone(), json!(r));
                    }
                    n.insert(nid.clone(), Value::Object(mm));
                }
                m.insert(k.clone(), Value::Object(n));
            }
            Value::Object(m)
        };
        let total: Map<String, Value> = self
            .total
            .iter()
            .map(|(k, r)| (k.clone(), json!(r)))
            .collect();
        let names: Map<String, Value> = self
            .names
            .iter()
            .map(|(k, (n, s))| (k.clone(), json!({"name": n, "side": s})))
            .collect();
        let v = json!({"version": 1, "hours": bucket(&self.hours), "days": bucket(&self.days), "total": total,
            "names": names, "snapshots": self.snapshots});
        serde_json::to_string(&v).unwrap_or_default()
    }

    fn compact(&mut self, now: &NaiveDateTime) {
        let edge = (*now - CDur::days(HOURLY_DAYS))
            .format("%Y-%m-%dT%H")
            .to_string();
        let old: Vec<String> = self
            .hours
            .keys()
            .filter(|h| h.as_str() < edge.as_str())
            .cloned()
            .collect();
        for hour in old {
            let Some(b) = self.hours.shift_remove(&hour) else {
                continue;
            };
            let day = self.days.entry(hour[..10].to_string()).or_default();
            for (nid, models) in b {
                for (model, r) in models {
                    add_row(
                        day.entry(nid.clone())
                            .or_default()
                            .entry(model)
                            .or_default(),
                        &r,
                    );
                }
            }
        }
    }

    fn day_bucket(&self, day: &str) -> Bucket {
        let mut out = self.days.get(day).cloned().unwrap_or_default();
        for (hour, b) in &self.hours {
            if &hour[..10.min(hour.len())] == day {
                for (nid, models) in b {
                    for (model, r) in models {
                        add_row(
                            out.entry(nid.clone())
                                .or_default()
                                .entry(model.clone())
                                .or_default(),
                            r,
                        );
                    }
                }
            }
        }
        out
    }

    fn buckets(&self, period: &str, now: &NaiveDateTime) -> Vec<(String, String, Bucket)> {
        let mut out = vec![];
        if period == "day" {
            for i in (0..24).rev() {
                let t = *now - CDur::hours(i);
                let k = t.format("%Y-%m-%dT%H").to_string();
                out.push((
                    k.clone(),
                    t.format("%H:00").to_string(),
                    self.hours.get(&k).cloned().unwrap_or_default(),
                ));
            }
            return out;
        }
        if period == "week" || period == "month" {
            let n = if period == "week" { 7 } else { 30 };
            for i in (0..n).rev() {
                let t = *now - CDur::days(i);
                let k = t.format("%Y-%m-%d").to_string();
                let b = self.day_bucket(&k);
                out.push((k, t.format("%d.%m").to_string(), b));
            }
            return out;
        }
        let mut months: Vec<(i32, u32)> = vec![];
        if period == "year" {
            let (mut y, mut m) = (now.year(), now.month());
            for _ in 0..12 {
                months.push((y, m));
                if m > 1 {
                    m -= 1
                } else {
                    y -= 1;
                    m = 12
                }
            }
            months.reverse();
        } else {
            let first = self
                .hours
                .keys()
                .map(|k| k[..10.min(k.len())].to_string())
                .chain(self.days.keys().cloned())
                .min();
            let (mut y, mut m) = match first.as_deref().and_then(|f| {
                Some((
                    f.get(..4)?.parse::<i32>().ok()?,
                    f.get(5..7)?.parse::<u32>().ok()?,
                ))
            }) {
                Some(p) => p,
                None => (now.year(), now.month()),
            };
            while (y, m) <= (now.year(), now.month()) {
                months.push((y, m));
                if m < 12 {
                    m += 1
                } else {
                    y += 1;
                    m = 1
                }
            }
        }
        let mut days: Vec<String> = self
            .hours
            .keys()
            .map(|k| k[..10.min(k.len())].to_string())
            .chain(self.days.keys().cloned())
            .collect();
        days.sort();
        days.dedup();
        for (y, m) in months {
            let k = format!("{y:04}-{m:02}");
            let mut bucket = Bucket::new();
            for day in days.iter().filter(|d| d.starts_with(&k)) {
                for (nid, models) in self.day_bucket(day) {
                    for (model, r) in models {
                        add_row(
                            bucket
                                .entry(nid.clone())
                                .or_default()
                                .entry(model)
                                .or_default(),
                            &r,
                        );
                    }
                }
            }
            out.push((k, format!("{m:02}.{y:04}"), bucket));
        }
        out
    }

    fn who(&self, nid: &str) -> Value {
        let (name, side) = match self.names.get(nid) {
            Some((n, s)) => (n.clone(), s.clone()),
            None => (
                nid.to_string(),
                if nid.starts_with("sky:") {
                    "cloud".into()
                } else {
                    "local".into()
                },
            ),
        };
        json!({"id": nid, "name": if name.is_empty() { nid.to_string() } else { name }, "side": side})
    }

    fn report(&self, period: &str) -> Value {
        let now = local_now();
        let bs = self.buckets(period, &now);
        let mut neurons: Vec<String> = bs.iter().flat_map(|(_, _, b)| b.keys().cloned()).collect();
        neurons.sort();
        neurons.dedup();
        let mut series = Map::new();
        let mut per: BTreeMap<String, Row> = BTreeMap::new();
        let mut models: Vec<((String, String), Row)> = vec![];
        let mut model_ix: BTreeMap<(String, String), usize> = BTreeMap::new();
        for nid in &neurons {
            series.insert(nid.clone(), json!([]));
        }
        for (_, _, b) in &bs {
            for nid in &neurons {
                let mut row = [0; 5];
                if let Some(ms) = b.get(nid) {
                    for (model, r) in ms {
                        add_row(&mut row, r);
                        let key = (nid.clone(), model.clone());
                        let i = *model_ix.entry(key.clone()).or_insert_with(|| {
                            models.push((key, [0; 5]));
                            models.len() - 1
                        });
                        add_row(&mut models[i].1, r);
                    }
                }
                if let Some(Value::Array(a)) = series.get_mut(nid) {
                    a.push(json!([row[2], row[3], row[0]]));
                }
                add_row(per.entry(nid.clone()).or_default(), &row);
            }
        }
        let mut grand = [0; 5];
        for r in per.values() {
            add_row(&mut grand, r);
        }
        let mut grand_all = [0; 5];
        for r in self.total.values() {
            add_row(&mut grand_all, r);
        }
        models.sort_by_key(|(_, r)| -(r[2] + r[3]));
        let models: Vec<Value> = models
            .iter()
            .map(|((nid, model), r)| {
                let mut d = as_dict(r);
                d["neuron"] = json!(nid);
                d["model"] = json!(model);
                d
            })
            .collect();
        let all_time: Map<String, Value> = self
            .total
            .iter()
            .map(|(nid, r)| {
                let mut d = as_dict(r);
                let w = self.who(nid);
                d["name"] = w["name"].clone();
                d["side"] = w["side"].clone();
                (nid.clone(), d)
            })
            .collect();
        let snaps: Vec<Value> = self
            .snapshots
            .iter()
            .map(|s| json!({"id": s.get("id"), "name": s.get("name"), "ts": s.get("ts"), "by": s.get("by"), "grand": s.get("grand")}))
            .collect();
        json!({"period": period,
            "keys": bs.iter().map(|x| x.0.clone()).collect::<Vec<_>>(),
            "labels": bs.iter().map(|x| x.1.clone()).collect::<Vec<_>>(),
            "neurons": neurons.iter().map(|n| self.who(n)).collect::<Vec<_>>(),
            "series": series,
            "period_totals": per.iter().map(|(k, r)| (k.clone(), as_dict(r))).collect::<Map<String, Value>>(),
            "period_grand": as_dict(&grand), "models": models, "all_time": all_time, "all_grand": as_dict(&grand_all),
            "snapshots": snaps})
    }
}

fn usage(app: &App) -> MutexGuard<'static, Usage> {
    static U: OnceLock<Mutex<Usage>> = OnceLock::new();
    U.get_or_init(|| Mutex::new(Usage::load(app.data_dir.join("usage.json"))))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn usage_flush(app: &App) {
    let (path, text) = {
        let mut u = usage(app);
        u.timer = false;
        if !u.dirty || !u.writable {
            return;
        }
        u.dirty = false;
        (u.path.clone(), u.to_json())
    };
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if bf_store::write_atomic(&path, text.as_bytes(), false).is_err() {
        usage(app).dirty = true;
    }
}

fn usage_later(u: &mut Usage) {
    u.dirty = true;
    if !u.timer {
        u.timer = true;
        let _ = std::thread::Builder::new()
            .name("usage-flush".into())
            .spawn(|| {
                std::thread::sleep(std::time::Duration::from_secs(FLUSH_S));
                if let Some(app) = crate::app::global() {
                    usage_flush(&app);
                }
            });
    }
}

fn est_tokens(chars: usize) -> i64 {
    (chars as f64 / 3.0).round() as i64
}

/// `USAGE.add(neuron, name, side, model, tokens_in, tokens_out, ok, in_chars, out_chars)`.
#[allow(clippy::too_many_arguments)]
pub fn usage_add(
    app: &App,
    neuron: &str,
    name: &str,
    side: &str,
    model: &str,
    tokens_in: Option<i64>,
    tokens_out: Option<i64>,
    ok: bool,
    in_chars: usize,
    out_chars: usize,
) {
    let neuron = clip(neuron, 90);
    if neuron.is_empty() {
        return;
    }
    let mut est = 0;
    let tin = match tokens_in.filter(|v| *v >= 0) {
        Some(v) => v,
        None => {
            est = 1;
            est_tokens(in_chars)
        }
    };
    let tout = match tokens_out.filter(|v| *v >= 0) {
        Some(v) => v,
        None => {
            est = 1;
            est_tokens(out_chars)
        }
    };
    let row = [1, if ok { 1 } else { 0 }, tin, tout, est];
    let now = local_now();
    let hour = now.format("%Y-%m-%dT%H").to_string();
    let model = {
        let m = clip(model, 120);
        if m.is_empty() {
            "—".to_string()
        } else {
            m
        }
    };
    let mut u = usage(app);
    add_row(
        u.hours
            .entry(hour)
            .or_default()
            .entry(neuron.clone())
            .or_default()
            .entry(model)
            .or_default(),
        &row,
    );
    add_row(u.total.entry(neuron.clone()).or_default(), &row);
    let prev = u
        .names
        .get(&neuron)
        .map(|x| x.0.clone())
        .unwrap_or_default();
    let nm = if !name.is_empty() {
        name.to_string()
    } else if !prev.is_empty() {
        prev
    } else {
        neuron.clone()
    };
    u.names.insert(
        neuron,
        (
            clip(&nm, 80),
            if side == "cloud" { "cloud" } else { "local" }.into(),
        ),
    );
    u.compact(&now);
    usage_later(&mut u);
}

/// GET /api/usage?period=&since=.
pub fn get_usage(c: &mut Ctx<'_>) -> Resp {
    let period = {
        let p = c.req.q1("period");
        if p.is_empty() {
            "week".to_string()
        } else {
            p
        }
    };
    if !PERIODS.contains(&period.as_str()) {
        return c.ok(
            400,
            json!({"error": format!("period: {}", PERIODS.join(" | "))}),
        );
    }
    let u = usage(c.app);
    let mut data = u.report(&period);
    let since = c.req.q1("since");
    if !since.is_empty() {
        let sid = clip(&since, 40);
        match u
            .snapshots
            .iter()
            .find(|s| s.get("id").and_then(Value::as_str) == Some(sid.as_str()))
        {
            Some(s) => data["since"] = s.clone(),
            None => return c.ok(404, json!({"error": "срез не найден"})),
        }
    }
    c.ok(200, data)
}

/// POST /api/usage/snapshot.
pub fn r_usage_snapshot(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let name = match body.get("name") {
        None | Some(Value::Null) => String::new(),
        Some(v) if !truthy(Some(v)) => String::new(),
        Some(Value::String(s)) if s.chars().count() <= 60 => s.clone(),
        _ => return c.ok(400, json!({"error": "name: строка до 60 символов"})),
    };
    let by = who_name(c);
    let snap = {
        let mut u = usage(c.app);
        let totals: Map<String, Value> = u
            .total
            .iter()
            .map(|(k, r)| (k.clone(), as_dict(r)))
            .collect();
        let mut grand = [0; 5];
        for r in u.total.values() {
            add_row(&mut grand, r);
        }
        let now = Local::now();
        let mut id = format!("s{:x}", now.timestamp_millis());
        while u
            .snapshots
            .iter()
            .any(|s| s.get("id").and_then(Value::as_str) == Some(id.as_str()))
        {
            id.push('x');
        }
        let nm = clip(crate::security::py_strip(&name), 60);
        let nm = if nm.is_empty() {
            now.format("Срез %d.%m.%Y %H:%M").to_string()
        } else {
            nm
        };
        let snap = json!({"id": id, "name": nm, "ts": now.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "by": clip(&by, 60), "totals": totals, "grand": as_dict(&grand)});
        u.snapshots.push(snap.clone());
        let skip = u.snapshots.len().saturating_sub(SNAPSHOTS_MAX);
        u.snapshots.drain(..skip);
        usage_later(&mut u);
        snap
    };
    usage_flush(c.app);
    c.app.audit(
        "usage_snapshot",
        c.ip(),
        snap["name"].as_str().unwrap_or(""),
        &role_or_admin(c),
    );
    c.ok(
        200,
        json!({"snapshot": {"id": snap["id"], "name": snap["name"], "ts": snap["ts"], "by": snap["by"], "grand": snap["grand"]}}),
    )
}

/// POST /api/usage/snapshot_delete.
pub fn r_usage_snapshot_delete(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let sid = match body.get("id") {
        Some(Value::String(s)) if !s.is_empty() => clip(s, 40),
        _ => return c.ok(400, json!({"error": "id среза"})),
    };
    {
        let mut u = usage(c.app);
        let n = u.snapshots.len();
        u.snapshots
            .retain(|s| s.get("id").and_then(Value::as_str) != Some(sid.as_str()));
        if u.snapshots.len() == n {
            return c.ok(404, json!({"error": "срез не найден"}));
        }
        usage_later(&mut u);
    }
    usage_flush(c.app);
    c.ok(200, json!({"status": "ok"}))
}

// ---- лента запросов (request_feed.RequestFeed) ------------------------------------------------------------------

const FEED_MAX_BYTES: u64 = 8 * 1024 * 1024;

fn feed_lock() -> MutexGuard<'static, u64> {
    static L: Mutex<u64> = Mutex::new(0);
    L.lock().unwrap_or_else(|e| e.into_inner())
}

fn int_or_null(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .map_or(Value::Null, |x| json!(x)),
        Some(Value::String(s)) => s.trim().parse::<i64>().map_or(Value::Null, |x| json!(x)),
        _ => Value::Null,
    }
}

/// `REQUESTS.add(**rec)`: одна строка JSONL; сбой записи ленты запрос не ломает.
pub fn request_add(app: &App, rec: Value) -> Value {
    let t = |k: &str, n: usize| clip(&crate::util::str_or_empty(rec.get(k)), n);
    let kind = {
        let k = t("kind", 12);
        if k.is_empty() {
            "local".into()
        } else {
            k
        }
    };
    let row = json!({"ts": iso(&local_now()), "request_id": t("request_id", 64), "who": t("who", 80), "role": t("role", 24),
        "channel": t("channel", 60), "kind": kind, "node": t("node", 80), "model": t("model", 160),
        "tokens_in": int_or_null(rec.get("tokens_in")), "tokens_out": int_or_null(rec.get("tokens_out")),
        "ttft_ms": int_or_null(rec.get("ttft_ms")), "latency_ms": int_or_null(rec.get("latency_ms")),
        "ok": truthy(rec.get("ok")), "error": t("error", 240)});
    let path = app.data_dir.join("requests.jsonl");
    let mut n = feed_lock();
    *n += 1;
    if *n % 100 == 1 {
        crate::security::rotate(&path, FEED_MAX_BYTES, 3);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{}", crate::util::dumps(&row));
    }
    row
}

fn feed_tail(app: &App, limit: usize, node: &str, who: &str, errors: bool) -> Vec<Value> {
    let limit = if limit == 0 { 200 } else { limit }.clamp(1, 1000);
    let scan = if node.is_empty() && who.is_empty() && !errors {
        limit
    } else {
        (limit * 20).min(20000)
    };
    let mut out = vec![];
    for line in crate::security::tail_lines(&app.data_dir.join("requests.jsonl"), scan)
        .iter()
        .rev()
    {
        let Ok(Value::Object(row)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let g = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or("");
        if (!node.is_empty() && g("node") != node)
            || (!who.is_empty() && g("who") != who)
            || (errors && truthy(row.get("ok")))
        {
            continue;
        }
        out.push(Value::Object(row));
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn feed_summary(rows: &[Value]) -> Value {
    let mut ttft: Vec<i64> = rows
        .iter()
        .filter_map(|r| {
            r.get("ttft_ms")
                .filter(|v| v.is_i64() || v.is_u64())
                .and_then(Value::as_i64)
        })
        .collect();
    ttft.sort();
    let sum = |k: &str| -> i64 {
        rows.iter()
            .map(|r| r.get(k).and_then(Value::as_i64).unwrap_or(0))
            .sum()
    };
    json!({"requests": rows.len(), "errors": rows.iter().filter(|r| !truthy(r.get("ok"))).count(),
        "tokens_in": sum("tokens_in"), "tokens_out": sum("tokens_out"),
        "ttft_ms_median": ttft.get(ttft.len() / 2).copied()})
}

fn digits(s: &str, lo: usize, hi: usize) -> bool {
    (lo..=hi).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// GET /api/requests?limit=&node=&who=&errors=1.
pub fn get_requests(c: &mut Ctx<'_>) -> Resp {
    let raw = c.req.q1("limit");
    let limit = if digits(&raw, 1, 4) {
        raw.parse().unwrap_or(200)
    } else {
        200
    };
    let rows = feed_tail(
        c.app,
        limit,
        &clip(&c.req.q1("node"), 80),
        &clip(&c.req.q1("who"), 80),
        c.req.q1("errors") == "1",
    );
    let summary = feed_summary(&rows);
    c.ok(200, json!({"requests": rows, "summary": summary}))
}

// ---- кредиты поставщиков (credits.Credits) ----------------------------------------------------------------------

const KEEP_DAYS: i64 = 35;
const MAX_USD: f64 = 1_000_000.0;
pub(crate) const BALANCE: &str = "opencode:balance";
pub(crate) const GO: &str = "opencode:go";
const WINDOWS: [(&str, i64); 3] = [("h5", 5), ("d7", 7 * 24), ("d30", 30 * 24)];

pub(crate) fn defaults_of(acc: &str) -> Option<(&'static str, &'static str)> {
    match acc {
        BALANCE => Some(("OpenCode, оплата по токенам", "balance")),
        GO => Some(("OpenCode Go", "allowance")),
        _ => None,
    }
}

/// `usd(value)`: доллары из внешнего значения или None.
pub(crate) fn usd(v: Option<&Value>) -> Option<f64> {
    let f = match v? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => py_float(s)?,
        _ => return None,
    };
    (f.is_finite() && (0.0..=MAX_USD).contains(&f)).then_some(f)
}

fn py_float(s: &str) -> Option<f64> {
    let t = s.trim();
    let l = t.to_ascii_lowercase();
    if matches!(l.trim_start_matches(['+', '-']), "inf" | "infinity" | "nan") {
        return None;
    }
    t.replace('_', "").parse::<f64>().ok()
}

fn strip_date(name: &str) -> &str {
    let b = name.as_bytes();
    if b.len() >= 11 {
        let s = &b[b.len() - 11..];
        let pat = b"-dddd-dd-dd";
        if s.iter().zip(pat.iter()).all(|(c, p)| {
            if *p == b'd' {
                c.is_ascii_digit()
            } else {
                c == p
            }
        }) {
            return &name[..name.len() - 11];
        }
    }
    name
}

/// `long_rule(model)`: (порог, "request" | "session") для моделей с надбавкой за длинный запрос.
pub(crate) fn long_rule(model: &str) -> Option<(i64, &'static str)> {
    let n = strip_date(model);
    if matches!(n, "gpt-5.4" | "gpt-5.4-pro" | "gpt-5.5") {
        return Some((272_000, "session"));
    }
    let tier = |s: &str, set: &[&str]| set.contains(&s);
    if let Some(r) = n.strip_prefix("gpt-5.6-") {
        if tier(r, &["sol", "terra", "luna"]) {
            return Some((272_000, "request"));
        }
    }
    if let Some(r) = n.strip_prefix("gpt-6") {
        let (ver, rest) = match r.strip_prefix('.') {
            Some(x) => {
                let d = x.bytes().take_while(u8::is_ascii_digit).count();
                if d == 0 {
                    ("bad", "")
                } else {
                    ("ok", &x[d..])
                }
            }
            None => ("ok", r),
        };
        if ver == "ok" {
            if let Some(t) = rest.strip_prefix('-') {
                if tier(t, &["astra", "sol", "terra", "luna"]) {
                    return Some((272_000, "request"));
                }
            }
        }
    }
    for base in ["gemini-3.1-pro", "gemini-2.5-pro"] {
        if let Some(r) = n.strip_prefix(base) {
            let r = r.strip_prefix("-computer-use").unwrap_or(r);
            let r = r.strip_prefix("-preview").unwrap_or(r);
            if r.is_empty() {
                return Some((200_000, "request"));
            }
        }
    }
    None
}

#[derive(Default)]
pub(crate) struct Credits {
    path: PathBuf,
    pub(crate) doc: Map<String, Value>,
    pub(crate) dirty: bool,
    pub(crate) timer: bool,
    /// Лимиты подписок CLI: не хранятся, обновляются хабом.
    cli: BTreeMap<String, Value>,
}

const TABLES: [&str; 9] = [
    "hours", "total", "names", "anchors", "limits", "prices", "pending", "counters", "sessions",
];
const COUNTERS: [(&str, bool); 5] = [
    ("requests", false),
    ("max_prompt", false),
    ("long_requests", false),
    ("long_sessions", false),
    ("long_extra", true),
];

fn credit_row(v: &Value) -> Option<Value> {
    let a = v.as_array().filter(|a| a.len() == 3)?;
    let ok = a
        .iter()
        .all(|x| x.is_number() && x.as_f64().is_some_and(|f| f.is_finite() && f >= 0.0));
    ok.then(|| {
        json!([
            a[0].as_f64().unwrap() as i64,
            a[1].as_f64().unwrap(),
            a[2].as_f64().unwrap() as i64
        ])
    })
}

fn tbl<'a>(m: &'a Map<String, Value>, k: &str) -> &'a Map<String, Value> {
    crate::util::obj(m.get(k))
}

impl Credits {
    pub(crate) fn load(path: PathBuf) -> Credits {
        let mut c = Credits {
            path,
            ..Default::default()
        };
        for t in TABLES {
            c.doc.insert(t.into(), json!({}));
        }
        let raw = match std::fs::read(&c.path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        {
            Some(Value::Object(m)) => m,
            _ => return c,
        };
        let mut hours = Map::new();
        for (hour, bucket) in tbl(&raw, "hours") {
            for (acc, models) in crate::util::obj(Some(bucket)) {
                for (model, row) in crate::util::obj(Some(models)) {
                    if let Some(r) = credit_row(row) {
                        let h = hours.entry(hour.clone()).or_insert(json!({}));
                        if h.get(acc).is_none() {
                            h[acc.as_str()] = json!({});
                        }
                        h[acc.as_str()][model.as_str()] = r;
                    }
                }
            }
        }
        c.doc.insert("hours".into(), Value::Object(hours));
        let total: Map<String, Value> = tbl(&raw, "total")
            .iter()
            .filter_map(|(k, v)| credit_row(v).map(|r| (k.clone(), r)))
            .collect();
        c.doc.insert("total".into(), Value::Object(total));
        let names: Map<String, Value> = tbl(&raw, "names")
            .iter()
            .filter(|(_, v)| {
                matches!(
                    v.get("kind").and_then(Value::as_str),
                    Some("balance" | "allowance" | "estimate")
                )
            })
            .map(|(k, v)| {
                let n = v
                    .get("name")
                    .filter(|x| truthy(Some(x)))
                    .map(crate::util::py_str)
                    .unwrap_or(k.clone());
                (k.clone(), json!({"name": clip(&n, 80), "kind": v["kind"]}))
            })
            .collect();
        c.doc.insert("names".into(), Value::Object(names));
        let anchors: Map<String, Value> = tbl(&raw, "anchors")
            .iter()
            .filter_map(|(k, v)| {
                let a = usd(v.get("amount"))?;
                let s = usd(v.get("spent_at"))?;
                Some((k.clone(), json!({"amount": a, "spent_at": s,
                    "ts": clip(&crate::util::str_or_empty(v.get("ts")), 25), "by": clip(&crate::util::str_or_empty(v.get("by")), 60)})))
            })
            .collect();
        c.doc.insert("anchors".into(), Value::Object(anchors));
        let limits: Map<String, Value> = tbl(&raw, "limits")
            .iter()
            .filter_map(|(k, v)| {
                usd(Some(v))
                    .filter(|f| *f != 0.0)
                    .map(|f| (k.clone(), json!(f)))
            })
            .collect();
        c.doc.insert("limits".into(), Value::Object(limits));
        let counters: Map<String, Value> = tbl(&raw, "counters")
            .iter()
            .filter(|(_, v)| v.is_object())
            .map(|(k, v)| {
                let mut m = Map::new();
                for (name, float) in COUNTERS {
                    let x = usd(v.get(name)).unwrap_or(0.0);
                    m.insert(name.into(), if float { json!(x) } else { json!(x as i64) });
                }
                (k.clone(), Value::Object(m))
            })
            .collect();
        c.doc.insert("counters".into(), Value::Object(counters));
        let sessions: Map<String, Value> = tbl(&raw, "sessions")
            .iter()
            .filter_map(|(k, v)| {
                let i = usd(v.get("in"))?;
                let o = usd(v.get("out"))?;
                Some((
                    k.clone(),
                    json!({"in": i, "out": o, "long": v.get("long") == Some(&json!(true))}),
                ))
            })
            .collect();
        c.doc.insert("sessions".into(), Value::Object(sessions));
        for (name, sizes) in [("prices", &[2usize, 3][..]), ("pending", &[2usize][..])] {
            let mut dst = Map::new();
            for (acc, models) in tbl(&raw, name) {
                for (model, pair) in crate::util::obj(Some(models)) {
                    if let Some(a) = pair.as_array() {
                        if sizes.contains(&a.len()) && a.iter().all(|x| usd(Some(x)).is_some()) {
                            let vals: Vec<f64> = a.iter().map(|x| usd(Some(x)).unwrap()).collect();
                            let e = dst.entry(acc.clone()).or_insert(json!({}));
                            e[model.as_str()] = json!(vals);
                        }
                    }
                }
            }
            c.doc.insert(name.into(), Value::Object(dst));
        }
        c
    }

    pub(crate) fn t(&self, k: &str) -> &Map<String, Value> {
        tbl(&self.doc, k)
    }

    pub(crate) fn t_mut(&mut self, k: &str) -> &mut Map<String, Value> {
        if !self.doc.get(k).is_some_and(Value::is_object) {
            self.doc.insert(k.into(), json!({}));
        }
        self.doc.get_mut(k).and_then(Value::as_object_mut).unwrap()
    }

    fn total_spent(&self, acc: &str) -> f64 {
        self.t("total")
            .get(acc)
            .and_then(|r| r.get(1))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    }

    /// `set_cli(name, title, limits)`: limits — `codex_limits()` или `claude_limits()`.
    fn set_cli(&mut self, name: &str, title: &str, limits: Option<Value>) {
        if let Some(Value::Object(mut l)) = limits {
            l.insert("id".into(), json!(clip(name, 30)));
            l.insert("name".into(), json!(clip(title, 60)));
            self.cli.insert(clip(name, 30), Value::Object(l));
        }
    }

    pub(crate) fn price(&self, acc: &str, model: &str) -> Option<Value> {
        let table = self.t("prices").get(acc)?;
        table
            .get(model)
            .or_else(|| table.get(strip_date(model)))
            .or_else(|| table.get("*"))
            .cloned()
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spend(
        &mut self,
        acc: &str,
        name: Option<&str>,
        kind: &str,
        model: &str,
        amount: f64,
        calls: i64,
        est: i64,
    ) {
        let now = local_now();
        let hour = now.format("%Y-%m-%dT%H").to_string();
        let model = {
            let m = clip(model, 120);
            if m.is_empty() {
                "—".into()
            } else {
                m
            }
        };
        let add = |r: &mut Value| {
            let c0 = r[0].as_i64().unwrap_or(0) + calls;
            let c1 = r[1].as_f64().unwrap_or(0.0) + amount;
            let c2 = r[2].as_i64().unwrap_or(0) + est;
            *r = json!([c0, c1, c2]);
        };
        {
            let hours = self.t_mut("hours");
            let h = hours.entry(hour).or_insert(json!({}));
            if h.get(acc).is_none() {
                h[acc] = json!({});
            }
            if h[acc].get(&model).is_none() {
                h[acc][model.as_str()] = json!([0, 0.0, 0]);
            }
            add(&mut h[acc][model.as_str()]);
        }
        {
            let total = self.t_mut("total");
            let r = total.entry(acc.to_string()).or_insert(json!([0, 0.0, 0]));
            add(r);
        }
        let prev = self
            .t("names")
            .get(acc)
            .and_then(|n| n.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let nm = match name.filter(|n| !n.is_empty()) {
            Some(n) => n.to_string(),
            None if !prev.is_empty() => prev,
            None => defaults_of(acc).map_or(acc.to_string(), |d| d.0.to_string()),
        };
        self.t_mut("names")
            .insert(acc.into(), json!({"name": clip(&nm, 80), "kind": kind}));
        let edge = (now - CDur::days(KEEP_DAYS))
            .format("%Y-%m-%dT%H")
            .to_string();
        self.t_mut("hours")
            .retain(|h, _| h.as_str() >= edge.as_str());
        self.dirty = true;
    }

    fn set_balance(&mut self, acc: &str, amount: Option<&Value>, by: &str) -> Result<(), String> {
        let acc = clip(acc, 90);
        let kind = self
            .t("names")
            .get(&acc)
            .and_then(|n| n.get("kind"))
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .map(String::from)
            .or_else(|| defaults_of(&acc).map(|d| d.1.to_string()))
            .unwrap_or_else(|| {
                if acc.starts_with("sky:") {
                    "estimate".into()
                } else {
                    String::new()
                }
            });
        if !matches!(kind.as_str(), "balance" | "estimate") {
            return Err(
                "баланс задаётся для оплаты по токенам, у подписки Go — лимиты моделей".into(),
            );
        }
        match amount {
            None | Some(Value::Null) => {
                self.t_mut("anchors").shift_remove(&acc);
            }
            Some(v) => {
                let Some(a) = usd(Some(v)).filter(|_| !v.is_boolean()) else {
                    return Err("баланс: число долларов от 0".into());
                };
                let spent = self.total_spent(&acc);
                self.t_mut("anchors").insert(
                    acc,
                    json!({"amount": a, "spent_at": spent, "ts": iso(&local_now()), "by": clip(by, 60)}),
                );
            }
        }
        self.dirty = true;
        Ok(())
    }

    fn set_limit(&mut self, model: &str, monthly: Option<&Value>) -> Result<(), String> {
        let model = clip(model, 120);
        if model.is_empty() {
            return Err("модель не указана".into());
        }
        let zero = match monthly {
            None | Some(Value::Null) | Some(Value::Bool(false)) => true,
            Some(Value::Number(n)) => n.as_f64() == Some(0.0),
            _ => false,
        };
        if zero {
            self.t_mut("limits").shift_remove(&model);
        } else {
            match monthly
                .filter(|v| !v.is_boolean())
                .and_then(|v| usd(Some(v)))
            {
                Some(f) => {
                    self.t_mut("limits").insert(model, json!(f));
                }
                None => return Err("лимит: число долларов в месяц".into()),
            }
        }
        self.dirty = true;
        Ok(())
    }

    fn set_price(
        &mut self,
        acc: &str,
        model: &str,
        pin: Option<&Value>,
        pout: Option<&Value>,
        pcached: Option<&Value>,
    ) -> Result<(), String> {
        let acc = clip(acc, 90);
        let model = {
            let m = clip(model, 120);
            if m.is_empty() {
                "*".into()
            } else {
                m
            }
        };
        if !acc.starts_with("sky:") {
            return Err("цена задаётся для API по ключу: OpenCode присылает стоимость сам".into());
        }
        let none = |v: Option<&Value>| v.is_none_or(Value::is_null);
        let num = |v: Option<&Value>| v.filter(|x| !x.is_boolean()).and_then(|x| usd(Some(x)));
        if none(pin) && none(pout) {
            if let Some(Value::Object(t)) = self.t_mut("prices").get_mut(&acc) {
                t.shift_remove(&model);
            }
        } else if num(pin).is_none()
            || num(pout).is_none()
            || (!none(pcached) && num(pcached).is_none())
        {
            return Err("цена: доллары за 1 млн токенов, запрос и ответ".into());
        } else {
            let mut p = vec![num(pin).unwrap(), num(pout).unwrap()];
            if !none(pcached) {
                p.push(num(pcached).unwrap());
            }
            {
                let prices = self.t_mut("prices");
                let e = prices.entry(acc.clone()).or_insert(json!({}));
                e[model.as_str()] = json!(p);
            }
            let pending: Vec<(String, Value)> = self
                .t("pending")
                .get(&acc)
                .and_then(Value::as_object)
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            for (name, pair) in pending {
                if let Some(price) = self.price(&acc, &name) {
                    if let Some(Value::Object(t)) = self.t_mut("pending").get_mut(&acc) {
                        t.shift_remove(&name);
                    }
                    let f = |v: &Value, i: usize| v.get(i).and_then(Value::as_f64).unwrap_or(0.0);
                    let amount = (f(&pair, 0) * f(&price, 0) + f(&pair, 1) * f(&price, 1)) / 1e6;
                    self.spend(&acc, None, "estimate", &name, amount, 0, 0);
                }
            }
        }
        self.dirty = true;
        Ok(())
    }

    pub(crate) fn report(&self, known: &[(String, String, String)]) -> Value {
        let now = local_now();
        let edges: Vec<(&str, String)> = WINDOWS
            .iter()
            .map(|(k, h)| {
                (
                    *k,
                    (now - CDur::hours(*h)).format("%Y-%m-%dT%H").to_string(),
                )
            })
            .collect();
        let mut names: BTreeMap<String, (String, String)> = BTreeMap::new();
        for (acc, name, kind) in known {
            names.insert(acc.clone(), (name.clone(), kind.clone()));
        }
        for acc in [BALANCE, GO] {
            if self.t("anchors").contains_key(acc) {
                let d = defaults_of(acc).unwrap();
                names.insert(acc.into(), (d.0.into(), d.1.into()));
            }
        }
        for (acc, v) in self.t("names") {
            names.insert(
                acc.clone(),
                (
                    v.get("name").and_then(Value::as_str).unwrap_or("").into(),
                    v.get("kind").and_then(Value::as_str).unwrap_or("").into(),
                ),
            );
        }
        let mut order: Vec<&String> = names.keys().collect();
        order.sort_by_key(|a| (!a.starts_with("opencode:"), (*a).clone()));
        let mut accounts = vec![];
        for acc in order {
            let (name, kind) = &names[acc];
            let total = self
                .t("total")
                .get(acc)
                .cloned()
                .unwrap_or(json!([0, 0.0, 0]));
            let mut models: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
            let blank = |m: &str| {
                let mut x = Map::new();
                x.insert("model".into(), json!(m));
                x.insert("calls".into(), json!(0));
                for k in ["h5", "d7", "d30"] {
                    x.insert(k.into(), json!(0.0));
                }
                x
            };
            for (hour, bucket) in self.t("hours") {
                for (model, row) in crate::util::obj(bucket.get(acc)) {
                    let m = models.entry(model.clone()).or_insert_with(|| blank(model));
                    let spent = row.get(1).and_then(Value::as_f64).unwrap_or(0.0);
                    for (key, edge) in &edges {
                        if hour.as_str() > edge.as_str() {
                            let cur = m[*key].as_f64().unwrap_or(0.0);
                            m.insert((*key).into(), json!(cur + spent));
                        }
                    }
                    if hour.as_str() > edges[2].1.as_str() {
                        let cur = m["calls"].as_i64().unwrap_or(0);
                        m.insert(
                            "calls".into(),
                            json!(cur + row.get(0).and_then(Value::as_i64).unwrap_or(0)),
                        );
                    }
                }
            }
            for model in crate::util::obj(self.t("pending").get(acc)).keys() {
                models.entry(model.clone()).or_insert_with(|| blank(model));
            }
            for (model, m) in models.iter_mut() {
                if kind == "allowance" {
                    if let Some(l) = self.t("limits").get(model).filter(|l| truthy(Some(l))) {
                        m.insert("limit".into(), l.clone());
                    }
                }
                if kind == "estimate" {
                    m.insert(
                        "price".into(),
                        self.price(acc, model).unwrap_or(Value::Null),
                    );
                    m.insert(
                        "pending".into(),
                        self.t("pending")
                            .get(acc)
                            .and_then(|p| p.get(model))
                            .cloned()
                            .unwrap_or(Value::Null),
                    );
                    if let Some((l, s)) = long_rule(model) {
                        m.insert("long".into(), json!({"limit": l, "scope": s}));
                    }
                }
            }
            let mut ms: Vec<Map<String, Value>> = models.into_values().collect();
            ms.sort_by(|a, b| {
                let da = a["d30"].as_f64().unwrap_or(0.0);
                let db = b["d30"].as_f64().unwrap_or(0.0);
                db.total_cmp(&da).then_with(|| {
                    a["model"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(b["model"].as_str().unwrap_or(""))
                })
            });
            let spent = total[1].as_f64().unwrap_or(0.0);
            // порядок ключей как в Python: models, затем окна
            let mut item = json!({"id": acc, "name": name, "kind": kind, "calls": total[0], "spent": round6(spent), "est": total[2],
                "models": ms});
            for (key, _) in WINDOWS {
                let s: f64 = ms.iter().map(|m| m[key].as_f64().unwrap_or(0.0)).sum();
                // round(sum(пусто), 6) в Python — целый 0
                item[key] = if ms.is_empty() {
                    json!(0)
                } else {
                    json!(round6(s))
                };
            }
            if let Some(a) = self.t("anchors").get(acc) {
                let since = (spent - a["spent_at"].as_f64().unwrap_or(0.0)).max(0.0);
                let amount = a["amount"].as_f64().unwrap_or(0.0);
                item["balance"] = json!({"amount": amount, "ts": a["ts"], "by": a["by"], "spent": round6(since), "left": round6(amount - since)});
            }
            if kind == "estimate" {
                item["price"] = self
                    .t("prices")
                    .get(acc)
                    .and_then(|p| p.get("*"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let mut count = self.t("counters").get(acc).cloned().unwrap_or_else(|| {
                    json!({"requests": 0, "max_prompt": 0, "long_requests": 0, "long_sessions": 0, "long_extra": 0.0})
                });
                let le = count["long_extra"].as_f64().unwrap_or(0.0);
                count["long_extra"] = json!(round6(le));
                item["context"] = count;
            }
            accounts.push(item);
        }
        let cli: Vec<&Value> = self.cli.values().collect();
        json!({"ts": iso(&now), "go_share": {"h5": 0.2, "d7": 0.5, "d30": 1.0}, "accounts": accounts, "cli": cli})
    }

    fn to_json(&self) -> String {
        let mut m = Map::new();
        m.insert("version".into(), json!(1));
        for t in TABLES {
            m.insert(t.into(), self.doc.get(t).cloned().unwrap_or(json!({})));
        }
        serde_json::to_string(&Value::Object(m)).unwrap_or_default()
    }
}

/// `round(x, 6)`.
fn round6(x: f64) -> f64 {
    let r = (x * 1e6).round() / 1e6;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

pub(crate) fn credits(app: &App) -> MutexGuard<'static, Credits> {
    static C: OnceLock<Mutex<Credits>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Credits::load(app.data_dir.join("credits.json"))))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn credits_flush(app: &App) {
    let (path, text) = {
        let mut c = credits(app);
        c.timer = false;
        if !c.dirty {
            return;
        }
        c.dirty = false;
        (c.path.clone(), c.to_json())
    };
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if bf_store::write_atomic(&path, text.as_bytes(), false).is_err() {
        credits(app).dirty = true;
    }
}

#[path = "credits_cli.rs"]
mod cli;

/// Лимит подписки Claude Code из события rate_limit_event хода Студии (`deps.record_cli_limits`).
pub fn record_cli_limits(app: &App, name: &str, title: &str, info: &Value) {
    let limits = cli::claude_limits(info, &iso(&local_now()));
    credits(app).set_cli(name, title, limits);
}

/// `credits_view()`: подключённые поставщики видны и до первого расхода.
fn credits_view(app: &App) -> Value {
    cli::refresh(false);
    crate::accounting::credits_refresh(app, false);
    let agents = app
        .cfg()
        .settings
        .pointer("/sky/agents")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut known = crate::accounting::own_known(app);
    for a in agents {
        let id = crate::util::str_or_empty(a.get("id"));
        let provider = a.get("provider").and_then(Value::as_str).unwrap_or("");
        if truthy(a.get("enabled"))
            && !id.is_empty()
            && crate::term_console::defaults()["sky_transports"].get(provider)
                == Some(&json!("api"))
        {
            let name = crate::util::str_or_empty(a.get("name"));
            known.push((
                format!("sky:{id}"),
                if name.is_empty() { id.clone() } else { name },
                "estimate".to_string(),
            ));
        }
    }
    let mut v = credits(app).report(&known);
    crate::accounting::add_live(&mut v);
    v
}

/// GET /api/credits.
pub fn get_credits(c: &mut Ctx<'_>) -> Resp {
    let v = credits_view(c.app);
    c.ok(200, v)
}

/// POST /api/credits/set: сверка баланса, лимит модели Go, цена токенов API.
pub fn r_credits_set(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let what = body.get("what").and_then(Value::as_str).unwrap_or("");
    let acc = body.get("account");
    let model = body.get("model");
    if !acc.is_none_or(|v| v.is_string() || v.is_null())
        || !model.is_none_or(|v| v.is_string() || v.is_null())
    {
        return c.ok(400, json!({"error": "account, model: строки"}));
    }
    let acc_s = acc.and_then(Value::as_str).unwrap_or("").to_string();
    let model_s = model.and_then(Value::as_str).unwrap_or("").to_string();
    let by = who_name(c);
    let res = {
        let mut cr = credits(c.app);
        match body.get("what") {
            Some(Value::String(w)) if w == "balance" => {
                cr.set_balance(&acc_s, body.get("amount"), &by)
            }
            Some(Value::String(w)) if w == "limit" => cr.set_limit(&model_s, body.get("monthly")),
            Some(Value::String(w)) if w == "price" => cr.set_price(
                &acc_s,
                &model_s,
                body.get("price_in"),
                body.get("price_out"),
                body.get("price_cached"),
            ),
            _ => return c.ok(400, json!({"error": "what: balance | limit | price"})),
        }
    };
    if let Err(e) = res {
        return c.ok(400, json!({"error": e}));
    }
    credits_flush(c.app);
    c.app.audit(
        &format!("credits_{what}"),
        c.ip(),
        &clip(&format!("{acc_s} {model_s}"), 120),
        &role_or_admin(c),
    );
    let v = credits_view(c.app);
    c.ok(200, v)
}

// ---- логи хаба (hublog_read) ------------------------------------------------------------------------------------

const HUBLOG_TAIL: u64 = 64 * 1024;
const HUBLOG_CHUNK: u64 = 256 * 1024;

fn hublog_file(src: &str) -> Option<&'static str> {
    match src {
        "hub" => Some("hub.log"),
        "control" => Some("hub_control.log"),
        _ => None,
    }
}

/// `_hublog_encoding(head)` -> (кодек, длина BOM).
fn hublog_encoding(head: &[u8]) -> (&'static str, u64) {
    if head.starts_with(&[0xff, 0xfe]) {
        return ("utf-16-le", 2);
    }
    if head.starts_with(&[0xef, 0xbb, 0xbf]) {
        return ("utf-8", 3);
    }
    let odd: Vec<u8> = head.iter().skip(1).step_by(2).copied().collect();
    if head.len() >= 4 && odd.iter().filter(|b| **b == 0).count() > odd.len() / 4 {
        return ("utf-16-le", 0);
    }
    ("utf-8", 0)
}

/// `_hublog_nl(raw, unit, last)`.
fn hublog_nl(raw: &[u8], unit: usize, last: bool) -> Option<usize> {
    let nl: &[u8] = if unit == 1 { b"\n" } else { b"\n\x00" };
    let hits: Vec<usize> = raw
        .windows(nl.len())
        .enumerate()
        .filter(|(i, w)| *w == nl && i % unit == 0)
        .map(|(i, _)| i)
        .collect();
    if last {
        hits.last().copied()
    } else {
        hits.first().copied()
    }
}

/// Длина недописанного многобайтового символа в конце (его не отдаём, придёт в следующий раз).
fn pending_tail(raw: &[u8], utf16: bool) -> usize {
    if utf16 {
        let odd = raw.len() % 2;
        let even = raw.len() - odd;
        if even >= 2 {
            let u = u16::from_le_bytes([raw[even - 2], raw[even - 1]]);
            if (0xd800..0xdc00).contains(&u) {
                return odd + 2;
            }
        }
        return odd;
    }
    for back in 1..=3.min(raw.len()) {
        let b = raw[raw.len() - back];
        if b & 0xc0 == 0x80 {
            continue;
        }
        let need = if b >= 0xf0 {
            4
        } else if b >= 0xe0 {
            3
        } else if b >= 0xc0 {
            2
        } else {
            1
        };
        return if need > back { back } else { 0 };
    }
    0
}

fn hublog_secrets(app: &App) -> Vec<String> {
    let token = app
        .cfg()
        .settings
        .pointer("/telemetry/agent_token")
        .map(|v| crate::util::str_or_empty(Some(v)))
        .unwrap_or_default();
    // ключи и токены Sky — до замка sec (порядок блокировок: sec не держится при обращении к Sky)
    let sky_keys = crate::sky::of(app).keys().secrets();
    let s = app.sec();
    let mut vals = vec![s.agent_secret(), s.synapse_key(), token];
    vals.extend(sky_keys);
    vals.extend(
        crate::util::obj(s.data.get("install_tokens"))
            .keys()
            .cloned(),
    );
    vals.into_iter().filter(|v| !v.is_empty()).collect()
}

/// `_hublog_redact_sessions`: токены сессий узнаются по хэшу (43 знака base64url).
fn redact_sessions(app: &App, text: &str) -> String {
    let keys: std::collections::HashSet<String> =
        app.sec().sessions_map().keys().cloned().collect();
    if keys.is_empty() {
        return text.to_string();
    }
    let tc = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.len() == 43 && keys.contains(&crate::util::token_hash(run)) {
            out.push_str("<секрет кластера скрыт>");
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for ch in text.chars() {
        if tc(ch) {
            run.push(ch);
        } else {
            flush(&mut run, &mut out);
            out.push(ch);
        }
    }
    flush(&mut run, &mut out);
    out
}

pub(crate) fn hublog_read(app: &App, src: &str, after: Option<u64>) -> Value {
    let mut out = json!({"src": src, "size": 0, "start": 0, "offset": 0, "text": "", "truncated": false, "rotated": false, "encoding": "utf-8"});
    let Some(name) = hublog_file(src) else {
        return out;
    };
    let Ok(mut f) = std::fs::File::open(app.data_dir.join(name)) else {
        return out;
    };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut head = vec![0u8; size.min(4096) as usize];
    let _ = f.read_exact(&mut head);
    let (enc, bom) = hublog_encoding(&head);
    let unit: u64 = if enc == "utf-16-le" { 2 } else { 1 };
    let rotated = after.is_some_and(|a| a > size);
    let start0: i64 = match after {
        None => size as i64 - HUBLOG_TAIL as i64,
        Some(a) if a > size => 0,
        Some(a) => a as i64,
    };
    let mut start = (start0 - start0.rem_euclid(unit as i64)).max(bom as i64) as u64;
    let want = if after.is_none() {
        HUBLOG_TAIL
    } else {
        HUBLOG_CHUNK
    };
    let n = want.min(size.saturating_sub(start));
    let mut raw = vec![0u8; n as usize];
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut raw).is_err() {
        raw.clear();
    }
    let u = unit as usize;
    if after.is_none() && start > bom {
        if let Some(i) = hublog_nl(&raw, u, false) {
            if i + u < raw.len() {
                raw.drain(..i + u);
                start += (i + u) as u64;
            }
        }
    }
    match hublog_nl(&raw, u, true) {
        Some(j) => raw.truncate(j + u),
        None if start + raw.len() as u64 >= size => raw.clear(),
        None => {}
    }
    let keep = pending_tail(&raw, unit == 2);
    let body = &raw[..raw.len() - keep];
    let text = if unit == 2 {
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(body).into_owned()
    };
    let end = start + body.len() as u64;
    let (text, _) = crate::redact::redact(&redact_sessions(app, &text), &hublog_secrets(app));
    out["size"] = json!(size);
    out["start"] = json!(start);
    out["offset"] = json!(end);
    out["text"] = json!(text);
    out["rotated"] = json!(rotated);
    out["encoding"] = json!(enc);
    out["truncated"] = json!(if after.is_none() {
        start > bom
    } else {
        end < size
    });
    out
}

/// GET /api/hublog?src=hub|control&after=<байт>.
pub fn get_hublog(c: &mut Ctx<'_>) -> Resp {
    let src = {
        let s = c.req.q1("src");
        if s.is_empty() {
            "hub".to_string()
        } else {
            s
        }
    };
    let raw_after = c.req.q1("after");
    if hublog_file(&src).is_none() || (!raw_after.is_empty() && !digits(&raw_after, 1, 15)) {
        return c.ok(
            400,
            json!({"error": "src: hub | control; after — байтовое смещение (целое ≥ 0)"}),
        );
    }
    let after = (!raw_after.is_empty()).then(|| raw_after.parse::<u64>().unwrap_or(0));
    let v = hublog_read(c.app, &src, after);
    c.ok(200, v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_rules() {
        assert_eq!(
            long_rule("gpt-5.4-pro-2026-01-01"),
            Some((272_000, "session"))
        );
        assert_eq!(long_rule("gpt-6.2-astra"), Some((272_000, "request")));
        assert_eq!(long_rule("gpt-6-luna"), Some((272_000, "request")));
        assert_eq!(
            long_rule("gemini-2.5-pro-computer-use-preview"),
            Some((200_000, "request"))
        );
        assert_eq!(long_rule("gemini-4-flash"), None);
    }

    #[test]
    fn usd_rules() {
        assert_eq!(usd(Some(&json!("1.5"))), Some(1.5));
        assert_eq!(usd(Some(&json!(-1))), None);
        assert_eq!(usd(Some(&json!(true))), None);
        assert_eq!(usd(Some(&json!("nan"))), None);
    }

    #[test]
    fn encoding_and_tails() {
        assert_eq!(hublog_encoding(&[0xff, 0xfe, b'a', 0]), ("utf-16-le", 2));
        assert_eq!(hublog_encoding(b"a\0b\0c\0"), ("utf-16-le", 0));
        assert_eq!(hublog_encoding(b"abc"), ("utf-8", 0));
        assert_eq!(pending_tail("ая".as_bytes(), false), 0);
        assert_eq!(pending_tail(&"ая".as_bytes()[..3], false), 1);
        assert_eq!(hublog_nl(b"a\nb\n", 1, true), Some(3));
        assert_eq!(hublog_nl(b"a\0\n\0", 2, false), Some(2));
    }

    #[test]
    fn comments() {
        let c = crate::logs_api::audit_comment(
            &json!({"event": "console_ask", "detail": "node:x · 5 симв."}),
        );
        assert!(c["label"]
            .as_str()
            .unwrap()
            .ends_with(" — node:x · 5 симв."));
        assert_eq!(c["cat"], "msg");
    }
}
