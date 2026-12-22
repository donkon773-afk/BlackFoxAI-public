//! Журнал доказательств хода Студии (studio_evidence.py): неизменяемые ревизии ветки чата (git worktree), проверки,
//! замечания, приёмка, выпуск (коммит или слияние ровно проверенного дерева), возврат к состоянию до хода и развилка.
//!
//! * `begin` до хода: дерево рабочей копии и коммит-снимок «до»; `observe` — хэши файла вокруг каждой разрешённой
//!   записи модели; `finish` после хода: дерево «после», патч, коммит-снимок, ссылка `refs/blackfox/turns/<версия>`
//!   (держит оба снимка от git gc), список файлов, изменённых не моделью (`unattributed`).
//! * Осмотр не меняет настоящий индекс: дерево собирается во временном индексе только из перечисленных разрешённых
//!   путей; закрытый путь, ссылка или особый файл дают «ограниченный» снимок без содержимого.
//! * Проверка идёт в отдельной отсоединённой копии `checks/<id>` ровно этого снимка; приёмка — только владельцем
//!   поручения, после успешной проверки и без открытых замечаний; выпуск — с повторным паролем и воротами.
//!
//! Хранилище — bf-db Студии. Таблицы (по именам SQL-таблиц Python): `studio_evidence` (`<чат>\1<ход>`, тело ревизии
//! — поле `data`; строки, перенесённые из `studio.db`, читаются по ключу хода с упакованным `body`),
//! `studio_evidence_checks`/`_notes`/`_fixes` (`<чат>\1<ход>\1<id>`), `studio_evidence_artifacts`
//! (`<чат>\1<ход>\1<артефакт>\1<версия>`), `studio_evidence_gc` (версия), `studio_evidence_temp` (папка проверки).
//! Проверки, замечания и снимки артефактов старой базы Python не переносились (в перенос попала только сама ревизия).

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use bf_db::Read;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::store::{i, k2, k3, s, txe, uid, SEP};
use super::turn::Turn;
use super::{SErr, SResult, Studio};
use crate::code_ws::{CodeError, GitOpts, Session};

const MAX_FILES: usize = 1000;
const MAX_BLOB: i64 = 2 * 1024 * 1024;
const MAX_BLOBS: i64 = 8 * 1024 * 1024;
const MAX_PATCH: usize = 400_000;
const MAX_HISTORY: usize = 5000;
const MAX_HISTORY_BYTES: usize = 32 * 1024 * 1024;
const TEST_SECONDS: i64 = 120;
const IDENTITY: [&str; 4] = [
    "-c",
    "user.name=BlackFox Studio",
    "-c",
    "user.email=studio@blackfox.local",
];
const FLOW_FIELDS: [&str; 6] = ["participants", "links", "loops", "branches", "run", "orch"];
const T: &str = "studio_evidence";
const CHECKS: &str = "studio_evidence_checks";
const NOTES: &str = "studio_evidence_notes";
const FIXES: &str = "studio_evidence_fixes";
const ARTS: &str = "studio_evidence_artifacts";
const GC: &str = "studio_evidence_gc";
const TEMP: &str = "studio_evidence_temp";

type Key = (String, String, String);
static WORKERS: LazyLock<Mutex<HashMap<Key, Arc<AtomicBool>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static CLEANUP: Mutex<()> = Mutex::new(());

fn lk<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn reject(msg: &str, status: u16) -> SErr {
    SErr::new(msg, status)
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn sha_hex(parts: &[&str]) -> String {
    hex::encode(Sha256::digest(parts.join("\0").as_bytes()))
}

/// Состояние журнала в ходе (`t.evidence_*` Python).
#[derive(Default)]
pub struct TurnEvidence {
    started: f64,
    start: Option<(String, String)>,
    blocked: String,
    /// путь -> (первый хэш, последний хэш, непрерывная цепочка записей модели)
    writes: HashMap<String, (Option<String>, Option<String>, bool)>,
}

/// Снимок шага командной работы (`capture` Python): свой ход-попытка, своя ветка, своё состояние журнала.
pub struct StepCap {
    pub id: String,
    pub session: Arc<Session>,
    pub ev: Mutex<TurnEvidence>,
}

impl StepCap {
    pub fn new(id: &str, session: Arc<Session>) -> Arc<StepCap> {
        Arc::new(StepCap {
            id: id.into(),
            session,
            ev: Mutex::new(TurnEvidence::default()),
        })
    }
}

/// `principal(ctx)`: учётная запись или устройство автора поручения.
fn principal(ctx: &super::SCtx) -> String {
    let account = s(
        ctx.v.get("account_actor").unwrap_or(&Value::Null),
        "account",
    );
    let client = ctx.get("client_id");
    if account.is_empty() && client.is_empty() {
        return String::new();
    }
    let v = if account.is_empty() {
        format!("device:{client}")
    } else {
        format!("account:{account}")
    };
    hex::encode(Sha256::digest(v.as_bytes()))
}

// ---- git -----------------------------------------------------------------------------------------------------------

fn g(sess: &Session, args: &[&str]) -> Result<String, CodeError> {
    Ok(sess.git(args)?.out)
}

fn gv(sess: &Session, args: &[&str]) -> Result<String, CodeError> {
    Ok(g(sess, args)?.trim().to_string())
}

fn base_of(sess: &Session) -> String {
    sess.r("base_commit").to_string()
}

/// Ограниченный снимок: причина показывается вместо содержимого.
enum Snap {
    Limited(String),
    Code(CodeError),
}

impl From<CodeError> for Snap {
    fn from(e: CodeError) -> Self {
        Snap::Code(e)
    }
}

fn special_name(name: &str) -> bool {
    name.contains('\u{fffd}') || name.chars().any(|c| (c as u32) < 32)
}

fn batches<'a>(names: impl Iterator<Item = String> + 'a) -> Vec<Vec<String>> {
    let (mut out, mut cur, mut size) = (vec![], vec![], 0usize);
    for n in names {
        if !cur.is_empty() && size + n.len() > 19000 {
            out.push(std::mem::take(&mut cur));
            size = 0;
        }
        size += n.len() + 4;
        cur.push(n);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `current_tree`: дерево рабочей копии из разрешённых путей во временном индексе. Вызывать под `sess.io`.
fn current_tree(sess: &Session) -> Result<String, Snap> {
    let head = gv(sess, &["rev-parse", "HEAD"])?;
    let base = base_of(sess);
    let committed = g(
        sess,
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--no-renames",
            "--name-only",
            "-z",
            &base,
            &head,
        ],
    )?;
    let flags = g(sess, &["ls-files", "-v", "-z"])?;
    if flags.split('\0').any(|r| {
        r.chars()
            .next()
            .is_some_and(|c| c.is_lowercase() || c == 'S')
    }) {
        return Err(Snap::Limited(
            "Индекс скрывает файлы от проверки рабочей копии".into(),
        ));
    }
    let status = sess
        .git_with(
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--no-renames",
            ],
            GitOpts {
                attrs: Some(&base),
                ..Default::default()
            },
        )?
        .out;
    let changed: Vec<String> = status
        .split('\0')
        .filter(|v| v.len() > 3)
        .map(|v| v[3..].to_string())
        .collect();
    let mut paths: HashSet<String> = changed.iter().cloned().collect();
    paths.extend(
        committed
            .split('\0')
            .filter(|x| !x.is_empty())
            .map(str::to_string),
    );
    if paths.len() > MAX_FILES {
        return Err(Snap::Limited(
            "Предел снимка — 1000 изменённых файлов".into(),
        ));
    }
    let closed =
        || Snap::Limited("Снимок затрагивает закрытый путь, ссылку или специальный файл".into());
    for name in &paths {
        let parts = crate::code_mgr::safe_path(name).map_err(|_| closed())?;
        let mut path = sess.wt();
        for part in &parts {
            path = path.join(part);
            if path
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err(closed());
            }
        }
        if path.is_dir() || special_name(name) {
            return Err(closed());
        }
    }
    if changed.is_empty() {
        return Ok(gv(sess, &["rev-parse", &format!("{head}^{{tree}}")])?);
    }
    // Осмотр не меняет настоящий индекс: в git уходят только перечисленные разрешённые пути
    let dir = std::env::temp_dir().join(format!("bf-revision-index-{}", uid(12)));
    std::fs::create_dir_all(&dir).map_err(|e| Snap::Code(CodeError(e.to_string())))?;
    let index = dir.join("index");
    let res = (|| -> Result<String, CodeError> {
        let o = || GitOpts {
            attrs: Some(&base),
            index: Some(&index),
            ..Default::default()
        };
        sess.git_with(&["read-tree", &head], o())?;
        for batch in batches(changed.iter().map(|n| format!(":(literal){n}"))) {
            let mut args = vec!["add", "-A", "--"];
            args.extend(batch.iter().map(String::as_str));
            sess.git_with(&args, o())?;
        }
        Ok(sess.git_with(&["write-tree"], o())?.out.trim().to_string())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    Ok(res?)
}

fn snapshot_commit(sess: &Session, tree: &str, parent: &str) -> Result<String, CodeError> {
    let mut args = IDENTITY.to_vec();
    args.extend([
        "commit-tree",
        tree,
        "-p",
        parent,
        "-m",
        "BlackFox Studio turn snapshot",
    ]);
    gv(sess, &args)
}

/// (путь, буква, старый режим, новый режим, старый объект, новый объект)
type DiffRow = (String, String, String, String, String, String);

fn diff_files(sess: &Session, start: &str, end: &str) -> Result<Vec<DiffRow>, CodeError> {
    let raw = g(
        sess,
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "-z",
            start,
            end,
        ],
    )?;
    let parts: Vec<&str> = raw.split('\0').collect();
    let mut rows = vec![];
    let mut k = 0;
    while k + 1 < parts.len() {
        let f: Vec<&str> = parts[k]
            .trim_start_matches(':')
            .split_whitespace()
            .collect();
        if f.len() >= 5 {
            rows.push((
                parts[k + 1].to_string(),
                f[4].into(),
                f[0].into(),
                f[1].into(),
                f[2].into(),
                f[3].into(),
            ));
        }
        k += 2;
    }
    Ok(rows)
}

