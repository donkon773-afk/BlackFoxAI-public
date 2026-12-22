//! Освобождение памяти перед загрузкой модели (hub_toolbox/ramfree.py): кого не трогать, порядок шагов, отчёт.
//!
//! Шаги идут от мягкого к жёсткому: просьба закрыться, сжатие рабочих наборов, системные шаги. Движки моделей и
//! процессы, запустившие эту программу, не трогаются; когда памяти хватает модели, работа останавливается.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Value};

use crate::py;

pub const GB: u64 = 1 << 30;
pub const MB: u64 = 1 << 20;
const LEVELS: [&str; 3] = ["safe", "normal", "max"];
const CLOSE_WAIT: Duration = Duration::from_secs(8);
const MAX_NAMES: usize = 40;
pub const NEED_ADMIN: &str = "нужны права администратора";

/// Эти процессы программа закрывать отказывается, даже если их назвали: без них ломается система или сам хаб.
/// Последняя строка — программы самого BlackFox без Python (в Python-версии их закрывала запись `python`).
const NEVER_CLOSE: [&str; 41] = [
    "system", "system idle process", "registry", "memory compression", "secure system", "smss", "csrss", "wininit",
    "winlogon", "services", "lsass", "lsaiso", "svchost", "dwm", "explorer", "fontdrvhost", "sihost", "conhost",
    "cmd", "powershell", "pwsh", "python", "pythonw", "py", "python3", "tailscaled", "tailscale-ipn", "tailscale",
    "init", "systemd", "launchd", "kernel_task", "windowserver", "loginwindow", "sshd", "bash", "zsh", "sh",
    "bf-hub", "bf-agent", "bf-tray",
];

/// Память системы в байтах; None — система не сообщила.
#[derive(Clone, Copy, Default, Debug)]
pub struct Memory {
    pub total: u64,
    pub available: u64,
    pub commit_limit: Option<u64>,
    pub commit_free: Option<u64>,
    pub standby: Option<u64>,
    pub modified: Option<u64>,
    pub free: Option<u64>,
}

impl Memory {
    fn json(&self) -> Value {
        json!({"total": self.total, "available": self.available, "commit_limit": self.commit_limit,
            "commit_free": self.commit_free, "standby": self.standby, "modified": self.modified, "free": self.free})
    }

    /// `_memory_lines`.
    fn lines(&self) -> Vec<String> {
        let mut lines = vec![format!("Доступно {} из {}.", gb(self.available), gb(self.total))];
        let parts: Vec<String> =
            [("свободно", self.free), ("дисковый кэш", self.standby), ("ждёт записи на диск", self.modified)]
                .into_iter()
                .filter_map(|(label, v)| Some(format!("{label} {}", gb(v?))))
                .collect();
        if !parts.is_empty() {
            lines.push(format!("Из чего складывается: {}.", parts.join(", ")));
        }
        if let Some(free) = self.commit_free {
            let limit = self.commit_limit.unwrap_or(0);
            lines.push(format!("Запас вместе с файлом подкачки: {} из {}.", gb(free), gb(limit)));
        }
        lines
    }
}

#[derive(Clone, Debug)]
pub struct Process {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    /// Рабочий набор; None — процесс не открылся.
    pub rss: Option<u64>,
}

/// Системный шаг: ключ, название и уровень, с которого он выполняется.
pub struct Stage {
    pub key: &'static str,
    pub title: &'static str,
    pub level: &'static str,
}

/// Система, с которой работают шаги; тесты подставляют поддельную.
pub trait Backend {
    fn name(&self) -> &'static str;
    fn can_trim(&self) -> bool;
    fn is_admin(&self) -> bool;
    fn memory(&mut self) -> Result<Memory, String>;
    fn processes(&mut self) -> Result<Vec<Process>, String>;
    /// Вытеснить рабочий набор процесса; false — процесс не открылся.
    fn trim(&mut self, pid: u32) -> bool;
    /// Обычная просьба закрыться, без принуждения.
    fn request_close(&mut self, processes: &[Process]);
    fn stages(&self) -> &'static [Stage];
    /// Выполнить шаг: успех и примечание.
    fn run_stage(&mut self, key: &str) -> (bool, String);
    fn me(&self) -> u32 {
        std::process::id()
    }
    fn close_wait(&self) -> Duration {
        CLOSE_WAIT
    }
}

