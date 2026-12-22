//! Мост «задача NeuroLaB → сессия кода или чат Студии» (hub_parts/27_lab_tasks.py, F4), маршрут POST /api/lab/tasks.
//!
//! Супер-админ видит задачи доски и кнопкой отдаёт задачу сессии кода («Разработка → Код») или чату Студии. Работа идёт
//! от имени того, кто нажал: внутри вызываются обычные `crate::code::r_code` и `crate::studio::r_studio` с контекстом
//! вызова, со всеми их проверками — роль, повторный пароль, danger_gate. Права не расширяются: на доску хаб ходит тем же
//! подписанным клиентом [`crate::lab::Lab`], что и Sky, только под именем lab-bridge и только по белому списку.
//! Когда ход закончился, хаб пишет итог комментарием в задачу и переводит её в review. Связи «задача ↔ сессия или чат»
//! лежат в data/lab_bridge.json (формат тот же, что у Python): итог уйдёт и после перезапуска хаба, а метка
//! «[мост L-…]» в тексте комментария не даёт отправить его второй раз.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::api::Ctx;
use crate::app::App;
use crate::http::Resp;
use crate::lab::Lab;
use crate::sky::SkyError;
use crate::util::{clip, now, py_str, str_or_empty, truthy};

pub const PATH: &str = "/api/lab/tasks";
pub const BRIDGE_USER: &str = "lab-bridge"; // на доске NeuroLaB — автор hub:lab-bridge
const POLL_S: f64 = 5.0; // как часто фоновый поток проверяет ходы и отправляет итоги, с
pub const TASK_STATUSES: [&str; 6] = [
    "backlog",
    "in_progress",
    "review",
    "testing",
    "done",
    "closed",
];
const OPEN: [&str; 3] = ["starting", "running", "finished"]; // связь не закрыта: ту же задачу второй раз не взять
const RESULT_MAX: usize = 3300; // площадка обрезает комментарий до 4000 символов
const PROMPT_MAX: usize = 20000; // столько принимает агент кода
const KEEP: usize = 300; // сколько закрытых связей хранить
const STUDIO_ITEMS: usize = 400; // studio_core.items(limit=400)

/// Метка этого запуска хаба: ход агента кода перезапуск не переживает.
fn boot() -> &'static str {
    static B: OnceLock<String> = OnceLock::new();
    B.get_or_init(|| crate::util::token_hex(6))
}

fn kind_name(k: &str) -> Option<&'static str> {
    match k {
        "code" => Some("сессия кода"),
        "studio" => Some("чат Студии"),
        _ => None,
    }
}

/// `LAB_TASK_RE = ^TASK_ID$` в смысле Python `re.match`: `$` допускает один завершающий перевод строки.
fn task_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(&format!(r"^{}\n?$", crate::lab::TASK_ID)).expect("LAB_TASK_RE"))
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn state_is(r: &Value, states: &[&str]) -> bool {
    r.get("state")
        .and_then(Value::as_str)
        .is_some_and(|x| states.contains(&x))
}

/// Связи «задача NeuroLaB ↔ сессия кода | чат Студии» и отправка итогов на доску.
///
/// Состояния связи: starting (хаб создаёт сессию или чат) → running (идёт ход) → finished (итог получен, ещё не на
/// доске) → reported (комментарий на доске) | lost (задачу удалили с доски). Неудачный ход тоже проходит finished →
/// reported: на доску уходит причина, а статус задачи не меняется.
pub struct Bridge {
    path: PathBuf,
    links: Mutex<Map<String, Value>>,
    /// один проход tick за раз: фоновый поток и опрос не отправят итог дважды
    report: Mutex<()>,
    wake: (Mutex<bool>, Condvar),
    started: AtomicBool,
}

/// Мост хаба (data/lab_bridge.json). Один на каталог данных.
pub fn bridge(app: &App) -> Arc<Bridge> {
    static ALL: OnceLock<Mutex<HashMap<PathBuf, Arc<Bridge>>>> = OnceLock::new();
    lock(ALL.get_or_init(Default::default))
        .entry(app.data_dir.clone())
        .or_insert_with(|| Arc::new(Bridge::open(app.data_dir.join("lab_bridge.json"))))
        .clone()
}

/// Клиент доски под именем моста.
pub fn lab(app: &App) -> Lab<'_> {
    Lab::of_app(app, Some(BRIDGE_USER))
}

impl Bridge {
    pub fn open(path: PathBuf) -> Self {
        let links = Self::load(&path);
        Bridge {
            path,
            links: Mutex::new(links),
            report: Mutex::new(()),
            wake: (Mutex::new(false), Condvar::new()),
            started: AtomicBool::new(false),
        }
    }

    // ---- хранилище ----
    fn load(path: &PathBuf) -> Map<String, Value> {
        let mut out = Map::new();
        let Ok(text) = std::fs::read_to_string(path) else {
            return out;
        };
        let Ok(data) = serde_json::from_str::<Value>(&crate::util::py_json_compat(&text, false))
        else {
            return out;
        };
        if let Some(rows) = data.get("links").and_then(Value::as_array) {
            for r in rows {
                if let Some(id) = r
                    .is_object()
                    .then(|| r.get("id"))
                    .flatten()
                    .and_then(Value::as_str)
                {
                    out.insert(id.to_string(), r.clone());
                }
            }
        }
        out
    }

