// n4-mcp-core 0.3.0 read-only service tools, end to end through the server:
// fake HTTP services for the native path, the fake peer (svc mode) for the
// gateway template path.
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use n4_mcp_core::catalog::{build_core_catalog, compact_catalog, server_instructions};
use n4_mcp_core::config::Config;
use n4_mcp_core::server::{HandlerOutcome, Server, ServerOptions};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("n4-mcp-core-svc-{}-{}-{}", std::process::id(), tag, n));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), name)
}

type Seen = Arc<Mutex<Vec<String>>>;

/// Fake service host: answers a few canned bodies and records request lines + bodies.
fn fake_services() -> (u16, Seen) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    thread::spawn(move || {
        for s in l.incoming() {
            let mut s = match s {
                Ok(s) => s,
                Err(_) => continue,
            };
            let seen = seen2.clone();
            thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(he) = text.find("\r\n\r\n") {
                        let cl = text[..he]
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        if buf.len() >= he + 4 + cl {
                            break;
                        }
                    }
                }
                let req = String::from_utf8_lossy(&buf).to_string();
                let line = req.lines().next().unwrap_or("").to_string();
                let body_in = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                seen.lock().unwrap().push(format!("{} {}", line, body_in));
                let path = line.split(' ').nth(1).unwrap_or("");
                let (code, body): (u16, String) = if path == "/board.json" {
                    (200, json!({"service": "n4-econd", "nodes": [{"node": "mini_node", "alive": true, "models": {"tiny": "tiny"}, "warm": ["tiny"], "slots_free": 1, "slots_total": 2, "cards": {"tiny": {"a": 1}}}],
                                 "jobs": {"queued": 0, "done": 5, "failed": 1}, "queued": [], "leases": {"mini_node": {"live": []}}}).to_string())
                } else if path == "/status" {
                    (200, json!({"models": {"brain": {"state": "cached", "inflight": 0, "file": "x.gguf"}, "tiny": {"state": "remote", "inflight": 1, "url": "http://h"}},
                                 "max_loaded": 1, "default_llm": "brain"}).to_string())
                } else if path.starts_with("/api/v1/query_range?") {
                    let vals: Vec<Value> = (0..10).map(|i| json!([1000 + i, format!("{}", i)])).collect();
                    (200, json!({"status": "success", "data": {"resultType": "matrix", "result": [{"metric": {"job": "node"}, "values": vals}]}}).to_string())
                } else if path.starts_with("/api/v1/query?") {
                    (200, json!({"status": "success", "data": {"resultType": "vector", "result": [{"metric": {"__name__": "up", "job": "node"}, "value": [1.0, "1"]}]}}).to_string())
                } else if path == "/v1/rag/status?probe=0" {
                    let dbs: Vec<Value> = (0..40).map(|i| json!({"corpus": format!("n{}.c", i), "ready": true, "path": "/home/x/very/long/path.db", "manifest_sha256": "0".repeat(64)})).collect();
                    (200, json!({"service": "n4rag-serve", "version": "0.9", "ready": 40, "total": 40, "dbs": dbs, "latent": dbs}).to_string())
                } else if path == "/v1/rag/neighbors" {
                    (200, json!({"got": serde_json::from_str::<Value>(&body_in).unwrap_or(Value::Null), "neighbors": []}).to_string())
                } else if path == "/item/0123456789/summary.md" {
                    (200, "# Summary\nAuthorization: Bearer leaked-token\nfine text".to_string())
                } else if path == "/jobs/x" {
                    (404, "{\"error\":\"no job x\"}".to_string())
                } else if path == "/jobs/leaky" {
                    (500, "{\"error\":\"upstream said api_key=sekrit999 Authorization: Bearer abc\"}".to_string())
                } else if path.starts_with("/place?") {
                    (200, json!({"workload": "ask", "decision": "place", "chosen": {"node": "mini_node"}, "ranked": []}).to_string())
                } else {
                    (404, "{}".to_string())
                };
                let ct = if body.starts_with('{') { "application/json" } else { "text/markdown" };
                let resp = format!("HTTP/1.1 {} X\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n{}", code, ct, body.len(), body);
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });
    (port, seen)
}

