//! Загрузчик моделей BlackFox на узле (`runtime_*`): `gguf_metadata`, `tiered_profile`, `tiered_plan`,
//! `_engine_command`, `tiered_start`, `_tiered_launch`, `tiered_stop`, `tiered_status` (node_agent.py
//! стр. ~3740–4345).
//!
//! Профиль проверяется так же строго (поля, диапазоны, движок), план считает размещение слоёв по
//! метаданным GGUF, движок запускается отдельным процессом на 127.0.0.1 без секретов в окружении.
//! ExLlamaV3 (TabbyAPI) не перенесён.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::engines::{self, ENGINES};
use super::HubNode;

/// Запуски загрузчика: порт -> запись (`_TIERED_RUNS`).
#[derive(Default)]
pub struct Runs {
    runs: Mutex<HashMap<u16, Value>>,
    help: Mutex<HashMap<PathBuf, String>>,
}

impl Runs {
    pub fn active_ports(&self) -> Vec<u16> {
        self.runs
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, r)| r["state"] != "stopped" && r["state"] != "error")
            .map(|(p, _)| *p)
            .collect()
    }

    /// Загружена ли сейчас модель этим движком.
    pub fn engine_busy(&self, node: &HubNode, engine: &str) -> bool {
        self.runs.lock().unwrap().values().any(|r| {
            r["engine"] == engine && r["pid"].as_u64().is_some_and(|p| node.host.alive(p as u32))
        })
    }

    /// `tiered_close`: остановить всё при выходе.
    pub fn close_all(&self, node: &HubNode) {
        let pids: Vec<u32> = self
            .runs
            .lock()
            .unwrap()
            .values()
            .filter_map(|r| r["pid"].as_u64().map(|p| p as u32))
            .filter(|p| node.host.alive(*p))
            .collect();
        for p in pids {
            node.host.kill_tree(p);
        }
    }
}

/// `gguf_metadata`: метаданные заголовка GGUF (без тензоров), только нужные ключи.
pub fn gguf_metadata(path: &Path) -> Result<Map<String, Value>, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    let bad = || "Повреждён заголовок GGUF".to_string();
    fn rd<const N: usize>(f: &mut std::fs::File) -> Result<[u8; N], String> {
        let mut b = [0u8; N];
        f.read_exact(&mut b).map_err(|_| "Повреждён заголовок GGUF".to_string())?;
        Ok(b)
    }
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).map_err(|_| bad())?;
    let ver = u32::from_le_bytes(rd::<4>(&mut f)?);
    if &magic != b"GGUF" || !(2..=3).contains(&ver) {
        return Err("Нужен GGUF версии 2 или 3".into());
    }
    let tensors = u64::from_le_bytes(rd::<8>(&mut f)?);
    let count = u64::from_le_bytes(rd::<8>(&mut f)?);
    if count > 100_000 || tensors > 1_000_000 {
        return Err("Недопустимый заголовок GGUF".into());
    }
    fn string(f: &mut std::fs::File, size: u64, keep: bool) -> Result<String, String> {
        let n = u64::from_le_bytes(rd::<8>(f)?);
        let pos = f.stream_position().map_err(|e| e.to_string())?;
        if n > 16 * 1024 * 1024 || pos + n > size {
            return Err("Недопустимая строка в GGUF".into());
        }
        if keep && n <= 4096 {
            let mut b = vec![0u8; n as usize];
            f.read_exact(&mut b).map_err(|e| e.to_string())?;
            return Ok(String::from_utf8_lossy(&b).into_owned());
        }
        f.seek(SeekFrom::Current(n as i64)).map_err(|e| e.to_string())?;
        Ok(String::new())
    }
    fn scalar_size(kind: u32) -> Option<u64> {
        match kind {
            0 | 1 | 7 => Some(1),
            2 | 3 => Some(2),
            4 | 5 | 6 => Some(4),
            10..=12 => Some(8),
            _ => None,
        }
    }
    fn value(f: &mut std::fs::File, size: u64, kind: u32, keep: bool, depth: u32) -> Result<Value, String> {
        Ok(match kind {
            0 => json!(rd::<1>(f)?[0]),
            1 => json!(rd::<1>(f)?[0] as i8),
            2 => json!(u16::from_le_bytes(rd::<2>(f)?)),
            3 => json!(i16::from_le_bytes(rd::<2>(f)?)),
            4 => json!(u32::from_le_bytes(rd::<4>(f)?)),
            5 => json!(i32::from_le_bytes(rd::<4>(f)?)),
            6 => json!(f32::from_le_bytes(rd::<4>(f)?)),
            7 => json!(rd::<1>(f)?[0] != 0),
            10 => json!(u64::from_le_bytes(rd::<8>(f)?)),
            11 => json!(i64::from_le_bytes(rd::<8>(f)?)),
            12 => json!(f64::from_le_bytes(rd::<8>(f)?)),
            8 => json!(string(f, size, keep)?),
            9 if depth < 2 => {
                let sub = u32::from_le_bytes(rd::<4>(f)?);
                let count = u64::from_le_bytes(rd::<8>(f)?);
                if count > 2_000_000 {
                    return Err("Слишком большой массив GGUF".into());
                }
                if let Some(s) = scalar_size(sub) {
                    let n = s * count;
                    let pos = f.stream_position().map_err(|e| e.to_string())?;
                    if pos + n > size {
                        return Err("Повреждён массив GGUF".into());
                    }
                    f.seek(SeekFrom::Current(n as i64)).map_err(|e| e.to_string())?;
                } else {
                    for _ in 0..count {
                        value(f, size, sub, false, depth + 1)?;
                    }
                }
                Value::Null
            }
            _ => return Err("Неизвестный тип GGUF".into()),
        })
    }
    const TAILS: [&str; 8] = ["block_count", "embedding_length", "attention.head_count", "attention.head_count_kv",
                              "attention.key_length", "attention.value_length", "expert_count", "context_length"];
    let mut out = Map::new();
    for _ in 0..count {
        let key = string(&mut f, size, true)?;
        let kind = u32::from_le_bytes(rd::<4>(&mut f)?);
        let keep = key.starts_with("general.") || key.starts_with("split.") || TAILS.iter().any(|t| key.ends_with(&format!(".{t}")));
        let v = value(&mut f, size, kind, keep, 0)?;
        if keep && !v.is_null() {
            out.insert(key, v);
        }
        if f.stream_position().map_err(|e| e.to_string())? > 128 * 1024 * 1024 {
            return Err("Слишком большой заголовок GGUF".into());
        }
    }
    out.insert("file_bytes".into(), json!(size));
    Ok(out)
}

