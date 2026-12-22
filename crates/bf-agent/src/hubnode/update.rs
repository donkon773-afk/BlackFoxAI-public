//! Сборка агента и самообновление: `_file_build`/`BUILD`, `self_update`, `self_update_release`, `RELEASE_PUB`
//! (node_agent.py стр. ~176, ~2455–2660).
//!
//! bf-agent — программа, а не файл `node_agent.py`: хаб с этапа 5 раздаёт узлам bf-agent.exe (команда `self_update`
//! с `"agent": "bf-agent"`). Порядок проверок тот же, что у Python-агента:
//! - узел с закреплённым ключом релиза (`release_pub.json`) принимает только подписанный манифест этого ключа, в
//!   котором ровно один файл `bf-agent.exe`, и только с номером выше применённого (`release_seq`); sha256 из
//!   команды для него ничего не решает;
//! - узел старого образца сверяет файл с sha256 из подписанной команды.
//!
//! Скачанный файл сверяется по sha256 до записи на диск; запущенный EXE переименовывается в `bf-agent.exe.old`
//! (Windows это разрешает), новый встаёт на его место, затем агент перезапускается той же командой. Команду
//! обновления Python-агента (без `"agent": "bf-agent"`, файл `node_agent.py`) bf-agent отклоняет, как агент внутри
//! приложения: чужой код в процесс не попадает.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::Digest;

use super::{HubNode, py_str, truthy};

pub const FROZEN_ERROR: &str = "агент встроен в приложение — он обновляется вместе с приложением";
/// Имя файла агента в выпуске и в команде хаба.
pub const AGENT_EXE: &str = "bf-agent.exe";
/// Предел размера скачиваемого агента.
const MAX_EXE: u64 = 256 * 1024 * 1024;

/// Сборка — первые 12 знаков sha256 исполняемого файла (у Python — файла node_agent.py).
pub fn own_build(exe: &Path) -> String {
    match std::fs::read(exe) {
        Ok(b) => hex::encode(sha2::Sha256::digest(&b))[..12].to_string(),
        Err(_) => "unknown".into(),
    }
}

fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut s = exe.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// После обновления прежний EXE (`bf-agent.exe.old`) больше не нужен — убрать, если его уже не держит процесс.
pub fn guard_boot(exe: &Path) {
    let _ = std::fs::remove_file(sibling(exe, ".old"));
}

/// Закреплённый ключ релиза (`release_pub.json` рядом с агентом).
pub fn release_pub(node: &HubNode) -> Option<Value> {
    let v: Value = serde_json::from_slice(&std::fs::read(node.cfg.dir.join("release_pub.json")).ok()?).ok()?;
    v.get("n").filter(|n| super::truthy(n)).map(|_| v.clone())
}

/// Номер последнего применённого релиза (запрет отката).
pub fn release_seq(dir: &Path) -> i64 {
    std::fs::read_to_string(dir.join("release_seq"))
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0)
}

fn err(m: impl Into<String>) -> Value {
    json!({"ok": false, "error": m.into()})
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Что ставить: адрес, ожидаемый sha256 и номер выпуска (у подписанного манифеста).
struct Plan {
    url: String,
    sha256: String,
    seq: Option<i64>,
}

fn http_url(u: &str) -> bool {
    u.starts_with("http://") || u.starts_with("https://")
}

/// Проверить команду хаба: подписанный манифест (узел с ключом релиза) или url + sha256.
fn plan(node: &HubNode, args: &Value) -> Result<Plan, String> {
    let manifest = args.get("manifest").filter(|m| truthy(m));
    let bf = py_str(args.get("agent").unwrap_or(&Value::Null)) == "bf-agent";
    let Some(pub_key) = release_pub(node) else {
        if !bf {
            return Err(FROZEN_ERROR.into());
        }
        let url = py_str(args.get("url").unwrap_or(&Value::Null));
        let sha = py_str(args.get("sha256").unwrap_or(&Value::Null)).to_lowercase();
        if !http_url(&url) || !is_hex64(&sha) {
            return Err("нужны url (http/https) и sha256 (64 hex)".into());
        }
        return Ok(Plan { url, sha256: sha, seq: None });
    };
    let Some(manifest) = manifest else {
        return Err(if bf {
            "узел принимает только подписанные релизы: опубликуйте релиз на хабе".into()
        } else {
            FROZEN_ERROR.into()
        });
    };
    let key = bf_proto::release::ReleaseKey::from_json(&json!({"n": pub_key["n"], "e": 65537}))
        .ok_or("закреплённый ключ релиза не читается")?;
    if !key.verify_manifest(manifest, &py_str(args.get("sig").unwrap_or(&Value::Null))) {
        return Err("подпись релиза не прошла проверку закреплённым ключом — обновление отменено".into());
    }
    let files = manifest.get("files").and_then(Value::as_array).cloned().unwrap_or_default();
    let names: Vec<String> = files.iter().map(|f| py_str(f.get("name").unwrap_or(&Value::Null))).collect();
    if names.iter().any(|n| n == "node_agent.py") {
        return Err(FROZEN_ERROR.into());
    }
    let seq = manifest.get("seq").and_then(Value::as_i64);
    if manifest.get("v").and_then(Value::as_i64) != Some(1) || names != [AGENT_EXE] {
        return Err("манифест релиза: неизвестный формат или состав файлов".into());
    }
    let Some(seq) = seq else {
        return Err("манифест релиза повреждён".into());
    };
    let have = release_seq(&node.cfg.dir);
    if seq <= have {
        return Err(format!("откат релиза запрещён: №{seq} не новее применённого №{have}"));
    }
    let sha = py_str(files[0].get("sha256").unwrap_or(&Value::Null)).to_lowercase();
    if !is_hex64(&sha) {
        return Err("манифест релиза повреждён".into());
    }
    let url = args
        .get("urls")
        .and_then(|u| u.get(AGENT_EXE))
        .map(py_str)
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| py_str(args.get("url").unwrap_or(&Value::Null)));
    if !http_url(&url) {
        return Err(format!("нет адреса файла {AGENT_EXE}"));
    }
    Ok(Plan { url, sha256: sha, seq: Some(seq) })
}