fn black_hole() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    thread::spawn(move || {
        let mut keep = Vec::new();
        for s in l.incoming().flatten() {
            keep.push(s);
        }
    });
    port
}

fn closed_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

struct Ts {
    srv: Arc<Server>,
    count: PathBuf,
    seen: Seen,
}

fn setup(mode: &str, tweak: impl FnOnce(&mut ServerOptions)) -> Ts {
    let dir = temp_dir(mode);
    let count = dir.join("peer.log");
    let peer = |_: &str| json!(["/bin/sh", [fixture("fake_peer.sh"), mode, count.to_string_lossy()]]);
    let cfg_value = json!({"hub": "workstation", "default_node": "workstation",
                           "peers": {"workstation": peer("workstation"), "gpu_node": peer("gpu_node")}});
    let cfg = Config::from_value(&cfg_value).unwrap();
    let (port, seen) = fake_services();
    let hole = black_hole();
    let closed = closed_port();
    let url = |p: u16| format!("http://127.0.0.1:{}", p);
    let services = json!({
        "hosts": {"workstation": "127.0.0.1", "gpu_node": "127.0.0.1"},
        "timeout_ms": 400,
        "modeld": {"port": port, "nodes": ["workstation"]},
        "endpoints": {"econd": url(port), "prometheus": url(port), "rag": url(port), "archive": url(port),
                      "rustctl": {"url": url(hole), "timeout_ms": 300}, "mesh": url(closed),
                      "alertmanager": url(closed), "intent": url(closed), "station": url(closed)},
        "down_cache_ms": 5000
    });
    let services_path = dir.join("services.json");
    fs::write(&services_path, services.to_string()).unwrap();
    let mut opts = ServerOptions {
        config_path: dir.join("router.json"),
        catalog_cache: dir.join("catalog.json"),
        call_timeout: Duration::from_millis(3000),
        status_timeout: Duration::from_millis(300),
        init_timeout: Duration::from_millis(1500),
        catalog_timeout: Duration::from_millis(500),
        services_config: services_path,
        ..ServerOptions::default()
    };
    tweak(&mut opts);
    fs::write(&opts.config_path, cfg_value.to_string()).unwrap();
    Ts { srv: Server::new(cfg, opts), count, seen }
}

/// (payload, isError)
fn call(ts: &Ts, tool: &str, args: Value) -> (Value, bool) {
    let res = match ts.srv.handle_request(true, "tools/call", &json!({"name": tool, "arguments": args})) {
        HandlerOutcome::Json(v) => v,
        HandlerOutcome::RawResult(raw) => serde_json::from_str(&raw).unwrap(),
        HandlerOutcome::Error { code, message } => panic!("rpc error {} {}", code, message),
        HandlerOutcome::Notification => panic!("notification"),
    };
    let blocks = res["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1, "one text block");
    assert!(res.get("structuredContent").is_none());
    let v: Value = serde_json::from_str(blocks[0]["text"].as_str().unwrap()).unwrap();
    (v, res["isError"] == json!(true))
}

/// tools/call requests the fake peer received.
fn peer_calls(ts: &Ts) -> Vec<Value> {
    fs::read_to_string(&ts.count)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("\"tools/call\""))
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect()
}

#[test]
fn catalog_service_tools_have_honest_annotations() {
    let full = build_core_catalog(&[], &[], None);
    let compact = compact_catalog(&full);
    for name in ["new4_service", "new4_model", "new4_pool", "new4_monitor", "new4_notify", "new4_store", "new4_memory", "new4_act"] {
        for cat in [&full, &compact] {
            let t = cat.iter().find(|t| t["name"] == json!(name)).unwrap_or_else(|| panic!("{} missing", name));
            // new4_model mixes reads with compute that needs an operation_id; new4_act writes.
            let writes = name == "new4_model" || name == "new4_act";
            assert_eq!(t["annotations"]["readOnlyHint"], json!(!writes), "{}", name);
            if writes {
                // new4_act restarts units / expires silences: destructive; compute is not.
                assert_eq!(t["annotations"]["destructiveHint"], json!(name == "new4_act"), "{}", name);
                assert!(t["description"].as_str().unwrap().contains("operation_id"));
            }
            let props = t["inputSchema"]["properties"].as_object().unwrap();
            assert!(!props.contains_key("detail") && !props.contains_key("max_bytes"), "{}: core tools get no injected props", name);
        }
    }
    let mon = compact.iter().find(|t| t["name"] == json!("new4_monitor")).unwrap();
    assert_eq!(mon["inputSchema"]["properties"]["check"]["enum"].as_array().unwrap().len(), 14);
    let ins = server_instructions(true);
    assert!(ins.contains("ro- operation_id") && ins.contains("receipt store") && ins.contains("laptop_node"));
    assert!(ins.contains("new4_act") && ins.contains("shot/thumb/tree/windows") && ins.contains("owner choice"));
}

