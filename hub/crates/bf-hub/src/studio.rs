//! Студия разработки и клиент /app (hub_parts/24_studio.py, studio_core.py, studio_queue.py, studio_runtime.py).
//!
//! `/api/studio` — админ и выше; `/api/app` — все роли: роль user получает узкий набор действий в своей области
//! `client:<id>`. Права решает [`Studio::required`], проверяет их маршрут до вызова действия (require_super).
//! Хранилище — bf-db (`data/studio/studio.redb`), прежний `studio.sqlite3` переносится при первом открытии.

pub mod access;
pub mod actions;
pub mod bridge;
pub mod cli;
pub mod compact;
pub mod computer;
pub mod connectors;
pub mod evidence;
pub mod extensions;
mod halt;
pub mod managed;
pub mod managed_fs;
pub mod managed_host;
pub mod orchestra;
pub mod own;
pub mod queue;
pub mod registry;
pub mod registry_import;
pub mod scope;
pub mod store;
pub mod team;
pub mod templates;
pub mod tools;
pub mod tooltext;
pub mod turn;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde_json::{json, Map, Value};

use crate::api::{Ctx, Handler};
use crate::app::{is_admin_role, is_super_admin_role, App};
use crate::http::Resp;
use crate::util::{str_or_empty, token_hash};

// ---- ошибки -------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SErr {
    pub msg: String,
    pub status: u16,
}

impl SErr {
    pub fn new(msg: &str, status: u16) -> SErr {
        SErr {
            msg: msg.to_string(),
            status,
        }
    }

    pub fn bad(msg: &str) -> SErr {
        SErr::new(msg, 400)
    }

    pub fn storage(detail: &str) -> SErr {
        eprintln!("[!] studio storage: {detail}");
        SErr::new("Хранилище Студии недоступно", 503)
    }
}

pub type SResult<T> = Result<T, SErr>;

// ---- общие помощники ----------------------------------------------------------------------------------------------

/// Python str.casefold() для сравнения без регистра (кириллица тоже).
pub fn casefold(s: &str) -> String {
    s.to_lowercase().replace('ß', "ss")
}

/// tool_text.clean_text: управляющие символы, кроме перевода строки и табуляции, убираются.
pub fn clean_text(s: &str) -> String {
    s.chars()
        .filter(|c| !((*c as u32) < 32 && !matches!(c, '\n' | '\t' | '\r')) && *c != '\u{7f}')
        .collect()
}

/// `text_field(value, name, limit, empty)`.
pub fn text_field(value: &Value, name: &str, limit: usize, empty: bool) -> SResult<String> {
    let v = match value {
        Value::Null => "",
        Value::String(x) => x.as_str(),
        _ => return Err(SErr::bad(&format!("{name}: строка до {limit} символов"))),
    };
    if v.chars().count() > limit || (v.trim().is_empty() && !empty) {
        return Err(SErr::bad(&format!("{name}: строка до {limit} символов")));
    }
    Ok(clean_text(v.trim()))
}

/// `clip(value, limit)` Студии: хвост помечается «…[обрезано]».
pub fn clip(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        value.to_string()
    } else {
        format!(
            "{}\n…[обрезано]",
            value.chars().take(limit).collect::<String>()
        )
    }
}

pub fn sv(v: &Value, k: &str) -> String {
    store::s(v, k)
}