const CACHE_TYPES: [&str; 16] = ["", "f16", "f32", "bf16", "q8_0", "q4_0", "q4_1", "q5_0", "q5_1", "iq4_nl", "q8", "q4", "q2", "turbo4", "turbo3", "turbo2"];

fn extra_defaults() -> Map<String, Value> {
    json!({"engine": "llamacpp", "flash_attn": "", "cache_type_k": "", "cache_type_v": "", "batch": 0, "ubatch": 0, "parallel": 1,
           "mlock": false, "main_gpu": -1, "split_mode": "", "tensor_split": "", "seed": -1, "mmproj": "", "draft_model": "",
           "mtp": false, "draft_tokens": 0, "reasoning": "", "cache_ram_mib": -1, "vram_margin_mib": 0, "experts": "",
           "idle_ttl_s": 0, "extra": {}})
    .as_object()
    .unwrap()
    .clone()
}

/// `tiered_profile`: проверенный профиль запуска.
pub fn profile(raw: &Value) -> Result<Map<String, Value>, String> {
    let raw = raw.as_object().ok_or("Профиль должен быть объектом")?;
    let threads = (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) / 2).max(1);
    let base = json!({"model_path": "", "exe": "", "port": 1237, "context": 4096, "gpu_layers": -1, "gpu_gib": 8.0,
                      "ram_gib": 16.0, "disk_offload": true, "cpu_experts": false, "moe_cache_mib": 0, "threads": threads,
                      "alias": "blackfox-local"});
    let mut p = base.as_object().unwrap().clone();
    let extra = extra_defaults();
    if raw.keys().any(|k| !p.contains_key(k) && !extra.contains_key(k)) {
        return Err("Неизвестные поля профиля".into());
    }
    p.extend(extra.clone());
    p.extend(raw.clone());
    let ex = engines::check_extra(&p["extra"])?;
    p.insert("extra".into(), Value::Object(ex));
    let ranges: [(&str, i64, i64); 14] = [("port", 1024, 65535), ("context", 512, 262144), ("gpu_layers", -1, 1024), ("threads", 1, 256),
        ("moe_cache_mib", 0, 1048576), ("batch", 0, 65536), ("ubatch", 0, 65536), ("parallel", 1, 64), ("main_gpu", -1, 15),
        ("seed", -1, (1i64 << 32) - 1), ("draft_tokens", 0, 64), ("cache_ram_mib", -1, 1048576), ("vram_margin_mib", 0, 65536),
        ("idle_ttl_s", 0, 86400)];
    for (k, lo, hi) in ranges {
        match p[k].as_i64().filter(|_| p[k].is_i64() || p[k].is_u64()) {
            Some(v) if (lo..=hi).contains(&v) => {}
            _ => return Err(format!("{k}: целое вне диапазона")),
        }
    }
    for k in ["gpu_gib", "ram_gib"] {
        match p[k].as_f64() {
            Some(v) if v.is_finite() && (0.0..=4096.0).contains(&v) => {}
            _ => return Err(format!("{k}: некорректный бюджет GiB")),
        }
    }
    for k in ["disk_offload", "cpu_experts", "mlock", "mtp"] {
        if !p[k].is_boolean() {
            return Err(format!("{k}: нужен boolean"));
        }
    }
    for k in ["model_path", "exe", "alias", "mmproj", "draft_model", "tensor_split"] {
        match p[k].as_str() {
            Some(s) if s.len() <= 2000 && !s.contains('\0') => {}
            _ => return Err(format!("{k}: неверная строка")),
        }
    }
    if !Regex::new(r"^[\w.\-]{1,80}$").unwrap().is_match(p["alias"].as_str().unwrap()) {
        return Err("alias: 1–80 букв, цифр, точек, дефисов".into());
    }
    let ids: Vec<&str> = ENGINES.iter().map(|e| e.id).collect();
    let allowed: [(&str, &[&str]); 7] = [("engine", &ids), ("flash_attn", &["", "on", "off", "auto"]), ("cache_type_k", &CACHE_TYPES),
        ("cache_type_v", &CACHE_TYPES), ("split_mode", &["", "none", "layer", "row", "tensor", "graph"]),
        ("reasoning", &["", "on", "off", "auto"]), ("experts", &["", "ram", "ssd", "auto"])];
    for (k, list) in allowed {
        match p[k].as_str() {
            Some(s) if list.contains(&s) => {}
            _ => return Err(format!("{k}: недопустимое значение")),
        }
    }
    let ts = p["tensor_split"].as_str().unwrap();
    if !ts.is_empty() && !Regex::new(r"^\d+(\.\d+)?(,\d+(\.\d+)?){0,15}$").unwrap().is_match(ts) {
        return Err("tensor_split: доли через запятую, например 70,30".into());
    }
    let eng = engines::engine(p["engine"].as_str().unwrap()).unwrap();
    let mut unsupported: Vec<String> = extra
        .iter()
        .filter(|(k, d)| k.as_str() != "engine" && k.as_str() != "extra" && p[k.as_str()] != **d && !eng.params.contains(&k.as_str()))
        .map(|(k, _)| k.clone())
        .collect();
    if eng.id != "llamacpp" && eng.id != "ik_llama" {
        for k in ["cpu_experts", "moe_cache_mib"] {
            if super::truthy(&p[k]) {
                unsupported.push(k.into());
            }
        }
    }
    if !unsupported.is_empty() {
        return Err(format!("{} не поддерживает: {}", eng.title, unsupported.join(", ")));
    }
    Ok(p)
}

