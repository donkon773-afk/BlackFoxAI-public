//! Раздел «Файлы» (hub_toolbox/tools_files.py): работает только с содержимым вложений, без путей на машине.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::t_docs::arc::{self, py_int, py_strip, take_chars, Bytes, SErr, Src, Tar, ZipArchive};
use crate::{FileArg, Out, Res, A};

const MAX_ARCHIVE_FILES: usize = 2000;
const MAX_ARCHIVE_SIZE: u64 = 64 << 20;
const MAX_MEMBER_SIZE: u64 = 32 << 20;
const S_IFMT: u32 = 0o170000;

pub fn run(id: &str, a: &A) -> Option<Res> {
    let file = || a.file("file").ok_or_else(|| "Файл не получен".to_string());
    Some(match id {
        "files.info" => file().map(info),
        "files.zip_pack" => zip_pack(a.files("files"), a.str("name")),
        "files.zip_list" => file().and_then(zip_list),
        "files.zip_unpack" => file().and_then(zip_unpack),
        "files.tar_list" => file().and_then(tar_list),
        "files.compare" => match (a.file("first"), a.file("second")) {
            (Some(x), Some(y)) => Ok(compare(&x.data, &y.data)),
            _ => Err("Нужны два файла".into()),
        },
        "files.hexview" => file().and_then(|f| hexview(&f.data, a.int("offset").unwrap_or(0), a.int("length").unwrap_or(256))),
        "files.image_metadata" => file().and_then(|f| image_metadata(&f.data)),
        "files.strip_metadata" => file().and_then(strip_metadata),
        _ => return None,
    })
}

fn human_size(size: u64) -> String {
    let mut value = size as f64;
    for unit in ["Б", "КБ", "МБ"] {
        if value < 1024.0 {
            return if unit == "Б" { format!("{size} Б") } else { format!("{value:.2} {unit}") };
        }
        value /= 1024.0;
    }
    format!("{value:.2} ГБ")
}

/// Ключ сравнения имён без учёта регистра (`str.casefold`): «STRASSE» и «straße» совпадают.
fn casefold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'ı' => out.push(c),
            'ẞ' => out.push_str("ss"),
            _ => out.extend(c.to_uppercase().flat_map(char::to_lowercase)),
        }
    }
    out
}

/// `posixpath.splitext`: точки в начале имени расширением не считаются.
fn splitext(p: &str) -> (&str, &str) {
    let start = p.rfind('/').map_or(0, |i| i + 1);
    match p.rfind('.') {
        Some(dot) if dot > start && p[start..dot].bytes().any(|b| b != b'.') => p.split_at(dot),
        _ => (p, ""),
    }
}

// ---- сведения --------------------------------------------------------------------------------------------------------

fn file_type(d: &[u8]) -> &'static str {
    const SIGNATURES: [(&[u8], &str); 16] = [
        (b"\x89PNG\r\n\x1a\n", "PNG"),
        (b"\xff\xd8\xff", "JPEG"),
        (b"GIF87a", "GIF"),
        (b"GIF89a", "GIF"),
        (b"BM", "BMP"),
        (b"%PDF-", "PDF"),
        (b"PK\x03\x04", "ZIP"),
        (b"PK\x05\x06", "ZIP"),
        (b"PK\x07\x08", "ZIP"),
        (b"\x1f\x8b", "GZIP"),
        (b"BZh", "BZIP2"),
        (b"\xfd7zXZ\x00", "XZ"),
        (b"7z\xbc\xaf\x27\x1c", "7Z"),
        (b"Rar!\x1a\x07", "RAR"),
        (b"SQLite format 3\x00", "SQLite"),
        (b"\x7fELF", "ELF"),
    ];
    if let Some((_, name)) = SIGNATURES.iter().find(|(s, _)| d.starts_with(s)) {
        return name;
    }
    if d.len() >= 12 && &d[..4] == b"RIFF" && &d[8..12] == b"WEBP" {
        "WebP"
    } else if d.len() >= 262 && &d[257..262] == b"ustar" {
        "TAR"
    } else if d.starts_with(b"MZ") {
        "PE"
    } else if d.is_empty() {
        "Пустой файл"
    } else if !d[..d.len().min(4096)].contains(&0) && std::str::from_utf8(&d[..d.len().min(65536)]).is_ok() {
        "Текст UTF-8"
    } else {
        "Неизвестный формат"
    }
}

fn be16(d: &[u8], p: usize) -> i64 {
    i64::from(u16::from_be_bytes([d[p], d[p + 1]]))
}

fn be32(d: &[u8], p: usize) -> u32 {
    u32::from_be_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]])
}