pub fn is_super(role: &str) -> bool {
    is_super_admin_role(Some(role))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- контекст запроса ---------------------------------------------------------------------------------------------

/// Контекст действия: поля Python-словаря ctx и отзываемое удостоверение сессии (только в памяти процесса).
#[derive(Clone, Default)]
pub struct SCtx {
    pub v: Value,
    token: String,
    initial_uid: String,
    guarded: bool,
}

impl SCtx {
    pub fn new(v: Value) -> SCtx {
        SCtx {
            v,
            ..Default::default()
        }
    }

    pub fn owner(&self) -> String {
        sv(&self.v, "owner")
    }

    pub fn role(&self) -> String {
        sv(&self.v, "role")
    }

    pub fn need(&self) -> String {
        let n = sv(&self.v, "need");
        if n.is_empty() {
            "admin".into()
        } else {
            n
        }
    }

    pub fn get(&self, k: &str) -> String {
        sv(&self.v, k)
    }

    pub fn flag(&self, k: &str) -> bool {
        crate::util::truthy(self.v.get(k))
    }

    pub fn with(&self, k: &str, v: Value) -> SCtx {
        let mut c = self.clone();
        c.v[k] = v;
        c
    }

    pub fn has_guard(&self) -> bool {
        self.guarded
    }

    /// `queue_guard(need)`: сессия инициатора ещё действует и даёт нужные права.
    pub fn guard(&self, app: &App, need: &str) -> bool {
        if !self.guarded {
            return true;
        }
        let role = self.role();
        if self.token.is_empty() {
            return !crate::util::truthy(app.sec_settings().get("enabled"))
                && (need == "admin" || is_super(&role));
        }
        let mut sec = app.sec();
        let Some(session) = sec.session(&self.token, false) else {
            return false;
        };
        if sv(&session, "role") != role || sv(&session, "user_id") != self.initial_uid {
            return false;
        }
        let uid = sv(&session, "user_id");
        if !uid.is_empty() {
            let Some(user) = sec.user_get(&uid) else {
                return false;
            };
            if crate::util::truthy(user.get("disabled"))
                || crate::util::truthy(user.get("pending"))
                || sv(&user, "role") != role
            {
                return false;
            }
        }
        need == "admin"
            || is_super(&role)
                && (need != "stepup" || role == "dev_admin" || sec.stepup_ok(&self.token))
    }
}

/// `account_actor(h)`: учётная запись сессии запроса.
pub fn account_actor(app: &App, c: &Ctx<'_>) -> Value {
    let Some(sess) = app.request_session(c.req, false) else {
        return Value::Null;
    };
    let uid = sv(&sess, "user_id");
    let role = sv(&sess, "role");
    let ip = c.ip().trim_start_matches("::ffff:").to_string();
    let rec = if uid.is_empty() {
        None
    } else {
        app.sec().user_get(&uid)
    };
    let principal = if uid.is_empty() {
        let cid = sv(&sess, "client_id");
        format!(
            "legacy:{role}:{}",
            &token_hash(if cid.is_empty() { &ip } else { &cid })[..12]
        )
    } else {
        uid
    };
    let mut device = sv(&sess, "device_id");
    if device.is_empty() {
        let sip = sv(&sess, "ip");
        device = crate::api::device_id(
            &principal,
            if sip.is_empty() { &ip } else { &sip },
            "",
            &sv(&sess, "ua"),
        );
    }
    let name = sv(&sess, "name");
    let phone = rec.as_ref().is_some_and(|r| sv(r, "phone_ip") == ip);
    json!({"account": principal, "alias": if name.is_empty() { role.clone() } else { name }, "role": role,
        "device": device, "ip": ip, "phone": phone})
}

/// `_studio_ctx`: удостоверение для проверок очереди и признак личных черновиков именованной учётной записи.
fn studio_ctx(app: &App, c: &Ctx<'_>, mut v: Value) -> SCtx {
    let (token, _) = App::session_token(c.req);
    let initial_uid = if token.is_empty() {
        String::new()
    } else {
        app.sec()
            .session(&token, false)
            .map(|s| sv(&s, "user_id"))
            .unwrap_or_default()
    };
    let role = sv(&v, "role");
    if !token.is_empty() && role == "dev_admin" {
        v["managed_actor"] = json!(if initial_uid.is_empty() {
            use sha2::Digest;
            let mut h = sha2::Sha256::new();
            h.update(b"BlackFox managed legacy session v1\0");
            h.update(token.as_bytes());
            format!("session:{}", hex::encode(h.finalize()))
        } else {
            initial_uid.clone()
        });
    }
    if !initial_uid.is_empty() && sv(&v, "owner").starts_with("client:") {
        let account = app.sec().user_get(&initial_uid).unwrap_or(json!({}));
        let owner_cid = sv(&account, "owner_cid");
        v["queue_private_drafts"] = json!(
            account.get("pending") == Some(&json!(false))
                && !crate::util::truthy(account.get("disabled"))
                && sv(&account, "role") == role
                && !owner_cid.is_empty()
                && sv(&v, "client_id") == owner_cid
                && sv(&v, "owner") == format!("client:{owner_cid}")
        );
    }
    v["queue_sky_boundary"] = json!(true);
    SCtx {
        v,
        token,
        initial_uid,
        guarded: true,
    }
}

// ---- сервис -------------------------------------------------------------------------------------------------------

pub struct Studio {
    pub root: PathBuf,
    pub store: Arc<store::Store>,
    pub queue: queue::TurnQueue,
    /// self.lock Python: регистрация хода, удаление и перенос чата не пересекаются
    pub lock: Mutex<()>,
    pub running: Mutex<HashMap<String, Arc<turn::Turn>>>,
    pub busy_paths: Mutex<HashSet<String>>,
    pub last: Mutex<HashMap<String, Value>>,
    pub screens: Mutex<HashMap<String, Value>>,
    pub queue_ctx: Mutex<HashMap<String, SCtx>>,
    pub own: own::OwnModels,
    pub registry: registry::Registry,
    /// Командная работа (studio_team.Workflows): `assignments.redb`
    pub team: team::Workflows,
    /// Почтовый ящик связи с Claude Code (`parallel.sqlite3`)
    pub bridge: bridge::Bridge,
}

static SERVICE: OnceLock<Mutex<Option<Arc<Studio>>>> = OnceLock::new();

/// `studio_service()`: один сервис на хаб, открывается при первом обращении.
pub fn service(app: &App) -> SResult<Arc<Studio>> {
    let cell = SERVICE.get_or_init(|| Mutex::new(None));
    let mut g = lock(cell);
    if let Some(s) = g.as_ref() {
        return Ok(s.clone());
    }
    let s = Arc::new(Studio::open(&app.data_dir.join("studio"), &app.base)?);
    evidence::startup(&s, app);
    *g = Some(s.clone());
    Ok(s)
}

/// Открытый сервис, если он уже есть (для «Кода»: папка занята проектом Студии).
pub fn loaded() -> Option<Arc<Studio>> {
    SERVICE.get().and_then(|c| lock(c).clone())
}

/// Проекты Студии на папке реестра «Кода». None — база не открывается (занятость считается подтверждённой).
pub fn workspace_projects(app: &App, ws_id: &str) -> Option<Vec<String>> {
    let s = match loaded() {
        Some(s) => s,
        None => {
            let dir = app.data_dir.join("studio");
            if !dir.join("studio.redb").exists() && !dir.join("studio.sqlite3").exists() {
                return Some(vec![]);
            }
            service(app).ok()?
        }
    };
    s.store.projects_on_workspace(ws_id).ok()
}

impl Studio {
    pub fn open(root: &Path, base: &Path) -> SResult<Studio> {
        let io = |e: std::io::Error| SErr::new(&format!("Ошибка диска: {:?}", e.kind()), 500);
        std::fs::create_dir_all(root.join("scratch")).map_err(io)?;
        std::fs::create_dir_all(root.join("attachments")).map_err(io)?;
        let _ = std::fs::remove_dir_all(root.join("run"));
        std::fs::create_dir_all(root.join("run")).map_err(io)?;
        let store = Arc::new(store::Store::open(&root.join("studio.sqlite3"))?);
        let queue = queue::TurnQueue::new(store.clone())?;
        store.recover()?;
        access::recover(&store)?;
        let team = team::Workflows::open(root)?;
        let bridge = bridge::Bridge::new(&root.join("parallel.sqlite3"));
        if let Err(e) = bridge.recover() {
            eprintln!("[!] studio bridge recovery: {}", e.0);
        }
        Ok(Studio {
            bridge,
            root: root.to_path_buf(),
            store,
            queue,
            lock: Mutex::new(()),
            running: Mutex::new(HashMap::new()),
            busy_paths: Mutex::new(HashSet::new()),
            last: Mutex::new(HashMap::new()),
            screens: Mutex::new(HashMap::new()),
            queue_ctx: Mutex::new(HashMap::new()),
            own: own::OwnModels::open(root),
            registry: registry::Registry::open(
                &root.join("registry"),
                Some(&base.join("studio_skills")),
            ),
            team,
        })
    }

    pub fn big_lock(&self) -> MutexGuard<'_, ()> {
        lock(&self.lock)
    }

    pub fn running(&self) -> MutexGuard<'_, HashMap<String, Arc<turn::Turn>>> {
        lock(&self.running)
    }

    /// `required(action, body, owner)` -> "admin" | "super" | "stepup".
    pub fn required(&self, action: &str, body: &Value, owner: &str) -> SResult<&'static str> {
        let op = |k: &str| sv(body, k);
        Ok(match action {
            "managed_access" => "stepup",
            "evidence" => actions::evidence_required(body),
            "team_start" | "team_resume" | "cli_diagnostics" => "stepup",
            "team_status" | "skill_versions" | "project_check" => {
                let o = body.get("op").and_then(Value::as_str).unwrap_or("list");
                if crate::util::truthy(body.get("restore")) || o != "list" {
                    "stepup"
                } else {
                    "super"
                }
            }
            "queue_control"
                if matches!(op("operation").as_str(), "approve_plan" | "reject_plan") =>
            {
                "stepup"
            }
            "queue_control" if matches!(op("operation").as_str(), "retry" | "confirm") => self
                .required(
                    "send",
                    &json!({"chat_id": body.get("chat_id").cloned().unwrap_or(Value::Null)}),
                    owner,
                )?,
            "send" => {
                let chat = self.store.chat(owner, &str_or_empty(body.get("chat_id")))?;
                let pick = |k: &str| {
                    if crate::util::truthy(body.get(k)) {
                        body[k].clone()
                    } else {
                        chat.get(k).cloned().unwrap_or(Value::Null)
                    }
                };
                let mut wanted = chat.clone();
                for k in ["participants", "mode", "computer_node"] {
                    wanted[k] = pick(k);
                }
                if body.get("file_jobs").is_some() || turn_risky(&chat) || turn_risky(&wanted) {
                    "stepup"
                } else {
                    "admin"
                }
            }
            "approve" => {
                let active = self.running().get(&op("chat_id")).cloned();
                if crate::util::truthy(body.get("job_id"))
                    || active.is_some_and(|t| t.ctx.flag("_team_run"))
                {
                    "stepup"
                } else {
                    "super"
                }
            }
            "parallel_pair" => "stepup",
            "parallel_inbox" => "super",
            "chat_update" => {
                let chat = self.store.chat(owner, &op("id"))?;
                if widens_rules(body.get("always_allow"), &chat)
                    || self.enters_direct(owner, &chat, body)?
                {
                    "stepup"
                } else {
                    "admin"
                }
            }
            "project_update"
                if op("isolation") == "direct"
                    && sv(&self.store.project(owner, &op("id"))?, "isolation") != "direct" =>
            {
                "stepup"
            }
            "models_refresh" | "computer_last" | "registry_sources" | "skill_read"
            | "go_catalog" => "super",
            "shell" | "computer" | "computer_shot" | "registry_toggle" | "registry_import"
            | "registry_delete" | "skill_save" | "command_save" | "connectors_save"
            | "connector_probe" | "own_save" | "own_delete" | "own_probe" | "go_connect" => {
                "stepup"
            }
            "project_create" | "project_update"
                if crate::util::truthy(body.get("path"))
                    || crate::util::truthy(body.get("new_repo")) =>
            {
                "stepup"
            }
            _ => "admin",
        })
    }

    pub fn enters_direct(&self, owner: &str, chat: &Value, body: &Value) -> SResult<bool> {
        let target = str_or_empty(body.get("project_id"));
        Ok(!target.is_empty()
            && target != sv(chat, "project_id")
            && sv(&self.store.project(owner, &target)?, "isolation") == "direct")
    }

    /// `handle(action, body, ctx)` -> (код, ответ).
    pub fn handle(
        self: &Arc<Self>,
        app: &App,
        action: &str,
        body: &Value,
        ctx: &SCtx,
    ) -> (u16, Value) {
        let ok_name = !action.is_empty()
            && action.len() <= 40
            && action.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
        let r = if ok_name {
            actions::dispatch(self, app, action, body, ctx)
        } else {
            None
        };
        match r {
            None => (400, json!({"error": "неизвестное действие"})),
            Some(Ok(v)) => (200, v),
            Some(Err(e)) => (e.status, json!({"error": e.msg})),
        }
    }
}

