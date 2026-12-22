//! Реестр рабочих папок и сессий разработки (code_manager.py): создание worktree, слияние, удаление;
//! выпуск исходников сессии (release_bundle.py: files, fingerprint, prepare, load_artifact).
//!
//! Файлы те же, что у Python: `data/code/workspaces.json`, `data/code/sessions.json` (json, indent=1), worktree
//! сессий — `data/code/worktrees/<id>`, выпуски — `data/code/releases/<id>/`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde_json::{json, Map, Value};

use crate::code_ws::{
    canon, cerr, clean_rel, is_secret_name, sha_hex, CResult, CodeError, Git, GitOpts, RunGate,
    Session, BRANCH_PREFIX, FORBIDDEN_ROOTS, HIDDEN_DIRS,
};
use crate::util::{clip, str_or_empty};

const MERGE_CHECK: &str = "Проверьте папку через git status: git мог откатить её сам. Пропавшие незакоммиченные правки ищите в висячих коммитах: git fsck --lost-found";
const HASH_BATCH: usize = 50;

fn names_of<'a>(paths: impl IntoIterator<Item = &'a String>) -> String {
    let set: BTreeSet<&String> = paths.into_iter().collect();
    if set.is_empty() {
        return "неизвестных файлах".into();
    }
    let v: Vec<&str> = set.iter().map(|s| s.as_str()).collect();
    let mut out = v.iter().take(5).copied().collect::<Vec<_>>().join(", ");
    if v.len() > 5 {
        out.push_str(&format!(" и ещё {}", v.len() - 5));
    }
    out
}

/// Ключ «тот же файл на диске без учёта регистра».
fn same_key(path: &str) -> String {
    format!("{}\0{}", path.to_lowercase(), path.to_uppercase())
}

fn prefixes(rel: &str) -> Vec<String> {
    let parts: Vec<&str> = rel.split('/').collect();
    (1..=parts.len()).map(|d| parts[..d].join("/")).collect()
}

