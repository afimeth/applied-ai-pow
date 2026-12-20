//! `new4_act`: the one gated write tool (core 0.3.0, owner decisions of
//! 2026-12-18 in docs/services/DESIGN.md).
//!
//! Every write runs as ONE fixed template (`templates.rs`) through the target
//! node's gateway `new4_shell_exec` with the caller's `operation_id` passed
//! through, so the gateway keeps the receipt and `new4_operation_receipt`
//! answers after a timeout. Idle preconditions, deny lists and rate limits are
//! checked in core BEFORE anything is sent. `what=help` is a read.
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Map, Value};

use super::http::{err, fetch_json, refused};
use super::reduce as r;
use super::templates::{base64, PubTopic, Tpl};
use super::{bad, gsrc, norm_gw_err, ro_operation_id, valid_unit, Ctx, Out};
use crate::route::NODES;
use crate::util::{iso_from_ms, now_ms};

pub const WHATS: [&str; 7] = [
    "help",
    "unit.restart",
    "notify.publish",
    "sentinel.message",
    "alert.silence",
    "alert.expire",
    "model.unload",
];

/// Units that are restarted only after an idle check on that node.
pub const GUARDED_UNITS: [&str; 3] = ["n4-modeld", "n4-sentinel", "n4-econd"];

/// Message cap (chars, prefix included) and per-topic interval.
pub const MSG_MAX: usize = 1000;
pub const RATE_MS: u64 = 60_000;
/// No sentinel `wake=` line in the last 2 min.
pub const SENTINEL_QUIET_S: i64 = 120;

/// Never restarted: the authority path (gateway, every tunnel into it,
/// watchdogs), the owner's live input sharing, and the rest of the DESIGN §2
/// hard deny list (swap mesh, thermal policy, netconsole, the n4ware mesh the
/// ware tools depend on). Matched on the unit name without `.service`; a
/// template instance is matched on its template prefix AND refused as a whole
/// in `unit_restart` (the instance can name any unit, see `template_instance`).
pub fn denied_unit(base: &str) -> Option<&'static str> {
    if base.starts_with("new4-realmdoor") || base.contains("tunnel") || base.contains("cloudflared") {
        return Some("gateway authority path (realmdoor / tunnel)");
    }
    if base.contains("watchdog") {
        return Some("watchdog (authority path)");
    }
    if base.starts_with("n4-glide") {
        return Some("owner input sharing (n4-glide)");
    }
    if base.starts_with("n4ware") {
        return Some("n4ware mesh (the ware tools depend on it)");
    }
    if base.starts_with("n4-membus") {
        return Some("swap / remote memory (n4-membus)");
    }
    if base.starts_with("n4-power") {
        return Some("thermal / admission policy (n4-power)");
    }
    if base.starts_with("n4-netconsole") {
        return Some("kernel log capture (n4-netconsole)");
    }
    None
}

/// `foo@bar.service` is a template instance. Its unit file can turn the
/// instance part into a dependency (`Requires=%i.service`), so restarting it
/// starts an arbitrary unit outside the n4/new4 prefix and the deny list
/// (n4-hold@systemd-exit.service would end the user manager). Never restarted.
pub fn template_instance(unit: &str) -> bool {
    unit.contains('@')
}

/// Unit name without a `.service` suffix (other unit types keep theirs).
pub fn unit_base(unit: &str) -> &str {
    unit.strip_suffix(".service").unwrap_or(unit)
}

// ------------------------------------------------------------------ operation ids

/// Caller operation_id: ^[A-Za-z0-9][A-Za-z0-9._:-]{7,99}$, and not `ro-…`
/// (reserved for the ids core generates for reads).
pub fn valid_operation_id(s: &str) -> bool {
    (8..=100).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
        && !s.starts_with("ro-")
}

static USED_OPS: Mutex<Option<VecDeque<String>>> = Mutex::new(None);
const USED_OPS_MAX: usize = 2048;

