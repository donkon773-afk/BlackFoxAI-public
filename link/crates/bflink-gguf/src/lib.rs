//! Чтение GGUF без загрузки весов: метаданные модели и таблица тензоров.
//!
//! Метаданные нужны терминалу (архитектура, слои, число экспертов, квантование),
//! таблица тензоров — планировщику размещения экспертов собственного движка.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum GgufError {
    #[error("ввод-вывод: {0}")]
    Io(#[from] io::Error),
    #[error("не GGUF (нет сигнатуры)")]
    BadMagic,
    #[error("версия GGUF {0} не поддерживается")]
    Version(u32),
    #[error("{0}")]
    Corrupt(&'static str),
}

/// Скалярное значение метаданных. Массивы (словарь токенов и т.п.) пропускаются, хранится длина.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    U(u64),
    I(i64),
    F(f64),
    Bool(bool),
    Str(String),
    Array { len: u64 },
}

impl Value {
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Value::U(v) => Some(v),
            Value::I(v) if v >= 0 => Some(v as u64),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::U(v) => Some(v as f64),
            Value::I(v) => Some(v as f64),
            Value::F(v) => Some(v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Value::Str(s) = self {
            Some(s)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TensorInfo {
    pub name: String,
    pub dims: Vec<u64>,
    /// Код типа ggml (0=F32, 1=F16, 2=Q4_0, 8=Q8_0, 12=Q4_K, …).
    pub ggml_type: u32,
    /// Смещение относительно начала блока данных.
    pub offset: u64,
}

impl TensorInfo {
    pub fn n_elements(&self) -> u64 {
        self.dims.iter().product()
    }

    /// Номер слоя из имени `blk.<N>.…`.
    pub fn layer(&self) -> Option<u32> {
        self.name
            .strip_prefix("blk.")?
            .split('.')
            .next()?
            .parse()
            .ok()
    }

    /// Номер эксперта нельзя получить из имени: у GGUF все эксперты слоя лежат в одном тензоре
    /// `ffn_{gate,up,down}_exps` с экспертом по старшей оси. Это признак MoE-слоя.
    pub fn is_expert_tensor(&self) -> bool {
        self.name.contains("_exps.")
    }
}

#[derive(Debug, Clone, Default)]
pub struct GgufInfo {
    pub version: u32,
    pub meta: BTreeMap<String, Value>,
    pub tensors: Vec<TensorInfo>,
    /// Массивы, которые попросили сохранить (`read_file_with_arrays`).
    pub arrays: BTreeMap<String, Vec<Value>>,
    /// Позиция блока данных в файле; `TensorInfo::offset` отсчитывается от неё.
    pub data_start: u64,
}

impl GgufInfo {
    fn num(&self, suffix: &str) -> Option<u64> {
        self.meta
            .iter()
            .find(|(k, _)| k.ends_with(suffix))
            .and_then(|(_, v)| v.as_u64())
    }
    pub fn arch(&self) -> &str {
        self.meta
            .get("general.architecture")
            .and_then(Value::as_str)
            .unwrap_or("")
    }
    pub fn name(&self) -> &str {
        self.meta
            .get("general.name")
            .and_then(Value::as_str)
            .unwrap_or("")
    }
    pub fn layers(&self) -> u64 {
        self.num(".block_count").unwrap_or(0)
    }
    pub fn experts(&self) -> u64 {
        self.num(".expert_count").unwrap_or(0)
    }
    pub fn experts_used(&self) -> u64 {
        self.num(".expert_used_count").unwrap_or(0)
    }
    pub fn ctx_train(&self) -> u64 {
        self.num(".context_length").unwrap_or(0)
    }
    /// Число из ключа архитектуры: `arch_num("attention.head_count_kv")` → `qwen3.attention.…`.
    pub fn arch_num(&self, key: &str) -> Option<f64> {
        self.meta
            .get(&format!("{}.{key}", self.arch()))
            .and_then(Value::as_f64)
    }
    pub fn is_moe(&self) -> bool {
        self.experts() > 1
    }

    /// Тип весов, которым записана большая часть элементов матриц.
    pub fn quant(&self) -> &'static str {
        let mut by_type: BTreeMap<u32, u64> = BTreeMap::new();
        for t in self.tensors.iter().filter(|t| t.dims.len() > 1) {
            *by_type.entry(t.ggml_type).or_default() += t.n_elements();
        }
        by_type
            .into_iter()
            .max_by_key(|&(_, n)| n)
            .map_or("?", |(t, _)| type_name(t))
    }
}

/// Имя типа тензора ggml.
pub fn type_name(ggml_type: u32) -> &'static str {
    match ggml_type {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        6 => "Q5_0",
        7 => "Q5_1",
        8 => "Q8_0",
        10 => "Q2_K",
        11 => "Q3_K",
        12 => "Q4_K",
        13 => "Q5_K",
        14 => "Q6_K",
        15 => "Q8_K",
        16 => "IQ2_XXS",
        17 => "IQ2_XS",
        18 => "IQ3_XXS",
        19 => "IQ1_S",
        20 => "IQ4_NL",
        21 => "IQ3_S",
        22 => "IQ2_S",
        23 => "IQ4_XS",
        29 => "IQ1_M",
        30 => "BF16",
        _ => "?",
    }
}

// ---------------------------------------------------------------- поиск файлов

/// Модель на диске: для многофайловых — первая часть и суммарный размер.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalModel {
    pub path: std::path::PathBuf,
    pub size_bytes: u64,
}

