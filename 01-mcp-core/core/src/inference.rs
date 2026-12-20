//! Read-only inference endpoint health probes for `new4_fleet` checks:["inference"].
//!
//! Plain std TCP plus a minimal HTTP/1.1 GET (Connection: close). Each probe is
//! bounded by one deadline (default 800 ms) covering connect, write and read;
//! probes fan out on at most 8 threads. Nothing is sent but a GET (or, for
//! tcp-only endpoints, a bare connect that is closed immediately).
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::util::{now_iso, round_ms};

pub const DEFAULT_PROBE_TIMEOUT_MS: u64 = 800;
pub const MAX_FANOUT: usize = 8;
/// Bytes read at most per HTTP response (headers + body).
pub const MAX_RESPONSE_BYTES: usize = 256 * 1024;
pub const MAX_MODEL_IDS: usize = 5;
/// A down endpoint is reported from this process's memory (marked from_cache
/// with age_ms) for this long instead of paying its timeout again.
pub const DEFAULT_DOWN_CACHE_MS: u64 = 10_000;

/// url -> (observed at, down entry). Only down results are cached.
static DOWN_CACHE: Mutex<Option<HashMap<String, (Instant, Value)>>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelList {
    /// OpenAI-style `{"data":[{"id":..}]}` (/v1/models).
    OpenAi,
    /// Ollama `{"models":[{"name":..}]}` (/api/tags).
    Ollama,
}

#[derive(Clone, Debug)]
pub enum Target {
    Http {
        host: String,
        port: u16,
        path: String,
        models: Option<ModelList>,
    },
    Tcp {
        host: String,
        port: u16,
    },
}

#[derive(Clone, Debug)]
pub struct Endpoint {
    pub name: String,
    pub node: String,
    pub target: Target,
}

impl Endpoint {
    pub fn url(&self) -> String {
        match &self.target {
            Target::Http { host, port, path, .. } => format!("http://{}:{}{}", host, port, path),
            Target::Tcp { host, port } => format!("tcp://{}:{}", host, port),
        }
    }
}

#[derive(Clone, Debug)]
pub struct InferenceConfig {
    pub timeout_ms: u64,
    pub fanout: usize,
    pub down_cache_ms: u64,
    pub endpoints: Vec<Endpoint>,
}

/// Parse `http://host:port/path` (http only; no userinfo, no query needed).
pub fn parse_http_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("unsupported url (http only): {}", url))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = parse_host_port(authority, 80)?;
    Ok((host, port, path.to_string()))
}

fn parse_host_port(authority: &str, default_port: u16) -> Result<(String, u16), String> {
    if authority.is_empty() || authority.contains('@') {
        return Err(format!("invalid authority: {}", authority));
    }
    if let Some(stripped) = authority.strip_prefix('[') {
        // [v6]:port
        let end = stripped.find(']').ok_or("invalid ipv6 authority")?;
        let host = &stripped[..end];
        let port = match stripped[end + 1..].strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| "invalid port")?,
            None => default_port,
        };
        return Ok((host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) => {
            let port = p.parse::<u16>().map_err(|_| format!("invalid port: {}", p))?;
            if h.is_empty() {
                return Err("empty host".into());
            }
            Ok((h.to_string(), port))
        }
        None => Ok((authority.to_string(), default_port)),
    }
}