/// Require a fresh, valid operation_id (the gateway dedupes its own receipts;
/// this also covers direct-HTTP compute, which has no gateway receipt).
pub fn require_op(op: Option<&str>) -> Result<String, Value> {
    let op = op.ok_or_else(|| err("operation_id_required", "this action changes state or loads a model: pass a unique operation_id"))?;
    if !valid_operation_id(op) {
        return Err(bad("operation_id must match ^[A-Za-z0-9][A-Za-z0-9._:-]{7,99}$ and not start with ro-"));
    }
    let g = USED_OPS.lock().unwrap();
    if g.as_ref().map(|q| q.iter().any(|x| x == op)).unwrap_or(false) {
        return Err(err("duplicate_operation_id", "operation_id already used in this core process; read new4_operation_receipt or use a new id"));
    }
    Ok(op.to_string())
}

/// True when this core process already used `op`.
pub fn op_seen(op: &str) -> bool {
    USED_OPS.lock().unwrap().as_ref().map(|q| q.iter().any(|x| x == op)).unwrap_or(false)
}

/// Mark an operation_id used (right before the write is sent).
pub fn mark_op_used(op: &str) {
    let mut g = USED_OPS.lock().unwrap();
    let q = g.get_or_insert_with(VecDeque::new);
    q.push_back(op.to_string());
    while q.len() > USED_OPS_MAX {
        q.pop_front();
    }
}

// ------------------------------------------------------------------ rate limit

static RATE: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
pub const RATE_FILE: &str = "act-rate.json";

fn rate_path(dir: &Path) -> PathBuf {
    dir.join(RATE_FILE)
}

/// A lock older than this is a crashed holder's leftover and is broken.
const RATE_LOCK_STALE_MS: u128 = 10_000;
const RATE_LOCK_WAIT_MS: u64 = 3_000;

/// Cross-process exclusive section on `<dir>/act-rate.json.lock` (O_EXCL
/// create; removed on drop). Every core process on a host shares the
/// services.json directory, so this serializes their read-modify-write of
/// act-rate.json. None = could not get the lock in time.
struct DirLock(PathBuf);

impl DirLock {
    fn acquire(dir: &Path) -> Option<DirLock> {
        let _ = fs::create_dir_all(dir);
        let p = dir.join(format!("{}.lock", RATE_FILE));
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(RATE_LOCK_WAIT_MS);
        loop {
            match fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                Ok(_) => return Some(DirLock(p)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = fs::metadata(&p)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .map(|age| age.as_millis() > RATE_LOCK_STALE_MS)
                        .unwrap_or(false);
                    if stale {
                        let _ = fs::remove_file(&p);
                        continue;
                    }
                }
                Err(_) => return None,
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn read_rate(d: &Path) -> Map<String, Value> {
    fs::read_to_string(rate_path(d))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn write_rate(d: &Path, m: Map<String, Value>) -> bool {
    let tmp = d.join(format!("{}.tmp{}", RATE_FILE, std::process::id()));
    fs::write(&tmp, Value::Object(m).to_string()).is_ok() && fs::rename(&tmp, rate_path(d)).is_ok()
}

/// Reserve one send on `key` (1 per RATE_MS). The last send time is kept in
/// memory and persisted under the state dir (tmp + rename) inside a
/// cross-process lock, so a restarted core and every other core process on
/// this host keep the limit. Across hosts the publish template enforces the
/// same limit on the publishing node (`templates::rate_gate`).
/// Err(retry_after_ms) when too soon (or the lock is busy).
pub fn rate_reserve(state_dir: Option<&Path>, key: &str, now: u64) -> Result<(), u64> {
    let mut g = RATE.lock().unwrap();
    let mem = g.get_or_insert_with(HashMap::new);
    let _lock = match state_dir {
        Some(d) => Some(DirLock::acquire(d).ok_or(1_000u64)?),
        None => None,
    };
    let mut disk = state_dir.map(read_rate).unwrap_or_default();
    let mem_key = format!("{}|{}", state_dir.map(|d| d.to_string_lossy().to_string()).unwrap_or_default(), key);
    let last = disk
        .get(key)
        .and_then(|v| v.as_u64())
        .into_iter()
        .chain(mem.get(&mem_key).copied())
        .max()
        .unwrap_or(0);
    if last > 0 && now < last + RATE_MS {
        return Err(last + RATE_MS - now);
    }
    mem.insert(mem_key, now);
    if let Some(d) = state_dir {
        disk.insert(key.to_string(), json!(now));
        write_rate(d, disk);
    }
    Ok(())
}

/// Undo a reservation when the gateway provably never ran the command.
pub fn rate_release(state_dir: Option<&Path>, key: &str, reserved_at: u64) {
    let mut g = RATE.lock().unwrap();
    let mem = g.get_or_insert_with(HashMap::new);
    let mem_key = format!("{}|{}", state_dir.map(|d| d.to_string_lossy().to_string()).unwrap_or_default(), key);
    if mem.get(&mem_key) == Some(&reserved_at) {
        mem.remove(&mem_key);
    }
    if let Some(d) = state_dir {
        // No lock = keep the reservation (fails safe: one extra minute of wait).
        let Some(_lock) = DirLock::acquire(d) else { return };
        let mut m = read_rate(d);
        if m.get(key).and_then(|v| v.as_u64()) == Some(reserved_at) {
            m.remove(key);
            write_rate(d, m);
        }
    }
}

// ------------------------------------------------------------------ persisted operation ids

/// Directory of claimed caller operation_ids for direct-HTTP compute (one
/// empty file per id, created with O_EXCL, so two core processes on a host
/// can never both claim one id, and a restarted core still refuses it).
pub const OPS_DIR: &str = "act-ops";
const OPS_KEEP_S: u64 = 7 * 24 * 3600;
static CLAIMS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Claim `op` under `<state_dir>/act-ops/` right before a direct request is
/// sent. Err(duplicate_operation_id, sent:false) when any core already used it.
/// No state dir = in-process ring only (USED_OPS).
pub fn claim_op(state_dir: Option<&Path>, op: &str) -> Result<(), Value> {
    let Some(d) = state_dir else { return Ok(()) };
    if !valid_operation_id(op) {
        return Err(bad("invalid operation_id"));
    }
    let dir = d.join(OPS_DIR);
    let _ = fs::create_dir_all(&dir);
    if CLAIMS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 256 == 0 {
        prune_ops(&dir);
    }
    match fs::OpenOptions::new().write(true).create_new(true).open(dir.join(op)) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let mut x = err("duplicate_operation_id", "operation_id already used by a core on this host; use a new id");
            x["sent"] = json!(false);
            Err(x)
        }
        // Unwritable state dir: the in-process ring still applies.
        Err(_) => Ok(()),
    }
}

fn prune_ops(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|a| a.as_secs() > OPS_KEEP_S).unwrap_or(false);
        if old {
            let _ = fs::remove_file(e.path());
        }
    }
}

