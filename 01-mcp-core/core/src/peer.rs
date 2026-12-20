use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::config::{Config, PeerSpec};
use crate::health::{CacheInfo, HealthStore};
use crate::util::{extract_raw_field, iso_from_ms, log, log_args_summary, now_iso, now_ms};

pub const MAX_LINE: usize = 16 * 1024 * 1024;
pub const DEFAULT_CALL_TIMEOUT_MS: u64 = 65_000;
pub const CATALOG_TIMEOUT_MS: u64 = 10_000;
pub const STATUS_PROBE_TIMEOUT_MS: u64 = 1_500;
pub const PEER_INIT_TIMEOUT_MS: u64 = 10_000;
pub const DEFAULT_BREAKER_BASE_MS: u64 = 5_000;
pub const MAX_BREAKER_MS: u64 = 60_000;

#[derive(Clone, Debug)]
pub struct PeerReply {
    pub value: Value,
    pub raw_result: Option<String>,
    pub raw_error: Option<String>,
}

#[derive(Debug)]
pub enum ChildRequestError {
    /// No reply in time. `sent` is false only when the request provably never
    /// reached the child (still queued behind a stalled write and abandoned).
    Timeout { sent: bool },
    /// The request was not delivered (peer already dead, write failed, or the
    /// child died before the line was written).
    Unavailable(String),
    /// The request line was fully or partially written, then the child died or
    /// the pipe broke before a reply: the outcome on the gateway is unknown.
    Lost(String),
}

type PendingResult = Result<PeerReply, String>;

const W_QUEUED: u8 = 0;
const W_WRITING: u8 = 1;
const W_WRITTEN: u8 = 2;
const W_FAILED: u8 = 3;
const W_ABANDONED: u8 = 4;

struct WriteJob {
    line: String,
    state: Option<Arc<AtomicU8>>,
}

pub struct ChildConn {
    child: Mutex<Child>,
    /// Writes go through a dedicated writer thread so a peer that stops reading
    /// can never block a caller (or hold a lock) past its deadline.
    writer: Mutex<Option<mpsc::Sender<WriteJob>>>,
    pending: Mutex<HashMap<u64, mpsc::SyncSender<PendingResult>>>,
    next_id: AtomicU64,
    alive: AtomicBool,
    exit_error: Mutex<Option<String>>,
    on_exit: Option<Arc<dyn Fn(String) + Send + Sync>>,
}

