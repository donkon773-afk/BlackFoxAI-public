//! Управляемый доступ (`/managed-access`): владелец выдаёт модели ограниченные права на файлы и действия узла.
//! Перенос `ManagedTarget` и `managed_agent_target` (node_agent.py стр. ~6340–6653).
//!
//! Узел не верит хабу на слово: свой журнал разрешений (`<папка личности>\managed-access`, см. [`ledger`]), свои
//! пределы, свой срок. Подтверждение владельца — отпечаток узла, разрешения, аккаунта, исполнителя, номера команды и
//! всех аргументов; номер записывается на диск до действия, поэтому команда выполняется не больше одного раза, а после
//! сбоя её исход честно считается неизвестным. Остановка узла (`/halt`) и ограничение `managed` закрывают всё, кроме
//! отзыва. Доступ к файлам — [`fs`], разбор команд — [`proto`].

pub mod fs;
pub mod ledger;
pub mod proto;

use std::collections::HashMap;
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Map, Value, json};

use self::fs::{Dir, MErr, R, verr};
use self::ledger::{GRANTS, Ledger, UPLOADS, USES};
use self::proto::{digest, is_file_op, is_hex, is_mutation};
use super::{HubNode, runtime};
use bf_proto::{sha256_hex, unix_now};

type Args = Map<String, Value>;

/// Команда старше или новее часов узла на столько секунд не принимается.
const SKEW_S: f64 = 45.0;
const DOC_MAX: usize = 32768;

#[derive(Default)]
struct State {
    ledger: Option<Ledger>,
    /// SHA-256 прочитанных файлов: блоки большого файла не требуют считать его заново.
    hashes: HashMap<fs::FileKey, String>,
}

/// Журнал разрешений узла и его правила. Создание само ничего не разрешает.
pub struct Target {
    pub identity: String,
    /// Отпечаток машины: журнал, скопированный на другую машину, там не действует.
    pub device: String,
    state: PathBuf,
    workspace: PathBuf,
    protected: Vec<PathBuf>,
    inner: Mutex<State>,
}

/// Принятая команда.
struct Job {
    grant: String,
    request: String,
    /// Номер записан в журнал и должен быть закрыт.
    tracked: bool,
    spec: Value,
    area: Option<Value>,
    args: Args,
}

impl Job {
    fn s(&self, k: &str) -> &str {
        self.args.get(k).and_then(Value::as_str).unwrap_or("")
    }
    fn op(&self) -> &str {
        self.s("op")
    }
}

enum Step {
    Done(Value),
    Run(Box<Job>),
}

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Случайный id (`uuid4().hex`).
pub fn new_id() -> String {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).expect("системный генератор случайных чисел");
    hex::encode(raw)
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Ответ хабу. Пути из ошибок системы не раскрываются.
fn refusal(e: MErr) -> Value {
    let (error, denied) = match e {
        MErr::Value(m) => (m.chars().take(260).collect(), true),
        MErr::Unknown(m) => (m, false),
        MErr::Io(_) => ("Файл, область или хранилище недоступны".to_string(), false),
    };
    json!({"ok": false, "error": error, "denied": denied})
}

/// Маршрут `/managed-access`: подпись v2 уже проверена сервером.
pub fn route(node: &Arc<HubNode>, body: &Value) -> Value {
    let result = match target(node) {
        Ok(t) => t.handle(node, body),
        Err(e) => refusal(e),
    };
    let short = |k: &str| super::py_str(&body[k]).chars().take(12).collect::<String>();
    let op = body["args"]["op"].as_str().filter(|o| proto::is_op(o)).unwrap_or("");
    super::state::actions_log(node.actions_log.as_deref(), "managed_access",
        &json!({"method": short("method"), "op": op, "grant": short("grant")}), &result);
    result
}

/// `managed_agent_target`: цель текущей личности узла.
fn target(node: &HubNode) -> R<Arc<Target>> {
    let Some(creds) = node.creds() else {
        return verr("Требуется зарегистрированная личность узла v2");
    };
    let mut slot = lk(&node.managed);
    if let Some(t) = slot.as_ref().filter(|t| t.identity == creds.node_id) {
        return Ok(t.clone());
    }
    let dir = node.cfg.dir.clone();
    let creds_path = lk(&node.creds_path).clone().map(std::path::absolute).transpose()?;
    let base = creds_path.as_deref().and_then(Path::parent).unwrap_or(&dir).to_path_buf();
    let mut protected = vec![base.clone(), dir];
    // папка программы и контура: у Python это одна папка агента, здесь они могут лежать отдельно
    protected.extend(node.cfg.exe.parent().filter(|p| p.is_absolute()).map(Path::to_path_buf));
    protected.extend(node.cfg.shield_dir.clone());
    *slot = None;
    let t = Arc::new(Target::new(&creds.node_id, &base.join("managed-access"), &node.cfg.managed_workspace, &protected));
    *slot = Some(t.clone());
    Ok(t)
}

