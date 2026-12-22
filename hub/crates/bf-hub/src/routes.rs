//! Таблица маршрутов ROUTE_POLICY (hub_server.py): маршрута нет — отказ; класс — ворота роли до обработчика.
//! Таблица вшита из `hub-rs/defaults/routes.json` (tools/rust_defaults.py снимает её с Python-хаба).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::Value;

pub const R_PUBLIC: &str = "public";
pub const R_USER: &str = "user";
pub const R_ADMIN: &str = "admin";
pub const R_SUPER: &str = "super_admin";
pub const R_STEPUP: &str = "super_admin+stepup";
pub const R_SERVICE: &str = "service";

const ROUTES: &str = include_str!("../../../defaults/routes.json");

pub struct Routes {
    policy: HashMap<(String, String), String>,
    prefixes: Vec<(String, String, String)>,
    pub web_static: String,
    pub auth_free: HashSet<String>,
}

impl Routes {
    pub fn embedded() -> Self {
        let v: Value = serde_json::from_str(ROUTES).expect("вшитая таблица маршрутов");
        let v = &v["value"];
        let triple = |x: &Value| {
            let a = x.as_array().expect("тройка");
            (
                a[0].as_str().unwrap().to_string(),
                a[1].as_str().unwrap().to_string(),
                a[2].as_str().unwrap().to_string(),
            )
        };
        let policy = v["policy"]
            .as_array()
            .unwrap()
            .iter()
            .map(triple)
            .map(|(m, p, c)| ((m, p), c))
            .collect();
        let prefixes = v["prefixes"]
            .as_array()
            .unwrap()
            .iter()
            .map(triple)
            .collect();
        let auth_free = v["auth_free"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect();
        Routes {
            policy,
            prefixes,
            web_static: v["web_static"].as_str().unwrap().to_string(),
            auth_free,
        }
    }

    /// `route_rule(method, path)` -> (шаблон, класс) | None.
    pub fn rule(&self, method: &str, path: &str, web_dir: &Path) -> Option<(String, String)> {
        if let Some(c) = self.policy.get(&(method.to_string(), path.to_string())) {
            return Some((path.to_string(), c.clone()));
        }
        for (m, prefix, c) in &self.prefixes {
            if m == method && path.starts_with(prefix.as_str()) {
                return Some((format!("{prefix}*"), c.clone()));
            }
        }
        if let Some(c) = self
            .policy
            .get(&(method.to_string(), self.web_static.clone()))
        {
            if web_static(web_dir, path) {
                return Some((self.web_static.clone(), c.clone()));
            }
        }
        None
    }

    pub fn class_of(&self, method: &str, path: &str) -> Option<&str> {
        self.policy
            .get(&(method.to_string(), path.to_string()))
            .map(String::as_str)
    }
}

/// Путь во вшитой копии: «..» снимает часть, как `realpath`, выход за корень — нет; файл или папка.
fn embedded_static(rel: &str) -> bool {
    let mut parts: Vec<&str> = vec![];
    for w in rel.split(['/', '\\']) {
        match w {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return false;
                }
            }
            w => parts.push(w),
        }
    }
    let p = parts.join("/");
    p.is_empty() || crate::embedded::web_file(&p).is_some() || crate::embedded::web_dir_exists(&p)
}

/// `urllib.parse.unquote` (UTF-8, ошибки — заменой).
pub fn unquote(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// `web_static(path)`: '/' или существующий файл/каталог внутри web/ (папки нет — во вшитой копии).
pub fn web_static(web_dir: &Path, path: &str) -> bool {
    if path == "/" {
        return true;
    }
    let rel = unquote(path);
    let rel = rel.trim_start_matches('/');
    if rel.is_empty() || rel.contains('\0') {
        return false;
    }
    if !crate::embedded::web_on_disk(web_dir) {
        return embedded_static(rel);
    }
    let Ok(root) = web_dir.canonicalize() else {
        return false;
    };
    match root.join(rel).canonicalize() {
        Ok(p) => p.starts_with(&root),
        Err(_) => false,
    }
}
