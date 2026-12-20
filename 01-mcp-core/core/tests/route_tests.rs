//! Port of ~/.local/share/new4/fabric/tests/route.test.mjs (routing + catalog cases).

use std::collections::BTreeMap;
use std::process::Command;

use serde_json::{json, Value};

use n4_mcp_core::catalog::build_catalog;
use n4_mcp_core::config::PeerSpec;
use n4_mcp_core::route::{is_linux_gateway, route, RouteCtx};

fn peer_map(nodes: &[&str]) -> BTreeMap<String, PeerSpec> {
    let mut m = BTreeMap::new();
    for n in nodes {
        m.insert(
            (*n).to_string(),
            PeerSpec {
                bin: "true".into(),
                args: vec![],
                env: BTreeMap::new(),
            },
        );
    }
    m
}

fn ctx<'a>(peers: &'a BTreeMap<String, PeerSpec>, default_node: &'a str) -> RouteCtx<'a> {
    RouteCtx {
        peers,
        default_node,
        mini_node_linux: false,
    }
}

fn node_of(name: &str, args: Value, c: &RouteCtx<'_>) -> String {
    route(name, &args, c).expect("route ok").0
}

fn err_of(name: &str, args: Value, c: &RouteCtx<'_>) -> String {
    route(name, &args, c).err().expect("route error")
}

fn peer_fixture() -> BTreeMap<String, PeerSpec> {
    peer_map(&["workstation", "console_node", "mini_node"])
}

#[test]
fn mini_node_tool_goes_to_mini_node_unchanged() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert_eq!(
        route("mini_node_health", &json!({}), &c),
        Ok(("mini_node".to_string(), json!({})))
    );
}

#[test]
fn node_id_routes_native_tools() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert_eq!(
        node_of(
            "new4_shell_exec",
            json!({"node_id":"console_node","command":"id","operation_id":"x"}),
            &c
        ),
        "console_node"
    );
}

#[test]
fn uri_routes_screen_tools() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert_eq!(
        node_of(
            "new4_capture",
            json!({"uri":"new4://owner/console_node/screen/desktop"}),
            &c
        ),
        "console_node"
    );
}

#[test]
fn mini_node_pointer_via_uri() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert_eq!(
        node_of(
            "new4_pointer",
            json!({"uri":"new4://owner/mini_node/screen/desktop"}),
            &c
        ),
        "mini_node"
    );
}

#[test]
fn file_uri_routes() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert_eq!(
        node_of(
            "new4_file_metadata",
            json!({"uri":"new4://owner/workstation/file/work/a.txt"}),
            &c
        ),
        "workstation"
    );
}

#[test]
fn optional_node_id_is_stripped() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert_eq!(
        route("new4_node", &json!({"node_id":"mini_node"}), &c),
        Ok(("mini_node".to_string(), json!({})))
    );
    // Other arguments stay.
    assert_eq!(
        route(
            "new4_receipts",
            &json!({"node_id":"console_node","limit":5}),
            &c
        ),
        Ok(("console_node".to_string(), json!({"limit":5})))
    );
}

#[test]
fn default_node_when_none_given() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert_eq!(node_of("new4_node", json!({}), &c), "workstation");
}

#[test]
fn resolve_by_reference() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert_eq!(
        node_of(
            "new4_resolve",
            json!({"reference":"new4://owner/mini_node/windows/shell"}),
            &c
        ),
        "mini_node"
    );
}

/// Regression: leading whitespace in a reference is trimmed with JS `\s`
/// semantics (U+FEFF is space, U+0085 NEL is not), exactly like REF_RE.
#[test]
fn resolve_reference_trims_js_whitespace_only() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert_eq!(node_of("new4_resolve", json!({"reference":"\u{0085}new4://owner/mini_node/x"}), &c), "workstation");
    assert_eq!(node_of("new4_resolve", json!({"reference":"\u{FEFF}new4://owner/mini_node/x"}), &c), "mini_node");
    assert_eq!(node_of("new4_resolve", json!({"reference":"\u{3000}\u{202F} new4://owner/mini_node/x"}), &c), "mini_node");
}

#[test]
fn node_id_uri_mismatch_rejected() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert!(err_of(
        "new4_file_read",
        json!({"node_id":"console_node","uri":"new4://owner/workstation/file/work/a"}),
        &c
    )
    .contains("uri_node_mismatch"));
}

#[test]
fn native_only_tool_not_sent_to_mini_node() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert!(err_of(
        "new4_shell_exec",
        json!({"node_id":"mini_node","command":"x","operation_id":"y"}),
        &c
    )
    .contains("tool_not_on_node"));
}

