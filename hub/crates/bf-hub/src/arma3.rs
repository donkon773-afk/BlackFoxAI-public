//! Модуль «Arma 3 AI» (arma3_ai.py и маршрут `r_arma3` из hub_parts/22_terminal.py): `POST /api/arma3`.
//!
//! Ядро перенесено целиком: настройки и состояние в `data\arma3\` (config.json, state.json, commands.jsonl, log.jsonl,
//! characters\*.json — те же файлы и тот же вид, с ними работает мост игры `arma3_mod\relay.py`), уровни штаба
//! (strategic / operational / tactical / helper), очередь команд, дежурный по рации, персонажи с памятью, фоновый ход
//! и надзор за мостом. Нейросети — `models.rs` (Студия, Sky, Vertex, узлы).
//!
//! Вкладка «Arma 3 AI Fun» (`fun_*`: моды, Eden) подключает внешний
//! проект Arma3_MCP как библиотеку Python — её действия исполняет постоянный дочерний процесс Python (`fun.rs`).

pub mod fun;
pub mod models;

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::api::Ctx;
use crate::app::App;
use crate::http::Resp;
use crate::util::{clip, dumps, now, py_str, truthy};

use models::ModelErr;

pub const LEVELS: [&str; 4] = ["strategic", "operational", "tactical", "helper"];
const MAX_CHARACTERS: usize = 10;
const ALLOWED_ACTIONS: [&str; 9] = [
    "move",
    "attack",
    "hold",
    "patrol",
    "stance",
    "formation",
    "waypoint",
    "message",
    "spawn",
];
const ALLOWED_STANCES: [&str; 4] = ["up", "middle", "down", "auto"];
const ALLOWED_FORMATIONS: [&str; 8] = [
    "column", "line", "wedge", "echleft", "echright", "vee", "diamond", "file",
];
const DEFAULT_RADIO_PROMPT: &str = include_str!("arma3/radio_prompt.txt");
const CONNECTOR_CONTRACT: &str = include_str!("arma3/connector_contract.txt");
/// Состояние игры «свежее», пока мост переписывает state.json (в миссии — раз в ~2 с).
const STALE_SECONDS: f64 = 45.0;
const MAX_GROUPS_IN_PROMPT: usize = 40;
/// Уровням, которые только дают указания, весь список отделений не нужен: короткая картина отвечает быстрее.
const MAX_GROUPS_FOR_DIRECTIVES: usize = 14;
/// Действия вкладки «Arma 3 AI Fun», которые пишутся в журнал безопасности (`ARMA3_FUN_AUDIT`).
const ARMA3_FUN_AUDIT: [&str; 11] = [
    "fun_grant",
    "fun_approve",
    "fun_reject",
    "fun_exec",
    "fun_war_start",
    "fun_war_stop",
    "fun_bridge_build",
    "fun_napf_start",
    "fun_napf_stop",
    "fun_napf_save",
    "fun_rp_save",
];

/// `DEFAULT_ROLE_PROMPTS[role]`.
fn default_role_prompt(role: &str) -> &'static str {
    match role {
        "strategic" => "You are the strategic HQ of the opposing force. Read the battlefield context and issue high-level strategy as JSON commands for groups.",
        "operational" => "You are the operational HQ. Coordinate squad groups according to the strategy and battlefield context.",
        "tactical" => "You are a squad leader. Command your squad with concrete SQF-executable orders.",
        "helper" => "You are an advisor LLM. Propose improvements to the current plan as JSON commands.",
        _ => "You are a storyteller / NPC voice. Respond in character, in the player's language.",
    }
}

/// `LEVEL_PERIOD`: каждый уровень думает в своём темпе (медленный стратег не задерживает отделения).
fn level_period(lv: &str) -> f64 {
    match lv {
        "strategic" => 240.0,
        "operational" | "helper" => 120.0,
        _ => 0.0,
    }
}

/// `LEVEL_TOKENS`: модели с размышлением сначала тратят лимит на скрытые раздумья — малый лимит даёт пустой ответ.
fn level_tokens(lv: &str) -> i64 {
    match lv {
        "tactical" => 4000,
        "helper" => 2000,
        _ => 3000,
    }
}

/// `LEVEL_TIMEOUT`.
fn level_timeout(lv: &str) -> f64 {
    match lv {
        "strategic" => 200.0,
        "operational" => 150.0,
        "tactical" => 45.0,
        _ => 60.0,
    }
}

/// `RADIO_KINDS[do]`.
fn radio_kinds(what: &str) -> &'static [&'static str] {
    match what {
        "support" => &["mortar", "artillery", "mlrs", "bombs", "rockets"],
        "squad" => &[
            "follow", "hold", "move", "fire", "holdfire", "attack", "prone", "crouch", "stand",
            "auto", "getin", "getout",
        ],
        "ally" => &["move", "attack", "hold"],
        _ => &[],
    }
}

// ---- состояние процесса ----------------------------------------------------------------------------------------------

struct Runner {
    running: bool,
    stop: bool,
    /// номер запуска: поток прежнего запуска, проснувшись, видит чужой номер и уходит, не трогая `running`
    generation: u64,
    relay: Option<Child>,
    relay_retry_at: f64,
    auto: bool,
    watch: bool,
}

static RUNNER: Mutex<Runner> = Mutex::new(Runner {
    running: false,
    stop: false,
    generation: 0,
    relay: None,
    relay_retry_at: 0.0,
    auto: false,
    watch: false,
});
static WAKE: Condvar = Condvar::new();

#[derive(Default)]
struct LevelState {
    last: HashMap<String, f64>,
    report: HashMap<String, String>,
    busy: HashSet<String>,
    idle_logged: bool,
    radio_seen: HashSet<String>,
}

fn levels_state() -> std::sync::MutexGuard<'static, LevelState> {
    static S: std::sync::OnceLock<Mutex<LevelState>> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn runner() -> std::sync::MutexGuard<'static, Runner> {
    RUNNER.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- файлы data\arma3 ------------------------------------------------------------------------------------------------

/// Папка данных модуля (`ARMA_DIR`). Python берёт её от своей папки (`BASE_DIR\data\arma3`), Rust-хаб — от папки
/// данных хаба.
pub fn arma_dir(app: &App) -> PathBuf {
    app.data_dir.join("arma3")
}

fn ensure_dirs(dir: &Path) {
    let _ = std::fs::create_dir_all(dir.join("characters"));
}

fn read_json(path: &Path) -> Option<Value> {
    let text = String::from_utf8(std::fs::read(path).ok()?).ok()?;
    serde_json::from_str(&crate::util::py_json_compat(&text, false)).ok()
}

fn indent2(v: &Value) -> String {
    bf_proto::pyjson::to_string_indent(v, 2).unwrap_or_else(|_| "{}".into())
}

/// `default_config()`.
pub fn default_config() -> Value {
    let mut levels = Map::new();
    for lv in LEVELS {
        levels.insert(
            lv.into(),
            json!({"enabled": lv != "helper", "model": "", "prompt": default_role_prompt(lv)}),
        );
    }
    json!({
        "enabled": false,
        "auto_start": false,
        "levels": levels,
        "characters": [],
        "tick_seconds": 20,
        "context_chars": 8000,
        // дежурный штаба союзных сил, отвечает на вызовы игрока по рации; пустая модель — модель уровня tactical
        "radio": {"enabled": true, "model": "", "prompt": DEFAULT_RADIO_PROMPT},
    })
}

fn setdefault(m: &mut Map<String, Value>, base: &Value) {
    for (k, v) in base.as_object().into_iter().flatten() {
        if !m.contains_key(k) {
            m.insert(k.clone(), v.clone());
        }
    }
}

/// `load_config()`: файл, дополненный умолчаниями; нечитаемый файл — умолчания.
pub fn load_config(dir: &Path) -> Value {
    ensure_dirs(dir);
    let base = default_config();
    let mut cfg = match read_json(&dir.join("config.json")) {
        Some(Value::Object(m)) => m,
        _ => base.as_object().cloned().unwrap_or_default(),
    };
    setdefault(&mut cfg, &base);
    if !cfg["radio"].is_object() {
        cfg.insert("radio".into(), base["radio"].clone());
    }
    if let Some(r) = cfg.get_mut("radio").and_then(Value::as_object_mut) {
        setdefault(r, &base["radio"]);
    }
    if !cfg["levels"].is_object() {
        cfg.insert("levels".into(), base["levels"].clone());
    }
    if let Some(levels) = cfg.get_mut("levels").and_then(Value::as_object_mut) {
        for lv in LEVELS {
            match levels.get_mut(lv).and_then(Value::as_object_mut) {
                Some(l) => setdefault(l, &base["levels"][lv]),
                None => {
                    levels.insert(lv.into(), base["levels"][lv].clone());
                }
            }
        }
    }
    let chars: Vec<Value> = cfg
        .get("characters")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|c| c.is_object())
        .take(MAX_CHARACTERS)
        .cloned()
        .collect();
    cfg.insert("characters".into(), json!(chars));
    Value::Object(cfg)
}

/// `save_config(cfg)`: `json.dump(cfg, ensure_ascii=False, indent=2)`.
pub fn save_config(dir: &Path, cfg: &Value) -> std::io::Result<()> {
    ensure_dirs(dir);
    std::fs::write(dir.join("config.json"), indent2(cfg))
}

