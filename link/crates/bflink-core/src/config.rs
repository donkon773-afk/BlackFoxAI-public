use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::machine::Machine;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("ошибка чтения/записи файла: {0}")]
    Io(#[from] std::io::Error),
    #[error("некорректный JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("машина с id «{0}» уже есть")]
    DuplicateId(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PcConfig {
    pub bin_dir: String,
    pub model_dirs: Vec<String>,
    pub server_host: String,
    pub server_port: u16,
    pub pc_lan_ip: String,
    /// Свои пути к программам других движков (`ik_llama`, `rustingstrata`, `questwend`,
    /// `exllamav3`). Пусто — искать там же, где хаб BlackFox.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub engine_paths: std::collections::BTreeMap<String, String>,
}

impl Default for PcConfig {
    fn default() -> Self {
        Self {
            bin_dir: r"C:\llama.cpp\b13159".into(),
            model_dirs: vec![r"C:\models".into(), r"C:\llama.cpp\models".into()],
            server_host: "0.0.0.0".into(),
            server_port: 8080,
            pc_lan_ip: String::new(),
            engine_paths: Default::default(),
        }
    }
}

/// Параметры запуска. Имена полей — как в прежней Python-версии (старые файлы читаются).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaunchConfig {
    pub model: String,
    /// Какой движок запускать: `llamacpp`, позже `ollama`, `lmstudio`, `bfmoe`.
    pub engine: String,
    /// Где считает bfmoe: `auto`, `cuda` или `cpu`.
    pub bfmoe_device: String,
    pub ctx: u32,
    pub threads: u32,
    pub flash_attn: String,
    pub mode: String,
    pub ngl: i32,
    pub n_cpu_moe: u32,
    pub split_pc_percent: u8,
    pub split_mode: String,
    pub use_rpc: bool,
    pub mmap: bool,
    pub cache_k: String,
    pub cache_v: String,
    pub parallel: u32,
    pub jinja: bool,
    pub metrics: bool,
    pub extra: String,
    /// Остальные параметры движков по id из реестра (`bflink_engines::params`).
    /// Нет ключа — значение по умолчанию.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub opts: BTreeMap<String, Value>,
}

impl Default for LaunchConfig {
    fn default() -> Self {
        Self {
            model: String::new(),
            engine: "llamacpp".into(),
            bfmoe_device: "auto".into(),
            ctx: 8192,
            threads: 6,
            flash_attn: "on".into(),
            mode: "auto".into(),
            ngl: 99,
            n_cpu_moe: 0,
            split_pc_percent: 70,
            split_mode: "layer".into(),
            use_rpc: true,
            mmap: true,
            cache_k: "f16".into(),
            cache_v: "f16".into(),
            parallel: 1,
            jinja: true,
            metrics: true,
            extra: String::new(),
            opts: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatConfig {
    pub system: String,
    pub temperature: f32,
    pub max_tokens: u32,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            system: "Ты полезный ассистент. Отвечай по-русски, кратко и по делу.".into(),
            temperature: 0.7,
            max_tokens: 1024,
        }
    }
}

/// Набор значений параметров: встроенный, сохранённый пользователем или найденный автоподбором.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    /// Для какого движка (`llamacpp`, `bfmoe`).
    pub engine: String,
    /// Путь к модели: набор относится только к ней. Пусто — к любой.
    pub model: String,
    /// Семейство моделей (`qwen3-0.6b`, `gpt-oss-20b`…): набор подходит любой модели семейства.
    pub family: String,
    /// Значения по id параметра.
    pub values: BTreeMap<String, Value>,
    /// Пояснение: для чего набор, почему такие значения.
    pub note: String,
    /// Найден автоподбором (такой набор заменяется при новом подборе той же модели).
    pub auto: bool,
}

/// Адреса движков, которые запускаются своими программами (Ollama, LM Studio и т.п.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalConfig {
    pub ollama_url: String,
    pub lmstudio_url: String,
    /// Любой другой OpenAI-совместимый сервер. Пусто — не проверять.
    pub openai_url: String,
}

