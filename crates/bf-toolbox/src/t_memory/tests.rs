//! Порядок шагов, защита процессов и закрытие программ проверяются на поддельной системе (как в
//! tests/test_toolbox_memory.py): настоящие процессы не сжимаются и не закрываются. `fake.json` — ответы Python-версии
//! на той же поддельной системе. Живая проверка сжимает только дочерний процесс самого теста.

use std::time::Duration;

use serde_json::{json, Value};

use super::ramfree::{norm_name, parse_names, size, Backend, Memory, Process, Stage, GB, MB, NEED_ADMIN};
use super::*;
use crate::Args;

const ME: u32 = 60;

/// Сжатие переносит 90 % памяти процесса в «изменённые»; шаг modified делает их доступными.
struct Fake {
    available: u64,
    modified: u64,
    admin: bool,
    closable: Vec<String>,
    procs: Vec<Process>,
    trimmed: Vec<u32>,
    ran: Vec<String>,
    asked: Vec<u32>,
}

impl Fake {
    fn new(options: &Value) -> Self {
        let row = |pid, ppid, name: &str, rss| Process { pid, ppid, name: name.into(), rss: Some(rss) };
        let closable = options["closable"].as_array();
        Fake {
            available: (options["available_gb"].as_f64().unwrap_or(4.0) * GB as f64) as u64,
            modified: 0,
            admin: options["admin"].as_bool().unwrap_or(true),
            closable: closable.map_or(vec!["chrome".into()], |c| c.iter().map(crate::py::py_str).collect()),
            procs: vec![
                row(4, 0, "System", GB),
                row(50, 1, "hub_python.exe", GB),
                row(ME, 50, "python.exe", GB / 10),
                row(100, 1, "chrome.exe", 4 * GB),
                row(101, 1, "Discord.exe", 2 * GB),
                row(102, 1, "game.exe", 6 * GB),
                row(200, 1, "llama-server.exe", 8 * GB),
                row(201, 1, "LM Studio.exe", GB),
                row(300, 1, "locked.exe", GB),
            ],
            trimmed: vec![],
            ran: vec![],
            asked: vec![],
        }
    }
}

impl Backend for Fake {
    fn name(&self) -> &'static str {
        "Fake"
    }
    fn can_trim(&self) -> bool {
        true
    }
    fn is_admin(&self) -> bool {
        self.admin
    }
    fn memory(&mut self) -> Result<Memory, String> {
        Ok(Memory {
            total: 32 * GB,
            available: self.available,
            commit_limit: Some(64 * GB),
            commit_free: Some(20 * GB),
            standby: Some(2 * GB),
            modified: Some(self.modified),
            free: Some(GB),
        })
    }
    fn processes(&mut self) -> Result<Vec<Process>, String> {
        Ok(self.procs.clone())
    }
    fn trim(&mut self, pid: u32) -> bool {
        if pid == 300 {
            return false;
        }
        let rss = self.procs.iter_mut().find(|p| p.pid == pid).unwrap().rss.as_mut().unwrap();
        self.modified += *rss * 9 / 10;
        *rss /= 10;
        self.trimmed.push(pid);
        true
    }
    fn request_close(&mut self, processes: &[Process]) {
        for p in processes {
            self.asked.push(p.pid);
            if self.closable.contains(&norm_name(&p.name)) {
                self.available += p.rss.unwrap();
                self.procs.retain(|x| x.pid != p.pid);
            }
        }
    }
    fn stages(&self) -> &'static [Stage] {
        &[
            Stage { key: "file_cache", title: "Системный файловый кэш", level: "normal" },
            Stage { key: "modified", title: "Запись изменённых страниц", level: "normal" },
            Stage { key: "standby", title: "Весь список ожидания", level: "max" },
            Stage { key: "combine", title: "Объединение страниц", level: "max" },
        ]
    }
    fn run_stage(&mut self, key: &str) -> (bool, String) {
        self.ran.push(key.into());
        if !self.admin {
            return (false, NEED_ADMIN.into());
        }
        match key {
            "modified" => self.available += std::mem::take(&mut self.modified),
            "file_cache" => self.available += GB / 2,
            "combine" => self.available += GB / 4,
            _ => {}
        }
        (true, String::new())
    }
    fn me(&self) -> u32 {
        ME
    }
    fn close_wait(&self) -> Duration {
        Duration::ZERO
    }
}

fn checked(tool: &str, args: &Value) -> Args {
    let args = crate::catalog::args_from(args.as_object().unwrap());
    crate::catalog::validate(crate::catalog::get_tool(tool).unwrap(), &args).unwrap()
}

#[test]
fn fake_system_answers_match_python() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("fake.json")).unwrap();
    assert!(cases.len() >= 30);
    for c in &cases {
        let mut fake = Fake::new(&c["sys"]);
        let values = checked(c["tool"].as_str().unwrap(), &c["args"]);
        let a = A(&values);
        let done = match c["tool"].as_str() {
            Some("system.memory") => memory(&mut fake, &a),
            _ => wanted(&a).and_then(|w| free_memory(&mut fake, &w)),
        };
        let mut got = match done {
            Ok(r) => json!({"text": r.text, "data": r.data, "table": r.table.map(|t| t.1)}),
            Err(e) => json!({"error": e}),
        };
        got["trimmed"] = json!(fake.trimmed);
        got["ran"] = json!(fake.ran);
        got["asked"] = json!(fake.asked);
        assert_eq!(got, c["want"], "{} {}", c["title"], c["args"]);
    }
}

