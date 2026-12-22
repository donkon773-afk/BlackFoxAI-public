//! Рабочие папки и сессии разработки кода (code_workspace.py): пути внутри worktree, чтение и запись, git без
//! оболочки, команды разработчика. Модель безопасности та же, что у Python:
//!
//! * сессия — отдельный git worktree в ветке `bf-agent/<id>` вне репозитория; все файловые операции — только внутри
//!   него: относительные пути без `..`, без `.git`, без ADS и зарезервированных имён Windows, проверка реального пути
//!   после разрешения ссылок (в том числе висячих); секретные файлы не читаются и не пишутся;
//! * git — без оболочки, с отключёнными хуками и fsmonitor; команда разработчика (`run`) идёт в оболочку только по
//!   решению вызывающего (подтверждение человеком, `needs_approval`) и всегда через RUN_GATE (danger_gate хаба).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::util::{py_str, truthy};

pub const BRANCH_PREFIX: &str = "bf-agent/";
pub const MAX_FILE_READ: u64 = 2 * 1024 * 1024;
pub const MAX_FILE_WRITE: usize = 1024 * 1024;
const MAX_TREE: usize = 500;
const MAX_DIFF: usize = 400_000;
pub const MAX_OUTPUT: usize = 20_000;
const MAX_EVENTS: usize = 1500;
const SEARCH_SECONDS: u64 = 5;
const MAX_SEARCH_FILE: u64 = 1_048_576;
const MAX_SEARCH_FILES: usize = 5000;
const MAX_HIDDEN_ARGS: usize = 24000;
pub const MAX_COMMAND: usize = 4000;
pub const HIDDEN_DIRS: [&str; 9] = [
    ".git",
    "node_modules",
    "__pycache__",
    ".venv",
    "venv",
    ".pytest_cache",
    ".mypy_cache",
    ".idea",
    ".vs",
];
const SECRET_GLOBS: [&str; 18] = [
    ".env",
    ".env.*",
    "*.pem",
    "*.key",
    "*.pfx",
    "*.p12",
    "*.kdbx",
    "id_rsa*",
    "id_ed25519*",
    "id_ecdsa*",
    "*.token",
    "secrets*",
    "*secret*.json",
    "*secrets*.json",
    "credentials*",
    ".npmrc",
    ".pypirc",
    ".netrc",
];
pub const FORBIDDEN_ROOTS: [&str; 6] = [
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "$recycle.bin",
    "system volume information",
];
pub const MAX_PATCH_OPS: usize = 40;
pub const STALE_READ: &str = "файл изменился после чтения: перечитайте файл и повторите правку";

/// Ожидаемая ошибка операции: текст безопасно показывать пользователю и модели.
#[derive(Debug, Clone)]
pub struct CodeError(pub String);

pub type CResult<T> = Result<T, CodeError>;

pub fn cerr<T>(s: impl Into<String>) -> CResult<T> {
    Err(CodeError(s.into()))
}

impl std::fmt::Display for CodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn clipc(s: &str, n: usize) -> String {
    crate::util::clip(s, n)
}

// ---- имена и маски ---------------------------------------------------------------------------------------------

/// `fnmatch.fnmatchcase`: `*`, `?`, `[...]`, `[!...]`; `*` совпадает и с `/`.
pub fn fnmatch_case(name: &str, pat: &str) -> bool {
    let n: Vec<char> = name.chars().collect();
    let p: Vec<char> = pat.chars().collect();
    // класс [..] с позиции i (p[i] == '['): Some((совпало, позиция за ']')) или None — это литерал '['
    fn class(p: &[char], i: usize, c: char) -> Option<(bool, usize)> {
        let mut j = i + 1;
        let neg = j < p.len() && p[j] == '!';
        if neg {
            j += 1;
        }
        if j < p.len() && p[j] == ']' {
            j += 1;
        }
        while j < p.len() && p[j] != ']' {
            j += 1;
        }
        if j >= p.len() {
            return None;
        }
        let body = &p[i + 1 + usize::from(neg)..j];
        let mut hit = false;
        let mut k = 0;
        while k < body.len() {
            if k + 2 < body.len() && body[k + 1] == '-' {
                if body[k] <= c && c <= body[k + 2] {
                    hit = true;
                }
                k += 3;
            } else {
                if body[k] == c {
                    hit = true;
                }
                k += 1;
            }
        }
        Some((hit != neg, j + 1))
    }
    let (mut i, mut j) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len() {
            match p[i] {
                '*' => {
                    star = Some((i, j));
                    i += 1;
                    continue;
                }
                '?' => {
                    i += 1;
                    j += 1;
                    continue;
                }
                '[' => {
                    if let Some((ok, next)) = class(&p, i, n[j]) {
                        if ok {
                            i = next;
                            j += 1;
                            continue;
                        }
                    } else if n[j] == '[' {
                        i += 1;
                        j += 1;
                        continue;
                    }
                }
                c if c == n[j] => {
                    i += 1;
                    j += 1;
                    continue;
                }
                _ => {}
            }
        }
        match star {
            Some((si, sj)) => {
                i = si + 1;
                j = sj + 1;
                star = Some((si, sj + 1));
            }
            None => return false,
        }
    }
    while i < p.len() && p[i] == '*' {
        i += 1;
    }
    i == p.len()
}

/// `fnmatch.fnmatch`: на Windows без учёта регистра (os.path.normcase), иначе как fnmatchcase.
pub fn fnmatch(name: &str, pat: &str) -> bool {
    if cfg!(windows) {
        fnmatch_case(&name.to_lowercase(), &pat.to_lowercase())
    } else {
        fnmatch_case(name, pat)
    }
}

pub fn is_secret_name(name: &str) -> bool {
    let low = name.to_lowercase();
    SECRET_GLOBS.iter().any(|g| fnmatch(&low, g))
}

fn split_seps(s: &str) -> impl Iterator<Item = &str> {
    s.split(['/', '\\'])
}

/// Части относительного пути, которые Session::resolve не откроет: секретное имя и `.git`.
pub fn closed_rel(rel: &str) -> bool {
    split_seps(rel).any(|p| p.to_lowercase() == ".git" || is_secret_name(p))
}

fn is_hidden_dir(name: &str) -> bool {
    HIDDEN_DIRS.contains(&name.to_lowercase().as_str())
}

/// `str(rel if rel is not None else "")`.
fn rel_text(rel: Option<&Value>) -> String {
    match rel {
        None | Some(Value::Null) => String::new(),
        Some(v) => py_str(v),
    }
}

pub fn windows_reserved(stem: &str) -> bool {
    let s = stem.to_lowercase();
    if matches!(s.as_str(), "con" | "prn" | "aux" | "nul") {
        return true;
    }
    for p in ["com", "lpt"] {
        if let Some(d) = s.strip_prefix(p) {
            if d.len() == 1 && ("1"..="9").contains(&d) {
                return true;
            }
        }
    }
    false
}

/// `clean_rel`: относительный путь внутри worktree -> части. Любая подозрительная форма — ошибка.
pub fn clean_rel(rel: Option<&Value>, allow_empty: bool) -> CResult<Vec<String>> {
    let raw = rel_text(rel).replace('\\', "/");
    let rel = raw.trim();
    if rel.contains('\0') || rel.chars().count() > 400 {
        return cerr("недопустимый путь");
    }
    if rel.is_empty() || rel == "." || rel == "/" {
        if allow_empty {
            return Ok(vec![]);
        }
        return cerr("путь не указан");
    }
    let b = rel.as_bytes();
    if rel.starts_with('/') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
        return cerr("нужен относительный путь внутри проекта");
    }
    let parts: Vec<String> = rel
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .map(String::from)
        .collect();
    for p in &parts {
        if p == ".."
            || p.to_lowercase() == ".git"
            || p.contains(':')
            || p.as_str() != p.trim_end_matches(['.', ' '])
            || windows_reserved(p.split('.').next().unwrap_or(""))
        {
            return cerr(format!("недопустимый путь: {}", clipc(p, 60)));
        }
    }
    Ok(parts)
}

// ---- пути на диске -----------------------------------------------------------------------------------------------

/// Путь без префикса `\\?\` (Windows canonicalize), как его пишет Python.
pub fn simplify(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy().to_string();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    p
}

pub fn canon(p: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(p).map(simplify)
}

/// `Path.resolve()` (strict=False): существующая часть — через canonicalize, ссылки (и висячие) разворачиваются
/// по своей цели, несуществующий хвост дописывается как есть.
pub fn realpath(p: &Path) -> PathBuf {
    realpath_depth(p, 0)
}

fn realpath_depth(p: &Path, depth: usize) -> PathBuf {
    if let Ok(c) = canon(p) {
        return c;
    }
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => {
                let cand = out.join(n);
                match std::fs::symlink_metadata(&cand) {
                    Ok(m) if m.file_type().is_symlink() && depth < 40 => {
                        match std::fs::read_link(&cand) {
                            Ok(t) => {
                                let t = if t.is_absolute() { t } else { out.join(t) };
                                out = realpath_depth(&t, depth + 1);
                            }
                            Err(_) => out = cand,
                        }
                    }
                    Ok(_) => out = canon(&cand).unwrap_or(cand),
                    Err(_) => out = cand,
                }
            }
        }
    }
    simplify(out)
}