/// Остановлен ли узел или запрещён ли управляемый доступ его владельцем.
fn blocked(node: &HubNode) -> bool {
    let halted = {
        let mut h = lk(&node.halt);
        h.refresh();
        h.active
    };
    halted || restricted(node, "managed")
}

fn restricted(node: &HubNode, item: &str) -> bool {
    lk(&node.policy).restrict().iter().any(|i| i == item)
}

/// Перед необратимым шагом: остановка могла прийти, пока считался хэш большого файла.
fn still_allowed(node: &HubNode) -> R<()> {
    if blocked(node) { verr("Управление выключено владельцем машины") } else { Ok(()) }
}

fn shell_off(node: &HubNode) -> bool {
    node.no_shell() || restricted(node, "shell")
}

fn available_ops(node: &HubNode) -> Vec<&'static str> {
    if blocked(node) {
        return vec![];
    }
    let (llama, shell) = (restricted(node, "llama"), shell_off(node));
    proto::OPS
        .into_iter()
        .filter(|op| !(llama && matches!(*op, "load_model" | "stop_model")) && !(shell && *op == "system_command"))
        .collect()
}

impl Target {
    pub fn new(identity: &str, state: &Path, workspace: &Path, protected: &[PathBuf]) -> Self {
        Self {
            identity: identity.into(),
            device: super::enroll::device_fingerprint(&format!("managed-target-v1:{identity}")),
            state: state.to_path_buf(),
            workspace: std::path::absolute(workspace).unwrap_or_else(|_| workspace.to_path_buf()),
            protected: protected.iter().map(PathBuf::as_path).chain([state]).map(fs::real).collect(),
            inner: Default::default(),
        }
    }

    /// `ManagedTarget.handle`: `{"ok": true, "result"}` или `{"ok": false, "error", "denied"}`;
    /// denied=true — действие точно не выполнялось.
    pub fn handle(&self, node: &Arc<HubNode>, body: &Value) -> Value {
        self.run(node, body).unwrap_or_else(refusal)
    }

    fn run(&self, node: &Arc<HubNode>, body: &Value) -> R<Value> {
        let mut st = lk(&self.inner);
        let job = match self.accept(node, &mut st, body)? {
            Step::Done(v) => return Ok(v),
            Step::Run(job) => job,
        };
        let result = if job.op() == "system_command" {
            // Принятая команда может пережить разрешение, но отзыв остаётся доступен и закрывает следующие запросы.
            drop(st);
            let timeout = job.args["timeout"].as_i64().unwrap_or(120);
            let out = super::actions::run_shell(node, job.s("shell"), job.s("command"), timeout);
            st = lk(&self.inner);
            out
        } else {
            self.perform(node, &mut st, &job)?
        };
        if job.tracked {
            self.put(&mut st, USES, &job.request, json!({"grant": job.grant, "op": job.op(), "state": "done"}))?;
        }
        Ok(json!({"ok": true, "result": result}))
    }

    // ------------------------------------------------------------ журнал