/// `load_state()`.
pub fn load_state(dir: &Path) -> Value {
    read_json(&dir.join("state.json"))
        .unwrap_or_else(|| json!({"updated": 0, "factions": [], "units": [], "events": [], "notes": ""}))
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// `save_state(state)` без автозапуска: отметка времени и запись через временный файл.
fn write_state(dir: &Path, state: &mut Value) -> std::io::Result<()> {
    ensure_dirs(dir);
    state["updated"] = json!(now());
    write_atomic(&dir.join("state.json"), &dumps(state))
}

/// `scenario_started(state)`.
pub fn scenario_started(state: &Value) -> bool {
    state
        .get("events")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|e| e.get("type").and_then(Value::as_str) == Some("scenario_start"))
        || truthy(state.get("scenario_started"))
}

/// `append_log(entry)`: строка журнала с отметкой времени `ts`.
pub fn append_log(dir: &Path, entry: Value) {
    ensure_dirs(dir);
    let mut entry = entry;
    entry["ts"] = json!(now());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("log.jsonl"))
    {
        let _ = f.write_all((dumps(&entry) + "\n").as_bytes());
    }
}

/// `read_log(limit)`: последние записи журнала. Строка, которая не разбирается как JSON, пропускается (Python на ней
/// падает с ошибкой 500).
pub fn read_log(dir: &Path, limit: usize) -> Vec<Value> {
    let Ok(raw) = std::fs::read(dir.join("log.jsonl")) else {
        return vec![];
    };
    let text = String::from_utf8_lossy(&raw);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(limit)..]
        .iter()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(&crate::util::py_json_compat(l, false)).ok())
        .collect()
}

/// `enqueue_commands(cmds, source)`: команды в очередь моста (commands.jsonl) и запись о них в журнал.
pub fn enqueue_commands(dir: &Path, cmds: &[Value], source: &str) {
    ensure_dirs(dir);
    let ts = now();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("commands.jsonl"))
    {
        let mut buf = String::new();
        for c in cmds {
            let mut c = c.clone();
            c["source"] = json!(source);
            c["ts"] = json!(ts);
            buf += &dumps(&c);
            buf.push('\n');
        }
        let _ = f.write_all(buf.as_bytes());
    }
    append_log(dir, json!({"type": "commands", "source": source, "count": cmds.len()}));
}

/// `drain_commands()`: забрать очередь команд (файл удаляется).
pub fn drain_commands(dir: &Path) -> Vec<Value> {
    let path = dir.join("commands.jsonl");
    let Ok(raw) = std::fs::read(&path) else {
        return vec![];
    };
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&raw)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(&crate::util::py_json_compat(l, false)).ok())
        .collect()
}

// ---- команды ---------------------------------------------------------------------------------------------------------

/// `re.match(r"^[A-Za-z0-9_]{1,64}$", s)`: у Python `$` допускает один перевод строки в конце.
fn is_ident(s: &str) -> bool {
    let core = s.strip_suffix('\n').unwrap_or(s);
    (1..=64).contains(&core.len()) && core.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Число по правилам `isinstance(x, (int, float))`: bool у Python — тоже int.
fn py_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

/// `validate_command(c)`: только известные действия и проверенные поля; остальное отбрасывается.
pub fn validate_command(c: &Value) -> Option<Value> {
    let m = c.as_object()?;
    let action = m.get("action")?.as_str()?;
    if !ALLOWED_ACTIONS.contains(&action) {
        return None;
    }
    let mut out = Map::new();
    out.insert("action".into(), json!(action));
    if matches!(action, "move" | "waypoint" | "patrol") {
        let pos = m.get("pos")?.as_array()?;
        if pos.len() != 3 {
            return None;
        }
        let nums: Option<Vec<f64>> = pos.iter().map(py_number).collect();
        out.insert("pos".into(), json!(nums?));
    }
    if action == "attack" {
        let tgt = m.get("target")?.as_str()?;
        if !is_ident(tgt) {
            return None;
        }
        out.insert("target".into(), json!(tgt));
    }
    if action == "stance" {
        let st = m.get("stance")?.as_str()?;
        if !ALLOWED_STANCES.contains(&st) {
            return None;
        }
        out.insert("stance".into(), json!(st));
    }
    if action == "formation" {
        let f = m.get("formation")?.as_str()?;
        if !ALLOWED_FORMATIONS.contains(&f) {
            return None;
        }
        out.insert("formation".into(), json!(f));
    }
    if action == "message" {
        let text = clip(&m.get("text").map(py_str).unwrap_or_default(), 500);
        if text.is_empty() {
            return None;
        }
        out.insert("text".into(), json!(text));
    }
    match m.get("group") {
        None | Some(Value::Null) => {}
        Some(Value::String(g)) if is_ident(g) => {
            out.insert("group".into(), json!(g));
        }
        Some(_) => return None,
    }
    if let Some(Value::String(u)) = m.get("unit") {
        if is_ident(u) {
            out.insert("unit".into(), json!(u));
        }
    }
    Some(Value::Object(out))
}

fn re_json_any() -> &'static regex::Regex {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r"(?s)\{.*\}|\[.*\]").expect("re"))
}

fn re_json_obj() -> &'static regex::Regex {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r"(?s)\{.*\}").expect("re"))
}

fn loads(text: &str) -> Option<Value> {
    serde_json::from_str(&crate::util::py_json_compat(text, false)).ok()
}

/// `parse_llm_commands(text)`: JSON из ответа модели → проверенные команды, не больше 20.
pub fn parse_llm_commands(text: &str) -> Vec<Value> {
    let Some(m) = re_json_any().find(text) else {
        return vec![];
    };
    let data = match loads(m.as_str()) {
        Some(Value::Object(o)) => match o.get("commands") {
            Some(c) => c.clone(),
            None => json!([Value::Object(o)]),
        },
        Some(other) => other,
        None => return vec![],
    };
    data.as_array()
        .into_iter()
        .flatten()
        .filter_map(validate_command)
        .take(20)
        .collect()
}

// ---- память персонажей -----------------------------------------------------------------------------------------------

/// `character_memory_path(cid)`: в имени файла остаются только буквы, цифры, `_` и `-`.
pub fn character_memory_path(dir: &Path, cid: &str) -> PathBuf {
    ensure_dirs(dir);
    let safe: String = cid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .take(32)
        .collect();
    dir.join("characters").join(format!(
        "{}.json",
        if safe.is_empty() { "char" } else { &safe }
    ))
}

pub fn load_character_memory(dir: &Path, cid: &str) -> Value {
    read_json(&character_memory_path(dir, cid)).unwrap_or_else(|| json!({"facts": [], "log": []}))
}

pub fn save_character_memory(dir: &Path, cid: &str, mem: &Value) -> std::io::Result<()> {
    write_atomic(&character_memory_path(dir, cid), &indent2(mem))
}

// ---- обстановка для модели -------------------------------------------------------------------------------------------

/// `state_is_fresh(state)`.
pub fn state_is_fresh(state: &Value) -> bool {
    let updated = match state.get("updated") {
        None | Some(Value::Null) => Some(0.0),
        Some(v) if !truthy(Some(v)) => Some(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        Some(v) => py_number(v),
    };
    updated.is_some_and(|u| now() - u < STALE_SECONDS)
}

/// `"%d" % x`: целая часть числа (не число — 0).
fn pct_d(v: Option<&Value>) -> i64 {
    v.and_then(py_number).map(|f| f.trunc() as i64).unwrap_or(0)
}

/// `u.get(k, "")` в `%s`.
fn pct_s(v: Option<&Value>) -> String {
    v.map(py_str).unwrap_or_default()
}

fn xy(v: Option<&Value>) -> Option<(f64, f64)> {
    let a = v?.as_array()?;
    Some((py_number(a.first()?)?, py_number(a.get(1)?)?))
}

/// `_near(pos, points)`: квадрат расстояния до ближайшей точки (нет точек или не числа — 0).
fn near(pos: Option<&Value>, points: &[(f64, f64)]) -> f64 {
    let p = match pos {
        Some(v) if truthy(Some(v)) => xy(Some(v)),
        _ => Some((0.0, 0.0)),
    };
    let Some((x, y)) = p else { return 0.0 };
    points
        .iter()
        .map(|(qx, qy)| (x - qx).powi(2) + (y - qy).powi(2))
        .fold(None, |m: Option<f64>, d| Some(m.map_or(d, |m| m.min(d))))
        .unwrap_or(0.0)
}

/// Уровни штаба, которые включены и имеют модель: исполнитель — последний из них.
fn chain(cfg: &Value) -> Vec<&'static str> {
    ["strategic", "operational", "tactical"]
        .into_iter()
        .filter(|x| {
            let l = &cfg["levels"][*x];
            truthy(l.get("enabled")) && truthy(l.get("model"))
        })
        .collect()
}

fn first_pos(c: &Value, i: usize) -> i64 {
    match c.get("pos") {
        Some(p) if truthy(Some(p)) => pct_d(p.get(i)),
        _ => 0,
    }
}