/// `(имя без номера части, номер части)` для `…-00001-of-00003.gguf`.
fn split_part(name: &str) -> Option<(&str, u32)> {
    let stem = name.strip_suffix(".gguf")?;
    let (head, total) = stem.rsplit_once("-of-")?;
    let (head, part) = head.rsplit_once('-')?;
    total.parse::<u32>().ok()?;
    Some((head, part.parse().ok()?))
}

/// Все `.gguf` в папках, без `mmproj`/`embed`, как в Python-версии.
pub fn scan_models(dirs: &[String]) -> Vec<LocalModel> {
    let mut found = Vec::new();
    for d in dirs {
        scan_dir(Path::new(d), 0, &mut found);
    }
    found
}

fn scan_dir(dir: &Path, depth: u32, found: &mut Vec<LocalModel>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let files: Vec<(std::path::PathBuf, String, u64, bool)> = entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let name = e.file_name().to_string_lossy().to_lowercase();
            Some((e.path(), name, meta.len(), meta.is_dir()))
        })
        .collect();
    for (path, name, len, is_dir) in &files {
        if found.len() >= 500 {
            return;
        }
        if *is_dir {
            if depth < 8 {
                scan_dir(path, depth + 1, found);
            }
            continue;
        }
        if !name.ends_with(".gguf") || name.contains("mmproj") || name.contains("embed") {
            continue;
        }
        let size_bytes = match split_part(name) {
            Some((head, 1)) => files
                .iter()
                .filter(|f| split_part(&f.1).is_some_and(|(h, _)| h == head))
                .map(|f| f.2)
                .sum(),
            Some(_) => continue,
            None => *len,
        };
        found.push(LocalModel {
            path: path.clone(),
            size_bytes,
        });
    }
}

// ---------------------------------------------------------------- низкоуровневое чтение

fn rd<const N: usize, R: Read>(r: &mut R) -> io::Result<[u8; N]> {
    let mut b = [0u8; N];
    r.read_exact(&mut b)?;
    Ok(b)
}
fn u32_<R: Read>(r: &mut R) -> io::Result<u32> {
    Ok(u32::from_le_bytes(rd(r)?))
}
fn u64_<R: Read>(r: &mut R) -> io::Result<u64> {
    Ok(u64::from_le_bytes(rd(r)?))
}