#[test]
fn mini_node_tool_never_to_linux() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    let e = err_of("mini_node_windows_exec", json!({"node_id":"console_node"}), &c);
    assert!(e.contains("tool_not_on_node") || e.contains("unknown"), "{}", e);
}

#[test]
fn unknown_node_rejected() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert!(err_of("new4_node", json!({"node_id":"evil"}), &c).contains("unknown_node"));
}

#[test]
fn bad_uri_rejected() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    assert!(
        err_of("new4_capture", json!({"uri":"new4://owner/console_node/../x"}), &c)
            .contains("invalid_target_uri")
    );
}

#[test]
fn unconfigured_peer_rejected() {
    let peers = peer_map(&["workstation"]);
    let c = ctx(&peers, "workstation");
    assert!(
        err_of("new4_node", json!({"node_id":"console_node"}), &c).contains("unroutable_node")
    );
    let _ = peer_fixture;
}

#[test]
fn catalog_enums_fabric_tool_and_stable_order() {
    let linux = json!([
        {"name": "new4_shell_exec", "inputSchema": {"type": "object", "properties": {"node_id": {"type": "string"}}}},
        {"name": "new4_node", "inputSchema": {"type": "object", "properties": {}}}
    ]);
    let mini_node = json!([
        {"name": "mini_node_health", "inputSchema": {"type": "object"}},
        {"name": "new4_node", "inputSchema": {}}
    ]);
    let c = build_catalog(
        linux.as_array().unwrap(),
        mini_node.as_array().unwrap(),
        None,
    );
    let names: Vec<&str> = c
        .iter()
        .map(|t| t.get("name").and_then(|n| n.as_str()).unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "mini_node_health",
            "new4_android_capture",
            "new4_android_input",
            "new4_android_launch",
            "new4_android_lease",
            "new4_android_status",
            "new4_android_ui_tree",
            "new4_fabric_status",
            "new4_node",
            "new4_rag_open",
            "new4_rag_search",
            "new4_shell_exec",
        ]
    );
    let shell = c.iter().find(|t| t["name"] == "new4_shell_exec").unwrap();
    assert_eq!(
        shell.pointer("/inputSchema/properties/node_id/enum"),
        Some(&json!(["workstation", "console_node", "server_node", "gpu_node", "laptop_node", "mac"]))
    );
    let node = c.iter().find(|t| t["name"] == "new4_node").unwrap();
    assert_eq!(
        node.pointer("/inputSchema/properties/node_id/enum"),
        Some(&json!([
            "workstation",
            "console_node",
            "mini_node",
            "server_node",
            "gpu_node",
            "laptop_node",
            "mac"
        ]))
    );
    let fabric = c.iter().find(|t| t["name"] == "new4_fabric_status").unwrap();
    assert_eq!(fabric["annotations"]["readOnlyHint"], json!(true));
}

// Regression 2026-11-11 (Issue A): on the mini_node hub new4_node_list (no node_id, no uri)
// was sent to mini_node, which does not host it -> UNAVAILABLE tool_not_on_node.
#[test]
fn mini_node_hub_untargeted_linux_tool_goes_to_linux_node() {
    let peers = peer_fixture();
    let c = ctx(&peers, "mini_node");
    assert_eq!(
        route("new4_node_list", &json!({}), &c),
        Ok(("workstation".to_string(), json!({})))
    );
}

#[test]
fn mini_node_hub_linux_fallback_skips_unconfigured_peers() {
    let peers = peer_map(&["mini_node", "console_node"]);
    let c = ctx(&peers, "mini_node");
    assert_eq!(node_of("new4_node_list", json!({}), &c), "console_node");
}

#[test]
fn mini_node_hub_shared_tools_still_default_to_mini_node() {
    let peers = peer_fixture();
    let c = ctx(&peers, "mini_node");
    assert_eq!(node_of("new4_node", json!({}), &c), "mini_node");
}

#[test]
fn mini_node_hub_explicit_mini_node_target_for_linux_tool_fails_closed() {
    let peers = peer_fixture();
    let c = ctx(&peers, "mini_node");
    assert!(
        err_of("new4_node_status", json!({"node_id":"mini_node"}), &c).contains("tool_not_on_node")
    );
}

#[test]
fn mini_node_hub_with_no_linux_peer_fails_closed() {
    let peers = peer_map(&["mini_node"]);
    let c = ctx(&peers, "mini_node");
    assert!(err_of("new4_node_list", json!({}), &c).contains("tool_not_on_node"));
}