    fn sorted(links: &Map<String, Value>) -> Vec<Value> {
        let mut rows: Vec<Value> = links.values().cloned().collect();
        rows.sort_by(|a, b| f(a, "created").total_cmp(&f(b, "created")));
        rows
    }

    fn save(&self, links: &mut Map<String, Value>) {
        let rows = Self::sorted(links);
        let closed: Vec<&Value> = rows.iter().filter(|r| !state_is(r, &OPEN)).collect();
        let cut = closed.len().saturating_sub(KEEP);
        for old in &closed[..cut] {
            links.shift_remove(s(old, "id"));
        }
        let text = bf_store::render(
            &json!({"v": 1, "links": Self::sorted(links)}),
            bf_store::Layout::Indent(1),
        );
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = bf_store::write_atomic(&self.path, text.as_bytes(), false) {
            eprintln!("[!] мост NeuroLaB: lab_bridge.json не записан: {e}");
        }
    }

    /// Занять задачу. -> новая связь | None (задача уже взята и связь не закрыта).
    pub fn reserve(
        &self,
        lab_id: &str,
        kind: &str,
        title: &str,
        who: &str,
        fields: &[(&str, Value)],
    ) -> Option<Value> {
        let mut links = lock(&self.links);
        if Self::open_in(&links, lab_id).is_some() {
            return None;
        }
        let mut rec = json!({"id": format!("L-{}", crate::util::token_hex(4)), "lab_id": lab_id, "lab_title": title,
            "kind": kind, "target": "", "target_title": "", "turn": "", "who": who, "state": "starting", "ok": false,
            "result": "", "error": "", "created": now(), "boot": boot(), "finished_at": 0, "reported_at": 0,
            "last_error": ""});
        for (k, v) in fields {
            rec[*k] = v.clone();
        }
        links.insert(s(&rec, "id").to_string(), rec.clone());
        self.save(&mut links);
        Some(rec)
    }

    pub fn update(&self, lid: &str, fields: Value) -> Option<Value> {
        let mut links = lock(&self.links);
        let rec = links.get_mut(lid)?;
        if let (Some(m), Value::Object(fl)) = (rec.as_object_mut(), fields) {
            for (k, v) in fl {
                m.insert(k, v);
            }
        }
        let out = rec.clone();
        self.save(&mut links);
        Some(out)
    }

    pub fn drop_link(&self, lid: &str) {
        let mut links = lock(&self.links);
        if links.shift_remove(lid).is_some() {
            self.save(&mut links);
        }
    }

    pub fn get(&self, lid: &str) -> Option<Value> {
        lock(&self.links).get(lid).cloned()
    }

    fn open_in(links: &Map<String, Value>, lab_id: &str) -> Option<Value> {
        links
            .values()
            .find(|r| s(r, "lab_id") == lab_id && state_is(r, &OPEN))
            .cloned()
    }

    pub fn open_for(&self, lab_id: &str) -> Option<Value> {
        Self::open_in(&lock(&self.links), lab_id)
    }

    pub fn latest(&self, lab_id: &str) -> Option<Value> {
        let links = lock(&self.links);
        let mut best: Option<&Value> = None;
        for r in links.values().filter(|r| s(r, "lab_id") == lab_id) {
            if best.is_none_or(|b| f(r, "created") > f(b, "created")) {
                best = Some(r);
            }
        }
        best.cloned()
    }

    pub fn public(rec: Option<&Value>) -> Value {
        let Some(rec) = rec else {
            return Value::Null;
        };
        let mut out = Map::new();
        for k in [
            "id",
            "lab_id",
            "lab_title",
            "kind",
            "target",
            "target_title",
            "node",
            "who",
            "state",
            "ok",
            "error",
            "created",
            "finished_at",
            "reported_at",
            "last_error",
        ] {
            out.insert(k.into(), rec.get(k).cloned().unwrap_or(Value::Null));
        }
        out.insert(
            "result".into(),
            json!(clip(&str_or_empty(rec.get("result")), 600)),
        );
        Value::Object(out)
    }

    pub fn recent(&self, limit: usize) -> Vec<Value> {
        let links = lock(&self.links);
        // sorted(..., reverse=True) у Python стабилен: равные по времени остаются в исходном порядке
        let mut v: Vec<(usize, &Value)> = links.values().enumerate().collect();
        v.sort_by(|a, b| {
            f(b.1, "created")
                .total_cmp(&f(a.1, "created"))
                .then(a.0.cmp(&b.0))
        });
        v.into_iter()
            .take(limit)
            .map(|(_, r)| Self::public(Some(r)))
            .collect()
    }

    // ---- итог хода ----
    /// Записать итог (один раз: второй итог той же связи не перезаписывает первый).
    pub fn finish(&self, lid: &str, ok: bool, result: &str, error: &str) -> bool {
        {
            let mut links = lock(&self.links);
            let Some(rec) = links.get_mut(lid) else {
                return false;
            };
            if !state_is(rec, &["starting", "running"]) {
                return false;
            }
            for (k, v) in [
                ("state", json!("finished")),
                ("ok", json!(ok)),
                ("result", json!(clip(result, 20000))),
                ("error", json!(clip(error, 500))),
                ("finished_at", json!(now())),
            ] {
                rec[k] = v;
            }
            self.save(&mut links);
        }
        self.wake_up();
        true
    }