/// `_fetch_update`: TLS проверяется; если сертификат хаба не проверился, а команда пришла подписанной (`peer`),
/// файл берётся и без проверки — подлинность тогда даёт sha256 из подписанной команды или манифеста.
fn fetch(url: &str, peer: Option<IpAddr>) -> Result<Vec<u8>, String> {
    use super::downloads::http_get_bytes;
    match http_get_bytes(url, Duration::from_secs(300), true, MAX_EXE) {
        Ok(d) => Ok(d),
        Err(e) if url.starts_with("https://") && peer.is_some() => {
            http_get_bytes(url, Duration::from_secs(300), false, MAX_EXE).map_err(|e2| format!("{e}; {e2}"))
        }
        Err(e) => Err(e),
    }
}

/// Заменить свой EXE проверенным содержимым: старый — в `.old`, при сбое возвращается на место.
pub fn install_exe(exe: &Path, data: &[u8]) -> Result<(), String> {
    let new = sibling(exe, ".new");
    let old = sibling(exe, ".old");
    std::fs::write(&new, data).map_err(|e| format!("{}: {e}", new.display()))?;
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(format!("{}: {e}", exe.display()));
    }
    if let Err(e) = std::fs::rename(&new, exe) {
        let _ = std::fs::rename(&old, exe);
        let _ = std::fs::remove_file(&new);
        return Err(format!("{}: {e}", exe.display()));
    }
    Ok(())
}

/// `self_update`: скачать bf-agent.exe с хаба, сверить, заменить свой EXE и перезапуститься.
pub fn self_update(node: &Arc<HubNode>, args: &Value, peer: Option<IpAddr>) -> Value {
    let p = match plan(node, args) {
        Ok(p) => p,
        Err(e) => return err(e),
    };
    let exe = node.cfg.exe.clone();
    let applied = |seq: Option<i64>| -> Result<(), String> {
        match seq {
            Some(s) => std::fs::write(node.cfg.dir.join("release_seq"), s.to_string())
                .map_err(|e| format!("не удалось записать номер релиза: {e}")),
            None => Ok(()),
        }
    };
    let mine = std::fs::read(&exe).map(|b| hex::encode(sha2::Sha256::digest(&b))).unwrap_or_default();
    if mine == p.sha256 {
        if let Err(e) = applied(p.seq) {
            return err(e);
        }
        return json!({"ok": true, "output": {"from": node.build, "to": &p.sha256[..12], "unchanged": true,
                                             "release": p.seq, "restart": "эта сборка уже установлена"}});
    }
    let data = match fetch(&p.url, peer) {
        Ok(d) => d,
        Err(e) => return err(format!("не удалось скачать агента: {e}")),
    };
    let got = hex::encode(sha2::Sha256::digest(&data));
    if got != p.sha256 {
        return err(if p.seq.is_some() {
            format!("файл {AGENT_EXE} не совпал с подписанным манифестом — обновление отменено")
        } else {
            format!("хэш скачанного файла не совпал ({}…) — обновление отменено", &got[..12])
        });
    }
    if !data.starts_with(b"MZ") {
        return err("скачанный файл — не программа Windows, обновление отменено");
    }
    if let Err(e) = install_exe(&exe, &data) {
        return err(format!("не удалось заменить файл агента: {e}"));
    }
    // номер релиза — только после удачной замены: сорванную замену того же релиза можно повторить
    if let Err(e) = applied(p.seq) {
        return err(e);
    }
    node.audit(&format!("hub-node обновление {} → {}", node.build, &got[..12]));
    let n = node.clone();
    std::thread::spawn(move || super::enroll::restart_self(&n));
    json!({"ok": true, "output": {"from": node.build, "to": &got[..12], "release": p.seq,
                                  "restart": "агент перезапускается; прежняя версия — рядом, в bf-agent.exe.old"}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_swaps_and_keeps_old() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("bf-agent.exe");
        std::fs::write(&exe, b"MZold").unwrap();
        install_exe(&exe, b"MZnew").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZnew");
        assert_eq!(std::fs::read(sibling(&exe, ".old")).unwrap(), b"MZold");
        assert!(!sibling(&exe, ".new").exists());
        guard_boot(&exe);
        assert!(!sibling(&exe, ".old").exists());
        // EXE нет — ошибка, ничего не оставлено
        let missing = d.path().join("nope.exe");
        assert!(install_exe(&missing, b"MZ").is_err());
        assert!(!sibling(&missing, ".new").exists());
    }

    #[test]
    fn release_seq_reads_file() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(release_seq(d.path()), 0);
        std::fs::write(d.path().join("release_seq"), "7\n").unwrap();
        assert_eq!(release_seq(d.path()), 7);
    }
}
