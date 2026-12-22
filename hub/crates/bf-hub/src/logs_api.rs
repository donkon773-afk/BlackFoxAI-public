//! Вкладка «Логи» (hub_parts/19_auth_security.py `r_logs`, `r_logs_test`, `audit_comment`; security_store.py `audit_after`).

use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::http::Resp;

const LOGS: &str = include_str!("../../../defaults/logs.json");

struct Labels {
    labels: Map<String, Value>,
    msg_events: Vec<String>,
}

fn labels() -> &'static Labels {
    static L: OnceLock<Labels> = OnceLock::new();
    L.get_or_init(|| {
        let v: Value = serde_json::from_str(LOGS).unwrap_or_default();
        Labels {
            labels: v
                .pointer("/value/labels")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            msg_events: v
                .pointer("/value/msg_events")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(String::from))
                .collect(),
        }
    })
}

pub fn post_handler(path: &str) -> Option<Handler> {
    Some(match path {
        "/api/logs" => r_logs,
        "/api/logs/test" => r_logs_test,
        _ => return None,
    })
}

/// `str.splitlines()`: все разделители строк Python, «\r\n» — один.
fn py_splitlines(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let mut it = text.char_indices().peekable();
    while let Some((i, ch)) = it.next() {
        let sep = matches!(
            ch,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if sep {
            out.push(&text[start..i]);
            let mut end = i + ch.len_utf8();
            if ch == '\r' {
                if let Some((_, '\n')) = it.peek() {
                    it.next();
                    end += 1;
                }
            }
            start = end;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// `audit_after(after, limit)`: события журнала со строки `after`; None — только курсор.
fn audit_after(app: &crate::app::App, after: Option<i64>, limit: i64) -> (Vec<Value>, i64) {
    let path = app.sec().audit_path.clone();
    let Ok(raw) = std::fs::read(&path) else {
        return (vec![], after.unwrap_or(0));
    };
    let Ok(text) = String::from_utf8(raw) else {
        return (vec![], after.unwrap_or(0));
    };
    let lines = py_splitlines(&text);
    let total = lines.len() as i64;
    let Some(after) = after.filter(|a| (0..=total).contains(a)) else {
        return (vec![], total);
    };
    let take = limit.max(1);
    let end = (after + take).min(total);
    let mut out = vec![];
    for l in &lines[after as usize..end as usize] {
        if let Ok(Value::Object(mut e)) =
            serde_json::from_str::<Value>(&crate::util::py_json_compat(l, false))
        {
            e.shift_remove("mac");
            out.push(Value::Object(e));
        }
    }
    (out, end)
}

fn split_head(detail: &str, sep: char) -> &str {
    detail.split(sep).next().unwrap_or("").trim()
}

/// `audit_comment(e)`: короткая подпись события для ленты.
pub fn audit_comment(e: &Value) -> Value {
    let ev = e.get("event").and_then(Value::as_str).unwrap_or("");
    let l = labels();
    let (label, sev) = match l.labels.get(ev).and_then(Value::as_array) {
        Some(a) => (
            a.first().map(crate::util::py_str).unwrap_or_default(),
            a.get(1).cloned().unwrap_or(json!("")),
        ),
        None => (ev.replace('_', " "), json!("")),
    };
    let cat = if l.msg_events.iter().any(|m| m == ev) {
        "msg"
    } else {
        "sys"
    };
    let detail = crate::util::str_or_empty(e.get("detail"));
    let detail = detail.trim();
    let who = {
        let r = crate::util::str_or_empty(e.get("role"));
        if r.is_empty() {
            crate::util::str_or_empty(e.get("ip"))
        } else {
            r
        }
    };
    let extra = if detail.is_empty() {
        String::new()
    } else {
        match ev {
            "tool_exec" | "tool_denied" | "tool_blocked" | "dev_gui_action" | "dev_gui_denied"
            | "task_steer" | "user_banned" | "user_unbanned" => {
                format!(" — {}", split_head(detail, ':'))
            }
            "task_start" | "task_done" | "task_failed" | "node_paired" | "agent_update"
            | "console_ask" | "mcp_rate" => format!(" — {detail}"),
            "file_upload" => format!(" — {}", split_head(detail, '(')),
            _ => String::new(),
        }
    };
    let mut text = label + &extra;
    if !who.is_empty()
        && matches!(
            ev,
            "login_ok"
                | "login_failed"
                | "denied_admin_route"
                | "denied_super_admin_route"
                | "security_settings"
                | "agent_secret_rotated"
        )
    {
        text += &format!(" ({who})");
    }
    json!({"label": text, "sev": sev, "cat": cat})
}

/// Python `int(x)` для after: целое, дробное (усечение) или строка цифр с минусами в начале.
fn parse_after(raw: Option<&Value>) -> Result<Option<i64>, ()> {
    match raw {
        Some(Value::Bool(b)) => Ok(Some(*b as i64)),
        Some(Value::Number(n)) => Ok(Some(
            n.as_i64()
                .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
                .ok_or(())?,
        )),
        Some(Value::String(s)) => {
            let rest = s.trim_start_matches('-');
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                s.parse::<i64>().map(Some).map_err(|_| ())
            } else {
                Ok(None)
            }
        }
        _ => Ok(None),
    }
}

/// `int(body.get("limit") or 300)`.
fn parse_limit(raw: Option<&Value>) -> Result<i64, ()> {
    if !crate::util::truthy(raw) {
        return Ok(300);
    }
    match raw {
        Some(Value::Bool(b)) => Ok(*b as i64),
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .ok_or(()),
        Some(Value::String(s)) => s.trim().replace('_', "").parse::<i64>().map_err(|_| ()),
        _ => Err(()),
    }
}

/// POST /api/logs — новые события журнала после курсора `after`.
pub fn r_logs(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let (Ok(after), Ok(limit)) = (
        parse_after(body.get("after")),
        parse_limit(body.get("limit")),
    ) else {
        return Resp::json(500, &json!({"error": "internal_error"}));
    };
    crate::security_api::audit_read_mark(c, "лента «Логи»");
    let (mut events, cursor) = audit_after(c.app, after, limit);
    for e in events.iter_mut() {
        e["comment"] = audit_comment(e);
    }
    c.ok(
        200,
        json!({"events": events, "cursor": cursor, "init": after.is_none()}),
    )
}

/// POST /api/logs/test — по событию в обычный и системный поток.
pub fn r_logs_test(c: &mut Ctx<'_>, _body: &Value) -> Resp {
    let name = crate::util::str_or_empty(c.client.get("name"));
    let who = if !name.is_empty() {
        name
    } else {
        c.app
            .client_role(c.req)
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "admin".into())
    };
    let ip = c.ip().to_string();
    c.app.audit(
        "test_message",
        &ip,
        &format!("отправлено из интерфейса ({who})"),
        &who,
    );
    c.app.audit(
        "test_system",
        &ip,
        &format!("проверка системного потока ({who})"),
        &who,
    );
    c.ok(200, json!({"status": "ok"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitlines_like_python() {
        assert_eq!(
            py_splitlines("a\r\nb\rc\u{2028}d\n"),
            vec!["a", "b", "c", "d"]
        );
        assert_eq!(py_splitlines(""), Vec::<&str>::new());
        assert_eq!(py_splitlines("x\n\ny"), vec!["x", "", "y"]);
    }

    #[test]
    fn comments() {
        let c = audit_comment(&json!({"event": "tool_exec", "detail": "pc1 [shell]: rm -rf /"}));
        assert!(c["label"].as_str().unwrap().ends_with(" — pc1 [shell]"));
        assert_eq!(c["cat"], "msg");
        let c = audit_comment(&json!({"event": "x_y", "detail": "z"}));
        assert_eq!(c["label"], "x y");
        assert_eq!(c["cat"], "sys");
    }
}
