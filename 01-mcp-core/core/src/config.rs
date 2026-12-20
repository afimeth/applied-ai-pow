use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::route::{NODES};

#[derive(Clone, Debug)]
pub struct PeerSpec {
    pub bin: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub hub: String,
    pub default_node: String,
    pub peers: BTreeMap<String, PeerSpec>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("config_read_failed: {}", e))?;
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("config_json_invalid: {}", e))?;
        Config::from_value(&v)
    }

    pub fn from_value(v: &Value) -> Result<Config, String> {
        let hub = v
            .get("hub")
            .and_then(|x| x.as_str())
            .ok_or_else(|| "config_hub_invalid".to_string())?;
        if !NODES.contains(&hub) {
            return Err("config_hub_invalid".into());
        }
        let default_node = v
            .get("default_node")
            .and_then(|x| x.as_str())
            .ok_or_else(|| "config_default_node_invalid".to_string())?;
        if !NODES.contains(&default_node) {
            return Err("config_default_node_invalid".into());
        }
        let mut peers = BTreeMap::new();
        if let Some(Value::Object(map)) = v.get("peers") {
            for (node, spec) in map {
                if !NODES.contains(&node.as_str()) {
                    return Err(format!("config_peer_invalid:{}", node));
                }
                let arr = match spec.as_array() {
                    Some(a) if a.len() >= 2 => a,
                    _ => return Err(format!("config_peer_invalid:{}", node)),
                };
                let bin = match arr[0].as_str() {
                    Some(s) if !s.is_empty() => s.to_string(),
                    _ => return Err(format!("config_peer_invalid:{}", node)),
                };
                let arg_vals = match arr[1].as_array() {
                    Some(a) => a,
                    None => return Err(format!("config_peer_invalid:{}", node)),
                };
                let mut args = Vec::new();
                for a in arg_vals {
                    let s = a
                        .as_str()
                        .ok_or_else(|| format!("config_peer_invalid:{}", node))?;
                    args.push(s.to_string());
                }
                let mut env = BTreeMap::new();
                if let Some(Value::Object(em)) = arr.get(2) {
                    for (k, val) in em {
                        if let Some(s) = val.as_str() {
                            env.insert(k.clone(), s.to_string());
                        }
                    }
                }
                peers.insert(node.clone(), PeerSpec { bin, args, env });
            }
        } else if v.get("peers").is_some() {
            return Err("config_peer_invalid".into());
        }
        Ok(Config {
            hub: hub.to_string(),
            default_node: default_node.to_string(),
            peers,
        })
    }

    pub fn transport_for(&self, node: &str) -> &'static str {
        match self.peers.get(node) {
            Some(spec) if spec.bin.contains("ssh") => "ssh",
            _ => "local",
        }
    }
}
