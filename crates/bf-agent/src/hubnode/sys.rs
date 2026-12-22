//! Прослойка между узлом хаба и системой: запуск процессов и команд, список процессов, остановка дерева
//! процессов, ввод и снимок экрана (gui_*), удержание от сна, перезапуск после самообновления.
//!
//! Всё, что `node_agent.py` делал через `subprocess`, `ctypes` и `os.kill`, идёт сюда. Настоящая система —
//! [`RealNodeHost`]; в тестах — [`FakeNodeHost`]: она ничего не запускает, а записывает, что было бы сделано,
//! и отвечает заранее заданным выводом.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Итог команды (`subprocess.run(..., capture_output=True, timeout=…)`).
#[derive(Debug, Clone, Default)]
pub struct Output {
    /// Код выхода; 127 — программа не найдена, 124 — не уложилась во время (как `_run` в Python).
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

impl Output {
    pub fn out(&self) -> String {
        decode(&self.stdout)
    }
    pub fn err(&self) -> String {
        decode(&self.stderr)
    }
}

/// Процесс системы: pid, имя исполняемого и командная строка (не длиннее 400 знаков).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub name: String,
    pub cmd: String,
}

/// Окружение дочернего процесса: `None` — унаследовать, иначе ровно эти переменные.
pub type Env = Option<Vec<(String, String)>>;

pub trait NodeHost: Send + Sync {
    /// Команда без окна, stdin — `input` или пусто. Никогда не паникует: ошибка запуска — код 127.
    fn run(
        &self,
        argv: &[String],
        timeout: Duration,
        cwd: Option<&Path>,
        env: Env,
        input: Option<&[u8]>,
    ) -> Output;
    /// Долгий процесс отдельно от агента, вывод — в файл `log`. -> pid.
    fn spawn(&self, argv: &[String], cwd: Option<&Path>, log: &Path, env: Env) -> std::io::Result<u32>;
    /// Жив ли процесс, запущенный [`spawn`](Self::spawn) (или любой — по pid).
    fn alive(&self, pid: u32) -> bool;
    /// Код выхода процесса, запущенного [`spawn`](Self::spawn), если он уже завершился.
    fn exit_code(&self, pid: u32) -> Option<i32> {
        let _ = pid;
        None
    }
    /// Остановить процесс и его потомков (`taskkill /T /F`). -> (успех, вывод).
    fn kill_tree(&self, pid: u32) -> (bool, String);
    /// Процессы системы.
    fn processes(&self) -> Vec<Proc>;
    /// Путь программы из PATH.
    fn which(&self, name: &str) -> Option<PathBuf>;
    /// Действие Dev Mode (`gui_*`): ответ `{ok, output|error}`.
    fn gui(&self, action: &str, args: &Value) -> Value;
    /// Удержание от сна (Windows: SetThreadExecutionState). -> название способа или ошибка.
    fn keep_awake(&self, on: bool) -> Result<&'static str, String>;
    /// Запустить новую копию агента с этими аргументами (самообновление).
    /// `env` — переменные, которые надо вернуть новой копии (секрет из окружения, H8).
    fn restart_self(&self, exe: &Path, args: &[String], env: &[(String, String)]) -> std::io::Result<()>;
    /// Завершить процесс агента (после перезапуска новой копией).
    fn exit(&self, code: i32);
}

/// Вывод консольных программ Windows: UTF-8, иначе OEM (cp866) — как `_dec` в Python.
pub fn decode(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => crate::machine::winops::decode_console(raw),
    }
}