fn rel_posix(full: &Path, root: &Path) -> String {
    full.strip_prefix(root)
        .map(|r| {
            r.components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default()
}

fn is_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

// ---- команды и git -----------------------------------------------------------------------------------------------

static SAFE_GIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\Agit[ \t]+(status|diff|log|show|branch|ls-files|rev-parse)([ \t]+[\w./^~:=,\-]+)*[ \t]*\z").unwrap()
});
static CONTROL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\x00-\x08\x0a-\x1f\x7f]").unwrap());
static SECRET_ENV_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)key|token|secret|passw|credential|auth").unwrap());
static GIT_UNSAFE_OPTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:--no-index|--output(=.*)?|-o.*|--ext-diff|--exec(=.*)?|--textconv|-C.*|--git-dir(=.*)?|--work-tree(=.*)?|--namespace(=.*)?|--super-prefix(=.*)?|--help|-h)$").unwrap()
});
static GIT_BRANCH_WRITE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:-[dDfmMcC]+|--force|--delete|--move|--copy|--set-upstream-to(=.*)?|-u|--unset-upstream|--edit-description|--track|--no-track|--create-reflog|--recurse-submodules)$").unwrap()
});
static GIT_BRANCH_VIEW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:-[arvli]+|--(all|remotes|verbose|list|show-current|ignore-case|no-abbrev|no-column|no-color|abbrev(=\d+)?|column(=.*)?|color(=.*)?|(contains|no-contains|merged|no-merged|points-at|format|sort)=.*))$").unwrap()
});
static GIT_STATUS_VIEW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:-[sbz]+|-u(no|normal|all)?|--(short|branch|long|show-stash|null|renames|no-renames|ahead-behind|no-ahead-behind|column|no-column)|--porcelain(=v[12])?|--untracked-files(=(no|normal|all))?|--ignored(=(traditional|no|matching))?|--ignore-submodules(=(none|untracked|dirty|all))?)$").unwrap()
});
static GIT_SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:--stat(=[\d,]+)?|--shortstat|--numstat|--name-only|--name-status|--compact-summary|--summary|--no-patch|-s)$").unwrap()
});
static GIT_VIEW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:--oneline|--graph|--decorate(=(short|full|auto|no))?|--no-decorate|--(format|pretty)=(oneline|short|reference)?|-n|-n?\d+|--(max-count|skip|abbrev)=\d+|--(since|after|until|before|author|committer|grep)=.+|--(all|branches|tags|remotes|first-parent|merges|no-merges|reverse|topo-order|date-order|follow)|--(abbrev-commit|no-abbrev-commit|no-color|relative-date|cached|staged|no-renames)|--color(=(always|never|auto))?|--date=(short|iso|iso-strict|rfc|relative|local|human|unix)|--diff-filter=[A-Za-z]+)$").unwrap()
});
static DRIVE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z]:[\\/]").unwrap());

fn opt_value(token: &str) -> &str {
    if token.starts_with('-') {
        if let Some((_, v)) = token.split_once('=') {
            return v;
        }
    }
    token
}

fn path_outside(token: &str, root: Option<&Path>) -> bool {
    let tok = opt_value(token);
    if DRIVE_RE.is_match(tok) || tok.starts_with('/') || tok.starts_with('\\') {
        return true;
    }
    let path = tok.split_once(':').map(|(_, b)| b).unwrap_or(tok);
    if split_seps(path).any(|s| s == "..") {
        return true;
    }
    if let Some(root) = root {
        if (tok.contains('/') || tok.contains('\\')) && !tok.contains(':') {
            let base = realpath(root);
            return !realpath(&base.join(tok)).starts_with(&base);
        }
    }
    false
}

fn secret_arg(token: &str) -> bool {
    let tok = opt_value(token);
    let path = tok.rsplit(':').next().unwrap_or(tok);
    split_seps(path)
        .filter(|s| !s.is_empty())
        .any(is_secret_name)
}

fn git_view_refused(sub: &str, args: &[&str]) -> bool {
    let head = match args.iter().position(|a| *a == "--") {
        Some(i) => &args[..i],
        None => args,
    };
    if head.iter().any(|a| {
        if a.starts_with('-') {
            !GIT_VIEW.is_match(a) && !GIT_SUMMARY.is_match(a)
        } else {
            a.contains(':')
        }
    }) {
        return true;
    }
    if sub == "log" {
        return false;
    }
    !head.iter().any(|a| GIT_SUMMARY.is_match(a)) || (sub == "show" && head.contains(&"-n"))
}

/// `needs_approval`: без подтверждения — только status, branch (просмотр), ls-files, rev-parse и сводки log/diff/show.
pub fn needs_approval(command: &str, root: Option<&Path>) -> bool {
    let cmd = command.trim();
    if let Some(r) = root {
        if !r.join(".git").exists() {
            return true;
        }
    }
    if CONTROL_RE.is_match(cmd) || !SAFE_GIT_RE.is_match(cmd) {
        return true;
    }
    let words: Vec<&str> = cmd.split_whitespace().collect();
    let (sub, args) = (words[1], &words[2..]);
    if args.iter().any(|a| GIT_UNSAFE_OPTS.is_match(a))
        || args
            .iter()
            .filter(|a| **a != "--")
            .any(|a| path_outside(a, root) || secret_arg(a))
    {
        return true;
    }
    match sub {
        "log" | "diff" | "show" => git_view_refused(sub, args),
        "status" => args
            .iter()
            .any(|a| a.starts_with('-') && *a != "--" && !GIT_STATUS_VIEW.is_match(a)),
        "branch" => {
            if args.iter().any(|a| {
                GIT_BRANCH_WRITE.is_match(a) || (a.starts_with('-') && !GIT_BRANCH_VIEW.is_match(a))
            }) {
                return true;
            }
            !args.iter().any(|a| *a == "--list" || *a == "-l")
                && args.iter().any(|a| !a.starts_with('-'))
        }
        _ => false,
    }
}

/// Аргументы git для команды без подтверждения; `show` получает `^{commit}` у ревизий.
pub fn git_words(command: &str) -> Vec<String> {
    let mut words: Vec<String> = command
        .split_whitespace()
        .skip(1)
        .map(String::from)
        .collect();
    if words.first().map(String::as_str) == Some("show") {
        let end = words.iter().position(|w| w == "--").unwrap_or(words.len());
        for w in words.iter_mut().take(end).skip(1) {
            if !w.starts_with('-') {
                w.push_str("^{commit}");
            }
        }
    }
    words
}

fn git_env() -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    for (k, v) in [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("LC_ALL", "C.UTF-8"),
        ("NoDefaultCurrentDirectoryInExePath", "1"),
    ] {
        env.insert(k.into(), v.into());
    }
    env.remove("GIT_DIR");
    env.remove("GIT_WORK_TREE");
    env
}

/// Окружение дочерних процессов: без секретных переменных хаба.
pub fn command_env() -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = std::env::vars()
        .filter(|(k, _)| !SECRET_ENV_RE.is_match(k) && !k.to_uppercase().starts_with("BLACKFOX_"))
        .collect();
    if let Ok(v) = std::env::var("BLACKFOX_NO_SHELL") {
        if !v.is_empty() {
            env.insert("BLACKFOX_NO_SHELL".into(), v);
        }
    }
    env
}

#[cfg(windows)]
fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000);
}
#[cfg(not(windows))]
fn no_window(_cmd: &mut Command) {}

/// (код, stdout, stderr).
type Captured = (i32, Vec<u8>, Vec<u8>);

/// Запуск с таймаутом: Some((код, stdout, stderr)) или None — снят по таймауту.
fn capture(
    cmd: &mut Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
) -> std::io::Result<Option<Captured>> {
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    no_window(cmd);
    let mut child = cmd.spawn()?;
    if let Some(data) = input {
        if let Some(mut w) = child.stdin.take() {
            std::thread::spawn(move || {
                use std::io::Write;
                let _ = w.write_all(&data);
            });
        }
    }
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let to = std::thread::spawn(move || {
        let mut b = vec![];
        let _ = out.read_to_end(&mut b);
        b
    });
    let te = std::thread::spawn(move || {
        let mut b = vec![];
        let _ = err.read_to_end(&mut b);
        b
    });
    let t0 = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if t0.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let o = to.join().unwrap_or_default();
    let e = te.join().unwrap_or_default();
    Ok(status.map(|s| (exit_code(&s), o, e)))
}

fn exit_code(s: &std::process::ExitStatus) -> i32 {
    if let Some(c) = s.code() {
        return c;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = s.signal() {
            return -sig;
        }
    }
    -1
}

pub struct GitOut {
    pub rc: i32,
    pub out: String,
    pub err: String,
}

#[derive(Clone)]
pub struct Git {
    pub nohooks: String,
}