/// `build_context_prompt(cfg, level, extra)`: договор коннектора, обстановка и указания других уровней. Длинный текст
/// обрезается с хвоста — договор в начале остаётся целым.
pub fn build_context_prompt(dir: &Path, cfg: &Value, level: &str, extra: &str) -> String {
    let state = load_state(dir);
    let ctx_chars = match cfg.get("context_chars") {
        Some(v) if truthy(Some(v)) => py_number(v).map(|f| f.trunc() as i64).unwrap_or(8000),
        _ => 8000,
    };
    let mut parts = vec![CONNECTOR_CONTRACT.to_string(), format!("LEVEL: {level}")];
    let mut head = Map::new();
    for k in ["world", "side", "simulation_time"] {
        if let Some(v) = state.get(k).filter(|v| !v.is_null()) {
            head.insert(k.into(), v.clone());
        }
    }
    if !head.is_empty() {
        parts.push(format!("SITUATION: {}", dumps(&Value::Object(head))));
    }
    let contacts: Vec<Value> = match state.get("contacts") {
        Some(Value::Array(c)) if !c.is_empty() => c.clone(),
        _ => state
            .get("players")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|p| json!({"id": p.get("id"), "pos": p.get("pos"), "type": p.get("vehicle")}))
            .collect(),
    };
    let cpos: Vec<(f64, f64)> = contacts
        .iter()
        .filter(|c| c.get("pos").is_some_and(Value::is_array))
        .filter_map(|c| xy(c.get("pos")))
        .collect();
    let mut units: Vec<&Value> = state
        .get("units")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|u| u.is_object())
        .collect();
    // отделения рядом с известным противником важнее; по одной короткой строке вместо сырого JSON
    units.sort_by(|a, b| {
        near(a.get("pos"), &cpos)
            .partial_cmp(&near(b.get("pos"), &cpos))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let ch = chain(cfg);
    let limit = if ch.is_empty() || ch.last() == Some(&level) {
        MAX_GROUPS_IN_PROMPT
    } else {
        MAX_GROUPS_FOR_DIRECTIVES
    };
    let rows: Vec<String> = units
        .iter()
        .take(limit)
        .map(|u| {
            format!(
                "{} pos=[{},{}] n={} {} {} {}",
                py_str(u.get("group").unwrap_or(&Value::Null)),
                first_pos(u, 0),
                first_pos(u, 1),
                py_str(u.get("count").unwrap_or(&Value::Null)),
                pct_s(u.get("behaviour")),
                pct_s(u.get("combat")),
                pct_s(u.get("vehicle"))
            )
        })
        .collect();
    if !rows.is_empty() {
        parts.push(format!(
            "GROUPS ({} of {}, nearest to contacts first):\n{}",
            rows.len(),
            units.len(),
            rows.join("\n")
        ));
    }
    if contacts.is_empty() {
        parts.push("CONTACTS: none known".into());
    } else {
        let lines: Vec<String> = contacts
            .iter()
            .take(30)
            .map(|c| {
                format!(
                    "{} pos=[{},{}] {}",
                    py_str(c.get("id").unwrap_or(&Value::Null)),
                    first_pos(c, 0),
                    first_pos(c, 1),
                    pct_s(c.get("type"))
                )
            })
            .collect();
        parts.push(format!(
            "CONTACTS (enemies your groups actually know about):\n{}",
            lines.join("\n")
        ));
    }
    if let Some(Value::Array(ev)) = state.get("events").filter(|v| truthy(Some(v))) {
        let tail = &ev[ev.len().saturating_sub(30)..];
        parts.push(format!(
            "FRONT (strength, control): {}",
            clip(&dumps(&json!(tail)), 800)
        ));
    }
    if let Some(Value::Array(acks)) = state.get("acks").filter(|v| truthy(Some(v))) {
        let ok = acks.iter().filter(|a| truthy(a.get("ok"))).count();
        parts.push(format!(
            "ACKS (recent orders: accepted/rejected): {ok} ok, {} rejected",
            acks.len() - ok
        ));
    }
    if let Some(f) = state.get("factions").filter(|v| truthy(Some(v))) {
        parts.push(format!("FACTIONS: {}", clip(&dumps(f), 600)));
    }
    if let Some(n) = state.get("notes").filter(|v| truthy(Some(v))) {
        parts.push(format!("NOTES: {}", clip(&py_str(n), 600)));
    }
    parts.push(
        "Answer now with the JSON object only. Decide quickly; do not deliberate at length.".into(),
    );
    let mut text = parts.join("\n");
    if !extra.is_empty() {
        text.push('\n');
        text += extra;
    }
    if ctx_chars >= 0 && text.chars().count() > ctx_chars as usize {
        text = clip(&text, ctx_chars as usize);
    }
    text
}

// ---- уровни штаба ----------------------------------------------------------------------------------------------------

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// `repr()` значения JSON по правилам Python (для списков координат в тексте указаний и сводки).
fn py_repr(v: &Value) -> String {
    match v {
        Value::String(s) => {
            if s.contains('\'') && !s.contains('"') {
                format!("\"{s}\"")
            } else {
                format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
            }
        }
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", py_repr(&json!(k)), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => py_str(other),
    }
}

/// `str(x)`: строка как есть, остальное — `repr`.
fn py_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// Итог хода уровня: что вернуть в `tick` и сколько команд ушло.
fn run_level(app: &App, cfg: &Value, lv: &str) -> Value {
    let dir = arma_dir(app);
    let lc = cfg["levels"][lv].clone();
    let model = py_text(lc.get("model").unwrap_or(&json!("")));
    let r = (|| -> Result<Value, ModelErr> {
        let idx = LEVELS.iter().position(|x| *x == lv).unwrap_or(0);
        let mut higher: Vec<String> = {
            let st = levels_state();
            LEVELS[..idx]
                .iter()
                .filter_map(|h| {
                    st.report
                        .get(*h)
                        .filter(|r| !r.is_empty())
                        .map(|r| format!("[{h}] {r}"))
                })
                .collect()
        };
        if lv != "helper" {
            if let Some(r) = levels_state().report.get("helper").filter(|r| !r.is_empty()) {
                higher.push(format!("[helper] {r}"));
            }
        }
        let extra = if higher.is_empty() {
            String::new()
        } else {
            format!("DIRECTIVES FROM OTHER LEVELS:\n{}", higher.join("\n"))
        };
        let prompt = build_context_prompt(&dir, cfg, lv, &extra);
        let started = now();
        let system = match lc.get("prompt") {
            Some(p) if truthy(Some(p)) => py_text(p),
            _ => default_role_prompt(lv).to_string(),
        };
        let ans = models::call_model(
            app,
            &model,
            &system,
            &prompt,
            level_tokens(lv),
            level_timeout(lv),
            "low",
        )?;
        if ans.trim().is_empty() {
            return Err(ModelErr::value(
                "empty answer (model spent the token budget on reasoning or returned no content)",
            ));
        }
        let mut cmds = parse_llm_commands(&ans);
        // Один исполнитель: отделения двигает нижний включённый уровень штаба. Верхние уровни и советник только
        // направляют его указаниями — три модели не спорят за одно отделение.
        let ch = chain(cfg);
        let executor = ch.last().copied().unwrap_or("");
        let mut intent = String::new();
        if lv != executor {
            let orders: Vec<String> = cmds
                .iter()
                .filter(|c| c["action"] != "message")
                .map(|c| {
                    let what = ["target", "pos", "stance", "formation"]
                        .iter()
                        .find_map(|k| c.get(*k).filter(|v| truthy(Some(v))))
                        .map(py_text)
                        .unwrap_or_default();
                    format!(
                        "{} {} {}",
                        py_text(&c["action"]),
                        c.get("group").map(py_text).unwrap_or_default(),
                        what
                    )
                })
                .collect();
            if !orders.is_empty() {
                intent = format!(" | intent: {}", clip(&orders.join("; "), 400));
            }
            cmds.retain(|c| c["action"] == "message");
        }
        // ответ, пришедший после того, как игра закрыта, не должен попасть в очередь следующей партии
        if !cmds.is_empty() && state_is_fresh(&load_state(&dir)) {
            enqueue_commands(&dir, &cmds, lv);
        }
        let report = re_json_obj()
            .find(&ans)
            .and_then(|m| loads(m.as_str()))
            .and_then(|d| d.as_object().and_then(|o| o.get("report").cloned()))
            .filter(|r| truthy(Some(r)))
            .map(|r| py_text(&r))
            .unwrap_or_default();
        let base = if report.is_empty() {
            clip(&ans, 200)
        } else {
            report
        };
        levels_state()
            .report
            .insert(lv.into(), clip(&(clip(&base, 300) + &intent), 700));
        append_log(
            &dir,
            json!({"type": "llm", "level": lv, "model": lc.get("model").cloned().unwrap_or(Value::Null),
                "answer": clip(&ans, 1000), "commands": cmds.len(), "seconds": round1(now() - started)}),
        );
        Ok(json!({"ok": true, "commands": cmds.len(), "answer": clip(&ans, 500)}))
    })();
    let out = match r {
        Ok(v) => v,
        Err(e) => {
            append_log(
                &dir,
                json!({"type": "error", "level": lv, "model": lc.get("model").cloned().unwrap_or(json!("")), "error": e.brief()}),
            );
            json!({"ok": false, "error": e.etype})
        }
    };
    levels_state().busy.remove(lv);
    out
}

/// `tick_once(wait, force)`. wait/force — ручной ход из интерфейса: все включённые уровни, с ожиданием ответа.
/// Фоновый ход (`wait=false, force=false`) — только уровни, которым пора, параллельно.
pub fn tick_once(app: &App, wait: bool, force: bool) -> Value {
    let dir = arma_dir(app);
    let cfg = load_config(&dir);
    if !truthy(cfg.get("enabled")) {
        return json!({"enabled": false});
    }
    if !state_is_fresh(&load_state(&dir)) {
        let first = !std::mem::replace(&mut levels_state().idle_logged, true);
        if first {
            append_log(
                &dir,
                json!({"type": "idle", "reason": "no fresh game state; models are not called"}),
            );
        }
        return json!({"idle": true, "reason": "no fresh game state"});
    }
    levels_state().idle_logged = false;
    let t = now();
    let tick = cfg
        .get("tick_seconds")
        .filter(|v| truthy(Some(v)))
        .and_then(py_number)
        .map(|f| f.trunc())
        .unwrap_or(20.0)
        .max(5.0);
    let Some(shared) = crate::app::global() else {
        return json!({"started": 0});
    };
    let (tx, rx) = std::sync::mpsc::channel::<(String, Value)>();
    let mut started = 0usize;
    for lv in LEVELS {
        let lc = &cfg["levels"][lv];
        if !truthy(lc.get("enabled")) || !truthy(lc.get("model")) {
            continue;
        }
        {
            let mut st = levels_state();
            let due = force || t - st.last.get(lv).copied().unwrap_or(0.0) >= tick.max(level_period(lv));
            if !due || st.busy.contains(lv) {
                continue;
            }
            st.busy.insert(lv.into());
            st.last.insert(lv.into(), t);
        }
        let (app2, cfg2, tx2) = (shared.clone(), cfg.clone(), tx.clone());
        let spawned = std::thread::Builder::new()
            .name(format!("arma3-{lv}"))
            .spawn(move || {
                let r = run_level(&app2, &cfg2, lv);
                let _ = tx2.send((lv.to_string(), r));
            });
        if spawned.is_ok() {
            started += 1;
        } else {
            levels_state().busy.remove(lv);
        }
    }
    drop(tx);
    if !wait {
        return json!({"started": started});
    }
    let mut results = Map::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(205); // max(LEVEL_TIMEOUT) + 5
    for _ in 0..started {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok((lv, r)) => {
                results.insert(lv, r);
            }
            Err(_) => break,
        }
    }
    Value::Object(results)
}