impl ChildConn {
    pub fn spawn(
        bin: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        on_exit: Option<Arc<dyn Fn(String) + Send + Sync>>,
    ) -> std::io::Result<Arc<ChildConn>> {
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::Other, "stdout unavailable")
        })?;
        let stdin = child.stdin.take().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::Other, "stdin unavailable")
        })?;
        let (wtx, wrx) = mpsc::channel::<WriteJob>();
        let conn = Arc::new(ChildConn {
            child: Mutex::new(child),
            writer: Mutex::new(Some(wtx)),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
            alive: AtomicBool::new(true),
            exit_error: Mutex::new(None),
            on_exit,
        });
        let weak = Arc::downgrade(&conn);
        if thread::Builder::new()
            .name("n4-peer-writer".into())
            .spawn(move || writer_loop(weak, stdin, wrx))
            .is_err()
        {
            conn.kill();
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "writer thread spawn failed",
            ));
        }
        let reader_conn = conn.clone();
        thread::Builder::new()
            .name("n4-peer-reader".into())
            .spawn(move || reader_loop(reader_conn, BufReader::new(stdout)))
            .ok();
        Ok(conn)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn exit_detail(&self, fallback: &str) -> String {
        self.exit_error
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| fallback.into())
    }

    fn enqueue(&self, job: WriteJob) -> bool {
        match self.writer.lock().unwrap().as_ref() {
            Some(tx) => tx.send(job).is_ok(),
            None => false,
        }
    }

    pub fn request(
        &self,
        method: &str,
        params: Option<&Value>,
        timeout: Duration,
    ) -> Result<PeerReply, ChildRequestError> {
        if !self.is_alive() {
            return Err(ChildRequestError::Unavailable(
                self.exit_detail("peer_unavailable"),
            ));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::sync_channel::<PendingResult>(1);
        self.pending.lock().unwrap().insert(id, tx);
        let mut map = Map::new();
        map.insert("jsonrpc".into(), Value::String("2.0".into()));
        map.insert("id".into(), Value::Number(id.into()));
        map.insert("method".into(), Value::String(method.to_string()));
        if let Some(p) = params {
            map.insert("params".into(), p.clone());
        }
        let mut line = Value::Object(map).to_string();
        line.push('\n');
        let state = Arc::new(AtomicU8::new(W_QUEUED));
        if !self.enqueue(WriteJob {
            line,
            state: Some(state.clone()),
        }) {
            self.pending.lock().unwrap().remove(&id);
            return Err(ChildRequestError::Unavailable("peer_stdin_closed".into()));
        }
        // Classify a failure by how far the write got: never written = not sent;
        // writing or written = delivered (possibly partially), outcome unknown.
        let not_sent = |state: &AtomicU8| -> bool {
            match state.compare_exchange(W_QUEUED, W_ABANDONED, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => true,
                Err(cur) => cur == W_FAILED || cur == W_ABANDONED,
            }
        };
        match rx.recv_timeout(timeout) {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(e)) => {
                if not_sent(&state) {
                    Err(ChildRequestError::Unavailable(e))
                } else {
                    Err(ChildRequestError::Lost(e))
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.pending.lock().unwrap().remove(&id);
                if not_sent(&state) {
                    return Err(ChildRequestError::Timeout { sent: false });
                }
                if state.load(Ordering::SeqCst) == W_WRITING {
                    // The peer stopped reading mid-write past the call deadline:
                    // the pipe is stalled, so kill the child (reader then marks it dead).
                    log("peer_write_stalled", json!({"method": method}));
                    self.kill();
                    self.notify_dead("peer_write_stalled".into());
                }
                Err(ChildRequestError::Timeout { sent: true })
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.pending.lock().unwrap().remove(&id);
                let e = self.exit_detail("peer_disconnected");
                if not_sent(&state) {
                    Err(ChildRequestError::Unavailable(e))
                } else {
                    Err(ChildRequestError::Lost(e))
                }
            }
        }
    }

    pub fn notify(&self, method: &str, params: Option<&Value>) -> Result<(), ChildRequestError> {
        let mut map = Map::new();
        map.insert("jsonrpc".into(), Value::String("2.0".into()));
        map.insert("method".into(), Value::String(method.to_string()));
        if let Some(p) = params {
            map.insert("params".into(), p.clone());
        }
        let mut line = Value::Object(map).to_string();
        line.push('\n');
        if self.enqueue(WriteJob { line, state: None }) {
            Ok(())
        } else {
            Err(ChildRequestError::Unavailable("peer_stdin_closed".into()))
        }
    }

    fn notify_dead(&self, error: String) {
        if !self.alive.swap(false, Ordering::SeqCst) {
            return;
        }
        *self.exit_error.lock().unwrap() = Some(error.clone());
        let drained: Vec<_> = self.pending.lock().unwrap().drain().collect();
        for (_, tx) in drained {
            let _ = tx.send(Err(error.clone()));
        }
        if let Some(cb) = &self.on_exit {
            cb(error);
        }
    }

    pub fn kill(&self) {
        let mut child = self.child.lock().unwrap();
        if let Ok(None) = child.try_wait() {
            let _ = child.kill();
        }
    }

    /// Close stdin first (by ending the writer thread) so a router/gateway can
    /// exit cleanly, then kill.
    pub fn close(&self) {
        self.writer.lock().unwrap().take();
        thread::sleep(Duration::from_millis(50));
        self.kill();
    }
}

fn writer_loop(conn: Weak<ChildConn>, mut stdin: ChildStdin, rx: mpsc::Receiver<WriteJob>) {
    for job in rx {
        if let Some(st) = &job.state {
            if st
                .compare_exchange(W_QUEUED, W_WRITING, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                continue; // abandoned by its caller before it was written
            }
        }
        let res = stdin
            .write_all(job.line.as_bytes())
            .and_then(|_| stdin.flush());
        match res {
            Ok(()) => {
                if let Some(st) = &job.state {
                    st.store(W_WRITTEN, Ordering::SeqCst);
                }
            }
            Err(e) => {
                if let Some(st) = &job.state {
                    st.store(W_FAILED, Ordering::SeqCst);
                }
                if let Some(c) = conn.upgrade() {
                    c.notify_dead(format!("peer_write_error: {}", e));
                }
                break;
            }
        }
    }
    // Dropping stdin here closes the child's input (EOF).
}

