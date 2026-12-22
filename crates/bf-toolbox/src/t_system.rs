//! Раздел «Система» (hub_toolbox/tools_system.py): сведения о машине и метаданные файлов. Содержимое читается только
//! для blake2b в system.duplicates.

pub(crate) mod pypath;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blake2::{digest::consts::U32, Blake2b, Digest};
use serde_json::{json, Map, Value};

use self::pypath::PyPath;
use crate::{catalog, proc, py, Out, Res, A};

const MAX_RESULTS: usize = 2000;
const MAX_HASHED: usize = 2000;
const MAX_GROUPS: usize = 200;
const READ_CHUNK: usize = 1024 * 1024;

pub fn run(id: &str, a: &A) -> Option<Res> {
    Some(match id {
        "system.overview" => Ok(overview()),
        "system.folder_sizes" => folder_sizes(a),
        "system.largest_files" => largest_files(a),
        "system.duplicates" => duplicates(a),
        "system.find_files" => find_files(a),
        "system.processes" => processes(),
        _ => return None,
    })
}

// ---- обход папки ---------------------------------------------------------------------------------------------

/// `_clean_text`: управляющие знаки и непарные суррогаты — «?».
fn clean(s: &str) -> String {
    s.chars().map(|c| if (c as u32) < 32 || c as u32 == 127 { '?' } else { c }).collect()
}

/// Имя файла текстом; непарный суррогат Windows — сразу «?».
fn os_text(s: &OsStr) -> String {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        char::decode_utf16(s.encode_wide()).map(|c| c.unwrap_or('?')).collect()
    }
    #[cfg(not(windows))]
    s.to_string_lossy().into_owned()
}

/// Ссылка или точка повторного разбора (`_link_stat`): точки соединения, заглушки облачных папок.
fn is_link(m: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0 || m.file_type().is_symlink()
    }
    #[cfg(not(windows))]
    m.file_type().is_symlink()
}

/// Устройство и номер файла. В Windows перечисление папки их не сообщает: там повторный заход в ту же папку
/// возможен только через точку повторного разбора, а они не открываются.
fn file_id(m: &Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

/// `st_mtime`: секунды с начала 1970 года числом с плавающей точкой, как их считает Python.
fn mtime(m: &Metadata) -> f64 {
    let (sec, nano) = match m.modified().unwrap_or(UNIX_EPOCH).duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let n = d.subsec_nanos();
            (-(d.as_secs() as i64) - i64::from(n > 0), if n > 0 { 1_000_000_000 - n } else { 0 })
        }
    };
    sec as f64 + 1e-9 * f64::from(nano)
}

/// `_root`: проверенная начальная папка и её путь для ответа.
fn root(a: &A) -> Result<(PathBuf, String), String> {
    let path = PyPath::parse(a.str("path")).expanduser(|k| std::env::var(k).ok())?.to_string();
    let shown = clean(&path);
    let path = PathBuf::from(path);
    let info = path.symlink_metadata().map_err(|_| format!("Папка недоступна: {shown}"))?;
    if is_link(&info) {
        return Err("Начальная папка не должна быть символической ссылкой или точкой соединения".into());
    }
    if !info.is_dir() {
        return Err("Укажите существующую папку, а не файл".into());
    }
    Ok((path, shown))
}

struct Row {
    path: PathBuf,
    shown: String,
    relative: String,
    name: String,
    size: u64,
    mtime: f64,
    id: Option<(u64, u64)>,
}

#[derive(Default)]
struct Meta {
    visited: i64,
    skipped: u64,
    reason: &'static str,
    hash_truncated: bool,
}

impl Meta {
    /// Поля обхода дописываются в `data` ответа (`**meta`).
    fn put(&self, mut data: Value) -> Value {
        data["visited"] = self.visited.into();
        data["skipped"] = self.skipped.into();
        data["truncated"] = (!self.reason.is_empty()).into();
        data["reason"] = self.reason.into();
        if self.hash_truncated {
            data["hash_truncated"] = true.into();
        }
        data
    }

