use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use n4_mcp_core::compact::{shape_result, DetailMode, ShapeOpts};
use n4_mcp_core::config::Config;
use n4_mcp_core::server::{HandlerOutcome, Server, ServerOptions};

/// Compact results carry one copy (text JSON); full results also carry
/// structuredContent. Tests read the payload either way.
fn payload(v: &Value) -> Value {
    n4_mcp_core::compact::result_payload(v).unwrap_or(Value::Null)
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn fixture_path(name: &str) -> String {
    format!("{}/tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), name)
}

fn temp_dir(tag: &str) -> PathBuf {
    let base = if std::path::Path::new("/home/user/.cache/opencode-tmp/opencode").is_dir() {
        PathBuf::from("/home/user/.cache/opencode-tmp/opencode")
    } else {
        std::env::temp_dir()
    };
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = base.join(format!("n4-mcp-core-test-{}-{}-{}", std::process::id(), tag, n));
    let _ = fs::create_dir_all(&dir);
    dir
}

struct TestServer {
    srv: Arc<Server>,
    count: PathBuf,
    dir: PathBuf,
}

impl TestServer {
    fn new(
        mode: &str,
        tweak: impl FnOnce(&mut ServerOptions),
    ) -> TestServer {
        let dir = temp_dir(mode);
        let count = dir.join("count.log");
        let script = fixture_path("fake_peer.sh");
        let cfg_value = json!({
            "hub": "workstation",
            "default_node": "workstation",
            "peers": {
                "workstation": ["/bin/sh", [script, mode, count.to_string_lossy()]]
            }
        });
        let cfg = Config::from_value(&cfg_value).expect("valid test config");
        let mut opts = ServerOptions {
            config_path: dir.join("router.json"),
            catalog_cache: dir.join("catalog.json"),
            call_timeout: Duration::from_millis(2000),
            status_timeout: Duration::from_millis(300),
            init_timeout: Duration::from_millis(1000),
            catalog_timeout: Duration::from_millis(500),
            breaker_base: Duration::from_millis(200),
            breaker_max: Duration::from_millis(800),
            ..ServerOptions::default()
        };
        tweak(&mut opts);
        fs::write(&opts.config_path, cfg_value.to_string()).unwrap();
        let srv = Server::new(cfg, opts);
        TestServer { srv, count, dir }
    }

    fn count_of(&self, needle: &str) -> usize {
        fs::read_to_string(&self.count)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains(needle))
            .count()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.srv.peers.shutdown();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn call_tool(srv: &Arc<Server>, tool: &str, args: Value) -> Value {
    let params = json!({"name": tool, "arguments": args});
    match srv.handle_request(true, "tools/call", &params) {
        HandlerOutcome::Json(v) => v,
        HandlerOutcome::RawResult(raw) => serde_json::from_str(&raw).unwrap_or(Value::Null),
        HandlerOutcome::Error { code, message } => {
            panic!("unexpected rpc error {} {}", code, message)
        }
        HandlerOutcome::Notification => panic!("unexpected notification outcome"),
    }
}

fn error_from_result(res: &Value) -> Value {
    let text = res
        .pointer("/content/0/text")
        .and_then(|t| t.as_str())
        .unwrap_or("");
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("error").cloned())
        .unwrap_or(Value::Null)
}

#[test]
fn selftest_passes_offline() {
    let msg = n4_mcp_core::selftest::run().expect("selftest");
    assert!(msg.contains("checks passed"), "{}", msg);
}

#[test]
fn compact_real_shell_exec_fixture() {
    let raw = fs::read_to_string(fixture_path("shell_exec_w2_result.json")).unwrap();
    let fixture: Value = serde_json::from_str(&raw).unwrap();
    let opts = ShapeOpts {
        mode: DetailMode::Compact,
        max_bytes: 16_384,
        tool: "new4_shell_exec",
        node: "workstation",
        operation_id: Some("bench-eff-mxsqx9x7fa228b-W2-0"),
    };
    let shaped = shape_result(&fixture, &opts);
    assert!(shaped.get("structuredContent").is_none(), "compact: one carrier");
    let sc = &payload(&shaped);
    assert_eq!(sc["ok"], json!(true));
    assert!(sc.get("receipt").is_none());
    assert_eq!(
        sc["receipt_ref"],
        json!({
            "node":"workstation",
            "seq":7824,
            "op":"bench-eff-mxsqx9x7fa228b-W2-0",
            "h":"1db88ad868ef"
        })
    );
    let text = shaped.pointer("/content/0/text").unwrap().as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), sc.clone());
    // Size reduction vs the 1196-byte baseline result.
    let compact_bytes = shaped.to_string().len();
    assert!(compact_bytes < 900, "compact result was {} bytes", compact_bytes);
    let full = shape_result(&fixture, &ShapeOpts { mode: DetailMode::Full, ..opts });
    assert_eq!(full, fixture);
}

