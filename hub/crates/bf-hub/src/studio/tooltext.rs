//! Разбор текста модели Студии (`tool_text.py`): вызовы в тегах <tool>/<tool_call>, блоки ```tool и артефакты
//! в порядке открытия. Один проход по строкам: незакрытый блок не сканируется заново от каждой открывающей метки.

use serde_json::{json, Value};
use std::sync::OnceLock;

const FENCE: &str = "```";
const TOOL_FENCE: &str = "```tool";
const ARTIFACT_OPEN: &str = "<bf-artifact";
const ARTIFACT_CLOSE: &str = "</bf-artifact>";
const MAX_ARTIFACT_HEAD: usize = 4096;
const MAX_PARSED: usize = 4_000_000;
pub const MAX_CALLS_PER_TURN: usize = 4;

fn re(cell: &'static OnceLock<regex::Regex>, pat: &str) -> &'static regex::Regex {
    cell.get_or_init(|| regex::Regex::new(pat).expect("tooltext regex"))
}

pub fn bounded(text: &str) -> String {
    if text.chars().count() <= MAX_PARSED {
        text.to_string()
    } else {
        format!(
            "{}\n…[ответ обрезан: разбирается {MAX_PARSED} символов]",
            text.chars().take(MAX_PARSED).collect::<String>()
        )
    }
}

/// `tag_fences`: вызов в тегах на отдельной строке (или целиком в одной строке) становится блоком ```tool.
pub fn tag_fences(text: &str) -> String {
    if !text.contains("<tool") {
        return text.to_string();
    }
    static LINE: OnceLock<regex::Regex> = OnceLock::new();
    static OPEN: OnceLock<regex::Regex> = OnceLock::new();
    static CLOSE: OnceLock<regex::Regex> = OnceLock::new();
    // `</\1>` без обратной ссылки: две ветви с одинаковым телом.
    let line = re(
        &LINE,
        r"(?m)^[ \t]*(?:<tool>[ \t]*(\{.*\})[ \t]*</tool>|<tool_call>[ \t]*(\{.*\})[ \t]*</tool_call>)[ \t]*\r?$",
    );
    let text = line.replace_all(text, |c: &regex::Captures| {
        let body = c
            .get(1)
            .or_else(|| c.get(2))
            .map(|m| m.as_str())
            .unwrap_or("");
        format!("{TOOL_FENCE}\n{body}\n{FENCE}")
    });
    let open = re(&OPEN, r"(?m)^[ \t]*<(?:tool|tool_call)>[ \t]*\r?$");
    let close = re(&CLOSE, r"(?m)^[ \t]*</(?:tool|tool_call)>[ \t]*\r?$");
    let text = open.replace_all(&text, TOOL_FENCE);
    close.replace_all(&text, FENCE).into_owned()
}

/// Первая строка от pos, равная mark с точностью до отступа: (её начало, её конец без перевода строки).
fn fence_line(text: &str, mut pos: usize, mark: &str) -> Option<(usize, usize)> {
    let size = text.len();
    while pos < size {
        let stop = text[pos..].find('\n').map(|i| pos + i).unwrap_or(size);
        let line = &text[pos..stop];
        if line
            .strip_suffix('\r')
            .unwrap_or(line)
            .trim_matches([' ', '\t'])
            == mark
        {
            return Some((pos, stop));
        }
        pos = stop + 1;
    }
    None
}

/// Первая настоящая открывающая метка артефакта от pos: (начало, конец метки).
fn artifact_head(text: &str, mut pos: usize) -> Option<(usize, usize)> {
    static HEAD: OnceLock<regex::Regex> = OnceLock::new();
    let head = re(&HEAD, r#"^<bf-artifact(?:\s+\w+="[^"]*")*\s*>"#);
    loop {
        let p = text.get(pos..)?.find(ARTIFACT_OPEN)? + pos;
        let mut end = (p + MAX_ARTIFACT_HEAD).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if let Some(m) = head.find(&text[p..end]) {
            return Some((p, p + m.end()));
        }
        pos = p + ARTIFACT_OPEN.len();
    }
}

/// `answer_blocks`: блоки ответа в порядке открытия: (начало, конец, тело блока tool или None у артефакта). Байтовые позиции.
pub fn answer_blocks(text: &str) -> Vec<(usize, usize, Option<String>)> {
    let size = text.len();
    let (mut blocks, mut pos, mut closable) = (vec![], 0usize, true);
    let mut stop: Option<usize> = None;
    let mut head = artifact_head(text, 0);
    while pos < size && (head.is_some() || closable) {
        if stop.is_none_or(|s| s < pos) {
            stop = Some(text[pos..].find('\n').map(|i| pos + i).unwrap_or(size));
        }
        let st = stop.unwrap_or(size);
        if head.is_some_and(|h| h.0 < pos) {
            head = artifact_head(text, pos);
        }
        if let Some(h) = head.filter(|h| h.0 < st) {
            pos = match text[h.1..].find(ARTIFACT_CLOSE) {
                None => size,
                Some(c) => h.1 + c + ARTIFACT_CLOSE.len(),
            };
            blocks.push((h.0, pos, None));
            continue;
        }
        if closable && st < size && fence_line(&text[pos..st], 0, TOOL_FENCE).is_some() {
            if let Some((cstart, cend)) = fence_line(text, st + 1, FENCE) {
                blocks.push((pos, cend, Some(text[st + 1..cstart].to_string())));
                pos = cend;
                continue;
            }
            closable = false;
        }
        pos = st + 1;
    }
    blocks
}

/// Текст для показа: без блоков вызова, тела артефактов нетронуты.
pub fn strip_tools(text: &str) -> String {
    let text = tag_fences(&bounded(text));
    let mut out = String::new();
    let mut pos = 0;
    for (start, end, body) in answer_blocks(&text) {
        if body.is_some() {
            out.push_str(&text[pos..start]);
            pos = end;
        }
    }
    out.push_str(&text[pos.min(text.len())..]);
    out
}

/// `tool_calls`: блоки ```tool (и вызовы в тегах) -> [(name, args) | ("error", сообщение)], не больше 4.
/// Поле аргументов — `args` или `arguments` (родной формат локальных моделей), первое непустое.
pub fn tool_calls(text: &str) -> Vec<(String, Value)> {
    let text = tag_fences(&bounded(text));
    let mut out = vec![];
    for (_, _, body) in answer_blocks(&text) {
        let Some(body) = body else {
            continue;
        };
        let parsed: Result<(String, Value), String> = (|| {
            let raw = crate::util::py_json_compat(body.trim(), false).into_owned();
            let obj: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            if !obj.is_object() {
                return Err("'name'".into());
            }
            let name = obj.get("name").ok_or_else(|| "'name'".to_string())?;
            let args = ["args", "arguments"]
                .iter()
                .filter_map(|k| obj.get(*k))
                .find(|a| crate::util::truthy(Some(a)))
                .cloned()
                .unwrap_or(json!({}));
            match (name, &args) {
                (Value::String(n), Value::Object(_)) => Ok((n.clone(), args)),
                _ => Err("name — строка, args — объект".into()),
            }
        })();
        out.push(match parsed {
            Ok(x) => x,
            Err(e) => (
                "error".into(),
                json!(format!(
                    "блок tool не разобран: {}",
                    e.chars().take(120).collect::<String>()
                )),
            ),
        });
        if out.len() >= MAX_CALLS_PER_TURN {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_fences() {
        let t = "Читаю.\n<tool_call>{\"name\": \"managed_target\", \"args\": {\"op\": \"read\", \"path\": \"a.txt\"}}</tool_call>\n";
        let calls = tool_calls(t);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "managed_target");
        assert_eq!(calls[0].1["path"], "a.txt");
        assert_eq!(strip_tools(t).trim(), "Читаю.");
        let f = "x\n```tool\n{\"name\": \"list_dir\", \"arguments\": {\"path\": \"b\"}}\n```\ny";
        assert_eq!(tool_calls(f)[0].1["path"], "b");
        assert_eq!(strip_tools(f), "x\n\ny");
        // tool внутри артефакта — содержимое
        let a = "<bf-artifact type=\"code\" title=\"t\">\n```tool\n{\"name\":\"x\",\"args\":{}}\n```\n</bf-artifact>";
        assert!(tool_calls(a).is_empty());
        // незакрытый блок вызовом не считается
        assert!(tool_calls("```tool\n{\"name\":\"x\"}").is_empty());
        assert_eq!(tool_calls("```tool\nnot json\n```")[0].0, "error");
    }
}