fn reader_loop(conn: Arc<ChildConn>, mut reader: BufReader<std::process::ChildStdout>) {
    let mut buf: Vec<u8> = Vec::new();
    let mut line_error: Option<String> = None;
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if n > MAX_LINE {
                    line_error = Some("peer_line_too_long".into());
                    conn.kill();
                    break;
                }
                let raw = String::from_utf8_lossy(&buf);
                let line = raw.trim_end_matches(['\n', '\r']);
                if line.is_empty() {
                    continue;
                }
                let value: Value = match serde_json::from_str(line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let id = value.get("id").and_then(|v| v.as_u64());
                if let Some(id) = id {
                    let entry = conn.pending.lock().unwrap().remove(&id);
                    if let Some(tx) = entry {
                        let raw_result = extract_raw_field(line, "result");
                        let raw_error = extract_raw_field(line, "error");
                        let _ = tx.send(Ok(PeerReply {
                            value,
                            raw_result,
                            raw_error,
                        }));
                    }
                }
            }
            Err(_) => {
                line_error = Some("peer_read_error".into());
                break;
            }
        }
    }
    let status = loop {
        let res = {
            let mut child = conn.child.lock().unwrap();
            child.try_wait()
        };
        match res {
            Ok(Some(st)) => break Some(st),
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(_) => break None,
        }
    };
    let error = if let Some(e) = line_error {
        e
    } else {
        match status.and_then(|s| s.code()) {
            Some(code) => format!("peer_exit_{}", code),
            None => "peer_exit_null".into(),
        }
    };
    conn.notify_dead(error);
}

#[derive(Clone, Debug)]
pub struct DownSnapshot {
    pub since: String,
    pub age_ms: u64,
    pub error: String,
    pub retry_after_ms: u64,
    /// Set when this down state was loaded from the on-disk peer-health cache
    /// (a previous process) and not yet re-observed live by this process.
    pub cache: Option<CacheInfo>,
}

#[derive(Clone, Debug)]
pub struct PeerStatsSnapshot {
    pub ok: Option<bool>,
    pub rtt_ms: Option<f64>,
    pub error: Option<String>,
    pub at: Option<String>,
    pub starts: u64,
}

#[derive(Clone, Debug)]
pub enum PeerError {
    Unreachable {
        node: String,
        since: String,
        retry_after_ms: u64,
        detail: String,
        /// Some when the state comes from the peer-health cache, not live.
        cache: Option<CacheInfo>,
    },
    /// No reply in time. `sent:false` only when the request provably never left
    /// the core (abandoned in the write queue).
    Timeout {
        node: String,
        sent: bool,
    },
    /// The request was written to the peer, then the peer died or the pipe
    /// broke before a reply: delivered, outcome unknown.
    Lost {
        node: String,
        detail: String,
    },
    Unavailable {
        node: String,
        detail: String,
    },
    Unroutable {
        node: String,
    },
    /// The peer is still running its initialize handshake (cold start); the
    /// request was not sent.
    Starting {
        node: String,
    },
}

/// One-shot readiness signal for a peer's initialize handshake.
#[derive(Default)]
pub struct InitGate {
    state: Mutex<Option<Result<(), String>>>,
    cv: Condvar,
}

impl InitGate {
    fn resolve(&self, outcome: Result<(), String>) {
        *self.state.lock().unwrap() = Some(outcome);
        self.cv.notify_all();
    }

    /// Wait up to `timeout`; None if still pending.
    fn wait(&self, timeout: Duration) -> Option<Result<(), String>> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.state.lock().unwrap();
        loop {
            if let Some(r) = guard.as_ref() {
                return Some(r.clone());
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            guard = self.cv.wait_timeout(guard, deadline - now).unwrap().0;
        }
    }
}

#[derive(Debug)]
struct DownState {
    since: String,
    since_instant: Instant,
    error: String,
    next_retry: Instant,
    /// Some while the state is the disk cache's (background probe pending).
    cache: Option<CacheInfo>,
}

#[derive(Debug)]
struct Stats {
    ok: Option<bool>,
    rtt_ms: Option<f64>,
    error: Option<String>,
    at: Option<String>,
    starts: u64,
}

struct PeerInner {
    conn: Option<Arc<ChildConn>>,
    ready: Option<Arc<InitGate>>,
    down: Option<DownState>,
    stats: Stats,
    generation: u64,
    last_backoff_ms: u64,
}

struct Peer {
    node: String,
    spec: PeerSpec,
    inner: Mutex<PeerInner>,
    health: Arc<HealthStore>,
}