/// Ход исполняет на машине хаба или узла.
pub fn turn_risky(chat: &Value) -> bool {
    let uses_cli = chat
        .get("participants")
        .and_then(Value::as_array)
        .is_some_and(|rows| {
            rows.iter()
                .any(|r| matches!(sv(r, "engine").as_str(), "cli:claude" | "cli:codex"))
        });
    sv(chat, "mode") != "chat" || crate::util::truthy(chat.get("computer_node")) || uses_cli
}

pub fn widens_rules(rows: Option<&Value>, chat: &Value) -> bool {
    let Some(rows) = rows.and_then(Value::as_array) else {
        return false;
    };
    let have: HashSet<String> = chat
        .get("always_allow")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(crate::util::py_str).collect())
        .unwrap_or_default();
    rows.iter().any(|x| !have.contains(&crate::util::py_str(x)))
}

// ---- маршруты -----------------------------------------------------------------------------------------------------

pub fn post_handler(path: &str) -> Option<Handler> {
    match path {
        "/api/studio" => Some(r_studio),
        "/api/app" => Some(r_app),
        _ => None,
    }
}

/// `halt_blocks` для /api/studio и /api/app: kill-switch закрывает исполняющие действия.
pub fn halt_blocks(path: &str, body: &Value) -> Option<bool> {
    if path != "/api/studio" && path != "/api/app" {
        return None;
    }
    let action = str_or_empty(body.get("action"));
    let stdio = body
        .get("connector")
        .and_then(Value::as_object)
        .is_some_and(|c| c.get("type") == Some(&json!("stdio")));
    let t = |k: &str| crate::util::truthy(body.get(k));
    Some(
        matches!(action.as_str(), "computer" | "computer_shot")
            || (action == "connector_probe" && stdio)
            || (matches!(action.as_str(), "project_create" | "project_update")
                && (t("path") || t("new_repo"))),
    )
}