#[derive(Default)]
pub struct GitOpts<'a> {
    pub timeout: Option<u64>,
    pub nocheck: bool,
    pub attrs: Option<&'a str>,
    /// Отдельный индекс (`index_path` Python): осмотр не меняет настоящий индекс рабочей копии
    pub index: Option<&'a Path>,
}

impl Git {
    pub fn run(&self, cwd: &Path, args: &[&str]) -> CResult<GitOut> {
        self.run_with(cwd, args, GitOpts::default())
    }

    pub fn run_nocheck(&self, cwd: &Path, args: &[&str]) -> CResult<GitOut> {
        self.run_with(
            cwd,
            args,
            GitOpts {
                nocheck: true,
                ..Default::default()
            },
        )
    }

    /// `Git.run`: attrs — коммит, чьи .gitattributes действуют вместо рабочей папки.
    pub fn run_with(&self, cwd: &Path, args: &[&str], o: GitOpts<'_>) -> CResult<GitOut> {
        let timeout = o.timeout.unwrap_or(60);
        let mut cmd = Command::new("git");
        cmd.arg("-c")
            .arg(format!("core.hooksPath={}", self.nohooks))
            .args(["-c", "core.fsmonitor=false", "-c", "core.quotepath=false"])
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(git_env());
        if let Some(a) = o.attrs {
            cmd.env("GIT_ATTR_SOURCE", a);
        }
        if let Some(i) = o.index {
            cmd.env("GIT_INDEX_FILE", i);
        }
        let r = match capture(&mut cmd, None, Duration::from_secs(timeout)) {
            Ok(Some(r)) => r,
            Ok(None) => return cerr(format!("git: таймаут {timeout} с")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if cwd.is_dir() {
                    return cerr("git не найден в PATH");
                }
                return cerr(format!("git {}: папка недоступна", args[0]));
            }
            Err(e) => return cerr(format!("git {}: {}", args[0], e)),
        };
        let out = String::from_utf8_lossy(&r.1).to_string();
        let err = String::from_utf8_lossy(&r.2).trim().to_string();
        if !o.nocheck && r.0 != 0 {
            let why = if err.is_empty() { out.trim() } else { &err };
            return cerr(format!("git {}: {}", args[0], clipc(why.trim(), 600)));
        }
        Ok(GitOut { rc: r.0, out, err })
    }
}

/// `process_tree.resolve`: абсолютный путь программы или None; папка команды не просматривается.
pub fn resolve_program(name: &str, cwd: &Path, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_absolute() {
        return Some(p.to_path_buf());
    }
    if p.parent().is_some_and(|d| !d.as_os_str().is_empty()) {
        return Some(cwd.join(p));
    }
    let windows = cfg!(windows);
    let path = env
        .iter()
        .find(|(k, _)| {
            if windows {
                k.to_uppercase() == "PATH"
            } else {
                k.as_str() == "PATH"
            }
        })
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let mut folders: Vec<String> = std::env::split_paths(&path)
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    let mut names = vec![name.to_string()];
    if windows {
        let root = std::env::var("SystemRoot")
            .ok()
            .or_else(|| env.get("SystemRoot").cloned())
            .unwrap_or_default();
        folders.insert(0, root.clone());
        folders.insert(0, format!("{root}\\System32"));
        if p.extension().is_none() {
            names = vec![format!("{name}.exe")];
        }
    }
    for folder in folders {
        let folder = folder.trim().trim_matches('"');
        let f = Path::new(folder);
        if !f.is_absolute() {
            continue;
        }
        for cand in &names {
            let full = f.join(cand);
            if full.is_file() && executable(&full) {
                return Some(full);
            }
        }
    }
    None
}

#[cfg(unix)]
fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}
#[cfg(not(unix))]
fn executable(_p: &Path) -> bool {
    true
}

/// Снять дерево процесса: группа процессов (Unix) или taskkill /T (Windows).
pub(crate) fn stop_tree(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        no_window(&mut c);
        let _ = c.status();
    }
}