impl Peer {
    fn set_down(&self, inner: &mut PeerInner, error: String, now: Instant, base_ms: u64, max_ms: u64) {
        let backoff_ms = if inner.last_backoff_ms == 0 {
            base_ms
        } else {
            inner.last_backoff_ms.saturating_mul(2).min(max_ms).max(base_ms)
        };
        inner.last_backoff_ms = backoff_ms;
        // A peer that was already down keeps its original `since`.
        let (since, since_instant, since_ms) = match &inner.down {
            Some(d) => (d.since.clone(), d.since_instant, d.cache.as_ref().map(|c| c.since_ms)),
            None => (now_iso(), now, None),
        };
        let since_ms = since_ms.unwrap_or_else(|| {
            now_ms().saturating_sub(since_instant.elapsed().as_millis() as u64)
        });
        inner.down = Some(DownState {
            since,
            since_instant,
            error: error.clone(),
            next_retry: now + Duration::from_millis(backoff_ms),
            cache: None,
        });
        self.health.record_down(&self.node, since_ms, &error);
        inner.stats.ok = Some(false);
        inner.stats.rtt_ms = None;
        inner.stats.error = Some(error);
        inner.stats.at = Some(now_iso());
    }

    fn on_child_exit(&self, generation: u64, error: String, base_ms: u64, max_ms: u64) {
        let mut inner = self.inner.lock().unwrap();
        if inner.generation != generation || inner.conn.is_none() {
            return;
        }
        inner.conn = None;
        inner.ready = None;
        self.set_down(&mut inner, error.clone(), Instant::now(), base_ms, max_ms);
        log(
            "peer_exit",
            json!({"node": self.node, "error": error}),
        );
    }

    fn mark_conn_failure(&self, conn: &Arc<ChildConn>, error: String, base_ms: u64, max_ms: u64) {
        let mut inner = self.inner.lock().unwrap();
        let same = inner
            .conn
            .as_ref()
            .map(|c| Arc::ptr_eq(c, conn))
            .unwrap_or(false);
        if !same {
            return;
        }
        inner.conn = None;
        inner.ready = None;
        self.set_down(&mut inner, error, Instant::now(), base_ms, max_ms);
    }
}

/// How long a caller waits when re-probing a peer that was down (backoff expired).
/// A node that stays offline would otherwise cost every caller the full ssh
/// ConnectTimeout (~6 s) once per backoff window; the probe keeps running in the
/// background and decides up/down on its own.
pub const REPROBE_WAIT_MS: u64 = 2500;

pub struct PeerManager {
    init_timeout_ms: u64,
    reprobe_wait_ms: u64,
    health: Arc<HealthStore>,
    pub cfg: Arc<Config>,
    peers: BTreeMap<String, Arc<Peer>>,
    breaker_base_ms: u64,
    breaker_max_ms: u64,
}

impl PeerManager {
    pub fn new(cfg: Arc<Config>) -> PeerManager {
        Self::with_breaker(cfg, DEFAULT_BREAKER_BASE_MS, MAX_BREAKER_MS)
    }

    pub fn with_breaker(cfg: Arc<Config>, base_ms: u64, max_ms: u64) -> PeerManager {
        let mut peers = BTreeMap::new();
        let health = Arc::new(HealthStore::disabled());
        for (node, spec) in &cfg.peers {
            peers.insert(
                node.clone(),
                Arc::new(Peer {
                    node: node.clone(),
                    spec: spec.clone(),
                    inner: Mutex::new(PeerInner {
                        conn: None,
                        ready: None,
                        down: None,
                        stats: Stats {
                            ok: None,
                            rtt_ms: None,
                            error: None,
                            at: None,
                            starts: 0,
                        },
                        generation: 0,
                        last_backoff_ms: 0,
                    }),
                    health: health.clone(),
                }),
            );
        }
        PeerManager {
            cfg,
            peers,
            breaker_base_ms: base_ms,
            breaker_max_ms: max_ms,
            init_timeout_ms: PEER_INIT_TIMEOUT_MS,
            reprobe_wait_ms: REPROBE_WAIT_MS,
            health,
        }
    }

