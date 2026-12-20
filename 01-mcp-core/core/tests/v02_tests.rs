// n4-mcp-core 0.2 behaviour: single carrier, inference board, peer-health cache.
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use n4_mcp_core::compact::result_payload;
use n4_mcp_core::config::Config;
use n4_mcp_core::server::{HandlerOutcome, Server, ServerOptions};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("n4-mcp-core-v02-{}-{}-{}", std::process::id(), tag, n));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), name)
}

fn server(dir: &PathBuf, mode: &str, tweak: impl FnOnce(&mut ServerOptions)) -> Arc<Server> {
    let count = dir.join(format!("count-{}.log", mode));
    let cfg_value = json!({
        "hub": "workstation",
        "default_node": "workstation",
        "peers": {"workstation": ["/bin/sh", [fixture("fake_peer.sh"), mode, count.to_string_lossy()]]}
    });
    let cfg = Config::from_value(&cfg_value).unwrap();
    let mut opts = ServerOptions {
        config_path: dir.join("router.json"),
        catalog_cache: dir.join("catalog.json"),
        call_timeout: Duration::from_millis(2000),
        status_timeout: Duration::from_millis(300),
        init_timeout: Duration::from_millis(1000),
        catalog_timeout: Duration::from_millis(500),
        breaker_base: Duration::from_millis(5000),
        breaker_max: Duration::from_millis(10000),
        ..ServerOptions::default()
    };
    tweak(&mut opts);
    fs::write(&opts.config_path, cfg_value.to_string()).unwrap();
    Server::new(cfg, opts)
}

fn call(srv: &Arc<Server>, tool: &str, args: Value) -> Value {
    match srv.handle_request(true, "tools/call", &json!({"name": tool, "arguments": args})) {
        HandlerOutcome::Json(v) => v,
        HandlerOutcome::RawResult(raw) => serde_json::from_str(&raw).unwrap(),
        HandlerOutcome::Error { code, message } => panic!("rpc error {} {}", code, message),
        HandlerOutcome::Notification => panic!("notification"),
    }
}

fn payload(v: &Value) -> Value {
    result_payload(v).unwrap_or(Value::Null)
}

