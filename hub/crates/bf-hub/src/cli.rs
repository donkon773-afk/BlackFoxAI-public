//! Командная строка bf-hub для владельца на машине хаба (hub_server.py `runtime_cli`, `node_identity_cli`; релизы —
//! `release::cli`): среды Python для установки узлов и личности узлов. Вывод и коды возврата — как у Python:
//! 0 — сделано, 2 — отказ с сообщением `[!] …`.
//!
//!     bf-hub --add-runtime <платформа> <архив>    зарегистрировать архив среды Python
//!     bf-hub --runtimes                            показать зарегистрированные
//!     bf-hub --issue-node-creds <узел> [--v1-off]  выдать или перевыпустить личность узла
//!     bf-hub --rotate-node-creds <узел>            новая версия ключа, прежняя действует сутки
//!     bf-hub --revoke-node <узел>                  отозвать личность
//!     bf-hub --node-identities                     показать реестр (без ключей)
//!     bf-hub --confirm-node-device <узел>          по адресу узла теперь другое устройство — и это вы его сменили

use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::app::App;
use crate::util::{as_int, py_str, truthy};

/// Флаги личностей узлов (`node_identity_cli`).
pub const NODE_FLAGS: [&str; 5] = [
    "--issue-node-creds",
    "--rotate-node-creds",
    "--revoke-node",
    "--node-identities",
    "--confirm-node-device",
];

fn has(argv: &[String], flag: &str) -> bool {
    argv.iter().any(|a| a == flag)
}

/// `argv[idx + n] if len(argv) > idx + n else ""` после флага.
fn after(argv: &[String], flag: &str, n: usize) -> String {
    argv.iter()
        .position(|a| a == flag)
        .and_then(|i| argv.get(i + n))
        .cloned()
        .unwrap_or_default()
}

// ---- среды Python для узлов (runtime_cli) ------------------------------------------------------------------------

/// `runtime_add(plat, source)`: копия архива в data/runtimes и запись хэша. -> запись.
fn runtime_add(app: &App, plat: &str, source: &str) -> Result<Value, String> {
    let plats = crate::boot::platforms();
    if !plats.iter().any(|p| p == plat) {
        return Err(format!("платформа: {}", plats.join(", ")));
    }
    let src = Path::new(source);
    let want = if plat.starts_with("win-") {
        ".zip"
    } else {
        ".tar.gz"
    };
    let name_ok = src
        .file_name()
        .is_some_and(|n| n.to_string_lossy().to_lowercase().ends_with(want));
    if !src.is_file() || !name_ok {
        return Err(format!("нужен существующий файл {want} (для Windows — встраиваемый zip с python.org, для остальных — python-build-standalone install_only .tar.gz)"));
    }
    let mut f = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let dir = app.data_dir.join("runtimes");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let name = format!("{plat}{want}");
    std::fs::copy(src, dir.join(&name)).map_err(|e| e.to_string())?;
    let index = dir.join("runtimes.json");
    let mut pins = match bf_store::read_json(&index) {
        Ok(Some(Value::Object(m))) => m,
        _ => Map::new(),
    };
    let size = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
    let rec = json!({"file": name, "sha256": hex::encode(h.finalize()), "size": size,
        "source": src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        "added": crate::util::now_iso()});
    pins.insert(plat.into(), rec.clone());
    bf_store::write_json(
        &index,
        &Value::Object(pins),
        bf_store::Layout::Indent(1),
        false,
    )
    .map_err(|e| e.to_string())?;
    Ok(rec)
}

/// `runtime_cli(argv)`: `--runtimes` — список по платформам, `--add-runtime <платформа> <архив>` — регистрация.
pub fn runtime_cli(app: &App, argv: &[String]) -> i32 {
    if has(argv, "--runtimes") {
        let pins = crate::boot::runtime_pins(app);
        for plat in crate::boot::platforms() {
            let line = match pins.get(&plat) {
                Some(rec) => {
                    let sha = py_str(rec.get("sha256").unwrap_or(&Value::Null));
                    format!(
                        "{}  {} МБ  sha256 {}…",
                        py_str(rec.get("file").unwrap_or(&Value::Null)),
                        as_int(rec.get("size")).unwrap_or(0).div_euclid(1048576),
                        sha.chars().take(16).collect::<String>()
                    )
                }
                None => "нет".into(),
            };
            println!("{plat:<14} {line}");
        }
        return 0;
    }
    let plat = after(argv, "--add-runtime", 1);
    let rec = match runtime_add(app, &plat, &after(argv, "--add-runtime", 2)) {
        Ok(r) => r,
        Err(e) => {
            println!("[!] {e}");
            return 2;
        }
    };
    let sha = py_str(&rec["sha256"]);
    app.audit(
        "enroll_runtime_added",
        "local",
        &format!("{plat}: {}", &sha[..16]),
        "",
    );
    println!("[*] среда {plat} зарегистрирована: sha256 {sha}. Новые команды установки будут ссылаться на неё.");
    0
}