fn s<'a>(p: &'a Map<String, Value>, k: &str) -> &'a str {
    p[k].as_str().unwrap_or("")
}
fn i(p: &Map<String, Value>, k: &str) -> i64 {
    p[k].as_i64().unwrap_or(0)
}
fn f(p: &Map<String, Value>, k: &str) -> f64 {
    p[k].as_f64().unwrap_or(0.0)
}
fn b(p: &Map<String, Value>, k: &str) -> bool {
    p[k].as_bool().unwrap_or(false)
}

fn in_models(node: &HubNode, value: &str) -> PathBuf {
    let p = PathBuf::from(value);
    let p = if p.is_absolute() { p } else { node.models_dir().join(p) };
    p.canonicalize().unwrap_or(p)
}

/// `_model_file`: дополнительный файл модели — только .gguf из каталога моделей.
fn model_file(node: &HubNode, value: &str, what: &str) -> Result<String, String> {
    let p = in_models(node, value);
    let base = node.models_dir().canonicalize().unwrap_or_else(|_| node.models_dir().to_path_buf());
    let gguf = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf"));
    if !gguf || !p.is_file() || !p.starts_with(&base) {
        return Err(format!("{what}: нужен .gguf из каталога моделей"));
    }
    Ok(p.to_string_lossy().into_owned())
}

