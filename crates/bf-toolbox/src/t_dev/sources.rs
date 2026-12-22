//! Тексты для проверки: поле, файлы и содержимое ZIP-архивов.

use std::io::Read;

use crate::{py::clip, FileArg, A};

/// Пределы архива — как в hub_toolbox/tools_files.py.
const MAX_FILES: usize = 2000;
const MAX_TOTAL: u64 = 64 << 20;
const MAX_MEMBER: u64 = 32 << 20;

/// Имя для показа: без управляющих знаков.
fn display_name(name: &str) -> String {
    name.chars().take(500).map(|c| if (c as u32) < 32 || c == '\x7f' { '?' } else { c }).collect()
}

/// Имена и тексты; второе значение — сколько двоичных файлов пропущено.
pub fn text_sources(a: &A) -> Result<(Vec<(String, String)>, usize), String> {
    match (a.json("text"), a.get("files")) {
        (Some(t), None) => return Ok((vec![("Вставленный текст".into(), t.as_str().unwrap_or("").into())], 0)),
        (None, Some(_)) => {}
        _ => return Err("Вставьте текст или приложите файлы, в том числе один ZIP-архив".into()),
    }
    let (mut out, mut skipped) = (vec![], 0);
    for file in expanded(a.files("files"))? {
        let head = &file.data[..file.data.len().min(4096)];
        let wide = head.starts_with(b"\xff\xfe") || head.starts_with(b"\xfe\xff");
        let text = if head.contains(&0) && !wide { None } else { file.text().ok() };
        match text.filter(|t| !t.contains('\0')) {
            Some(t) => out.push((file.name, t)),
            None => skipped += 1,
        }
    }
    if out.is_empty() {
        return Err("Не найдено текстовых файлов для обработки".into());
    }
    Ok((out, skipped))
}

fn expanded(files: &[FileArg]) -> Result<Vec<FileArg>, String> {
    let (mut out, mut total) = (vec![], 0);
    for file in files {
        let name = display_name(&file.name);
        if !matches!(file.data.get(..4), Some(b"PK\x03\x04" | b"PK\x05\x06" | b"PK\x07\x08")) {
            total += file.data.len() as u64;
            if total > MAX_TOTAL {
                return Err("Общий размер файлов больше 64 МБ".into());
            }
            out.push(FileArg { name, data: file.data.clone() });
            continue;
        }
        let entries = entries(&file.data)
            .ok_or("Не удалось открыть ZIP-архив: файл повреждён или имеет другой формат")?;
        if entries.len() > MAX_FILES {
            return Err(format!("В архиве больше {MAX_FILES} записей: похоже на архивную бомбу"));
        }
        if entries.iter().map(|e| e.size).fold(0, u64::saturating_add) > MAX_TOTAL {
            return Err("Распакованный объём больше 64 МБ: архив отклонён как возможная бомба".into());
        }
        for e in entries.iter().filter(|e| !e.name.ends_with('/')) {
            let data = e.read(&file.data)?;
            total += data.len() as u64;
            if total > MAX_TOTAL {
                return Err("Общий объём распакованного текста больше 64 МБ".into());
            }
            out.push(FileArg { name: format!("{name}:{}", display_name(&e.name)), data });
        }
    }
    Ok(out)
}

/// Запись оглавления ZIP. Крейт zip не подходит: он объединяет записи с одинаковым именем, а Python читает все.
struct Entry<'a> {
    name: String,
    raw_name: &'a [u8],
    flags: u16,
    method: u16,
    crc: u32,
    packed: u64,
    size: u64,
    offset: u64,
}

fn u16_at(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?))
}

/// Старшая половина cp437 — кодировки имён без пометки UTF-8.
const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀\
                     αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn cp437(raw: &[u8]) -> String {
    let high: Vec<char> = CP437.chars().collect();
    raw.iter().map(|c| if *c < 128 { *c as char } else { high[*c as usize - 128] }).collect()
}

