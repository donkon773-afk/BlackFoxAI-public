//! Движки инференса и LM Studio на узле: `ENGINES`, `find_engine`, `find_llama_server`, `engines_status`,
//! `engine_install_plan`, `_ENGINE_PINS`, `parse_help`, `engine_options`, `check_extra`, `apply_extra`,
//! `ollama_action`, `lms_*`, `llama_processes`, `llm_port_owners`, `gguf_file_problem`, `lms_model_problem`
//! (node_agent.py стр. ~1703–1860, ~3013–3720, ~7311–7360).
//!
//! Бинарники движков агент не скачивает сам: только по `engine_install` из зашитого списка (адрес, версия,
//! sha256). Сборка из исходников (ik_llama.cpp, ExLlamaV3/TabbyAPI) в bf-agent не перенесена.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};

use super::HubNode;

pub struct Engine {
    pub id: &'static str,
    pub title: &'static str,
    pub formats: &'static [&'static str],
    pub bin: &'static str,
    pub dirs: &'static str,
    pub params: &'static [&'static str],
    pub archs: &'static [&'static str],
    pub home: &'static str,
}

const LLAMA_PARAMS: &[&str] = &[
    "flash_attn", "cache_type_k", "cache_type_v", "batch", "ubatch", "parallel", "mlock", "main_gpu", "split_mode",
    "tensor_split", "seed", "mmproj", "draft_model", "reasoning", "cache_ram_mib",
];

pub const ENGINES: [Engine; 5] = [
    Engine { id: "llamacpp", title: "llama.cpp", formats: &["gguf"], bin: "llama-server", dirs: "llama", params: LLAMA_PARAMS, archs: &[], home: "https://github.com/ggml-org/llama.cpp" },
    Engine { id: "ik_llama", title: "ik_llama.cpp", formats: &["gguf"], bin: "llama-server", dirs: "ik", params: LLAMA_PARAMS, archs: &[], home: "https://github.com/ikawrakow/ik_llama.cpp" },
    Engine { id: "rustingstrata", title: "RustingStrata", formats: &["gguf"], bin: "rustingstrata", dirs: "rustingstrata",
             params: &["threads", "cache_type_k", "cache_type_v", "parallel", "tensor_split", "mmproj", "draft_model", "mtp", "draft_tokens", "cache_ram_mib", "vram_margin_mib", "idle_ttl_s"],
             archs: &[], home: "https://github.com/RustingStudio/RustingStrata" },
    Engine { id: "questwend", title: "QuestWend", formats: &["gguf"], bin: "qw-server", dirs: "questwend",
             params: &["mmproj", "experts", "mtp", "draft_tokens", "tensor_split", "reasoning"], archs: &[], home: "https://github.com/kishida/questwend" },
    Engine { id: "exllamav3", title: "ExLlamaV3 (TabbyAPI)", formats: &["exl3"], bin: "main.py", dirs: "tabbyapi", params: &[], archs: &[], home: "https://github.com/turboderp-org/exllamav3" },
];

pub fn engine(id: &str) -> Option<&'static Engine> {
    ENGINES.iter().find(|e| e.id == id)
}