// 2026-11-12: mini_node dual-boots.
#[test]
fn mini_node_linux_native_shell_routes_to_mini_node() {
    let peers = peer_fixture();
    let c = RouteCtx {
        peers: &peers,
        default_node: "workstation",
        mini_node_linux: true,
    };
    assert_eq!(
        node_of(
            "new4_shell_exec",
            json!({"node_id":"mini_node","command":"id","operation_id":"x"}),
            &c
        ),
        "mini_node"
    );
}

#[test]
fn mini_node_linux_screen_uri_routes_to_mini_node() {
    let peers = peer_fixture();
    let c = RouteCtx {
        peers: &peers,
        default_node: "workstation",
        mini_node_linux: true,
    };
    assert_eq!(
        node_of(
            "new4_capture",
            json!({"uri":"new4://owner/mini_node/screen/desktop"}),
            &c
        ),
        "mini_node"
    );
}

#[test]
fn mini_node_linux_hub_untargeted_tool_stays_on_mini_node() {
    let peers = peer_fixture();
    let c = RouteCtx {
        peers: &peers,
        default_node: "mini_node",
        mini_node_linux: true,
    };
    assert_eq!(node_of("new4_node_list", json!({}), &c), "mini_node");
}

#[test]
fn mini_node_linux_mini_node_tools_never_go_to_another_node() {
    let peers = peer_fixture();
    let c = RouteCtx {
        peers: &peers,
        default_node: "workstation",
        mini_node_linux: true,
    };
    assert!(
        err_of("mini_node_windows_exec", json!({"node_id":"console_node"}), &c)
            .contains("tool_not_on_node")
    );
}

#[test]
fn detect_linux_gateway() {
    assert!(is_linux_gateway(&json!([{"name": "new4_shell_exec"}])));
    assert!(!is_linux_gateway(&json!([
        {"name": "mini_node_health"},
        {"name": "new4_node"}
    ])));
    assert!(!is_linux_gateway(&Value::Null));
}

#[test]
fn catalog_mini_node_linux_adds_mini_node_to_native_enums() {
    let linux = json!([
        {"name": "new4_shell_exec", "inputSchema": {"type": "object", "properties": {"node_id": {"type": "string"}}}}
    ]);
    let c = build_catalog(linux.as_array().unwrap(), &[], Some("linux"));
    let shell = c.iter().find(|t| t["name"] == "new4_shell_exec").unwrap();
    assert_eq!(
        shell.pointer("/inputSchema/properties/node_id/enum"),
        Some(&json!([
            "workstation",
            "console_node",
            "server_node",
            "gpu_node",
            "laptop_node",
            "mac",
            "mini_node"
        ]))
    );
}

// 2026-11-15 / 2026-11-16: server_node, gpu_node and laptop_node joined as Linux nodes.
#[test]
fn server_node_assistant_gpu_node_laptop_node_route_by_uri_and_node_id() {
    let peers = peer_map(&[
        "workstation",
        "console_node",
        "mini_node",
        "server_node",
        "gpu_node",
        "laptop_node",
    ]);
    let c = ctx(&peers, "workstation");
    for n in ["server_node", "gpu_node", "laptop_node"] {
        assert_eq!(
            node_of(
                "new4_capture",
                json!({"uri": format!("new4://owner/{}/screen/desktop", n)}),
                &c
            ),
            n
        );
        assert_eq!(
            node_of(
                "new4_shell_exec",
                json!({"node_id": n, "command":"id", "operation_id":"x"}),
                &c
            ),
            n
        );
    }
}

#[test]
fn malformed_uri_with_node_id_says_invalid_target_uri_not_mismatch() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    let e1 = err_of(
        "new4_file_read",
        json!({"node_id":"workstation","uri":"new4://owner/workstation/home/user/.gemini/x"}),
        &c,
    );
    assert!(
        e1.starts_with(
            "invalid_target_uri: expected new4://owner/<node_id>/file/<root>/<path>"
        ),
        "{}",
        e1
    );
    let e2 = err_of(
        "new4_file_read",
        json!({"node_id":"workstation","uri":"new4://owner/workstation-1/file/work/a"}),
        &c,
    );
    assert_eq!(
        e2,
        "uri_node_mismatch: node_id workstation but uri names workstation-1"
    );
}

#[test]
fn catalog_describes_an_undescribed_uri_field() {
    let linux = json!([
        {"name": "new4_file_read", "inputSchema": {"type": "object", "properties": {"node_id": {"type": "string"}, "uri": {"type": "string"}}}}
    ]);
    let c = build_catalog(linux.as_array().unwrap(), &[], None);
    let tool = c.iter().find(|t| t["name"] == "new4_file_read").unwrap();
    let desc = tool
        .pointer("/inputSchema/properties/uri/description")
        .and_then(|d| d.as_str())
        .unwrap();
    assert!(desc.contains("file/<root>/<path>"), "{}", desc);
}