fn image_size(d: &[u8]) -> Option<(i64, i64)> {
    let le = |p: usize, n: usize| (0..n).map(|i| i64::from(d[p + i]) << (8 * i)).sum::<i64>();
    if d.starts_with(b"\x89PNG\r\n\x1a\n") && d.len() >= 24 && &d[12..16] == b"IHDR" {
        return Some((be32(d, 16).into(), be32(d, 20).into()));
    }
    if (d.starts_with(b"GIF87a") || d.starts_with(b"GIF89a")) && d.len() >= 10 {
        return Some((le(6, 2), le(8, 2)));
    }
    if d.starts_with(b"BM") && d.len() >= 26 {
        let side = |p: usize| i64::from(le(p, 4) as u32 as i32).abs();
        return Some((side(18), side(22)));
    }
    if d.starts_with(b"\xff\xd8\xff") {
        return jpeg_size(d);
    }
    if d.len() >= 30 && &d[..4] == b"RIFF" && &d[8..12] == b"WEBP" {
        match &d[12..16] {
            b"VP8X" => return Some((1 + le(24, 3), 1 + le(27, 3))),
            b"VP8 " if d[23..26] == [0x9d, 0x01, 0x2a] => return Some((le(26, 2) & 0x3fff, le(28, 2) & 0x3fff)),
            b"VP8L" if d[20] == 0x2f => {
                let bits = le(21, 4);
                return Some((1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff)));
            }
            _ => {}
        }
    }
    None
}

fn info(f: &FileArg) -> Out {
    let (d, kind) = (&f.data, file_type(&f.data));
    let size = image_size(d);
    let digest = hex::encode(Sha256::digest(d));
    let mut rows = vec![
        vec![json!("Имя"), json!(f.name)],
        vec![json!("Размер"), json!(format!("{} байт ({})", d.len(), human_size(d.len() as u64)))],
        vec![json!("Тип по сигнатуре"), json!(kind)],
        vec![json!("SHA-256"), json!(digest)],
    ];
    let mut text = format!("Файл «{}»: {kind}, {} байт.\nSHA-256: {digest}", f.name, d.len());
    if let Some((w, h)) = size {
        rows.push(vec![json!("Размеры изображения"), json!(format!("{w} × {h} пикселей"))]);
        text += &format!("\nИзображение: {w} × {h} пикселей.");
    }
    Out::text(text).table(&["Свойство", "Значение"], rows).data(json!({
        "name": f.name, "size": d.len(), "type": kind, "sha256": digest,
        "width": size.map(|s| s.0), "height": size.map(|s| s.1),
    }))
}

// ---- архивы ----------------------------------------------------------------------------------------------------------

/// Имя файла внутри архива: только относительный путь без «..», дисков и служебных символов.
fn safe_member_name(name: &str) -> Result<String, String> {
    if name.is_empty() || name.contains('\0') {
        return Err("Архив содержит пустое или неверное имя файла".into());
    }
    if name.chars().any(|c| c < ' ' || c == '\x7f') {
        return Err("Имя файла в архиве содержит служебные символы".into());
    }
    let unsafe_part = |p: &str| matches!(p, "" | "." | "..") || p.contains(':');
    if name.contains('\\') || name.split('/').any(unsafe_part) {
        return Err(format!("Небезопасный путь в архиве: {}", take_chars(name, 160)));
    }
    Ok(name.to_string())
}

fn download_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = last.chars().filter(|&c| c >= ' ' && c != '\x7f').collect();
    let clean = py_strip(&clean);
    if clean.is_empty() { "file".into() } else { clean.into() }
}

fn open_zip(f: &FileArg) -> Result<ZipArchive, String> {
    let z = ZipArchive::open(&Bytes::from(f.data.as_slice()))
        .map_err(|_| "Не удалось открыть ZIP-архив: файл повреждён или имеет другой формат".to_string())?;
    if z.infos.len() > MAX_ARCHIVE_FILES {
        return Err(format!("В архиве больше {MAX_ARCHIVE_FILES} записей: похоже на архивную бомбу"));
    }
    if zip_total(&z) > u128::from(MAX_ARCHIVE_SIZE) {
        return Err("Распакованный объём больше 64 МБ: архив отклонён как возможная бомба".into());
    }
    Ok(z)
}

fn zip_total(z: &ZipArchive) -> u128 {
    z.infos.iter().map(|i| u128::from(i.fsize)).sum()
}

fn zip_pack(files: &[FileArg], name: &str) -> Res {
    if files.iter().map(|f| f.data.len() as u64).sum::<u64>() > MAX_ARCHIVE_SIZE {
        return Err("Общий размер файлов больше 64 МБ".into());
    }
    let (mut used, mut names) = (HashSet::new(), vec![]);
    for f in files {
        let original = safe_member_name(&f.name)?;
        let (base, ext) = splitext(&original);
        let (mut name, mut number) = (original.clone(), 2);
        while !used.insert(casefold(&name)) {
            name = format!("{base} ({number}){ext}");
            number += 1;
        }
        names.push(name);
    }
    let parts = names.iter().zip(files).map(|(n, f)| (n.as_str(), f.data.as_slice()));
    let data = crate::t_docs::zip_bytes(parts).map_err(|_| "Не удалось создать ZIP-архив".to_string())?;
    if data.len() as u64 > MAX_ARCHIVE_SIZE + (1 << 20) {
        return Err("Получившийся ZIP-архив слишком большой".into());
    }
    let mut name = download_name(if name.is_empty() { "archive.zip" } else { name });
    if !name.to_lowercase().ends_with(".zip") {
        name += ".zip";
    }
    let text = format!("Создан архив «{name}»: файлов {}, размер {}.", files.len(), human_size(data.len() as u64));
    let answer = json!({"name": name, "size": data.len(), "files": names});
    Ok(Out::text(text).file(name, data).data(answer))
}