/// Программы самого BlackFox без Python закрыть нельзя, как раньше нельзя было закрыть python.exe.
#[test]
fn blackfox_programs_are_never_closed() {
    for name in ["bf-hub.exe", "BF-Agent", "bf-tray", "csrss.exe"] {
        let mut fake = Fake::new(&json!({}));
        fake.procs.push(Process { pid: 900, ppid: 1, name: name.into(), rss: Some(GB) });
        let values = checked("system.free_memory", &json!({"level": "safe", "close": name}));
        let r = free_memory(&mut fake, &wanted(&A(&values)).unwrap()).unwrap();
        assert_eq!(r.data["closed"][0]["state"], "refused", "{name}");
        assert!(fake.asked.is_empty());
    }
}

#[test]
fn bad_level_and_need_are_rejected() {
    use super::ramfree::Want;
    assert_eq!(Want::new("turbo", 0.0, "", "", false).unwrap_err(), "Уровень: safe, normal или max");
    for need in [-1.0, 99999.0, f64::NAN] {
        assert_eq!(Want::new("safe", need, "", "", false).unwrap_err(), "Нужная модели память: от 0 до 4096 ГБ");
    }
}

#[test]
fn names_and_sizes() {
    assert_eq!(parse_names("Chrome.EXE; Discord.exe\n chrome, ").unwrap(), ["chrome", "discord"]);
    assert_eq!(norm_name("/Applications/LM Studio.app/Contents/MacOS/LM Studio"), "lm studio");
    assert_eq!(norm_name(" \"C:\\x\\A.EXE\" "), "a");
    assert_eq!((size(300 * MB).as_str(), size(3 * GB / 2).as_str()), ("300 МБ", "1,5 ГБ"));
}

#[test]
fn unix_reports_are_parsed() {
    use super::backend::{parse_meminfo, parse_proc_status, parse_ps, parse_vm_stat};
    let m = parse_meminfo(
        "MemTotal: 16000000 kB\nMemFree: 1000000 kB\nMemAvailable: 9000000 kB\nBuffers: 100000 kB\nCached: 7000000 kB\n\
         SwapTotal: 4000000 kB\nSwapFree: 3000000 kB\nDirty: 2000 kB\nSReclaimable: 300000 kB\nHugePages_Total: 0\n",
    );
    assert_eq!((m.total, m.available), (16_000_000 * 1024, 9_000_000 * 1024));
    assert_eq!((m.standby, m.commit_free), (Some(7_400_000 * 1024), Some(12_000_000 * 1024)));
    let m = parse_vm_stat(
        "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free: 1000.\nPages active: 5000.\n\
         Pages inactive: 2000.\nPages speculative: 500.\nPages purgeable: 100.\n",
        16 * GB,
    );
    assert_eq!((m.free, m.available), (Some(1000 * 16384), 3600 * 16384));
    let p = parse_proc_status(7, "Name:\tmy app\nPPid:\t3\nVmRSS:\t  20 kB\n");
    assert_eq!((p.name.as_str(), p.ppid, p.rss), ("my app", 3, Some(20480)));
    let list = parse_ps("  1     0  2048 /sbin/launchd\n 77 1 10 /Applications/LM Studio.app/x y\nмусор\n");
    assert_eq!((list.len(), list[1].name.as_str(), list[1].rss), (2, "/Applications/LM Studio.app/x y", Some(10240)));
}

#[cfg(windows)]
#[test]
fn windows_reads_memory_and_processes() {
    let mut be = backend::system().unwrap();
    let m = be.memory().unwrap();
    assert!(0 < m.available && m.available <= m.total && m.commit_limit.unwrap() >= m.total);
    let mine: Vec<Process> = be.processes().unwrap().into_iter().filter(|p| p.pid == std::process::id()).collect();
    assert!(mine.len() == 1 && mine[0].rss.unwrap() > MB && mine[0].name.to_lowercase().contains("bf_toolbox"));
}

#[cfg(windows)]
#[test]
fn windows_trim_shrinks_working_set_of_own_child() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};
    // cmd ждёт следующую команду из канала и сам ничего не делает
    let mut child = Command::new("cmd").args(["/q", "/d", "/k"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.as_mut().unwrap().write_all(b"echo ready\r\n").unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap()); // канал открыт до конца: иначе cmd ругается на него
    let ready = out.by_ref().lines().map_while(Result::ok).any(|l| l.contains("ready"));
    let before = backend::windows::rss(child.id()).unwrap();
    let done = backend::system().unwrap().trim(child.id());
    let after = backend::windows::rss(child.id()).unwrap();
    let alive = child.try_wait().unwrap().is_none();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(ready && done && alive, "процесс жив: память вытеснена, а не отнята");
    assert!(before > MB && after < before / 2, "{before} → {after}");
}