/// Готовые сборки под Windows x64 (`_ENGINE_PINS`): каталог и файлы (адрес, sha256, размер, имя файла или "" — архив).
pub type Pin = (&'static str, &'static str, u64, &'static str);

pub fn pins(engine: &str, nvidia: bool) -> Option<(&'static str, &'static [Pin])> {
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return None;
    }
    const LLAMA: &[Pin] = &[
        ("https://github.com/ggml-org/llama.cpp/releases/download/b13056/llama-b13056-bin-win-cuda-13.5-x64.zip",
         "f9d68ac70fadcd7e03b9e2aad43d40c1137050e204683af09d655c94f102da23", 235317502, ""),
        ("https://github.com/ggml-org/llama.cpp/releases/download/b13056/cudart-llama-bin-win-cuda-13.5-x64.zip",
         "c2bf4cc202bfbaaa7a0b75f5082457c3811326947bb216059b72839d844e9cba", 426314199, ""),
    ];
    const STRATA: &[Pin] = &[("https://github.com/RustingStudio/RustingStrata/releases/download/v1.7.0/rustingstrata-windows-x86_64.exe",
        "e01017513e1aaf0d28ba7989f477eb9327be36093b1f09374977c0a6d5a41da0", 29438976, "rustingstrata.exe")];
    const QW_CUDA: &[Pin] = &[
        ("https://github.com/kishida/questwend/releases/download/b007/questwend-win-cuda-x64-b007.zip",
         "a81adecad15842f3c1c9be9fea156f18a020cc3801c179b624bd8d0a66af34ea", 122905002, ""),
        ("https://github.com/kishida/questwend/releases/download/b007/cudart-win-x64-cu12.9.2.zip",
         "3b17a7efc1bd8aa331b061aa7689d941a82040b9ec6b6bef8047586839421127", 549515579, ""),
    ];
    const QW_VULKAN: &[Pin] = &[("https://github.com/kishida/questwend/releases/download/b007/questwend-win-vulkan-x64-b007.zip",
        "08420d656a187f38199e0023242632f6cdabaed4310a5c69303ca9ca774dadd4", 14838899, "")];
    match engine {
        "llamacpp" => Some(("llama-b13056-cuda", LLAMA)),
        "rustingstrata" => Some(("rustingstrata-1.7.0", STRATA)),
        "questwend" if nvidia => Some(("questwend-b007-cuda", QW_CUDA)),
        "questwend" => Some(("questwend-b007-vulkan", QW_VULKAN)),
        _ => None,
    }
}

fn exe_name(bin: &str) -> String {
    if bin.ends_with(".py") || !cfg!(windows) {
        bin.to_string()
    } else {
        format!("{bin}.exe")
    }
}

/// Папки `<runtimes>\<префикс>*\<файл>`, от новых имён к старым.
fn in_runtimes(node: &HubNode, prefix: &str, name: &str) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(&node.cfg.runtimes)
        .ok()?
        .flatten()
        .filter(|d| d.file_name().to_string_lossy().starts_with(prefix))
        .map(|d| d.path().join(name))
        .filter(|p| p.is_file())
        .collect();
    found.sort();
    found.pop()
}

/// `find_llama_server`: свой каталог движков, затем сборки LM Studio, затем PATH.
pub fn find_llama_server(node: &HubNode) -> Option<PathBuf> {
    if let Some(p) = in_runtimes(node, "llama", &exe_name("llama-server")) {
        return Some(p);
    }
    let mut cands = vec![];
    let ext = node.cfg.lmstudio_dir.join("extensions").join("backends");
    walk(&ext, 6, &mut |p| {
        let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if n.starts_with("llama-server") && (!cfg!(windows) || n.ends_with(".exe")) {
            cands.push(p.to_path_buf());
        }
    });
    if let Some(w) = node.host.which("llama-server") {
        cands.push(w);
    }
    cands.sort();
    cands.pop()
}

pub fn walk(dir: &Path, depth: usize, f: &mut dyn FnMut(&Path)) {
    if depth == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(&e.path(), depth - 1, f);
        } else if ft.is_file() {
            f(&e.path());
        }
    }
}

/// `find_engine`.
pub fn find_engine(node: &HubNode, id: &str) -> Option<PathBuf> {
    if id == "llamacpp" {
        return find_llama_server(node);
    }
    let spec = engine(id)?;
    if let Ok(o) = std::env::var(format!("BLACKFOX_ENGINE_{}", id.to_uppercase()))
        && Path::new(&o).is_file()
    {
        return Some(PathBuf::from(o));
    }
    let name = exe_name(spec.bin);
    if let Some(p) = in_runtimes(node, spec.dirs, &name) {
        return Some(p);
    }
    if id == "rustingstrata" && cfg!(windows) {
        let p = super::local_data().join("Programs").join("RustingStrata").join(&name);
        if p.is_file() {
            return Some(p);
        }
    }
    if id == "rustingstrata" || id == "questwend" {
        return node.host.which(spec.bin);
    }
    None
}

pub fn has_nvidia(node: &HubNode) -> bool {
    node.host.which("nvidia-smi").is_some()
}