/// Диск этой папки считает Foo и foo одним именем.
fn folds_case(root: &Path) -> bool {
    let (a, b) = (root.join(".git"), root.join(".GIT"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(&a), std::fs::metadata(&b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (canon(&a), canon(&b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    }
}

/// Настоящая папка: ссылка и точка соединения для слияния не папка.
fn real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

fn lexists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn first_outside(folder: &Path, rel: &str, known: &HashSet<String>) -> String {
    let mut stack = vec![(folder.to_path_buf(), rel.to_string())];
    while let Some((path, prefix)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&path) else {
            return prefix;
        };
        for e in rd.filter_map(Result::ok) {
            let name = format!("{prefix}/{}", e.file_name().to_string_lossy());
            if real_dir(&e.path()) {
                stack.push((e.path(), name));
            } else if !known.contains(&same_key(&name)) {
                return name;
            }
        }
    }
    String::new()
}

/// Занят ли файл другой программой.
fn file_busy(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        if path.is_dir() {
            return std::fs::rename(path, path).is_err() && path.exists();
        }
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const DELETE: u32 = 0x0001_0000;
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let open = |access: u32| {
            std::fs::OpenOptions::new()
                .access_mode(access)
                .share_mode(0)
                .custom_flags(OPEN_REPARSE_POINT)
                .open(path)
                .err()
                .and_then(|e| e.raw_os_error())
                .unwrap_or(0)
        };
        let mut code = open(GENERIC_WRITE | DELETE);
        if code == 5 {
            code = open(DELETE);
        }
        !matches!(code, 0 | 2 | 3 | 206)
    }
    #[cfg(not(windows))]
    {
        match std::fs::rename(path, path) {
            Ok(_) => false,
            Err(e) => !matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ),
        }
    }
}

fn eq_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Корень git-репозитория, достаточно узкий и не системный.
pub fn validate_root(path: Option<&Value>, git: &Git) -> CResult<PathBuf> {
    let raw0 = str_or_empty(path);
    let raw = raw0.trim().trim_matches('"');
    if raw.is_empty() || raw.contains('\0') || raw.chars().count() > 400 {
        return cerr("укажите путь к папке репозитория");
    }
    let mut p = PathBuf::from(raw);
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        if let Some(h) = home_dir() {
            p = if raw == "~" { h } else { h.join(&raw[2..]) };
        }
    }
    if !p.is_absolute() {
        return cerr("нужен абсолютный путь");
    }
    let p = canon(&p).map_err(|_| CodeError("папка не найдена".into()))?;
    if !p.is_dir() {
        return cerr("это не папка");
    }
    let names: Vec<String> = p
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(n.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    let home = home_dir().map(|h| canon(&h).unwrap_or(h));
    let home_hit = home
        .as_ref()
        .is_some_and(|h| eq_path(&p, h) || (h.starts_with(&p) && !eq_path(h, &p)));
    if names.len() < 2
        || FORBIDDEN_ROOTS.contains(&names[0].as_str())
        || home_hit
        || names
            .iter()
            .any(|n| matches!(n.as_str(), ".ssh" | ".gnupg" | "appdata"))
    {
        return cerr("папка слишком широкая или системная: выберите корень конкретного проекта");
    }
    let top = git.run(&p, &["rev-parse", "--show-toplevel"])?.out;
    let top = top.trim();
    let tp = canon(Path::new(top)).unwrap_or_else(|_| PathBuf::from(top));
    if !eq_path(&tp, &p) {
        return cerr(format!("укажите корень репозитория: {top}"));
    }
    Ok(p)
}

#[derive(Default)]
struct Reg {
    workspaces: Vec<Value>,
    sessions: Vec<Arc<Session>>,
    foreign_ws: Vec<Value>,
    foreign_sess: Vec<Value>,
    readonly: HashSet<&'static str>,
}

pub struct CodeManager {
    pub root: PathBuf,
    pub data_dir: PathBuf,
    pub git: Git,
    reg: Mutex<Reg>,
    run_gate: Option<Arc<RunGate>>,
}

static MGR: OnceLock<Arc<CodeManager>> = OnceLock::new();

/// `code_manager()`: один реестр на хаб.
pub fn manager(app: &crate::app::App) -> Arc<CodeManager> {
    MGR.get_or_init(|| {
        Arc::new(CodeManager::new(
            &app.data_dir,
            Some(crate::code::run_gate()),
        ))
    })
    .clone()
}

fn load(
    path: &Path,
    fields: &[&str],
    readonly: &mut HashSet<&'static str>,
    name: &'static str,
) -> (Vec<Value>, Vec<Value>) {
    let data = match bf_store::read_json(path) {
        Ok(Some(Value::Array(a))) => a,
        Ok(None) => vec![],
        Ok(Some(_)) | Err(_) => {
            if !crate::security::quarantine(path) {
                readonly.insert(name);
            }
            vec![]
        }
    };
    let (mut kept, mut foreign) = (vec![], vec![]);
    for rec in data {
        let fits = rec.is_object()
            && fields
                .iter()
                .all(|k| rec.get(*k).is_some_and(Value::is_string));
        if fits {
            kept.push(rec);
        } else {
            foreign.push(rec);
        }
    }
    if !foreign.is_empty() {
        println!(
            "[!] {name}: {} записей чужой формы оставлены как есть",
            foreign.len()
        );
    }
    (kept, foreign)
}

impl CodeManager {
    pub fn new(data_dir: &Path, run_gate: Option<Arc<RunGate>>) -> Self {
        let data_dir = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
        let data_dir = data_dir.as_path();
        let root = data_dir.join("code");
        let _ = std::fs::create_dir_all(root.join("worktrees"));
        let nohooks = root.join("nohooks");
        let _ = std::fs::create_dir_all(&nohooks);
        let git = Git {
            nohooks: nohooks.to_string_lossy().to_string(),
        };
        let mut reg = Reg::default();
        let (ws, fws) = load(
            &root.join("workspaces.json"),
            &["id", "path", "name"],
            &mut reg.readonly,
            "workspaces.json",
        );
        reg.workspaces = ws;
        reg.foreign_ws = fws;
        let (ss, fss) = load(
            &root.join("sessions.json"),
            &["id", "worktree"],
            &mut reg.readonly,
            "sessions.json",
        );
        reg.foreign_sess = fss;
        for rec in ss {
            if !Path::new(rec["worktree"].as_str().unwrap_or("")).is_dir() {
                continue; // worktree удалили руками — запись не поднимаем
            }
            reg.sessions.push(Arc::new(Session::new(
                rec,
                git.clone(),
                root.clone(),
                run_gate.clone(),
            )));
        }
        CodeManager {
            root,
            data_dir: data_dir.to_path_buf(),
            git,
            reg: Mutex::new(reg),
            run_gate,
        }
    }

    fn reg(&self) -> MutexGuard<'_, Reg> {
        self.reg.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, reg: &Reg) -> CResult<()> {
        let ws: Vec<Value> = reg
            .workspaces
            .iter()
            .chain(&reg.foreign_ws)
            .cloned()
            .collect();
        let ss: Vec<Value> = reg
            .sessions
            .iter()
            .map(|s| s.rec.clone())
            .chain(reg.foreign_sess.iter().cloned())
            .collect();
        for (name, data) in [("workspaces.json", ws), ("sessions.json", ss)] {
            if reg.readonly.contains(name) {
                return cerr(format!("{name} не прочитался при запуске хаба и не перезаписывается — проверьте файл и перезапустите хаб"));
            }
            let text = bf_store::render(&Value::Array(data), bf_store::Layout::Indent(1));
            bf_store::write_atomic(&self.root.join(name), text.as_bytes(), false)
                .map_err(|e| CodeError(format!("{name} не записан: {e}")))?;
        }
        Ok(())
    }

    // ---- рабочие папки ----
    pub fn workspaces(&self) -> Vec<Value> {
        self.reg().workspaces.clone()
    }

    pub fn workspace(&self, ws_id: &str) -> Option<Value> {
        self.reg()
            .workspaces
            .iter()
            .find(|w| w["id"].as_str() == Some(ws_id))
            .cloned()
    }

    pub fn workspace_name(&self, ws_id: &str) -> String {
        self.workspace(ws_id)
            .and_then(|w| w["name"].as_str().map(String::from))
            .unwrap_or_default()
    }

    pub fn add_workspace(&self, path: Option<&Value>, name: Option<&Value>) -> CResult<Value> {
        let p = validate_root(path, &self.git)?;
        let mut reg = self.reg();
        if reg
            .workspaces
            .iter()
            .any(|w| eq_path(Path::new(w["path"].as_str().unwrap_or("")), &p))
        {
            return cerr("эта папка уже добавлена");
        }
        if reg.workspaces.len() >= 20 {
            return cerr("слишком много папок (максимум 20)");
        }
        let nm = collapse_ws(&str_or_empty(name));
        let nm = if nm.is_empty() {
            p.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        } else {
            nm
        };
        let ws = json!({"id": format!("w_{}", crate::util::token_hex(3)), "name": clip(&nm, 60), "path": p.to_string_lossy()});
        reg.workspaces.push(ws.clone());
        if let Err(e) = self.save(&reg) {
            reg.workspaces.pop();
            return Err(e);
        }
        Ok(ws)
    }

    /// Проекты Студии на папке (сервис Студии, bf-db): имена проектов; пусто — папка свободна. Без хаба в процессе
    /// (модульные тесты) — прежняя проверка упоминания ws_id в файлах базы: ложное совпадение даёт только отказ.
    fn studio_users(&self, ws_id: &str) -> Vec<String> {
        if let Some(app) = crate::app::global() {
            // None — база Студии не открылась: занятость считается подтверждённой
            return crate::studio::workspace_projects(&app, ws_id)
                .unwrap_or_else(|| vec![String::new()]);
        }
        let dir = self.data_dir.join("studio");
        let used = ["studio.sqlite3", "studio.sqlite3-wal", "studio.redb"]
            .iter()
            .any(|f| {
                std::fs::read(dir.join(f))
                    .is_ok_and(|raw| raw.windows(ws_id.len()).any(|w| w == ws_id.as_bytes()))
            });
        if used {
            vec![String::new()]
        } else {
            vec![]
        }
    }

    pub fn remove_workspace(&self, ws_id: &str) -> CResult<()> {
        let mut reg = self.reg();
        if reg.sessions.iter().any(|s| s.r("ws_id") == ws_id) {
            return cerr("у папки есть сессии: сначала удалите их");
        }
        let users = if ws_id.is_empty() {
            vec![]
        } else {
            self.studio_users(ws_id)
        };
        if let Some(first) = users.first() {
            return cerr(if first.is_empty() {
                "папка занята проектом Студии: сначала удалите проект или смените его папку"
                    .to_string()
            } else {
                format!(
                    "папка занята проектом Студии «{}»: сначала удалите проект или смените его папку",
                    first.chars().take(60).collect::<String>()
                )
            });
        }
        let before = reg.workspaces.len();
        let kept: Vec<Value> = reg
            .workspaces
            .iter()
            .filter(|w| w["id"].as_str() != Some(ws_id))
            .cloned()
            .collect();
        if kept.len() == before {
            return cerr("папка не найдена");
        }
        let old = std::mem::replace(&mut reg.workspaces, kept);
        if let Err(e) = self.save(&reg) {
            reg.workspaces = old;
            return Err(e);
        }
        Ok(())
    }

    // ---- сессии ----
    /// Все сессии (ветки Студии тоже): для ленты «Терминала».
    pub fn all_sessions(&self) -> Vec<Arc<Session>> {
        self.reg().sessions.clone()
    }

    pub fn get(&self, sid: &str) -> Option<Arc<Session>> {
        self.reg().sessions.iter().find(|s| s.id() == sid).cloned()
    }

    pub fn session(&self, sid: &str) -> CResult<Arc<Session>> {
        self.get(sid)
            .ok_or_else(|| CodeError("сессия не найдена".into()))
    }

    pub fn list_sessions(&self, studio: bool) -> Vec<Value> {
        let mut list: Vec<Arc<Session>> = self.reg().sessions.clone();
        list.sort_by(|a, b| b.r("created").cmp(a.r("created")));
        list.iter()
            .filter(|s| studio || !crate::util::truthy(s.rec.get("studio")))
            .map(|s| s.public(&self.workspace_name(s.r("ws_id"))))
            .collect()
    }

    pub fn create_session(
        &self,
        ws_id: &str,
        title: Option<&Value>,
        base_ref: &str,
    ) -> CResult<Arc<Session>> {
        self.create_session_for(ws_id, title, base_ref, false)
    }

    /// `create_session(..., studio=)`: studio — ветка чата Студии (её снимки ходов ведёт журнал доказательств).
    pub fn create_session_for(
        &self,
        ws_id: &str,
        title: Option<&Value>,
        base_ref: &str,
        studio: bool,
    ) -> CResult<Arc<Session>> {
        let Some(ws) = self.workspace(ws_id) else {
            return cerr("папка не найдена");
        };
        static BASE_RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^[\w./\-@^~]{1,100}$").unwrap());
        let base_ref = if base_ref.is_empty() {
            "HEAD"
        } else {
            base_ref
        };
        if !BASE_RE.is_match(base_ref) {
            return cerr("недопустимая база");
        }
        let root = PathBuf::from(ws["path"].as_str().unwrap_or(""));
        let commit = self
            .git
            .run(
                &root,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{base_ref}^{{commit}}"),
                ],
            )?
            .out;
        let commit = commit.trim().to_string();
        let b = self
            .git
            .run_nocheck(&root, &["symbolic-ref", "--short", "-q", "HEAD"])?;
        let sid = crate::util::token_hex(4);
        let wt = self.root.join("worktrees").join(&sid);
        let branch = format!("{BRANCH_PREFIX}{sid}");
        self.git.run_with(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &branch,
                &wt.to_string_lossy(),
                &commit,
            ],
            GitOpts {
                timeout: Some(180),
                ..Default::default()
            },
        )?;
        let t = collapse_ws(&str_or_empty(title));
        let t = if t.is_empty() {
            format!("Сессия {sid}")
        } else {
            t
        };
        let rec = json!({"id": sid, "ws_id": ws_id, "title": clip(&t, 80), "branch": branch,
            "base_branch": if b.rc == 0 { b.out.trim().to_string() } else { String::new() }, "base_commit": commit,
            "worktree": wt.to_string_lossy(), "created": crate::util::now_iso(), "studio": studio});
        let s = Arc::new(Session::new(
            rec,
            self.git.clone(),
            self.root.clone(),
            self.run_gate.clone(),
        ));
        let mut reg = self.reg();
        reg.sessions.push(s.clone());
        self.save(&reg)?;
        Ok(s)
    }

    // ---- слияние ----
    pub(crate) fn merge_head(&self, root: &Path) -> CResult<String> {
        let r = self
            .git
            .run_nocheck(root, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])?;
        Ok(if r.rc == 0 {
            r.out.trim().to_string()
        } else {
            String::new()
        })
    }

    pub(crate) fn merge_result(
        &self,
        root: &Path,
        tip: &str,
    ) -> CResult<(String, Vec<(String, String)>)> {
        let o = GitOpts {
            timeout: Some(120),
            nocheck: true,
            ..Default::default()
        };
        let r = self.git.run_with(
            root,
            &[
                "merge-tree",
                "--write-tree",
                "-z",
                "--name-only",
                "HEAD",
                tip,
            ],
            o,
        )?;
        if r.rc == 1 {
            let names: Vec<String> = r
                .out
                .split('\0')
                .skip(1)
                .take_while(|s| !s.is_empty())
                .map(String::from)
                .collect();
            return cerr(format!("слияние не выполнено: конфликт в {}. Папка не изменена: разрешите конфликт в ветке или примите правки вручную", names_of(&names)));
        }
        if r.rc == 129 {
            return cerr("слияние не выполнено: для «Влить» нужен git 2.38 или новее. Папка не изменена: обновите git или слейте вручную");
        }
        if r.rc != 0 {
            let why = if r.err.is_empty() {
                r.out.trim()
            } else {
                r.err.trim()
            };
            let why = clip(why, 500);
            return cerr(format!(
                "слияние не выполнено: {}. Папка не изменена",
                if why.is_empty() {
                    "git merge-tree не посчитал результат".to_string()
                } else {
                    why
                }
            ));
        }
        let tree = r.out.split('\0').next().unwrap_or("").to_string();
        let rows = self
            .git
            .run_with(
                root,
                &["diff", "--name-status", "--no-renames", "-z", "HEAD", &tree],
                GitOpts {
                    timeout: Some(120),
                    ..Default::default()
                },
            )?
            .out;
        let rows: Vec<&str> = rows.split('\0').collect();
        let mut changed: Vec<(String, String)> = vec![];
        let mut i = 0;
        while i + 1 < rows.len() {
            changed.push((rows[i + 1].to_string(), rows[i].to_string()));
            i += 2;
        }
        Ok((tree, changed))
    }

    fn merge_collisions(
        &self,
        root: &Path,
        changed: &[(String, String)],
        known: &HashSet<String>,
    ) -> Vec<String> {
        let mut out = vec![];
        for (rel, letter) in changed {
            if letter == "D" {
                continue;
            }
            let parts: Vec<&str> = rel.split('/').collect();
            let mut full = root.to_path_buf();
            for (depth, part) in parts.iter().enumerate() {
                let depth = depth + 1;
                full.push(part);
                let seen = parts[..depth].join("/");
                if !lexists(&full) {
                    break;
                }
                let solid = real_dir(&full);
                if depth < parts.len() {
                    if !solid && !known.contains(&same_key(&seen)) {
                        out.push(seen);
                    }
                } else if solid {
                    if letter != "M" {
                        let stray = first_outside(&full, rel, known);
                        if !stray.is_empty() {
                            out.push(stray);
                        }
                    }
                } else if !known.contains(&same_key(rel)) {
                    out.push(rel.clone());
                }
            }
        }
        out
    }

    pub(crate) fn merge_refusal(
        &self,
        root: &Path,
        changed: &[(String, String)],
    ) -> CResult<String> {
        let listed = self.git.run(root, &["ls-files", "-v", "-z"])?.out;
        let listed: Vec<&str> = listed.split('\0').filter(|e| !e.is_empty()).collect();
        let known: HashSet<String> = listed
            .iter()
            .map(|e| same_key(e.get(2..).unwrap_or("")))
            .collect();
        let clash = self.merge_collisions(root, changed, &known);
        if !clash.is_empty() {
            return Ok(format!("слияние заменило бы файлы вне git: {}. Папка не изменена: уберите или переименуйте их", names_of(&clash)));
        }
        let status = self
            .git
            .run(root, &["status", "--porcelain", "-z", "--no-renames"])?
            .out;
        let status: Vec<&str> = status
            .split('\0')
            .filter(|e| !e.is_empty() && !e.starts_with("??"))
            .collect();
        let staged: Vec<String> = status
            .iter()
            .filter(|e| {
                let b = e.as_bytes();
                b[0] != b' ' || b.get(1) == Some(&b'A')
            })
            .map(|e| e.get(3..).unwrap_or("").to_string())
            .collect();
        if !staged.is_empty() {
            return Ok(format!("слияние не выполнено: в индексе папки подготовлены изменения: {}. Папка не изменена: закоммитьте их или уберите из индекса", names_of(&staged)));
        }
        let touched: HashSet<String> = changed.iter().map(|(p, _)| p.to_lowercase()).collect();
        let around: HashSet<String> = touched.iter().flat_map(|p| prefixes(p)).collect();
        let mut local: Vec<String> = status
            .iter()
            .map(|e| e.get(3..).unwrap_or("").to_string())
            .collect();
        for e in &listed {
            let c = e.chars().next().unwrap_or(' ');
            if c.is_lowercase() || c == 'S' {
                local.push(e.get(2..).unwrap_or("").to_string());
            }
        }
        let overlap: Vec<String> = local
            .iter()
            .filter(|p| {
                let f = p.to_lowercase();
                around.contains(&f) || prefixes(&f).iter().any(|x| touched.contains(x))
            })
            .cloned()
            .collect();
        if !overlap.is_empty() {
            return Ok(format!("слияние не выполнено: в папке есть незакоммиченные правки в тех же файлах: {}. Папка не изменена: закоммитьте или уберите их", names_of(&overlap)));
        }
        let mut cand: BTreeSet<String> = changed.iter().map(|(p, _)| p.clone()).collect();
        for p in &local {
            if !root.join(p).is_dir() {
                cand.insert(p.clone());
            }
        }
        let busy: Vec<String> = cand
            .into_iter()
            .filter(|p| file_busy(&root.join(p)))
            .collect();
        if !busy.is_empty() {
            return Ok(format!("слияние не выполнено: файлы заняты другой программой: {}. Папка не изменена: закройте их", names_of(&busy)));
        }
        Ok(String::new())
    }

    fn merge_case_clash(
        &self,
        root: &Path,
        tree: &str,
        changed: &[(String, String)],
    ) -> CResult<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        if !folds_case(root) {
            return Ok(out);
        }
        let listed = self
            .git
            .run_with(
                root,
                &["ls-tree", "-r", "-z", "--name-only", tree],
                GitOpts {
                    timeout: Some(120),
                    ..Default::default()
                },
            )?
            .out;
        let mut spelled: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for rel in listed.split('\0').filter(|s| !s.is_empty()) {
            for seen in prefixes(rel) {
                spelled.entry(same_key(&seen)).or_default().insert(seen);
            }
        }
        for (rel, letter) in changed {
            if letter == "D" {
                continue;
            }
            for seen in prefixes(rel) {
                if let Some(names) = spelled.get(&same_key(&seen)) {
                    if names.len() > 1 {
                        out.extend(names.iter().cloned());
                    }
                }
            }
        }
        Ok(out)
    }

    fn filter_rules(&self, root: &Path, rev: &str, rel: &str) -> CResult<BTreeSet<String>> {
        let text = self
            .git
            .run_nocheck(root, &["cat-file", "blob", &format!("{rev}:{rel}")])?
            .out;
        Ok(crate::code_ws::splitlines(&text)
            .into_iter()
            .filter(|l| l.contains("filter=") && !l.trim_start().starts_with('#'))
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect())
    }

    pub(crate) fn merge_tree_refusal(
        &self,
        root: &Path,
        tree: &str,
        changed: &[(String, String)],
    ) -> CResult<String> {
        let clash = self.merge_case_clash(root, tree, changed)?;
        if !clash.is_empty() {
            return Ok(format!("слияние не выполнено: пути отличаются только регистром: {}. На этом диске это один путь, и запись одного стёрла бы другой. Папка не изменена: переименуйте его в ветке", names_of(&clash)));
        }
        let mut filters: Vec<String> = changed
            .iter()
            .filter(|(p, _)| same_key(p) == same_key(".lfsconfig"))
            .map(|(p, _)| p.clone())
            .collect();
        for (rel, _) in changed {
            let base = rel.rsplit('/').next().unwrap_or(rel);
            if same_key(base) == same_key(".gitattributes") {
                let new = self.filter_rules(root, tree, rel)?;
                let old = self.filter_rules(root, "HEAD", rel)?;
                if new.difference(&old).next().is_some() {
                    filters.push(rel.clone());
                }
            }
        }
        if !filters.is_empty() {
            return Ok(format!("слияние не выполнено: ветка меняет настройки фильтров: {}. Git применил бы их при записи файлов, вплоть до обращения по адресу из ветки. Папка не изменена: уберите эти правки из ветки или слейте вручную", names_of(&filters)));
        }
        Ok(String::new())
    }

    fn hidden_edits(&self, root: &Path) -> CResult<Vec<String>> {
        let listed = self.git.run(root, &["ls-files", "-v", "-s", "-z"])?.out;
        let mut blobs: Vec<(String, String)> = vec![];
        for entry in listed.split('\0').filter(|s| !s.is_empty()) {
            let Some((meta, rel)) = entry.split_once('\t') else {
                continue;
            };
            let m: Vec<&str> = meta.split(' ').collect();
            if m.len() < 3 {
                continue;
            }
            let tag = m[0];
            let lower = tag.chars().any(char::is_lowercase) && !tag.chars().any(char::is_uppercase);
            if (lower || tag == "S") && root.join(rel).is_file() {
                blobs.push((rel.to_string(), m[2].to_string()));
            }
        }
        let mut out = vec![];
        for part in blobs.chunks(HASH_BATCH) {
            let mut args: Vec<&str> = vec!["hash-object", "--"];
            args.extend(part.iter().map(|(r, _)| r.as_str()));
            let ids = self
                .git
                .run_with(
                    root,
                    &args,
                    GitOpts {
                        timeout: Some(120),
                        nocheck: true,
                        ..Default::default()
                    },
                )?
                .out;
            let ids: Vec<&str> = ids.split_whitespace().collect();
            for (i, (rel, blob)) in part.iter().enumerate() {
                if ids.get(i) != Some(&blob.as_str()) {
                    out.push(rel.clone());
                }
            }
        }
        Ok(out)
    }

    fn merge_snapshot(&self, root: &Path, sid: &str) -> CResult<(String, String)> {
        let r = self.git.run_with(
            root,
            &["stash", "create", "BlackFox: снимок перед слиянием"],
            GitOpts {
                timeout: Some(120),
                nocheck: true,
                ..Default::default()
            },
        )?;
        if r.rc != 0 {
            let why = if r.err.is_empty() {
                r.out.trim()
            } else {
                r.err.trim()
            };
            return cerr(format!(
                "слияние не выполнено: снимок правок не сохранён: {}. Папка не изменена",
                clip(why, 300)
            ));
        }
        let saved = self.root.join("merge_saves").join(format!(
            "{sid}-{}",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        ));
        let mut kept = false;
        let copy = (|| -> std::io::Result<()> {
            for rel in self
                .hidden_edits(root)
                .map_err(|e| std::io::Error::other(e.0))?
            {
                let dest = saved.join(&rel);
                if let Some(p) = dest.parent() {
                    std::fs::create_dir_all(p)?;
                }
                std::fs::copy(root.join(&rel), &dest)?;
                kept = true;
            }
            Ok(())
        })();
        if let Err(e) = copy {
            let _ = std::fs::remove_dir_all(&saved);
            return cerr(format!(
                "слияние не выполнено: копии правок не сохранены: {}. Папка не изменена",
                clip(&e.to_string(), 300)
            ));
        }
        Ok((
            r.out.trim().to_string(),
            if kept {
                saved.to_string_lossy().to_string()
            } else {
                String::new()
            },
        ))
    }

    fn merge_aftermath(
        &self,
        root: &Path,
        changed: &[(String, String)],
        snapshot: &str,
        saved: &str,
        partial: bool,
    ) -> String {
        let mut notes = vec![];
        if partial {
            let new: Vec<String> = changed
                .iter()
                .filter(|(p, l)| l == "A" && lexists(&root.join(p)))
                .map(|(p, _)| p.clone())
                .collect();
            notes.push(format!("Папка могла остаться частично записанной: слияния в git нет, а файлы ветки могли уже лечь на диск. Вернуться: git reset --hard HEAD{}.",
                if new.is_empty() { String::new() } else { format!(", затем удалите новые файлы ветки: {}", names_of(&new)) }));
        }
        if !snapshot.is_empty() {
            notes.push(format!(
                "Незакоммиченные правки лежат в снимке {snapshot}, вернуть: git stash apply {snapshot}."
            ));
        }
        if !saved.is_empty() {
            notes.push(format!(
                "Копии правок assume-unchanged и skip-worktree: {saved}, верните их в папку вручную."
            ));
        }
        notes.push(MERGE_CHECK.into());
        notes.join(" ")
    }

    /// Слить ветку сессии в базовую ветку папки пользователя (--no-ff); всё, на чём git откажет, проверяется заранее.
    pub fn merge(&self, sid: &str, message: &str) -> CResult<Value> {
        self.merge_expected(sid, message, None, None, None)
    }

    /// `merge(..., expected_tree=, expected_head=, expected_result=)`: слить ровно проверенную версию — ни ветка сессии,
    /// ни основная ветка, ни результат слияния не изменились после ревью и предпросмотра.
    pub fn merge_expected(
        &self,
        sid: &str,
        message: &str,
        expected_tree: Option<&str>,
        expected_head: Option<&str>,
        expected_result: Option<&str>,
    ) -> CResult<Value> {
        let s = self.session(sid)?;
        let ws = self
            .workspace(s.r("ws_id"))
            .ok_or_else(|| CodeError("папка не найдена".into()))?;
        let root = PathBuf::from(ws["path"].as_str().unwrap_or(""));
        let base = s.r("base_branch").to_string();
        if base.is_empty() {
            return cerr("база сессии — не ветка: слияние выполните вручную");
        }
        if !self.merge_head(&root)?.is_empty() {
            return cerr("в рабочей папке не завершено слияние: закончите или отмените его, папка не изменена");
        }
        let msg = if message.is_empty() {
            s.r("title").to_string()
        } else {
            message.to_string()
        };
        let committed = match expected_tree {
            Some(t) => s.commit_expected(&msg, t),
            None => s.commit(&msg),
        };
        if let Err(e) = committed {
            if !e.0.contains("нет изменений") {
                return Err(e);
            }
        }
        let cur = self
            .git
            .run(&root, &["symbolic-ref", "--short", "HEAD"])?
            .out;
        if cur.trim() != base {
            return cerr(format!(
                "в рабочей папке сейчас ветка {}, а база сессии — {}",
                cur.trim(),
                base
            ));
        }
        let branch = s.r("branch").to_string();
        let ahead = self
            .git
            .run(
                &root,
                &["rev-list", "--count", &format!("{base}..{branch}")],
            )?
            .out;
        if ahead.trim() == "0" {
            return cerr("в ветке сессии нет новых коммитов");
        }
        let tip = self
            .git
            .run(
                &root,
                &["rev-parse", "--verify", &format!("{branch}^{{commit}}")],
            )?
            .out
            .trim()
            .to_string();
        let head_now = |me: &Self| -> CResult<String> {
            Ok(me
                .git
                .run(&root, &["rev-parse", "HEAD"])?
                .out
                .trim()
                .to_string())
        };
        if let Some(t) = expected_tree {
            let got = self
                .git
                .run(&root, &["rev-parse", &format!("{tip}^{{tree}}")])?
                .out;
            if got.trim() != t {
                return cerr("ветка сессии изменилась после ревью");
            }
        }
        if let Some(h) = expected_head {
            if head_now(self)? != h {
                return cerr("основная ветка изменилась после предпросмотра");
            }
        }
        let (tree, changed) = self.merge_result(&root, &tip)?;
        if expected_result.is_some_and(|r| r != tree) {
            return cerr("результат слияния изменился после предпросмотра");
        }
        let mut refusal = self.merge_refusal(&root, &changed)?;
        if refusal.is_empty() {
            refusal = self.merge_tree_refusal(&root, &tree, &changed)?;
        }
        if !refusal.is_empty() {
            return cerr(refusal);
        }
        let (snapshot, saved) = self.merge_snapshot(&root, s.id())?;
        if let Some(h) = expected_head {
            if head_now(self)? != h {
                return cerr("основная ветка изменилась после предпросмотра");
            }
        }
        let title = s.r("title").to_string();
        let mmsg = format!("Merge {branch}: {title}");
        let r = self.git.run_with(
            &root,
            &[
                "merge",
                "--no-ff",
                "--no-autostash",
                "-s",
                "ort",
                "-q",
                "-m",
                &mmsg,
                &tip,
            ],
            GitOpts {
                timeout: Some(120),
                nocheck: true,
                ..Default::default()
            },
        );
        let (rc, out, err) = match r {
            Ok(g) => (g.rc, g.out, g.err),
            Err(e) => (1, String::new(), e.0),
        };
        if rc != 0 {
            let why = if err.is_empty() {
                out.trim().to_string()
            } else {
                err.trim().to_string()
            };
            let why = clip(&why, 500);
            let why = why.trim_end_matches('.');
            let why = if why.is_empty() {
                "git отказал"
            } else {
                why
            };
            let started = self.merge_head(&root).unwrap_or_default();
            if started != tip {
                return cerr(format!(
                    "слияние не выполнено: {why}. {}",
                    self.merge_aftermath(&root, &changed, &snapshot, &saved, started.is_empty())
                ));
            }
            let _ = self.git.run_nocheck(&root, &["merge", "--abort"]);
            return cerr(format!(
                "слияние отменено: {why}. {}",
                self.merge_aftermath(&root, &changed, &snapshot, &saved, false)
            ));
        }
        if !saved.is_empty() {
            let _ = std::fs::remove_dir_all(&saved);
        }
        let head = self.git.run(&root, &["rev-parse", "--short", "HEAD"])?.out;
        Ok(json!({"merged_into": base, "commit": head.trim()}))
    }

    pub fn discard(&self, sid: &str) -> CResult<()> {
        let s = self.session(sid)?;
        {
            let mut st = s.state();
            if st.agent_running || st.manual_running {
                return cerr("Сначала остановите выполняющуюся работу");
            }
            st.closed = true;
        }
        s.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let wt = s.wt();
        if let Some(ws) = self.workspace(s.r("ws_id")) {
            let root = PathBuf::from(ws["path"].as_str().unwrap_or(""));
            if root.is_dir() {
                let _ = self.git.run_nocheck(
                    &root,
                    &["worktree", "remove", "--force", &wt.to_string_lossy()],
                );
                if s.r("branch").starts_with(BRANCH_PREFIX) {
                    let _ = self
                        .git
                        .run_nocheck(&root, &["branch", "-D", s.r("branch")]);
                }
            }
        }
        let _ = std::fs::remove_dir_all(&wt);
        let mut reg = self.reg();
        reg.sessions.retain(|x| !Arc::ptr_eq(x, &s));
        self.save(&reg)
    }
}