/// `process_tree.run`: вывод (stdout+stderr) с ограничением хвоста, таймаут и отмена снимают всё дерево процесса.
pub fn run_argv(
    argv: &[String],
    cwd: &Path,
    mut env: BTreeMap<String, String>,
    timeout: u64,
    cancel: Option<&AtomicBool>,
    max_output: usize,
) -> Value {
    let start = Instant::now();
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return json!({"exit_code": -1, "output": "", "output_truncated": false, "duration_ms": 0,
            "timed_out": false, "cancelled": true, "tree_stopped": true});
    }
    env.insert("NoDefaultCurrentDirectoryInExePath".into(), "1".into());
    let Some(program) = resolve_program(&argv[0], cwd, &env) else {
        return json!({"exit_code": 127, "output": format!("command not found: {}", argv[0]), "output_truncated": false,
            "duration_ms": 0, "timed_out": false, "cancelled": false, "tree_stopped": true});
    };
    let (reader, writer) = match std::io::pipe() {
        Ok(p) => p,
        Err(e) => {
            return json!({"exit_code": -1, "output": format!("pipe: {e}"), "output_truncated": false, "duration_ms": 0,
            "timed_out": false, "cancelled": false, "tree_stopped": true})
        }
    };
    let mut cmd = Command::new(&program);
    cmd.args(&argv[1..])
        .current_dir(cwd)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null());
    match writer.try_clone() {
        Ok(w2) => {
            cmd.stdout(w2).stderr(writer);
        }
        Err(_) => {
            cmd.stdout(writer).stderr(Stdio::null());
        }
    }
    no_window(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return json!({"exit_code": 127, "output": format!("command not started: {e}"), "output_truncated": false,
            "duration_ms": 0, "timed_out": false, "cancelled": false, "tree_stopped": true})
        }
    };
    drop(cmd); // концы канала у хаба закрыты: чтение кончится, когда закроется у дерева процесса
    let tail = Arc::new(Mutex::new((Vec::<u8>::new(), 0usize)));
    let t2 = tail.clone();
    let cap = max_output * 4;
    let pump = std::thread::spawn(move || {
        let mut r = reader;
        let mut buf = [0u8; 4096];
        loop {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    let mut g = t2.lock().unwrap();
                    g.1 += n;
                    g.0.extend_from_slice(&buf[..n]);
                    if g.0.len() > cap {
                        let cut = g.0.len() - cap;
                        g.0.drain(..cut);
                    }
                }
            }
        }
    });
    let pid = child.id();
    let (mut timed_out, mut cancelled) = (false, false);
    let status = loop {
        if let Ok(Some(s)) = child.try_wait() {
            break Some(s);
        }
        timed_out = start.elapsed().as_secs_f64() >= timeout as f64;
        cancelled = cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        if timed_out || cancelled {
            stop_tree(pid);
            let _ = child.kill();
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    stop_tree(pid); // и потомков, переживших успешную оболочку
    let t0 = Instant::now();
    while !pump.is_finished() && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let (bytes, total) = {
        let g = tail.lock().unwrap();
        (g.0.clone(), g.1)
    };
    let output = String::from_utf8_lossy(&bytes).to_string();
    let n = output.chars().count();
    let truncated = n > max_output || total > bytes.len();
    let output = if truncated {
        let skip = n.saturating_sub(max_output - 1);
        format!("…{}", output.chars().skip(skip).collect::<String>())
    } else {
        output
    };
    json!({"exit_code": status.map(|s| exit_code(&s)).unwrap_or(-1), "output": output, "output_truncated": truncated,
        "duration_ms": start.elapsed().as_millis() as i64, "timed_out": timed_out, "cancelled": cancelled,
        "tree_stopped": if cfg!(windows) { json!(true) } else { Value::Null }, "process_group_stopped": !cfg!(windows)})
}

// ---- текст -------------------------------------------------------------------------------------------------------

/// `str.splitlines()`.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    let mut it = text.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let brk = matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if brk {
            out.push(&text[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' {
                if let Some(&(j, '\n')) = it.peek() {
                    it.next();
                    end = j + 1;
                }
            }
            start = end;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// `physical_lines`: \r\n, \r, \n; пустой хвост отбрасывается.
pub fn physical_lines(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let b = text.as_bytes();
    let (mut start, mut i) = (0, 0);
    while i < b.len() {
        if b[i] == b'\r' || b[i] == b'\n' {
            out.push(&text[start..i]);
            i += if b[i] == b'\r' && i + 1 < b.len() && b[i + 1] == b'\n' {
                2
            } else {
                1
            };
            start = i;
        } else {
            i += 1;
        }
    }
    out.push(&text[start..]);
    if out.last() == Some(&"") {
        out.pop();
    }
    out
}

pub fn sha_hex(raw: &[u8]) -> String {
    hex::encode(Sha256::digest(raw))
}

/// sha256 байтов файла; пустая строка — файла нет.
pub fn content_sha(raw: Option<&[u8]>) -> String {
    raw.map(sha_hex).unwrap_or_default()
}

/// `int(x or default)` — значения JSON как их понял бы Python.
pub fn py_int(v: Option<&Value>, default: i64) -> CResult<i64> {
    if !truthy(v) {
        return Ok(default);
    }
    match v.unwrap() {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => Ok(n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(default)),
        Value::String(s) => s.trim().replace('_', "").parse::<i64>().map_err(|_| {
            CodeError(format!(
                "invalid literal for int() with base 10: '{}'",
                clipc(s, 60)
            ))
        }),
        _ => cerr("число: неверное значение"),
    }
}

fn replace_fragment(raw: &[u8], old: &str, new: &str, all: bool) -> CResult<(Vec<u8>, usize)> {
    let text = std::str::from_utf8(raw).map_err(|_| CodeError("файл не в UTF-8".into()))?;
    let (mut old, mut new) = (old.to_string(), new.to_string());
    if text.contains("\r\n") && !old.contains('\r') {
        old = old.replace('\n', "\r\n");
        new = new.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    let n = text.matches(old.as_str()).count();
    if n == 0 {
        return cerr("фрагмент не найден (точное совпадение, включая пробелы). Прочитайте файл заново и скопируйте фрагмент как есть");
    }
    if n > 1 && !all {
        return cerr(format!(
            "фрагмент встречается {n} раз: добавьте контекст или replace_all=true"
        ));
    }
    if raw.len() as i64 + n as i64 * (new.len() as i64 - old.len() as i64) > MAX_FILE_WRITE as i64 {
        return cerr(format!("результат больше {} КБ", MAX_FILE_WRITE / 1024));
    }
    let out = if all {
        text.replace(old.as_str(), &new)
    } else {
        text.replacen(old.as_str(), &new, 1)
    };
    Ok((out.into_bytes(), n))
}

fn strict_flag(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s.trim().to_lowercase() == "true",
        _ => false,
    }
}

// ---- журнал и подтверждения ----------------------------------------------------------------------------------------

/// Карточка, ждущая решения человека (code_tools.Approval): решение относится к показанной команде.
pub struct Approval {
    pub sha: String,
    st: Mutex<(Option<bool>, String, bool)>, // решение, подтверждённый отпечаток, решено
}

impl Approval {
    pub fn new(shown: &str) -> Self {
        Approval {
            sha: sha_hex(shown.as_bytes()),
            st: Mutex::new((None, String::new(), false)),
        }
    }

    /// -> Some(true); None — присланный отпечаток не совпал с показанным.
    pub fn decide(&self, approve: bool, sha: Option<&str>) -> Option<bool> {
        if approve {
            if let Some(s) = sha {
                if !ct_eq(s.as_bytes(), self.sha.as_bytes()) {
                    return None;
                }
            }
        }
        let mut g = self.st.lock().unwrap();
        g.0 = Some(approve);
        g.1 = if approve {
            sha.map(String::from).unwrap_or_else(|| self.sha.clone())
        } else {
            String::new()
        };
        g.2 = true;
        Some(true)
    }

    /// -> (решение, истёк ли срок).
    pub fn wait(&self, stopped: &AtomicBool, timeout: Option<f64>) -> (Option<bool>, bool) {
        let deadline = timeout
            .filter(|t| *t > 0.0)
            .map(|t| Instant::now() + Duration::from_secs_f64(t));
        loop {
            if self.st.lock().unwrap().2
                || stopped.load(Ordering::Relaxed)
                || deadline.is_some_and(|d| Instant::now() > d)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        let expired = deadline.is_some_and(|d| Instant::now() > d);
        (self.st.lock().unwrap().0, expired)
    }

    pub fn allows(&self, shown: &str) -> bool {
        let g = self.st.lock().unwrap();
        g.0 == Some(true) && ct_eq(g.1.as_bytes(), sha_hex(shown.as_bytes()).as_bytes())
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Откат записи пакета: (байты ли, путь, прежние байты, исходный путь переименования).
type Undo = (bool, PathBuf, Option<Vec<u8>>, Option<PathBuf>);

#[derive(Default)]
pub struct SessState {
    pub seq: i64,
    events: Vec<(String, Value)>,
    pub pending: Vec<(String, Arc<Approval>)>,
    pub agent_running: bool,
    pub manual_running: bool,
    pub closed: bool,
    pub verification: Value,
}

/// Хук хаба перед каждой командой в worktree (RUN_GATE): None — выполнять, иначе текст отказа.
pub type RunGate = dyn Fn(&Session, &str) -> Option<String> + Send + Sync;

/// Одна сессия разработки: worktree + ветка + журнал событий агента.
pub struct Session {
    pub rec: Value,
    /// замок файловых операций и git (Python: session.lock); порядок: io раньше st
    pub io: Mutex<()>,
    pub st: Mutex<SessState>,
    pub cancel: Arc<AtomicBool>,
    pub git: Git,
    pub mgr_root: PathBuf,
    pub run_gate: Option<Arc<RunGate>>,
    /// Режим основной папки хаба (hub_dev.HubSession): закрытые каталоги данных. Пусто — обычная сессия-ветка.
    /// В этом режиме закрыты и скрытые пути, а git_diff — рабочая папка относительно HEAD.
    pub hub_closed: Vec<PathBuf>,
    /// Файловая область задания (studio_files.FileScope): разрешённый файл или папка. None — обычная сессия.
    pub scope: Option<FileScope>,
}

/// Разрешённая область модели: пути от папки области или только имя выданного файла.
pub struct FileScope {
    pub target: PathBuf,
    pub single_file: bool,
    pub root_identity: (u64, u64),
    pub trusted_root: Option<PathBuf>,
}

fn dev_ino(p: &Path) -> Option<(u64, u64)> {
    crate::studio::managed_fs::path_meta(p)
        .ok()
        .map(|m| (m.dev, m.ino))
}

fn ts_now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

impl Session {
    pub fn new(rec: Value, git: Git, mgr_root: PathBuf, run_gate: Option<Arc<RunGate>>) -> Self {
        Session {
            rec,
            io: Mutex::new(()),
            st: Mutex::new(SessState {
                verification: Value::Null,
                ..Default::default()
            }),
            cancel: Arc::new(AtomicBool::new(false)),
            git,
            mgr_root,
            run_gate,
            hub_closed: vec![],
            scope: None,
        }
    }

    /// `FileScope(value, protected, trusted_root=)`: сессия над проверенной областью задания.
    pub fn scoped(
        value: &str,
        protected: &[PathBuf],
        trusted_root: Option<&Path>,
    ) -> CResult<Session> {
        let target =
            crate::studio::scope::file_scope(value, protected, trusted_root).map_err(CodeError)?;
        let single_file = !target.is_dir();
        let root = if single_file {
            target.parent().map(Path::to_path_buf).unwrap_or_default()
        } else {
            target.clone()
        };
        let identity = dev_ino(&root)
            .ok_or_else(|| CodeError("Родительская папка файла должна существовать".into()))?;
        let mut s = Session::new(
            json!({"worktree": root.to_string_lossy(), "id": "scoped-files"}),
            Git {
                nohooks: String::new(),
            },
            PathBuf::new(),
            None,
        );
        s.scope = Some(FileScope {
            target,
            single_file,
            root_identity: identity,
            trusted_root: trusted_root.map(Path::to_path_buf),
        });
        Ok(s)
    }

    /// Проверки FileScope.resolve поверх обычных: папка та же, имена допустимы, путь внутри области, файл обычный.
    fn scope_refusal(&self, parts: &[String]) -> CResult<()> {
        let Some(sc) = &self.scope else {
            return Ok(());
        };
        let root = self.wt();
        if dev_ino(&root) != Some(sc.root_identity) {
            return cerr("Разрешённая папка изменилась");
        }
        let mut candidate = root.clone();
        for p in parts {
            candidate.push(p);
        }
        let trusted = sc.trusted_root.as_deref();
        crate::studio::scope::check_names(&candidate, trusted).map_err(CodeError)?;
        let entry = crate::studio::scope::checked_stat(&candidate).map_err(CodeError)?;
        let full = realpath(&candidate);
        crate::studio::scope::check_names(&full, trusted).map_err(CodeError)?;
        if !full.starts_with(realpath(&root)) || (sc.single_file && full != sc.target) {
            return cerr("Путь выходит за пределы разрешённой области");
        }
        if entry.is_some_and(|m| !(m.is_dir() || m.is_file())) {
            return cerr("Доступны только обычные файлы и папки");
        }
        Ok(())
    }

    /// `HubSession._closed`: причина закрытия пути основной папки хаба или "".
    pub fn hub_refusal(&self, full: &Path, root: &Path) -> &'static str {
        if self.hub_closed.is_empty() {
            return "";
        }
        if rel_posix(full, root).split('/').any(|p| p.starts_with('.')) {
            return "скрытый путь недоступен";
        }
        if self.hub_closed.iter().any(|c| full.starts_with(c)) {
            return "каталог данных недоступен";
        }
        ""
    }

    pub fn r(&self, k: &str) -> &str {
        self.rec.get(k).and_then(Value::as_str).unwrap_or("")
    }

    pub fn id(&self) -> &str {
        self.r("id")
    }

    pub fn wt(&self) -> PathBuf {
        PathBuf::from(self.r("worktree"))
    }

    pub fn state(&self) -> MutexGuard<'_, SessState> {
        self.st.lock().unwrap()
    }

    pub fn lock_io(&self) -> MutexGuard<'_, ()> {
        self.io.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn public(&self, ws_name: &str) -> Value {
        let mut m = Map::new();
        for k in [
            "id",
            "ws_id",
            "title",
            "branch",
            "base_branch",
            "base_commit",
            "created",
        ] {
            m.insert(k.into(), self.rec.get(k).cloned().unwrap_or(Value::Null));
        }
        m.insert("agent_running".into(), json!(self.state().agent_running));
        m.insert("workspace".into(), json!(ws_name));
        Value::Object(m)
    }

    // ---- журнал событий ----
    /// Создать или обновить событие.
    pub fn emit(&self, event_id: &str, fields: Value) -> Value {
        let mut st = self.state();
        st.seq += 1;
        let seq = st.seq;
        let pos = st.events.iter().position(|(id, _)| id == event_id);
        let mut ev = match pos {
            Some(i) => st.events.remove(i).1,
            None => json!({"id": event_id, "ts": ts_now()}),
        };
        if let (Some(m), Value::Object(f)) = (ev.as_object_mut(), fields) {
            for (k, v) in f {
                m.insert(k, v);
            }
            m.insert("seq".into(), json!(seq));
        }
        st.events.push((event_id.to_string(), ev.clone()));
        if st.events.len() > MAX_EVENTS {
            let cut = st.events.len() - MAX_EVENTS;
            st.events.drain(..cut);
        }
        drop(st);
        // ход агентов — в «Терминал» (on_event)
        crate::term_console::touch(
            &format!("{}{}", crate::term_console::CODE_PREFIX, self.id()),
            event_id,
        );
        ev
    }

    pub fn event(&self, event_id: &str) -> Option<Value> {
        self.state()
            .events
            .iter()
            .find(|(id, _)| id == event_id)
            .map(|(_, e)| e.clone())
    }

    pub fn events_after(&self, after: i64, limit: usize) -> (Vec<Value>, i64) {
        let st = self.state();
        let mut out = vec![];
        for (_, ev) in st.events.iter().rev() {
            if ev.get("seq").and_then(Value::as_i64).unwrap_or(0) <= after {
                break;
            }
            out.push(ev.clone());
        }
        out.reverse();
        out.truncate(limit);
        let cur = out
            .last()
            .and_then(|e| e.get("seq").and_then(Value::as_i64))
            .unwrap_or(after.max(st.seq));
        (out, cur)
    }

    pub fn new_id(&self) -> String {
        crate::util::token_hex(4)
    }

    // ---- пути ----
    pub fn resolve(
        &self,
        rel: Option<&Value>,
        allow_empty: bool,
        secret_ok: bool,
    ) -> CResult<PathBuf> {
        let parts = clean_rel(rel, allow_empty)?;
        self.scope_refusal(&parts)?;
        if !secret_ok && parts.iter().any(|p| is_secret_name(p)) {
            return cerr(format!(
                "файл похож на секретный и недоступен: {}",
                clipc(parts.last().unwrap(), 60)
            ));
        }
        let root = realpath(&self.wt());
        let full = if parts.is_empty() {
            root.clone()
        } else {
            let mut p = root.clone();
            for part in &parts {
                p.push(part);
            }
            realpath(&p)
        };
        if !full.starts_with(&root) {
            return cerr("путь выходит за пределы проекта");
        }
        let inner = rel_posix(&full, &root);
        if inner.split('/').any(|p| p.to_lowercase() == ".git") {
            return cerr("недопустимый путь: .git");
        }
        if !secret_ok && inner.split('/').any(is_secret_name) {
            return cerr("ссылка ведёт к секретному пути");
        }
        let why = self.hub_refusal(&full, &root);
        if !why.is_empty() {
            return cerr(why);
        }
        Ok(full)
    }

    // ---- чтение ----
    pub fn tree(&self, rel: Option<&Value>) -> CResult<Value> {
        let d = self.resolve(rel, true, true)?;
        if !d.is_dir() {
            return cerr("не папка");
        }
        let mut entries: Vec<(bool, String, std::fs::DirEntry)> = std::fs::read_dir(&d)
            .map_err(|e| CodeError(format!("папка не читается: {}", e.kind())))?
            .filter_map(Result::ok)
            .map(|e| {
                let dir = e.file_type().is_ok_and(|t| t.is_dir());
                (dir, e.file_name().to_string_lossy().to_string(), e)
            })
            .collect();
        entries.sort_by_key(|a| (!a.0, a.1.to_lowercase()));
        let mut items = vec![];
        for (is_dir, name, e) in entries {
            if HIDDEN_DIRS.contains(&name.as_str()) || is_secret_name(&name) {
                continue;
            }
            if e.file_type().is_ok_and(|t| t.is_symlink()) {
                continue;
            }
            if self.scope.is_some() {
                let base = clean_rel(rel, true)?;
                let mut inner: Vec<String> = base.clone();
                inner.push(name.clone());
                if self
                    .resolve(Some(&json!(inner.join("/"))), false, true)
                    .is_err()
                {
                    continue;
                }
            }
            if !self.hub_closed.is_empty()
                && (name.starts_with('.')
                    || !self
                        .hub_refusal(&d.join(&name), &realpath(&self.wt()))
                        .is_empty())
            {
                continue;
            }
            let size = if is_dir {
                Value::Null
            } else {
                json!(e.metadata().map(|m| m.len()).unwrap_or(0))
            };
            items
                .push(json!({"name": name, "type": if is_dir {"dir"} else {"file"}, "size": size}));
            if items.len() >= MAX_TREE {
                break;
            }
        }
        let truncated = items.len() >= MAX_TREE;
        Ok(
            json!({"path": clean_rel(rel, true)?.join("/"), "entries": items, "truncated": truncated}),
        )
    }

    pub fn read(
        &self,
        rel: Option<&Value>,
        offset: Option<&Value>,
        limit: Option<&Value>,
    ) -> CResult<Value> {
        let p = self.resolve(rel, false, false)?;
        if !p.is_file() {
            return cerr(format!("файл не найден: {}", clipc(&rel_text(rel), 120)));
        }
        let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        if size > MAX_FILE_READ {
            return cerr(format!("файл больше {} МБ", MAX_FILE_READ / 1_048_576));
        }
        let raw =
            std::fs::read(&p).map_err(|e| CodeError(format!("файл не читается: {}", e.kind())))?;
        if raw[..raw.len().min(8192)].contains(&0) {
            return cerr("бинарный файл");
        }
        let text = String::from_utf8_lossy(&raw).to_string();
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let lines = if ext == "py" || ext == "pyi" {
            physical_lines(&text)
        } else {
            splitlines(&text)
        };
        let offset = py_int(offset, 1)?.max(1) as usize;
        let limit = py_int(limit, 400)?.clamp(1, 2000) as usize;
        let chunk: Vec<&str> = lines.iter().skip(offset - 1).take(limit).copied().collect();
        Ok(
            json!({"path": clean_rel(rel, false)?.join("/"), "text": chunk.join("\n"), "offset": offset, "lines": chunk.len(),
            "total_lines": lines.len(), "truncated": offset - 1 + limit < lines.len(), "size": size, "crlf": text.contains("\r\n")}),
        )
    }

    /// Обход как os.walk(top-down) с отбором папок walk_dirs: без скрытых, секретных и ссылок.
    /// `closed` — режим основной папки хаба: без скрытых имён и каталогов данных.
    fn walk(root: &Path, closed: &[PathBuf], visit: &mut dyn FnMut(&Path, &[String]) -> bool) {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            let (mut dirs, mut files) = (vec![], vec![]);
            for e in rd.filter_map(Result::ok) {
                let name = e.file_name().to_string_lossy().to_string();
                if !closed.is_empty() && name.starts_with('.') {
                    continue;
                }
                if e.path().is_dir() {
                    if closed.iter().any(|c| *c == dir.join(&name)) {
                        continue;
                    }
                    dirs.push(name);
                } else {
                    files.push(name);
                }
            }
            files.sort();
            if !visit(&dir, &files) {
                return;
            }
            let mut keep: Vec<String> = dirs
                .into_iter()
                .filter(|d| !is_hidden_dir(d) && !is_secret_name(d) && !is_link(&dir.join(d)))
                .collect();
            keep.sort();
            for d in keep.into_iter().rev() {
                stack.push(dir.join(d));
            }
        }
    }

    /// Поиск по тексту файлов worktree (regex — по движку без возвратов, шаблон не исполняется). Потолок — 5 с.
    pub fn search(
        &self,
        pattern: Option<&Value>,
        glob: Option<&Value>,
        regex: bool,
    ) -> CResult<Value> {
        let pattern = crate::util::str_or_empty(pattern);
        let plen = pattern.chars().count();
        if pattern.is_empty() || plen > 300 {
            return cerr("шаблон поиска: 1..300 символов");
        }
        let glob = clipc(&crate::util::str_or_empty(glob), 120);
        let src = if regex {
            pattern.clone()
        } else {
            regex::escape(&pattern)
        };
        let rx = regex::RegexBuilder::new(&src)
            .case_insensitive(true)
            .size_limit(1 << 22)
            .build()
            .map_err(|e| {
                CodeError(format!(
                    "некорректное регулярное выражение: {}",
                    clipc(&e.to_string(), 200)
                ))
            })?;
        let root = realpath(&self.wt());
        let deadline = Instant::now() + Duration::from_secs(SEARCH_SECONDS);
        let (mut hits, mut scanned, mut truncated) = (vec![], 0usize, false);
        Self::walk(&root, &self.hub_closed, &mut |dir, files| {
            for name in files {
                let path = dir.join(name);
                let rel = rel_posix(&path, &root);
                if closed_rel(&rel) || (!glob.is_empty() && !fnmatch(name, &glob)) {
                    continue;
                }
                match std::fs::symlink_metadata(&path) {
                    Ok(m) if !m.file_type().is_symlink() && m.len() <= MAX_SEARCH_FILE => {}
                    _ => continue,
                }
                let Ok(raw) = std::fs::read(&path) else {
                    continue;
                };
                if raw[..raw.len().min(8192)].contains(&0) {
                    continue;
                }
                scanned += 1;
                let text = String::from_utf8_lossy(&raw);
                for (n, line) in splitlines(&text).into_iter().enumerate() {
                    if rx.is_match(line) {
                        hits.push(
                            json!({"path": rel, "line": n + 1, "text": clipc(line.trim(), 200)}),
                        );
                        if hits.len() >= 100 {
                            truncated = true;
                            return false;
                        }
                    }
                }
                if Instant::now() > deadline || scanned > MAX_SEARCH_FILES {
                    truncated = true;
                    return false;
                }
            }
            true
        });
        Ok(json!({"hits": hits, "scanned": scanned, "truncated": truncated}))
    }

    /// Файлы по маске: по имени ('*.py') или по пути ('tests/test_*.py').
    pub fn find(&self, pattern: Option<&Value>) -> CResult<Value> {
        let pattern = crate::util::str_or_empty(pattern)
            .replace('\\', "/")
            .trim()
            .to_string();
        if pattern.is_empty() || pattern.chars().count() > 200 {
            return cerr("маска: 1..200 символов");
        }
        let root = realpath(&self.wt());
        let (mut out, mut truncated) = (vec![], false);
        Self::walk(&root, &self.hub_closed, &mut |dir, files| {
            for name in files {
                let rel = rel_posix(&dir.join(name), &root);
                if closed_rel(&rel)
                    || !(fnmatch(&rel, &pattern)
                        || (!pattern.contains('/') && fnmatch(name, &pattern)))
                {
                    continue;
                }
                out.push(rel);
                if out.len() >= 300 {
                    truncated = true;
                    return false;
                }
            }
            true
        });
        Ok(json!({"files": out, "truncated": truncated}))
    }

    // ---- запись ----
    /// Запись без замка сессии (вызывающий держит io).
    pub fn write_locked(&self, rel: Option<&Value>, text: Option<&Value>) -> CResult<Value> {
        let Some(Value::String(text)) = text else {
            return cerr("content: нужна строка");
        };
        if text.len() > MAX_FILE_WRITE {
            return cerr(format!("файл больше {} КБ", MAX_FILE_WRITE / 1024));
        }
        let p = self.resolve(rel, false, false)?;
        if p.exists() && !p.is_file() {
            return cerr("это не файл");
        }
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CodeError(format!("папка не создана: {}", e.kind())))?;
        }
        std::fs::write(&p, text.as_bytes())
            .map_err(|e| CodeError(format!("файл не записан: {}", e.kind())))?;
        Ok(json!({"path": clean_rel(rel, false)?.join("/"), "bytes": text.len()}))
    }

    pub fn write(&self, rel: Option<&Value>, text: Option<&Value>) -> CResult<Value> {
        let _g = self.lock_io();
        self.write_locked(rel, text)
    }

    pub fn edit(
        &self,
        rel: Option<&Value>,
        old: Option<&Value>,
        new: Option<&Value>,
        all: bool,
    ) -> CResult<Value> {
        self.edit_inner(rel, old, new, all, true)
    }

    /// `edit` под уже взятым замком сессии (`lock_io`).
    pub fn edit_locked(
        &self,
        rel: Option<&Value>,
        old: Option<&Value>,
        new: Option<&Value>,
        all: bool,
    ) -> CResult<Value> {
        self.edit_inner(rel, old, new, all, false)
    }

    fn edit_inner(
        &self,
        rel: Option<&Value>,
        old: Option<&Value>,
        new: Option<&Value>,
        all: bool,
        take_lock: bool,
    ) -> CResult<Value> {
        let (Some(Value::String(old)), Some(Value::String(new))) = (old, new) else {
            return cerr("old, new: нужны строки");
        };
        if old.is_empty() {
            return cerr("old_string пуст: для нового файла используйте write_file");
        }
        if old.chars().count().max(new.chars().count()) > MAX_FILE_WRITE {
            return cerr(format!("фрагмент больше {} КБ", MAX_FILE_WRITE / 1024));
        }
        let p = self.resolve(rel, false, false)?;
        if !p.is_file() {
            return cerr(format!("файл не найден: {}", clipc(&rel_text(rel), 120)));
        }
        let _g = take_lock.then(|| self.lock_io());
        let raw =
            std::fs::read(&p).map_err(|e| CodeError(format!("файл не читается: {}", e.kind())))?;
        if raw[..raw.len().min(8192)].contains(&0) {
            return cerr("бинарный файл");
        }
        let (out, n) = replace_fragment(&raw, old, new, all)?;
        std::fs::write(&p, out).map_err(|e| CodeError(format!("файл не записан: {}", e.kind())))?;
        Ok(json!({"path": clean_rel(rel, false)?.join("/"), "replaced": if all { n } else { 1 }}))
    }

    pub fn delete(&self, rel: Option<&Value>) -> CResult<Value> {
        let p = self.resolve(rel, false, false)?;
        if !p.is_file() {
            return cerr("файл не найден (удаляются только файлы)");
        }
        let _g = self.lock_io();
        std::fs::remove_file(&p).map_err(|e| CodeError(format!("файл не удалён: {}", e.kind())))?;
        Ok(json!({"path": clean_rel(rel, false)?.join("/"), "deleted": true}))
    }

    // ---- пакет правок ----
    pub fn patch_path(&self, rel: &Value) -> CResult<(PathBuf, String)> {
        let Value::String(s) = rel else {
            return cerr("path: укажите путь файла");
        };
        if s.is_empty() {
            return cerr("path: укажите путь файла");
        }
        let parts = clean_rel(Some(rel), false)?;
        let mut direct = realpath(&self.wt());
        for p in &parts {
            direct.push(p);
        }
        if is_link(&direct) {
            return cerr(format!(
                "ссылки и точки соединения пакет не правит: {}",
                clipc(s, 120)
            ));
        }
        let full = self.resolve(Some(rel), false, false)?;
        let rel = rel_posix(&full, &realpath(&self.wt()));
        Ok((full, rel))
    }

    fn write_atomic(p: &Path, data: &[u8]) -> std::io::Result<()> {
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = p.with_file_name(format!(".bf-patch-{}", crate::util::token_hex(6)));
        let r = std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, p));
        if r.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        r
    }

    /// `apply_batch`: несколько правок одной операцией; всё проверяется до первой записи, при сбое откат.
    pub fn apply_batch(
        &self,
        ops: Option<&Value>,
        expected: Option<&Map<String, Value>>,
    ) -> CResult<Value> {
        let Some(Value::Array(ops)) = ops else {
            return cerr(format!("ops: список из 1..{MAX_PATCH_OPS} правок"));
        };
        if ops.is_empty() || ops.len() > MAX_PATCH_OPS {
            return cerr(format!("ops: список из 1..{MAX_PATCH_OPS} правок"));
        }
        struct Row {
            op: String,
            path: (PathBuf, String),
            to: Option<(PathBuf, String)>,
            old: String,
            new: String,
            all: bool,
            data: Vec<u8>,
            n: usize,
            raw: Option<Vec<u8>>,
        }
        let mut plan: Vec<Row> = vec![];
        for op in ops {
            let Value::Object(o) = op else {
                return cerr("каждая правка — объект {op, path, ...}");
            };
            let kind = crate::util::str_or_empty(o.get("op"));
            let allowed: &[&str] = match kind.as_str() {
                "edit" => &["op", "path", "old", "new", "replace_all"],
                "write" => &["op", "path", "content"],
                "delete" => &["op", "path"],
                "rename" => &["op", "path", "to"],
                _ => return cerr("op: edit, write, delete или rename"),
            };
            let mut extra: Vec<&String> = o
                .keys()
                .filter(|k| !allowed.contains(&k.as_str()))
                .collect();
            if !extra.is_empty() {
                extra.sort();
                let list = extra
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return cerr(format!("лишние ключи в правке: {}", clipc(&list, 160)));
            }
            let path = match o.get("path") {
                Some(p) => Some(self.patch_path(p)?),
                None => None,
            };
            let to = match o.get("to") {
                Some(p) => Some(self.patch_path(p)?),
                None => None,
            };
            let Some(path) = path.filter(|p| !p.1.is_empty()) else {
                return cerr("path: укажите путь файла");
            };
            if kind == "rename" && to.is_none() {
                return cerr("rename: укажите to — новый путь файла");
            }
            let mut row = Row {
                op: kind.clone(),
                path,
                to,
                old: String::new(),
                new: String::new(),
                all: false,
                data: vec![],
                n: 0,
                raw: None,
            };
            if kind == "edit" {
                let (Some(Value::String(old)), Some(Value::String(new))) =
                    (o.get("old"), o.get("new"))
                else {
                    return cerr("old, new: нужны строки");
                };
                if old.is_empty() {
                    return cerr("old пуст: для нового файла используйте правку write");
                }
                if old.chars().count().max(new.chars().count()) > MAX_FILE_WRITE {
                    return cerr(format!("фрагмент больше {} КБ", MAX_FILE_WRITE / 1024));
                }
                row.old = old.clone();
                row.new = new.clone();
                row.all = strict_flag(o.get("replace_all"));
            } else if kind == "write" {
                let Some(Value::String(c)) = o.get("content") else {
                    return cerr("content: нужна строка");
                };
                row.data = c.as_bytes().to_vec();
                if row.data.len() > MAX_FILE_WRITE {
                    return cerr(format!("файл больше {} КБ", MAX_FILE_WRITE / 1024));
                }
            }
            plan.push(row);
        }
        let mut seen: Vec<&PathBuf> = vec![];
        for row in &plan {
            for p in std::iter::once(&row.path).chain(row.to.iter()) {
                if seen.contains(&&p.0) {
                    return cerr(format!("путь повторяется в пакете: {}", clipc(&p.1, 120)));
                }
                seen.push(&p.0);
            }
        }
        let _g = self.lock_io();
        for row in plan.iter_mut() {
            let (p, rel) = (&row.path.0, &row.path.1);
            let raw = if p.is_file() {
                Some(
                    std::fs::read(p)
                        .map_err(|e| CodeError(format!("файл не читается: {}", e.kind())))?,
                )
            } else {
                None
            };
            if p.exists() && !p.is_file() {
                return cerr(format!("это не файл: {}", clipc(rel, 120)));
            }
            if raw.as_ref().is_some_and(|r| r.len() as u64 > MAX_FILE_READ) {
                return cerr(format!(
                    "файл больше {} МБ, пакет его не правит: {}",
                    MAX_FILE_READ / 1_048_576,
                    clipc(rel, 120)
                ));
            }
            if let Some(want) = expected.and_then(|e| e.get(&p.to_string_lossy().to_string())) {
                if want.as_str() != Some(content_sha(raw.as_deref()).as_str()) {
                    return cerr(format!("{}: {STALE_READ}", clipc(rel, 120)));
                }
            }
            if matches!(row.op.as_str(), "edit" | "delete" | "rename") && raw.is_none() {
                return cerr(format!("файл не найден: {}", clipc(rel, 120)));
            }
            let binary = raw
                .as_ref()
                .is_some_and(|r| r[..r.len().min(8192)].contains(&0));
            if (row.op == "write" || row.op == "edit") && binary {
                return cerr(format!("бинарный файл: {}", clipc(rel, 120)));
            }
            if row.op == "edit" {
                let (d, n) = replace_fragment(raw.as_ref().unwrap(), &row.old, &row.new, row.all)
                    .map_err(|e| {
                    if e.0 == "файл не в UTF-8" {
                        CodeError(format!("файл не в UTF-8: {}", clipc(rel, 120)))
                    } else {
                        e
                    }
                })?;
                row.data = d;
                row.n = n;
            }
            if row.op == "rename" && row.to.as_ref().unwrap().0.exists() {
                return cerr(format!(
                    "на месте назначения уже есть файл: {}",
                    clipc(&row.to.as_ref().unwrap().1, 120)
                ));
            }
            row.raw = raw;
        }
        let mut undo: Vec<Undo> = vec![];
        let mut failure: Option<std::io::Error> = None;
        for row in &plan {
            let p = &row.path.0;
            let r = match row.op.as_str() {
                "edit" | "write" => Self::write_atomic(p, &row.data)
                    .map(|_| undo.push((true, p.clone(), row.raw.clone(), None))),
                "delete" => std::fs::remove_file(p)
                    .map(|_| undo.push((true, p.clone(), row.raw.clone(), None))),
                _ => {
                    let to = &row.to.as_ref().unwrap().0;
                    to.parent()
                        .map(std::fs::create_dir_all)
                        .unwrap_or(Ok(()))
                        .and_then(|_| std::fs::rename(p, to))
                        .map(|_| undo.push((false, to.clone(), None, Some(p.clone()))))
                }
            };
            if let Err(e) = r {
                failure = Some(e);
                break;
            }
        }
        if let Some(exc) = failure {
            let root = realpath(&self.wt());
            let mut broken = vec![];
            for (bytes, path, back, orig) in undo.into_iter().rev() {
                let r = if bytes {
                    match back {
                        None => std::fs::remove_file(&path),
                        Some(b) => Self::write_atomic(&path, &b),
                    }
                } else {
                    std::fs::rename(&path, orig.unwrap())
                };
                if r.is_err() {
                    broken.push(rel_posix(&path, &root));
                }
            }
            let kind = format!("{:?}", exc.kind());
            if !broken.is_empty() {
                return cerr(format!(
                    "пакет не выполнен ({kind}); не удалось восстановить: {} — проверьте папку",
                    clipc(&broken.join(", "), 300)
                ));
            }
            return cerr(format!("пакет не выполнен: {kind}"));
        }
        let (mut applied, mut revisions, mut py) = (vec![], Map::new(), vec![]);
        let is_py = |s: &str| {
            let l = s.to_lowercase();
            l.ends_with(".py") || l.ends_with(".pyi")
        };
        for row in &plan {
            let rel = row.path.1.clone();
            match row.op.as_str() {
                "edit" => {
                    applied.push(json!({"op": "edit", "path": rel, "replaced": row.n}));
                    revisions.insert(rel.clone(), json!(sha_hex(&row.data)));
                }
                "write" => {
                    applied.push(json!({"op": "write", "path": rel, "bytes": row.data.len()}));
                    revisions.insert(rel.clone(), json!(sha_hex(&row.data)));
                }
                "delete" => {
                    applied.push(json!({"op": "delete", "path": rel}));
                    revisions.insert(rel.clone(), json!(""));
                }
                _ => {
                    let target = row.to.as_ref().unwrap().1.clone();
                    applied.push(json!({"op": "rename", "path": rel, "to": target}));
                    revisions.insert(rel.clone(), json!(""));
                    revisions.insert(target.clone(), json!(content_sha(row.raw.as_deref())));
                    if is_py(&target) {
                        py.push(target);
                    }
                    continue;
                }
            }
            if (row.op == "edit" || row.op == "write") && is_py(&rel) {
                py.push(rel);
            }
        }
        Ok(json!({"applied": applied, "revisions": revisions, "py": py}))
    }

    // ---- git ----
    pub fn git(&self, args: &[&str]) -> CResult<GitOut> {
        self.git.run(&self.wt(), args)
    }

    pub fn git_with(&self, args: &[&str], o: GitOpts<'_>) -> CResult<GitOut> {
        self.git.run_with(&self.wt(), args, o)
    }

    /// Всё из папки в служебный индекс; атрибуты — из базы.
    fn stage(&self) -> CResult<()> {
        let base = self.r("base_commit").to_string();
        self.git_with(
            &["add", "-A"],
            GitOpts {
                attrs: Some(&base),
                ..Default::default()
            },
        )?;
        Ok(())
    }

    fn changes(&self) -> CResult<Vec<Value>> {
        let out = self
            .git(&[
                "diff",
                "--cached",
                "--name-status",
                "-z",
                "-M",
                self.r("base_commit"),
            ])?
            .out;
        let parts: Vec<&str> = out.split('\0').collect();
        let mut files = vec![];
        let mut i = 0;
        while i + 1 < parts.len() {
            let code: String = parts[i].chars().take(1).collect();
            if (code == "R" || code == "C") && i + 2 < parts.len() {
                files.push(json!({"status": code, "path": parts[i + 2], "from": parts[i + 1]}));
                i += 3;
            } else {
                files.push(json!({"status": code, "path": parts[i + 1]}));
                i += 2;
            }
        }
        Ok(files)
    }

    pub fn status(&self) -> CResult<Vec<Value>> {
        let _g = self.lock_io();
        self.stage()?;
        self.changes()
    }

    /// Патч относительно базы без закрытых путей.
    pub fn diff(&self, rel: Option<&Value>) -> CResult<Value> {
        let scope = clean_rel(rel, true)?.join("/");
        if !self.hub_closed.is_empty() {
            // HubSession.diff: рабочая папка относительно HEAD, служебного индекса и базы сессии здесь нет
            if !scope.is_empty() {
                self.resolve(Some(&json!(scope)), false, false)?;
            }
            let mut args = vec![
                "diff",
                "--no-color",
                "--no-textconv",
                "--no-ext-diff",
                "--stat=120",
                "--patch",
                "HEAD",
                "--",
            ];
            if !scope.is_empty() {
                args.push(&scope);
            }
            let out = self.git(&args)?.out;
            let n = out.chars().count();
            return Ok(
                json!({"diff": clipc(&out, MAX_DIFF), "truncated": n > MAX_DIFF, "hidden": []}),
            );
        }
        let base = self.r("base_commit").to_string();
        let (out, hidden) = {
            let _g = self.lock_io();
            self.stage()?;
            let mut hidden: Vec<String> = vec![];
            for item in self.changes()? {
                let p = item.get("path").and_then(Value::as_str).unwrap_or("");
                let f = item.get("from").and_then(Value::as_str).unwrap_or("");
                if closed_rel(p) || closed_rel(f) {
                    for x in [p, f] {
                        if !x.is_empty() {
                            hidden.push(x.to_string());
                        }
                    }
                }
            }
            hidden.sort();
            hidden.dedup();
            if hidden.iter().map(|p| p.len() + 20).sum::<usize>() > MAX_HIDDEN_ARGS {
                return cerr(format!(
                    "в изменениях слишком много секретных файлов: {}, патч не показан",
                    hidden.len()
                ));
            }
            let excl: Vec<String> = hidden
                .iter()
                .map(|p| format!(":(exclude,literal){p}"))
                .collect();
            let mut args: Vec<&str> = vec![
                "diff",
                "--cached",
                "--no-color",
                "--no-textconv",
                "--no-ext-diff",
                "--stat=120",
                "--patch",
                &base,
                "--",
            ];
            if !scope.is_empty() {
                args.push(&scope);
            }
            args.extend(excl.iter().map(String::as_str));
            let out = self
                .git_with(
                    &args,
                    GitOpts {
                        attrs: Some(&base),
                        ..Default::default()
                    },
                )?
                .out;
            (out, hidden)
        };
        let shown: Vec<&String> = hidden
            .iter()
            .filter(|p| scope.is_empty() || **p == scope || p.starts_with(&format!("{scope}/")))
            .collect();
        let note = if shown.is_empty() {
            String::new()
        } else {
            format!(
                "[не показаны изменения секретных файлов: {}]\n",
                shown
                    .iter()
                    .take(20)
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let n = out.chars().count();
        Ok(
            json!({"diff": note + &clipc(&out, MAX_DIFF), "truncated": n > MAX_DIFF, "hidden": shown}),
        )
    }

    pub fn commit(&self, message: &str) -> CResult<Value> {
        let msg = clipc(
            message
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .trim(),
            200,
        );
        let msg = if msg.is_empty() {
            "BlackFox agent changes".to_string()
        } else {
            msg
        };
        let _g = self.lock_io();
        self.stage()?;
        if self
            .git
            .run_nocheck(&self.wt(), &["diff", "--cached", "--quiet"])?
            .rc
            == 0
        {
            return cerr("нет изменений для коммита");
        }
        self.git(&[
            "-c",
            "user.name=BlackFox Agent",
            "-c",
            "user.email=agent@blackfox.local",
            "commit",
            "-q",
            "-m",
            &msg,
        ])?;
        let head = self.git(&["rev-parse", "--short", "HEAD"])?.out;
        Ok(json!({"commit": head.trim(), "message": msg}))
    }

    /// `commit(message, expected_tree=)`: принятое дерево неизменно — при выпуске новые байты не индексируются.
    pub fn commit_expected(&self, message: &str, expected_tree: &str) -> CResult<Value> {
        let msg = clipc(
            message
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .trim(),
            200,
        );
        let msg = if msg.is_empty() {
            "BlackFox agent changes".to_string()
        } else {
            msg
        };
        let _g = self.lock_io();
        let head = self.git(&["rev-parse", "HEAD"])?.out.trim().to_string();
        let previous = self
            .git(&["rev-parse", &format!("{head}^{{tree}}")])?
            .out
            .trim()
            .to_string();
        if previous == expected_tree {
            return cerr("нет изменений для коммита");
        }
        let index = self.git(&["write-tree"])?.out.trim().to_string();
        if index != previous && index != expected_tree {
            return cerr("в индексе сессии подготовлены другие изменения");
        }
        let tip = self
            .git(&[
                "-c",
                "user.name=BlackFox Agent",
                "-c",
                "user.email=agent@blackfox.local",
                "commit-tree",
                expected_tree,
                "-p",
                &head,
                "-m",
                &msg,
            ])?
            .out
            .trim()
            .to_string();
        self.git(&["update-ref", "-m", &msg, "HEAD", &tip, &head])?;
        if index != expected_tree {
            self.git(&["read-tree", expected_tree])?;
        }
        let short = self.git(&["rev-parse", "--short", &tip])?.out;
        Ok(json!({"commit": short.trim(), "message": msg}))
    }

    fn git_guard(&self) -> [(String, String); 5] {
        let hooks = if self.git.nohooks.is_empty() {
            if cfg!(windows) { "nul" } else { "/dev/null" }.to_string()
        } else {
            self.git.nohooks.clone()
        };
        [
            ("GIT_CONFIG_COUNT".into(), "2".into()),
            ("GIT_CONFIG_KEY_0".into(), "core.fsmonitor".into()),
            ("GIT_CONFIG_VALUE_0".into(), "false".into()),
            ("GIT_CONFIG_KEY_1".into(), "core.hooksPath".into()),
            ("GIT_CONFIG_VALUE_1".into(), hooks),
        ]
    }

    /// Команда разработчика в worktree. Подтверждение — на вызывающем; RUN_GATE (danger_gate) — всегда.
    pub fn run(
        &self,
        command: &str,
        timeout: Option<&Value>,
        cancel: Option<&AtomicBool>,
    ) -> CResult<Value> {
        let command = command.trim();
        let n = command.chars().count();
        if n == 0 || n > MAX_COMMAND {
            return cerr(format!("команда: 1..{MAX_COMMAND} символов"));
        }
        if let Some(gate) = &self.run_gate {
            if let Some(why) = gate(self, command) {
                return cerr(why);
            }
        }
        let timeout = py_int(timeout, 120)?.clamp(1, 600) as u64;
        let mut env = command_env();
        for (k, v) in [
            ("PYTHONIOENCODING", "utf-8"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("CI", "1"),
        ] {
            env.insert(k.into(), v.into());
        }
        for (k, v) in self.git_guard() {
            env.insert(k, v);
        }
        let wt = self.wt();
        let argv: Vec<String> = if !needs_approval(command, Some(&wt)) {
            let git = resolve_program("git", &wt, &env)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| "git".into());
            std::iter::once(git).chain(git_words(command)).collect()
        } else if cfg!(windows) {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
            vec![
                format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                command.into(),
            ]
        } else {
            vec!["bash".into(), "-lc".into(), command.into()]
        };
        Ok(run_argv(&argv, &wt, env, timeout, cancel, MAX_OUTPUT))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globbing() {
        assert!(fnmatch_case(".env", ".env"));
        assert!(fnmatch_case(".env.local", ".env.*"));
        assert!(fnmatch_case("a/b/c.py", "*.py"));
        assert!(fnmatch_case("tests/test_x.py", "tests/test_*.py"));
        assert!(!fnmatch_case("x.pyc", "*.py"));
        assert!(fnmatch_case("a1", "a[0-9]"));
        assert!(!fnmatch_case("a1", "a[!0-9]"));
        assert!(is_secret_name("ID_RSA.pub"));
        assert!(is_secret_name("my_secret.json"));
        assert!(!is_secret_name("calc.py"));
    }

    #[test]
    fn rel_paths() {
        let v = |s: &str| json!(s);
        assert_eq!(clean_rel(Some(&v("a/./b")), false).unwrap(), vec!["a", "b"]);
        for bad in [
            "../x", "a/.git/x", "C:x", "/etc", "con.txt", "a:b", "x. ", "a/b.",
        ] {
            assert!(clean_rel(Some(&v(bad)), false).is_err(), "{bad}");
        }
        assert!(clean_rel(None, true).unwrap().is_empty());
    }

    #[test]
    fn approval_rule() {
        let n = |c: &str| needs_approval(c, None);
        assert!(!n("git status"));
        assert!(!n("git log --oneline -1"));
        assert!(n("git log -p -1"));
        assert!(!n("git diff --stat"));
        assert!(n("git diff"));
        assert!(n("git branch new"));
        assert!(!n("git branch --list"));
        assert!(n("git status\nrm -rf /"));
        assert!(n("git show HEAD:.env --stat"));
        assert!(n("git diff --stat ../x"));
        assert!(n("git -C / status"));
        assert!(n("python -m pytest"));
        assert_eq!(
            git_words("git show HEAD --stat"),
            vec!["show", "HEAD^{commit}", "--stat"]
        );
    }

    #[test]
    fn lines() {
        assert_eq!(splitlines("a\r\nb\rc\n"), vec!["a", "b", "c"]);
        assert_eq!(physical_lines("a\r\nb\n\n"), vec!["a", "b", ""]);
        assert_eq!(physical_lines(""), Vec::<&str>::new());
    }
}