fn zero(oid: &str) -> bool {
    oid.trim_matches('0').is_empty()
}

/// `patch`: (файлы, патч, ограничение).
fn patch(
    sess: &Session,
    start: &str,
    end: &str,
) -> Result<(Vec<Value>, String, String), CodeError> {
    let rows = diff_files(sess, start, end)?;
    if rows.len() > MAX_FILES {
        return Ok((
            vec![],
            String::new(),
            "Снимок превышает лимит в 1000 изменённых файлов".into(),
        ));
    }
    // Закрытый путь скрывает весь патч: переименование перенесло бы те же байты под безобидное имя
    for (path, _, om, nm, _, _) in &rows {
        let ok_mode = |m: &str| matches!(m, "000000" | "100644" | "100755");
        if crate::code_mgr::safe_path(path).is_err()
            || special_name(path)
            || !ok_mode(om)
            || !ok_mode(nm)
        {
            return Ok((
                vec![],
                String::new(),
                "Есть закрытый путь, ссылка или специальный файл. Содержимое скрыто".into(),
            ));
        }
    }
    let files: Vec<Value> = rows
        .iter()
        .map(|(p, st, _, _, o, n)| json!({"path": p, "status": st, "before": o, "after": n}))
        .collect();
    if files.is_empty() {
        return Ok((vec![], String::new(), String::new()));
    }
    // ls-tree не читает содержимое блобов: размеры ограничиваются до текстового diff
    let objects: HashSet<String> = rows
        .iter()
        .flat_map(|r| [r.4.clone(), r.5.clone()])
        .filter(|o| !zero(o))
        .collect();
    let mut sizes: HashMap<String, i64> = HashMap::new();
    for tree in [start, end] {
        for names in batches(rows.iter().map(|r| r.0.clone())) {
            let mut args = vec!["--literal-pathspecs", "ls-tree", "-l", "-z", tree, "--"];
            args.extend(names.iter().map(String::as_str));
            for rec in g(sess, &args)?.split('\0').filter(|x| !x.is_empty()) {
                let f: Vec<&str> = rec
                    .split('\t')
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .collect();
                if f.len() >= 4 && objects.contains(f[2]) && f[1] == "blob" {
                    sizes.insert(f[2].into(), f[3].parse().unwrap_or(i64::MAX));
                }
            }
        }
    }
    let keys: HashSet<String> = sizes.keys().cloned().collect();
    if keys != objects
        || sizes.values().copied().max().unwrap_or(0) > MAX_BLOB
        || sizes.values().copied().fold(0i64, i64::saturating_add) > MAX_BLOBS
    {
        return Ok((
            files,
            String::new(),
            "Для полного diff превышен предел размера файлов".into(),
        ));
    }
    let base = base_of(sess);
    let diff = sess
        .git_with(
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--full-index",
                "--patch",
                start,
                end,
                "--",
            ],
            GitOpts {
                attrs: Some(&base),
                ..Default::default()
            },
        )?
        .out;
    if diff.chars().count() > MAX_PATCH {
        return Ok((
            files,
            diff.chars().take(MAX_PATCH).collect(),
            "Diff обрезан до 400 000 символов".into(),
        ));
    }
    Ok((files, diff, String::new()))
}

static HUNK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").unwrap());

/// `review_line`: строка входит в hunk файла сохранённого diff.
fn review_line(text: &str, path: &str, line: i64) -> bool {
    let (mut old, mut new, mut in_hunk) = (String::new(), String::new(), false);
    for t in text.lines() {
        if t.starts_with("diff --git ") {
            old.clear();
            new.clear();
            in_hunk = false;
        } else if !in_hunk && t.starts_with("--- ") {
            old = t[4..]
                .trim_end_matches('\t')
                .trim_start_matches("a/")
                .to_string();
        } else if !in_hunk && t.starts_with("+++ ") {
            new = t[4..]
                .trim_end_matches('\t')
                .trim_start_matches("b/")
                .to_string();
        } else if t.starts_with("@@ ") {
            in_hunk = true;
            if let Some(h) = HUNK.captures(t) {
                if path == old || path == new {
                    let k = if new == "/dev/null" { 1 } else { 3 };
                    let start: i64 = h[k].parse().unwrap_or(0);
                    let count: i64 = h
                        .get(k + 1)
                        .and_then(|m| m.as_str().parse().ok())
                        .unwrap_or(1);
                    if start <= line && line < start + count {
                        return true;
                    }
                }
            }
        }
    }
    false
}

// ---- строки журнала ------------------------------------------------------------------------------------------------

/// Тело ревизии: новое — поле `data`; перенесённое из `studio.db` — `body` ({"$blob": hex} zlib-JSON).
fn data_of(row: &Value) -> Value {
    if let Some(d) = row.get("data").filter(|d| d.is_object()) {
        return d.clone();
    }
    let unpacked = row
        .pointer("/body/$blob")
        .and_then(Value::as_str)
        .and_then(|h| hex::decode(h).ok())
        .and_then(|raw| {
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(&raw[..])
                .read_to_end(&mut out)
                .ok()?;
            serde_json::from_slice::<Value>(&out).ok()
        });
    unpacked.unwrap_or_else(|| {
        json!({"files": [], "diff": "", "limitation": "Снимок недоступен", "release_files": [],
        "release_diff": "", "release_limitation": "Снимок недоступен", "unattributed": []})
    })
}

fn rows_of(r: &dyn Read, cid: &str) -> bf_db::Result<Vec<(String, Value)>> {
    Ok(r.scan(T)?
        .into_iter()
        .filter(|(_, v)| s(v, "chat") == cid)
        .collect())
}

/// `Evidence.row`: строка ревизии хода чата, иначе 404.
pub fn row_of(studio: &Studio, cid: &str, turn: &str) -> SResult<Value> {
    match studio.store.read(|r| find_row(r, cid, turn))? {
        Some((_, v)) => Ok(v),
        None => Err(reject("Снимок хода не найден", 404)),
    }
}

/// Строка ревизии хода: новый ключ `<чат>\1<ход>`, перенесённый — ключ хода.
fn find_row(r: &dyn Read, cid: &str, turn: &str) -> bf_db::Result<Option<(String, Value)>> {
    let key = k2(cid, turn);
    if let Some(v) = r.get(T, &key)? {
        return Ok(Some((key, v)));
    }
    Ok(r.get(T, turn)?
        .filter(|v| s(v, "chat") == cid)
        .map(|v| (turn.to_string(), v)))
}

