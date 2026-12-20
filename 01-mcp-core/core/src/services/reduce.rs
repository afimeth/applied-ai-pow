//! Redaction and per-action reducers: service bodies in, compact JSON out.
use serde_json::{json, Map, Value};

// ---------------------------------------------------------------- redaction

const SECRET_WORDS: [&str; 13] = [
    "token", "secret", "password", "passwd", "cookie", "apikey", "api_key", "key", "x-n4", "pass", "pwd", "auth",
    "credential",
];

/// Prefixed tokens with a known shape: (prefix, minimum length after it).
const TOKEN_PREFIXES: [(&str, usize); 9] = [
    ("sk-", 16),
    ("ghp_", 20),
    ("gho_", 20),
    ("ghu_", 20),
    ("ghs_", 20),
    ("ghr_", 20),
    ("github_pat_", 20),
    ("glpat-", 16),
    ("tskey-", 8),
];

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn value_end(bytes: &[u8], mut j: usize) -> usize {
    while j < bytes.len() && !matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b'}' | b']' | b';' | b'&') {
        j += 1;
    }
    j
}

fn skip_spaces(bytes: &[u8], mut j: usize) -> usize {
    while j < bytes.len() && bytes[j] == b' ' {
        j += 1;
    }
    j
}

fn skip_quote(bytes: &[u8], j: usize) -> usize {
    if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
        j + 1
    } else {
        j
    }
}

/// A bare value that looks like a credential: >= 16 chars, letters and digits.
fn looks_like_credential(v: &[u8]) -> bool {
    v.len() >= 16 && v.iter().any(|b| b.is_ascii_digit()) && v.iter().any(|b| b.is_ascii_alphabetic())
}

/// Span to mask starting at `i`, or None. Spans never start inside a
/// multibyte char (every trigger is ASCII).
fn secret_span(bytes: &[u8], lb: &[u8], i: usize) -> Option<(usize, usize)> {
    let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
    let prev_word = prev.is_some_and(is_word);
    let rest = &lb[i..];
    // URL userinfo: scheme://user:pass@host -> mask pass (or a long bare user).
    if rest.starts_with(b"://") {
        let a = i + 3;
        let mut j = a;
        let mut at = None;
        while j < bytes.len() && !matches!(bytes[j], b'/' | b'?' | b'#' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b'<' | b'>') {
            if bytes[j] == b'@' {
                at = Some(j);
            }
            j += 1;
        }
        if let Some(at) = at {
            let ui = &bytes[a..at];
            return match ui.iter().position(|b| *b == b':') {
                Some(c) if a + c + 1 < at => Some((a + c + 1, at)),
                None if looks_like_credential(ui) || ui.len() >= 20 => Some((a, at)),
                _ => None,
            };
        }
        return None;
    }
    if prev_word {
        // Glued env-style names (PGPASSWORD=, MYTOKEN=): long words only, and
        // only with an explicit = or : after them.
        for w in ["password", "passwd", "secret", "token", "apikey", "api_key", "credential"] {
            if rest.starts_with(w.as_bytes()) {
                let j = i + w.len();
                if j < bytes.len() && (is_word(bytes[j]) || bytes[j] == b'_') {
                    continue;
                }
                let k = skip_spaces(bytes, skip_quote(bytes, j));
                if k < bytes.len() && (bytes[k] == b'=' || bytes[k] == b':') {
                    let v = skip_quote(bytes, skip_spaces(bytes, k + 1));
                    let end = value_end(bytes, v);
                    if end > v {
                        return Some((v, end));
                    }
                }
            }
        }
        return None;
    }
    // Authorization header or field: mask to end of line / closing quote.
    if rest.starts_with(b"authorization") {
        let j = i + "authorization".len();
        let k = skip_spaces(bytes, skip_quote(bytes, j));
        if k < bytes.len() && (bytes[k] == b':' || bytes[k] == b'=') {
            let v = skip_quote(bytes, skip_spaces(bytes, k + 1));
            let mut end = v;
            while end < bytes.len() && bytes[end] != b'\n' && bytes[end] != b'"' && bytes[end] != b'\'' {
                end += 1;
            }
            if end > v {
                return Some((v, end));
            }
        }
    }
    if rest.starts_with(b"bearer ") || rest.starts_with(b"basic ") {
        let v = i + if rest.starts_with(b"bearer ") { 7 } else { 6 };
        let end = value_end(bytes, v);
        if end > v && (rest.starts_with(b"bearer ") || end - v >= 8) {
            return Some((v, end));
        }
    }
    for (p, min) in TOKEN_PREFIXES {
        if rest.starts_with(p.as_bytes()) {
            let v = i + p.len();
            let mut end = v;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-') {
                end += 1;
            }
            if end - v >= min {
                return Some((v, end));
            }
        }
    }
    // curl -u user:pass / --user user:pass -> mask after the colon.
    if prev != Some(b'-') && (rest.starts_with(b"-u ") || rest.starts_with(b"--user ") || rest.starts_with(b"--user=")) {
        let v = skip_quote(bytes, skip_spaces(bytes, i + if rest.starts_with(b"-u ") { 3 } else { 7 }));
        let end = value_end(bytes, v);
        if let Some(c) = bytes[v..end].iter().position(|b| *b == b':') {
            if v + c + 1 < end {
                return Some((v + c + 1, end));
            }
        }
    }
    for w in SECRET_WORDS {
        if !rest.starts_with(w.as_bytes()) {
            continue;
        }
        let j = i + w.len();
        if j < bytes.len() && is_word(bytes[j]) {
            continue;
        }
        let k = skip_spaces(bytes, skip_quote(bytes, j));
        if k < bytes.len() && (bytes[k] == b'=' || bytes[k] == b':') {
            let v = skip_quote(bytes, skip_spaces(bytes, k + 1));
            let end = value_end(bytes, v);
            if end > v {
                return Some((v, end));
            }
            continue;
        }
        // Space-separated: `--password X` always, a bare `token X` only when
        // X looks like a credential (keeps "token expired" readable).
        if j < bytes.len() && bytes[j] == b' ' {
            let flag = i >= 2 && &bytes[i - 2..i] == b"--";
            let v = skip_quote(bytes, skip_spaces(bytes, j));
            let end = value_end(bytes, v);
            if end > v && !bytes[v..end].starts_with(b"-") && (flag || looks_like_credential(&bytes[v..end])) {
                return Some((v, end));
            }
        }
    }
    None
}

/// Mask secret-looking values in free text: `Authorization: ...`, `Bearer X`,
/// `Basic X`, `<secret word>[=:] X` (also glued like `PGPASSWORD=`),
/// `--password X`, URL userinfo, `curl -u user:pass`, and token shapes
/// (`sk-`, `ghp_`, `github_pat_`, `glpat-`, `tskey-`).
pub fn redact_text(s: &str) -> String {
    let bytes = s.as_bytes();
    let lower = s.to_ascii_lowercase();
    let lb = lower.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some((start, end)) = secret_span(bytes, lb, i) {
            out.push_str(&s[last..start]);
            out.push_str("[redacted]");
            last = end;
            i = end.max(i + 1);
            continue;
        }
        i += 1;
    }
    out.push_str(&s[last..]);
    out
}

fn secret_key(k: &str) -> bool {
    let k = k.to_ascii_lowercase();
    k == "key"
        || k.ends_with("_key")
        || k.ends_with("-key")
        || k.contains("token") && !k.contains("tokens")
        || ["secret", "password", "passwd", "cookie", "apikey", "authorization", "x-n4"].iter().any(|w| k.contains(w))
}

