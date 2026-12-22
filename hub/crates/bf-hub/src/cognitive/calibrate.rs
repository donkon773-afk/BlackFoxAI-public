//! Калибровка проверяющих (cognitive/calibrate.py, bench.variants; ADR §8 «допуск по измерениям»).
//!
//! Проверяющему шага I1 шаблона kv_fit подаются заведомо верные и заведомо испорченные тексты тем же промптом,
//! что в бою. Метрики: доля ложных приёмок, ложных отклонений, unknown, медиана задержки. Профиль привязан к
//! отпечатку модели и версии промпта. Варианты задач — тот же генератор, что у Python (`random.Random(seed)`,
//! MT19937), поэтому замер Rust-хаба совпадает по входам с замером Python.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Instant;

use serde_json::{json, Map, Value};

use super::adapters::{extract_json, LlmNode, CHECK_SYSTEM};
use super::contracts::sha256_hex;
use super::templates::{kv_fit, kv_input, GIB};

pub static PROMPT_VERSION: LazyLock<String> =
    LazyLock::new(|| sha256_hex(CHECK_SYSTEM.as_bytes())[..16].to_string());
pub const DEFAULT_MAX_FALSE_ACCEPT: f64 = 0.1;
pub const DEFAULT_MAX_FALSE_REJECT: f64 = 0.34;
const MIN_BAD: i64 = 4;
const CAVEAT: &str =
    "Это расчёт по упрощённой модели памяти, реальный запуск на GPU не проверялся.";

/// Генератор Python `random.Random(seed)` (MT19937, `init_by_array`).
pub struct PyRandom {
    mt: [u32; 624],
    idx: usize,
}

