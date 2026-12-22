//! Ожидания таблиц сняты с Python 3.12: pathlib, fnmatch, datetime и сам tools_system.py.

use std::fs;

use super::pypath::{fnmatch, PyPath};
use super::*;
use crate::Arg;

fn call(id: &str, args: Value) -> Res {
    crate::execute(id, &args.as_object().unwrap().iter().map(|(k, v)| (k.clone(), Arg::J(v.clone()))).collect())
}

#[cfg(windows)]
#[test]
fn paths_like_pathlib() {
    let cases = [
        ("C:/Users//x/./", "C:\\Users\\x", ""),
        ("C:\\", "C:\\", ""),
        ("C:", "C:", ""),
        ("C:a.mp4", "C:a.mp4", ".mp4"),
        ("C:.mp4", "C:.mp4", ""),
        (".", ".", ""),
        ("./a/", "a", ""),
        ("a/../b", "a\\..\\b", ""),
        ("..", "..", ""),
        ("\\\\srv\\share", "\\\\srv\\share\\", ""),
        ("\\\\srv\\share\\d\\f.txt", "\\\\srv\\share\\d\\f.txt", ".txt"),
        ("\\\\srv", "\\\\srv", ""),
        ("\\\\?\\UNC\\srv\\sh\\x", "\\\\?\\UNC\\srv\\sh\\x", ""),
        ("\\\\?\\C:\\x\\y", "\\\\?\\C:\\x\\y", ""),
        ("\\\\.\\dev", "\\\\.\\dev", ""),
        ("/x/y", "\\x\\y", ""),
        ("///x", "\\\\\\x", ""),
        ("a.tar.gz", "a.tar.gz", ".gz"),
        ("a.", "a.", ""),
        (".bashrc", ".bashrc", ""),
        ("a.b/", "a.b", ".b"),
        ("./c:x", ".\\c:x", ""),
        ("видео.MKV", "видео.MKV", ".MKV"),
        ("a:b.mp4", "a:b.mp4", ".mp4"),
        ("é:x", "é:x", ""),
    ];
    for (src, text, suffix) in cases {
        let p = PyPath::parse(src);
        assert_eq!((p.to_string().as_str(), p.suffix()), (text, suffix), "{src}");
    }
    let env = |k: &str| match k {
        "USERPROFILE" => Some(r"C:\Users\ann".to_string()),
        "USERNAME" => Some("ann".to_string()),
        _ => None,
    };
    let home = |p: &str| PyPath::parse(p).expanduser(env).map(|p| p.to_string());
    assert_eq!(home("~").unwrap(), r"C:\Users\ann");
    assert_eq!(home("~/a/b").unwrap(), r"C:\Users\ann\a\b");
    assert_eq!(home("~bob/a").unwrap(), r"C:\Users\bob\a");
    assert_eq!(home("x/~").unwrap(), r"x\~");
    assert_eq!(PyPath::parse("~").expanduser(|_| None).unwrap_err(), "Не удалось определить домашнюю папку");
}

#[cfg(windows)]
#[test]
fn masks_like_fnmatch() {
    let names = ["отчёт1.txt", "a.JPG", "Zed.7z", "[x].b.c", "-b", "x[", "d2.log", "ab"];
    let cases: [(&str, &[usize]); 20] = [
        ("*", &[0, 1, 2, 3, 4, 5, 6, 7]),
        ("*.JPG", &[1]),
        ("[!о]*", &[1, 2, 3, 4, 5, 6, 7]),
        ("отчёт?.*", &[0]),
        ("[a-z]*", &[1, 2, 5, 6, 7]),
        ("[]x]*", &[5]),
        ("[z-a]*", &[]),
        ("[!z-a]*", &[0, 1, 2, 3, 4, 5, 6, 7]),
        ("*[0-2].*", &[0, 6]),
        ("[", &[]),
        ("x[", &[5]),
        ("[a-c-z]*", &[1, 2, 4, 7]),
        ("[--z]*", &[1, 2, 3, 4, 5, 6, 7]),
        ("[D-]*", &[4, 6]),
        ("a/b", &[]),
        ("*.*.*", &[3]),
        ("", &[]),
        ("[!]]*", &[0, 1, 2, 3, 4, 5, 6, 7]),
        ("[a-]b", &[4, 7]),
        ("**a**", &[1, 7]),
    ];
    for (mask, want) in cases {
        let got: Vec<usize> = (0..names.len()).filter(|&i| fnmatch(names[i], mask)).collect();
        assert_eq!(got, want, "{mask}");
    }
}