fn zip_list(f: &FileArg) -> Res {
    let z = open_zip(f)?;
    let (mut rows, mut entries) = (vec![], vec![]);
    for i in &z.infos {
        let dir = i.name.ends_with('/');
        rows.push(if dir {
            vec![json!(i.name), json!("Папка"), json!("—")]
        } else {
            vec![json!(i.name), json!(i.fsize), json!(i.csize)]
        });
        entries.push(json!({"name": i.name, "size": i.fsize, "compressed_size": i.csize,
                            "directory": dir, "encrypted": i.flags & 1 != 0}));
    }
    let total = zip_total(&z) as u64;
    let count = entries.len();
    Ok(Out::text(format!("В ZIP-архиве записей: {count}, общий распакованный размер: {}.", human_size(total)))
        .table(&["Имя", "Размер, Б", "Сжатый размер, Б"], rows)
        .data(json!({"entries": entries, "count": count, "total_size": total})))
}

fn read_zip_member(z: &mut ZipArchive, i: usize) -> Result<Vec<u8>, String> {
    let (flags, fsize, name) = (z.infos[i].flags, z.infos[i].fsize, take_chars(&z.infos[i].name, 160).to_string());
    if flags & 1 != 0 {
        return Err("Зашифрованные ZIP-архивы не поддерживаются".into());
    }
    if fsize > MAX_MEMBER_SIZE {
        return Err(format!("Файл «{name}» после распаковки больше 32 МБ"));
    }
    let data = z.open_read(i, MAX_MEMBER_SIZE as usize + 1).map_err(|_| {
        format!("Не удалось распаковать «{name}»: архив повреждён или использует неподдерживаемый метод")
    })?;
    if data.len() as u64 != fsize {
        return Err(format!("Архив повреждён: размер файла «{name}» не совпадает с оглавлением"));
    }
    Ok(data)
}

fn zip_unpack(f: &FileArg) -> Res {
    let mut z = open_zip(f)?;
    let (mut output, mut total, mut seen) = (vec![], 0u64, HashSet::new());
    for i in 0..z.infos.len() {
        let info = &z.infos[i];
        let dir = info.name.ends_with('/');
        let clean = safe_member_name(if dir { info.name.trim_end_matches('/') } else { &info.name })?;
        let shown = take_chars(&clean, 160);
        if !seen.insert(casefold(&clean)) {
            return Err(format!("В архиве повторяется путь «{shown}»"));
        }
        match (info.external_attr >> 16) & S_IFMT {
            0o120000 => return Err(format!("Символические ссылки в архиве запрещены: {shown}")),
            0 | 0o100000 | 0o040000 => {}
            _ => return Err(format!("Специальные файлы в архиве запрещены: {shown}")),
        }
        if dir {
            continue;
        }
        let data = read_zip_member(&mut z, i)?;
        total += data.len() as u64;
        if total > MAX_ARCHIVE_SIZE {
            return Err("Распакованный объём больше 64 МБ: архив отклонён".into());
        }
        output.push((clean, data));
    }
    if output.is_empty() {
        return Err("В архиве нет файлов для распаковки".into());
    }
    let list: Vec<Value> = output.iter().map(|(n, d)| json!({"name": n, "size": d.len()})).collect();
    let text = format!(
        "Распаковано файлов: {}, общий размер: {}. Пути проверены, ссылки и специальные файлы запрещены.",
        output.len(),
        human_size(total)
    );
    let mut out = Out::text(text).data(json!({"files": list, "total_size": total}));
    out.files = output;
    Ok(out)
}

/// `tarfile._Stream`: распакован только первый поток, обрыв сжатых данных — просто конец.
struct Unpacked {
    source: Box<dyn Read>,
    done: bool,
}

impl Src for Unpacked {
    fn chunk(&mut self, n: usize) -> Result<Vec<u8>, SErr> {
        // по блоку TAR: при обрыве xz и lzma пропадает только недочитанный блок
        let (mut out, mut block) = (vec![], [0u8; 512]);
        while !self.done && out.len() < n.min(1 << 20) {
            let want = block.len().min(n - out.len());
            match self.source.read(&mut block[..want]) {
                Ok(0) => self.done = true,
                Ok(k) => out.extend_from_slice(&block[..k]),
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => self.done = true,
                Err(e) => return Err(SErr::Os(e.to_string())),
            }
        }
        Ok(out)
    }
}

/// Длина заголовка gzip (имя, комментарий и дополнительные поля).
fn gzip_header(d: &[u8]) -> Option<usize> {
    let flag = *d.get(3)?;
    let mut p = 10;
    if flag & 4 != 0 {
        p += 2 + usize::from(*d.get(p)?) + 256 * usize::from(*d.get(p + 1)?);
    }
    for bit in [8, 16] {
        if flag & bit != 0 {
            p += d.get(p..)?.iter().position(|&b| b == 0)? + 1;
        }
    }
    p += if flag & 2 != 0 { 2 } else { 0 };
    (p <= d.len()).then_some(p)
}

fn tar_source(data: &Bytes) -> Option<Unpacked> {
    let mut at = std::io::Cursor::new(data.clone());
    let source: Box<dyn Read> = if data.starts_with(b"\x1f\x8b\x08") {
        at.set_position(gzip_header(data)? as u64);
        Box::new(flate2::read::DeflateDecoder::new(at))
    } else if data.starts_with(b"BZh") && data.get(4..10) == Some(b"1AY&SY") {
        Box::new(bzip2::read::BzDecoder::new(at))
    } else if data.starts_with(b"\xfd7zXZ") {
        Box::new(lzma_rust2::XzReader::new_mem_limit(at, false, arc::XZ_MEM_KB))
    } else if data.starts_with(b"\x5d\x00\x00\x80") {
        Box::new(lzma_rust2::LzmaReader::new_mem_limit(at, arc::XZ_MEM_KB, None).ok()?)
    } else {
        Box::new(at)
    };
    Some(Unpacked { source, done: false })
}