// ---- личности узлов (node_identity_cli) --------------------------------------------------------------------------

/// Записи реестра личностей (`Registry.nodes`): имя узла по правилам и запись-объект.
fn id_nodes(app: &App) -> Map<String, Value> {
    match bf_store::read_json(&app.data_dir.join("node_identity.json")) {
        Ok(Some(v)) => v
            .get("nodes")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter(|(k, v)| bf_proto::sign_v2::valid_node_id(k) && v.is_object())
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Map::new(),
    }
}

/// `Registry.rotate(node)`: новый ключ, прежний действует ещё сутки. -> файл личности с обоими ключами.
fn id_rotate(app: &App, node: &str) -> Result<Value, String> {
    let t = crate::util::now();
    let (kver, prev, until, v1_off) = crate::nodes_life::id_update(app, |nodes| {
        let Some(rec) = nodes.get_mut(node).and_then(Value::as_object_mut) else {
            return (None, false);
        };
        if !matches!(
            rec.get("status").and_then(Value::as_str),
            Some("active" | "migrating")
        ) {
            return (None, false);
        }
        let prev = as_int(rec.get("kver")).unwrap_or(0);
        let until = t + 24.0 * 3600.0;
        rec.insert("kver".into(), json!(prev + 1));
        rec.insert("kver_prev".into(), json!(prev));
        rec.insert("kver_prev_until".into(), json!(until));
        rec.insert("rotated_at".into(), json!(crate::util::now_iso()));
        rec.insert("key_at".into(), json!(t));
        (
            Some((prev + 1, prev, until, truthy(rec.get("v1_disabled")))),
            true,
        )
    })?
    .ok_or("у узла нет действующей личности")?;
    let master = app.sec().node_master();
    let key = |v: i64| hex::encode(bf_proto::sign_v2::derive_k_node(&master, node, v));
    Ok(
        json!({"v": 2, "node_id": node, "kver": kver, "k_node": key(kver), "kver_prev": prev, "k_node_prev": key(prev),
        "prev_until": until, "v1_disabled": v1_off}),
    )
}