    /// `_note` с переводом строки перед ним или ничего.
    fn note(&self) -> String {
        let mut parts = vec![];
        if !self.reason.is_empty() {
            parts.push(format!("Проверка остановлена: {}", self.reason));
        }
        if self.skipped > 0 {
            parts.push(format!("Пропущено ссылок, специальных или недоступных элементов: {}", self.skipped));
        }
        if self.hash_truncated {
            parts.push("Хеширование остановлено досрочно; результат относится только к проверенной части".into());
        }
        if parts.is_empty() {
            return String::new();
        }
        format!("\n{}.", parts.join(". "))
    }
}

/// `_walk`: только перечисление папок и метаданные; ссылки не открываются.
fn walk(root: &Path, max_files: i64, deadline: Instant) -> (Vec<Row>, Meta) {
    let mut files = vec![];
    let mut meta = Meta::default();
    let mut seen: Vec<(u64, u64)> = root.symlink_metadata().ok().and_then(|m| file_id(&m)).into_iter().collect();
    // Path("." ) в Python не остаётся в пути к файлу
    let start = os_text(root.as_os_str());
    let mut stack = vec![(root.to_path_buf(), if start == "." { String::new() } else { start }, String::new())];
    while let Some((folder, shown, prefix)) = stack.pop().filter(|_| meta.reason.is_empty()) {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            meta.skipped += 1;
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                meta.skipped += 1;
                break;
            };
            if Instant::now() >= deadline {
                meta.reason = "истекло отведённое время";
                break;
            }
            if meta.visited >= max_files {
                meta.reason = "достигнут предел числа обойдённых элементов";
                break;
            }
            meta.visited += 1;
            let Some(info) = entry.metadata().ok().filter(|m| !is_link(m)) else {
                meta.skipped += 1;
                continue;
            };
            let name = os_text(&entry.file_name());
            let relative = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            let sep = if shown.is_empty() || shown.ends_with(['\\', '/', ':']) { "" } else { std::path::MAIN_SEPARATOR_STR };
            let shown = format!("{shown}{sep}{name}");
            let id = file_id(&info);
            if info.is_dir() {
                if id.is_some_and(|k| seen.contains(&k)) {
                    meta.skipped += 1;
                    continue;
                }
                seen.extend(id);
                stack.push((entry.path(), shown, relative));
            } else if info.is_file() {
                files.push(Row {
                    path: entry.path(),
                    shown: clean(&shown),
                    relative,
                    name,
                    size: info.len(),
                    mtime: mtime(&info),
                    id,
                });
            } else {
                meta.skipped += 1;
            }
        }
    }
    (files, meta)
}

fn seconds(a: &A) -> Duration {
    Duration::from_secs_f64(a.float("seconds").unwrap_or(10.0))
}

fn walked(a: &A) -> Result<(String, Vec<Row>, Meta), String> {
    let (path, shown) = root(a)?;
    let (files, meta) = walk(&path, a.int("max_files").unwrap_or(50_000), Instant::now() + seconds(a));
    Ok((shown, files, meta))
}

fn human_size(size: u64) -> String {
    if size < 1024 {
        return format!("{size} Б");
    }
    let mut value = size as f64;
    for unit in ["Б", "КБ", "МБ", "ГБ"] {
        if value < 1024.0 {
            return format!("{value:.2} {unit}");
        }
        value /= 1024.0;
    }
    format!("{value:.2} ТБ")
}