impl InferenceConfig {
    pub fn load(path: &Path) -> Result<InferenceConfig, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("inference_config_read_failed: {}", e))?;
        let v: Value =
            serde_json::from_str(&text).map_err(|e| format!("inference_config_json_invalid: {}", e))?;
        InferenceConfig::from_value(&v)
    }

    pub fn from_value(v: &Value) -> Result<InferenceConfig, String> {
        let timeout_ms = v
            .get("timeout_ms")
            .and_then(|x| x.as_u64())
            .unwrap_or(DEFAULT_PROBE_TIMEOUT_MS)
            .clamp(50, 5_000);
        let fanout = v
            .get("fanout")
            .and_then(|x| x.as_u64())
            .map(|n| n as usize)
            .unwrap_or(MAX_FANOUT)
            .clamp(1, MAX_FANOUT);
        let down_cache_ms = v
            .get("down_cache_ms")
            .and_then(|x| x.as_u64())
            .unwrap_or(DEFAULT_DOWN_CACHE_MS)
            .min(300_000);
        let arr = v
            .get("endpoints")
            .and_then(|x| x.as_array())
            .ok_or("inference_config_endpoints_missing")?;
        let mut endpoints = Vec::new();
        for (i, e) in arr.iter().enumerate() {
            let bad = |what: &str| format!("inference_config_endpoint_invalid[{}]: {}", i, what);
            let name = e.get("name").and_then(|x| x.as_str()).ok_or_else(|| bad("name"))?;
            let node = e.get("node").and_then(|x| x.as_str()).ok_or_else(|| bad("node"))?;
            let target = if let Some(tcp) = e.get("tcp").and_then(|x| x.as_str()) {
                let (host, port) = parse_host_port(tcp, 0).map_err(|m| bad(&m))?;
                if port == 0 {
                    return Err(bad("tcp needs host:port"));
                }
                Target::Tcp { host, port }
            } else if let Some(url) = e.get("url").and_then(|x| x.as_str()) {
                let (host, port, path) = parse_http_url(url).map_err(|m| bad(&m))?;
                let models = match e.get("models").and_then(|x| x.as_str()) {
                    None => None,
                    Some("openai") => Some(ModelList::OpenAi),
                    Some("ollama") => Some(ModelList::Ollama),
                    Some(_) => return Err(bad("models must be openai|ollama")),
                };
                Target::Http { host, port, path, models }
            } else {
                return Err(bad("url or tcp required"));
            };
            endpoints.push(Endpoint {
                name: name.to_string(),
                node: node.to_string(),
                target,
            });
        }
        Ok(InferenceConfig {
            timeout_ms,
            fanout,
            down_cache_ms,
            endpoints,
        })
    }
}

fn resolve(host: &str, port: u16) -> Result<SocketAddr, String> {
    // IP literals never block; names go through the system resolver.
    (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve_failed: {}", e))?
        .next()
        .ok_or_else(|| "resolve_failed: no address".to_string())
}

fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, String> {
    let addr = resolve(host, port)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("timeout".into());
    }
    TcpStream::connect_timeout(&addr, remaining).map_err(|e| match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => "connect_timeout".to_string(),
        std::io::ErrorKind::ConnectionRefused => "connection_refused".to_string(),
        _ => format!("connect_failed: {}", e),
    })
}

pub struct HttpResponse {
    pub status: u16,
    pub body: Option<Vec<u8>>,
    /// The read stopped at max_bytes before the body was complete.
    pub truncated: bool,
}

/// Minimal HTTP/1.1 GET. When `want_body` is false, returns as soon as the
/// status line is read.
pub fn http_get(host: &str, port: u16, path: &str, deadline: Instant, want_body: bool) -> Result<HttpResponse, String> {
    http_request("GET", host, port, path, None, deadline, want_body, MAX_RESPONSE_BYTES)
}