/// `engine_install_plan`.
pub fn install_plan(node: &HubNode, id: &str) -> Value {
    let mut out = json!({"supported": false, "reason": "", "download_mb": 0, "how": ""});
    if engine(id).is_none() || !cfg!(all(windows, target_arch = "x86_64")) {
        out["reason"] = json!("эта система не поддерживается");
    } else if id == "exllamav3" || id == "ik_llama" {
        out["reason"] = json!("установка сборкой из исходников в bf-agent не перенесена — поставьте движок вручную");
    } else if let Some((_, files)) = pins(id, has_nvidia(node)) {
        out = json!({"supported": true, "reason": "", "download_mb": files.iter().map(|f| f.2).sum::<u64>() / 1_000_000,
                     "how": "готовая сборка с GitHub, sha256 сверяется"});
    } else {
        out["reason"] = json!("для этой системы готовой сборки нет");
    }
    out
}

/// `engines_status`.
pub fn status(node: &HubNode) -> Value {
    Value::Array(
        ENGINES
            .iter()
            .map(|e| {
                let path = find_engine(node, e.id).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                json!({"id": e.id, "title": e.title, "formats": e.formats, "params": e.params, "home": e.home,
                       "found": !path.is_empty(), "path": path, "archs": e.archs, "install": install_plan(node, e.id)})
            })
            .collect(),
    )
}

fn re(s: &str) -> Regex {
    Regex::new(s).unwrap()
}

/// `_DENY_FLAG`: флаги, которые хабу задавать нельзя (адреса, пути, ключи, сеть, исполнение).
pub fn deny_flag(flag: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        re(concat!(
            r"^--(no-)?(host|port|addr|ssl|webui|ui|alias|help|usage|version|licen|completion|list|cache-list|check|open|",
            r"tools$|mcp|agent|allowed|disable-auth|cors|proxy|rpc|offline|hf|hugging|docker|mmproj|models?($|-)|",
            r"lora|control-vector|grammar|chat-template|prompt|json-schema|override-kv|cache-profile|ple$|",
            r"lookup-cache|mtp-model|draft-model|spec-draft-model|embedding|rerank|media|props|slots|config|export|",
            r"send-tracebacks|use-dummy|dummy|api|sleep|reuse-port|slot-save|listen|download|repo|exec|shell|command)|",
            r"(^|-)(file|files|fname|path|url|dir|dirs|key|keys|log|secret)(-|$)|logdir|logfile"
        ))
    })
    .is_match(flag)
}

