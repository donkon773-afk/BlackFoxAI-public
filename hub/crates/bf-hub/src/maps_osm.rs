//! Карты: потоковый читатель OSM PBF (населённые пункты для поиска по названию) и проверка архива PMTiles v3.
//! Python: hub_maps.py (`varint`, `fields`, `packed`, `zig`, `signed`, `_dense_places`, `extract_places`,
//! `check_pmtiles`).
//!
//! Читаются только обычные и плотные узлы с тегом place. Формат protobuf, zigzag; блоки ограничены спецификацией
//! OSM (32 МиБ). Значения полей Python не проверяет по типу: там, где поле другого вида (число вместо байтов),
//! Python падает с `TypeError`/`AttributeError`; здесь это ошибка вида `TypeError`.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::{json, Value};

use crate::maps::{maps_err, point, AppErr, Res};

const BLOCK_LIMIT: usize = 32 * 1024 * 1024;
const META_LIMIT: usize = 8 * 1024 * 1024;

/// Значение поля protobuf: число (varint) или байты (длина и данные, фиксированные 4/8 байт).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Val<'a> {
    Int(u128),
    Bytes(&'a [u8]),
}

impl<'a> Val<'a> {
    fn bytes(self) -> Res<&'a [u8]> {
        match self {
            Val::Bytes(b) => Ok(b),
            Val::Int(_) => Err(AppErr::other("TypeError")),
        }
    }

    fn int(self) -> Res<u128> {
        match self {
            Val::Int(n) => Ok(n),
            Val::Bytes(_) => Err(AppErr::other("TypeError")),
        }
    }
}

/// `varint(data, pos)`: до 10 байт (сдвиг до 63), значение может выйти за 64 бита, как целое Python.
pub fn varint(data: &[u8], mut pos: usize) -> Res<(u128, usize)> {
    let mut value: u128 = 0;
    for shift in (0..70).step_by(7) {
        let Some(&b) = data.get(pos) else {
            return Err(maps_err("Оборванный блок PBF"));
        };
        pos += 1;
        value |= ((b & 127) as u128) << shift;
        if b < 128 {
            return Ok((value, pos));
        }
    }
    Err(maps_err("Неверное число PBF"))
}

/// `fields(data)`: ленивый разбор пар (номер, значение); ошибка завершает поток, как исключение в генераторе.
pub struct Fields<'a> {
    data: &'a [u8],
    pos: usize,
    done: bool,
}

pub fn fields(data: &[u8]) -> Fields<'_> {
    Fields {
        data,
        pos: 0,
        done: false,
    }
}

impl<'a> Fields<'a> {
    fn step(&mut self) -> Res<(u128, Val<'a>)> {
        let data = self.data;
        let (key, pos) = varint(data, self.pos)?;
        let (number, wire) = (key >> 3, key & 7);
        let (v, pos) = match wire {
            0 => {
                let (v, pos) = varint(data, pos)?;
                (Val::Int(v), pos)
            }
            2 => {
                let (length, pos) = varint(data, pos)?;
                if pos as u128 + length > data.len() as u128 {
                    return Err(maps_err("Оборванное поле PBF"));
                }
                let end = pos + length as usize;
                (Val::Bytes(&data[pos..end]), end)
            }
            1 | 5 => {
                // срез Python за концом данных короче, позиция уходит за конец — цикл завершается
                let n = if wire == 1 { 8 } else { 4 };
                let (a, b) = (pos.min(data.len()), (pos + n).min(data.len()));
                (Val::Bytes(&data[a..b]), pos + n)
            }
            _ => return Err(maps_err("Неизвестное поле PBF")),
        };
        self.pos = pos;
        Ok((number, v))
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = Res<(u128, Val<'a>)>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.pos >= self.data.len() {
            return None;
        }
        let r = self.step();
        if r.is_err() {
            self.done = true;
        }
        Some(r)
    }
}