/// `_engine_command`.
fn engine_command(node: &HubNode, p: &Map<String, Value>, exe: &str, model: &Path, ngl: i64) -> Result<Vec<String>, String> {
    let (engine, port, ctx) = (s(p, "engine"), i(p, "port").to_string(), i(p, "context").to_string());
    let pairs = |table: &[(&str, &str, Value)]| -> Vec<String> {
        let mut out = vec![];
        for (k, flag, unset) in table {
            if &p[*k] != unset {
                out.push(flag.to_string());
                out.push(super::py_str(&p[*k]));
            }
        }
        out
    };
    let m = model.to_string_lossy().into_owned();
    let mut cmd: Vec<String>;
    if engine == "llamacpp" || engine == "ik_llama" {
        cmd = [exe, "-m", &m, "--host", "127.0.0.1", "--port", &port, "-c", &ctx, "-ngl", &ngl.to_string(), "-t",
               &i(p, "threads").to_string(), "-np", &i(p, "parallel").to_string(), "--alias", s(p, "alias")]
            .iter()
            .map(|x| x.to_string())
            .collect();
        if !b(p, "disk_offload") {
            cmd.push("--no-mmap".into());
        }
        cmd.extend(pairs(&[("flash_attn", "--flash-attn", json!("")), ("cache_type_k", "--cache-type-k", json!("")),
            ("cache_type_v", "--cache-type-v", json!("")), ("split_mode", "--split-mode", json!("")),
            ("tensor_split", "--tensor-split", json!("")), ("reasoning", "--reasoning", json!("")), ("batch", "--batch-size", json!(0)),
            ("ubatch", "--ubatch-size", json!(0)), ("main_gpu", "--main-gpu", json!(-1)), ("seed", "--seed", json!(-1)),
            ("cache_ram_mib", "--cache-ram", json!(-1))]));
        if b(p, "mlock") {
            cmd.push("--mlock".into());
        }
        if !s(p, "mmproj").is_empty() {
            cmd.extend(["--mmproj".into(), model_file(node, s(p, "mmproj"), "mmproj")?]);
        }
        if !s(p, "draft_model").is_empty() {
            cmd.extend(["--model-draft".into(), model_file(node, s(p, "draft_model"), "draft_model")?]);
        }
    } else if engine == "rustingstrata" {
        cmd = [exe, "serve", "--model", &m, "--gpu", "--addr", &format!("127.0.0.1:{port}"), "--ctx", &ctx, "--alias", s(p, "alias"),
               "--threads", &i(p, "threads").to_string(), "--parallel", &i(p, "parallel").to_string()]
            .iter()
            .map(|x| x.to_string())
            .collect();
        cmd.extend(pairs(&[("cache_type_k", "--k", json!("")), ("cache_type_v", "--v", json!("")), ("tensor_split", "--split", json!("")),
            ("cache_ram_mib", "--cache-ram", json!(-1)), ("vram_margin_mib", "--vram-margin", json!(0)), ("idle_ttl_s", "--auto-unload", json!(0))]));
        if b(p, "mtp") {
            cmd.push("--mtp".into());
            if i(p, "draft_tokens") > 0 {
                cmd.push(i(p, "draft_tokens").to_string());
            }
        }
        if !s(p, "mmproj").is_empty() {
            cmd.extend(["--mmproj".into(), model_file(node, s(p, "mmproj"), "mmproj")?]);
        }
        if !s(p, "draft_model").is_empty() {
            cmd.extend(["--draft-model".into(), model_file(node, s(p, "draft_model"), "draft_model")?]);
        }
    } else {
        cmd = [exe, "-m", &m, "--host", "127.0.0.1", "--port", &port, "--n-ctx", &ctx].iter().map(|x| x.to_string()).collect();
        if f(p, "gpu_gib") > 0.0 {
            cmd.extend(["--vram-budget".into(), format!("{}", f(p, "gpu_gib"))]);
        }
        cmd.extend(pairs(&[("experts", "--experts", json!("")), ("tensor_split", "--gpu-split", json!(""))]));
        if ["on", "off"].contains(&s(p, "reasoning")) {
            cmd.extend(["--reasoning".into(), s(p, "reasoning").into()]);
        }
        if b(p, "mtp") {
            cmd.push("--mtp".into());
            if i(p, "draft_tokens") > 0 {
                cmd.extend(["--draft".into(), i(p, "draft_tokens").to_string()]);
            }
        }
        if !s(p, "mmproj").is_empty() {
            cmd.extend(["--mmproj".into(), model_file(node, s(p, "mmproj"), "mmproj")?]);
        }
    }
    Ok(cmd)
}

