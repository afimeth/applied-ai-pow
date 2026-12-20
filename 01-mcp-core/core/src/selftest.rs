use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::catalog::{build_catalog, build_core_catalog, compact_catalog};
use crate::route::is_linux_gateway;
use crate::compact::{is_mapped_missing, result_payload, shape_result, DetailMode, ShapeOpts};
use crate::inference::{decode_chunked, parse_http_url, parse_models, parse_status_line, InferenceConfig, ModelList};
use crate::config::PeerSpec;
use crate::route::{route, RouteCtx};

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

struct Checker {
    passed: usize,
    failures: Vec<String>,
}

impl Checker {
    fn new() -> Self {
        Checker {
            passed: 0,
            failures: Vec::new(),
        }
    }
    fn ok(&mut self, cond: bool, msg: &str) {
        if cond {
            self.passed += 1;
        } else {
            self.failures.push(msg.to_string());
        }
    }
    fn eq<T: PartialEq + std::fmt::Debug>(&mut self, got: T, want: T, msg: &str) {
        if got == want {
            self.passed += 1;
        } else {
            self.failures
                .push(format!("{}: got {:?}, want {:?}", msg, got, want));
        }
    }
}

fn route_err(name: &str, args: Value, ctx: &RouteCtx<'_>) -> String {
    route(name, &args, ctx).err().unwrap_or_default()
}