fn tar_list(f: &FileArg) -> Res {
    let bad = || "Не удалось открыть TAR-архив: файл повреждён или имеет другой формат".to_string();
    let source = tar_source(&Bytes::from(f.data.as_slice())).ok_or_else(bad)?;
    // общий предел распаковки: записи особых типов в объявленный объём не входят, а место занимают
    let mut tar = Tar::new(Box::new(source), arc::MAX_SCAN);
    let (mut total, mut rows, mut entries) = (0i64, vec![], vec![]);
    let next = |tar: &mut Tar| {
        tar.next().map_err(|e| match e {
            arc::ArcErr::Budget(m) => format!("Не удалось прочитать TAR-архив: {m}, возможная архивная бомба"),
            _ => bad(),
        })
    };
    while let Some(m) = next(&mut tar)? {
        if entries.len() >= MAX_ARCHIVE_FILES {
            return Err(format!("В TAR-архиве больше {MAX_ARCHIVE_FILES} записей"));
        }
        if m.isreg() {
            total = total.saturating_add(m.size);
            if total > MAX_ARCHIVE_SIZE as i64 {
                return Err("Объявленный объём TAR-архива больше 64 МБ: возможная архивная бомба".into());
            }
        }
        let kind = match m.typ {
            _ if m.isreg() => "Файл",
            _ if m.isdir() => "Папка",
            b'1' | b'2' => "Ссылка",
            _ => "Другой тип",
        };
        rows.push(vec![json!(m.name), json!(kind), if m.isreg() { json!(m.size) } else { json!("—") }]);
        entries.push(json!({"name": m.name, "size": m.size, "type": kind}));
    }
    let count = entries.len();
    let size = human_size(total.max(0) as u64);
    Ok(Out::text(format!("В TAR-архиве записей: {count}, размер обычных файлов: {size}."))
        .table(&["Имя", "Тип", "Размер, Б"], rows)
        .data(json!({"entries": entries, "count": count, "total_size": total})))
}

// ---- сравнение и просмотр байтов ---------------------------------------------------------------------------------------

fn compare(a: &[u8], b: &[u8]) -> Out {
    let common = a.len().min(b.len());
    let at = a.iter().zip(b).position(|(x, y)| x != y).or((a.len() != b.len()).then_some(common));
    let (text, difference) = match at {
        None => (format!("Файлы полностью одинаковые: {} байт.", a.len()), Value::Null),
        Some(p) => {
            let show = |v: Option<&u8>| v.map_or("файл закончился".to_string(), |v| format!("0x{v:02X}"));
            let (l, r) = (a.get(p), b.get(p));
            let text = format!(
                "Файлы различаются. Первое различие — смещение {p} (0x{p:X}).\nПервый файл: {}; второй файл: {}.",
                show(l),
                show(r)
            );
            (text, json!({"offset": p, "first_byte": l, "second_byte": r}))
        }
    };
    Out::text(text).data(json!({"equal": at.is_none(), "first_size": a.len(), "second_size": b.len(),
                                "first_difference": difference}))
}

fn hexview(data: &[u8], offset: i64, length: i64) -> Res {
    let offset = offset.max(0) as usize;
    if offset > data.len() || (offset == data.len() && !data.is_empty()) {
        return Err("Смещение находится за концом файла".into());
    }
    let piece = &data[offset..data.len().min(offset + length.max(0) as usize)];
    if piece.is_empty() {
        return Ok(Out::text("Файл пуст: показывать байты не нужно.")
            .data(json!({"offset": offset, "length": 0, "lines": []})));
    }
    let hex = |part: &[u8]| part.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
    let lines: Vec<String> = piece
        .chunks(16)
        .enumerate()
        .map(|(n, row)| {
            let (left, right) = row.split_at(row.len().min(8));
            let shown: String = row.iter().map(|&b| if (32..=126).contains(&b) { b as char } else { '.' }).collect();
            format!("{:08X}  {:<23}  {:<23}  |{shown}|", offset + n * 16, hex(left), hex(right))
        })
        .collect();
    let text = format!(
        "Байты {offset}–{} (смещение и значения в шестнадцатеричном виде):\n{}",
        offset + piece.len() - 1,
        lines.join("\n")
    );
    Ok(Out::text(text)
        .data(json!({"offset": offset, "length": piece.len(), "hex": hex::encode(piece), "lines": lines})))
}

// ---- JPEG и PNG --------------------------------------------------------------------------------------------------------

/// Блоки JPEG: (маркер, исходный фрагмент, полезные данные); после SOS данные не разбираются.
struct Segments<'a> {
    data: &'a [u8],
    pos: usize,
    done: bool,
}

type Segment<'a> = (u8, &'a [u8], &'a [u8]);

fn segments(data: &[u8]) -> Segments<'_> {
    Segments { data, pos: 0, done: false }
}