/// `tiered_plan`.
pub fn plan(node: &HubNode, raw: &Value) -> Result<Value, String> {
    let p = profile(raw)?;
    let engine = s(&p, "engine").to_string();
    if engine == "exllamav3" {
        return Err("ExLlamaV3 (TabbyAPI): запуск через bf-agent не перенесён".into());
    }
    let llama = engine == "llamacpp" || engine == "ik_llama";
    let model = in_models(node, s(&p, "model_path"));
    let is_gguf = model.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf"));
    if !is_gguf || !model.is_file() {
        return Err("GGUF-файл не найден на выбранном узле".into());
    }
    let why = engines::gguf_file_problem(&model);
    if !why.is_empty() {
        return Err(why);
    }
    let exe_given = s(&p, "exe");
    let exe = if exe_given.is_empty() { engines::find_engine(node, &engine) } else { Some(PathBuf::from(exe_given)) };
    let exe = match exe.filter(|e| e.is_file()) {
        Some(e) => e.canonicalize().unwrap_or(e),
        None if engine == "llamacpp" => return Err("llama-server не найден: укажите путь к исполняемому файлу".into()),
        None => {
            let e = engines::engine(&engine).unwrap();
            return Err(format!("{} не найден: установите движок или укажите путь к {}", e.title, e.bin));
        }
    };
    if node.no_shell() {
        let why = super::actions::no_shell_check(node, &exe, "127.0.0.1", &model, &engine);
        if !why.is_empty() {
            return Err(why);
        }
    }
    let meta = gguf_metadata(&model)?;
    let mut parts = vec![model.clone()];
    let name = model.file_name().unwrap().to_string_lossy().into_owned();
    if let Some(c) = Regex::new(r"(?i)^(.+)-(\d{5})-of-(\d{5})\.gguf$").unwrap().captures(&name) {
        if c[2].parse::<u32>().unwrap_or(0) != 1 {
            return Err("Выберите первый шард GGUF (00001)".into());
        }
        let count: u32 = c[3].parse().unwrap_or(0);
        if !(1..=256).contains(&count) {
            return Err("Некорректное число шардов".into());
        }
        parts = (1..=count).map(|k| model.with_file_name(format!("{}-{k:05}-of-{count:05}.gguf", &c[1]))).collect();
        if parts.iter().any(|f| !f.is_file()) {
            return Err("Не хватает шардов GGUF".into());
        }
        for f in &parts[1..] {
            let why = engines::gguf_file_problem(f);
            if !why.is_empty() {
                return Err(format!("Шард {}: {why}", f.file_name().unwrap().to_string_lossy()));
            }
        }
    } else if meta.get("split.count").and_then(Value::as_i64).unwrap_or(1) > 1 {
        return Err("Шардированная модель должна сохранять имена 00001-of-000NN.gguf".into());
    }
    let gib = 1024f64.powi(3);
    let weights = parts.iter().map(|f| std::fs::metadata(f).map(|m| m.len()).unwrap_or(0)).sum::<u64>() as f64 / gib;
    let arch = meta.get("general.architecture").and_then(Value::as_str).unwrap_or("unknown").to_string();
    let mi = |k: &str| meta.get(&format!("{arch}.{k}")).and_then(Value::as_i64).unwrap_or(0);
    let layers = mi("block_count");
    if !(1..=1024).contains(&layers) {
        return Err("В GGUF нет корректного block_count; автоматическое размещение невозможно".into());
    }
    let (emb, heads) = (mi("embedding_length"), mi("attention.head_count"));
    let kvheads = if mi("attention.head_count_kv") > 0 { mi("attention.head_count_kv") } else { heads };
    let head = if heads > 0 { emb / heads } else { 128 };
    let key = if mi("attention.key_length") > 0 { mi("attention.key_length") } else { head };
    let val = if mi("attention.value_length") > 0 { mi("attention.value_length") } else { head };
    let kv = 2.0 * layers as f64 * i(&p, "context") as f64 * kvheads.max(1) as f64 * (key + val) as f64 / gib;
    let kv_known = ["llama", "qwen2", "qwen3", "mistral"].contains(&arch.as_str()) && [emb, heads, kvheads, key, val].iter().all(|v| *v > 0);
    let kv_metric = json!({"value": if kv_known { json!((kv * gib) as i64) } else { Value::Null },
        "quality": if kv_known { "estimated" } else { "unavailable" }, "unit": "bytes", "scope": "model_plan",
        "observed_at": bf_proto::unix_now(), "source": "full attention, K=f16 and V=f16, no padding or allocator overhead",
        "tokens": i(&p, "context"), "layers": layers, "kv_heads": kvheads, "k_dim": key, "v_dim": val, "k_bytes": 2, "v_bytes": 2});
    let layer_size = weights / (layers + 1) as f64;
    let moe = i(&p, "moe_cache_mib") as f64;
    let auto = ((f(&p, "gpu_gib") - moe / 1024.0 - 1.0 - kv).max(0.0) / layer_size.max(0.001)) as i64;
    let auto = auto.clamp(0, layers + 1);
    let ngl = if i(&p, "gpu_layers") == -1 { auto } else { i(&p, "gpu_layers").min(layers + 1) };
    let gpu = layer_size * ngl as f64;
    let host = (weights - gpu).max(0.0);
    let disk = if b(&p, "disk_offload") { (host - f(&p, "ram_gib")).max(0.0) } else { 0.0 };
    let mut warnings = vec!["Оценка: KV-кеш и служебные буферы зависят от архитектуры. Бюджет ОЗУ — цель планировщика, не жёсткий лимит процесса.".to_string()];
    if !llama {
        warnings = vec![format!("Слои и эксперты размещает сам движок {}; расчёт — ориентир по размеру весов.", engines::engine(&engine).unwrap().title)];
    } else if b(&p, "disk_offload") {
        warnings.push("GGUF отображается через mmap. ОС читает страницы с диска по запросу и управляет кешем ОЗУ. Для активной подкачки нужен SSD; скорость может резко снизиться.".into());
    } else if host + kv + 1.0 > f(&p, "ram_gib") {
        return Err("Недостаточно бюджета ОЗУ: включите дисковый режим, уменьшите контекст или выберите меньшую модель".into());
    }
    if moe > 0.0 && !b(&p, "cpu_experts") {
        return Err("Кеш экспертов GPU требует CPU experts".into());
    }
    if moe / 1024.0 > f(&p, "gpu_gib") {
        return Err("Кеш экспертов превышает бюджет GPU".into());
    }
    if b(&p, "cpu_experts") {
        warnings.push("CPU experts меняет распределение MoE; показанная оценка слоёв приблизительна.".into());
        if mi("expert_count") == 0 {
            return Err("CPU experts доступен только для MoE-моделей".into());
        }
    }
    let mut cmd = engine_command(node, &p, &exe.to_string_lossy(), &model, ngl)?;
    if b(&p, "cpu_experts") {
        cmd.push("--cpu-moe".into());
    }
    if moe > 0.0 {
        cmd.extend(["--moe-cache-mib".into(), i(&p, "moe_cache_mib").to_string()]);
    }
    let ex = p["extra"].as_object().cloned().unwrap_or_default();
    if !ex.is_empty() {
        if node.no_shell() {
            return Err(format!("{}: свои параметры движка недоступны", super::actions::NO_SHELL_ERROR));
        }
        let opts = engines::options(node, &engine, Some(Path::new(&cmd[0])))?;
        cmd = engines::apply_extra(&cmd, &ex, &opts)?;
    }
    let r2 = |x: f64| (x * 100.0).round() / 100.0;
    let port = i(&p, "port");
    Ok(json!({"profile": p, "command": cmd, "engine": if engine == "llamacpp" { "llama.cpp".to_string() } else { engine.clone() },
              "architecture": arch, "layers": layers, "gpu_layers": ngl, "weights_gib": r2(weights), "kv_estimate_gib": r2(kv),
              "kv_estimate": kv_metric, "placement": {"gpu_gib": r2(gpu), "ram_gib": r2(host.min(f(&p, "ram_gib"))), "disk_gib": r2(disk)},
              "mmap": b(&p, "disk_offload"), "warnings": warnings, "endpoint": format!("http://127.0.0.1:{port}/v1")}))
}

