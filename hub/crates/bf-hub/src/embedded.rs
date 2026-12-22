//! Вшитые в EXE файлы (build.rs): веб-интерфейс `hub/web/` с добавками `hub/web_extra/` и каталоги `hub/registry/`.
//!
//! Папка на диске важнее вшитой копии (разработка, правка интерфейса без пересборки): `BLACKFOX_WEB` или `web\` в
//! корне хаба, `registry\<вид>\` в корне хаба. Нет папки — хаб отдаёт то, что вшито при сборке.

use std::path::Path;
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

/// Вшитый файл: путь от корня папки через `/`, содержимое и время изменения при сборке (для ETag и Last-Modified,
/// как у файла с диска).
pub struct Embedded {
    pub path: &'static str,
    pub data: &'static [u8],
    pub mtime_ns: i128,
}

impl Embedded {
    pub fn modified(&self) -> std::time::SystemTime {
        let ns = self.mtime_ns.max(0) as u128;
        std::time::UNIX_EPOCH
            + std::time::Duration::new((ns / 1_000_000_000) as u64, (ns % 1_000_000_000) as u32)
    }
}

include!(concat!(env!("OUT_DIR"), "/embedded.rs"));

/// Интерфейс раздаётся с диска: папка есть. Иначе — вшитая копия.
pub fn web_on_disk(web_dir: &Path) -> bool {
    web_dir.is_dir()
}

/// Вшитый файл интерфейса по пути от корня (`app.js`, `atlas/neural/index.html`).
pub fn web_file(rel: &str) -> Option<&'static Embedded> {
    WEB.binary_search_by(|e| e.path.cmp(rel))
        .ok()
        .map(|i| &WEB[i])
}

/// Во вшитом интерфейсе есть папка `rel` (в ней хотя бы один файл).
pub fn web_dir_exists(rel: &str) -> bool {
    let rel = rel.trim_end_matches('/');
    if rel.is_empty() {
        return !WEB.is_empty();
    }
    let prefix = format!("{rel}/");
    let i = WEB.partition_point(|e| e.path < prefix.as_str());
    WEB.get(i).is_some_and(|e| e.path.starts_with(&prefix))
}

/// SHA-256 вшитых файлов интерфейса (манифест BlackFox Desktop): считается один раз.
pub fn web_sha256(i: usize) -> &'static str {
    static H: OnceLock<Vec<String>> = OnceLock::new();
    H.get_or_init(|| {
        WEB.iter()
            .map(|e| hex::encode(Sha256::digest(e.data)))
            .collect()
    })[i]
        .as_str()
}

/// Файлы каталога `registry/<вид>/*.json`: (имя файла, текст). Папка в корне хаба важнее вшитой; порядок — по имени.
pub fn registry(base: &Path, kind: &str) -> Vec<(String, String)> {
    let dir = base.join("registry").join(kind);
    if dir.is_dir() {
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .map(|r| {
                r.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e == "json"))
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        return files
            .into_iter()
            .filter_map(|p| {
                let name = p.file_name()?.to_string_lossy().into_owned();
                std::fs::read_to_string(&p).ok().map(|t| (name, t))
            })
            .collect();
    }
    let prefix = format!("{kind}/");
    REGISTRY
        .iter()
        .filter_map(|e| {
            let name = e.path.strip_prefix(&prefix)?;
            (!name.contains('/') && name.ends_with(".json")).then(|| {
                (
                    name.to_string(),
                    String::from_utf8_lossy(e.data).into_owned(),
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_table_sorted_and_complete() {
        assert!(WEB.windows(2).all(|w| w[0].path < w[1].path));
        for name in ["index.html", "app.js", "style.css", "sw.js", "app/index.html"] {
            assert!(web_file(name).is_some_and(|e| !e.data.is_empty()), "{name}");
        }
        assert!(web_file("index.legacy.html").is_none());
        assert!(web_dir_exists("app") && web_dir_exists("atlas/neural") && !web_dir_exists("ap"));
        assert!(web_dir_exists(""));
    }

    #[test]
    fn registry_embedded_and_disk_wins() {
        let empty = tempfile::tempdir().unwrap();
        let radio = registry(empty.path(), "radio");
        assert!(radio.iter().any(|(n, _)| n == "rtl_433.json"));
        assert!(radio.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(registry(empty.path(), "webapps").iter().any(|(n, _)| n == "gitea.json"));
        assert!(registry(empty.path(), "nothing").is_empty());
        let d = empty.path().join("registry").join("radio");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("x.json"), "{}").unwrap();
        assert_eq!(registry(empty.path(), "radio"), vec![("x.json".to_string(), "{}".to_string())]);
    }
}