impl<'a> Segments<'a> {
    fn step(&mut self) -> Result<Segment<'a>, &'static str> {
        let d = self.data;
        if self.pos == 0 {
            if !d.starts_with(b"\xff\xd8") {
                return Err("Это не JPEG-файл");
            }
            self.pos = 2;
        }
        let start = self.pos;
        match d.get(start) {
            None => return Err("JPEG повреждён: нет конца изображения"),
            Some(0xff) => {}
            Some(_) => return Err("JPEG повреждён: не найден маркер блока"),
        }
        let fill = d[start..].iter().take_while(|&&b| b == 0xff).count();
        let marker = *d.get(start + fill).ok_or("JPEG повреждён: обрыв маркера")?;
        let pos = start + fill + 1;
        self.pos = pos;
        match marker {
            0xd9 => {
                self.done = true;
                return Ok((marker, &d[start..], &[]));
            }
            0x00 => return Err("JPEG повреждён: неожиданный байт вне сжатых данных"),
            0x01 | 0xd0..=0xd7 => return Ok((marker, &d[start..pos], &[])),
            _ => {}
        }
        if pos + 2 > d.len() {
            return Err("JPEG повреждён: обрыв длины блока");
        }
        let length = be16(d, pos) as usize;
        if length < 2 || pos + length > d.len() {
            return Err("JPEG повреждён: неверная длина блока");
        }
        let (end, payload) = (pos + length, &d[pos + 2..pos + length]);
        if marker == 0xda {
            self.done = true;
            return Ok((marker, &d[start..], payload));
        }
        self.pos = end;
        Ok((marker, &d[start..end], payload))
    }
}

impl<'a> Iterator for Segments<'a> {
    type Item = Result<Segment<'a>, String>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let r = self.step();
        self.done |= r.is_err();
        Some(r.map_err(String::from))
    }
}

fn jpeg_size(d: &[u8]) -> Option<(i64, i64)> {
    for seg in segments(d) {
        let (marker, _, payload) = seg.ok()?;
        if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) && payload.len() >= 5 {
            return Some((be16(payload, 3), be16(payload, 1)));
        }
    }
    None
}

/// Значение поля EXIF.
#[derive(Clone, Debug)]
enum Exif {
    Str(String),
    Int(i64),
    Ratio(i64, i64),
    List(Vec<Exif>),
}

impl Exif {
    /// `str(value)`.
    fn show(&self) -> String {
        match self {
            Exif::Str(s) => s.clone(),
            Exif::Int(n) => n.to_string(),
            Exif::Ratio(a, b) => format!("({a}, {b})"),
            Exif::List(v) => format!("[{}]", v.iter().map(Exif::show).collect::<Vec<_>>().join(", ")),
        }
    }
    fn json(&self) -> Value {
        match self {
            Exif::Str(s) => json!(s),
            Exif::Int(n) => json!(n),
            Exif::Ratio(a, b) => json!([a, b]),
            Exif::List(v) => v.iter().map(Exif::json).collect(),
        }
    }
    fn truthy(&self) -> bool {
        match self {
            Exif::Str(s) => !s.is_empty(),
            Exif::Int(n) => *n != 0,
            Exif::Ratio(..) => true,
            Exif::List(v) => !v.is_empty(),
        }
    }
    fn number(&self) -> Option<f64> {
        match self {
            Exif::Ratio(_, 0) | Exif::List(_) => None,
            Exif::Ratio(a, b) => Some(*a as f64 / *b as f64),
            Exif::Int(n) => Some(*n as f64),
            Exif::Str(s) => py_strip(s).parse().ok(),
        }
    }
    /// Смещение вложенного каталога (`int(value)`).
    fn offset(&self) -> Option<usize> {
        match self {
            Exif::Int(n) => usize::try_from(*n).ok(),
            Exif::Str(s) => py_int(s).and_then(|n| usize::try_from(n).ok()),
            _ => None,
        }
    }
}

type Ifd = BTreeMap<u16, Exif>;

/// TIFF внутри EXIF; `None` из любой функции — повреждённые или неподдерживаемые значения.
struct Tiff<'a> {
    d: &'a [u8],
    le: bool,
    seen: Vec<usize>,
}