#[test]
fn times_and_sizes_like_python() {
    let times = [
        (0.0, Some("1970-01-01T00:00:00Z")),
        (1.5, Some("1970-01-01T00:00:01.500000Z")),
        (1234567890.123456, Some("2009-02-13T23:31:30.123456Z")),
        (-1000.25, Some("1969-12-31T23:43:19.750000Z")),
        (-1e-07, Some("1970-01-01T00:00:00Z")),
        (1000000000.9999996, Some("2001-09-09T01:46:41Z")),
        (2.0000005, Some("1970-01-01T00:00:02.000001Z")),
        (2.0000015, Some("1970-01-01T00:00:02.000002Z")),
        (253402300800.0, None),
    ];
    for (t, want) in times {
        assert_eq!(timestamp(t).as_deref(), want, "{t}");
    }
    let sizes = [
        (0, "0 Б"),
        (1023, "1023 Б"),
        (1024, "1.00 КБ"),
        (1536, "1.50 КБ"),
        (1048575, "1024.00 КБ"),
        (1048576, "1.00 МБ"),
        (5368709120, "5.00 ГБ"),
        (3377699720527872, "3072.00 ТБ"),
    ];
    for (n, want) in sizes {
        assert_eq!(human_size(n), want);
    }
}

/// Папка с двумя одинаковыми файлами в разных подпапках, пустым файлом и вложенностью.
fn tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let files = [
        ("пять.txt", &b"12345"[..], 100),
        ("a/1.JPG", b"same data", 200),
        ("b/c/2.jpg", b"same data", 300),
        ("b/пусто", b"", 400),
        ("b/other", b"DIFFERENT", 500),
    ];
    for (name, data, time) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        let f = fs::File::options().write(true).open(&path).unwrap();
        f.set_modified(UNIX_EPOCH + Duration::from_secs(time)).unwrap();
    }
    dir
}

#[test]
fn every_subfolder_is_walked() {
    let dir = tree();
    let root = dir.path().to_string_lossy().into_owned();
    let r = call("system.folder_sizes", json!({"path": root})).unwrap();
    assert_eq!(r.text, format!("В обойденной части «{root}»: файлов 5, общий размер 32 Б."));
    let want = json!([["b", 3, 18, "18 Б"], ["a", 1, 9, "9 Б"], [".", 1, 5, "5 Б"]]);
    assert_eq!(json!(r.table.unwrap().1), want);
    let want = json!({"path": root, "total_size": 32, "total_files": 5, "folders": [
        {"name": "b", "size": 18, "files": 3}, {"name": "a", "size": 9, "files": 1}, {"name": ".", "size": 5, "files": 1}],
        "visited": 8, "skipped": 0, "truncated": false, "reason": ""});
    assert_eq!(r.data, want);

    let r = call("system.largest_files", json!({"path": root, "limit": 2})).unwrap();
    assert!(r.text.ends_with(":\n9 Б — a/1.JPG\n9 Б — b/c/2.jpg"), "{}", r.text);
    assert_eq!((&r.data["matched"], &r.data["files"][0]["modified"]), (&json!(5), &json!("1970-01-01T00:03:20Z")));
}

