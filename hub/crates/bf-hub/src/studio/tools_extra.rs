//! Вложения хода (`attachment`) и внешние агенты набора модели (`ask_model`) —
//! studio_runtime.Agent.attachment / Agent.ask_model. Вложения — только файлы этого хода,
//! доступ перепроверяется при чтении, как при отправке (resolve_files).

use serde_json::{json, Value};

use super::{err, sv, Folder, Studio};
use crate::code_ws::CResult;
use crate::studio::turn::{Kit, Seat, Turn};
use crate::util::{as_int, py_str, truthy};
use std::sync::Arc;

/// символов вложения за один вызов attachment
const ATTACH_CHUNK: usize = 30_000;
/// вопросов внешним агентам за ход от одной модели
const ASK_MODEL_LIMIT: usize = 3;
/// байтов исходного файла за один вызов format=hex
const HEX_CHUNK: usize = 2048;

/// Значение поля, если оно «правдивое» как в Python `or` (не None и не пустая строка).
fn pick<'a>(v: Option<&'a Value>) -> Option<&'a Value> {
    v.filter(|x| !x.is_null() && !matches!(x, Value::String(s) if s.is_empty()))
}

impl Folder {
    /// `Agent.attachment`: кусок текста вложения хода по имени или id; format=hex читает исходные байты.
    pub(super) fn attachment(&self, t: &Turn, args: &Value) -> CResult<String> {
        let want = py_str(pick(args.get("name")).or_else(|| pick(args.get("id"))).unwrap_or(&Value::Null))
            .trim()
            .to_string();
        let Some(meta) = t
            .files
            .iter()
            .find(|f| want == sv(f, "id") || want == sv(f, "name"))
        else {
            let known: String = t
                .files
                .iter()
                .map(|f| py_str(f.get("name").unwrap_or(&Value::Null)))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(err(format!(
                "нет такого вложения; доступны: {}",
                known.chars().take(500).collect::<String>()
            )));
        };
        let offset = as_int(args.get("offset")).unwrap_or(0).max(0) as usize;
        let fid = sv(meta, "id");
        if sv(args, "format") == "hex" {
            // доступ перепроверяется, как при отправке хода
            crate::studio::actions::resolve_files(&t.app, &json!([fid]), &t.ctx)
                .map_err(|e| err(e.msg))?;
            let source = crate::files::store(&t.app)
                .ok()
                .and_then(|s| s.path(&fid))
                .filter(|p| p.is_file());
            let Some(path) = source else {
                return Err(err("оригинал вложения недоступен"));
            };
            let page = byte_view(&path, offset)
                .map_err(|_| err("оригинал вложения недоступен"))?;
            let place = format!(
                "байтов {} с позиции {} из {}",
                page["next_offset"].as_i64().unwrap_or(0) - page["offset"].as_i64().unwrap_or(0),
                page["offset"],
                page["total"]
            );
            let next_page = if truthy(page.get("more")) {
                format!("; далее format=hex, offset={}", page["next_offset"])
            } else {
                "; конец файла".to_string()
            };
            return Ok(format!(
                "{}, {place}{next_page}\n{}",
                sv(meta, "name"),
                sv(&page, "text")
            ));
        }
        let text = crate::files::store(&t.app)
            .ok()
            .map(|s| s.text(&fid, None))
            .unwrap_or_default();
        let part: String = text.chars().skip(offset).take(ATTACH_CHUNK).collect();
        if part.is_empty() {
            return Ok(format!(
                "конец файла: всего {} символов",
                text.chars().count()
            ));
        }
        let total = text.chars().count();
        let end = offset + part.chars().count();
        let more = total > end;
        Ok(format!(
            "{}, символы {}–{} из {}{}\n\n{}",
            sv(meta, "name"),
            offset,
            end,
            total,
            if more {
                format!("; дальше: offset={end}")
            } else {
                String::new()
            },
            part
        ))
    }