/// `_timestamp`: время UTC с микросекундами; округление — к чётному, как в datetime.
fn timestamp(value: f64) -> Option<String> {
    let mut sec = value.trunc();
    let mut us = ((value - sec) * 1e6).round_ties_even();
    if us >= 1e6 {
        sec += 1.0;
        us -= 1e6;
    } else if us < 0.0 {
        sec -= 1.0;
        us += 1e6;
    }
    let t = chrono::DateTime::from_timestamp(sec as i64, 0)?;
    if !(1..=9999).contains(&chrono::Datelike::year(&t)) {
        return None;
    }
    let tail = if us > 0.0 { format!(".{:06}", us as u32) } else { String::new() };
    Some(format!("{}{tail}Z", t.format("%Y-%m-%dT%H:%M:%S")))
}

/// Строка файла в `data`.
fn file_json(r: &Row) -> Value {
    json!({"path": r.shown, "relative": clean(&r.relative), "size": r.size, "modified": timestamp(r.mtime)})
}

fn or_dash(v: &Value) -> Value {
    if v.is_null() {
        "—".into()
    } else {
        v.clone()
    }
}

// ---- инструменты ---------------------------------------------------------------------------------------------

fn folder_sizes(a: &A) -> Res {
    let (shown, files, meta) = walked(a)?;
    let mut folders: HashMap<&str, (u64, u64)> = HashMap::new();
    for f in &files {
        let row = folders.entry(f.relative.split_once('/').map_or(".", |x| x.0)).or_default();
        row.0 += f.size;
        row.1 += 1;
    }
    let total: u64 = files.iter().map(|f| f.size).sum();
    let mut ordered: Vec<_> = folders.into_iter().collect();
    ordered.sort_by(|x, y| y.1 .0.cmp(&x.1 .0).then(x.0.cmp(y.0)));
    let text = format!(
        "В обойденной части «{shown}»: файлов {}, общий размер {}.{}",
        files.len(),
        human_size(total),
        meta.note()
    );
    let rows = ordered.iter().map(|(n, (s, c))| vec![json!(clean(n)), json!(c), json!(s), json!(human_size(*s))]).collect();
    let list: Vec<Value> = ordered.iter().map(|(n, (s, c))| json!({"name": clean(n), "size": s, "files": c})).collect();
    Ok(Out::text(text)
        .table(&["Папка", "Файлов", "Размер, Б", "Размер"], rows)
        .data(meta.put(json!({"path": shown, "total_size": total, "total_files": files.len(), "folders": list}))))
}

fn largest_files(a: &A) -> Res {
    let (shown, mut files, meta) = walked(a)?;
    let matched = files.len();
    files.sort_by(|x, y| y.size.cmp(&x.size).then_with(|| x.relative.cmp(&y.relative)));
    files.truncate(a.int("limit").unwrap_or(20) as usize);
    let list: Vec<Value> = files.iter().map(file_json).collect();
    let lines: Vec<String> = files.iter().map(|f| format!("{} — {}", human_size(f.size), clean(&f.relative))).collect();
    let text = format!(
        "Самые большие файлы в обойденной части «{shown}»:\n{}{}",
        if lines.is_empty() { "Файлы не найдены".into() } else { lines.join("\n") },
        meta.note()
    );
    let rows = files
        .iter()
        .zip(&list)
        .map(|(f, v)| vec![v["relative"].clone(), json!(f.size), json!(human_size(f.size)), or_dash(&v["modified"])])
        .collect();
    Ok(Out::text(text)
        .table(&["Файл", "Размер, Б", "Размер", "Изменён UTC"], rows)
        .data(meta.put(json!({"path": shown, "files": list, "matched": matched}))))
}

/// Срок или число файлов вышли: хеширование прекращается.
struct Stop;