/// `str.strip()`: к пробелам Python относит и U+001C…U+001F.
fn strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// Имя процесса для сравнения: без пути, без .exe, в нижнем регистре.
pub fn norm_name(name: &str) -> String {
    let name = strip(name).trim_matches('"').rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    name.strip_suffix(".exe").map(String::from).unwrap_or(name)
}

/// «chrome.exe, Discord» → `[chrome, discord]`.
pub fn parse_names(value: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = vec![];
    for item in value.split([',', ';', '\n']).map(strip).filter(|x| !x.is_empty()) {
        let good = |c: char| c.is_alphanumeric() || "_ .-+()".contains(c);
        if item.chars().count() > 80 || !item.chars().all(good) {
            return Err(format!(
                "Неверное имя программы: «{}». Допустимы буквы, цифры, пробел, точка, дефис",
                py::clip(item, 40)
            ));
        }
        let name = norm_name(item);
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    if out.len() > MAX_NAMES {
        return Err(format!("Слишком много имён программ: не больше {MAX_NAMES}"));
    }
    Ok(out)
}

/// Движки моделей: их память — уже загруженные веса, вытеснять её в подкачку нельзя.
fn is_engine(name: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        let names = r"(?i)llama|ollama|kobold|vllm|sglang|exllama|tabbyapi|mlx_lm|text-generation|lm[ _-]?studio|^lms$";
        Regex::new(names).expect("движки")
    });
    re.is_match(&norm_name(name))
}

/// Сам процесс и все, кто его запустил: хаб или агент, который ждёт ответа, тормозить незачем.
fn ancestors(processes: &[Process], me: u32) -> HashSet<u32> {
    let parents: HashMap<u32, u32> = processes.iter().map(|p| (p.pid, p.ppid)).collect();
    let mut chain = HashSet::new();
    let mut pid = me;
    while pid != 0 && chain.insert(pid) {
        pid = parents.get(&pid).copied().unwrap_or(0);
    }
    chain
}

// ---- картина памяти ------------------------------------------------------------------------------------------

pub struct Status {
    platform: &'static str,
    admin: bool,
    can_trim: bool,
    memory: Memory,
    other_programs: u64,
    engines: Vec<Process>,
    /// Самые большие процессы и пометка.
    pub top: Vec<(Process, &'static str)>,
}

pub fn status(be: &mut dyn Backend, top: usize) -> Result<Status, String> {
    let processes = be.processes()?;
    let protected = ancestors(&processes, be.me());
    let mut rows: Vec<Process> = processes.into_iter().filter(|p| p.rss.unwrap_or(0) > 0).collect();
    rows.sort_by_key(|p| std::cmp::Reverse(p.rss));
    let outside = |p: &&Process| !protected.contains(&p.pid) && !matches!(p.pid, 0 | 4) && !is_engine(&p.name);
    let mark = |p: &Process| match () {
        _ if is_engine(&p.name) => "движок модели",
        _ if protected.contains(&p.pid) => "эта программа",
        _ => "",
    };
    Ok(Status {
        platform: be.name(),
        admin: be.is_admin(),
        can_trim: be.can_trim(),
        memory: be.memory()?,
        other_programs: rows.iter().filter(outside).filter_map(|p| p.rss).sum(),
        engines: rows.iter().filter(|p| is_engine(&p.name)).cloned().collect(),
        top: rows.iter().take(top.max(1)).map(|p| (p.clone(), mark(p))).collect(),
    })
}

impl Status {
    pub fn json(&self) -> Value {
        let row = |p: &Process| json!({"name": p.name, "pid": p.pid, "rss": p.rss});
        let top = self.top.iter().map(|(p, kind)| {
            let mut v = row(p);
            v["kind"] = json!(kind);
            v
        });
        json!({"platform": self.platform, "admin": self.admin, "can_trim": self.can_trim,
            "memory": self.memory.json(), "other_programs": self.other_programs,
            "engines": self.engines.iter().map(row).collect::<Vec<_>>(), "top": top.collect::<Vec<_>>()})
    }

