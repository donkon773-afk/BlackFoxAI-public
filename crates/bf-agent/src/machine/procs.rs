//! Управляемый процесс (rpc-server): запуск с журналом, остановка, учёт PID между запусками.
//! Файл `<tag>.pid.json` и журнал `logs/<tag>.log` — те же, что у агента BlackFox Link,
//! поэтому rpc-server, запущенный прежним агентом, подхватывается.
//! Запуск, проверка и остановка идут через прослойку [`Host`]: в тестах — без настоящих процессов.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::winops::{self, Host};

pub struct Managed {
    tag: String,
    images: Vec<String>,
    home: PathBuf,
    host: Arc<dyn Host>,
    child: Option<Child>,
    adopted_pid: u32,
    pub started_at: Option<f64>,
    pub cmd: Vec<String>,
}

impl Managed {
    /// `images` — имена exe, которыми может быть этот процесс (для проверки чужого PID).
    pub fn new(home: &Path, tag: &str, images: &[&str], host: Arc<dyn Host>) -> Self {
        let mut m = Self {
            tag: tag.into(),
            images: images.iter().map(|s| s.to_string()).collect(),
            home: home.to_path_buf(),
            host,
            child: None,
            adopted_pid: 0,
            started_at: None,
            cmd: Vec::new(),
        };
        m.load_state();
        m
    }

    fn state_file(&self) -> PathBuf {
        self.home.join(format!("{}.pid.json", self.tag))
    }

    pub fn log_path(&self) -> PathBuf {
        self.home.join("logs").join(format!("{}.log", self.tag))
    }

    fn alive(&self, pid: u32) -> bool {
        let images: Vec<&str> = self.images.iter().map(String::as_str).collect();
        pid != 0 && self.host.alive(pid, &images)
    }

    fn load_state(&mut self) {
        let Ok(text) = std::fs::read_to_string(self.state_file()) else {
            return;
        };
        let Ok(d) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let pid = d["pid"].as_u64().unwrap_or(0) as u32;
        if self.alive(pid) {
            self.adopted_pid = pid;
            self.started_at = d["started_at"].as_f64();
            self.cmd = d["cmd"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
        } else {
            let _ = std::fs::remove_file(self.state_file());
        }
    }

    pub fn pid(&mut self) -> u32 {
        if let Some(c) = self.child.as_mut()
            && matches!(c.try_wait(), Ok(None))
        {
            return c.id();
        }
        if self.alive(self.adopted_pid) {
            return self.adopted_pid;
        }
        0
    }

    pub fn running(&mut self) -> bool {
        self.pid() != 0
    }

    pub fn uptime(&mut self) -> f64 {
        let started = self.started_at;
        match started {
            Some(t) if self.running() => (winops::unix_now() - t).max(0.0),
            _ => 0.0,
        }
    }

    pub fn start(&mut self, cmd: &[String], cwd: Option<&Path>) -> std::io::Result<u32> {
        if self.running() {
            return Err(std::io::Error::other("Уже запущено — сначала остановите."));
        }
        if cmd.is_empty() {
            return Err(std::io::Error::other("пустая команда"));
        }
        let log_path = self.log_path();
        if let Some(dir) = log_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut log = File::create(&log_path)?;
        writeln!(log, "# {}  {}", winops::local_time(), cmd.join(" "))?;
        log.flush()?;
        let (pid, child) = self.host.spawn(cmd, cwd, log)?;
        // процесс без дескриптора (прослойка тестов) учитывается так же, как подхваченный по PID
        self.adopted_pid = if child.is_some() { 0 } else { pid };
        self.child = child;
        self.started_at = Some(winops::unix_now());
        self.cmd = cmd.to_vec();
        let state = json!({"pid": pid, "started_at": self.started_at, "cmd": self.cmd});
        std::fs::write(self.state_file(), state.to_string())?;
        Ok(pid)
    }

    /// `true` — процесса больше нет.
    pub fn stop(&mut self) -> bool {
        let pid = self.pid();
        if pid == 0 {
            let _ = std::fs::remove_file(self.state_file());
            self.child = None;
            return true;
        }
        let own = self.child.as_ref().is_some_and(|c| c.id() == pid);
        if own {
            let c = self.child.as_mut().expect("own child");
            let _ = c.kill();
            let _ = c.wait();
        } else {
            let p = pid.to_string();
            self.host.run(
                &["taskkill", "/PID", &p, "/T", "/F"],
                Duration::from_secs(10),
                None,
            );
        }
        for _ in 0..20 {
            if !self.alive(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        self.child = None;
        self.adopted_pid = 0;
        let _ = std::fs::remove_file(self.state_file());
        !self.alive(pid)
    }

    pub fn tail(&self, lines: usize) -> String {
        tail_file(&self.log_path(), lines, 256 * 1024)
    }
}

pub fn tail_file(path: &Path, lines: usize, max_bytes: u64) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let size = f.seek(SeekFrom::End(0)).unwrap_or(0);
    if f.seek(SeekFrom::Start(size.saturating_sub(max_bytes)))
        .is_err()
    {
        return String::new();
    }
    let mut data = Vec::new();
    if f.read_to_end(&mut data).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&data);
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.log");
        std::fs::write(&p, "a\r\nb\nc\nd\n").unwrap();
        assert_eq!(tail_file(&p, 2, 1024), "c\nd");
        assert_eq!(tail_file(&p, 10, 1024), "a\nb\nc\nd");
        assert_eq!(tail_file(&dir.path().join("нет.log"), 5, 1024), "");
    }

    #[test]
    fn stale_pid_file_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("rpc-server.pid.json");
        std::fs::write(
            &f,
            r#"{"pid": 4294967000, "started_at": 1.0, "cmd": ["x"]}"#,
        )
        .unwrap();
        let mut m = Managed::new(
            dir.path(),
            "rpc-server",
            &super::super::llama::RPC_IMAGES,
            Arc::new(winops::RealHost),
        );
        assert!(!m.running());
        assert!(!f.exists());
    }

    #[cfg(windows)]
    #[test]
    fn starts_logs_and_stops_a_process() {
        let dir = tempfile::tempdir().unwrap();
        // ping.exe живёт ~30 с — хватает, чтобы проверить учёт PID и остановку
        let mut m = Managed::new(
            dir.path(),
            "probe",
            &["PING.EXE", "ping.exe"],
            Arc::new(winops::RealHost),
        );
        let cmd: Vec<String> = ["ping", "-n", "30", "127.0.0.1"].map(String::from).to_vec();
        let pid = m.start(&cmd, None).unwrap();
        assert!(pid != 0 && m.running());
        assert!(dir.path().join("probe.pid.json").exists());
        // новый экземпляр (как после перезапуска агента) подхватывает процесс по файлу
        let mut again = Managed::new(
            dir.path(),
            "probe",
            &["PING.EXE", "ping.exe"],
            Arc::new(winops::RealHost),
        );
        assert_eq!(again.pid(), pid);
        assert_eq!(again.cmd, cmd);
        assert!(again.stop());
        assert!(!m.running());
        assert!(!dir.path().join("probe.pid.json").exists());
        assert!(m.tail(50).starts_with("# "));
    }
}