    /// Enable the on-disk peer-health cache at `path`: every up/down change is
    /// written there atomically, and known-down peers from a previous process
    /// (observed within `trust_ms`) start marked down-from-cache. Returns those
    /// nodes; the caller must run `probe_cached` on each (in the background).
    pub fn enable_health_cache(&self, path: &std::path::Path, trust_ms: u64) -> Vec<String> {
        let loaded = self.health.enable(path);
        let now_wall = now_ms();
        let mut cached = Vec::new();
        for (node, entry) in loaded {
            let peer = match self.peers.get(&node) {
                Some(p) => p,
                None => continue,
            };
            if entry.state != "down" {
                continue;
            }
            let obs_age = now_wall.saturating_sub(entry.observed_at_ms);
            if obs_age > trust_ms {
                continue;
            }
            let now = Instant::now();
            let since_age = Duration::from_millis(now_wall.saturating_sub(entry.since_ms));
            let mut inner = peer.inner.lock().unwrap();
            if inner.conn.is_some() || inner.down.is_some() {
                continue;
            }
            // Calls fail fast from cache until the background probe settles
            // (it always resolves within the init timeout).
            let probe_budget = Duration::from_millis(self.init_timeout_ms + 2_000);
            inner.down = Some(DownState {
                since: iso_from_ms(entry.since_ms),
                since_instant: now.checked_sub(since_age).unwrap_or(now),
                error: entry.error.clone(),
                next_retry: now + probe_budget,
                cache: Some(CacheInfo {
                    since_ms: entry.since_ms,
                    observed_at_ms: entry.observed_at_ms,
                }),
            });
            inner.stats.ok = Some(false);
            inner.stats.error = Some(entry.error.clone());
            inner.stats.at = Some(iso_from_ms(entry.observed_at_ms));
            cached.push(node.clone());
        }
        cached
    }

    /// Background re-probe of a peer marked down from the disk cache: start it
    /// now (the cached state keeps answering calls fast meanwhile) and wait for
    /// the initialize handshake. Success clears the state; failure replaces it
    /// with a live down state. Returns true when the peer came up.
    pub fn probe_cached(&self, node: &str) -> bool {
        let peer = match self.peers.get(node) {
            Some(p) => p.clone(),
            None => return false,
        };
        let gate = {
            let mut inner = peer.inner.lock().unwrap();
            let from_cache = inner.down.as_ref().map(|d| d.cache.is_some()).unwrap_or(false);
            if !from_cache || inner.conn.is_some() {
                return false;
            }
            match self.start_locked(&peer, &mut inner, Instant::now()) {
                Ok((_, g)) => g,
                Err(_) => return false,
            }
        };
        let ok = matches!(gate.wait(Duration::from_millis(self.init_timeout_ms + 1_000)), Some(Ok(())));
        log("peer_cache_probe", json!({"node": node, "up": ok}));
        ok
    }

    /// Override the initialize handshake timeout (default 10 s).
    pub fn set_reprobe_wait(&mut self, wait: Duration) {
        self.reprobe_wait_ms = wait.as_millis() as u64;
    }

    pub fn set_init_timeout(&mut self, timeout: Duration) {
        self.init_timeout_ms = timeout.as_millis().max(1) as u64;
    }

    pub fn node_names(&self) -> Vec<String> {
        self.peers.keys().cloned().collect()
    }

    pub fn is_configured(&self, node: &str) -> bool {
        self.peers.contains_key(node)
    }

    fn note_success(&self, node: &str) {
        if let Some(peer) = self.peers.get(node) {
            let mut inner = peer.inner.lock().unwrap();
            inner.last_backoff_ms = 0;
            inner.down = None;
            inner.stats.ok = Some(true);
            inner.stats.error = None;
            inner.stats.at = Some(now_iso());
            self.health.record_up(node);
        }
    }

    fn error_from_down(node: &str, down: &DownState, now: Instant) -> PeerError {
        let retry = down
            .next_retry
            .saturating_duration_since(now)
            .as_millis()
            .max(1) as u64;
        PeerError::Unreachable {
            node: node.to_string(),
            since: down.since.clone(),
            retry_after_ms: retry,
            detail: down.error.clone(),
            cache: down.cache.clone(),
        }
    }

    pub fn ensure_peer(&self, node: &str) -> Result<Arc<ChildConn>, PeerError> {
        self.ensure_peer_timeout(node, Duration::from_millis(self.init_timeout_ms))
    }