/// `parse_help`: параметры движка из его справки (llama.cpp, clap, argparse).
pub fn parse_help(text: &str) -> Vec<Value> {
    let head1 = re(r"^-{3,}\s*(.+?)\s*-{3,}$");
    let head2 = re(r"^([A-Za-z][\w \-]{1,40}):$");
    // `-(?!-)[\w\-]{1,12}`: короткий флаг — после «-» не второй «-»
    let opt = re(r"^\s{0,12}(?:-\w[\w\-]{0,11},\s+)*(--[a-zA-Z][\w\-]*)(.*)$");
    let more_re = re(r"^,\s+(-[\w\-]{1,40})(.*)$");
    let single_re = re(r"^[ =](\S.*?)(?:\s{2,}(.*))?$");
    let bracket = re(r"[\[<({]");
    let mut out: Vec<Value> = vec![];
    let mut seen = std::collections::HashSet::new();
    let mut section = String::new();
    let mut current: Option<usize> = None;
    for line in text.lines() {
        let stripped = line.trim();
        let h = head1.captures(stripped).or_else(|| head2.captures(line.trim_end()));
        if let Some(h) = h {
            section = h[1].to_string();
            current = None;
            continue;
        }
        if let Some(m) = opt.captures(line) {
            let flag = m[1].to_string();
            let mut rest = m[2].to_string();
            let mut negative = String::new();
            while let Some(mm) = more_re.captures(&rest.clone()) {
                if mm[1].starts_with("--no-") {
                    negative = mm[1].to_string();
                }
                rest = mm[2].to_string();
            }
            let (mut meta, mut desc) = (String::new(), rest.trim().to_string());
            if let Some(s) = single_re.captures(&rest) {
                let cand = s[1].trim().to_string();
                if cand.chars().count() <= 70 && (!cand.contains(' ') || bracket.is_match(&cand)) {
                    meta = cand;
                    desc = s.get(2).map(|d| d.as_str().trim().to_string()).unwrap_or_default();
                }
            }
            current = None;
            if seen.contains(&flag) || deny_flag(&flag) {
                continue;
            }
            seen.insert(flag.clone());
            out.push(json!({"flag": flag, "negative": negative, "meta": meta, "desc": desc, "section": section, "choices": []}));
            current = Some(out.len() - 1);
            continue;
        }
        if let Some(i) = current
            && !stripped.is_empty()
            && line.starts_with("      ")
            && !stripped.starts_with("--")
            && !stripped.starts_with('-')
            && !stripped.starts_with("(env")
        {
            let d = out[i]["desc"].as_str().unwrap_or("").to_string();
            if d.chars().count() < 400 {
                out[i]["desc"] = json!(format!("{d} {stripped}").trim().to_string());
            }
        } else if let Some(i) = current
            && !out[i]["desc"].as_str().unwrap_or("").is_empty()
            && stripped.starts_with("- ")
            && out[i]["desc"].as_str().unwrap_or("").chars().count() < 400
        {
            let d = out[i]["desc"].as_str().unwrap_or("").to_string();
            out[i]["desc"] = json!(format!("{d} {stripped}"));
        } else if stripped.is_empty() {
            continue;
        } else if !line.starts_with(' ') {
            current = None;
        }
    }
    let ch1 = re(r"^[\[({<]+([\w.\-]+(?:\s*[|,]\s*[\w.\-]+)+)[\])}>]+$");
    let ch2 = re(r"\[possible values: ([^\]]+)\]");
    for o in out.iter_mut() {
        let meta = o["meta"].as_str().unwrap_or("").to_string();
        let desc = o["desc"].as_str().unwrap_or("").to_string();
        let found = ch1.captures(&meta).or_else(|| ch2.captures(&desc)).map(|c| c[1].to_string());
        if let Some(f) = found {
            let choices: Vec<String> = f
                .split(['|', ','])
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .take(30)
                .collect();
            o["choices"] = json!(choices);
        }
        o["desc"] = json!(desc.chars().take(400).collect::<String>());
    }
    out.truncate(400);
    out
}

/// Окружение движка без секретов (`key|token|secret|passw|credential|auth`) и без `LLAMA_ARG_*`.
pub fn clean_env() -> Vec<(String, String)> {
    let r = re(r"(?i)key|token|secret|passw|credential|auth");
    std::env::vars()
        .filter(|(k, _)| !r.is_match(k) && !k.to_uppercase().starts_with("LLAMA_ARG_"))
        .collect()
}

/// `engine_options`: параметры движка из его `--help` (кэш по пути и времени файла).
pub fn options(node: &HubNode, id: &str, exe: Option<&Path>) -> Result<Vec<Value>, String> {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<(String, PathBuf, u128), Vec<Value>>>> = OnceLock::new();
    let exe = exe.map(Path::to_path_buf).or_else(|| find_engine(node, id));
    let Some(exe) = exe.filter(|e| engine(id).is_some() && e.is_file()) else {
        return Err("движок не найден на узле".into());
    };
    let mtime = std::fs::metadata(&exe)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = (id.to_string(), exe.clone(), mtime);
    let cache = CACHE.get_or_init(Default::default);
    if let Some(v) = cache.lock().unwrap().get(&key) {
        return Ok(v.clone());
    }
    let exe_s = exe.to_string_lossy().into_owned();
    let argv: Vec<String> = match id {
        "exllamav3" => return Err("ExLlamaV3 (TabbyAPI): справка о параметрах в bf-agent не перенесена".into()),
        "rustingstrata" => vec![exe_s, "serve".into(), "--help".into()],
        _ => vec![exe_s, "--help".into()],
    };
    let mut env = clean_env();
    env.push(("COLUMNS".into(), "120".into()));
    let o = node.host.run(&argv, Duration::from_secs(150), exe.parent(), Some(env), None);
    let found = parse_help(&format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)));
    if found.is_empty() {
        return Err("движок не показал справку о параметрах".into());
    }
    cache.lock().unwrap().insert(key, found.clone());
    Ok(found)
}