/// `tiered_status`.
pub fn status(node: &HubNode) -> Value {
    let mut out = vec![];
    for (_, r) in node.runtime.runs.lock().unwrap().iter_mut() {
        let pid = r["pid"].as_u64().unwrap_or(0) as u32;
        if r["state"] != "stopped" && r["state"] != "error" && !node.host.alive(pid) {
            let code = node.host.exit_code(pid).unwrap_or(0);
            r["state"] = json!(if code != 0 { "error" } else { "stopped" });
            r["error"] = json!(if code != 0 { format!("Движок завершился с кодом {code}") } else { String::new() });
        }
        out.push(r.clone());
    }
    let def = engines::find_llama_server(node).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    json!({"engine_found": !def.is_empty(), "default_exe": def, "runs": out, "engines": engines::status(node),
           "backend": "BlackFox GGUF loader / llama.cpp", "disk_mode": "mmap / OS page cache"})
}

fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
        && std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(150)).is_err()
}

/// `tiered_start`: прежний запуск на том же порту выгружается; порт занят чужой программой — берётся следующий.
pub fn start(node: &Arc<HubNode>, raw: &Value) -> Result<Value, String> {
    let mut plan_v = plan(node, raw)?;
    let want = plan_v["profile"]["port"].as_i64().unwrap_or(1237) as u16;
    let mut note = String::new();
    let own_alive = node.runtime.runs.lock().unwrap().get(&want).and_then(|r| r["pid"].as_u64()).is_some_and(|p| node.host.alive(p as u32));
    if own_alive {
        stop(node, Some(&json!(want)))?;
        note = format!("прежняя модель на порту {want} выгружена");
    }
    let mut port = want;
    if !port_free(port) {
        std::thread::sleep(Duration::from_secs(if note.is_empty() { 2 } else { 5 }));
        if !port_free(port) {
            port = (want.saturating_add(1)..=65535).find(|p| port_free(*p)).ok_or("нет свободного порта")?;
            note = format!("порт {want} занят другой программой — модель запущена на порту {port}");
            let mut r = raw.clone();
            r["port"] = json!(port);
            plan_v = plan(node, &r)?;
        }
    }
    let mut result = launch(node, plan_v)?;
    result["port"] = json!(port);
    result["port_note"] = json!(note);
    Ok(result)
}

