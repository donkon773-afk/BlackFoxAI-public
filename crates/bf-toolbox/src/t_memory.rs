//! Раздел «Память и ОЗУ (system.memory, system.free_memory)» (hub_toolbox/tools_memory.py). Работа — в `ramfree`.

mod backend;
mod ramfree;
#[cfg(test)]
mod tests;

pub(crate) use self::backend::system_memory;

use serde_json::{json, Value};

use self::ramfree::{Backend, Want, MB};
use crate::{Out, Res, A};

pub fn run(id: &str, a: &A) -> Option<Res> {
    Some(match id {
        "system.memory" => backend::system().and_then(|mut be| memory(be.as_mut(), a)),
        "system.free_memory" => wanted(a).and_then(|w| free_memory(backend::system()?.as_mut(), &w)),
        _ => return None,
    })
}

fn megabytes(bytes: u64) -> Value {
    json!((bytes as f64 / MB as f64).round_ties_even() as i64)
}

fn memory(be: &mut dyn Backend, a: &A) -> Res {
    let info = ramfree::status(be, a.int("top").unwrap_or(15) as usize)?;
    let rows = info
        .top
        .iter()
        .map(|(p, kind)| {
            let mark = if kind.is_empty() { "—" } else { kind };
            vec![json!(p.name), json!(p.pid), megabytes(p.rss.unwrap_or(0)), json!(mark)]
        })
        .collect();
    Ok(Out::text(info.text()).table(&["Программа", "PID", "В памяти, МБ", "Пометка"], rows).data(info.json()))
}

/// Параметры проверяются до обращения к системе: с неверным именем программы не делается ничего.
fn wanted(a: &A) -> Result<Want, String> {
    Want::new(a.str("level"), a.float("need_gb").unwrap_or(0.0), a.str("keep"), a.str("close"), a.bool("engines"))
}

fn free_memory(be: &mut dyn Backend, want: &Want) -> Res {
    let done = ramfree::free(be, want)?;
    let rows: Vec<Vec<Value>> = done
        .trim
        .iter()
        .flat_map(|t| &t.top)
        .map(|r| vec![json!(r.name), json!(r.pid), megabytes(r.before), megabytes(r.after), megabytes(r.gain())])
        .collect();
    let out = Out::text(done.report()).data(done.json());
    Ok(if rows.is_empty() {
        out
    } else {
        out.table(&["Программа", "PID", "Было, МБ", "Стало, МБ", "Вытеснено, МБ"], rows)
    })
}