    /// Return a ready connection, starting the peer lazily. The MCP initialize
    /// handshake runs on its own thread with the peer init timeout (10 s) and is
    /// never cut short by a caller: `wait` only bounds how long this caller waits
    /// for it (like the router racing `c.ready` against the call timeout). A slow
    /// cold start therefore reports `Starting` to a short status probe instead of
    /// being killed and marked down.
    pub fn ensure_peer_timeout(
        &self,
        node: &str,
        wait: Duration,
    ) -> Result<Arc<ChildConn>, PeerError> {
        let peer = match self.peers.get(node) {
            Some(p) => p.clone(),
            None => {
                return Err(PeerError::Unroutable {
                    node: node.to_string(),
                })
            }
        };
        let (conn, gate, reprobe) = {
            let mut inner = peer.inner.lock().unwrap();
            let now = Instant::now();
            if let Some(down) = &inner.down {
                if now < down.next_retry {
                    return Err(Self::error_from_down(node, down, now));
                }
            }
            // Down state still present with its backoff expired: this is a re-probe.
            let reprobe = inner.down.is_some();
            let (c, g) = match (&inner.conn, &inner.ready) {
                (Some(conn), Some(gate)) if conn.is_alive() => (conn.clone(), gate.clone()),
                _ => self.start_locked(&peer, &mut inner, now)?,
            };
            (c, g, reprobe)
        };
        let wait = if reprobe {
            wait.min(Duration::from_millis(self.reprobe_wait_ms))
        } else {
            wait
        };
        match gate.wait(wait) {
            Some(Ok(())) => Ok(conn),
            Some(Err(_)) => {
                let inner = peer.inner.lock().unwrap();
                let now = Instant::now();
                match &inner.down {
                    Some(down) => Err(Self::error_from_down(node, down, now)),
                    None => Err(PeerError::Unavailable {
                        node: node.to_string(),
                        detail: "peer_initialize_failed".into(),
                    }),
                }
            }
            None => {
                if reprobe {
                    let inner = peer.inner.lock().unwrap();
                    if let Some(down) = &inner.down {
                        // Not sent; the probe continues and will clear or renew the down state.
                        return Err(PeerError::Unreachable {
                            node: node.to_string(),
                            since: down.since.clone(),
                            retry_after_ms: self.init_timeout_ms,
                            detail: format!("{} (re-probe running)", down.error),
                            cache: down.cache.clone(),
                        });
                    }
                }
                Err(PeerError::Starting {
                    node: node.to_string(),
                })
            }
        }
    }