/// `check_extra`: форма пользовательских параметров профиля.
pub fn check_extra(extra: &Value) -> Result<serde_json::Map<String, Value>, String> {
    let Some(m) = extra.as_object().filter(|m| m.len() <= 60) else {
        return Err("extra: не более 60 параметров".into());
    };
    let flag_re = re(r"^--[a-zA-Z0-9][\w\-]{0,60}$");
    let val_re = re(r"^[\w.,:+=%| \-]{0,120}$");
    for (flag, value) in m {
        if !flag_re.is_match(flag) || deny_flag(flag) {
            return Err(format!("параметр {} задавать нельзя", flag.chars().take(60).collect::<String>()));
        }
        if value == &Value::Bool(true) {
            continue;
        }
        match value.as_str() {
            Some(v) if val_re.is_match(v) && !v.starts_with("--") => {}
            _ => return Err(format!("{flag}: в значении только буквы, цифры и знаки . , : + = % | - (без путей и адресов)")),
        }
    }
    Ok(m.clone())
}

/// `apply_extra`: свои значения параметров заменяют выставленные загрузчиком.
pub fn apply_extra(cmd: &[String], extra: &serde_json::Map<String, Value>, options: &[Value]) -> Result<Vec<String>, String> {
    let mut known: HashMap<String, &Value> = HashMap::new();
    for o in options {
        known.insert(o["flag"].as_str().unwrap_or("").to_string(), o);
        if let Some(n) = o["negative"].as_str().filter(|n| !n.is_empty()) {
            known.insert(n.to_string(), o);
        }
    }
    let flag_like = re(r"^--?[a-zA-Z]");
    let mut out = cmd.to_vec();
    for (flag, value) in extra {
        let Some(option) = known.get(flag) else {
            return Err(format!("у этой сборки движка нет параметра {flag}"));
        };
        for name in [option["flag"].as_str().unwrap_or(""), option["negative"].as_str().unwrap_or("")] {
            while !name.is_empty() && let Some(i) = out.iter().position(|a| a == name) {
                let mut end = i + 1;
                while end < out.len() && !flag_like.is_match(&out[end]) {
                    end += 1;
                }
                out.drain(i..end);
            }
        }
        if value == &Value::Bool(true) {
            out.push(flag.clone());
        } else {
            let v = value.as_str().unwrap_or("");
            out.push(flag.clone());
            if option["meta"].as_str().unwrap_or("").contains("...") {
                out.extend(v.split_whitespace().map(String::from));
            } else {
                out.push(v.to_string());
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- Ollama

fn ollama_port(node: &HubNode) -> u16 {
    node.cfg
        .ollama_url
        .rsplit(':')
        .next()
        .and_then(|p| p.trim_end_matches('/').parse().ok())
        .unwrap_or(11434)
}

fn ollama_json(node: &HubNode, method: &str, path: &str, body: Option<&Value>, timeout: u64) -> Result<Value, String> {
    let raw = body.map(|b| serde_json::to_vec(b).unwrap()).unwrap_or_default();
    let (code, data) = super::llm::local_request(ollama_port(node), method, path, &raw, Duration::from_secs(timeout))
        .map_err(|e| e.to_string())?;
    if code >= 400 {
        return Err(format!("HTTP Error {code}: {}", String::from_utf8_lossy(&data).chars().take(200).collect::<String>()));
    }
    if data.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    serde_json::from_slice(&data).map_err(|e| e.to_string())
}

/// `ollama_action`: служба со своим API на 127.0.0.1:11434, процесс не наш.
pub fn ollama(node: &HubNode, op: &str, args: &Value) -> Value {
    let name = super::py_str(args.get("model").unwrap_or(&Value::Null)).trim().to_string();
    let name_re = re(r"^(?:hf\.co/\w[\w.\-]*/\w[\w.\-]*|(?:\w[\w\-]*/)?\w[\w.\-]*)(?::[\w.\-]+)?$");
    if ["show", "load", "unload", "delete"].contains(&op) && !name_re.is_match(&name) {
        return json!({"ok": false, "error": "model: недопустимое имя модели Ollama"});
    }
    let r = (|| -> Result<Value, String> {
        match op {
            "status" => {
                let models = match ollama_json(node, "GET", "/api/tags", None, 4) {
                    Ok(v) => v["models"].clone(),
                    Err(_) => {
                        return Ok(json!({"ok": true, "output": {"running": false, "installed": node.host.which("ollama").is_some(),
                                                               "models": [], "loaded": []}}));
                    }
                };
                let loaded = ollama_json(node, "GET", "/api/ps", None, 4)?["models"].clone();
                let or_empty = |v: Value| if v.is_array() { v } else { json!([]) };
                Ok(json!({"ok": true, "output": {"running": true, "installed": true, "models": or_empty(models), "loaded": or_empty(loaded)}}))
            }
            "show" => {
                let d = ollama_json(node, "POST", "/api/show", Some(&json!({"model": name})), 20)?;
                Ok(json!({"ok": true, "output": {"details": d.get("details"), "parameters": d.get("parameters"),
                                                 "template": d.get("template"), "capabilities": d.get("capabilities")}}))
            }
            "load" | "unload" => {
                let keep = if op == "unload" {
                    json!(0)
                } else {
                    json!(Some(super::py_str(args.get("keep_alive").unwrap_or(&Value::Null))).filter(|s| !s.is_empty()).unwrap_or("30m".into()))
                };
                let mut body = json!({"model": name, "stream": false, "keep_alive": keep});
                if op == "load" {
                    let mut options = serde_json::Map::new();
                    const INTS: [&str; 8] = ["num_gpu", "num_thread", "num_batch", "num_keep", "main_gpu", "num_predict", "seed", "top_k"];
                    const FLOATS: [&str; 5] = ["temperature", "top_p", "min_p", "repeat_penalty", "repeat_last_n_x"];
                    const BOOLS: [&str; 3] = ["use_mmap", "use_mlock", "low_vram"];
                    if let Some(o) = args.get("options").and_then(Value::as_object) {
                        for (k, v) in o {
                            if v.is_null() || v == "" {
                                continue;
                            }
                            if INTS.contains(&k.as_str()) {
                                options.insert(k.clone(), json!(super::py_int(v).ok_or(format!("invalid literal for int(): {v}"))?));
                            } else if FLOATS.contains(&k.as_str()) {
                                let f = v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()));
                                options.insert(k.clone(), json!(f.ok_or(format!("could not convert to float: {v}"))?));
                            } else if BOOLS.contains(&k.as_str()) {
                                let s = super::py_str(v).to_lowercase();
                                options.insert(k.clone(), json!(["1", "true", "on"].contains(&s.as_str())));
                            }
                        }
                    }
                    if let Some(c) = args.get("ctx").filter(|c| super::truthy(c)) {
                        options.insert("num_ctx".into(), json!(super::py_int(c).ok_or("ctx — число")?.clamp(512, 1_048_576)));
                    }
                    if let Some(g) = args.get("gpu_layers").filter(|g| !g.is_null() && *g != "") {
                        options.insert("num_gpu".into(), json!(super::py_int(g).ok_or("gpu_layers — число")?.max(0)));
                    }
                    if !options.is_empty() {
                        body["options"] = Value::Object(options);
                    }
                }
                ollama_json(node, "POST", "/api/generate", Some(&body), 600)?;
                Ok(json!({"ok": true, "output": format!("{}: {name}", if op == "unload" { "выгружена" } else { "загружена" })}))
            }
            "delete" => {
                ollama_json(node, "DELETE", "/api/delete", Some(&json!({"model": name})), 20)?;
                Ok(json!({"ok": true, "output": format!("удалена: {name}")}))
            }
            _ => Ok(json!({"ok": false, "error": "неизвестное действие Ollama"})),
        }
    })();
    r.unwrap_or_else(|e| json!({"ok": false, "error": format!("Ollama: {e}")}))
}

// ---------------------------------------------------------------- LM Studio

/// `lms_path`.
pub fn lms_path(node: &HubNode) -> Option<PathBuf> {
    let p = node.cfg.lmstudio_dir.join("bin").join(exe_name("lms"));
    if p.is_file() {
        return Some(p);
    }
    node.host.which("lms")
}

/// `lms`: -> (код, stdout, stderr).
pub fn lms(node: &HubNode, args: &[String], timeout: u64) -> (i32, String, String) {
    let Some(p) = lms_path(node) else {
        return (127, String::new(), "lms CLI not found (LM Studio → Developer → install lms)".into());
    };
    let mut argv = vec![p.to_string_lossy().into_owned()];
    argv.extend(args.iter().cloned());
    let o = node.host.run(&argv, Duration::from_secs(timeout), None, None, None);
    (o.code, o.out(), o.err())
}

/// `tail_json`: JSON, которым заканчивается вывод (некоторые версии lms печатают заставку).
fn tail_json(text: &str) -> &str {
    let t = text.trim_end();
    let opener = match t.chars().last() {
        Some(']') => '[',
        Some('}') => '{',
        _ => return "",
    };
    t.find(opener).map(|i| &t[i..]).unwrap_or("")
}

/// `lms_json`: -> (данные или null, ошибка).
pub fn lms_json(node: &HubNode, args: &[&str], timeout: u64) -> (Value, String) {
    let mut a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    a.push("--json".into());
    let (rc, out, err) = lms(node, &a, timeout);
    if rc != 0 {
        return (Value::Null, if err.is_empty() { out } else { err }.trim().to_string());
    }
    if let Ok(v) = serde_json::from_str(&out) {
        return (v, String::new());
    }
    let tail = tail_json(&out);
    if !tail.is_empty()
        && let Ok(v) = serde_json::from_str(tail)
    {
        return (v, String::new());
    }
    (Value::Null, "unparseable lms output".into())
}

/// `lms_arg_ok`: непустое и не начинается с '-' (иначе это флаг lms).
pub fn lms_arg_ok(v: &str) -> bool {
    let v = v.trim();
    !v.is_empty() && !v.starts_with('-')
}

/// `gguf_file_problem`: почему файл заведомо не модель, или "".
pub fn gguf_file_problem(path: &Path) -> String {
    use std::io::Read;
    let size = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) => return format!("Файл модели не читается: {e}"),
    };
    if size == 0 {
        return "Файл модели пустой (0 байт): загрузка или копирование оборвались. Скачайте модель заново".into();
    }
    let mut head = [0u8; 4];
    match std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)) {
        Ok(()) if &head == b"GGUF" => String::new(),
        Ok(()) => "Файл не похож на GGUF (нет заголовка GGUF): он повреждён или это не модель. Скачайте заново".into(),
        Err(e) => format!("Файл модели не читается: {e}"),
    }
}