    fn ledger<'a>(&self, st: &'a mut State) -> R<&'a mut Ledger> {
        if st.ledger.is_none() {
            st.ledger = Some(Ledger::open(&self.state)?);
        }
        Ok(st.ledger.as_mut().unwrap())
    }

    fn get(&self, st: &mut State, table: &str, id: &str) -> R<Option<Value>> {
        Ok(self.ledger(st)?.get(table, id).cloned())
    }

    fn put(&self, st: &mut State, table: &str, id: &str, v: Value) -> R<()> {
        let done = self.ledger(st)?.put(table, id, v);
        if done.is_err() {
            st.ledger = None;
        }
        Ok(done?)
    }

    fn spool(&self, upload: &str) -> PathBuf {
        self.state.join("uploads").join(format!("{upload}.part"))
    }

    // ------------------------------------------------------------ проверка команды

    fn accept(&self, node: &HubNode, st: &mut State, body: &Value) -> R<Step> {
        if text(body, "target") != self.identity || self.identity.is_empty() {
            return verr("Подписанная команда адресована другой машине");
        }
        let (method, gid) = (text(body, "method"), text(body, "grant"));
        if method == "describe" {
            return Ok(Step::Done(json!({"ok": true, "result": {
                "protocol": 1, "agent": super::VERSION, "operations": available_ops(node), "volumes": fs::volumes(),
                "confirmation_policy": true, "platform": "Windows", "elevated": crate::machine::winops::is_admin()}})));
        }
        if !matches!(method, "issue" | "revoke" | "use") || !is_hex(gid, 32) {
            return verr("Недействительное разрешение");
        }
        let (owner, subject) = (text(body, "owner"), text(body, "subject"));
        if !is_hex(owner, 64) || !is_hex(subject, 64) {
            return verr("Отсутствует удостоверенная учётная запись или исполнитель");
        }
        if method != "revoke" {
            still_allowed(node)?;
        }
        let row = self.get(st, GRANTS, gid)?;
        if row.as_ref().is_some_and(|r| (text(r, "owner"), text(r, "subject")) != (owner, subject)) {
            return verr("Разрешение принадлежит другому аккаунту или исполнителю");
        }
        match method {
            "revoke" => {
                self.revoke(st, gid, row.unwrap_or_else(|| json!({"owner": owner, "subject": subject, "body": "{}"})))?;
                return Ok(Step::Done(json!({"ok": true})));
            }
            "issue" => {
                let encoded = self.issue(node, body)?;
                match row {
                    Some(r) if r["revoked"] != false || text(&r, "body") != encoded => {
                        return verr("Разрешение уже отозвано или было выдано с другими условиями");
                    }
                    Some(_) => {}
                    None => self.put(st, GRANTS, gid, json!({"owner": owner, "subject": subject, "body": encoded, "revoked": false}))?,
                }
                return Ok(Step::Done(json!({"ok": true})));
            }
            _ => {}
        }
        let Some(row) = row.filter(|r| r["revoked"] == false) else {
            return verr("Разрешение отозвано или отсутствует на этой машине");
        };
        let spec: Value = serde_json::from_str(text(&row, "body")).unwrap_or_default();
        let area = proto::area_of(text(&spec, "scope")).map_err(MErr::Value)?;
        let machine = proto::is_machine(area.as_ref());
        let args = proto::args(body.get("args").unwrap_or(&Value::Null), machine).map_err(MErr::Value)?;
        let op = args["op"].as_str().unwrap_or("").to_string();
        if text(&spec, "device") != self.device {
            return verr("Разрешение выдано на другой машине. Требуется новая выдача.");
        }
        let granted: Vec<&str> = spec["ops"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let covered = granted.contains(&op.as_str()) || (op == "file_hash" && granted.iter().any(|o| is_file_op(o)));
        if !covered || spec["expires"].as_f64().is_none_or(|e| e <= unix_now()) {
            return verr("Срок истёк или операция выходит за пределы разрешения");
        }
        let rid = text(body, "request");
        let at = body.get("at").and_then(Value::as_i64);
        if !is_hex(rid, 32) || at.is_none_or(|a| (unix_now() - a as f64).abs() > SKEW_S) {
            return verr("Команда устарела");
        }
        let confirm = match area.as_ref().and_then(|a| a.get("confirm")) {
            Some(list) => list.as_array().is_none_or(|l| l.iter().any(|x| x == op.as_str())),
            None => is_mutation(&op) || (machine && matches!(op.as_str(), "list" | "read" | "file_read")),
        };
        if confirm {
            let proof = digest(&json!([self.identity, gid, owner, subject, rid, args]));
            if !bf_proto::ct_eq(proof.as_bytes(), text(body, "confirmation").as_bytes()) {
                return verr("Нет подтверждения владельца для этой операции");
            }
        }
        let tracked = confirm || is_mutation(&op);
        if tracked {
            if self.get(st, USES, rid)?.is_some() {
                return Err(MErr::Unknown("Эта команда уже была принята. Сверьте её результат.".into()));
            }
            self.put(st, USES, rid, json!({"grant": gid, "op": op, "state": "started"}))?;
        }
        if matches!(op.as_str(), "load_model" | "stop_model") && restricted(node, "llama") {
            return verr("Управление загрузчиком отключено владельцем узла");
        }
        let whole = area.as_ref().is_some_and(|a| a["kind"] == "machine");
        if op == "system_command" && (!whole || shell_off(node)) {
            return verr("Системные команды отключены владельцем узла");
        }
        Ok(Step::Run(Box::new(Job { grant: gid.into(), request: rid.into(), tracked, spec, area, args })))
    }

    /// Отзыв действует всегда, в том числе на остановленном узле и для ещё не выданного разрешения.
    fn revoke(&self, st: &mut State, gid: &str, mut row: Value) -> R<()> {
        row["revoked"] = json!(true);
        self.put(st, GRANTS, gid, row)?;
        for (id, mut up) in self.ledger(st)?.all(UPLOADS) {
            if text(&up, "grant") != gid || text(&up, "state") == "done" {
                continue;
            }
            if matches!(text(&up, "state"), "initializing" | "receiving") {
                up["state"] = json!("revoked");
                self.put(st, UPLOADS, &id, up)?;
            }
            let _ = std::fs::remove_file(self.spool(&id));
        }
        Ok(())
    }

    /// Проверить условия выдачи -> запись разрешения (канонический JSON).
    fn issue(&self, node: &HubNode, body: &Value) -> R<String> {
        let ops: Option<Vec<&str>> = body["operations"]
            .as_array()
            .and_then(|a| a.iter().map(|x| x.as_str().filter(|s| proto::is_op(s))).collect());
        let (now, expires) = (unix_now(), body.get("expires").and_then(Value::as_i64));
        let in_time = |e: &i64| now < *e as f64 && *e as f64 <= now + 86410.0;
        let (Some(mut ops), Some(expires)) = (ops, expires.filter(in_time)) else {
            return verr("Некорректные операции или срок разрешения");
        };
        if ops.is_empty() || ops.len() > proto::OPS.len() {
            return verr("Некорректные операции или срок разрешения");
        }
        let available = available_ops(node);
        if !ops.iter().all(|o| available.contains(o)) {
            return verr("Владелец машины ограничил выбранные операции");
        }
        let Some(scope) = body["scope"].as_str() else {
            return verr("Недопустимый путь в рабочей области");
        };
        let area = proto::area_of(scope).map_err(MErr::Value)?;
        let kind = area.as_ref().map_or("exchange", |a| text(a, "kind"));
        if let Some(a) = &area {
            if a.get("wide").is_some_and(|w| *w != true) {
                return verr("Некорректная область файлов");
            }
            if let Some(c) = a.get("confirm") {
                let list: Option<Vec<&str>> = c.as_array().and_then(|l| l.iter().map(Value::as_str).collect());
                let manual = |l: &Vec<&str>| !ops.contains(&"owner_action") || l.contains(&"owner_action");
                if !list.is_some_and(|l| l.iter().all(|o| ops.contains(o)) && manual(&l)) {
                    return verr("Некорректная политика подтверждений");
                }
            }
            if kind == "machine" && text(a, "path") != "" {
                return verr("Некорректная область машины");
            }
        }
        if ops.iter().any(|o| is_file_op(o)) && !proto::is_wide(area.as_ref()) {
            return verr("Поблочный доступ не был явно разрешён");
        }
        if ops.contains(&"system_command") && kind != "machine" {
            return verr("Системные команды доступны только для области всей машины");
        }
        ops.sort();
        ops.dedup();
        let mut spec = json!({"ops": ops, "scope": scope, "expires": expires, "device": self.device});
        let files = ops.iter().any(|o| matches!(*o, "read" | "write" | "list") || is_file_op(o));
        match kind {
            "machine" => {}
            "volume" => {
                let root = Path::new(text(area.as_ref().unwrap(), "path"));
                let drive = fs::drive(root);
                if drive.is_empty() || !fs::same_path(root, Path::new(&drive)) || !root.is_dir() || !fs::local_volume(&drive) {
                    return verr("Выберите существующий локальный том");
                }
                let m = fs::pin(root, None)?.meta()?;
                spec["identity"] = json!([m.dev, m.ino]);
            }
            _ => {
                // путь проверяется и тогда, когда файловых операций нет
                if kind == "exchange" {
                    exchange_parts(scope, area.as_ref())?;
                }
                if files {
                    let root = self.folder(scope, area.as_ref())?;
                    // Создаётся только отдельная папка обмена по умолчанию; вложенные выбираются из существующих.
                    if kind == "exchange" && !self.workspace.exists() {
                        std::fs::create_dir(&self.workspace)?;
                    }
                    let m = self.pin(&root, None, Closed::of(area.as_ref()))?.meta()?;
                    spec["identity"] = json!([m.dev, m.ino]);
                }
            }
        }
        Ok(proto::dumps_sorted(&spec))
    }

    // ------------------------------------------------------------ области и папки

    fn is_protected(&self, p: &Path) -> bool {
        self.protected.iter().any(|x| fs::under(p, x))
    }

    /// `folder(scope)`: папка разрешения. Правила проверяются и по написанному пути, и по настоящему.
    fn folder(&self, scope: &str, area: Option<&Value>) -> R<PathBuf> {
        let overlaps = |p: &Path| self.protected.iter().any(|x| fs::under(p, x) || fs::under(x, p));
        if let Some(a) = area.filter(|a| a["kind"] == "directory") {
            let value = text(a, "path");
            if value.is_empty() || value.chars().count() > 1024 {
                return verr("Выберите существующую абсолютную папку");
            }
            let root = PathBuf::from(value);
            if !fs::local_path_ok(&root) {
                return verr("Нужен абсолютный локальный путь без ссылок");
            }
            let both = [root.clone(), fs::real(&root)];
            if both.iter().any(|p| self.is_protected(p)) {
                return verr("Защищённые данные агента недоступны");
            }
            if !proto::is_wide(area) {
                if both.iter().any(|p| fs::tail(p).iter().any(|n| proto::is_private(n))) {
                    return verr("Эта папка закрыта для инструментов");
                }
                if both.iter().any(|p| overlaps(p)) {
                    return verr("Эта папка пересекается с защищёнными данными");
                }
            }
            return Ok(root);
        }
        let (root, home) = (fs::real(&self.workspace), fs::real(&super::home()));
        let bad = !fs::local_path_ok(&self.workspace)
            || fs::same_path(&root, &fs::real(&std::env::temp_dir()))
            || fs::tail(&root).len() < 2
            || fs::under(&home, &root)
            || overlaps(&root)
            || outside_temp(&root).iter().any(|n| proto::is_private(n));
        if bad {
            return verr("Владелец машины должен выбрать отдельную рабочую папку вне системных путей");
        }
        let mut out = self.workspace.clone();
        out.extend(exchange_parts(scope, area)?);
        Ok(out)
    }

    /// Закрепить папку и проверить её настоящий путь теми же правилами, что и написанный.
    fn pin(&self, path: &Path, grant: Option<(&Path, &[u64])>, closed: Closed) -> R<Dir> {
        let dir = fs::pin(path, grant)?;
        if !fs::local_volume(&fs::drive(&dir.real)) {
            return verr("Сетевой том недоступен");
        }
        if self.is_protected(&dir.real) {
            return verr("Защищённая папка недоступна");
        }
        let names = match closed {
            Closed::Nothing => vec![],
            Closed::OutsideTemp => outside_temp(&dir.real),
            Closed::Everywhere => fs::tail(&dir.real),
        };
        if names.iter().any(|n| proto::is_private(n)) {
            return verr("Эта папка закрыта для инструментов");
        }
        Ok(dir)
    }

    // ------------------------------------------------------------ действия

    fn perform(&self, node: &Arc<HubNode>, st: &mut State, job: &Job) -> R<Value> {
        match job.op() {
            "file_hash" => {
                let data = proto::b64(job.s("data")).ok_or_else(|| MErr::Value("Некорректный блок".into()))?;
                Ok(json!({"sha256": sha256_hex(&data)}))
            }
            "owner_action" => Ok(json!({"status": "owner_acknowledged",
                "message": "Владелец подтвердил получение запроса. Исполнение и результат нужно проверить отдельно."})),
            "status" => Ok(json!({"agent": super::VERSION, "os": "Windows",
                "cores": std::thread::available_parallelism().map_or(1, |n| n.get()), "models": runtime::managed_runs(node)})),
            "disk" => {
                let (total, free) = fs::disk(if self.workspace.is_dir() { &self.workspace } else { &self.state })?;
                Ok(json!({"total_bytes": total, "free_bytes": free}))
            }
            "model_catalog" => Ok(json!({"models": installed_models(node)})),
            "load_model" => load_model(node, job),
            "stop_model" => {
                still_allowed(node)?;
                runtime::stop_instance(node, job.s("instance"))
                    .ok_or_else(|| MErr::Value("Этот экземпляр модели уже остановлен или заменён".into()))
            }
            _ => self.file_op(node, st, job),
        }
    }

    fn file_op(&self, node: &HubNode, st: &mut State, job: &Job) -> R<Value> {
        let (op, path, area) = (job.op(), job.s("path"), job.area.as_ref());
        let ident: Vec<u64> = job.spec["identity"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
        let (whole, root) = if proto::is_machine(area) {
            let selected = PathBuf::from(path);
            let drive = fs::drive(&selected);
            if !fs::local_path_ok(&selected) {
                return verr("Путь не принадлежит этой машине");
            }
            if !fs::local_volume(&drive) {
                return verr("Сетевой том недоступен");
            }
            let volume = area.filter(|a| a["kind"] == "volume").map(|a| fs::drive(Path::new(text(a, "path"))));
            if volume.as_ref().is_some_and(|v| *v != drive) {
                return verr("Путь находится на другом томе");
            }
            (selected, volume.map(PathBuf::from))
        } else {
            let root = self.folder(text(&job.spec, "scope"), area)?;
            let names = if is_file_op(op) { proto::file_parts(&json!(path), false) } else { proto::parts(&json!(path), op == "list") };
            let names = names.map_err(MErr::Value)?;
            if !names.iter().all(|n| fs::name_ok(n)) {
                return verr("Недопустимое имя файла");
            }
            (names.iter().fold(root.clone(), |p, n| p.join(n)), Some(root))
        };
        if self.is_protected(&whole) {
            return verr("Защищённая папка недоступна");
        }
        let grant = root.as_deref().map(|r| (r, ident.as_slice()));
        let closed = if is_file_op(op) { Closed::Nothing } else { Closed::of(area) };
        if op == "list" {
            return list(&self.pin(&whole, grant, closed)?);
        }
        let (Some(parent), Some(name)) = (whole.parent(), whole.file_name().and_then(|n| n.to_str())) else {
            return verr("Недопустимое имя файла");
        };
        let dir = self.pin(parent, grant, closed)?;
        match op {
            "read" => read_document(&dir, name),
            "write" => write_document(node, &dir, name, job),
            "file_read" => file_read(&mut st.hashes, &dir, name, job),
            "file_create" | "file_change" => self.upload(node, st, &dir, name, job),
            "file_delete" => file_delete(node, &dir, name, job),
            _ => verr("Неизвестная операция или аргумент"),
        }
    }

    /// `_managed_file_upload`: блоки копятся в папке состояния, готовый файл публикуется одним переименованием.
    fn upload(&self, node: &HubNode, st: &mut State, dir: &Dir, name: &str, job: &Job) -> R<Value> {
        let up = job.s("upload");
        let (offset, total) = (job.args["offset"].as_u64().unwrap_or(0), job.args["total"].as_u64().unwrap_or(0));
        let finish = job.args["finish"] == true;
        let ident = json!({"grant": job.grant, "path": job.s("path"), "op": job.op(), "total": total,
                           "digest": job.s("sha256"), "expected": job.s("expected")});
        let spool = self.spool(up);
        std::fs::create_dir_all(self.state.join("uploads"))?;
        let mut row = match self.get(st, UPLOADS, up)? {
            Some(r) => r,
            None if offset != 0 => return verr("Начните передачу с нулевого смещения"),
            None => {
                let mut r = ident.clone();
                r["state"] = json!("initializing");
                self.put(st, UPLOADS, up, r.clone())?;
                r
            }
        };
        if ident.as_object().unwrap().iter().any(|(k, v)| row[k] != *v) {
            return verr("Передача принадлежит другому разрешению или файлу");
        }
        let input = digest(&json!(job.args));
        if row["state"] == "done" {
            if !finish || text(&row, "input") != input {
                return verr("Передача уже завершена");
            }
            return Ok(json!({"upload": up, "state": "done", "next_offset": total, "sha256": row["result"]}));
        }
        if row["state"] == "initializing" {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&spool) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let m = fs::path_meta(&spool)?;
                    if !m.plain_file() || m.size != 0 {
                        return Err(MErr::Unknown("Не удалось безопасно восстановить начало передачи.".into()));
                    }
                }
                other => drop(other?),
            }
            row["state"] = json!("receiving");
            self.put(st, UPLOADS, up, row.clone())?;
        }
        if row["state"] != "receiving" {
            return Err(MErr::Unknown("Исход завершения передачи неизвестен. Проверьте файл перед повтором.".into()));
        }
        let chunk = proto::b64(job.s("data")).ok_or_else(|| MErr::Value("Некорректный блок файла".into()))?;
        let mut stream = std::fs::OpenOptions::new().read(true).write(true).open(&spool)?;
        let mut size = stream.seek(SeekFrom::End(0))?;
        if offset > size {
            return verr("Передача прервана: продолжите с последнего подтверждённого смещения");
        }
        stream.seek(SeekFrom::Start(offset))?;
        let have = fs::read_up_to(&mut stream, chunk.len())?;
        if !chunk.starts_with(&have) {
            return verr("Повторный блок отличается от ранее принятого");
        }
        if have.len() < chunk.len() {
            stream.seek(SeekFrom::End(0))?;
            fs::write_all_sync(&mut stream, &chunk[have.len()..])?;
            size += (chunk.len() - have.len()) as u64;
        }
        if !finish {
            return Ok(json!({"upload": up, "state": "receiving", "next_offset": size}));
        }
        let actual = fs::hash_file(&mut stream)?;
        if size != total || !["", &actual].contains(&job.s("sha256")) {
            return verr("Размер или контрольная сумма переданного файла не совпадают");
        }
        let old = if job.op() == "file_change" {
            let (mut f, _) = dir.open_hold(name)?;
            if fs::hash_file(&mut f)? != job.s("expected") {
                return verr("Исходный файл изменился");
            }
            Some(f)
        } else {
            match dir.open_read(name) {
                Ok(_) => return verr("Файл уже существует"),
                Err(e) if fs::not_found(&e) => None,
                Err(e) => return Err(e),
            }
        };
        still_allowed(node)?;
        row["state"] = json!("committing");
        row["input"] = json!(input);
        self.put(st, UPLOADS, up, row.clone())?;
        let temp = format!(".blackfox-upload-{up}");
        let published = (|| -> R<()> {
            let mut tmp = dir.create(&temp)?;
            stream.seek(SeekFrom::Start(0))?;
            std::io::copy(&mut stream, &mut tmp)?;
            tmp.sync_all()?;
            if fs::hash_file(&mut tmp)? != actual {
                return verr("Контрольная сумма подготовленного файла не совпадает");
            }
            match old {
                Some(old) => dir.replace_keep(tmp, &temp, name, old),
                None => dir.publish(&tmp, name),
            }
        })();
        let cleaned = dir.remove_temp(&temp);
        published?;
        cleaned?;
        row["state"] = json!("done");
        row["result"] = json!(actual);
        self.put(st, UPLOADS, up, row)?;
        drop(stream);
        let _ = std::fs::remove_file(&spool);
        Ok(json!({"upload": up, "state": "done", "next_offset": size, "sha256": actual}))
    }
}