/// Redact a JSON value in place: string values under secret-named keys become
/// "[redacted]", every other string goes through `redact_text`.
pub fn redact_value(v: &mut Value) {
    match v {
        Value::String(s) => {
            let r = redact_text(s);
            if r != *s {
                *s = r;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(redact_value),
        Value::Object(m) => {
            for (k, val) in m.iter_mut() {
                if secret_key(k) && val.is_string() {
                    *val = Value::String("[redacted]".into());
                } else {
                    redact_value(val);
                }
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- generic

/// Cap strings at `max_str` chars and arrays at `max_items` (recursive).
pub fn cap_value(v: &Value, max_str: usize, max_items: usize) -> Value {
    match v {
        Value::String(s) => Value::String(cap_str(s, max_str)),
        Value::Array(a) => {
            let mut out: Vec<Value> = a.iter().take(max_items).map(|x| cap_value(x, max_str, max_items)).collect();
            if a.len() > max_items {
                out.push(json!(format!("+{} more", a.len() - max_items)));
            }
            Value::Array(out)
        }
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), cap_value(x, max_str, max_items))).collect()),
        _ => v.clone(),
    }
}

pub fn cap_str(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", head)
}

/// Head + tail of a long text with a marker in between (`max` in chars).
pub fn head_tail(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let h = max * 2 / 3;
    let t = max - h;
    let head: String = s.chars().take(h).collect();
    let tail: String = s.chars().skip(n - t).collect();
    format!("{}\n…[{} chars cut]…\n{}", head, n - h - t, tail)
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_boundary(s: &str, mut i: usize) -> usize {
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Head + tail of a long text within `max` BYTES (cut on char boundaries;
/// the marker is counted in the budget).
pub fn head_tail_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let marker_room = 40;
    let budget = max.saturating_sub(marker_room);
    let h = floor_boundary(s, budget * 2 / 3);
    let t = ceil_boundary(s, s.len() - (budget - budget * 2 / 3));
    format!("{}\n…[{} bytes cut]…\n{}", &s[..h], t - h, &s[t..])
}

/// Text output → {"text"} (redacted, head+tail capped at `max` bytes).
pub fn text_block(s: &str, max: usize) -> Value {
    json!({"text": head_tail_bytes(&redact_text(s.trim_end()), max)})
}

/// Text output → {"text"} capped at `max` chars (the max_chars argument).
pub fn text_block_chars(s: &str, max: usize) -> Value {
    json!({"text": head_tail(&redact_text(s.trim_end()), max)})
}

fn round(x: f64, places: i32) -> Value {
    let p = 10f64.powi(places);
    let r = (x * p).round() / p;
    if r.fract() == 0.0 && r.abs() < 1e15 {
        json!(r as i64)
    } else {
        json!(r)
    }
}

fn gib(bytes: Option<f64>) -> Value {
    bytes.map(|b| round(b / 1_073_741_824.0, 1)).unwrap_or(Value::Null)
}

fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| x.as_f64())
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

/// Last `n` lines containing `grep` (ASCII case-insensitive fixed string).
pub fn filter_lines(text: &str, grep: Option<&str>, n: usize, max_line: usize) -> Value {
    let needle = grep.map(|g| g.to_ascii_lowercase());
    // Redact BEFORE matching: otherwise `matched` would leak masked values
    // one guessed character at a time.
    let all: Vec<String> = text.lines().map(redact_text).collect();
    let matched: Vec<&String> = match &needle {
        Some(g) => all.iter().filter(|l| l.to_ascii_lowercase().contains(g.as_str())).collect(),
        None => all.iter().collect(),
    };
    let skip = matched.len().saturating_sub(n);
    let lines: Vec<Value> = matched[skip..].iter().map(|l| json!(cap_str(l, max_line))).collect();
    let mut m = Map::new();
    m.insert("lines".into(), Value::Array(lines));
    m.insert("scanned".into(), json!(all.len()));
    if needle.is_some() {
        m.insert("matched".into(), json!(matched.len()));
    }
    Value::Object(m)
}

// ---------------------------------------------------------------- systemd

struct UnitRow<'a> {
    name: &'a str,
    active: &'a str,
    sub: &'a str,
}

/// UnitList stdout: list-units rows, then `--- restarts` and Id=/NRestarts=
/// pairs. Names drop `.service`; timers/sockets keep their suffix.
fn unit_rows(text: &str) -> (Vec<UnitRow<'_>>, Info) {
    let (list, rest) = text.split_once("--- restarts").unwrap_or((text, ""));
    let mut rows = Vec::new();
    for line in list.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        let raw = cols[0].trim_start_matches('●');
        let raw = if raw.is_empty() { cols[1] } else { raw };
        let name = raw.strip_suffix(".service").unwrap_or(raw);
        let off = if cols[0] == "●" { 1 } else { 0 };
        if cols.len() < 4 + off {
            continue;
        }
        rows.push(UnitRow { name, active: cols[2 + off], sub: cols[3 + off] });
    }
    let mut restarts = Map::new();
    let mut since: Vec<(String, i64)> = Vec::new();
    let mut now = None;
    let mut id = String::new();
    for line in rest.lines() {
        if let Some(v) = line.strip_prefix("Id=") {
            id = v.trim().strip_suffix(".service").unwrap_or(v.trim()).to_string();
        } else if let Some(v) = line.strip_prefix("NRestarts=") {
            if let Ok(n) = v.trim().parse::<u64>() {
                restarts.insert(id.clone(), json!(n));
            }
        } else if let Some(v) = line.strip_prefix("StateChangeTimestamp=") {
            // `--timestamp=unix`: "@1797599295"; empty when it never changed.
            if let Ok(s) = v.trim().trim_start_matches('@').parse::<i64>() {
                since.push((id.clone(), s));
            }
        } else if let Some(v) = line.strip_prefix("now=") {
            now = v.trim().parse::<i64>().ok();
        }
    }
    // Seconds in the current state (node wall clock - state change, both
    // CLOCK_REALTIME on the same node, so suspend does not inflate them).
    let mut ages = Map::new();
    if let Some(now) = now {
        for (u, at) in since {
            if at > 0 && now >= at {
                ages.insert(u, json!((now - at) as u64));
            }
        }
    }
    (rows, Info { restarts, ages })
}

struct Info {
    restarts: Map<String, Value>,
    /// unit -> seconds in its current state (degraded candidates only).
    ages: Map<String, Value>,
}

/// A transitional state held this long is stuck, not just running a job.
pub const STUCK_S: u64 = 120;

/// A unit that is not settled: waiting to be restarted after a crash
/// (`auto-restart` = crash loop, always), or starting/stopping/reloading for
/// longer than STUCK_S (a oneshot running its job for a few seconds is
/// normal; when the age is unknown the transitional state still counts).
fn degraded(u: &UnitRow, info: &Info) -> bool {
    if u.sub == "auto-restart" {
        return true;
    }
    if !matches!(u.active, "activating" | "deactivating" | "reloading" | "refreshing" | "maintenance") {
        return false;
    }
    info.ages.get(u.name).and_then(|a| a.as_u64()).is_none_or(|a| a >= STUCK_S)
}

fn problem_lists(rows: &[UnitRow], info: &Info) -> (Vec<Value>, Vec<Value>) {
    let failed = rows.iter().filter(|u| u.active == "failed").map(|u| json!(u.name)).collect();
    let deg = rows
        .iter()
        .filter(|u| degraded(u, info))
        .map(|u| {
            let mut d = json!({"unit": u.name, "state": format!("{}/{}", u.active, u.sub)});
            if let Some(n) = info.restarts.get(u.name) {
                d["restarts"] = n.clone();
            }
            if let Some(a) = info.ages.get(u.name) {
                d["for_s"] = a.clone();
            }
            d
        })
        .collect();
    (failed, deg)
}

/// Compact unit list: counts per active/sub state, failed and degraded
/// (crash-loop) units; with `one_node` also the names of inactive units.
/// Healthy running units are counted, not listed (detail:"full" lists all).
pub fn unit_list(text: &str, one_node: bool) -> Value {
    let (rows, info) = unit_rows(text);
    let mut counts: Map<String, Value> = Map::new();
    for u in &rows {
        let k = format!("{}/{}", u.active, u.sub);
        let n = counts.get(&k).and_then(|x| x.as_u64()).unwrap_or(0) + 1;
        counts.insert(k, json!(n));
    }
    let (failed, deg) = problem_lists(&rows, &info);
    let mut out = json!({"n": rows.len(), "counts": counts, "failed": failed, "degraded": deg});
    if one_node {
        let idle: Vec<Value> = rows.iter().filter(|u| u.active == "inactive").map(|u| json!(u.name)).collect();
        out["inactive"] = json!(idle);
    }
    out
}

/// state=failed: only failed and degraded units (with NRestarts).
pub fn unit_problems(text: &str) -> Value {
    let (rows, info) = unit_rows(text);
    let (failed, deg) = problem_lists(&rows, &info);
    json!({"failed": failed, "degraded": deg})
}

/// journalctl lines: drop `-- Boot … --` / `-- No entries --` markers, then
/// the fixed-string filter; `empty:true` when no entry is left.
pub fn journal_lines(text: &str, grep: Option<&str>, n: usize, max_line: usize) -> Value {
    let mut boots = 0;
    let kept: Vec<&str> = text
        .lines()
        .filter(|l| {
            let t = l.trim();
            let marker = t.starts_with("-- ") && t.ends_with(" --");
            if marker && t.starts_with("-- Boot ") {
                boots += 1;
            }
            !marker && !t.is_empty()
        })
        .collect();
    let mut v = filter_lines(&kept.join("\n"), grep, n, max_line);
    if boots > 0 {
        v["boots"] = json!(boots);
    }
    if v["lines"].as_array().is_some_and(|a| a.is_empty()) {
        v["empty"] = json!(true);
    }
    v
}

/// `systemctl show -p ...` → {Key: value} without empty/unset values.
pub fn unit_show(text: &str) -> Value {
    let mut m = Map::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim();
            if v.is_empty() || v == "[not set]" || (k == "MemoryCurrent" && v.starts_with("1844674")) {
                continue;
            }
            let val = match k {
                "MemoryCurrent" => v.parse::<f64>().map(|b| json!(format!("{}M", (b / 1_048_576.0).round()))).unwrap_or(json!(v)),
                "NRestarts" | "MainPID" | "ExecMainStatus" => v.parse::<i64>().map(|x| json!(x)).unwrap_or(json!(v)),
                _ => json!(v),
            };
            m.insert(k.to_string(), val);
        }
    }
    Value::Object(m)
}

// ---------------------------------------------------------------- models

