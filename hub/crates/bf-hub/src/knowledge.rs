//! Локальные знания (hub_knowledge.py) и действия knowledge_* маршрута `/api/code` (hub_parts/31_toolbox.py
//! `r_code20`).
//!
//! Индекс — `<папка знаний>/index.redb` (bf-db): файлы, куски текста 800–1200 символов, отпечаток настроек.
//! Полнотекстовый поиск вместо FTS5 — `bf_db::search` (ранжирование как `bm25()`, при равенстве — меньший id);
//! запрос — как у Python: слова `\w+`, каждое — фраза в кавычках, фразы через OR. Векторный поиск Python
//! (sqlite-vec — библиотека на C, и сервис эмбеддингов) в Rust-хабе не переносится: поиск только по словам,
//! режим `fts5`, это видно в заметке состояния. Прежний `index.sqlite3` переносится при первом открытии.
//!
//! Права как у Python: поиск по документации — любому вошедшему; прочее — супер-админ, состояние без
//! повторного пароля, изменения — с ним; kill-switch и danger_gate (channel `toolbox`), аудит `code20_*`.
//! Действия с программами (`code_status`, Gitea, эмбеддинги, редактор, `git`) — code_apps.rs.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use bf_db::search::{tokenize, Index, Mode, Term};
use bf_db::Read;
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::api::Ctx;
use crate::app::{is_super_admin_role, App};
use crate::http::Resp;

pub const MAX_FILE: u64 = 1024 * 1024;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FILES: usize = 5000;
const MAX_CHUNKS: usize = 30000;
const EXTENSIONS: [&str; 14] = [
    ".md", ".txt", ".rst", ".py", ".js", ".css", ".html", ".json", ".toml", ".ini", ".sh", ".ps1",
    ".sql", ".rs",
];
const PRIVATE: [&str; 12] = [
    ".git",
    ".claude",
    ".codex",
    ".agents",
    ".ssh",
    ".aws",
    "data",
    "node_modules",
    "__pycache__",
    "venv",
    ".venv",
    "downloads",
];
const SECRET_PATTERNS: [&str; 10] = [
    "*.key",
    "*.pem",
    "*.pfx",
    "*.p12",
    "*.crt",
    ".env*",
    "*secret*",
    "*credential*",
    "*password*",
    "*token*",
];
const NOTE_WORDS: &str = "Только поиск по словам: векторы ещё не подготовлены";