// ---- рация -----------------------------------------------------------------------------------------------------------

/// Цель, которую наблюдает игрок: (метка, имя, x, y, дальность, азимут).
type RadioTarget = (String, String, f64, f64, i64, i64);

/// `_radio_targets(row)`. Старые сборки игры присылают только имена — для них целей нет.
fn radio_targets(row: &Value) -> Vec<RadioTarget> {
    let (px, py) = match row.get("pos") {
        Some(p) if truthy(Some(p)) => xy(Some(p)).unwrap_or((0.0, 0.0)),
        _ => (0.0, 0.0),
    };
    let mut out: Vec<RadioTarget> = vec![];
    for k in row.get("known").and_then(Value::as_array).into_iter().flatten() {
        let Some(a) = k.as_array().filter(|a| a.len() >= 3) else {
            continue;
        };
        let (Some(x), Some(y)) = (py_number(&a[1]), py_number(&a[2])) else {
            continue;
        };
        let (dx, dy) = (x - px, y - py);
        out.push((
            format!("K{}", out.len() + 1),
            py_text(&a[0]),
            x,
            y,
            dx.hypot(dy).round_ties_even() as i64,
            (dx.atan2(dy).to_degrees().round_ties_even() as i64).rem_euclid(360),
        ));
    }
    out
}