/// n4-modeld `/status` → {max_loaded, default_llm, cache_gb, state: {state: [ids]}, inflight?}.
pub fn modeld_status(v: &Value) -> Value {
    let mut by_state: Map<String, Value> = Map::new();
    let mut inflight = Map::new();
    if let Some(models) = v.get("models").and_then(|m| m.as_object()) {
        for (id, m) in models {
            let st = m.get("state").and_then(|x| x.as_str()).unwrap_or("?").to_string();
            by_state.entry(st).or_insert_with(|| json!([])).as_array_mut().unwrap().push(json!(id));
            if let Some(n) = m.get("inflight").and_then(|x| x.as_u64()).filter(|n| *n > 0) {
                inflight.insert(id.clone(), json!(n));
            }
        }
    }
    let mut out = Map::new();
    out.insert("max_loaded".into(), v.get("max_loaded").cloned().unwrap_or(Value::Null));
    out.insert("default_llm".into(), v.get("default_llm").cloned().unwrap_or(Value::Null));
    if let Some(c) = v.get("cache") {
        out.insert("cache_gb".into(), json!(format!("{}/{}", c.get("used_gb").and_then(|x| x.as_f64()).map(|x| x.round()).unwrap_or(0.0), c.get("budget_gb").and_then(|x| x.as_f64()).unwrap_or(0.0))));
    }
    out.insert("state".into(), Value::Object(by_state));
    // Always present: unit.restart n4-modeld and model.unload need 0.
    let total: u64 = inflight.values().filter_map(|x| x.as_u64()).sum();
    out.insert("inflight_total".into(), json!(total));
    if !inflight.is_empty() {
        out.insert("inflight".into(), Value::Object(inflight));
    }
    Value::Object(out)
}

// ---------------------------------------------------------------- econd

