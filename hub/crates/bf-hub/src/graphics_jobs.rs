//! Графика: подготовка пакетов из проверенных архивов и рендер Blender без окна. Python: hub_graphics.py, класс
//! `Graphics(hub_supervisor.Supervisor)` — `install`, `_install`, `render`, `_watch`, `stop_owner`, `stop_all`,
//! `_reserved_mb`, `status_owner` (часть про пакеты и задания).
//!
//! Пакеты: архив из `~/.blackfox/downloads` сверяется по SHA-256, распаковывается во временную папку внутри
//! папки графики (пределы числа и размера файлов, запрет небезопасных путей, ссылок и повторов), для draw.io
//! остаётся только статика с зафиксированным офлайн-режимом; готовая папка публикуется одним переименованием.
//! Рендер: сцена — данные (graphics_scene.rs), Blender запускается без оболочки в собственной группе процессов
//! (procs.rs), срок, режим «Игра» и выключатель безопасности снимают всё дерево; результат — проверенный PNG.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::archives::{ArcErr, ZipExtract};
use crate::graphics::{gerr, DRAW_EXT, MAX_IMAGE};
use crate::maps::{AppErr, Res};
use crate::procs::{Host, Job};

/// `ASSETS`: имя пакета → (путь в папке загрузок, SHA-256 архива).
const ASSETS: [(&str, &str, &str); 2] = [
    (
        "blender",
        "blender/blender-5.3.0-windows-x64.zip",
        "3ac567a63d59d9934f7b9213bfb27ba05760e1fb366f8f55c381573ec3eabfa8",
    ),
    (
        "drawio",
        "drawio/draw.war",
        "104ca6c64479a0306b9e0d6c53df1e6f76de287758bd616b1cb0d2c29ae95ac3",
    ),
];
const BLENDER_EXE: &str = "blender-5.3.0-windows-x64/blender.exe";
const INSTALL_FAILED: &str =
    "Распаковка не завершена: проверьте архив, свободное место и выключатель безопасности";

#[derive(Clone, Default)]
struct Install {
    state: String,
    progress: u64,
    error: String,
    cancelled: bool,
}

impl Install {
    /// `dict(self.installs[name])`.
    fn view(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("state".into(), json!(self.state));
        m.insert("progress".into(), json!(self.progress));
        m.insert("error".into(), json!(self.error));
        if self.cancelled {
            m.insert("cancelled".into(), json!(true));
        }
        m
    }
}

struct Rec {
    id: String,
    owner: String,
    state: String,
    error: String,
    child: Option<Child>,
    job: Option<Job>,
    output: PathBuf,
    deadline: Instant,
}

impl Rec {
    /// `_view(rec)`.
    fn view(&self) -> Value {
        json!({"id": self.id, "state": self.state, "error": self.error})
    }

    /// `Supervisor._stop(rec)`: снять дерево процессов; состояние — «stopped».
    fn stop(&mut self) {
        if let (Some(mut child), Some(mut job)) = (self.child.take(), self.job.take()) {
            crate::procs::stop(&mut child, &mut job);
        }
        self.state = "stopped".into();
    }
}

#[derive(Default)]
struct State {
    installs: Vec<(String, Install)>,
    records: Vec<Rec>,
}

impl State {
    fn install(&mut self, name: &str) -> Option<&mut Install> {
        self.installs
            .iter_mut()
            .find(|(n, _)| n == name)
            .map(|(_, s)| s)
    }

    /// `_reserved_mb()`: запас на рост идущего рендера (`ram_mb` 4096 минус уже занятое группой процессов) и
    /// 256 МБ на идущую распаковку.
    fn reserved_mb(&self) -> f64 {
        let mut reserve = 0.0;
        for rec in self.records.iter().filter(|r| r.state == "ready") {
            let used: u64 = rec
                .job
                .as_ref()
                .and_then(Job::pids)
                .unwrap_or_default()
                .into_iter()
                .filter_map(crate::procs::process_memory)
                .sum();
            reserve += (4096.0 - used as f64 / 1_048_576.0).max(0.0);
        }
        if self.installs.iter().any(|(_, s)| s.state == "installing") {
            reserve += 256.0;
        }
        reserve
    }
}

/// Подмена командной строки в тестах: (папка результата, argv Blender) → argv подставной программы.
#[cfg(test)]
type Launcher = Box<dyn Fn(&Path, Vec<String>) -> Vec<String> + Send + Sync>;

/// `Graphics`: пакеты и задания рендера одной папки графики.
pub struct Manager {
    pub root: PathBuf,
    host: Arc<dyn Host>,
    downloads: PathBuf,
    assets: Vec<(String, String, String)>,
    state: Mutex<State>,
    closed: AtomicBool,
    #[cfg(test)]
    launcher: Mutex<Option<Launcher>>,
}

/// `Path.home()`: в Windows — USERPROFILE (HOME Python там не читает), иначе HOMEDRIVE+HOMEPATH; в других
/// системах — HOME.
fn home_dir() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    if cfg!(windows) {
        if let Some(p) = var("USERPROFILE") {
            return PathBuf::from(p);
        }
        if let (Some(d), Some(p)) = (var("HOMEDRIVE"), var("HOMEPATH")) {
            let mut s = d;
            s.push(p);
            return PathBuf::from(s);
        }
    } else if let Some(p) = var("HOME") {
        return PathBuf::from(p);
    }
    PathBuf::from(".")
}

impl Manager {
    pub fn new(root: &Path, host: Arc<dyn Host>) -> Arc<Manager> {
        let assets = ASSETS
            .iter()
            .map(|(n, p, d)| (n.to_string(), p.to_string(), d.to_string()))
            .collect();
        Self::with_assets(
            root,
            host,
            home_dir().join(".blackfox").join("downloads"),
            assets,
        )
    }