/// Оглавление архива; `None` — архив повреждён.
fn entries(d: &[u8]) -> Option<Vec<Entry<'_>>> {
    // конец оглавления: в последних 64 КБ, за ним может быть комментарий
    let from = d.len().saturating_sub(22 + (1 << 16));
    let end = from + d[from..].windows(4).rposition(|w| w == b"PK\x05\x06")?;
    d.get(end..end + 22)?;
    let (size, offset) = (u32_at(d, end + 12)? as usize, u32_at(d, end + 16)? as usize);
    // перед архивом может быть приписан другой файл
    let extra = end.checked_sub(size)?.checked_sub(offset)?;
    let dir = d.get(offset + extra..offset + extra + size)?;
    let (mut out, mut i) = (vec![], 0);
    while i < dir.len() {
        let h = dir.get(i..i + 46)?;
        if !h.starts_with(b"PK\x01\x02") {
            return None;
        }
        let lengths = [u16_at(h, 28)? as usize, u16_at(h, 30)? as usize, u16_at(h, 32)? as usize];
        let raw_name = dir.get(i + 46..i + 46 + lengths[0])?;
        let fields = dir.get(i + 46 + lengths[0]..i + 46 + lengths[0] + lengths[1])?;
        i += 46 + lengths.iter().sum::<usize>();
        let flags = u16_at(h, 8)?;
        let name = if flags & 0x800 != 0 { String::from_utf8(raw_name.into()).ok()? } else { cp437(raw_name) };
        let mut e = Entry {
            name,
            raw_name,
            flags,
            method: u16_at(h, 10)?,
            crc: u32_at(h, 16)?,
            packed: u32_at(h, 20)?.into(),
            size: u32_at(h, 24)?.into(),
            offset: u32_at(h, 42)?.into(),
        };
        e.extra(fields)?;
        e.offset += extra as u64;
        e.name = e.name.split('\0').next().unwrap_or("").into();
        if cfg!(windows) {
            e.name = e.name.replace('\\', "/");
        }
        out.push(e);
    }
    Some(out)
}

impl Entry<'_> {
    /// Дополнительные поля: размеры ZIP64 и имя в Unicode.
    fn extra(&mut self, mut d: &[u8]) -> Option<()> {
        while d.len() >= 4 {
            let (tag, len) = (u16_at(d, 0)?, u16_at(d, 2)? as usize);
            let body = d.get(4..4 + len)?;
            d = &d[4 + len..];
            if tag == 1 {
                let mut i = 0;
                for v in [&mut self.size, &mut self.packed, &mut self.offset] {
                    if *v == 0xffff_ffff {
                        *v = u64::from_le_bytes(body.get(i..i + 8)?.try_into().ok()?);
                        i += 8;
                    }
                }
            } else if tag == 0x7075 && body.len() > 5 && body[0] == 1 && u32_at(body, 1)? == crc32fast::hash(self.raw_name) {
                self.name = String::from_utf8(body[5..].into()).ok()?;
            }
        }
        Some(())
    }

    fn read(&self, d: &[u8]) -> Result<Vec<u8>, String> {
        let name = clip(&self.name, 160);
        if self.flags & 1 != 0 {
            return Err("Зашифрованные ZIP-архивы не поддерживаются".into());
        }
        if self.size > MAX_MEMBER {
            return Err(format!("Файл «{name}» после распаковки больше 32 МБ"));
        }
        let data = self.unpack(d).filter(|v| crc32fast::hash(v) == self.crc).ok_or_else(|| {
            format!("Не удалось распаковать «{name}»: архив повреждён или использует неподдерживаемый метод")
        })?;
        if data.len() as u64 != self.size {
            return Err(format!("Архив повреждён: размер файла «{name}» не совпадает с оглавлением"));
        }
        Ok(data)
    }

    fn unpack(&self, d: &[u8]) -> Option<Vec<u8>> {
        let at = usize::try_from(self.offset).ok()?;
        let h = d.get(at..at.checked_add(30)?)?;
        // исправления (0x20) и усиленное шифрование (0x40) Python тоже не читает
        if !h.starts_with(b"PK\x03\x04") || self.flags & 0x60 != 0 {
            return None;
        }
        let start = at + 30 + u16_at(h, 26)? as usize;
        if d.get(at + 30..start)? != self.raw_name {
            return None;
        }
        let start = start + u16_at(h, 28)? as usize;
        let packed = d.get(start..start.checked_add(usize::try_from(self.packed).ok()?)?)?;
        let mut out = vec![];
        match self.method {
            0 => out.extend(packed.iter().take(self.size as usize)),
            8 => {
                flate2::read::DeflateDecoder::new(packed).take(self.size).read_to_end(&mut out).ok()?;
            }
            _ => return None,
        }
        Some(out)
    }
}