fn f64_of(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

fn by_prefix(r: &dyn Read, table: &str, cid: &str, turn: &str) -> bf_db::Result<Vec<Value>> {
    let mut rows: Vec<Value> = r
        .scan_prefix(table, &format!("{}{SEP}", k2(cid, turn)))?
        .into_iter()
        .map(|(_, v)| v)
        .collect();
    rows.sort_by(|a, b| f64_of(a, "at").total_cmp(&f64_of(b, "at")));
    Ok(rows)
}

/// `prior_notes`: незакрытые замечания к более ранним ревизиям той же ветки.
fn prior_notes(r: &dyn Read, row: &Value) -> bf_db::Result<Vec<Value>> {
    let cid = s(row, "chat");
    let mut out = vec![];
    for (_, e) in rows_of(r, &cid)? {
        if s(&e, "session") != s(row, "session") || f64_of(&e, "created") >= f64_of(row, "created")
        {
            continue;
        }
        for n in by_prefix(r, NOTES, &cid, &s(&e, "turn"))? {
            if i(&n, "resolved") == 0 {
                out.push(json!({"id": n["id"], "turn": e["turn"], "path": n["path"], "line": n["line"], "text": n["text"],
                    "version": e["version"], "_at": n["at"]}));
            }
        }
    }
    out.sort_by(|a, b| f64_of(a, "_at").total_cmp(&f64_of(b, "_at")));
    out.truncate(200);
    for v in &mut out {
        if let Some(o) = v.as_object_mut() {
            o.remove("_at");
        }
    }
    Ok(out)
}

fn latest_check(r: &dyn Read, cid: &str, turn: &str) -> bf_db::Result<Option<Value>> {
    Ok(by_prefix(r, CHECKS, cid, turn)?.pop())
}

/// `eligible`: полный diff, нет открытых замечаний (и к прежним ревизиям), последняя проверка успешна.
fn eligible(r: &dyn Read, row: &Value, data: &Value) -> Result<(), bf_db::DbError> {
    let (cid, turn) = (s(row, "chat"), s(row, "turn"));
    if !s(data, "limitation").is_empty() || !s(data, "release_limitation").is_empty() {
        return Err(txe("Полный diff недоступен для проверки", 409));
    }
    if by_prefix(r, NOTES, &cid, &turn)?
        .iter()
        .any(|n| i(n, "resolved") == 0)
    {
        return Err(txe("Остались открытые замечания", 409));
    }
    if !prior_notes(r, row)?.is_empty() {
        return Err(txe(
            "Сверьте незакрытые замечания к предыдущим ревизиям ветки",
            409,
        ));
    }
    if latest_check(r, &cid, &turn)?.is_none_or(|c| s(&c, "status") != "passed") {
        return Err(txe("Нужна успешная проверка этой версии", 409));
    }
    Ok(())
}

// ---- ход ---------------------------------------------------------------------------------------------------------

fn turn_session(t: &Turn) -> Option<Arc<Session>> {
    let sess = t
        .session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()?;
    (crate::util::truthy(sess.rec.get("studio")) && !sess.r("branch").is_empty()).then_some(sess)
}

/// `Evidence.begin`: исходная ревизия хода в ветке чата.
pub fn begin(t: &Turn) {
    if let Some(sess) = turn_session(t) {
        begin_in(t, &sess, &t.evidence);
    }
}

/// `begin(capture)`: исходная ревизия шага команды.
pub fn begin_step(t: &Turn, cap: &StepCap) {
    begin_in(t, &cap.session, &cap.ev);
}

fn begin_in(t: &Turn, sess: &Session, ev: &Mutex<TurnEvidence>) {
    let _io = lk(&sess.io);
    let res = (|| -> Result<(), Snap> {
        let before = current_tree(sess)?;
        let head = gv(sess, &["rev-parse", "HEAD"])?;
        let pre = snapshot_commit(sess, &before, &head)?;
        let mut e = lk(ev);
        e.started = now();
        e.start = Some((before, pre));
        e.writes.clear();
        Ok(())
    })();
    match res {
        Err(Snap::Limited(why)) => lk(ev).blocked = why,
        Err(Snap::Code(_)) => t.notice("Не удалось сохранить исходную ревизию этого хода"),
        Ok(()) => {}
    }
}

/// `file_oid`: блоб файла с атрибутами базы; None — файл нельзя учесть, "" — файла нет.
fn file_oid(sess: &Session, rel: &str) -> Option<String> {
    let path = sess.resolve(Some(&json!(rel)), false, false).ok()?;
    let meta = path.symlink_metadata();
    if meta.as_ref().is_ok_and(|m| m.file_type().is_symlink()) {
        return None;
    }
    if meta.is_err() {
        return Some(String::new());
    }
    if !path.is_file() || path.metadata().ok()?.len() as i64 > MAX_BLOB {
        return None;
    }
    let base = base_of(sess);
    let p = format!("--path={rel}");
    sess.git_with(
        &["hash-object", &p, "--", rel],
        GitOpts {
            attrs: Some(&base),
            ..Default::default()
        },
    )
    .ok()
    .map(|o| o.out.trim().to_string())
}

/// `observe`: хэши вокруг разрешённой записи модели; чужие записи модели не приписываются.
pub fn observe<R>(
    t: &Turn,
    writer: &Arc<Session>,
    name: &str,
    args: &Value,
    f: impl FnOnce() -> R,
) -> R {
    // шаг команды: пишущий — ветка шага (capture.session), иначе — ветка чата хода
    let step = lk(&t.step).clone();
    let (sess, own) = match &step {
        Some(cap) => (cap.session.clone(), true),
        None => (
            writer.clone(),
            lk(&t.session)
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, writer)),
        ),
    };
    let ev = match &step {
        Some(cap) => &cap.ev,
        None => &t.evidence,
    };
    let rel = crate::util::py_str(args.get("path").unwrap_or(&Value::Null)).replace('\\', "/");
    if lk(ev).start.is_none()
        || !own
        || !matches!(name, "edit_file" | "write_file" | "delete_file")
        || crate::code_mgr::safe_path(&rel).is_err()
    {
        return f();
    }
    let before = {
        let _io = lk(&sess.io);
        file_oid(&sess, &rel)
    };
    let out = f();
    let after = {
        let _io = lk(&sess.io);
        file_oid(&sess, &rel)
    };
    let mut e = lk(ev);
    let (first, last, cont) =
        e.writes
            .get(&rel)
            .cloned()
            .unwrap_or((before.clone(), before.clone(), true));
    let cont = cont && before.is_some() && after.is_some() && last == before;
    e.writes.insert(rel, (first, after, cont));
    out
}

/// `Evidence.finish`: итоговая ревизия хода. -> строка ревизии или None.
pub fn finish(studio: &Studio, t: &Turn) -> Option<Value> {
    let sess = turn_session(t)?;
    finish_in(studio, t, &t.id(), &sess, &t.evidence, true)
}

/// `finish(capture)`: ревизия шага команды (без строки «ревизия» в ленте — у capture нет add).
pub fn finish_step(studio: &Studio, t: &Turn, cap: &StepCap) -> Option<Value> {
    finish_in(studio, t, &cap.id, &cap.session, &cap.ev, false)
}

fn finish_in(
    studio: &Studio,
    t: &Turn,
    tid: &str,
    sess: &Session,
    ev: &Mutex<TurnEvidence>,
    add: bool,
) -> Option<Value> {
    let (start, blocked) = {
        let e = lk(ev);
        (e.start.clone(), e.blocked.clone())
    };
    if start.is_none() && blocked.is_empty() {
        return None;
    }
    let res = if !blocked.is_empty() {
        limited(studio, t, tid, sess, &blocked)
    } else {
        let (before, pre) = start.unwrap_or_default();
        match capture(studio, t, tid, sess, ev, &before, &pre, add) {
            Err(Snap::Limited(why)) => limited(studio, t, tid, sess, &why),
            other => other,
        }
    };
    match res {
        Ok(v) => v,
        Err(_) => {
            t.notice("Не удалось зафиксировать результат этого хода");
            None
        }
    }
}

fn limited(
    studio: &Studio,
    t: &Turn,
    tid: &str,
    sess: &Session,
    reason: &str,
) -> Result<Option<Value>, Snap> {
    let cid = t.cid.clone();
    let tid = tid.to_string();
    let version = sha_hex(&[&cid, &tid, sess.id(), "limited"]);
    let data = json!({"files": [], "diff": "", "limitation": reason, "release_files": [], "release_diff": "",
        "release_limitation": reason, "unattributed": []});
    let chat = t.chat();
    let row = json!({"chat": cid, "turn": tid, "owner": t.owner, "principal": principal(&t.ctx),
        "project": s(&chat, "project_id"), "session": sess.id(), "base": base_of(sess), "before": "", "after": "",
        "precommit": "", "postcommit": "", "version": version, "data": data, "created": now(), "accepted": 0});
    studio
        .store
        .write(|w| {
            if w.get("chats", &cid)?
                .filter(|v| s(v, "owner") == t.owner)
                .is_some()
            {
                w.put(T, &k2(&cid, &tid), &row)?;
            }
            Ok(())
        })
        .map_err(|e| Snap::Code(CodeError(e.msg)))?;
    let mut out = data;
    for (k, v) in [
        ("turn", json!(tid)),
        ("version", json!(version)),
        ("before", json!("")),
        ("after", json!("")),
        ("checks", json!([])),
    ] {
        out[k] = v;
    }
    Ok(Some(out))
}