/// `_hash_file`: None — файл недоступен или успел измениться после обхода.
fn hash_file(row: &Row, deadline: Instant) -> Result<Option<[u8; 32]>, Stop> {
    use std::io::Read;
    let open = || -> std::io::Result<Option<std::fs::File>> {
        if is_link(&row.path.symlink_metadata()?) {
            return Ok(None);
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0020_0000); // ссылку не проходить
        let file = options.open(&row.path)?;
        let info = file.metadata()?;
        let same = info.is_file() && !is_link(&info) && info.len() == row.size && file_id(&info) == row.id;
        Ok(same.then_some(file))
    };
    let Ok(Some(mut file)) = open() else { return Ok(None) };
    let mut digest = Blake2b::<U32>::new();
    let mut chunk = vec![0; READ_CHUNK.min(row.size as usize + 1)];
    loop {
        if Instant::now() >= deadline {
            return Err(Stop);
        }
        match file.read(&mut chunk) {
            Ok(0) => return Ok(Some(digest.finalize().into())),
            Ok(n) => digest.update(&chunk[..n]),
            Err(_) => return Ok(None),
        }
    }
}

fn duplicates(a: &A) -> Res {
    let (path, shown) = root(a)?;
    let started = Instant::now();
    let deadline = started + seconds(a);
    // половина времени остаётся на чтение только тех файлов, у которых совпал размер
    let (files, mut meta) = walk(&path, a.int("max_files").unwrap_or(50_000), started + seconds(a) / 2);
    let mut by_size: indexmap::IndexMap<u64, Vec<&Row>> = Default::default();
    for f in &files {
        by_size.entry(f.size).or_default().push(f);
    }
    let mut candidates: Vec<_> = by_size.into_values().filter(|v| v.len() > 1).collect();
    candidates.sort_by_key(|v| std::cmp::Reverse(v[0].size));
    let mut groups: Vec<(u64, Vec<&str>)> = vec![];
    let mut hashed = 0;
    'all: for rows in candidates {
        let mut by_hash: indexmap::IndexMap<[u8; 32], Vec<&str>> = Default::default();
        for row in &rows {
            if hashed >= MAX_HASHED || Instant::now() >= deadline {
                meta.hash_truncated = true;
                break 'all;
            }
            let Ok(digest) = hash_file(row, deadline) else {
                meta.hash_truncated = true;
                break 'all;
            };
            hashed += 1;
            if let Some(d) = digest {
                by_hash.entry(d).or_default().push(&row.shown);
            }
        }
        groups.extend(by_hash.into_values().filter(|p| p.len() > 1).map(|p| (rows[0].size, p)));
    }
    let extra = |g: &(u64, Vec<&str>)| g.0 * (g.1.len() as u64 - 1);
    groups.sort_by_key(|g| std::cmp::Reverse(extra(g)));
    groups.truncate(MAX_GROUPS);
    let wasted: u64 = groups.iter().map(extra).sum();
    let text = if !groups.is_empty() {
        format!("Найдено групп дубликатов: {}. Повторные копии занимают {}.", groups.len(), human_size(wasted))
    } else if !meta.reason.is_empty() || meta.hash_truncated {
        "В проверенной части дубликаты не найдены; проверка завершена не полностью.".into()
    } else {
        "Дубликаты среди обычных файлов не найдены.".into()
    };
    let rows = groups.iter().map(|(s, p)| vec![json!(s), json!(p.len()), json!(p.join("\n"))]).collect();
    let list: Vec<Value> = groups.iter().map(|(s, p)| json!({"size": s, "count": p.len(), "paths": p})).collect();
    Ok(Out::text(text + &meta.note())
        .table(&["Размер, Б", "Копий", "Пути"], rows)
        .data(meta.put(json!({"path": shown, "groups": list, "wasted_size": wasted, "hashed_files": hashed}))))
}