/// Minimal HTTP/1.1 request (GET, or POST with a JSON body), one deadline for
/// connect + write + read, at most `max_bytes` read (headers + body).
#[allow(clippy::too_many_arguments)]
pub fn http_request(
    method: &str,
    host: &str,
    port: u16,
    path: &str,
    json_body: Option<&[u8]>,
    deadline: Instant,
    want_body: bool,
    max_bytes: usize,
) -> Result<HttpResponse, String> {
    let mut stream = connect(host, port, deadline)?;
    let _ = stream.set_nodelay(true);
    let set_to = |s: &TcpStream| -> Result<(), String> {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err("timeout".into());
        }
        let _ = s.set_read_timeout(Some(rem));
        let _ = s.set_write_timeout(Some(rem));
        Ok(())
    };
    set_to(&stream)?;
    let host_hdr = if host.contains(':') { format!("[{}]:{}", host, port) } else { format!("{}:{}", host, port) };
    let body_hdr = match json_body {
        Some(b) => format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len()),
        None => String::new(),
    };
    let req = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: n4-mcp-core/{}\r\nAccept: application/json, */*\r\n{}Connection: close\r\n\r\n",
        method,
        path,
        host_hdr,
        crate::VERSION,
        body_hdr
    );
    let mut wire = req.into_bytes();
    if let Some(b) = json_body {
        wire.extend_from_slice(b);
    }
    stream.write_all(&wire).map_err(|e| io_err("write", &e))?;
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    let mut chunk = [0u8; 8192];
    let mut header_end: Option<usize> = None;
    let mut status: Option<u16> = None;
    loop {
        set_to(&stream)?;
        let n = match stream.read(&mut chunk) {
            Ok(n) => n,
            Err(e) => {
                // A status line already in hand is enough for liveness.
                if let (Some(st), false) = (status, want_body) {
                    return Ok(HttpResponse { status: st, body: None, truncated: false });
                }
                return Err(io_err("read", &e));
            }
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if status.is_none() {
            if let Some(eol) = find(&buf, b"\r\n") {
                status = Some(parse_status_line(&buf[..eol])?);
                if !want_body {
                    return Ok(HttpResponse { status: status.unwrap(), body: None, truncated: false });
                }
            }
        }
        if header_end.is_none() {
            header_end = find(&buf, b"\r\n\r\n").map(|i| i + 4);
        }
        if let Some(he) = header_end {
            if let Some(body) = complete_body(&buf[..he], &buf[he..]) {
                return Ok(HttpResponse {
                    status: status.unwrap_or(0),
                    body: Some(body),
                    truncated: false,
                });
            }
        }
        if buf.len() >= max_bytes {
            break;
        }
    }
    let st = match status {
        Some(s) => s,
        None => match find(&buf, b"\r\n") {
            Some(eol) => parse_status_line(&buf[..eol])?,
            None => return Err("no_http_response".into()),
        },
    };
    // Connection closed (or cap reached): decode what we have.
    let body = header_end.and_then(|he| {
        let headers = &buf[..he];
        if is_chunked(headers) {
            decode_chunked(&buf[he..])
        } else {
            Some(buf[he..].to_vec())
        }
    });
    Ok(HttpResponse { status: st, body, truncated: buf.len() >= max_bytes })
}

fn io_err(op: &str, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => "timeout".to_string(),
        _ => format!("{}_failed: {}", op, e),
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

pub fn parse_status_line(line: &[u8]) -> Result<u16, String> {
    let s = std::str::from_utf8(line).map_err(|_| "bad_status_line")?;
    let mut parts = s.split(' ');
    let proto = parts.next().unwrap_or("");
    if !proto.starts_with("HTTP/1.") {
        return Err("not_http".into());
    }
    parts
        .next()
        .and_then(|c| c.parse::<u16>().ok())
        .filter(|c| (100..600).contains(c))
        .ok_or_else(|| "bad_status_line".into())
}

fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    for line in headers.split("\r\n").skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case(name) {
                return Some(v.trim());
            }
        }
    }
    None
}

fn is_chunked(headers: &[u8]) -> bool {
    let h = String::from_utf8_lossy(headers);
    header_value(&h, "transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false)
}

/// Body if complete per Content-Length or chunked framing, else None.
pub fn complete_body(headers: &[u8], rest: &[u8]) -> Option<Vec<u8>> {
    let h = String::from_utf8_lossy(headers);
    if is_chunked(headers) {
        // decode_chunked follows the framing, so Some means complete.
        return decode_chunked(rest);
    }
    if let Some(cl) = header_value(&h, "content-length").and_then(|v| v.parse::<usize>().ok()) {
        if rest.len() >= cl {
            return Some(rest[..cl].to_vec());
        }
    }
    None
}

/// Decode a chunked body; None when the framing is broken or incomplete.
pub fn decode_chunked(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = find(data, b"\r\n")?;
        let size_str = std::str::from_utf8(&data[..eol]).ok()?;
        let size_hex = size_str.split(';').next()?.trim();
        let size = usize::from_str_radix(size_hex, 16).ok()?;
        data = &data[eol + 2..];
        if size == 0 {
            return Some(out);
        }
        if data.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

/// Model ids from a models listing body, capped at MAX_MODEL_IDS, plus the total.
pub fn parse_models(body: &[u8], kind: &ModelList) -> Option<(Vec<String>, usize)> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let (arr, key) = match kind {
        ModelList::OpenAi => (v.get("data")?.as_array()?, "id"),
        ModelList::Ollama => (v.get("models")?.as_array()?, "name"),
    };
    let ids: Vec<String> = arr
        .iter()
        .filter_map(|m| m.get(key).and_then(|x| x.as_str()).map(|s| s.to_string()))
        .take(MAX_MODEL_IDS)
        .collect();
    Some((ids, arr.len()))
}

pub fn probe(ep: &Endpoint, timeout: Duration) -> Value {
    let started = Instant::now();
    let deadline = started + timeout;
    let mut m = Map::new();
    m.insert("name".into(), Value::String(ep.name.clone()));
    m.insert("node".into(), Value::String(ep.node.clone()));
    m.insert("url".into(), Value::String(ep.url()));
    match &ep.target {
        Target::Tcp { host, port } => match connect(host, *port, deadline) {
            Ok(s) => {
                drop(s);
                m.insert("state".into(), json!("tcp_only"));
            }
            Err(e) => {
                m.insert("state".into(), json!("down"));
                m.insert("error".into(), Value::String(e));
            }
        },
        Target::Http { host, port, path, models } => {
            match http_get(host, *port, path, deadline, models.is_some()) {
                Ok(resp) => {
                    // Any well-formed HTTP answer proves the server is alive
                    // (e.g. 401 from an auth-gated endpoint).
                    m.insert("state".into(), json!("up"));
                    m.insert("http_status".into(), json!(resp.status));
                    if let (Some(kind), Some(body), true) =
                        (models, resp.body.as_ref(), resp.status == 200)
                    {
                        if let Some((ids, total)) = parse_models(body, kind) {
                            m.insert("model".into(), json!(ids));
                            m.insert("model_count".into(), json!(total));
                        }
                    }
                }
                Err(e) => {
                    m.insert("state".into(), json!("down"));
                    m.insert("error".into(), Value::String(e));
                }
            }
        }
    }
    m.insert("ms".into(), round_ms(started.elapsed().as_secs_f64() * 1000.0));
    Value::Object(m)
}

/// Probe endpoints (optionally only those on `nodes`) with bounded fan-out.
pub fn board(cfg: &InferenceConfig, nodes: Option<&[String]>) -> Value {
    let started = Instant::now();
    let eps: Vec<Endpoint> = cfg
        .endpoints
        .iter()
        .filter(|e| nodes.map(|ns| ns.iter().any(|n| n == &e.node)).unwrap_or(true))
        .cloned()
        .collect();
    let timeout = Duration::from_millis(cfg.timeout_ms);
    let queue: Arc<Mutex<VecDeque<(usize, Endpoint)>>> =
        Arc::new(Mutex::new(eps.iter().cloned().enumerate().collect()));
    let results: Arc<Mutex<Vec<Option<Value>>>> = Arc::new(Mutex::new(vec![None; eps.len()]));
    let workers = eps.len().min(cfg.fanout.clamp(1, MAX_FANOUT));
    let down_cache = Duration::from_millis(cfg.down_cache_ms);
    let mut handles = Vec::new();
    for _ in 0..workers {
        let q = queue.clone();
        let res = results.clone();
        handles.push(thread::spawn(move || loop {
            let item = { q.lock().unwrap().pop_front() };
            let (idx, ep) = match item {
                Some(x) => x,
                None => break,
            };
            let v = match cached_down(&ep, down_cache) {
                Some(v) => v,
                None => {
                    let v = probe(&ep, timeout);
                    remember(&ep, &v, down_cache);
                    v
                }
            };
            res.lock().unwrap()[idx] = Some(v);
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let entries: Vec<Value> = results
        .lock()
        .unwrap()
        .iter()
        .map(|v| v.clone().unwrap_or(Value::Null))
        .collect();
    let (mut up, mut down, mut tcp) = (0usize, 0usize, 0usize);
    for e in &entries {
        match e.get("state").and_then(|s| s.as_str()) {
            Some("up") => up += 1,
            Some("tcp_only") => tcp += 1,
            _ => down += 1,
        }
    }
    json!({
        "observed_at": now_iso(),
        "ms": round_ms(started.elapsed().as_secs_f64() * 1000.0),
        "timeout_ms": cfg.timeout_ms,
        "endpoints": entries,
        "summary": {"total": entries.len(), "up": up, "down": down, "tcp_only": tcp}
    })
}

fn cached_down(ep: &Endpoint, ttl: Duration) -> Option<Value> {
    if ttl.is_zero() {
        return None;
    }
    let guard = DOWN_CACHE.lock().unwrap();
    let (at, v) = guard.as_ref()?.get(&ep.url())?;
    let age = at.elapsed();
    if age >= ttl {
        return None;
    }
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        // Not a live observation: say so, with its age.
        o.insert("from_cache".into(), Value::Bool(true));
        o.insert("age_ms".into(), json!(age.as_millis() as u64));
        o.insert("ms".into(), json!(0));
    }
    Some(v)
}

fn remember(ep: &Endpoint, v: &Value, ttl: Duration) {
    if ttl.is_zero() {
        return;
    }
    let mut guard = DOWN_CACHE.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    if v.get("state").and_then(|s| s.as_str()) == Some("down") {
        map.insert(ep.url(), (Instant::now(), v.clone()));
    } else {
        map.remove(&ep.url());
    }
}