/// `_radio_actions(data, row, targets, world_size)`: действия дежурного → команды игре. Неизвестное и небезопасное
/// отбрасывается, ничего не додумывается.
fn radio_actions(data: &Value, row: &Value, targets: &[RadioTarget], world_size: f64) -> Vec<Value> {
    let call = match row.get("id") {
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        Some(v) => py_number(v),
        None => None,
    };
    let Some(call) = call.filter(|c| c.is_finite()).map(|c| c.trunc() as i64) else {
        return vec![];
    };
    let Some((px, py)) = xy(row.get("pos")) else {
        return vec![];
    };
    let said = row.get("text").map(py_text).unwrap_or_default().to_lowercase();
    let mut out = vec![];
    let mut support_used = false;
    for a in data
        .get("actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(3)
    {
        if !a.is_object() {
            continue;
        }
        let what = a.get("do").and_then(Value::as_str).unwrap_or("");
        let kind = a
            .get(if what == "support" { "kind" } else { "order" })
            .and_then(Value::as_str)
            .unwrap_or("");
        if !radio_kinds(what).contains(&kind) {
            continue;
        }
        let label = a.get("target").map(py_text).unwrap_or_default().to_uppercase();
        // место: цель из списка, иначе азимут и дальность от игрока, иначе координаты
        let by_bearing = match (
            a.get("bearing").and_then(py_number),
            a.get("distance").and_then(py_number),
        ) {
            (Some(b), Some(d)) if d > 0.0 && d <= 40000.0 => Some((b, d)),
            _ => None,
        };
        let by_pos = a
            .get("pos")
            .and_then(Value::as_array)
            .filter(|p| p.len() >= 2)
            .and_then(|p| Some((py_number(&p[0])?, py_number(&p[1])?)));
        let mut place: Option<(f64, f64)> =
            if let Some(t) = targets.iter().find(|t| t.0 == label) {
                Some((t.2, t.3))
            } else if let Some((b, d)) = by_bearing {
                let rad = b.to_radians();
                Some((px + d * rad.sin(), py + d * rad.cos()))
            } else {
                by_pos
            };
        if what == "support" {
            // один огневой налёт на вызов, всегда с явным местом и никогда по вызывающему, если он не просил словами
            let Some((x, y)) = place else { continue };
            if support_used {
                continue;
            }
            if (x - px).hypot(y - py) < 150.0 && !said.contains("на себя") {
                continue;
            }
            support_used = true;
        } else if place.is_none() {
            if what == "squad" && kind == "move" {
                continue;
            }
            place = Some((px, py));
        }
        let limit = if world_size != 0.0 { world_size } else { 1e6 };
        let (x, y) = place.unwrap_or((px, py));
        let fit = |v: f64| v.clamp(0.0, limit).round_ties_even() as i64;
        out.push(json!({"action": "radio", "call": call, "do": what, "kind": kind, "pos": [fit(x), fit(y)]}));
    }
    out
}

/// Ответ дежурного короче 300 знаков: обрезка по концу предложения, не посреди слова.
fn radio_shorten(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 300 {
        return text.to_string();
    }
    let head: String = chars[..300].iter().collect();
    let cut = [". ", "! ", "? ", "; "]
        .iter()
        .filter_map(|p| head.rfind(p).map(|b| head[..b].chars().count()))
        .max();
    match cut {
        Some(c) if c > 80 => chars[..=c].iter().collect(),
        _ => {
            let base = head.rsplit_once(' ').map(|x| x.0).unwrap_or(&head);
            format!("{base}...")
        }
    }
}

/// `_radio_reply(cfg, state, row)`: ответ дежурного штаба на вызов игрока; игрок всегда слышит ответ, даже когда
/// модель медлит или недоступна.
fn radio_reply(app: &App, cfg: &Value, state: &Value, row: &Value) {
    let dir = arma_dir(app);
    let rc = cfg.get("radio").cloned().unwrap_or(json!({}));
    let level_model = |lv: &str| cfg["levels"][lv].get("model").filter(|m| truthy(Some(m))).map(py_text);
    let model = rc
        .get("model")
        .filter(|m| truthy(Some(m)))
        .map(py_text)
        .or_else(|| level_model("tactical"))
        .or_else(|| LEVELS.iter().find_map(|lv| level_model(lv)))
        .unwrap_or_default();
    let mut prompt = match rc.get("prompt") {
        Some(p) if truthy(Some(p)) => py_text(p),
        _ => DEFAULT_RADIO_PROMPT.to_string(),
    };
    if !prompt.contains("\"actions\"") {
        // указание, сохранённое до того, как дежурный научился действовать, оставило бы его отвечать только словами
        prompt = DEFAULT_RADIO_PROMPT.to_string();
    }
    let mut text = String::new();
    let mut actions: Vec<Value> = vec![];
    let started = now();
    let player = row.get("text").map(py_text).unwrap_or_default();
    let r = (|| -> Result<(), ModelErr> {
        let front = match state.get("events") {
            Some(e) if truthy(Some(e)) => e.clone(),
            _ => json!([]),
        };
        let targets = radio_targets(row);
        let known: Vec<Value> = match row.get("known") {
            Some(Value::Array(k)) => k.clone(),
            _ => vec![],
        };
        let seen = if targets.is_empty() {
            let s = known.iter().map(py_text).collect::<Vec<_>>().join(", ");
            if s.is_empty() {
                "нет".to_string()
            } else {
                s
            }
        } else {
            targets
                .iter()
                .map(|t| format!("{} {}, {} м, азимут {:03}", t.0, t.1, t.4, t.5))
                .collect::<Vec<_>>()
                .join("; ")
        };
        let squad = row
            .get("squad")
            .and_then(Value::as_array)
            .filter(|s| s.len() == 2);
        let pos2: Vec<Value> = row
            .get("pos")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(2)
            .map(|v| json!(py_number(v).unwrap_or(0.0).round_ties_even() as i64))
            .collect();
        let or_q = |k: &str| row.get(k).map(py_text).unwrap_or_else(|| "?".into());
        let mut user = format!(
            "ВЫЗОВ ИГРОКА: {}\nКвадрат: {}. Позиция игрока: {}, смотрит по азимуту {}. Техника игрока: {}.\nОтделение игрока: {}\nСводка: {}\nЦЕЛИ (их наблюдает игрок): {}\nФронт (боеспособность, контроль) [союзники, противник]: {}\nОтветь JSON-объектом.",
            clip(&player, 300),
            or_q("grid"),
            py_repr(&json!(pos2)),
            or_q("dir"),
            or_q("vehicle"),
            match squad {
                Some(s) => format!(
                    "{} бойцов ИИ, игрок {}",
                    py_text(&s[0]),
                    if truthy(Some(&s[1])) { "командир" } else { "не командир" }
                ),
                None => "нет данных".into(),
            },
            match row.get("sitrep") {
                Some(s) if truthy(Some(s)) => py_text(s),
                _ => "нет данных".into(),
            },
            seen,
            clip(&dumps(&front), 300)
        );
        let legacy = row.get("dir").is_none();
        if legacy {
            // сборка игры, выпущенная до действий дежурного: не обещать того, что она не исполнит
            user += " В этой версии игры действия недоступны: actions оставь пустым; поддержку игрок заказывает в меню штаба (Ctrl+F2).";
        }
        let raw = models::call_model(app, &model, &prompt, &user, 2500, 40.0, "low")?;
        let raw = raw.trim();
        match re_json_obj().find(raw).and_then(|m| loads(m.as_str())) {
            Some(data) if data.is_object() => {
                text = match data.get("say") {
                    Some(s) if truthy(Some(s)) => py_text(s).trim().to_string(),
                    _ => String::new(),
                };
                if !legacy {
                    let world = state.get("world_size").and_then(py_number).unwrap_or(0.0);
                    actions = radio_actions(&data, row, &targets, world);
                }
                if text.is_empty() && !actions.is_empty() {
                    text = "Принял, выполняю.".into();
                }
            }
            _ => text = raw.to_string(),
        }
        text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        text = radio_shorten(&text);
        Ok(())
    })();
    if let Err(e) = r {
        append_log(
            &dir,
            json!({"type": "error", "level": "radio", "model": model, "error": e.brief()}),
        );
    }
    if text.is_empty() {
        text = "Штаб на связи, но канал неустойчив. Повторите запрос через минуту.".into();
    }
    if state_is_fresh(&load_state(&dir)) {
        let mut cmds = vec![json!({"action": "message", "text": text, "channel": "hq"})];
        cmds.extend(actions.iter().cloned());
        enqueue_commands(&dir, &cmds, "radio");
    }
    let acts: Vec<Value> = actions
        .iter()
        .map(|a| json!([a["do"], a["kind"], a["pos"]]))
        .collect();
    append_log(
        &dir,
        json!({"type": "radio", "player": clip(&player, 200), "reply": text, "actions": acts, "seconds": round1(now() - started)}),
    );
}

/// `radio_tick()`: ответы на новые вызовы игрока по рации. Идёт на каждом шаге фонового хода, от темпа уровней штаба
/// не зависит.
pub fn radio_tick(app: &App) -> usize {
    let dir = arma_dir(app);
    let cfg = load_config(&dir);
    if cfg["radio"].get("enabled") == Some(&json!(false)) {
        return 0;
    }
    let state = load_state(&dir);
    if !state_is_fresh(&state) {
        return 0;
    }
    let Some(shared) = crate::app::global() else {
        return 0;
    };
    let num = |v: Option<&Value>| -> Option<f64> {
        match v {
            Some(v) if !truthy(Some(v)) => Some(0.0),
            None => Some(0.0),
            Some(Value::String(s)) => s.trim().parse().ok(),
            Some(v) => py_number(v),
        }
    };
    let mut started = 0;
    for row in state.get("radio").and_then(Value::as_array).into_iter().flatten() {
        if !row.is_object() {
            continue;
        }
        let key = dumps(&json!([state.get("session"), row.get("id")]));
        if !levels_state().radio_seen.insert(key) {
            continue;
        }
        // вызовы, сделанные задолго до того, как хаб начал слушать, — история, а не то, на что отвечают сейчас
        if let (Some(t), Some(at)) = (num(state.get("simulation_time")), num(row.get("time"))) {
            if t - at > 90.0 {
                continue;
            }
        }
        let (app2, cfg2, state2, row2) = (shared.clone(), cfg.clone(), state.clone(), row.clone());
        if std::thread::Builder::new()
            .name("arma3-radio".into())
            .spawn(move || radio_reply(&app2, &cfg2, &state2, &row2))
            .is_ok()
        {
            started += 1;
        }
    }
    started
}

// ---- персонажи -------------------------------------------------------------------------------------------------------

/// `story_reply(character_id, player_text)`: реплика персонажа с его памятью.
pub fn story_reply(app: &App, character_id: &str, player_text: &str) -> Result<Value, ModelErr> {
    let dir = arma_dir(app);
    let cfg = load_config(&dir);
    let Some(ch) = cfg["characters"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c.get("id").and_then(Value::as_str) == Some(character_id))
    else {
        return Ok(json!({"error": "unknown character"}));
    };
    let mut mem = load_character_memory(&dir, character_id);
    if !mem.is_object() {
        return Err(ModelErr::new(
            "AttributeError",
            "character memory is not an object",
        ));
    }
    let system = match ch.get("prompt") {
        Some(p) if truthy(Some(p)) => py_text(p),
        _ => default_role_prompt("story").to_string(),
    };
    let facts_all: Vec<Value> = mem
        .get("facts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut lines = vec![];
    for f in &facts_all[facts_all.len().saturating_sub(20)..] {
        match f.as_str() {
            Some(s) => lines.push(format!("- {s}")),
            None => {
                return Err(ModelErr::new(
                    "TypeError",
                    "can only concatenate str (not \"int\") to str",
                ))
            }
        }
    }
    let facts = lines.join("\n");
    let user = format!(
        "MEMORY:\n{}\n\nPLAYER: {}",
        if facts.is_empty() { "(none)" } else { &facts },
        clip(player_text, 2000)
    );
    let model = ch.get("model").map(py_text).unwrap_or_default();
    let ans = models::call_model(app, &model, &system, &user, 512, 90.0, "low")?;
    let mut log: Vec<Value> = mem
        .get("log")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    log.push(json!({"ts": now(), "player": clip(player_text, 500), "npc": clip(&ans, 1000)}));
    let keep = log.len().saturating_sub(200);
    mem["log"] = json!(log[keep..]);
    if ans.chars().count() > 40 {
        let mut facts = facts_all;
        facts.push(json!(clip(&ans, 200)));
        let keep = facts.len().saturating_sub(50);
        mem["facts"] = json!(facts[keep..]);
    }
    save_character_memory(&dir, character_id, &mem)
        .map_err(|e| ModelErr::new("OSError", e.to_string()))?;
    append_log(
        &dir,
        json!({"type": "story", "character": character_id, "player": clip(player_text, 300), "npc": clip(&ans, 500)}),
    );
    Ok(json!({"reply": ans}))
}

// ---- мост игры (arma3_mod\relay.py) ----------------------------------------------------------------------------------

/// Запуск моста: сценарий исполняется с папкой данных этого хаба (`ARMA_DIR` и файлы очереди, состояния и курсора),
/// где бы ни лежала папка данных; код выхода сценария (3 — канал занят) сохраняется.
const RELAY_RUNNER: &str = r#"
import sys, pathlib
path, arma = sys.argv[1], pathlib.Path(sys.argv[2])
g = {"__name__": "bf_relay", "__file__": path}
with open(path, encoding="utf-8") as f:
    exec(compile(f.read(), path, "exec"), g)
g.update(ARMA_DIR=arma, COMMANDS_PATH=arma / "commands.jsonl", STATE_PATH=arma / "state.json",
         CURSOR_PATH=arma / ("relay-v2-" + g["CHANNEL"] + ".json"))
g["main"]()
"#;

/// `_start_relay()`: мост игры — сценарий Python `arma3_mod\relay.py` (рядом с хабом, иначе вшитая копия); нет
/// Python — моста нет. Код выхода 3 — каналом уже владеет другой мост: повтор не раньше чем через 10 минут.
/// `BLACKFOX_NO_ARMA3_RELAY=1` — мост не запускается (копии хаба в тестах не должны занимать канал игры).
fn start_relay(app: &App, r: &mut Runner) {
    if std::env::var_os("BLACKFOX_NO_ARMA3_RELAY").is_some_and(|v| !v.is_empty() && v != "0") {
        return;
    }
    let alive = r
        .relay
        .as_mut()
        .is_some_and(|c| matches!(c.try_wait(), Ok(None)));
    if alive {
        return;
    }
    if let Some(mut old) = r.relay.take() {
        if matches!(old.try_wait(), Ok(Some(st)) if st.code() == Some(3)) {
            // exit code 3 = каналом владеет другой мост; не перезапускать по кругу
            r.relay_retry_at = now() + 600.0;
        }
    }
    if now() < r.relay_retry_at {
        return;
    }
    let Some(py) = crate::toolbox::python() else {
        return;
    };
    let Some(relay) = fun::relay_script(app) else {
        return;
    };
    let dir = arma_dir(app);
    ensure_dirs(&dir);
    let Ok(log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("relay.log"))
    else {
        return;
    };
    let Ok(log2) = log.try_clone() else { return };
    let mut cmd = std::process::Command::new(py);
    cmd.arg("-c")
        .arg(RELAY_RUNNER)
        .arg(&relay)
        .arg(&dir)
        .current_dir(&app.base)
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(std::process::Stdio::null())
        .stdout(log)
        .stderr(log2);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    r.relay = cmd.spawn().ok();
    if let Some(c) = &r.relay {
        bind_to_hub(c);
    }
}

/// Мост снимается вместе с хабом (Job Object «kill on close»; дескриптор живёт до конца процесса хаба), даже при
/// аварийном завершении: мост, переживший хаб, держал бы канал игры с чужой папкой данных. Python-хаб оставлял мост
/// работать; новый хаб запускает свой через 5 секунд после старта.
#[cfg(windows)]
fn bind_to_hub(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    static JOB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    // SAFETY: вызовы WinAPI с проверкой результата; структура инициализирована нулями; дескриптор задания не
    // закрывается до выхода из процесса.
    unsafe {
        let job = *JOB.get_or_init(|| {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return 0;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                CloseHandle(h);
                return 0;
            }
            h as usize
        });
        if job != 0 {
            AssignProcessToJobObject(job as HANDLE, child.as_raw_handle() as HANDLE);
        }
    }
}

#[cfg(not(windows))]
fn bind_to_hub(_child: &Child) {}

/// `_stop_relay()`.
fn stop_relay(r: &mut Runner) {
    if let Some(mut c) = r.relay.take() {
        if matches!(c.try_wait(), Ok(None)) {
            let _ = c.kill();
        }
    }
}

// ---- фоновый ход -----------------------------------------------------------------------------------------------------

/// `runner_loop()`: короткий шаг (3 с); темп каждого уровня ограничен внутри `tick_once`.
fn runner_loop(app: Arc<App>, generation: u64) {
    loop {
        {
            let r = runner();
            if r.stop || r.generation != generation {
                break;
            }
        }
        radio_tick(&app);
        tick_once(&app, false, false);
        let r = runner();
        if r.stop || r.generation != generation {
            break;
        }
        let _ = WAKE.wait_timeout_while(r, Duration::from_secs(3), |r| {
            !r.stop && r.generation == generation
        });
    }
    let mut r = runner();
    if r.generation == generation {
        r.running = false;
    }
}

/// `start_runner()`.
pub fn start_runner(app: &App) -> bool {
    let mut r = runner();
    if r.running && !r.stop {
        return true;
    }
    let Some(shared) = crate::app::global() else {
        return false;
    };
    r.generation += 1;
    r.stop = false;
    r.running = true;
    let generation = r.generation;
    if std::thread::Builder::new()
        .name("arma3-runner".into())
        .spawn(move || runner_loop(shared, generation))
        .is_err()
    {
        r.running = false;
        return false;
    }
    start_relay(app, &mut r);
    true
}

/// `stop_runner()`. Под надзором мост остаётся работать: хаб по-прежнему видит, когда началась миссия.
pub fn stop_runner() -> bool {
    let mut r = runner();
    r.stop = true;
    r.auto = false;
    if !r.watch {
        stop_relay(&mut r);
    }
    WAKE.notify_all();
    true
}

fn is_running() -> bool {
    let r = runner();
    r.running && !r.stop
}

fn config_refs(cfg: &Value) -> Vec<String> {
    let mut refs = vec![];
    for lv in cfg.get("levels").and_then(Value::as_object).into_iter().flatten() {
        refs.push(lv.1.get("model").map(py_text).unwrap_or_default());
    }
    for c in cfg.get("characters").and_then(Value::as_array).into_iter().flatten() {
        refs.push(c.get("model").map(py_text).unwrap_or_default());
    }
    refs.retain(|r| !r.is_empty() && r != "None");
    refs
}

/// `maybe_autostart(state)`: автозапуск по событию начала сценария. Клиент CLI автозапуском не поднимается — его
/// запускает только супер-админ кнопкой «Старт» (с паролем).
pub fn maybe_autostart(app: &App, state: &Value) -> bool {
    let dir = arma_dir(app);
    let mut cfg = load_config(&dir);
    if !truthy(cfg.get("auto_start")) || truthy(cfg.get("enabled")) {
        return false;
    }
    if !scenario_started(state) {
        return false;
    }
    if models::uses_cli(app, &config_refs(&cfg)) {
        append_log(
            &dir,
            json!({"type": "autostart_skipped", "reason": "cli_model_needs_super_admin"}),
        );
        return false;
    }
    cfg["enabled"] = json!(true);
    let _ = save_config(&dir, &cfg);
    start_runner(app);
    append_log(&dir, json!({"type": "autostart", "reason": "scenario_start"}));
    true
}

/// `save_state(state)`: состояние игры от моста и проверка автозапуска.
pub fn save_state(app: &App, state: &mut Value) -> std::io::Result<()> {
    write_state(&arma_dir(app), state)?;
    maybe_autostart(app, state);
    Ok(())
}

/// Один шаг надзора (`_watch_loop`): мост жив; с auto_start модели просыпаются, когда миссия идёт, и замолкают (без
/// расхода токенов) примерно через две минуты после того, как состояние игры перестало обновляться.
fn watch_step(app: &App) {
    let dir = arma_dir(app);
    start_relay(app, &mut runner());
    let mut cfg = load_config(&dir);
    let state = load_state(&dir);
    let fresh = state_is_fresh(&state);
    let (running, auto) = {
        let r = runner();
        (r.running && !r.stop, r.auto)
    };
    let updated = state.get("updated").and_then(py_number).unwrap_or(0.0);
    if truthy(cfg.get("auto_start")) && fresh && !running {
        cfg["enabled"] = json!(true);
        let _ = save_config(&dir, &cfg);
        start_runner(app);
        runner().auto = true;
        append_log(
            &dir,
            json!({"type": "autostart", "reason": "live game state", "session": state.get("session")}),
        );
    } else if auto && running && now() - updated > 120.0 {
        stop_runner();
        cfg["enabled"] = json!(false);
        let _ = save_config(&dir, &cfg);
        append_log(&dir, json!({"type": "autostop", "reason": "game state stale"}));
    }
}

/// `boot()`: надзор за мостом игры и автозапуском — один поток на процесс хаба, шаг 5 секунд.
pub fn boot() {
    {
        let mut r = runner();
        if r.watch {
            return;
        }
        r.watch = true;
    }
    crate::app::spawn_bg("arma3-watch", |app| loop {
        if app.stopping.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        watch_step(app);
        std::thread::sleep(Duration::from_secs(5));
    });
}

/// `status()`.
pub fn status(app: &App) -> Value {
    let cfg = load_config(&arma_dir(app));
    let mut levels = Map::new();
    for lv in LEVELS {
        let l = &cfg["levels"][lv];
        levels.insert(
            lv.into(),
            json!({"enabled": l.get("enabled"), "model": l.get("model").cloned().unwrap_or(json!(""))}),
        );
    }
    json!({"enabled": cfg.get("enabled").cloned().unwrap_or(json!(false)), "running": is_running(), "levels": levels,
        "characters": cfg["characters"].as_array().map_or(0, Vec::len), "models": models::list_models(app).len()})
}

// ---- маршрут ---------------------------------------------------------------------------------------------------------

/// `int(x or default)` из настроек интерфейса: число, строка с числом, bool; иное — ошибка (в Python — 500).
fn py_int_or(v: Option<&Value>, default: i64) -> Result<i64, String> {
    match v {
        Some(v) if truthy(Some(v)) => match v {
            Value::Number(n) => n
                .as_i64()
                .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64))
                .ok_or_else(|| "int(): число вне диапазона".to_string()),
            Value::Bool(b) => Ok(i64::from(*b)),
            Value::String(s) => crate::security::py_strip(s)
                .replace('_', "")
                .parse()
                .map_err(|_| format!("invalid literal for int() with base 10: {s:?}")),
            other => Err(format!("int() argument must be a string or a number, not {}", if other.is_array() { "'list'" } else { "'dict'" })),
        },
        _ => Ok(default),
    }
}

