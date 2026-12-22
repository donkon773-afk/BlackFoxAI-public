//! Журнал действий учётных записей (account_activity.py `Activity`, 19_auth_security.py `account_actor`,
//! `account_chat`, `account_log`; 17_http.py `send_response`) на bf-db: `data/account_activity.redb`.
//!
//! Таблица `activity` — строки как в SQLite Python (id, ts, account, alias, role, device, ip, phone, kind, action,
//! status, channel, ref, text), ключ `ikey(id)`; уникальность `ref` — таблица `activity_ref` (ref -> id).
//! Перенос: нет `account_activity.redb`, есть `account_activity.sqlite3` — строки переносятся атомарно
//! (`bf_db::migrate`: временный `.part`, переименование после успеха) и по частям, построчным чтением SQLite.
//! Перенос запускается при старте хаба в фоне ([`start`]), а не на первом запросе: пока он идёт, новые записи
//! копятся в памяти и дописываются после него по порядку, страницы журнала отвечают 503.
//!
//! Точки вызова: [`before`] / [`after`] — каждый ответ /api/ (врезка в handler.rs); [`on_accept`] — заявка
//! на регистрацию (users.rs); [`account_chat`] / [`actor_by_ref`] — текст чата (связь: threads.rs `add_message`,
//! `update_message` — вставляет ведущий).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use bf_db::{ikey, Db, Read, Tx};
use serde_json::{json, Map, Value};

use crate::api::{device_id, Ctx};
use crate::app::{is_super_admin_role, App};
use crate::http::{Req, Resp};
use crate::util::{str_or_empty, token_hash, truthy};

const T: &str = "activity";
const T_REF: &str = "activity_ref";
/// Строк переноса в одной транзакции.
const BATCH: usize = 20_000;
/// Записей, ждущих конца переноса, не больше (дальше — теряются с предупреждением в журнале хаба).
const QUEUE_MAX: usize = 50_000;
const MIGRATING: &str =
    "идёт перенос журнала из account_activity.sqlite3 (первый запуск Rust-хаба), повторите через минуту";

enum State {
    /// Перенос (или открытие) идёт в фоне.
    Opening,
    Ready(Arc<Db>),
    Failed(String),
}

/// Журнал папки данных `dir` и записи, сделанные, пока он открывается.
struct Slot {
    dir: PathBuf,
    state: State,
    queued: Vec<Event>,
    dropped: usize,
}

static DB: Mutex<Option<Slot>> = Mutex::new(None);

/// Событие журнала (аргументы `Activity.write`) со временем записи.
struct Event {
    actor: Value,
    kind: String,
    action: String,
    status: Option<u16>,
    channel: Option<String>,
    r#ref: Option<String>,
    text: Option<String>,
    ts: String,
}

fn lock() -> MutexGuard<'static, Option<Slot>> {
    DB.lock().unwrap_or_else(|e| e.into_inner())
}

/// Журнал этой папки: `Ok(None)` — ещё идёт перенос. Без [`start`] (команды, проверки) открывается сразу здесь.
fn slot_db(g: &mut Option<Slot>, dir: &Path) -> Result<Option<Arc<Db>>, String> {
    if g.as_ref().is_none_or(|s| s.dir != dir) {
        let r = open(dir);
        if let Err(e) = &r {
            eprintln!("[!] журнал учётных записей недоступен: {e}");
        }
        *g = Some(Slot {
            dir: dir.to_path_buf(),
            state: match r {
                Ok(db) => State::Ready(db),
                Err(e) => State::Failed(e),
            },
            queued: vec![],
            dropped: 0,
        });
    }
    match g.as_ref().map(|s| &s.state) {
        Some(State::Ready(db)) => Ok(Some(db.clone())),
        Some(State::Failed(e)) => Err(e.clone()),
        _ => Ok(None),
    }
}

fn db(app: &App) -> Result<Arc<Db>, String> {
    slot_db(&mut lock(), &app.data_dir)?.ok_or_else(|| MIGRATING.to_string())
}

/// Нужен перенос: журнала redb ещё нет, а журнал Python-хаба есть (первый запуск Rust-хаба на его данных).
fn migration_pending(dir: &Path) -> bool {
    !dir.join("account_activity.redb").exists() && dir.join("account_activity.sqlite3").is_file()
}

