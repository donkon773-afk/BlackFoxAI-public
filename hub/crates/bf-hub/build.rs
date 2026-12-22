//! Вшивает в bf-hub.exe веб-интерфейс `hub/web/` (с добавками `hub/web_extra/`) и каталоги `hub/registry/` (радио,
//! веб-приложения): генерирует таблицы `include_bytes!`, отсортированные по пути. Хаб берёт их, когда рядом нет папки
//! на диске (`BLACKFOX_WEB`, `web\` рядом с EXE, `registry\` в корне) — EXE работает, лёжа в пустой папке.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Файлы папки рекурсивно: (путь с `/` от корня, полный путь). Скрытые (`.…`) не вшиваются.
fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(root, &p, out);
        } else if ft.is_file() {
            let rel = p
                .strip_prefix(root)
                .expect("внутри корня")
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel, p));
        }
    }
}

fn mtime_ns(p: &Path) -> i128 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

/// `pub static <NAME>: &[Embedded] = &[...]` для папок: при одинаковом пути берётся файл первой папки.
fn table(name: &str, roots: &[PathBuf]) -> String {
    let mut files = vec![];
    for root in roots {
        println!("cargo:rerun-if-changed={}", root.display());
        let mut part = vec![];
        walk(root, root, &mut part);
        part.retain(|(rel, _)| !files.iter().any(|(r, _): &(String, PathBuf)| r == rel));
        files.extend(part);
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut s = format!("pub static {name}: &[Embedded] = &[\n");
    for (rel, path) in &files {
        let _ = writeln!(
            s,
            "    Embedded {{ path: {rel:?}, data: include_bytes!({path:?}), mtime_ns: {} }},",
            mtime_ns(path)
        );
    }
    s.push_str("];\n");
    s
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let hub = manifest
        .parent()
        .and_then(Path::parent)
        .expect("hub/crates/bf-hub")
        .to_path_buf();
    let mut out = String::from("// Сгенерировано build.rs — не править.\n");
    out.push_str(&table("WEB", &[hub.join("web")]));
    out.push_str(&table("REGISTRY", &[hub.join("registry")]));
    let dest = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("embedded.rs");
    std::fs::write(dest, out).expect("embedded.rs");
}