fn find_files(a: &A) -> Res {
    let (path, shown) = root(a)?;
    let mask = a.str("mask");
    if mask.is_empty() {
        return Err("Маска не должна быть пустой".into());
    }
    let (mut files, meta) = walk(&path, a.int("max_files").unwrap_or(50_000), Instant::now() + seconds(a));
    let days = a.int("days").unwrap_or(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
    let cutoff = now - (days * 86400) as f64;
    let min_mb = a.float("min_mb").unwrap_or(0.0);
    files.retain(|f| {
        pypath::fnmatch(&f.name, mask)
            && (days == 0 || f.mtime > cutoff)
            && (min_mb == 0.0 || f.size as f64 > min_mb * 1024.0 * 1024.0)
    });
    files.sort_by(|x, y| y.mtime.total_cmp(&x.mtime).then_with(|| x.relative.cmp(&y.relative)));
    let matched = files.len();
    files.truncate(a.int("limit").unwrap_or(200) as usize);
    let cut = matched > files.len();
    let list: Vec<Value> = files.iter().map(file_json).collect();
    let text = format!(
        "По условиям найдено файлов: {matched}. Показано: {}.{}{}",
        list.len(),
        if cut { " Список обрезан по установленному пределу." } else { "" },
        meta.note()
    );
    let rows = list.iter().map(|v| vec![v["relative"].clone(), v["size"].clone(), or_dash(&v["modified"])]).collect();
    Ok(Out::text(text)
        .table(&["Файл", "Размер, Б", "Изменён UTC"], rows)
        .data(meta.put(json!({"path": shown, "files": list, "matched": matched, "results_truncated": cut}))))
}

// ---- процессы ------------------------------------------------------------------------------------------------

/// Вывод системной программы Windows — в кодировке консоли (OEM): иначе имена кириллицей нечитаемы.
fn oem_text(data: &[u8]) -> String {
    #[cfg(windows)]
    if let (false, Ok(len)) = (data.is_empty(), i32::try_from(data.len())) {
        use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
        let mut wide = vec![0u16; data.len()];
        // SAFETY: длины обоих буферов переданы точно; знаков UTF-16 не больше, чем байтов
        let n = unsafe { MultiByteToWideChar(CP_OEMCP, 0, data.as_ptr(), len, wide.as_mut_ptr(), len) };
        return String::from_utf16_lossy(&wide[..n.max(0) as usize]);
    }
    String::from_utf8_lossy(data).into_owned()
}

/// Поля одной строки CSV: значения в кавычках, `""` — кавычка.
fn csv_row(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' if quoted && it.peek() == Some(&'"') => out.last_mut().unwrap().push(it.next().unwrap()),
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(String::new()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    out
}

/// Строки `tasklist /FO CSV /NH`.
fn parse_tasklist(text: &str) -> Vec<Value> {
    let rows = text.lines().map(csv_row);
    rows.filter_map(|r| {
        let pid: u32 = r.get(1)?.trim().parse().ok()?;
        let memory = r.last().filter(|_| r.len() >= 5);
        Some(json!({"name": r[0], "pid": pid, "ppid": null, "memory": memory}))
    })
    .collect()
}

/// Строки `ps -eo pid=,ppid=,comm=`.
fn parse_ps(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim().split_once(char::is_whitespace)?;
            let (ppid, name) = rest.trim_start().split_once(char::is_whitespace)?;
            let (pid, ppid): (u32, u32) = (pid.parse().ok()?, ppid.parse().ok()?);
            Some(json!({"name": name.trim_start(), "pid": pid, "ppid": ppid, "memory": null}))
        })
        .collect()
}

fn processes_out(mut list: Vec<Value>) -> Out {
    list.sort_by_key(|p| p["pid"].as_u64());
    let truncated = list.len() > MAX_RESULTS;
    list.truncate(MAX_RESULTS);
    let text = format!(
        "Процессов показано: {}{}. Аргументы командной строки не запрашивались.",
        list.len(),
        if truncated { " из большего списка" } else { "" }
    );
    let rows = list
        .iter()
        .map(|p| vec![p["name"].clone(), p["pid"].clone(), or_dash(&p["ppid"]), or_dash(&p["memory"])])
        .collect();
    Out::text(text)
        .table(&["Процесс", "PID", "Родитель PID", "Память"], rows)
        .data(json!({"processes": list, "truncated": truncated}))
}