pub fn run() -> Result<String, String> {
    let mut c = Checker::new();
    let peers = peer_map(&["workstation", "console_node", "mini_node"]);
    let ctx = RouteCtx {
        peers: &peers,
        default_node: "workstation",
        mini_node_linux: false,
    };
    c.eq(
        route("mini_node_health", &json!({}), &ctx),
        Ok(("mini_node".to_string(), json!({}))),
        "mini_node_* unchanged",
    );
    c.eq(
        route(
            "new4_shell_exec",
            &json!({"node_id":"console_node","command":"id","operation_id":"x"}),
            &ctx,
        )
        .map(|x| x.0),
        Ok("console_node".into()),
        "node_id routes",
    );
    c.eq(
        route(
            "new4_capture",
            &json!({"uri":"new4://owner/console_node/screen/desktop"}),
            &ctx,
        )
        .map(|x| x.0),
        Ok("console_node".into()),
        "uri routes screen",
    );
    c.eq(
        route(
            "new4_pointer",
            &json!({"uri":"new4://owner/mini_node/screen/desktop"}),
            &ctx,
        )
        .map(|x| x.0),
        Ok("mini_node".into()),
        "mini_node pointer via uri",
    );
    c.eq(
        route(
            "new4_file_metadata",
            &json!({"uri":"new4://owner/workstation/file/work/a.txt"}),
            &ctx,
        )
        .map(|x| x.0),
        Ok("workstation".into()),
        "file uri routes",
    );
    c.eq(
        route("new4_node", &json!({"node_id":"mini_node"}), &ctx),
        Ok(("mini_node".to_string(), json!({}))),
        "optional node_id stripped",
    );
    c.eq(
        route("new4_node", &json!({}), &ctx).map(|x| x.0),
        Ok("workstation".into()),
        "default node",
    );
    c.eq(
        route(
            "new4_resolve",
            &json!({"reference":"new4://owner/mini_node/windows/shell"}),
            &ctx,
        )
        .map(|x| x.0),
        Ok("mini_node".into()),
        "resolve by reference",
    );
    c.ok(
        route_err(
            "new4_file_read",
            json!({"node_id":"console_node","uri":"new4://owner/workstation/file/work/a"}),
            &ctx,
        )
        .contains("uri_node_mismatch"),
        "mismatch rejected",
    );
    c.ok(
        route_err(
            "new4_shell_exec",
            json!({"node_id":"mini_node","command":"x","operation_id":"y"}),
            &ctx,
        )
        .contains("tool_not_on_node"),
        "native-only tool not sent to mini_node",
    );
    c.ok(
        route_err("mini_node_windows_exec", json!({"node_id":"console_node"}), &ctx)
            .contains("tool_not_on_node"),
        "mini_node tool never to linux",
    );
    c.eq(
        route_err("new4_node", json!({"node_id":"evil"}), &ctx),
        "unknown_node".to_string(),
        "unknown node rejected",
    );
    c.ok(
        route_err(
            "new4_capture",
            json!({"uri":"new4://owner/console_node/../x"}),
            &ctx,
        )
        .contains("invalid_target_uri"),
        "bad uri rejected",
    );
    let peers_one = peer_map(&["workstation"]);
    let ctx_one = RouteCtx {
        peers: &peers_one,
        default_node: "workstation",
        mini_node_linux: false,
    };
    c.eq(
        route_err("new4_node", json!({"node_id":"console_node"}), &ctx_one),
        "unroutable_node".to_string(),
        "unconfigured peer rejected",
    );

    // Mini_node hub rules.
    let bctx = RouteCtx {
        peers: &peers,
        default_node: "mini_node",
        mini_node_linux: false,
    };
    c.eq(
        route("new4_node_list", &json!({}), &bctx),
        Ok(("workstation".to_string(), json!({}))),
        "mini_node hub untargeted linux tool",
    );
    let peers_bp = peer_map(&["mini_node", "console_node"]);
    let ctx_bp = RouteCtx {
        peers: &peers_bp,
        default_node: "mini_node",
        mini_node_linux: false,
    };
    c.eq(
        route("new4_node_list", &json!({}), &ctx_bp).map(|x| x.0),
        Ok("console_node".into()),
        "mini_node hub fallback skips unconfigured",
    );
    c.eq(
        route("new4_node", &json!({}), &bctx).map(|x| x.0),
        Ok("mini_node".into()),
        "shared tools default mini_node",
    );
    c.ok(
        route_err("new4_node_status", json!({"node_id":"mini_node"}), &bctx)
            .contains("tool_not_on_node"),
        "explicit mini_node linux tool fails closed",
    );
    let peers_b = peer_map(&["mini_node"]);
    let ctx_b = RouteCtx {
        peers: &peers_b,
        default_node: "mini_node",
        mini_node_linux: false,
    };
    c.ok(
        route_err("new4_node_list", json!({}), &ctx_b).contains("tool_not_on_node"),
        "mini_node hub no linux peer fails closed",
    );

    // Mini_node Linux dual boot.
    let lctx = RouteCtx {
        peers: &peers,
        default_node: "workstation",
        mini_node_linux: true,
    };
    c.eq(
        route(
            "new4_shell_exec",
            &json!({"node_id":"mini_node","command":"id","operation_id":"x"}),
            &lctx,
        )
        .map(|x| x.0),
        Ok("mini_node".into()),
        "mini_node linux routes native",
    );
    c.eq(
        route(
            "new4_capture",
            &json!({"uri":"new4://owner/mini_node/screen/desktop"}),
            &lctx,
        )
        .map(|x| x.0),
        Ok("mini_node".into()),
        "mini_node linux uri",
    );
    let lctx_hub = RouteCtx {
        peers: &peers,
        default_node: "mini_node",
        mini_node_linux: true,
    };
    c.eq(
        route("new4_node_list", &json!({}), &lctx_hub).map(|x| x.0),
        Ok("mini_node".into()),
        "mini_node linux hub stays",
    );
    c.ok(
        route_err("mini_node_windows_exec", json!({"node_id":"console_node"}), &lctx)
            .contains("tool_not_on_node"),
        "mini_node_* still never linux",
    );
    c.eq(
        is_linux_gateway(&json!([{"name":"new4_shell_exec"}])),
        true,
        "detect linux gateway true",
    );
    c.eq(
        is_linux_gateway(&json!([{"name":"mini_node_health"},{"name":"new4_node"}])),
        false,
        "detect linux gateway false",
    );
    c.eq(is_linux_gateway(&Value::Null), false, "detect linux gateway null");

    // Newer nodes and malformed URI regression.
    let peers_all = peer_map(&[
        "workstation",
        "console_node",
        "mini_node",
        "server_node",
        "gpu_node",
        "laptop_node",
    ]);
    let actx = RouteCtx {
        peers: &peers_all,
        default_node: "workstation",
        mini_node_linux: false,
    };
    for n in ["server_node", "gpu_node", "laptop_node"] {
        c.eq(
            route(
                "new4_capture",
                &json!({"uri": format!("new4://owner/{}/screen/desktop", n)}),
                &actx,
            )
            .map(|x| x.0),
            Ok(n.to_string()),
            &format!("{} uri routes", n),
        );
        c.eq(
            route(
                "new4_shell_exec",
                &json!({"node_id": n, "command":"id", "operation_id":"x"}),
                &actx,
            )
            .map(|x| x.0),
            Ok(n.to_string()),
            &format!("{} node_id routes", n),
        );
    }
    let e1 = route_err(
        "new4_file_read",
        json!({"node_id":"workstation","uri":"new4://owner/workstation/home/user/.gemini/x"}),
        &actx,
    );
    c.ok(
        e1.starts_with("invalid_target_uri: expected new4://owner/<node_id>/file"),
        "malformed uri says invalid_target_uri",
    );
    let e2 = route_err(
        "new4_file_read",
        json!({"node_id":"workstation","uri":"new4://owner/workstation-1/file/work/a"}),
        &actx,
    );
    c.eq(
        e2,
        "uri_node_mismatch: node_id workstation but uri names workstation-1".to_string(),
        "mismatch message",
    );
    // n4ware pass-through.
    let ware = json!({"sel":"display@server_node","action":"shot","operation_id":"ware-0001"});
    c.eq(
        route("new4_ware_call", &ware, &lctx_hub),
        Ok(("mini_node".to_string(), ware.clone())),
        "n4ware default node unchanged",
    );

    // Catalog build sanity (same expectations as route.test.mjs).
    let linux_tools = json!([
        {"name":"new4_shell_exec","inputSchema":{"type":"object","properties":{"node_id":{"type":"string"}}}},
        {"name":"new4_node","inputSchema":{"type":"object","properties":{}}}
    ]);
    let mini_node_tools = json!([
        {"name":"mini_node_health","inputSchema":{"type":"object"}},
        {"name":"new4_node","inputSchema":{}}
    ]);
    let cat = build_catalog(
        linux_tools.as_array().unwrap(),
        mini_node_tools.as_array().unwrap(),
        None,
    );
    let names: Vec<String> = cat
        .iter()
        .map(|t| t.get("name").and_then(|n| n.as_str()).unwrap().to_string())
        .collect();
    c.eq(
        names,
        [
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
        ].iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        "catalog order",
    );
    let shell = cat
        .iter()
        .find(|t| t.get("name").and_then(|n| n.as_str()) == Some("new4_shell_exec"))
        .unwrap();
    c.eq(
        shell.pointer("/inputSchema/properties/node_id/enum"),
        Some(&json!(["workstation","console_node","server_node","gpu_node","laptop_node","mac"])),
        "shell_exec node enum",
    );
    let node = cat
        .iter()
        .find(|t| t.get("name").and_then(|n| n.as_str()) == Some("new4_node"))
        .unwrap();
    c.eq(
        node.pointer("/inputSchema/properties/node_id/enum"),
        Some(&json!(["workstation","console_node","mini_node","server_node","gpu_node","laptop_node","mac"])),
        "new4_node enum all nodes",
    );
    let lshell = build_core_catalog(
        linux_tools.as_array().unwrap(),
        &[],
        Some("linux"),
    );
    let l_shell = lshell
        .iter()
        .find(|t| t.get("name").and_then(|n| n.as_str()) == Some("new4_shell_exec"))
        .unwrap();
    c.eq(
        l_shell.pointer("/inputSchema/properties/node_id/enum"),
        Some(&json!(["workstation","console_node","server_node","gpu_node","laptop_node","mac","mini_node"])),
        "mini_node linux enum includes mini_node",
    );
    // Input drivers (owner 12-18: xdotool, ydotool, dotool, kdotool on every host):
    // all four pass through build + compact like any node_id tool.
    let drv = |n: &str| json!({"name": n, "description": "native", "inputSchema": {"type":"object","properties":{
        "node_id":{"type":"string"},"uri":{"type":"string"},"action":{"enum":["status","key"]},
        "operation_id":{"type":"string"}},"required":["node_id","uri","action"]},
        "annotations":{"readOnlyHint":false}});
    let mut ltools = linux_tools.as_array().unwrap().clone();
    for n in ["new4_xdotool", "new4_ydotool", "new4_dotool", "new4_kdotool"] {
        ltools.push(drv(n));
    }
    let lshell = build_core_catalog(&ltools, &[], Some("linux"));
    let compact = compact_catalog(&lshell);
    for n in ["new4_xdotool", "new4_ydotool", "new4_dotool", "new4_kdotool"] {
        let t = compact.iter().find(|t| t.get("name").and_then(|v| v.as_str()) == Some(n));
        c.ok(t.is_some(), &format!("compact keeps {}", n));
        let t = t.unwrap();
        c.eq(
            t.pointer("/inputSchema/properties/node_id/enum"),
            Some(&json!(["workstation","console_node","server_node","gpu_node","laptop_node","mac","mini_node"])),
            &format!("{} node enum", n),
        );
        let d = t.get("description").and_then(|v| v.as_str()).unwrap_or("");
        c.ok(
            d.starts_with("Mutating") && d.contains("lease") && d.contains("fresh capture") && d.contains("operation_id"),
            &format!("{} compact description keeps safety facts", n),
        );
        c.ok(crate::server::Server::fallback_is_mutating(n), &format!("{} mutating fallback", n));
    }
    c.ok(
        !crate::catalog::server_instructions(true).contains("omitted"),
        "instructions no longer say a driver is omitted",
    );
    // review 12-18: own action sets (kdotool get* reads need no lease; dotool via stdin, no pointer action)
    let kd = crate::catalog::compact_description("new4_kdotool").unwrap_or("");
    c.ok(
        kd.contains("Read-only, no lease") && kd.contains("getwindowname") && kd.contains("window_not_found") && !kd.contains("move windows"),
        "kdotool compact description lists get* reads and stale-id refusal",
    );
    let dd = crate::catalog::compact_description("new4_dotool").unwrap_or("");
    c.ok(dd.contains("stdin") && dd.contains("middle") && !dd.contains("pointer"), "dotool compact description: stdin, own actions");
    c.ok(
        compact
            .iter()
            .any(|t| t.get("name").and_then(|n| n.as_str()) == Some("new4_fleet")),
        "compact keeps new4_fleet",
    );

    // Compaction of the real shell_exec baseline fixture.
    let fixture_path = format!(
        "{}/tests/fixtures/shell_exec_w2_result.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = std::fs::read_to_string(&fixture_path).map_err(|e| e.to_string())?;
    let fixture: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let opts = ShapeOpts {
        mode: DetailMode::Compact,
        max_bytes: 16_384,
        tool: "new4_shell_exec",
        node: "workstation",
        operation_id: Some("bench-eff-mxsqx9x7fa228b-W2-0"),
    };
    let shaped = shape_result(&fixture, &opts);
    c.ok(shaped.get("structuredContent").is_none(), "compact: no structuredContent (one carrier)");
    let sc = result_payload(&shaped).unwrap_or(Value::Null);
    c.eq(sc.get("ok"), Some(&json!(true)), "compact ok");
    c.ok(sc.get("receipt").is_none(), "receipt stripped");
    c.eq(
        sc.get("receipt_ref"),
        Some(&json!({
            "node":"workstation",
            "seq":7824,
            "op":"bench-eff-mxsqx9x7fa228b-W2-0",
            "h":"1db88ad868ef"
        })),
        "receipt_ref shape",
    );
    c.eq(
        sc.pointer("/data/stdout"),
        Some(&json!(" 11:49:03 up 1 day, 19:10,  3 users,  load average: 0.92, 1.55, 1.83\n")),
        "stdout kept",
    );
    let text = shaped
        .pointer("/content/0/text")
        .and_then(|t| t.as_str())
        .unwrap_or("");
    c.ok(!text.contains("\n") && text.starts_with('{'), "text is one compact JSON object");
    let full = shape_result(
        &fixture,
        &ShapeOpts {
            mode: DetailMode::Full,
            ..opts
        },
    );
    c.eq(full, fixture, "full passthrough");

    // Truncation.
    let big = format!("{}{}", "a".repeat(2000), "b".repeat(2000));
    let env_big = json!({
        "content": [{"type":"text","text": json!({"ok": true, "data": {"stdout": big, "stderr": "", "exit_code": 0}, "receipt": {"seq": 1, "node_id": "workstation", "operation_id": "op-12345678", "hash": "abcdef0123456789"}}).to_string()}],
        "isError": false
    });
    let trunc = shape_result(
        &env_big,
        &ShapeOpts {
            mode: DetailMode::Compact,
            max_bytes: 512,
            tool: "new4_shell_exec",
            node: "workstation",
            operation_id: Some("op-12345678"),
        },
    );
    let tsc = result_payload(&trunc).unwrap_or(Value::Null);
    c.eq(
        tsc.pointer("/data/truncated/stdout/total"),
        Some(&json!(4000)),
        "truncated total",
    );
    c.eq(
        tsc.pointer("/data/truncated/stdout/kept"),
        Some(&json!(512)),
        "truncated kept",
    );
    let out = tsc
        .pointer("/data/stdout")
        .and_then(|s| s.as_str())
        .unwrap_or("");
    c.ok(out.starts_with("aaaa"), "truncated keeps head");
    c.ok(out.ends_with("bbbb"), "truncated keeps tail");
    c.ok(
        out.contains("new4_operation_receipt"),
        "truncation note names receipt tool",
    );

    // Unparseable text passthrough.
    let unparseable = json!({
        "content": [{"type":"text","text":"not json at all"}],
        "isError": false
    });
    c.eq(
        shape_result(&unparseable, &opts),
        unparseable,
        "unparseable text unchanged",
    );

    // Image block passthrough with compacted text envelope.
    let img = json!({
        "content": [
            {"type":"text","text": json!({"ok":true,"data":{"width":100,"height":50,"sight_id":"s1"},"receipt":{"seq":2,"node_id":"gpu_node","hash":"0123456789abcdef"}}).to_string()},
            {"type":"image","mimeType":"image/jpeg","data":"AAAA"}
        ],
        "isError": false
    });
    let img_shaped = shape_result(
        &img,
        &ShapeOpts {
            mode: DetailMode::Compact,
            max_bytes: 16_384,
            tool: "new4_capture",
            node: "gpu_node",
            operation_id: None,
        },
    );
    c.eq(
        img_shaped.pointer("/content/1"),
        Some(&json!({"type":"image","mimeType":"image/jpeg","data":"AAAA"})),
        "image block untouched",
    );
    c.eq(
        result_payload(&img_shaped).as_ref().and_then(|p| p.pointer("/receipt_ref/h")),
        Some(&json!("0123456789ab")),
        "text envelope compacted next to image",
    );

    // receipt_missing mapping.
    let missing = json!({
        "content": [{"type":"text","text":"{\"ok\":false,\"error\":\"receipt_missing\",\"message\":\"Operation receipt not found\"}"}],
        "isError": true
    });
    let mapped = shape_result(
        &missing,
        &ShapeOpts {
            mode: DetailMode::Compact,
            max_bytes: 16_384,
            tool: "new4_operation_receipt",
            node: "workstation",
            operation_id: Some("bench-eff-unknown-1"),
        },
    );
    c.eq(mapped.get("isError"), Some(&json!(false)), "receipt_missing not isError");
    c.eq(
        result_payload(&mapped),
        Some(json!({"found":false,"operation_id":"bench-eff-unknown-1","node":"workstation"})),
        "receipt_missing mapping",
    );
    c.ok(mapped.get("structuredContent").is_none(), "receipt_missing compact: text only");
    c.ok(is_mapped_missing(&mapped), "receipt_missing detected");

    // Inference probe parsing (offline).
    c.eq(
        parse_http_url("http://127.0.0.1:8795/v1/models"),
        Ok(("127.0.0.1".to_string(), 8795, "/v1/models".to_string())),
        "inference url parse",
    );
    c.ok(parse_http_url("https://x:1/").is_err(), "inference https rejected");
    c.eq(parse_status_line(b"HTTP/1.1 401 Unauthorized"), Ok(401), "status line");
    c.ok(parse_status_line(b"SSH-2.0-OpenSSH").is_err(), "non-http rejected");
    c.eq(
        decode_chunked(b"4\r\nWiki\r\n5;x=1\r\npedia\r\n0\r\n\r\n"),
        Some(b"Wikipedia".to_vec()),
        "chunked decode",
    );
    c.eq(decode_chunked(b"9\r\nWiki"), None, "chunked incomplete");
    let models = br#"{"object":"list","data":[{"id":"a"},{"id":"b"},{"id":"c"},{"id":"d"},{"id":"e"},{"id":"f"}]}"#;
    c.eq(
        parse_models(models, &ModelList::OpenAi),
        Some((vec!["a".into(), "b".into(), "c".into(), "d".into(), "e".into()], 6)),
        "openai models capped at 5",
    );
    c.eq(
        parse_models(br#"{"models":[{"name":"qwen:4b"}]}"#, &ModelList::Ollama),
        Some((vec!["qwen:4b".into()], 1)),
        "ollama tags",
    );
    let icfg = InferenceConfig::from_value(&json!({"endpoints":[
        {"name":"m","node":"workstation","url":"http://127.0.0.1:1/health"},
        {"name":"r","node":"server_node","tcp":"192.0.2.10:50053"}
    ]}));
    c.ok(icfg.as_ref().map(|x| x.endpoints.len() == 2 && x.timeout_ms == 800 && x.fanout == 8).unwrap_or(false), "inference config defaults");
    c.ok(
        InferenceConfig::from_value(&json!({"endpoints":[{"name":"x","node":"n","tcp":"host-no-port"}]})).is_err(),
        "tcp endpoint needs port",
    );

    // 0.3.0 read-only service tools: fixed templates, strict ids, catalog.
    use crate::services::templates::{Scope, Tpl};
    c.eq(
        Tpl::Journal { scope: Scope::User, unit: "n4-modeld".into(), lines: 40 }.render(),
        "LC_ALL=C journalctl --user -u 'n4-modeld' -n 40 --no-pager -o short-iso".to_string(),
        "service logs template",
    );
    c.ok(
        !crate::services::valid_cold_path("../x") && !crate::services::valid_cold_path("-x") && !crate::services::valid_cold_path("/x")
            && crate::services::valid_cold_path("models/a.gguf"),
        "n4cold path rejects .., leading / and -",
    );
    c.ok(
        !crate::services::valid_file_id("..") && !crate::services::valid_file_id("a/b") && !crate::services::valid_unit("sshd"),
        "memory id and unit validation",
    );
    let svc = build_core_catalog(&[], &[], None);
    c.eq(
        svc.iter()
            .filter(|t| crate::services::is_service_tool(t["name"].as_str().unwrap_or("")) && t["annotations"]["readOnlyHint"] == json!(true))
            .count(),
        6,
        "6 read-only service tools in catalog",
    );
    c.ok(
        [("new4_model", false), ("new4_act", true)].iter().all(|(n, d)| svc.iter().any(|t| t["name"] == json!(n) && t["annotations"]["readOnlyHint"] == json!(false) && t["annotations"]["destructiveHint"] == json!(d))),
        "new4_model and new4_act honestly readOnlyHint:false; new4_act destructiveHint:true",
    );
    // 0.3.0 writes: deny list, guarded units, operation ids, free ware reads.
    use crate::services::act;
    c.ok(
        act::denied_unit("new4-realmdoor").is_some() && act::denied_unit("new4-fabric-tunnel@x").is_some() && act::denied_unit("n4-gw-watchdog").is_some()
            && act::denied_unit("n4-worker").is_none(),
        "authority path units are never restarted",
    );
    c.ok(
        act::denied_unit("new4-gemini-tunnel").is_some() && act::denied_unit("new4-gemini-cloudflared").is_some() && act::denied_unit("new4-workstation-room-vnc-tunnel").is_some()
            && act::denied_unit("n4ware").is_some() && act::denied_unit("n4-netconsole-rx").is_some()
            && act::template_instance("n4-hold@systemd-exit.service") && !act::template_instance("n4-worker"),
        "every tunnel, n4ware/netconsole and template instances are never restarted",
    );
    let mut wc = json!({"sel": "*:video0@workstation", "action": "shot"});
    c.ok(crate::services::ware::add_free_read_op(wc.as_object_mut().unwrap()).is_none(), "camera via '*'/empty kind stays gated");
    c.ok(act::GUARDED_UNITS == ["n4-modeld", "n4-sentinel", "n4-econd"], "guarded units need an idle check");
    c.ok(
        act::valid_operation_id("op-restart-1") && !act::valid_operation_id("ro-act-x-1") && !act::valid_operation_id("short") && !act::valid_operation_id("op;rm -rf x"),
        "caller operation_id validation",
    );
    c.eq(
        crate::services::templates::Tpl::NtfyPublish {
            topic: crate::services::templates::PubTopic::Alerts,
            title: "t'x".into(),
            priority: 3,
            body_b64: crate::services::templates::base64(b"$(id)"),
        }
        .render(),
        format!(
            "{}printf %s 'JChpZCk=' | base64 -d | curl -fsS -m5 -H 'Title: t'\\''x' -H 'Tags: robot' -H 'Priority: 3' --data-binary @- http://127.0.0.1:2586/n4-alerts; }} 9>>\"$d/act-rate.lock\"",
            crate::services::templates::rate_gate("n4-alerts")
        ),
        "ntfy publish template quotes title, body only as base64",
    );
    let mut wa = json!({"sel": "phone.ios", "action": "shot"});
    let op = crate::services::ware::add_free_read_op(wa.as_object_mut().unwrap());
    c.ok(op.map(|o| o.starts_with("ro-ware-shot-")).unwrap_or(false), "ware shot gets a core ro- operation_id");
    let mut wt = json!({"sel": "phone.ios", "action": "tap"});
    c.ok(crate::services::ware::add_free_read_op(wt.as_object_mut().unwrap()).is_none(), "ware tap stays gated");
    c.ok(crate::services::config::ServicesConfig::defaults().modeld("console_node").map(|e| e.timeout_ms) == Some(4000), "console_node modeld 4 s");
    // 0.3.1: live-030 fixes.
    use crate::services::reduce as rd;
    c.ok(
        rd::unit_problems("n4-rpc.service loaded activating auto-restart r\n--- restarts\nId=n4-rpc.service\nNRestarts=19818\n")["degraded"][0]["restarts"] == json!(19818),
        "state=failed sees crash loops (auto-restart + NRestarts)",
    );
    c.ok(!Tpl::UnitList { scope: Scope::User }.render().contains("--state=failed'"), "unit list is one template for any/failed");
    c.ok(Tpl::Smart_tv.inner_timeout_s() == Some(8) && Tpl::Smart_tv.fail_ttl_ms() > 0, "smart_tv inner timeout named and its failure cached");
    c.ok(Tpl::ColdLs { path: None }.render().contains("ConnectTimeout=5") && Tpl::ColdLs { path: None }.timeout_ms() >= 27_000, "cold probes ps4cold with a connect timeout first");
    c.ok(Tpl::Syscheck.cache_ttl_ms() > 0 && Tpl::Hib.cache_ttl_ms() == 0, "only slow-changing reads are cached");
    c.ok(rd::journal_lines("-- No entries --\n", None, 5, 300)["empty"] == json!(true), "journal markers are not log lines");
    c.ok(crate::services::http::error_text(b"{\"error\": \"\\\"unknown workload 'x'\\\"\"}\n") == "unknown workload 'x'", "upstream error text unwrapped");
    let ro = json!({"sel": "display", "action": "windows", "operation_id": "ro-ware-windows-fake1"});
    c.ok(crate::services::ware::check_caller_op(ro.as_object().unwrap(), None).is_err(), "ware refuses caller ro- ids");
    c.ok(crate::services::ware::missing_op(json!({"sel": "camera:video0@workstation", "action": "shot"}).as_object().unwrap()).map(|e| e["class"] == json!("operation_id_required")).unwrap_or(false), "ware camera without id refused in core");
    let svc_tokens_proxy: usize = crate::services::tool_defs().iter().map(|d| d.to_string().len()).sum();
    c.ok(svc_tokens_proxy < 6200, "service catalog stays under 6200 bytes");

    if c.failures.is_empty() {
        Ok(format!("selftest: {} checks passed", c.passed))
    } else {
        Err(format!(
            "selftest: {} passed, {} failed:\n{}",
            c.passed,
            c.failures.len(),
            c.failures.join("\n")
        ))
    }
}