impl Tiff<'_> {
    fn num(&self, d: &[u8], p: usize, n: usize) -> Option<u32> {
        let b = d.get(p..p.checked_add(n)?)?;
        let fold = |v: u32, b: &u8| v << 8 | u32::from(*b);
        Some(if self.le { b.iter().rev().fold(0, fold) } else { b.iter().fold(0, fold) })
    }

    fn value(&self, typ: u32, count: usize, raw: &[u8]) -> Option<Option<Exif>> {
        if count > 65536 {
            return None;
        }
        let list = |unit: usize, max: usize, one: &dyn Fn(usize) -> Option<Exif>| {
            if count > max {
                return None;
            }
            let mut v = (0..count).map(|i| one(i * unit)).collect::<Option<Vec<_>>>()?;
            Some(Some(if count == 1 { v.remove(0) } else { Exif::List(v) }))
        };
        let int = |p: usize, n: usize| self.num(raw, p, n).map(i64::from);
        let signed = |p: usize| self.num(raw, p, 4).map(|v| i64::from(v as i32));
        match typ {
            2 => {
                let s = raw.split(|&b| b == 0).next().unwrap_or(&[]);
                Some(Some(Exif::Str(py_strip(&String::from_utf8_lossy(s)).to_string())))
            }
            1 => list(1, 4096, &|p| int(p, 1).map(Exif::Int)),
            3 => list(2, 4096, &|p| int(p, 2).map(Exif::Int)),
            4 => list(4, 4096, &|p| int(p, 4).map(Exif::Int)),
            9 => list(4, 4096, &|p| signed(p).map(Exif::Int)),
            5 => list(8, 1024, &|p| Some(Exif::Ratio(int(p, 4)?, int(p + 4, 4)?))),
            10 => list(8, 1024, &|p| Some(Exif::Ratio(signed(p)?, signed(p + 4)?))),
            _ => Some(None),
        }
    }

    fn ifd(&mut self, offset: usize) -> Option<Ifd> {
        if self.seen.contains(&offset) || self.seen.len() >= 8 {
            return None;
        }
        let count = self.num(self.d, offset, 2)? as usize;
        self.seen.push(offset);
        if count > 512 || offset + 2 + count * 12 + 4 > self.d.len() {
            return None;
        }
        let mut out = Ifd::new();
        for at in (0..count).map(|i| offset + 2 + i * 12) {
            let (tag, typ) = (self.num(self.d, at, 2)? as u16, self.num(self.d, at + 2, 2)?);
            let amount = self.num(self.d, at + 4, 4)? as usize;
            let unit = match typ {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 => 4,
                5 | 10 | 12 => 8,
                _ => continue,
            };
            let size = unit * amount;
            let start = if size <= 4 { at + 8 } else { self.num(self.d, at + 8, 4)? as usize };
            if let Some(v) = self.value(typ, amount, self.d.get(start..start + size)?)? {
                out.insert(tag, v);
            }
        }
        Some(out)
    }
}

fn gps_coordinate(value: &Exif, reference: Option<&Exif>, plus: &str, minus: &str) -> Option<f64> {
    let Exif::List(v) = value else { return None };
    let [d, m, s] = v.as_slice() else { return None };
    let sum = d.number()? + m.number()? / 60.0 + s.number()? / 3600.0;
    let reference = reference.map(Exif::show).unwrap_or_default().to_uppercase();
    match reference.trim_matches(['\0', ' ']) {
        r if r == minus => Some(-sum),
        r if r == plus => Some(sum),
        _ => None,
    }
}

struct Gps {
    lat: f64,
    lon: f64,
    alt: Option<f64>,
}

fn gps_of(ifd: &Ifd) -> Option<Option<Gps>> {
    let (Some(lat), Some(lon)) = (ifd.get(&2), ifd.get(&4)) else { return Some(None) };
    let lat = gps_coordinate(lat, ifd.get(&1), "N", "S")?;
    let lon = gps_coordinate(lon, ifd.get(&3), "E", "W")?;
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    let alt = match ifd.get(&6) {
        Some(v) => {
            let n = v.number()?;
            Some(if matches!(ifd.get(&5), Some(Exif::Int(1))) { -n } else { n })
        }
        None => None,
    };
    Some(Some(Gps { lat, lon, alt }))
}