fn launch(node: &Arc<HubNode>, mut plan_v: Value) -> Result<Value, String> {
    let p = plan_v["profile"].as_object().cloned().unwrap_or_default();
    let mut cmd: Vec<String> = serde_json::from_value(plan_v["command"].clone()).unwrap_or_default();
    let exe = PathBuf::from(&cmd[0]);
    let llama = ["llamacpp", "ik_llama"].contains(&s(&p, "engine"));
    let mut env = engines::clean_env();
    if s(&p, "engine") == "rustingstrata" {
        env.push(("STRATA_NO_UPDATE_CHECK".into(), "1".into()));
    }
    if llama {
        let help = {
            let cached = node.runtime.help.lock().unwrap().get(&exe).cloned();
            match cached {
                Some(h) => h,
                None => {
                    let o = node.host.run(&[cmd[0].clone(), "--help".into()], Duration::from_secs(15), None, Some(env.clone()), None);
                    let h = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
                    if !(o.code == 0 || h.contains("--port")) {
                        return Err("llama-server не запускается: проверьте DLL и совместимость сборки".into());
                    }
                    node.runtime.help.lock().unwrap().insert(exe.clone(), h.clone());
                    h
                }
            }
        };
        if help.contains("--load-mode") {
            cmd.retain(|a| a != "--no-mmap" && a != "--mlock");
            let mode = match (b(&p, "disk_offload"), b(&p, "mlock")) {
                (_, true) => "mlock",
                (true, false) => "mmap",
                (false, false) => "load",
            };
            cmd.extend(["--load-mode".into(), mode.into()]);
        } else if !b(&p, "disk_offload") && !help.contains("--no-mmap") {
            return Err("Эта сборка не поддерживает управление mmap".into());
        }
        if b(&p, "disk_offload") {
            if help.contains("--lazy-mode") {
                cmd.extend(["--lazy-mode".into(), "on".into()]);
            }
            if help.contains("--no-repack") {
                cmd.push("--no-repack".into());
            }
        }
        if i(&p, "moe_cache_mib") > 0 && !help.contains("--moe-cache-mib") {
            return Err("Эта сборка не поддерживает кеш экспертов GPU".into());
        }
        if b(&p, "cpu_experts") && !help.contains("--cpu-moe") {
            return Err("Эта сборка llama.cpp не поддерживает --cpu-moe".into());
        }
        if Regex::new(r"--fit\s+[\[<{]").unwrap().is_match(&help) || help.contains("--fit on|off") {
            cmd.extend(["--fit".into(), "off".into()]);
        }
        for flag in ["--flash-attn", "--cache-type-k", "--cache-type-v", "--split-mode", "--tensor-split", "--reasoning",
                     "--batch-size", "--ubatch-size", "--main-gpu", "--seed", "--cache-ram", "--mlock", "--mmproj", "--model-draft"] {
            if cmd.iter().any(|a| a == flag) && !help.contains(flag) {
                return Err(format!("Эта сборка движка не поддерживает {flag}"));
            }
        }
    }
    plan_v["command"] = json!(cmd);
    let mut sys = sysinfo::System::new().map_err(|e| e.to_string())?;
    sys.refresh_memory();
    let gb = 1024f64.powi(3);
    let available = sys.available_memory() as f64 / gb;
    let ram_part = if b(&p, "disk_offload") { 0.0 } else { plan_v["placement"]["ram_gib"].as_f64().unwrap_or(0.0) };
    let required = ram_part + plan_v["kv_estimate_gib"].as_f64().unwrap_or(0.0) + 1.0;
    if sys.total_memory() > 0 && required > available {
        return Err(format!("Недостаточно свободной ОЗУ для кеша и буферов: нужно примерно {required:.1} GiB, доступно {available:.1} GiB"));
    }
    let logs = super::local_data().join("BlackFox").join("runtime").join("logs");
    let _ = std::fs::create_dir_all(&logs);
    let port = i(&p, "port");
    let log = logs.join(format!("model-{port}.log"));
    let _ = std::fs::write(&log, b"");
    let pid = node.host.spawn(&cmd, None, &log, Some(env)).map_err(|e| e.to_string())?;
    let mut pub_plan = plan_v.clone();
    if let Some(o) = pub_plan.as_object_mut() {
        o.remove("process");
    }
    let run = json!({"engine": s(&p, "engine"), "port": port, "pid": pid, "state": "loading", "model": s(&p, "alias"),
                     "endpoint": plan_v["endpoint"], "started": bf_proto::unix_now(), "error": "", "plan": pub_plan});
    node.runtime.runs.lock().unwrap().insert(port as u16, run);
    watch(node, port as u16, pid);
    Ok(status(node))
}

/// `_tiered_watch` (упрощённо): ждать, пока движок ответит списком моделей, — тогда `ready`.
fn watch(node: &Arc<HubNode>, port: u16, pid: u32) {
    let w = Arc::downgrade(node);
    std::thread::spawn(move || {
        for _ in 0..1800 {
            std::thread::sleep(Duration::from_secs(1));
            let Some(n) = w.upgrade() else { return };
            if !n.host.alive(pid) {
                return;
            }
            let mut runs = n.runtime.runs.lock().unwrap();
            let Some(r) = runs.get_mut(&port).filter(|r| r["pid"].as_u64() == Some(pid as u64)) else { return };
            if r["state"] != "loading" {
                return;
            }
            drop(runs);
            if super::llm::probe(port, "/v1/models").is_some() {
                if let Some(r) = n.runtime.runs.lock().unwrap().get_mut(&port) {
                    r["state"] = json!("ready");
                }
                n.hello_soon();
                return;
            }
        }
    });
}