#[test]
fn truncation_malformed_and_image_passthrough() {
    let big = format!("{}{}", "x".repeat(3000), "y".repeat(3000));
    let env = json!({
        "content": [{"type":"text","text": json!({
            "ok": true,
            "data": {"stdout": big, "stderr": "", "exit_code": 0},
            "receipt": {"seq": 3, "node_id": "workstation", "operation_id": "op-trunc-1", "hash": "abcdef0123456789"}
        }).to_string()}],
        "isError": false
    });
    let res = shape_result(
        &env,
        &ShapeOpts {
            mode: DetailMode::Compact,
            max_bytes: 512,
            tool: "new4_shell_exec",
            node: "workstation",
            operation_id: Some("op-trunc-1"),
        },
    );
    assert!(res.get("structuredContent").is_none(), "compact: one carrier");
    let sc = &payload(&res);
    assert_eq!(sc["data"]["truncated"]["stdout"]["total"], json!(6000));
    assert_eq!(sc["data"]["truncated"]["stdout"]["kept"], json!(512));
    let out = sc["data"]["stdout"].as_str().unwrap();
    assert!(out.starts_with("xxx"));
    assert!(out.ends_with("yyy"));
    assert!(out.contains("new4_operation_receipt"));

    let bad = json!({"content":[{"type":"text","text":"{broken json"}],"isError":false});
    let bad_opts = ShapeOpts {
        mode: DetailMode::Compact,
        max_bytes: 16_384,
        tool: "new4_file_read",
        node: "workstation",
        operation_id: None,
    };
    assert_eq!(shape_result(&bad, &bad_opts), bad);

    let img = json!({
        "content": [
            {"type":"text","text": json!({"ok":true,"data":{"width":10,"height":20},"receipt":{"seq":4,"node_id":"gpu_node","hash":"0123456789abcdef"}}).to_string()},
            {"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}
        ],
        "isError": false
    });
    let img_out = shape_result(
        &img,
        &ShapeOpts {
            mode: DetailMode::Compact,
            max_bytes: 16_384,
            tool: "new4_capture",
            node: "gpu_node",
            operation_id: None,
        },
    );
    assert_eq!(img_out["content"][1], img["content"][1]);
    assert!(img_out.get("structuredContent").is_none());
    assert_eq!(payload(&img_out)["receipt_ref"]["h"], json!("0123456789ab"));
}

#[test]
fn receipt_missing_maps_to_found_false() {
    let ts = TestServer::new("receipt_missing", |_| {});
    let res = call_tool(
        &ts.srv,
        "new4_operation_receipt",
        json!({"node_id":"workstation","operation_id":"bench-eff-unknown-1"}),
    );
    assert_eq!(res["isError"], json!(false));
    assert_eq!(
        payload(&res),
        json!({"found":false,"operation_id":"bench-eff-unknown-1","node":"workstation"})
    );
}

#[test]
fn circuit_breaker_fast_fail_backoff_and_status_cache() {
    let ts = TestServer::new("exit_on_call", |o| {
        o.breaker_base = Duration::from_millis(150);
        o.breaker_max = Duration::from_millis(600);
    });
    let args = json!({"node_id":"workstation","command":"uptime","operation_id":"op-brk-1"});
    // First call reaches the peer, which then dies: delivered, outcome unknown,
    // no retry invitation (regression: used to look exactly like a not-sent
    // breaker fast-fail with retry_after_ms).
    let r1 = call_tool(&ts.srv, "new4_shell_exec", args.clone());
    assert_eq!(r1["isError"], json!(true));
    let e1 = error_from_result(&r1);
    assert_eq!(e1["class"], json!("unreachable"));
    assert_eq!(e1["node"], json!("workstation"));
    assert_eq!(e1["sent"], json!(true));
    assert_eq!(e1["outcome"], json!("unknown"));
    assert_eq!(e1["operation_id"], json!("op-brk-1"));
    assert!(e1.get("retry_after_ms").is_none(), "{}", e1);

    // Second call: breaker open, fails fast, provably not sent.
    let t0 = Instant::now();
    let r2 = call_tool(&ts.srv, "new4_shell_exec", args.clone());
    let fast_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(r2["isError"], json!(true));
    let e2 = error_from_result(&r2);
    assert_eq!(e2["class"], json!("unreachable"));
    assert!(e2.get("outcome").is_none(), "{}", e2);
    let retry2 = e2["retry_after_ms"].as_u64().unwrap();
    assert!(retry2 >= 100 && retry2 <= 150, "retry2={}", retry2);
    assert!(fast_ms < 5.0, "fast fail took {} ms", fast_ms);
    assert_eq!(ts.count_of("\"method\":\"initialize\""), 1);
    assert_eq!(ts.count_of("\"method\":\"tools/call\""), 1);

    // fabric_status must report cached down without spawning the peer.
    let status = call_tool(&ts.srv, "new4_fabric_status", json!({}));
    assert!(status.get("structuredContent").is_none(), "compact: one carrier");
    let sc = &payload(&status);
    let node = &sc["nodes"][0];
    assert_eq!(node["node"], json!("workstation"));
    assert_eq!(node["state"], json!("down"));
    assert!(node.get("since").is_some());
    assert!(node.get("age_ms").is_some());
    assert_eq!(ts.count_of("\"method\":\"initialize\""), 1);

    // After the backoff elapses, a retry is attempted and backoff doubles.
    std::thread::sleep(Duration::from_millis(180));
    let r3 = call_tool(&ts.srv, "new4_shell_exec", args.clone());
    assert_eq!(error_from_result(&r3)["outcome"], json!("unknown"));
    assert_eq!(ts.count_of("\"method\":\"initialize\""), 2);
    let r4 = call_tool(&ts.srv, "new4_shell_exec", args);
    let e4 = error_from_result(&r4);
    assert_eq!(e4["class"], json!("unreachable"));
    let retry4 = e4["retry_after_ms"].as_u64().unwrap();
    assert!(retry4 > 150 && retry4 <= 300, "retry4={}", retry4);
    assert_eq!(ts.count_of("\"method\":\"tools/call\""), 2);
}

#[test]
fn slow_cold_start_is_not_killed_by_short_status_probe() {
    // Regression: a status probe (300 ms) used to cut the peer's initialize short,
    // kill it and mark it down for a full backoff although it was only slow.
    let ts = TestServer::new("slow_init", |o| {
        o.init_timeout = Duration::from_millis(3000);
        o.call_timeout = Duration::from_millis(3000);
    });
    let t0 = Instant::now();
    let status = call_tool(&ts.srv, "new4_fabric_status", json!({}));
    assert!(t0.elapsed() < Duration::from_millis(900), "status took {:?}", t0.elapsed());
    let status_p = payload(&status);
    let node = &status_p["nodes"][0];
    assert_eq!(node["state"], json!("unknown"), "{}", node);
    assert_eq!(node["error"], json!("peer_starting"));
    assert!(node.get("observed_at").is_some());
    // The handshake keeps running; a direct new4_node_status waits for it with the
    // call timeout (not the 300 ms probe budget) and succeeds on the same child.
    let res = call_tool(&ts.srv, "new4_node_status", json!({"node_id":"workstation"}));
    assert_eq!(res["isError"], json!(false), "{}", res);
    assert_eq!(ts.count_of("\"method\":\"initialize\""), 1);
    let status2 = call_tool(&ts.srv, "new4_fabric_status", json!({}));
    let status2_p = payload(&status2);
    let node2 = &status2_p["nodes"][0];
    assert_eq!(node2["state"], json!("up"), "{}", node2);
    assert_eq!(node2["process_starts"], json!(1));
}

#[test]
fn timeout_on_mutating_call_is_outcome_unknown_and_not_replayed() {
    let ts = TestServer::new("sleep", |o| {
        o.call_timeout = Duration::from_millis(150);
        o.init_timeout = Duration::from_millis(500);
    });
    let args = json!({"node_id":"workstation","command":"sleep 9","operation_id":"op-timeout-1"});
    let t0 = Instant::now();
    let res = call_tool(&ts.srv, "new4_shell_exec", args);
    let elapsed = t0.elapsed();
    assert!(elapsed < Duration::from_millis(1200), "took {:?}", elapsed);
    assert_eq!(res["isError"], json!(true));
    let err = error_from_result(&res);
    assert_eq!(err["class"], json!("timeout"));
    assert_eq!(err["node"], json!("workstation"));
    assert_eq!(err["outcome"], json!("unknown"));
    assert_eq!(err["operation_id"], json!("op-timeout-1"));
    assert_eq!(ts.count_of("\"method\":\"tools/call\""), 1);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(ts.count_of("\"method\":\"tools/call\""), 1);
}

#[test]
fn fleet_batch_uses_read_only_checks() {
    let ts = TestServer::new("fleet", |_| {});
    let res = call_tool(&ts.srv, "new4_fleet", json!({"nodes":["workstation"]}));
    assert_eq!(res["isError"], json!(false));
    assert!(res.get("structuredContent").is_none(), "compact: one carrier");
    let sc = &payload(&res);
    assert_eq!(sc["summary"]["total"], json!(1));
    assert_eq!(sc["summary"]["up"], json!(1));
    assert_eq!(sc["nodes"][0]["node"], json!("workstation"));
    assert_eq!(sc["nodes"][0]["state"], json!("up"));
    assert_eq!(sc["nodes"][0]["data"]["connected"], json!(true));
    assert_eq!(sc["nodes"][0]["receipt_ref"]["h"], json!("0123456789ab"));
    let text = res.pointer("/content/0/text").unwrap().as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), sc.clone());

    let bad = call_tool(&ts.srv, "new4_fleet", json!({"checks":["shell"]}));
    assert_eq!(bad["isError"], json!(true));
    assert_eq!(error_from_result(&bad)["class"], json!("invalid_arguments"));
}