/// `str(x or default)[:n]`.
fn str_or(v: Option<&Value>, default: &str, n: usize) -> String {
    match v {
        Some(v) if truthy(Some(v)) => clip(&py_text(v), n),
        _ => clip(default, n),
    }
}

fn io_500(c: &Ctx<'_>, e: std::io::Error) -> Resp {
    Resp::json(500, &c.app.internal_error(c.req, &format!("OSError: {e}"), "arma3"))
}

/// `save`: настройки из интерфейса поверх сохранённых (рация и неизвестные ключи остаются как были).
fn save_action(c: &Ctx<'_>, cfg: &Value) -> Resp {
    let dir = arma_dir(c.app);
    let mut cur = load_config(&dir);
    cur["enabled"] = json!(truthy(cfg.get("enabled")));
    cur["auto_start"] = json!(truthy(cfg.get("auto_start")));
    let nums = py_int_or(cfg.get("tick_seconds"), 20)
        .and_then(|t| py_int_or(cfg.get("context_chars"), 8000).map(|x| (t, x)));
    let (tick, ctx_chars) = match nums {
        Ok(x) => x,
        Err(e) => {
            return Resp::json(
                500,
                &c.app.internal_error(c.req, &format!("ValueError: {e}"), "arma3"),
            )
        }
    };
    cur["tick_seconds"] = json!(tick.clamp(5, 3600));
    cur["context_chars"] = json!(ctx_chars.clamp(1000, 200000));
    for lv in LEVELS {
        let src = cfg
            .get("levels")
            .and_then(|l| l.get(lv))
            .cloned()
            .unwrap_or(json!({}));
        cur["levels"][lv]["enabled"] = json!(truthy(src.get("enabled")));
        cur["levels"][lv]["model"] = json!(str_or(src.get("model"), "", 120));
        cur["levels"][lv]["prompt"] = json!(str_or(src.get("prompt"), default_role_prompt(lv), 8000));
    }
    if let Some(chars) = cfg.get("characters").and_then(Value::as_array) {
        let list: Vec<Value> = chars
            .iter()
            .filter(|ch| ch.is_object() && truthy(ch.get("id")))
            .take(MAX_CHARACTERS)
            .map(|ch| {
                json!({"id": str_or(ch.get("id"), "", 64), "name": str_or(ch.get("name"), "", 120),
                    "model": str_or(ch.get("model"), "", 120), "prompt": str_or(ch.get("prompt"), "", 8000)})
            })
            .collect();
        cur["characters"] = json!(list);
    }
    if let Err(e) = save_config(&dir, &cur) {
        return io_500(c, e);
    }
    let role = if c.role.is_empty() { "admin" } else { &c.role };
    c.app.audit("arma3_save", c.ip(), "", role);
    Resp::json(200, &json!({"ok": true, "config": cur}))
}

