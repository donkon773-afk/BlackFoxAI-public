//! Файловая область панели агента (studio_files.py: FileScope, check_names, checked_stat, overlaps).
//!
//! Проверка выбранного пути: абсолютный, без ссылок и точек соединения в цепочке, без системных корней, приватных папок,
//! файлов с секретами и хранилищ переписок, вне домашней папки целиком и вне хаба, его данных и веб-интерфейса.

use std::path::{Component, Path, PathBuf};

use serde_json::json;

// canon: canonicalize без префикса `\\?\` (Windows) — иначе сравнение с обычным путём всегда ложно
use crate::code_ws::{canon, clean_rel, is_secret_name, FORBIDDEN_ROOTS};

const SYSTEM_ROOTS: [&str; 10] = [
    "boot", "recovery", "etc", "proc", "dev", "sys", "bin", "usr", "lib", "var",
];
const PRIVATE_DIRS: [&str; 12] = [
    ".git",
    ".mcp.json",
    ".ssh",
    ".gnupg",
    ".claude",
    ".codex",
    ".cursor",
    ".agents",
    ".blackfox",
    ".config",
    "appdata",
    "startup",
];
const CHAT_STORAGE: [&str; 11] = [
    "chat_history",
    "chat-history",
    "chats",
    "threads",
    "conversations",
    "chats.json",
    "threads.json",
    "conversations.json",
    "account_activity.sqlite3",
    "studio.sqlite3",
    "memory.sqlite3",
];

pub fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn names(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_string()),
            _ => None,
        })
        .collect()
}

pub fn check_names(path: &Path, trusted_root: Option<&Path>) -> Result<(), String> {
    let rel = match trusted_root {
        Some(root) => {
            if !path.starts_with(root) {
                return Err("Путь выходит за пределы разрешённой области".into());
            }
            names(path.strip_prefix(root).unwrap_or(Path::new("")))
        }
        None => names(path),
    };
    if rel.is_empty() {
        return Ok(());
    }
    let parts = clean_rel(Some(&json!(rel.join("/"))), true).map_err(|e| e.to_string())?;
    if parts.is_empty() {
        return Ok(());
    }
    if parts
        .iter()
        .any(|p| CHAT_STORAGE.contains(&p.to_lowercase().as_str()))
    {
        return Err("Файлы переписок недоступны агенту".into());
    }
    let first = parts[0].to_lowercase();
    if FORBIDDEN_ROOTS.contains(&first.as_str())
        || SYSTEM_ROOTS.contains(&first.as_str())
        || parts
            .iter()
            .any(|p| PRIVATE_DIRS.contains(&p.to_lowercase().as_str()) || is_secret_name(p))
    {
        return Err("Системные пути и файлы с секретами недоступны".into());
    }
    Ok(())
}

/// `checked_stat`: каждый компонент пути проверяется до перехода по нему. None — пути нет.
pub fn checked_stat(path: &Path) -> Result<Option<std::fs::Metadata>, String> {
    let mut entry = None;
    let mut chain: Vec<&Path> = path.ancestors().collect();
    chain.reverse();
    for part in chain {
        match std::fs::symlink_metadata(part) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("Путь недоступен: {:?}", e.kind())),
            Ok(m) => {
                if m.file_type().is_symlink() || reparse(&m) || (m.is_file() && links(&m) != 1) {
                    return Err("Ссылки и точки соединения недоступны".into());
                }
                entry = Some(m);
            }
        }
    }
    Ok(entry)
}

#[cfg(unix)]
fn links(m: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    m.nlink()
}

#[cfg(not(unix))]
fn links(_m: &std::fs::Metadata) -> u64 {
    1
}

#[cfg(windows)]
fn reparse(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    m.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn reparse(_m: &std::fs::Metadata) -> bool {
    false
}

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .and_then(|h| canon(&h).ok())
}

