//! Счётчик фильтра пиров в режиме audit (`peer_filter_note`, data/peer_filter.json).

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::util::{float_or0, now, now_iso};

pub struct PeerState {
    path: PathBuf,
    pub since: f64,
    pub auto: bool,
    pub hits: Map<String, Value>,
    writable: bool,
}

impl PeerState {
    pub fn load(data_dir: &Path) -> PeerState {
        let path = data_dir.join("peer_filter.json");
        let mut st = PeerState {
            path: path.clone(),
            since: 0.0,
            auto: false,
            hits: Map::new(),
            writable: true,
        };
        match bf_store::read_json(&path) {
            Ok(Some(Value::Object(d))) => {
                st.since = float_or0(d.get("since"));
                st.auto = crate::util::truthy(d.get("auto"));
                st.hits = d
                    .get("hits")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
            }
            Ok(None) => {}
            _ => st.writable = crate::security::quarantine(&path),
        }
        st
    }

    pub fn save(&self) {
        if !self.writable {
            return;
        }
        let v = json!({"since": self.since, "auto": self.auto, "hits": self.hits});
        if let Ok(t) = bf_proto::pyjson::to_string(&v) {
            let _ = bf_store::write_atomic(&self.path, t.as_bytes(), false);
        }
    }

    /// -> писать ли событие в журнал (одна запись на адрес раз в 10 минут).
    pub fn note(&mut self, ip: &str) -> bool {
        let t = now();
        let rec = self
            .hits
            .entry(ip)
            .or_insert_with(|| json!({"n": 0, "first": now_iso(), "last": 0}));
        let n = float_or0(rec.get("n")) as i64 + 1;
        rec["n"] = n.into();
        let fresh = t - float_or0(rec.get("last")) >= 600.0;
        if fresh {
            rec["last"] = json!(t);
        }
        if self.hits.len() > 500 {
            let mut keys: Vec<(String, f64)> = self
                .hits
                .iter()
                .map(|(k, v)| (k.clone(), float_or0(v.get("last"))))
                .collect();
            keys.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            for (k, _) in keys.into_iter().take(100) {
                self.hits.remove(&k);
            }
        }
        if fresh {
            self.save();
        }
        fresh
    }
}