// ------------------------------------------------------------------ write path

/// True when an error proves the write was never delivered.
pub fn not_sent(e: &Value) -> bool {
    e.get("sent") == Some(&Value::Bool(false))
        || matches!(e.get("class").and_then(|c| c.as_str()), Some("invalid_arguments" | "unroutable"))
}

/// Run a write template with the caller's operation_id. A timeout (gateway or
/// command) is `outcome:"unknown"`: read new4_operation_receipt, never retry.
pub fn run_write(ctx: &Ctx, node: &str, tpl: &Tpl, op: &str) -> Result<(String, Option<Value>), Value> {
    let cmd = tpl.render();
    if cmd.len() > 15_500 {
        return Err(err("too_large", "rendered command exceeds the gateway's 16000-char limit"));
    }
    mark_op_used(op);
    let unknown = |mut e: Value| {
        e["outcome"] = json!("unknown");
        e["hint"] = json!("read new4_operation_receipt(node, operation_id) before any retry");
        e
    };
    let out = ctx.gw.shell(node, &cmd, op, tpl.timeout_ms()).map_err(|e| {
        let sent_false = not_sent(&e);
        let timed = e.get("class").and_then(|c| c.as_str()) == Some("timeout") || e.get("outcome").and_then(|o| o.as_str()) == Some("unknown");
        let mut n = norm_gw_err(e, node, op);
        if sent_false {
            n["sent"] = json!(false);
            n
        } else if timed || n["class"] == json!("unreachable") {
            unknown(n)
        } else {
            n
        }
    })?;
    if out.timed_out || out.exit_code == 124 {
        return Err(unknown(json!({"class": "timeout", "detail": "command timed out on the node", "node": node, "operation_id": op})));
    }
    if out.exit_code != 0 {
        let msg = if out.stdout.trim().is_empty() { out.stderr.trim() } else { out.stdout.trim() };
        let class = match out.exit_code {
            3 if out.stdout.starts_with("unit_not_loaded") => "not_found",
            4 if out.stdout.starts_with("unsafe_dependency") => "denied",
            75 => "rate_limited",
            7 => "unreachable",
            22 => "http_error",
            28 => "timeout",
            127 => "not_installed",
            _ => "command_failed",
        };
        let mut e = json!({"class": class, "detail": r::cap_str(&r::redact_text(&format!("exit {}: {}", out.exit_code, msg)), 300), "node": node, "operation_id": op});
        if out.exit_code == 28 {
            e = unknown(e);
        }
        if out.exit_code == 75 {
            // Node-side fleet gate: nothing was published.
            let secs = out.stdout.trim().strip_prefix("rate_limited:").and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(60);
            e["retry_after_ms"] = json!(secs.max(1) * 1000);
            e["published"] = json!(false);
        }
        if out.exit_code == 4 && class == "denied" {
            e["restarted"] = json!(false);
        }
        if class == "not_found" {
            // The template only restarts a LOADED USER unit; a system unit
            // (or a typo) reads as not-found in the user manager.
            let st = out.stdout.trim().strip_prefix("unit_not_loaded:").unwrap_or("?").trim().to_string();
            e["detail"] = json!(format!("not a loaded user unit on {} (user manager LoadState={}); system units are never restarted by agents, nothing was restarted", node, st));
            e["restarted"] = json!(false);
        }
        if let Some(rr) = out.receipt_ref {
            e["receipt_ref"] = rr;
        }
        return Err(e);
    }
    Ok((out.stdout, out.receipt_ref))
}

