//! Журнал безопасности с цепочкой (`SecurityStore.audit`, `audit_verify`; Bastion Э7, ADR L9).
//!
//! Строка журнала — текст `json.dumps` с ключами `ts, event, ip, role, detail`, к которому приклеено
//! `, "mac": "<32 hex>"}`. `mac = HMAC(HMAC(master, "audit"), mac предыдущей строки + "\n" + текст)[:32]`.
//! Проверка идёт по тексту строки, без пересборки JSON. Запись в файл и ротация — дело `bf-store`.

use std::borrow::Cow;

use serde::Serialize;

use crate::util::{ct_eq, hmac_sha256, is_py_space};

/// Поле `mac` всегда последнее в строке.
pub const MAC_SEP: &str = ", \"mac\": \"";
/// Ротация журнала: часть не больше 16 МиБ, хранится 4 прежних части (`security.log.1` … `.4`).
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const KEEP: usize = 4;
/// Предел длины `detail` по умолчанию, в знаках.
pub const DETAIL_LIMIT: usize = 400;
/// Конец строки в файле журнала: Python пишет его в текстовом режиме, в Windows это `\r\n`.
pub const LINE_ENDING: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// Ключ цепочки: выводится из мастер-ключа узлов и хаб не покидает.
pub fn audit_key(node_master: &[u8]) -> [u8; 32] {
    hmac_sha256(node_master, b"audit")
}

#[derive(Serialize)]
struct Body<'a> {
    ts: &'a str,
    event: &'a str,
    ip: &'a str,
    role: &'a str,
    detail: &'a str,
}

/// Текст строки журнала без `mac`. `detail` обрезается до `limit` знаков (не байт), минимум до одного.
pub fn body(ts: &str, event: &str, ip: &str, role: &str, detail: &str, limit: usize) -> String {
    let cut = detail
        .char_indices()
        .nth(limit.max(1))
        .map_or(detail.len(), |(i, _)| i);
    crate::pyjson::to_string(&Body {
        ts,
        event,
        ip,
        role,
        detail: &detail[..cut],
    })
    .expect("строки сериализуются всегда")
}

/// `mac` строки: 32 знака hex. `prev` — `mac` предыдущей строки, у первой — пустая строка.
pub fn mac(key: &[u8], prev: &str, body: &str) -> String {
    let mut out = hex::encode(hmac_sha256(key, format!("{prev}\n{body}").as_bytes()));
    out.truncate(32);
    out
}

/// Строка журнала с приклеенным `mac` (без конца строки).
pub fn seal(body: &str, mac: &str) -> String {
    let open = body
        .strip_suffix('}')
        .expect("текст строки журнала — объект JSON");
    format!("{open}{MAC_SEP}{mac}\"}}")
}

/// Готовая запись: `(строка для файла без конца строки, её mac)`.
#[allow(clippy::too_many_arguments)]
pub fn entry(
    key: &[u8],
    prev: &str,
    ts: &str,
    event: &str,
    ip: &str,
    role: &str,
    detail: &str,
    limit: usize,
) -> (String, String) {
    let body = body(ts, event, ip, role, detail, limit);
    let mac = mac(key, prev, &body);
    (seal(&body, &mac), mac)
}

/// Строка журнала → `(текст без mac, mac | None)`. Концы строк `\r`, `\n` отбрасываются.
pub fn split(line: &str) -> (Cow<'_, str>, Option<&str>) {
    let line = line.trim_end_matches(['\r', '\n']);
    match line.rfind(MAC_SEP) {
        Some(i) if line.ends_with("\"}") => {
            let start = i + MAC_SEP.len();
            let mac = line.get(start..line.len() - 2).unwrap_or("");
            (Cow::Owned(format!("{}}}", &line[..i])), Some(mac))
        }
        _ => (Cow::Borrowed(line), None),
    }
}

/// Часть журнала для проверки. Части идут от самой старой к текущей.
#[derive(Debug, Clone, Copy)]
pub struct Part<'a> {
    /// Имя файла (`security.log.2`, `security.log`).
    pub name: &'a str,
    pub bytes: &'a [u8],
    /// Текущий файл журнала (`security.log`), а не вытесненная ротацией часть.
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Place {
    pub file: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Broken {
    pub file: String,
    pub line: usize,
    pub why: String,
}

/// Итог проверки цепочки (как словарь `audit_verify` в Python).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub ok: bool,
    pub lines: usize,
    pub chained: usize,
    /// Строки без `mac` до начала цепочки (записаны до Э7).
    pub legacy: usize,
    /// Первая строка самой старой части, чья предыдущая уже вытеснена ротацией: проверить её нечем.
    pub anchor: Option<Place>,
    /// Места, где цепочка начата заново (обычно после сбоя, оборвавшего строку).
    pub restarts: Vec<Place>,
    /// Правка, вставка или удаление.
    pub broken: Vec<Broken>,
    pub files: Vec<String>,
}

pub const WHY_UNSIGNED: &str = "строка без подписи внутри цепочки";
pub const WHY_MISMATCH: &str =
    "подпись не сходится: строка изменена либо перед ней что-то удалено или вставлено";

/// Проверка цепочки по всем частям журнала. В отчёт попадает не больше `max_report` поломок и перезапусков.
pub fn verify(key: &[u8], parts: &[Part<'_>], max_report: usize) -> Report {
    let mut res = Report {
        ok: true,
        lines: 0,
        chained: 0,
        legacy: 0,
        anchor: None,
        restarts: vec![],
        broken: vec![],
        files: vec![],
    };
    let (mut prev, mut seen) = (String::new(), false);
    for part in parts {
        res.files.push(part.name.to_owned());
        let text = String::from_utf8_lossy(part.bytes);
        for (n, line) in text.split('\n').enumerate().map(|(i, l)| (i + 1, l)) {
            if line.trim_matches(is_py_space).is_empty() {
                continue;
            }
            res.lines += 1;
            let (body, line_mac) = split(line);
            let bad = |res: &mut Report, why: &str| {
                res.ok = false;
                if res.broken.len() < max_report {
                    res.broken.push(Broken {
                        file: part.name.to_owned(),
                        line: n,
                        why: why.to_owned(),
                    });
                }
            };
            let Some(line_mac) = line_mac else {
                if seen {
                    bad(&mut res, WHY_UNSIGNED);
                } else {
                    res.legacy += 1;
                }
                continue;
            };
            res.chained += 1;
            let place = || Place {
                file: part.name.to_owned(),
                line: n,
            };
            if ct_eq(mac(key, &prev, &body).as_bytes(), line_mac.as_bytes()) {
            } else if ct_eq(mac(key, "", &body).as_bytes(), line_mac.as_bytes()) {
                if seen {
                    res.restarts.push(place());
                }
            } else if !seen && !part.current && n == 1 {
                res.anchor = Some(place());
            } else {
                bad(&mut res, WHY_MISMATCH);
            }
            prev = line_mac.to_owned();
            seen = true;
        }
    }
    res.restarts.truncate(max_report);
    res
}