#[test]
fn fleet_partial_batch_reports_down_node_without_failing_batch() {
    let dir = temp_dir("fleet_partial");
    let script = fixture_path("fake_peer.sh");
    let cfg_value = json!({
        "hub": "workstation",
        "default_node": "workstation",
        "peers": {
            "workstation": ["/bin/sh", [script, "fleet", ""]],
            "console_node": ["/bin/sh", [script, "exit_on_call", ""]]
        }
    });
    let cfg = Config::from_value(&cfg_value).expect("valid test config");
    let opts = ServerOptions {
        config_path: dir.join("router.json"),
        catalog_cache: dir.join("catalog.json"),
        call_timeout: Duration::from_millis(2000),
        status_timeout: Duration::from_millis(500),
        init_timeout: Duration::from_millis(1000),
        catalog_timeout: Duration::from_millis(500),
        breaker_base: Duration::from_millis(200),
        breaker_max: Duration::from_millis(800),
        ..ServerOptions::default()
    };
    fs::write(&opts.config_path, cfg_value.to_string()).unwrap();
    let srv = Server::new(cfg, opts);
    let res = call_tool(
        &srv,
        "new4_fleet",
        json!({"nodes":["workstation","console_node"]}),
    );
    assert!(res.get("structuredContent").is_none(), "compact: one carrier");
    let sc = &payload(&res);
    assert_eq!(sc["summary"]["total"], json!(2));
    assert_eq!(sc["summary"]["up"], json!(1));
    assert_eq!(sc["summary"]["down"], json!(1));
    let nodes = sc["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["node"], json!("workstation"));
    assert_eq!(nodes[0]["state"], json!("up"));
    assert_eq!(nodes[0]["data"]["connected"], json!(true));
    assert_eq!(nodes[0]["data"]["hostname"], json!("h1"));
    assert_eq!(nodes[0]["receipt_ref"]["h"], json!("0123456789ab"));
    assert_eq!(nodes[1]["node"], json!("console_node"));
    assert_eq!(nodes[1]["state"], json!("down"));
    assert!(nodes[1].get("error").is_some());
    srv.peers.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn encode_response_echoes_string_and_number_ids_exactly() {
    let outcome = HandlerOutcome::Json(json!({}));
    let s = Server::encode_response(&json!("abc"), &outcome).unwrap();
    assert_eq!(s, "{\"jsonrpc\":\"2.0\",\"id\":\"abc\",\"result\":{}}");
    let n = Server::encode_response(&json!(42), &outcome).unwrap();
    assert_eq!(n, "{\"jsonrpc\":\"2.0\",\"id\":42,\"result\":{}}");
    let raw = HandlerOutcome::RawResult("{\"content\":[], \"isError\":false}".into());
    let r = Server::encode_response(&json!(7), &raw).unwrap();
    assert_eq!(r, "{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"content\":[], \"isError\":false}}");
}

#[test]
fn spawned_binary_speaks_stdio_and_echoes_ids() {
    let dir = temp_dir("spawn");
    let script = fixture_path("fake_peer.sh");
    let cfg_value = json!({
        "hub": "workstation",
        "default_node": "workstation",
        "peers": {"workstation": ["/bin/sh", [script, "ok", ""]]}
    });
    let cfg_path = dir.join("router.json");
    fs::write(&cfg_path, cfg_value.to_string()).unwrap();
    let bin = env!("CARGO_BIN_EXE_n4-mcp-core");
    let mut child = Command::new(bin)
        .args(["--config", cfg_path.to_str().unwrap(), "--catalog", "compact"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn binary");
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        let lines = [
            json!({"jsonrpc":"2.0","id":"init-1","method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":42,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":"abc","method":"tools/call","params":{"name":"new4_shell_exec","arguments":{"node_id":"workstation","command":"uptime","operation_id":"op-spawn-1"}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"server/discover","params":{}}),
        ];
        for l in lines {
            writeln!(stdin, "{}", l).unwrap();
        }
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().expect("wait binary");
    let _ = fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let responses: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("json line"))
        .collect();
    assert_eq!(responses.len(), 4, "stdout: {}", stdout);
    let by_id = |want: &Value| -> Value {
        responses
            .iter()
            .find(|r| r.get("id") == Some(want))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let init = by_id(&json!("init-1"));
    assert_eq!(init["result"]["protocolVersion"], json!("2025-11-25"));
    assert_eq!(init["result"]["serverInfo"]["name"], json!("n4-mcp-core"));
    assert!(init["result"].get("instructions").is_some());
    assert_eq!(by_id(&json!(42))["result"], json!({}));
    let call = by_id(&json!("abc"));
    assert_eq!(call["result"]["isError"], json!(false));
    assert!(call["result"].get("structuredContent").is_none(), "compact: one carrier");
    let call_p = payload(&call["result"]);
    assert_eq!(call_p["ok"], json!(true));
    assert_eq!(call_p["receipt_ref"]["h"], json!("abcdef012345"));
    let discover = by_id(&json!(7));
    assert_eq!(discover["error"]["code"], json!(-32601));
}

/// Compact catalog over the live router catalog (results/baseline-tools-list.json) must keep
/// every safety fact (read-only vs mutating, operation_id, lease, fresh capture) and the
/// new4_ware_call action grammar (its `action` is a free string).
#[test]
fn compact_catalog_preserves_safety_facts_and_ware_actions() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../results/baseline-tools-list.json");
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return,
    };
    let v: Value = serde_json::from_str(&raw).unwrap();
    let full = v["result"]["tools"].as_array().unwrap().clone();
    let compact = n4_mcp_core::catalog::compact_catalog(&full);
    assert_eq!(compact.len(), full.len(), "compact drops no tool (new4_xdotool kept since 0.2.3)");
    for t in &compact {
        let name = t["name"].as_str().unwrap();
        let d = t["description"].as_str().unwrap_or("");
        let req: Vec<&str> = t["inputSchema"]["required"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        match t["annotations"]["readOnlyHint"].as_bool() {
            Some(true) => assert!(d.starts_with("Read-only"), "{}: {}", name, d),
            Some(false) => assert!(d.starts_with("Mutating"), "{}: {}", name, d),
            None => {}
        }
        if req.contains(&"operation_id") || t["inputSchema"]["properties"].get("operation_id").is_some() {
            assert!(d.contains("operation_id"), "{}: {}", name, d);
        }
        if req.contains(&"lease_id") {
            assert!(d.contains("lease"), "{}: {}", name, d);
        }
        if req.contains(&"sight_id") {
            assert!(d.contains("fresh capture"), "{}: {}", name, d);
        }
    }
    let ware = compact.iter().find(|t| t["name"] == "new4_ware_call").unwrap();
    let d = ware["description"].as_str().unwrap();
    for needle in ["Actions by kind", "vhid", "dom (the node's headless browser)", "phone.ios", "kdeconnect"] {
        assert!(d.contains(needle), "ware_call compact lost {:?}: {}", needle, d);
    }
}

#[test]
fn log_summary_caps_nested_strings_and_omits_file_content() {
    use n4_mcp_core::util::log_args_summary;
    let long = "x".repeat(300);
    let s = log_args_summary("new4_ware_call", &json!({"sel": "vhid", "action": "type", "args": [long.clone()]}));
    assert!(s.len() < 200, "{}", s);
    let w = log_args_summary("new4_file_write", &json!({"uri": "u", "content": long}));
    assert!(w.contains("<300 chars>") && !w.contains("xxxx"), "{}", w);
    // Regression: typed text and capability handles must never reach logs.
    let k = log_args_summary(
        "new4_input_keyboard",
        &json!({"node_id": "workstation", "action": "type", "text": "hunter2-secret-password",
                "lease_id": "lease-abc", "sight_id": "sight-xyz", "operation_id": "bench-eff-k1"}),
    );
    for secret in ["hunter2", "lease-abc", "sight-xyz"] {
        assert!(!k.contains(secret), "{} leaked: {}", secret, k);
    }
    assert!(k.contains("workstation") && k.contains("bench-eff-k1") && k.contains("\"type\""), "{}", k);
    let sh = log_args_summary("new4_shell_exec", &json!({"command": "echo topsecret", "node_id": "gpu_node"}));
    assert!(!sh.contains("topsecret"), "{}", sh);
    let ware = log_args_summary("new4_ware_call", &json!({"sel": "dom@gpu_node", "action": "js", "args": ["document.cookie"]}));
    assert!(!ware.contains("cookie") && ware.contains("dom@gpu_node"), "{}", ware);
}

#[test]
fn reprobe_of_down_peer_waits_bounded_and_reports_down() {
    // Regression (live 12-18): an offline node cost every new4_fleet the full ssh
    // ConnectTimeout once its backoff expired. A re-probe now waits at most
    // reprobe_wait and reports the node down (not sent) while the probe continues.
    let ts = TestServer::new("exit_first_slow", |o| {
        o.breaker_base = Duration::from_millis(100);
        o.breaker_max = Duration::from_millis(100);
        o.init_timeout = Duration::from_millis(6000);
        o.call_timeout = Duration::from_millis(6000);
        o.reprobe_wait = Duration::from_millis(400);
    });
    let a = json!({"node_id":"workstation"});
    let r1 = call_tool(&ts.srv, "new4_node_status", a.clone());
    assert_eq!(r1["isError"], json!(true), "{}", r1);
    std::thread::sleep(Duration::from_millis(200)); // backoff expires
    let t0 = Instant::now();
    let r2 = call_tool(&ts.srv, "new4_node_status", a);
    let el = t0.elapsed();
    assert!(el < Duration::from_millis(1500), "re-probe waited {:?}", el);
    assert_eq!(r2["isError"], json!(true), "{}", r2);
    let e2 = error_from_result(&r2);
    assert_eq!(e2["class"], json!("unreachable"), "{}", e2);
    assert!(e2.get("outcome").is_none(), "must be not-sent: {}", e2);
    assert!(e2.to_string().contains("re-probe running"), "{}", e2);
}

/// 0.2.3 review: the compact driver descriptions state each tool's own action set
/// (kdotool reads need no lease; dotool runs through stdin without dotoold; no shared-schema claim).
#[test]
fn compact_driver_descriptions_state_own_action_sets() {
    use n4_mcp_core::catalog::{compact_description, server_instructions};
    let k = compact_description("new4_kdotool").unwrap();
    for read in ["status", "search", "getactivewindow", "getwindowname", "getmouselocation", "get_num_desktops"] {
        let ro = &k[k.find("Read-only, no lease").expect("kdotool read list")..k.find("windowactivate").unwrap()];
        assert!(ro.contains(read), "kdotool read-only list lacks {}: {}", read, k);
    }
    assert!(k.contains("windowclose") || k.contains("/close/"), "{}", k);
    assert!(!k.contains("move windows") && !k.contains("status/search read-only"), "{}", k);
    assert!(k.contains("no pointer/type/key") && k.contains("window_not_found"), "{}", k);
    let d = compact_description("new4_dotool").unwrap();
    assert!(d.contains("stdin") && d.contains("no dotoold") && d.contains("middle"), "{}", d);
    assert!(!d.contains("pointer"), "dotool has no pointer action: {}", d);
    for t in [k, d] {
        assert!(t.starts_with("Mutating") && t.contains("lease") && t.contains("fresh capture") && t.contains("operation_id"), "{}", t);
    }
    let i = server_instructions(true);
    assert!(i.contains("each with its own schema") && !i.contains("same schema") && !i.contains("share the") && !i.contains("one schema"), "{}", i);
}