/// Read template with a core-generated ro- id (preconditions).
fn run_read(ctx: &Ctx, what: &str, node: &str, tpl: &Tpl) -> Result<String, Value> {
    let op = ro_operation_id("new4_act", what);
    let out = ctx.gw.shell(node, &tpl.render(), &op, tpl.timeout_ms()).map_err(|e| norm_gw_err(e, node, &op))?;
    if out.timed_out || out.exit_code != 0 {
        return Err(json!({"class": "precondition_unknown", "detail": format!("idle check exit {}: {}", out.exit_code, r::cap_str(out.stderr.trim(), 200)), "node": node}));
    }
    Ok(out.stdout)
}

fn refuse(detail: impl Into<String>, extra: Value) -> Value {
    let mut e = json!({"class": "precondition_failed", "detail": detail.into(), "sent": false});
    if let (Some(m), Value::Object(x)) = (e.as_object_mut(), extra) {
        m.extend(x);
    }
    e
}

// ------------------------------------------------------------------ args

struct Sub<'a> {
    m: Map<String, Value>,
    _p: std::marker::PhantomData<&'a ()>,
}

impl<'a> Sub<'a> {
    fn new(v: Option<&'a Value>, allowed: &[&str]) -> Result<Sub<'a>, Value> {
        let m = match v {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => return Err(bad("args must be an object")),
        };
        for k in m.keys() {
            if !allowed.contains(&k.as_str()) {
                return Err(bad(format!("unknown key in args: {} (allowed: {})", k, allowed.join(","))));
            }
        }
        Ok(Sub { m, _p: std::marker::PhantomData })
    }
    fn str(&self, k: &str) -> Result<Option<String>, Value> {
        match self.m.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(bad(format!("args.{} must be a string", k))),
        }
    }
    fn req(&self, k: &str) -> Result<String, Value> {
        self.str(k)?.ok_or_else(|| bad(format!("args.{} is required", k)))
    }
    fn int(&self, k: &str, min: u64, max: u64, default: u64) -> Result<u64, Value> {
        match self.m.get(k) {
            None | Some(Value::Null) => Ok(default),
            Some(v) => v.as_u64().filter(|n| (min..=max).contains(n)).ok_or_else(|| bad(format!("args.{} must be an integer in {}..{}", k, min, max))),
        }
    }
}

fn text_ok(s: &str, max_chars: usize) -> bool {
    let n = s.chars().count();
    n >= 1 && n <= max_chars && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
}

/// ntfy Title header value: printable ASCII only (no header injection, no
/// encoding surprises), 1..80.
fn title_ok(s: &str) -> bool {
    (1..=80).contains(&s.len()) && s.bytes().all(|b| (0x20..0x7f).contains(&b))
}