    /// Хук агента кода (CODE_AGENT_HOOKS): агент кода закончил ход в сессии sid.
    pub fn on_code_done(&self, sid: &str, final_text: &str, cancelled: bool, failed: &str) {
        let rec = lock(&self.links)
            .values()
            .find(|r| {
                s(r, "kind") == "code"
                    && s(r, "target") == sid
                    && state_is(r, &["starting", "running"])
            })
            .cloned();
        let Some(rec) = rec else {
            return;
        };
        let lid = s(&rec, "id");
        if !failed.is_empty() {
            self.finish(
                lid,
                false,
                final_text,
                &format!("агент кода упал ({failed})"),
            );
        } else if cancelled {
            self.finish(lid, false, final_text, "ход агента остановил человек");
        } else if crate::security::py_strip(final_text).is_empty() {
            self.finish(
                lid,
                false,
                "",
                "агент кода закончил ход без итогового ответа (ошибка модели или лимит шагов)",
            );
        } else {
            self.finish(lid, true, crate::security::py_strip(final_text), "");
        }
    }

    fn check_studio(&self, app: &App, rec: &Value) -> Result<(), String> {
        let lid = s(rec, "id");
        if !truthy(rec.get("turn")) {
            // ход ещё не зарегистрирован — ждём следующего прохода
            if s(rec, "boot") != boot() {
                self.finish(lid, false, "", "хаб перезапустился до начала хода Студии");
            }
            return Ok(());
        }
        let svc = crate::studio::service(app).map_err(|e| e.msg)?;
        let target = s(rec, "target");
        if svc.running().contains_key(target) {
            return Ok(());
        }
        let owner = match rec.get("owner") {
            Some(v) if truthy(Some(v)) => py_str(v),
            _ => "super".into(),
        };
        let items = match svc.store.items(&owner, target, &json!(0), STUDIO_ITEMS) {
            Ok((items, _)) => items,
            Err(_) => {
                self.finish(lid, false, "", "чат Студии удалён до конца хода");
                return Ok(());
            }
        };
        let turn = rec.get("turn").cloned().unwrap_or(Value::Null);
        let mine: Vec<&Value> = items
            .iter()
            .filter(|i| i.get("turn").cloned().unwrap_or(Value::Null) == turn)
            .collect();
        let texts: Vec<&Value> = mine
            .iter()
            .copied()
            .filter(|i| {
                s(i, "kind") == "text"
                    && !crate::security::py_strip(&str_or_empty(i.get("text"))).is_empty()
                    && s(i, "status") != "hidden"
            })
            .collect();
        let errors: Vec<String> = mine
            .iter()
            .filter(|i| s(i, "kind") == "error")
            .map(|i| str_or_empty(i.get("text")))
            .collect();
        let mut names: Vec<Value> = vec![];
        for i in &texts {
            let n = i.get("author_name").cloned().unwrap_or(Value::Null);
            if !names.contains(&n) {
                names.push(n);
            }
        }
        let parts: Vec<String> = texts
            .iter()
            .map(|i| {
                let mut text = crate::security::py_strip(&py_str(&i["text"])).to_string();
                if s(i, "status") == "interrupted" {
                    text += "\n[ответ оборван]";
                }
                match i.get("author_name") {
                    Some(a) if names.len() > 1 && truthy(Some(a)) => {
                        format!("{}:\n{text}", py_str(a))
                    }
                    _ => text,
                }
            })
            .collect();
        let errs = clip(&errors.join("; "), 500);
        if !parts.is_empty() {
            self.finish(lid, true, &parts.join("\n\n"), &errs);
        } else {
            let why = if errs.is_empty() {
                "ход Студии закончился без ответа модели".to_string()
            } else {
                errs
            };
            self.finish(lid, false, "", &why);
        }
        Ok(())
    }

    fn check_running(&self, app: &App, rec: &Value) -> Result<(), String> {
        if s(rec, "kind") == "code" {
            // итог приходит хуком сразу после хода; ход в памяти процесса перезапуск хаба не переживает
            if s(rec, "boot") != boot() {
                self.finish(
                    s(rec, "id"),
                    false,
                    "",
                    "хаб перезапустился во время работы агента кода — итога нет",
                );
            } else if truthy(rec.get("target"))
                && crate::code_mgr::manager(app)
                    .get(s(rec, "target"))
                    .is_none()
            {
                self.finish(s(rec, "id"), false, "", "сессию кода удалили до конца хода");
            }
            Ok(())
        } else {
            self.check_studio(app, rec)
        }
    }

    // ---- отправка на доску ----
    pub fn comment_text(rec: &Value) -> String {
        let id = str_or_empty(rec.get("id"));
        let mark = format!("[мост {id}]");
        let kind = str_or_empty(rec.get("kind"));
        let target = match (rec.get("target_title"), rec.get("target")) {
            (Some(t), _) if truthy(Some(t)) => py_str(t),
            (_, Some(t)) if truthy(Some(t)) => py_str(t),
            _ => String::new(),
        };
        let place = format!(
            "{} «{target}»",
            kind_name(&kind).map(String::from).unwrap_or(kind.clone())
        );
        let who = match rec.get("who") {
            Some(w) if truthy(Some(w)) => py_str(w),
            _ => "супер-админ".into(),
        };
        if truthy(rec.get("ok")) {
            let mut result = str_or_empty(rec.get("result"));
            if result.chars().count() > RESULT_MAX {
                result = clip(&result, RESULT_MAX) + "\n…(обрезано; целиком — в хабе)";
            }
            return format!("Итог из хаба BlackFox {mark}: {place}, запустил {who}.\n\n{result}");
        }
        let err = match rec.get("error") {
            Some(e) if truthy(Some(e)) => py_str(e),
            _ => "причина неизвестна".into(),
        };
        format!(
            "Исполнение в хабе BlackFox не дало итога {mark}: {err}. Где шла работа: {place}, запустил {who}. \
             Статус задачи не менялся — её можно взять снова."
        )
    }