/// `KnowledgeError` — текст показывается пользователю; `Other` — общий отказ; `Shown` — показываемый отказ другого
/// класса (AppError менеджера, VMError); `Crash` — исключение, которое `r_code20` не перехватывает (ответ 500).
#[derive(Debug)]
pub enum KErr {
    Knowledge(String),
    Other(&'static str, String),
    Shown(&'static str, String),
    Crash(&'static str),
}

impl From<crate::code_apps::CErr> for KErr {
    fn from(e: crate::code_apps::CErr) -> Self {
        use crate::code_apps::CErr;
        match e {
            CErr::Shown(n, m) => KErr::Shown(n, m),
            CErr::Other(n) => KErr::Other(n, String::new()),
            CErr::Crash(n) => KErr::Crash(n),
        }
    }
}

type KResult<T> = Result<T, KErr>;

fn kerr<T>(m: impl Into<String>) -> KResult<T> {
    Err(KErr::Knowledge(m.into()))
}

fn os(e: impl std::fmt::Display) -> KErr {
    KErr::Other("OSError", e.to_string())
}

fn linked(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// 800–1200 символов; обычное перекрытие 200, короткий конец присоединяется. -> (начало в символах, текст).
pub fn chunks(text: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out = vec![];
    let mut start = 0usize;
    while start < n {
        let end = if n - start <= 1200 { n } else { start + 1000 };
        out.push((start, chars[start..end].iter().collect()));
        if end == n {
            break;
        }
        start = (end - 200).min(n - 800);
    }
    out
}

fn fnmatch(name: &str, pat: &str) -> bool {
    crate::cognitive::registry::fnmatch(name, pat)
}

fn starts_with(p: &Path, base: &Path) -> bool {
    p.starts_with(base)
}

/// Индекс в памяти и его хранилище.
struct Loaded {
    db: bf_db::Db,
    files: BTreeMap<String, String>,
    chunks: BTreeMap<i64, Value>,
    by_path: HashMap<String, Vec<i64>>,
    lens: HashMap<i64, u32>,
    total_len: u64,
    ix: Index,
    settings_fp: Option<String>,
}

impl Loaded {
    fn add_chunk(&mut self, id: i64, row: Value) {
        let text = row["text"].as_str().unwrap_or("").to_string();
        let path = row["path"].as_str().unwrap_or("").to_string();
        let n = tokenize(&text).len() as u32;
        self.lens.insert(id, n);
        self.total_len += n as u64;
        self.ix.add(id, &text);
        self.by_path.entry(path).or_default().push(id);
        self.chunks.insert(id, row);
    }

    fn del_file(&mut self, path: &str) {
        self.files.remove(path);
        for id in self.by_path.remove(path).unwrap_or_default() {
            self.chunks.remove(&id);
            self.ix.remove(id);
            if let Some(n) = self.lens.remove(&id) {
                self.total_len -= n as u64;
            }
        }
    }
}

pub struct Knowledge {
    pub root: PathBuf,
    pub source: PathBuf,
    pub data_dir: PathBuf,
    busy: AtomicBool,
    note: Mutex<String>,
    last: Mutex<Map<String, Value>>,
    state: Mutex<Option<Loaded>>,
}

pub(crate) fn settings_of(app: &App) -> Value {
    app.sec()
        .data
        .get("knowledge_settings")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(json!({}))
}

impl Knowledge {
    pub fn new(root: PathBuf, source: &Path, data_dir: &Path) -> Knowledge {
        Knowledge {
            root,
            source: crate::maps::resolve(source),
            data_dir: crate::maps::resolve(data_dir),
            busy: AtomicBool::new(false),
            note: Mutex::new(NOTE_WORDS.into()),
            last: Mutex::new(Map::new()),
            state: Mutex::new(None),
        }
    }

    pub fn roots(&self, settings: &Value) -> KResult<Vec<PathBuf>> {
        let default = json!([self.source.to_string_lossy()]);
        let values = settings.get("folders").unwrap_or(&default);
        let Some(list) = values.as_array().filter(|l| (1..=16).contains(&l.len())) else {
            return kerr("Укажите от 1 до 16 разрешённых папок");
        };
        let home = crate::maps::resolve(&PathBuf::from(
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .unwrap_or_default(),
        ));
        let mut out = vec![];
        for v in list {
            let Some(s) = v
                .as_str()
                .filter(|s| !s.is_empty() && s.chars().count() <= 1024)
            else {
                return kerr("Неверный путь папки знаний");
            };
            let p = crate::maps::resolve(Path::new(s));
            if !p.is_dir() || p.parent().is_none() || p == home || self.excluded(&p) {
                return kerr("Эту папку нельзя индексировать");
            }
            out.push(p);
        }
        Ok(out)
    }

    pub fn excluded(&self, path: &Path) -> bool {
        let p = crate::maps::resolve(path);
        if starts_with(&p, &self.data_dir) || starts_with(&p, &crate::maps::resolve(&self.root)) {
            return true;
        }
        let parts: Vec<String> = match p.strip_prefix(&self.source) {
            Ok(rel) => rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                .collect(),
            Err(_) => p
                .components()
                .skip(1)
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                .collect(),
        };
        if parts
            .iter()
            .any(|s| PRIVATE.contains(&s.as_str()) || s.starts_with('.'))
        {
            return true;
        }
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        SECRET_PATTERNS.iter().any(|pat| fnmatch(&name, pat))
            || [
                "config.json",
                "app.ini",
                "security.log",
                "account_activity.sqlite3",
            ]
            .contains(&name.as_str())
    }

    fn allowed(&self, path: &Path, roots: &[PathBuf]) -> bool {
        let suffix = path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        !linked(path)
            && !self.excluded(path)
            && EXTENSIONS.contains(&suffix.as_str())
            && roots
                .iter()
                .any(|r| crate::maps::resolve(path).starts_with(r))
    }

    fn is_docs(&self, path: &Path) -> bool {
        crate::maps::resolve(path).starts_with(self.source.join("docs"))
    }

    /// Открыть (или перенести из `index.sqlite3`) индекс и построить поиск в памяти.
    fn load(&self) -> KResult<std::sync::MutexGuard<'_, Option<Loaded>>> {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_some() {
            return Ok(g);
        }
        std::fs::create_dir_all(&self.root).map_err(os)?;
        let path = self.root.join("index.redb");
        let old = self.root.join("index.sqlite3");
        // перенос атомарный (bf_db::migrate): сбой посреди него не оставляет пустую index.redb
        bf_db::migrate::import_once(&path, &old, |db| {
            let t = bf_db::sqlite::read_all(&old)?;
            db.write(|w| {
                for r in t.get("files").cloned().unwrap_or_default() {
                    let (Some(p), Some(s)) =
                        (r.get("path").and_then(Value::as_str), r.get("stamp"))
                    else {
                        continue;
                    };
                    w.put("files", p, s)?;
                }
                for r in t.get("chunks").cloned().unwrap_or_default() {
                    let Some(id) = r.get("id").and_then(Value::as_i64) else {
                        continue;
                    };
                    w.put_id(
                        "chunks",
                        id,
                        &json!({"path": r.get("path"), "start": r.get("start"),
                        "text": r.get("text"), "docs": r.get("docs")}),
                    )?;
                }
                for r in t.get("meta").cloned().unwrap_or_default() {
                    if let (Some(k), Some(v)) =
                        (r.get("key").and_then(Value::as_str), r.get("value"))
                    {
                        w.set_meta(&format!("k:{k}"), v)?;
                    }
                }
                Ok(())
            })
        })
        .map_err(|e| {
            KErr::Knowledge(format!(
                "Не удалось перенести прежний индекс знаний (index.sqlite3): {e}"
            ))
        })?;
        let db = bf_db::Db::open(&path).map_err(os)?;
        let (files, rows, fp) = db
            .read(|r| Ok((r.scan("files")?, r.scan("chunks")?, r.meta("k:settings")?)))
            .map_err(os)?;
        let mut l = Loaded {
            db,
            files: files
                .into_iter()
                .map(|(k, v)| (k, v.as_str().unwrap_or("").to_string()))
                .collect(),
            chunks: BTreeMap::new(),
            by_path: HashMap::new(),
            lens: HashMap::new(),
            total_len: 0,
            ix: Index::new(),
            settings_fp: fp.and_then(|v| v.as_str().map(String::from)),
        };
        for (k, v) in rows {
            if let Some(id) = bf_db::key_id(&k) {
                l.add_chunk(id, v);
            }
        }
        *g = Some(l);
        Ok(g)
    }

    fn set_note(&self, n: &str) {
        *self.note.lock().unwrap_or_else(|e| e.into_inner()) = n.into();
    }

    pub fn status(&self) -> KResult<Value> {
        let g = self.load()?;
        let l = g.as_ref().unwrap();
        let mut out = json!({"files": l.files.len(), "chunks": l.chunks.len(), "vectors": 0,
            "indexing": self.busy.load(Ordering::SeqCst), "mode": "fts5",
            "note": *self.note.lock().unwrap_or_else(|e| e.into_inner())});
        for (k, v) in self.last.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            out[k] = v.clone();
        }
        Ok(out)
    }

    /// Обход разрешённых папок; изменения — одной транзакцией (ошибка предела — откат, как у Python).
    fn scan(&self, settings: &Value, blocked: &dyn Fn() -> bool) -> KResult<usize> {
        let roots = self.roots(settings)?;
        let fingerprint = crate::cognitive::contracts::dumps_sorted(settings);
        let mut g = self.load()?;
        let l = g.as_mut().unwrap();
        let mut previous = l.files.clone();
        let reset = l.settings_fp.as_deref() != Some(fingerprint.as_str());
        if reset {
            previous.clear();
        }
        let mut st = Scan {
            k: self,
            roots: &roots,
            blocked,
            seen: BTreeSet::new(),
            total: 0,
            count: 0,
            changed: vec![],
            n_chunks: if reset { 0 } else { l.chunks.len() },
            previous: &previous,
            replaced: BTreeSet::new(),
            l,
        };
        for root in &roots {
            st.walk(root, root)?;
        }
        let (seen, changed) = (st.seen, st.changed);
        // применение: сначала база, затем память; id без AUTOINCREMENT — max(rowid)+1 в момент вставки, как SQLite
        let mut drop_paths: BTreeSet<String> = previous
            .keys()
            .filter(|p| !seen.contains(*p))
            .cloned()
            .collect();
        if reset {
            drop_paths.extend(l.files.keys().cloned());
        }
        let mut ids: BTreeSet<i64> = if reset {
            BTreeSet::new()
        } else {
            l.chunks.keys().copied().collect()
        };
        let mut new_rows: Vec<NewFile> = vec![];
        for (path, stamp, parts) in changed {
            for id in l.by_path.get(&path).cloned().unwrap_or_default() {
                ids.remove(&id);
            }
            drop_paths.insert(path.clone());
            let docs = self.is_docs(Path::new(&path));
            let rows = parts
                .into_iter()
                .map(|(pos, t)| {
                    let nid = ids.last().copied().unwrap_or(0) + 1;
                    ids.insert(nid);
                    (
                        nid,
                        json!({"path": path, "start": pos, "text": t, "docs": docs as i64}),
                    )
                })
                .collect();
            new_rows.push((path, stamp, rows));
        }
        let dropped_ids: Vec<i64> = drop_paths
            .iter()
            .flat_map(|p| l.by_path.get(p).cloned().unwrap_or_default())
            .collect();
        let n_changed = new_rows.len();
        l.db.write(|w| {
            for p in &drop_paths {
                w.del("files", p)?;
            }
            for id in &dropped_ids {
                w.del_id("chunks", *id)?;
            }
            for (p, s, rows) in &new_rows {
                w.put("files", p, &json!(s))?;
                for (id, r) in rows {
                    w.put_id("chunks", *id, r)?;
                }
            }
            w.set_meta("k:settings", &json!(fingerprint))
        })
        .map_err(os)?;
        for p in &drop_paths {
            l.del_file(p);
        }
        for (p, s, rows) in new_rows {
            l.files.insert(p, s);
            for (id, r) in rows {
                l.add_chunk(id, r);
            }
        }
        l.settings_fp = Some(fingerprint);
        Ok(n_changed)
    }

    pub fn reindex(&self, app: &App, claimed: bool) -> KResult<Value> {
        if !claimed && self.busy.swap(true, Ordering::SeqCst) {
            return kerr("Индексация уже выполняется");
        }
        self.busy.store(true, Ordering::SeqCst);
        let r = (|| {
            let blocked = || crate::exec::halted(app);
            if blocked() {
                return kerr("Индексация остановлена выключателем безопасности");
            }
            // sqlite-vec — библиотека на C: векторы в Rust-хабе не подключаются
            self.set_note(if cfg!(windows) {
                "Только поиск по словам: vec0.dll не загрузилась"
            } else {
                "Только поиск по словам: загруженный vec0.dll предназначен для Windows"
            });
            let changed = self.scan(&settings_of(app), &blocked)?;
            *self.last.lock().unwrap_or_else(|e| e.into_inner()) =
                json!({"changed": changed}).as_object().unwrap().clone();
            self.status()
        })();
        self.busy.store(false, Ordering::SeqCst);
        r
    }

    pub fn start_reindex(self: &Arc<Self>) -> KResult<Value> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return kerr("Индексация уже выполняется");
        }
        let me = self.clone();
        crate::app::spawn_bg("knowledge-index", move |app| {
            if me.reindex(app, true).is_err() {
                me.set_note("Индексация не завершена. Проверьте папки и выключатель безопасности");
            }
            me.busy.store(false, Ordering::SeqCst);
        });
        Ok(json!({"indexing": true}))
    }

    pub fn search(
        &self,
        settings: &Value,
        query: Option<&Value>,
        k: Option<&Value>,
        docs_only: bool,
    ) -> KResult<Value> {
        let q = query.and_then(Value::as_str).unwrap_or("");
        let qlen = crate::security::py_strip(q).chars().count();
        let k = match k {
            None => Some(5),
            Some(v) => crate::util::as_int(Some(v)),
        };
        let Some(k) = k.filter(|k| {
            query.is_some_and(Value::is_string) && (1..=500).contains(&qlen) && (1..=20).contains(k)
        }) else {
            return kerr("Введите запрос до 500 символов, число ответов — от 1 до 20");
        };
        static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+").unwrap());
        let words: Vec<&str> = WORD.find_iter(q).map(|m| m.as_str()).take(32).collect();
        if words.is_empty() {
            return Ok(json!({"results": [], "mode": "fts5"}));
        }
        let roots = self.roots(settings)?;
        let g = self.load()?;
        let l = g.as_ref().unwrap();
        // удалённая папка/файл или изменённый путь не выдаются из старого индекса
        let mut ok_path: HashMap<&str, bool> = HashMap::new();
        let mut usable = |id: i64| -> bool {
            let Some(r) = l.chunks.get(&id) else {
                return false;
            };
            if docs_only && r["docs"].as_i64() != Some(1) {
                return false;
            }
            let p = r["path"].as_str().unwrap_or("");
            *ok_path.entry(p).or_insert_with(|| {
                let pp = Path::new(p);
                self.allowed(pp, &roots) && pp.is_file() && (!docs_only || self.is_docs(pp))
            })
        };
        let lexical: Vec<i64> = rank(l, &words)
            .into_iter()
            .filter(|id| {
                l.chunks
                    .get(id)
                    .is_some_and(|r| !docs_only || r["docs"].as_i64() == Some(1))
            })
            .take(200)
            .filter(|id| usable(*id))
            .collect();
        let hits: Vec<Value> = lexical
            .into_iter()
            .take(k as usize)
            .map(|id| {
                let r = &l.chunks[&id];
                let p = PathBuf::from(r["path"].as_str().unwrap_or(""));
                let shown = match p.strip_prefix(&self.source) {
                    Ok(rel) => rel.to_string_lossy().into_owned(),
                    Err(_) => p.to_string_lossy().into_owned(),
                };
                json!({"path": shown, "start": r["start"], "text": r["text"], "docs": r["docs"].as_i64() == Some(1)})
            })
            .collect();
        Ok(json!({"results": hits, "mode": "fts5"}))
    }
}