pub fn valid_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

fn valid_label_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && (s.as_bytes()[0].is_ascii_alphabetic() || s.as_bytes()[0] == b'_')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// modeld model id (also a JSON value, never shell text unquoted).
pub fn valid_model_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-' | b'/')) && s != "all"
}

// ------------------------------------------------------------------ help

pub fn help() -> Value {
    json!({
        "rules": "operation_id required except help (8..100 chars [A-Za-z0-9._:-], unique, not ro-); runs one fixed command via that node's gateway new4_shell_exec (receipt there); outcome unknown -> new4_operation_receipt(node, operation_id), never retry; precondition_failed / rate_limited = nothing sent",
        "what": {
            "help": "this list (read)",
            "unit.restart": "node + args{unit}: n4*/new4* user unit loaded on node; n4-modeld/n4-sentinel/n4-econd only when idle (no inflight model / no sentinel run in last 2 min / empty econd queue); no template instances (@), never new4-realmdoor*, *tunnel*, *cloudflared*, *watchdog*, n4-glide*, n4ware*, n4-membus*, n4-power*, n4-netconsole*, system units; refused when a Requires/BindsTo/Requisite/Upholds dependency is outside n4*/new4*/targets/sockets/slices/mounts or a reverse PartOf/BindsTo unit is denied",
            "notify.publish": "args{message 1..1000, title? ascii<=80, priority? 1..5}: ntfy n4-alerts (owner phone) via server_node; prefixed [agent:<client>@<host>]; 1/min",
            "sentinel.message": "args{message 1..1000}: ntfy n4-sentinel-in (gpu_node sentinel inbox), prefixed [agent:<client>@<host> op:<id>]; 1/min",
            "alert.silence": "args{matchers [{name,value}] 1..5 incl. alertname, minutes 1..1440 (60), comment 1..200}: Alertmanager silence, createdBy agent:<client>@<host>",
            "alert.expire": "args{id uuid}: expire a silence whose createdBy starts with agent:",
            "model.unload": "node + args{model}: unload one running n4-modeld model with inflight 0 (never all/force)"
        }
    })
}

// ------------------------------------------------------------------ dispatch

pub(super) fn act(ctx: &Ctx, args: &Value) -> Result<Out, Value> {
    let a = super::Args::new(args, &["what", "node", "operation_id", "args"])?;
    let what = {
        let w = a.req("what")?;
        WHATS.iter().find(|x| **x == w).copied().ok_or_else(|| bad(format!("what must be one of {}", WHATS.join("|"))))?
    };
    if what == "help" {
        return Ok(Out::new(help(), "core", None));
    }
    let op = require_op(a.str("operation_id")?)?;
    let sub_v = args.get("args");
    match what {
        "unit.restart" => unit_restart(ctx, &a, sub_v, &op),
        "notify.publish" | "sentinel.message" => publish(ctx, what, &a, sub_v, &op),
        "alert.silence" => silence(ctx, &a, sub_v, &op),
        "alert.expire" => expire(ctx, &a, sub_v, &op),
        _ => unload(ctx, &a, sub_v, &op),
    }
}

fn done(data: Value, node: &str, rr: Option<Value>, op: &str, what: &str) -> Out {
    crate::util::log("act", json!({"what": what, "node": node, "op": op}));
    let mut d = data;
    if let Some(m) = d.as_object_mut() {
        m.insert("operation_id".into(), json!(op));
    }
    Out::new(d, gsrc(node), rr)
}

fn no_node_arg(a: &super::Args, fixed: &str) -> Result<(), Value> {
    match a.str("node")? {
        None => Ok(()),
        Some(n) if n == fixed => Ok(()),
        Some(n) => Err(bad(format!("node {:?} not allowed: this action always runs on {}", n, fixed))),
    }
}