type ExifFields = Vec<(&'static str, Option<Exif>)>;

/// Поля EXIF по порядку ответа и координаты.
fn exif_fields(tiff: &[u8]) -> Option<(ExifFields, Option<Gps>)> {
    let mut t = Tiff { d: tiff, le: tiff[0] == b'I', seen: vec![] };
    if t.num(tiff, 2, 2)? != 42 {
        return None;
    }
    let ifd0 = t.ifd(t.num(tiff, 4, 4)? as usize)?;
    let mut sub = |tag: u16| match ifd0.get(&tag) {
        Some(v) => t.ifd(v.offset()?),
        None => Some(Ifd::new()),
    };
    let (exif, gps) = (sub(0x8769)?, sub(0x8825)?);
    let name = |tag: u16| {
        let s = ifd0.get(&tag).map(Exif::show).unwrap_or_default();
        Some(py_strip(&s).to_string()).filter(|s| !s.is_empty())
    };
    let (make, model) = (name(0x010f), name(0x0110));
    let camera = match (&make, &model) {
        (Some(a), Some(b)) if !casefold(b).starts_with(&casefold(a)) => Some(format!("{a} {b}")),
        (_, Some(b)) => Some(b.clone()),
        (a, None) => a.clone(),
    };
    let date = exif.get(&0x9003).filter(|d| d.truthy()).or(ifd0.get(&0x0132));
    let gps = gps_of(&gps)?;
    let fields = vec![
        ("camera", camera.map(Exif::Str)),
        ("make", make.map(Exif::Str)),
        ("model", model.map(Exif::Str)),
        ("date", date.cloned()),
        ("digitized_date", exif.get(&0x9004).cloned()),
        ("gps", None),
        ("orientation", ifd0.get(&0x0112).cloned()),
        ("software", ifd0.get(&0x0131).cloned()),
        ("lens", exif.get(&0xa434).cloned()),
    ];
    Some((fields, gps))
}

fn image_metadata(data: &[u8]) -> Res {
    let mut tiff = None;
    for seg in segments(data) {
        let (marker, _, payload) = seg?;
        if marker == 0xe1 && payload.starts_with(b"Exif\0\0") {
            tiff = Some(&payload[6..]);
            break;
        }
    }
    let Some(tiff) = tiff else {
        if !data.starts_with(b"\xff\xd8\xff") {
            return Err("Нужен JPEG-файл с сигнатурой FF D8 FF".into());
        }
        return Ok(Out::text("EXIF-метаданные в этом JPEG не найдены.").data(json!({"exif": false})));
    };
    if tiff.len() < 8 || !(tiff.starts_with(b"II") || tiff.starts_with(b"MM")) {
        return Err("EXIF повреждён: неверный заголовок TIFF".into());
    }
    let (fields, gps) = exif_fields(tiff).ok_or("EXIF повреждён или содержит неподдерживаемые значения")?;
    let mut answer = json!({"exif": true});
    for (key, v) in &fields {
        answer[key] = v.as_ref().map_or(Value::Null, Exif::json);
    }
    const LABELS: [(&str, &str); 6] = [
        ("camera", "Камера"),
        ("date", "Дата съёмки"),
        ("digitized_date", "Дата оцифровки"),
        ("orientation", "Поворот"),
        ("software", "Программа"),
        ("lens", "Объектив"),
    ];
    let (mut rows, mut text) = (vec![], vec![]);
    for (key, label) in LABELS {
        if let Some(v) = fields.iter().find(|f| f.0 == key).and_then(|f| f.1.as_ref()) {
            rows.push(vec![json!(label), v.json()]);
            text.push(format!("{label}: {}", v.show()));
        }
    }
    if let Some(g) = gps {
        let mut shown = format!("{:.6}, {:.6}", g.lat, g.lon);
        answer["gps"] = json!({"latitude": g.lat, "longitude": g.lon});
        if let Some(alt) = g.alt {
            shown += &format!(", высота {alt:.1} м");
            answer["gps"]["altitude"] = json!(alt);
        }
        text.push(format!("GPS: {shown}"));
        rows.push(vec![json!("GPS"), json!(shown)]);
    }
    if rows.is_empty() {
        return Ok(Out::text("EXIF найден, но камеры, даты и GPS в нём нет.").data(answer));
    }
    Ok(Out::text(text.join("\n")).table(&["Свойство", "Значение"], rows).data(answer))
}

type Cleaned = Result<(Vec<u8>, Vec<String>), String>;

fn clean_jpeg(data: &[u8]) -> Cleaned {
    let (mut out, mut removed) = (b"\xff\xd8".to_vec(), vec![]);
    for seg in segments(data) {
        let (marker, raw, payload) = seg?;
        if marker == 0xd9 {
            out.extend(b"\xff\xd9");
            if raw.len() > 2 {
                removed.push("Данные после EOI".to_string());
            }
            continue;
        }
        let head = &payload[..payload.len().min(80)];
        let has = |s: &[u8]| head.windows(s.len()).any(|w| w == s);
        let xmp = has(b"http://ns.adobe.com/xap/1.0/") || has(b"http://ns.adobe.com/xmp/extension/");
        match marker {
            0xe1 if payload.starts_with(b"Exif\0\0") || xmp => removed.push("APP1".into()),
            0xed => removed.push("APP13".into()),
            0xfe => removed.push("COM".into()),
            _ => out.extend(raw),
        }
    }
    Ok((out, removed))
}

fn clean_png(data: &[u8]) -> Cleaned {
    let (mut out, mut removed) = (data[..8].to_vec(), vec![]);
    let (mut pos, mut header, mut end_seen) = (8, false, false);
    while pos < data.len() && !end_seen {
        if pos + 12 > data.len() {
            return Err("PNG повреждён: обрыв блока".into());
        }
        let end = pos + 12 + be32(data, pos) as usize;
        if end > data.len() {
            return Err("PNG повреждён: неверная длина блока".into());
        }
        let kind = &data[pos + 4..pos + 8];
        if !kind.iter().all(u8::is_ascii_alphabetic) {
            return Err("PNG повреждён: неверное имя блока".into());
        }
        if be32(data, end - 4) != crc32fast::hash(&data[pos + 4..end - 4]) {
            return Err("PNG повреждён: не совпала контрольная сумма блока".into());
        }
        if !header && kind != b"IHDR" {
            return Err("PNG повреждён: первым должен идти IHDR".into());
        }
        header = true;
        // tRNS нужен для прозрачности, хотя формально является дополнительным блоком
        if kind[0] & 0x20 == 0 || kind == b"tRNS" {
            out.extend(&data[pos..end]);
        } else {
            removed.push(String::from_utf8_lossy(kind).into_owned());
        }
        pos = end;
        end_seen = kind == b"IEND";
    }
    if !end_seen {
        return Err("PNG повреждён: нет IHDR или IEND".into());
    }
    if pos != data.len() {
        removed.push("Данные после IEND".into());
    }
    Ok((out, removed))
}

fn strip_metadata(f: &FileArg) -> Res {
    let jpeg = f.data.starts_with(b"\xff\xd8\xff");
    let (cleaned, removed) = if jpeg {
        clean_jpeg(&f.data)?
    } else if f.data.starts_with(b"\x89PNG\r\n\x1a\n") {
        clean_png(&f.data)?
    } else {
        return Err("Очистка поддерживает только JPEG и PNG".into());
    };
    let original = download_name(&f.name);
    let (base, ext) = splitext(&original);
    let ext = match ext {
        "" if jpeg => ".jpg".to_string(),
        "" => ".png".to_string(),
        e => e.to_lowercase(),
    };
    let name = format!("{base}_clean{ext}");
    let mut text = if removed.is_empty() {
        "Метаданные не найдены: содержимое файла не изменилось.".to_string()
    } else {
        format!("Удалено служебных блоков: {} ({}).", removed.len(), removed.join(", "))
    };
    text += &format!("\nОчищенный файл: {name}");
    let answer = json!({"name": name, "size": cleaned.len(), "removed": removed, "changed": cleaned != f.data});
    Ok(Out::text(text).file(name, cleaned).data(answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn file(name: &str, data: &[u8]) -> FileArg {
        FileArg { name: name.into(), data: data.to_vec() }
    }

    fn deflate(raw: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(vec![], flate2::Compression::best());
        e.write_all(raw).unwrap();
        e.finish().unwrap()
    }

    /// Заголовок записи TAR (ustar) с верной контрольной суммой.
    fn header(name: &str, size: u64, kind: u8) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..108].copy_from_slice(b"0000644\0");
        h[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
        h[136..148].copy_from_slice(b"00000000000\0");
        h[148..156].fill(b' ');
        h[156] = kind;
        h[257..265].copy_from_slice(b"ustar\x0000");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        h
    }

    #[test]
    fn packed_files_come_back() {
        let big: Vec<u8> = (0..300_000u32).flat_map(u32::to_le_bytes).collect();
        let files = [file("а/б.txt", "бета".as_bytes()), file("big.bin", &big), file("пусто", b"")];
        let packed = zip_pack(&files, "proof").unwrap();
        assert_eq!(packed.files[0].0, "proof.zip");
        let zip = file("proof.zip", &packed.files[0].1);
        let back = zip_unpack(&zip).unwrap().files;
        assert_eq!(back.len(), 3);
        for f in &files {
            assert!(back.contains(&(f.name.clone(), f.data.clone())), "{}", f.name);
        }
        assert_eq!(zip_list(&zip).unwrap().data["count"], 3);
        // повторное имя получает номер, а не затирает первое
        let twice = zip_pack(&[file("a.txt", b"1"), file("a.txt", b"2")], "").unwrap();
        let back = zip_unpack(&file("z", &twice.files[0].1)).unwrap().files;
        assert!(back.len() == 2 && back[0].0 != back[1].0 && back[0].1 != back[1].1);
    }

    /// Настоящие бомбы: отказ приходит до распаковки, по оглавлению.
    #[test]
    fn zip_bombs_are_refused() {
        let zeros = vec![0u8; 30 << 20];
        let names = ["a", "b", "c"];
        let zip = crate::t_docs::zip_bytes(names.iter().map(|n| (*n, zeros.as_slice()))).unwrap();
        assert!(zip.len() < 200_000);
        assert!(zip_unpack(&file("z", &zip)).unwrap_err().contains("бомба"));
        let zip = crate::t_docs::zip_bytes([("a", vec![0u8; 33 << 20].as_slice())]).unwrap();
        assert_eq!(zip_unpack(&file("z", &zip)).unwrap_err(), "Файл «a» после распаковки больше 32 МБ");
        let names: Vec<String> = (0..=MAX_ARCHIVE_FILES).map(|i| i.to_string()).collect();
        let zip = crate::t_docs::zip_bytes(names.iter().map(|n| (n.as_str(), b"".as_slice()))).unwrap();
        assert!(zip_unpack(&file("z", &zip)).unwrap_err().contains("больше 2000 записей"));
    }

    #[test]
    fn damaged_deflate_is_an_error() {
        let mut zip = crate::t_docs::zip_bytes([("a.txt", "текст ".repeat(50).as_bytes())]).unwrap();
        zip[36..44].fill(0xff);
        let e = zip_unpack(&file("z", &zip)).unwrap_err();
        assert!(e.starts_with("Не удалось распаковать «a.txt»"), "{e}");
    }

    /// Данные записей особого типа в объявленный объём не входят: их держит предел самой распаковки.
    #[test]
    fn tar_unpacking_has_a_budget() {
        let mut raw = header("x", 8 << 20, b'Z');
        raw.resize(raw.len() + (8 << 20), 0);
        raw.extend(header("y", 0, b'0'));
        let source = tar_source(&Bytes::from(deflate(&raw).as_slice())).unwrap();
        let mut tar = Tar::new(Box::new(source), 1 << 20);
        let last = std::iter::from_fn(|| tar.next().transpose()).find_map(Result::err);
        assert!(matches!(last, Some(arc::ArcErr::Budget(_))));
    }

    #[test]
    fn tar_declared_volume_and_count() {
        let mut raw = vec![];
        for i in 0..3 {
            raw.extend(header(&format!("f{i}"), 30 << 20, b'0'));
            raw.resize(raw.len() + (30 << 20), 0);
        }
        let e = tar_list(&file("a.tar.gz", &deflate(&raw))).unwrap_err();
        assert!(e.contains("больше 64 МБ"), "{e}");
        let raw: Vec<u8> = (0..=MAX_ARCHIVE_FILES).flat_map(|i| header(&format!("f{i}"), 0, b'0')).collect();
        assert!(tar_list(&file("a.tgz", &deflate(&raw))).unwrap_err().contains("больше 2000 записей"));
    }
}