    fn with_assets(
        root: &Path,
        host: Arc<dyn Host>,
        downloads: PathBuf,
        assets: Vec<(String, String, String)>,
    ) -> Arc<Manager> {
        let m = Arc::new(Manager {
            // `Path(root).resolve()`: без префикса `\\?\` — пути Blender, сценария и папки задания те же, что у Python
            root: PathBuf::from(crate::graphics_scene::plain_path(root)),
            host,
            downloads,
            assets,
            state: Mutex::default(),
            closed: AtomicBool::new(false),
            #[cfg(test)]
            launcher: Mutex::new(None),
        });
        let weak = Arc::downgrade(&m);
        let _ = std::thread::Builder::new()
            .name("graphics-watch".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(200));
                let Some(m) = weak.upgrade() else { return };
                if m.closed.load(Ordering::SeqCst) {
                    return;
                }
                m.watch();
            });
        m
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `Graphics.check()`.
    pub fn check(&self) -> Res<()> {
        if self.host.blocked() || self.closed.load(Ordering::SeqCst) {
            return Err(gerr("Действие остановлено выключателем безопасности"));
        }
        Ok(())
    }

    /// `_reserved_mb()` (для общего бюджета памяти).
    pub fn reserved_mb(&self) -> f64 {
        self.lock().reserved_mb()
    }

    /// Сведения о пакетах для `status_owner`: состояние распаковки и признак готовой папки.
    pub fn packages(&self) -> Map<String, Value> {
        let st = self.lock();
        let mut out = Map::new();
        for (name, _, _) in ASSETS {
            let mut m = st
                .installs
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, s)| s.view())
                .unwrap_or_default();
            m.insert("installed".into(), json!(self.root.join(name).is_dir()));
            out.insert(name.into(), Value::Object(m));
        }
        out
    }

    /// Задания владельца, запущенные этим хабом (`self.records` в `status_owner`), в порядке запуска.
    pub fn owner_jobs(&self, owner: &str) -> Vec<Value> {
        self.lock()
            .records
            .iter()
            .filter(|r| r.owner == owner)
            .map(Rec::view)
            .collect()
    }

    // ---- пакеты ----------------------------------------------------------------------------------------------

    /// `install(name)`.
    pub fn install(self: &Arc<Self>, name: &Value) -> Res<Value> {
        let Some(name) = name
            .as_str()
            .filter(|n| self.assets.iter().any(|(a, _, _)| a == n))
        else {
            return Err(gerr("Выберите Blender или draw.io"));
        };
        // `self.reserve()` — запас других программ — читается до своей блокировки: менеджер веб-приложений под
        // своей блокировкой спрашивает запас графики (обратный порядок блокировок)
        let others = self.host.reserved_mb();
        let mut st = self.lock();
        self.check()?;
        if st.installs.iter().any(|(_, s)| s.state == "installing") {
            return Err(gerr("Дождитесь окончания распаковки"));
        }
        if self.root.join(name).exists() {
            return Err(gerr("Пакет уже подготовлен"));
        }
        self.host
            .ensure(256.0 + st.reserved_mb() + others)
            .map_err(|e| AppErr::shown("BudgetError", e))?;
        let fresh = Install {
            state: "installing".into(),
            ..Default::default()
        };
        match st.install(name) {
            Some(s) => *s = fresh.clone(),
            None => st.installs.push((name.to_string(), fresh.clone())),
        }
        drop(st);
        let (me, name) = (self.clone(), name.to_string());
        let _ = std::thread::Builder::new()
            .name("graphics-install".into())
            .spawn(move || me.run_install(&name));
        Ok(Value::Object(fresh.view()))
    }

    fn check_install(&self, name: &str) -> Res<()> {
        self.check()?;
        if self.lock().install(name).is_some_and(|s| s.cancelled) {
            return Err(gerr("Распаковка остановлена"));
        }
        Ok(())
    }

    /// `_install(name)` в своём потоке: любой сбой — состояние «error», папка пакета не появляется.
    fn run_install(&self, name: &str) {
        let temp = self.root.join(format!(
            "install-{}",
            hex::encode(crate::util::random_bytes(4))
        ));
        let done = self.unpack(name, &temp);
        // как выход из `tempfile.TemporaryDirectory`: временная папка убирается до записи ошибки
        let _ = std::fs::remove_dir_all(&temp);
        if done.is_err() {
            if let Some(s) = self.lock().install(name) {
                s.state = "error".into();
                s.error = INSTALL_FAILED.into();
            }
            self.host.audit("graphics_install_error", name);
        }
    }

    fn unpack(&self, name: &str, temp: &Path) -> Res<()> {
        let (_, rel, digest) = self
            .assets
            .iter()
            .find(|(a, _, _)| a == name)
            .ok_or(AppErr::other("KeyError"))?;
        let source = self.downloads.join(rel);
        let mut hasher = Sha256::new();
        let mut f = std::fs::File::open(&source)?;
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            self.check_install(name)?;
            hasher.update(&buf[..n]);
        }
        drop(f);
        if hex::encode(hasher.finalize()) != *digest {
            return Err(gerr("SHA256 архива не совпадает. Распаковка отменена"));
        }
        std::fs::create_dir_all(&self.root)?;
        let zip_err = |e: ArcErr| {
            AppErr::other(if matches!(e, ArcErr::Os(_)) {
                "OSError"
            } else {
                "BadZipFile"
            })
        };
        let mut archive = ZipExtract::open(&source).map_err(zip_err)?;
        std::fs::create_dir(temp)?;
        let entries = archive.entries();
        let total: u64 = entries.iter().map(|e| e.size).sum();
        if entries.len() > 20000 || total > 2 * 1024 * 1024 * 1024 {
            return Err(gerr("Архив превышает предел распаковки"));
        }
        let files = temp.join("files");
        std::fs::create_dir(&files)?;
        let mut seen = std::collections::HashSet::new();
        let (mut done, total) = (0u64, total.max(1));
        for (i, info) in entries.iter().enumerate() {
            self.check_install(name)?;
            let parts = posix_parts(&info.name);
            if info.name.starts_with('/')
                || parts.iter().any(|p| unsafe_part(p))
                || (info.external_attr >> 16) & 0o170000 == 0o120000
            {
                return Err(gerr("Небезопасный путь в архиве"));
            }
            if info.name.ends_with('/') {
                continue;
            }
            let Some(file_name) = parts.last().copied() else {
                return Err(AppErr::other("OSError"));
            };
            if !seen.insert(parts.join("/").to_lowercase()) {
                return Err(gerr("Повторный файл в архиве"));
            }
            let upper = file_name.to_uppercase();
            let notice = ["LICENSE", "NOTICE", "COPYRIGHT"]
                .iter()
                .any(|p| upper.starts_with(p));
            if name == "drawio"
                && (matches!(parts[0], "WEB-INF" | "META-INF" | "connect")
                    || (!DRAW_EXT.contains(&py_suffix(file_name).to_lowercase().as_str())
                        && !notice)
                    || file_name.starts_with("service-worker"))
            {
                continue;
            }
            let mut dest = files.clone();
            for p in &parts {
                dest.push(p);
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)?;
            let mut failed: Option<AppErr> = None;
            let res = archive.stream(i, &mut |chunk| {
                let step = self
                    .check_install(name)
                    .and_then(|()| out.write_all(chunk).map_err(AppErr::from));
                if let Err(e) = step {
                    failed = Some(e);
                    return Err(ArcErr::Os("stopped".into()));
                }
                done += chunk.len() as u64;
                let progress = (done * 100 / total).min(99);
                if let Some(s) = self.lock().install(name) {
                    s.progress = progress;
                }
                Ok(())
            });
            if let Some(e) = failed {
                return Err(e);
            }
            res.map_err(zip_err)?;
        }
        if name == "drawio" {
            fix_drawio(&files)?;
        } else if !files.join(BLENDER_EXE).is_file() {
            return Err(gerr("В архиве отсутствует Blender"));
        }
        // публикация под блокировкой, как `with self.lock: check_install(); files.rename(...)`
        let mut st = self.lock();
        self.check()?;
        if st.install(name).is_some_and(|s| s.cancelled) {
            return Err(gerr("Распаковка остановлена"));
        }
        std::fs::rename(&files, self.root.join(name))?;
        if let Some(s) = st.install(name) {
            s.state = "done".into();
            s.progress = 100;
        }
        drop(st);
        self.host.audit("graphics_install_done", name);
        Ok(())
    }

    // ---- рендер ----------------------------------------------------------------------------------------------

    /// `executable()`.
    fn executable(&self) -> Res<PathBuf> {
        let path = self.root.join("blender").join(BLENDER_EXE);
        if !path.is_file() {
            return Err(gerr("Сначала нажмите «Подготовить Blender»"));
        }
        Ok(path)
    }

    /// `render(owner, scene)`.
    pub fn render(self: &Arc<Self>, owner: &str, scene: &Value) -> Res<Value> {
        let scene = crate::graphics_scene::scene_json(scene)?;
        // запас других программ — до своей блокировки (см. install)
        let others = self.host.reserved_mb();
        let mut st = self.lock();
        self.check()?;
        if st.records.iter().any(|r| r.state == "ready") {
            return Err(gerr(
                "Дождитесь текущего рендера: видеопамять общая с нейросетью",
            ));
        }
        // render_budget(scene, self.reserve() + self._reserved_mb())
        let snap = self.host.snapshot(true);
        self.host
            .ensure(4096.0 + others + st.reserved_mb())
            .map_err(|e| AppErr::shown("BudgetError", e))?;
        crate::graphics_scene::gpu_check(&scene, &snap, || self.host.games())?;
        let exe = self.executable()?;
        if owner.is_empty() {
            return Err(gerr("Войдите в хаб"));
        }
        let folder = self
            .root
            .join("users")
            .join(crate::maps::sha_hex(owner))
            .join("renders");
        if folder.exists() && std::fs::read_dir(&folder)?.count() >= 100 {
            return Err(gerr(
                "Достигнут предел 100 рендеров. Удалите ненужные результаты",
            ));
        }
        let ident = hex::encode(crate::util::random_bytes(16));
        let output = folder.join(&ident);
        std::fs::create_dir_all(&output)?;
        let runtime = self.root.join("jobs").join(&ident);
        std::fs::create_dir_all(&runtime)?;
        let script = runtime.join("scene.py");
        std::fs::write(&script, crate::graphics_scene::bpy_script(&scene, &output)?)?;
        let seconds = scene["seconds"].as_u64().unwrap_or(120);
        let mut rec = Rec {
            id: ident.clone(),
            owner: owner.to_string(),
            state: "ready".into(),
            error: String::new(),
            child: None,
            job: None,
            output,
            deadline: Instant::now() + Duration::from_secs(seconds),
        };
        let argv: Vec<String> = [
            exe.to_string_lossy().as_ref(),
            "-b",
            "--factory-startup",
            "--disable-autoexec",
            "--python-exit-code",
            "1",
            "--python",
            script.to_string_lossy().as_ref(),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let launched = self
            .launch(&mut rec, argv, &runtime)
            .and_then(|()| self.check());
        if let Err(e) = launched {
            rec.stop();
            rec.state = "error".into();
            rec.error = "Не удалось запустить Blender".into();
            st.records.push(rec);
            return Err(e);
        }
        let view = rec.view();
        st.records.push(rec);
        drop(st);
        self.host.audit("graphics_render", "Blender");
        Ok(view)
    }

    /// `Supervisor._launch(rec, argv)`: без оболочки, окружение без секретов, вывод не публикуется
    /// (`private_output`), процесс — в собственной группе до первого исполняемого им кода.
    fn launch(&self, rec: &mut Rec, argv: Vec<String>, cwd: &Path) -> Res<()> {
        if self.host.blocked() || self.closed.load(Ordering::SeqCst) || rec.state == "stopped" {
            return Err(AppErr::shown(
                "AppError",
                "Запуски остановлены выключателем безопасности",
            ));
        }
        #[cfg(test)]
        let argv = match self.launcher.lock().unwrap().as_ref() {
            Some(f) => f(&rec.output, argv),
            None => argv,
        };
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .env_clear()
            .envs(crate::toolbox::clean_env_pub())
            .env("JUPYTER_TOKEN", crate::util::new_token(32))
            .env_remove("PYTHONPATH")
            .env_remove("PYTHONHOME")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .current_dir(cwd);
        let (child, job) = Job::spawn(&mut cmd)?;
        rec.child = Some(child);
        rec.job = Some(job);
        Ok(())
    }

    /// Один проход `_watch()`: срок, режим «Игра», выключатель безопасности и завершение Blender.
    fn watch(&self) {
        let mut finished = false;
        {
            let mut st = self.lock();
            if !st.records.iter().any(|r| r.state == "ready") {
                return;
            }
            let blocked = self.host.blocked();
            let game = self.host.mode() == "game";
            for rec in st.records.iter_mut().filter(|r| r.state == "ready") {
                if blocked || game || Instant::now() >= rec.deadline {
                    rec.stop();
                    rec.error =
                        "Рендер остановлен: лимит времени, режим «Игра» или выключатель безопасности"
                            .into();
                    continue;
                }
                let code = match rec.child.as_mut().map(Child::try_wait) {
                    Some(Ok(Some(status))) => status.code(),
                    Some(Ok(None)) => continue,
                    _ => None,
                };
                rec.stop();
                let checked = (|| -> Res<()> {
                    if code != Some(0) {
                        return Err(gerr(
                            "Blender завершился с ошибкой. Проверьте сцену и доступность устройства",
                        ));
                    }
                    let image = rec.output.join("render.png");
                    if std::fs::metadata(&image)?.len() > MAX_IMAGE {
                        return Err(gerr("PNG больше 24 МБ"));
                    }
                    crate::graphics_xml::png_check(&std::fs::read(&image)?)?;
                    std::fs::write(
                        rec.output.join("done.json"),
                        crate::util::dumps(&json!({"id": rec.id})),
                    )?;
                    Ok(())
                })();
                match checked {
                    Ok(()) => {
                        rec.state = "done".into();
                        finished = true;
                    }
                    Err(_) => {
                        rec.state = "error".into();
                        rec.error = "Рендер не завершён или не создал допустимый PNG".into();
                    }
                }
            }
        }
        if finished {
            self.host.audit("graphics_render_done", "Blender");
        }
    }

    /// `stop_owner(owner, ident)`.
    pub fn stop_owner(&self, owner: &str, ident: &Value) -> Res<Value> {
        // `self.records.get(ident)`: список или словарь как ключ — TypeError (общий текст ошибки)
        if ident.is_array() || ident.is_object() {
            return Err(AppErr::other("TypeError"));
        }
        let mut st = self.lock();
        let rec = ident
            .as_str()
            .and_then(|id| st.records.iter_mut().find(|r| r.id == id))
            .filter(|r| r.owner == owner);
        let Some(rec) = rec else {
            return Err(gerr("Рендер не найден в вашей сессии"));
        };
        rec.stop();
        Ok(rec.view())
    }

    /// Удаление результата (`call('delete')`): идущий рендер владельца сначала снимается, запись забывается.
    pub fn forget(&self, owner: &str, ident: &str, path: &Path) -> Res<()> {
        let mut st = self.lock();
        if let Some(rec) = st
            .records
            .iter_mut()
            .find(|r| r.id == ident && r.owner == owner && r.state == "ready")
        {
            rec.stop();
        }
        std::fs::remove_dir_all(path)?;
        st.records.retain(|r| r.id != ident);
        Ok(())
    }

    /// `stop_all()`: выключатель безопасности — распаковка отменяется, рендер снимается.
    pub fn stop_all(&self) {
        let mut stopped = vec![];
        {
            let mut st = self.lock();
            for (_, s) in st.installs.iter_mut() {
                if s.state == "installing" {
                    s.cancelled = true;
                }
            }
            for rec in st.records.iter_mut().filter(|r| r.state == "ready") {
                rec.stop();
                stopped.push(rec.id.clone());
            }
        }
        for id in stopped {
            self.host.audit("webapp_stop", &id);
        }
    }

    /// `close()`.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.stop_all();
    }
}