#[allow(clippy::too_many_arguments)]
fn capture(
    studio: &Studio,
    t: &Turn,
    tid: &str,
    sess: &Session,
    ev: &Mutex<TurnEvidence>,
    before: &str,
    pre: &str,
    add: bool,
) -> Result<Option<Value>, Snap> {
    let cid = t.cid.clone();
    let tid = tid.to_string();
    let base = base_of(sess);
    let (after, files, delta, limitation, rfiles, rpatch, rlimit, post, revision) = {
        let _io = lk(&sess.io);
        let after = current_tree(sess)?;
        let (files, delta, limitation) = patch(sess, before, &after)?;
        let base_tree = gv(sess, &["rev-parse", &format!("{base}^{{tree}}")])?;
        let (rfiles, rpatch, rlimit) = if before == base_tree {
            (files.clone(), delta.clone(), limitation.clone())
        } else {
            patch(sess, &base_tree, &after)?
        };
        if [&limitation, &rlimit]
            .iter()
            .any(|r| r.starts_with("Есть закрытый путь"))
        {
            return Err(Snap::Limited(
                "Снимок затрагивает закрытый путь, ссылку или специальный файл".into(),
            ));
        }
        let post = snapshot_commit(sess, &after, pre)?;
        let revision = sha_hex(&[&cid, &tid, sess.id(), &base, before, &after]);
        // ссылка держит оба снимка от обычного git gc, пока жива ветка
        sess.git(&[
            "update-ref",
            &format!("refs/blackfox/turns/{revision}"),
            &post,
        ])?;
        (
            after, files, delta, limitation, rfiles, rpatch, rlimit, post, revision,
        )
    };
    let writes = lk(ev).writes.clone();
    let started = lk(ev).started;
    let unattributed: Vec<Value> = files
        .iter()
        .filter(|f| {
            let path = s(f, "path");
            let (old, new, known) = writes.get(&path).cloned().unwrap_or((None, None, false));
            let side = |k: &str| {
                let v = s(f, k);
                if zero(&v) {
                    String::new()
                } else {
                    v
                }
            };
            !known || old != Some(side("before")) || new != Some(side("after"))
        })
        .map(|f| f["path"].clone())
        .collect();
    let mut data = json!({"files": files, "diff": delta, "limitation": limitation, "release_files": rfiles,
        "release_diff": rpatch, "release_limitation": rlimit, "started": started, "unattributed": unattributed});
    let chat = t.chat();
    let saved = studio
        .store
        .write(|w| {
            if w.get("chats", &cid)?.filter(|v| s(v, "owner") == t.owner).is_none() {
                return Ok(false);
            }
            data["artifacts"] = json!(artifacts(w, t, &cid, &tid)?);
            w.put(
                T,
                &k2(&cid, &tid),
                &json!({"chat": cid, "turn": tid, "owner": t.owner, "principal": principal(&t.ctx),
                    "project": s(&chat, "project_id"), "session": sess.id(), "base": base, "before": before, "after": after,
                    "precommit": pre, "postcommit": post, "version": revision, "data": data, "created": now(), "accepted": 0}),
            )?;
            Ok(true)
        })
        .map_err(|e| Snap::Code(CodeError(e.msg)))?;
    if !saved {
        return Ok(None);
    }
    if add {
        let _ = t.add(
            "revision",
            json!({"version": revision, "files": data["files"].as_array().map_or(0, Vec::len)}),
        );
    }
    let mut out = data;
    for (k, v) in [
        ("turn", json!(tid)),
        ("version", json!(revision)),
        ("before", json!(before)),
        ("after", json!(after)),
        ("checks", json!([])),
    ] {
        out[k] = v;
    }
    Ok(Some(out))
}

/// `artifacts`: версии артефактов, названные в ответах хода, — копия в ревизии (до 50 и 12 МБ).
fn artifacts(w: &mut bf_db::Tx<'_>, t: &Turn, cid: &str, tid: &str) -> bf_db::Result<Vec<Value>> {
    let (mut listed, mut total, mut seen) = (vec![], 0usize, HashSet::new());
    let items: Vec<Value> = w
        .scan_prefix("items", &format!("{cid}{SEP}"))?
        .into_iter()
        .map(|(_, v)| v)
        .collect();
    for item in items
        .iter()
        .filter(|v| s(v, "turn") == tid && s(v, "kind") == "text")
    {
        for r in item
            .pointer("/body/arts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let (Some(aid), Some(ver)) = (
                r.get("id").and_then(Value::as_str),
                r.get("version").and_then(Value::as_i64),
            ) else {
                continue;
            };
            if r.get("version").is_some_and(Value::is_boolean)
                || !seen.insert((aid.to_string(), ver))
            {
                continue;
            }
            let Some(a) = w
                .get("artifacts", aid)?
                .filter(|a| s(a, "owner") == t.owner && s(a, "chat_id") == cid)
            else {
                continue;
            };
            let Some(v) = w.get("artifact_versions", &k2(aid, &bf_db::ikey(ver)))? else {
                continue;
            };
            let content = s(&v, "content");
            let saved = total + content.len() <= 12_000_000 && listed.len() < 50;
            if saved {
                total += content.len();
                w.put(
                    ARTS,
                    &format!("{}{SEP}{aid}{SEP}{}", k2(cid, tid), bf_db::ikey(ver)),
                    &json!({"sha": v["sha256"], "content": content}),
                )?;
            }
            listed.push(json!({"id": aid, "version": ver, "title": a["title"], "kind": a["kind"], "sha": v["sha256"], "saved": saved}));
        }
    }
    Ok(listed)
}

/// Удаление чата (триггеры studio_evidence_gc_delete / studio_evidence_delete): ссылки снимков — в очередь сборки.
pub fn chat_deleted(w: &mut bf_db::Tx<'_>, cid: &str) -> bf_db::Result<()> {
    for (k, v) in rows_of(w, cid)? {
        if !s(&v, "postcommit").is_empty() {
            let ver = s(&v, "version");
            if w.get(GC, &ver)?.is_none() {
                w.put(GC, &ver, &json!({"session": v["session"], "version": ver, "postcommit": v["postcommit"], "chat": cid}))?;
            }
        }
        w.del(T, &k)?;
    }
    let pre = format!("{cid}{SEP}");
    for t in [CHECKS, NOTES, FIXES, ARTS] {
        for (k, _) in w.scan_prefix(t, &pre)? {
            w.del(t, &k)?;
        }
    }
    Ok(())
}

/// Открытие Студии: прерванные перезапуском проверки помечаются, брошенные копии и ссылки убираются.
pub fn startup(studio: &Studio, app: &crate::app::App) {
    let _ = studio.store.write(|w| {
        for (k, mut c) in w.scan(CHECKS)? {
            if s(&c, "status") == "running" {
                c["status"] = json!("interrupted");
                w.put(CHECKS, &k, &c)?;
            }
        }
        Ok(())
    });
    cleanup(studio, app, true);
}

/// `halt`: kill-switch останавливает проверки.
pub fn halt() {
    for stop in lk(&WORKERS).values() {
        stop.store(true, Ordering::SeqCst);
    }
}

fn manager(app: &crate::app::App) -> Arc<crate::code_mgr::CodeManager> {
    crate::code_mgr::manager(app)
}

/// `clean_temp`: удалить только свою зарегистрированную отсоединённую копию проверки.
fn clean_temp(
    root: &Path,
    store: &super::store::Store,
    sess: &Session,
    name: &str,
    commit: &str,
) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{32}$").unwrap());
    if !NAME.is_match(name) {
        return false;
    }
    let dest = root.join("checks").join(name);
    if dest
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return false;
    }
    if dest.exists() {
        let marker = dest.join(".git");
        if !marker.is_file()
            || marker
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink())
        {
            return false;
        }
        let Ok(listing) = g(sess, &["worktree", "list", "--porcelain", "-z"]) else {
            return false;
        };
        let real = dest.canonicalize().unwrap_or(dest.clone());
        let ok = listing.split("\0\0").any(|rec| {
            let parts: Vec<&str> = rec.split('\0').collect();
            parts
                .first()
                .and_then(|p| p.strip_prefix("worktree "))
                .is_some_and(|p| Path::new(p).canonicalize().unwrap_or(PathBuf::from(p)) == real)
                && parts.contains(&format!("HEAD {commit}").as_str())
                && parts.contains(&"detached")
        });
        if !ok {
            return false;
        }
        let d = dest.to_string_lossy().into_owned();
        if sess.git(&["worktree", "remove", "--force", &d]).is_err() {
            return false;
        }
    }
    let _ = store.write(|w| w.del(TEMP, name).map(|_| ()));
    true
}

