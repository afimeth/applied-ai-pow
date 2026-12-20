use std::collections::BTreeMap;

use serde_json::Value;

use crate::config::PeerSpec;

pub const NODES: [&str; 7] = [
    "workstation",
    "console_node",
    "mini_node",
    "server_node",
    "gpu_node",
    "laptop_node",
    "mac",
];
// "LINUX_NODES" = nodes running the full Realmdoor gateway tool set; since 2026-12-19 that includes the macOS node "mac".
pub const LINUX_NODES: [&str; 6] = [
    "workstation",
    "console_node",
    "server_node",
    "gpu_node",
    "laptop_node",
    "mac",
];
pub const URI_HINT: &str = "new4://owner/<node_id>/file/<root>/<path> (root \"work\" = the node's shared work folder) or new4://owner/<node_id>/screen/desktop";

pub const MINI_NODE_NEW4: [&str; 4] = ["new4_node", "new4_receipts", "new4_pointer", "new4_resolve"];
pub const OPTIONAL_NODE_TOOLS: [&str; 2] = ["new4_node", "new4_receipts"];

pub struct RouteCtx<'a> {
    pub peers: &'a BTreeMap<String, PeerSpec>,
    pub default_node: &'a str,
    pub mini_node_linux: bool,
}

pub fn is_linux_gateway(tools: &Value) -> bool {
    tools
        .as_array()
        .map(|arr| {
            arr.iter()
                .any(|t| t.get("name").and_then(|n| n.as_str()) == Some("new4_shell_exec"))
        })
        .unwrap_or(false)
}

fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn contains(list: &[&str], s: &str) -> bool {
    list.iter().any(|x| *x == s)
}

/// Parse new4://owner/<node>/file/<root>/<path> or /screen/desktop.
/// Mirrors /^new4:\/\/owner\/([a-z0-9-]+)\/(?:screen\/desktop|file\/[^/?#]+\/.+)$/.
fn match_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("new4://owner/")?;
    let node_end = rest
        .bytes()
        .position(|b| !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'))
        .unwrap_or(rest.len());
    if node_end == 0 {
        return None;
    }
    let node = &rest[..node_end];
    let tail = rest[node_end..].strip_prefix('/')?;
    if tail == "screen/desktop" {
        return Some(node.to_string());
    }
    let file_tail = tail.strip_prefix("file/")?;
    let (root, path) = file_tail.split_once('/')?;
    if root.is_empty() || path.is_empty() {
        return None;
    }
    if root.bytes().any(|b| matches!(b, b'/' | b'?' | b'#')) {
        return None;
    }
    // JS `.` does not match a line terminator (\n, \r, U+2028, U+2029).
    if path.chars().any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')) {
        return None;
    }
    Some(node.to_string())
}

/// JS RegExp `\s`: WhiteSpace + LineTerminator. Differs from Rust's
/// `char::is_whitespace` (JS includes U+FEFF, excludes U+0085 NEL).
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// REF_RE = /^\s*new4:\/\/owner\/([a-z0-9-]+)(?:[/?#]|$)/i
fn match_ref(reference: &str) -> Option<String> {
    let trimmed = reference.trim_start_matches(is_js_space);
    let lower = trimmed.to_ascii_lowercase();
    let prefix = "new4://owner/";
    if !lower.starts_with(prefix) {
        return None;
    }
    let rest = &trimmed[prefix.len()..];
    let mut node = String::new();
    for c in rest.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            node.push(c.to_ascii_lowercase());
        } else {
            if node.is_empty() {
                return None;
            }
            if matches!(c, '/' | '?' | '#') {
                return Some(node);
            }
            return None;
        }
    }
    if node.is_empty() {
        None
    } else {
        Some(node)
    }
}

/// Port of fabric-router.mjs `route()`.
/// Returns the node and the arguments to forward, or the exact router error string.
pub fn route(name: &str, args: &Value, ctx: &RouteCtx<'_>) -> Result<(String, Value), String> {
    if !valid_tool_name(name) {
        return Err("invalid_tool_name".into());
    }
    let obj = match args.as_object() {
        Some(o) => o,
        None => return Err("invalid_arguments".into()),
    };
    let mut forward = Value::Object(obj.clone());
    let mut node = String::new();

    if name.starts_with("mini_node_") {
        if let Some(v) = obj.get("node_id") {
            if v.as_str() != Some("mini_node") {
                return Err("tool_not_on_node".into());
            }
        }
        node = "mini_node".into();
    } else if contains(&OPTIONAL_NODE_TOOLS, name) {
        let node_id = obj.get("node_id").cloned();
        if let Some(Value::Object(mut rest)) = Some(forward.clone()) {
            rest.remove("node_id");
            forward = Value::Object(rest);
        }
        match node_id {
            None | Some(Value::Null) => node = ctx.default_node.to_string(),
            Some(Value::String(s)) => node = s,
            Some(_) => node = "\u{0}invalid".into(),
        }
    } else if let Some(Value::String(nid)) = obj.get("node_id") {
        node = nid.clone();
        if let Some(Value::String(uri)) = obj.get("uri") {
            match match_uri(uri) {
                None => {
                    return Err(format!("invalid_target_uri: expected {}", URI_HINT));
                }
                Some(m) => {
                    if m != node {
                        return Err(format!(
                            "uri_node_mismatch: node_id {} but uri names {}",
                            node, m
                        ));
                    }
                }
            }
        }
    } else if let Some(Value::String(uri)) = obj.get("uri") {
        match match_uri(uri) {
            Some(n) => node = n,
            None => return Err("invalid_target_uri".into()),
        }
    } else if name == "new4_resolve" {
        if let Some(Value::String(reference)) = obj.get("reference") {
            if let Some(n) = match_ref(reference) {
                node = n;
            }
        }
        if node.is_empty() {
            node = default_node_with_fallback(name, ctx);
        }
    } else {
        node = default_node_with_fallback(name, ctx);
    }

    if !contains(&NODES, &node) {
        return Err("unknown_node".into());
    }
    if !ctx.peers.contains_key(&node) {
        return Err("unroutable_node".into());
    }
    if node == "mini_node"
        && !ctx.mini_node_linux
        && !name.starts_with("mini_node_")
        && !contains(&MINI_NODE_NEW4, name)
    {
        return Err("tool_not_on_node".into());
    }
    if node != "mini_node" && name.starts_with("mini_node_") {
        return Err("tool_not_on_node".into());
    }
    Ok((node, forward))
}

fn default_node_with_fallback(name: &str, ctx: &RouteCtx<'_>) -> String {
    let mut node = ctx.default_node.to_string();
    if node == "mini_node" && !ctx.mini_node_linux && !contains(&MINI_NODE_NEW4, name) {
        if let Some(n) = LINUX_NODES.iter().find(|n| ctx.peers.contains_key(**n)) {
            node = (*n).to_string();
        }
    }
    node
}