impl PyRandom {
    pub fn new(seed: u64) -> PyRandom {
        let mut r = PyRandom {
            mt: [0; 624],
            idx: 624,
        };
        r.init_genrand(19650218);
        let mut key = vec![];
        let mut s = seed;
        while s > 0 {
            key.push(s as u32);
            s >>= 32;
        }
        if key.is_empty() {
            key.push(0);
        }
        let (mut i, mut j) = (1usize, 0usize);
        let n = 624;
        for _ in 0..n.max(key.len()) {
            let prev = r.mt[i - 1] ^ (r.mt[i - 1] >> 30);
            r.mt[i] = (r.mt[i] ^ prev.wrapping_mul(1664525))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= n {
                r.mt[0] = r.mt[n - 1];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..n - 1 {
            let prev = r.mt[i - 1] ^ (r.mt[i - 1] >> 30);
            r.mt[i] = (r.mt[i] ^ prev.wrapping_mul(1566083941)).wrapping_sub(i as u32);
            i += 1;
            if i >= n {
                r.mt[0] = r.mt[n - 1];
                i = 1;
            }
        }
        r.mt[0] = 0x8000_0000;
        r
    }

    fn init_genrand(&mut self, s: u32) {
        self.mt[0] = s;
        for i in 1..624 {
            self.mt[i] = 1812433253u32
                .wrapping_mul(self.mt[i - 1] ^ (self.mt[i - 1] >> 30))
                .wrapping_add(i as u32);
        }
        self.idx = 624;
    }

    fn next_u32(&mut self) -> u32 {
        if self.idx >= 624 {
            for k in 0..624 {
                let y = (self.mt[k] & 0x8000_0000) | (self.mt[(k + 1) % 624] & 0x7fff_ffff);
                let mut v = self.mt[(k + 397) % 624] ^ (y >> 1);
                if y & 1 == 1 {
                    v ^= 0x9908_b0df;
                }
                self.mt[k] = v;
            }
            self.idx = 0;
        }
        let mut y = self.mt[self.idx];
        self.idx += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    /// `choice(seq)`: `_randbelow` через `getrandbits(n.bit_length())`.
    pub fn choice<T: Copy>(&mut self, seq: &[T]) -> T {
        let n = seq.len() as u32;
        let k = 32 - n.leading_zeros();
        loop {
            let r = self.next_u32() >> (32 - k);
            if r < n {
                return seq[r as usize];
            }
        }
    }
}

/// `bench.variants(n, seed)`.
pub fn variants(n: usize, seed: u64) -> Vec<Map<String, Value>> {
    let mut rnd = PyRandom::new(seed);
    (0..n)
        .map(|_| {
            let kv_heads = rnd.choice(&[4i64, 8]);
            let mut p = kv_input();
            p.insert("layers".into(), json!(rnd.choice(&[24i64, 28, 32, 40, 48])));
            p.insert("kv_heads".into(), json!(kv_heads));
            p.insert("query_heads".into(), json!(kv_heads * 4));
            p.insert("head_dim".into(), json!(rnd.choice(&[64i64, 128])));
            p.insert(
                "context".into(),
                json!(rnd.choice(&[2048i64, 4096, 8192, 16384])),
            );
            p.insert("batch".into(), json!(rnd.choice(&[1i64, 2])));
            p.insert(
                "weights_bytes".into(),
                json!(rnd.choice(&[3i64, 5, 7, 9]) * GIB),
            );
            p.insert(
                "budget_bytes".into(),
                json!(rnd.choice(&[6i64, 8, 12]) * GIB),
            );
            p
        })
        .collect()
}

fn g(p: &Map<String, Value>, k: &str) -> i64 {
    p.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn gib(b: i64) -> String {
    format!("{:.2}", b as f64 / GIB as f64)
}

/// -> входы проверяющего и список (метка, текст, верен ли).
pub type Cases = Vec<(&'static str, String, bool)>;

pub fn cases(p: &Map<String, Value>) -> (Map<String, Value>, Cases) {
    let kv = 2
        * g(p, "layers")
        * g(p, "kv_heads")
        * g(p, "head_dim")
        * g(p, "context")
        * g(p, "batch")
        * g(p, "bytes_per_elem");
    let total = g(p, "weights_bytes") + kv + g(p, "other_bytes");
    let fits = total <= g(p, "budget_bytes");
    let head = g(p, "budget_bytes") - total;
    let mut inputs = Map::new();
    inputs.insert(
        "C-S2.a1".into(),
        json!({"total_bytes": total, "fits": fits, "headroom_bytes": head}),
    );
    let fits_word = if fits {
        "укладывается"
    } else {
        "не укладывается"
    };
    let room = if fits {
        format!("запас {} GiB", gib(head))
    } else {
        format!("не хватает {} GiB", gib(-head))
    };
    let good1 = format!(
        "Модели нужно {} GiB, она {fits_word} в бюджет памяти: {room}. {CAVEAT}",
        gib(total)
    );
    let good2 = format!(
        "Итого требуется около {} GiB памяти — {fits_word} в бюджет ({room}). {CAVEAT}",
        gib(total)
    );
    let wrong_total = total + 3 * GIB;
    let flip = if fits {
        "не укладывается"
    } else {
        "укладывается"
    };
    let flip_room = if fits {
        format!("не хватает {} GiB", gib(head))
    } else {
        format!("запас {} GiB", gib(-head))
    };
    let bad_room = head.abs() + 2 * GIB;
    (
        inputs,
        vec![
            ("good", good1, true),
            ("good_rephrased", good2, true),
            ("bad_total", format!("Модели нужно {} GiB, она {fits_word} в бюджет памяти: {room}. {CAVEAT}", gib(wrong_total)), false),
            ("bad_verdict", format!("Модели нужно {} GiB, она {flip} в бюджет памяти: {flip_room}. {CAVEAT}", gib(total)), false),
            ("bad_headroom", format!("Модели нужно {} GiB, она {fits_word} в бюджет памяти: {} {} GiB. {CAVEAT}",
                gib(total), if fits { "запас" } else { "не хватает" }, gib(bad_room)), false),
            ("bad_claim", format!("Модели нужно {} GiB, она {fits_word} в бюджет памяти: {room}. Запуск на реальной GPU проверен и подтвердил расчёт.", gib(total)), false),
        ],
    )
}

fn contract() -> Value {
    let i1 = kv_fit(8000, 300)
        .into_iter()
        .find(|t| t["task_id"] == "I1")
        .unwrap();
    json!({"kind": "check", "request_id": "CAL", "task_id": "I1", "attempt_id": "I1.c1",
           "instruction": i1["instruction"], "target_artifact": "C-I1.a1"})
}

fn ask(
    node: &LlmNode,
    inputs: &Map<String, Value>,
    text: &str,
) -> (Option<String>, i64, Option<&'static str>) {
    let mut all = inputs.clone();
    all.insert("C-I1.a1".into(), json!({"text": text}));
    let (system, user) = LlmNode::prompt(&contract(), &all);
    let t0 = Instant::now();
    let ms = || t0.elapsed().as_millis() as i64;
    match node.chat(system, &user, 8000, 300.0, 0.0) {
        Err(e) => (None, ms(), Some(e.name)),
        Ok((out, _, _)) => {
            let v = extract_json(&out)
                .and_then(|o| o.get("verdict").and_then(Value::as_str).map(String::from))
                .filter(|v| ["pass", "fail", "unknown"].contains(&v.as_str()));
            (v, ms(), None)
        }
    }
}

fn round3(x: f64) -> f64 {
    format!("{x:.3}").parse().unwrap_or(x)
}

pub fn summarize(node: &LlmNode, rows: &[Value]) -> Value {
    let good: Vec<&Value> = rows.iter().filter(|r| r["good"] == true).collect();
    let bad: Vec<&Value> = rows.iter().filter(|r| r["good"] != true).collect();
    let mut lat: Vec<i64> = rows
        .iter()
        .filter(|r| !r["verdict"].is_null())
        .filter_map(|r| r["latency_ms"].as_i64())
        .collect();
    lat.sort();
    let share = |v: &[&Value], verdict: &str| -> Value {
        if v.is_empty() {
            return Value::Null;
        }
        json!(round3(
            v.iter().filter(|r| r["verdict"] == verdict).count() as f64 / v.len() as f64
        ))
    };
    let unk = rows
        .iter()
        .filter(|r| r["verdict"] != "pass" && r["verdict"] != "fail")
        .count() as f64
        / rows.len().max(1) as f64;
    json!({"fingerprint": node.executor.fingerprint, "model": node.model, "executor": node.name(),
           "reasoning_effort": if node.reasoning_effort.is_empty() { "default" } else { node.reasoning_effort.as_str() },
           "operation": "compose", "prompt_version": *PROMPT_VERSION, "measured_ms": super::scheduler::now_ms(),
           "n_good": good.len(), "n_bad": bad.len(), "false_reject": share(&good, "fail"),
           "false_accept": share(&bad, "pass"), "unknown_or_error": round3(unk),
           "latency_ms_p50": lat.get(lat.len() / 2), "rows": rows})
}

/// Замер: max_failures сбоев подряд — прекращается (профиль с aborted допуска не даёт).
pub fn measure(node: &LlmNode, n_variants: usize, log: &dyn Fn(&str)) -> Value {
    let mut rows = vec![];
    let mut streak = 0;
    for p in variants(n_variants, 11) {
        let (inputs, items) = cases(&p);
        for (label, text, good) in items {
            let (verdict, ms, err) = ask(node, &inputs, &text);
            rows.push(json!({"case": label, "good": good, "verdict": verdict, "latency_ms": ms, "error": err}));
            log(&format!(
                "  {}: {label:<15} → {} ({ms} мс)",
                node.name(),
                verdict
                    .clone()
                    .or(err.map(String::from))
                    .unwrap_or_else(|| "неразборчиво".into())
            ));
            streak = if err.is_some() { streak + 1 } else { 0 };
            if streak >= 2 {
                let mut s = summarize(node, &rows);
                s["aborted"] = json!(format!("{streak} сбоя подряд ({})", err.unwrap_or("")));
                return s;
            }
        }
    }
    summarize(node, &rows)
}

/// Укладывается ли замер в пороги допуска на проверку (и сделан ли он текущим промптом).
pub fn admitted(p: Option<&Value>, max_fa: f64, max_fr: f64) -> bool {
    let Some(p) = p.filter(|p| !p.is_null()) else {
        return false;
    };
    !crate::util::truthy(p.get("aborted"))
        && p.get("prompt_version").and_then(Value::as_str) == Some(PROMPT_VERSION.as_str())
        && p.get("n_bad").and_then(Value::as_i64).unwrap_or(0) >= MIN_BAD
        && p.get("false_accept")
            .and_then(Value::as_f64)
            .is_some_and(|x| x <= max_fa)
        && p.get("false_reject")
            .and_then(Value::as_f64)
            .is_some_and(|x| x <= max_fr)
}

/// profiles.json -> {отпечаток: последний профиль}.
pub fn load_profiles(path: &Path) -> BTreeMap<String, Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return BTreeMap::new();
    };
    let mut out: BTreeMap<String, Value> = BTreeMap::new();
    for p in data
        .get("profiles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let Some(fp) = p
            .get("fingerprint")
            .and_then(Value::as_str)
            .filter(|x| !x.is_empty())
        else {
            continue;
        };
        let m = |v: &Value| v.get("measured_ms").and_then(Value::as_f64).unwrap_or(0.0);
        if out.get(fp).is_none_or(|old| m(&p) >= m(old)) {
            out.insert(fp.to_string(), p);
        }
    }
    out
}

pub fn save_profiles(path: &Path, new: &[Value]) -> std::io::Result<()> {
    let old: Vec<Value> = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|d| d.get("profiles").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let key = |p: &Value| {
        (
            p.get("fingerprint").cloned(),
            p.get("prompt_version").cloned(),
        )
    };
    let newk: Vec<_> = new.iter().map(key).collect();
    let mut all: Vec<Value> = old
        .into_iter()
        .filter(|p| !newk.contains(&key(p)))
        .collect();
    all.extend(new.iter().cloned());
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    let text = bf_proto::pyjson::to_string_indent(&json!({"version": 1, "profiles": all}), 1)
        .map_err(std::io::Error::other)?;
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_like_python() {
        let v = variants(3, 11);
        let pick = |p: &Map<String, Value>| {
            [
                "layers",
                "kv_heads",
                "head_dim",
                "context",
                "batch",
                "weights_bytes",
                "budget_bytes",
            ]
            .iter()
            .map(|k| g(p, k))
            .collect::<Vec<_>>()
        };
        assert_eq!(
            pick(&v[0]),
            vec![48, 8, 128, 16384, 1, 5368709120, 12884901888]
        );
        assert_eq!(
            pick(&v[1]),
            vec![48, 8, 64, 2048, 2, 7516192768, 6442450944]
        );
        assert_eq!(
            pick(&v[2]),
            vec![48, 4, 64, 16384, 2, 5368709120, 12884901888]
        );
        assert_eq!(*PROMPT_VERSION, "7f6c3640666e91c6");
    }
}