/// `cleanup`: снять ссылки снимков удалённых чатов и (после перезапуска) брошенные копии проверок.
pub fn cleanup(studio: &Studio, app: &crate::app::App, restart: bool) {
    let Ok((refs, temps)) = studio.store.read(|r| {
        let refs: Vec<Value> = r.scan(GC)?.into_iter().map(|(_, v)| v).collect();
        let temps: Vec<(String, Value)> = if restart { r.scan(TEMP)? } else { vec![] };
        Ok((refs, temps))
    }) else {
        return;
    };
    if refs.is_empty() && temps.is_empty() {
        return;
    }
    let removed: HashSet<String> = refs.iter().map(|r| s(r, "chat")).collect();
    for (k, stop) in lk(&WORKERS).iter() {
        if removed.contains(&k.0) {
            stop.store(true, Ordering::SeqCst);
        }
    }
    let (root, store, mgr) = (studio.root.clone(), studio.store.clone(), manager(app));
    let _ = std::thread::Builder::new()
        .name("studio-revision-cleanup".into())
        .spawn(move || {
            let _g = lk(&CLEANUP);
            static VER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
            for row in refs {
                let (Some(sess), ver) = (mgr.get(&s(&row, "session")), s(&row, "version")) else {
                    continue;
                };
                if !VER.is_match(&ver) {
                    continue;
                }
                let rf = format!("refs/blackfox/turns/{ver}");
                let Ok(o) = sess.git_with(
                    &["show-ref", "--quiet", "--verify", &rf],
                    GitOpts {
                        nocheck: true,
                        ..Default::default()
                    },
                ) else {
                    continue;
                };
                if o.rc == 0 {
                    if sess
                        .git(&["update-ref", "-d", &rf, &s(&row, "postcommit")])
                        .is_err()
                    {
                        continue;
                    }
                } else if o.rc != 1 {
                    continue;
                }
                let _ = store.write(|w| w.del(GC, &ver).map(|_| ()));
            }
            for (name, row) in temps {
                if let Some(sess) = mgr.get(&s(&row, "session")) {
                    clean_temp(&root, &store, &sess, &name, &s(&row, "postcommit"));
                }
            }
        });
}

// ---- действия ----------------------------------------------------------------------------------------------------

fn field(body: &Value, k: &str) -> String {
    match body.get(k) {
        Some(v) if crate::util::truthy(Some(v)) => crate::util::py_str(v),
        _ => String::new(),
    }
}

/// `Evidence.list`: ходы чата (свежие первыми) и записанные ревизии.
fn list(studio: &Studio, cid: &str, restricted: bool) -> SResult<Value> {
    studio.store.read(|r| {
        let mut last: Vec<(String, i64)> = vec![];
        for (_, it) in r.scan_prefix("items", &format!("{cid}{SEP}"))? {
            let turn = s(&it, "turn");
            if turn.is_empty() || !matches!(s(&it, "kind").as_str(), "text" | "user") {
                continue;
            }
            match last.iter_mut().find(|x| x.0 == turn) {
                Some(x) => x.1 = x.1.max(i(&it, "seq")),
                None => last.push((turn, i(&it, "seq"))),
            }
        }
        last.sort_by_key(|x| std::cmp::Reverse(x.1));
        last.truncate(150);
        let mut recorded = vec![];
        if !restricted {
            let mut rows: Vec<Value> = rows_of(r, cid)?.into_iter().map(|(_, v)| v).collect();
            rows.sort_by(|a, b| f64_of(b, "created").total_cmp(&f64_of(a, "created")));
            rows.truncate(150);
            recorded = rows
                .iter()
                .map(|r| json!({"turn": r["turn"], "version": r["version"], "created": r["created"]}))
                .collect();
        }
        Ok(json!({"turns": last.into_iter().map(|x| x.0).collect::<Vec<_>>(), "revisions": recorded}))
    })
}

/// `Evidence.for_item`: реплика пользователя -> снимок её хода.
fn for_item(studio: &Studio, cid: &str, item_id: &str) -> SResult<Value> {
    let item = studio.store.item_row(cid, item_id)?;
    let Some(item) = item.filter(|x| s(x, "kind") == "user") else {
        return Err(reject(
            "Вернуть код и разговор можно только от своего сообщения",
            400,
        ));
    };
    let turn = s(&item, "turn");
    let Some((_, row)) = studio.store.read(|r| find_row(r, cid, &turn))? else {
        return Ok(
            json!({"available": false, "turn": turn, "message": "Для этой папки снимок недоступен"}),
        );
    };
    let data = data_of(&row);
    let limitation = [s(&data, "limitation"), s(&data, "release_limitation")]
        .into_iter()
        .find(|x| !x.is_empty())
        .unwrap_or_default();
    if s(&row, "precommit").is_empty() || s(&row, "after").is_empty() || !limitation.is_empty() {
        let mut reason = "Для этого хода снимок недоступен".to_string();
        if !limitation.is_empty() {
            reason += &format!(": {limitation}");
        }
        return Ok(json!({"available": false, "turn": row["turn"], "message": reason}));
    }
    Ok(
        json!({"available": true, "turn": row["turn"], "version": row["version"], "precommit": row["precommit"]}),
    )
}

/// `Evidence.session`: рабочая копия хода всё ещё связана с проектом чата.
fn session_of(
    studio: &Studio,
    app: &crate::app::App,
    chat: &Value,
    row: &Value,
) -> SResult<Arc<Session>> {
    let sess = manager(app).get(&s(row, "session"));
    let Some(sess) = sess.filter(|x| {
        crate::util::truthy(x.rec.get("studio")) && s(chat, "project_id") == s(row, "project")
    }) else {
        return Err(reject(
            "Рабочая копия хода больше не связана с проектом",
            409,
        ));
    };
    if !s(row, "project").is_empty() {
        let p = studio.store.project(&s(row, "owner"), &s(row, "project"))?;
        if s(&p, "ws_id") != sess.r("ws_id") || s(&p, "isolation") == "direct" {
            return Err(reject("У проекта теперь другая рабочая папка", 409));
        }
    }
    Ok(sess)
}

fn busy(sess: &Session) -> bool {
    let st = sess.state();
    st.agent_running || st.manual_running
}

fn cerr(e: CodeError) -> SErr {
    reject(&e.0, 409)
}

fn snap_err(e: Snap) -> SErr {
    match e {
        Snap::Limited(m) => reject(&m, 409),
        Snap::Code(c) => cerr(c),
    }
}