/// Где искать закрытые имена (`_MANAGED_PRIVATE` и скрытые) в настоящем пути папки.
#[derive(Clone, Copy)]
enum Closed {
    /// Владелец явно открыл любые имена; ниже выбранной папки документы проверяет `proto::parts`.
    Nothing,
    /// Папка обмена: сама временная папка системы не считается закрытой.
    OutsideTemp,
    Everywhere,
}

impl Closed {
    fn of(area: Option<&Value>) -> Self {
        match area.map(|a| text(a, "kind")) {
            None | Some("exchange") => Closed::OutsideTemp,
            Some("directory") if proto::is_wide(area) => Closed::Nothing,
            _ => Closed::Everywhere,
        }
    }
}

/// Папка внутри области обмена: `scope` целиком или `path` области exchange.
fn exchange_parts(scope: &str, area: Option<&Value>) -> R<Vec<String>> {
    let sub = area.map_or(scope, |a| text(a, "path"));
    proto::parts(&json!(sub), true).map_err(MErr::Value)
}

/// Части настоящего пути; внутри временной папки системы — только ниже неё.
fn outside_temp(real: &Path) -> Vec<String> {
    let (temp, mut names) = (fs::real(&std::env::temp_dir()), fs::tail(real));
    if fs::under(real, &temp) { names.split_off(fs::tail(&temp).len()) } else { names }
}