// ---- выпуск (release_bundle.py) --------------------------------------------------------------------------------

const MAX_TOTAL: usize = 128 * 1024 * 1024;

pub(crate) fn safe_path(name: &str) -> CResult<Vec<String>> {
    let parts = clean_rel(Some(&json!(name)), false)?;
    if parts.join("/") != name {
        return cerr("Нужен канонический относительный путь");
    }
    let deny = |p: &str| {
        let f = p.to_lowercase();
        HIDDEN_DIRS.iter().any(|d| d.to_lowercase() == f)
            || matches!(
                f.as_str(),
                "data" | "build" | "dist" | "downloads" | "_tmpdata" | ".blackfox-releases"
            )
    };
    let low = name.to_lowercase();
    if parts
        .iter()
        .any(|p| deny(p) || p.starts_with('.') || is_secret_name(p))
        || low.ends_with(".log")
        || low.ends_with(".pyc")
        || low.ends_with(".bak")
    {
        return cerr("Служебный или секретный файл не входит в выпуск");
    }
    Ok(parts)
}

/// Исходники сессии, входящие в выпуск: {имя: байты}.
pub fn release_files(s: &Session) -> CResult<BTreeMap<String, Vec<u8>>> {
    let names = s
        .git(&["ls-files", "-c", "-o", "--exclude-standard", "-z"])?
        .out;
    let set: BTreeSet<&str> = names.split('\0').filter(|n| !n.is_empty()).collect();
    let (mut out, mut total) = (BTreeMap::new(), 0usize);
    for name in set {
        let Ok(parts) = safe_path(name) else {
            continue;
        };
        let mut path = s.wt();
        for part in &parts {
            path.push(part);
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                return cerr(format!("Ссылки не входят в выпуск: {name}"));
            }
        }
        if !path.exists() {
            continue;
        }
        let path = s.resolve(Some(&json!(name)), false, false)?;
        let meta = std::fs::metadata(&path).ok();
        if !path.is_file() || meta.is_none_or(|m| m.len() > 16 * 1024 * 1024) {
            return cerr(format!("Недопустимый файл выпуска: {name}"));
        }
        let raw = std::fs::read(&path)
            .map_err(|_| CodeError(format!("Недопустимый файл выпуска: {name}")))?;
        total += raw.len();
        if total > MAX_TOTAL || out.len() >= 10000 {
            return cerr("Выпуск превышает лимит 128 MiB / 10000 файлов");
        }
        out.insert(name.to_string(), raw);
    }
    Ok(out)
}

