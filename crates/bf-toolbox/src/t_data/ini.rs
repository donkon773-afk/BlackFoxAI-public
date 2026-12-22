//! INI: `configparser.ConfigParser(interpolation=None, strict=True)` с учётом регистра имён.

use indexmap::IndexMap;

use super::json::{Dict, J};
use super::{is_space, py_repr, strip};

type Section = IndexMap<String, Vec<String>>;
const DEFAULT: &str = "DEFAULT";

fn place<'a>(shared: &'a mut Section, own: &'a mut IndexMap<String, Section>, name: &str) -> Option<&'a mut Section> {
    if name == DEFAULT {
        Some(shared)
    } else {
        own.get_mut(name)
    }
}

/// `_ini_value`: разделы и параметры; общие параметры из `[DEFAULT]` — отдельным разделом.
pub fn loads(text: &str) -> Result<J, String> {
    let mut defaults = Section::new();
    let mut sections: IndexMap<String, Section> = IndexMap::new();
    let mut current: Option<String> = None;
    let mut option: Option<String> = None;
    let mut indent = 0;
    let mut errors = String::new();
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let value = strip(line);
        let comment = value.starts_with(['#', ';']);
        let open = current.as_deref().zip(option.as_deref().filter(|o| !o.is_empty()));
        if value.is_empty() || comment {
            // пустая строка внутри многострочного значения сохраняется, комментарий — нет
            if let Some((section, option)) = open.filter(|_| !comment) {
                place(&mut defaults, &mut sections, section).and_then(|s| s.get_mut(option)).into_iter().for_each(|v| v.push(String::new()));
            }
            continue;
        }
        let depth = line.chars().take_while(|c| is_space(*c)).count();
        if let Some((section, option)) = open.filter(|_| depth > indent) {
            place(&mut defaults, &mut sections, section).and_then(|s| s.get_mut(option)).into_iter().for_each(|v| v.push(value.to_string()));
            continue;
        }
        indent = depth;
        let header = value.strip_prefix('[').and_then(|v| v.rfind(']').map(|end| &v[..end])).filter(|h| !h.is_empty());
        if let Some(header) = header {
            if header != DEFAULT && sections.insert(header.to_string(), Section::new()).is_some() {
                return Err(format!("секция «{header}» объявлена дважды"));
            }
            current = Some(header.to_string());
            option = None;
            continue;
        }
        let Some(section) = current.as_deref() else {
            return Err("в начале файла нет секции [имя]".into());
        };
        let bad_line = format!("\n\t[line {:2}]: {}", i + 1, py_repr(line));
        let Some((name, rest)) = value.split_once(['=', ':']) else {
            errors.push_str(&bad_line);
            continue;
        };
        let name = strip(name);
        if name.is_empty() {
            errors.push_str(&bad_line);
        }
        if let Some(s) = place(&mut defaults, &mut sections, section) {
            if s.insert(name.to_string(), vec![strip(rest).to_string()]).is_some() {
                return Err(format!("параметр «{name}» повторяется в секции «{section}»"));
            }
        }
        option = Some(name.to_string());
    }
    if !errors.is_empty() {
        let message = format!("Source contains parsing errors: '<string>'{errors}");
        return Err(crate::py::clip(&message, 200));
    }
    let join = |lines: Vec<String>| J::Str(lines.join("\n").trim_end_matches(is_space).to_string());
    let mut out = Dict::new();
    let shared: Vec<String> = defaults.keys().cloned().collect();
    if !defaults.is_empty() {
        out.insert(DEFAULT.into(), J::Dict(defaults.into_iter().map(|(k, v)| (k, join(v))).collect()));
    }
    for (name, section) in sections {
        // как в Python: параметр, заданный и в [DEFAULT], в самом разделе не показывается
        let own = section.into_iter().filter(|(k, _)| !shared.contains(k)).map(|(k, v)| (k, join(v))).collect();
        out.insert(name, J::Dict(own));
    }
    Ok(J::Dict(out))
}