impl Default for ExternalConfig {
    fn default() -> Self {
        Self {
            ollama_url: "http://127.0.0.1:11434".into(),
            lmstudio_url: "http://127.0.0.1:1234".into(),
            openai_url: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TerminalConfig {
    /// Список удалённых машин. Старое поле `laptop` мигрирует сюда при загрузке.
    pub machines: Vec<Machine>,
    pub pc: PcConfig,
    pub launch: LaunchConfig,
    pub chat: ChatConfig,
    /// Наборы параметров пользователя и автоподбора (встроенные живут в коде).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<Preset>,
    pub external: ExternalConfig,
    /// Неизвестные ключи сохраняются как есть.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

const LEGACY_ID: &str = "laptop";

fn legacy_machine(laptop: &Map<String, Value>) -> Machine {
    let mut m = Machine {
        id: LEGACY_ID.into(),
        name: "Ноутбук".into(),
        ..Machine::default()
    };
    apply_legacy(&mut m, laptop);
    m
}

fn apply_legacy(m: &mut Machine, laptop: &Map<String, Value>) {
    let port = |k: &str| {
        laptop
            .get(k)
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
    };
    let text = |k: &str| laptop.get(k).and_then(Value::as_str).map(str::to_string);
    if let Some(v) = text("host") {
        m.host = v;
    }
    if let Some(v) = text("token") {
        m.token = v;
    }
    if let Some(v) = port("agent_port") {
        m.agent_port = v;
    }
    if let Some(v) = port("rpc_port") {
        m.rpc_port = v;
    }
}

impl TerminalConfig {
    /// Разбор файла. Старый ключ `laptop` (Python-версия) переносится в список машин, если
    /// списка ещё нет, и дальше не хранится: Python-терминала больше нет.
    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        let raw: Value = serde_json::from_str(text)?;
        let had_machines = raw.get("machines").is_some();
        let mut cfg: Self = serde_json::from_value(raw)?;
        if let Some(Value::Object(laptop)) = cfg.extra.remove(LEGACY_ID) {
            if !had_machines {
                cfg.machines = vec![legacy_machine(&laptop)];
            }
        }
        Ok(cfg)
    }

    /// Загрузка с диска. Нет файла → значения по умолчанию. Испорченный файл → ошибка:
    /// молчаливая подстановка умолчаний затёрла бы настройки при следующем сохранении.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(t) => Self::from_json(t.trim_start_matches('\u{feff}')),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Атомарная запись: временный файл рядом, затем переименование.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn machine(&self, id: &str) -> Option<&Machine> {
        self.machines.iter().find(|m| m.id == id)
    }

    /// Добавляет машину; id берётся из имени, если не задан, и делается уникальным.
    pub fn add_machine(&mut self, mut m: Machine) -> Result<&Machine, ConfigError> {
        if m.id.is_empty() {
            m.id = unique_id(&slug(&m.name), &self.machines);
        } else if self.machine(&m.id).is_some() {
            return Err(ConfigError::DuplicateId(m.id));
        }
        self.machines.push(m);
        Ok(self.machines.last().expect("just pushed"))
    }

    pub fn remove_machine(&mut self, id: &str) -> bool {
        let before = self.machines.len();
        self.machines.retain(|m| m.id != id);
        self.machines.len() != before
    }

    /// RPC-адреса включённых машин в порядке списка — для `--rpc`.
    pub fn rpc_list(&self) -> Vec<String> {
        self.machines
            .iter()
            .filter(|m| m.enabled)
            .map(Machine::rpc_addr)
            .collect()
    }
}

fn slug(name: &str) -> String {
    let s: String = name
        .chars()
        .flat_map(|c| {
            if c.is_alphanumeric() {
                c.to_lowercase().collect::<Vec<_>>()
            } else {
                vec!['-']
            }
        })
        .collect();
    let s = s
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if s.is_empty() {
        "machine".into()
    } else {
        s
    }
}

fn unique_id(base: &str, existing: &[Machine]) -> String {
    let taken = |id: &str| existing.iter().any(|m| m.id == id);
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| !taken(id))
        .expect("infinite iterator")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY: &str = r#"{
        "laptop": {"host": "192.168.1.84", "agent_port": 50060, "rpc_port": 50052, "token": "t0k"},
        "pc": {"bin_dir": "C:\\llama.cpp\\b13159", "server_port": 8081},
        "launch": {"model": "m.gguf", "ctx": 4096, "future_key": 1}
    }"#;