/// Настоящая система.
pub struct RealNodeHost {
    children: Mutex<HashMap<u32, std::process::Child>>,
    keep: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl Default for RealNodeHost {
    fn default() -> Self {
        Self {
            children: Mutex::default(),
            keep: Mutex::default(),
        }
    }
}

fn command(argv: &[String], cwd: Option<&Path>, env: &Env) -> Option<std::process::Command> {
    let (program, args) = argv.split_first()?;
    let mut c = bflink_sys::command(program);
    c.args(args);
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    if let Some(vars) = env {
        c.env_clear();
        c.envs(vars.iter().map(|(k, v)| (k, v)));
    }
    Some(c)
}

impl NodeHost for RealNodeHost {
    fn run(
        &self,
        argv: &[String],
        timeout: Duration,
        cwd: Option<&Path>,
        env: Env,
        input: Option<&[u8]>,
    ) -> Output {
        let Some(mut cmd) = command(argv, cwd, &env) else {
            return Output {
                code: 127,
                stderr: b"empty command".to_vec(),
                ..Default::default()
            };
        };
        cmd.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Output {
                    code: 127,
                    stderr: format!("not found: {}", argv[0]).into_bytes(),
                    ..Default::default()
                };
            }
            Err(e) => {
                return Output {
                    code: 1,
                    stderr: e.to_string().into_bytes(),
                    ..Default::default()
                };
            }
        };
        if let (Some(data), Some(mut sin)) = (input, child.stdin.take()) {
            let data = data.to_vec();
            std::thread::spawn(move || {
                use std::io::Write;
                let _ = sin.write_all(&data);
            });
        }
        let mut out = child.stdout.take().expect("stdout");
        let mut err = child.stderr.take().expect("stderr");
        let t_out = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = out.read_to_end(&mut b);
            b
        });
        let t_err = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = err.read_to_end(&mut b);
            b
        });
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if started.elapsed() >= timeout => {
                    // по сроку — всё дерево, как run_tree в hub_toolbox
                    self.kill_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break None,
            }
        };
        let stdout = t_out.join().unwrap_or_default();
        let stderr = t_err.join().unwrap_or_default();
        match status {
            Some(s) => Output {
                code: s.code().unwrap_or(-1),
                stdout,
                stderr,
                timed_out: false,
            },
            None => Output {
                code: 124,
                stdout,
                stderr: if stderr.is_empty() {
                    format!("timeout after {}s", timeout.as_secs()).into_bytes()
                } else {
                    stderr
                },
                timed_out: true,
            },
        }
    }

    fn spawn(&self, argv: &[String], cwd: Option<&Path>, log: &Path, env: Env) -> std::io::Result<u32> {
        let mut cmd = command(argv, cwd, &env).ok_or_else(|| std::io::Error::other("пустая команда"))?;
        let f = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(f.try_clone()?))
            .stderr(Stdio::from(f));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP: Ctrl+C агента не роняет движок
            cmd.creation_flags(0x0800_0000 | 0x0000_0200);
        }
        let child = cmd.spawn()?;
        let pid = child.id();
        self.children.lock().unwrap().insert(pid, child);
        Ok(pid)
    }

    fn exit_code(&self, pid: u32) -> Option<i32> {
        let mut kids = self.children.lock().unwrap();
        let c = kids.get_mut(&pid)?;
        match c.try_wait() {
            Ok(Some(s)) => Some(s.code().unwrap_or(-1)),
            _ => None,
        }
    }

    fn alive(&self, pid: u32) -> bool {
        let mut kids = self.children.lock().unwrap();
        if let Some(c) = kids.get_mut(&pid) {
            return matches!(c.try_wait(), Ok(None));
        }
        drop(kids);
        self.processes().iter().any(|p| p.pid == pid)
    }

    fn kill_tree(&self, pid: u32) -> (bool, String) {
        let argv: Vec<String> = ["taskkill", "/PID", &pid.to_string(), "/T", "/F"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let o = self.run(&argv, Duration::from_secs(20), None, None, None);
        if let Some(mut c) = self.children.lock().unwrap().remove(&pid) {
            let _ = c.kill();
            let _ = c.wait();
        }
        (o.code == 0, if o.code == 0 { o.out() } else { o.err() })
    }

    fn processes(&self) -> Vec<Proc> {
        let Ok(mut s) = sysinfo::System::new() else {
            return vec![];
        };
        s.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::All,
            true,
            sysinfo::ProcessRefreshKind::nothing()
                .with_cmd(sysinfo::UpdateKind::Always)
                .with_exe(sysinfo::UpdateKind::Always),
        );
        let mut out: Vec<Proc> = s
            .processes()
            .iter()
            .map(|(pid, p)| {
                let cmd = p
                    .cmd()
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(" ");
                Proc {
                    pid: pid.as_u32(),
                    name: p.name().to_string_lossy().into_owned(),
                    cmd: cmd.chars().take(400).collect(),
                }
            })
            .collect();
        out.sort_by_key(|p| p.pid);
        out
    }

    fn which(&self, name: &str) -> Option<PathBuf> {
        which(name)
    }

    fn gui(&self, action: &str, args: &Value) -> Value {
        super::gui::run(action, args)
    }

    fn keep_awake(&self, on: bool) -> Result<&'static str, String> {
        let mut g = self.keep.lock().unwrap();
        if let Some(stop) = g.take() {
            let _ = stop.send(());
        }
        if !on {
            return Ok("SetThreadExecutionState");
        }
        #[cfg(windows)]
        {
            // состояние действует, пока жив поток, который его выставил (как _keep_hold_windows)
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            std::thread::Builder::new()
                .name("keep_awake".into())
                .spawn(move || {
                    use windows_sys::Win32::System::Power::{
                        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
                        SetThreadExecutionState,
                    };
                    unsafe {
                        SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED)
                    };
                    let _ = rx.recv();
                    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
                })
                .map_err(|e| e.to_string())?;
            *g = Some(tx);
            Ok("SetThreadExecutionState")
        }
        #[cfg(not(windows))]
        Err("на этой системе удержание от сна не поддерживается".into())
    }

    fn restart_self(&self, exe: &Path, args: &[String], env: &[(String, String)]) -> std::io::Result<()> {
        let mut c = std::process::Command::new(exe);
        c.args(args)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(d) = exe.parent() {
            c.current_dir(d);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB
            let base = 0x0000_0008 | 0x0000_0200 | 0x0800_0000;
            c.creation_flags(base | 0x0100_0000);
            if c.spawn().is_ok() {
                return Ok(());
            }
            c.creation_flags(base);
        }
        c.spawn().map(|_| ())
    }

    fn exit(&self, code: i32) {
        std::process::exit(code)
    }
}