fn reply(code: u16, v: Value) -> Resp {
    Resp::json(code, &v)
}

pub fn r_studio(c: &mut Ctx<'_>, body: &Value) -> Resp {
    studio_call(c, body, None)
}

/// Панель агента-скилла (`r_studio(..., agent_panel=panel)`): своя область `agent:<учётная запись>`.
/// -> (код, ответ) для моста /api/agents.
pub fn panel_call(c: &mut Ctx<'_>, body: &Value, panel: Value) -> (u16, Value) {
    let r = studio_call(c, body, Some(panel));
    let v = serde_json::from_slice(&r.body)
        .unwrap_or_else(|_| json!({"error": format!("Студия ответила {}", r.status)}));
    (r.status, v)
}

fn studio_call(c: &mut Ctx<'_>, body: &Value, panel: Option<Value>) -> Resp {
    let app = c.app;
    let role = if c.role.is_empty() {
        app.client_role(c.req).unwrap_or_default()
    } else {
        c.role.clone()
    };
    let client = c.client.clone();
    let (client_id, who) = app.request_identity(c.req, Some(&client));
    if client_id.is_empty() && !is_super(&role) {
        return reply(
            403,
            json!({"error": "Для Студии нужен идентификатор авторизованного пользователя"}),
        );
    }
    let mut owner = if is_super(&role) {
        "super".to_string()
    } else {
        format!("client:{client_id}")
    };
    if panel.is_some() {
        let actor = account_actor(app, c);
        if actor.is_null() || !is_super(&role) {
            return reply(
                403,
                json!({"error": "Войдите как супер-админ или DevAdmin для запуска агента"}),
            );
        }
        owner = format!("agent:{}", sv(&actor, "account"));
    }
    let action = match body.get("action") {
        Some(v) if crate::util::truthy(Some(v)) => crate::util::py_str(v),
        _ => "bootstrap".into(),
    };
    let service = match service(app) {
        Ok(s) => s,
        Err(e) => return reply(e.status, json!({"error": e.msg})),
    };
    let actor = account_actor(app, c);
    let need = match service.required(&action, body, &owner) {
        Ok(n) => n,
        Err(e) => return reply(e.status, json!({"error": e.msg})),
    };
    if need != "admin" {
        let what = format!("Студия: {}", action.chars().take(40).collect::<String>());
        if let Some(r) = app.require_super(c.req, need == "stepup", &what) {
            return r;
        }
    }
    let who = if who.is_empty() {
        c.ip().to_string()
    } else {
        who
    };
    let ctx = studio_ctx(
        app,
        c,
        json!({"owner": owner, "client_id": client_id, "role": role, "who": who, "ip": c.ip(), "need": need,
            "account_actor": actor, "agent_panel": panel.unwrap_or(Value::Null)}),
    );
    let (code, v) = service.handle(app, &action, body, &ctx);
    reply(code, v)
}