/// `"w1" OR "w2" …` с ранжированием `bm25()` FTS5 и затем rowid: слово из нескольких токенов — фраза.
fn rank(l: &Loaded, words: &[&str]) -> Vec<i64> {
    let n = l.ix.len() as f64;
    if n == 0.0 {
        return vec![];
    }
    let avg = (l.total_len as f64 / n).max(1.0);
    let (k1, b) = (1.2, 0.75);
    let mut score: HashMap<i64, f64> = HashMap::new();
    for w in words {
        let toks = tokenize(w);
        if toks.is_empty() {
            continue;
        }
        let tf: HashMap<i64, u32> = if toks.len() == 1 {
            // частоты одного слова: вклад bm25 одного терма из индекса, частоту восстанавливать не нужно
            let r = l.ix.search(
                &[Term {
                    text: toks[0].clone(),
                    prefix: false,
                }],
                Mode::Any,
            );
            for (d, s) in r {
                *score.entry(d).or_default() += s;
            }
            continue;
        } else {
            let terms: Vec<Term> = toks
                .iter()
                .map(|t| Term {
                    text: t.clone(),
                    prefix: false,
                })
                .collect();
            l.ix.search(&terms, Mode::All)
                .into_iter()
                .filter_map(|(d, _)| {
                    let doc = tokenize(l.chunks.get(&d)?["text"].as_str().unwrap_or(""));
                    let c = doc
                        .windows(toks.len())
                        .filter(|win| *win == toks.as_slice())
                        .count() as u32;
                    (c > 0).then_some((d, c))
                })
                .collect()
        };
        let nq = tf.len() as f64;
        let idf = ((n - nq + 0.5) / (nq + 0.5)).ln().max(1e-6);
        for (d, f) in tf {
            let dl = *l.lens.get(&d).unwrap_or(&0) as f64;
            let f = f as f64;
            *score.entry(d).or_default() +=
                idf * (f * (k1 + 1.0)) / (f + k1 * (1.0 - b + b * dl / avg));
        }
    }
    let mut v: Vec<(i64, f64)> = score.into_iter().collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    v.into_iter().map(|x| x.0).collect()
}