/// Fake inference host: /v1/models chunked JSON, /health 401, anything else 404.
fn fake_http() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    thread::spawn(move || {
        for s in l.incoming() {
            let mut s = match s {
                Ok(s) => s,
                Err(_) => continue,
            };
            thread::spawn(move || {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let resp = if req.starts_with("GET /v1/models ") {
                    let body = r#"{"object":"list","data":[{"id":"brain"},{"id":"router"},{"id":"tiny"},{"id":"embed"},{"id":"whisper"},{"id":"vision"}]}"#;
                    let (a, b) = body.split_at(20);
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                        a.len(), a, b.len(), b
                    )
                } else if req.starts_with("GET /health ") {
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\n\r\n{}".to_string()
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string()
                };
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });
    port
}

/// Accepts connections and never answers (probe must time out).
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

#[test]
fn fleet_inference_board_in_one_call() {
    let dir = temp_dir("inference");
    let http = fake_http();
    let hole = black_hole();
    let closed = closed_port();
    let icfg = dir.join("inference.json");
    fs::write(
        &icfg,
        json!({"timeout_ms": 300, "endpoints": [
            {"name": "modeld", "node": "workstation", "url": format!("http://127.0.0.1:{}/v1/models", http), "models": "openai"},
            {"name": "orca", "node": "workstation", "url": format!("http://127.0.0.1:{}/health", http)},
            {"name": "rpc", "node": "server_node", "tcp": format!("127.0.0.1:{}", http)},
            {"name": "hole", "node": "gpu_node", "url": format!("http://127.0.0.1:{}/health", hole)},
            {"name": "gone", "node": "gpu_node", "url": format!("http://127.0.0.1:{}/health", closed)}
        ]})
        .to_string(),
    )
    .unwrap();
    let srv = server(&dir, "ok", |o| o.inference_config = icfg.clone());

    let t0 = Instant::now();
    let res = call(&srv, "new4_fleet", json!({"checks": ["status", "inference"]}));
    let wall = t0.elapsed();
    assert_eq!(res["isError"], json!(false), "{}", res);
    assert!(res.get("structuredContent").is_none(), "compact: one carrier");
    let p = payload(&res);
    assert_eq!(p["nodes"][0]["state"], json!("up"), "{}", p);
    let eps = p["inference"]["endpoints"].as_array().unwrap();
    let by = |n: &str| eps.iter().find(|e| e["name"] == json!(n)).unwrap().clone();
    let m = by("modeld");
    assert_eq!(m["state"], json!("up"));
    assert_eq!(m["http_status"], json!(200));
    assert_eq!(m["model"], json!(["brain", "router", "tiny", "embed", "whisper"]));
    assert_eq!(m["model_count"], json!(6));
    assert_eq!(by("orca")["state"], json!("up"));
    assert_eq!(by("orca")["http_status"], json!(401));
    assert_eq!(by("rpc")["state"], json!("tcp_only"));
    let hole_e = by("hole");
    assert_eq!(hole_e["state"], json!("down"));
    assert_eq!(hole_e["error"], json!("timeout"));
    assert!(hole_e["ms"].as_f64().unwrap() < 600.0, "{}", hole_e);
    assert_eq!(by("gone")["state"], json!("down"));
    assert_eq!(p["inference"]["summary"], json!({"total": 5, "up": 2, "down": 2, "tcp_only": 1}));
    // Probes run in parallel: one 300 ms timeout bounds the whole board.
    assert!(wall < Duration::from_millis(1500), "fleet+inference took {:?}", wall);

    // Down endpoints are answered from the in-process down cache next time
    // (marked from_cache with age_ms), so a dead host does not cost its timeout
    // on every monitor call. Up endpoints are always probed live.
    let t1 = Instant::now();
    let again = payload(&call(&srv, "new4_fleet", json!({"checks": ["inference"]})));
    assert!(t1.elapsed() < Duration::from_millis(250), "cached board took {:?}", t1.elapsed());
    let eps2 = again["inference"]["endpoints"].as_array().unwrap();
    let hole2 = eps2.iter().find(|e| e["name"] == json!("hole")).unwrap();
    assert_eq!(hole2["state"], json!("down"));
    assert_eq!(hole2["from_cache"], json!(true));
    assert!(hole2["age_ms"].as_u64().is_some());
    let m2 = eps2.iter().find(|e| e["name"] == json!("modeld")).unwrap();
    assert!(m2.get("from_cache").is_none());

    // checks:["inference"] only: no node calls; nodes filter limits endpoints.
    let only = call(&srv, "new4_fleet", json!({"checks": ["inference"], "nodes": ["workstation"]}));
    let op = payload(&only);
    assert!(op.get("nodes").is_none(), "{}", op);
    assert_eq!(op["inference"]["summary"]["total"], json!(2));

    // detail:full adds structuredContent (same payload as the text).
    let full = call(&srv, "new4_fleet", json!({"checks": ["status"], "detail": "full"}));
    let sc = full.get("structuredContent").cloned().unwrap();
    let text: Value = serde_json::from_str(full["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(sc, text);

    // Bad check name is rejected.
    let bad = call(&srv, "new4_fleet", json!({"checks": ["shell"]}));
    assert_eq!(bad["isError"], json!(true));
    srv.peers.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fabric_status_single_carrier_and_full() {
    let dir = temp_dir("status");
    let srv = server(&dir, "ok", |_| {});
    let st = call(&srv, "new4_fabric_status", json!({}));
    assert!(st.get("structuredContent").is_none());
    let p = payload(&st);
    assert!(p["summary"].as_str().unwrap().starts_with("New4 hub workstation: 1 up"), "{}", p);
    let full = call(&srv, "new4_fabric_status", json!({"detail": "full"}));
    assert!(full["structuredContent"]["nodes"].is_array());
    let bad = call(&srv, "new4_fabric_status", json!({"detail": "x"}));
    assert_eq!(bad["isError"], json!(true));
    srv.peers.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

fn err_of(res: &Value) -> Value {
    payload(res)["error"].clone()
}

#[test]
fn peer_health_cache_fast_first_call_then_live() {
    let dir = temp_dir("health");
    let cache = dir.join("peer-health.json");

    // Process 1: the peer dies at initialize (like ssh exit 255); the down state
    // is written to the cache.
    let p1 = server(&dir, "exit_now", |o| o.peer_health = Some(cache.clone()));
    let r = call(&p1, "new4_node_status", json!({"node_id": "workstation"}));
    assert_eq!(r["isError"], json!(true));
    assert!(err_of(&r).get("from_cache").is_none(), "live failure is not from cache");
    p1.peers.shutdown();
    drop(p1);
    let file: Value = serde_json::from_str(&fs::read_to_string(&cache).unwrap()).unwrap();
    assert_eq!(file["nodes"]["workstation"]["state"], json!("down"), "{}", file);
    assert!(file["nodes"]["workstation"]["observed_at_ms"].as_u64().is_some());

    // Process 2 (still offline, slow to fail): first call answers from cache fast,
    // marked from_cache with an age; never presented as live.
    let p2 = server(&dir, "exit_now", |o| o.peer_health = Some(cache.clone()));
    let t0 = Instant::now();
    let r2 = call(&p2, "new4_node_status", json!({"node_id": "workstation"}));
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert!(ms < 50.0, "first call from cache took {} ms", ms);
    let e2 = err_of(&r2);
    assert_eq!(e2["class"], json!("unreachable"), "{}", e2);
    assert_eq!(e2["from_cache"], json!(true), "{}", e2);
    assert_eq!(e2["sent"], json!(false));
    assert!(e2["age_ms"].as_u64().is_some());
    let st = payload(&call(&p2, "new4_fabric_status", json!({})));
    let n = &st["nodes"][0];
    assert_eq!(n["state"], json!("down"));
    assert_eq!(n["from_cache"], json!(true));
    assert!(n.get("age_ms").is_some() && n.get("observed_at").is_some());
    let fl = payload(&call(&p2, "new4_fleet", json!({})));
    assert_eq!(fl["nodes"][0]["state"], json!("down"));
    assert_eq!(fl["nodes"][0]["from_cache"], json!(true), "{}", fl);
    // The background probe fails for real: the state becomes live (no from_cache).
    thread::sleep(Duration::from_millis(400));
    let r3 = call(&p2, "new4_node_status", json!({"node_id": "workstation"}));
    let e3 = err_of(&r3);
    assert_eq!(e3["class"], json!("unreachable"));
    assert!(e3.get("from_cache").is_none(), "{}", e3);
    p2.peers.shutdown();
    drop(p2);

    // Process 3: cache says down but the peer is back. The background probe brings
    // it up; afterwards calls succeed and the cache flips to up.
    let p3 = server(&dir, "ok", |o| o.peer_health = Some(cache.clone()));
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut ok = false;
    while Instant::now() < deadline {
        let r = call(&p3, "new4_node_status", json!({"node_id": "workstation"}));
        if r["isError"] == json!(false) {
            ok = true;
            break;
        }
        assert_eq!(err_of(&r)["from_cache"], json!(true), "{}", r);
        thread::sleep(Duration::from_millis(20));
    }
    assert!(ok, "peer never came up after cache probe");
    let file: Value = serde_json::from_str(&fs::read_to_string(&cache).unwrap()).unwrap();
    assert_eq!(file["nodes"]["workstation"]["state"], json!("up"), "{}", file);
    p3.peers.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stale_cache_is_ignored() {
    let dir = temp_dir("stale");
    let cache = dir.join("peer-health.json");
    let old = n4_mcp_core::util::now_ms() - 10 * 60 * 60 * 1000;
    fs::write(
        &cache,
        json!({"version": 1, "nodes": {"workstation": {"state": "down", "since_ms": old, "observed_at_ms": old, "error": "peer_exit_255"}}}).to_string(),
    )
    .unwrap();
    let srv = server(&dir, "ok", |o| o.peer_health = Some(cache.clone()));
    let r = call(&srv, "new4_node_status", json!({"node_id": "workstation"}));
    assert_eq!(r["isError"], json!(false), "{}", r);
    srv.peers.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn protocol_flag_and_discover() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_n4-mcp-core"))
        .arg("--protocol")
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("server/discover") && s.contains("-32601"), "{}", s);
    let dir = temp_dir("discover");
    let srv = server(&dir, "ok", |_| {});
    match srv.handle_request(true, "server/discover", &json!({})) {
        HandlerOutcome::Error { code, .. } => assert_eq!(code, -32601),
        _ => panic!("server/discover must be -32601"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn state_dir_moves_all_state_files_but_explicit_flags_win() {
    use n4_mcp_core::server::{parse_cli, CliAction};
    let d = std::env::temp_dir().join(format!("n4core-sd-{}", std::process::id()));
    let a: Vec<String> = ["--state-dir", d.to_str().unwrap(), "--inference-config", "/x/inf.json"].iter().map(|s| s.to_string()).collect();
    match parse_cli(&a) {
        Ok(CliAction::Run(o)) => {
            assert_eq!(o.catalog_cache, d.join("catalog.json"));
            assert_eq!(o.peer_health, Some(d.join("peer-health.json")));
            assert_eq!(o.inference_config, std::path::PathBuf::from("/x/inf.json"));
            assert!(d.is_dir());
        }
        _ => panic!("expected Run"),
    }
    let _ = std::fs::remove_dir_all(&d);
}
