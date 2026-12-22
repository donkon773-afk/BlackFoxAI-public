//! Выгрузка файла SQLite в JSON читателем bf-db (проверка переноса): `cargo run -p bf-db --example sqlite_dump -- file.db`
fn main() {
    let Some(p) = std::env::args().nth(1) else {
        eprintln!("usage: sqlite_dump <file>");
        std::process::exit(2);
    };
    match bf_db::sqlite::read_all(&p) {
        Ok(t) => println!("{}", serde_json::to_string(&t).unwrap_or_default()),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
