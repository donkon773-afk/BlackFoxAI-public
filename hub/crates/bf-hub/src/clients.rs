//! Реестр клиентов (hub_parts/15_clients.py): кто и откуда ходит к хабу.

use serde_json::{json, Map, Value};

use crate::http::Req;
use crate::util::{clip, now, now_iso};

#[derive(Default)]
pub struct Clients {
    pub map: indexmap_like::Ordered,
}

pub mod indexmap_like {
    use serde_json::{Map, Value};
    /// Словарь в порядке вставки (как dict Python).
    #[derive(Default)]
    pub struct Ordered(pub Map<String, Value>);
}

/// `abs(hash(ua)) % 10000` — в Python хэш строки случаен на каждый запуск; здесь стабильный, суть та же. Хэш пустой
/// строки в Python всегда 0: клиент без User-Agent — `anon:<ip>:0`, как у Python (в журнале и `who` danger_exec).
fn ua_bucket(ua: &str) -> u64 {
    if ua.is_empty() {
        return 0;
    }
    let h = bf_proto::util::sha256_hex(ua.as_bytes());
    u64::from_str_radix(&h[..12], 16).unwrap_or(0) % 10000
}

pub fn guess_device(ua: &str) -> &'static str {
    let u = ua.to_lowercase();
    let has = |x: &str| u.contains(x);
    if has("iphone") {
        "iPhone"
    } else if has("ipad") {
        "iPad"
    } else if has("android") {
        "Android"
    } else if has("macintosh") || has("mac os") {
        "macOS"
    } else if has("windows") {
        "Windows"
    } else if has("linux") {
        "Linux"
    } else if has("python") || has("curl") {
        "script"
    } else {
        "?"
    }
}

impl Clients {
    pub fn touch(
        &mut self,
        req: &Req,
        path: &str,
        role: Option<&str>,
        account_name: Option<&str>,
    ) -> Value {
        let ip = req.peer.as_str();
        let mut cid = clip(req.h("X-BF-Client-Id"), 80);
        let ua = clip(req.h("User-Agent"), 200);
        let path = clip(path, 200);
        if cid.is_empty() {
            cid = format!("anon:{ip}:{}", ua_bucket(&ua));
        }
        let raw_name = crate::routes::unquote(req.h("X-BF-Client-Name"));
        let name = crate::security::clip_name(Some(&Value::from(
            account_name.map(String::from).unwrap_or(raw_name),
        )));
        let admin = crate::app::is_admin_role(role);
        let m = &mut self.map.0;
        let c = m.entry(cid.clone()).or_insert_with(|| {
            json!({"id": cid, "name": name, "ip": ip, "user_agent": ua, "first_seen": now_iso(), "last_seen": now_iso(), "requests": 0,
                "tasks": 0, "last_path": path, "device": guess_device(&ua), "device_info": {}, "is_admin": admin})
        });
        c["last_seen"] = now_iso().into();
        c["last_seen_ts"] = json!(now());
        c["ip"] = ip.into();
        c["is_admin"] = admin.into();
        if !name.is_empty() {
            c["name"] = name.into();
        }
        c["requests"] = json!(c["requests"].as_i64().unwrap_or(0) + 1);
        let quiet = [
            "/api/state",
            "/api/telemetry",
            "/api/threads/",
            "/api/clients",
            "/api/models/downloads",
            "/api/models/live",
        ];
        if !quiet.iter().any(|p| path.starts_with(p)) {
            c["last_path"] = path.clone().into();
        }
        if path == "/api/execute" {
            c["tasks"] = json!(c["tasks"].as_i64().unwrap_or(0) + 1);
        }
        let out = c.clone();
        if m.len() > 200 {
            let mut v: Vec<(String, f64)> = m
                .iter()
                .map(|(k, c)| (k.clone(), crate::util::float_or0(c.get("last_seen_ts"))))
                .collect();
            v.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            for (k, _) in v.into_iter().take(50) {
                m.remove(&k);
            }
        }
        out
    }

    pub fn list(&self) -> Vec<Value> {
        let t = now();
        self.map
            .0
            .values()
            .map(|c| {
                let mut d = c.clone();
                let idle = t - crate::util::float_or0(c.get("last_seen_ts"));
                d["idle_s"] = json!(idle as i64);
                d["active"] = json!(idle < 15.0);
                d["is_anon"] = json!(c["id"].as_str().unwrap_or("").starts_with("anon:"));
                d
            })
            .collect()
    }

    pub fn get(&self, cid: &str) -> Option<Value> {
        self.map.0.get(cid).cloned()
    }

    pub fn set_device_info(&mut self, cid: &str, info: &Map<String, Value>) {
        const KEYS: [&str; 13] = [
            "platform",
            "os",
            "browser",
            "screen",
            "language",
            "timezone",
            "cores",
            "memory_gb",
            "touch",
            "connection",
            "brands",
            "mobile",
            "model",
        ];
        if let Some(c) = self.map.0.get_mut(cid) {
            let mut out = Map::new();
            for (k, v) in info {
                if KEYS.contains(&k.as_str()) {
                    let val = match v {
                        Value::Number(_) | Value::Bool(_) => v.clone(),
                        _ => Value::String(clip(&crate::util::py_str(v), 120)),
                    };
                    out.insert(k.clone(), val);
                }
            }
            c["device_info"] = Value::Object(out);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ua_bucket_empty_is_zero_like_python_hash() {
        assert_eq!(super::ua_bucket(""), 0);
        assert!(super::ua_bucket("Mozilla/5.0") < 10000);
    }
}