/// При старте хаба: перенос из `account_activity.sqlite3` (первый запуск после Python-хаба) — в фоне, чтобы не
/// держать первый вход владельца. Без переноса журнал, как раньше, открывается при первом обращении.
pub fn start(app: &App) {
    let dir = app.data_dir.clone();
    if !migration_pending(&dir) {
        return;
    }
    {
        let mut g = lock();
        if g.as_ref().is_some_and(|s| s.dir == dir) {
            return;
        }
        *g = Some(Slot {
            dir: dir.clone(),
            state: State::Opening,
            queued: vec![],
            dropped: 0,
        });
    }
    let spawned = std::thread::Builder::new()
        .name("account-activity".into())
        .spawn(move || {
            let r = open(&dir);
            finish(&dir, r);
        });
    if spawned.is_err() {
        let r = open(&app.data_dir);
        finish(&app.data_dir, r);
    }
}

fn finish(dir: &Path, r: Result<Arc<Db>, String>) {
    finish_slot(&mut lock(), dir, r);
}

/// Перенос закончен: записи, накопленные за это время, — в журнал по порядку, дальше — как обычно.
fn finish_slot(g: &mut Option<Slot>, dir: &Path, r: Result<Arc<Db>, String>) {
    let Some(slot) = g.as_mut().filter(|s| s.dir == dir) else {
        return;
    };
    let queued = std::mem::take(&mut slot.queued);
    if slot.dropped > 0 {
        eprintln!(
            "[!] журнал учётных записей: {} событий за время переноса не записаны (очередь заполнена)",
            slot.dropped
        );
    }
    slot.state = match r {
        Ok(db) => {
            if !queued.is_empty() {
                let res = db.write(|w| {
                    for e in &queued {
                        insert(w, e)?;
                    }
                    Ok(())
                });
                if let Err(e) = res {
                    eprintln!(
                        "[!] журнал учётных записей: события за время переноса не записаны ({e})"
                    );
                }
            }
            State::Ready(db)
        }
        Err(e) => {
            eprintln!("[!] журнал учётных записей недоступен: {e}");
            State::Failed(e)
        }
    };
}

fn open(dir: &Path) -> Result<Arc<Db>, String> {
    let path = dir.join("account_activity.redb");
    let legacy = dir.join("account_activity.sqlite3");
    let t0 = std::time::Instant::now();
    let mut rows = 0u64;
    let imported = bf_db::migrate::import_once(&path, &legacy, |db| {
        let mb = std::fs::metadata(&legacy).map(|m| m.len()).unwrap_or(0) / (1 << 20);
        println!("[*] Перенос журнала учётных записей из account_activity.sqlite3 ({mb} МБ): до пары минут, журнал пока недоступен, новые события ждут в памяти");
        rows = import(db, &legacy)?;
        Ok(())
    })
    .map_err(|e| format!("перенос account_activity.sqlite3: {e}"))?;
    let fresh = !path.exists();
    let db = Db::open(&path).map_err(|e| e.to_string())?;
    if fresh || imported {
        restrict(&path);
    }
    if imported {
        println!(
            "[*] журнал учётных записей перенесён из account_activity.sqlite3: строк {rows} за {:.1} с",
            t0.elapsed().as_secs_f64()
        );
    }
    Ok(Arc::new(db))
}

/// Перенос строк `account_activity.sqlite3`: SQLite читается построчно, в redb — частями по [`BATCH`] строк
/// (без сброса на диск до конца: целостность даёт `bf_db::migrate`). -> сколько строк.
fn import(db: &Db, legacy: &Path) -> bf_db::Result<u64> {
    let flush = |batch: &mut Vec<Value>| -> bf_db::Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        db.write_unsynced(|w| {
            let mut top = 0;
            for v in batch.iter() {
                let id = v.get("id").and_then(Value::as_i64).unwrap_or(0);
                w.put_id(T, id, v)?;
                top = top.max(id);
                if let Some(r) = v.get("ref").and_then(Value::as_str) {
                    w.put(T_REF, r, &json!(id))?;
                }
            }
            w.bump_id(T, top)
        })?;
        batch.clear();
        Ok(())
    };
    let mut batch = Vec::with_capacity(BATCH);
    let n = bf_db::sqlite::for_each_row(legacy, T, |mut row| {
        row.shift_remove("_rowid");
        batch.push(Value::Object(row));
        if batch.len() >= BATCH {
            flush(&mut batch)?;
        }
        Ok(())
    })?;
    flush(&mut batch)?;
    Ok(n)
}

#[cfg(unix)]
fn restrict(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict(_p: &Path) {}

fn ts() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S+00:00")
        .to_string()
}