    /// `status_text`.
    pub fn text(&self) -> String {
        let mut lines = self.memory.lines();
        lines.push(if self.can_trim {
            format!(
                "Другие программы держат в памяти {} — это верхняя граница того, что можно вытеснить в подкачку.",
                gb(self.other_programs)
            )
        } else {
            format!(
                "{} сама отдаёт дисковый кэш моделям; вытеснять память чужих программ здесь нечем.",
                self.platform
            )
        });
        if !self.engines.is_empty() {
            let sum = self.engines.iter().filter_map(|p| p.rss).sum();
            lines.push(format!("Движки моделей занимают {} — их освобождение не трогает.", gb(sum)));
        }
        let admin = if self.admin { "есть" } else { "нет — системные шаги будут пропущены" };
        lines.push(format!("Права администратора: {admin}."));
        lines.join("\n")
    }
}

// ---- освобождение --------------------------------------------------------------------------------------------

/// Проверенная просьба об освобождении.
#[derive(Debug)]
pub struct Want {
    level: usize,
    need: u64,
    keep: Vec<String>,
    close: Vec<String>,
    engines: bool,
}

impl Want {
    /// need_gb > 0 — остановиться, как только доступной памяти хватает модели.
    pub fn new(level: &str, need_gb: f64, keep: &str, close: &str, engines: bool) -> Result<Self, String> {
        let level = LEVELS.iter().position(|l| *l == level).ok_or("Уровень: safe, normal или max")?;
        if !(0.0..=4096.0).contains(&need_gb) {
            return Err("Нужная модели память: от 0 до 4096 ГБ".into());
        }
        let need = (need_gb * GB as f64) as u64;
        Ok(Want { level, need, keep: parse_names(keep)?, close: parse_names(close)?, engines })
    }
}

struct Closed {
    name: String,
    state: &'static str,
    rss: Option<u64>,
    note: &'static str,
}

pub struct Trimmed {
    pub name: String,
    pub pid: u32,
    pub before: u64,
    pub after: u64,
}

impl Trimmed {
    pub fn gain(&self) -> u64 {
        self.before.saturating_sub(self.after)
    }
}

pub struct Trim {
    trimmed: usize,
    denied: usize,
    kept: usize,
    kept_engines: usize,
    bytes: u64,
    pub top: Vec<Trimmed>,
}

struct StageDone {
    key: &'static str,
    title: &'static str,
    ok: bool,
    note: String,
    gain: i64,
}

pub struct Freed {
    platform: &'static str,
    admin: bool,
    level: &'static str,
    need: u64,
    before: Memory,
    closed: Vec<Closed>,
    pub trim: Option<Trim>,
    stages: Vec<StageDone>,
    stopped_early: bool,
    after: Memory,
}

fn close_programs(be: &mut dyn Backend, names: &[String]) -> Result<Vec<Closed>, String> {
    let processes = be.processes()?;
    let protected = ancestors(&processes, be.me());
    let mut report = vec![];
    let mut asked: Vec<(&String, u64)> = vec![];
    for name in names {
        let row = |state, note| Closed { name: name.clone(), state, rss: None, note };
        if NEVER_CLOSE.contains(&name.as_str()) || is_engine(name) {
            report.push(row("refused", "системный процесс или движок модели — не закрывается"));
            continue;
        }
        let ours = |p: &&Process| norm_name(&p.name) == *name && !protected.contains(&p.pid);
        let found: Vec<Process> = processes.iter().filter(ours).cloned().collect();
        if found.is_empty() {
            report.push(row("absent", "не запущена"));
            continue;
        }
        asked.push((name, found.iter().filter_map(|p| p.rss).sum()));
        be.request_close(&found);
    }
    let deadline = Instant::now() + be.close_wait();
    let mut alive: HashSet<String> = asked.iter().map(|x| x.0.clone()).collect();
    while !alive.is_empty() {
        let now: HashSet<String> = be.processes()?.iter().map(|p| norm_name(&p.name)).collect();
        alive = asked.iter().map(|x| x.0).filter(|n| now.contains(*n)).cloned().collect();
        if alive.is_empty() || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    for (name, rss) in asked {
        let (state, note) = if alive.contains(name) {
            ("alive", "не закрылась: ждёт ответа (например, о сохранении) или работает без окна")
        } else {
            ("closed", "закрыта")
        };
        report.push(Closed { name: name.clone(), state, rss: Some(rss), note });
    }
    Ok(report)
}

fn trim(be: &mut dyn Backend, keep: &[String], engines: bool) -> Result<Trim, String> {
    let processes = be.processes()?;
    let protected = ancestors(&processes, be.me());
    let (mut targets, mut kept, mut kept_engines) = (vec![], 0, 0);
    for p in processes {
        let name = norm_name(&p.name);
        if matches!(p.pid, 0 | 4) || protected.contains(&p.pid) || keep.contains(&name) {
            kept += 1;
        } else if !engines && is_engine(&name) {
            kept_engines += 1;
        } else {
            targets.push(p);
        }
    }
    targets.sort_by_key(|p| std::cmp::Reverse(p.rss.unwrap_or(0)));
    let all = targets.len();
    targets.retain(|p| be.trim(p.pid));
    let after: HashMap<u32, Option<u64>> = be.processes()?.into_iter().map(|p| (p.pid, p.rss)).collect();
    let mut top: Vec<Trimmed> = targets
        .into_iter()
        .map(|p| Trimmed {
            before: p.rss.unwrap_or(0),
            after: after.get(&p.pid).copied().flatten().unwrap_or(0),
            pid: p.pid,
            name: p.name,
        })
        .collect();
    top.sort_by_key(|r| std::cmp::Reverse(r.gain()));
    let (trimmed, bytes) = (top.len(), top.iter().map(Trimmed::gain).sum());
    top.truncate(15);
    Ok(Trim { trimmed, denied: all - trimmed, kept, kept_engines, bytes, top })
}

pub fn free(be: &mut dyn Backend, want: &Want) -> Result<Freed, String> {
    let before = be.memory()?;
    let need = want.need;
    let mut done = Freed {
        platform: be.name(),
        admin: be.is_admin(),
        level: LEVELS[want.level],
        need,
        before,
        closed: vec![],
        trim: None,
        stages: vec![],
        stopped_early: false,
        after: before,
    };
    let enough = |be: &mut dyn Backend| Ok::<bool, String>(need > 0 && be.memory()?.available >= need);
    if !want.close.is_empty() {
        done.closed = close_programs(be, &want.close)?;
    }
    if enough(be)? {
        done.stopped_early = true;
    } else {
        if be.can_trim() {
            done.trim = Some(trim(be, &want.keep, want.engines)?);
        }
        for stage in be.stages() {
            if !LEVELS[..=want.level].contains(&stage.level) {
                continue;
            }
            if enough(be)? {
                done.stopped_early = true;
                break;
            }
            let was = be.memory()?.available;
            let (ok, note) = be.run_stage(stage.key);
            let gain = if ok { be.memory()?.available as i64 - was as i64 } else { 0 };
            done.stages.push(StageDone { key: stage.key, title: stage.title, ok, note, gain });
        }
    }
    done.after = be.memory()?;
    Ok(done)
}

// ---- отчёт ---------------------------------------------------------------------------------------------------

fn gb(value: u64) -> String {
    format!("{:.1} ГБ", value as f64 / GB as f64).replace('.', ",")
}

/// Малые величины — в мегабайтах: «+0,0 ГБ» ничего не говорит.
pub fn size(value: u64) -> String {
    if value >= GB {
        gb(value)
    } else {
        format!("{} МБ", (value as f64 / MB as f64).round_ties_even())
    }
}

impl Freed {
    fn freed(&self) -> i64 {
        self.after.available as i64 - self.before.available as i64
    }

    fn enough(&self) -> Option<bool> {
        (self.need > 0).then_some(self.after.available >= self.need)
    }

    pub fn json(&self) -> Value {
        let closed = self.closed.iter().map(|c| match c.rss {
            Some(rss) => json!({"name": c.name, "state": c.state, "rss": rss, "note": c.note}),
            None => json!({"name": c.name, "state": c.state, "note": c.note}),
        });
        let trim = self.trim.as_ref().map(|t| {
            let top = t.top.iter().map(|r| {
                json!({"name": r.name, "pid": r.pid, "before": r.before, "after": r.after, "gain": r.gain()})
            });
            json!({"trimmed": t.trimmed, "denied": t.denied, "kept": t.kept, "kept_engines": t.kept_engines,
                "bytes": t.bytes, "top": top.collect::<Vec<_>>()})
        });
        let stages = self
            .stages
            .iter()
            .map(|s| json!({"key": s.key, "title": s.title, "ok": s.ok, "note": s.note, "gain": s.gain}));
        json!({"platform": self.platform, "admin": self.admin, "level": self.level, "need": self.need,
            "before": self.before.json(), "closed": closed.collect::<Vec<_>>(), "trim": trim,
            "stages": stages.collect::<Vec<_>>(), "stopped_early": self.stopped_early, "after": self.after.json(),
            "freed": self.freed(), "enough": self.enough()})
    }

    pub fn report(&self) -> String {
        let (after, need) = (&self.after, self.need);
        let mut lines = vec![if self.freed() >= MB as i64 {
            format!(
                "Освобождено {}: было доступно {}, стало {} из {}.",
                size(self.freed() as u64),
                gb(self.before.available),
                gb(after.available),
                gb(after.total)
            )
        } else {
            format!("Доступная память не выросла: {} из {}.", gb(after.available), gb(after.total))
        }];
        if need > 0 {
            lines.push(match after.available.checked_sub(need) {
                Some(rest) => format!("Модели нужно {} — хватает, запас {}.", gb(need), gb(rest)),
                None => format!("Модели нужно {} — не хватает {}.", gb(need), gb(need - after.available)),
            });
            if let Some(commit) = after.commit_free.filter(|c| *c < need) {
                lines.push(format!(
                    "Запас вместе с файлом подкачки — {}: загрузка без mmap не пройдёт, увеличьте файл подкачки \
                     или загружайте модель с mmap.",
                    gb(commit)
                ));
            }
        }
        if self.stopped_early {
            lines.push("Памяти хватило раньше, оставшиеся шаги не выполнялись.".into());
        }
        lines.extend(self.closed.iter().map(|c| format!("Программа {}: {}.", c.name, c.note)));
        if let Some(t) = &self.trim {
            let mut skipped = vec![];
            if t.kept_engines > 0 {
                skipped.push(format!("движков моделей — {}", t.kept_engines));
            }
            if t.denied > 0 {
                let who = if self.admin { "защищённых системой" } else { "недоступных без прав администратора" };
                skipped.push(format!("{who} — {}", t.denied));
            }
            let tail =
                if skipped.is_empty() { String::new() } else { format!(" (не тронуто: {})", skipped.join(", ")) };
            lines.push(format!(
                "Рабочие наборы: сжато процессов — {}, вытеснено {}{tail}.",
                t.trimmed,
                size(t.bytes)
            ));
        }
        for s in &self.stages {
            lines.push(if !s.ok {
                format!("{}: пропущено — {}.", s.title, s.note)
            } else {
                let gain =
                    if s.gain >= MB as i64 { format!("+{}", size(s.gain as u64)) } else { "без прибавки".into() };
                let note = if s.note.is_empty() { String::new() } else { format!(" ({})", s.note) };
                format!("{}: {gain}{note}.", s.title)
            });
        }
        if !self.admin {
            let mut tail = "Запуск без прав администратора: системные шаги пропущены.".to_string();
            if self.trim.as_ref().is_some_and(|t| t.bytes > 0) {
                tail += " Вытесненные страницы пока ждут записи на диск — система допишет их сама, когда модель \
                         начнёт занимать память.";
            }
            lines.push(tail);
        }
        if self.stages.iter().any(|s| s.ok && matches!(s.key, "standby" | "drop_caches" | "purge")) {
            lines.push(
                "Дисковый кэш сброшен: если файл модели уже был в кэше, первая загрузка прочитает его с диска заново."
                    .into(),
            );
        }
        lines.join("\n")
    }
}