pub fn econd_board(v: &Value) -> Value {
    let nodes: Vec<Value> = v
        .get("nodes")
        .and_then(|n| n.as_array())
        .map(|a| {
            a.iter()
                .map(|n| {
                    let models: Vec<&String> = n.get("models").and_then(|m| m.as_object()).map(|m| m.keys().collect()).unwrap_or_default();
                    json!({
                        "node": s(n, "node"),
                        "alive": n.get("alive").cloned().unwrap_or(Value::Null),
                        "slots": format!("{}/{}", n.get("slots_free").and_then(|x| x.as_u64()).unwrap_or(0), n.get("slots_total").and_then(|x| x.as_u64()).unwrap_or(0)),
                        "models": models,
                        "warm": n.get("warm").cloned().unwrap_or(json!([]))
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let live: Map<String, Value> = v
        .get("leases")
        .and_then(|l| l.as_object())
        .map(|m| m.iter().map(|(k, x)| (k.clone(), json!(x.get("live").and_then(|l| l.as_array()).map(|a| a.len()).unwrap_or(0)))).collect())
        .unwrap_or_default();
    json!({
        "nodes": nodes,
        "jobs": v.get("jobs").cloned().unwrap_or(Value::Null),
        "queued": v.get("queued").and_then(|q| q.as_array()).map(|a| a.len()).unwrap_or(0),
        "live_leases": live
    })
}

pub fn econd_speedcards(v: &Value) -> Value {
    let mut rows = Map::new();
    if let Some(nodes) = v.as_object() {
        for (node, models) in nodes {
            if let Some(ms) = models.as_object() {
                for (model, c) in ms {
                    rows.insert(
                        format!("{}/{}", node, model),
                        json!({"tg": c.get("tg_median"), "pp": c.get("pp_median"), "vram_mib": c.get("vram_mib"), "ram_mib": c.get("ram_mib")}),
                    );
                }
            }
        }
    }
    Value::Object(rows)
}

pub fn econd_place(v: &Value) -> Value {
    let ranked: Vec<Value> = v
        .get("ranked")
        .and_then(|r| r.as_array())
        .map(|a| a.iter().map(|r| json!({"node": r.get("node"), "status": r.get("status"), "score": r.get("score"), "failed": r.get("failed")})).collect())
        .unwrap_or_default();
    json!({
        "workload": v.get("workload"), "decision": v.get("decision"), "chosen": v.get("chosen"),
        "adapter": v.get("adapter"), "reasons": v.get("reasons"), "ranked": ranked,
        "fallback_used": v.get("fallback_used"), "elapsed_ms": v.get("elapsed_ms")
    })
}

pub fn econd_ledger(v: &Value) -> Value {
    let rows: Vec<Value> = v
        .get("rows")
        .and_then(|r| r.as_array())
        .map(|a| {
            a.iter()
                .map(|r| {
                    let b = r.get("body").cloned().unwrap_or(Value::Null);
                    json!({"ts": r.get("ts"), "kind": r.get("kind"), "op_id": r.get("op_id"),
                           "decision": b.get("decision"), "chosen": b.get("chosen"), "reason": b.get("reason")})
                })
                .collect()
        })
        .unwrap_or_default();
    json!({"rows": rows})
}

// ---------------------------------------------------------------- monitor

fn labels_str(m: &Value) -> String {
    m.as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| if k == "__name__" { v.as_str().unwrap_or("").to_string() } else { format!("{}={}", k, v.as_str().unwrap_or("")) })
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default()
}

fn num(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| v.as_f64())
}

/// Prometheus instant query → [{m, v}] (≤100 series).
pub fn prom_query(v: &Value) -> Value {
    let data = v.get("data").cloned().unwrap_or(Value::Null);
    let rt = s(&data, "resultType").to_string();
    match rt.as_str() {
        "vector" => {
            let res = data.get("result").and_then(|r| r.as_array()).cloned().unwrap_or_default();
            let rows: Vec<Value> = res
                .iter()
                .take(100)
                .map(|r| json!({"m": labels_str(&r["metric"]), "v": r.get("value").and_then(|x| x.get(1)).and_then(num).map(|x| round(x, 4))}))
                .collect();
            json!({"type": "vector", "n": res.len(), "rows": rows})
        }
        "matrix" => prom_range(v, 240, 0),
        _ => json!({"type": rt, "result": data.get("result")}),
    }
}

/// Points kept per varying series at most.
pub const RANGE_SERIES_MAX: usize = 60;

/// Prometheus range → per series {m, last, min, max, n, points}. A series
/// whose value never changes is collapsed to {m, const, n} (no points). The
/// varying series share `budget` points; `points_step_s` is the real spacing
/// of the kept points (the query step times the sampling stride).
pub fn prom_range(v: &Value, budget: usize, step_s: u64) -> Value {
    let res = v.pointer("/data/result").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    let parsed: Vec<(String, Vec<(i64, f64)>)> = res
        .iter()
        .take(20)
        .map(|r| {
            let pts: Vec<(i64, f64)> = r
                .get("values")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(|p| Some((p.get(0)?.as_f64()? as i64, num(p.get(1)?)?))).collect())
                .unwrap_or_default();
            (labels_str(&r["metric"]), pts)
        })
        .collect();
    let constant = |pts: &[(i64, f64)]| pts.windows(2).all(|w| w[0].1 == w[1].1);
    let varying = parsed.iter().filter(|(_, p)| !p.is_empty() && !constant(p)).count().max(1);
    let per_series = (budget / varying).clamp(2, RANGE_SERIES_MAX);
    let mut stride_max = 1usize;
    let series: Vec<Value> = parsed
        .iter()
        .map(|(m, pts)| {
            if pts.is_empty() {
                return json!({"m": m, "n": 0});
            }
            if constant(pts) {
                return json!({"m": m, "const": round(pts[0].1, 4), "n": pts.len()});
            }
            let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
            for (_, x) in pts {
                lo = lo.min(*x);
                hi = hi.max(*x);
            }
            let stride = pts.len().div_ceil(per_series).max(1);
            stride_max = stride_max.max(stride);
            let mut sampled: Vec<Value> = pts.iter().step_by(stride).map(|(t, x)| json!([t, round(*x, 4)])).collect();
            if let Some((t, x)) = pts.last() {
                if !(pts.len() - 1).is_multiple_of(stride) {
                    sampled.push(json!([t, round(*x, 4)]));
                }
            }
            json!({"m": m, "last": round(pts[pts.len() - 1].1, 4), "min": round(lo, 4), "max": round(hi, 4), "n": pts.len(), "points": sampled})
        })
        .collect();
    let mut out = json!({"type": "matrix", "n": res.len(), "series": series});
    if res.len() > 20 {
        out["shown"] = json!(20);
    }
    if step_s > 0 {
        out["points_step_s"] = json!(step_s * stride_max as u64);
    }
    out
}

pub fn am_alerts(alerts: &Value, silences: &Value) -> Value {
    let mut firing = Vec::new();
    let mut silenced = Vec::new();
    for a in alerts.as_array().cloned().unwrap_or_default() {
        let l = &a["labels"];
        let row = json!({
            "name": l.get("alertname"), "severity": l.get("severity"), "instance": l.get("instance").or(l.get("node")),
            "summary": a.pointer("/annotations/summary").and_then(|x| x.as_str()).map(|x| cap_str(x, 160)),
            "since": a.get("startsAt")
        });
        if a.pointer("/status/state").and_then(|x| x.as_str()) == Some("suppressed") {
            silenced.push(row);
        } else {
            firing.push(row);
        }
    }
    let sil: Vec<Value> = silences
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter(|x| x.pointer("/status/state").and_then(|s| s.as_str()) == Some("active"))
        .map(|x| {
            let m: Vec<String> = x.get("matchers").and_then(|m| m.as_array()).map(|a| a.iter().map(|m| format!("{}={}", s(m, "name"), s(m, "value"))).collect()).unwrap_or_default();
            json!({"id": x.get("id"), "matchers": m, "ends": x.get("endsAt"), "by": x.get("createdBy"), "comment": cap_str(s(x, "comment"), 120)})
        })
        .collect();
    json!({"firing": firing, "silenced": silenced, "silences": sil})
}

pub fn prom_targets(v: &Value) -> Value {
    let t = v.pointer("/data/activeTargets").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    let mut up = 0;
    let mut down = Vec::new();
    for x in &t {
        if s(x, "health") == "up" {
            up += 1;
        } else {
            down.push(json!({"job": x.pointer("/labels/job"), "instance": x.pointer("/labels/instance"), "health": x.get("health"), "error": cap_str(s(x, "lastError"), 160)}));
        }
    }
    json!({"up": up, "down": down})
}

pub fn mesh_resources(v: &Value) -> Value {
    let mut out = Map::new();
    if let Some(rts) = v.get("runtimes").and_then(|r| r.as_object()) {
        for (name, r) in rts {
            let m = &r["metrics"];
            let gpus: Vec<Value> = m.get("gpus").and_then(|g| g.as_array()).map(|a| a.iter().map(|g| json!({
                "util": g.get("util"), "temp": g.get("temp"),
                "vram_gib": format!("{}/{}", gib(f(g, "vram_used")), gib(f(g, "vram_total")))
            })).collect()).unwrap_or_default();
            let disks: Vec<Value> = m.get("disks").and_then(|d| d.as_array()).map(|a| a.iter().map(|d| {
                let (t, fr) = (f(d, "total").unwrap_or(0.0), f(d, "free").unwrap_or(0.0));
                json!(format!("{} {}%", s(d, "mount"), if t > 0.0 { ((t - fr) / t * 100.0).round() } else { 0.0 }))
            }).collect()).unwrap_or_default();
            let zram_used: f64 = m.get("zram").and_then(|z| z.as_array()).map(|a| a.iter().filter_map(|z| f(z, "used")).sum()).unwrap_or(0.0);
            let mut e = json!({
                "fresh": r.get("fresh"), "src": r.get("source"),
                "cpus": m.get("cpu_logical"), "load1": f(m, "load1").map(|x| round(x, 2)),
                "mem_avail_gib": format!("{}/{}", gib(f(m, "memory_available")), gib(f(m, "memory_total"))),
                "swap_used_gib": gib(f(m, "swap_used")), "zram_used_gib": gib(Some(zram_used)),
                "disks": disks
            });
            if !gpus.is_empty() {
                e["gpus"] = json!(gpus);
            }
            out.insert(name.clone(), e);
        }
    }
    Value::Object(out)
}

/// `/proc/swaps` + membus sources → {swaps:[{dev,size_mib,used_mib,prio}], sources:[..]}.
pub fn membus(text: &str) -> Value {
    let (swaps_txt, src_txt) = text.split_once("---").unwrap_or((text, ""));
    let swaps: Vec<Value> = swaps_txt
        .lines()
        .skip(1)
        .filter_map(|l| {
            let c: Vec<&str> = l.split_whitespace().collect();
            if c.len() < 5 {
                return None;
            }
            let kib = |x: &str| x.parse::<f64>().map(|k| (k / 1024.0).round() as i64).unwrap_or(0);
            Some(json!({"dev": c[0], "size_mib": kib(c[2]), "used_mib": kib(c[3]), "prio": c[4].parse::<i64>().unwrap_or(0)}))
        })
        .collect();
    let sources: Vec<Value> = src_txt.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).map(|l| json!(l.split_whitespace().collect::<Vec<_>>().join(" "))).collect();
    json!({"swaps": swaps, "sources": sources})
}

/// n4-syscheck --json → {status, passed, total, wall_ms, checks} (optionally one check).
pub fn syscheck(v: &Value, label_prefix: Option<&str>) -> Value {
    let checks: Vec<Value> = v
        .get("checks")
        .and_then(|c| c.as_array())
        .map(|a| {
            a.iter()
                .filter(|c| label_prefix.map(|p| s(c, "label").starts_with(p)).unwrap_or(true))
                .map(|c| json!({"label": c.get("label"), "ok": c.get("ok"), "ms": f(c, "ms").map(|x| round(x, 0)), "detail": cap_str(&redact_text(s(c, "detail")), 160)}))
                .collect()
        })
        .unwrap_or_default();
    if label_prefix.is_some() {
        // One check asked for: its own numbers; the whole run (n4-syscheck
        // always runs every check) is reported as run_*.
        let passed = checks.iter().filter(|c| c["ok"] == json!(true)).count();
        return json!({"status": if passed == checks.len() { "clear" } else { "degraded" }, "passed": passed, "total": checks.len(), "checks": checks,
                      "run": format!("{}/{} {}, {} ms", v.get("passed").and_then(|x| x.as_u64()).unwrap_or(0), v.get("total").and_then(|x| x.as_u64()).unwrap_or(0), s(v, "status"), f(v, "wall_ms").unwrap_or(0.0).round())});
    }
    json!({"status": v.get("status"), "passed": v.get("passed"), "total": v.get("total"), "wall_ms": f(v, "wall_ms").map(|x| round(x, 0)), "checks": checks})
}

/// n4-syscheck telemetry → per online device one compact row, offline names
/// listed once; zero/absent sensors (0 °C, no battery, no GPU) are dropped.
pub fn telemetry(v: &Value) -> Value {
    let mut online = Map::new();
    let mut offline = Vec::new();
    for d in v.get("devices").and_then(|x| x.as_array()).cloned().unwrap_or_default() {
        let name = s(&d, "name").to_string();
        if d.get("online") != Some(&Value::Bool(true)) {
            offline.push(json!(name));
            continue;
        }
        let pair = |u: &str, t: &str| match (f(&d, u), f(&d, t)) {
            (Some(a), Some(b)) if b > 0.0 => Some(json!(format!("{}/{}", round(a, 1), round(b, 1)))),
            _ => None,
        };
        let mut row = Map::new();
        let mut put = |k: &str, x: Option<Value>| {
            if let Some(x) = x {
                row.insert(k.into(), x);
            }
        };
        let pos = |k: &str, p: i32| f(&d, k).filter(|x| *x > 0.0).map(|x| round(x, p));
        put("cores", pos("cores", 0));
        put("load1", pos("load1", 2));
        put("ram_gb", pair("ram_used_gb", "ram_total_gb"));
        put("swap_gb", pair("swp_used_gb", "swp_total_gb"));
        put("temp_c", pos("temp_c", 0));
        put("disk_pct", pos("disk_pct", 0));
        put("bat_pct", pos("bat_pct", 0));
        put("rtt_ms", pos("rtt_ms", 0));
        put("vram_mb", pair("vram_used_mb", "vram_total_mb"));
        put("gpu_pct", pos("gpu_pct", 0));
        put("gpu_temp", pos("gpu_temp", 0));
        online.insert(name, Value::Object(row));
    }
    let mut out = json!({"devices": online, "offline": offline});
    if let Some(mp) = v.get("mem_pool") {
        out["mem_pool"] = mp.clone();
    }
    out
}

// ---------------------------------------------------------------- notify

/// ntfy JSON lines → last n messages {t, title, prio, tags, msg ≤300}.
pub fn ntfy(text: &str, n: usize) -> Value {
    let msgs: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|m| s(m, "event") == "message")
        .map(|m| {
            let t = m.get("time").and_then(|t| t.as_u64()).map(|t| crate::util::iso_from_ms(t * 1000)).unwrap_or_default();
            let mut row = json!({"t": t, "msg": cap_str(&redact_text(s(&m, "message")), 300)});
            if let Some(x) = m.get("title").and_then(|x| x.as_str()) {
                row["title"] = json!(cap_str(&redact_text(x), 120));
            }
            // ntfy omits priority when it is the default (3): always say it.
            row["prio"] = m.get("priority").cloned().unwrap_or(json!(3));
            if let Some(tg) = m.get("tags") {
                row["tags"] = tg.clone();
            }
            row
        })
        .collect();
    let skip = msgs.len().saturating_sub(n);
    json!({"total": msgs.len(), "messages": msgs[skip..].to_vec(), "untrusted": true})
}

// ---------------------------------------------------------------- memory

/// rag `/v1/rag/status` (30 KB raw) → summary without the per-db lists.
pub fn rag_status(v: &Value) -> Value {
    let not_ready: Vec<Value> = v
        .get("dbs")
        .and_then(|d| d.as_array())
        .map(|a| a.iter().filter(|d| d.get("ready") != Some(&Value::Bool(true))).map(|d| json!({"corpus": d.get("corpus"), "reason": d.get("reason")})).collect())
        .unwrap_or_default();
    let mut out = Map::new();
    for k in ["service", "version", "ready", "total", "chunks_ready", "latent_ready", "latent_edges", "abstain", "low_confidence", "model_id", "generation", "scanned_at", "uptime_s"] {
        if let Some(x) = v.get(k) {
            out.insert(k.into(), x.clone());
        }
    }
    out.insert("corpora".into(), json!(v.get("dbs").and_then(|d| d.as_array()).map(|a| a.len()).unwrap_or(0)));
    out.insert("not_ready".into(), Value::Array(not_ready));
    if let Some(e) = v.get("embed") {
        out.insert("embed".into(), e.clone());
    }
    Value::Object(out)
}

/// rag neighbors/history for an id the latent index does not know: no corpus
/// and nothing found (a known node always has its corpus).
pub fn rag_unknown_id(act: &str, v: &Value) -> bool {
    if !matches!(s(v, "status"), "MISSING_EVIDENCE" | "SOURCE_UNAVAILABLE") {
        return false;
    }
    if act == "neighbors" {
        v.get("corpus").is_none_or(|c| c.is_null()) && v.get("neighbors").and_then(|n| n.as_array()).is_none_or(|a| a.is_empty())
    } else {
        v.get("chain").and_then(|n| n.as_array()).is_none_or(|a| a.is_empty())
    }
}

/// Keep `k` from an object when it is not null/false/empty.
fn keep(dst: &mut Map<String, Value>, src: &Value, k: &str, as_k: &str) {
    if let Some(x) = src.get(k) {
        let empty = x.is_null() || x == &Value::Bool(false) || x.as_array().is_some_and(|a| a.is_empty()) || x.as_str().is_some_and(|s| s.is_empty());
        if !empty {
            dst.insert(as_k.into(), cap_value(x, 300, 20));
        }
    }
}

/// rag neighbors: per neighbor {node_id, rel, dir, w, locator[, depth>1,
/// state≠CANDIDATE_LINK, snippet]}; corpus/via/factors that repeat the query
/// are dropped (detail:"full" keeps them).
pub fn rag_neighbors(v: &Value) -> Value {
    let corpus = s(v, "corpus").to_string();
    let rows: Vec<Value> = v
        .get("neighbors")
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|n| {
            let mut m = Map::new();
            m.insert("node_id".into(), n.get("node_id").cloned().unwrap_or(Value::Null));
            keep(&mut m, n, "relation", "rel");
            keep(&mut m, n, "dir", "dir");
            if let Some(w) = f(n, "weight") {
                m.insert("w".into(), round(w, 3));
            }
            keep(&mut m, n, "locator", "locator");
            if n.get("depth").and_then(|d| d.as_u64()).unwrap_or(1) > 1 {
                keep(&mut m, n, "depth", "depth");
            }
            if s(n, "link_state") != "CANDIDATE_LINK" {
                keep(&mut m, n, "link_state", "state");
            }
            if s(n, "corpus") != corpus {
                keep(&mut m, n, "corpus", "corpus");
            }
            keep(&mut m, n, "snippet", "snippet");
            keep(&mut m, n, "stub", "stub");
            Value::Object(m)
        })
        .collect();
    let mut out = Map::new();
    for k in ["node_id", "corpus", "status", "truncated", "notes", "generation", "authority_boundary"] {
        keep(&mut out, v, k, k);
    }
    out.insert("neighbors".into(), Value::Array(rows));
    Value::Object(out)
}