#[test]
fn native_http_reads_are_reduced() {
    let ts = setup("svc", |_| {});
    let (v, err) = call(&ts, "new4_pool", json!({"action": "board"}));
    assert!(!err, "{}", v);
    assert_eq!(v["src"], json!("http:econd"));
    assert_eq!(v["data"]["nodes"][0], json!({"node": "mini_node", "alive": true, "slots": "1/2", "models": ["tiny"], "warm": ["tiny"]}));
    assert!(v["ms"].is_u64() && v.get("receipt_ref").is_none());

    let (v, _) = call(&ts, "new4_model", json!({"action": "list"}));
    assert_eq!(v["data"]["workstation"]["state"], json!({"cached": ["brain"], "remote": ["tiny"]}));
    assert_eq!(v["data"]["workstation"]["inflight"], json!({"tiny": 1}));
    let (v, err) = call(&ts, "new4_model", json!({"action": "list", "node": "console_node"}));
    assert!(err && v["error"]["class"] == json!("invalid_arguments"), "node outside modeld list");

    let (v, _) = call(&ts, "new4_memory", json!({"action": "rag_status"}));
    assert_eq!(v["data"]["corpora"], json!(40));
    assert!(v["data"].get("dbs").is_none());
    assert!(v.to_string().len() < 600, "{}", v);

    let (v, _) = call(&ts, "new4_memory", json!({"action": "rag_status", "detail": "full"}));
    assert_eq!(v["data"]["dbs"].as_array().unwrap().len(), 40);

    let (v, _) = call(&ts, "new4_monitor", json!({"action": "query", "promql": "up{job=\"node\"}"}));
    assert_eq!(v["data"]["rows"], json!([{"m": "up,job=node", "v": 1}]));
}

#[test]
fn prometheus_range_enforces_min_step_and_timeout() {
    let ts = setup("svc", |_| {});
    let (v, err) = call(&ts, "new4_monitor", json!({"action": "range", "promql": "rate(x[5m])", "minutes": 10080, "step_s": 15}));
    assert!(!err, "{}", v);
    assert_eq!(v["data"]["step_s"], json!(2016));
    assert_eq!(v["data"]["series"][0]["n"], json!(10));
    let seen = ts.seen.lock().unwrap().clone();
    let req = seen.iter().find(|l| l.contains("query_range")).unwrap();
    assert!(req.contains("step=2016") && req.contains("timeout=5s") && req.contains("query=rate%28x%5B5m%5D%29"), "{}", req);
    let q = seen.iter().filter(|l| l.contains("/api/v1/query?")).count();
    assert_eq!(q, 0);
}

#[test]
fn rag_post_body_and_archive_redaction() {
    let ts = setup("svc", |_| {});
    let (v, err) = call(&ts, "new4_memory", json!({"action": "neighbors", "id": "workstation.claude_memory:4113338c", "n": 5, "detail": "full"}));
    assert!(!err, "{}", v);
    assert_eq!(v["data"]["got"], json!({"node_id": "workstation.claude_memory:4113338c", "limit": 5}));
    assert_eq!(v["data"]["untrusted"], json!(true));
    let (v, _) = call(&ts, "new4_memory", json!({"action": "archive_item", "id": "0123456789", "surface": "summary"}));
    let text = v["data"]["text"].as_str().unwrap();
    assert!(text.contains("fine text") && !text.contains("leaked-token"), "{}", text);
    let (v, err) = call(&ts, "new4_pool", json!({"action": "job", "id": "x"}));
    assert!(err);
    assert_eq!(v["error"]["class"], json!("not_found"));
    // Upstream error bodies are redacted like results.
    let (v, err) = call(&ts, "new4_pool", json!({"action": "job", "id": "leaky"}));
    assert!(err);
    assert_eq!(v["error"]["class"], json!("http_error"));
    let s = v.to_string();
    assert!(s.contains("http 500") && !s.contains("sekrit999") && !s.contains("Bearer abc"), "{}", s);
}