type NewFile = (String, String, Vec<(i64, Value)>);
type Changed = Vec<(String, String, Vec<(usize, String)>)>;

struct Scan<'a> {
    k: &'a Knowledge,
    roots: &'a [PathBuf],
    blocked: &'a dyn Fn() -> bool,
    seen: BTreeSet<String>,
    total: u64,
    count: usize,
    changed: Changed,
    n_chunks: usize,
    previous: &'a BTreeMap<String, String>,
    replaced: BTreeSet<String>,
    l: &'a Loaded,
}

fn mtime_ns(m: &std::fs::Metadata) -> i128 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

impl Scan<'_> {
    fn walk(&mut self, folder: &Path, root: &Path) -> KResult<()> {
        let Ok(rd) = std::fs::read_dir(folder) else {
            return Ok(());
        };
        let mut dirs = vec![];
        let mut names = vec![];
        for e in rd.flatten() {
            let p = e.path();
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
            if is_dir {
                dirs.push(e.file_name());
            } else if !e.file_type().is_ok_and(|t| t.is_symlink() && p.is_dir()) {
                names.push(e.file_name());
            }
        }
        dirs.sort();
        names.sort();
        for name in names {
            if (self.blocked)() {
                return kerr("Индексация остановлена выключателем безопасности");
            }
            let p = folder.join(&name);
            let rp = crate::maps::resolve(&p).to_string_lossy().into_owned();
            if !self.k.allowed(&p, self.roots) || self.seen.contains(&rp) {
                continue;
            }
            let Ok(info) = std::fs::metadata(&p) else {
                continue;
            };
            if !(1..=MAX_FILE).contains(&info.len()) {
                continue;
            }
            self.count += 1;
            self.total += info.len();
            if self.count > MAX_FILES || self.total > MAX_BYTES {
                return kerr("Достигнут предел индекса: 5000 файлов или 64 МБ");
            }
            let stamp = format!("{}:{}", mtime_ns(&info), info.len());
            self.seen.insert(rp.clone());
            if self.previous.get(&rp) == Some(&stamp) {
                continue;
            }
            let Ok(raw) = std::fs::read(&p) else {
                self.seen.remove(&rp);
                continue;
            };
            if raw.len() as u64 > MAX_FILE || raw.contains(&0) {
                self.seen.remove(&rp);
                continue;
            }
            let Ok(text) = String::from_utf8(raw) else {
                self.seen.remove(&rp);
                continue;
            };
            match std::fs::metadata(&p) {
                Ok(m) if mtime_ns(&m) != mtime_ns(&info) => {
                    return kerr("Файл изменился во время чтения; повторите индексацию");
                }
                Err(_) => {
                    self.seen.remove(&rp);
                    continue;
                }
                _ => {}
            }
            // прежние куски этого файла заменяются
            if self.previous.contains_key(&rp) && self.replaced.insert(rp.clone()) {
                self.n_chunks -= self.l.by_path.get(&rp).map_or(0, Vec::len);
            }
            let parts = chunks(&text);
            self.n_chunks += parts.len();
            self.changed.retain(|(x, _, _)| *x != rp);
            self.changed.push((rp, stamp, parts));
            if self.n_chunks > MAX_CHUNKS {
                return kerr("Достигнут предел: 30000 кусков текста");
            }
        }
        for d in dirs {
            let p = folder.join(&d);
            if linked(&p) || self.k.excluded(&p) || !crate::maps::resolve(&p).starts_with(root) {
                continue;
            }
            self.walk(&p, root)?;
        }
        Ok(())
    }
}