    fn report(&self, lab: &Lab<'_>, rec: &Value) {
        let lid = s(rec, "id");
        let mark = format!("[мост {lid}]");
        let lab_id = str_or_empty(rec.get("lab_id"));
        let lost = || json!({"state": "lost", "last_error": "задачу удалили с доски NeuroLaB"});
        let go = || -> Result<(), SkyError> {
            let (st, task) = lab.request("GET", &format!("/api/tasks/{lab_id}"), None)?;
            if st == 404 {
                self.update(lid, lost());
                return Ok(());
            }
            if st != 200 {
                self.update(
                    lid,
                    json!({"last_error": format!("площадка ответила {st}")}),
                );
                return Ok(());
            }
            if str_or_empty(task.get("notes")).contains(&mark) {
                // комментарий уже на доске (хаб упал между отправкой и записью)
                self.update(
                    lid,
                    json!({"state": "reported", "reported_at": now(), "last_error": ""}),
                );
                return Ok(());
            }
            let mut body = json!({"comment": Self::comment_text(rec)});
            let tst = task.get("status").and_then(Value::as_str);
            if truthy(rec.get("ok")) && !matches!(tst, Some("review" | "done" | "closed")) {
                body["status"] = json!("review");
            }
            let (st, resp) = lab.request("PUT", &format!("/api/tasks/{lab_id}"), Some(&body))?;
            if st == 200 {
                self.update(
                    lid,
                    json!({"state": "reported", "reported_at": now(), "last_error": ""}),
                );
            } else if st == 404 {
                self.update(lid, lost());
            } else {
                let t = format!(
                    "площадка ответила {st}: {}",
                    str_or_empty(resp.get("error"))
                );
                self.update(lid, json!({"last_error": t.trim_matches([' ', ':'])}));
            }
            Ok(())
        };
        if let Err(e) = go() {
            self.update(lid, json!({"last_error": clip(&e.msg, 300)}));
        }
    }

    /// Один проход: закончившиеся ходы → итог, готовые итоги → доска. Безопасен при повторе.
    pub fn tick(&self, app: &App, lab: &Lab<'_>) {
        let _g = lock(&self.report);
        let rows: Vec<Value> = lock(&self.links)
            .values()
            .filter(|r| state_is(r, &["starting", "running"]))
            .cloned()
            .collect();
        for rec in rows {
            if s(&rec, "state") == "starting" {
                if s(&rec, "boot") != boot() {
                    // хаб упал, пока создавал сессию или чат: хода не было
                    self.update(
                        s(&rec, "id"),
                        json!({"state": "failed", "error": "хаб перезапустился до начала работы"}),
                    );
                }
                continue;
            }
            if let Err(e) = self.check_running(app, &rec) {
                eprintln!(
                    "[!] мост NeuroLaB, проверка {}: {}",
                    s(&rec, "id"),
                    clip(&e, 120)
                );
            }
        }
        let rows: Vec<Value> = lock(&self.links)
            .values()
            .filter(|r| state_is(r, &["finished"]))
            .cloned()
            .collect();
        for rec in rows {
            self.report(lab, &rec);
        }
    }

    pub fn wake_up(&self) {
        *lock(&self.wake.0) = true;
        self.wake.1.notify_all();
    }

    /// Фоновый поток: раз в 5 с (или по пробуждению) — проход tick, пока есть незакрытые связи.
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("lab-bridge".into())
            .spawn(move || loop {
                {
                    let g = lock(&me.wake.0);
                    let (mut g, _) = me
                        .wake
                        .1
                        .wait_timeout_while(g, Duration::from_secs_f64(POLL_S), |w| !*w)
                        .unwrap_or_else(|e| e.into_inner());
                    *g = false;
                }
                let any_open = lock(&me.links).values().any(|r| state_is(r, &OPEN));
                if !any_open {
                    continue;
                }
                if let Some(app) = crate::app::global() {
                    let lab = lab(&app);
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        me.tick(&app, &lab)
                    }));
                    if r.is_err() {
                        eprintln!("[!] мост NeuroLaB: сбой прохода");
                    }
                }
            });
        if spawned.is_err() {
            self.started.store(false, Ordering::SeqCst);
        }
    }
}

/// CODE_AGENT_HOOKS: агент кода закончил ход в сессии `sid` (мост узнаёт итог хода).
pub fn on_code_done(app: &App, sid: &str, final_text: &str, cancelled: bool, failed: &str) {
    bridge(app).on_code_done(sid, final_text, cancelled, failed);
}