// n4ware tools (2026-12-04) carry no node_id or uri.
#[test]
fn n4ware_tools_go_to_default_node_with_arguments_unchanged() {
    let peers = peer_fixture();
    let c = ctx(&peers, "workstation");
    let lctx = RouteCtx {
        peers: &peers,
        default_node: "mini_node",
        mini_node_linux: true,
    };
    let a = json!({"sel": "display@server_node", "action": "shot", "operation_id": "ware-0001"});
    assert_eq!(
        route("new4_ware_call", &a, &lctx),
        Ok(("mini_node".to_string(), a.clone()))
    );
    assert_eq!(node_of("new4_ware_nodes", json!({}), &c), "workstation");
}

#[test]
fn n4ware_tools_pass_through_catalog_without_node_id_field() {
    let t = json!({
        "name": "new4_ware_ls",
        "inputSchema": {"type": "object", "properties": {"sel": {"type": "string"}, "all": {"type": "boolean"}}}
    });
    let c = build_catalog(std::slice::from_ref(&t), &[], None);
    let got = c.iter().find(|x| x["name"] == "new4_ware_ls").unwrap();
    assert_eq!(got, &t);
}

// RAG proxy tools (2026-12-13): catalog entry cases; calls themselves are delegated to the router.
#[test]
fn rag_catalog_carries_both_tools_read_only_untrusted_wording() {
    let c = build_catalog(&[], &[], None);
    for n in ["new4_rag_search", "new4_rag_open"] {
        let t = c
            .iter()
            .find(|x| x["name"] == n)
            .unwrap_or_else(|| panic!("missing {}", n));
        assert_eq!(t["annotations"]["readOnlyHint"], json!(true));
        let desc = t["description"].as_str().unwrap();
        assert!(desc.contains("locators, not truth"), "{}: {}", n, desc);
        assert_eq!(t.pointer("/inputSchema/additionalProperties"), Some(&json!(false)));
    }
}

#[test]
fn selftest_subcommand_runs_offline() {
    let out = Command::new(env!("CARGO_BIN_EXE_n4-mcp-core"))
        .arg("selftest")
        .output()
        .expect("run selftest");
    assert!(out.status.success(), "status: {:?}", out.status);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("checks passed"), "stdout: {}", stdout);
}

