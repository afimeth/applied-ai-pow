//! On-disk peer-health cache (state/peer-health.json).
//!
//! Every up/down change of a peer is merged into the file with an atomic
//! write (unique temp file + rename). A fresh core process reads it so that a
//! peer known to be down starts as down-from-cache (fast fail, `from_cache`)
//! and is re-probed in the background instead of blocking the first call on
//! an ssh ConnectTimeout. Cached state is never presented as live.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde_json::{json, Map, Value};

use crate::util::{iso_from_ms, log, now_ms};

/// Cached down observations older than this are ignored at start-up.
pub const DEFAULT_TRUST_MS: u64 = 6 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheInfo {
    /// Epoch ms when the peer first went down (as recorded by the writer).
    pub since_ms: u64,
    /// Epoch ms of the last time a process observed it down.
    pub observed_at_ms: u64,
}

impl CacheInfo {
    pub fn observed_age_ms(&self) -> u64 {
        now_ms().saturating_sub(self.observed_at_ms)
    }
}

#[derive(Clone, Debug)]
pub struct HealthEntry {
    pub state: String,
    pub since_ms: u64,
    pub observed_at_ms: u64,
    pub error: String,
}

pub struct HealthStore {
    path: Mutex<Option<PathBuf>>,
    /// Last state written per node by this process: (state, error).
    last: Mutex<BTreeMap<String, (String, String)>>,
    seq: AtomicU64,
}

impl HealthStore {
    pub fn disabled() -> HealthStore {
        HealthStore {
            path: Mutex::new(None),
            last: Mutex::new(BTreeMap::new()),
            seq: AtomicU64::new(0),
        }
    }

    /// Enable writes to `path` and return the entries currently in the file.
    pub fn enable(&self, path: &Path) -> BTreeMap<String, HealthEntry> {
        let entries = read_file(path);
        {
            let mut last = self.last.lock().unwrap();
            for (node, e) in &entries {
                last.insert(node.clone(), (e.state.clone(), e.error.clone()));
            }
        }
        *self.path.lock().unwrap() = Some(path.to_path_buf());
        entries
    }

    pub fn is_enabled(&self) -> bool {
        self.path.lock().unwrap().is_some()
    }

    pub fn record_up(&self, node: &str) {
        if !self.is_enabled() {
            return;
        }
        {
            let mut last = self.last.lock().unwrap();
            if last.get(node).map(|(s, _)| s == "up").unwrap_or(false) {
                return; // no state change
            }
            last.insert(node.to_string(), ("up".into(), String::new()));
        }
        let now = now_ms();
        self.write_entry(node, json!({
            "state": "up",
            "since": iso_from_ms(now),
            "since_ms": now,
            "observed_at": iso_from_ms(now),
            "observed_at_ms": now
        }));
    }

    /// Down observations are written every time (each refreshes observed_at);
    /// the breaker backoff (>= 5 s) bounds how often that happens.
    pub fn record_down(&self, node: &str, since_ms: u64, error: &str) {
        if !self.is_enabled() {
            return;
        }
        self.last
            .lock()
            .unwrap()
            .insert(node.to_string(), ("down".into(), error.to_string()));
        let now = now_ms();
        self.write_entry(node, json!({
            "state": "down",
            "since": iso_from_ms(since_ms),
            "since_ms": since_ms,
            "observed_at": iso_from_ms(now),
            "observed_at_ms": now,
            "error": error
        }));
    }

    fn write_entry(&self, node: &str, mut entry: Value) {
        // The path lock is held for the whole read-merge-write so concurrent
        // writers in this process never lose each other's entries.
        let guard = self.path.lock().unwrap();
        let path = match guard.as_ref() {
            Some(p) => p.clone(),
            None => return,
        };
        if let Some(o) = entry.as_object_mut() {
            o.insert(
                "writer".into(),
                Value::String(format!("n4-mcp-core {} pid {}", crate::VERSION, std::process::id())),
            );
        }
        // Read-merge-write keeps other nodes' entries (possibly from another
        // core process). Last writer wins per file; each write is atomic.
        let mut root = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .filter(|v| v.is_object())
            .unwrap_or_else(|| json!({}));
        let obj = root.as_object_mut().unwrap();
        obj.insert("version".into(), json!(1));
        obj.insert("updated_at".into(), Value::String(iso_from_ms(now_ms())));
        let nodes = obj
            .entry("nodes")
            .or_insert_with(|| Value::Object(Map::new()));
        if !nodes.is_object() {
            *nodes = Value::Object(Map::new());
        }
        nodes
            .as_object_mut()
            .unwrap()
            .insert(node.to_string(), entry);
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), seq));
        let text = match serde_json::to_string_pretty(&root) {
            Ok(t) => t,
            Err(_) => return,
        };
        let res = fs::write(&tmp, text.as_bytes()).and_then(|_| fs::rename(&tmp, &path));
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            log("peer_health_write_failed", json!({"error": e.to_string()}));
        }
        drop(guard);
    }
}

pub fn read_file(path: &Path) -> BTreeMap<String, HealthEntry> {
    let mut out = BTreeMap::new();
    let v: Value = match fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
    {
        Some(v) => v,
        None => return out,
    };
    if let Some(nodes) = v.get("nodes").and_then(|n| n.as_object()) {
        for (node, e) in nodes {
            let state = match e.get("state").and_then(|s| s.as_str()) {
                Some(s) if s == "up" || s == "down" => s.to_string(),
                _ => continue,
            };
            let observed = match e.get("observed_at_ms").and_then(|x| x.as_u64()) {
                Some(x) => x,
                None => continue,
            };
            out.insert(
                node.clone(),
                HealthEntry {
                    state,
                    since_ms: e.get("since_ms").and_then(|x| x.as_u64()).unwrap_or(observed),
                    observed_at_ms: observed,
                    error: e
                        .get("error")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                },
            );
        }
    }
    out
}