    #[test]
    fn legacy_laptop_becomes_first_machine() {
        let c = TerminalConfig::from_json(LEGACY).unwrap();
        assert_eq!(c.machines.len(), 1);
        let m = &c.machines[0];
        assert_eq!(
            (m.id.as_str(), m.host.as_str(), m.token.as_str()),
            ("laptop", "192.168.1.84", "t0k")
        );
        assert_eq!(c.pc.server_port, 8081);
        assert_eq!(c.launch.ctx, 4096);
        assert_eq!(
            c.launch.threads, 6,
            "недостающие поля берутся из значений по умолчанию"
        );
    }

    #[test]
    fn legacy_key_is_migrated_once_and_dropped() {
        let c = TerminalConfig::from_json(LEGACY).unwrap();
        let back: Value = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert!(back.get("laptop").is_none());
        assert_eq!(back["machines"][0]["host"], "192.168.1.84");
        assert_eq!(back["machines"][0]["token"], "t0k", "старый токен читается до сопряжения");
        assert!(c.machines[0].needs_pairing());
    }

    #[test]
    fn existing_machines_are_not_overwritten_by_legacy() {
        let t =
            r#"{"laptop":{"host":"1.1.1.1"},"machines":[{"id":"a","name":"A","host":"2.2.2.2"}]}"#;
        let c = TerminalConfig::from_json(t).unwrap();
        assert_eq!(c.machines.len(), 1);
        assert_eq!(c.machines[0].host, "2.2.2.2");
    }

    #[test]
    fn add_machine_generates_unique_ids_and_rejects_duplicates() {
        let mut c = TerminalConfig::default();
        let mk = |n: &str| Machine {
            name: n.into(),
            host: "10.0.0.2".into(),
            ..Machine::default()
        };
        assert_eq!(
            c.add_machine(mk("Ноутбук Лёши")).unwrap().id,
            "ноутбук-лёши"
        );
        assert_eq!(
            c.add_machine(mk("Ноутбук Лёши")).unwrap().id,
            "ноутбук-лёши-2"
        );
        let dup = Machine {
            id: "ноутбук-лёши".into(),
            ..mk("x")
        };
        assert!(matches!(
            c.add_machine(dup),
            Err(ConfigError::DuplicateId(_))
        ));
    }

    #[test]
    fn rpc_list_skips_disabled_machines() {
        let mut c = TerminalConfig::default();
        for (n, h, on) in [
            ("a", "10.0.0.2", true),
            ("b", "10.0.0.3", false),
            ("c", "10.0.0.4", true),
        ] {
            c.add_machine(Machine {
                name: n.into(),
                host: h.into(),
                enabled: on,
                ..Machine::default()
            })
            .unwrap();
        }
        assert_eq!(c.rpc_list(), ["10.0.0.2:50052", "10.0.0.4:50052"]);
    }

    #[test]
    fn validate_flags_bad_machine() {
        let bad = Machine {
            agent_port: 50052,
            ..Machine::default()
        };
        assert_eq!(bad.validate().len(), 3); // имя, адрес, совпадение портов
    }

    #[test]
    fn save_then_load_roundtrip_and_corrupt_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("terminal.json");
        assert_eq!(TerminalConfig::load(&p).unwrap(), TerminalConfig::default());
        let c = TerminalConfig::from_json(LEGACY).unwrap();
        c.save(&p).unwrap();
        assert_eq!(TerminalConfig::load(&p).unwrap(), c);
        std::fs::write(&p, "{ не json").unwrap();
        assert!(TerminalConfig::load(&p).is_err());
    }

    #[test]
    fn old_file_without_new_keys_loads_and_new_keys_roundtrip() {
        let c = TerminalConfig::from_json(LEGACY).unwrap();
        assert!(c.launch.opts.is_empty() && c.presets.is_empty());
        assert_eq!(c.external, ExternalConfig::default());
        let mut c = c;
        c.launch.opts.insert("batch".into(), 1024.into());
        c.presets.push(Preset {
            name: "мой".into(),
            engine: "llamacpp".into(),
            ..Preset::default()
        });
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(TerminalConfig::from_json(&text).unwrap(), c);
    }

    #[test]
    fn removed_laptop_is_not_resurrected() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("terminal.json");
        let mut c = TerminalConfig::from_json(LEGACY).unwrap();
        assert!(c.remove_machine("laptop"));
        c.save(&p).unwrap();
        assert!(TerminalConfig::load(&p).unwrap().machines.is_empty());
    }
}