/// `dict(fields(data))`: повтор номера заменяет прежнее значение.
fn dict(data: &[u8]) -> Res<HashMap<u128, Val<'_>>> {
    let mut out = HashMap::new();
    for f in fields(data) {
        let (k, v) = f?;
        out.insert(k, v);
    }
    Ok(out)
}

/// `packed(data)`: упакованные varint, лениво.
pub struct Packed<'a> {
    data: &'a [u8],
    pos: usize,
    done: bool,
}

pub fn packed(data: &[u8]) -> Packed<'_> {
    Packed {
        data,
        pos: 0,
        done: false,
    }
}

impl Iterator for Packed<'_> {
    type Item = Res<u128>;

    fn next(&mut self) -> Option<Res<u128>> {
        if self.done || self.pos >= self.data.len() {
            return None;
        }
        match varint(self.data, self.pos) {
            Ok((n, pos)) => {
                self.pos = pos;
                Some(Ok(n))
            }
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

/// `zig(n)`.
pub fn zig(n: u128) -> i128 {
    ((n >> 1) as i128) ^ -((n & 1) as i128)
}

/// `signed(n)`: беззнаковое 64-битное как знаковое.
pub fn signed(n: u128) -> i128 {
    if n >= 1 << 63 {
        n as i128 - (1i128 << 64)
    } else {
        n as i128
    }
}

/// `strings[k]` списка Python: индекс за пределами — `IndexError`.
fn at(strings: &[String], k: u128) -> Res<&str> {
    usize::try_from(k)
        .ok()
        .and_then(|i| strings.get(i))
        .map(String::as_str)
        .ok_or(AppErr::other("IndexError"))
}

/// `next(values)` внутри обычной функции: конец потока — `StopIteration`.
fn next_value(values: &mut Packed<'_>) -> Res<u128> {
    values.next().unwrap_or(Err(AppErr::other("StopIteration")))
}

/// `encode(value)`: varint одного числа.
fn encode(mut value: u128) -> Vec<u8> {
    let mut out = vec![];
    while value >= 128 {
        out.push((value & 127) as u8 | 128);
        value >>= 7;
    }
    out.push(value as u8);
    out
}

type Tags = HashMap<String, String>;

/// `_dense_places(data, strings, place_ids)`: узлы с place находятся до декодирования координат.
///
/// В каноническом packed keys_vals нулевой байт — только разделитель узлов; найденный фрагмент всё равно
/// разбирается как пары ключ/значение. Для избыточных varint (байт продолжения перед нулём) — обычный путь.
pub fn dense_places(
    data: &[u8],
    strings: &[String],
    place_ids: &[usize],
) -> Res<BTreeMap<usize, Tags>> {
    let mut selected = BTreeMap::new();
    if data.windows(2).any(|w| w[0] >= 0x80 && w[1] == 0) {
        let mut pairs: Vec<(u128, u128)> = vec![];
        let mut index = 0usize;
        let mut values = packed(data);
        while let Some(key) = values.next() {
            let key = key?;
            if key == 0 {
                // any(strings[k] == "place" for k in pairs): ключи по порядку до первого place
                let mut found = false;
                for (k, _) in &pairs {
                    if at(strings, *k)? == "place" {
                        found = true;
                        break;
                    }
                }
                if found {
                    let mut tags = Tags::new();
                    for (k, v) in &pairs {
                        tags.insert(at(strings, *k)?.to_string(), at(strings, *v)?.to_string());
                    }
                    selected.insert(index, tags);
                }
                pairs.clear();
                index += 1;
            } else {
                let v = next_value(&mut values)?;
                match pairs.iter_mut().find(|(k, _)| *k == key) {
                    Some(p) => p.1 = v,
                    None => pairs.push((key, v)),
                }
            }
        }
        return Ok(selected);
    }
    let encoded: Vec<Vec<u8>> = place_ids.iter().map(|&i| encode(i as u128)).collect();
    let (mut cursor, mut index, mut search) = (0usize, 0usize, 0usize);
    loop {
        // re.finditer: (?<![\x80-\xff])(?:id1|id2|…) — следующее совпадение не раньше конца предыдущего
        let found = (search..data.len()).find_map(|i| {
            if i > 0 && data[i - 1] >= 0x80 {
                return None;
            }
            encoded
                .iter()
                .find(|e| data[i..].starts_with(e))
                .map(|e| (i, i + e.len()))
        });
        let Some((m_start, m_end)) = found else {
            break;
        };
        search = m_end;
        if m_start < cursor {
            continue;
        }
        let start = data[cursor..m_start]
            .iter()
            .rposition(|&b| b == 0)
            .map_or(0, |p| cursor + p + 1)
            .max(cursor);
        index += data[cursor..start].iter().filter(|&&b| b == 0).count();
        let Some(end) = data[m_end..]
            .iter()
            .position(|&b| b == 0)
            .map(|p| m_end + p)
        else {
            return Err(maps_err("Незавершённые теги DenseNodes"));
        };
        let mut values = packed(&data[start..end]);
        let mut pairs = Tags::new();
        while let Some(key) = values.next() {
            let key = key?;
            // pairs[strings[key]] = strings[next(values)]: правая часть вычисляется первой
            let v = at(strings, next_value(&mut values)?)?.to_string();
            pairs.insert(at(strings, key)?.to_string(), v);
        }
        if pairs.contains_key("place") {
            selected.insert(index, pairs);
        }
        cursor = end + 1;
        index += 1;
    }
    Ok(selected)
}

/// `(off + gran * v) * 1e-9`: целые Python без переполнения; при выходе за i128 — то же число в f64 (такая
/// координата всё равно вне допустимого диапазона).
fn coord(off: i128, gran: i128, v: i128) -> f64 {
    match gran.checked_mul(v).and_then(|p| p.checked_add(off)) {
        Some(n) => n as f64 * 1e-9,
        None => (off as f64 + gran as f64 * v as f64) * 1e-9,
    }
}

const PLACE_KINDS: [&str; 6] = ["city", "town", "village", "hamlet", "suburb", "locality"];

/// `add(tags, lat, lon)` внутри `extract_places`.
fn add(places: &mut Vec<Value>, tags: &Tags, lat: f64, lon: f64) -> Res<()> {
    let Some(kind) = tags
        .get("place")
        .filter(|k| PLACE_KINDS.contains(&k.as_str()))
    else {
        return Ok(());
    };
    let mut names: Vec<&str> = vec![];
    for k in ["name", "name:uk", "name:ru", "name:en"] {
        if let Some(n) = tags.get(k).filter(|n| !n.is_empty()) {
            if !names.contains(&n.as_str()) {
                names.push(n);
            }
        }
    }
    if let Some(first) = names.first() {
        let p = point(&json!([lon, lat]))?;
        places.push(json!({"name": first, "names": names, "point": p, "kind": kind}));
    }
    Ok(())
}

/// `src.read(n)`: не больше n байт, меньше — только в конце файла.
fn read_up_to(src: &mut impl Read, n: usize) -> Res<Vec<u8>> {
    let mut out = vec![];
    src.take(n as u64).read_to_end(&mut out)?;
    Ok(out)
}

/// `zlib.decompressobj().decompress(data, limit + 1)` и признак `eof`; ошибка данных — `zlib.error`.
fn inflate(data: &[u8], limit: usize) -> Res<(Vec<u8>, bool)> {
    let mut d = flate2::Decompress::new(true);
    let mut out = Vec::with_capacity(limit + 1);
    loop {
        let before = (d.total_in(), out.len());
        let consumed = d.total_in() as usize;
        let status = d
            .decompress_vec(
                &data[consumed.min(data.len())..],
                &mut out,
                flate2::FlushDecompress::Finish,
            )
            .map_err(|_| AppErr::other("error"))?;
        if status == flate2::Status::StreamEnd {
            return Ok((out, true));
        }
        if out.len() >= limit + 1 || (d.total_in(), out.len()) == before {
            return Ok((out, false));
        }
    }
}

/// `extract_places(path, check)`: населённые пункты с названиями и точкой [долгота, широта].
pub fn extract_places(path: &Path, check: &dyn Fn() -> Res<()>) -> Res<Vec<Value>> {
    let mut places = vec![];
    let mut src = std::io::BufReader::new(std::fs::File::open(path)?);
    loop {
        check()?;
        let length = read_up_to(&mut src, 4)?;
        if length.is_empty() {
            break;
        }
        if length.len() != 4 {
            return Err(maps_err("Оборванный заголовок OSM"));
        }
        let n = u32::from_be_bytes([length[0], length[1], length[2], length[3]]) as usize;
        if n > 65536 {
            return Err(maps_err("Слишком большой заголовок OSM"));
        }
        let head = read_up_to(&mut src, n)?;
        let header = dict(&head)?;
        let size = header.get(&3).copied().unwrap_or(Val::Int(0)).int()?;
        if !(size > 0 && size <= BLOCK_LIMIT as u128) {
            return Err(maps_err("Недопустимый размер блока OSM"));
        }
        let blob = read_up_to(&mut src, size as usize)?;
        if blob.len() != size as usize {
            return Err(maps_err("Оборванный блок OSM"));
        }
        if header.get(&1) != Some(&Val::Bytes(b"OSMData")) {
            continue;
        }
        let b = dict(&blob)?;
        let inflated;
        let raw: &[u8] = if let Some(v) = b.get(&1) {
            v.bytes()?
        } else if let Some(v) = b.get(&3) {
            let (out, eof) = inflate(v.bytes()?, BLOCK_LIMIT)?;
            if !eof || out.len() > BLOCK_LIMIT {
                return Err(maps_err("Слишком большой распакованный блок OSM"));
            }
            inflated = out;
            &inflated
        } else {
            return Err(maps_err("OSM: поддерживается сжатие zlib или без сжатия"));
        };
        let block: Vec<(u128, Val<'_>)> = fields(raw).collect::<Res<_>>()?;
        let meta: HashMap<u128, Val<'_>> = block.iter().copied().collect();
        let table_raw = meta.get(&1).ok_or(AppErr::other("KeyError"))?.bytes()?;
        let mut table = vec![];
        for f in fields(table_raw) {
            let (k, v) = f?;
            if k == 1 {
                table.push(v);
            }
        }
        let place_ids: Vec<usize> = table
            .iter()
            .enumerate()
            .filter(|(_, v)| **v == Val::Bytes(b"place"))
            .map(|(i, _)| i)
            .collect();
        if place_ids.is_empty() {
            continue;
        }
        let strings: Vec<String> = table
            .iter()
            .map(|v| {
                let b = v.bytes()?;
                String::from_utf8(b.to_vec()).map_err(|_| AppErr::other("UnicodeDecodeError"))
            })
            .collect::<Res<_>>()?;
        let gran = meta.get(&17).copied().unwrap_or(Val::Int(100)).int()? as i128;
        let lat_off = signed(meta.get(&19).copied().unwrap_or(Val::Int(0)).int()?);
        let lon_off = signed(meta.get(&20).copied().unwrap_or(Val::Int(0)).int()?);
        for (kind, group) in &block {
            if *kind != 2 {
                continue;
            }
            for item in fields(group.bytes()?) {
                let (typ, node) = item?;
                if typ == 1 {
                    let node = dict(node.bytes()?)?;
                    let empty = Val::Bytes(b"");
                    let mut keys = packed(node.get(&2).copied().unwrap_or(empty).bytes()?);
                    let mut vals = packed(node.get(&3).copied().unwrap_or(empty).bytes()?);
                    let mut tags = Tags::new();
                    // {strings[k]: strings[v] for k, v in zip(keys, vals)}
                    while let Some(k) = keys.next() {
                        let k = k?;
                        let Some(v) = vals.next() else { break };
                        let v = v?;
                        let key = at(&strings, k)?.to_string();
                        tags.insert(key, at(&strings, v)?.to_string());
                    }
                    let y = node.get(&8).ok_or(AppErr::other("KeyError"))?.int()?;
                    let lat = coord(lat_off, gran, zig(y));
                    let x = node.get(&9).ok_or(AppErr::other("KeyError"))?.int()?;
                    let lon = coord(lon_off, gran, zig(x));
                    add(&mut places, &tags, lat, lon)?;
                } else if typ == 2 {
                    let dense = dict(node.bytes()?)?;
                    let empty = Val::Bytes(b"");
                    let selected = dense_places(
                        dense.get(&10).copied().unwrap_or(empty).bytes()?,
                        &strings,
                        &place_ids,
                    )?;
                    let Some(&last) = selected.keys().next_back() else {
                        continue;
                    };
                    let mut ys = packed(dense.get(&8).copied().unwrap_or(empty).bytes()?);
                    let mut xs = packed(dense.get(&9).copied().unwrap_or(empty).bytes()?);
                    let (mut lat, mut lon) = (0i128, 0i128);
                    let mut index = 0usize;
                    loop {
                        let Some(y) = ys.next() else { break };
                        let y = y?;
                        let Some(x) = xs.next() else { break };
                        let x = x?;
                        lat += zig(y);
                        lon += zig(x);
                        if let Some(tags) = selected.get(&index) {
                            add(
                                &mut places,
                                tags,
                                coord(lat_off, gran, lat),
                                coord(lon_off, gran, lon),
                            )?;
                        }
                        if index == last {
                            break;
                        }
                        index += 1;
                    }
                }
            }
        }
    }
    Ok(places)
}

fn u64_at(h: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(h[off..off + 8].try_into().unwrap())
}

fn i32_at(h: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(h[off..off + 4].try_into().unwrap())
}

/// `json.loads(bytes)`: UTF-8 (метка BOM снимается); иная кодировка или неверный JSON — ошибка разбора.
pub(crate) fn json_bytes(data: &[u8]) -> Res<Value> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let text = std::str::from_utf8(data).map_err(|_| AppErr::other("UnicodeDecodeError"))?;
    Ok(serde_json::from_str(text)?)
}

/// `check_pmtiles(path)`: заголовок v3, отрезки внутри файла, границы и масштаб, метаданные JSON (без сжатия или
/// gzip) не больше 8 МБ.
pub fn check_pmtiles(path: &Path) -> Res<Value> {
    let mut f = std::fs::File::open(path)?;
    let header = read_up_to(&mut f, 127)?;
    if header.len() != 127 || &header[..8] != b"PMTiles\x03" {
        return Err(maps_err("Ожидается PMTiles версии 3"));
    }
    let size = f.metadata()?.len();
    for offset in [8, 24, 40, 56] {
        let (start, length) = (u64_at(&header, offset), u64_at(&header, offset + 8));
        if start < 127 || start as u128 + length as u128 > size as u128 {
            return Err(maps_err("Оборванный файл PMTiles"));
        }
    }
    let (minzoom, maxzoom) = (header[100], header[101]);
    let bounds: Vec<f64> = (0..4)
        .map(|i| i32_at(&header, 102 + 4 * i) as f64 / 1e7)
        .collect();
    if !(minzoom <= maxzoom
        && maxzoom <= 30
        && -180.0 <= bounds[0]
        && bounds[0] <= bounds[2]
        && bounds[2] <= 180.0
        && -90.0 <= bounds[1]
        && bounds[1] <= bounds[3]
        && bounds[3] <= 90.0)
    {
        return Err(maps_err("Неверные границы или масштаб PMTiles"));
    }
    let (start, length) = (u64_at(&header, 24), u64_at(&header, 32));
    if !(length > 0 && length <= META_LIMIT as u64) {
        return Err(maps_err("Недопустимый размер метаданных PMTiles"));
    }
    f.seek(SeekFrom::Start(start))?;
    let mut metadata = read_up_to(&mut f, length as usize)?;
    if header[97] == 2 {
        let mut out = vec![];
        let res = flate2::read::GzDecoder::new(&metadata[..])
            .take(META_LIMIT as u64 + 1)
            .read_to_end(&mut out);
        match res {
            Ok(_) if out.len() <= META_LIMIT => {}
            Ok(_) => return Err(maps_err("Слишком большие метаданные PMTiles")),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err(maps_err("Слишком большие метаданные PMTiles"))
            }
            Err(_) => return Err(AppErr::other("error")),
        }
        metadata = out;
    } else if header[97] != 1 {
        return Err(maps_err("Неизвестное сжатие метаданных PMTiles"));
    }
    let metadata = json_bytes(&metadata)?;
    let layers_ok = match metadata.as_object() {
        Some(m) => m.get("vector_layers").is_none_or(Value::is_array),
        None => false,
    };
    if !layers_ok {
        return Err(maps_err("Неверные метаданные PMTiles"));
    }
    Ok(
        json!({"version": 3, "size": size, "bounds": bounds, "minzoom": minzoom, "maxzoom": maxzoom,
        "metadata": metadata}),
    )
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;

    pub fn vint(n: u128) -> Vec<u8> {
        encode(n)
    }

    /// `pb(key, value)`: поле байтов или число.
    pub fn pb_bytes(key: u128, value: &[u8]) -> Vec<u8> {
        let mut out = vint(key * 8 + 2);
        out.extend(vint(value.len() as u128));
        out.extend(value);
        out
    }

    pub fn pb_int(key: u128, value: u128) -> Vec<u8> {
        let mut out = vint(key * 8);
        out.extend(vint(value));
        out
    }

    fn zz(n: i64) -> u128 {
        ((n << 1) ^ (n >> 63)) as u64 as u128
    }

    /// `tiny_osm(path)` из tests/test_hub_maps.py: плотный и обычный узел Киева.
    pub fn tiny_osm(path: &Path) {
        let strings: Vec<u8> = ["", "place", "city", "name", "Київ", "name:ru", "Киев"]
            .iter()
            .flat_map(|v| pb_bytes(1, v.as_bytes()))
            .collect();
        let tags: Vec<u8> = [1u128, 2, 3, 4, 5, 6, 0]
            .iter()
            .flat_map(|&v| vint(v))
            .collect();
        let mut dense = pb_bytes(1, &vint(zz(1)));
        dense.extend(pb_bytes(8, &vint(zz(504500000))));
        dense.extend(pb_bytes(9, &vint(zz(305200000))));
        dense.extend(pb_bytes(10, &tags));
        let mut keys = vint(1);
        keys.extend(vint(3));
        let mut vals = vint(2);
        vals.extend(vint(4));
        let mut plain = pb_int(1, zz(2));
        plain.extend(pb_bytes(2, &keys));
        plain.extend(pb_bytes(3, &vals));
        plain.extend(pb_int(8, zz(504500000)));
        plain.extend(pb_int(9, zz(305200000)));
        let mut group = pb_bytes(2, &dense);
        group.extend(pb_bytes(1, &plain));
        let mut block = pb_bytes(1, &strings);
        block.extend(pb_bytes(2, &group));
        block.extend(pb_int(17, 100));
        let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
        z.write_all(&block).unwrap();
        let mut blob = pb_int(2, block.len() as u128);
        blob.extend(pb_bytes(3, &z.finish().unwrap()));
        let mut header = pb_bytes(1, b"OSMData");
        header.extend(pb_int(3, blob.len() as u128));
        let mut out = (header.len() as u32).to_be_bytes().to_vec();
        out.extend(header);
        out.extend(blob);
        std::fs::write(path, out).unwrap();
    }

    /// `tiny_pmtiles(path)`: пустой, но структурно верный PMTiles v3 с JSON-метаданными.
    pub fn tiny_pmtiles(path: &Path) -> Vec<u8> {
        let mut header = vec![0u8; 127];
        header[..8].copy_from_slice(b"PMTiles\x03");
        for (i, v) in [127u64, 1, 128, 2, 130, 0, 130, 0].iter().enumerate() {
            header[8 + 8 * i..16 + 8 * i].copy_from_slice(&v.to_le_bytes());
        }
        header[96..102].copy_from_slice(&[1, 1, 1, 1, 0, 0]);
        header.extend(b"\0{}");
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(path, &header).unwrap();
        header
    }

    fn no_check() -> Res<()> {
        Ok(())
    }

    #[test]
    fn places_from_tiny_osm_wire_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tiny.osm.pbf");
        tiny_osm(&path);
        let out = extract_places(&path, &no_check).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["names"], json!(["Київ", "Киев"]));
        assert_eq!(out[0]["name"], "Київ");
        assert_eq!(out[0]["kind"], "city");
        let p = out[0]["point"].as_array().unwrap();
        assert!((p[0].as_f64().unwrap() - 30.52).abs() < 1e-9);
        assert!((p[1].as_f64().unwrap() - 50.45).abs() < 1e-9);
        assert_eq!(out[1]["names"], json!(["Київ"]));
        std::fs::write(&path, b"\xff\xff\xff\xff").unwrap();
        let e = extract_places(&path, &no_check).unwrap_err();
        assert_eq!(
            (e.kind, e.msg.as_str()),
            ("MapsError", "Слишком большой заголовок OSM")
        );
        std::fs::write(&path, b"not a pbf").unwrap();
        assert_eq!(
            extract_places(&path, &no_check).unwrap_err().kind,
            "MapsError"
        );
        std::fs::write(&path, b"").unwrap();
        assert!(extract_places(&path, &no_check).unwrap().is_empty());
        // проверка вызывается перед каждым блоком
        tiny_osm(&path);
        let stop = || Err(maps_err("стоп"));
        assert_eq!(extract_places(&path, &stop).unwrap_err().msg, "стоп");
    }

    #[test]
    fn dense_prefilter_matches_paired_tags_with_multibyte_indices() {
        let mut strings: Vec<String> = vec!["".into()];
        strings.extend((1..140).map(|i| format!("s{i}")));
        strings.extend(["place", "city", "name", "Kyiv"].map(String::from));
        let rows: [&[u128]; 7] = [
            &[],
            &[1, 140],
            &[142, 143, 140, 141],
            &[],
            &[140, 141, 142, 143],
            &[],
            &[130, 131],
        ];
        let mut data = vec![];
        for row in rows {
            for &v in row {
                data.extend(vint(v));
            }
            data.push(0);
        }
        let got = dense_places(&data, &strings, &[140]).unwrap();
        let tags = |pairs: &[(&str, &str)]| -> Tags {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let want: BTreeMap<usize, Tags> = [
            (2, tags(&[("name", "Kyiv"), ("place", "city")])),
            (4, tags(&[("place", "city"), ("name", "Kyiv")])),
        ]
        .into_iter()
        .collect();
        assert_eq!(got, want);
        // избыточный varint разрешён protobuf: ноль внутри не считается границей
        let mut data = b"\x8c\x81\x00".to_vec();
        data.extend(vint(141));
        data.push(0);
        let got = dense_places(&data, &strings, &[140]).unwrap();
        assert_eq!(got, [(0, tags(&[("place", "city")]))].into_iter().collect());
        // незавершённые теги
        let mut data = vint(140);
        data.extend(vint(141));
        assert_eq!(
            dense_places(&data, &strings, &[140]).unwrap_err().msg,
            "Незавершённые теги DenseNodes"
        );
    }

    #[test]
    fn varints_fields_zigzag() {
        assert_eq!(varint(&[0x96, 0x01], 0).unwrap(), (150, 2));
        assert_eq!(varint(&[0x80], 0).unwrap_err().msg, "Оборванный блок PBF");
        assert_eq!(
            varint(&[0xff; 11], 0).unwrap_err().msg,
            "Неверное число PBF"
        );
        assert_eq!(zig(1), -1);
        assert_eq!(zig(2), 1);
        assert_eq!(signed(u64::MAX as u128), -1);
        let f: Vec<_> = fields(&[0x08, 0x05, 0x12, 0x02, b'h', b'i']).collect();
        assert_eq!(f[0].as_ref().unwrap(), &(1, Val::Int(5)));
        assert_eq!(f[1].as_ref().unwrap(), &(2, Val::Bytes(b"hi")));
        assert_eq!(
            fields(&[0x12, 0x05, b'h']).next().unwrap().unwrap_err().msg,
            "Оборванное поле PBF"
        );
        assert_eq!(
            fields(&[0x0b]).next().unwrap().unwrap_err().msg,
            "Неизвестное поле PBF"
        );
        // фиксированные 8 байт за концом данных: короткий срез, разбор завершается
        let f: Vec<_> = fields(&[0x09, 1, 2]).collect();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].as_ref().unwrap(), &(1, Val::Bytes(&[1, 2])));
    }

    #[test]
    fn pmtiles_reads_gzip_metadata_bounds_and_zoom() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("map.pmtiles");
        let raw = tiny_pmtiles(&path);
        let info = check_pmtiles(&path).unwrap();
        assert_eq!(info["metadata"], json!({}));
        let mut header = raw[..127].to_vec();
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
        gz.write_all(br#"{"vector_layers":[{"id":"place"}]}"#)
            .unwrap();
        let encoded = gz.finish().unwrap();
        let end = 128 + encoded.len() as u64;
        for (i, v) in [128u64, encoded.len() as u64, end, 0, end, 0]
            .iter()
            .enumerate()
        {
            header[24 + 8 * i..32 + 8 * i].copy_from_slice(&v.to_le_bytes());
        }
        header[97] = 2;
        header[100..102].copy_from_slice(&[0, 14]);
        for (i, v) in [220000000i32, 440000000, 410000000, 530000000]
            .iter()
            .enumerate()
        {
            header[102 + 4 * i..106 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        let mut file = header.clone();
        file.push(0);
        file.extend(&encoded);
        std::fs::write(&path, &file).unwrap();
        let info = check_pmtiles(&path).unwrap();
        assert_eq!(info["bounds"], json!([22.0, 44.0, 41.0, 53.0]));
        assert_eq!(info["maxzoom"], 14);
        assert_eq!(info["metadata"]["vector_layers"], json!([{"id": "place"}]));
        for (offset, value) in [(100usize, 15u8), (97, 3)] {
            let mut broken = file.clone();
            broken[offset] = value;
            let other = dir.path().join("broken.pmtiles");
            std::fs::write(&other, broken).unwrap();
            assert_eq!(check_pmtiles(&other).unwrap_err().kind, "MapsError");
        }
        std::fs::write(&path, b"broken").unwrap();
        assert_eq!(
            check_pmtiles(&path).unwrap_err().msg,
            "Ожидается PMTiles версии 3"
        );
        let mut cut = raw.clone();
        cut.truncate(128);
        std::fs::write(&path, cut).unwrap();
        assert_eq!(
            check_pmtiles(&path).unwrap_err().msg,
            "Оборванный файл PMTiles"
        );
    }
}
