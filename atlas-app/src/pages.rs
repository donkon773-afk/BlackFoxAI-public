//! Страницы атласа: вшитые в программу или из папки `atlas` рядом с exe.
use std::{borrow::Cow, path::Path};

pub const LANGS: [&str; 3] = ["ru", "en", "uk"];
const BUILTIN: [&str; 3] = [
    include_str!(concat!(env!("OUT_DIR"), "/ru.html")),
    include_str!(concat!(env!("OUT_DIR"), "/en.html")),
    include_str!(concat!(env!("OUT_DIR"), "/uk.html")),
];
/// Странице разрешены только свои скрипты и шрифты Google, никаких других адресов.
pub const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; \
    style-src 'unsafe-inline' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; \
    img-src data:; base-uri 'none'; form-action 'none'";

pub fn known(lang: &str) -> Option<&'static str> {
    LANGS.into_iter().find(|l| *l == lang)
}

/// Язык по пути запроса. Имён ровно три, поэтому путь к чужому файлу подставить нельзя.
pub fn lang_of(path: &str) -> Option<&'static str> {
    known(path.strip_prefix("/atlas.")?.strip_suffix(".html")?)
}

/// Файл из папки важнее вшитого: атлас можно обновить без пересборки программы.
pub fn load(lang: &str, folder: &Path) -> Cow<'static, str> {
    let html = match std::fs::read_to_string(folder.join(format!("atlas.{lang}.html"))) {
        Ok(text) => Cow::Owned(text),
        Err(_) => Cow::Borrowed(BUILTIN[LANGS.iter().position(|l| *l == lang).unwrap_or(0)]),
    };
    // Шрифты догружаются в фоне: без интернета страница открывается сразу, на системных.
    let slow = "<link rel=\"stylesheet\" href=\"https://fonts.googleapis.com";
    let lazy = "<link rel=\"stylesheet\" media=\"print\" onload=\"this.media='all'\" href=\"https://fonts.googleapis.com";
    Cow::Owned(html.replace(slow, lazy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_three_paths_exist() {
        assert_eq!(lang_of("/atlas.uk.html"), Some("uk"));
        for bad in ["/", "/atlas.de.html", "/atlas.../../x.html", "/../atlas.ru.html", "/atlas.ru.html/.."] {
            assert_eq!(lang_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn builtin_pages_match_their_language_and_load_fonts_lazily() {
        for lang in LANGS {
            let page = load(lang, Path::new("нет такой папки"));
            assert!(page.contains(&format!("<html lang=\"{lang}\">")), "{lang}");
            assert!(page.contains("media=\"print\" onload"), "{lang}");
        }
    }

    #[test]
    fn folder_overrides_builtin() {
        let dir = std::env::temp_dir().join(format!("bf-atlas-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("atlas.en.html"), "своя страница").unwrap();
        assert_eq!(load("en", &dir), "своя страница");
        assert!(load("ru", &dir).contains("<html lang=\"ru\">"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