/// rag history: chain entries without sha256/null snippets/repeated corpus.
pub fn rag_history(v: &Value) -> Value {
    let chain: Vec<Value> = v
        .get("chain")
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|c| {
            let mut m = Map::new();
            for k in ["node_id", "evidence_class", "locator", "observed", "authored", "marks", "relations", "snippet", "stub"] {
                keep(&mut m, c, k, k);
            }
            for k in ["newer", "older"] {
                if let Some(a) = c.get(k).and_then(|x| x.as_array()).filter(|a| !a.is_empty()) {
                    m.insert(k.into(), json!(a.iter().map(|x| format!("{} {}", s(x, "relation"), s(x, "node_id"))).collect::<Vec<_>>()));
                }
            }
            Value::Object(m)
        })
        .collect();
    let mut out = Map::new();
    for k in ["node_id", "status", "truncated", "cycle_nodes", "notes", "generation", "authority_boundary"] {
        keep(&mut out, v, k, k);
    }
    out.insert("chain".into(), Value::Array(chain));
    Value::Object(out)
}

pub fn archive_list(v: &Value) -> Value {
    let items: Vec<Value> = v
        .get("items")
        .and_then(|i| i.as_array())
        .map(|a| {
            a.iter()
                .map(|i| {
                    let t = f(i, "created").map(|c| crate::util::iso_from_ms((c * 1000.0) as u64)).unwrap_or_default();
                    json!({"id": i.get("id"), "status": i.get("status"), "platform": i.get("platform"),
                           "title": i.get("title").and_then(|x| x.as_str()).map(|x| cap_str(x, 80)),
                           "url": cap_str(s(i, "url"), 120), "created": t})
                })
                .collect()
        })
        .unwrap_or_default();
    json!({"items": items})
}

pub fn archive_info(v: &Value) -> Value {
    let mut out = Map::new();
    for k in ["id", "url", "platform", "status", "stage", "error", "title", "uploader", "duration", "note", "surfaces"] {
        if let Some(x) = v.get(k).filter(|x| !x.is_null()) {
            out.insert(k.into(), cap_value(x, 300, 30));
        }
    }
    Value::Object(out)
}

// ---------------------------------------------------------------- misc

fn basename(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// One render block: state, progress, error, times; absolute paths reduced
/// to file names.
fn render_block(r: &Value) -> Value {
    let mut m = Map::new();
    for k in ["state", "program_id", "rundown_id", "ready_at", "note"] {
        keep(&mut m, r, k, k);
    }
    if let (Some(d), Some(t)) = (r.get("done").and_then(|x| x.as_u64()), r.get("total").and_then(|x| x.as_u64())) {
        if t > 0 {
            m.insert("done".into(), json!(format!("{}/{}", d, t)));
        }
    }
    if let Some(e) = r.get("error").and_then(|x| x.as_str()) {
        m.insert("error".into(), json!(cap_str(e, 160)));
    }
    if let Some(b) = f(r, "mp4_bytes") {
        m.insert("mp4_mb".into(), round(b / 1_048_576.0, 1));
    }
    if let Some(x) = f(r, "actual_duration_s") {
        m.insert("duration_s".into(), round(x, 0));
    }
    if let Some(p) = r.get("media_file").and_then(|x| x.as_str()) {
        m.insert("file".into(), json!(basename(p)));
    }
    Value::Object(m)
}

/// TV station /health → the state a caller needs; `program_render` is dropped
/// when it repeats program.render.
pub fn station(v: &Value) -> Value {
    let mut out = Map::new();
    for k in ["ok", "version", "box", "public", "rundown_id", "segments", "total_s", "sources"] {
        keep(&mut out, v, k, k);
    }
    if let Some(r) = v.get("render") {
        out.insert("render".into(), render_block(r));
    }
    if let Some(p) = v.get("program") {
        let mut pm = Map::new();
        for k in ["program_id", "batch_id", "media_ready", "total_s", "test"] {
            keep(&mut pm, p, k, k);
        }
        if let Some(r) = p.get("render") {
            pm.insert("render".into(), render_block(r));
        }
        out.insert("program".into(), Value::Object(pm));
    }
    if let Some(pr) = v.get("program_render") {
        let same = v.pointer("/program/render/program_id") == pr.get("program_id") && v.pointer("/program/render/state") == pr.get("state");
        if !same {
            out.insert("program_render".into(), render_block(pr));
        }
    }
    if let Some(t) = v.pointer("/tts/voice").or_else(|| v.pointer("/tts/engine")) {
        out.insert("tts".into(), json!(format!("{} {}", s(&v["tts"], "engine"), t.as_str().unwrap_or(""))));
    }
    Value::Object(out)
}

/// Split a fixed-width table row on runs of 2+ spaces (cells may contain
/// single spaces).
fn cells(line: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line.trim();
    while !rest.is_empty() && out.len() + 1 < max {
        match rest.find("  ") {
            Some(i) => {
                out.push(rest[..i].trim().to_string());
                rest = rest[i..].trim_start();
            }
            None => break,
        }
    }
    if !rest.is_empty() {
        out.push(rest.trim().to_string());
    }
    out
}

/// `rustctl routes` table → rows [task, node, model, backend] (header and
/// rule lines dropped).
pub fn routes_rows(text: &str) -> Vec<Value> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with("TASK") && !l.trim().chars().all(|c| c == '-' || c == '='))
        .map(|l| json!(cells(&redact_text(l), 4)))
        .collect()
}

/// `n4agent inv` (static text) → section → names (group lines in brackets
/// become sub-keys); quota_agents keep their short note. detail:"full" has
/// the whole text.
pub fn agent_inv(text: &str) -> Value {
    let first = text.lines().next().unwrap_or("");
    let as_of = first.split(|c: char| !(c.is_ascii_digit() || c == '-')).find(|t| t.len() == 10 && t.matches('-').count() == 2).unwrap_or("");
    let mut sections: Vec<(String, Value)> = Vec::new();
    let mut group: Option<String> = None;
    for line in text.lines().skip(1) {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(name) = t.strip_prefix("== ") {
            sections.push((name.trim().to_string(), json!([])));
            group = None;
            continue;
        }
        let Some((sec, val)) = sections.last_mut() else { continue };
        if t.starts_with('[') && t.ends_with(']') {
            let g = t.trim_matches(|c| c == '[' || c == ']');
            let g = g.split(" (").next().unwrap_or(g).to_string();
            if !val.is_object() {
                *val = json!({});
            }
            val[&g] = json!([]);
            group = Some(g);
            continue;
        }
        let c = cells(&redact_text(t), 2);
        let name = c.first().cloned().unwrap_or_default();
        let item = if sec == "quota_agents" { json!(format!("{}: {}", name, cap_str(c.get(1).map(|x| x.as_str()).unwrap_or(""), 70))) } else { json!(cap_str(&name, 40)) };
        match (&group, val.is_object()) {
            (Some(g), true) => {
                if let Some(a) = val[g.as_str()].as_array_mut() {
                    a.push(item)
                }
            }
            _ => {
                if let Some(a) = val.as_array_mut() {
                    a.push(item)
                }
            }
        }
    }
    let mut sec = Map::new();
    for (k, v) in sections {
        sec.insert(k, v);
    }
    json!({"as_of": as_of, "static": true, "note": "static inventory file: no live quota or usage; detail:\"full\" has the descriptions", "sections": sec})
}