/// `PurePosixPath(name).parts` без корня: пустые части и «.» выпадают.
fn posix_parts(name: &str) -> Vec<&str> {
    name.split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect()
}

/// Часть пути, которую нельзя создавать на диске Windows или которая выводит из папки.
fn unsafe_part(p: &str) -> bool {
    if p == ".." || p.contains(':') || p.contains('\\') || p.trim_end_matches([' ', '.']) != p {
        return true;
    }
    // (?i)(con|prn|aux|nul|com[1-9]|lpt[1-9])(\..*)?
    let stem = p.split('.').next().unwrap_or("").to_ascii_lowercase();
    let reserved = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    reserved && !p.contains('\n')
}

/// `PurePath.suffix`: расширение последней части, если точка не первая и не последняя.
fn py_suffix(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => &name[i..],
        _ => "",
    }
}

/// `Path.read_text(encoding='utf-8')`: строгий UTF-8, переводы строк приведены к `\n`.
fn read_text(path: &Path) -> Res<String> {
    let text =
        String::from_utf8(std::fs::read(path)?).map_err(|_| AppErr::other("UnicodeDecodeError"))?;
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// `Path.write_text(text, encoding='utf-8')`: в Windows перевод строки пишется как `\r\n`.
fn write_text(path: &Path, text: &str) -> Res<()> {
    let data = if cfg!(windows) {
        text.replace('\n', "\r\n")
    } else {
        text.to_string()
    };
    Ok(std::fs::write(path, data)?)
}

/// Офлайн-режим draw.io: своя конфигурация до загрузчика, параметры URL и hash не действуют.
fn fix_drawio(files: &Path) -> Res<()> {
    // Настройки загружаются до bootstrap; URL пользователя не может включить сеть и плагины.
    write_text(
        &files.join("blackfox-config.js"),
        "window.DRAWIO_CONFIG = {plugins: [], enablePlugins: false};\n\
         window.DRAWIO_BASE_URL = '/x/drawio/';\n\
         window.DRAWIO_VIEWER_URL = '/x/drawio/js/viewer.min.js';\n\
         window.EXPORT_URL = null;\n",
    )?;
    let index = read_text(&files.join("index.html"))?.replace(
        "<script src=\"js/bootstrap.js\">",
        "<script src=\"blackfox-config.js\"></script><script src=\"js/bootstrap.js\">",
    );
    write_text(&files.join("index.html"), &index)?;
    // PreConfig вызывается после bootstrap: сохраняем собственную конфигурацию.
    let pre = files.join("js/PreConfig.js");
    if pre.exists() {
        let text = read_text(&pre)?.replace(
            "window.DRAWIO_CONFIG = null;",
            "window.DRAWIO_CONFIG = {plugins: [], enablePlugins: false};",
        );
        write_text(&pre, &text)?;
    }
    let boot = files.join("js/bootstrap.js");
    let bootstrap = read_text(&boot)?;
    let marker = "// Global variable for desktop";
    let Some((_, tail)) = bootstrap.split_once(marker) else {
        return Err(gerr("Неизвестная версия загрузчика draw.io"));
    };
    let forced = json!({"offline": "1", "embed": "1", "proto": "json", "spin": "1", "lang": "ru", "local": "1",
        "plugins": "0", "gapi": "0", "db": "0", "od": "0", "gh": "0", "gl": "0", "tr": "0", "browser": "0",
        "pwa": "0", "noExitBtn": "1"});
    write_text(
        &boot,
        &format!(
            "/** Copyright (c) 2020-2025 JGraph Holdings Ltd, draw.io AG. Apache-2.0. */\n\
             // BlackFox: фиксированный офлайн-режим, без параметров URL и hash.\nvar urlParams = {};\n{marker}{tail}",
            crate::util::dumps(&forced)
        ),
    )
}

static MANAGERS: OnceLock<Mutex<HashMap<PathBuf, Arc<Manager>>>> = OnceLock::new();

/// `toolbox_graphics()`: один менеджер на папку графики хаба.
pub fn manager(root: &Path) -> Arc<Manager> {
    MANAGERS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(root.to_path_buf())
        .or_insert_with(|| Manager::new(root, Arc::new(crate::procs::HubHost)))
        .clone()
}

fn existing() -> Vec<Arc<Manager>> {
    MANAGERS
        .get()
        .map(|m| {
            m.lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// `_GRAPHICS.stop_all()` при включении выключателя безопасности: только если менеджер уже создан.
pub fn stop_all() {
    for m in existing() {
        m.stop_all();
    }
}

/// `_GRAPHICS._reserved_mb()` для общего бюджета памяти.
pub fn reserved_mb() -> f64 {
    existing().iter().map(|m| m.reserved_mb()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procs::TestHost;
    use base64::Engine as _;

    fn wait(check: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while !check() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(check());
    }

    /// Архив ZIP без сжатия (как `zipfile.ZipFile(path, 'w').writestr`), с верными CRC.
    pub fn zip_stored(files: &[(&str, &[u8])]) -> Vec<u8> {
        zip_with(files, 0, false)
    }

    /// ZIP: имена в UTF-8 (флаг 0x800), метод 0 или 8 (deflate), внешние атрибуты `attr`, создатель — Unix.
    fn zip_with(files: &[(&str, &[u8])], attr: u32, deflate: bool) -> Vec<u8> {
        let (mut out, mut central) = (vec![], vec![]);
        for (name, data) in files {
            let mut crc = flate2::Crc::new();
            crc.update(data);
            let body = if deflate {
                let mut z =
                    flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
                z.write_all(data).unwrap();
                z.finish().unwrap()
            } else {
                data.to_vec()
            };
            let offset = out.len() as u32;
            // общая часть локального заголовка и записи оглавления: от «версии для распаковки» до длины доп. поля
            let mut common = vec![];
            common.extend(20u16.to_le_bytes()); // версия для распаковки
            common.extend(0x800u16.to_le_bytes()); // имя в UTF-8
            common.extend((if deflate { 8u16 } else { 0 }).to_le_bytes());
            common.extend([0u8; 4]); // время и дата
            common.extend(crc.sum().to_le_bytes());
            common.extend((body.len() as u32).to_le_bytes());
            common.extend((data.len() as u32).to_le_bytes());
            common.extend((name.len() as u16).to_le_bytes());
            common.extend(0u16.to_le_bytes()); // длина доп. поля
            out.extend(b"PK\x03\x04");
            out.extend(&common);
            out.extend(name.as_bytes());
            out.extend(&body);
            central.extend(b"PK\x01\x02");
            central.extend([20u8, 3]); // создано: версия 2.0, Unix
            central.extend(&common);
            central.extend([0u8; 6]); // длина комментария, диск, внутренние атрибуты
            central.extend(attr.to_le_bytes());
            central.extend(offset.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let start = out.len() as u32;
        let n = files.len() as u16;
        out.extend(&central);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend(n.to_le_bytes());
        out.extend(n.to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(start.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    struct Env {
        _dir: tempfile::TempDir,
        host: Arc<TestHost>,
        manager: Arc<Manager>,
        downloads: PathBuf,
    }

    fn env_with(archive: &[u8], digest: Option<&str>) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let downloads = dir.path().join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::write(downloads.join("archive.zip"), archive).unwrap();
        let digest = digest
            .map(str::to_string)
            .unwrap_or_else(|| hex::encode(Sha256::digest(archive)));
        let host = Arc::new(TestHost::default());
        let manager = Manager::with_assets(
            &dir.path().join("graphics"),
            host.clone(),
            downloads.clone(),
            vec![("drawio".into(), "archive.zip".into(), digest)],
        );
        Env {
            _dir: dir,
            host,
            manager,
            downloads,
        }
    }

    fn install_state(m: &Manager) -> String {
        m.lock()
            .install("drawio")
            .map(|s| s.state.clone())
            .unwrap_or_default()
    }

    fn run_install(e: &Env) -> String {
        assert_eq!(
            e.manager.install(&json!("drawio")).unwrap()["state"],
            "installing"
        );
        wait(|| install_state(&e.manager) != "installing");
        install_state(&e.manager)
    }

    /// tests/test_hub_graphics.py::test_offline_install_static_only_and_hash
    #[test]
    fn offline_install_static_only_and_hash() {
        let files: Vec<(&str, &[u8])> = vec![
            ("index.html", b"<script src=\"js/bootstrap.js\"></script>"),
            (
                "js/bootstrap.js",
                b"evil URL parameters\n// Global variable for desktop\nvar ok=1;",
            ),
            ("js/PreConfig.js", b"window.DRAWIO_CONFIG = null;"),
            ("js/app.min.js", b"//app"),
            ("WEB-INF/web.xml", b"secret"),
            ("WEB-INF/lib/x.jar", b"java"),
            ("META-INF/x", b"meta"),
            ("connect/foo.js", b"cloud"),
            ("test.jsp", b"java"),
            ("service-worker.js", b"worker"),
            ("img/LICENSE", b"notice"),
        ];
        let e = env_with(&zip_stored(&files), None);
        assert_eq!(run_install(&e), "done");
        let base = e.manager.root.join("drawio");
        assert!(!base.join("WEB-INF").exists());
        assert!(!base.join("test.jsp").exists());
        assert!(!base.join("service-worker.js").exists());
        assert_eq!(
            std::fs::read_to_string(base.join("img/LICENSE")).unwrap(),
            "notice"
        );
        let boot = std::fs::read_to_string(base.join("js/bootstrap.js")).unwrap();
        assert!(!boot.contains("evil URL"));
        assert!(boot.contains("\"offline\": \"1\"") && boot.contains("\"plugins\": \"0\""));
        assert!(boot.contains("// Global variable for desktop") && boot.contains("var ok=1;"));
        assert!(std::fs::read_to_string(base.join("index.html"))
            .unwrap()
            .contains("blackfox-config.js"));
        assert!(std::fs::read_to_string(base.join("js/PreConfig.js"))
            .unwrap()
            .contains("enablePlugins: false"));
        let p = e.manager.packages();
        assert_eq!(p["drawio"]["installed"], true);
        assert_eq!(p["drawio"]["state"], "done");
        assert_eq!(p["drawio"]["progress"], 100);
        assert_eq!(p["blender"], json!({"installed": false}));
        assert!(e
            .host
            .audits
            .lock()
            .unwrap()
            .contains(&("graphics_install_done".into(), "drawio".into())));
        // временная папка распаковки убрана, повторная подготовка отклоняется
        let left: Vec<String> = std::fs::read_dir(&e.manager.root)
            .unwrap()
            .flatten()
            .map(|d| d.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["drawio"]);
        let again = e.manager.install(&json!("drawio")).unwrap_err();
        assert_eq!(again.msg, "Пакет уже подготовлен");
        assert!(e.manager.install(&json!("gimp")).is_err());
        assert!(e.manager.install(&Value::Null).is_err());
    }

    /// tests/test_hub_graphics.py::test_zip_slip_refuses (и ссылка, повтор, предел)
    #[test]
    fn zip_slip_refuses() {
        // обратная косая: zipfile в Windows читает её как разделитель (`_sanitize_filename`), в других системах
        // это знак имени — и такой путь отклоняется
        let backslash: &[&str] = if cfg!(windows) {
            &["..\\escape.js"]
        } else {
            &["a\\escape.js"]
        };
        let names = [
            "../escape.js",
            "C:/escape.js",
            "x:ads.js",
            "CON.js",
            "/abs.js",
            "dir /x.js",
            "x.js.",
        ];
        for name in names.iter().chain(backslash) {
            let files: Vec<(&str, &[u8])> = vec![
                ("index.html", b"<script src=\"js/bootstrap.js\"></script>"),
                ("js/bootstrap.js", b"// Global variable for desktop\n"),
                (name, b"bad"),
            ];
            let e = env_with(&zip_stored(&files), None);
            assert_eq!(run_install(&e), "error", "{name}");
            assert!(!e.manager.root.join("drawio").exists(), "{name}");
            assert!(!e.manager.root.join("escape.js").exists());
            assert_eq!(e.manager.packages()["drawio"]["error"], INSTALL_FAILED);
        }
        let good: Vec<(&str, &[u8])> = vec![
            ("index.html", b"<script src=\"js/bootstrap.js\"></script>"),
            ("js/bootstrap.js", b"// Global variable for desktop\n"),
        ];
        // символическая ссылка в архиве
        let e = env_with(&zip_with(&good, 0o120777 << 16, false), None);
        assert_eq!(run_install(&e), "error");
        // один и тот же файл дважды (без учёта регистра)
        let mut twice = good.clone();
        twice.push(("JS/Bootstrap.js", b"x"));
        let e = env_with(&zip_stored(&twice), None);
        assert_eq!(run_install(&e), "error");
        // без загрузчика известной версии пакет не публикуется
        let e = env_with(
            &zip_stored(&[("index.html", b"x"), ("js/bootstrap.js", b"unknown")]),
            None,
        );
        assert_eq!(run_install(&e), "error");
        // исправный архив проходит
        let e = env_with(&zip_stored(&good), None);
        assert_eq!(run_install(&e), "done");
        // Windows: «a\b.js» распаковывается внутрь пакета как a/b.js, как у Python
        if cfg!(windows) {
            let mut slash = good.clone();
            slash.push(("a\\b.js", b"x"));
            let e = env_with(&zip_stored(&slash), None);
            assert_eq!(run_install(&e), "done");
            assert!(e.manager.root.join("drawio/a/b.js").is_file());
        }
    }

    /// Настоящие пакеты сжаты deflate: файл больше куска распаковки и имя не в ASCII распаковываются байт в байт;
    /// неверный CRC-32 и заявленный размер больше предела — отказ; stop_all отменяет идущую распаковку.
    #[test]
    fn deflate_unicode_crc_limits_and_cancel() {
        let big: Vec<u8> = (0..3_000_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        let name = "js/большой.js";
        let files: Vec<(&str, &[u8])> = vec![
            ("index.html", b"<script src=\"js/bootstrap.js\"></script>"),
            ("js/bootstrap.js", b"// Global variable for desktop\n"),
            (name, &big),
        ];
        let archive = zip_with(&files, 0, true);
        let e = env_with(&archive, None);
        assert_eq!(run_install(&e), "done");
        assert_eq!(
            std::fs::read(e.manager.root.join("drawio").join(name)).unwrap(),
            big
        );
        assert_eq!(e.manager.packages()["drawio"]["progress"], 100);
        // запись оглавления: имя начинается через 46 байт от её начала, CRC-32 — через 16
        let at = archive
            .windows(name.len())
            .rposition(|w| w == name.as_bytes())
            .unwrap()
            - 46;
        let mut bad = archive.clone();
        bad[at + 16] ^= 0xff;
        let e = env_with(&bad, None);
        assert_eq!(run_install(&e), "error");
        assert!(!e.manager.root.join("drawio").exists());
        // заявленный размер файла больше предела 2 ГиБ
        let mut huge = archive.clone();
        huge[at + 24..at + 28].copy_from_slice(&u32::MAX.to_le_bytes());
        let e = env_with(&huge, None);
        assert_eq!(run_install(&e), "error");
        // выключатель безопасности отменяет распаковку: «cancelled», папка пакета не появляется
        let e = env_with(&archive, None);
        e.manager.install(&json!("drawio")).unwrap();
        e.manager.stop_all();
        wait(|| install_state(&e.manager) != "installing");
        let p = e.manager.packages();
        assert_eq!(p["drawio"]["state"], "error");
        assert_eq!(p["drawio"]["cancelled"], true);
        assert_eq!(p["drawio"]["installed"], false);
        // папка графики создаётся только после сверки SHA-256: отмена могла прийти раньше
        let left: Vec<String> = std::fs::read_dir(&e.manager.root)
            .map(|r| {
                r.flatten()
                    .map(|d| d.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        assert!(left.is_empty(), "{left:?}");
    }

    /// tests/test_hub_graphics.py::test_wrong_checksum_and_kill_install
    #[test]
    fn wrong_checksum_and_kill_install() {
        let archive = zip_stored(&[("index.html", b"x")]);
        let e = env_with(&archive, Some(&"0".repeat(64)));
        assert_eq!(run_install(&e), "error");
        assert!(!e.manager.root.join("drawio").exists());
        assert!(e
            .host
            .audits
            .lock()
            .unwrap()
            .contains(&("graphics_install_error".into(), "drawio".into())));
        e.host.blocked.store(true, Ordering::SeqCst);
        let err = e.manager.install(&json!("drawio")).unwrap_err();
        assert_eq!(err.kind, "GraphicsError");
        e.host.blocked.store(false, Ordering::SeqCst);
        // отказ бюджета памяти — BudgetError, распаковка не начинается
        *e.host.budget_error.lock().unwrap() = Some("Мало памяти".into());
        let err = e.manager.install(&json!("drawio")).unwrap_err();
        assert_eq!((err.kind, err.msg.as_str()), ("BudgetError", "Мало памяти"));
        assert_eq!(e.host.ensured.lock().unwrap().last(), Some(&256.0));
        assert_eq!(e.manager.reserved_mb(), 0.0);
        // повреждённый архив и отсутствующий файл
        *e.host.budget_error.lock().unwrap() = None;
        std::fs::remove_file(e.downloads.join("archive.zip")).unwrap();
        assert_eq!(run_install(&e), "error");
    }

    fn scene(extra: Value) -> Value {
        let mut s = json!({"objects": [{"type": "cube", "name": "Куб"}]});
        for (k, v) in extra.as_object().unwrap() {
            s[k.as_str()] = v.clone();
        }
        s
    }

    /// PNG 2×1 (как `hub_live.png(2, 1, …)`).
    fn tiny_png() -> Vec<u8> {
        let chunk = |tag: &[u8], data: &[u8]| {
            let mut c = (data.len() as u32).to_be_bytes().to_vec();
            c.extend(tag);
            c.extend(data);
            let mut crc = flate2::Crc::new();
            crc.update(tag);
            crc.update(data);
            c.extend(crc.sum().to_be_bytes());
            c
        };
        let mut ihdr = 2u32.to_be_bytes().to_vec();
        ihdr.extend(1u32.to_be_bytes());
        ihdr.extend([8, 6, 0, 0, 0]);
        let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
        z.write_all(&[0, 0, 0, 0, 255, 0, 0, 0, 255]).unwrap();
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend(chunk(b"IHDR", &ihdr));
        out.extend(chunk(b"IDAT", &z.finish().unwrap()));
        out.extend(chunk(b"IEND", &[]));
        out
    }

    /// Подставной Blender: настоящая командная строка проверяется, исполняется оболочка, которая ждёт `delay`
    /// секунд и кладёт в папку результата готовые файлы.
    fn fake_blender(
        e: &Env,
        delay: Arc<Mutex<u32>>,
        seen: Arc<Mutex<Vec<Vec<String>>>>,
    ) -> PathBuf {
        let exe = e.manager.root.join("blender").join(BLENDER_EXE);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"fake").unwrap();
        let stock = e.manager.root.join("stock");
        std::fs::create_dir_all(&stock).unwrap();
        std::fs::write(stock.join("render.png"), tiny_png()).unwrap();
        std::fs::write(stock.join("scene.blend"), b"BLENDER").unwrap();
        let exe2 = exe.clone();
        *e.manager.launcher.lock().unwrap() = Some(Box::new(move |output, argv| {
            assert_eq!(
                argv[..6],
                [
                    exe2.to_string_lossy().as_ref(),
                    "-b",
                    "--factory-startup",
                    "--disable-autoexec",
                    "--python-exit-code",
                    "1"
                ]
            );
            assert_eq!(argv[6], "--python");
            assert!(std::fs::read_to_string(&argv[7])
                .unwrap()
                .starts_with("import bpy, json, math\n"));
            seen.lock().unwrap().push(argv);
            let secs = *delay.lock().unwrap();
            if cfg!(windows) {
                vec![
                    "powershell".into(),
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                    format!(
                        "Start-Sleep -Seconds {secs}; Copy-Item -LiteralPath '{0}\\render.png','{0}\\scene.blend' -Destination '{1}'",
                        stock.display(),
                        output.display()
                    ),
                ]
            } else {
                vec![
                    "sh".into(),
                    "-c".into(),
                    format!(
                        "sleep {secs}; cp '{0}/render.png' '{0}/scene.blend' '{1}/'",
                        stock.display(),
                        output.display()
                    ),
                ]
            }
        }));
        exe
    }

    fn rec_state(m: &Manager, id: &str) -> String {
        m.lock()
            .records
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.state.clone())
            .unwrap_or_default()
    }

    /// tests/test_hub_graphics.py::test_blender_job_argv_result_timeout_and_halt
    #[test]
    fn blender_job_argv_result_timeout_and_halt() {
        let e = env_with(&zip_stored(&[]), None);
        let m = &e.manager;
        // без подготовленного Blender рендер не запускается, папка заданий не создаётся
        let err = m.render("a", &scene(json!({}))).unwrap_err();
        assert_eq!(err.msg, "Сначала нажмите «Подготовить Blender»");
        assert!(!m.root.join("jobs").exists());
        let delay = Arc::new(Mutex::new(0u32));
        let seen = Arc::new(Mutex::new(vec![]));
        fake_blender(&e, delay.clone(), seen.clone());
        let rec = m.render("a", &scene(json!({"save_blend": true}))).unwrap();
        assert_eq!(rec["state"], "ready");
        let ident = rec["id"].as_str().unwrap().to_string();
        assert_eq!(ident.len(), 32);
        wait(|| rec_state(m, &ident) == "done");
        let out = m
            .root
            .join("users")
            .join(crate::maps::sha_hex("a"))
            .join("renders")
            .join(&ident);
        assert!(std::fs::read(out.join("render.png"))
            .unwrap()
            .starts_with(b"\x89PNG"));
        assert_eq!(
            std::fs::read_to_string(out.join("done.json")).unwrap(),
            format!("{{\"id\": \"{ident}\"}}")
        );
        assert!(m.lock().records[0].job.is_none());
        assert_eq!(
            m.owner_jobs("a"),
            vec![json!({"id": ident, "state": "done", "error": ""})]
        );
        assert!(m.owner_jobs("b").is_empty());
        assert!(e
            .host
            .audits
            .lock()
            .unwrap()
            .contains(&("graphics_render_done".into(), "Blender".into())));
        // чужой владелец задание не останавливает
        assert!(m.stop_owner("b", &json!(ident)).is_err());
        assert!(m.stop_owner("a", &json!(7)).is_err());
        // срок: задание снимается вместе с деревом процессов
        *delay.lock().unwrap() = 30;
        let ident = m.render("a", &scene(json!({"seconds": 1}))).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(e.host.ensured.lock().unwrap().last(), Some(&4096.0));
        assert!(m.reserved_mb() > 0.0);
        // второй рендер одновременно не запускается
        let busy = m.render("a", &scene(json!({}))).unwrap_err();
        assert!(busy.msg.contains("Дождитесь текущего рендера"));
        wait(|| rec_state(m, &ident) == "stopped");
        assert!(m.lock().records[1].error.contains("лимит времени"));
        // выключатель безопасности
        let ident = m.render("a", &scene(json!({}))).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        e.host.blocked.store(true, Ordering::SeqCst);
        wait(|| rec_state(m, &ident) == "stopped");
        assert!(m.render("a", &scene(json!({}))).is_err());
        e.host.blocked.store(false, Ordering::SeqCst);
        // режим «Игра» снимает идущий рендер
        let ident = m.render("a", &scene(json!({}))).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        *e.host.mode.lock().unwrap() = "game".into();
        wait(|| rec_state(m, &ident) == "stopped");
        *e.host.mode.lock().unwrap() = String::new();
        // остановка владельцем и удаление идущего задания
        let ident = m.render("a", &scene(json!({}))).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            m.stop_owner("a", &json!(ident)).unwrap()["state"],
            "stopped"
        );
        let ident = m.render("a", &scene(json!({}))).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let path = m
            .root
            .join("users")
            .join(crate::maps::sha_hex("a"))
            .join("renders")
            .join(&ident);
        m.forget("a", &ident, &path).unwrap();
        assert!(!path.exists() && rec_state(m, &ident).is_empty());
        assert_eq!(seen.lock().unwrap().len(), 6);
        // stop_all: идущее задание снимается, запись остаётся
        let ident = m.render("a", &scene(json!({}))).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        m.stop_all();
        assert_eq!(rec_state(m, &ident), "stopped");
        m.close();
        assert!(m.render("a", &scene(json!({}))).is_err());
    }

    /// Blender вышел с ошибкой или не создал допустимый PNG — «error», done.json не появляется.
    #[test]
    fn failed_render_is_not_published() {
        let e = env_with(&zip_stored(&[]), None);
        let m = &e.manager;
        fake_blender(&e, Arc::new(Mutex::new(0)), Arc::new(Mutex::new(vec![])));
        std::fs::write(m.root.join("stock/render.png"), b"not a png").unwrap();
        let ident = m.render("a", &scene(json!({}))).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        wait(|| rec_state(m, &ident) == "error");
        let st = m.lock();
        assert_eq!(
            st.records[0].error,
            "Рендер не завершён или не создал допустимый PNG"
        );
        assert!(!st.records[0].output.join("done.json").exists());
    }

    /// tests/test_hub_graphics.py::test_gpu_game_vram_and_budget_refuse
    #[test]
    fn budget_refuses_before_any_launch() {
        let e = env_with(&zip_stored(&[]), None);
        let m = &e.manager;
        fake_blender(&e, Arc::new(Mutex::new(0)), Arc::new(Mutex::new(vec![])));
        *e.host.snapshot.lock().unwrap() = Some(json!({"mode": "game", "gpus": []}));
        assert!(m
            .render("a", &scene(json!({})))
            .unwrap_err()
            .msg
            .contains("Игра"));
        *e.host.snapshot.lock().unwrap() = Some(json!({"mode": "work", "gpus": [{"free": 1}]}));
        assert!(m
            .render("a", &scene(json!({})))
            .unwrap_err()
            .msg
            .contains("видеопамяти"));
        *e.host.budget_error.lock().unwrap() = Some("Мало памяти".into());
        let err = m
            .render("a", &scene(json!({"engine": "Cycles"})))
            .unwrap_err();
        assert_eq!(err.kind, "BudgetError");
        assert!(m.lock().records.is_empty());
        assert!(!m.root.join("jobs").exists());
        let _ = base64::engine::general_purpose::STANDARD.encode(b"");
    }

    #[test]
    fn path_parts_like_pure_posix_path() {
        assert_eq!(posix_parts("a//b/./c"), ["a", "b", "c"]);
        assert!(unsafe_part("..") && unsafe_part("x:y") && unsafe_part("a\\b"));
        assert!(unsafe_part("nul") && unsafe_part("COM1.txt") && unsafe_part("Lpt9"));
        assert!(unsafe_part("name.") && unsafe_part("name "));
        assert!(!unsafe_part("com0") && !unsafe_part("console.js") && !unsafe_part("lpt"));
        assert_eq!(py_suffix("a.tar.gz"), ".gz");
        assert_eq!(py_suffix(".hidden"), "");
        assert_eq!(py_suffix("name."), "");
    }
}