/// `shutil.which`: PATH и PATHEXT.
pub fn which(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.components().count() > 1 {
        return p.is_file().then(|| p.to_path_buf());
    }
    let exts: Vec<String> = if cfg!(windows) {
        let pe = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let mut v: Vec<String> = pe.split(';').map(|s| s.to_ascii_lowercase()).collect();
        if p.extension().is_some() {
            v.insert(0, String::new());
        }
        v
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&std::env::var_os("PATH")?) {
        for e in &exts {
            let cand = dir.join(format!("{name}{e}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Записанное действие подменной системы.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    Run(Vec<String>),
    Spawn(Vec<String>),
    Kill(u32),
    Gui(String),
    Keep(bool),
    Restart(Vec<String>),
    Exit(i32),
}

/// Подменная система для тестов: ничего не запускает. Ответы команд — по первому совпадению подстроки
/// в `argv[0]` (или во всей команде, если начинается с `*`).
#[derive(Default)]
pub struct FakeNodeHost {
    pub calls: Mutex<Vec<Call>>,
    pub replies: Mutex<Vec<(String, Output)>>,
    pub procs: Mutex<Vec<Proc>>,
    pub alive: Mutex<Vec<u32>>,
    pub paths: Mutex<HashMap<String, PathBuf>>,
    pub next_pid: Mutex<u32>,
    /// Настоящие команды для `run` (shell в тестах «возможность сохранена»).
    pub real_run: bool,
}

impl FakeNodeHost {
    pub fn new() -> Self {
        Self {
            next_pid: Mutex::new(4242),
            ..Default::default()
        }
    }
    pub fn real_commands() -> Self {
        Self {
            real_run: true,
            ..Self::new()
        }
    }
    pub fn reply(&self, pattern: &str, code: i32, stdout: &str) {
        self.replies.lock().unwrap().push((
            pattern.into(),
            Output {
                code,
                stdout: stdout.as_bytes().to_vec(),
                ..Default::default()
            },
        ));
    }
    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    pub fn spawned(&self) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                Call::Spawn(v) => Some(v),
                _ => None,
            })
            .collect()
    }
    pub fn ran(&self) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                Call::Run(v) => Some(v),
                _ => None,
            })
            .collect()
    }
}

impl NodeHost for FakeNodeHost {
    fn run(
        &self,
        argv: &[String],
        timeout: Duration,
        cwd: Option<&Path>,
        env: Env,
        input: Option<&[u8]>,
    ) -> Output {
        self.calls.lock().unwrap().push(Call::Run(argv.to_vec()));
        let whole = argv.join(" ");
        for (pat, out) in self.replies.lock().unwrap().iter() {
            let hit = match pat.strip_prefix('*') {
                Some(p) => whole.contains(p),
                None => argv.first().is_some_and(|a| a.contains(pat.as_str())),
            };
            if hit {
                return out.clone();
            }
        }
        if self.real_run {
            return RealNodeHost::default().run(argv, timeout, cwd, env, input);
        }
        Output {
            code: 127,
            stderr: format!("not found: {}", argv.first().cloned().unwrap_or_default()).into_bytes(),
            ..Default::default()
        }
    }
    fn spawn(&self, argv: &[String], _: Option<&Path>, _: &Path, _: Env) -> std::io::Result<u32> {
        self.calls.lock().unwrap().push(Call::Spawn(argv.to_vec()));
        let mut n = self.next_pid.lock().unwrap();
        let pid = *n;
        *n += 1;
        self.alive.lock().unwrap().push(pid);
        Ok(pid)
    }
    fn alive(&self, pid: u32) -> bool {
        self.alive.lock().unwrap().contains(&pid)
    }
    fn kill_tree(&self, pid: u32) -> (bool, String) {
        self.calls.lock().unwrap().push(Call::Kill(pid));
        self.alive.lock().unwrap().retain(|p| *p != pid);
        self.procs.lock().unwrap().retain(|p| p.pid != pid);
        (true, format!("SUCCESS: {pid}"))
    }
    fn processes(&self) -> Vec<Proc> {
        self.procs.lock().unwrap().clone()
    }
    fn which(&self, name: &str) -> Option<PathBuf> {
        self.paths.lock().unwrap().get(name).cloned()
    }
    fn gui(&self, action: &str, _: &Value) -> Value {
        self.calls.lock().unwrap().push(Call::Gui(action.into()));
        json!({"ok": true, "output": {"action": action}})
    }
    fn keep_awake(&self, on: bool) -> Result<&'static str, String> {
        self.calls.lock().unwrap().push(Call::Keep(on));
        Ok("SetThreadExecutionState")
    }
    fn restart_self(&self, _: &Path, args: &[String], _env: &[(String, String)]) -> std::io::Result<()> {
        self.calls.lock().unwrap().push(Call::Restart(args.to_vec()));
        Ok(())
    }
    fn exit(&self, code: i32) {
        self.calls.lock().unwrap().push(Call::Exit(code));
    }
}