fn string<R: Read>(r: &mut R) -> Result<String, GgufError> {
    let n = u64_(r)?;
    if n > 1 << 24 {
        return Err(GgufError::Corrupt("слишком длинная строка в заголовке"));
    }
    let mut buf = vec![0u8; n as usize];
    r.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Размер скалярного типа GGUF в байтах (для пропуска массивов), `None` — не скаляр.
fn scalar_size(t: u32) -> Option<u64> {
    Some(match t {
        0 | 1 | 7 => 1,
        2 | 3 => 2,
        4..=6 => 4,
        10..=12 => 8,
        _ => return None,
    })
}

/// Элементы массива (после номера типа 9). Вложенные массивы не нужны и не читаются.
fn array<R: Read + Seek>(r: &mut R) -> Result<Vec<Value>, GgufError> {
    let at = u32_(r)?;
    let n = u64_(r)?;
    if n > 1 << 24 || at == 9 {
        return Err(GgufError::Corrupt("неподходящий массив"));
    }
    (0..n).map(|_| value(r, at)).collect()
}

fn value<R: Read + Seek>(r: &mut R, t: u32) -> Result<Value, GgufError> {
    Ok(match t {
        0 => Value::U(rd::<1, _>(r)?[0] as u64),
        1 => Value::I(rd::<1, _>(r)?[0] as i8 as i64),
        2 => Value::U(u16::from_le_bytes(rd(r)?) as u64),
        3 => Value::I(i16::from_le_bytes(rd(r)?) as i64),
        4 => Value::U(u32_(r)? as u64),
        5 => Value::I(i32::from_le_bytes(rd(r)?) as i64),
        6 => Value::F(f32::from_le_bytes(rd(r)?) as f64),
        7 => Value::Bool(rd::<1, _>(r)?[0] != 0),
        8 => Value::Str(string(r)?),
        10 => Value::U(u64_(r)?),
        11 => Value::I(i64::from_le_bytes(rd(r)?)),
        12 => Value::F(f64::from_le_bytes(rd(r)?)),
        9 => {
            let at = u32_(r)?;
            let n = u64_(r)?;
            if n > 1 << 26 {
                return Err(GgufError::Corrupt("слишком большой массив"));
            }
            match scalar_size(at) {
                Some(sz) => {
                    r.seek(SeekFrom::Current((sz * n) as i64))?;
                }
                None => {
                    for _ in 0..n {
                        value(r, at)?;
                    }
                }
            }
            Value::Array { len: n }
        }
        _ => return Err(GgufError::Corrupt("неизвестный тип значения")),
    })
}

/// Читает заголовок, метаданные и таблицу тензоров из любого `Read + Seek`.
pub fn read<R: Read + Seek>(r: &mut R) -> Result<GgufInfo, GgufError> {
    read_with_arrays(r, &[])
}

/// То же, но содержимое массивов с этими ключами сохраняется в `GgufInfo::arrays`.
pub fn read_with_arrays<R: Read + Seek>(r: &mut R, keep: &[&str]) -> Result<GgufInfo, GgufError> {
    if rd::<4, _>(r)? != *b"GGUF" {
        return Err(GgufError::BadMagic);
    }
    let version = u32_(r)?;
    if !(2..=3).contains(&version) {
        return Err(GgufError::Version(version));
    }
    let n_tensors = u64_(r)?;
    let n_kv = u64_(r)?;
    if n_tensors > 1 << 20 || n_kv > 1 << 20 {
        return Err(GgufError::Corrupt("неправдоподобное число записей"));
    }
    let mut info = GgufInfo {
        version,
        ..Default::default()
    };
    for _ in 0..n_kv {
        let key = string(r)?;
        let t = u32_(r)?;
        if t == 9 && keep.contains(&key.as_str()) {
            let items = array(r)?;
            let len = items.len() as u64;
            info.arrays.insert(key.clone(), items);
            info.meta.insert(key, Value::Array { len });
        } else {
            info.meta.insert(key, value(r, t)?);
        }
    }
    for _ in 0..n_tensors {
        let name = string(r)?;
        let nd = u32_(r)?;
        if nd > 8 {
            return Err(GgufError::Corrupt("слишком много измерений у тензора"));
        }
        let dims = (0..nd).map(|_| u64_(r)).collect::<Result<Vec<_>, _>>()?;
        if dims
            .iter()
            .try_fold(1u64, |n, &d| n.checked_mul(d))
            .is_none()
        {
            return Err(GgufError::Corrupt(
                "число элементов тензора не помещается в 64 бита",
            ));
        }
        let ggml_type = u32_(r)?;
        let offset = u64_(r)?;
        info.tensors.push(TensorInfo {
            name,
            dims,
            ggml_type,
            offset,
        });
    }
    let align = info
        .meta
        .get("general.alignment")
        .and_then(Value::as_u64)
        .filter(|&a| a > 0 && a <= 1 << 20)
        .unwrap_or(32);
    info.data_start = r.stream_position()?.div_ceil(align) * align;
    Ok(info)
}

pub fn read_file_with_arrays(path: &Path, keep: &[&str]) -> Result<GgufInfo, GgufError> {
    read_with_arrays(&mut BufReader::new(File::open(path)?), keep)
}

pub fn read_file(path: &Path) -> Result<GgufInfo, GgufError> {
    read(&mut BufReader::new(File::open(path)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn s(out: &mut Vec<u8>, v: &str) {
        out.extend((v.len() as u64).to_le_bytes());
        out.extend(v.as_bytes());
    }

    /// Собирает минимальный GGUF: MoE-метаданные, массив токенов, два тензора.
    fn sample() -> Vec<u8> {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend(2u64.to_le_bytes()); // тензоров
        b.extend(5u64.to_le_bytes()); // пар ключ-значение
        s(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        s(&mut b, "qwen3moe");
        s(&mut b, "qwen3moe.block_count");
        b.extend(4u32.to_le_bytes());
        b.extend(48u32.to_le_bytes());
        s(&mut b, "qwen3moe.expert_count");
        b.extend(4u32.to_le_bytes());
        b.extend(128u32.to_le_bytes());
        s(&mut b, "qwen3moe.expert_used_count");
        b.extend(4u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        s(&mut b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes()); // массив строк
        b.extend(2u64.to_le_bytes());
        s(&mut b, "a");
        s(&mut b, "bb");
        for (name, dims, ty) in [
            ("blk.3.ffn_gate_exps.weight", vec![2048u64, 768, 128], 12u32),
            ("token_embd.weight", vec![2048, 1000], 1),
        ] {
            s(&mut b, name);
            b.extend((dims.len() as u32).to_le_bytes());
            for d in dims {
                b.extend(d.to_le_bytes());
            }
            b.extend(ty.to_le_bytes());
            b.extend(0u64.to_le_bytes());
        }
        b
    }

    #[test]
    fn reads_moe_metadata_and_skips_token_array() {
        let info = read(&mut Cursor::new(sample())).unwrap();
        assert_eq!(
            (
                info.arch(),
                info.layers(),
                info.experts(),
                info.experts_used()
            ),
            ("qwen3moe", 48, 128, 8)
        );
        assert!(info.is_moe());
        assert_eq!(info.meta["tokenizer.ggml.tokens"], Value::Array { len: 2 });
    }

    #[test]
    fn tensor_table_marks_expert_tensors_and_layers() {
        let info = read(&mut Cursor::new(sample())).unwrap();
        let t = &info.tensors[0];
        assert!(t.is_expert_tensor());
        assert_eq!(t.layer(), Some(3));
        assert_eq!(t.n_elements(), 2048 * 768 * 128);
        assert!(!info.tensors[1].is_expert_tensor());
        assert_eq!(info.tensors[1].layer(), None);
    }

    #[test]
    fn scan_groups_parts_and_skips_projectors() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("author/repo");
        std::fs::create_dir_all(&sub).unwrap();
        for (name, len) in [
            ("m-00001-of-00002.gguf", 10),
            ("m-00002-of-00002.gguf", 5),
            ("mmproj-x.gguf", 1),
            ("solo.GGUF", 3),
            ("notes.txt", 2),
        ] {
            std::fs::write(sub.join(name), vec![0u8; len]).unwrap();
        }
        let mut sizes: Vec<u64> = scan_models(&[dir.path().to_string_lossy().into_owned()])
            .iter()
            .map(|m| m.size_bytes)
            .collect();
        sizes.sort_unstable();
        assert_eq!(sizes, [3, 15]);
    }

    #[test]
    fn rejects_garbage_and_truncated_input() {
        assert!(matches!(
            read(&mut Cursor::new(b"NOPE....".to_vec())),
            Err(GgufError::BadMagic)
        ));
        let mut cut = sample();
        cut.truncate(40);
        assert!(read(&mut Cursor::new(cut)).is_err());
        let mut v9 = sample();
        v9[4] = 9;
        assert!(matches!(
            read(&mut Cursor::new(v9)),
            Err(GgufError::Version(9))
        ));
    }
}