    /// Spawn the child and its initialize thread. Called with the peer lock held;
    /// returns immediately (no I/O wait under the lock).
    fn start_locked(
        &self,
        peer: &Arc<Peer>,
        inner: &mut PeerInner,
        now: Instant,
    ) -> Result<(Arc<ChildConn>, Arc<InitGate>), PeerError> {
        let node = peer.node.clone();
        inner.generation = inner.generation.wrapping_add(1);
        let generation = inner.generation;
        let weak = Arc::downgrade(peer);
        let base = self.breaker_base_ms;
        let max = self.breaker_max_ms;
        let cb: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |error: String| {
            if let Some(p) = weak.upgrade() {
                p.on_child_exit(generation, error, base, max);
            }
        });
        let spec = peer.spec.clone();
        let conn = match ChildConn::spawn(&spec.bin, &spec.args, &spec.env, Some(cb)) {
            Ok(c) => c,
            Err(e) => {
                let err = format!("peer_spawn_failed: {}", e);
                inner.conn = None;
                inner.ready = None;
                peer.set_down(inner, err, now, base, max);
                return Err(Self::error_from_down(&node, inner.down.as_ref().unwrap(), now));
            }
        };
        let gate = Arc::new(InitGate::default());
        inner.stats.starts += 1;
        inner.conn = Some(conn.clone());
        inner.ready = Some(gate.clone());
        let init_timeout = Duration::from_millis(self.init_timeout_ms);
        let (p2, c2, g2) = (peer.clone(), conn.clone(), gate.clone());
        let spawned = thread::Builder::new()
            .name(format!("n4-init-{}", node))
            .spawn(move || {
                let init_params = json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "n4-mcp-core", "version": crate::VERSION}
                });
                let reply = c2.request("initialize", Some(&init_params), init_timeout);
                let outcome: Result<(), String> = match &reply {
                    Ok(r) if r.value.get("error").is_none() && r.value.get("result").is_some() => Ok(()),
                    Ok(r) => Err(match r.value.get("error") {
                        Some(err) => err
                            .get("message")
                            .and_then(|m| m.as_str())
                            .map(|s| format!("peer_initialize_failed: {}", s))
                            .unwrap_or_else(|| format!("peer_initialize_failed: {}", err)),
                        None => "peer_initialize_failed".into(),
                    }),
                    Err(ChildRequestError::Timeout { .. }) => Err("peer_initialize_timeout".into()),
                    Err(ChildRequestError::Unavailable(e)) | Err(ChildRequestError::Lost(e)) => {
                        Err(e.clone())
                    }
                };
                {
                    let mut inner = p2.inner.lock().unwrap();
                    let current = inner.generation == generation
                        && inner.conn.as_ref().map(|c| Arc::ptr_eq(c, &c2)).unwrap_or(false);
                    match &outcome {
                        Ok(()) => {
                            if current {
                                let _ = c2.notify("notifications/initialized", None);
                                // Backoff resets only on a successful request
                                // (note_success), so a flapping peer keeps doubling.
                                inner.down = None;
                                inner.stats.ok = Some(true);
                                inner.stats.error = None;
                                inner.stats.at = Some(now_iso());
                                p2.health.record_up(&p2.node);
                            }
                        }
                        Err(e) => {
                            // If the exit callback already marked it down, do not double the backoff.
                            if current {
                                inner.conn = None;
                                inner.ready = None;
                                p2.set_down(&mut inner, e.clone(), Instant::now(), base, max);
                                log("peer_init_failed", json!({"node": p2.node, "error": e}));
                            }
                        }
                    }
                }
                if outcome.is_err() {
                    c2.kill();
                }
                g2.resolve(outcome);
            });
        if spawned.is_err() {
            conn.kill();
            inner.conn = None;
            inner.ready = None;
            peer.set_down(inner, "init_thread_spawn_failed".into(), now, base, max);
            return Err(Self::error_from_down(&node, inner.down.as_ref().unwrap(), now));
        }
        Ok((conn, gate))
    }

    pub fn request(
        &self,
        node: &str,
        method: &str,
        params: Option<&Value>,
        timeout: Duration,
    ) -> Result<PeerReply, PeerError> {
        self.request_with_init_timeout(node, method, params, timeout, timeout)
    }

    pub fn request_with_init_timeout(
        &self,
        node: &str,
        method: &str,
        params: Option<&Value>,
        timeout: Duration,
        ready_wait: Duration,
    ) -> Result<PeerReply, PeerError> {
        // `ready_wait` bounds only how long this caller waits for a cold peer's
        // initialize; the handshake itself keeps its own timeout.
        let conn = self.ensure_peer_timeout(node, ready_wait)?;
        match conn.request(method, params, timeout) {
            Ok(reply) => {
                self.note_success(node);
                Ok(reply)
            }
            Err(e) => Err(self.conn_error(node, &conn, e)),
        }
    }

    /// Map a child request failure to a PeerError, opening the breaker when the
    /// connection itself failed.
    fn conn_error(&self, node: &str, conn: &Arc<ChildConn>, err: ChildRequestError) -> PeerError {
        match err {
            ChildRequestError::Timeout { sent } => PeerError::Timeout {
                node: node.to_string(),
                sent,
            },
            ChildRequestError::Lost(detail) => {
                if let Some(peer) = self.peers.get(node) {
                    peer.mark_conn_failure(conn, detail.clone(), self.breaker_base_ms, self.breaker_max_ms);
                }
                // No retry hint: the request was delivered and may have run.
                PeerError::Lost {
                    node: node.to_string(),
                    detail,
                }
            }
            ChildRequestError::Unavailable(detail) => {
                if let Some(peer) = self.peers.get(node) {
                    peer.mark_conn_failure(conn, detail.clone(), self.breaker_base_ms, self.breaker_max_ms);
                    let inner = peer.inner.lock().unwrap();
                    if let Some(down) = &inner.down {
                        return Self::error_from_down(node, down, Instant::now());
                    }
                }
                PeerError::Unreachable {
                    node: node.to_string(),
                    since: now_iso(),
                    retry_after_ms: 1,
                    detail,
                    cache: None,
                }
            }
        }
    }

    /// Probe with a short timeout. The whole call (lazy start/initialize + ping)
    /// stays inside `timeout`, so one offline peer cannot stretch a status call.
    pub fn ping(&self, node: &str, timeout: Duration) -> Result<f64, String> {
        let t0 = Instant::now();
        let deadline = t0 + timeout;
        let r = match self.ensure_peer_timeout(node, timeout) {
            Ok(conn) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    Err(PeerError::Timeout {
                        node: node.to_string(),
                        sent: false,
                    })
                } else {
                    match conn.request("ping", None, remaining) {
                        Ok(reply) => {
                            self.note_success(node);
                            Ok(reply)
                        }
                        Err(e) => Err(self.conn_error(node, &conn, e)),
                    }
                }
            }
            Err(e) => Err(e),
        };
        if let Some(peer) = self.peers.get(node) {
            let mut inner = peer.inner.lock().unwrap();
            match &r {
                Ok(reply) if reply.value.get("error").is_none() => {
                    let rtt = (t0.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
                    inner.stats.ok = Some(true);
                    inner.stats.rtt_ms = Some(rtt);
                    inner.stats.error = None;
                    inner.stats.at = Some(now_iso());
                    return Ok(rtt);
                }
                Ok(_) => {
                    inner.stats.ok = Some(false);
                    inner.stats.rtt_ms = None;
                    inner.stats.error = Some("peer_rpc_error".into());
                    inner.stats.at = Some(now_iso());
                    return Err("peer_rpc_error".into());
                }
                Err(PeerError::Timeout { .. }) => {
                    inner.stats.ok = Some(false);
                    inner.stats.rtt_ms = None;
                    inner.stats.error = Some("peer_timeout".into());
                    inner.stats.at = Some(now_iso());
                    return Err("peer_timeout".into());
                }
                Err(PeerError::Unreachable { detail, .. }) | Err(PeerError::Lost { detail, .. }) => {
                    inner.stats.ok = Some(false);
                    inner.stats.rtt_ms = None;
                    inner.stats.error = Some(detail.clone());
                    inner.stats.at = Some(now_iso());
                    return Err(detail.clone());
                }
                Err(PeerError::Unavailable { detail, .. }) => {
                    inner.stats.ok = Some(false);
                    inner.stats.rtt_ms = None;
                    inner.stats.error = Some(detail.clone());
                    inner.stats.at = Some(now_iso());
                    return Err(detail.clone());
                }
                Err(PeerError::Unroutable { .. }) => {
                    return Err("unroutable_node".into());
                }
                Err(PeerError::Starting { .. }) => {
                    // Still initializing: not evidence of down, leave stats alone.
                    return Err("peer_starting".into());
                }
            }
        }
        Err("unroutable_node".into())
    }

    pub fn cached_down(&self, node: &str) -> Option<DownSnapshot> {
        let peer = self.peers.get(node)?;
        let inner = peer.inner.lock().unwrap();
        let down = inner.down.as_ref()?;
        let now = Instant::now();
        if now >= down.next_retry {
            return None;
        }
        Some(DownSnapshot {
            since: down.since.clone(),
            age_ms: down.since_instant.elapsed().as_millis() as u64,
            error: down.error.clone(),
            retry_after_ms: down
                .next_retry
                .saturating_duration_since(now)
                .as_millis()
                .max(1) as u64,
            cache: down.cache.clone(),
        })
    }

    pub fn stats(&self, node: &str) -> Option<PeerStatsSnapshot> {
        let peer = self.peers.get(node)?;
        let inner = peer.inner.lock().unwrap();
        Some(PeerStatsSnapshot {
            ok: inner.stats.ok,
            rtt_ms: inner.stats.rtt_ms,
            error: inner.stats.error.clone(),
            at: inner.stats.at.clone(),
            starts: inner.stats.starts,
        })
    }

    pub fn shutdown(&self) {
        let mut children = Vec::new();
        for peer in self.peers.values() {
            let mut inner = peer.inner.lock().unwrap();
            if let Some(conn) = inner.conn.take() {
                children.push(conn);
            }
        }
        for c in children {
            c.close();
        }
    }
}

pub fn log_call(tool: &str, node: Option<&str>, ms: f64, ok: bool, args: Option<&Value>) {
    let ms_round = (ms * 10.0).round() / 10.0;
    let mut map = Map::new();
    map.insert("tool".into(), Value::String(tool.to_string()));
    if let Some(n) = node {
        map.insert("node".into(), Value::String(n.to_string()));
    }
    map.insert("ms".into(), json!(ms_round));
    map.insert("ok".into(), Value::Bool(ok));
    if let Some(a) = args {
        map.insert(
            "args".into(),
            Value::String(log_args_summary(tool, a)),
        );
    }
    log("call", Value::Object(map));
}
