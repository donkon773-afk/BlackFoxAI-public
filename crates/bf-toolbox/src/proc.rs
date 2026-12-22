//! Запуск внешней программы со сроком (`external.run_tree`): по сроку снимается всё дерево процессов.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const SECRET_ENV: [&str; 6] = ["KEY", "TOKEN", "SECRET", "PASSW", "CREDENTIAL", "AUTH"];

/// Окружение дочернего процесса без секретов (`external.clean_env`).
pub fn clean_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| !SECRET_ENV.iter().any(|m| k.to_uppercase().contains(m)))
        .collect()
}

pub enum RunErr {
    Timeout,
    Spawn(std::io::Error),
}

pub struct Done {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Группа, которую Windows снимает целиком, когда закрыт её дескриптор.
#[cfg(windows)]
struct Tree(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Tree {
    fn hold(child: &Child) -> Self {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::*;
        // SAFETY: свои живые дескрипторы, размер структуры передан точно; без группы снимается только сам процесс
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if !job.is_null() {
                let mut limit: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&raw const limit).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                AssignProcessToJobObject(job, child.as_raw_handle());
            }
            Tree(job)
        }
    }
    fn kill(&self) {
        if !self.0.is_null() {
            // SAFETY: свой дескриптор группы
            unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1) };
        }
    }
}

#[cfg(windows)]
impl Drop for Tree {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: дескриптор создан в hold и закрывается один раз
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

#[cfg(not(windows))]
struct Tree(u32);

#[cfg(not(windows))]
impl Tree {
    fn hold(child: &Child) -> Self {
        Tree(child.id())
    }
    fn kill(&self) {
        let _ = Command::new("kill").args(["-KILL", "--", &format!("-{}", self.0)]).status();
    }
}

/// `external.run_tree(argv, timeout, data)`: окно консоли не показывается, окружение — без секретов.
pub fn run_tree(argv: &[String], timeout: Duration, data: Option<&[u8]>, cwd: Option<&Path>) -> Result<Done, RunErr> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .env_clear()
        .envs(clean_env())
        .stdin(if data.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(RunErr::Spawn)?;
    let tree = Tree::hold(&child);
    if let (Some(d), Some(mut stdin)) = (data.map(<[u8]>::to_vec), child.stdin.take()) {
        std::thread::spawn(move || stdin.write_all(&d));
    }
    fn reader(mut from: impl Read + Send + 'static) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut b = vec![];
            let _ = from.read_to_end(&mut b);
            let _ = tx.send(b);
        });
        rx
    }
    let (out, err) = (reader(child.stdout.take().expect("stdout")), reader(child.stderr.take().expect("stderr")));
    let end = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                tree.kill();
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunErr::Timeout);
            }
        }
    };
    // потомок, унаследовавший каналы, не держит вызов дольше короткого предела
    let take = |rx: std::sync::mpsc::Receiver<Vec<u8>>| {
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| {
            tree.kill();
            rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default()
        })
    };
    let (stdout, stderr) = (take(out), take(err));
    Ok(Done { code: status.code(), stdout, stderr })
}