#[test]
fn place_is_a_preview_that_never_records() {
    let ts = setup("svc", |_| {});
    let (v, err) = call(&ts, "new4_pool", json!({"action": "place", "workload": "ask"}));
    assert!(!err, "{}", v);
    assert_eq!(v["data"]["decision"], json!("place"));
    let seen = ts.seen.lock().unwrap().clone();
    let req = seen.iter().find(|l| l.contains("/place?")).unwrap();
    // econd appends a ledger row unless record=0.
    assert!(req.starts_with("GET /place?workload=ask&record=0 HTTP/1.1"), "{}", req);
}

#[test]
fn timeouts_and_refusals_map_to_classes_and_down_cache() {
    let ts = setup("svc", |_| {});
    let t0 = Instant::now();
    let (v, err) = call(&ts, "new4_monitor", json!({"action": "runtime"}));
    assert!(err);
    assert_eq!(v["error"]["class"], json!("timeout"), "{}", v);
    assert!(t0.elapsed() < Duration::from_millis(1500));
    // A read timeout on a connected socket is a slow reply, not a down
    // endpoint: the next call tries again instead of answering from cache.
    let t1 = Instant::now();
    let (v, _) = call(&ts, "new4_monitor", json!({"action": "runtime"}));
    assert_eq!(v["error"]["class"], json!("timeout"));
    assert!(v["error"].get("from_cache").is_none(), "{}", v);
    assert!(t1.elapsed() >= Duration::from_millis(250));
    // A refused connection is down: the second call answers from the cache.
    let (v, _) = call(&ts, "new4_monitor", json!({"action": "resources"}));
    assert_eq!(v["error"]["class"], json!("unreachable"), "{}", v);
    assert!(v["error"].get("from_cache").is_none());
    let (v, _) = call(&ts, "new4_monitor", json!({"action": "resources"}));
    assert_eq!(v["error"]["class"], json!("unreachable"));
    assert_eq!(v["error"]["from_cache"], json!(true));
}

#[test]
fn gateway_templates_through_fake_peer() {
    let ts = setup("svc", |_| {});
    let (v, err) = call(&ts, "new4_service", json!({"action": "list"}));
    assert!(!err, "{}", v);
    for node in ["workstation", "gpu_node"] {
        assert_eq!(v["data"][node]["failed"], json!(["n4-rpc"]), "{}", v);
        assert_eq!(v["data"][node]["n"], json!(2));
    }
    let (v, err) = call(&ts, "new4_service", json!({"action": "logs", "node": "gpu_node", "unit": "n4-sentinel", "grep": "ERROR", "n": 5}));
    assert!(!err, "{}", v);
    assert_eq!(v["data"]["matched"], json!(1));
    let line = v["data"]["lines"][0].as_str().unwrap();
    assert!(line.contains("ERROR token=[redacted]") && !line.contains("abc123"), "{}", line);
    assert_eq!(v["src"], json!("gateway:gpu_node"));
    assert_eq!(v["receipt_ref"]["seq"], json!(11));

    let (v, _) = call(&ts, "new4_model", json!({"action": "hib"}));
    assert!(v["data"]["text"].as_str().unwrap().contains("comfy asleep"));
    let (v, err) = call(&ts, "new4_store", json!({"action": "cold", "path": "models"}));
    assert!(err);
    assert_eq!(v["error"]["class"], json!("timeout"));
    // n4store status killed by its timeout keeps the node lines it printed.
    let (v, err) = call(&ts, "new4_store", json!({"action": "status"}));
    assert!(!err, "{}", v);
    assert_eq!(v["data"]["truncated"], json!("timeout"));
    assert!(v["data"]["text"].as_str().unwrap().contains("mini_node"), "{}", v);
    let (v, err) = call(&ts, "new4_store", json!({"action": "where", "path": "foo"}));
    assert!(!err, "{}", v);
    assert_eq!(v["data"], json!({"found": false, "path": "foo"}));

    let calls = peer_calls(&ts);
    let cmds: Vec<(String, String, String)> = calls
        .iter()
        .map(|c| {
            let a = &c["params"]["arguments"];
            assert_eq!(c["params"]["name"], json!("new4_shell_exec"));
            assert!(a["timeout_ms"].as_u64().unwrap() <= 60_000);
            (a["node_id"].as_str().unwrap().into(), a["command"].as_str().unwrap().into(), a["operation_id"].as_str().unwrap().into())
        })
        .collect();
    let logs = cmds.iter().find(|c| c.1.contains("journalctl")).unwrap();
    assert_eq!(logs.0, "gpu_node");
    assert_eq!(logs.1, "LC_ALL=C journalctl --user -u 'n4-sentinel' -n 25 --no-pager -o short-iso");
    assert!(logs.2.starts_with("ro-service-logs-"), "{}", logs.2);
    assert_eq!(cmds.iter().filter(|c| c.1.contains("list-units")).count(), 2);
    assert!(cmds.iter().any(|c| c.1.ends_with("; timeout 20 n4cold ls 'models'") && c.0 == "workstation"));
    let ops: std::collections::HashSet<&String> = cmds.iter().map(|c| &c.2).collect();
    assert_eq!(ops.len(), cmds.len(), "every read gets its own ro- operation_id");
}

