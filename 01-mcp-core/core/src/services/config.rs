//! `state/services.json`: endpoints are data, templates are code.
//!
//! The file may change hosts, ports, timeouts and the modeld node list. It
//! cannot add or edit command templates (those are compiled into the binary),
//! so a typo or tampering here can never become shell. Unknown keys are
//! ignored. A missing file means the built-in defaults below.
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::inference::parse_http_url;

pub const DEFAULT_TIMEOUT_MS: u64 = 1_500;
pub const DEFAULT_DOWN_CACHE_MS: u64 = 10_000;
pub const DEFAULT_INFER_TIMEOUT_MS: u64 = 60_000;
/// Compute deadline bounds (ms).
pub const INFER_TIMEOUT_RANGE: (u64, u64) = (1_000, 180_000);

/// Native HTTP endpoints the core may GET (rag neighbors/history: read-only POST).
pub const ENDPOINTS: [&str; 9] = [
    "econd",
    "rustctl",
    "mesh",
    "prometheus",
    "alertmanager",
    "rag",
    "archive",
    "intent",
    "station",
];

#[derive(Clone, Debug, PartialEq)]
pub struct HttpEndpoint {
    pub host: String,
    pub port: u16,
    pub timeout_ms: u64,
}

impl HttpEndpoint {
    pub fn key(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

#[derive(Clone, Debug)]
pub struct ServicesConfig {
    /// node -> host (tailnet IPs by default, so the same file works on workstation and mini_node).
    pub hosts: BTreeMap<String, String>,
    pub timeout_ms: u64,
    /// Per-node HTTP timeout (console_node is slow: 4 s).
    pub node_timeout_ms: BTreeMap<String, u64>,
    pub modeld_port: u16,
    pub modeld_nodes: Vec<String>,
    pub endpoints: BTreeMap<String, HttpEndpoint>,
    pub down_cache_ms: u64,
    /// Model compute (new4_model chat/embed/rerank) deadline, direct HTTP.
    pub infer_timeout_ms: u64,
    /// Per-node compute deadline (console_node is slow: 120 s).
    pub infer_node_timeout_ms: BTreeMap<String, u64>,
}

#[derive(Clone, Debug)]
pub struct ServicesState {
    pub cfg: ServicesConfig,
    /// "file" or "defaults".
    pub source: String,
    pub error: Option<String>,
    pub path: String,
}

impl ServicesState {
    /// Load the file; any error falls back to defaults and is reported (never fatal).
    pub fn load(path: &Path) -> ServicesState {
        let p = path.to_string_lossy().to_string();
        match fs::read_to_string(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ServicesState {
                cfg: ServicesConfig::defaults(),
                source: "defaults".into(),
                error: None,
                path: p,
            },
            Err(e) => ServicesState {
                cfg: ServicesConfig::defaults(),
                source: "defaults".into(),
                error: Some(format!("services_config_read_failed: {}", e)),
                path: p,
            },
            Ok(text) => match serde_json::from_str::<Value>(&text)
                .map_err(|e| format!("services_config_json_invalid: {}", e))
                .and_then(|v| ServicesConfig::from_value(&v, &hostname()))
            {
                Ok(cfg) => ServicesState { cfg, source: "file".into(), error: None, path: p },
                Err(e) => ServicesState {
                    cfg: ServicesConfig::defaults(),
                    source: "defaults".into(),
                    error: Some(e),
                    path: p,
                },
            },
        }
    }
}

fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn default_value() -> Value {
    serde_json::json!({
        "hosts": {"workstation": "100.64.0.10", "mini_node": "100.64.0.11", "gpu_node": "100.64.0.12",
                  "server_node": "100.64.0.13", "console_node": "100.64.0.14", "laptop_node": "100.64.0.15"},
        "timeout_ms": DEFAULT_TIMEOUT_MS,
        "node_timeout_ms": {"console_node": 4000},
        "modeld": {"port": 8795, "nodes": ["workstation", "mini_node", "gpu_node", "server_node", "console_node"]},
        "endpoints": {
            "econd": {"url": "http://100.64.0.11:8797", "timeout_ms": 3000},
            "rustctl": "http://100.64.0.10:8799",
            "mesh": "http://100.64.0.10:8467",
            "prometheus": {"url": "http://100.64.0.13:9090", "timeout_ms": 6000},
            "alertmanager": "http://100.64.0.13:9093",
            "rag": {"url": "http://100.64.0.12:8811", "timeout_ms": 3000},
            "archive": "http://100.64.0.13:8796",
            "intent": "http://100.64.0.13:8790",
            "station": "http://100.64.0.13:8798"
        },
        "down_cache_ms": DEFAULT_DOWN_CACHE_MS,
        "infer": {"timeout_ms": DEFAULT_INFER_TIMEOUT_MS, "node_timeout_ms": {"console_node": 120_000}}
    })
}

impl ServicesConfig {
    pub fn defaults() -> ServicesConfig {
        ServicesConfig::from_value(&default_value(), "").expect("built-in services defaults")
    }

    /// Parse; missing sections take the built-in defaults. `this_host` selects
    /// a `host_overrides` entry ({hostname: {node: host}}).
    pub fn from_value(v: &Value, this_host: &str) -> Result<ServicesConfig, String> {
        let d = default_value();
        let sect = |k: &str| v.get(k).filter(|x| !x.is_null()).unwrap_or(&d[k]).clone();
        let mut hosts = BTreeMap::new();
        for (node, h) in sect("hosts").as_object().ok_or("services_config_hosts_invalid")? {
            if !crate::route::NODES.contains(&node.as_str()) {
                return Err(format!("services_config_unknown_node:{}", node));
            }
            let h = h.as_str().filter(|s| valid_host(s)).ok_or_else(|| format!("services_config_host_invalid:{}", node))?;
            hosts.insert(node.clone(), h.to_string());
        }
        let timeout_ms = sect("timeout_ms").as_u64().unwrap_or(DEFAULT_TIMEOUT_MS).clamp(100, 20_000);
        let mut node_timeout_ms = BTreeMap::new();
        if let Some(m) = sect("node_timeout_ms").as_object() {
            for (node, t) in m {
                let t = t.as_u64().ok_or_else(|| format!("services_config_timeout_invalid:{}", node))?;
                node_timeout_ms.insert(node.clone(), t.clamp(100, 20_000));
            }
        }
        let modeld = sect("modeld");
        let modeld_port = modeld
            .get("port")
            .and_then(|p| p.as_u64())
            .filter(|p| (1..=65535).contains(p))
            .unwrap_or(8795) as u16;
        let modeld_nodes: Vec<String> = match modeld.get("nodes").and_then(|n| n.as_array()) {
            Some(a) => a.iter().filter_map(|x| x.as_str()).map(|s| s.to_string()).collect(),
            None => d["modeld"]["nodes"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect(),
        };
        for n in &modeld_nodes {
            if !hosts.contains_key(n) {
                return Err(format!("services_config_modeld_node_without_host:{}", n));
            }
        }
        // host_overrides for this host: replace a node's host everywhere it appears.
        let mut replace: BTreeMap<String, String> = BTreeMap::new();
        if let Some(over) = v.get("host_overrides").and_then(|o| o.get(this_host)).and_then(|o| o.as_object()) {
            for (node, h) in over {
                let h = h.as_str().filter(|s| valid_host(s)).ok_or_else(|| format!("services_config_override_invalid:{}", node))?;
                if let Some(old) = hosts.insert(node.clone(), h.to_string()) {
                    replace.insert(old, h.to_string());
                }
            }
        }
        let user_eps = v.get("endpoints").and_then(|e| e.as_object()).cloned().unwrap_or_default();
        let mut endpoints = BTreeMap::new();
        for name in ENDPOINTS {
            let raw = user_eps.get(name).cloned().unwrap_or_else(|| d["endpoints"][name].clone());
            let (url, t) = match &raw {
                Value::String(u) => (u.clone(), None),
                Value::Object(o) => (
                    o.get("url").and_then(|u| u.as_str()).ok_or_else(|| format!("services_config_endpoint_invalid:{}", name))?.to_string(),
                    o.get("timeout_ms").and_then(|t| t.as_u64()),
                ),
                _ => return Err(format!("services_config_endpoint_invalid:{}", name)),
            };
            let (mut host, port, _path) = parse_http_url(&url).map_err(|e| format!("services_config_endpoint_invalid:{}: {}", name, e))?;
            if let Some(h) = replace.get(&host) {
                host = h.clone();
            }
            let node_t = hosts
                .iter()
                .find(|(_, h)| **h == host)
                .and_then(|(n, _)| node_timeout_ms.get(n).copied());
            let timeout_ms = t.or(node_t).unwrap_or(timeout_ms).clamp(100, 20_000);
            endpoints.insert(name.to_string(), HttpEndpoint { host, port, timeout_ms });
        }
        let down_cache_ms = sect("down_cache_ms").as_u64().unwrap_or(DEFAULT_DOWN_CACHE_MS).min(300_000);
        let infer = sect("infer");
        let (lo, hi) = INFER_TIMEOUT_RANGE;
        let infer_timeout_ms = infer.get("timeout_ms").and_then(|t| t.as_u64()).unwrap_or(DEFAULT_INFER_TIMEOUT_MS).clamp(lo, hi);
        let mut infer_node_timeout_ms = BTreeMap::new();
        let nt = infer.get("node_timeout_ms").cloned().unwrap_or_else(|| d["infer"]["node_timeout_ms"].clone());
        if let Some(m) = nt.as_object() {
            for (node, t) in m {
                let t = t.as_u64().ok_or_else(|| format!("services_config_infer_timeout_invalid:{}", node))?;
                infer_node_timeout_ms.insert(node.clone(), t.clamp(lo, hi));
            }
        }
        Ok(ServicesConfig {
            hosts,
            timeout_ms,
            node_timeout_ms,
            modeld_port,
            modeld_nodes,
            endpoints,
            down_cache_ms,
            infer_timeout_ms,
            infer_node_timeout_ms,
        })
    }

    pub fn endpoint(&self, name: &str) -> Option<&HttpEndpoint> {
        self.endpoints.get(name)
    }

    /// Compute deadline for a node (ms).
    pub fn infer_timeout(&self, node: &str) -> u64 {
        self.infer_node_timeout_ms.get(node).copied().unwrap_or(self.infer_timeout_ms)
    }

    /// A service port on a node's host (idle preconditions: econd on the
    /// restart target). Read timeout of that node.
    pub fn on_node(&self, node: &str, port: u16) -> Option<HttpEndpoint> {
        let host = self.hosts.get(node)?.clone();
        let timeout_ms = self.node_timeout_ms.get(node).copied().unwrap_or(self.timeout_ms);
        Some(HttpEndpoint { host, port, timeout_ms })
    }

    /// n4-modeld on a node.
    pub fn modeld(&self, node: &str) -> Option<HttpEndpoint> {
        if !self.modeld_nodes.iter().any(|n| n == node) {
            return None;
        }
        let host = self.hosts.get(node)?.clone();
        let timeout_ms = self.node_timeout_ms.get(node).copied().unwrap_or(self.timeout_ms);
        Some(HttpEndpoint { host, port: self.modeld_port, timeout_ms })
    }
}

/// Hostname or IP literal only: no scheme, path, port or userinfo.
fn valid_host(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && !s.starts_with('-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_have_every_endpoint_and_console_node_4s() {
        let c = ServicesConfig::defaults();
        for e in ENDPOINTS {
            assert!(c.endpoint(e).is_some(), "{}", e);
        }
        assert_eq!(c.modeld("console_node").unwrap().timeout_ms, 4000);
        assert_eq!(c.modeld("workstation").unwrap().timeout_ms, 1500);
        assert!(c.modeld("laptop_node").is_none());
        assert_eq!(c.endpoint("prometheus").unwrap().timeout_ms, 6000);
        assert_eq!(c.infer_timeout("console_node"), 120_000);
        assert_eq!(c.infer_timeout("gpu_node"), 60_000);
        let small = ServicesConfig::from_value(&json!({"infer": {"timeout_ms": 5, "node_timeout_ms": {"mini_node": 999_999}}}), "").unwrap();
        assert_eq!(small.infer_timeout("gpu_node"), 1_000);
        assert_eq!(small.infer_timeout("mini_node"), 180_000);
    }

    #[test]
    fn overrides_and_partial_files() {
        let v = json!({"endpoints": {"station": "http://192.0.2.10:8798"},
                       "host_overrides": {"mini_node-box": {"server_node": "192.0.2.10"}}});
        let c = ServicesConfig::from_value(&v, "mini_node-box").unwrap();
        assert_eq!(c.hosts["server_node"], "192.0.2.10");
        assert_eq!(c.endpoint("alertmanager").unwrap().host, "192.0.2.10");
        assert_eq!(c.endpoint("econd").unwrap().host, "100.64.0.11");
        let other = ServicesConfig::from_value(&v, "workstation").unwrap();
        assert_eq!(other.endpoint("alertmanager").unwrap().host, "100.64.0.13");
    }

    #[test]
    fn rejects_bad_hosts_and_urls() {
        assert!(ServicesConfig::from_value(&json!({"hosts": {"workstation": "a;b"}}), "").is_err());
        assert!(ServicesConfig::from_value(&json!({"hosts": {"evil": "1.2.3.4"}}), "").is_err());
        assert!(ServicesConfig::from_value(&json!({"endpoints": {"rag": "https://x:1"}}), "").is_err());
        // Unknown keys (e.g. an attempted template) are ignored, never executed.
        let c = ServicesConfig::from_value(&json!({"templates": {"x": "rm -rf ~"}}), "").unwrap();
        assert_eq!(c.endpoints.len(), ENDPOINTS.len());
    }
}