/// Имя хоста адреса телеметрии узла: `urlsplit(url).hostname` — без скобок IPv6, в нижнем регистре.
fn telemetry_host(app: &App, node: &str) -> String {
    let (cfg, settings) = {
        let c = app.cfg();
        (
            c.nodes.get(node).cloned().unwrap_or(json!({})),
            c.settings.clone(),
        )
    };
    let url =
        crate::util::str_or_empty(crate::nodes::resolve_telemetry(&cfg, &settings).get("url"));
    let Some((_, rest)) = url.split_once("//") else {
        return String::new();
    };
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = netloc.rsplit('@').next().unwrap_or("");
    let host = if let Some(r) = hostport.strip_prefix('[') {
        r.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    host.to_lowercase()
}

/// Путь файла личности: `DATA_DIR / "nodekeys" / (node + ".json")`.
fn creds_path(app: &App, node: &str) -> PathBuf {
    app.data_dir.join("nodekeys").join(format!("{node}.json"))
}

/// `node_identity_cli(argv)`.
pub fn node_identity_cli(app: &App, argv: &[String]) -> i32 {
    if has(argv, "--node-identities") {
        let nodes = id_nodes(app);
        let mut keys: Vec<&String> = nodes.keys().collect();
        keys.sort();
        let who = |d: &Value| {
            ["hostname", "stable_id"]
                .iter()
                .map(|k| crate::util::str_or_empty(d.get(*k)))
                .find(|s| !s.is_empty())
                .unwrap_or_else(|| "?".into())
        };
        for key in keys {
            let rec = &nodes[key];
            let f = |k: &str| py_str(rec.get(k).unwrap_or(&Value::Null));
            let bound = rec.get("ts").filter(|v| truthy(Some(v)));
            let bad = rec.get("ts_mismatch").filter(|v| truthy(Some(v)));
            println!(
                "{key:<24} {:<9} ключ v{}{}{}{}",
                f("status"),
                f("kver"),
                if truthy(rec.get("v1_disabled")) {
                    "  (только v2)"
                } else {
                    ""
                },
                bound
                    .map(|b| format!("  устройство: {}", who(b)))
                    .unwrap_or_default(),
                bad.map(|b| format!("  [!] отвечает другое устройство: {}", who(b)))
                    .unwrap_or_default()
            );
        }
        return 0;
    }
    let Some(flag) = NODE_FLAGS
        .iter()
        .filter(|f| **f != "--node-identities")
        .find(|f| has(argv, f))
    else {
        return 2;
    };
    let node = after(argv, flag, 1);
    let known: Vec<String> = {
        let mut k: Vec<String> = app.cfg().nodes.keys().cloned().collect();
        k.sort();
        k
    };
    if !known.contains(&node) {
        let list = if known.is_empty() {
            "—".to_string()
        } else {
            known.join(", ")
        };
        println!("[!] узла «{node}» нет в настройках хаба. Узлы: {list}");
        return 2;
    }
    let host = telemetry_host(app, &node);
    let remote = !host.is_empty()
        && !matches!(
            host.as_str(),
            "localhost" | "127.0.0.1" | "::1" | "::ffff:127.0.0.1"
        );
    let seen = if remote {
        crate::shield_enroll::ts_whois(&host)
    } else {
        None
    };
    let s = |v: &Value, k: &str| crate::util::str_or_empty(v.get(k));
    if *flag == "--confirm-node-device" {
        let Some(seen) = seen else {
            let shown = if host.is_empty() {
                "адрес не задан"
            } else {
                host.as_str()
            };
            println!("[!] не удалось узнать устройство Tailscale по адресу узла ({shown}) — подтверждать нечего");
            return 2;
        };
        if let Err(e) = crate::shield_enroll::id_bind_device(app, &node, &seen) {
            println!("[!] {e}");
            return 2;
        }
        let (h, sid, login) = (
            s(&seen, "hostname"),
            s(&seen, "stable_id"),
            s(&seen, "login"),
        );
        app.audit(
            "node_device_confirmed",
            "local",
            &format!("{node}: {h} ({sid})"),
            "",
        );
        println!("[*] узел «{node}» закреплён за устройством {h} ({sid}, {login}).");
        return 0;
    }
    let creds = match *flag {
        "--revoke-node" => {
            if let Err(e) = crate::nodes_life::id_revoke(app, &node) {
                println!("[!] {e}");
                return 2;
            }
            app.audit("node_identity_revoked", "local", &node, "");
            println!("[*] личность узла «{node}» отозвана: хаб больше не подписывает ему команды ключом v2.");
            return 0;
        }
        "--rotate-node-creds" => id_rotate(app, &node),
        _ => crate::shield_enroll::id_enroll(app, &node, has(argv, "--v1-off")),
    };
    let creds = match creds {
        Ok(c) => c,
        Err(e) => {
            println!("[!] {e}");
            return 2;
        }
    };
    let out = creds_path(app, &node);
    let text = bf_proto::pyjson::to_string(&creds).unwrap_or_default();
    let written = out
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&out)
                .map(|_| ())
        })
        .map(|_| crate::security::restrict(&out))
        .map_err(|e| e.to_string())
        .and_then(|_| {
            bf_store::write_atomic(&out, text.as_bytes(), false).map_err(|e| e.to_string())
        });
    if let Err(e) = written {
        // Python здесь падает с исключением; хаб сообщает и завершается с ошибкой
        println!("[!] {e}");
        return 1;
    }
    crate::security::restrict(&out);
    let kver = as_int(creds.get("kver")).unwrap_or(0);
    let v2 = if truthy(creds.get("v1_disabled")) {
        ", только v2"
    } else {
        ""
    };
    app.audit(
        "node_identity_issued",
        "local",
        &format!("{node}: ключ v{kver}{v2}"),
        "",
    );
    if let Some(seen) = seen {
        let _ = crate::shield_enroll::id_bind_device(app, &node, &seen);
        let or_q = |k: &str| match s(&seen, k) {
            v if v.is_empty() => "?".to_string(),
            v => v,
        };
        println!(
            "    Узел закреплён за устройством Tailscale: {} ({}).",
            or_q("hostname"),
            or_q("login")
        );
    } else if remote {
        app.audit(
            "ts_whois_unavailable",
            &host,
            &format!("{node}: устройство Tailscale не определено — привязка только по адресу"),
            "",
        );
        println!(
            "    Устройство Tailscale определить не удалось — узел привязан только по адресу."
        );
    }
    println!(
        "[*] личность узла «{node}», ключ версии {kver}: {}",
        out.display()
    );
    println!(
        "    Передайте файл на узел и запустите агент с параметром --creds-file <путь к файлу>."
    );
    println!("    Хаб начнёт подписывать команды этому узлу его ключом сразу (перезапуск хаба нужен, если он уже работает).");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn after_flag_like_python_index() {
        let a: Vec<String> = ["--add-runtime", "win-amd64"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(after(&a, "--add-runtime", 1), "win-amd64");
        assert_eq!(after(&a, "--add-runtime", 2), "");
        assert_eq!(after(&a, "--nope", 1), "");
    }
}
