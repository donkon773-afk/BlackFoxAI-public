use std::path::Path;

fn main() {
    // Страницы лежат рядом (свежая сборка) или уже готовы в учебном материале репозитория.
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let pages = ["pages", "../docs/guide/atlas"]
        .into_iter()
        .map(|p| Path::new(&root).join(p))
        .find(|p| p.join("atlas.ru.html").is_file())
        .expect("нет страниц атласа: ни pages, ни ../docs/guide/atlas");
    for lang in ["ru", "en", "uk"] {
        let from = pages.join(format!("atlas.{lang}.html"));
        println!("cargo:rerun-if-changed={}", from.display());
        let to = Path::new(&std::env::var("OUT_DIR").unwrap()).join(format!("{lang}.html"));
        std::fs::copy(&from, to).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
    }
    for f in ["app.rc", "icon.ico"] {
        println!("cargo:rerun-if-changed={f}");
    }
    embed_resource::compile("app.rc", embed_resource::NONE).manifest_optional().unwrap();
}