fn processes() -> Res {
    // comm не содержит аргументов командной строки, где могли бы быть пароли и токены
    let (name, args): (_, &[&str]) =
        if cfg!(windows) { ("tasklist", &["/FO", "CSV", "/NH"]) } else { ("ps", &["-eo", "pid=,ppid=,comm="]) };
    let program = catalog::find_program(name).ok_or_else(|| format!("Системная программа {name} не найдена"))?;
    let argv: Vec<String> = std::iter::once(program).chain(args.iter().map(ToString::to_string)).collect();
    let done = proc::run_tree(&argv, Duration::from_secs(15), None, None).map_err(|e| match e {
        proc::RunErr::Timeout => "Получение списка процессов заняло больше 15 секунд".to_string(),
        proc::RunErr::Spawn(e) => format!("Не удалось получить список процессов: {}", py::clip(&e.to_string(), 200)),
    })?;
    if done.code != Some(0) {
        let err = py::clip(&oem_text(&done.stderr), 200);
        return Err(format!("Системная команда списка процессов завершилась с ошибкой: {err}"));
    }
    let text = oem_text(&done.stdout);
    Ok(processes_out(if cfg!(windows) { parse_tasklist(&text) } else { parse_ps(&text) }))
}

// ---- обзор компьютера ----------------------------------------------------------------------------------------

/// Сведения `platform` и `os`: система, выпуск, версия, архитектура, имя компьютера, процессор, число процессоров.
#[derive(Default)]
struct Machine {
    os: String,
    release: String,
    version: String,
    machine: String,
    hostname: String,
    processor: String,
    cpus: u32,
    uptime: Option<f64>,
    disks: Vec<Value>,
}

/// `platform.release()` Windows по номеру версии; server — выпуск для серверов.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_release(version: (u32, u32, u32), server: bool) -> &'static str {
    const CLIENT: [((u32, u32, u32), &str); 7] = [
        ((10, 1, 0), "post11"),
        ((10, 0, 22000), "11"),
        ((6, 4, 0), "10"),
        ((6, 3, 0), "8.1"),
        ((6, 2, 0), "8"),
        ((6, 1, 0), "7"),
        ((6, 0, 0), "Vista"),
    ];
    const SERVER: [((u32, u32, u32), &str); 9] = [
        ((10, 1, 0), "post2025Server"),
        ((10, 0, 26100), "2025Server"),
        ((10, 0, 20348), "2022Server"),
        ((10, 0, 17763), "2019Server"),
        ((6, 4, 0), "2016Server"),
        ((6, 3, 0), "2012ServerR2"),
        ((6, 2, 0), "2012Server"),
        ((6, 1, 0), "2008ServerR2"),
        ((6, 0, 0), "2008Server"),
    ];
    let list: &[_] = if server { &SERVER } else { &CLIENT };
    list.iter().find(|(v, _)| *v <= version).map_or("", |x| x.1)
}

