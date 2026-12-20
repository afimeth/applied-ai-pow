//! Native HTTP for service reads: GET (and read-only JSON POST) with one
//! deadline, a body cap, error classes and a short down-cache so a dead
//! endpoint answers fast instead of paying its timeout on every call.
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::config::HttpEndpoint;
use crate::inference::http_request;

/// Bytes read at most per service response (headers + body).
pub const MAX_BODY: usize = 1024 * 1024;

/// host:port -> (observed at, class, detail) for timeout/unreachable answers.
type DownMap = HashMap<String, (Instant, String, String)>;
static DOWN: Mutex<Option<DownMap>> = Mutex::new(None);

/// Error object {class, detail, ...}.
pub fn err(class: &str, detail: impl Into<String>) -> Value {
    json!({"class": class, "detail": detail.into()})
}

/// Only failures that say the endpoint is DOWN go in the down-cache: refused,
/// unresolvable or a connect timeout. A read timeout on a connected socket is
/// a slow reply from a live service and must not block its other actions.
fn endpoint_down(e: &str) -> bool {
    e.starts_with("connect_timeout") || e.starts_with("connection_refused") || e.starts_with("connect_failed") || e.starts_with("resolve_failed")
}

fn classify(e: &str) -> &'static str {
    if e.contains("timeout") {
        "timeout"
    } else if e.starts_with("connection_refused") || e.starts_with("connect_failed") || e.starts_with("resolve_failed") {
        "unreachable"
    } else {
        "bad_response"
    }
}

/// GET (body None) or POST (body Some) `path` on `ep`. Ok = 2xx body bytes.
pub fn fetch(ep: &HttpEndpoint, path: &str, body: Option<&Value>, down_cache_ms: u64) -> Result<Vec<u8>, Value> {
    fetch_max(ep, path, body, down_cache_ms, MAX_BODY)
}

/// `fetch` with its own response cap. Errors where the request provably never
/// reached the service (connect/resolve failure, or the down-cache) carry
/// `sent:false`, so a write path may fall back without risking a double send.
pub fn fetch_max(ep: &HttpEndpoint, path: &str, body: Option<&Value>, down_cache_ms: u64, max_body: usize) -> Result<Vec<u8>, Value> {
    let key = ep.key();
    if down_cache_ms > 0 {
        let g = DOWN.lock().unwrap();
        if let Some((at, class, detail)) = g.as_ref().and_then(|m| m.get(&key)) {
            let age = at.elapsed();
            if age < Duration::from_millis(down_cache_ms) {
                return Err(json!({"class": class, "detail": detail, "from_cache": true, "age_ms": age.as_millis() as u64, "sent": false}));
            }
        }
    }
    let deadline = Instant::now() + Duration::from_millis(ep.timeout_ms);
    let payload = body.map(|b| b.to_string().into_bytes());
    let method = if body.is_some() { "POST" } else { "GET" };
    let res = http_request(method, &ep.host, ep.port, path, payload.as_deref(), deadline, true, max_body);
    let remember = |class: Option<(&str, &str)>| {
        if down_cache_ms == 0 {
            return;
        }
        let mut g = DOWN.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        match class {
            Some((c, d)) => {
                m.insert(key.clone(), (Instant::now(), c.to_string(), d.to_string()));
            }
            None => {
                m.remove(&key);
            }
        }
    };
    match res {
        Err(e) => {
            let class = classify(&e);
            let detail = format!("{} {}:{} ({} ms)", e, ep.host, ep.port, ep.timeout_ms);
            if endpoint_down(&e) {
                remember(Some((class, &detail)));
                let mut x = json!({"class": class, "detail": detail, "sent": false});
                // Only a live RST proves nothing listens; unreachable/DNS failures prove nothing.
                if e.starts_with("connection_refused") {
                    x["refused"] = json!(true);
                }
                return Err(x);
            }
            Err(err(class, detail))
        }
        Ok(r) => {
            remember(None);
            if r.truncated {
                return Err(err("too_large", format!("response exceeds {} bytes", max_body)));
            }
            let b = r.body.unwrap_or_default();
            if (200..300).contains(&r.status) {
                Ok(b)
            } else {
                let class = if r.status == 404 { "not_found" } else { "http_error" };
                Err(json!({"class": class, "detail": format!("http {}: {}", r.status, error_text(&b)), "status": r.status}))
            }
        }
    }
}

