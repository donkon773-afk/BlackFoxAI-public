//! Сверка с tests/test_hub_archives.py и test_attachment_context.py: те же архивы, те же тексты.

use super::*;
use std::io::Write;

/// Простой ZIP: (имя, данные, метод 0|8, флаги, внешние атрибуты, create_system).
struct Member<'a> {
    name: &'a str,
    data: &'a [u8],
    deflate: bool,
    flags: u16,
    attr: u32,
    system: u8,
}

fn m<'a>(name: &'a str, data: &'a [u8]) -> Member<'a> {
    Member {
        name,
        data,
        deflate: true,
        flags: 0,
        attr: 0,
        system: 0,
    }
}

fn zip(members: &[Member<'_>]) -> Vec<u8> {
    let mut out = vec![];
    let mut cd = vec![];
    for mb in members {
        let body = if mb.deflate {
            let mut e = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
            e.write_all(mb.data).unwrap();
            e.finish().unwrap()
        } else {
            mb.data.to_vec()
        };
        let mut crc = flate2::Crc::new();
        crc.update(mb.data);
        let method: u16 = if mb.deflate { 8 } else { 0 };
        let off = out.len() as u32;
        let mut h = vec![];
        h.extend(b"PK\x03\x04");
        h.extend(20u16.to_le_bytes());
        h.extend(mb.flags.to_le_bytes());
        h.extend(method.to_le_bytes());
        h.extend([0, 0, 0x21, 0]);
        h.extend(crc.sum().to_le_bytes());
        h.extend((body.len() as u32).to_le_bytes());
        h.extend((mb.data.len() as u32).to_le_bytes());
        h.extend((mb.name.len() as u16).to_le_bytes());
        h.extend(0u16.to_le_bytes());
        h.extend(mb.name.as_bytes());
        out.extend(&h);
        out.extend(&body);
        cd.extend(b"PK\x01\x02");
        cd.extend([20, mb.system]);
        cd.extend(20u16.to_le_bytes());
        cd.extend(mb.flags.to_le_bytes());
        cd.extend(method.to_le_bytes());
        cd.extend([0, 0, 0x21, 0]);
        cd.extend(crc.sum().to_le_bytes());
        cd.extend((body.len() as u32).to_le_bytes());
        cd.extend((mb.data.len() as u32).to_le_bytes());
        cd.extend((mb.name.len() as u16).to_le_bytes());
        cd.extend([0, 0, 0, 0, 0, 0, 0, 0]);
        cd.extend(mb.attr.to_le_bytes());
        cd.extend(off.to_le_bytes());
        cd.extend(mb.name.as_bytes());
    }
    let start = out.len() as u32;
    out.extend(&cd);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend((members.len() as u16).to_le_bytes());
    out.extend((members.len() as u16).to_le_bytes());
    out.extend((cd.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend([0, 0]);
    out
}

fn tar_header(name: &str, size: usize, typ: u8, link: &str) -> Vec<u8> {
    let mut h = vec![0u8; 512];
    h[..name.len()].copy_from_slice(name.as_bytes());
    h[100..108].copy_from_slice(b"0000644\0");
    h[108..116].copy_from_slice(b"0000000\0");
    h[116..124].copy_from_slice(b"0000000\0");
    h[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    h[136..148].copy_from_slice(b"00000000000\0");
    h[156] = typ;
    h[157..157 + link.len()].copy_from_slice(link.as_bytes());
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

fn tar(files: &[(&str, &[u8])], link: Option<(&str, &str)>) -> Vec<u8> {
    let mut out = vec![];
    for (name, data) in files {
        out.extend(tar_header(name, data.len(), b'0', ""));
        out.extend(*data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    if let Some((name, target)) = link {
        out.extend(tar_header(name, 0, b'2', target));
    }
    out.resize(out.len() + 1024, 0);
    out.resize(out.len().div_ceil(10240) * 10240, 0);
    out
}

fn gz(d: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    e.write_all(d).unwrap();
    e.finish().unwrap()
}

fn bz(d: &[u8]) -> Vec<u8> {
    let mut e = bzip2::write::BzEncoder::new(vec![], bzip2::Compression::default());
    e.write_all(d).unwrap();
    e.finish().unwrap()
}

fn xz(d: &[u8]) -> Vec<u8> {
    let mut w = lzma_rust2::XzWriter::new(vec![], lzma_rust2::XzOptions::with_preset(6)).unwrap();
    w.write_all(d).unwrap();
    w.finish().unwrap()
}

fn write(dir: &tempfile::TempDir, name: &str, data: &[u8]) -> std::path::PathBuf {
    let p = dir.path().join(name);
    std::fs::write(&p, data).unwrap();
    p
}

fn stub(name: &str, _: &[u8]) -> String {
    format!("DOC {name}")
}

fn run(path: &Path, ext: &str, name: &str) -> (String, &'static str, String) {
    archive_text(path, ext, name, &stub, Limits::default()).unwrap()
}

#[test]
fn zip_listing_and_contents() {
    let dir = tempfile::tempdir().unwrap();
    let tool: Vec<u8> = (0..=255u8).cycle().take(2560).collect();
    let data = zip(&[
        m("src/main.py", "print('привет из архива')\n".as_bytes()),
        m("docs/readme.md", "# Проект\nОписание".as_bytes()),
        m("docs/spec.docx", b"PK..."),
        m("img/logo.png", b"\x89PNG\r\n\x1a\n\0\0"),
        m("inner.zip", b"PK\x05\x06"),
        m("bin/tool.bin", &tool),
        m("empty/", b""),
    ]);
    let p = write(&dir, "a.zip", &data);
    let (text, kind, note) = run(&p, ".zip", "проект.zip");
    assert_eq!((kind, note.as_str()), ("text", ""));
    // вывод hub_archives.archive_text на тех же записях (zipfile.writestr, ZIP_DEFLATED)
    assert_eq!(text, include_str!("testdata/archive_zip_listing.txt"));
}

#[test]
fn tar_variants_and_single_compressed() {
    let dir = tempfile::tempdir().unwrap();
    let raw = tar(
        &[("a.txt", "альфа".as_bytes()), ("dir/b.log", b"beta")],
        Some(("evil", "../../etc/passwd")),
    );
    for (name, ext, packed) in [
        ("x.tar", ".tar", raw.clone()),
        ("x.tar.gz", ".gz", gz(&raw)),
        ("x.tgz", ".tgz", gz(&raw)),
        ("x.tar.bz2", ".bz2", bz(&raw)),
        ("x.tar.xz", ".xz", xz(&raw)),
    ] {
        let p = write(&dir, name, &packed);
        let (text, kind, note) = run(&p, ext, name);
        assert_eq!(kind, "text", "{name}: {note}");
        assert!(
            text.contains("TAR-архив") && text.contains("альфа") && text.contains("beta"),
            "{name}: {text}"
        );
        assert!(
            text.contains("evil (0 Б) — ссылка или особый файл — не читается"),
            "{text}"
        );
        assert!(!text.contains("passwd"));
    }
    let p = write(&dir, "t.tgz", &gz(&raw));
    assert_eq!(
        run(&p, ".tgz", "t.tgz"),
        (
            "TAR-архив (tgz): файлов 3, папок 0, всего 14 Б после распаковки.\nОглавление:\na.txt (10 Б)\ndir/b.log (4 Б)\nevil (0 Б) — ссылка или особый файл — не читается\n\nСодержимое файлов:\n\n=== a.txt ===\nальфа\n\n=== dir/b.log ===\nbeta".to_string(),
            "text",
            String::new()
        )
    );
    let p = write(&dir, "n.gz", &gz("сжатая заметка".as_bytes()));
    let (text, _, note) = run(&p, ".gz", "notes.txt.GZ");
    assert_eq!(text, "Сжатый файл notes.txt:\n\nсжатая заметка");
    assert_eq!(note, "");
    let p = write(&dir, "b.bz2", &bz(b"\0\x01\x02binary"));
    assert_eq!(
        run(&p, ".bz2", "").0,
        "Сжатый файл файл: двоичный, текст не извлечён."
    );
}

#[test]
fn bombs_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let huge = vec![b'0'; MAX_ENTRY + 10];
    let p = write(
        &dir,
        "b.zip",
        &zip(&[m("huge.txt", &huge), m("ok.txt", "читается".as_bytes())]),
    );
    let text = run(&p, ".zip", "").0;
    assert!(
        text.contains("huge.txt (4.0 МБ) — слишком большой для чтения")
            && text.contains("читается"),
        "{text}"
    );
    let zeros = vec![0u8; 50 * 1024 * 1024];
    let p = write(&dir, "z.tar.gz", &gz(&tar(&[("zeros.bin", &zeros)], None)));
    let lim = Limits {
        scan: 2 * 1024 * 1024,
        ..Limits::default()
    };
    let t0 = Instant::now();
    let (text, _, note) = archive_text(&p, ".gz", "", &stub, lim).unwrap();
    assert!(t0.elapsed().as_secs() < 20);
    assert_eq!(note, "архив после распаковки больше 2 МБ");
    assert!(text.contains("zeros.bin (50.0 МБ) — слишком большой для чтения"));
}

use std::time::Instant;

#[test]
fn encrypted_broken_links_and_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let mut enc = m("secret.txt", b"x");
    enc.flags = 1;
    enc.deflate = false;
    let p = write(&dir, "s.zip", &zip(&[enc]));
    assert!(run(&p, ".zip", "")
        .0
        .contains("secret.txt (1 Б) — зашифрован"));
    let p = write(&dir, "broken.zip", b"PK\x03\x04garbage");
    assert_eq!(
        run(&p, ".zip", ""),
        (
            String::new(),
            "binary",
            "архив не читается: нет оглавления ZIP".into()
        )
    );
    let mut link = m("linked", b"PRIVATE-SYMLINK-TARGET");
    link.system = 3;
    link.attr = (0o120777) << 16;
    let utf16: Vec<u8> = [0xff, 0xfe]
        .into_iter()
        .chain(
            "Привет UTF-8 Local probe"
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        )
        .collect();
    let data = zip(&[
        link,
        m("real.modeldata", &utf16),
        m("bits.bin", b"\0INSIDE-BINARY\0"),
    ]);
    let p = write(&dir, "safe.zip", &data);
    let text = run(&p, ".zip", "").0;
    assert!(text.contains("ссылка") && !text.contains("PRIVATE-SYMLINK-TARGET"));
    assert!(
        text.contains("Привет UTF-8 Local probe")
            && text.contains("INSIDE-BINARY")
            && text.contains("hex")
    );
    let lim = Limits {
        out: 5,
        ..Limits::default()
    };
    let (text, _, note) = archive_text(&p, ".zip", "", &stub, lim).unwrap();
    assert!(
        note.contains("предел") && !text.contains("Привет UTF-8 Local probe"),
        "{note}"
    );
    let four: Vec<String> = (0..4).map(|i| i.to_string()).collect();
    let p = write(
        &dir,
        "c.zip",
        &zip(&four.iter().map(|n| m(n, b"text")).collect::<Vec<_>>()),
    );
    let lim = Limits {
        entries: 3,
        ..Limits::default()
    };
    let (_, kind, note) = archive_text(&p, ".zip", "", &stub, lim).unwrap();
    assert_eq!(
        (kind, note.as_str()),
        (
            "binary",
            "архив не читается: оглавление ZIP превышает предел разбора"
        )
    );
    // повреждённые данные: CRC
    let mut bad = zip(&[m("a.txt", b"hello world hello world")]);
    let at = bad.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    bad[at + 16] ^= 0xff;
    let p = write(&dir, "crc.zip", &bad);
    assert_eq!(
        run(&p, ".zip", "").2,
        "архив не читается: Bad CRC-32 for file 'a.txt'"
    );
}

#[test]
fn broken_gzip_and_tar() {
    let dir = tempfile::tempdir().unwrap();
    let p = write(&dir, "x.gz", b"abcdef");
    assert_eq!(
        run(&p, ".gz", "x.gz").2,
        "архив не читается: Not a gzipped file (b'ab')"
    );
    let full = gz(b"some text that is long enough");
    let p = write(&dir, "t.gz", &full[..full.len() - 6]);
    assert_eq!(
        run(&p, ".gz", "t.gz").2,
        "архив не читается: Compressed file ended before the end-of-stream marker was reached"
    );
    let p = write(&dir, "bad.tar", &[1u8; 600]);
    let (text, kind, note) = run(&p, ".tar", "");
    assert_eq!(
        (kind, note.as_str()),
        ("text", "архив повреждён: invalid header")
    );
    assert!(text.starts_with("TAR-архив: файлов 0"));
}

#[test]
fn documents() {
    let dir = tempfile::tempdir().unwrap();
    let odt = zip(&[m("content.xml", "<office:document-content><office:body><office:text><text:h>Заголовок</text:h><text:p>Абзац ODT</text:p><table:table-row><table:table-cell>A</table:table-cell><table:table-cell>B</table:table-cell></table:table-row></office:text></office:body></office:document-content>".as_bytes())]);
    let p = write(&dir, "d.odt", &odt);
    assert_eq!(
        doc_text(&p, ".odt").unwrap().0,
        "Заголовок\n\nАбзац ODT\n\n A\n B"
    );
    let epub = zip(&[
        m("OEBPS/ch2.xhtml", b"<p>second</p>"),
        m("OEBPS/ch1.xhtml", "<!DOCTYPE html><html><body><h1>Глава 1</h1><p>Текст книги &amp; ещё</p><script>x()</script><STYLE>s{}</style ></body></html>".as_bytes()),
    ]);
    let p = write(&dir, "b.epub", &epub);
    let t = doc_text(&p, ".epub").unwrap().0;
    assert_eq!(t, "Глава 1\n\nТекст книги & ещё\n s{}\n\nsecond", "{t:?}");
    let p = write(&dir, "n.odt", &zip(&[m("x.xml", b"")]));
    assert_eq!(
        doc_text(&p, ".odt").unwrap_err().message(),
        "\"There is no item named 'content.xml' in the archive\""
    );
    let rtf = r"{\rtf1\ansi{\fonttbl{\f0 Arial;}}\f0 \u1055?\u1088?\u1080?\u1074?\u1077?\u1090? RTF\par second \'cf\'f0\'98}";
    let p = write(&dir, "a.rtf", rtf.as_bytes());
    assert_eq!(
        doc_text(&p, ".rtf").unwrap().0,
        "Привет RTF\nsecond Пр\u{fffd}"
    );
}

#[test]
fn html_and_helpers_match_python() {
    assert_eq!(
        html_text("a<br/>b<pre>c</pre> <x\ny>  d\t\te&nbsp;&lt;&amp;lt;"),
        "a\nb\nc\n d e <&lt;"
    );
    assert_eq!(
        html_text("<p class='x'>one</p>\n\n\n<div>two</div>"),
        "one\n\ntwo"
    );
    assert_eq!(html_text("<preview>keep</preview><script src=1>"), "keep");
    assert_eq!(html_text("a<scriptx>b</scriptx>c"), "abc");
    assert_eq!(kb(1023), "1023 Б");
    assert_eq!(kb(1536), "2 КБ");
    assert_eq!(kb(2560), "2 КБ");
    assert_eq!(kb(3 * 1024 * 1024 / 2), "1.5 МБ");
    assert_eq!(py_repr("a'b"), "\"a'b\"");
    assert_eq!(py_repr("a\nb\u{7}"), "'a\\nb\\x07'");
    assert_eq!(py_bytes_repr(b"\x1f\x8b"), "b'\\x1f\\x8b'");
    assert_eq!(utf8_escape(b"a\xe2\x82b"), "a\u{fffd}\u{fffd}b");
    assert_eq!(py_int(" 1_000 "), Some(1000));
    assert_eq!(py_int_base("0o17", 8), Some(15));
    assert_eq!(splitext_lower("dir/.pdf"), "");
    assert_eq!(splitext_lower("dir/A.PDF"), ".pdf");
    assert_eq!(strip_compress_suffix("notes.txt.Gz"), "notes.txt");
    assert!(!py_isprintable('\u{200b}') && py_isprintable('я') && py_isprintable(' '));
}

#[test]
fn reader_limits_and_unprintable_names() {
    let inner = stub;
    let mut r = Reader::new(
        &inner,
        Limits {
            entries: 2,
            ..Limits::default()
        },
    );
    for name in ["a\u{1}b.txt", "c.txt", "d.txt"] {
        r.entry(name, 3, &mut |_| Ok(Some(b"abc".to_vec())), false, "")
            .unwrap();
    }
    let (text, note) = r.result("ZIP-архив");
    assert!(
        text.contains("a\u{fffd}b.txt (3 Б)") && text.contains("… и ещё 1"),
        "{text}"
    );
    assert_eq!(note, "");
}