/// Запись события в транзакции (`Activity.write`): повтор `ref` обновляет только текст.
fn insert(w: &mut Tx<'_>, e: &Event) -> bf_db::Result<()> {
    if let Some(r) = &e.r#ref {
        if let Some(id) = w.get(T_REF, r)?.and_then(|v| v.as_i64()) {
            if let Some(mut row) = w.get_id(T, id)? {
                row["text"] = json!(e.text);
                w.put_id(T, id, &row)?;
                return Ok(());
            }
        }
    }
    let id = w.next_id(T)?;
    let a = &e.actor;
    let row = json!({"id": id, "ts": e.ts, "account": a["account"], "alias": a["alias"], "role": a["role"],
        "device": a["device"], "ip": a["ip"], "phone": truthy(a.get("phone")) as i64, "kind": e.kind,
        "action": e.action, "status": e.status, "channel": e.channel, "ref": e.r#ref, "text": e.text});
    w.put_id(T, id, &row)?;
    if let Some(r) = &e.r#ref {
        w.put(T_REF, r, &json!(id))?;
    }
    Ok(())
}

/// Журнал для записи события или, пока идёт перенос, очередь (`None`: событие в очереди или журнал недоступен).
fn db_or_queue(g: &mut Option<Slot>, dir: &Path, ev: Event) -> Option<(Arc<Db>, Event)> {
    match slot_db(g, dir) {
        Ok(Some(db)) => Some((db, ev)),
        Ok(None) => {
            if let Some(slot) = g.as_mut() {
                if slot.queued.len() < QUEUE_MAX {
                    slot.queued.push(ev);
                } else {
                    slot.dropped += 1;
                }
            }
            None
        }
        Err(_) => None,
    }
}