/// `FileScope(value, protected, trusted_root)` -> проверенная цель (файл или папка).
pub fn file_scope(
    value: &str,
    protected: &[PathBuf],
    trusted_root: Option<&Path>,
) -> Result<PathBuf, String> {
    if value.trim().is_empty() || value.chars().count() > 780 {
        return Err("Укажите абсолютный путь к файлу или папке на ПК хаба".into());
    }
    let given = PathBuf::from(value.trim());
    let unc = value.trim().starts_with("\\\\");
    if !given.is_absolute() || unc || names(&given).is_empty() {
        return Err("Укажите абсолютный путь на локальном диске хаба".into());
    }
    check_names(&given, trusted_root)?;
    let entry = checked_stat(&given)?;
    let target = match canon(&given) {
        Ok(p) => p,
        Err(_) => {
            // путь ещё не создан: родитель должен существовать
            let parent = given.parent().map(canon).transpose().ok().flatten();
            match (parent, given.file_name()) {
                (Some(p), Some(n)) => p.join(n),
                _ => return Err("Родительская папка файла должна существовать".into()),
            }
        }
    };
    // цель уже без ссылок и \\?\: корень сравнивается в том же виде
    let root_c = trusted_root.map(|r| canon(r).unwrap_or_else(|_| r.to_path_buf()));
    check_names(&target, root_c.as_deref())?;
    if let Some(h) = home() {
        let hidden_in_home = target.parent() == Some(h.as_path())
            && target
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if target == h || h.starts_with(&target) || hidden_in_home {
            return Err(
                "Выберите отдельную рабочую папку или файл за пределами хаба и его данных".into(),
            );
        }
    }
    for p in protected {
        let p = canon(p).unwrap_or_else(|_| p.clone());
        if overlaps(&target, &p) {
            return Err(
                "Выберите отдельную рабочую папку или файл за пределами хаба и его данных".into(),
            );
        }
    }
    if let Some(m) = &entry {
        if !(m.is_dir() || m.is_file()) {
            return Err("Укажите обычный файл или папку".into());
        }
    }
    let single = !entry.as_ref().is_some_and(|m| m.is_dir());
    let root = if single {
        target.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        target.clone()
    };
    if !checked_stat(&root)?.is_some_and(|m| m.is_dir()) {
        return Err("Родительская папка файла должна существовать".into());
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_checks() {
        // не %TEMP%: на Windows он внутри AppData, а туда область не пускает.
        // Checkout может лежать в приватной папке (worktree в `.claude\worktrees`) — тогда берём
        // самого глубокого «чистого» предка исходников.
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let base = if check_names(manifest, None).is_ok() {
            manifest.join("../../target/test-tmp")
        } else {
            manifest
                .ancestors()
                .find(|a| !names(a).is_empty() && check_names(a, None).is_ok())
                .expect("нет чистого предка для временной папки")
                .to_path_buf()
        };
        let dir = base.join(format!("bf-scope-{}", crate::util::uuid_hex()));
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let hub = dir.join("hub");
        std::fs::create_dir_all(&hub).unwrap();
        assert!(file_scope(work.to_str().unwrap(), std::slice::from_ref(&hub), None).is_ok());
        assert!(file_scope(
            hub.join("x").to_str().unwrap(),
            std::slice::from_ref(&hub),
            None
        )
        .is_err());
        assert!(file_scope("relative/path", &[], None).is_err());
        assert!(file_scope(work.join(".ssh").to_str().unwrap(), &[], None).is_err());
        assert!(file_scope(work.join("chats.json").to_str().unwrap(), &[], None).is_err());
        #[cfg(unix)]
        {
            let link = dir.join("link");
            std::os::unix::fs::symlink(&work, &link).unwrap();
            assert!(file_scope(link.to_str().unwrap(), &[], None).is_err());
        }
        assert!(file_scope(work.to_str().unwrap(), &[], Some(&hub)).is_err());
        // внутри доверенного корня — можно (на Windows ломалось на префиксе `\\?\` после canonicalize)
        assert!(file_scope(work.to_str().unwrap(), &[], Some(&dir)).is_ok());
        assert!(file_scope(work.join("new.txt").to_str().unwrap(), &[], Some(&dir)).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
