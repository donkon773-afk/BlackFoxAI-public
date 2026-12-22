//! Без настоящих программ: запуск подменяется, проверяются аргументы, сроки, запреты и разбор ответа
//! (как в tests/test_toolbox_programs.py). Ответы настоящих программ сверяет `golden/programs.json`.

use std::cell::RefCell;
use std::rc::Rc;

use super::external::{budget, FAKE};
use super::*;
use crate::{Arg, Args};

struct Call {
    argv: Vec<String>,
    cwd: PathBuf,
    timeout: u64,
}

type Calls = Rc<RefCell<Vec<Call>>>;

/// Подставная программа: что ответила и какие файлы создала.
fn fake(answer: impl Fn(&[String], &Path) -> Ran + 'static) -> Calls {
    let calls: Calls = Default::default();
    let log = calls.clone();
    FAKE.set(Some(Box::new(move |argv, cwd, timeout| {
        log.borrow_mut().push(Call { argv: argv.to_vec(), cwd: cwd.into(), timeout });
        Ok(answer(argv, cwd))
    })));
    calls
}

fn ok() -> Ran {
    (0, String::new(), String::new())
}

/// Программа, создающая один файл.
fn makes(name: &'static str, data: &'static [u8]) -> Calls {
    fake(move |_, cwd| {
        std::fs::write(cwd.join(name), data).unwrap();
        ok()
    })
}

fn f(name: &str, data: &[u8]) -> Arg {
    Arg::F(FileArg { name: name.into(), data: data.into() })
}

fn call(id: &str, args: Vec<(&str, Arg)>) -> Res {
    let args: Args = args.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    let values = catalog::validate(catalog::get_tool(id).unwrap(), &args)?;
    super::run(id, &A(&values)).unwrap()
}

fn s(v: &str) -> Arg {
    Arg::J(json!(v))
}

/// Командная строка последнего запуска и её срок; временной папки уже нет.
fn last(calls: &Calls) -> (String, u64) {
    let calls = calls.borrow();
    let c = calls.last().unwrap();
    assert!(!c.cwd.exists(), "временная папка не удалена");
    (c.argv.join(" "), c.timeout)
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

#[test]
fn media_arguments_and_name_isolation() {
    let report = r#"{"format": {"format_name": "mov,mp4", "format_long_name": "QuickTime / MOV", "duration": "12.50",
        "size": "102400", "bit_rate": "65536"}, "streams": [{"codec_type": "video", "codec_name": "h264", "width": 1920,
        "height": 1080}, {"codec_type": "audio", "codec_name": "aac", "sample_rate": "48000", "channels": 2}, {}]}"#;
    let calls = fake(move |_, _| (0, report.into(), String::new()));
    let r = call("media.info", vec![("file", f("../../etc/passwd; rm -rf / --evil.mp4", b"0000ftypmp42"))]).unwrap();
    assert_eq!(
        r.text,
        "Формат: QuickTime / MOV\nДлительность, с: 12.50\nРазмер, байт: 102400\nБитрейт, бит/с: 65536\nПотоков: 3\n\
         Поток #0 (video): h264 (1920x1080)\nПоток #1 (audio): aac (48000 Гц, каналов: 2)\nПоток #2 (stream): ?"
    );
    assert_eq!(r.data["summary"][2], json!({"index": 2, "type": "stream", "codec": "?", "detail": "?"}));
    let line = "ffprobe -v error -protocol_whitelist file,pipe -show_format -show_streams -of json input0.mp4";
    assert_eq!(last(&calls), (line.into(), 30));

    let calls = makes("output.webm", b"12345");
    let r = call("media.convert", vec![("file", f("v.mkv", b"x")), ("format", s("webm"))]).unwrap();
    assert_eq!((r.text.as_str(), &r.files[0].0[..]), ("Медиафайл переведён в формат WEBM (5 байт).", "output.webm"));
    let line = "ffmpeg -y -v error -protocol_whitelist file,pipe -i input0.mkv output.webm";
    assert_eq!(last(&calls), (line.into(), 60));

    let calls = makes("audio.mp3", b"12");
    let r = call("media.extract_audio", vec![("file", f("без имени", b"x"))]).unwrap();
    assert_eq!(r.text, "Звуковая дорожка извлечена в MP3 (2 байт).");
    let line = "ffmpeg -y -v error -protocol_whitelist file,pipe -i input0.mp4 -vn audio.mp3";
    assert_eq!(last(&calls), (line.into(), 60));
}