/// Readable text of an upstream error body: `{"error": …}` / `{"detail": …}`
/// / `{"message": …}` unwrapped (also a JSON string inside that string, as
/// econd sends), trimmed, ≤200 chars.
pub fn error_text(b: &[u8]) -> String {
    let raw = String::from_utf8_lossy(b);
    let mut t = raw.trim().to_string();
    for _ in 0..3 {
        let next = match serde_json::from_str::<Value>(&t) {
            Ok(Value::String(s)) => s,
            Ok(Value::Object(m)) => match ["error", "detail", "message", "msg"].iter().find_map(|k| m.get(*k)) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Object(o)) => match o.get("message").or_else(|| o.get("detail")) {
                    Some(Value::String(s)) => s.clone(),
                    _ => break,
                },
                _ => break,
            },
            _ => break,
        };
        t = next.trim().to_string();
    }
    t.chars().take(200).collect()
}

/// True only for a fresh (not down-cached) connection_refused: the port is
/// provably closed on a reachable host. connect_failed (no route, unreachable
/// network), resolve_failed and timeouts are NOT proof that nothing listens.
pub fn refused(e: &Value) -> bool {
    e.get("refused") == Some(&Value::Bool(true)) && e.get("from_cache").is_none()
}

/// Test hook: is `key` (host:port) in the down-cache?
#[cfg(test)]
pub fn down_cached(key: &str) -> bool {
    DOWN.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(key))
}

/// Body bytes parsed as JSON.
pub fn fetch_json(ep: &HttpEndpoint, path: &str, body: Option<&Value>, down_cache_ms: u64) -> Result<Value, Value> {
    let b = fetch(ep, path, body, down_cache_ms)?;
    serde_json::from_slice(&b).map_err(|e| err("bad_response", format!("invalid json: {}", e)))
}

/// Percent-encode a query value (RFC 3986 unreserved kept).
pub fn urlenc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urlenc_encodes_reserved() {
        assert_eq!(urlenc("up{job=\"a b\"}&x"), "up%7Bjob%3D%22a%20b%22%7D%26x");
        assert_eq!(urlenc("ü"), "%C3%BC");
    }

    #[test]
    fn classes() {
        assert_eq!(classify("connect_timeout"), "timeout");
        assert_eq!(classify("timeout"), "timeout");
        assert_eq!(classify("connection_refused"), "unreachable");
        assert_eq!(classify("no_http_response"), "bad_response");
        assert!(endpoint_down("connect_timeout") && endpoint_down("connection_refused") && endpoint_down("resolve_failed: x"));
        assert!(!endpoint_down("timeout") && !endpoint_down("read_failed: reset"));
    }

    fn serve_once(resp: Vec<u8>) -> u16 {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = l.accept() {
                let mut b = [0u8; 4096];
                let _ = s.read(&mut b);
                let _ = s.write_all(&resp);
            }
        });
        port
    }

    fn ep_at(port: u16) -> HttpEndpoint {
        HttpEndpoint { host: "127.0.0.1".into(), port, timeout_ms: 2000 }
    }

    #[test]
    fn upstream_error_bodies_are_unwrapped() {
        // econd: a JSON object whose error is a JSON-encoded string, plus "\n".
        let econd = b"{\"error\": \"\\\"unknown workload 'nope'; declared: ['ask']\\\"\"}\n";
        assert_eq!(error_text(econd), "unknown workload 'nope'; declared: ['ask']");
        assert_eq!(error_text(b"{\"detail\":{\"message\":\"bad\"}}"), "bad");
        assert_eq!(error_text(b"  plain text\n"), "plain text");
        assert_eq!(error_text(b"{\"status\":\"error\",\"errorType\":\"bad_data\",\"error\":\"parse error\"}"), "parse error");
        let body = "{\"error\": \"\\\"unknown workload 'x'; declared: ['a']\\\"\"}\n";
        let resp = format!("HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).into_bytes();
        let e = fetch(&ep_at(serve_once(resp)), "/x", None, 0).unwrap_err();
        assert_eq!(e["class"], json!("not_found"));
        assert_eq!(e["detail"], json!("http 404: unknown workload 'x'; declared: ['a']"), "{}", e);
    }

    #[test]
    fn chunked_body_is_decoded() {
        let resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\": 1\r\n1\r\n}\r\n0\r\n\r\n".to_vec();
        let v = fetch_json(&ep_at(serve_once(resp)), "/x", None, 0).unwrap();
        assert_eq!(v, json!({"a": 1}));
    }

    #[test]
    fn oversized_body_is_too_large() {
        let body = "x".repeat(MAX_BODY * 2);
        let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).into_bytes();
        let r = fetch(&ep_at(serve_once(resp)), "/x", None, 0);
        let e = r.map(|b| b.len()).unwrap_err();
        assert_eq!(e["class"], json!("too_large"), "{}", e);
    }
}
