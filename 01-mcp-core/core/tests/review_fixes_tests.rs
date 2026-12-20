//! Regression tests for the 0.1.2 review findings.
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use n4_mcp_core::compact::{shape_result, DetailMode, ShapeOpts};
use n4_mcp_core::config::Config;
use n4_mcp_core::server::{
    delegate_config_value, HandlerOutcome, Server, ServerOptions, DEFAULT_CONFIG,
};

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
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("n4-mcp-core-rf-{}-{}-{}", std::process::id(), tag, n));
    let _ = fs::create_dir_all(&dir);
    dir
}

struct TestServer {
    srv: Arc<Server>,
    count: PathBuf,
    dir: PathBuf,
}

impl TestServer {
    fn new(mode: &str, tweak: impl FnOnce(&mut ServerOptions)) -> TestServer {
        let dir = temp_dir(mode);
        let count = dir.join("count.log");
        let cfg_value = json!({
            "hub": "workstation",
            "default_node": "workstation",
            "peers": {"workstation": ["/bin/sh", [fixture_path("fake_peer.sh"), mode, count.to_string_lossy()]]}
        });
        let cfg = Config::from_value(&cfg_value).expect("valid test config");
        let mut opts = ServerOptions {
            config_path: dir.join("router.json"),
            catalog_cache: dir.join("state").join("catalog.json"),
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
        TestServer { srv: Server::new(cfg, opts), count, dir }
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
        HandlerOutcome::Error { code, message } => panic!("unexpected rpc error {} {}", code, message),
        HandlerOutcome::Notification => panic!("unexpected notification outcome"),
    }
}

fn tools_list_names(srv: &Arc<Server>) -> Vec<String> {
    match srv.handle_request(true, "tools/list", &json!({})) {
        HandlerOutcome::Json(v) => v["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect(),
        _ => panic!("tools/list did not return json"),
    }
}

fn error_from_result(res: &Value) -> Value {
    let text = res.pointer("/content/0/text").and_then(|t| t.as_str()).unwrap_or("");
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("error").cloned())
        .unwrap_or(Value::Null)
}

fn node_available() -> bool {
    Command::new("node").arg("--version").stdout(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

// Finding: peer dies after a mutating call was written -> outcome unknown.
#[test]
fn peer_lost_after_write_reports_outcome_unknown_not_retry() {
    let ts = TestServer::new("exit_on_call", |_| {});
    let res = call_tool(
        &ts.srv,
        "new4_shell_exec",
        json!({"node_id":"workstation","command":"true","operation_id":"bench-eff-x1"}),
    );
    let e = error_from_result(&res);
    assert_eq!(e["class"], json!("unreachable"), "{}", e);
    assert_eq!(e["sent"], json!(true));
    assert_eq!(e["outcome"], json!("unknown"));
    assert_eq!(e["operation_id"], json!("bench-eff-x1"));
    assert!(e.get("retry_after_ms").is_none());
    assert!(e["message"].as_str().unwrap().contains("new4_operation_receipt"));
    assert_eq!(ts.count_of("\"method\":\"tools/call\""), 1);
    // A read-only call lost the same way is marked sent but carries no outcome.
    std::thread::sleep(Duration::from_millis(250));
    let ro = call_tool(&ts.srv, "new4_node_status", json!({"node_id":"workstation"}));
    let e2 = error_from_result(&ro);
    assert_eq!(e2["sent"], json!(true), "{}", e2);
    assert!(e2.get("outcome").is_none());
}

// Findings: delegate must not use the production router config/cache; and a
// delegated mutating call lost mid-flight is outcome unknown.
#[test]
fn delegate_uses_isolated_config_and_reports_lost_calls() {
    let ts = TestServer::new("ok", |o| {
        o.router_js = PathBuf::from(fixture_path("fake_router.mjs"));
    });
    let path = ts.srv.delegate_config_path();
    assert_ne!(path, PathBuf::from(DEFAULT_CONFIG));
    assert_eq!(path.parent(), ts.srv.opts.catalog_cache.parent());
    let v = delegate_config_value(&ts.srv.cfg);
    assert!(v.get("catalog_cache").is_none() && v.get("catalog_seed").is_none(), "{}", v);
    assert_eq!(v["peers"], json!({}));
    if !node_available() {
        eprintln!("skip live delegate part: node not available");
        return;
    }
    let res = call_tool(&ts.srv, "new4_rag_search", json!({"query":"x"}));
    assert_eq!(res["isError"], json!(false), "{}", res);
    let text: Value = serde_json::from_str(res.pointer("/content/0/text").unwrap().as_str().unwrap()).unwrap();
    assert_eq!(text["config_path"], json!(path.to_string_lossy()));
    let started_with: Value = serde_json::from_str(text["config"].as_str().unwrap()).unwrap();
    assert_eq!(started_with["peers"], json!({}));
    assert!(started_with.get("catalog_cache").is_none());
    let prod_cache = "/home/user/.local/share/new4/fabric/state/catalog.json";
    assert!(!text["config"].as_str().unwrap().contains(prod_cache));

    let lost = call_tool(
        &ts.srv,
        "new4_android_input",
        json!({"device":"android_phone","action":"tap","operation_id":"bench-eff-d1"}),
    );
    let e = error_from_result(&lost);
    assert_eq!(e["node"], json!("delegate"), "{}", e);
    assert_eq!(e["sent"], json!(true));
    assert_eq!(e["outcome"], json!("unknown"));
    assert_eq!(e["operation_id"], json!("bench-eff-d1"));
    assert!(e.get("retry_after_ms").is_none());
}

// Finding: a peer that stops reading must not block callers past the deadline.
#[test]
fn stalled_peer_write_times_out_and_frees_the_node() {
    let ts = TestServer::new("stall", |o| {
        o.call_timeout = Duration::from_millis(1000);
    });
    // Cold start first so initialize is answered before the stall.
    let warm = call_tool(&ts.srv, "new4_node_status", json!({"node_id":"workstation"}));
    let _ = warm;
    let big = "x".repeat(1024 * 1024);
    let t0 = Instant::now();
    let res = call_tool(
        &ts.srv,
        "new4_file_write",
        json!({"uri":"new4://owner/workstation/file/work/a.txt","content":big,"operation_id":"bench-eff-stall"}),
    );
    let took = t0.elapsed();
    assert!(took < Duration::from_millis(2500), "stalled write took {:?}", took);
    let e = error_from_result(&res);
    assert_eq!(e["class"], json!("timeout"), "{}", e);
    assert_eq!(e["outcome"], json!("unknown"));
    assert_eq!(e["operation_id"], json!("bench-eff-stall"));
    let t1 = Instant::now();
    let st = call_tool(&ts.srv, "new4_node_status", json!({"node_id":"workstation"}));
    assert!(t1.elapsed() < Duration::from_millis(500), "status after stall took {:?}", t1.elapsed());
    assert_eq!(st["isError"], json!(true));
}

// Finding: a second tools/list during a cold refresh must wait for it.
#[test]
fn concurrent_cold_tools_list_waits_for_running_refresh() {
    let ts = TestServer::new("slow_tools", |o| {
        o.catalog_timeout = Duration::from_millis(3000);
    });
    let s1 = ts.srv.clone();
    let a = std::thread::spawn(move || tools_list_names(&s1));
    std::thread::sleep(Duration::from_millis(200));
    let b = tools_list_names(&ts.srv);
    let a = a.join().unwrap();
    for names in [&a, &b] {
        assert!(names.contains(&"new4_shell_exec".to_string()), "{:?}", names);
        assert!(names.contains(&"new4_node_status".to_string()), "{:?}", names);
    }
    assert_eq!(ts.count_of("\"method\":\"tools/list\""), 1);
}

// Finding: listChanged is advertised, so a catalog change must be announced.
#[test]
fn catalog_change_emits_list_changed_once() {
    let ts = TestServer::new("tools", |_| {});
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    ts.srv.set_list_changed_notifier(Arc::new(move || {
        h.fetch_add(1, Ordering::SeqCst);
    }));
    let names = tools_list_names(&ts.srv);
    assert!(names.contains(&"new4_shell_exec".to_string()));
    assert_eq!(hits.load(Ordering::SeqCst), 1, "cold refresh changed the catalog");
    // Background refresh with an identical catalog: no further notification.
    let _ = tools_list_names(&ts.srv);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(ts.count_of("\"method\":\"tools/list\""), 2);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

// Finding: catalog that is no longer confirmed must not stay labelled live.
#[test]
fn failed_refresh_marks_catalog_stale_with_age() {
    let ts = TestServer::new("tools_once", |o| {
        o.catalog_timeout = Duration::from_millis(300);
    });
    let _ = tools_list_names(&ts.srv); // live (partial: no mini_node peer)
    let st1 = call_tool(&ts.srv, "new4_fabric_status", json!({}));
    let st1_p = payload(&st1);
    let c1 = &st1_p["catalog"];
    assert_eq!(c1["source"], json!("partial"), "{}", c1);
    assert!(c1["observed_at"].is_string() && c1["age_ms"].is_u64(), "{}", c1);
    let _ = tools_list_names(&ts.srv); // background refresh; peer no longer answers
    std::thread::sleep(Duration::from_millis(700));
    let st2 = call_tool(&ts.srv, "new4_fabric_status", json!({}));
    let st2_p = payload(&st2);
    let c2 = &st2_p["catalog"];
    assert_eq!(c2["source"], json!("stale"), "{}", c2);
    assert_eq!(c2["observed_at"], c1["observed_at"]);
    assert!(c2["age_ms"].as_u64().unwrap() >= 300, "{}", c2);
    let cache: Value = serde_json::from_str(&fs::read_to_string(&ts.srv.opts.catalog_cache).unwrap()).unwrap();
    assert!(cache["at_ms"].is_u64(), "{}", cache);
}

// Finding: busy replies must not break initialize/ping/tools/list shapes.
#[test]
fn busy_cap_keeps_protocol_shapes() {
    assert!(Server::is_inline_method("ping"));
    assert!(Server::is_inline_method("initialize"));
    assert!(!Server::is_inline_method("tools/call"));
    match Server::busy_outcome("tools/list") {
        HandlerOutcome::Error { code, .. } => assert_eq!(code, -32000),
        _ => panic!("tools/list busy must be a JSON-RPC error"),
    }
    match Server::busy_outcome("tools/call") {
        HandlerOutcome::Json(v) => {
            assert_eq!(v["isError"], json!(true));
            assert_eq!(error_from_result(&v)["class"], json!("busy"));
        }
        _ => panic!("tools/call busy must be a tool result"),
    }
}

// Finding: stdin EOF must let in-flight calls finish instead of killing peers.
#[test]
fn stdin_eof_drains_in_flight_calls() {
    let dir = temp_dir("eof");
    let cfg_value = json!({
        "hub": "workstation",
        "default_node": "workstation",
        "peers": {"workstation": ["/bin/sh", [fixture_path("fake_peer.sh"), "slow1", ""]]}
    });
    let cfg_path = dir.join("router.json");
    fs::write(&cfg_path, cfg_value.to_string()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_n4-mcp-core"))
        .args(["--config", cfg_path.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn binary");
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        for i in 0..3 {
            let l = json!({"jsonrpc":"2.0","id":i,"method":"tools/call","params":{"name":"new4_shell_exec",
                "arguments":{"node_id":"workstation","command":"true","operation_id":format!("bench-eff-eof-{}", i)}}});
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
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|v: &Value| v.get("id").is_some())
        .collect();
    assert_eq!(responses.len(), 3, "stdout: {}", stdout);
    for r in &responses {
        assert_eq!(r["result"]["isError"], json!(false), "{}", r);
    }
}

// Finding: truncation note must not point read-only output at the receipt tool.
#[test]
fn truncation_note_depends_on_stored_result_and_budget_is_shared() {
    let big = "p".repeat(20_490);
    let ro = json!({"content":[{"type":"text","text": json!({"ok":true,"data":{"stdout": big, "stderr": ""},
        "receipt":{"seq":3,"node_id":"workstation","hash":"abcdef0123456789","verification":{"result_sha256":"x"}}}).to_string()}],"isError":false});
    let opts = ShapeOpts { mode: DetailMode::Compact, max_bytes: 16_384, tool: "new4_process_list", node: "workstation", operation_id: None };
    let out = shape_result(&ro, &opts);
    let out_p = payload(&out);
    let sc = &out_p;
    assert!(sc["receipt_ref"].get("op").is_none());
    let s = sc["data"]["stdout"].as_str().unwrap();
    assert!(s.contains("output not stored on the node"), "{}", &s[8000..8400]);
    assert!(!s.contains("new4_operation_receipt"));

    // Write op: id comes from the receipt, not from the call argument.
    let w = json!({"content":[{"type":"text","text": json!({"ok":true,"data":{"stdout": "o".repeat(20_000), "stderr": "e".repeat(20_000)},
        "receipt":{"seq":4,"node_id":"workstation","operation_id":"bench-eff-real","hash":"abcdef0123456789"}}).to_string()}],"isError":false});
    let wopts = ShapeOpts { tool: "new4_shell_exec", operation_id: Some("arg-id"), ..opts };
    let wout = shape_result(&w, &wopts);
    let wout_p = payload(&wout);
    let d = &wout_p["data"];
    assert!(d["stdout"].as_str().unwrap().contains("operation_id: bench-eff-real"));
    let kept = d["truncated"]["stdout"]["kept"].as_u64().unwrap() + d["truncated"]["stderr"]["kept"].as_u64().unwrap();
    assert!(kept <= 16_384, "stdout+stderr kept {} > max_bytes", kept);
}

// Finding: max_bytes advertised only where it bounds output.
#[test]
fn max_bytes_only_on_truncating_tools() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../results/baseline-tools-list.json");
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return,
    };
    let v: Value = serde_json::from_str(&raw).unwrap();
    let compact = n4_mcp_core::catalog::compact_catalog(v["result"]["tools"].as_array().unwrap());
    let has = |n: &str| {
        compact.iter().find(|t| t["name"] == n).map(|t| t["inputSchema"]["properties"].get("max_bytes").is_some())
    };
    assert_eq!(has("new4_shell_exec"), Some(true));
    assert_eq!(has("new4_process_list"), Some(true));
    assert_eq!(has("new4_ware_call"), Some(false));
    assert_eq!(has("new4_file_read"), Some(false));
}

// Finding: fleet keeps gateway error code+message; per-URI file errors do not
// decide node health; status data is summarized unless detail:"full".
#[test]
fn fleet_keeps_gateway_message_and_summarizes_status() {
    let ts = TestServer::new("receipt_missing", |_| {});
    let res = call_tool(&ts.srv, "new4_fleet", json!({"nodes":["workstation"]}));
    let res_p = payload(&res);
    let n = &res_p["nodes"][0];
    assert_eq!(n["error"]["class"], json!("gateway_error"), "{}", n);
    assert_eq!(n["error"]["code"], json!("receipt_missing"));
    assert_eq!(n["error"]["message"], json!("Operation receipt not found"));
    let fm = call_tool(
        &ts.srv,
        "new4_fleet",
        json!({"nodes":["workstation"],"checks":["file_metadata"],"uris":["new4://owner/workstation/file/work/missing.txt"]}),
    );
    let fm_p = payload(&fm);
    let n = &fm_p["nodes"][0];
    assert_eq!(n["state"], json!("up"), "{}", n);
    assert!(n.get("error").is_none(), "{}", n);
    assert_eq!(n["data"][0]["error"]["message"], json!("Operation receipt not found"));
    drop(ts);

    let ts = TestServer::new("fleet", |_| {});
    let c = call_tool(&ts.srv, "new4_fleet", json!({"nodes":["workstation"]}));
    let c_p = payload(&c);
    let d = &c_p["nodes"][0]["data"];
    assert_eq!(d["capability_count"], json!(3), "{}", d);
    assert!(d.get("capabilities").is_none() && d.get("surfaces").is_none(), "{}", d);
    let f = call_tool(&ts.srv, "new4_fleet", json!({"nodes":["workstation"],"detail":"full"}));
    let f_p = payload(&f);
    let d = &f_p["nodes"][0]["data"];
    assert_eq!(d["capabilities"], json!(["a", "b", "c"]));
    let bad = call_tool(&ts.srv, "new4_fleet", json!({"detail":"huge"}));
    assert_eq!(error_from_result(&bad)["class"], json!("invalid_arguments"));
}
