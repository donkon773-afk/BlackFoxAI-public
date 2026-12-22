//! Планировщик окна контекста (context_budget.py): чтение заголовка GGUF, оценка размера KV, профиль исполнения
//! и решение для одного запроса.
//!
//! Каждое число несёт происхождение: размер KV, посчитанный здесь, — `estimated` (не замер железа); свободная
//! память — то, что измерил вызывающий. Неподдержанные схемы внимания (скользящее окно, MLA, гибридные/рекуррентные)
//! дают `unavailable` с причиной вместо неверной формулы. Планировщик сам не обрезает и не пересказывает.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::control::{ControlError, COMPRESSION_POLICIES};

fn bad(message: &str) -> ControlError {
    ControlError::new("INVALID_REQUEST", message)
}

type R<T> = Result<T, ControlError>;

// ---- GGUF (v2/v3, little-endian) ------------------------------------------------------------------------------

const UINT8: u32 = 0;
const INT8: u32 = 1;
const UINT16: u32 = 2;
const INT16: u32 = 3;
const UINT32: u32 = 4;
const INT32: u32 = 5;
const FLOAT32: u32 = 6;
const BOOL: u32 = 7;
const STRING: u32 = 8;
const ARRAY: u32 = 9;
const UINT64: u32 = 10;
const INT64: u32 = 11;
const FLOAT64: u32 = 12;
const MAX_KV: u64 = 1 << 16;
const MAX_TENSORS: u64 = 1 << 20;
const MAX_KEY_BYTES: u64 = 1 << 16;
const SHORT_STRING: usize = 1024;
const SMALL_ARRAY: u64 = 4096;
const MAX_DEPTH: u32 = 4;
const SAMPLE_CHUNKS: u64 = 16;
const SAMPLE_BYTES: u64 = 64 * 1024;

fn scalar_size(t: u32) -> Option<u64> {
    Some(match t {
        UINT8 | INT8 | BOOL => 1,
        UINT16 | INT16 => 2,
        UINT32 | INT32 | FLOAT32 => 4,
        UINT64 | INT64 | FLOAT64 => 8,
        _ => return None,
    })
}

fn type_name(t: u32) -> &'static str {
    [
        "uint8", "int8", "uint16", "int16", "uint32", "int32", "float32", "bool", "string",
        "array", "uint64", "int64", "float64",
    ]
    .get(t as usize)
    .copied()
    .unwrap_or("")
}