/// `Evidence.handle`: действие со снимком хода.
pub fn handle(studio: &Studio, body: &Value, ctx: &super::SCtx) -> SResult<Value> {
    let op = match field(body, "op") {
        x if x.is_empty() => "list".to_string(),
        x => x,
    };
    let (cid, turn) = (field(body, "chat_id"), field(body, "turn"));
    let owner = ctx.owner();
    let chat = studio.store.chat(&owner, &cid)?;
    let restricted = ctx.flag("restricted");
    match op.as_str() {
        "list" => return list(studio, &cid, restricted),
        "fork" => return Ok(json!({"chat": fork(studio, &owner, &cid, &turn, None, false)?})),
        _ => {}
    }
    if restricted {
        return Err(reject("Снимки рабочих копий доступны администраторам", 403));
    }
    if op == "for_item" {
        return for_item(studio, &cid, &field(body, "item_id"));
    }
    let Some((rkey, row)) = studio.store.read(|r| find_row(r, &cid, &turn))? else {
        return Err(reject("Снимок хода не найден", 404));
    };
    let app = crate::app::global().ok_or_else(|| reject("Хаб ещё не готов", 503))?;
    if op == "artifact" {
        if body.get("version") != row.get("version") {
            return Err(reject("Нужна версия ревизии", 409));
        }
        let v = body
            .get("v")
            .filter(|v| v.is_i64() && !v.is_boolean())
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let key = format!(
            "{}{SEP}{}{SEP}{}",
            k2(&cid, &turn),
            field(body, "artifact"),
            bf_db::ikey(v)
        );
        let Some(a) = studio.store.read(|r| r.get(ARTS, &key))? else {
            return Err(reject(
                "В этой ревизии нет сохранённой версии артефакта",
                404,
            ));
        };
        return Ok(json!({"sha": a["sha"], "content": a["content"]}));
    }
    let data = data_of(&row);
    let (checks, notes) = studio.store.read(|r| {
        let checks: Vec<Value> = by_prefix(r, CHECKS, &cid, &turn)?
            .into_iter()
            .map(|c| json!({"id": c["id"], "command": c["command"], "status": c["status"], "output": c["output"], "code": c["code"], "at": c["at"]}))
            .collect();
        let mut notes = vec![];
        for n in by_prefix(r, NOTES, &cid, &turn)? {
            let fixed = r.get(FIXES, &k3(&cid, &turn, &s(&n, "id")))?.map(|f| f["version"].clone()).unwrap_or(Value::Null);
            notes.push(json!({"id": n["id"], "path": n["path"], "line": n["line"], "text": n["text"], "resolved": n["resolved"], "fixed_version": fixed}));
        }
        Ok((checks, notes))
    })?;
    if op == "get" {
        let prior = studio.store.read(|r| prior_notes(r, &row))?;
        let state = (|| -> Option<&'static str> {
            if s(&row, "after").is_empty() {
                return None;
            }
            let sess = session_of(studio, &app, &chat, &row).ok()?;
            if busy(&sess) {
                return Some("busy");
            }
            let _io = lk(&sess.io);
            let tree = current_tree(&sess).ok()?;
            Some(if tree == s(&row, "after") {
                "current"
            } else {
                "stale"
            })
        })()
        .unwrap_or("unavailable");
        let mut out = data;
        for k in ["turn", "base", "before", "after", "version", "created"] {
            out[k] = row[k].clone();
        }
        let p = s(&row, "principal");
        out["state"] = json!(state);
        out["accepted"] = json!(i(&row, "accepted") != 0);
        out["owner"] = json!(!p.is_empty() && principal(ctx) == p);
        out["checks"] = json!(checks);
        out["notes"] = json!(notes);
        out["prior_notes"] = json!(prior);
        return Ok(out);
    }
    if body.get("version") != row.get("version") {
        return Err(reject("Версия снимка изменилась. Откройте его заново", 409));
    }
    if op != "preview_restore" && (ctx.get("need") != "stepup" || !super::is_super(&ctx.role())) {
        return Err(reject(
            "Нужно повторное подтверждение супер-администратора",
            403,
        ));
    }
    if op != "note" && op != "preview_restore" {
        let p = s(&row, "principal");
        if p.is_empty() || principal(ctx) != p {
            return Err(reject("Подтвердить действие может владелец поручения", 403));
        }
    }
    let sess = session_of(studio, &app, &chat, &row)?;
    if op == "cancel_check" {
        let key = (cid.clone(), turn.clone(), field(body, "id"));
        let stop = lk(&WORKERS).get(&key).cloned();
        if let Some(st) = &stop {
            st.store(true, Ordering::SeqCst);
        }
        return Ok(json!({"stopping": stop.is_some()}));
    }
    if op == "check" {
        return check(studio, &app, &sess, &row, body, ctx, &data);
    }
    {
        let _g = studio.big_lock();
        if studio.running().contains_key(&cid) {
            return Err(reject("В этой рабочей копии ещё выполняется ход", 409));
        }
    }
    if busy(&sess) {
        return Err(reject("В этой рабочей копии ещё выполняется ход", 409));
    }
    let tree = {
        let _io = lk(&sess.io);
        current_tree(&sess).map_err(snap_err)?
    };
    match op.as_str() {
        "preview_restore" | "restore" => {
            restore(studio, &app, &sess, &cid, &row, body, ctx, &tree, &data)
        }
        "resolve" if crate::util::truthy(body.get("fixed_version")) => {
            review(studio, &rkey, &row, &data, &op, body, Some(&tree))
        }
        _ if tree != s(&row, "after") => Err(reject(
            "Рабочая копия изменилась. Предыдущая приёмка устарела",
            409,
        )),
        "note" | "resolve" | "accept" => review(studio, &rkey, &row, &data, &op, body, None),
        "preview_merge" | "commit" | "merge" => {
            release(studio, &app, &sess, &rkey, &row, &op, body, ctx)
        }
        _ => Err(reject("Неизвестное действие со снимком", 400)),
    }
}

fn review(
    studio: &Studio,
    rkey: &str,
    row: &Value,
    data: &Value,
    op: &str,
    body: &Value,
    fixed_tree: Option<&str>,
) -> SResult<Value> {
    let (cid, turn) = (s(row, "chat"), s(row, "turn"));
    let text = if op == "note" {
        Some(super::text_field(
            body.get("text").unwrap_or(&Value::Null),
            "Замечание",
            4000,
            false,
        )?)
    } else {
        None
    };
    studio.store.write(|w| {
        let set_accepted = |w: &mut bf_db::Tx<'_>, v: i64| -> bf_db::Result<()> {
            if let Some(mut r) = w.get(T, rkey)? {
                r["accepted"] = json!(v);
                w.put(T, rkey, &r)?;
            }
            Ok(())
        };
        if op == "note" {
            let path = field(body, "path");
            let line = body.get("line").filter(|v| v.is_i64() && !v.is_boolean()).and_then(Value::as_i64);
            let known: HashSet<String> = data["release_files"]
                .as_array()
                .into_iter()
                .chain(data["files"].as_array())
                .flatten()
                .map(|f| s(f, "path"))
                .collect();
            let Some(line) = line.filter(|l| known.contains(&path) && (0..=10_000_000).contains(l)) else {
                return Err(txe("Выберите изменённый файл и номер строки", 400));
            };
            if line != 0 && ![s(data, "diff"), s(data, "release_diff")].iter().any(|d| review_line(d, &path, line)) {
                return Err(txe("Строка должна входить в сохранённый diff. Для замечания ко всему файлу укажите 0", 400));
            }
            if by_prefix(w, NOTES, &cid, &turn)?.len() >= 200 {
                return Err(txe("Для хода достигнут предел в 200 замечаний", 429));
            }
            let nid = uid(16);
            w.put(NOTES, &k3(&cid, &turn, &nid), &json!({"id": nid, "path": path, "line": line, "text": text, "resolved": 0, "at": now()}))?;
            set_accepted(w, 0)?;
            return Ok(json!({"id": nid}));
        }
        if op == "resolve" {
            let nid = field(body, "id");
            let fixed = field(body, "fixed_version");
            if !fixed.is_empty() {
                let hit = rows_of(w, &cid)?.into_iter().any(|(_, e)| {
                    s(&e, "session") == s(row, "session")
                        && s(&e, "version") == fixed
                        && Some(s(&e, "after").as_str()) == fixed_tree
                        && f64_of(&e, "created") > f64_of(row, "created")
                });
                if !hit {
                    return Err(txe("Исправление должно ссылаться на более новую текущую ревизию этой рабочей копии", 409));
                }
                w.put(FIXES, &k3(&cid, &turn, &nid), &json!({"version": fixed}))?;
            }
            let key = k3(&cid, &turn, &nid);
            let Some(mut n) = w.get(NOTES, &key)? else {
                return Err(txe("Замечание не найдено", 404));
            };
            n["resolved"] = json!(1);
            w.put(NOTES, &key, &n)?;
            return Ok(json!({"resolved": true}));
        }
        eligible(w, row, data)?;
        set_accepted(w, 1)?;
        Ok(json!({"accepted": true}))
    })
}

