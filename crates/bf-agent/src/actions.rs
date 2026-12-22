use crate::{
    metrics::{self, Process, Stats},
    wire::{BLOCK, Channel},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub enum Request {
    Pair,
    Monitor,
    List(String),
    Read(String),
    Write(String, u64),
    Delete(String),
    MakeDir(String),
    Processes,
    Run(String, Vec<String>),
    Stop(Process),
    Compute(Job, u64),
    /// Долгий поток кадров экрана. Только для права «Владелец».
    Screen(crate::screen::ScreenOpts),
    /// Долгий поток событий мыши и клавиатуры. Только для права «Владелец».
    Input,
    // ── Машина: бывший агент BlackFox Link (`crate::machine`). Ответ — `Reply::Json`. ──
    /// Загрузка, rpc-server, питание, Wi-Fi, брандмауэр. Мониторинг.
    MachineStatus,
    /// Видеокарты по `llama-server --list-devices`. Мониторинг.
    Devices,
    /// Состояние rpc-server. Мониторинг.
    RpcStatus,
    /// Запуск rpc-server; параметры из запроса сохраняются в `agent.json`. Действие.
    RpcStart(serde_json::Map<String, serde_json::Value>),
    /// Остановка rpc-server. Действие.
    RpcStop,
    /// Последние строки журнала rpc-server. Мониторинг.
    RpcLog(u32),
    /// Схема питания: `high`, `balanced` или `saver`. Действие.
    Power(String),
    /// Правило брандмауэра на порт rpc-server (по умолчанию из `agent.json`) — только для
    /// адреса того, кто просит. Действие.
    Firewall { open: bool, port: Option<u16> },
    /// Настройки из `agent.json`, которые можно менять с ПК. Мониторинг.
    GetConfig,
    /// Изменить настройки из белого списка. Действие.
    SetConfig(serde_json::Map<String, serde_json::Value>),
    /// Файлы GGUF в папке моделей. Мониторинг.
    Models,
    /// Замер скорости ПК → машина: следом идут столько байт. Действие.
    SpeedUp(u64),
    /// Замер скорости машина → ПК: машина отдаёт столько байт. Действие.
    SpeedDown(u64),
    /// Команда PowerShell или cmd. Только «Владелец» и только если командная строка
    /// включена на самой машине (`bf-agent --shell on`).
    Shell(ShellRun),
}
/// Команда удалённой командной строки.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct ShellRun {
    pub cmd: String,
    /// `powershell` или `cmd`.
    pub shell: String,
    /// Секунд, 1–300.
    pub timeout: u32,
    /// Рабочая папка; пусто — папка агента.
    pub cwd: String,
}
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Sha256,
    Sha512,
    Stress,
    External,
}
#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Ok(String),
    Stats(Stats),
    Entries(Vec<(String, bool)>),
    Processes(Vec<Process>),
    Size(u64),
    Ready,
    Error(String),
    /// Ответ действий машины: те же поля JSON, что отдавал агент BlackFox Link.
    Json(serde_json::Value),
}
pub fn checked(input: &str) -> Result<PathBuf> {
    let bytes = input.as_bytes();
    ensure!(
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":\\",
        "Нужен локальный путь с буквой диска"
    );
    let root = [bytes[0] as u16, 58, 92, 0];
    ensure!(
        matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6),
        "Только локальные тома"
    );
    let mut p = PathBuf::from(&input[..3]);
    for part in input[3..].split('\\').filter(|s| !s.is_empty()) {
        ensure!(
            !part.ends_with(['.', ' ']) && !part.contains([':', '/', '\0']),
            "Недопустимый компонент пути"
        );
        let device = part
            .split('.')
            .next()
            .unwrap()
            .trim_end()
            .to_ascii_uppercase();
        ensure!(
            !matches!(
                device.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) && !["COM", "LPT"]
                .iter()
                .any(
                    |prefix| device.strip_prefix(prefix).is_some_and(|suffix| suffix
                        .chars()
                        .count()
                        == 1
                        && suffix.chars().all(char::is_numeric))
                ),
            "Зарезервированное имя Windows"
        );
        p.push(part);
        match p.symlink_metadata() {
            Ok(meta) => ensure!(
                meta.file_attributes() & 0x400 == 0,
                "Переход через reparse point запрещён"
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(p)
}
pub fn list(path: &str) -> Result<Reply> {
    let mut entries = vec![];
    if path.is_empty() {
        let mask = unsafe { GetLogicalDrives() };
        for i in 0..26 {
            if mask & (1 << i) != 0 {
                let drive = format!("{}:\\", (b'A' + i) as char);
                if checked(&drive).is_ok() {
                    entries.push((drive, true));
                }
            }
        }
    } else {
        for e in fs::read_dir(checked(path)?)? {
            let e = e?;
            if let Some(s) = e.path().to_str() {
                entries.push((s.into(), e.file_type()?.is_dir()));
            }
            ensure!(entries.len() <= 100000, "Слишком много записей");
        }
        entries.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    }
    Ok(Reply::Entries(entries))
}
pub fn send_file(
    c: &mut Channel,
    f: &mut File,
    mut left: u64,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    let mut buf = vec![0; BLOCK];
    while left > 0 {
        check()?;
        let n = left.min(BLOCK as u64) as usize;
        f.read_exact(&mut buf[..n])?;
        c.send(&buf[..n])?;
        left -= n as u64;
    }
    // A distinct authenticated terminator prevents an error response from
    // being persisted as the last short data block on a failed transfer.
    c.send(&[])
}
pub fn receive(
    c: &mut Channel,
    mut left: u64,
    mut consume: impl FnMut(&[u8]) -> Result<()>,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    while left > 0 {
        let b = c.recv()?;
        check()?;
        ensure!(!b.is_empty() && b.len() as u64 <= left);
        consume(&b)?;
        left -= b.len() as u64;
    }
    ensure!(c.recv()?.is_empty(), "Передача не завершена");
    check()
}
pub fn save(c: &mut Channel, path: &str, size: u64, check: impl Fn() -> Result<()>) -> Result<()> {
    let p = checked(path)?;
    ensure!(!p.try_exists()?, "Файл уже существует");
    let mut tmp = tempfile::NamedTempFile::new_in(p.parent().context("Нет папки")?)?;
    receive(c, size, |b| Ok(tmp.write_all(b)?), &check)?;
    check()?;
    tmp.persist_noclobber(p)?;
    Ok(())
}

pub fn compute(
    job: Job,
    mut source: impl FnMut(&mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()>,
) -> Result<String> {
    ensure!(job != Job::External);
    let mut a = Sha256::new();
    let mut b = Sha512::new();
    source(&mut |data| {
        if job == Job::Sha512 {
            b.update(data)
        } else {
            a.update(data)
        }
        Ok(())
    })?;
    if job == Job::Sha512 {
        return Ok(format!("{:x}", b.finalize()));
    }
    let mut value = a.finalize();
    if job == Job::Stress {
        for _ in 0..100000 {
            value = Sha256::digest(value);
        }
    }
    Ok(format!("{value:x}"))
}
pub fn execute(c: &mut Channel, r: Request, check: impl Fn() -> Result<()>) -> Result<Reply> {
    check()?;
    match r {
        Request::List(path) => list(&path),
        Request::Read(path) => {
            let mut f = File::open(checked(&path)?)?;
            let size = f.metadata()?.len();
            c.put(&Reply::Size(size))?;
            send_file(c, &mut f, size, check)?;
            Ok(Reply::Ok(format!("{size} байт")))
        }
        Request::Write(path, size) => {
            ensure!(!checked(&path)?.try_exists()?, "Файл уже существует");
            c.put(&Reply::Ready)?;
            save(c, &path, size, check)?;
            Ok(Reply::Ok(format!("{size} байт")))
        }
        Request::MakeDir(path) => {
            fs::create_dir(checked(&path)?)?;
            Ok(Reply::Ok("Папка создана".into()))
        }
        Request::Delete(path) => {
            let p = checked(&path)?;
            ensure!(p.parent().is_some());
            if p.is_dir() {
                fs::remove_dir(p)?
            } else {
                fs::remove_file(p)?
            }
            Ok(Reply::Ok("Удалено".into()))
        }
        Request::Processes => Ok(Reply::Processes(metrics::processes()?)),
        Request::Run(path, args) => {
            let p = checked(&path)?;
            ensure!(
                p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) && p.is_file(),
                "Укажите полный путь к EXE"
            );
            // Агент из задачи автозапуска (--hidden) живёт без консоли: унаследованные
            // stdin/stdout недействительны, и spawn падает с os error 6. Даём пустые потоки.
            let mut child = Command::new(p)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()?;
            let pid = child.id();
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(Reply::Ok(format!("PID {pid}")))
        }
        Request::Stop((pid, start, name)) => {
            ensure!(pid > 4 && pid != std::process::id() && start > 0);
            use std::os::windows::io::{FromRawHandle, OwnedHandle};
            use windows_sys::Win32::System::Threading::*;
            let handle = unsafe {
                OpenProcess(
                    PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    pid,
                )
            };
            if handle.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            let _owned = unsafe { OwnedHandle::from_raw_handle(handle) };
            let mut critical = 1;
            ensure!(
                unsafe { IsProcessCritical(handle, &mut critical) } != 0 && critical == 0,
                "Защищённый процесс"
            );
            let mut s = sysinfo::System::new()?;
            let id = sysinfo::Pid::from_u32(pid);
            s.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[id]), true);
            let p = s.process(id).context("Процесс завершён")?;
            ensure!(
                p.start_time() == start && p.name().to_string_lossy() == name,
                "PID изменился"
            );
            ensure!(
                unsafe { TerminateProcess(handle, 1) } != 0,
                "Не удалось завершить процесс"
            );
            Ok(Reply::Ok(format!("Завершён PID {pid}")))
        }
        Request::Compute(job, size) => {
            c.put(&Reply::Ready)?;
            let hash = compute(job, |consume| receive(c, size, consume, &check))?;
            Ok(Reply::Ok(hash))
        }
        _ => anyhow::bail!("Неизвестная операция"),
    }
}
pub fn local(job: Job, path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    compute(job, |consume| {
        let mut buf = vec![0; BLOCK];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            consume(&buf[..n])?;
        }
    })
}