fn list(dir: &Dir) -> R<Value> {
    let mut rows: Vec<(String, bool)> = vec![];
    for name in dir.names()? {
        if rows.len() == 200 {
            break;
        }
        if proto::parts(&json!(name), false).is_err() {
            continue;
        }
        let Ok(m) = dir.stat(&name) else { continue };
        if !m.reparse && (m.is_dir || m.plain_file()) {
            rows.push((name, m.is_dir));
        }
    }
    rows.sort_by_key(|(n, _)| n.to_lowercase());
    Ok(json!({"entries": rows.iter().map(|(n, d)| json!({"name": n, "dir": d})).collect::<Vec<_>>()}))
}

fn document(f: &mut std::fs::File) -> R<Vec<u8>> {
    let raw = fs::read_up_to(f, DOC_MAX + 1)?;
    if raw.len() > DOC_MAX { verr("Документ превышает 32 КиБ") } else { Ok(raw) }
}

fn read_document(dir: &Dir, name: &str) -> R<Value> {
    let raw = match dir.open_read(name) {
        Err(e) if fs::not_found(&e) => return verr("Файл не найден"),
        other => document(&mut other?.0)?,
    };
    let sha = sha256_hex(&raw);
    let body = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
    Ok(match std::str::from_utf8(body) {
        Ok(t) if !t.contains('\0') => json!({"text": t, "sha256": sha, "bytes": raw.len()}),
        _ => json!({"hex": hex::encode(&raw[..raw.len().min(2048)]), "sha256": sha, "bytes": raw.len()}),
    })
}