// ---- маршрут ----------------------------------------------------------------------------------------------------

static KNOWLEDGE: Mutex<Option<Arc<Knowledge>>> = Mutex::new(None);

pub fn knowledge(app: &App) -> Arc<Knowledge> {
    let mut g = KNOWLEDGE.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(|| {
        let root = crate::maps::owner_home(app, "knowledge", "BLACKFOX_KNOWLEDGE");
        let _ = std::fs::create_dir_all(&root);
        Arc::new(Knowledge::new(root, &app.base, &app.data_dir))
    })
    .clone()
}

/// `_code_user(session)`: личность Gitea вошедшего; имя или заголовок клиента не участвуют.
pub(crate) fn code_user(s: &Value) -> String {
    let uid = crate::util::str_or_empty(s.get("user_id"));
    let identity = if uid.is_empty() {
        format!(
            "session:{}",
            crate::util::py_str(s.get("key").unwrap_or(&Value::Null))
        )
    } else {
        format!("account:{uid}")
    };
    format!("hub-{}", &crate::maps::sha_hex(&identity)[..32])
}

fn bad(c: &Ctx<'_>, role: &str, e: KErr) -> Resp {
    let (name, msg) = match &e {
        KErr::Knowledge(m) => ("KnowledgeError", m.clone()),
        KErr::Shown(n, m) => (*n, m.clone()),
        KErr::Crash(n) => return Resp::json(500, &c.app.internal_error(c.req, n, "")),
        KErr::Other(n, _) => (
            *n,
            "Не удалось выполнить действие с кодом и знаниями".to_string(),
        ),
    };
    c.app.audit("code20_denied", c.ip(), name, role);
    Resp::json(400, &json!({"ok": false, "error": msg}))
}