/// `json.dumps(..., ensure_ascii=True)`: всё не-ASCII — \uXXXX.
fn ascii_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

pub fn fingerprint(contents: &BTreeMap<String, Vec<u8>>) -> String {
    let m: Map<String, Value> = contents
        .iter()
        .map(|(n, v)| (n.clone(), json!(sha_hex(v))))
        .collect();
    let text = bf_proto::pyjson::to_canonical(&Value::Object(m)).unwrap_or_default();
    sha_hex(ascii_escape(&text).as_bytes())
}

fn dos_time() -> (u16, u16) {
    use chrono::{Datelike, Timelike};
    let t = chrono::Local::now();
    let date =
        (((t.year() - 1980).max(0) as u16) << 9) | ((t.month() as u16) << 5) | t.day() as u16;
    let time = ((t.hour() as u16) << 11) | ((t.minute() as u16) << 5) | (t.second() as u16 / 2);
    (time, date)
}

/// Архив ZIP (deflate) без зависимостей: записи по порядку.
fn zip_bytes(entries: &[(String, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let (time, date) = dos_time();
    let mut out: Vec<u8> = vec![];
    let mut central: Vec<u8> = vec![];
    for (name, data) in entries {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let mut enc = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
        let _ = enc.write_all(data);
        let comp = enc.finish().unwrap_or_default();
        let flags: u16 = if name.is_ascii() { 0 } else { 0x800 };
        let offset = out.len() as u32;
        let head = |sig: u32, central: bool| {
            let mut h = vec![];
            h.extend_from_slice(&sig.to_le_bytes());
            if central {
                h.extend_from_slice(&0x0314u16.to_le_bytes());
            }
            h.extend_from_slice(&20u16.to_le_bytes());
            h.extend_from_slice(&flags.to_le_bytes());
            h.extend_from_slice(&8u16.to_le_bytes());
            h.extend_from_slice(&time.to_le_bytes());
            h.extend_from_slice(&date.to_le_bytes());
            h.extend_from_slice(&crc.sum().to_le_bytes());
            h.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            h.extend_from_slice(&(data.len() as u32).to_le_bytes());
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes());
            if central {
                h.extend_from_slice(&0u16.to_le_bytes()); // комментарий
                h.extend_from_slice(&0u16.to_le_bytes()); // диск
                h.extend_from_slice(&0u16.to_le_bytes()); // внутренние атрибуты
                h.extend_from_slice(&((0o100600u32) << 16).to_le_bytes());
                h.extend_from_slice(&offset.to_le_bytes());
            }
            h.extend_from_slice(name.as_bytes());
            h
        };
        out.extend(head(0x0403_4b50, false));
        out.extend_from_slice(&comp);
        central.extend(head(0x0201_4b50, true));
    }
    let cd_offset = out.len() as u32;
    let n = entries.len() as u16;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// `release_bundle.prepare`: выпуск только для успешно проверенного текущего содержимого.
pub fn release_prepare(s: &Session, verification: &Value) -> CResult<Value> {
    let contents = release_files(s)?;
    let stamp = fingerprint(&contents);
    if !verification.is_object()
        || verification.get("fingerprint").and_then(Value::as_str) != Some(stamp.as_str())
        || !crate::util::truthy(verification.get("passed"))
    {
        return cerr("Нужна успешная проверка именно текущего содержимого сессии");
    }
    let rid = crate::util::uuid_hex();
    let files: Map<String, Value> = contents
        .iter()
        .map(|(n, v)| (n.clone(), json!({"sha256": sha_hex(v), "size": v.len()})))
        .collect();
    let manifest = json!({"schema": 1, "id": rid, "created": crate::util::now(), "base_commit": s.r("base_commit"),
        "python_min": [3, 10], "fingerprint": stamp, "verification": verification,
        "data_policy": "source_only; schema_migrations_not_executed; rollback_preserves_current_data", "files": files});
    let folder = s.mgr_root.join("releases").join(s.id());
    std::fs::create_dir_all(&folder)
        .map_err(|e| CodeError(format!("папка выпуска не создана: {}", e.kind())))?;
    let path = folder.join(format!("{rid}.zip"));
    let mtext = bf_proto::pyjson::to_string_indent(&manifest, 2).unwrap_or_default();
    let mut entries: Vec<(String, &[u8])> = vec![("manifest.json".into(), mtext.as_bytes())];
    for (n, v) in &contents {
        entries.push((format!("source/{n}"), v));
    }
    let zip = zip_bytes(&entries);
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| CodeError(format!("выпуск не записан: {}", e.kind())))?;
        f.write_all(&zip)
            .map_err(|e| CodeError(format!("выпуск не записан: {}", e.kind())))?;
    }
    let record = json!({"id": rid, "sha256": sha_hex(&zip), "size": zip.len(), "fingerprint": stamp,
        "file_count": contents.len(), "verification": verification});
    let text = ascii_escape(&bf_proto::pyjson::to_string(&record).unwrap_or_default());
    std::fs::write(folder.join(format!("{rid}.json")), text)
        .map_err(|e| CodeError(format!("выпуск не записан: {}", e.kind())))?;
    Ok(record)
}