#[test]
fn broken_media_report_is_explained() {
    fake(|_, _| (0, "{".into(), String::new()));
    let info = || call("media.info", vec![("file", f("a.mp4", b"x"))]).unwrap_err();
    assert_eq!(info(), "ffprobe вернул некорректный JSON");
    fake(|_, _| (0, r#"{"format": {"duration": "N/A"}}"#.into(), String::new()));
    assert_eq!(info(), "ffprobe вернул непонятное значение duration: N/A");
    fake(|_, _| (1, "вывод".into(), "первая\n\n  последняя \r\n".into()));
    assert_eq!(info(), "Не удалось прочитать свойства медиафайла: последняя");
    fake(|_, _| (1, String::new(), String::new()));
    assert_eq!(info(), "Не удалось прочитать свойства медиафайла: без подробностей");
}

#[test]
fn playlists_and_addresses_never_reach_the_program() {
    let calls = fake(|_, _| ok());
    let payloads: [&[u8]; 9] = [
        b"#EXTM3U\n#EXTINF:10,\nfile:///etc/passwd\n",
        b"   \r\n  #extm3u\n/etc/shadow",
        b"\xef\xbb\xbf#EXTM3U\nfile:///C:/Windows/win.ini",
        b"\xff\xfe#\x00E\x00X\x00T\x00M\x003\x00U\x00",
        b"ffconcat version 1.0\nfile '/etc/passwd'\n",
        b"  <?xml version=\"1.0\"?>\n<MPD></MPD>",
        b"<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\">",
        b" \n v=0\no=- 0 0 IN IP4 127.0.0.1\n",
        b"\x00\x00 \x00#EXTM3U",
    ];
    for tool in ["media.info", "media.convert", "media.extract_audio"] {
        let run = |file| {
            let mut args = vec![("file", file)];
            args.extend((tool == "media.convert").then(|| ("format", s("mp4"))));
            call(tool, args).unwrap_err()
        };
        for p in payloads {
            assert_eq!(run(f("a.mp4", p)), "Плейлисты и списки потоков (M3U, ffconcat, DASH/XML, SDP) запрещены");
        }
        assert_eq!(run(f("http://169.254.169.254/x.mp4", b"d")), "Сетевые адреса во входных файлах запрещены");
        assert_eq!(run(f("a.mp4", b"")), "Передан пустой файл");
    }
    assert!(calls.borrow().is_empty());
}

#[test]
fn pdf_arguments() {
    let calls = makes("output.txt", "\u{c} Заголовок\n  a   b \u{c}".as_bytes());
    let r = call("pdf.text", vec![("file", f("contract.pdf", b"%PDF"))]).unwrap();
    assert_eq!((r.text.as_str(), &r.data), ("Заголовок\n  a   b", &json!({"length": 17})));
    assert_eq!(r.files[0].1, "\u{c} Заголовок\n  a   b \u{c}".as_bytes());
    assert_eq!(last(&calls), ("pdftotext -layout -enc UTF-8 input0.pdf output.txt".into(), 30));

    let calls = fake(|_, cwd| {
        std::fs::write(cwd.join("page-2.jpg"), b"two").unwrap();
        std::fs::write(cwd.join("page-1.jpg"), b"one").unwrap();
        ok()
    });
    let int = |n: i64| Arg::J(json!(n));
    let pages = |a: i64, b: i64| {
        vec![("file", f("d.pdf", b"%PDF")), ("format", s("jpeg")), ("first_page", int(a)), ("last_page", int(b))]
    };
    let r = call("pdf.pages_to_images", pages(4, 5)).unwrap();
    assert_eq!(r.files, [("page_004.jpg".to_string(), b"one".to_vec()), ("page_005.jpg".into(), b"two".to_vec())]);
    assert_eq!(last(&calls), ("pdftoppm -jpeg -r 150 -f 4 -l 5 input0.pdf page".into(), 60));
    assert_eq!(call("pdf.pages_to_images", pages(5, 2)).unwrap_err(), "Номер последней страницы меньше первой");
    assert_eq!(
        call("pdf.pages_to_images", pages(1, 51)).unwrap_err(),
        "За один раз можно перевести не более 50 страниц"
    );
    fake(|_, _| ok());
    assert_eq!(
        call("pdf.pages_to_images", pages(1, 2)).unwrap_err(),
        "Программа не создала ни одного изображения страницы"
    );

    let calls = makes("merged.pdf", b"%PDF-OUT");
    let one = |n: &str| FileArg { name: n.into(), data: b"%PDF".to_vec() };
    let r = call("pdf.merge", vec![("files", Arg::Fs(vec![one("one.pdf"), one("two.pdf")]))]).unwrap();
    assert_eq!(r.text, "Склеено PDF-файлов: 2. Размер итогового документа: 8 байт.");
    assert_eq!(last(&calls), ("qpdf --empty --pages input0.pdf input1.pdf -- merged.pdf".into(), 30));
    let err = call("pdf.merge", vec![("files", Arg::Fs(vec![one("one.pdf")]))]).unwrap_err();
    assert_eq!(err, "Для склейки приложите минимум 2 PDF-файла");

    let calls = makes("pages.pdf", b"%PDF-OUT");
    call("pdf.extract_pages", vec![("file", f("b.pdf", b"%PDF")), ("pages", s(" 1-3, 5"))]).unwrap();
    assert_eq!(last(&calls), ("qpdf input0.pdf --pages . 1-3,5 -- pages.pdf".into(), 30));
}

#[test]
fn page_numbers_are_checked() {
    assert_eq!(pages_spec("1-3, 5").unwrap(), "1-3,5");
    assert_eq!(pages_spec("3-99999999999999999999999").unwrap(), "3-99999999999999999999999");
    for bad in ["", "1,", "-1", "a", "1-2-3", "--pages /etc/passwd", "r1", "1:even"] {
        assert!(pages_spec(bad).unwrap_err().starts_with("Укажите номера страниц цифрами"), "{bad}");
    }
    assert_eq!(pages_spec("1,5-2").unwrap_err(), "Неверный диапазон страниц: 5-2");
    assert_eq!(pages_spec("0-3").unwrap_err(), "Неверный диапазон страниц: 0-3");
    assert_eq!(pages_spec("00").unwrap_err(), "Номер страницы должен быть больше нуля");
}

#[test]
fn image_arguments_have_explicit_formats() {
    let calls = makes("ocr_out.txt", " Текст 1 \n".as_bytes());
    let r = call("images.ocr", vec![("file", f("scan.png", PNG))]).unwrap();
    assert_eq!((r.text.as_str(), &r.data["length"]), ("Текст 1", &json!(7)));
    assert_eq!(last(&calls), ("tesseract input0.png ocr_out -l rus+eng".into(), 60));

    let calls = makes("output.webp", b"RIFF");
    let size = |w: Value, h: Value| {
        vec![("file", f("x.jpg", PNG)), ("format", s("webp")), ("width", Arg::J(w)), ("height", Arg::J(h))]
    };
    let r = call("images.convert", size(json!(800), json!(null))).unwrap();
    assert_eq!(r.text, "Изображение переведено в WEBP с изменением размера (800xавто) (4 байт).");
    assert_eq!(last(&calls), ("magick png:input0.jpg -resize 800x webp:output.webp".into(), 30));
    call("images.convert", size(json!(null), json!(null))).unwrap();
    assert_eq!(last(&calls).0, "magick png:input0.jpg webp:output.webp");
    let err = call("images.convert", vec![("file", f("a.svg", b"<svg/>"))]).unwrap_err();
    let list = ".bmp, .gif, .jpeg, .jpg, .png, .tif, .tiff, .webp";
    assert_eq!(err, format!("Неподдерживаемое расширение файла (допустимы: {list})"));
}

#[test]
fn document_arguments() {
    let calls = makes("converted.html", b"<p>1</p>");
    let r = call("docs.convert", vec![("file", f("notes.txt", b"# x")), ("to_format", s("html"))]).unwrap();
    assert_eq!(r.text, "Документ переведён из markdown в html (8 байт).\n\n<p>1</p>");
    assert_eq!(last(&calls), ("pandoc --sandbox -f markdown -t html -o converted.html input0.txt".into(), 30));

    let calls = makes("input0.pdf", b"%PDF");
    let r = call("docs.to_pdf", vec![("file", f("report.xlsx", b"PK"))]).unwrap();
    assert_eq!((r.text.as_str(), r.files[0].0.as_str()), ("Документ переведён в PDF (4 байт).", "document.pdf"));
    let (line, timeout) = last(&calls);
    let head = "soffice --headless --nologo --nodefault --nofirststartwizard --norestore -env:UserInstallation=file:///";
    assert!(line.starts_with(head) && line.ends_with("/lo_profile --convert-to pdf --outdir . input0.xlsx"), "{line}");
    assert_eq!(timeout, 60);
}

#[cfg(windows)]
#[test]
fn profile_address_is_escaped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("моя папка #1");
    std::fs::create_dir(&path).unwrap();
    let uri = file_uri(&path);
    assert!(uri.starts_with("file:///") && uri.as_bytes()[9] == b':', "{uri}");
    assert!(uri.ends_with("/%D0%BC%D0%BE%D1%8F%20%D0%BF%D0%B0%D0%BF%D0%BA%D0%B0%20%231"), "{uri}");
}

#[test]
fn graph_arguments_and_forbidden_attributes() {
    let calls = makes("graph.png", b"PNG");
    call("graph.render", vec![("dot", s("digraph G { A -> B; }")), ("format", s("png"))]).unwrap();
    assert_eq!(last(&calls), ("dot -Tpng -o graph.png input0.dot".into(), 30));
    let calls = fake(|_, _| ok());
    for bad in [
        "digraph G { A [image=\"/etc/passwd\"]; }",
        "digraph G { A [shapefile=\"secret.shp\"]; }",
        "digraph G { graph [imagepath=\"/var/data\"]; }",
        "digraph G { graph [FontPath \n\t= x]; }",
        "digraph G { A [label=<<TABLE><TR><TD><IMG SRC=\"/etc/passwd\"/></TD></TR></TABLE>>]; }",
        "digraph G { A [label=<<  ImG SRC=\"secret.png\">>]; }",
    ] {
        let err = call("graph.render", vec![("dot", s(bad))]).unwrap_err();
        assert!(err.starts_with("В описании графа запрещены атрибуты image"), "{bad}: {err}");
    }
    assert!(calls.borrow().is_empty());
}

#[test]
fn archive_is_checked_before_unpacking() {
    let listing = "Path = input0.7z\nType = 7z\n\n----------\nPath = readme.txt\nSize = 31\nFolder = -\nAttributes = A\n\n\
                   Path = docs\nSize = 0\nFolder = +\nAttributes = D\n\nPath = docs/report.csv\nSize = 7\n";
    let calls = fake(move |argv, cwd| {
        if argv[1] == "l" {
            return (0, listing.into(), String::new());
        }
        std::fs::create_dir(cwd.join("extracted/docs")).unwrap();
        std::fs::write(cwd.join("extracted/docs/report.csv"), "a,b\n1,2").unwrap();
        std::fs::write(cwd.join("extracted/readme.txt"), "Привет").unwrap();
        ok()
    });
    let r = call("archive.extract_7z", vec![("file", f("bundle.7z", b"7z"))]).unwrap();
    assert_eq!(r.text, "Распаковано файлов: 2 (всего 19 байт).");
    assert_eq!(json!(r.table.unwrap().1), json!([["readme.txt", 12], ["docs/report.csv", 7]]));
    let names: Vec<&str> = r.files.iter().map(|x| x.0.as_str()).collect();
    assert_eq!(names, ["readme.txt", "docs__report.csv"]);
    assert_eq!(calls.borrow()[0].argv, ["7z", "l", "-slt", "-p", "input0.7z"]);
    assert_eq!(calls.borrow()[0].timeout, 30);
    assert_eq!(last(&calls), ("7z x -y -bd -snl- -p -oextracted input0.7z".into(), 60));

    let calls = fake(|_, _| (0, "----------\nPath = ..\\x\nSize = 1\n".into(), String::new()));
    call("archive.extract_7z", vec![("file", f("evil.7z", b"7z"))]).unwrap_err();
    assert_eq!(calls.borrow().len(), 1, "распаковка не запускалась");
}

#[test]
fn listing_blocks_bombs_and_bad_paths() {
    let one = |path: &str, rest: &str| check_listing(&format!("----------\nPath = {path}\n{rest}\n"));
    one("a..b/.c", "Size = 5").unwrap();
    one("", "").unwrap();
    for path in ["../../etc/passwd", "a\\..\\b", "a/.."] {
        let err = one(path, "Size = 10").unwrap_err();
        assert_eq!(err, format!("Архив пытается записать файл за пределы рабочей папки: {path}"));
    }
    for path in ["/etc/shadow", "C:\\Windows\\cmd.exe", "\\x", "a.txt:stream"] {
        assert_eq!(one(path, "Size = 10").unwrap_err(), format!("Недопустимый путь файла в архиве: {path}"));
    }
    for rest in ["Symbolic Link = /etc/passwd", "Mode = lrwxrwxrwx", "Attributes = L"] {
        assert_eq!(one("a", rest).unwrap_err(), LINK);
    }
    for size in ["33554433", "99999999999999999999999"] {
        let err = one("huge", &format!("Size = {size}")).unwrap_err();
        assert_eq!(err, "Файл в архиве превышает допустимый размер 32 МБ");
    }
    for size in ["-5", "много"] {
        let err = one("x", &format!("Size = {size}")).unwrap_err();
        assert_eq!(err, "Некорректный размер файла в оглавлении архива");
    }
    let part = "Path = p\nSize = 22370645\n\n";
    let err = check_listing(&format!("----------\n{}", part.repeat(4))).unwrap_err();
    assert_eq!(err, "Суммарный размер распакованных файлов превышает 64 МБ");
    let files = |n: usize, rest: &str| check_listing(&format!("----------\n{}", format!("Path = f\n{rest}\n\n").repeat(n)));
    files(200, "Size = 1").unwrap();
    assert_eq!(files(201, "Size = 1").unwrap_err(), "В архиве слишком много файлов (предел — 200)");
    files(400, "Folder = +").unwrap();
    assert_eq!(files(401, "Folder = +").unwrap_err(), "В архиве слишком много файлов (предел — 200)");
}

#[cfg(windows)]
#[test]
fn unpacked_junction_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (outside, root) = (dir.path().join("outside"), dir.path().join("extracted"));
    std::fs::create_dir(&outside).unwrap();
    std::fs::create_dir(&root).unwrap();
    std::fs::write(outside.join("secret.txt"), "x").unwrap();
    let done = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).args([&root.join("leak"), &outside]).output();
    assert!(done.unwrap().status.success());
    assert_eq!(read_tree(&root).unwrap_err(), LINK);
    std::fs::remove_dir(root.join("leak")).unwrap();
}