/// `lms_model_problem`.
pub fn lms_model_problem(node: &HubNode, model: &str) -> String {
    let (key, quant) = model.split_once('@').unwrap_or((model, ""));
    let name = key.trim().to_lowercase().rsplit('/').next().unwrap_or("").to_string();
    let quant = quant.trim().to_lowercase();
    let md = node.models_dir();
    if name.is_empty() || !md.is_dir() {
        return String::new();
    }
    let mut files = vec![];
    for pub_dir in std::fs::read_dir(md).into_iter().flatten().flatten() {
        for repo in std::fs::read_dir(pub_dir.path()).into_iter().flatten().flatten() {
            let rn = repo.file_name().to_string_lossy().to_lowercase();
            if repo.path().is_dir() && rn.strip_suffix("-gguf").unwrap_or(&rn) == name {
                for f in std::fs::read_dir(repo.path()).into_iter().flatten().flatten() {
                    let fname = f.file_name().to_string_lossy().to_lowercase();
                    if fname.ends_with(".gguf") && !fname.starts_with("mmproj") && (quant.is_empty() || fname.contains(&quant)) {
                        files.push(f.path());
                    }
                }
            }
        }
    }
    let problems: Vec<(String, String)> = files
        .iter()
        .take(64)
        .map(|f| (f.file_name().unwrap().to_string_lossy().into_owned(), gguf_file_problem(f)))
        .collect();
    if !problems.is_empty() && problems.iter().all(|p| !p.1.is_empty()) {
        return format!("{}: {}", problems[0].0, problems[0].1);
    }
    String::new()
}