#[cfg(windows)]
fn machine() -> Machine {
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetLogicalDriveStringsW, GetVolumeInformationW};
    use windows_sys::Win32::System::SystemInformation::*;
    use windows_sys::Win32::System::Threading::GetActiveProcessorCount;

    #[link(name = "ntdll")]
    extern "system" {
        /// Настоящая версия: `GetVersionEx` без манифеста отвечает 6.2.
        fn RtlGetVersion(info: *mut OSVERSIONINFOEXW) -> i32;
    }
    let mut out = Machine { os: "Windows".into(), ..Default::default() };
    let mut drives = [0u16; 512];
    // SAFETY: структуры и буферы живут до конца вызовов, их размеры переданы точно
    let drives_len = unsafe {
        let mut v: OSVERSIONINFOEXW = std::mem::zeroed();
        v.dwOSVersionInfoSize = size_of::<OSVERSIONINFOEXW>() as u32;
        if RtlGetVersion(&mut v) == 0 {
            let version = (v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber);
            out.version = format!("{}.{}.{}", version.0, version.1, version.2);
            out.release = windows_release(version, v.wProductType != 1).into();
        }
        let mut info: SYSTEM_INFO = std::mem::zeroed();
        GetNativeSystemInfo(&mut info);
        out.machine = match info.Anonymous.Anonymous.wProcessorArchitecture {
            9 => "AMD64",
            12 => "ARM64",
            5 => "ARM",
            0 => "x86",
            _ => "",
        }
        .into();
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        if GetComputerNameExW(ComputerNamePhysicalDnsHostname, name.as_mut_ptr(), &mut len) != 0 {
            out.hostname = String::from_utf16_lossy(&name[..len as usize]);
        }
        out.cpus = GetActiveProcessorCount(0xffff);
        out.uptime = Some(GetTickCount64() as f64 / 1000.0);
        GetLogicalDriveStringsW(drives.len() as u32, drives.as_mut_ptr()) as usize
    };
    out.processor = std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default();
    let mut seen = vec![];
    for drive in drives[..drives_len.min(drives.len())].split(|c| *c == 0).filter(|d| !d.is_empty()) {
        let root: Vec<u16> = drive.iter().copied().chain([0]).collect();
        use std::ptr::null_mut;
        let (mut serial, mut total, mut free) = (0u32, 0u64, 0u64);
        // SAFETY: root кончается нулём; ненужные ответы не запрашиваются
        let ok = unsafe {
            GetVolumeInformationW(root.as_ptr(), null_mut(), 0, &mut serial, null_mut(), null_mut(), null_mut(), 0) != 0
                && !seen.contains(&serial)
                && GetDiskFreeSpaceExW(root.as_ptr(), null_mut(), &mut total, &mut free) != 0
        };
        if ok {
            seen.push(serial); // подставной диск (subst) повторно не показывается
            let mount = String::from_utf16_lossy(drive);
            out.disks.push(json!({"mount": mount, "total": total, "used": total.saturating_sub(free), "free": free}));
        }
    }
    out
}

#[cfg(not(windows))]
fn machine() -> Machine {
    let ask = |argv: &[&str]| -> String {
        let argv: Vec<String> = argv.iter().map(ToString::to_string).collect();
        let done = proc::run_tree(&argv, Duration::from_secs(5), None, None).ok().filter(|d| d.code == Some(0));
        done.map_or(String::new(), |d| String::from_utf8_lossy(&d.stdout).trim().to_string())
    };
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    let mut mounts = vec!["/".to_string()];
    if cfg!(target_os = "macos") {
        mounts.push("/System/Volumes/Data".into());
    }
    mounts.extend(parse_mounts(&read("/proc/mounts")));
    let mut seen = vec![];
    let mut disks = vec![];
    for m in mounts {
        let Some(id) = std::fs::metadata(&m).ok().and_then(|i| file_id(&i)).filter(|i| !seen.contains(&i.0)) else {
            continue;
        };
        if let Some((total, used, free)) = parse_df(&ask(&["df", "-kP", &m])) {
            seen.push(id.0);
            disks.push(json!({"mount": clean(&m), "total": total, "used": used, "free": free}));
        }
    }
    let cpu = read("/proc/cpuinfo").lines().take(500).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        matches!(k.trim(), "model name" | "Hardware" | "Processor").then(|| v.trim().to_string())
    });
    Machine {
        os: ask(&["uname", "-s"]),
        release: ask(&["uname", "-r"]),
        version: ask(&["uname", "-v"]),
        machine: ask(&["uname", "-m"]),
        hostname: ask(&["uname", "-n"]),
        processor: cpu.unwrap_or_else(|| ask(&["uname", "-p"])),
        cpus: std::thread::available_parallelism().map_or(0, |n| n.get() as u32),
        uptime: read("/proc/uptime").split_whitespace().next().and_then(|x| x.parse().ok()),
        disks,
    }
}