fn unit_restart(ctx: &Ctx, a: &super::Args, sub_v: Option<&Value>, op: &str) -> Result<Out, Value> {
    let node = a.node(&NODES, None)?;
    let s = Sub::new(sub_v, &["unit"])?;
    let unit = s.req("unit")?;
    if !valid_unit(&unit) {
        return Err(bad("args.unit must match ^(n4|new4)[A-Za-z0-9@._-]{0,60}$ (user units only)"));
    }
    let base = unit_base(&unit);
    if let Some(why) = denied_unit(base) {
        return Err(err("denied", format!("{} is never restarted by agents: {}", unit, why)));
    }
    if template_instance(&unit) {
        return Err(err("denied", format!("{} is a template instance; never restarted by agents (the instance can pull in any unit)", unit)));
    }
    let mut checked = Value::Null;
    if let Some(g) = GUARDED_UNITS.iter().find(|g| **g == base) {
        checked = idle_check(ctx, g, &node)?;
    }
    let (out, rr) = run_write(ctx, &node, &Tpl::UnitRestart { unit: unit.clone() }, op)?;
    let mut data = r::unit_show(&out);
    if let Some(m) = data.as_object_mut() {
        m.insert("unit".into(), json!(unit));
        m.insert("restarted".into(), json!(true));
        if !checked.is_null() {
            m.insert("idle_check".into(), checked);
        }
    }
    Ok(done(data, &node, rr, op, "unit.restart"))
}

/// Idle precondition for a guarded unit; Ok(evidence) or Err(refusal).
fn idle_check(ctx: &Ctx, unit: &str, node: &str) -> Result<Value, Value> {
    match unit {
        "n4-modeld" => {
            let e = ctx.cfg.on_node(node, ctx.cfg.modeld_port).ok_or_else(|| refuse("no host configured for node", json!({})))?;
            match fetch_json(&e, "/status", None, 0) {
                Ok(v) => {
                    let busy: Map<String, Value> = v
                        .get("models")
                        .and_then(|m| m.as_object())
                        .map(|m| {
                            m.iter()
                                .filter_map(|(id, x)| x.get("inflight").and_then(|n| n.as_u64()).filter(|n| *n > 0).map(|n| (id.clone(), json!(n))))
                                .collect()
                        })
                        .unwrap_or_default();
                    if busy.is_empty() {
                        Ok(json!({"modeld": "idle"}))
                    } else {
                        Err(refuse("n4-modeld has inflight requests", json!({"inflight": busy})))
                    }
                }
                // Connection refused: nothing listens, no request can be in flight.
                // Any other failure (no route, DNS, timeout) refuses.
                Err(e) if refused(&e) => Ok(json!({"modeld": "not_listening"})),
                Err(e) => Err(refuse("cannot verify n4-modeld is idle", json!({"check_error": e}))),
            }
        }
        "n4-econd" => {
            let port = ctx.cfg.endpoint("econd").map(|e| e.port).unwrap_or(8797);
            let e = ctx.cfg.on_node(node, port).ok_or_else(|| refuse("no host configured for node", json!({})))?;
            match fetch_json(&e, "/board.json", None, 0) {
                Ok(v) => {
                    let q = v["jobs"]["queued"].as_u64().unwrap_or(0);
                    let l = v["jobs"]["leased"].as_u64().unwrap_or(0);
                    let arr = v.get("queued").and_then(|x| x.as_array()).map(|a| a.len()).unwrap_or(0);
                    if v.get("jobs").is_none() {
                        Err(refuse("econd /board.json has no jobs counts", json!({})))
                    } else if q + l + arr as u64 == 0 {
                        Ok(json!({"econd": "queue empty"}))
                    } else {
                        Err(refuse("n4-econd queue is not empty", json!({"queued": q.max(arr as u64), "leased": l})))
                    }
                }
                Err(e) if refused(&e) => Ok(json!({"econd": "not_listening"})),
                Err(e) => Err(refuse("cannot verify n4-econd queue is empty", json!({"check_error": e}))),
            }
        }
        _ => {
            let out = run_read(ctx, "sentinel-idle", node, &Tpl::SentinelIdle).map_err(|e| refuse("cannot verify n4-sentinel is idle", json!({"check_error": e})))?;
            let field = |k: &str| -> Option<i64> {
                out.lines().find_map(|l| l.strip_prefix(&format!("{}=", k))).and_then(|v| v.trim().parse::<i64>().ok())
            };
            let now = field("now").ok_or_else(|| refuse("sentinel idle check gave no time", json!({})))?;
            let engines = field("engines").unwrap_or(0);
            if engines > 0 {
                return Err(refuse("n4-sentinel has a run in progress", json!({"engines": engines})));
            }
            if let Some(last) = field("last_wake") {
                let age = now - last;
                if age < SENTINEL_QUIET_S {
                    return Err(refuse("n4-sentinel finished a run less than 2 min ago", json!({"last_run_age_s": age})));
                }
                return Ok(json!({"sentinel": "idle", "last_run_age_s": age}));
            }
            Ok(json!({"sentinel": "idle", "last_run_age_s": null}))
        }
    }
}