/// Действия «Код 2.0» маршрута `/api/code`: проверки прав Python; knowledge_* — здесь, программы (Gitea,
/// редактор, сервис эмбеддингов, `git`, `code_status`) — code_apps.rs.
pub fn r_code20(c: &mut Ctx<'_>, body: &Value, action: &str) -> Resp {
    let role = crate::maps::role_of(c);
    let Some(session) = c.app.request_session(c.req, true) else {
        return Resp::json(
            401,
            &json!({"ok": false, "error": "Для знаний войдите в хаб"}),
        );
    };
    let docs_only = match body.get("docs_only") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return bad(
                c,
                &role,
                KErr::Knowledge("Укажите, искать ли только в документации".into()),
            )
        }
    };
    let public_search = action == "knowledge_search" && docs_only;
    let status_only = action == "knowledge_status" || action == "code_status";
    if !public_search {
        if let Some(r) = c.app.require_super(c.req, !status_only, "Код и знания") {
            return crate::maps::with_ok_false(r);
        }
        if !is_super_admin_role(Some(&role))
            || session.get("role").and_then(Value::as_str) != Some(role.as_str())
        {
            return Resp::json(
                403,
                &json!({"ok": false, "error": "Состояние кода и знаний доступно только супер-админу"}),
            );
        }
        let tok = App::session_token(c.req).0;
        if !status_only && !c.app.sec().stepup_ok(&tok) {
            return Resp::json(
                403,
                &json!({"ok": false, "error": "stepup_required", "message": "Повторите пароль супер-админа"}),
            );
        }
        let halted = crate::exec::halted(c.app);
        if halted && crate::code::halt_blocks(body) {
            return crate::maps::halted_resp(c.app);
        }
        if !halted && !status_only {
            if let Some(r) = crate::maps::gate(
                c,
                &role,
                &code_user(&session),
                action.to_string(),
                json!({"action": action}),
            ) {
                return r;
            }
        }
    }
    let k = knowledge(c.app);
    let settings = settings_of(c.app);
    let result = match action {
        "knowledge_search" => k.search(&settings, body.get("query"), body.get("k"), docs_only),
        "knowledge_status" => k.status().map(|mut s| {
            s["settings"] = settings.clone();
            s
        }),
        "knowledge_config" => config(c.app, &k, body, settings),
        "knowledge_reindex" => {
            if !crate::hub_net::budget_ok(c.app, 512) {
                Err(KErr::Other("BudgetError", String::new()))
            } else {
                k.start_reindex()
            }
        }
        _ => crate::code_apps::action(c.app, action, body, &code_user(&session), || {
            k.status().map_err(|e| match e {
                KErr::Knowledge(m) => crate::code_apps::CErr::Shown("KnowledgeError", m),
                KErr::Shown(n, m) => crate::code_apps::CErr::Shown(n, m),
                KErr::Other(n, _) => crate::code_apps::CErr::Other(n),
                KErr::Crash(n) => crate::code_apps::CErr::Crash(n),
            })
        })
        .map_err(KErr::from),
    };
    match result {
        Ok(mut v) => {
            c.app
                .audit(&format!("code20_{action}"), c.ip(), "код и знания", &role);
            v["ok"] = json!(true);
            Resp::json(200, &v)
        }
        Err(e) => bad(c, &role, e),
    }
}