/// `_clean`: без управляющих последовательностей, последние 4000 знаков.
pub fn clean(s: &str) -> String {
    let t = re(r"\x1b\[[0-9;]*[A-Za-z]").replace_all(s, "").trim().to_string();
    let n = t.chars().count();
    t.chars().skip(n.saturating_sub(4000)).collect()
}

// ---------------------------------------------------------------- процессы LLM

/// `llama_processes`: LLM-серверы по имени исполняемого («lms» — только целым словом).
pub fn llama_processes(node: &HubNode) -> Value {
    let r = re(r"(?i)llama|ollama|koboldcpp|vllm|LM Studio|\blms\b");
    Value::Array(
        node.host
            .processes()
            .into_iter()
            .filter(|p| r.is_match(&p.name) && !p.name.contains("node_agent"))
            .map(|p| json!({"pid": p.pid, "name": p.name, "cmd": p.cmd}))
            .collect(),
    )
}

pub fn port_arg(cmd: &str) -> Option<u16> {
    re(r"--port[ =](\d{2,5})(?:\D|$)")
        .captures(cmd)
        .and_then(|c| c[1].parse().ok())
        .filter(|p| *p >= 1)
}

fn kind_from_cmd(cmd: &str) -> &'static str {
    let c = cmd.to_lowercase();
    if c.contains("ollama") {
        "ollama"
    } else if c.contains("vllm") {
        "vllm"
    } else if c.contains("ik_llama") || c.contains("\\ik") {
        "ik_llama"
    } else {
        "llamacpp"
    }
}