fn scalar_value(t: u32, b: &[u8]) -> Value {
    let a = |n: usize| -> [u8; 8] {
        let mut x = [0u8; 8];
        x[..n].copy_from_slice(&b[..n]);
        x
    };
    match t {
        UINT8 => json!(b[0]),
        INT8 => json!(b[0] as i8),
        BOOL => json!(b[0] != 0),
        UINT16 => json!(u16::from_le_bytes([b[0], b[1]])),
        INT16 => json!(i16::from_le_bytes([b[0], b[1]])),
        UINT32 => json!(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        INT32 => json!(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        FLOAT32 => json!(f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64),
        UINT64 => json!(u64::from_le_bytes(a(8))),
        INT64 => json!(i64::from_le_bytes(a(8))),
        FLOAT64 => json!(f64::from_le_bytes(a(8))),
        _ => Value::Null,
    }
}

/// Последовательное чтение в пределах файла; каждый прочитанный байт идёт в хэш заголовка и открытые «отводы».
struct Reader {
    f: BufReader<File>,
    size: u64,
    pos: u64,
    digest: Sha256,
    taps: Vec<Sha256>,
}

impl Reader {
    fn read(&mut self, n: u64) -> R<Vec<u8>> {
        let trunc = || bad("GGUF: файл обрезан или повреждён");
        if self.pos.checked_add(n).is_none_or(|e| e > self.size) {
            return Err(trunc());
        }
        let mut buf = vec![0u8; n as usize];
        self.f.read_exact(&mut buf).map_err(|_| trunc())?;
        self.pos += n;
        self.digest.update(&buf);
        for t in self.taps.iter_mut() {
            t.update(&buf);
        }
        Ok(buf)
    }

    fn skip(&mut self, mut n: u64) -> R<()> {
        while n > 0 {
            let k = n.min(1 << 20);
            self.read(k)?;
            n -= k;
        }
        Ok(())
    }

    fn u32(&mut self) -> R<u32> {
        let b = self.read(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> R<u64> {
        let b = self.read(8)?;
        let mut x = [0u8; 8];
        x.copy_from_slice(&b);
        Ok(u64::from_le_bytes(x))
    }

    fn string(&mut self, limit: Option<u64>) -> R<Vec<u8>> {
        let n = self.u64()?;
        if limit.is_some_and(|l| n > l) || n > self.size - self.pos {
            return Err(bad("GGUF: недопустимая длина строки"));
        }
        self.read(n)
    }
}

/// -> (значение, хэш сырых байт массива). Массивы материализуются, только если малы и числовые.
fn read_value(r: &mut Reader, vtype: u32, depth: u32) -> R<(Value, Option<String>)> {
    if let Some(n) = scalar_size(vtype) {
        let b = r.read(n)?;
        return Ok((scalar_value(vtype, &b), None));
    }
    if vtype == STRING {
        let raw = r.string(None)?;
        if raw.len() <= SHORT_STRING {
            return Ok((json!(String::from_utf8_lossy(&raw)), None));
        }
        return Ok((
            json!({"string_bytes": raw.len(), "sha256": hex::encode(Sha256::digest(&raw))}),
            None,
        ));
    }
    if vtype != ARRAY || depth >= MAX_DEPTH {
        return Err(bad(&format!("GGUF: неизвестный тип значения {vtype}")));
    }
    r.taps.push(Sha256::new());
    let res = read_array(r, depth);
    let tap = r.taps.pop().unwrap_or_default();
    let (etype, count, values) = res?;
    let v = values.unwrap_or_else(|| json!({"array": type_name(etype), "length": count}));
    Ok((v, Some(hex::encode(tap.finalize()))))
}

fn read_array(r: &mut Reader, depth: u32) -> R<(u32, u64, Option<Value>)> {
    let etype = r.u32()?;
    let count = r.u64()?;
    let room = (r.size - r.pos) as u128;
    let out_of = || bad("GGUF: массив выходит за пределы файла");
    let values = if let Some(size) = scalar_size(etype) {
        if count as u128 * size as u128 > room {
            return Err(out_of());
        }
        if count <= SMALL_ARRAY {
            let b = r.read(count * size)?;
            Some(Value::Array(
                b.chunks(size as usize)
                    .map(|c| scalar_value(etype, c))
                    .collect(),
            ))
        } else {
            r.skip(count * size)?;
            None
        }
    } else if etype == STRING {
        if count as u128 * 8 > room {
            return Err(out_of());
        }
        for _ in 0..count {
            r.string(None)?;
        }
        None
    } else if etype == ARRAY {
        if count as u128 * 12 > room {
            return Err(out_of());
        }
        for _ in 0..count {
            read_value(r, ARRAY, depth + 1)?;
        }
        None
    } else {
        return Err(bad(&format!(
            "GGUF: неизвестный тип элемента массива {etype}"
        )));
    };
    Ok((etype, count, values))
}

/// Имя класса ошибки ОС, как его назвал бы Python.
pub fn os_error_name(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NotFound => "FileNotFoundError",
        K::PermissionDenied => "PermissionError",
        K::IsADirectory => "IsADirectoryError",
        K::NotADirectory => "NotADirectoryError",
        _ => "OSError",
    }
}

/// `read_gguf_metadata(path)`: все пары метаданных и описания тензоров, без данных тензоров.
pub fn read_gguf_metadata(path: &str) -> R<Value> {
    let unavailable =
        |e: &std::io::Error| bad(&format!("GGUF: файл недоступен ({})", os_error_name(e)));
    let size = std::fs::metadata(path).map_err(|e| unavailable(&e))?.len();
    let f = File::open(path).map_err(|e| unavailable(&e))?;
    let mut r = Reader {
        f: BufReader::new(f),
        size,
        pos: 0,
        digest: Sha256::new(),
        taps: vec![],
    };
    if size < 24 || r.read(4)? != b"GGUF" {
        return Err(bad("Не GGUF-файл"));
    }
    let version = r.u32()?;
    if version != 2 && version != 3 {
        return Err(bad(&if version == 0x0200_0000 || version == 0x0300_0000 {
            "GGUF: big-endian файлы не поддерживаются".to_string()
        } else {
            format!("GGUF: версия {version} не поддерживается (нужна 2 или 3)")
        }));
    }
    let tensor_count = r.u64()?;
    let kv_count = r.u64()?;
    if kv_count > MAX_KV
        || kv_count * 13 > size
        || tensor_count > MAX_TENSORS
        || tensor_count * 24 > size
    {
        return Err(bad("GGUF: недопустимое число записей заголовка"));
    }
    let (mut metadata, mut digests) = (Map::new(), Map::new());
    for _ in 0..kv_count {
        let key = String::from_utf8_lossy(&r.string(Some(MAX_KEY_BYTES))?).into_owned();
        let t = r.u32()?;
        let (value, arr) = read_value(&mut r, t, 0)?;
        metadata.insert(key.clone(), value);
        if let Some(a) = arr {
            digests.insert(key, json!(a));
        }
    }
    let mut types: std::collections::BTreeMap<u32, u64> = Default::default();
    for _ in 0..tensor_count {
        r.string(Some(MAX_KEY_BYTES))?;
        let n_dims = r.u32()?;
        if n_dims > 8 {
            return Err(bad("GGUF: недопустимая размерность тензора"));
        }
        r.skip(8 * n_dims as u64)?;
        let ttype = r.u32()?;
        r.u64()?;
        *types.entry(ttype).or_default() += 1;
    }
    let header_bytes = r.pos;
    let align = metadata
        .get("general.alignment")
        .and_then(Value::as_i64)
        .filter(|a| *a > 0 && *a <= 1 << 20)
        .unwrap_or(32) as u64;
    let data_offset = header_bytes.div_ceil(align) * align;
    let mut sample = Sha256::new();
    sample.update(size.to_string().as_bytes());
    let region = size as i128 - data_offset as i128;
    if region > 0 {
        let region = region as u64;
        let chunk = SAMPLE_BYTES.min(region);
        let step = (region - chunk) as f64 / (SAMPLE_CHUNKS - 1).max(1) as f64;
        let n = if region > chunk { SAMPLE_CHUNKS } else { 1 };
        let mut buf = vec![0u8; chunk as usize];
        for i in 0..n {
            let off = data_offset + (i as f64 * step) as u64;
            r.f.seek(SeekFrom::Start(off))
                .map_err(|_| bad("GGUF: файл обрезан или повреждён"))?;
            let got = read_up_to(&mut r.f, &mut buf);
            sample.update(&buf[..got]);
        }
    }
    let tensor_types: Map<String, Value> = types
        .iter()
        .map(|(k, v)| (k.to_string(), json!(v)))
        .collect();
    let arch = metadata
        .get("general.architecture")
        .cloned()
        .unwrap_or(Value::Null);
    Ok(
        json!({"metadata": metadata, "array_digests": digests, "tensor_count": tensor_count,
        "tensor_types": tensor_types, "file_bytes": size, "version": version, "header_bytes": header_bytes,
        "header_digest": hex::encode(r.digest.finalize()),
        "weights_sample_digest": if region > 0 { json!(hex::encode(sample.finalize())) } else { Value::Null },
        "file_digest": null, "architecture": arch}),
    )
}

fn read_up_to(f: &mut impl Read, buf: &mut [u8]) -> usize {
    let mut got = 0;
    while got < buf.len() {
        match f.read(&mut buf[got..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    got
}

/// `gguf_fingerprint(info)`: {'fingerprint', 'method'}.
pub fn gguf_fingerprint(info: &Value) -> Value {
    let full = info
        .get("file_digest")
        .filter(|v| crate::util::truthy(Some(v)));
    let method = if full.is_some() {
        "gguf_header+file_sha256"
    } else {
        "gguf_header+weights_sample"
    };
    let body = json!({"header": info["header_digest"], "bytes": info["file_bytes"],
        "weights": full.cloned().unwrap_or_else(|| info.get("weights_sample_digest").cloned().unwrap_or(Value::Null))});
    json!({"fingerprint": crate::control::digest(&body), "method": method})
}

fn md(meta: Option<&Value>) -> Map<String, Value> {
    match meta {
        Some(Value::Object(m)) => match m.get("metadata") {
            Some(Value::Object(x)) => x.clone(),
            _ => m.clone(),
        },
        _ => Map::new(),
    }
}

fn int_of(v: Option<&Value>) -> Option<i64> {
    crate::util::as_int(v)
}

/// Предел контекста модели из GGUF `<arch>.context_length`.
pub fn model_context_limit(meta: Option<&Value>) -> Option<i64> {
    let m = md(meta);
    let arch = m
        .get("general.architecture")
        .map(crate::util::py_str)
        .unwrap_or_else(|| "None".into());
    int_of(m.get(&format!("{arch}.context_length"))).filter(|v| *v > 0)
}

// ---- оценка KV ------------------------------------------------------------------------------------------------

/// Байт на элемент × 32 (блочные форматы: байт на блок из 32 значений).
pub const KV_TYPES: [(&str, i64); 9] = [
    ("f32", 128),
    ("f16", 64),
    ("bf16", 64),
    ("q8_0", 34),
    ("q4_0", 18),
    ("q4_1", 20),
    ("q5_0", 22),
    ("q5_1", 24),
    ("iq4_nl", 18),
];
const BASELINE_KV: [&str; 3] = ["f32", "f16", "bf16"];
const QBLOCK: i64 = 32;
const FULL_ATTENTION: [&str; 12] = [
    "llama",
    "qwen2",
    "qwen3",
    "mistral",
    "mistral3",
    "phi3",
    "granite",
    "starcoder2",
    "internlm2",
    "deepseek",
    "command-r",
    "gemma",
];
const SWA_ARCHS: [&str; 3] = ["gemma2", "gemma3", "cohere2"];
const MLA_ARCHS: [&str; 1] = ["deepseek2"];
const HYBRID_ARCHS: [&str; 10] = [
    "mamba",
    "mamba2",
    "rwkv6",
    "rwkv7",
    "jamba",
    "granitehybrid",
    "qwen3next",
    "lfm2",
    "falcon-h1",
    "nemotron_h",
];

fn kv32(t: &str) -> Option<i64> {
    KV_TYPES.iter().find(|(n, _)| *n == t).map(|(_, b)| *b)
}

fn per_layer(v: Option<&Value>, layers: i64) -> Option<Vec<i64>> {
    if let Some(x) = int_of(v) {
        return Some(vec![x; layers as usize]);
    }
    let a = v?.as_array()?;
    if a.len() as i64 != layers {
        return None;
    }
    a.iter().map(|x| int_of(Some(x))).collect()
}

fn is_zero_or_none(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => !b,
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        _ => false,
    }
}

/// `estimate_kv(meta, n_ctx, n_seq, type_k, type_v, pad=256, swa_full)`: полезная нагрузка KV, только полное внимание.
pub fn estimate_kv(
    meta: Option<&Value>,
    n_ctx: i64,
    n_seq: i64,
    type_k: &str,
    type_v: &str,
    swa_full: bool,
) -> R<Value> {
    let pad = 256;
    for (name, value) in [("n_ctx", n_ctx), ("n_seq", n_seq)] {
        if value < 1 {
            return Err(bad(&format!("{name}: нужно целое >= 1")));
        }
    }
    let (Some(bk), Some(bv)) = (kv32(type_k), kv32(type_v)) else {
        return Err(bad(&format!("Неизвестный тип KV: {type_k}/{type_v}")));
    };
    let m = md(meta);
    let arch_v = m
        .get("general.architecture")
        .cloned()
        .unwrap_or(Value::Null);
    let padded = (n_ctx + pad - 1) / pad * pad;
    let mut out = json!({"value": null, "quality": "unavailable", "method": null, "architecture": arch_v,
        "per_token_bytes": null, "layers": null, "kv_heads": null, "k_dim": null, "v_dim": null, "n_ctx": n_ctx,
        "n_ctx_padded": padded, "n_seq": n_seq, "type_k": type_k, "type_v": type_v, "reason": "", "notes": []});
    let unavailable = |mut out: Value, reason: String| {
        out["reason"] = json!(reason);
        Ok(out)
    };
    let arch = match m.get("general.architecture") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => {
            return unavailable(
                out,
                "Нет general.architecture: архитектура модели неизвестна".into(),
            )
        }
    };
    let g = |key: &str| m.get(&format!("{arch}.{key}"));
    let prefixes = [
        format!("{arch}.ssm."),
        format!("{arch}.wkv."),
        format!("{arch}.shortconv."),
    ];
    if HYBRID_ARCHS.contains(&arch.as_str())
        || arch.starts_with("mamba")
        || arch.starts_with("rwkv")
        || m.keys().any(|k| prefixes.iter().any(|p| k.starts_with(p)))
    {
        return unavailable(out, format!("Гибридная/рекуррентная архитектура ({arch}): состояние SSM/RNN не описывается формулой KV полного внимания; нужен отдельный оценщик"));
    }
    if MLA_ARCHS.contains(&arch.as_str()) || crate::util::truthy(g("attention.kv_lora_rank")) {
        return unavailable(out, format!("MLA ({arch}): кэш хранит сжатое латентное представление (kv_lora_rank + RoPE-часть); формула полного внимания неприменима"));
    }
    let swa = g("attention.sliding_window");
    let is_swa = SWA_ARCHS.contains(&arch.as_str())
        || (!is_zero_or_none(swa) && !swa.is_some_and(Value::is_object));
    if is_swa && !swa_full {
        return unavailable(out, format!("Скользящее окно внимания (SWA, {arch}): часть слоёв хранит только окно, формула полного внимания даст неверный размер. С --swa-full кэш полный: swa_full=True"));
    }
    if !FULL_ATTENTION.contains(&arch.as_str()) && !(is_swa && SWA_ARCHS.contains(&arch.as_str())) {
        return unavailable(
            out,
            format!("Архитектура {arch} не проверена для оценщика KV"),
        );
    }
    let layers = match int_of(g("block_count")) {
        Some(l) if l >= 1 => l,
        _ => return unavailable(out, format!("Нет {arch}.block_count")),
    };
    let heads = per_layer(g("attention.head_count"), layers);
    let raw_kv = g("attention.head_count_kv");
    let kv_heads = if raw_kv.is_none_or(Value::is_null) {
        heads.clone()
    } else {
        per_layer(raw_kv, layers)
    };
    let (Some(heads), Some(kv_heads)) = (heads, kv_heads) else {
        return unavailable(
            out,
            "Нет или неверный формат head_count/head_count_kv".into(),
        );
    };
    let embd = g("embedding_length");
    let mut k_dim = g("attention.key_length").cloned().filter(|v| !v.is_null());
    let mut v_dim = g("attention.value_length")
        .cloned()
        .filter(|v| !v.is_null());
    if k_dim.is_none() || v_dim.is_none() {
        let (Some(e), h0) = (int_of(embd), heads[0]) else {
            return unavailable(
                out,
                "Нет embedding_length/head_count для размерности головы".into(),
            );
        };
        if h0 == 0 {
            return unavailable(
                out,
                "Нет embedding_length/head_count для размерности головы".into(),
            );
        }
        // `//` Python: деление с округлением вниз
        let q = e / h0;
        let d = json!(if e % h0 != 0 && ((e < 0) != (h0 < 0)) {
            q - 1
        } else {
            q
        });
        k_dim.get_or_insert(d.clone());
        v_dim.get_or_insert(d);
    }
    let (Some(kd), Some(vd)) = (int_of(k_dim.as_ref()), int_of(v_dim.as_ref())) else {
        return unavailable(out, "Неверные key_length/value_length".into());
    };
    if kd < 1 || vd < 1 {
        return unavailable(out, "Неверные key_length/value_length".into());
    }
    if kv_heads.iter().any(|h| *h < 1) {
        return unavailable(
            out,
            "Есть слои без KV-голов: вероятно гибридная модель".into(),
        );
    }
    let mut per32: i128 = 0;
    for h in &kv_heads {
        let (row_k, row_v) = (h * kd, h * vd);
        if (!BASELINE_KV.contains(&type_k) && row_k % QBLOCK != 0)
            || (!BASELINE_KV.contains(&type_v) && row_v % QBLOCK != 0)
        {
            return unavailable(out, format!("Строка K/V ({row_k}/{row_v} значений) не кратна блоку {QBLOCK}: квантованный KV невозможен"));
        }
        per32 += row_k as i128 * bk as i128 + row_v as i128 * bv as i128;
    }
    let per_token = (per32 / 32) as i64;
    let mut notes =
        vec!["Только полезная нагрузка KV: без весов, compute-буферов, чекпоинтов и копий в RAM"];
    if !BASELINE_KV.contains(&type_v) {
        notes.push("Квантованный V в llama.cpp требует flash attention (-fa on)");
    }
    if !BASELINE_KV.contains(&type_k) || !BASELINE_KV.contains(&type_v) {
        notes.push("Квантованный KV меняет точность: экспериментальный, пока нет отчёта качества");
    }
    let same = kv_heads.iter().all(|h| *h == kv_heads[0]);
    out["value"] = json!(n_seq * padded * per_token);
    out["quality"] = json!("estimated");
    out["method"] = json!(if is_swa {
        "full_attention(swa_full)"
    } else {
        "full_attention"
    });
    out["per_token_bytes"] = json!(per_token);
    out["layers"] = json!(layers);
    out["kv_heads"] = if same {
        json!(kv_heads[0])
    } else {
        json!(kv_heads)
    };
    out["k_dim"] = json!(kd);
    out["v_dim"] = json!(vd);
    out["notes"] = json!(notes);
    out["context_length_trained"] = json!(model_context_limit(Some(&Value::Object(m.clone()))));
    Ok(out)
}

// ---- профиль исполнения -----------------------------------------------------------------------------------------

const PROFILE_FIELDS: [&str; 20] = [
    "id",
    "node_id",
    "model_fingerprint",
    "backend_build",
    "kv_format",
    "kv_placement",
    "gpu_layer_placement",
    "max_concurrent_sequences",
    "context_limit_supported",
    "context_limit_tested",
    "output_token_reserve",
    "ram_limit",
    "vram_limit",
    "workspace_reserve",
    "prefill_batch",
    "prefill_microbatch",
    "quality_report_id",
    "performance_report_id",
    "unified_memory",
    "kv_verified",
];
const BIG: i64 = 1 << 62;

fn pint(value: &Value, name: &str, low: i64, high: i64, none: bool) -> R<Option<i64>> {
    if value.is_null() && none {
        return Ok(None);
    }
    match int_of(Some(value)) {
        Some(v) if low <= v && v <= high => Ok(Some(v)),
        _ => Err(bad(&format!("{name}: нужно целое {low}..{high}"))),
    }
}

fn need_int(value: &Value, name: &str, low: i64, high: i64) -> R<i64> {
    Ok(pint(value, name, low, high, false)?.unwrap_or(0))
}

fn ptext(value: &Value, name: &str, none: bool) -> R<()> {
    if value.is_null() && none {
        return Ok(());
    }
    match value.as_str() {
        Some(s) if !s.is_empty() && s.chars().count() <= 200 && !s.contains('\0') => Ok(()),
        _ => Err(bad(&format!(
            "{name}: нужна непустая строка до 200 символов"
        ))),
    }
}

/// `make_profile(**fields)`: проверенный профиль исполнения.
pub fn make_profile(fields: &Map<String, Value>) -> R<Map<String, Value>> {
    let mut unknown: Vec<&String> = fields
        .keys()
        .filter(|k| !PROFILE_FIELDS.contains(&k.as_str()))
        .collect();
    if !unknown.is_empty() {
        unknown.sort();
        let names: Vec<&str> = unknown.iter().map(|s| s.as_str()).collect();
        return Err(bad(&format!(
            "Неизвестные поля профиля: {}",
            names.join(", ")
        )));
    }
    let mut p: Map<String, Value> = json!({"kv_format": {"k": "f16", "v": "f16"}, "kv_placement": "gpu",
        "gpu_layer_placement": "all", "max_concurrent_sequences": 1, "context_limit_tested": null,
        "output_token_reserve": 512, "ram_limit": null, "vram_limit": null, "workspace_reserve": 0,
        "prefill_batch": 2048, "prefill_microbatch": 512, "quality_report_id": null, "performance_report_id": null,
        "unified_memory": false, "kv_verified": {}})
    .as_object()
    .cloned()
    .unwrap_or_default();
    for (k, v) in fields {
        p.insert(k.clone(), v.clone());
    }
    for key in [
        "id",
        "node_id",
        "model_fingerprint",
        "backend_build",
        "context_limit_supported",
    ] {
        if !fields.contains_key(key) {
            return Err(bad(&format!("Нужно поле {key}")));
        }
    }
    for key in ["id", "node_id", "model_fingerprint", "backend_build"] {
        ptext(&p[key], key, false)?;
    }
    let kv_ok = p["kv_format"].as_object().is_some_and(|kv| {
        kv.len() == 2
            && kv
                .get("k")
                .and_then(Value::as_str)
                .is_some_and(|t| kv32(t).is_some())
            && kv
                .get("v")
                .and_then(Value::as_str)
                .is_some_and(|t| kv32(t).is_some())
    });
    if !kv_ok {
        let names: Vec<&str> = KV_TYPES.iter().map(|(n, _)| *n).collect();
        return Err(bad(&format!("kv_format: {{k, v}} из {}", names.join(", "))));
    }
    let unified = match p["unified_memory"] {
        Value::Bool(b) => b,
        _ => return Err(bad("unified_memory: нужен boolean")),
    };
    let placement = p["kv_placement"].as_str().unwrap_or("");
    if !["gpu", "cpu", "unified"].contains(&placement) || !p["kv_placement"].is_string() {
        return Err(bad("kv_placement: gpu, cpu или unified"));
    }
    if placement == "unified" && !unified {
        return Err(bad("kv_placement=unified только при unified_memory=true"));
    }
    if unified && placement == "gpu" {
        return Err(bad(
            "unified memory: размещение KV — unified (или cpu), не отдельная VRAM",
        ));
    }
    if p["gpu_layer_placement"] != json!("all") {
        need_int(&p["gpu_layer_placement"], "gpu_layer_placement", 0, 100000)?;
    }
    need_int(
        &p["max_concurrent_sequences"],
        "max_concurrent_sequences",
        1,
        256,
    )?;
    let limit = need_int(
        &p["context_limit_supported"],
        "context_limit_supported",
        1,
        1 << 24,
    )?;
    pint(
        &p["context_limit_tested"],
        "context_limit_tested",
        1,
        limit,
        true,
    )?;
    need_int(
        &p["output_token_reserve"],
        "output_token_reserve",
        0,
        limit - 1,
    )?;
    for key in ["ram_limit", "vram_limit"] {
        pint(&p[key], key, 0, BIG, true)?;
    }
    need_int(&p["workspace_reserve"], "workspace_reserve", 0, BIG)?;
    let batch = need_int(&p["prefill_batch"], "prefill_batch", 1, 1 << 20)?;
    need_int(&p["prefill_microbatch"], "prefill_microbatch", 1, batch)?;
    for key in ["quality_report_id", "performance_report_id"] {
        ptext(&p[key], key, true)?;
    }
    let ver_ok = p["kv_verified"].as_object().is_some_and(|m| {
        m.iter()
            .all(|(t, r)| kv32(t).is_some() && r.as_str().is_some_and(|s| !s.is_empty()))
    });
    if !ver_ok {
        return Err(bad("kv_verified: {тип KV: id отчёта проверки}"));
    }
    Ok(PROFILE_FIELDS
        .iter()
        .map(|k| (k.to_string(), p[*k].clone()))
        .collect())
}

fn kv_format_status(profile: &Map<String, Value>, t: &str) -> &'static str {
    if BASELINE_KV.contains(&t) {
        return "baseline";
    }
    if profile["kv_verified"].get(t).is_some() {
        "verified"
    } else {
        "experimental"
    }
}

// ---- планировщик ------------------------------------------------------------------------------------------------

const COMPRESSING_POLICIES: [&str; 3] = ["quality_first", "strict_budget", "prefer_speed"];
const GIB: f64 = (1u64 << 30) as f64;

fn gib(n: i64) -> String {
    format!("{:.2} ГиБ", n as f64 / GIB)
}

/// Свободная память: целое (замер вызывающего) или {'value', 'source'}; -> (байты|None, источник).
fn mem_in(value: Option<&Value>, name: &str) -> R<(Option<i64>, String)> {
    let (v, source) = match value {
        Some(Value::Object(o)) => (
            o.get("value").cloned().unwrap_or(Value::Null),
            o.get("source")
                .map(crate::util::py_str)
                .unwrap_or_else(|| "measured".into()),
        ),
        Some(v) => (v.clone(), "measured".into()),
        None => (Value::Null, "measured".into()),
    };
    if v.is_null() {
        return Ok((None, "unavailable".into()));
    }
    let v = match &v {
        Value::Number(n) if n.is_f64() && n.as_f64().is_some_and(|f| f >= 0.0) => {
            json!(n.as_f64().unwrap_or(0.0) as i64)
        }
        _ => v,
    };
    Ok((Some(need_int(&v, name, 0, BIG)?), source))
}

struct Budget {
    bytes: Option<i64>,
    pool: &'static str,
    free_measured: bool,
}

fn budget(
    p: &Map<String, Value>,
    placement: &str,
    fv: &(Option<i64>, String),
    fr: &(Option<i64>, String),
) -> Budget {
    let lim = |k: &str| int_of(p.get(k));
    let (values, pool, measured) = if p["unified_memory"] == json!(true) {
        (
            vec![fr.0, fv.0, lim("ram_limit"), lim("vram_limit")],
            "unified",
            fr.0.is_some() || fv.0.is_some(),
        )
    } else if placement == "gpu" {
        (vec![fv.0, lim("vram_limit")], "vram", fv.0.is_some())
    } else {
        (vec![fr.0, lim("ram_limit")], "ram", fr.0.is_some())
    };
    Budget {
        bytes: values.into_iter().flatten().min(),
        pool,
        free_measured: measured,
    }
}

/// Входы `plan_context` от вызывающего.
pub struct PlanIn<'a> {
    pub request_tokens: i64,
    pub output_reserve: &'a Value,
    pub profile: &'a Map<String, Value>,
    pub policy: &'a Value,
    pub free_vram: Option<&'a Value>,
    pub free_ram: Option<&'a Value>,
    pub alternatives: &'a [Value],
    pub model_meta: Option<&'a Value>,
    pub swa_full: bool,
}

/// `plan_context(...)`: как выполнить один запрос. Никогда не обрезает молча.
pub fn plan_context(a: &PlanIn<'_>) -> R<Value> {
    let profile = make_profile(a.profile)?;
    let policy = match a.policy.as_str() {
        Some(p) if COMPRESSION_POLICIES.contains(&p) => p.to_string(),
        _ => {
            let r = match a.policy {
                Value::String(s) => crate::devai_tpl::py_repr(s),
                v => crate::util::py_str(v),
            };
            return Err(bad(&format!("Неизвестная политика: {r}")));
        }
    };
    let request_tokens = need_int(&json!(a.request_tokens), "request_tokens", 0, 1 << 24)?;
    let reserve = if a.output_reserve.is_null() {
        int_of(profile.get("output_token_reserve")).unwrap_or(0)
    } else {
        need_int(a.output_reserve, "output_reserve", 0, 1 << 24)?
    };
    let window = request_tokens + reserve;
    let fv = mem_in(a.free_vram, "free_vram")?;
    let fr = mem_in(a.free_ram, "free_ram")?;
    let kk = profile["kv_format"]["k"]
        .as_str()
        .unwrap_or("f16")
        .to_string();
    let kvv = profile["kv_format"]["v"]
        .as_str()
        .unwrap_or("f16")
        .to_string();
    let supported = int_of(profile.get("context_limit_supported")).unwrap_or(0);
    let tested = int_of(profile.get("context_limit_tested"));
    let placement = profile["kv_placement"]
        .as_str()
        .unwrap_or("gpu")
        .to_string();
    let base_budget = budget(&profile, &placement, &fv, &fr);
    let mut st = Plan {
        steps: vec![],
        warnings: vec![],
        changes: Map::new(),
        head: json!({"window": window, "request_tokens": request_tokens}),
        limits: json!({"context_limit_supported": supported, "context_limit_tested": tested,
            "output_reserve": reserve, "workspace_reserve": profile["workspace_reserve"],
            "budget_bytes": base_budget.bytes, "budget_pool": base_budget.pool,
            "free_vram": {"value": fv.0, "source": fv.1}, "free_ram": {"value": fr.0, "source": fr.1}}),
        policy: policy.clone(),
    };
    match tested {
        None => st.warnings.push(json!(
            "Окно на этом профиле не проверялось реальным запуском (context_limit_tested нет)"
        )),
        Some(t) if window > t => st.warnings.push(json!(format!(
            "Окно {window} больше проверенного реальным запуском ({t})"
        ))),
        _ => {}
    }
    let mut kinds = vec![kk.clone(), kvv.clone()];
    kinds.sort();
    kinds.dedup();
    for t in kinds {
        if kv_format_status(&profile, &t) == "experimental" {
            st.warnings.push(json!(format!(
                "KV {t} экспериментальный: нет отчёта проверки качества"
            )));
        }
    }
    let compress_ok = COMPRESSING_POLICIES.contains(&policy.as_str());
    let workspace = int_of(profile.get("workspace_reserve")).unwrap_or(0);
    let est = |n_ctx: i64, n_seq: i64, k: &str, v: &str| -> R<Value> {
        estimate_kv(a.model_meta, n_ctx.max(1), n_seq, k, v, a.swa_full)
    };
    let max_seq = |e: &Value, b: &Budget| -> i64 {
        match (b.bytes, int_of(e.get("value"))) {
            (Some(bytes), Some(v)) if v > 0 => ((bytes - workspace).div_euclid(v)).max(0),
            _ => 0,
        }
    };

    // 1) предел контекста модели: молча не превышается (растяжения RoPE нет)
    if window > supported {
        let why = format!("Окно {window} токенов (вход {request_tokens} + резерв {reserve}) больше поддерживаемого моделью предела {supported}");
        for name in ["reduce_concurrency", "compact_kv", "other_placement"] {
            st.step(
                json!({"step": name, "result": "skipped", "reason": "Не влияет на предел контекста модели"}),
            );
        }
        if policy != "prefer_speed" {
            if let Some(found) = other_node(&mut st, a)? {
                return Ok(found);
            }
        } else {
            st.step(json!({"step": "other_node", "result": "skipped", "reason": "prefer_speed: сначала сжатие"}));
        }
        if compress_ok {
            let per1 = est(supported.min(1 << 24), 1, &kk, &kvv)?;
            let per1 = (!per1["value"].is_null()).then_some(per1);
            if let Some(found) = compress(
                &mut st,
                &why,
                &base_budget,
                per1.as_ref(),
                supported,
                reserve,
                workspace,
                &profile,
            ) {
                return Ok(found);
            }
        }
        return Ok(st.decision("refuse", &format!("{why}; растяжение RoPE не включается, обрезка и пересказ запрещены политикой {policy}"),
            json!(false), json!("CONTEXT_LIMIT_EXCEEDED"), Value::Null, "estimated", false));
    }

    // 2) память под полное окно при заданной параллельности
    let n_seq = int_of(profile.get("max_concurrent_sequences")).unwrap_or(1);
    let first = est(window, n_seq, &kk, &kvv)?;
    if first["value"].is_null() || base_budget.bytes.is_none() {
        let missing = if first["value"].is_null() {
            crate::util::py_str(&first["reason"])
        } else {
            format!(
                "нет данных о свободной памяти и лимита профиля ({})",
                base_budget.pool
            )
        };
        st.step(json!({"step": "memory_check", "result": "skipped", "reason": missing}));
        st.warnings
            .push(json!(format!("Память не проверена: {missing}")));
        return Ok(st.decision(
            "run",
            &format!("Окно в пределах лимита модели; память не проверена: {missing}"),
            Value::Null,
            Value::Null,
            first,
            "unavailable",
            false,
        ));
    }
    let bytes = base_budget.bytes.unwrap_or(0);
    if !base_budget.free_measured {
        st.warnings.push(json!(
            "Свободная память не измерена: проверка только по лимиту профиля"
        ));
    }
    let fval = int_of(first.get("value")).unwrap_or(0);
    let need = fval + workspace;
    if need <= bytes {
        st.step(json!({"step": "memory_check", "result": "ok", "reason": format!("Нужно {} из {} ({})", gib(need), gib(bytes), base_budget.pool)}));
        return Ok(st.decision(
            "run",
            &format!(
                "Полное окно помещается: нужно {}, доступно {}",
                gib(need),
                gib(bytes)
            ),
            json!(true),
            Value::Null,
            first,
            "estimated",
            false,
        ));
    }
    let shortage = format!(
        "Нужно {} (KV {} + рабочий резерв {}), доступно {} ({})",
        gib(need),
        gib(fval),
        gib(workspace),
        gib(bytes),
        base_budget.pool
    );
    st.step(json!({"step": "memory_check", "result": "no", "reason": shortage}));

    // 3) цепочка отступлений
    let per1 = est(window, 1, &kk, &kvv)?;
    if n_seq > 1 {
        let n = max_seq(&per1, &base_budget);
        if n >= 1 {
            let m = n.min(n_seq - 1);
            st.step(json!({"step": "reduce_concurrency", "result": "ok", "reason": format!("Помещается {m} из {n_seq} последовательностей")}));
            st.changes
                .insert("max_concurrent_sequences".into(), json!(m));
            let e = est(window, m, &kk, &kvv)?;
            return Ok(st.decision(
                "reduce_concurrency",
                &format!("Окно сохраняется полностью при {m} одновременных последовательностях"),
                json!(true),
                Value::Null,
                e,
                "estimated",
                false,
            ));
        }
        st.step(json!({"step": "reduce_concurrency", "result": "no", "reason": "Не помещается даже одна последовательность"}));
    } else {
        st.step(json!({"step": "reduce_concurrency", "result": "skipped", "reason": "Уже одна последовательность"}));
    }
    let current = int_of(per1.get("per_token_bytes"));
    let mut order: Vec<(&str, i64)> = KV_TYPES.to_vec();
    order.sort_by_key(|(_, b)| -b);
    let mut smaller = vec![];
    for (t, _) in order {
        let pt = int_of(est(window, 1, t, t)?.get("per_token_bytes")).or(current);
        if let (Some(pt), Some(cur)) = (pt, current) {
            if pt < cur {
                smaller.push(t);
            }
        }
    }
    let verified: Vec<&str> = smaller
        .iter()
        .copied()
        .filter(|t| kv_format_status(&profile, t) == "verified")
        .collect();
    let rejected: Vec<&str> = smaller
        .iter()
        .copied()
        .filter(|t| !verified.contains(t))
        .collect();
    let mut fitted = None;
    for t in &verified {
        let e = est(window, 1, t, t)?;
        if max_seq(&e, &base_budget) >= 1 {
            fitted = Some((*t, e));
            break;
        }
    }
    let report_of = |t: &str| profile["kv_verified"][t].clone();
    if let Some((t, e)) = fitted {
        let n = max_seq(&e, &base_budget).min(n_seq);
        st.step(json!({"step": "compact_kv", "result": "ok",
            "reason": format!("Проверенный формат {t} (отчёт {})", crate::util::py_str(&report_of(t))),
            "rejected_unverified": rejected}));
        st.changes
            .insert("kv_format".into(), json!({"k": t, "v": t}));
        st.changes.insert("kv_report_id".into(), report_of(t));
        if n != n_seq {
            st.changes
                .insert("max_concurrent_sequences".into(), json!(n));
        }
        let e2 = est(window, n, t, t)?;
        return Ok(st.decision(
            "compact_kv",
            &format!("Окно сохраняется полностью с проверенным KV {t}; нужен новый контекст"),
            json!(true),
            Value::Null,
            e2,
            "estimated",
            false,
        ));
    }
    st.step(
        json!({"step": "compact_kv", "result": "no", "reason": if verified.is_empty() {
        "Нет проверенных компактных форматов KV (kv_verified); непроверенные не используются"
    } else { "Проверенные компактные форматы не помещаются" }, "rejected_unverified": rejected}),
    );

    if policy == "prefer_speed" {
        st.step(json!({"step": "other_placement", "result": "skipped", "reason": "prefer_speed: вынос KV замедляет"}));
        st.step(json!({"step": "other_node", "result": "skipped", "reason": "prefer_speed: перенос на узел медленнее"}));
    } else {
        if profile["unified_memory"] == json!(true) {
            st.step(json!({"step": "other_placement", "result": "skipped",
                "reason": "Unified memory: один физический пул, другое размещение памяти не добавляет"}));
        } else {
            let alt_place = if placement == "gpu" { "cpu" } else { "gpu" };
            let alt_budget = budget(&profile, alt_place, &fv, &fr);
            let mut options = vec![(kk.clone(), kvv.clone())];
            options.extend(verified.iter().map(|t| (t.to_string(), t.to_string())));
            let mut placed = None;
            for (k, v) in options {
                let e = est(window, 1, &k, &v)?;
                if max_seq(&e, &alt_budget) >= 1 {
                    placed = Some((k, v, e));
                    break;
                }
            }
            if let Some((k, v, e)) = placed {
                st.step(json!({"step": "other_placement", "result": "ok",
                    "reason": format!("KV в {}: доступно {}", alt_budget.pool, gib(alt_budget.bytes.unwrap_or(0)))}));
                st.changes.insert("kv_placement".into(), json!(alt_place));
                st.changes
                    .insert("max_concurrent_sequences".into(), json!(1));
                if (k.as_str(), v.as_str()) != (kk.as_str(), kvv.as_str()) {
                    st.changes
                        .insert("kv_format".into(), json!({"k": k, "v": v}));
                    st.changes.insert("kv_report_id".into(), report_of(&k));
                }
                if alt_place == "cpu" {
                    st.warnings.push(json!(
                        "KV и KQV на CPU: декодирование медленнее, прежняя скорость не гарантируется"
                    ));
                }
                return Ok(st.decision(
                    "other_placement",
                    &format!(
                        "Окно сохраняется полностью при размещении KV в {}; нужен новый контекст",
                        alt_budget.pool
                    ),
                    json!(true),
                    Value::Null,
                    e,
                    "estimated",
                    false,
                ));
            }
            st.step(json!({"step": "other_placement", "result": "no",
                "reason": format!("В {} тоже не помещается или объём неизвестен", alt_budget.pool)}));
        }
        if let Some(found) = other_node(&mut st, a)? {
            return Ok(found);
        }
    }
    if compress_ok {
        if let Some(found) = compress(
            &mut st,
            &shortage,
            &base_budget,
            Some(&per1),
            supported,
            reserve,
            workspace,
            &profile,
        ) {
            return Ok(found);
        }
    }
    let tail = if policy == "preserve_full_context" {
        " политикой preserve_full_context"
    } else {
        ""
    };
    Ok(st.decision(
        "refuse",
        &format!("{shortage}; обрезка и пересказ запрещены{tail}"),
        json!(false),
        json!("INSUFFICIENT_MEMORY"),
        first,
        "estimated",
        false,
    ))
}

struct Plan {
    steps: Vec<Value>,
    warnings: Vec<Value>,
    changes: Map<String, Value>,
    head: Value,
    limits: Value,
    policy: String,
}

impl Plan {
    fn step(&mut self, v: Value) {
        self.steps.push(v);
    }

    #[allow(clippy::too_many_arguments)]
    fn decision(
        &self,
        action: &str,
        reason: &str,
        fits: Value,
        error_code: Value,
        kv_est: Value,
        quality: &str,
        report: bool,
    ) -> Value {
        json!({"action": action, "fits": fits, "error_code": error_code, "reason": reason,
            "window": self.head["window"], "request_tokens": self.head["request_tokens"], "limits": self.limits,
            "kv_estimate": kv_est, "steps_considered": self.steps, "quality": quality, "changes": self.changes,
            "warnings": self.warnings, "report_required": report, "policy": self.policy})
    }
}

fn other_node(st: &mut Plan, a: &PlanIn<'_>) -> R<Option<Value>> {
    if a.alternatives.is_empty() {
        st.step(json!({"step": "other_node", "result": "no", "reason": "Других подходящих узлов не передано"}));
        return Ok(None);
    }
    let mut tried = vec![];
    for alt in a.alternatives {
        let Some(prof) = alt.get("profile").and_then(Value::as_object) else {
            return Err(bad("alternatives: [{profile, free_vram, free_ram}]"));
        };
        let policy = json!("preserve_full_context");
        let meta = alt.get("model_meta").or(a.model_meta);
        let sub = plan_context(&PlanIn {
            request_tokens: a.request_tokens,
            output_reserve: a.output_reserve,
            profile: prof,
            policy: &policy,
            free_vram: alt.get("free_vram"),
            free_ram: alt.get("free_ram"),
            alternatives: &[],
            model_meta: meta,
            swa_full: a.swa_full,
        })?;
        let node = prof.get("node_id").cloned().unwrap_or(Value::Null);
        tried.push(json!({"node_id": node, "action": sub["action"], "fits": sub["fits"], "reason": sub["reason"]}));
        if sub["fits"] == json!(true) && sub["action"] != json!("refuse") {
            let n = crate::util::py_str(&node);
            st.step(json!({"step": "other_node", "result": "ok", "reason": format!("Окно помещается на узле {n}"), "tried": tried}));
            st.changes.insert("node_id".into(), node.clone());
            st.changes.insert(
                "profile_id".into(),
                prof.get("id").cloned().unwrap_or(Value::Null),
            );
            st.changes.insert("via".into(), sub["action"].clone());
            st.changes
                .insert("node_changes".into(), sub["changes"].clone());
            let q = sub["quality"].as_str().unwrap_or("estimated").to_string();
            return Ok(Some(st.decision(
                "other_node",
                &format!("Запрос переносится на узел {n} без изменения контекста"),
                json!(true),
                Value::Null,
                sub["kv_estimate"].clone(),
                &q,
                false,
            )));
        }
    }
    st.step(json!({"step": "other_node", "result": "no", "reason": "Ни один узел не вмещает окно", "tried": tried}));
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn compress(
    st: &mut Plan,
    why: &str,
    b: &Budget,
    per1: Option<&Value>,
    supported: i64,
    reserve: i64,
    workspace: i64,
    profile: &Map<String, Value>,
) -> Option<Value> {
    let mut cap = supported;
    let checked = per1.is_some_and(|p| !p["value"].is_null()) && b.bytes.is_some();
    if checked {
        let per_token = per1
            .and_then(|p| int_of(p.get("per_token_bytes")))
            .unwrap_or(1)
            .max(1);
        let room = (b.bytes.unwrap_or(0) - workspace).max(0) / per_token;
        cap = cap.min(room / 256 * 256);
    } else {
        st.warnings
            .push(json!("Память для сжатого окна не проверена"));
    }
    let target = cap - reserve;
    if target < 1 {
        st.step(json!({"step": "compress", "result": "no", "reason": "Даже резерв вывода не помещается"}));
        return None;
    }
    st.step(
        json!({"step": "compress", "result": "ok", "reason": why, "max_request_tokens": target}),
    );
    st.changes
        .insert("max_request_tokens".into(), json!(target));
    st.changes
        .insert("from_tokens".into(), st.head["request_tokens"].clone());
    if int_of(profile.get("max_concurrent_sequences")).unwrap_or(1) > 1 && per1.is_some() {
        st.changes
            .insert("max_concurrent_sequences".into(), json!(1));
    }
    let policy = st.policy.clone();
    Some(st.decision("compress", &format!("{why}; политика {policy} допускает сжатие до {target} токенов входа — изменение контекста обязательно показывается в отчёте"),
        json!(true), Value::Null, per1.cloned().unwrap_or(Value::Null), if checked { "estimated" } else { "unavailable" }, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn llama_meta() -> Value {
        json!({"metadata": {"general.architecture": "llama", "llama.block_count": 32, "llama.context_length": 8192,
            "llama.attention.head_count": 32, "llama.attention.head_count_kv": 8, "llama.embedding_length": 4096}})
    }

    #[test]
    fn kv_estimate_full_attention() {
        let m = llama_meta();
        let e = estimate_kv(Some(&m), 1000, 1, "f16", "f16", false).unwrap();
        // 32 слоя × 8 голов × (128·2 + 128·2) = 131072 байт на токен, окно дополняется до 1024
        assert_eq!(e["per_token_bytes"], json!(131072));
        assert_eq!(e["value"], json!(1024 * 131072));
        assert_eq!(e["kv_heads"], json!(8));
        assert_eq!(e["context_length_trained"], json!(8192));
        let q = estimate_kv(Some(&m), 1000, 1, "q8_0", "q8_0", false).unwrap();
        assert_eq!(q["per_token_bytes"], json!(32 * 8 * 128 * 34 / 32 * 2));
        let none = estimate_kv(None, 10, 1, "f16", "f16", false).unwrap();
        assert_eq!(none["quality"], json!("unavailable"));
    }

    #[test]
    fn plan_refuses_and_runs() {
        let prof = json!({"id": "live:n", "node_id": "n", "model_fingerprint": "x", "backend_build": "b",
            "context_limit_supported": 4096, "context_limit_tested": 4096, "kv_format": {"k": "f16", "v": "f16"},
            "output_token_reserve": 256});
        let p = prof.as_object().unwrap();
        let pol = json!("preserve_full_context");
        let run = |tokens: i64, meta: Option<&Value>, vram: Option<&Value>| {
            plan_context(&PlanIn {
                request_tokens: tokens,
                output_reserve: &json!(256),
                profile: p,
                policy: &pol,
                free_vram: vram,
                free_ram: None,
                alternatives: &[],
                model_meta: meta,
                swa_full: false,
            })
            .unwrap()
        };
        let r = run(1000, None, None);
        assert_eq!(r["action"], json!("run"));
        assert_eq!(r["fits"], Value::Null);
        let r = run(5000, None, None);
        assert_eq!(r["action"], json!("refuse"));
        assert_eq!(r["error_code"], json!("CONTEXT_LIMIT_EXCEEDED"));
        let m = llama_meta();
        let r = run(1000, Some(&m), Some(&json!(1u64 << 34)));
        assert_eq!(r["action"], json!("run"));
        assert_eq!(r["fits"], json!(true));
        let r = run(1000, Some(&m), Some(&json!(1000)));
        assert_eq!(r["error_code"], json!("INSUFFICIENT_MEMORY"));
        let bad_policy = plan_context(&PlanIn {
            request_tokens: 1,
            output_reserve: &Value::Null,
            profile: p,
            policy: &json!("x"),
            free_vram: None,
            free_ram: None,
            alternatives: &[],
            model_meta: None,
            swa_full: false,
        })
        .unwrap_err();
        assert_eq!(bad_policy.message, "Неизвестная политика: 'x'");
    }

    #[test]
    fn gguf_header_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("m.gguf");
        let mut b: Vec<u8> = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(0u64.to_le_bytes()); // тензоров
        b.extend(2u64.to_le_bytes()); // пар
        let key = |b: &mut Vec<u8>, k: &str| {
            b.extend((k.len() as u64).to_le_bytes());
            b.extend(k.as_bytes());
        };
        key(&mut b, "general.architecture");
        b.extend(STRING.to_le_bytes());
        key(&mut b, "llama");
        key(&mut b, "llama.context_length");
        b.extend(UINT32.to_le_bytes());
        b.extend(4096u32.to_le_bytes());
        b.extend([0u8; 64]);
        std::fs::write(&path, &b).unwrap();
        let info = read_gguf_metadata(path.to_str().unwrap()).unwrap();
        assert_eq!(info["architecture"], json!("llama"));
        assert_eq!(model_context_limit(Some(&info)), Some(4096));
        assert_eq!(
            gguf_fingerprint(&info)["method"],
            json!("gguf_header+weights_sample")
        );
        let e = read_gguf_metadata(d.path().join("none.gguf").to_str().unwrap()).unwrap_err();
        assert_eq!(e.message, "GGUF: файл недоступен (FileNotFoundError)");
    }
}