fn config(app: &App, k: &Knowledge, body: &Value, current: Value) -> KResult<Value> {
    let mut new = current.as_object().cloned().unwrap_or_default();
    for key in ["folders", "llama_server"] {
        if let Some(v) = body.get(key) {
            new.insert(key.into(), v.clone());
        }
    }
    if new.get("folders") == Some(&json!([])) {
        new.remove("folders");
    }
    let new = Value::Object(new);
    k.roots(&new)?;
    let exe = new.get("llama_server").cloned().unwrap_or(json!(""));
    let ok = match &exe {
        Value::String(e) if e.is_empty() => true,
        Value::String(e) => {
            let p = Path::new(e);
            p.is_absolute()
                && p.is_file()
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().to_lowercase() == "llama-server.exe")
        }
        _ => false,
    };
    if !ok {
        return kerr("Укажите существующий llama-server.exe или оставьте поле пустым");
    }
    if k.busy.load(Ordering::SeqCst) {
        return kerr("Дождитесь окончания индексации");
    }
    // другой llama-server.exe: запущенный сервис эмбеддингов останавливается
    if new.get("llama_server") != current.get("llama_server") {
        crate::code_apps::llama_changed(app);
    }
    let mut sec = app.sec();
    let old = sec.data.get("knowledge_settings").cloned();
    sec.data.insert("knowledge_settings".into(), new.clone());
    if let Err(e) = sec.save() {
        match old {
            Some(o) => sec.data.insert("knowledge_settings".into(), o),
            None => sec.data.remove("knowledge_settings"),
        };
        return Err(os(e));
    }
    Ok(json!({"settings": new}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunking_like_python() {
        let t: String = "абв".repeat(1000);
        let c = chunks(&t);
        let starts: Vec<usize> = c.iter().map(|x| x.0).collect();
        assert_eq!(starts, vec![0, 800, 1600, 2200]);
        assert_eq!(c.last().unwrap().1.chars().count(), 800);
        assert_eq!(chunks("x").len(), 1);
    }

    #[test]
    fn index_search_scope_and_secrets() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        std::fs::create_dir_all(src.join("docs")).unwrap();
        std::fs::create_dir_all(src.join("data")).unwrap();
        std::fs::write(src.join("docs/guide.md"), "Хаб BlackFox: node_agent и узлы").unwrap();
        std::fs::write(src.join("code.py"), "def node_agent(): pass  # узлы узлы").unwrap();
        std::fs::write(src.join("my_token.txt"), "узлы секрет").unwrap();
        std::fs::write(src.join("data/x.md"), "узлы данные").unwrap();
        let k = Knowledge::new(d.path().join("k"), &src, &src.join("data"));
        let st = json!({});
        let n = k.scan(&st, &|| false).unwrap();
        assert_eq!(n, 2);
        let r = k.search(&st, Some(&json!("узлы")), None, true).unwrap();
        assert_eq!(r["results"].as_array().unwrap().len(), 1);
        // путь — родной для ОС, как str(Path) в Python
        let guide = std::path::Path::new("docs").join("guide.md");
        assert_eq!(r["results"][0]["path"], guide.to_string_lossy().as_ref());
        let r = k.search(&st, Some(&json!("узлы")), None, false).unwrap();
        assert_eq!(r["results"][0]["path"], "code.py");
        let r = k
            .search(&st, Some(&json!("node_agent")), None, false)
            .unwrap();
        assert_eq!(r["results"].as_array().unwrap().len(), 2);
        assert_eq!(k.scan(&st, &|| false).unwrap(), 0);
        std::fs::remove_file(src.join("code.py")).unwrap();
        k.scan(&st, &|| false).unwrap();
        assert_eq!(k.status().unwrap()["files"], 1);
        assert!(k.scan(&st, &|| true).is_err());
        assert!(k.search(&st, Some(&json!("")), None, true).is_err());
        assert!(k
            .search(&st, Some(&json!("x")), Some(&json!(21)), true)
            .is_err());
        // перезапуск: индекс из базы
        drop(k);
        let k2 = Knowledge::new(d.path().join("k"), &src, &src.join("data"));
        assert_eq!(k2.status().unwrap()["chunks"], 1);
    }

    /// Сверка с Python: KNOW_CMP — expected.json, выдача hub_knowledge (FTS5) на той же папке.
    #[test]
    fn same_order_as_fts5() {
        let Ok(f) = std::env::var("KNOW_CMP") else {
            return;
        };
        let exp: Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
        let base = PathBuf::from(exp["base"].as_str().unwrap());
        let d = tempfile::tempdir().unwrap();
        let k = Knowledge::new(d.path().join("k"), &base, &base.join("data"));
        let st = json!({"folders": exp["folders"]});
        k.scan(&st, &|| false).unwrap();
        for (mode, docs) in [("all", false), ("docs", true)] {
            for (q, want) in exp[mode].as_object().unwrap() {
                let r = k
                    .search(&st, Some(&json!(q)), Some(&json!(20)), docs)
                    .unwrap();
                let got: Vec<Value> = r["results"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|h| json!([h["path"], h["start"]]))
                    .collect();
                assert_eq!(&Value::Array(got), want, "{mode} {q}");
            }
        }
    }
}