#[test]
fn unpacked_files_are_limited() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..=MAX_EXTRACT_FILES {
        std::fs::write(dir.path().join(format!("f{i}")), "1").unwrap();
    }
    assert_eq!(read_tree(dir.path()).unwrap_err(), "В архиве слишком много файлов (предел — 200)");
}

#[test]
fn ruff_report() {
    let calls = fake(|_, cwd| {
        let eol = if cfg!(windows) { "\r\n" } else { "\n" };
        assert_eq!(std::fs::read_to_string(cwd.join("input0.py")).unwrap(), format!("import os{eol}x{eol}"));
        let report = r#"[{"code": "F401", "message": "`os`", "location": {"row": 1, "column": 8}}, {"code": null}]"#;
        (1, report.into(), String::new())
    });
    // перевод строки Windows не удваивается: номера строк остаются верными
    let r = call("code.ruff_check", vec![("file", f("script.py", b"import os\r\nx\r\n"))]).unwrap();
    assert_eq!(r.text, "Найдено замечаний Ruff: 2\nСтрока 1:8 [F401] `os`\nСтрока 1:1 [RUFF] ");
    assert_eq!(r.data["diagnostics"][1], json!({"row": 1, "column": 1, "code": "RUFF", "message": ""}));
    assert_eq!(last(&calls), ("ruff check --output-format json --no-cache input0.py".into(), 30));
    fake(|_, _| (0, "[]".into(), String::new()));
    let r = call("code.ruff_check", vec![("code", s("x = 1"))]).unwrap();
    assert_eq!(r.text, "Проверка Ruff завершена: замечаний нет.");
    fake(|_, _| (2, String::new(), "беда".into()));
    assert_eq!(call("code.ruff_check", vec![("code", s("x"))]).unwrap_err(), "Ошибка запуска Ruff: беда");
}