/// Исполнитель из очереди переноса (`Activity.actor`, пока журнал переносится).
fn queued_actor(g: &Option<Slot>, r#ref: &str) -> Option<Value> {
    g.as_ref()?
        .queued
        .iter()
        .rev()
        .find(|e| e.r#ref.as_deref() == Some(r#ref))
        .map(|e| {
            let a = &e.actor;
            json!({"account": a["account"], "alias": a["alias"], "role": a["role"], "device": a["device"],
                "ip": a["ip"], "phone": truthy(a.get("phone")) as i64})
        })
}

/// `Activity.write`: запись события; повтор `ref` обновляет только текст.
#[allow(clippy::too_many_arguments)]
pub fn write(
    app: &App,
    actor: &Value,
    kind: &str,
    action: &str,
    status: Option<u16>,
    channel: Option<&str>,
    r#ref: Option<&str>,
    text: Option<&str>,
) {
    if !actor.is_object() {
        return;
    }
    let ev = Event {
        actor: actor.clone(),
        kind: kind.into(),
        action: action.into(),
        status,
        channel: channel.map(String::from),
        r#ref: r#ref.map(String::from),
        text: text.map(String::from),
        ts: ts(),
    };
    let Some((db, ev)) = db_or_queue(&mut lock(), &app.data_dir, ev) else {
        return;
    };
    let res = db.write(|w| insert(w, &ev));
    if let Err(e) = res {
        eprintln!(
            "[!] Account activity write failed ({})",
            e.to_string().split(':').next().unwrap_or("error")
        );
    }
}

/// `Activity.actor(ref)`: кто написал сообщение с этим ref.
pub fn actor_by_ref(app: &App, r#ref: &str) -> Option<Value> {
    let db = {
        let mut g = lock();
        match slot_db(&mut g, &app.data_dir) {
            Ok(Some(db)) => db,
            // идёт перенос: сообщение могло быть записано только что и ждать в очереди
            Ok(None) => return queued_actor(&g, r#ref),
            Err(_) => return None,
        }
    };
    db.read(|r| {
        let Some(id) = r.get(T_REF, r#ref)?.and_then(|v| v.as_i64()) else { return Ok(None) };
        Ok(r.get_id(T, id)?.map(|row| {
            json!({"account": row["account"], "alias": row["alias"], "role": row["role"], "device": row["device"],
                "ip": row["ip"], "phone": row["phone"]})
        }))
    })
    .ok()
    .flatten()
}

/// `Activity.page`: 100 событий от новых к старым и курсор следующей страницы.
fn page(
    app: &App,
    before: Option<i64>,
    account: &str,
    device: &str,
    kind: &str,
) -> Result<(Vec<Value>, Option<i64>), String> {
    let db = db(app)?;
    let mut out = vec![];
    // от новых к старым, только до 101-й подходящей строки (`ORDER BY id DESC LIMIT 101`), а не вся таблица
    db.read(|r| {
        r.visit_rev(T, None, before.map(ikey).as_deref(), &mut |_, row| {
            let k = row["kind"].as_str().unwrap_or("");
            if (!account.is_empty() && row["account"].as_str() != Some(account))
                || (!device.is_empty() && row["device"].as_str() != Some(device))
                || !(kind.is_empty()
                    || k == kind
                    || (kind == "chat" && (k == "user" || k == "assistant")))
            {
                return true;
            }
            let mut m = Map::new();
            for c in [
                "id", "ts", "account", "alias", "role", "device", "ip", "phone", "kind", "action",
                "status", "channel",
            ] {
                m.insert(c.into(), row.get(c).cloned().unwrap_or(Value::Null));
            }
            m.insert(
                "has_text".into(),
                json!(!row.get("text").is_none_or(Value::is_null) as i64),
            );
            out.push(Value::Object(m));
            out.len() < 101
        })
    })
    .map_err(|e| e.to_string())?;
    let cursor = if out.len() > 100 {
        out[99]["id"].as_i64()
    } else {
        None
    };
    out.truncate(100);
    Ok((out, cursor))
}

fn text_of(app: &App, event: i64) -> Result<Option<Value>, String> {
    let db = db(app)?;
    db.read(|r| r.get_id(T, event))
        .map_err(|e| e.to_string())
        .map(|o| o.map(|r| r["text"].clone()))
}

fn plain_ip(ip: &str) -> String {
    let ip = ip.split('%').next().unwrap_or("");
    if ip.to_lowercase().starts_with("::ffff:") && ip.contains('.') {
        ip[7..].to_string()
    } else {
        ip.to_string()
    }
}

/// `account_actor(h, sess)`: кто делает запрос (по сессии).
pub fn account_actor(app: &App, req: &Req, sess: Option<&Value>) -> Option<Value> {
    let sess = sess?;
    if !sess.is_object() {
        return None;
    }
    let uid = str_or_empty(sess.get("user_id"));
    let role = str_or_empty(sess.get("role"));
    let ip = plain_ip(&req.peer);
    let rec = if uid.is_empty() {
        None
    } else {
        app.sec().user_get(&uid)
    };
    let principal = if uid.is_empty() {
        let cid = str_or_empty(sess.get("client_id"));
        format!(
            "legacy:{role}:{}",
            &token_hash(if cid.is_empty() { &ip } else { &cid })[..12]
        )
    } else {
        uid.clone()
    };
    let device = match sess.get("device_id") {
        Some(d) if truthy(Some(d)) => crate::util::py_str(d),
        _ => {
            let sip = match sess.get("ip") {
                Some(v) if v.is_string() => str_or_empty(Some(v)),
                _ => ip.clone(),
            };
            device_id(&principal, &sip, "", &str_or_empty(sess.get("ua")))
        }
    };
    let alias = match sess.get("name") {
        Some(n) if truthy(Some(n)) => crate::util::py_str(n),
        _ => role.clone(),
    };
    let phone = rec
        .as_ref()
        .is_some_and(|r| r.get("phone_ip").and_then(Value::as_str) == Some(ip.as_str()));
    Some(
        json!({"account": principal, "alias": alias, "role": role, "device": device, "ip": ip, "phone": phone}),
    )
}

/// `account_chat`: видимый текст разговора (секреты хаба скрыты).
pub fn account_chat(
    app: &App,
    actor: Option<&Value>,
    role: &str,
    channel: &str,
    r#ref: Option<&str>,
    text: &str,
) {
    let Some(actor) = actor else { return };
    if text.is_empty() {
        return;
    }
    let safe = crate::code::memory_redact(text);
    let action = if role == "user" {
        "Сообщение пользователя"
    } else {
        "Ответ модели"
    };
    write(
        app,
        actor,
        role,
        action,
        None,
        Some(channel),
        r#ref,
        Some(&safe),
    );
}

fn journaled(path: &str) -> bool {
    path.starts_with("/api/") || path == "/lab" || path.starts_with("/lab/api/")
}

/// `account_actor(h)` по сессии запроса.
pub fn request_actor(app: &App, req: &Req) -> Option<Value> {
    let sess = app.request_session(req, false);
    account_actor(app, req, sess.as_ref())
}

/// До обработки: исполнитель по текущей сессии (выход её закрывает — Python берёт сессию до выхода).
pub fn before(app: &App, req: &Req) -> Option<Value> {
    if !journaled(&req.path) {
        return None;
    }
    let sess = app.request_session(req, false);
    account_actor(app, req, sess.as_ref())
}

/// После обработки: строка «запрос» в журнал (`send_response`). Вход берёт новую сессию из ответа.
pub fn after(app: &App, req: &Req, pre: Option<Value>, r: &Resp) {
    if !journaled(&req.path) {
        return;
    }
    let mut actor = pre;
    if req.path == "/api/auth/login" && r.status == 200 {
        let tok = serde_json::from_slice::<Value>(&r.body)
            .ok()
            .and_then(|v| v.get("token").and_then(Value::as_str).map(String::from));
        if let Some(t) = tok {
            let sess = app.sec().session(&t, false);
            actor = account_actor(app, req, sess.as_ref());
        }
    }
    let Some(actor) = actor else { return };
    let rule = app.routes.rule(&req.method, &req.path, &app.web_dir);
    let mut action = format!(
        "{} {}",
        req.method,
        rule.map(|r| r.0)
            .unwrap_or_else(|| "неизвестный маршрут".into())
    );
    if req.method == "POST" && r.status < 400 && req.path.starts_with("/api/") {
        static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let re = RE.get_or_init(|| regex::Regex::new(r"^[a-z_]{1,36}$").expect("re"));
        if let Some(op) = serde_json::from_slice::<Value>(&req.body)
            .ok()
            .and_then(|b| b.get("action").and_then(Value::as_str).map(String::from))
        {
            if re.is_match(&op) {
                action.push_str(&format!(" · {op}"));
            }
        }
    }
    write(
        app,
        &actor,
        "request",
        &action,
        Some(r.status),
        None,
        None,
        None,
    );
}

/// Заявка на регистрацию / сброс пароля по приглашению (19_auth_security.py `r_users_accept`).
pub fn on_accept(
    app: &App,
    req: &Req,
    uid: &str,
    name: &str,
    role: &str,
    profile_phone: Option<&str>,
) {
    let ip = plain_ip(&req.peer);
    let actor = json!({"account": uid, "alias": name, "role": role, "ip": ip,
        "device": device_id(uid, &ip, req.h("X-BF-Client-Id"), req.h("User-Agent")),
        "phone": profile_phone.is_some_and(|p| p == ip)});
    let action = if profile_phone.is_some() {
        "Заявка на регистрацию"
    } else {
        "Сброс пароля"
    };
    write(app, &actor, "request", action, Some(200), None, None, None);
}

fn err(code: u16, t: &str) -> Resp {
    Resp::json(code, &json!({"error": t}))
}

/// `/api/users` action logs | log_text (`account_log`).
pub fn account_log(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let sess = c.app.request_session(c.req, false);
    let actor = account_actor(c.app, c.req, sess.as_ref());
    let Some(actor) = actor.filter(|a| is_super_admin_role(a["role"].as_str())) else {
        return err(403, "Войдите как супер-админ или DevAdmin");
    };
    let valid_id = |v: Option<&Value>| {
        v.and_then(Value::as_i64)
            .filter(|n| *n > 0 && v.is_some_and(Value::is_i64))
    };
    if body.get("action").and_then(Value::as_str) == Some("logs") {
        let before = match body.get("before") {
            None | Some(Value::Null) => None,
            v => match valid_id(v) {
                Some(n) => Some(n),
                None => return err(400, "Некорректный курсор журнала"),
            },
        };
        let kind = match body.get("kind") {
            Some(v) if truthy(Some(v)) => v.as_str().unwrap_or("?").to_string(),
            _ => String::new(),
        };
        if !["", "chat", "request", "file"].contains(&kind.as_str()) {
            return err(400, "Неизвестный тип события");
        }
        let s80 = |k: &str| -> String {
            match body.get(k) {
                Some(v) if truthy(Some(v)) => crate::util::py_str(v).chars().take(80).collect(),
                _ => String::new(),
            }
        };
        return match page(c.app, before, &s80("account"), &s80("device"), &kind) {
            Ok((rows, cursor)) => c.ok(200, json!({"events": rows, "before": cursor})),
            Err(e) => Resp::json(
                503,
                &json!({"error": format!("Журнал учётных записей недоступен: {e}")}),
            ),
        };
    }
    let Some(event) = valid_id(body.get("event")) else {
        return err(400, "Укажите номер сообщения");
    };
    let ip = actor["ip"].as_str().unwrap_or("").to_string();
    let role = actor["role"].as_str().unwrap_or("").to_string();
    let (fails, mins) = c.app.lock_params();
    let denied = c.app.password_gate("account_log", &ip, || {
        let wait = c.app.sec().locked_for(&ip, "account_log");
        if wait > 0 {
            return Some(Resp::json(429, &json!({"error": format!("Слишком много неудачных попыток. Повторите через {} мин.", wait / 60 + 1)})));
        }
        let password = body.get("password").and_then(Value::as_str).filter(|p| (1..=200).contains(&p.chars().count()));
        if !password.is_some_and(|p| crate::api::stepup_password_ok(c, p)) {
            c.app.sec().note_fail(&ip, fails, mins, "account_log");
            c.app.audit("account_log_password_failed", &ip, &event.to_string(), &role);
            return Some(err(403, "Неверный пароль текущей учётной записи"));
        }
        None
    });
    if let Some(r) = denied {
        return r;
    }
    let still = c.app.request_session(c.req, false);
    if !is_super_admin_role(
        still
            .as_ref()
            .and_then(|s| s.get("role"))
            .and_then(Value::as_str),
    ) {
        return err(403, "Сессия владельца закрыта");
    }
    c.app.sec().note_success(&ip, "account_log");
    match text_of(c.app, event) {
        Ok(Some(v)) if !v.is_null() => {
            c.app
                .audit("account_log_opened", &ip, &event.to_string(), &role);
            c.ok(200, json!({"text": v}))
        }
        Ok(_) => err(404, "Сообщение не найдено"),
        Err(e) => Resp::json(
            503,
            &json!({"error": format!("Журнал учётных записей недоступен: {e}")}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bf_db::sqlite_write::{Cell, Table};

    /// Схема `account_activity.py` (`CREATE TABLE IF NOT EXISTS activity`).
    const SCHEMA: &str = "CREATE TABLE activity (\n id INTEGER PRIMARY KEY, ts TEXT NOT NULL,\n account TEXT NOT NULL, \
        alias TEXT NOT NULL, role TEXT NOT NULL,\n device TEXT NOT NULL, ip TEXT NOT NULL, phone INTEGER NOT NULL,\n \
        kind TEXT NOT NULL, action TEXT NOT NULL, status INTEGER,\n channel TEXT, ref TEXT UNIQUE, text TEXT\n )";

    /// `account_activity.sqlite3` Python-хаба с `n` строками: у каждой третьей — ref и текст, у одной — длинный
    /// текст (страницы переполнения), таблица — на многих страницах.
    fn legacy_db(dir: &Path, n: usize) {
        let t = |s: &str| Cell::Text(s.into());
        let rows: Vec<Vec<Cell>> = (1..=n)
            .map(|i| {
                let chat = i % 3 == 0;
                vec![
                    Cell::Null, // INTEGER PRIMARY KEY — псевдоним rowid
                    t(&format!("2026-12-01T00:00:{:02}+00:00", i % 60)),
                    t(if i % 2 == 0 { "u1" } else { "u2" }),
                    t("Владелец"),
                    t("super_admin"),
                    t("dev1"),
                    t("127.0.0.1"),
                    Cell::Int(0),
                    t(if chat { "user" } else { "request" }),
                    t("POST /api/chat"),
                    if chat { Cell::Null } else { Cell::Int(200) },
                    if chat { t("Чат") } else { Cell::Null },
                    if chat {
                        t(&format!("thread:t:{i}"))
                    } else {
                        Cell::Null
                    },
                    if i == 7 {
                        t(&"длинный текст ".repeat(800))
                    } else if chat {
                        t(&format!("сообщение {i}"))
                    } else {
                        Cell::Null
                    },
                ]
            })
            .collect();
        let bytes = bf_db::sqlite_write::write(
            &Table {
                name: "activity",
                sql: SCHEMA,
                rows: &rows,
                unique: None,
            },
            1,
        )
        .unwrap();
        std::fs::write(dir.join("account_activity.sqlite3"), bytes).unwrap();
    }

    fn rows(db: &Db) -> Vec<Value> {
        db.read(|r| r.scan(T))
            .unwrap()
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn ev(kind: &str, r#ref: Option<&str>, text: Option<&str>) -> Event {
        Event {
            actor: json!({"account": "u9", "alias": "Гость", "role": "user", "device": "d9", "ip": "10.0.0.9", "phone": false}),
            kind: kind.into(),
            action: "Сообщение пользователя".into(),
            status: None,
            channel: Some("Чат".into()),
            r#ref: r#ref.map(String::from),
            text: text.map(String::from),
            ts: ts(),
        }
    }

    /// Перенос: все строки, ref, длинный текст, счётчик id; файл SQLite не изменён.
    #[test]
    fn import_streams_all_rows() {
        let d = tempfile::tempdir().unwrap();
        legacy_db(d.path(), 3000);
        let before = std::fs::read(d.path().join("account_activity.sqlite3")).unwrap();
        let db = open(d.path()).unwrap();
        let all = rows(&db);
        assert_eq!(all.len(), 3000);
        assert_eq!(all[0]["id"], json!(1));
        assert_eq!(all[2999]["id"], json!(3000));
        assert!(all[0].get("_rowid").is_none());
        assert_eq!(
            all[6]["text"].as_str().unwrap().chars().count(),
            "длинный текст ".chars().count() * 800
        );
        assert_eq!(
            db.read(|r| r.get(T_REF, "thread:t:9")).unwrap(),
            Some(json!(9))
        );
        assert_eq!(db.read(|r| r.count(T_REF)).unwrap(), 1000);
        assert_eq!(db.write(|w| w.next_id(T)).unwrap(), 3001);
        assert_eq!(
            std::fs::read(d.path().join("account_activity.sqlite3")).unwrap(),
            before
        );
        assert!(!bf_db::migrate::part_path(&d.path().join("account_activity.redb")).exists());
    }

    /// Процесс убит посреди переноса: остался `account_activity.redb.part` с частью строк, `.redb` нет. Следующий
    /// запуск не принимает остаток за готовый журнал, а переносит всё заново.
    #[test]
    fn crash_mid_import_is_redone_on_next_open() {
        let d = tempfile::tempdir().unwrap();
        legacy_db(d.path(), 500);
        let redb = d.path().join("account_activity.redb");
        let part = bf_db::migrate::part_path(&redb);
        {
            let half = Db::open(&part).unwrap();
            half.write_unsynced(|w| {
                for id in 1..=120 {
                    w.put_id(T, id, &json!({"id": id, "text": "недоперенесено"}))?;
                }
                Ok(())
            })
            .unwrap();
        } // «убит» до переименования
        assert!(part.exists() && !redb.exists());
        let db = open(d.path()).unwrap();
        let all = rows(&db);
        assert_eq!(all.len(), 500);
        assert!(all.iter().all(|r| r["text"] != json!("недоперенесено")));
        assert!(!part.exists());
    }

    /// Перенос не удался (здесь — незакрытый WAL Python-хаба): журнал недоступен, но ни `.redb`, ни `.part` не
    /// остаются, и после устранения причины следующее открытие переносит всё.
    #[test]
    fn failed_import_leaves_no_database() {
        let d = tempfile::tempdir().unwrap();
        legacy_db(d.path(), 50);
        let wal = d.path().join("account_activity.sqlite3-wal");
        std::fs::write(&wal, b"wal").unwrap();
        let e = open(d.path()).err().unwrap();
        assert!(e.contains("WAL"), "{e}");
        let redb = d.path().join("account_activity.redb");
        assert!(!redb.exists() && !bf_db::migrate::part_path(&redb).exists());
        std::fs::remove_file(&wal).unwrap();
        assert_eq!(rows(&open(d.path()).unwrap()).len(), 50);
    }

    /// Фоновый перенос при старте — только когда есть что переносить: свежие данные и уже перенесённый журнал
    /// открываются, как раньше, при первом обращении (без ответа «идёт перенос»).
    #[test]
    fn migration_pending_only_for_python_journal_without_redb() {
        let d = tempfile::tempdir().unwrap();
        assert!(!migration_pending(d.path()));
        legacy_db(d.path(), 3);
        assert!(migration_pending(d.path()));
        drop(open(d.path()).unwrap());
        assert!(!migration_pending(d.path()));
    }

    /// Пока идёт перенос, события копятся в очереди (автор сообщения виден по ref) и дописываются после него по
    /// порядку, с id после перенесённых; повтор ref обновляет текст.
    #[test]
    fn events_during_migration_are_queued_then_written() {
        let d = tempfile::tempdir().unwrap();
        legacy_db(d.path(), 30);
        let dir = d.path().to_path_buf();
        let mut g = Some(Slot {
            dir: dir.clone(),
            state: State::Opening,
            queued: vec![],
            dropped: 0,
        });
        assert!(
            db_or_queue(&mut g, &dir, ev("user", Some("thread:q:1"), Some("вопрос"))).is_none()
        );
        assert!(db_or_queue(&mut g, &dir, ev("request", None, None)).is_none());
        assert!(db_or_queue(
            &mut g,
            &dir,
            ev("user", Some("thread:q:1"), Some("вопрос, правка"))
        )
        .is_none());
        assert_eq!(
            queued_actor(&g, "thread:q:1").unwrap()["account"],
            json!("u9")
        );
        assert!(queued_actor(&g, "thread:t:3").is_none());
        assert!(matches!(slot_db(&mut g, &dir), Ok(None)));
        finish_slot(&mut g, &dir, open(&dir));
        let (db, _) = db_or_queue(&mut g, &dir, ev("request", None, None)).expect("журнал открыт");
        let all = rows(&db);
        assert_eq!(all.len(), 32);
        assert_eq!(all[30]["id"], json!(31));
        assert_eq!(all[30]["text"], json!("вопрос, правка"));
        assert_eq!(all[30]["account"], json!("u9"));
        assert_eq!(all[31]["kind"], json!("request"));
        assert!(g.as_ref().unwrap().queued.is_empty());
    }

    /// Страница журнала читает от новых к старым до 101-й подходящей строки и отдаёт курсор.
    #[test]
    fn page_reads_newest_first_with_cursor() {
        let d = tempfile::tempdir().unwrap();
        legacy_db(d.path(), 400);
        let db = open(d.path()).unwrap();
        let mut seen = vec![];
        db.read(|r| {
            r.visit_rev(T, None, Some(&ikey(301)), &mut |_, row| {
                if row["kind"] == json!("user") {
                    seen.push(row["id"].as_i64().unwrap());
                }
                seen.len() < 3
            })
        })
        .unwrap();
        assert_eq!(seen, vec![300, 297, 294]);
    }

    /// Замер переноса на настоящем размере: BF_AA_IMPORT_DIR — папка-КОПИЯ с account_activity.sqlite3
    /// (`account_activity.redb` в ней удаляется перед переносом). Память снимается снаружи (пик процесса теста).
    #[test]
    #[ignore]
    fn import_measure() {
        let Ok(dir) = std::env::var("BF_AA_IMPORT_DIR") else {
            return;
        };
        let dir = Path::new(&dir);
        let _ = std::fs::remove_file(dir.join("account_activity.redb"));
        let t = std::time::Instant::now();
        let db = open(dir).unwrap();
        let took = t.elapsed();
        let (n, refs) = db.read(|r| Ok((r.count(T)?, r.count(T_REF)?))).unwrap();
        eprintln!(
            "[measure] строк {n}, ref {refs}, перенос {:.1} с",
            took.as_secs_f64()
        );
    }

    /// Сверка переносов одного и того же `account_activity.sqlite3`: BF_AA_COMPARE="<старый.redb>|<новый.redb>|<N>" —
    /// строки с id 1..=N и их ref совпадают побайтно (после N в базах — события самих прогонов).
    #[test]
    #[ignore]
    fn import_compare() {
        let Ok(spec) = std::env::var("BF_AA_COMPARE") else {
            return;
        };
        let parts: Vec<&str> = spec.split('|').collect();
        let (a, b) = (Db::open(parts[0]).unwrap(), Db::open(parts[1]).unwrap());
        let n: i64 = parts[2].parse().unwrap();
        let mut rows = 0;
        for lo in (1..=n).step_by(50_000) {
            let (from, to) = (ikey(lo), ikey((lo + 50_000).min(n + 1)));
            let ra = a.read(|r| r.range(T, Some(&from), Some(&to))).unwrap();
            let rb = b.read(|r| r.range(T, Some(&from), Some(&to))).unwrap();
            assert!(ra == rb, "строки {lo}.. различаются");
            rows += ra.len();
        }
        assert_eq!(rows as i64, n);
        let refs = |db: &Db| -> Vec<(String, Value)> {
            db.read(|r| r.scan(T_REF))
                .unwrap()
                .into_iter()
                .filter(|(_, v)| v.as_i64().is_some_and(|i| i <= n))
                .collect()
        };
        let (fa, fb) = (refs(&a), refs(&b));
        assert_eq!(fa, fb);
        eprintln!("[compare] строк {rows} и ref {} совпадают", fa.len());
    }

    /// Перенос настоящей базы Python: BF_MEMORY_IMPORT_DIR — папка с account_activity.sqlite3.
    #[test]
    #[ignore]
    fn import_python_activity() {
        let Ok(src) = std::env::var("BF_MEMORY_IMPORT_DIR") else {
            return;
        };
        let d = tempfile::tempdir().unwrap();
        std::fs::copy(
            Path::new(&src).join("account_activity.sqlite3"),
            d.path().join("account_activity.sqlite3"),
        )
        .unwrap();
        let db = open(d.path()).unwrap();
        let rows = db.read(|r| r.scan(T)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1["text"], json!("hello"));
        assert_eq!(
            db.read(|r| r.get(T_REF, "thread:x:1")).unwrap(),
            Some(json!(1))
        );
    }
}