fn publish(ctx: &Ctx, what: &str, a: &super::Args, sub_v: Option<&Value>, op: &str) -> Result<Out, Value> {
    const NODE: &str = "server_node";
    no_node_arg(a, NODE)?;
    let sentinel = what == "sentinel.message";
    let s = if sentinel { Sub::new(sub_v, &["message"])? } else { Sub::new(sub_v, &["message", "title", "priority"])? };
    let msg = s.req("message")?;
    let prefix = if sentinel { format!("[{} op:{}] ", ctx.sender, op) } else { format!("[{}] ", ctx.sender) };
    let body = format!("{}{}", prefix, msg);
    if !text_ok(&msg, MSG_MAX) || body.chars().count() > MSG_MAX {
        return Err(bad(format!("args.message must be 1..{} chars including the {}-char sender prefix, no control characters except newline/tab", MSG_MAX, prefix.chars().count())));
    }
    let title = match s.str("title")? {
        None => ctx.sender.chars().filter(|c| c.is_ascii() && !c.is_ascii_control()).take(80).collect::<String>(),
        Some(t) if title_ok(&t) => t,
        Some(_) => return Err(bad("args.title must be 1..80 printable ASCII characters")),
    };
    let priority = s.int("priority", 1, 5, 3)? as u8;
    let topic = if sentinel { PubTopic::SentinelIn } else { PubTopic::Alerts };
    let now = now_ms();
    if let Err(wait) = rate_reserve(ctx.state_dir.as_deref(), topic.name(), now) {
        return Err(json!({"class": "rate_limited", "detail": format!("one message per minute on {}", topic.name()), "retry_after_ms": wait, "sent": false}));
    }
    let tpl = Tpl::NtfyPublish { topic, title, priority, body_b64: base64(body.as_bytes()) };
    let res = run_write(ctx, NODE, &tpl, op);
    let (out, rr) = match res {
        Ok(x) => x,
        Err(e) => {
            if not_sent(&e) {
                rate_release(ctx.state_dir.as_deref(), topic.name(), now);
            }
            return Err(e);
        }
    };
    let id = serde_json::from_str::<Value>(out.trim()).ok().and_then(|v| v.get("id").cloned()).unwrap_or(Value::Null);
    Ok(done(json!({"published": true, "topic": topic.name(), "id": id, "chars": body.chars().count()}), NODE, rr, op, what))
}

fn silence(ctx: &Ctx, a: &super::Args, sub_v: Option<&Value>, op: &str) -> Result<Out, Value> {
    const NODE: &str = "server_node";
    no_node_arg(a, NODE)?;
    let s = Sub::new(sub_v, &["matchers", "minutes", "comment"])?;
    let raw = s.m.get("matchers").and_then(|m| m.as_array()).ok_or_else(|| bad("args.matchers must be an array of {name,value}"))?;
    if raw.is_empty() || raw.len() > 5 {
        return Err(bad("args.matchers must have 1..5 entries"));
    }
    let mut matchers = Vec::new();
    for m in raw {
        let o = m.as_object().ok_or_else(|| bad("each matcher must be {name,value}"))?;
        if o.keys().any(|k| k != "name" && k != "value") {
            return Err(bad("matcher keys: name, value (exact, non-regex match)"));
        }
        let name = o.get("name").and_then(|x| x.as_str()).unwrap_or("");
        let value = o.get("value").and_then(|x| x.as_str()).unwrap_or("");
        if !valid_label_name(name) || !text_ok(value, 200) || value.contains('\n') {
            return Err(bad("matcher name must match ^[A-Za-z_][A-Za-z0-9_]{0,63}$, value 1..200 chars on one line"));
        }
        matchers.push(json!({"name": name, "value": value, "isRegex": false, "isEqual": true}));
    }
    if !matchers.iter().any(|m| m["name"] == json!("alertname")) {
        return Err(bad("matchers must include alertname (no blanket silences)"));
    }
    let minutes = s.int("minutes", 1, 1440, 60)?;
    let comment = s.req("comment")?;
    if !text_ok(&comment, 200) {
        return Err(bad("args.comment must be 1..200 chars"));
    }
    let now = now_ms();
    let body = json!({
        "matchers": matchers,
        "startsAt": iso_from_ms(now),
        "endsAt": iso_from_ms(now + minutes * 60_000),
        "createdBy": ctx.sender,
        "comment": format!("[op:{}] {}", op, comment)
    });
    let tpl = Tpl::SilenceCreate { body_b64: base64(body.to_string().as_bytes()) };
    let (out, rr) = run_write(ctx, NODE, &tpl, op)?;
    let id = serde_json::from_str::<Value>(out.trim()).ok().and_then(|v| v.get("silenceID").cloned()).unwrap_or(Value::Null);
    Ok(done(json!({"silence_id": id, "ends_at": body["endsAt"], "matchers": body["matchers"].as_array().map(|a| a.len())}), NODE, rr, op, "alert.silence"))
}