#[allow(clippy::too_many_arguments)]
fn release(
    studio: &Studio,
    app: &crate::app::App,
    sess: &Arc<Session>,
    rkey: &str,
    row: &Value,
    op: &str,
    body: &Value,
    ctx: &super::SCtx,
) -> SResult<Value> {
    studio.store.read(|r| {
        let fresh = r.get(T, rkey)?;
        eligible(r, row, &data_of(row))?;
        if fresh.is_none_or(|f| i(&f, "accepted") == 0) {
            return Err(txe("Владелец должен принять проверенную версию", 409));
        }
        Ok(())
    })?;
    let mgr = manager(app);
    let ws = mgr
        .workspace(sess.r("ws_id"))
        .ok_or_else(|| reject("папка не найдена", 409))?;
    let root = PathBuf::from(s(&ws, "path"));
    let git = |args: &[&str]| -> SResult<String> {
        Ok(mgr
            .git
            .run(&root, args)
            .map_err(cerr)?
            .out
            .trim()
            .to_string())
    };
    let head = git(&["rev-parse", "HEAD"])?;
    let mut tree = String::new();
    if op == "preview_merge" || op == "merge" {
        let base = sess.r("base_branch").to_string();
        if base.is_empty()
            || git(&["symbolic-ref", "--short", "HEAD"])? != base
            || !mgr.merge_head(&root).map_err(cerr)?.is_empty()
        {
            return Err(reject(
                "Основная ветка сменилась или в ней идёт слияние",
                409,
            ));
        }
        let (t, changed) = mgr
            .merge_result(&root, &s(row, "postcommit"))
            .map_err(cerr)?;
        let mut reason = mgr.merge_refusal(&root, &changed).map_err(cerr)?;
        if reason.is_empty() {
            reason = mgr.merge_tree_refusal(&root, &t, &changed).map_err(cerr)?;
        }
        if !reason.is_empty() {
            return Err(reject(&reason, 409));
        }
        if op == "preview_merge" {
            return Ok(json!({"target": base, "head": head, "result": t, "files": changed.len()}));
        }
        if Some(head.as_str()) != body.get("head").and_then(Value::as_str)
            || Some(t.as_str()) != body.get("result").and_then(Value::as_str)
        {
            return Err(reject("Основная ветка изменилась после предпросмотра", 409));
        }
        tree = t;
    }
    super::actions::gate_pub(app, ctx, &format!("code_{op}"), json!({"id": sess.id()}))?;
    let title: String = match body.get("message") {
        Some(v) if crate::util::truthy(Some(v)) => crate::util::py_str(v),
        _ => format!("Проверенный ход {}", s(row, "turn")),
    }
    .chars()
    .take(200)
    .collect();
    let after = s(row, "after");
    let result = if op == "commit" {
        sess.commit_expected(&title, &after)
    } else {
        mgr.merge_expected(sess.id(), &title, Some(&after), Some(&head), Some(&tree))
    }
    .map_err(cerr)?;
    app.audit(
        &format!("studio_evidence_{op}"),
        &ctx.get("ip"),
        &s(row, "version").chars().take(16).collect::<String>(),
        &ctx.role(),
    );
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn check(
    studio: &Studio,
    app: &crate::app::App,
    sess: &Arc<Session>,
    row: &Value,
    body: &Value,
    ctx: &super::SCtx,
    data: &Value,
) -> SResult<Value> {
    if !s(data, "limitation").is_empty() || !s(data, "release_limitation").is_empty() {
        return Err(reject("Сначала нужен полный доступный для ревью diff", 409));
    }
    let command = super::text_field(
        body.get("command").unwrap_or(&Value::Null),
        "Команда проверки",
        4000,
        false,
    )?;
    let request = field(body, "request_id");
    static REQ: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{12,80}$").unwrap());
    if !REQ.is_match(&request) {
        return Err(reject("Нужен идентификатор запуска проверки", 400));
    }
    let (cid, turn) = (s(row, "chat"), s(row, "turn"));
    let key: Key = (cid.clone(), turn.clone(), request.clone());
    super::actions::gate_pub(app, ctx, "studio_evidence_check", json!({"id": sess.id()}))?;
    // команда с узнаваемым секретом не сохраняется в ревизии
    if super::turn::redact_cloud(app, &command) != command {
        return Err(reject("Уберите секретные данные из команды проверки", 400));
    }
    let stop = {
        let mut workers = lk(&WORKERS);
        let ck = k3(&cid, &turn, &request);
        let res = studio.store.write(|w| {
            if let Some(ex) = w.get(CHECKS, &ck)? {
                if s(&ex, "command") != command {
                    return Err(txe("Идентификатор проверки уже занят другой командой", 409));
                }
                return Ok(Some(ex["status"].clone()));
            }
            if workers.len() >= 2 || workers.keys().any(|k| k.0 == cid && k.1 == turn) {
                return Err(txe("Для этой версии уже идёт проверка или занят лимит хаба", 429));
            }
            if by_prefix(w, CHECKS, &cid, &turn)?.len() >= 100 {
                return Err(txe("Достигнут предел в 100 проверок хода", 429));
            }
            w.put(CHECKS, &ck, &json!({"id": request, "version": row["version"], "command": command, "status": "running",
                "output": "", "code": null, "at": now()}))?;
            if let Some((rk, mut r)) = find_row(w, &cid, &turn)? {
                r["accepted"] = json!(0);
                w.put(T, &rk, &r)?;
            }
            Ok(None)
        })?;
        if let Some(status) = res {
            return Ok(json!({"id": request, "status": status}));
        }
        let stop = Arc::new(AtomicBool::new(false));
        workers.insert(key.clone(), stop.clone());
        stop
    };
    let studio_root = studio.root.clone();
    let store = studio.store.clone();
    let (sess2, row2, app2) = (sess.clone(), row.clone(), crate::app::global());
    let spawned = std::thread::Builder::new()
        .name("studio-revision-check".into())
        .spawn(move || {
            run_check(
                &studio_root,
                &store,
                app2.as_deref(),
                &sess2,
                &row2,
                &key,
                &command,
                &stop,
            );
        });
    if spawned.is_err() {
        lk(&WORKERS).remove(&(cid.clone(), turn.clone(), request.clone()));
        let _ = studio.store.write(|w| {
            let ck = k3(&cid, &turn, &request);
            if let Some(mut c) = w.get(CHECKS, &ck)? {
                c["status"] = json!("interrupted");
                w.put(CHECKS, &ck, &c)?;
            }
            Ok(())
        });
        return Err(reject("Не удалось запустить проверку", 503));
    }
    app.audit(
        "studio_evidence_check",
        &ctx.get("ip"),
        &s(row, "version").chars().take(16).collect::<String>(),
        &ctx.role(),
    );
    Ok(json!({"id": request, "status": "running"}))
}

#[allow(clippy::too_many_arguments)]
fn run_check(
    root: &Path,
    store: &Arc<super::store::Store>,
    app: Option<&crate::app::App>,
    sess: &Arc<Session>,
    row: &Value,
    key: &Key,
    command: &str,
    stop: &AtomicBool,
) {
    let folder = root.join("checks");
    let name = crate::util::uuid_hex().chars().take(32).collect::<String>();
    let dest = folder.join(&name);
    let post = s(row, "postcommit");
    let redact = |t: &str| {
        app.map(|a| super::turn::redact_cloud(a, t))
            .unwrap_or_else(|| t.to_string())
    };
    let (mut status, mut output, mut code) = ("failed".to_string(), String::new(), Value::Null);
    let mut created = false;
    let res = (|| -> Result<(), String> {
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        store
            .write(|w| {
                w.put(
                    TEMP,
                    &name,
                    &json!({"session": sess.id(), "postcommit": post}),
                )
            })
            .map_err(|e| e.msg)?;
        let base = base_of(sess);
        let d = dest.to_string_lossy().into_owned();
        sess.git_with(
            &["worktree", "add", "--detach", "-q", &d, &post],
            GitOpts {
                attrs: Some(&base),
                ..Default::default()
            },
        )
        .map_err(|e| e.0)?;
        created = true;
        let mut rec = sess.rec.clone();
        rec["worktree"] = json!(d);
        let runner = Session::new(
            rec,
            sess.git.clone(),
            sess.mgr_root.clone(),
            sess.run_gate.clone(),
        );
        let tree = |r: &Session| {
            current_tree(r).map_err(|e| match e {
                Snap::Limited(m) => m,
                Snap::Code(c) => c.0,
            })
        };
        if tree(&runner)? != s(row, "after") {
            return Err("Содержимое проверочной копии отличается от снимка".into());
        }
        let result = runner
            .run(command, Some(&json!(TEST_SECONDS)), Some(stop))
            .map_err(|e| e.0)?;
        code = result.get("exit_code").cloned().unwrap_or(Value::Null);
        let out = s(&result, "output");
        let tail: String = {
            let n = out.chars().count();
            out.chars().skip(n.saturating_sub(16000)).collect()
        };
        output = redact(&tail);
        status = if crate::util::truthy(result.get("cancelled")) || stop.load(Ordering::SeqCst) {
            "cancelled"
        } else if crate::util::truthy(result.get("timed_out")) {
            "timeout"
        } else if tree(&runner)? != s(row, "after") {
            "changed"
        } else if code.as_i64() == Some(0) {
            "passed"
        } else {
            "failed"
        }
        .into();
        Ok(())
    })();
    if let Err(e) = res {
        output = redact(&e).chars().take(2000).collect();
    }
    if created || !dest.exists() {
        clean_temp(root, store, sess, &name, &post);
    }
    lk(&WORKERS).remove(key);
    let ck = k3(&key.0, &key.1, &key.2);
    let _ = store.write(|w| {
        if let Some(mut c) = w.get(CHECKS, &ck)? {
            if s(&c, "status") == "running" {
                c["status"] = json!(status);
                c["output"] = json!(output);
                c["code"] = code.clone();
                w.put(CHECKS, &ck, &c)?;
            }
        }
        Ok(())
    });
}

#[allow(clippy::too_many_arguments)]
fn restore(
    studio: &Studio,
    app: &crate::app::App,
    sess: &Arc<Session>,
    cid: &str,
    row: &Value,
    body: &Value,
    ctx: &super::SCtx,
    tree: &str,
    data: &Value,
) -> SResult<Value> {
    if !s(data, "limitation").is_empty() || !s(data, "release_limitation").is_empty() {
        return Err(reject(
            "Снимок содержит изменения, недоступные для полного просмотра",
            409,
        ));
    }
    let after = s(row, "after");
    let changes = if tree != after {
        diff_files(sess, &after, tree).map_err(cerr)?
    } else {
        vec![]
    };
    let changed: Vec<String> = changes
        .iter()
        .take(MAX_FILES)
        .map(|c| {
            if crate::code_mgr::safe_path(&c.0).is_ok() {
                c.0.clone()
            } else {
                "(закрытый путь)".into()
            }
        })
        .collect();
    if field(body, "op") == "preview_restore" {
        let files: Vec<Value> = data["files"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| f["path"].clone())
            .collect();
        return Ok(
            json!({"current": tree, "changed": changed, "total_changed": changes.len(),
            "unattributed": data.get("unattributed").cloned().unwrap_or(json!([])), "files": files}),
        );
    }
    if body.get("current").and_then(Value::as_str) != Some(tree) {
        return Err(reject(
            "После предпросмотра файлы изменились. Обновите список конфликтов",
            409,
        ));
    }
    super::actions::gate_pub(app, ctx, "studio_restore_branch", json!({"id": sess.id()}))?;
    // Возврат — только в новую управляемую копию: правки исходной ветки не теряются
    let mgr = manager(app);
    let restored = mgr
        .create_session_for(
            sess.r("ws_id"),
            Some(&json!(format!("До хода {}", s(row, "turn")))),
            &s(row, "precommit"),
            true,
        )
        .map_err(cerr)?;
    match fork(
        studio,
        &ctx.owner(),
        cid,
        &s(row, "turn"),
        Some(&restored),
        true,
    ) {
        Ok(chat) => Ok(json!({"chat": chat, "session": restored.id(), "preserved": changes.len()})),
        Err(e) => {
            let _ = mgr.discard(restored.id());
            Err(e)
        }
    }
}

/// `Evidence.fork`: новый чат с разговором до конца (или до начала) хода; ветки, разрешения и сессии CLI не наследуются.
fn fork(
    studio: &Studio,
    owner: &str,
    cid: &str,
    turn: &str,
    workspace: Option<&Arc<Session>>,
    before: bool,
) -> SResult<Value> {
    if turn.is_empty() {
        return Err(reject("Выберите ход для развилки", 400));
    }
    let _g = studio.big_lock();
    if studio.running().contains_key(cid) {
        return Err(reject("Дождитесь завершения хода", 409));
    }
    let new_id = uid(12);
    let t = now();
    studio.store.write(|w| {
        let Some(original) = w.get("chats", cid)?.filter(|v| s(v, "owner") == owner) else {
            return Err(txe("Чат не найден", 404));
        };
        let source = super::store::Store::chat_of(&original);
        let mut rows: Vec<Value> = w.scan_prefix("items", &format!("{cid}{SEP}"))?.into_iter().map(|(_, v)| v).collect();
        rows.sort_by_key(|r| i(r, "seq"));
        let anchor: Vec<i64> = rows.iter().filter(|r| s(r, "turn") == turn).map(|r| i(r, "seq")).collect();
        let cutoff = if anchor.is_empty() {
            // у подзадачи модели может быть своя ревизия внутри хода-родителя
            if workspace.is_none() {
                return Err(txe("Ход не найден", 404));
            }
            let Some((_, er)) = find_row(w, cid, turn)? else {
                return Err(txe("Ход не найден", 404));
            };
            let when = if before {
                data_of(&er).get("started").and_then(Value::as_f64).unwrap_or(f64_of(&er, "created"))
            } else {
                f64_of(&er, "created")
            };
            rows.iter().filter(|r| f64_of(r, "at") < when).map(|r| i(r, "seq")).max().unwrap_or(0)
        } else if before {
            anchor.iter().min().copied().unwrap_or(0) - 1
        } else {
            anchor.iter().max().copied().unwrap_or(0)
        };
        let kept: Vec<&Value> =
            rows.iter().filter(|r| i(r, "seq") <= cutoff && matches!(s(r, "kind").as_str(), "user" | "text")).collect();
        let size: usize = kept.iter().map(|r| crate::util::dumps(&r["body"]).len()).sum();
        if kept.len() > MAX_HISTORY || size > MAX_HISTORY_BYTES {
            return Err(txe("Предел одной развилки — 5000 сообщений или 32 MiB истории", 413));
        }
        let mut options = Map::new();
        for k in FLOW_FIELDS {
            if let Some(v) = source.get(k) {
                options.insert(k.into(), v.clone());
            }
        }
        for (k, v) in [
            ("mode", json!(if workspace.is_some() { "plan" } else { "chat" })),
            ("room", json!(crate::util::truthy(source.get("room")))),
            ("session_id", json!(workspace.map(|w| w.id().to_string()).unwrap_or_default())),
            ("always_allow", json!([])),
            ("computer_node", json!("")),
            ("pinned_files", json!([])),
            ("parent_chat", json!(cid)),
            ("parent_turn", json!(turn)),
        ] {
            options.insert(k.into(), v);
        }
        let mut project = s(&source, "project_id");
        // проекту «прямо в папке» новый чат нужен с новым разрешением
        if workspace.is_none() {
            if let Some(p) = w.get("projects", &project)?.filter(|v| s(v, "owner") == owner) {
                if p.pointer("/body/isolation").and_then(Value::as_str) == Some("direct") {
                    project.clear();
                }
            }
        }
        let title: String = format!("Развилка · {}", s(&source, "title")).chars().take(200).collect();
        let mut rev = 0;
        for item in kept {
            let value = &item["body"];
            if !crate::util::truthy(value.get("text")) || s(value, "status") == "hidden" {
                continue;
            }
            let mut msg = Map::new();
            for k in ["text", "author_name", "author", "seat", "status", "model"] {
                if let Some(v) = value.get(k) {
                    msg.insert(k.into(), v.clone());
                }
            }
            rev += 1;
            let iid = uid(12);
            let seq = w.next_id("items")?;
            w.put(
                "items",
                &k2(&new_id, &bf_db::ikey(seq)),
                &json!({"chat_id": new_id, "id": iid, "rev": rev, "turn": item["turn"], "kind": item["kind"],
                    "body": Value::Object(msg), "at": item["at"], "seq": seq}),
            )?;
            w.put("item_ix", &k2(&new_id, &iid), &json!(seq))?;
        }
        w.put(
            "chats",
            &new_id,
            &json!({"id": new_id, "owner": owner, "project_id": project, "title": title,
                "body": Value::Object(options), "rev": rev, "created": t, "updated": t}),
        )
    })?;
    studio.store.chat(owner, &new_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_and_batches() {
        let d =
            "diff --git a/x.txt b/x.txt\n--- a/x.txt\n+++ b/x.txt\n@@ -1,2 +1,3 @@\n a\n+b\n c\n";
        assert!(review_line(d, "x.txt", 2) && review_line(d, "x.txt", 3));
        assert!(!review_line(d, "x.txt", 4) && !review_line(d, "y.txt", 2));
        let n = "diff --git a/n b/n\n--- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+z\n";
        assert!(review_line(n, "n", 1));
        let b = batches((0..3000).map(|k| format!("file-{k:010}")));
        assert!(b.len() > 1 && b.iter().map(Vec::len).sum::<usize>() == 3000);
    }

    #[test]
    fn legacy_body_unpacks() {
        use std::io::Write;
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(br#"{"files":[],"diff":"","limitation":"","release_files":[],"release_diff":"","release_limitation":""}"#).unwrap();
        let row = json!({"body": {"$blob": hex::encode(e.finish().unwrap())}});
        assert_eq!(data_of(&row)["limitation"], json!(""));
        assert!(!s(&data_of(&json!({})), "limitation").is_empty());
    }
}