/// Диски из `/proc/mounts`: только обычные файловые системы на устройствах.
#[cfg_attr(windows, allow(dead_code))]
fn parse_mounts(text: &str) -> Vec<String> {
    const KNOWN: [&str; 11] =
        ["ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "vfat", "ntfs", "ntfs3", "exfat", "f2fs"];
    text.lines()
        .take(2000)
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            (p.len() >= 3 && KNOWN.contains(&p[2]) && p[0].starts_with("/dev/"))
                .then(|| p[1].replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\"))
        })
        .collect()
}

/// Всего, занято и свободно в байтах из `df -kP папка`.
#[cfg_attr(windows, allow(dead_code))]
fn parse_df(text: &str) -> Option<(u64, u64, u64)> {
    let mut n = text.lines().nth(1)?.split_whitespace().skip(1).map(|x| x.parse::<u64>().map(|k| k * 1024));
    Some((n.next()?.ok()?, n.next()?.ok()?, n.next()?.ok()?))
}

fn overview() -> Out {
    let memory = crate::t_memory::system_memory();
    overview_out(&machine(), memory.map(|m| (m.total, m.available)))
}

fn overview_out(m: &Machine, memory: Option<(u64, u64)>) -> Out {
    let hostname = clean(&m.hostname);
    let processor = match clean(m.processor.trim()) {
        p if p.is_empty() => "Не удалось определить".to_string(),
        p => p,
    };
    let cpus = if m.cpus > 0 { json!(m.cpus) } else { Value::Null };
    let mut rows = vec![
        vec![json!("ОС"), json!(format!("{} {}", m.os, m.release))],
        vec![json!("Компьютер"), json!(hostname)],
        vec![json!("Архитектура"), json!(m.machine)],
        vec![json!("Процессор"), json!(processor)],
        vec![json!("Логических процессоров"), or_dash(&cpus)],
    ];
    let count = if m.cpus > 0 { m.cpus.to_string() } else { "неизвестно".into() };
    let mut text = format!("ОС: {} {}\nПроцессор: {processor}\nЛогических процессоров: {count}\n", m.os, m.release);
    if let Some((total, available)) = memory {
        let line = format!("{} всего, {} доступно", human_size(total), human_size(available));
        text += &format!("Память: {line}.\n");
        rows.push(vec![json!("Память"), json!(line)]);
    }
    if let Some(up) = m.uptime {
        let s = up as u64;
        let line = format!("{} дн. {} ч {} мин.", s / 86400, s % 86400 / 3600, s % 3600 / 60);
        rows.push(vec![json!("Время работы"), json!(line)]);
        text += &format!("Время работы: {:.1} часов.\n", up / 3600.0);
    }
    for d in &m.disks {
        let size = |k: &str| human_size(d[k].as_u64().unwrap_or(0));
        let title = format!("Диск {}", py::py_str(&d["mount"]));
        rows.push(vec![json!(title), json!(format!("{} всего, {} свободно", size("total"), size("free")))]);
    }
    text += &format!("Дисков показано: {}.", m.disks.len());
    let memory = json!({"total": memory.map(|x| x.0), "available": memory.map(|x| x.1)});
    let mut data = Map::new();
    for (k, v) in [
        ("os", json!(m.os)),
        ("release", json!(m.release)),
        ("version", json!(m.version)),
        ("machine", json!(m.machine)),
        ("hostname", json!(hostname)),
        ("processor", json!(processor)),
        ("cpu_count", cpus),
        ("memory", memory),
        ("disks", json!(m.disks)),
        ("uptime_seconds", json!(m.uptime)),
        // Python-версия называла здесь свой номер; инструмент работает без Python
        ("python", Value::Null),
    ] {
        data.insert(k.into(), v);
    }
    Out::text(text).table(&["Свойство", "Значение"], rows).data(Value::Object(data))
}