#[test]
fn rejected_arguments_never_reach_the_gateway() {
    let ts = setup("svc", |_| {});
    for args in [
        json!({"action": "status", "node": "workstation", "unit": "n4'$(id)'"}),
        json!({"action": "logs", "node": "workstation", "unit": "../n4"}),
        json!({"action": "list", "node": "nowhere"}),
    ] {
        let (v, err) = call(&ts, "new4_service", args);
        assert!(err);
        assert_eq!(v["error"]["class"], json!("invalid_arguments"));
    }
    let (v, _) = call(&ts, "new4_store", json!({"action": "cold", "path": "../../.ssh"}));
    assert_eq!(v["error"]["class"], json!("invalid_arguments"));
    let (v, _) = call(&ts, "new4_monitor", json!({"action": "syscheck", "check": "monitor"}));
    assert_eq!(v["error"]["class"], json!("invalid_arguments"));
    assert!(peer_calls(&ts).is_empty());
}

#[test]
fn peer_timeout_maps_to_timeout_class() {
    let ts = setup("sleep", |o| o.call_timeout = Duration::from_millis(800));
    let (v, err) = call(&ts, "new4_model", json!({"action": "hib"}));
    assert!(err);
    assert_eq!(v["error"]["class"], json!("timeout"), "{}", v);
    assert!(v["error"]["operation_id"].as_str().unwrap().starts_with("ro-model-hib-"));
}

#[test]
fn fabric_status_reports_services_config() {
    let ts = setup("ok", |_| {});
    let res = ts.srv.handle_fabric_status();
    let v: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(v["services_config"]["source"], json!("file"));
    assert!(v["services_config"]["error"].is_null());
    assert!(v["router_version"].as_str().unwrap().ends_with(n4_mcp_core::VERSION));
}

fn outcome_text(o: HandlerOutcome) -> String {
    match o {
        HandlerOutcome::Json(v) => v.to_string(),
        HandlerOutcome::RawResult(s) => s,
        HandlerOutcome::Error { message, .. } => message,
        HandlerOutcome::Notification => String::new(),
    }
}