    /// `Agent.ask_model`: вопрос внешнему агенту из набора модели — тот отвечает одним ответом,
    /// без инструментов и без истории чата.
    pub(super) fn ask_model(
        &mut self,
        studio: &Arc<Studio>,
        t: &Arc<Turn>,
        seat: &Seat,
        args: &Value,
    ) -> CResult<String> {
        let agents = super::kit_agents_of(seat);
        let want = py_str(
            pick(args.get("model"))
                .or_else(|| pick(args.get("agent")))
                .unwrap_or(&Value::Null),
        )
        .trim()
        .to_string();
        let target = agents
            .iter()
            .find(|a| {
                want == sv(a, "name")
                    || want == sv(a, "engine")
                    || want == format!("{}:{}", sv(a, "engine"), sv(a, "model"))
            })
            .or(if agents.len() == 1 && want.is_empty() {
                agents.first()
            } else {
                None
            })
            .cloned();
        let Some(target) = target else {
            return Err(err(format!(
                "нет такого агента; доступны: {}",
                agents
                    .iter()
                    .map(|a| sv(a, "name"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        };
        let task = py_str(
            pick(args.get("task"))
                .or_else(|| pick(args.get("question")))
                .unwrap_or(&Value::Null),
        )
        .trim()
        .to_string();
        if !(1..=20000).contains(&task.chars().count()) {
            return Err(err("task: вопрос агенту, до 20000 символов"));
        }
        if self.asked >= ASK_MODEL_LIMIT {
            return Err(err(format!(
                "за один ход — не больше {ASK_MODEL_LIMIT} вопросов внешним агентам"
            )));
        }
        self.asked += 1;
        let n = self.asked;
        let helper = Seat::new(
            studio,
            t,
            &json!({
                "id": format!("k{n}{}", seat.pid).chars().take(12).collect::<String>(),
                "engine": sv(&target, "engine"),
                "model": sv(&target, "model"),
                "name": format!("{} ← {}", sv(&target, "name"), seat.name),
                "effort": "",
                "role": "",
                "sees": "turn",
            }),
        );
        if helper.cloud(studio, &t.app) && !seat.cloud(studio, &t.app) {
            t.notice(&format!(
                "{} спрашивает облачную модель «{}»: вопрос уйдёт в облако",
                seat.name,
                sv(&target, "name")
            ));
        }
        let system = format!(
            "{}\n\nТебя спросила модель «{}» из команды. Ответь по существу, полностью и без вступлений.",
            crate::studio::turn::system_text(studio, t, "", true),
            seat.name
        );
        let mut kit = Kit::Folder(Box::new(Folder::new(studio, t, &helper, "chat", true)));
        let answer = crate::studio::turn::run_agent(
            studio,
            t,
            &helper,
            vec![
                json!({"role": "system", "content": system}),
                json!({"role": "user", "content": task}),
            ],
            &mut kit,
        );
        Ok(format!(
            "Ответ «{}»:\n{}",
            sv(&target, "name"),
            if answer.is_empty() {
                "(пустой ответ)".to_string()
            } else {
                answer
            }
        ))
    }
}

/// `Files.byte_view`: одна страница исходных байтов вложения в hex-виде.
fn byte_view(path: &std::path::Path, offset: usize) -> std::io::Result<Value> {
    use std::io::{Read, Seek};
    let mut stream = std::fs::File::open(path)?;
    let total = stream.metadata()?.len() as usize;
    let offset = offset.min(total);
    stream.seek(std::io::SeekFrom::Start(offset as u64))?;
    let mut raw = vec![0u8; HEX_CHUNK];
    let read = stream.read(&mut raw)?;
    raw.truncate(read);
    let mut rows: Vec<String> = vec![];
    for pos in (0..raw.len()).step_by(16) {
        let chunk = &raw[pos..(pos + 16).min(raw.len())];
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let ascii: String = chunk
            .iter()
            .map(|b| if (32..127).contains(b) { *b as char } else { '.' })
            .collect();
        rows.push(format!("{:08x}  {:<47}  {}", offset + pos, hex.join(" "), ascii));
    }
    let end = offset + raw.len();
    Ok(json!({
        "format": "hex",
        "text": rows.join("\n"),
        "offset": offset,
        "next_offset": end,
        "total": total,
        "more": end < total,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_view_matches_python() {
        let dir = std::env::temp_dir().join(format!("bf-bv-{}", crate::util::uuid_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.bin");
        let data: Vec<u8> = (0..300u32).map(|i| (i % 256) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let page = byte_view(&path, 0).unwrap();
        assert_eq!(page["format"], json!("hex"));
        assert_eq!(page["offset"], json!(0));
        assert_eq!(page["next_offset"], json!(300));
        assert_eq!(page["total"], json!(300));
        assert_eq!(page["more"], json!(false));
        let text = sv(&page, "text");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 19); // 300 байт по 16 в строке
        assert_eq!(lines[0], "00000000  00 01 02 03 04 05 06 07 08 09 0a 0b 0c 0d 0e 0f  ................");
        assert_eq!(lines[1], "00000010  10 11 12 13 14 15 16 17 18 19 1a 1b 1c 1d 1e 1f  ................");
        // offset в байтах, как у Python
        let page2 = byte_view(&path, 256).unwrap();
        assert_eq!(page2["offset"], json!(256));
        assert_eq!(page2["next_offset"], json!(300));
        let text2 = sv(&page2, "text");
        let lines2: Vec<&str> = text2.lines().collect();
        assert_eq!(lines2.len(), 3);
        assert!(lines2[0].starts_with("00000100"));
        // за концом файла — пустая страница
        let page3 = byte_view(&path, 99999).unwrap();
        assert_eq!(page3["offset"], json!(300));
        assert_eq!(sv(&page3, "text"), "");
        assert_eq!(page3["more"], json!(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pick_truthy_like_python() {
        assert!(pick(Some(&json!(null))).is_none());
        assert!(pick(Some(&json!(""))).is_none());
        assert_eq!(pick(Some(&json!("x"))), Some(&json!("x")));
        assert_eq!(pick(Some(&json!(0))), Some(&json!(0)));
    }
}