/// Differential check: the same cases through the live JS `route()` (imported read-only
/// from fabric-router.mjs) and the Rust port must agree exactly (node, forwarded args, error).
/// Skipped when node or the router source is not present.
#[test]
fn route_matches_js_router_differentially() {
    let router = "/home/user/.local/share/new4/fabric/src/fabric-router.mjs";
    if !std::path::Path::new(router).exists() {
        eprintln!("skip: {} missing", router);
        return;
    }
    let all = ["workstation", "console_node", "mini_node", "server_node", "gpu_node", "laptop_node"];
    let no_mini_node = ["workstation", "console_node", "gpu_node"];
    let only_mini_node = ["mini_node"];
    let u = |n: &str| format!("new4://owner/{}/file/work/a.txt", n);
    let mut cases: Vec<(String, Value, Vec<&str>, &str, bool)> = Vec::new();
    let arg_sets = vec![
        json!({}),
        json!({"node_id": "workstation"}),
        json!({"node_id": "mini_node"}),
        json!({"node_id": "laptop_node", "uri": u("laptop_node")}),
        json!({"node_id": "gpu_node", "uri": u("console_node")}),
        json!({"node_id": "gpu_node", "uri": "new4://owner/gpu_node/screen/desktop"}),
        json!({"node_id": "gpu_node", "uri": "new4://owner/gpu_node/file/work"}),
        json!({"node_id": "gpu_node", "uri": "new4://owner/gpu_node/file/work/a\u{2028}b"}),
        json!({"node_id": "gpu_node", "uri": 5}),
        json!({"node_id": 7}),
        json!({"node_id": null, "x": 1}),
        json!({"uri": u("server_node")}),
        json!({"uri": "new4://owner/Gpu_node/file/work/a"}),
        json!({"uri": "new4://owner/nope/screen/desktop"}),
        json!({"uri": "file:///etc/passwd"}),
        json!({"reference": "  NEW4://owner/CONSOLE_NODE/file/work/x"}),
        json!({"reference": "new4://owner/gpu_node"}),
        json!({"reference": "new4://owner/gpu_node?x"}),
        json!({"reference": "new4://owner/gpu_node!"}),
        json!({"reference": "shortcut-name"}),
        json!({"reference": "\u{0085}new4://owner/mini_node/x"}),
        json!({"reference": "\u{FEFF}new4://owner/mini_node/x"}),
        json!({"reference": "\u{3000}\u{2028}\t new4://owner/gpu_node/x"}),
        json!({"reference": "\u{180E}new4://owner/gpu_node/x"}),
        json!({"node_id": "nope"}),
        json!([1, 2]),
        json!(null),
    ];
    let names = [
        "new4_shell_exec", "new4_node", "new4_receipts", "new4_resolve", "new4_node_list",
        "new4_pointer", "mini_node_status", "new4_file_read", "Bad-Name", "",
    ];
    for name in names {
        for a in &arg_sets {
            for (peers, def, bl) in [
                (all.to_vec(), "workstation", false),
                (all.to_vec(), "mini_node", false),
                (all.to_vec(), "mini_node", true),
                (no_mini_node.to_vec(), "workstation", false),
                (only_mini_node.to_vec(), "mini_node", false),
            ] {
                cases.push((name.to_string(), a.clone(), peers, def, bl));
            }
        }
    }
    let input: Vec<Value> = cases
        .iter()
        .map(|(n, a, p, d, b)| json!({"name": n, "args": a, "peers": p, "def": d, "bl": b}))
        .collect();
    let script = format!(
        "import {{route}} from '{}';\n\
         let s='';process.stdin.on('data',d=>s+=d);process.stdin.on('end',()=>{{\n\
         const out=JSON.parse(s).map(c=>{{const peers=Object.fromEntries(c.peers.map(n=>[n,['true',[]]]));\n\
         try{{const r=route(c.name,c.args,{{peers,defaultNode:c.def,mini_nodeLinux:c.bl}});return {{node:r.node,args:r.args}};}}\n\
         catch(e){{return {{err:e.message}};}}}});process.stdout.write(JSON.stringify(out),()=>process.exit(0));}});",
        router
    );
    let mut child = match Command::new("node")
        .args(["--input-type=module", "-e", &script])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => {
            eprintln!("skip: node not available");
            return;
        }
    };
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(Value::Array(input).to_string().as_bytes()).unwrap();
    }
    let out = child.wait_with_output().expect("node output");
    assert!(out.status.success(), "node failed: {:?}", out.status);
    let js: Vec<Value> = serde_json::from_slice(&out.stdout).expect("node json");
    assert_eq!(js.len(), cases.len());
    let mut mismatches = Vec::new();
    for (i, (name, args, peers, def, bl)) in cases.iter().enumerate() {
        let pm = peer_map(peers);
        let c = RouteCtx { peers: &pm, default_node: def, mini_node_linux: *bl };
        let rust = match route(name, args, &c) {
            Ok((node, fwd)) => json!({"node": node, "args": fwd}),
            Err(e) => json!({"err": e}),
        };
        if rust != js[i] {
            mismatches.push(format!("{} {} peers={:?} def={} bl={} rust={} js={}", name, args, peers, def, bl, rust, js[i]));
        }
    }
    assert!(mismatches.is_empty(), "{} of {} cases differ:\n{}", mismatches.len(), cases.len(), mismatches.join("\n"));
}

/// 0.2.3: all four input drivers route by node_id/uri like any native tool
/// (no allowlist), and a uri/node mismatch is rejected before forwarding.
#[test]
fn input_driver_tools_route_by_node_id() {
    let peers = peer_map(&["workstation", "gpu_node", "server_node", "mini_node"]);
    let c = ctx(&peers, "workstation");
    for name in ["new4_xdotool", "new4_ydotool", "new4_dotool", "new4_kdotool"] {
        let args = json!({"node_id": "gpu_node", "uri": "new4://owner/gpu_node/screen/desktop", "action": "status"});
        assert_eq!(route(name, &args, &c), Ok(("gpu_node".to_string(), args.clone())), "{}", name);
        let bad = json!({"node_id": "gpu_node", "uri": "new4://owner/server_node/screen/desktop", "action": "status"});
        assert!(err_of(name, bad, &c).starts_with("uri_node_mismatch"), "{}", name);
        // mini_node is not a linux gateway in this ctx: desktop drivers are not on it.
        assert_eq!(err_of(name, json!({"node_id": "mini_node", "action": "status"}), &c), "tool_not_on_node", "{}", name);
        assert!(n4_mcp_core::server::Server::fallback_is_mutating(name), "{}", name);
    }
}