/// Текст задания = заголовок + описание задачи NeuroLaB (её заметки) и просьба об итоге.
pub fn lab_prompt(task: &Value) -> String {
    let head = format!(
        "Задача NeuroLaB {}: {}",
        task.get("id").map(py_str).unwrap_or_else(|| "None".into()),
        crate::security::py_strip(&str_or_empty(task.get("title")))
    );
    let mut notes = crate::security::py_strip(&str_or_empty(task.get("notes"))).to_string();
    let tail = "\n\nКогда закончишь, напиши короткий итог: что сделано, какие файлы изменены, что проверить. Итог уйдёт комментарием в задачу.";
    let room = PROMPT_MAX as i64 - head.chars().count() as i64 - tail.chars().count() as i64 - 2;
    if notes.chars().count() as i64 > room {
        notes = clip(&notes, (room - 20).max(0) as usize) + "\n…(обрезано)";
    }
    format!(
        "{head}{}{tail}",
        if notes.is_empty() {
            String::new()
        } else {
            format!("\n\n{notes}")
        }
    )
}

fn task_row(task: &Value, b: &Bridge) -> Value {
    let id = str_or_empty(task.get("id"));
    let link = b.open_for(&id).or_else(|| b.latest(&id));
    let g = |k: &str| task.get(k).cloned().unwrap_or(Value::Null);
    json!({"id": g("id"), "title": clip(&str_or_empty(task.get("title")), 300), "status": g("status"),
        "branch_id": g("branch_id"), "assignee": g("assignee"), "critic": g("critic"), "priority": g("priority"),
        "updated_at": g("updated_at"), "notes": clip(&str_or_empty(task.get("notes")), 400),
        "link": Bridge::public(link.as_ref())})
}