fn write_document(node: &HubNode, dir: &Dir, name: &str, job: &Job) -> R<Value> {
    let (old, sha) = match dir.open_hold(name) {
        Err(e) if fs::not_found(&e) => (None, String::new()),
        other => {
            let mut f = other?.0;
            let sha = sha256_hex(&document(&mut f)?);
            (Some(f), sha)
        }
    };
    if job.s("expected") != sha {
        return verr("Версия файла изменилась. Прочитайте его заново.");
    }
    still_allowed(node)?;
    let data = job.s("text").as_bytes();
    let temp = format!(".blackfox-{}", new_id());
    let published = (|| -> R<()> {
        let mut tmp = dir.create(&temp)?;
        fs::write_all_sync(&mut tmp, data)?;
        match old {
            Some(old) => dir.replace(&tmp, name, old),
            None => dir.publish(&tmp, name),
        }
    })();
    let cleaned = dir.remove_temp(&temp);
    published?;
    cleaned?;
    Ok(json!({"bytes": data.len(), "sha256": sha256_hex(data)}))
}

fn file_read(hashes: &mut HashMap<fs::FileKey, String>, dir: &Dir, name: &str, job: &Job) -> R<Value> {
    let (mut f, before) = dir.open_read(name)?;
    let version = match hashes.get(&before.key()) {
        Some(v) => v.clone(),
        None => {
            let v = fs::hash_file(&mut f)?;
            if hashes.len() >= 64 {
                hashes.clear();
            }
            hashes.insert(before.key(), v.clone());
            v
        }
    };
    if !job.s("version").is_empty() && job.s("version") != version {
        return verr("Файл изменился. Начните чтение заново.");
    }
    let (offset, length) = (job.args["offset"].as_u64().unwrap_or(0), job.args["length"].as_u64().unwrap_or(0));
    f.seek(SeekFrom::Start(offset))?;
    let block = fs::read_up_to(&mut f, length as usize)?;
    if fs::fmeta(&f)?.key() != before.key() {
        hashes.remove(&before.key());
        return verr("Файл изменился во время чтения");
    }
    use base64::Engine;
    Ok(json!({"data": base64::engine::general_purpose::STANDARD.encode(&block), "offset": offset,
              "next_offset": offset + block.len() as u64, "size": before.size, "version": version,
              "chunk_sha256": sha256_hex(&block)}))
}