/// Netconsole tail (node already handled UFW lines and appended
/// `#ufw_hidden=N` and `#scanned=N`) → last n lines (fixed-string grep on
/// redacted text), each ≤ max_line chars, oldest dropped beyond `max_bytes`.
/// `scanned` is the number of log lines the node read, not the kept ones.
pub fn netconsole(text: &str, grep: Option<&str>, n: usize, max_line: usize, max_bytes: usize) -> Value {
    let mut hidden = None;
    let mut scanned = None;
    let body: Vec<&str> = text
        .lines()
        .filter(|l| {
            if let Some(x) = l.strip_prefix("#ufw_hidden=") {
                hidden = x.trim().parse::<u64>().ok();
                false
            } else if let Some(x) = l.strip_prefix("#scanned=") {
                scanned = x.trim().parse::<u64>().ok();
                false
            } else {
                true
            }
        })
        .collect();
    let mut v = filter_lines(&body.join("\n"), grep, n, max_line);
    if let Some(s) = scanned {
        v["scanned"] = json!(s);
    }
    if let Some(a) = v.get_mut("lines").and_then(|l| l.as_array_mut()) {
        let mut total: usize = a.iter().map(|x| x.as_str().map(|s| s.len() + 3).unwrap_or(0)).sum();
        let mut cut = 0;
        while total > max_bytes && !a.is_empty() {
            total -= a[0].as_str().map(|s| s.len() + 3).unwrap_or(0);
            a.remove(0);
            cut += 1;
        }
        if cut > 0 {
            v["cut_oldest"] = json!(cut);
        }
    }
    if let Some(h) = hidden.filter(|h| *h > 0) {
        v["ufw_hidden"] = json!(h);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_text_patterns() {
        let t = "Authorization: Bearer abc.def\nbearer XYZ123 ok token=s3cr3t password: \"hunter2\" X-N4: deadbeef sk-EXAMPLEFAKE0000000000000000 monkey=1 tokens=5";
        let r = redact_text(t);
        assert!(!r.contains("abc.def") && !r.contains("XYZ123") && !r.contains("s3cr3t"), "{}", r);
        assert!(!r.contains("hunter2") && !r.contains("deadbeef") && !r.contains("QRST"), "{}", r);
        assert!(r.contains("monkey=1") && r.contains("tokens=5") && r.contains(" ok "), "{}", r);
        assert_eq!(redact_text("api_key=zz, next"), "api_key=[redacted], next");
        assert_eq!(redact_text("çay key: v ü"), "çay key: [redacted] ü");
    }

    #[test]
    fn redacts_review_shapes() {
        let cases = [
            ("https://dnd:hunter2@host/x", "https://dnd:[redacted]@host/x"),
            ("curl -u admin:hunter2 http://x", "curl -u admin:[redacted] http://x"),
            ("run --password hunter2 now", "run --password [redacted] now"),
            ("pass=hunter2", "pass=[redacted]"),
            ("PGPASSWORD=hunter2 psql", "PGPASSWORD=[redacted] psql"),
            ("Authorization=Basic aGk6aGk=", "Authorization=[redacted]"),
            ("t ghp_EXAMPLEFAKE0000000000000000 x", "t ghp_[redacted] x"),
            ("tskey-auth-CHANGE_ME", "tskey-[redacted]"),
            ("pwd: s3cret auth=abc", "pwd: [redacted] auth=[redacted]"),
            ("token 0123456789abcdefABCD", "token [redacted]"),
        ];
        for (inp, want) in cases {
            assert_eq!(redact_text(inp), want, "{}", inp);
        }
        // Readable text stays readable.
        for keep in ["token expired", "journalctl -u n4-modeld", "systemctl --user show x", "ssh://git@github.com/x", "passed: 12", "monkey=1", "https://host/path?a=1", "PGPASSWORD_FILE"] {
            assert_eq!(redact_text(keep), keep);
        }
    }

    #[test]
    fn filter_lines_matches_redacted_text_only() {
        let t = "x token=abc123 y\nother\n";
        // Guessing the secret's characters must not change `matched`.
        assert_eq!(filter_lines(t, Some("token=a"), 5, 300)["matched"], json!(0));
        assert_eq!(filter_lines(t, Some("abc"), 5, 300)["matched"], json!(0));
        assert_eq!(filter_lines(t, Some("token=[redacted]"), 5, 300)["matched"], json!(1));
    }

    #[test]
    fn byte_caps_hold_for_multibyte_text() {
        let s = "─".repeat(10_000) + "ş";
        let ht = head_tail_bytes(&s, 4000);
        assert!(ht.len() <= 4000, "{}", ht.len());
        assert!(ht.ends_with('ş') && ht.contains("bytes cut"));
        assert!(text_block(&s, 2000)["text"].as_str().unwrap().len() <= 2000);
        assert_eq!(head_tail_bytes("kısa", 100), "kısa");
    }

    #[test]
    fn redacts_json_keys() {
        let mut v = json!({"api_key": "x", "token": "y", "max_tokens": 5, "note": "cookie=abc", "nested": [{"password": "p"}]});
        redact_value(&mut v);
        assert_eq!(v, json!({"api_key": "[redacted]", "token": "[redacted]", "max_tokens": 5, "note": "cookie=[redacted]", "nested": [{"password": "[redacted]"}]}));
    }

    #[test]
    fn unit_list_and_show() {
        let l = unit_list("n4-modeld.service loaded active running n4 model daemon\nn4-rpc.service loaded failed failed RPC\nn4-x.timer loaded active waiting t\n", false);
        assert_eq!(l, json!({"n": 3, "counts": {"active/running": 1, "failed/failed": 1, "active/waiting": 1}, "failed": ["n4-rpc"], "degraded": []}));
        let s = unit_show("ActiveState=active\nMainPID=42\nMemoryCurrent=104857600\nResult=success\nActiveEnterTimestamp=\nUnitFileState=[not set]\n");
        assert_eq!(s, json!({"ActiveState": "active", "MainPID": 42, "MemoryCurrent": "100M", "Result": "success"}));
    }

    #[test]
    fn filter_lines_fixed_string_tail() {
        let t = "a ERROR 1\nb ok\nc error 2\nd [x.*] 3\n";
        assert_eq!(filter_lines(t, Some("error"), 1, 300), json!({"lines": ["c error 2"], "scanned": 4, "matched": 2}));
        // Regex metacharacters are literal.
        assert_eq!(filter_lines(t, Some("[x.*]"), 5, 300)["matched"], json!(1));
        assert_eq!(filter_lines(t, None, 2, 300)["lines"], json!(["c error 2", "d [x.*] 3"]));
    }

    #[test]
    fn modeld_and_econd_reducers() {
        let st = json!({"models": {"brain": {"state": "cached", "inflight": 0}, "router": {"state": "cached", "inflight": 2}, "ocr": {"state": "cold", "inflight": 0}},
                        "max_loaded": 1, "default_llm": "brain", "cache": {"used_gb": 76.7, "budget_gb": 150.0}});
        assert_eq!(modeld_status(&st), json!({"max_loaded": 1, "default_llm": "brain", "cache_gb": "77/150", "state": {"cached": ["brain", "router"], "cold": ["ocr"]}, "inflight_total": 2, "inflight": {"router": 2}}));
        let b = json!({"nodes": [{"node": "server_node", "alive": true, "models": {"tiny": "router", "embed": "embed"}, "warm": [], "slots_free": 0, "slots_total": 2, "cards": {"x": 1}}],
                       "jobs": {"queued": 0, "done": 3}, "queued": [], "leases": {"server_node": {"live": [1, 2]}}});
        assert_eq!(econd_board(&b), json!({"nodes": [{"node": "server_node", "alive": true, "slots": "0/2", "models": ["embed", "tiny"], "warm": []}], "jobs": {"queued": 0, "done": 3}, "queued": 0, "live_leases": {"server_node": 2}}));
    }

    #[test]
    fn prom_reducers() {
        let q = json!({"status": "success", "data": {"resultType": "vector", "result": [{"metric": {"__name__": "up", "job": "node"}, "value": [1.0, "1"]}]}});
        assert_eq!(prom_query(&q), json!({"type": "vector", "n": 1, "rows": [{"m": "up,job=node", "v": 1}]}));
        let vals: Vec<Value> = (0..200).map(|i| json!([1000 + i * 15, format!("{}", i as f64 / 2.0)])).collect();
        let r = json!({"data": {"resultType": "matrix", "result": [{"metric": {"job": "x"}, "values": vals}]}});
        let out = prom_range(&r, 60, 15);
        let s0 = &out["series"][0];
        assert_eq!(s0["n"], json!(200));
        assert_eq!(s0["min"], json!(0));
        assert_eq!(s0["max"], json!(99.5));
        assert_eq!(s0["last"], json!(99.5));
        assert!(s0["points"].as_array().unwrap().len() <= 61);
        assert_eq!(s0["points"].as_array().unwrap().last().unwrap(), &json!([1000 + 199 * 15, 99.5]));
        // Stride 4 over a 15 s step: the kept points are 60 s apart.
        assert_eq!(out["points_step_s"], json!(60));
    }

    #[test]
    fn rag_status_drops_db_list() {
        let dbs: Vec<Value> = (0..49).map(|i| json!({"corpus": format!("c{}", i), "ready": i != 3, "reason": if i == 3 { json!("missing") } else { Value::Null }, "path": "/long/path"})).collect();
        let v = json!({"service": "n4rag-serve", "version": "0.9.0", "ready": 48, "total": 49, "dbs": dbs, "latent": dbs, "abstain": 0.5});
        let r = rag_status(&v);
        assert_eq!(r["corpora"], json!(49));
        assert_eq!(r["not_ready"], json!([{"corpus": "c3", "reason": "missing"}]));
        assert!(r.get("dbs").is_none() && r.get("latent").is_none());
        assert!(r.to_string().len() < 400);
    }

    #[test]
    fn ntfy_and_membus_and_syscheck() {
        let t = "{\"event\":\"open\"}\n{\"event\":\"message\",\"time\":1797600000,\"title\":\"t\",\"message\":\"token=abc down\",\"priority\":4}\nnot json\n";
        let n = ntfy(t, 10);
        assert_eq!(n["total"], json!(1));
        assert_eq!(n["messages"][0]["msg"], json!("token=[redacted] down"));
        assert_eq!(n["untrusted"], json!(true));
        let m = membus("Filename Type Size Used Priority\n/swap/swapfile file 25165820 5436204 100\n/dev/nbd0 partition 6291452 0 5\n---\ngpu_node   workstation      10809  5     /dev/nbd0\n");
        assert_eq!(m, json!({"swaps": [{"dev": "/swap/swapfile", "size_mib": 24576, "used_mib": 5309, "prio": 100}, {"dev": "/dev/nbd0", "size_mib": 6144, "used_mib": 0, "prio": 5}], "sources": ["gpu_node workstation 10809 5 /dev/nbd0"]}));
        let sc = json!({"status": "degraded", "passed": 12, "total": 13, "wall_ms": 512.3, "checks": [{"label": "Tailscale mesh", "ok": true, "ms": 3.2, "detail": "ok"}, {"label": "SSH tabs", "ok": false, "ms": 3000.0, "detail": "timeout"}]});
        assert_eq!(syscheck(&sc, Some("SSH tabs"))["checks"], json!([{"label": "SSH tabs", "ok": false, "ms": 3000, "detail": "timeout"}]));
        assert_eq!(syscheck(&sc, None)["checks"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn caps() {
        assert_eq!(cap_str("abcdef", 4), "abc…");
        let v = cap_value(&json!({"a": ["x", "y", "z"]}), 10, 2);
        assert_eq!(v, json!({"a": ["x", "y", "+1 more"]}));
        let ht = head_tail(&"x".repeat(100), 30);
        assert!(ht.contains("chars cut") && ht.len() < 70);
    }

    // ---- 0.3.1 regressions (live-030 findings)

    #[test]
    fn crash_loops_and_stuck_starts_are_degraded() {
        // server_node n4-rpc auto-restart loop and gpu_node n4-power-android_phone stuck in
        // start-pre were invisible to state=failed (only active==failed).
        // n4-job is a oneshot 5 s into its run: normal, not degraded.
        let t = "n4-rpc.service loaded activating auto-restart RPC\nn4-power-android_phone.service loaded activating start-pre p\nn4-job.service loaded activating start j\nn4-modeld.service loaded active running m\nn4-old.service loaded failed failed o\nn4-eye.service loaded inactive dead e\nn4-eye.timer loaded active waiting t\n--- restarts\nId=n4-rpc.service\nNRestarts=19818\nStateChangeTimestamp=@1797600999\n\nId=n4-power-android_phone.service\nNRestarts=0\nStateChangeTimestamp=@1797600100\n\nId=n4-job.service\nNRestarts=0\nStateChangeTimestamp=@1797600995\n\nId=n4-old.service\nNRestarts=3\nStateChangeTimestamp=\nnow=1797601000\n";
        let p = unit_problems(t);
        assert_eq!(p, json!({"failed": ["n4-old"], "degraded": [
            {"unit": "n4-rpc", "state": "activating/auto-restart", "restarts": 19818, "for_s": 1},
            {"unit": "n4-power-android_phone", "state": "activating/start-pre", "restarts": 0, "for_s": 900}]}));
        let all = unit_list(t, false);
        assert_eq!(all["n"], json!(7));
        assert_eq!(all["counts"]["activating/auto-restart"], json!(1));
        assert!(all.get("units").is_none() && all.get("inactive").is_none());
        assert_eq!(unit_list(t, true)["inactive"], json!(["n4-eye"]));
        // A bullet column (non-plain output) does not shift the columns.
        assert_eq!(unit_problems("● n4-x.service loaded failed failed x\n")["failed"], json!(["n4-x"]));
    }

    #[test]
    fn unit_age_ignores_suspended_time() {
        // Review 0.3.1: age was /proc/uptime (counts suspend) minus a
        // CLOCK_MONOTONIC stamp (does not), so after a 2 h suspend a oneshot
        // 5 s into its run read ~7205 s and was listed as stuck. The 0.3.0
        // shape of that node's output no longer yields an age at all; the
        // wall-clock shape gives the real 5 s.
        let head = "n4-job.service loaded activating start j\n--- restarts\nId=n4-job.service\nNRestarts=0\n";
        let old = format!("{}StateChangeTimestampMonotonic=1000000000\nuptime=8205.00\n", head);
        assert_eq!(unit_problems(&old)["degraded"][0].get("for_s"), None);
        let new = format!("{}StateChangeTimestamp=@1797600995\nnow=1797601000\n", head);
        assert_eq!(unit_problems(&new), json!({"failed": [], "degraded": []}));
    }

    #[test]
    fn compact_list_is_small_for_a_big_node() {
        let mut t = String::new();
        for i in 0..67 {
            t.push_str(&format!("n4-unit-number-{}.service loaded active running some description\n", i));
        }
        let one = unit_list(&t, true).to_string();
        assert!(one.len() < 200, "{} {}", one.len(), one);
    }

    #[test]
    fn journal_markers_are_not_entries() {
        let v = journal_lines("-- No entries --\n", None, 5, 300);
        assert_eq!(v["lines"], json!([]));
        assert_eq!(v["empty"], json!(true));
        let t = "a 1\n-- Boot 4641c40060f648e8a747d47daef15488 --\nb 2\n-- Boot 20dc --\nc 3\nd 4\n";
        let v = journal_lines(t, None, 3, 300);
        assert_eq!(v["lines"], json!(["b 2", "c 3", "d 4"]));
        assert_eq!(v["boots"], json!(2));
        assert!(v.get("empty").is_none());
    }

    #[test]
    fn constant_range_series_collapse_and_share_a_budget() {
        let flat: Vec<Value> = (0..241).map(|i| json!([1000 + i * 15, "1"])).collect();
        let res: Vec<Value> = (0..18).map(|i| json!({"metric": {"job": format!("j{}", i)}, "values": flat})).collect();
        let r = json!({"data": {"resultType": "matrix", "result": res}});
        let out = prom_range(&r, 240, 15);
        assert!(out.to_string().len() < 1200, "{}", out.to_string().len());
        assert_eq!(out["series"][0], json!({"m": "job=j0", "const": 1, "n": 241}));
        // Varying series split the budget.
        let vary: Vec<Value> = (0..241).map(|i| json!([1000 + i * 15, format!("{}", i % 7)])).collect();
        let res: Vec<Value> = (0..6).map(|i| json!({"metric": {"job": format!("v{}", i)}, "values": vary})).collect();
        let out = prom_range(&json!({"data": {"result": res}}), 240, 15);
        let pts: usize = out["series"].as_array().unwrap().iter().map(|s| s["points"].as_array().unwrap().len()).sum();
        assert!(pts <= 240 + 6, "{}", pts);
        assert_eq!(out["points_step_s"], json!(15 * 7));
    }

    #[test]
    fn single_syscheck_reports_its_own_totals() {
        let sc = json!({"status": "clear", "passed": 13, "total": 13, "wall_ms": 271.0, "checks": [{"label": "n4-orca :8896", "ok": true, "ms": 1.0, "detail": "HTTP 401"}, {"label": "ADB devices", "ok": true, "ms": 1.0, "detail": "3"}]});
        let v = syscheck(&sc, Some("n4-orca"));
        assert_eq!(v["passed"], json!(1));
        assert_eq!(v["total"], json!(1));
        assert_eq!(v["run"], json!("13/13 clear, 271 ms"));
        assert!(v.get("wall_ms").is_none());
    }

    #[test]
    fn telemetry_compact_drops_zero_sensors() {
        let v = json!({"devices": [
            {"name": "workstation", "online": true, "cores": 16, "disk_pct": 41, "freq_ghz": 2.0, "gpu_pct": 0.0, "gpu_temp": 68.6, "gpu_watts": 2.7, "ram_total_gb": 15.32, "ram_used_gb": 9.61, "swp_total_gb": 46.25, "swp_used_gb": 10.66, "temp_c": 90.0, "thr_run": 7, "thr_tot": 3566, "vram_total_mb": 8188, "vram_used_mb": 173},
            {"name": "console_node", "online": true, "bat_pct": 0, "cores": 8, "temp_c": 0.0, "gpu_temp": 0.0, "load1": 3.93, "ram_total_gb": 6.24, "ram_used_gb": 3.5},
            {"name": "laptop_node", "online": false, "cores": 0}], "mem_pool": {"remote_devs": 7}, "wall_ms": 1546.4});
        let t = telemetry(&v);
        assert_eq!(t["offline"], json!(["laptop_node"]));
        assert_eq!(t["devices"]["console_node"], json!({"cores": 8, "load1": 3.93, "ram_gb": "3.5/6.2"}));
        assert_eq!(t["devices"]["workstation"]["vram_mb"], json!("173/8188"));
        assert!(t["devices"]["workstation"].get("thr_tot").is_none());
        assert!(t.to_string().len() < v.to_string().len() * 2 / 3);
    }

    #[test]
    fn netconsole_hides_ufw_and_caps_bytes() {
        let mut t = String::new();
        for i in 0..50 {
            t.push_str(&format!("[{}.0] nvidia: event {} {}\n", i, i, "x".repeat(150)));
        }
        t.push_str("#ufw_hidden=4321\n");
        let v = netconsole(&t, None, 40, 240, 4000);
        assert_eq!(v["ufw_hidden"], json!(4321));
        assert!(v.to_string().len() < 4400, "{}", v.to_string().len());
        assert!(v["cut_oldest"].as_u64().unwrap() > 0);
        assert!(v["lines"].as_array().unwrap().last().unwrap().as_str().unwrap().starts_with("[49.0]"));
        let g = netconsole(&t, Some("event 7 "), 10, 240, 4000);
        assert_eq!(g["matched"], json!(1));
    }

    #[test]
    fn ntfy_always_has_prio() {
        let t = "{\"event\":\"message\",\"time\":1797600000,\"message\":\"a\"}\n{\"event\":\"message\",\"time\":1797600001,\"message\":\"b\",\"priority\":5}\n";
        let n = ntfy(t, 10);
        assert_eq!(n["messages"][0]["prio"], json!(3));
        assert_eq!(n["messages"][1]["prio"], json!(5));
    }

    #[test]
    fn rag_unknown_ids_and_compact_neighbors() {
        let missing = json!({"corpus": null, "neighbors": [], "status": "MISSING_EVIDENCE", "node_id": "workstation.claude_memory:000"});
        assert!(rag_unknown_id("neighbors", &missing));
        let unavailable = json!({"chain": [], "status": "SOURCE_UNAVAILABLE", "notes": ["no latent db for corpus \"\""]});
        assert!(rag_unknown_id("history", &unavailable));
        let nb = |i: u32| json!({"corpus": "workstation.claude_memory", "depth": 1, "dir": "in", "factors": {"evidence_class": 0.6, "freshness": 0.94}, "link_state": "CANDIDATE_LINK",
            "locator": "~/.claude/projects/-home-dnd/memory/x.md#L7-12", "node_id": format!("workstation.claude_memory:{:032x}", i), "relation": "WIKILINK", "snippet": null, "stub": false,
            "via": "workstation.claude_memory:683a", "weight": 0.601038});
        let v = json!({"authority_boundary": "RETRIEVAL_ONLY_NOT_TRUTH_CANON_OR_EXECUTION_AUTHORITY", "corpus": "workstation.claude_memory", "elapsed_ms": 0.4, "generation": "lat.g0001",
            "neighbors": (0..5).map(nb).collect::<Vec<_>>(), "node_id": "workstation.claude_memory:683a", "notes": [], "status": "SATISFIED", "truncated": true});
        assert!(!rag_unknown_id("neighbors", &v));
        // A known node without links (corpus set) is an answer, not not_found.
        assert!(!rag_unknown_id("neighbors", &json!({"corpus": "workstation.claude_memory", "neighbors": [], "status": "MISSING_EVIDENCE"})));
        let c = rag_neighbors(&v);
        assert_eq!(c["neighbors"][0], json!({"node_id": format!("workstation.claude_memory:{:032x}", 0), "rel": "WIKILINK", "dir": "in", "w": 0.601, "locator": "~/.claude/projects/-home-dnd/memory/x.md#L7-12"}));
        assert_eq!(c["authority_boundary"], v["authority_boundary"]);
        assert!(c.to_string().len() * 5 < v.to_string().len() * 3, "{} vs {}", c.to_string().len(), v.to_string().len());
        let h = json!({"chain": [{"authored": null, "corpus": "c", "evidence_class": "DECISION", "locator": "l", "marks": [], "newer": [], "older": [{"node_id": "c:1", "relation": "SUPERSEDED_BY_HINT"}], "node_id": "c:2", "observed": "t", "relations": ["SUPERSEDED_BY_HINT"], "sha256": "f9c8", "snippet": null, "stub": false}], "status": "SATISFIED", "node_id": "c:2", "truncated": false, "cycle_nodes": 0});
        let hc = rag_history(&h);
        assert_eq!(hc["chain"][0], json!({"node_id": "c:2", "evidence_class": "DECISION", "locator": "l", "observed": "t", "relations": ["SUPERSEDED_BY_HINT"], "older": ["SUPERSEDED_BY_HINT c:1"]}));
    }

    #[test]
    fn station_drops_paths_and_duplicate_render() {
        let render = json!({"actual_duration_s": 600.256, "done": 11, "error": null, "ffmpeg": true, "hls_file": "/home/user/x/program.m3u8", "media_file": "/home/user/x/program.mp4", "mp4_bytes": 11260367, "program_id": "pg-2a", "ready_at": "2026-11-29T07:50:32", "ready_program_id": "pg-2a", "seconds": 0.5, "state": "ready", "total": 11});
        let mut pr = render.clone();
        pr["note"] = json!("from previous run");
        let v = json!({"box": "100.64.0.16:5555", "ok": true, "port": 8798, "program": {"batch_id": "b", "media_ready": true, "program_id": "pg-2a", "render": render, "test": false, "total_s": 600.0},
            "program_render": pr, "public": "http://100.64.0.13:8798", "render": {"done": 2, "error": "RuntimeError('ffmpeg ident-0: Invalid argument')", "state": "error", "total": 27, "ready_at": "2026-11-26T02:55:02", "rundown_id": "rd-1"},
            "rundown_id": "rd-1", "segments": 27, "sources": {"archive": "ok"}, "total_s": 523.5, "tts": {"engine": "piper", "voice": "tr_TR-dfki-medium.onnx"}, "version": "0.2.0"});
        let c = station(&v);
        let t = c.to_string();
        assert!(!t.contains("/home/"), "{}", t);
        assert!(c.get("program_render").is_none());
        assert_eq!(c["render"]["state"], json!("error"));
        assert_eq!(c["program"]["render"]["file"], json!("program.mp4"));
        assert!(t.len() < 700, "{}", t.len());
    }

    #[test]
    fn routes_and_agent_inventory_parse() {
        let t = "TASK         NODE          MODEL                                      BACKEND\n-----------------------------\nembed        server_node        Qwen3-Embedding-0.6B-Q8_0.gguf             llamacpp-n4modeld (/v1/embeddings)\nbrain        workstation           Qwen3.5-9B-Q4_K_M.gguf                     llamacpp-cuda (43 tok/s)\nfrontier     openrouter    auto / :free                               openrouter-api\n";
        let rows = routes_rows(t);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1], json!(["brain", "workstation", "Qwen3.5-9B-Q4_K_M.gguf", "llamacpp-cuda (43 tok/s)"]));
        assert_eq!(rows[2][2], json!("auto / :free"));
        assert!(routes_rows("TASK  NODE  MODEL  BACKEND\n-------\n").is_empty());
        let inv = "n4 cheap/free inventory, 2026-12-06. cost: 0 = local electricity only.\n\n== local_models\n  [workstation n4-modeld :8795 (on-demand, ttl 300s)]\n    brain                              gemma-4-12b IQ4_XS, 32K — default\n    router                             Qwen3.5-4B\n  [mini_node tinycell :8796]\n    qwen3-0.6b-asm                     always on\n\n== quota_agents\n  codex sol                                    n4agent code — everyday, ~1/5 Astra cost\n";
        let a = agent_inv(inv);
        assert_eq!(a["as_of"], json!("2026-12-06"));
        assert_eq!(a["static"], json!(true));
        assert_eq!(a["sections"]["local_models"]["workstation n4-modeld :8795"], json!(["brain", "router"]));
        assert_eq!(a["sections"]["local_models"]["mini_node tinycell :8796"], json!(["qwen3-0.6b-asm"]));
        assert_eq!(a["sections"]["quota_agents"], json!(["codex sol: n4agent code — everyday, ~1/5 Astra cost"]));
    }

    #[test]
    fn modeld_list_always_says_inflight() {
        let st = json!({"models": {"small-chat": {"state": "running", "inflight": 0}}, "max_loaded": 2, "default_llm": "small-chat"});
        assert_eq!(modeld_status(&st)["inflight_total"], json!(0));
    }
}