/// `urllib.parse.quote_plus` для значений строки запроса.
fn quote_plus(t: &str) -> String {
    let mut out = String::new();
    for b in t.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

enum Fail {
    Value(String),
    Sky(SkyError),
}

impl From<SkyError> for Fail {
    fn from(e: SkyError) -> Self {
        Fail::Sky(e)
    }
}

fn lab_list(app: &App, b: &Bridge, lab: &Lab<'_>, body: &Value) -> Result<Value, Fail> {
    let branch = str_or_empty(body.get("branch_id"));
    let status = str_or_empty(body.get("status"));
    if !branch.is_empty() && !task_re().is_match(&branch) {
        return Err(Fail::Value("ветка: латиница, цифры, _ . -".into()));
    }
    if !status.is_empty() && !TASK_STATUSES.contains(&status.as_str()) {
        return Err(Fail::Value(format!("статус: {}", TASK_STATUSES.join(", "))));
    }
    let query: Vec<String> = [("branch_id", &branch), ("status", &status)]
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={}", quote_plus(v)))
        .collect();
    let target = if query.is_empty() {
        "/api/tasks".to_string()
    } else {
        format!("/api/tasks?{}", query.join("&"))
    };
    let (st, tasks) = lab.request("GET", &target, None)?;
    if st != 200 || !tasks.is_array() {
        let e = if tasks.is_object() {
            str_or_empty(tasks.get("error"))
        } else {
            String::new()
        };
        return Err(Fail::Sky(SkyError::new(format!(
            "площадка ответила {st}: {}",
            if e.is_empty() {
                "не список задач".into()
            } else {
                e
            }
        ))));
    }
    let (st, branches) = lab.request("GET", "/api/branches", None)?;
    let branches: Vec<Value> = match branches {
        Value::Array(l) if st == 200 => l
            .iter()
            .filter(|x| x.is_object())
            .map(|x| {
                let title = ["title", "name", "id"]
                    .iter()
                    .find_map(|k| x.get(*k).filter(|v| truthy(Some(v))).cloned())
                    .unwrap_or_else(|| x.get("id").cloned().unwrap_or(Value::Null));
                json!({"id": x.get("id").cloned().unwrap_or(Value::Null), "title": title})
            })
            .collect(),
        _ => vec![],
    };
    let mut tasks: Vec<(usize, Value)> = tasks
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .collect();
    let key = |t: &Value| match t.get("updated_at") {
        Some(v) if truthy(Some(v)) => py_str(v),
        _ => String::new(),
    };
    tasks.sort_by(|a, b| key(&b.1).cmp(&key(&a.1)).then(a.0.cmp(&b.0)));
    tasks.truncate(300);
    let mgr = crate::code_mgr::manager(app);
    let projects: Vec<Value> = crate::studio::service(app)
        .ok()
        .and_then(|svc| svc.store.projects("super").ok())
        .map(|ps| {
            ps.iter()
                .map(|p| {
                    let name = match p.get("name") {
                        Some(n) if truthy(Some(n)) => n.clone(),
                        _ => p["id"].clone(),
                    };
                    json!({"id": p["id"], "name": name})
                })
                .collect()
        })
        .unwrap_or_default();
    let workspaces: Vec<Value> = mgr
        .workspaces()
        .iter()
        .map(|w| {
            let name = match w.get("name") {
                Some(n) if truthy(Some(n)) => n.clone(),
                _ => w.get("path").cloned().unwrap_or(Value::Null),
            };
            json!({"id": w["id"], "name": name})
        })
        .collect();
    let nodes: Vec<Value> = app
        .cfg()
        .nodes
        .iter()
        .filter(|(_, n)| n.get("enabled").is_none_or(|v| truthy(Some(v))))
        .map(|(k, n)| json!({"key": k, "name": n.get("name").cloned().unwrap_or(json!(k))}))
        .collect();
    Ok(
        json!({"tasks": tasks.iter().filter(|t| t.1.is_object()).map(|t| task_row(&t.1, b)).collect::<Vec<_>>(),
        "branches": branches, "workspaces": workspaces, "nodes": nodes, "projects": projects,
        "statuses": TASK_STATUSES, "links": b.recent(20)}),
    )
}

fn resp_json(r: &Resp) -> Value {
    serde_json::from_slice(&r.body).unwrap_or_else(|_| json!({}))
}

fn with_key(mut v: Value, k: &str, x: &str) -> Value {
    if let Some(m) = v.as_object_mut() {
        m.insert(k.into(), json!(x));
    }
    v
}

fn lab_take(c: &mut Ctx<'_>, b: &Arc<Bridge>, lab: &Lab<'_>, body: &Value) -> Result<Resp, Fail> {
    let lab_id = str_or_empty(body.get("lab_id"));
    let kind = str_or_empty(body.get("kind"));
    let r = |code: u16, v: Value| Ok(Resp::json(code, &v));
    if !task_re().is_match(&lab_id) {
        return r(400, json!({"error": "lab_id: номер задачи NeuroLaB"}));
    }
    let Some(kname) = kind_name(&kind) else {
        return r(400, json!({"error": "kind: code | studio"}));
    };
    if kind == "code" && !(truthy(body.get("ws_id")) && truthy(body.get("node_key"))) {
        return r(
            400,
            json!({"error": "Для сессии кода выберите рабочую папку и узел"}),
        );
    }
    let (st, task) = lab.request("GET", &format!("/api/tasks/{lab_id}"), None)?;
    if st == 404 {
        return r(
            404,
            json!({"error": format!("Задачи {lab_id} нет на доске NeuroLaB")}),
        );
    }
    if st != 200 {
        return r(
            502,
            json!({"error": format!("Площадка ответила {st}: {}", str_or_empty(task.get("error")))}),
        );
    }
    if let Some(done @ ("done" | "closed")) = task.get("status").and_then(Value::as_str) {
        return r(
            409,
            json!({"error": format!("Задача уже закрыта на доске ({done})")}),
        );
    }
    let ip = c.ip().to_string();
    let who = {
        let w = c.app.request_identity(c.req, Some(&c.client)).1;
        if w.is_empty() {
            ip.clone()
        } else {
            w
        }
    };
    let title = match task.get("title") {
        Some(t) if truthy(Some(t)) => py_str(t),
        _ => lab_id.clone(),
    };
    let title = crate::security::py_strip(&title).to_string();
    let fields = [
        ("node", json!(str_or_empty(body.get("node_key")))),
        ("owner", json!("super")),
    ];
    let Some(rec) = b.reserve(&lab_id, &kind, &clip(&title, 300), &who, &fields) else {
        let link = b.open_for(&lab_id).unwrap_or(json!({}));
        let target = ["target_title", "target"]
            .iter()
            .find_map(|k| link.get(*k).filter(|v| truthy(Some(v))).map(py_str))
            .unwrap_or_else(|| "создаётся".into());
        return r(
            409,
            json!({"error": format!("Задача уже взята: {} «{target}»", kind_name(s(&link, "kind")).unwrap_or("")),
                "link": Bridge::public(Some(&link))}),
        );
    };
    let lid = s(&rec, "id").to_string();
    let prompt = lab_prompt(&task);
    let name = clip(&format!("NeuroLaB {lab_id}: {title}"), 120);
    if kind == "code" {
        let rr = crate::code::r_code(
            c,
            &json!({"action": "session_create", "ws_id": py_str(&body["ws_id"]), "title": name}),
        );
        if rr.status != 200 {
            b.drop_link(&lid);
            return Ok(rr);
        }
        let sid = str_or_empty(resp_json(&rr).pointer("/session/id"));
        b.update(
            &lid,
            json!({"target": sid, "target_title": name, "state": "running"}),
        );
        if let Some(sess) = crate::code_mgr::manager(c.app).get(&sid) {
            // ссылка на задачу доски — в журнале самой сессии
            sess.emit(
                &sess.new_id(),
                json!({"kind": "status", "text": format!(
                    "Задача NeuroLaB {lab_id} «{}» (мост {lid}): итог уйдёт комментарием на доску, задача перейдёт в review",
                    clip(&title, 200))}),
            );
        }
        let rr = crate::code::r_code(
            c,
            &json!({"action": "agent", "id": sid, "node_key": py_str(&body["node_key"]), "prompt": prompt}),
        );
        if rr.status != 200 {
            b.drop_link(&lid);
            return r(rr.status, with_key(resp_json(&rr), "session_id", &sid));
        }
    } else {
        let mut cbody = json!({"action": "chat_create", "title": name});
        if truthy(body.get("project_id")) {
            cbody["project_id"] = json!(py_str(&body["project_id"]));
        }
        let rr = crate::studio::r_studio(c, &cbody);
        if rr.status != 200 {
            b.drop_link(&lid);
            return Ok(rr);
        }
        let cid = str_or_empty(resp_json(&rr).pointer("/chat/id"));
        b.update(
            &lid,
            json!({"target": cid, "target_title": name, "state": "running"}),
        );
        let mut sbody = json!({"action": "send", "chat_id": cid, "text": prompt});
        if truthy(body.get("mode")) {
            sbody["mode"] = json!(py_str(&body["mode"]));
        }
        let rr = crate::studio::r_studio(c, &sbody);
        if rr.status != 200 {
            b.drop_link(&lid);
            return r(rr.status, with_key(resp_json(&rr), "chat_id", &cid));
        }
        b.update(
            &lid,
            json!({"turn": str_or_empty(resp_json(&rr).get("turn"))}),
        );
    }
    lab.comment(
        &lab_id,
        &format!(
            "Взята в хаб BlackFox (мост {lid}): {kname} «{name}», запустил {who}. Итог придёт комментарием, задача перейдёт в review."
        ),
        None,
    );
    let target = b
        .get(&lid)
        .map(|x| str_or_empty(x.get("target")))
        .unwrap_or_default();
    let role = c.app.client_role(c.req).unwrap_or_default();
    c.app.audit(
        "lab_task_take",
        &ip,
        &format!("{lab_id} → {kind} {target}"),
        &role,
    );
    b.start();
    b.wake_up();
    r(200, json!({"link": Bridge::public(b.get(&lid).as_ref())}))
}

/// POST /api/lab/tasks: list — доска с фильтром, take — отдать задачу сессии кода или чату Студии, status — состояние
/// связей. Только супер-админ; take — ещё и с повторным паролем (внутри r_code/r_studio — свои проверки).
pub fn r_lab_tasks(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let act = match body.get("action") {
        Some(v) if truthy(Some(v)) => py_str(v),
        _ => "list".into(),
    };
    if !matches!(act.as_str(), "list" | "take" | "status") {
        return Resp::json(400, &json!({"error": "action: list | take | status"}));
    }
    if let Some(denied) =
        c.app
            .require_super(c.req, act == "take", &format!("Задачи NeuroLaB: {act}"))
    {
        return denied;
    }
    let app = c.app;
    let b = bridge(app);
    let lab = lab(app);
    let out = match act.as_str() {
        "list" => lab_list(app, &b, &lab, body).map(|v| Resp::json(200, &v)),
        "status" => {
            b.start();
            b.wake_up();
            Ok(Resp::json(200, &json!({"links": b.recent(50)})))
        }
        _ => lab_take(c, &b, &lab, body),
    };
    match out {
        Ok(r) => r,
        Err(Fail::Value(e)) => Resp::json(400, &json!({"error": e})),
        Err(Fail::Sky(e)) => Resp::json(502, &json!({"error": e.msg})),
    }
}

pub fn post_handler(path: &str) -> Option<crate::api::Handler> {
    (path == PATH).then_some(r_lab_tasks as crate::api::Handler)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn storage_round_trip_and_format() {
        let d = tmp();
        let p = d.path().join("lab_bridge.json");
        let b = Bridge::open(p.clone());
        let rec = b
            .reserve(
                "B101",
                "code",
                "Починить",
                "owner",
                &[("node", json!("n1")), ("owner", json!("super"))],
            )
            .unwrap();
        let lid = s(&rec, "id").to_string();
        assert!(lid.starts_with("L-") && lid.len() == 10);
        assert!(
            b.reserve("B101", "studio", "x", "y", &[]).is_none(),
            "задача уже взята"
        );
        b.update(&lid, json!({"target": "sid1", "state": "running"}));
        b.on_code_done("sid1", "  Готово.  ", false, "");
        let again = Bridge::open(p.clone());
        let r = again.get(&lid).unwrap();
        assert_eq!(r["state"], "finished");
        assert_eq!(r["ok"], true);
        assert_eq!(r["result"], "Готово.");
        assert_eq!(r["node"], "n1");
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(
            text.starts_with("{\n \"v\": 1,\n \"links\": [\n  {\n   \"id\": \"L-"),
            "{text}"
        );
        assert!(
            text.contains("\"lab_title\": \"Починить\""),
            "ensure_ascii=False"
        );
        let keys: Vec<&String> = r.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "id",
                "lab_id",
                "lab_title",
                "kind",
                "target",
                "target_title",
                "turn",
                "who",
                "state",
                "ok",
                "result",
                "error",
                "created",
                "boot",
                "finished_at",
                "reported_at",
                "last_error",
                "node",
                "owner"
            ]
        );
        // второй итог не перезаписывает первый
        assert!(!again.finish(&lid, false, "", "x"));
        let p2 = Bridge::public(again.get(&lid).as_ref());
        assert_eq!(p2["result"], "Готово.");
        assert!(p2.get("boot").is_none() && p2.get("node").is_some());
        assert_eq!(again.recent(5)[0]["id"], json!(lid));
        again.update(&lid, json!({"state": "reported"}));
        assert!(again.open_for("B101").is_none());
        assert_eq!(again.latest("B101").unwrap()["id"], json!(lid));
        again.drop_link(&lid);
        assert!(Bridge::open(p).get(&lid).is_none());
        // битый файл — пустой мост
        let bad = d.path().join("bad.json");
        std::fs::write(&bad, "{не json").unwrap();
        assert!(Bridge::open(bad).recent(5).is_empty());
    }

    #[test]
    fn code_hook_outcomes() {
        let d = tmp();
        let b = Bridge::open(d.path().join("lab_bridge.json"));
        let cases = [
            ("s1", "x", false, "panic", "агент кода упал (panic)"),
            ("s2", "x", true, "", "ход агента остановил человек"),
            (
                "s3",
                "  ",
                false,
                "",
                "агент кода закончил ход без итогового ответа (ошибка модели или лимит шагов)",
            ),
        ];
        for (i, (sid, fin, cancel, failed, why)) in cases.iter().enumerate() {
            let rec = b.reserve(&format!("B{i}"), "code", "t", "w", &[]).unwrap();
            b.update(s(&rec, "id"), json!({"target": sid, "state": "running"}));
            b.on_code_done(sid, fin, *cancel, failed);
            let r = b.get(s(&rec, "id")).unwrap();
            assert_eq!(
                (r["state"].as_str(), r["ok"].as_bool(), r["error"].as_str()),
                (Some("finished"), Some(false), Some(*why))
            );
        }
    }

    #[test]
    fn comment_text_like_python() {
        let rec = json!({"id": "L-1", "kind": "code", "target": "sid", "target_title": "NeuroLaB B1: T", "who": "owner",
            "ok": true, "result": "Готово"});
        assert_eq!(
            Bridge::comment_text(&rec),
            "Итог из хаба BlackFox [мост L-1]: сессия кода «NeuroLaB B1: T», запустил owner.\n\nГотово"
        );
        let long = json!({"id": "L-2", "kind": "studio", "target": "c1", "ok": true, "result": "я".repeat(4000)});
        let t = Bridge::comment_text(&long);
        assert!(t.starts_with(
            "Итог из хаба BlackFox [мост L-2]: чат Студии «c1», запустил супер-админ.\n\n"
        ));
        assert!(t.ends_with("я\n…(обрезано; целиком — в хабе)"));
        assert_eq!(t.matches('я').count(), RESULT_MAX);
        let bad = json!({"id": "L-3", "kind": "x", "ok": false, "error": ""});
        assert_eq!(
            Bridge::comment_text(&bad),
            "Исполнение в хабе BlackFox не дало итога [мост L-3]: причина неизвестна. Где шла работа: x «», запустил \
             супер-админ. Статус задачи не менялся — её можно взять снова."
        );
    }

    #[test]
    fn report_once_on_fake_board() {
        const KEY: &str = "kkkkkkkkkkkkkkkk0123456789abcdef";
        let (url, log, tasks) = crate::lab::tests::fake_board(KEY);
        tasks.lock().unwrap().insert(
            "B101".into(),
            json!({"id": "B101", "title": "Починить", "notes": "описание", "status": "in_progress"}),
        );
        let lab = Lab::new(move || Some((url.clone(), KEY.into())), Some(BRIDGE_USER));
        let d = tmp();
        let p = d.path().join("lab_bridge.json");
        let b = Bridge::open(p.clone());
        let rec = b.reserve("B101", "code", "Починить", "owner", &[]).unwrap();
        let lid = s(&rec, "id").to_string();
        b.update(
            &lid,
            json!({"target": "sid", "target_title": "NeuroLaB B101: Починить", "state": "running"}),
        );
        assert!(b.finish(&lid, true, "Готово", ""));
        b.report(&lab, &b.get(&lid).unwrap());
        let t = tasks.lock().unwrap()["B101"].clone();
        assert_eq!(t["status"], "review");
        assert!(s(&t, "notes").contains(&format!("[мост {lid}]")));
        assert_eq!(b.get(&lid).unwrap()["state"], "reported");
        // хаб упал между отправкой и записью: метка на доске уже есть — второй раз не шлём
        b.update(&lid, json!({"state": "finished"}));
        let again = Bridge::open(p);
        again.report(&lab, &again.get(&lid).unwrap());
        assert_eq!(again.get(&lid).unwrap()["state"], "reported");
        let puts = log
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _, u, _)| m == "PUT" && u == "lab-bridge")
            .count();
        assert_eq!(puts, 1);
        // задачу удалили с доски
        let r2 = again.reserve("B999", "studio", "x", "w", &[]).unwrap();
        again.update(s(&r2, "id"), json!({"state": "running"}));
        again.finish(s(&r2, "id"), false, "", "сбой");
        again.report(&lab, &again.get(s(&r2, "id")).unwrap());
        let r2 = again.get(s(&r2, "id")).unwrap();
        assert_eq!(
            (r2["state"].as_str(), r2["last_error"].as_str()),
            (Some("lost"), Some("задачу удалили с доски NeuroLaB"))
        );
    }

    #[test]
    fn prompt_and_ids() {
        let p = lab_prompt(&json!({"id": "B1", "title": " T ", "notes": " описание "}));
        assert!(p.starts_with("Задача NeuroLaB B1: T\n\nописание\n\nКогда закончишь"));
        let p = lab_prompt(&json!({"id": "B1", "title": "T", "notes": "x".repeat(30000)}));
        assert!(p.chars().count() <= PROMPT_MAX && p.contains("\n…(обрезано)"));
        assert!(task_re().is_match("B101") && task_re().is_match("branch-blackfox"));
        assert!(
            !task_re().is_match("../x") && !task_re().is_match("1x") && !task_re().is_match("")
        );
        assert_eq!(quote_plus("a b/ж"), "a+b%2F%D0%B6");
        assert!(post_handler(PATH).is_some());
    }
}
