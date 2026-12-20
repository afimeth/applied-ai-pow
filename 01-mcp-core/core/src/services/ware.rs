//! n4ware free reads (owner decision 2026-12-18): `shot`, `thumb`, `tree` and
//! `windows` count as reads on every host, ChatGPT included. n4ware itself
//! still wants an operation_id for anything but info/stat, so core supplies a
//! generated `ro-ware-<action>-…` id when the caller sent none. The gateway
//! keeps its receipt as for any ware call. Camera shots are not screens and
//! stay gated; input/tap/launch/type etc. are unchanged (caller's id + lease).
//!
//! By owner choice this makes phone/tablet/desktop screens and the
//! notification text on them visible to every host that has the core.
use std::path::Path;

use serde_json::{json, Map, Value};

use super::act::{claim_op, mark_op_used, valid_operation_id};
use super::http::err;
use super::reduce::head_tail_bytes;
use super::ro_operation_id;

/// n4ware actions that need no operation_id.
pub const NO_OP_ACTIONS: [&str; 2] = ["info", "stat"];

/// Compact text budget for ware results (tree/windows); detail:"full" has all.
pub const WARE_TEXT_MAX: usize = 3000;

fn caller_op(args: &Map<String, Value>) -> Option<&str> {
    args.get("operation_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}

/// Caller-supplied operation_id rules, as for new4_act/new4_model: `ro-` is
/// reserved for ids core generates, and an id already used by a core on this
/// host is refused (the gateway would replay the old receipt, and a replayed
/// thumb/shot carries no image). Runs before `add_free_read_op`.
pub fn check_caller_op(args: &Map<String, Value>, state_dir: Option<&Path>) -> Result<(), Value> {
    let Some(op) = caller_op(args) else { return Ok(()) };
    if op.starts_with("ro-") {
        return Err(err("invalid_arguments", "operation_id must not start with ro- (reserved for ids core generates for reads)"));
    }
    let action = args.get("action").and_then(|a| a.as_str()).unwrap_or("");
    if NO_OP_ACTIONS.contains(&action) || !valid_operation_id(op) {
        // Shapes core does not track are left to the gateway's own check.
        return Ok(());
    }
    if super::act::op_seen(op) {
        return Err(err("duplicate_operation_id", "operation_id already used in this core process; read new4_operation_receipt or use a new id"));
    }
    claim_op(state_dir, op)?;
    mark_op_used(op);
    Ok(())
}

/// After `add_free_read_op`: an action that still has no operation_id is
/// refused here, in the same error shape as the other tools, instead of a
/// gateway round trip that returns n4ware's raw refusal.
pub fn missing_op(args: &Map<String, Value>) -> Option<Value> {
    let action = args.get("action").and_then(|a| a.as_str())?;
    if NO_OP_ACTIONS.contains(&action) || caller_op(args).is_some() {
        return None;
    }
    Some(err(
        "operation_id_required",
        format!("n4ware action {:?} needs a unique operation_id (8..100 chars); only info/stat are free, and shot/thumb/tree/windows on screen selectors get a core ro- id", action),
    ))
}

/// Compact a ware result object in place (`{ok,data,receipt_ref}`): drop
/// timing/policy noise, reduce artifact paths to the file name, shorten the
/// sha256, cap long text. Returns true when the result must be an error:
/// `windows` with no text at all is not a success (the display driver
/// prints nothing when its window backend fails).
pub fn compact_ware(obj: &mut Map<String, Value>) -> bool {
    let ok = obj.get("ok") == Some(&Value::Bool(true));
    let Some(Value::Object(d)) = obj.get_mut("data") else { return false };
    for k in ["started_at", "finished_at", "artifact_policy", "via_gateway", "artifact_node"] {
        d.remove(k);
    }
    if let Some(p) = d.remove("artifact_path") {
        if let Some(name) = p.as_str().and_then(|p| p.rsplit('/').next()) {
            d.insert("artifact".into(), json!(name));
        }
    }
    if d.remove("content_trust").is_some() {
        d.insert("untrusted".into(), json!(true));
    }
    if let Some(h) = d.get("sha256").and_then(|h| h.as_str()).map(|h| h.chars().take(12).collect::<String>()) {
        d.insert("sha256".into(), json!(h));
    }
    if let Some(ms) = d.get("mesh_ms").and_then(|m| m.as_f64()) {
        d.insert("mesh_ms".into(), json!(ms.round() as i64));
    }
    let action = d.get("action").and_then(|a| a.as_str()).unwrap_or("").to_string();
    let text_len = d.get("text").and_then(|t| t.as_str()).map(|t| t.len());
    if action == "windows" && text_len == Some(0) && ok {
        let cap = d.get("cap").cloned().unwrap_or(Value::Null);
        obj.remove("data");
        obj.insert("ok".into(), json!(false));
        obj.insert(
            "error".into(),
            json!({"class": "no_data", "cap": cap, "detail": "windows returned nothing: the display driver's window backend (kdotool) found no window or failed on that node; action tree lists the windows via AT-SPI"}),
        );
        return true;
    }
    if let Some(n) = text_len.filter(|n| *n > WARE_TEXT_MAX) {
        let t = d.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
        let cut = head_tail_bytes(&t, WARE_TEXT_MAX);
        d.insert("truncated".into(), json!({"text": {"total": n, "kept": cut.len()}, "full": "detail:\"full\""}));
        d.insert("text".into(), json!(cut));
    }
    false
}

pub const FREE_READS: [&str; 4] = ["shot", "thumb", "tree", "windows"];

/// Selector kinds whose free reads are screens. n4ware matches an empty kind
/// or `*` against EVERY kind (camera included) and a name against any
/// attribute substring, so only an explicit kind from this list gets the
/// core id; `phone` covers `phone.*` in n4ware's prefix match.
pub const SCREEN_KINDS: [&str; 6] = ["display", "phone", "phone.ios", "phone.android", "android", "dom"];

/// Selector kind, parsed as n4ware's parse_sel does: node after the LAST `@`,
/// kind before the first `:` of the rest. `kind[:name][@node]` -> `kind`.
pub fn sel_kind(sel: &str) -> &str {
    let left = sel.rsplit_once('@').map(|(l, _)| l).unwrap_or(sel);
    left.split_once(':').map(|(k, _)| k).unwrap_or(left)
}

/// For a free read of a screen kind without an operation_id, insert a
/// generated `ro-` id and return it. Anything else (camera, empty kind, `*`,
/// unknown kinds, other actions) is left untouched (None) and stays gated.
pub fn add_free_read_op(args: &mut Map<String, Value>) -> Option<String> {
    let action = args.get("action").and_then(|a| a.as_str())?.to_string();
    if !FREE_READS.contains(&action.as_str()) {
        return None;
    }
    let sel = args.get("sel").and_then(|s| s.as_str()).unwrap_or("");
    if !SCREEN_KINDS.contains(&sel_kind(sel)) {
        return None;
    }
    match args.get("operation_id") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.is_empty() => {}
        Some(_) => return None,
    }
    let op = ro_operation_id("new4_ware", &action);
    args.insert("operation_id".into(), json!(op));
    Some(op)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caller_ops_follow_act_rules() {
        let dir = std::env::temp_dir().join(format!("n4-ware-op-{}-{}", std::process::id(), crate::util::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let ro = m(json!({"sel": "display:eDP-1@gpu_node", "action": "windows", "operation_id": "ro-ware-windows-fake1"}));
        assert_eq!(check_caller_op(&ro, Some(&dir)).unwrap_err()["class"], json!("invalid_arguments"));
        let op = format!("ware-test-{}", crate::util::now_ms());
        let a = m(json!({"sel": "phone.android:x@gpu_node", "action": "thumb", "operation_id": op}));
        assert!(check_caller_op(&a, Some(&dir)).is_ok());
        assert_eq!(check_caller_op(&a, Some(&dir)).unwrap_err()["class"], json!("duplicate_operation_id"));
        // Another process (no in-process memory of it) is refused via the state dir.
        let op2 = format!("ware-test2-{}", crate::util::now_ms());
        std::fs::create_dir_all(dir.join(super::super::act::OPS_DIR)).unwrap();
        std::fs::write(dir.join(super::super::act::OPS_DIR).join(&op2), b"").unwrap();
        let b = m(json!({"sel": "display", "action": "shot", "operation_id": op2}));
        assert_eq!(check_caller_op(&b, Some(&dir)).unwrap_err()["class"], json!("duplicate_operation_id"));
        // info/stat and no-op calls are not tracked.
        assert!(check_caller_op(&m(json!({"sel": "display", "action": "info", "operation_id": "same-info-op-1"})), Some(&dir)).is_ok());
        assert!(check_caller_op(&m(json!({"sel": "display", "action": "info", "operation_id": "same-info-op-1"})), Some(&dir)).is_ok());
        assert!(check_caller_op(&m(json!({"sel": "display", "action": "shot"})), Some(&dir)).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_op_is_refused_locally_in_service_shape() {
        let e = missing_op(&m(json!({"sel": "camera:video0@workstation", "action": "shot"}))).unwrap();
        assert_eq!(e["class"], json!("operation_id_required"));
        assert!(missing_op(&m(json!({"sel": "camera:video0@workstation", "action": "info"}))).is_none());
        assert!(missing_op(&m(json!({"sel": "camera:video0@workstation", "action": "shot", "operation_id": "my-op-123"}))).is_none());
        let mut free = m(json!({"sel": "display@gpu_node", "action": "thumb"}));
        add_free_read_op(&mut free);
        assert!(missing_op(&free).is_none());
    }

    #[test]
    fn compact_ware_drops_noise_and_flags_empty_windows() {
        let mut thumb = m(json!({"ok": true, "data": {"action": "thumb", "artifact_node": "workstation", "artifact_path": "/run/user/1000/new4-captures/ware-d97b.jpg",
            "artifact_policy": "volatile cache on the gateway node; about 10 minutes", "bytes": 27084, "cap": "gpu_node/phone.android/x", "content_trust": "untrusted_data",
            "finished_at": "2026-12-18T21:32:52.288Z", "mesh_ms": 827.62, "mime_type": "image/jpeg", "node": "gpu_node",
            "sha256": "ec2b1620eda8b516bf6bd0db294c42d875208050013d936d6fb6232e56b98615", "started_at": "x", "via_gateway": "workstation"}, "receipt_ref": {"seq": 1}}));
        assert!(!compact_ware(&mut thumb));
        let s = Value::Object(thumb.clone()).to_string();
        assert!(!s.contains("/run/user") && !s.contains("artifact_policy") && !s.contains("started_at"), "{}", s);
        assert_eq!(thumb["data"]["artifact"], json!("ware-d97b.jpg"));
        assert_eq!(thumb["data"]["sha256"], json!("ec2b1620eda8"));
        assert_eq!(thumb["data"]["untrusted"], json!(true));
        let mut win = m(json!({"ok": true, "data": {"action": "windows", "cap": "gpu_node/display/eDP-1", "chars": 0, "text": ""}, "receipt_ref": {"seq": 2}}));
        assert!(compact_ware(&mut win));
        assert_eq!(win["ok"], json!(false));
        assert_eq!(win["error"]["class"], json!("no_data"));
        assert_eq!(win["receipt_ref"], json!({"seq": 2}));
        let mut tree = m(json!({"ok": true, "data": {"action": "tree", "chars": 9000, "text": "application \"x\"\n".repeat(600)}}));
        assert!(!compact_ware(&mut tree));
        assert!(tree["data"]["text"].as_str().unwrap().len() <= WARE_TEXT_MAX);
        assert_eq!(tree["data"]["truncated"]["text"]["total"], json!(9600));
    }

    fn m(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn free_reads_get_a_generated_ro_id() {
        for (sel, action) in [("display@workstation", "shot"), ("phone.ios", "tree"), ("phone.android:android_phone@gpu_node", "shot"), ("display", "windows"), ("android", "thumb"), ("dom", "shot")] {
            let mut a = m(json!({"sel": sel, "action": action}));
            let op = add_free_read_op(&mut a).unwrap_or_else(|| panic!("{} {}", sel, action));
            assert!(op.starts_with(&format!("ro-ware-{}-", action)), "{}", op);
            assert!(op.len() <= 100 && op.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
            assert_eq!(a["operation_id"], json!(op));
        }
        // Two calls never share an id.
        let mut a = m(json!({"sel": "display", "action": "shot"}));
        let mut b = a.clone();
        assert_ne!(add_free_read_op(&mut a), add_free_read_op(&mut b));
    }

    #[test]
    fn gated_actions_and_caller_ids_are_untouched() {
        for args in [
            json!({"sel": "phone.ios", "action": "tap", "args": ["1", "2"]}),
            json!({"sel": "vhid@workstation", "action": "type", "args": ["x"]}),
            json!({"sel": "phone.android", "action": "launch"}),
            json!({"sel": "camera@workstation", "action": "shot"}),
            json!({"sel": "camera:front", "action": "shot"}),
            json!({"sel": "display", "action": "info"}),
            json!({"sel": "display", "action": "shot", "operation_id": "my-own-op-1"}),
        ] {
            let mut a = m(args.clone());
            assert_eq!(add_free_read_op(&mut a), None, "{}", args);
            assert_eq!(Value::Object(a), args);
        }
        assert_eq!(sel_kind("phone.ios:se2@server_node"), "phone.ios");
    }

    #[test]
    fn camera_cannot_be_reached_without_an_explicit_screen_kind() {
        // n4ware: empty kind / `*` match every kind; a name matches attribute substrings.
        for sel in [":video0@workstation", "*:video0@workstation", ":integrated", ":Integrated C@workstation", "*", "", "@workstation", "video0", "cam:front", "Display", "displayx", "camera.usb", "display.x"] {
            let mut a = m(json!({"sel": sel, "action": "shot"}));
            assert_eq!(add_free_read_op(&mut a), None, "sel {:?} must stay gated", sel);
            assert!(a.get("operation_id").is_none());
        }
        assert_eq!(sel_kind(":video0@workstation"), "");
        assert_eq!(sel_kind("*:video0@workstation"), "*");
        assert_eq!(sel_kind("display@a:b"), "display");
        let mut a = m(json!({"sel": "phone@gpu_node", "action": "thumb"}));
        assert!(add_free_read_op(&mut a).is_some());
    }
}