fn file_delete(node: &HubNode, dir: &Dir, name: &str, job: &Job) -> R<Value> {
    let (mut f, before) = dir.open_delete(name)?;
    if fs::hash_file(&mut f)? != job.s("expected") {
        return verr("Файл изменился. Обновите его версию перед удалением.");
    }
    if fs::fmeta(&f)?.key() != before.key() {
        return verr("Файл изменился во время проверки");
    }
    still_allowed(node)?;
    fs::delete_open(&f)?;
    Ok(json!({"deleted": true, "sha256": job.s("expected")}))
}

/// `installed_models`: однофайловые GGUF каталога моделей без ссылок; version меняется вместе с файлом.
fn installed_models(node: &HubNode) -> Vec<Value> {
    let shard = regex::Regex::new(r"(?i)-\d{5}-of-\d{5}\.gguf$").unwrap();
    let mut rows = vec![];
    for item in super::actions::models_dir_listing(node, 400) {
        let Ok(parts) = proto::parts(&item["path"], false) else { continue };
        let path = parts.iter().fold(node.models_dir().to_path_buf(), |p, n| p.join(n));
        let (Some(dir), Some(name)) = (path.parent(), parts.last()) else { continue };
        if !name.to_lowercase().ends_with(".gguf") || shard.is_match(name) {
            continue;
        }
        let Ok(m) = fs::pin(dir, None).and_then(|d| d.stat(name)) else { continue };
        if m.plain_file() {
            let version = digest(&json!([item["path"], m.dev, m.ino, m.size, m.mtime]));
            rows.push(json!({"model": item["path"], "version": version, "bytes": m.size}));
        }
    }
    rows
}

/// Только штатный загрузчик узла и файл его каталога: ни параметров, ни порта, ни программы от вызывающего.
fn load_model(node: &Arc<HubNode>, job: &Job) -> R<Value> {
    let known = installed_models(node).iter().any(|m| text(m, "model") == job.s("model") && text(m, "version") == job.s("version"));
    if !known {
        return verr("Файл модели отсутствует или изменился. Обновите каталог.");
    }
    if super::engines::find_llama_server(node).is_none() {
        return verr("На машине отсутствует штатный загрузчик GGUF");
    }
    still_allowed(node)?;
    let path = job.s("model").split('/').fold(node.models_dir().to_path_buf(), |p, n| p.join(n));
    let profile = json!({"model_path": path.to_string_lossy(), "port": 1237, "context": 2048, "alias": "blackfox-managed"});
    let before = runtime::managed_runs(node).len();
    let started = runtime::start(node, &profile).map_err(|e| {
        // прежняя модель на этом порту могла быть уже выгружена
        if runtime::managed_runs(node).len() < before { MErr::Unknown(e) } else { MErr::Value(e) }
    })?;
    let port = started["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(1237);
    lk(&node.llm_ports).insert(port);
    Ok(json!({"model": job.s("model"), "state": "loading", "port": port}))
}