#[test]
fn ware_free_reads_get_a_core_operation_id_on_the_way_to_the_gateway() {
    let ts = setup("ok", |_| {});
    for (args, want) in [
        (json!({"sel": "phone.ios@server_node", "action": "shot"}), Some("ro-ware-shot-")),
        (json!({"sel": "display@workstation", "action": "windows"}), Some("ro-ware-windows-")),
        (json!({"sel": "phone.android", "action": "tree"}), Some("ro-ware-tree-")),
        (json!({"sel": "phone.ios", "action": "tap", "args": ["1", "2"]}), None),
        (json!({"sel": "camera@workstation", "action": "shot"}), None),
        (json!({"sel": "display", "action": "shot", "operation_id": "caller-op-123"}), Some("caller-op-123")),
    ] {
        let before = peer_calls(&ts).len();
        let res = outcome_text(ts.srv.handle_request(true, "tools/call", &json!({"name": "new4_ware_call", "arguments": args.clone()})));
        let calls = peer_calls(&ts);
        match want {
            Some(prefix) => {
                assert_eq!(calls.len(), before + 1, "{}", args);
                let fwd = &calls[before]["params"];
                assert_eq!(fwd["name"], json!("new4_ware_call"));
                assert!(fwd["arguments"]["operation_id"].as_str().unwrap().starts_with(prefix), "{} -> {}", args, fwd);
            }
            None => {
                // Gated actions without an id are refused in core, in the
                // service error shape, and never reach the gateway.
                assert_eq!(calls.len(), before, "{}", args);
                assert!(res.contains("operation_id_required"), "{}", res);
            }
        }
    }
    // A reused caller id and a caller ro- id are refused before the gateway.
    let before = peer_calls(&ts).len();
    let res = outcome_text(ts.srv.handle_request(true, "tools/call", &json!({"name": "new4_ware_call", "arguments": {"sel": "display", "action": "shot", "operation_id": "caller-op-123"}})));
    assert!(res.contains("duplicate_operation_id"), "{}", res);
    let res = outcome_text(ts.srv.handle_request(true, "tools/call", &json!({"name": "new4_ware_call", "arguments": {"sel": "display", "action": "windows", "operation_id": "ro-ware-windows-fake1"}})));
    assert!(res.contains("invalid_arguments"), "{}", res);
    assert_eq!(peer_calls(&ts).len(), before);
}

#[test]
fn act_through_the_server_uses_client_sender_and_state_dir_rate_file() {
    let ts = setup("svc", |_| {});
    let _ = ts.srv.handle_request(true, "initialize", &json!({"protocolVersion": "2025-11-25", "clientInfo": {"name": "codex cli;rm", "version": "1"}}));
    let (v, err) = call(&ts, "new4_act", json!({"what": "help"}));
    assert!(!err && v["data"]["what"]["unit.restart"].is_string(), "{}", v);
    assert!(peer_calls(&ts).is_empty(), "help is answered by core");
    let (v, err) = call(&ts, "new4_act", json!({"what": "notify.publish", "args": {"message": "x"}}));
    assert!(err);
    assert_eq!(v["error"]["class"], json!("operation_id_required"));
    // server_node is not a peer in this setup: unroutable, nothing sent, budget released.
    let (v, err) = call(&ts, "new4_act", json!({"what": "notify.publish", "operation_id": "srv-pub-1", "args": {"message": "x"}}));
    assert!(err, "{}", v);
    assert_eq!(v["error"]["sent"], json!(false), "{}", v);
    // sentinel restart idle check goes to gpu_node with a core ro- id; the fake
    // stdout has no now= line, so the restart is refused.
    let (v, err) = call(&ts, "new4_act", json!({"what": "unit.restart", "node": "gpu_node", "operation_id": "srv-restart-1", "args": {"unit": "n4-sentinel"}}));
    assert!(err);
    assert_eq!(v["error"]["class"], json!("precondition_failed"), "{}", v);
    let calls = peer_calls(&ts);
    assert_eq!(calls.len(), 1);
    assert!(calls[0]["params"]["arguments"]["operation_id"].as_str().unwrap().starts_with("ro-act-sentinel-idle-"));
    let (v, err) = call(&ts, "new4_act", json!({"what": "unit.restart", "node": "gpu_node", "operation_id": "srv-restart-2", "args": {"unit": "n4-worker"}}));
    assert!(!err, "{}", v);
    let calls = peer_calls(&ts);
    let a = &calls[1]["params"]["arguments"];
    assert_eq!(a["operation_id"], json!("srv-restart-2"));
    assert!(a["command"].as_str().unwrap().starts_with("u='n4-worker'; "));
    // The sender label is sanitized from clientInfo.
    let ctx_label = n4_mcp_core::services::sender_label("codex cli;rm", "workstation");
    assert_eq!(ctx_label, "agent:codexclirm@workstation");
}
