use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MachineKind {
    #[default]
    Laptop,
    Desktop,
    Server,
    Other,
}

/// Порт узла `bf-agent` (канал Noise и поиск по коду), как у OnePC.
pub const AGENT_PORT: u16 = 45321;
/// Порт старого HTTP-агента BlackFox Link: у записей с ним при сопряжении ставится [`AGENT_PORT`].
pub const OLD_AGENT_PORT: u16 = 50060;

/// Удалённая установка (машина), на которой работает узел `bf-agent`.
/// Локальный ПК машиной не считается: он описан в `PcConfig`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Machine {
    pub id: String,
    pub name: String,
    pub kind: MachineKind,
    pub host: String,
    pub agent_port: u16,
    pub rpc_port: u16,
    /// Код устройства машины (открытый ключ узла `bf-agent`, base64url). Пусто — нужно
    /// сопряжение.
    pub key: String,
    /// Токен старого HTTP-агента. Читается из старых записей, но больше не используется:
    /// такая машина показывается как «нужно сопряжение».
    #[serde(skip_serializing_if = "String::is_empty")]
    pub token: String,
    /// Участвует ли машина в раскладке модели.
    pub enabled: bool,
}

impl Default for Machine {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            kind: MachineKind::default(),
            host: String::new(),
            agent_port: AGENT_PORT,
            rpc_port: 50052,
            key: String::new(),
            token: String::new(),
            enabled: true,
        }
    }
}

impl Machine {
    pub fn rpc_addr(&self) -> String {
        format!("{}:{}", self.host, self.rpc_port)
    }

    /// Кода машины нет (новая запись или запись старого агента с токеном).
    pub fn needs_pairing(&self) -> bool {
        self.key.trim().is_empty()
    }

    /// Проблемы заполнения (пустой список — машину можно сохранять).
    pub fn validate(&self) -> Vec<String> {
        let mut errs = Vec::new();
        if self.name.trim().is_empty() {
            errs.push("Не задано имя машины.".into());
        }
        if self.host.trim().is_empty() {
            errs.push("Не задан адрес машины.".into());
        }
        if self.agent_port == 0 || self.rpc_port == 0 {
            errs.push("Порты должны быть от 1 до 65535.".into());
        }
        if self.agent_port == self.rpc_port {
            errs.push("Порт агента и порт RPC не должны совпадать.".into());
        }
        errs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_record_with_token_needs_pairing() {
        let old: Machine = serde_json::from_str(
            r#"{"id":"laptop","name":"Ноутбук","host":"192.168.1.84","agent_port":50060,"token":"t0k"}"#,
        )
        .unwrap();
        assert!(old.needs_pairing());
        assert_eq!(old.token, "t0k");
        let paired = Machine {
            key: "abc".into(),
            token: String::new(),
            ..old
        };
        assert!(!paired.needs_pairing());
        let text = serde_json::to_string(&paired).unwrap();
        assert!(!text.contains("token"), "{text}");
        assert_eq!(Machine::default().agent_port, AGENT_PORT);
    }
}