fn expire(ctx: &Ctx, a: &super::Args, sub_v: Option<&Value>, op: &str) -> Result<Out, Value> {
    const NODE: &str = "server_node";
    no_node_arg(a, NODE)?;
    let s = Sub::new(sub_v, &["id"])?;
    let id = s.req("id")?;
    if !valid_uuid(&id) {
        return Err(bad("args.id must be a silence uuid"));
    }
    let am = ctx.cfg.endpoint("alertmanager").ok_or_else(|| err("not_configured", "alertmanager endpoint not configured"))?;
    let v = fetch_json(am, &format!("/api/v2/silence/{}", id), None, 0).map_err(|e| refuse("cannot read the silence", json!({"check_error": e})))?;
    let by = v.get("createdBy").and_then(|x| x.as_str()).unwrap_or("");
    if !by.starts_with("agent:") {
        return Err(refuse("only silences created by agents (createdBy agent:…) can be expired", json!({"created_by": r::cap_str(by, 60)})));
    }
    let state = v["status"]["state"].as_str().unwrap_or("");
    if state == "expired" {
        return Err(refuse("silence already expired", json!({})));
    }
    let (_, rr) = run_write(ctx, NODE, &Tpl::SilenceExpire { id: id.clone() }, op)?;
    Ok(done(json!({"expired": id}), NODE, rr, op, "alert.expire"))
}

fn unload(ctx: &Ctx, a: &super::Args, sub_v: Option<&Value>, op: &str) -> Result<Out, Value> {
    let nodes: Vec<&str> = ctx.cfg.modeld_nodes.iter().map(|s| s.as_str()).collect();
    let node = a.node(&nodes, None)?;
    let s = Sub::new(sub_v, &["model"])?;
    let model = s.req("model")?;
    if !valid_model_id(&model) {
        return Err(bad("args.model must be one model id (^[A-Za-z0-9._:/-]{1,64}$, never all)"));
    }
    let e = ctx.cfg.modeld(&node).ok_or_else(|| err("not_configured", "no modeld on node"))?;
    let st = fetch_json(&e, "/status", None, 0).map_err(|e| refuse("cannot read n4-modeld status", json!({"check_error": e})))?;
    let m = st.get("models").and_then(|m| m.get(&model)).ok_or_else(|| refuse(format!("model {} is not configured on {}", model, node), json!({})))?;
    let state = m.get("state").and_then(|x| x.as_str()).unwrap_or("?");
    if state != "running" {
        return Err(refuse(format!("model {} is not running (state {})", model, state), json!({})));
    }
    let inflight = m.get("inflight").and_then(|x| x.as_u64()).unwrap_or(0);
    if inflight > 0 {
        return Err(refuse(format!("model {} has {} inflight requests", model, inflight), json!({"inflight": inflight})));
    }
    let body = json!({"model": model});
    let tpl = Tpl::ModeldUnload { port: ctx.cfg.modeld_port, body_b64: base64(body.to_string().as_bytes()) };
    let (out, rr) = run_write(ctx, &node, &tpl, op)?;
    let v = serde_json::from_str::<Value>(out.trim()).unwrap_or_else(|_| r::text_block(&out, 500));
    Ok(done(json!({"model": model, "result": v}), &node, rr, op, "model.unload"))
}
