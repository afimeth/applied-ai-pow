use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

/// Current wall-clock time in epoch milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// ISO-8601 UTC for an epoch-millisecond timestamp.
pub fn iso_from_ms(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let millis = ms % 1000;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        y,
        m,
        day,
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60,
        millis
    )
}

/// Current UTC timestamp as ISO-8601 with millisecond precision.
pub fn now_iso() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs() as i64;
    let millis = d.subsec_millis();
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        y,
        m,
        day,
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60,
        millis
    )
}

// Howard Hinnant's civil_from_days.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

/// Write a JSON log line to stderr. `fields` must not contain secrets.
pub fn log(event: &str, fields: Value) {
    let mut map = Map::new();
    map.insert("event".into(), Value::String(event.to_string()));
    map.insert("at".into(), Value::String(now_iso()));
    if let Value::Object(extra) = fields {
        for (k, v) in extra {
            map.insert(k, v);
        }
    }
    let line = Value::Object(map).to_string();
    let stderr = std::io::stderr();
    let mut lock = stderr.lock();
    let _ = writeln!(lock, "{}", line);
}

/// Argument fields that may appear in logs verbatim (capped at 80 chars). They
/// carry routing/identity only, never typed text, commands, code or capability
/// handles.
const LOG_ARG_ALLOWLIST: [&str; 11] = [
    "what",
    "node",
    "model",
    "node_id",
    "uri",
    "operation_id",
    "action",
    "sel",
    "executable",
    "detail",
    "max_bytes",
];

/// Safe argument summary for logs. Only allowlisted routing fields are kept
/// (capped at 80 chars); every other value (text, command, content, code, args,
/// lease_id, sight_id, ...) is replaced by its shape and size, so typed secrets,
/// command bodies and capability handles never reach host logs.
pub fn log_args_summary(_tool: &str, args: &Value) -> String {
    let obj = match args {
        Value::Object(m) => m,
        _ => return String::new(),
    };
    let mut out = Map::new();
    for (k, v) in obj {
        let keep = LOG_ARG_ALLOWLIST.contains(&k.as_str())
            && matches!(v, Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null);
        let val = if keep {
            let mut c = v.clone();
            cap_strings(&mut c, 80);
            c
        } else {
            Value::String(redacted_shape(v))
        };
        out.insert(k.clone(), val);
    }
    Value::Object(out).to_string()
}

fn redacted_shape(v: &Value) -> String {
    match v {
        Value::String(s) => format!("<{} chars>", s.chars().count()),
        Value::Array(a) => format!("<array {}>", a.len()),
        Value::Object(m) => format!("<object {}>", m.len()),
        Value::Number(_) => "<number>".into(),
        Value::Bool(_) => "<bool>".into(),
        Value::Null => "<null>".into(),
    }
}

fn cap_strings(v: &mut Value, max: usize) {
    match v {
        Value::String(s) => {
            if s.chars().count() > max {
                let cut: String = s.chars().take(max).collect();
                *s = format!("{}…", cut);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| cap_strings(x, max)),
        Value::Object(m) => m.values_mut().for_each(|x| cap_strings(x, max)),
        _ => {}
    }
}

/// Distinct pending-map key for a JSON-RPC id (string and number stay distinct).
pub fn id_key(id: &Value) -> String {
    match id {
        Value::String(s) => format!("s:{}", s),
        Value::Null => "null".to_string(),
        other => format!("n:{}", other),
    }
}

/// Extract the raw JSON text of a top-level field from a JSON object line,
/// preserving the exact bytes (used for full passthrough).
pub fn extract_raw_field(line: &str, wanted: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    loop {
        i = skip_ws(bytes, i);
        match bytes.get(i) {
            Some(b'}') => return None,
            Some(b',') => {
                i += 1;
                continue;
            }
            Some(b'"') => {}
            _ => return None,
        }
        let key_end = scan_string(bytes, i)?;
        let key = &line[i + 1..key_end - 1];
        i = skip_ws(bytes, key_end);
        if bytes.get(i) != Some(&b':') {
            return None;
        }
        i = skip_ws(bytes, i + 1);
        let val_start = i;
        let val_end = scan_value(bytes, i)?;
        let raw = line[val_start..val_end].to_string();
        if key == wanted {
            return Some(raw);
        }
        i = skip_ws(bytes, val_end);
        match bytes.get(i) {
            Some(b',') => i += 1,
            Some(b'}') => return None,
            _ => return None,
        }
    }
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while matches!(b.get(i), Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')) {
        i += 1;
    }
    i
}

fn scan_string(b: &[u8], start: usize) -> Option<usize> {
    if b.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

fn scan_value(b: &[u8], start: usize) -> Option<usize> {
    match b.get(start)? {
        b'"' => scan_string(b, start),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut i = start;
            while i < b.len() {
                match b[i] {
                    b'"' => {
                        i = scan_string(b, i)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i + 1);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            None
        }
        _ => {
            let mut i = start;
            while i < b.len() && !matches!(b[i], b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
                i += 1;
            }
            Some(i)
        }
    }
}

/// Format duration millis with one decimal place rounded.
pub fn round_ms(ms: f64) -> Value {
    let r = (ms * 10.0).round() / 10.0;
    serde_json::Number::from_f64(r)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// Generic JSON parse helper (keeps the direct serde dependency in use).
pub fn parse_json<T: serde::de::DeserializeOwned>(s: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(s)
}