/// `release_bundle.load_artifact` -> (запись, байты архива).
pub fn release_load(s: &Session, rid: Option<&Value>) -> CResult<(Value, Vec<u8>)> {
    let rid = match rid {
        Some(Value::String(r))
            if r.len() == 32 && r.chars().all(|c| "0123456789abcdef".contains(c)) =>
        {
            r.clone()
        }
        _ => return cerr("Недопустимый идентификатор выпуска"),
    };
    let folder = s.mgr_root.join("releases").join(s.id());
    let record = std::fs::read_to_string(folder.join(format!("{rid}.json")))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let raw = std::fs::read(folder.join(format!("{rid}.zip"))).ok();
    let (Some(record), Some(raw)) = (record, raw) else {
        return cerr("Выпуск не найден");
    };
    if record.get("sha256").and_then(Value::as_str) != Some(sha_hex(&raw).as_str()) {
        return cerr("Контрольная сумма выпуска не совпадает");
    }
    Ok((record, raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_like_python() {
        let mut c = BTreeMap::new();
        c.insert("b.py".to_string(), b"x".to_vec());
        c.insert("ä.py".to_string(), b"".to_vec());
        // json.dumps({...}, sort_keys=True, separators=(",", ":")) — ensure_ascii по умолчанию
        let text = format!(
            "{{\"b.py\":\"{}\",\"\\u00e4.py\":\"{}\"}}",
            sha_hex(b"x"),
            sha_hex(b"")
        );
        assert_eq!(fingerprint(&c), sha_hex(text.as_bytes()));
    }

    #[test]
    fn names_list() {
        let v: Vec<String> = (0..7).map(|i| format!("f{i}")).collect();
        assert_eq!(names_of(&v), "f0, f1, f2, f3, f4 и ещё 2");
        assert_eq!(names_of(&Vec::<String>::new()), "неизвестных файлах");
    }
}