/// `llm_port_owners`: порты LLM-серверов по процессам (свои запуски и найденные в системе).
pub fn llm_port_owners(node: &HubNode) -> HashMap<u16, String> {
    let mut owners = HashMap::new();
    for port in node.runtime.active_ports() {
        owners.insert(port, "blackfox".to_string());
    }
    let mut cmds: Vec<String> = node
        .started
        .lock()
        .unwrap()
        .iter()
        .filter(|(pid, _)| node.host.alive(**pid))
        .map(|(_, c)| c.join(" "))
        .collect();
    cmds.extend(
        llama_processes(node)
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| p["cmd"].as_str().unwrap_or("").to_string()),
    );
    for c in cmds {
        if let Some(p) = port_arg(&c) {
            owners.entry(p).or_insert_with(|| kind_from_cmd(&c).to_string());
        }
    }
    owners
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_help_llama_style() {
        let help = "----- common params -----\n\n-h,    --help, --usage                  print usage and exit\n\
-t,    --threads N                      number of threads (default: -1)\n\
-c,    --ctx-size N                     size of the prompt context\n\
-fa,   --flash-attn [on|off|auto]       set Flash Attention use\n\
       --host HOST                      ip address to listen\n\
-kvo,  --kv-offload, -nkvo, --no-kv-offload\n\
                                        whether to enable KV cache offloading\n\
-m,    --model FNAME                    model path\n";
        let o = parse_help(help);
        let flags: Vec<&str> = o.iter().map(|x| x["flag"].as_str().unwrap()).collect();
        assert_eq!(flags, ["--threads", "--ctx-size", "--flash-attn", "--kv-offload"]);
        assert_eq!(o[2]["choices"], json!(["on", "off", "auto"]));
        assert_eq!(o[3]["negative"], "--no-kv-offload");
        assert_eq!(o[0]["section"], "common params");
        assert!(deny_flag("--host") && deny_flag("--log-file") && deny_flag("--model") && !deny_flag("--threads"));
    }

    #[test]
    fn extra_parameters() {
        assert!(check_extra(&json!({"--threads": "8", "--mlock": true})).is_ok());
        assert!(check_extra(&json!({"--host": "0.0.0.0"})).is_err());
        assert!(check_extra(&json!({"--threads": "../x"})).is_err());
        let opts = parse_help("-t, --threads N   threads\n    --mlock   lock\n");
        let cmd: Vec<String> = ["llama-server", "-t", "4", "--port", "1"].iter().map(|s| s.to_string()).collect();
        let extra = check_extra(&json!({"--threads": "8", "--mlock": true})).unwrap();
        let out = apply_extra(&cmd, &extra, &opts).unwrap();
        assert!(out.ends_with(&["--threads".into(), "8".into(), "--mlock".into()]));
        assert!(apply_extra(&cmd, &check_extra(&json!({"--nope": "1"})).unwrap(), &opts).is_err());
    }
}