pub const APP_USER_DAILY_CALLS: i64 = 50;
const APP_USER_ACTIONS: [&str; 33] = [
    "agent_capabilities",
    "evidence",
    "bootstrap",
    "models",
    "chat_create",
    "chat_update",
    "chat_delete",
    "poll",
    "send",
    "stop",
    "queue_control",
    "queue_events",
    "rewind",
    "compact",
    "settings_save",
    "artifact_list",
    "artifact_get",
    "artifact_save",
    "artifact_delete",
    "browser_last",
    "browser",
    "file_text",
    "search",
    "memory_digest",
    "project_create",
    "project_update",
    "project_delete",
    "room_member",
    "orch_catalog",
    "orch_apply",
    "orch_template_save",
    "orch_template_reset",
    "orch_template_delete",
];
const APP_USER_CHAT_FIELDS: [&str; 10] = [
    "id",
    "title",
    "mode",
    "participants",
    "links",
    "run",
    "orch",
    "pinned_files",
    "project_id",
    "no_memory",
];

pub fn r_app(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let app = c.app;
    let role = if c.role.is_empty() {
        app.client_role(c.req).unwrap_or_default()
    } else {
        c.role.clone()
    };
    let action = match body.get("action") {
        Some(v) if crate::util::truthy(Some(v)) => crate::util::py_str(v),
        _ => "bootstrap".into(),
    };
    if action == "warm" {
        // Python открывает соединение к API облака заранее; Rust-хаб соединения не держит — ответ тот же.
        return reply(200, json!({"ok": true}));
    }
    if is_admin_role(Some(&role)) {
        return r_studio(c, body);
    }
    let client = c.client.clone();
    let (client_id, who) = app.request_identity(c.req, Some(&client));
    if client_id.is_empty() {
        return reply(
            403,
            json!({"error": "Нужен идентификатор устройства: войдите в хаб заново"}),
        );
    }
    if !APP_USER_ACTIONS.contains(&action.as_str()) {
        return reply(
            403,
            json!({"error": "Это действие доступно администратору"}),
        );
    }
    if action == "chat_update"
        && body.as_object().is_some_and(|m| {
            m.keys()
                .any(|k| k != "action" && !APP_USER_CHAT_FIELDS.contains(&k.as_str()))
        })
    {
        return reply(
            403,
            json!({"error": "Эти настройки чата доступны администратору"}),
        );
    }
    let t = |k: &str| crate::util::truthy(body.get(k));
    if matches!(action.as_str(), "project_create" | "project_update")
        && (t("path") || t("new_repo") || t("isolation") || t("ws_id"))
    {
        return reply(
            403,
            json!({"error": "Проекты с рабочей папкой доступны администратору"}),
        );
    }
    if action == "send" && t("computer_node") {
        return reply(
            403,
            json!({"error": "Управление компьютером доступно администратору"}),
        );
    }
    let service = match service(app) {
        Ok(s) => s,
        Err(e) => return reply(e.status, json!({"error": e.msg})),
    };
    let legacy = format!("client:{client_id}");
    let actor = account_actor(app, c);
    let who = if who.is_empty() { legacy.clone() } else { who };
    let ctx = studio_ctx(
        app,
        c,
        json!({"owner": legacy, "client_id": client_id, "role": role, "who": who, "ip": c.ip(), "need": "admin",
            "restricted": true, "account_actor": actor}),
    );
    match service.required(&action, body, &legacy) {
        Ok("admin") => {}
        Ok(_) => {
            return reply(
                403,
                json!({"error": "Это действие доступно администратору"}),
            )
        }
        Err(e) => return reply(e.status, json!({"error": e.msg})),
    }
    let (code, v) = service.handle(app, &action, body, &ctx);
    reply(code, v)
}

/// Дневной лимит облака для роли ниже админа: (лимит, израсходовано).
pub fn user_quota(app: &App, who: &str) -> (i64, i64) {
    let s = app.settings();
    let limit = s
        .pointer("/sky/user_daily_calls")
        .and_then(Value::as_i64)
        .unwrap_or(APP_USER_DAILY_CALLS);
    (limit, crate::sky::of(app).ledger.used_by(who))
}

pub fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}
