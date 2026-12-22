//! llama.cpp на машине агента: где лежит сборка, команда rpc-server, разбор `--list-devices`.
//! Повторяет нужную агенту часть `llama.py`.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const RPC_IMAGES: [&str; 2] = ["ggml-rpc-server.exe", "rpc-server.exe"];

pub fn server_exe(bin_dir: &str) -> PathBuf {
    Path::new(bin_dir).join("llama-server.exe")
}

pub fn rpc_exe(bin_dir: &str) -> Option<PathBuf> {
    if bin_dir.is_empty() {
        return None;
    }
    RPC_IMAGES
        .iter()
        .map(|n| Path::new(bin_dir).join(n))
        .find(|p| p.is_file())
}

/// Папки со сборками llama.cpp: `C:\llama.cpp\*` и др., а также заданные вручную.
pub fn find_bin_dirs(extra: &[String]) -> Vec<String> {
    let mut cands: Vec<PathBuf> = Vec::new();
    for root in ["C:/llama.cpp", "D:/llama.cpp", "C:/Users/Public/llama.cpp"] {
        let r = Path::new(root);
        if r.is_dir() {
            if let Ok(rd) = std::fs::read_dir(r) {
                let mut subs: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                subs.sort();
                cands.extend(subs);
            }
            cands.push(r.to_path_buf());
        }
    }
    cands.extend(extra.iter().filter(|e| !e.is_empty()).map(PathBuf::from));
    let mut out: Vec<String> = Vec::new();
    for c in cands {
        let s = c.to_string_lossy().into_owned();
        if (server_exe(&s).is_file() || rpc_exe(&s).is_some()) && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

pub fn build_rpc_cmd(
    bin_dir: &str,
    bind: &str,
    port: u16,
    threads: u32,
    device: &str,
    cache: bool,
) -> Result<Vec<String>, String> {
    let exe = rpc_exe(bin_dir)
        .ok_or_else(|| format!("В «{bin_dir}» нет ggml-rpc-server.exe / rpc-server.exe"))?;
    let mut cmd = vec![
        exe.to_string_lossy().into_owned(),
        "-H".into(),
        bind.into(),
        "-p".into(),
        port.to_string(),
        "-t".into(),
        threads.to_string(),
    ];
    if !device.is_empty() {
        cmd.extend(["-d".into(), device.into()]);
    }
    if cache {
        cmd.push("-c".into());
    }
    Ok(cmd)
}

pub fn cmd_to_text(cmd: &[String]) -> String {
    cmd.iter()
        .map(|c| {
            if c.contains(' ') || c.is_empty() {
                format!("\"{c}\"")
            } else {
                c.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Строки вида «  Vulkan0: NVIDIA GeForce GTX 1650 Ti (4096 MiB, 3500 MiB free)».
pub fn parse_devices(text: &str) -> Vec<Value> {
    text.lines().filter_map(parse_device_line).collect()
}

fn parse_device_line(line: &str) -> Option<Value> {
    let line = line.trim();
    let (id, rest) = line.split_once(':')?;
    let letters = id.trim_end_matches(|c: char| c.is_ascii_digit());
    if letters.is_empty() || !letters.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let rest = rest.trim_start();
    // имя — до первой «(», за которой идёт объём памяти до конца строки
    for (pos, _) in rest.match_indices('(') {
        let name = rest[..pos].trim_end();
        if name.is_empty() {
            continue;
        }
        if let Some((total, free)) = parse_mem(&rest[pos + 1..]) {
            return Some(json!({"id": id, "name": name, "total_mb": total, "free_mb": free}));
        }
    }
    None
}

/// `4096 MiB)` или `4096 MiB, 3500 MiB free)`.
fn parse_mem(s: &str) -> Option<(u64, Option<u64>)> {
    let s = s.trim_end().strip_suffix(')')?;
    let num_mib = |t: &str| -> Option<(u64, String)> {
        let t = t.trim_start();
        let digits: String = t.chars().take_while(char::is_ascii_digit).collect();
        let n = digits.parse().ok()?;
        let after = t[digits.len()..].trim_start().strip_prefix("MiB")?;
        Some((n, after.to_string()))
    };
    let (total, after) = num_mib(s)?;
    if after.trim().is_empty() {
        return Some((total, None));
    }
    let after = after.trim_start().strip_prefix(',')?;
    let (free, tail) = num_mib(after)?;
    (tail.trim() == "free").then_some((total, Some(free)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_like_python() {
        let out = "ggml_vulkan: Found 1 Vulkan devices:\n\
                   Available devices:\n\
                   \x20 Vulkan0: NVIDIA GeForce GTX 1650 Ti (4096 MiB, 3500 MiB free)\n\
                   \x20 CUDA0: NVIDIA GeForce RTX 3060 (12288 MiB)\n\
                   \x20 RPC0: Card (beta) (100 MiB, 5 MiB free)\n\
                   not: a device\n";
        let d = parse_devices(out);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0]["id"], "Vulkan0");
        assert_eq!(d[0]["name"], "NVIDIA GeForce GTX 1650 Ti");
        assert_eq!(d[0]["total_mb"], 4096);
        assert_eq!(d[0]["free_mb"], 3500);
        assert_eq!(d[1]["free_mb"], Value::Null);
        assert_eq!(d[2]["name"], "Card (beta)");
    }

    #[test]
    fn rpc_command_matches_python_layout() {
        let dir = tempfile::tempdir().unwrap();
        let bd = dir.path().to_string_lossy().into_owned();
        assert!(build_rpc_cmd(&bd, "0.0.0.0", 50052, 6, "", false).is_err());
        std::fs::write(dir.path().join("rpc-server.exe"), b"").unwrap();
        let cmd = build_rpc_cmd(&bd, "192.168.1.84", 50052, 8, "Vulkan0", true).unwrap();
        assert!(cmd[0].ends_with("rpc-server.exe"));
        assert_eq!(
            &cmd[1..],
            [
                "-H",
                "192.168.1.84",
                "-p",
                "50052",
                "-t",
                "8",
                "-d",
                "Vulkan0",
                "-c"
            ]
        );
        std::fs::write(dir.path().join("ggml-rpc-server.exe"), b"").unwrap();
        let cmd = build_rpc_cmd(&bd, "0.0.0.0", 50052, 6, "", false).unwrap();
        assert!(
            cmd[0].ends_with("ggml-rpc-server.exe"),
            "ggml-rpc-server.exe главнее"
        );
        assert_eq!(cmd.len(), 7);
        assert!(find_bin_dirs(std::slice::from_ref(&bd)).contains(&bd));
    }

    #[test]
    fn quotes_only_when_needed() {
        let c = vec!["C:/a b/x.exe".to_string(), "-p".into(), "".into()];
        assert_eq!(cmd_to_text(&c), "\"C:/a b/x.exe\" -p \"\"");
    }
}