/// `tiered_stop`.
pub fn stop(node: &HubNode, port: Option<&Value>) -> Result<Value, String> {
    let port = port.and_then(super::py_int).ok_or("Этот процесс не запускался загрузчиком BlackFox")? as u16;
    let pid = {
        let runs = node.runtime.runs.lock().unwrap();
        let r = runs.get(&port).ok_or("Этот процесс не запускался загрузчиком BlackFox")?;
        r["pid"].as_u64().unwrap_or(0) as u32
    };
    Ok(stop_pid(node, port, pid))
}

/// Живые запуски для управляемого доступа. `managed_instance` принадлежит одному запуску: новая модель на том же порту
/// получает новый id, и прежнее подтверждение остановки к ней не относится.
pub fn managed_runs(node: &HubNode) -> Vec<Value> {
    let mut runs = node.runtime.runs.lock().unwrap();
    runs.iter_mut()
        .filter(|(_, r)| r["pid"].as_u64().is_some_and(|p| node.host.alive(p as u32)))
        .map(|(port, r)| {
            if r["managed_instance"].is_null() {
                r["managed_instance"] = json!(super::managed::new_id());
            }
            let model = [&r["model"], &r["plan"]["profile"]["model_path"]].into_iter().find_map(|v| v.as_str().filter(|s| !s.is_empty()));
            let name = Path::new(model.unwrap_or("")).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            json!({"instance": r["managed_instance"], "model": name, "port": port, "state": r["state"]})
        })
        .collect()
}

/// Остановить именно этот запуск; None — он уже остановлен или заменён.
pub fn stop_instance(node: &HubNode, instance: &str) -> Option<Value> {
    let (port, pid) = {
        let runs = node.runtime.runs.lock().unwrap();
        let (port, r) = runs.iter().find(|(_, r)| r["managed_instance"] == instance)?;
        (*port, r["pid"].as_u64().map(|p| p as u32).filter(|p| node.host.alive(*p))?)
    };
    Some(stop_pid(node, port, pid))
}

fn stop_pid(node: &HubNode, port: u16, pid: u32) -> Value {
    if node.host.alive(pid) {
        node.host.kill_tree(pid);
    }
    if let Some(r) = node.runtime.runs.lock().unwrap().get_mut(&port).filter(|r| r["pid"] == pid) {
        r["state"] = json!("stopped");
    }
    for _ in 0..25 {
        if port_free(port) {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    json!({"port": port, "state": "stopped"})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gguf(path: &Path, kv: &[(&str, u32, Vec<u8>)]) {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend((kv.len() as u64).to_le_bytes());
        for (k, t, v) in kv {
            b.extend((k.len() as u64).to_le_bytes());
            b.extend(k.as_bytes());
            b.extend(t.to_le_bytes());
            b.extend(v);
        }
        std::fs::write(path, b).unwrap();
    }

    fn st(s: &str) -> Vec<u8> {
        let mut v = (s.len() as u64).to_le_bytes().to_vec();
        v.extend(s.as_bytes());
        v
    }

    #[test]
    fn metadata_and_profile() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("m.gguf");
        let mut arr = 4u32.to_le_bytes().to_vec();
        arr.extend(3u64.to_le_bytes());
        arr.extend([0u8; 12]);
        gguf(&p, &[("general.architecture", 8, st("llama")), ("llama.block_count", 4, 32u32.to_le_bytes().to_vec()),
                   ("tokenizer.ggml.scores", 9, arr), ("llama.embedding_length", 4, 4096u32.to_le_bytes().to_vec())]);
        let m = gguf_metadata(&p).unwrap();
        assert_eq!(m["general.architecture"], "llama");
        assert_eq!(m["llama.block_count"], 32);
        assert!(m.get("tokenizer.ggml.scores").is_none());
        std::fs::write(d.path().join("bad.gguf"), b"GGUF\x09\0\0\0").unwrap();
        assert!(gguf_metadata(&d.path().join("bad.gguf")).is_err());

        assert!(profile(&json!({"model_path": "m.gguf"})).is_ok());
        for bad in [json!({"nope": 1}), json!({"port": 80}), json!({"context": 1.5}), json!({"alias": "a b"}),
                    json!({"engine": "x"}), json!({"disk_offload": 1}), json!({"engine": "questwend", "batch": 8}),
                    json!({"extra": {"--host": "0.0.0.0"}})] {
            assert!(profile(&bad).is_err(), "{bad}");
        }
    }
}