#[test]
fn lines_like_python_splitlines() {
    let lines: Vec<&str> = split_lines("a\r\nb\rc\n\nd\u{c}e\u{2028}f\u{85}").collect();
    assert_eq!(lines, ["a", "b", "c", "", "d", "e", "f"]);
}

#[test]
fn memory_budget_guards_every_launch() {
    const GB: u64 = 1 << 30;
    budget(&Value::Null, Some(6 * GB)).unwrap();
    let err = budget(&Value::Null, Some(6 * GB - 1)).unwrap_err();
    assert_eq!(err, "Недостаточно свободной виртуальной памяти: 6.0 ГБ; нужен запас 6.0 ГБ. Закройте тяжёлые программы.");
    budget(&json!({"mode": "night", "virtual_min_gb": 1.5}), Some(3 * GB / 2)).unwrap();
    // неверный запас — значение по умолчанию
    for bad in [json!(0), json!(300), json!("1"), json!(true)] {
        budget(&json!({"virtual_min_gb": bad}), Some(5 * GB)).unwrap_err();
    }
    assert!(budget(&json!({"mode": "game"}), Some(99 * GB)).unwrap_err().starts_with("В режиме «Игра»"));
    assert!(budget(&Value::Null, None).unwrap_err().starts_with("Не удалось узнать свободную виртуальную память"));
}

/// Настоящий запуск: код, вывод и остановка по сроку — на процессе, который создал сам тест.
#[cfg(windows)]
#[test]
fn real_launch_and_timeout() {
    let here = std::env::temp_dir();
    let run = |argv: &[&str], timeout| {
        external::run(&argv.iter().map(ToString::to_string).collect::<Vec<_>>(), &here, timeout)
    };
    let cmd = catalog::find_program("cmd").unwrap();
    assert_eq!(run(&[&cmd, "/d", "/c", "echo ok& exit 3"], 20).unwrap(), (3, "ok\r\n".into(), String::new()));
    let err = run(&[&cmd, "/d", "/c", "ping -n 30 127.0.0.1"], 1).unwrap_err();
    assert_eq!(err, "Программа не ответила за 1 с и была остановлена");
    let err = run(&[r"C:\нет\такой.exe"], 5).unwrap_err();
    assert_eq!(err, r"Не найдена программа для запуска: C:\нет\такой.exe");
}