#[test]
fn duplicates_are_found_by_content() {
    let dir = tree();
    let root = dir.path().to_string_lossy().into_owned();
    let r = call("system.duplicates", json!({"path": root})).unwrap();
    assert_eq!(r.text, "Найдено групп дубликатов: 1. Повторные копии занимают 9 Б.");
    let group = &r.data["groups"][0];
    assert_eq!((&group["size"], &group["count"], &r.data["hashed_files"]), (&json!(9), &json!(2), &json!(3)));
    let paths: Vec<&str> = group["paths"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(paths[0].starts_with(&root) && paths[0].ends_with("2.jpg") && paths[1].ends_with("1.JPG"), "{paths:?}");
}

#[test]
fn hash_is_refused_for_a_changed_file_and_stops_in_time() {
    let dir = tree();
    let (files, _) = walk(dir.path(), 100, Instant::now() + Duration::from_secs(5));
    let row = files.iter().find(|f| f.name == "пять.txt").unwrap();
    let later = Instant::now() + Duration::from_secs(5);
    assert!(matches!(hash_file(row, later), Ok(Some(_))));
    assert!(hash_file(row, Instant::now()).is_err());
    fs::write(&row.path, b"123456").unwrap();
    assert!(matches!(hash_file(row, later), Ok(None)));
}

#[test]
fn files_are_found_by_mask_age_and_size() {
    let dir = tree();
    let root = dir.path().to_string_lossy().into_owned();
    let names = |extra: Value| -> Vec<String> {
        let mut args = json!({"path": root});
        args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let r = call("system.find_files", args).unwrap();
        r.table.unwrap().1.iter().map(|x| x[0].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(names(json!({"min_mb": 0.000008})), ["b/other", "b/c/2.jpg", "a/1.JPG"]);
    assert_eq!(names(json!({"mask": "?.jp*", "limit": 1})), ["b/c/2.jpg"]);
    assert!(names(json!({"days": 36500 / 2})).is_empty());
    fs::write(dir.path().join("новый"), "1").unwrap();
    assert_eq!(names(json!({"days": 1})), ["новый"]);
    let r = call("system.find_files", json!({"path": root, "limit": 2})).unwrap();
    assert_eq!(r.text, "По условиям найдено файлов: 6. Показано: 2. Список обрезан по установленному пределу.");
    let r = call("system.find_files", json!({"path": root, "max_files": 1, "mask": "нет"})).unwrap();
    assert_eq!(
        r.text,
        "По условиям найдено файлов: 0. Показано: 0.\nПроверка остановлена: достигнут предел числа обойдённых элементов."
    );
}

#[test]
fn walk_stops_in_time() {
    let dir = tree();
    let (files, meta) = walk(dir.path(), 100, Instant::now());
    assert!(files.is_empty() && meta.note() == "\nПроверка остановлена: истекло отведённое время.");
}

#[cfg(windows)]
#[test]
fn junction_is_not_followed() {
    let dir = tree();
    let link = dir.path().join("ссылка");
    let done = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([&link, &dir.path().join("b")])
        .output()
        .unwrap();
    assert!(done.status.success());
    let (files, meta) = walk(dir.path(), 100, Instant::now() + Duration::from_secs(5));
    assert_eq!((files.len(), meta.skipped), (5, 1));
    let err = call("system.folder_sizes", json!({"path": link.to_string_lossy()})).unwrap_err();
    assert_eq!(err, "Начальная папка не должна быть символической ссылкой или точкой соединения");
    fs::remove_dir(link).unwrap(); // удаляется сама точка соединения, а не папка за ней
    assert!(dir.path().join("b/c/2.jpg").is_file());
}

#[test]
fn process_lists_are_parsed() {
    let text = "\"System Idle Process\",\"0\",\"Services\",\"0\",\"8 K\"\r\n\"a \"\"b\"\", c.exe\",\"12\",\"Console\",\"1\",\"1\u{a0}234 КБ\"\r\n\
                \"ИНФО\"\r\n\"x\",\"PID\",\"\",\"\",\"\"\r\n\"коротко\",\"7\"\r\n";
    let r = processes_out(parse_tasklist(text));
    assert_eq!(r.text, "Процессов показано: 3. Аргументы командной строки не запрашивались.");
    let want = json!([["System Idle Process", 0, "—", "8 K"], ["коротко", 7, "—", "—"], ["a \"b\", c.exe", 12, "—", "1\u{a0}234 КБ"]]);
    assert_eq!(json!(r.table.unwrap().1), want);
    assert_eq!(r.data["processes"][0], json!({"name": "System Idle Process", "pid": 0, "ppid": null, "memory": "8 K"}));

    let r = processes_out(parse_ps("  10   1 my prog\n1 0 init\nмусор\n"));
    assert_eq!(json!(r.table.unwrap().1), json!([["init", 1, 0, "—"], ["my prog", 10, 1, "—"]]));
    let many = processes_out((0..2001).map(|i| json!({"name": "p", "pid": i, "ppid": null, "memory": null})).collect());
    assert!(many.text.starts_with("Процессов показано: 2000 из большего списка."));
}

#[test]
fn own_process_is_listed() {
    let me = std::process::id();
    match call("system.processes", json!({})) {
        Ok(r) => assert!(r.data["processes"].as_array().unwrap().iter().any(|p| p["pid"] == me)),
        // на загруженном ПК сам tasklist бывает дольше предела: тогда верен именно этот ответ
        Err(e) => assert_eq!(e, "Получение списка процессов заняло больше 15 секунд"),
    }
}

#[test]
fn overview_text_and_data() {
    let m = Machine {
        os: "Windows".into(),
        release: "11".into(),
        version: "10.0.26100".into(),
        machine: "AMD64".into(),
        hostname: "пк\u{1}".into(),
        processor: " CPU ".into(),
        cpus: 12,
        uptime: Some(97260.5),
        disks: vec![json!({"mount": "C:\\", "total": 1u64 << 40, "used": 0, "free": 512})],
    };
    let r = overview_out(&m, Some((32 << 30, 3 << 29)));
    assert_eq!(
        r.text,
        "ОС: Windows 11\nПроцессор: CPU\nЛогических процессоров: 12\nПамять: 32.00 ГБ всего, 1.50 ГБ доступно.\n\
         Время работы: 27.0 часов.\nДисков показано: 1."
    );
    let want = json!([["ОС", "Windows 11"], ["Компьютер", "пк?"], ["Архитектура", "AMD64"], ["Процессор", "CPU"],
        ["Логических процессоров", 12], ["Память", "32.00 ГБ всего, 1.50 ГБ доступно"],
        ["Время работы", "1 дн. 3 ч 1 мин."], ["Диск C:\\", "1.00 ТБ всего, 512 Б свободно"]]);
    assert_eq!(json!(r.table.unwrap().1), want);
    let r = overview_out(&Machine::default(), None);
    assert!(r.text.contains("Процессор: Не удалось определить\nЛогических процессоров: неизвестно\nДисков"));
    assert_eq!(r.data["memory"], json!({"total": null, "available": null}));
}

#[test]
fn overview_of_this_machine_is_filled() {
    let r = call("system.overview", json!({})).unwrap();
    assert!(["os", "release", "version", "machine", "hostname"].iter().all(|k| r.data[k] != ""), "{}", r.text);
    assert!(r.data["cpu_count"].as_u64() > Some(0) && r.data["memory"]["total"].as_u64() > Some(1 << 28));
    assert!(!r.data["disks"].as_array().unwrap().is_empty());
}

#[test]
fn releases_and_unix_reports() {
    assert_eq!(windows_release((10, 0, 19045), false), "10");
    assert_eq!(windows_release((10, 0, 22000), false), "11");
    assert_eq!(windows_release((10, 0, 20348), true), "2022Server");
    let mounts = "/dev/sda1 / ext4 rw 0 0\nproc /proc proc rw 0 0\n/dev/sdb1 /mnt/a\\040b ntfs3 rw 0 0\n";
    assert_eq!(parse_mounts(mounts), ["/", "/mnt/a b"]);
    let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 1000 400 500 45% /\n";
    assert_eq!(parse_df(df), Some((1_024_000, 409_600, 512_000)));
}