/// `POST /api/arma3` (`r_arma3`).
pub fn r_arma3(c: &mut Ctx<'_>, body: &Value) -> Resp {
    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    let dir = arma_dir(c.app);
    if action.starts_with("fun_") {
        // Вкладка «Arma 3 AI Fun» v2 (docs/ARMA3_FUN.md): опасное — супер-админ с повторным паролем (step-up).
        let role = if c.role.is_empty() {
            c.app.client_role(c.req).unwrap_or_default()
        } else {
            c.role.clone()
        };
        let who = format!("хаб: {}", if role.is_empty() { "admin" } else { &role });
        let (code, obj) = fun::handle(c, action, body, &who);
        if ARMA3_FUN_AUDIT.contains(&action) {
            let name = ["name", "id"]
                .iter()
                .find_map(|k| body.get(*k).filter(|v| truthy(Some(v))))
                .map(py_text)
                .unwrap_or_default();
            let detail = format!(
                "{action} {name}{} -> {code}",
                if truthy(body.get("on")) { " on" } else { "" }
            );
            c.app.audit("arma3_fun", c.ip(), &clip(&detail, 200), &role);
        }
        return Resp::json(code, &obj);
    }
    match action {
        "status" => return Resp::json(200, &status(c.app)),
        "get" => {
            return Resp::json(
                200,
                &json!({"config": load_config(&dir), "state": load_state(&dir), "models": models::list_models(c.app),
                    "log": read_log(&dir, 100)}),
            )
        }
        "save" => {
            return match body.get("config").filter(|v| v.is_object()) {
                Some(cfg) => save_action(c, cfg),
                None => Resp::json(400, &json!({"error": "config object required"})),
            }
        }
        _ => {}
    }
    if matches!(action, "start" | "tick" | "story") {
        // CLI-клиент (Claude Code, Codex) исполняется на машине хаба: как в чате — только супер-админ с паролем
        let cur = load_config(&dir);
        if models::uses_cli(c.app, &config_refs(&cur)) {
            if let Some(deny) = c.app.require_super(c.req, true, "CLI-клиент на машине хаба для Arma 3") {
                return deny;
            }
        }
    }
    match action {
        "start" => {
            let mut cfg = load_config(&dir);
            cfg["enabled"] = json!(true);
            if let Err(e) = save_config(&dir, &cfg) {
                return io_500(c, e);
            }
            start_runner(c.app);
            Resp::json(200, &json!({"ok": true, "running": true}))
        }
        "stop" => {
            stop_runner();
            let mut cfg = load_config(&dir);
            cfg["enabled"] = json!(false);
            if let Err(e) = save_config(&dir, &cfg) {
                return io_500(c, e);
            }
            Resp::json(200, &json!({"ok": true, "running": false}))
        }
        "tick" => Resp::json(200, &tick_once(c.app, true, true)),
        "push_state" => match body.get("state").filter(|v| v.is_object()) {
            Some(st) => {
                let mut st = st.clone();
                match save_state(c.app, &mut st) {
                    Ok(()) => Resp::json(200, &json!({"ok": true})),
                    Err(e) => io_500(c, e),
                }
            }
            None => Resp::json(400, &json!({"error": "state object required"})),
        },
        "poll_commands" => Resp::json(200, &json!({"commands": drain_commands(&dir)})),
        "story" => {
            let cid = str_or(body.get("character"), "", usize::MAX);
            let text = str_or(body.get("text"), "", 2000);
            if cid.is_empty() || text.is_empty() {
                return Resp::json(400, &json!({"error": "character and text required"}));
            }
            match story_reply(c.app, &cid, &text) {
                Ok(v) => Resp::json(200, &v),
                Err(e) => Resp::json(502, &json!({"error": e.brief()})),
            }
        }
        _ => Resp::json(400, &json!({"error": "unknown action"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // tests/test_arma3_ai.py — те же проверки для Rust-ядра

    #[test]
    fn validate_command_ok() {
        let c = validate_command(&json!({"action": "move", "pos": [100, 200, 0], "group": "alpha_1"})).unwrap();
        assert_eq!(c, json!({"action": "move", "pos": [100.0, 200.0, 0.0], "group": "alpha_1"}));
        assert_eq!(dumps(&c), r#"{"action": "move", "pos": [100.0, 200.0, 0.0], "group": "alpha_1"}"#);
    }

    #[test]
    fn validate_command_rejects_bad_action() {
        for bad in [
            json!({"action": "kill_server"}),
            json!({"action": "move", "pos": "nowhere"}),
            json!({"action": "attack"}),
            json!({"action": "stance", "stance": "lying_on_back"}),
            json!({"action": "message", "text": ""}),
            json!({"action": "move", "pos": [1, 2, 3], "group": "x; rm -rf"}),
            json!("not a dict"),
            json!({"action": "move", "pos": [1, 2]}),
            json!({"action": "move", "pos": [1, "2", 3]}),
            json!({"action": "hold", "group": 7}),
        ] {
            assert!(validate_command(&bad).is_none(), "{bad}");
        }
        assert_eq!(
            validate_command(&json!({"action": "hold", "unit": "u 1", "extra": 1})).unwrap(),
            json!({"action": "hold"})
        );
        assert_eq!(
            validate_command(&json!({"action": "message", "text": "x".repeat(600), "unit": "u1"})).unwrap()["text"]
                .as_str()
                .unwrap()
                .len(),
            500
        );
    }

    #[test]
    fn parse_llm_commands_like_python() {
        let text = r#"Here is my plan: {"commands": [{"action": "move", "pos": [1,2,0], "group": "g1"}, {"action": "explode"}, {"action": "attack", "target": "player1"}]} done"#;
        let cmds = parse_llm_commands(text);
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0]["action"], "move");
        assert_eq!(cmds[1]["action"], "attack");
        assert!(parse_llm_commands("no json here").is_empty());
        assert!(parse_llm_commands("").is_empty());
        // один объект без "commands" — сам команда; список — как есть; не больше 20
        assert_eq!(parse_llm_commands(r#"ok {"action":"hold","group":"g"}"#).len(), 1);
        assert_eq!(parse_llm_commands(r#"[{"action":"hold"},{"action":"nope"}]"#).len(), 1);
        let many = format!("[{}]", vec![r#"{"action":"hold"}"#; 30].join(","));
        assert_eq!(parse_llm_commands(&many).len(), 20);
    }

    #[test]
    fn config_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = load_config(tmp.path());
        assert_eq!(cfg["levels"]["strategic"]["enabled"], true);
        assert_eq!(cfg["levels"]["helper"]["enabled"], false);
        assert_eq!(cfg["radio"]["prompt"], DEFAULT_RADIO_PROMPT);
        cfg["enabled"] = json!(true);
        cfg["levels"]["helper"]["model"] = json!("studio:abc");
        save_config(tmp.path(), &cfg).unwrap();
        let cfg2 = load_config(tmp.path());
        assert_eq!(cfg2["enabled"], true);
        assert_eq!(cfg2["levels"]["helper"]["model"], "studio:abc");
        // вид файла — json.dump(indent=2)
        let text = std::fs::read_to_string(tmp.path().join("config.json")).unwrap();
        assert!(text.starts_with("{\n  \"enabled\": true,\n  \"auto_start\": false,\n  \"levels\": {\n    \"strategic\": {"));
    }

    #[test]
    fn config_is_completed_with_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("config.json"),
            r#"{"enabled": true, "radio": 5, "levels": {"tactical": {"model": "node:x"}}, "characters": [1, {"id": "a"}], "extra": 1}"#,
        )
        .unwrap();
        let cfg = load_config(tmp.path());
        assert_eq!(cfg["radio"]["enabled"], true);
        assert_eq!(cfg["levels"]["tactical"]["model"], "node:x");
        assert_eq!(cfg["levels"]["tactical"]["enabled"], true);
        assert_eq!(cfg["levels"]["helper"]["prompt"], default_role_prompt("helper"));
        assert_eq!(cfg["characters"], json!([{"id": "a"}]));
        assert_eq!(cfg["extra"], 1);
        assert_eq!(cfg["tick_seconds"], 20);
    }

    #[test]
    fn command_queue() {
        let tmp = tempfile::tempdir().unwrap();
        enqueue_commands(tmp.path(), &[json!({"action": "hold"})], "tactical");
        let got = drain_commands(tmp.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["action"], "hold");
        assert_eq!(got[0]["source"], "tactical");
        assert!(got[0]["ts"].is_f64());
        assert!(drain_commands(tmp.path()).is_empty());
        let log = read_log(tmp.path(), 200);
        assert_eq!(log[0]["type"], "commands");
        assert_eq!(log[0]["count"], 1);
    }

    #[test]
    fn state_and_context() {
        let tmp = tempfile::tempdir().unwrap();
        let mut st = json!({"factions": [{"name": "opfor"}], "units": [{"id": "u1", "pos": [1, 2, 0]}], "events": [{"e": "contact"}], "notes": "n"});
        write_state(tmp.path(), &mut st).unwrap();
        assert!(state_is_fresh(&load_state(tmp.path())));
        let cfg = load_config(tmp.path());
        let ctx = build_context_prompt(tmp.path(), &cfg, "strategic", "");
        assert!(ctx.starts_with(CONNECTOR_CONTRACT));
        assert!(ctx.contains("LEVEL: strategic") && ctx.contains("opfor") && ctx.contains("contact"));
        assert!(ctx.contains("GROUPS (1 of 1, nearest to contacts first):\nNone pos=[1,2] n=None   "));
        assert!(ctx.contains("CONTACTS: none known"));
        assert!(ctx.contains("NOTES: n"));
    }

    #[test]
    fn context_sorts_groups_by_contacts_and_cuts_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let mut st = json!({"world": "Altis", "contacts": [{"id": "T_1", "pos": [1000, 1000, 0], "type": "tank"}],
            "units": [{"group": "G_far", "pos": [0, 0, 0], "count": 4}, {"group": "G_near", "pos": [990.7, 1001.2, 0], "count": 8, "behaviour": "AWARE"}],
            "acks": [{"ok": true}, {"ok": false}, {"ok": true}]});
        write_state(tmp.path(), &mut st).unwrap();
        let mut cfg = load_config(tmp.path());
        let ctx = build_context_prompt(tmp.path(), &cfg, "tactical", "DIRECTIVES FROM OTHER LEVELS:\n[strategic] держать");
        assert!(ctx.contains("SITUATION: {\"world\": \"Altis\"}"));
        assert!(ctx.contains("G_near pos=[990,1001] n=8 AWARE  \nG_far pos=[0,0] n=4   "));
        assert!(ctx.contains("T_1 pos=[1000,1000] tank"));
        assert!(ctx.contains("ACKS (recent orders: accepted/rejected): 2 ok, 1 rejected"));
        assert!(ctx.ends_with("[strategic] держать"));
        cfg["context_chars"] = json!(1000);
        let cut = build_context_prompt(tmp.path(), &cfg, "tactical", "");
        assert_eq!(cut.chars().count(), 1000);
        assert!(cut.starts_with("CONNECTOR CONTRACT"));
    }

    #[test]
    fn scenario_start_is_detected() {
        assert!(!scenario_started(&json!({"events": []})));
        assert!(scenario_started(&json!({"events": [{"type": "scenario_start", "mission": "m1"}]})));
        assert!(scenario_started(&json!({"scenario_started": 1})));
    }

    #[test]
    fn character_memory_path_is_safe() {
        let tmp = tempfile::tempdir().unwrap();
        let p = character_memory_path(tmp.path(), "npc ../evil");
        assert_eq!(p, tmp.path().join("characters").join("npcevil.json"));
        assert_eq!(
            character_memory_path(tmp.path(), "../..").file_name().unwrap(),
            "char.json"
        );
        assert_eq!(load_character_memory(tmp.path(), "npc ../evil"), json!({"facts": [], "log": []}));
        save_character_memory(tmp.path(), "npc ../evil", &json!({"facts": ["f1"], "log": []})).unwrap();
        assert_eq!(load_character_memory(tmp.path(), "npc ../evil")["facts"], json!(["f1"]));
    }

    #[test]
    fn stale_state_is_not_fresh() {
        assert!(!state_is_fresh(&json!({"updated": 0})));
        assert!(!state_is_fresh(&json!({})));
        assert!(!state_is_fresh(&json!({"updated": "abc"})));
        assert!(state_is_fresh(&json!({"updated": now() - 10.0})));
        assert!(!state_is_fresh(&json!({"updated": now() - 50.0})));
    }

    #[test]
    fn radio_targets_and_actions() {
        let row = json!({"id": 7, "pos": [1000, 1000], "text": "накройте их", "dir": 90,
            "known": [["Танк", 1000, 2000], "просто имя", ["БМП", 1300, 1400]]});
        let t = radio_targets(&row);
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].0.as_str(), t[0].4, t[0].5), ("K1", 1000, 0));
        assert_eq!((t[1].0.as_str(), t[1].4, t[1].5), ("K2", 500, 37));
        let data = json!({"actions": [
            {"do": "support", "kind": "mortar", "target": "k1"},
            {"do": "support", "kind": "artillery", "target": "K2"},           // второй налёт на вызов не назначается
            {"do": "squad", "order": "follow"},
            {"do": "ally", "order": "move", "bearing": 90, "distance": 500},  // четвёртое действие отбрасывается
        ]});
        let acts = radio_actions(&data, &row, &t, 0.0);
        assert_eq!(acts, json!([
            {"action": "radio", "call": 7, "do": "support", "kind": "mortar", "pos": [1000, 2000]},
            {"action": "radio", "call": 7, "do": "squad", "kind": "follow", "pos": [1000, 1000]},
        ]).as_array().unwrap().clone());
        // огонь рядом с игроком — только по просьбе «на себя»; без места налёт не назначается; squad move без места — тоже
        let near = json!({"actions": [{"do": "support", "kind": "mortar", "pos": [1010, 1010]},
            {"do": "support", "kind": "mortar"}, {"do": "squad", "order": "move"}, ]});
        assert!(radio_actions(&near, &row, &t, 0.0).is_empty());
        let mut own = row.clone();
        own["text"] = json!("Огонь НА СЕБЯ");
        assert_eq!(radio_actions(&near, &own, &t, 0.0).len(), 1);
        // место по азимуту и дальности, в пределах карты
        let by = json!({"actions": [{"do": "ally", "order": "attack", "bearing": 90, "distance": 500},
            {"do": "ally", "order": "hold", "pos": [-50, 99999]}, {"do": "nope", "order": "x"}]});
        let acts = radio_actions(&by, &row, &t, 8192.0);
        assert_eq!(acts[0]["pos"], json!([1500, 1000]));
        assert_eq!(acts[1]["pos"], json!([0, 8192]));
        assert_eq!(acts.len(), 2);
        // вызов без числового id или позиции действий не даёт
        assert!(radio_actions(&data, &json!({"id": "x", "pos": [1, 2]}), &t, 0.0).is_empty());
        assert!(radio_actions(&data, &json!({"id": 1, "pos": [1]}), &t, 0.0).is_empty());
    }

    #[test]
    fn radio_text_is_cut_at_sentence_end() {
        let long = format!("{} Конец первой фразы. {}", "слово ".repeat(30).trim(), "хвост ".repeat(40));
        let cut = radio_shorten(&long);
        assert!(cut.ends_with("Конец первой фразы."), "{cut}");
        let words = "слово ".repeat(80);
        let cut = radio_shorten(words.trim());
        assert!(cut.ends_with("слово...") && cut.chars().count() <= 303);
        assert_eq!(radio_shorten("коротко"), "коротко");
    }

    #[test]
    fn python_text_forms() {
        assert_eq!(py_repr(&json!([100.0, 200.5, 0.0])), "[100.0, 200.5, 0.0]");
        assert_eq!(py_repr(&json!([1, "a", null, true])), "[1, 'a', None, True]");
        assert_eq!(py_text(&json!("строка")), "строка");
        assert_eq!(py_int_or(Some(&json!("30")), 20), Ok(30));
        assert_eq!(py_int_or(Some(&json!(30.9)), 20), Ok(30));
        assert_eq!(py_int_or(Some(&json!(0)), 20), Ok(20));
        assert_eq!(py_int_or(None, 20), Ok(20));
        assert!(py_int_or(Some(&json!("abc")), 20).is_err());
        assert_eq!(str_or(Some(&json!(null)), "d", 5), "d");
        assert_eq!(str_or(Some(&json!(12345678)), "d", 5), "12345");
    }
}
