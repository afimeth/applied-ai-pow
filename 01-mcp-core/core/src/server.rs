use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::catalog::{
    build_core_catalog, compact_catalog, native_declares, read_cache, write_cache, CatalogData,
};
use crate::route::is_linux_gateway;
use crate::compact::{is_mapped_missing, result_payload, shape_result, DetailMode, ShapeOpts};
use crate::config::{Config, PeerSpec};
use crate::inference::InferenceConfig;
use crate::services::config::ServicesState;
use crate::services::{Ctx as ServiceCtx, Gateway as ServiceGateway, GwOut};
use crate::peer::{
    log_call, ChildConn, ChildRequestError, PeerError, PeerManager, CATALOG_TIMEOUT_MS,
    DEFAULT_CALL_TIMEOUT_MS, DEFAULT_BREAKER_BASE_MS, MAX_BREAKER_MS, MAX_LINE,
    PEER_INIT_TIMEOUT_MS, STATUS_PROBE_TIMEOUT_MS,
};
use crate::route::{route, RouteCtx, LINUX_NODES, NODES};
use crate::util::{id_key, iso_from_ms, log, now_iso, now_ms, round_ms};

pub const DEFAULT_CONFIG: &str = "/home/user/.local/share/new4/fabric/config/router.json";
pub const DEFAULT_ROUTER_JS: &str = "/home/user/.local/share/new4/fabric/src/fabric-router.mjs";
pub const DEFAULT_CATALOG_CACHE: &str = "/home/user/Projects/n4-mcp-eff/state/catalog.json";
pub const DEFAULT_DELEGATE_CONFIG: &str = "/home/user/Projects/n4-mcp-eff/state/delegate-router.json";
pub const DEFAULT_PEER_HEALTH: &str = "/home/user/Projects/n4-mcp-eff/state/peer-health.json";
pub const DEFAULT_INFERENCE_CONFIG: &str = "/home/user/Projects/n4-mcp-eff/state/inference.json";
pub const DEFAULT_SERVICES_CONFIG: &str = "/home/user/Projects/n4-mcp-eff/state/services.json";
pub const DEFAULT_MAX_BYTES: usize = 16_384;
pub const MIN_MAX_BYTES: usize = 512;
pub const MAX_MAX_BYTES: usize = 1_048_576;
pub const MAX_INFLIGHT: usize = 64;
pub const LIST_CHANGED_NOTIFICATION: &str =
    "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}";
const KNOWN_PROTOCOLS: [&str; 4] = ["2025-03-26", "2025-06-18", "2025-11-25", "2026-07-28"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogMode {
    Compact,
    Full,
}

#[derive(Clone, Debug)]
pub struct ServerOptions {
    pub config_path: PathBuf,
    pub catalog_mode: CatalogMode,
    pub router_js: PathBuf,
    pub catalog_cache: PathBuf,
    pub call_timeout: Duration,
    pub status_timeout: Duration,
    pub init_timeout: Duration,
    /// Max caller wait when re-probing a peer that was down.
    pub reprobe_wait: Duration,
    pub catalog_timeout: Duration,
    pub breaker_base: Duration,
    pub breaker_max: Duration,
    pub warm: Vec<String>,
    /// On-disk peer-health cache; None disables it (tests, `--no-health-cache`).
    pub peer_health: Option<PathBuf>,
    pub health_trust: Duration,
    /// Endpoint list for new4_fleet checks:["inference"].
    pub inference_config: PathBuf,
    /// Endpoints for the read-only n4 service tools (missing file = built-in defaults).
    pub services_config: PathBuf,
}

impl Default for ServerOptions {
    fn default() -> Self {
        ServerOptions {
            config_path: PathBuf::from(DEFAULT_CONFIG),
            catalog_mode: CatalogMode::Compact,
            router_js: PathBuf::from(DEFAULT_ROUTER_JS),
            catalog_cache: PathBuf::from(DEFAULT_CATALOG_CACHE),
            call_timeout: Duration::from_millis(DEFAULT_CALL_TIMEOUT_MS),
            status_timeout: Duration::from_millis(STATUS_PROBE_TIMEOUT_MS),
            init_timeout: Duration::from_millis(PEER_INIT_TIMEOUT_MS),
            reprobe_wait: Duration::from_millis(crate::peer::REPROBE_WAIT_MS),
            catalog_timeout: Duration::from_millis(CATALOG_TIMEOUT_MS),
            breaker_base: Duration::from_millis(DEFAULT_BREAKER_BASE_MS),
            breaker_max: Duration::from_millis(MAX_BREAKER_MS),
            warm: Vec::new(),
            peer_health: None,
            health_trust: Duration::from_millis(crate::health::DEFAULT_TRUST_MS),
            inference_config: PathBuf::from(DEFAULT_INFERENCE_CONFIG),
            services_config: PathBuf::from(DEFAULT_SERVICES_CONFIG),
        }
    }
}

impl ServerOptions {
    pub fn load_config(&self) -> Result<Config, String> {
        Config::load(&self.config_path)
    }
}

pub enum HandlerOutcome {
    Json(Value),
    RawResult(String),
    Error { code: i64, message: String },
    Notification,
}

pub struct Server {
    pub cfg: Arc<Config>,
    pub opts: ServerOptions,
    pub peers: Arc<PeerManager>,
    catalog: Mutex<Option<CatalogData>>,
    /// true while a catalog refresh runs; concurrent callers wait on refresh_cv
    /// (like the router awaiting its in-flight `refreshing` promise).
    refreshing: Mutex<bool>,
    refresh_cv: Condvar,
    /// Fingerprint of the model-facing catalog last announced; a change after a
    /// refresh emits notifications/tools/list_changed.
    fingerprint: Mutex<String>,
    list_changed: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    delegate: Mutex<Option<Arc<ChildConn>>>,
    started_at: Instant,
    services: ServicesState,
    /// MCP clientInfo.name from initialize (sender label of new4_act messages).
    client_name: Mutex<String>,
}

impl Server {
    pub fn new(cfg: Config, opts: ServerOptions) -> Arc<Server> {
        let base = opts.breaker_base.as_millis() as u64;
        let max = opts.breaker_max.as_millis() as u64;
        let cfg = Arc::new(cfg);
        let mut pm = PeerManager::with_breaker(cfg.clone(), base, max);
        pm.set_init_timeout(opts.init_timeout);
        pm.set_reprobe_wait(opts.reprobe_wait);
        let cached_down = match &opts.peer_health {
            Some(path) => pm.enable_health_cache(path, opts.health_trust.as_millis() as u64),
            None => Vec::new(),
        };
        let peers = Arc::new(pm);
        // Known-down peers from the cache are re-probed in the background; calls
        // meanwhile fail fast with from_cache:true instead of waiting on ssh.
        for node in cached_down {
            let pm = peers.clone();
            log("peer_from_cache", json!({"node": node}));
            let _ = thread::Builder::new()
                .name(format!("n4-cache-probe-{}", node))
                .spawn(move || {
                    pm.probe_cached(&node);
                });
        }
        let services = ServicesState::load(&opts.services_config);
        if let Some(e) = &services.error {
            log("services_config_error", json!({"path": services.path, "error": e}));
        }
        let cached = read_cache(&opts.catalog_cache);
        let fingerprint = cached
            .as_ref()
            .map(|c| catalog_fingerprint(c, opts.catalog_mode))
            .unwrap_or_else(|| "[]".into());
        Arc::new(Server {
            cfg,
            opts,
            peers,
            catalog: Mutex::new(cached),
            refreshing: Mutex::new(false),
            refresh_cv: Condvar::new(),
            fingerprint: Mutex::new(fingerprint),
            list_changed: Mutex::new(None),
            delegate: Mutex::new(None),
            started_at: Instant::now(),
            services,
            client_name: Mutex::new(String::new()),
        })
    }

    pub fn from_options(opts: ServerOptions) -> Result<Arc<Server>, String> {
        let cfg = opts.load_config()?;
        Ok(Server::new(cfg, opts))
    }

    fn catalog_snapshot(&self) -> Option<CatalogData> {
        self.catalog.lock().unwrap().clone()
    }

    /// Refresh the catalog from peers (default Linux node first, plus mini_node).
    fn refresh_catalog_blocking(self: &Arc<Self>) -> Option<CatalogData> {
        let prev = self.catalog_snapshot();
        let linux_order: Vec<String> = {
            let mut order: Vec<&str> = Vec::new();
            let def = self.cfg.default_node.as_str();
            if LINUX_NODES.contains(&def) && self.cfg.peers.contains_key(def) {
                order.push(def);
            }
            for n in LINUX_NODES {
                if !order.contains(&n) && self.cfg.peers.contains_key(n) {
                    order.push(n);
                }
            }
            order.into_iter().map(|s| s.to_string()).collect()
        };
        let timeout = self.opts.catalog_timeout;
        let mut linux: Option<Vec<Value>> = None;
        let mut linux_live = false;
        for node in &linux_order {
            match self.peers.request(node, "tools/list", None, timeout) {
                Ok(reply) => {
                    if let Some(arr) = reply
                        .value
                        .get("result")
                        .and_then(|r| r.get("tools"))
                        .and_then(|t| t.as_array())
                    {
                        linux = Some(arr.clone());
                        linux_live = true;
                        break;
                    }
                }
                Err(_) => continue,
            }
        }
        let mut mini_node: Option<Vec<Value>> = None;
        let mut mini_node_os: Option<String> = None;
        let mut mini_node_live = false;
        if self.cfg.peers.contains_key("mini_node") {
            match self.peers.request("mini_node", "tools/list", None, timeout) {
                Ok(reply) => {
                    if let Some(arr) = reply
                        .value
                        .get("result")
                        .and_then(|r| r.get("tools"))
                        .and_then(|t| t.as_array())
                    {
                        mini_node_os = Some(if is_linux_gateway(&Value::Array(arr.clone())) {
                            "linux".into()
                        } else {
                            "windows".into()
                        });
                        let filtered: Vec<Value> = arr
                            .iter()
                            .filter(|t| {
                                t.get("name")
                                    .and_then(|n| n.as_str())
                                    .map(|n| n.starts_with("mini_node_"))
                                    .unwrap_or(false)
                            })
                            .cloned()
                            .collect();
                        mini_node = Some(filtered);
                        mini_node_live = true;
                    }
                }
                Err(_) => {}
            }
        }
        let prev_linux = prev.as_ref().map(|c| c.linux.clone()).unwrap_or_default();
        let prev_mini_node = prev.as_ref().map(|c| c.mini_node.clone()).unwrap_or_default();
        let next_linux = linux.unwrap_or(prev_linux);
        let next_mini_node = mini_node.unwrap_or(prev_mini_node);
        let next_os = mini_node_os.or_else(|| prev.as_ref().and_then(|c| c.mini_node_os.clone()));
        let any_live = linux_live || mini_node_live;
        // Never keep a "live" label on data no peer just confirmed: a refresh with
        // no live answer downgrades the label to "stale" (or keeps cache/none).
        let source: String = if linux_live && mini_node_live {
            "live".to_string()
        } else if any_live {
            "partial".to_string()
        } else {
            match prev.as_ref().map(|c| c.source.as_str()) {
                None | Some("none") => "none".to_string(),
                Some("cache") => "cache".to_string(),
                Some(_) => "stale".to_string(),
            }
        };
        let fetched_at_ms = if any_live {
            Some(now_ms())
        } else {
            prev.as_ref().and_then(|c| c.fetched_at_ms)
        };
        let next = CatalogData {
            linux: next_linux,
            mini_node: next_mini_node,
            mini_node_os: next_os,
            source,
            fetched_at_ms,
        };
        if any_live {
            write_cache(&self.opts.catalog_cache, &next, &self.cfg.hub);
        }
        *self.catalog.lock().unwrap() = Some(next.clone());
        self.announce_if_changed(&next);
        Some(next)
    }

    /// Install the callback that writes notifications/tools/list_changed.
    pub fn set_list_changed_notifier(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.list_changed.lock().unwrap() = Some(f);
    }

    fn announce_if_changed(&self, data: &CatalogData) {
        let fp = catalog_fingerprint(data, self.opts.catalog_mode);
        let changed = {
            let mut cur = self.fingerprint.lock().unwrap();
            if *cur != fp {
                *cur = fp;
                true
            } else {
                false
            }
        };
        if changed {
            log(
                "catalog_changed",
                json!({"tools": self.full_catalog(data).len(), "source": data.source}),
            );
            let cb = self.list_changed.lock().unwrap().clone();
            if let Some(cb) = cb {
                cb();
            }
        }
    }

    /// Run a refresh, or wait for the one already running and return its result.
    fn refresh_catalog_task(self: &Arc<Self>) -> Option<CatalogData> {
        {
            let mut running = self.refreshing.lock().unwrap();
            if *running {
                while *running {
                    running = self.refresh_cv.wait(running).unwrap();
                }
                drop(running);
                return self.catalog_snapshot();
            }
            *running = true;
        }
        let _guard = RefreshGuard(self);
        self.refresh_catalog_blocking()
    }

    /// Background refresh: start one unless a refresh is already running.
    fn refresh_in_background(self: &Arc<Self>) {
        if *self.refreshing.lock().unwrap() {
            return;
        }
        let s = self.clone();
        let _ = thread::Builder::new()
            .name("n4-catalog-refresh".into())
            .spawn(move || {
                s.refresh_catalog_task();
            });
    }

    fn catalog_for_list(self: &Arc<Self>) -> CatalogData {
        let snapshot = self.catalog_snapshot();
        if let Some(c) = &snapshot {
            if !c.linux.is_empty() {
                self.refresh_in_background();
                return c.clone();
            }
        }
        self.refresh_catalog_task()
            .or(snapshot)
            .unwrap_or_else(CatalogData::empty)
    }

    fn ensure_mini_node_known(self: &Arc<Self>) -> Option<CatalogData> {
        let snap = self.catalog_snapshot();
        let known = snap
            .as_ref()
            .map(|c| c.mini_node_os.is_some())
            .unwrap_or(false);
        if self.cfg.peers.contains_key("mini_node") && !known {
            return self.refresh_catalog_task().or(snap);
        }
        snap
    }

    fn full_catalog(&self, data: &CatalogData) -> Vec<Value> {
        build_core_catalog(&data.linux, &data.mini_node, data.mini_node_os.as_deref())
    }

    fn delegate_conn(&self) -> Result<Arc<ChildConn>, String> {
        let mut guard = self.delegate.lock().unwrap();
        if let Some(conn) = guard.as_ref() {
            if conn.is_alive() {
                return Ok(conn.clone());
            }
            *guard = None;
        }
        // Never hand the router the production config: its initialize would ssh to
        // every peer and its catalog refresh would rewrite the production cache.
        // android/rag tools are router-local, so the derived config has no peers
        // and no catalog_cache/catalog_seed.
        let cfg_path = self.delegate_config_path();
        write_delegate_config(&cfg_path, &self.cfg)
            .map_err(|e| format!("delegate_config_write_failed: {}", e))?;
        let args = vec![
            self.opts.router_js.to_string_lossy().to_string(),
            cfg_path.to_string_lossy().to_string(),
        ];
        let conn = ChildConn::spawn("node", &args, &BTreeMap::new(), None)
            .map_err(|e| format!("delegate_spawn_failed: {}", e))?;
        let init_params = json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "n4-mcp-core", "version": crate::VERSION}
        });
        let reply = conn.request(
            "initialize",
            Some(&init_params),
            Duration::from_millis(PEER_INIT_TIMEOUT_MS),
        );
        let ok = match &reply {
            Ok(r) => r.value.get("error").is_none() && r.value.get("result").is_some(),
            Err(_) => false,
        };
        if !ok {
            conn.kill();
            let detail = match reply {
                Err(ChildRequestError::Timeout { .. }) => "delegate_initialize_timeout".to_string(),
                Err(ChildRequestError::Unavailable(e)) | Err(ChildRequestError::Lost(e)) => e,
                Ok(r) => r
                    .value
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .map(|s| format!("delegate_initialize_failed: {}", s))
                    .unwrap_or_else(|| "delegate_initialize_failed".into()),
            };
            return Err(detail);
        }
        let _ = conn.notify("notifications/initialized", None);
        *guard = Some(conn.clone());
        Ok(conn)
    }

    /// Derived router config for the delegate child, in the core's state dir.
    pub fn delegate_config_path(&self) -> PathBuf {
        self.opts
            .catalog_cache
            .parent()
            .map(|p| p.join("delegate-router.json"))
            .unwrap_or_else(|| PathBuf::from(DEFAULT_DELEGATE_CONFIG))
    }

    fn is_delegated(name: &str) -> bool {
        name.starts_with("new4_android_")
            || name == "new4_rag_search"
            || name == "new4_rag_open"
    }

    pub fn fallback_is_mutating(tool: &str) -> bool {
        matches!(
            tool,
            "new4_shell_exec"
                | "new4_file_write"
                | "new4_input"
                | "new4_input_keyboard"
                | "new4_input_mouse"
                | "new4_lease"
                | "new4_release"
                | "new4_process_start"
                | "new4_process_stop"
                | "new4_ydotool"
                | "new4_xdotool"
                | "new4_kdotool"
                | "new4_dotool"
                | "new4_ware_call"
                | "new4_android_input"
                | "new4_android_launch"
        )
    }

    fn is_mutating(&self, tool: &str, catalog: Option<&CatalogData>) -> bool {
        if let Some(data) = catalog {
            for t in data.linux.iter().chain(data.mini_node.iter()) {
                if t.get("name").and_then(|n| n.as_str()) == Some(tool) {
                    if let Some(ro) = t
                        .get("annotations")
                        .and_then(|a| a.get("readOnlyHint"))
                        .and_then(|v| v.as_bool())
                    {
                        return !ro;
                    }
                    break;
                }
            }
        }
        Self::fallback_is_mutating(tool)
    }

    fn route_error_result(class: &str, message: &str) -> Value {
        json!({
            "content": [{"type": "text", "text": json!({"error": {"class": class, "message": message}}).to_string()}],
            "isError": true
        })
    }

    fn error_result(err: Value) -> Value {
        json!({
            "content": [{"type": "text", "text": json!({"error": err}).to_string()}],
            "isError": true
        })
    }

    /// A request that reached the peer before the peer died: never a retry
    /// invitation (no retry_after_ms); mutating calls say outcome unknown.
    fn lost_error(node: &str, detail: &str, mutating: bool, operation_id: Option<&str>) -> Value {
        let mut obj = Map::new();
        obj.insert("class".into(), Value::String("unreachable".into()));
        obj.insert("node".into(), Value::String(node.to_string()));
        obj.insert("sent".into(), Value::Bool(true));
        obj.insert("detail".into(), Value::String(detail.to_string()));
        if mutating {
            obj.insert("outcome".into(), Value::String("unknown".into()));
            if let Some(op) = operation_id {
                obj.insert("operation_id".into(), Value::String(op.to_string()));
            }
            obj.insert(
                "message".into(),
                Value::String(
                    "request was delivered, then the peer connection was lost; read new4_operation_receipt for this operation_id before any retry"
                        .into(),
                ),
            );
        }
        Value::Object(obj)
    }

    fn peer_error_result(
        &self,
        err: &PeerError,
        tool: &str,
        operation_id: Option<&str>,
        catalog: Option<&CatalogData>,
    ) -> Value {
        match err {
            PeerError::Unreachable {
                node,
                since,
                retry_after_ms,
                detail,
                cache,
            } => {
                let mut obj = Map::new();
                obj.insert("class".into(), json!("unreachable"));
                obj.insert("node".into(), json!(node));
                obj.insert("since".into(), json!(since));
                obj.insert("retry_after_ms".into(), json!(retry_after_ms));
                obj.insert("detail".into(), json!(detail));
                if let Some(c) = cache {
                    // Down state from a previous process (disk cache), not a live
                    // observation; a background probe is re-checking the peer.
                    obj.insert("from_cache".into(), Value::Bool(true));
                    obj.insert("age_ms".into(), json!(c.observed_age_ms()));
                    obj.insert("observed_at".into(), json!(iso_from_ms(c.observed_at_ms)));
                    obj.insert("sent".into(), Value::Bool(false));
                }
                Self::error_result(Value::Object(obj))
            }
            PeerError::Timeout { node, sent } => {
                let mut obj = Map::new();
                obj.insert("class".into(), Value::String("timeout".into()));
                obj.insert("node".into(), Value::String(node.clone()));
                if !*sent {
                    // Abandoned in the write queue: provably never delivered.
                    obj.insert("sent".into(), Value::Bool(false));
                    obj.insert(
                        "message".into(),
                        Value::String("peer_timeout: request not sent (peer not reading)".into()),
                    );
                    return Self::error_result(Value::Object(obj));
                }
                if self.is_mutating(tool, catalog) {
                    obj.insert("outcome".into(), Value::String("unknown".into()));
                    if let Some(op) = operation_id {
                        obj.insert("operation_id".into(), Value::String(op.to_string()));
                    }
                }
                obj.insert("message".into(), Value::String("peer_timeout".into()));
                Self::error_result(Value::Object(obj))
            }
            PeerError::Lost { node, detail } => {
                Self::error_result(Self::lost_error(node, detail, self.is_mutating(tool, catalog), operation_id))
            }
            PeerError::Unavailable { node, detail } => Self::error_result(json!({
                "class": "unreachable",
                "node": node,
                "detail": detail
            })),
            PeerError::Unroutable { node } => Self::error_result(json!({
                "class": "unroutable",
                "node": node,
                "message": "unroutable_node"
            })),
            // Cold start still inside its initialize handshake: nothing was sent,
            // so the outcome is known (not executed) and a later retry is safe.
            PeerError::Starting { node } => Self::error_result(json!({
                "class": "unreachable",
                "node": node,
                "detail": "peer_starting: initialize still running; request not sent",
                "sent": false
            })),
        }
    }

    /// Route and execute a native gateway tool, returning the MCP result value.
    fn invoke_native(
        self: &Arc<Self>,
        tool: &str,
        args: &Value,
        mode: DetailMode,
        max_bytes: usize,
        catalog: Option<&CatalogData>,
        timeout: Duration,
    ) -> Result<Value, Value> {
        // Returns the shaped result or a peer error result as Err(result value).
        let ctx = RouteCtx {
            peers: &self.cfg.peers,
            default_node: &self.cfg.default_node,
            mini_node_linux: catalog
                .and_then(|c| c.mini_node_os.as_deref())
                .map(|s| s == "linux")
                .unwrap_or(false),
        };
        let (node, forwarded) = match route(tool, args, &ctx) {
            Ok(v) => v,
            Err(e) => {
                let class = if e.starts_with("invalid_tool_name")
                    || e.starts_with("invalid_arguments")
                    || e.starts_with("invalid_target_uri")
                    || e.starts_with("uri_node_mismatch")
                {
                    "invalid_arguments"
                } else {
                    "unroutable"
                };
                return Err(Self::route_error_result(class, &e));
            }
        };
        let operation_id = forwarded
            .get("operation_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let params = json!({"name": tool, "arguments": forwarded});
        let reply = match self
            .peers
            .request_with_init_timeout(&node, "tools/call", Some(&params), timeout, timeout)
        {
            Ok(r) => r,
            Err(e) => {
                return Err(self.peer_error_result(
                    &e,
                    tool,
                    operation_id.as_deref(),
                    catalog,
                ));
            }
        };
        if let Some(err) = reply.value.get("error") {
            let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-32000);
            let message = err
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("gateway_error")
                .to_string();
            let class = if code == -32602
                || message.contains("invalid_arguments")
                || message.contains("invalid tool")
                || message.contains("unknown tool")
            {
                "invalid_arguments"
            } else if message.contains("not_found") || message.contains("not found") {
                "not_found"
            } else {
                "gateway_error"
            };
            let mut em = Map::new();
            em.insert("class".into(), Value::String(class.into()));
            em.insert("node".into(), Value::String(node));
            em.insert("code".into(), json!(code));
            em.insert("message".into(), Value::String(message));
            return Err(Self::error_result(Value::Object(em)));
        }
        let result = reply
            .value
            .get("result")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if tool == "new4_operation_receipt" {
            let shaped = shape_result(
                &result,
                &ShapeOpts {
                    mode,
                    max_bytes,
                    tool,
                    node: &node,
                    operation_id: operation_id.as_deref(),
                },
            );
            // Only receipt_missing is mapped; normal receipts pass through untouched.
            if is_mapped_missing(&shaped) {
                return Ok(shaped);
            }
            if mode == DetailMode::Full {
                if let Some(raw) = reply.raw_result {
                    return Ok(RawMarker::into_value(raw));
                }
            }
            return Ok(result);
        }
        if mode == DetailMode::Full {
            if let Some(raw) = reply.raw_result {
                return Ok(RawMarker::into_value(raw));
            }
            return Ok(result);
        }
        let shaped = shape_result(
            &result,
            &ShapeOpts {
                mode,
                max_bytes,
                tool,
                node: &node,
                operation_id: operation_id.as_deref(),
            },
        );
        Ok(shaped)
    }

    /// Read-only batch member call (new4_fleet). Budget = peer init timeout, so a
    /// cold ssh start is measured, not cut off; down peers fail fast via the breaker.
    fn invoke_native_raw(self: &Arc<Self>, tool: &str, args: &Value) -> Value {
        let catalog = self.catalog_snapshot();
        let timeout = self.opts.init_timeout.min(self.opts.call_timeout);
        match self.invoke_native(tool, args, DetailMode::Compact, DEFAULT_MAX_BYTES, catalog.as_ref(), timeout)
        {
            Ok(v) => v,
            Err(v) => v,
        }
    }

    fn handle_tools_call(
        self: &Arc<Self>,
        params: &Value,
    ) -> HandlerOutcome {
        let name = match params.get("name").and_then(|n| n.as_str()) {
            Some(n) => n.to_string(),
            None => {
                return HandlerOutcome::Json(Self::route_error_result(
                    "invalid_arguments",
                    "invalid tool name",
                ))
            }
        };
        let raw_args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(v) => v.clone(),
        };
        if !raw_args.is_object() {
            return HandlerOutcome::Json(Self::route_error_result(
                "invalid_arguments",
                "invalid_arguments",
            ));
        }
        let started = Instant::now();

        // Core tools.
        if name == "new4_fabric_status" {
            let full = match raw_args.get("detail") {
                None | Some(Value::Null) => false,
                Some(Value::String(d)) if d == "compact" => false,
                Some(Value::String(d)) if d == "full" => true,
                Some(_) => {
                    return HandlerOutcome::Json(Self::route_error_result(
                        "invalid_arguments",
                        "detail must be \"compact\" or \"full\"",
                    ))
                }
            };
            let result = self.handle_fabric_status_mode(full);
            log_call(&name, None, started.elapsed().as_secs_f64() * 1000.0, true, Some(&raw_args));
            return HandlerOutcome::Json(result);
        }
        if name == "new4_fleet" {
            let result = self.handle_fleet(&raw_args);
            let ok = result.get("isError").and_then(|v| v.as_bool()) != Some(true);
            log_call(&name, None, started.elapsed().as_secs_f64() * 1000.0, ok, Some(&raw_args));
            return HandlerOutcome::Json(result);
        }

        // Read-only n4 service tools (core-owned: native HTTP + fixed gateway templates).
        if crate::services::is_service_tool(&name) {
            let result = self.handle_service_tool(&name, &raw_args);
            let ok = result.get("isError").and_then(|v| v.as_bool()) != Some(true);
            log_call(&name, None, started.elapsed().as_secs_f64() * 1000.0, ok, Some(&raw_args));
            return HandlerOutcome::Json(result);
        }

        // Delegated router tools (android / rag), passed through unchanged.
        if Self::is_delegated(&name) {
            let outcome = self.handle_delegated(&name, &raw_args, started);
            return outcome;
        }

        // Native tools: validate core output-mode args and strip before forwarding.
        // n4ware free reads (owner decision 12-18): shot/thumb/tree/windows get
        // a core-generated ro- operation_id when the caller sent none.
        let mut raw_args = raw_args;
        if name == "new4_ware_call" {
            if let Some(obj) = raw_args.as_object_mut() {
                // Caller ids follow the new4_act rules (no ro-, no reuse);
                // an action still without an id is refused here in the
                // service error shape, without a gateway round trip.
                let state_dir = self.opts.services_config.parent().map(|p| p.to_path_buf());
                let refused = crate::services::ware::check_caller_op(obj, state_dir.as_deref()).err().or_else(|| {
                    crate::services::ware::add_free_read_op(obj);
                    crate::services::ware::missing_op(obj)
                });
                if let Some(e) = refused {
                    log_call(&name, None, started.elapsed().as_secs_f64() * 1000.0, false, Some(&raw_args));
                    return HandlerOutcome::Json(crate::services::error_result(e));
                }
            }
        }
        let catalog_opt = self.ensure_mini_node_known();
        let catalog_ref = catalog_opt.as_ref();
        let native_detail = native_declares(catalog_ref, &name, "detail");
        let native_max = native_declares(catalog_ref, &name, "max_bytes");
        let mut forward = match raw_args.as_object() {
            Some(o) => o.clone(),
            None => Map::new(),
        };
        let mut mode = DetailMode::Compact;
        if !native_detail {
            if let Some(v) = forward.remove("detail") {
                match v.as_str() {
                    Some("compact") => mode = DetailMode::Compact,
                    Some("full") => mode = DetailMode::Full,
                    _ => {
                        let res = Self::route_error_result(
                            "invalid_arguments",
                            "detail must be \"compact\" or \"full\"",
                        );
                        log_call(&name, None, started.elapsed().as_secs_f64() * 1000.0, false, Some(&raw_args));
                        return HandlerOutcome::Json(res);
                    }
                }
            }
        }
        let mut max_bytes = DEFAULT_MAX_BYTES;
        if !native_max {
            if let Some(v) = forward.remove("max_bytes") {
                match v.as_u64() {
                    Some(n) if (MIN_MAX_BYTES as u64..=MAX_MAX_BYTES as u64).contains(&n) => {
                        max_bytes = n as usize;
                    }
                    _ => {
                        let res = Self::route_error_result(
                            "invalid_arguments",
                            "max_bytes must be an integer in 512..1048576",
                        );
                        log_call(&name, None, started.elapsed().as_secs_f64() * 1000.0, false, Some(&raw_args));
                        return HandlerOutcome::Json(res);
                    }
                }
            }
        }
        let forwarded = Value::Object(forward);
        let log_node = {
            let ctx = RouteCtx {
                peers: &self.cfg.peers,
                default_node: &self.cfg.default_node,
                mini_node_linux: catalog_ref
                    .and_then(|c| c.mini_node_os.as_deref())
                    .map(|s| s == "linux")
                    .unwrap_or(false),
            };
            route(&name, &forwarded, &ctx).ok().map(|(n, _)| n)
        };
        let outcome = self.invoke_native(&name, &forwarded, mode, max_bytes, catalog_ref, self.opts.call_timeout);
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        match outcome {
            Ok(v) => {
                if let Some(raw) = RawMarker::take(&v) {
                    log_call(&name, log_node.as_deref(), elapsed, true, Some(&raw_args));
                    HandlerOutcome::RawResult(raw)
                } else {
                    let ok = v.get("isError").and_then(|x| x.as_bool()) != Some(true);
                    log_call(&name, log_node.as_deref(), elapsed, ok, Some(&raw_args));
                    HandlerOutcome::Json(v)
                }
            }
            Err(v) => {
                log_call(&name, log_node.as_deref(), elapsed, false, Some(&raw_args));
                HandlerOutcome::Json(v)
            }
        }
    }

    fn handle_delegated(
        self: &Arc<Self>,
        name: &str,
        args: &Value,
        started: Instant,
    ) -> HandlerOutcome {
        let conn = match self.delegate_conn() {
            Ok(c) => c,
            Err(detail) => {
                log_call(name, None, started.elapsed().as_secs_f64() * 1000.0, false, Some(args));
                return HandlerOutcome::Json(Self::error_result(json!({
                    "class": "gateway_error",
                    "message": detail
                })));
            }
        };
        let params = json!({"name": name, "arguments": args});
        let timeout = self.opts.call_timeout;
        match conn.request("tools/call", Some(&params), timeout) {
            Ok(reply) => {
                let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                if let Some(err) = reply.value.get("error") {
                    let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-32000);
                    let message = err
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("gateway_error")
                        .to_string();
                    log_call(name, Some("delegate"), elapsed, false, Some(args));
                    return HandlerOutcome::Error { code, message };
                }
                let ok = reply
                    .value
                    .get("result")
                    .and_then(|r| r.get("isError"))
                    .and_then(|e| e.as_bool())
                    != Some(true);
                log_call(name, Some("delegate"), elapsed, ok, Some(args));
                if let Some(raw) = reply.raw_result {
                    HandlerOutcome::RawResult(raw)
                } else {
                    HandlerOutcome::Json(
                        reply.value.get("result").cloned().unwrap_or_else(|| json!({})),
                    )
                }
            }
            Err(ChildRequestError::Timeout { sent }) => {
                let catalog = self.catalog_snapshot();
                let operation_id = args.get("operation_id").and_then(|v| v.as_str());
                let res = self.peer_error_result(
                    &PeerError::Timeout {
                        node: "delegate".into(),
                        sent,
                    },
                    name,
                    operation_id,
                    catalog.as_ref(),
                );
                log_call(name, Some("delegate"), started.elapsed().as_secs_f64() * 1000.0, false, Some(args));
                HandlerOutcome::Json(res)
            }
            Err(ChildRequestError::Lost(detail)) => {
                let catalog = self.catalog_snapshot();
                let operation_id = args.get("operation_id").and_then(|v| v.as_str());
                let res = Self::error_result(Self::lost_error(
                    "delegate",
                    &detail,
                    self.is_mutating(name, catalog.as_ref()),
                    operation_id,
                ));
                log_call(name, Some("delegate"), started.elapsed().as_secs_f64() * 1000.0, false, Some(args));
                HandlerOutcome::Json(res)
            }
            Err(ChildRequestError::Unavailable(detail)) => {
                let res = Self::error_result(json!({
                    "class": "unreachable",
                    "node": "delegate",
                    "sent": false,
                    "detail": detail
                }));
                log_call(name, Some("delegate"), started.elapsed().as_secs_f64() * 1000.0, false, Some(args));
                HandlerOutcome::Json(res)
            }
        }
    }

    fn handle_service_tool(self: &Arc<Self>, name: &str, args: &Value) -> Value {
        let catalog = self.ensure_mini_node_known();
        let mini_node_linux = catalog
            .as_ref()
            .and_then(|c| c.mini_node_os.as_deref())
            .map(|s| s == "linux")
            .unwrap_or(false);
        let gateway_nodes: Vec<String> = self
            .peers
            .node_names()
            .into_iter()
            .filter(|n| n != "mini_node" || mini_node_linux)
            .collect();
        let gw = ServerGateway { srv: self, catalog };
        let state_dir = self.opts.services_config.parent().map(|p| p.to_path_buf());
        let client = self.client_name.lock().unwrap().clone();
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_default();
        let sender = crate::services::sender_label(&client, &host);
        let ctx = ServiceCtx { gw: &gw, cfg: &self.services.cfg, gateway_nodes, state_dir, sender };
        crate::services::handle(&ctx, name, args)
    }

    fn probe_node(&self, node: &str) -> Value {
        let transport = self.cfg.transport_for(node);
        let starts = self
            .peers
            .stats(node)
            .map(|s| s.starts)
            .unwrap_or(0);
        if let Some(down) = self.peers.cached_down(node) {
            if let Some(c) = &down.cache {
                // From the disk cache (previous process), re-probe running.
                return json!({
                    "node": node,
                    "state": "down",
                    "from_cache": true,
                    "since": down.since,
                    "observed_at": iso_from_ms(c.observed_at_ms),
                    "age_ms": c.observed_age_ms(),
                    "error": down.error,
                    "reachable": false,
                    "rtt_ms": Value::Null,
                    "transport": transport,
                    "process_starts": starts
                });
            }
            return json!({
                "node": node,
                "state": "down",
                "since": down.since,
                "age_ms": down.age_ms,
                "error": down.error,
                "reachable": false,
                "rtt_ms": Value::Null,
                "transport": transport,
                "process_starts": starts
            });
        }
        match self.peers.ping(node, self.opts.status_timeout) {
            Ok(rtt) => {
                let starts = self.peers.stats(node).map(|s| s.starts).unwrap_or(starts);
                json!({
                    "node": node,
                    "state": "up",
                    "observed_at": now_iso(),
                    "age_ms": 0,
                    "reachable": true,
                    "rtt_ms": round_ms(rtt),
                    "error": Value::Null,
                    "transport": transport,
                    "process_starts": starts
                })
            }
            Err(err) => {
                let starts = self.peers.stats(node).map(|s| s.starts).unwrap_or(starts);
                if let Some(down) = self.peers.cached_down(node) {
                    return json!({
                        "node": node,
                        "state": "down",
                        "since": down.since,
                        "age_ms": down.age_ms,
                        "error": down.error,
                        "reachable": false,
                        "rtt_ms": Value::Null,
                        "transport": transport,
                        "process_starts": starts
                    });
                }
                let state = match err.as_str() {
                    "peer_timeout" => "degraded",
                    "peer_starting" => "unknown",
                    _ => "down",
                };
                json!({
                    "node": node,
                    "state": state,
                    "observed_at": now_iso(),
                    "age_ms": 0,
                    "reachable": false,
                    "rtt_ms": Value::Null,
                    "error": err,
                    "transport": transport,
                    "process_starts": starts
                })
            }
        }
    }

    fn hostname() -> String {
        fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".into())
    }

    /// Compact (default) carrier: one text block with the compact JSON status.
    pub fn handle_fabric_status(self: &Arc<Self>) -> Value {
        self.handle_fabric_status_mode(false)
    }

    pub fn handle_fabric_status_mode(self: &Arc<Self>, full: bool) -> Value {
        let nodes: Vec<String> = self.peers.node_names();
        let mut handles = Vec::new();
        for node in nodes.clone() {
            let srv = self.clone();
            handles.push(thread::spawn(move || srv.probe_node(&node)));
        }
        let mut entries = Vec::new();
        for h in handles {
            if let Ok(v) = h.join() {
                entries.push(v);
            }
        }
        let cat = self.catalog_snapshot();
        let tools_count = cat
            .as_ref()
            .map(|c| self.full_catalog(c).len())
            .unwrap_or(0);
        let mini_node_os = cat
            .as_ref()
            .and_then(|c| c.mini_node_os.clone())
            .unwrap_or_else(|| "unknown".into());
        let source = cat
            .as_ref()
            .map(|c| c.source.clone())
            .unwrap_or_else(|| "none".into());
        let fetched = cat.as_ref().and_then(|c| c.fetched_at_ms);
        let cat_observed = fetched.map(|ms| Value::String(iso_from_ms(ms))).unwrap_or(Value::Null);
        let cat_age = fetched
            .map(|ms| json!(now_ms().saturating_sub(ms)))
            .unwrap_or(Value::Null);
        let mut status = json!({
            "hub": self.cfg.hub,
            "router_version": format!("n4-mcp-core {}", crate::VERSION),
            "host": Self::hostname(),
            "platform": std::env::consts::OS,
            "uptime_s": self.started_at.elapsed().as_secs(),
            "default_node": self.cfg.default_node,
            "catalog": {
                "source": source,
                "tools": tools_count,
                "mini_node_os": mini_node_os,
                "observed_at": cat_observed,
                "age_ms": cat_age
            },
            "nodes": entries,
            "services_config": {
                "path": self.services.path,
                "source": self.services.source,
                "error": self.services.error
            },
            "observed_at": now_iso()
        });
        let counts = count_states(&entries);
        let text = format!(
            "New4 hub {}: {} up, {} down, {} degraded, {} unknown; catalog {} tools ({})",
            self.cfg.hub,
            counts[0],
            counts[1],
            counts[2],
            counts[3],
            tools_count,
            source
        );
        if let Some(o) = status.as_object_mut() {
            o.insert("summary".into(), Value::String(text));
        }
        core_result(status, full)
    }

    fn handle_fleet(self: &Arc<Self>, args: &Value) -> Value {
        let obj = match args.as_object() {
            Some(o) => o,
            None => return Self::route_error_result("invalid_arguments", "invalid_arguments"),
        };
        let all_nodes = self.peers.node_names();
        let nodes: Vec<String> = match obj.get("nodes") {
            None | Some(Value::Null) => all_nodes.clone(),
            Some(Value::Array(arr)) => {
                let mut out = Vec::new();
                for v in arr {
                    match v.as_str() {
                        Some(s) if NODES.contains(&s) => out.push(s.to_string()),
                        _ => {
                            return Self::route_error_result(
                                "invalid_arguments",
                                "nodes must be an array of known node ids",
                            )
                        }
                    }
                }
                out
            }
            Some(_) => {
                return Self::route_error_result(
                    "invalid_arguments",
                    "nodes must be an array of node ids",
                )
            }
        };
        let checks: Vec<String> = match obj.get("checks") {
            None | Some(Value::Null) => vec!["status".into()],
            Some(Value::Array(arr)) => {
                let mut out = Vec::new();
                for v in arr {
                    match v.as_str() {
                        Some(c @ ("status" | "file_metadata" | "inference")) => {
                            if !out.iter().any(|x: &String| x == c) {
                                out.push(c.to_string())
                            }
                        }
                        _ => {
                            return Self::route_error_result(
                                "invalid_arguments",
                                "checks allows only status, inference and file_metadata",
                            )
                        }
                    }
                }
                if out.is_empty() {
                    vec!["status".into()]
                } else {
                    out
                }
            }
            Some(_) => {
                return Self::route_error_result(
                    "invalid_arguments",
                    "checks must be an array",
                )
            }
        };
        let uris: Vec<String> = match obj.get("uris") {
            Some(Value::Array(arr)) => {
                let mut out = Vec::new();
                for v in arr {
                    match v.as_str() {
                        Some(s) => out.push(s.to_string()),
                        None => {
                            return Self::route_error_result(
                                "invalid_arguments",
                                "uris must be an array of strings",
                            )
                        }
                    }
                }
                out
            }
            Some(Value::Null) | None => Vec::new(),
            Some(_) => {
                return Self::route_error_result(
                    "invalid_arguments",
                    "uris must be an array of strings",
                )
            }
        };
        let full_detail = match obj.get("detail") {
            None | Some(Value::Null) => false,
            Some(Value::String(d)) if d == "compact" => false,
            Some(Value::String(d)) if d == "full" => true,
            Some(_) => {
                return Self::route_error_result(
                    "invalid_arguments",
                    "detail must be \"compact\" or \"full\"",
                )
            }
        };
        if checks.iter().any(|c| c == "file_metadata") && uris.is_empty() {
            return Self::route_error_result(
                "invalid_arguments",
                "file_metadata check requires a non-empty uris list",
            );
        }
        let want_inference = checks.iter().any(|c| c == "inference");
        let checks: Vec<String> = checks.into_iter().filter(|c| c != "inference").collect();
        let nodes_filter: Option<Vec<String>> = match obj.get("nodes") {
            Some(Value::Array(_)) => Some(nodes.clone()),
            _ => None,
        };
        // The inference board runs concurrently with the node checks.
        let inference_handle = if want_inference {
            let path = self.opts.inference_config.clone();
            Some(thread::spawn(move || match InferenceConfig::load(&path) {
                Ok(cfg) => crate::inference::board(&cfg, nodes_filter.as_deref()),
                Err(e) => json!({"error": {"class": "invalid_config", "message": e}}),
            }))
        } else {
            None
        };
        let nodes: Vec<String> = if checks.is_empty() { Vec::new() } else { nodes };

        let queue: Arc<Mutex<VecDeque<(usize, String)>>> = Arc::new(Mutex::new(
            nodes
                .iter()
                .enumerate()
                .map(|(i, n)| (i, n.clone()))
                .collect(),
        ));
        let results: Arc<Mutex<Vec<Option<Value>>>> =
            Arc::new(Mutex::new(vec![None; nodes.len()]));
        let workers = nodes.len().min(4);
        let mut handles = Vec::new();
        for _ in 0..workers {
            let srv = self.clone();
            let q = queue.clone();
            let res = results.clone();
            let checks = checks.clone();
            let uris = uris.clone();
            handles.push(thread::spawn(move || loop {
                let item = { q.lock().unwrap().pop_front() };
                let (idx, node) = match item {
                    Some(x) => x,
                    None => break,
                };
                let entry = srv.fleet_node(&node, &checks, &uris, full_detail);
                res.lock().unwrap()[idx] = Some(entry);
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
        let mut summary = Map::new();
        let mut up = 0usize;
        let mut down = 0usize;
        let mut degraded = 0usize;
        let mut unknown = 0usize;
        for e in &entries {
            match e.get("state").and_then(|s| s.as_str()).unwrap_or("unknown") {
                "up" => up += 1,
                "down" => down += 1,
                "degraded" => degraded += 1,
                _ => unknown += 1,
            }
        }
        summary.insert("total".into(), json!(entries.len()));
        summary.insert("up".into(), json!(up));
        summary.insert("down".into(), json!(down));
        summary.insert("degraded".into(), json!(degraded));
        summary.insert("unknown".into(), json!(unknown));
        let mut payload = Map::new();
        payload.insert("observed_at".into(), Value::String(now_iso()));
        if !checks.is_empty() {
            payload.insert("nodes".into(), Value::Array(entries));
            payload.insert("summary".into(), Value::Object(summary));
        }
        if let Some(h) = inference_handle {
            let board = h
                .join()
                .unwrap_or_else(|_| json!({"error": {"class": "internal", "message": "inference_probe_panicked"}}));
            payload.insert("inference".into(), board);
        }
        core_result(Value::Object(payload), full_detail)
    }

    fn fleet_node(
        self: &Arc<Self>,
        node: &str,
        checks: &[String],
        uris: &[String],
        full_detail: bool,
    ) -> Value {
        let started = Instant::now();
        let multiple = checks.len() > 1;
        let mut data_map = Map::new();
        let mut last_data: Option<Value> = None;
        let mut last_receipt: Option<Value> = None;
        let mut first_error: Option<Value> = None;
        let mut states: Vec<String> = Vec::new();
        let mut file_results: Vec<Value> = Vec::new();

        for check in checks {
            if check == "status" {
                let res = self.invoke_native_raw("new4_node_status", &json!({"node_id": node}));
                if res.get("isError").and_then(|v| v.as_bool()) == Some(true) {
                    let err = extract_error(&res);
                    let st = error_state(&err);
                    states.push(st.to_string());
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                } else {
                    let sc = result_payload(&res).unwrap_or_else(|| res.clone());
                    let raw_data = sc.get("data").cloned().unwrap_or(Value::Null);
                    let receipt = sc.get("receipt_ref").cloned();
                    let connected = raw_data
                        .get("connected")
                        .and_then(|c| c.as_bool())
                        .unwrap_or(true);
                    states.push(if connected { "up".into() } else { "down".into() });
                    let data = if full_detail {
                        raw_data
                    } else {
                        fleet_status_summary(&raw_data)
                    };
                    if multiple {
                        data_map.insert("status".into(), data);
                        if let Some(r) = receipt {
                            last_receipt = Some(r);
                        }
                    } else {
                        last_data = Some(data);
                        last_receipt = receipt;
                    }
                }
            } else if check == "file_metadata" {
                let node_uris: Vec<&String> = uris
                    .iter()
                    .filter(|u| uri_node(u).as_deref() == Some(node))
                    .collect();
                if node_uris.is_empty() {
                    states.push("unknown".into());
                    continue;
                }
                // Per-URI gateway errors (not_found, path_denied, ...) stay in
                // that URI's entry and do not decide node health: the gateway
                // answered. Only transport failures mark the node.
                let mut transport_err: Option<Value> = None;
                for u in node_uris {
                    let res = self.invoke_native_raw("new4_file_metadata", &json!({"uri": u}));
                    if res.get("isError").and_then(|v| v.as_bool()) == Some(true) {
                        let err = extract_error(&res);
                        if !is_gateway_answer(&err) && transport_err.is_none() {
                            transport_err = Some(err.clone());
                        }
                        file_results.push(json!({"uri": u, "error": err}));
                    } else {
                        let sc = result_payload(&res).unwrap_or_else(|| res.clone());
                        let data = sc.get("data").cloned().unwrap_or(Value::Null);
                        let receipt = sc.get("receipt_ref").cloned();
                        if let Some(r) = receipt.clone() {
                            last_receipt = Some(r.clone());
                            file_results.push(json!({"uri": u, "data": data, "receipt_ref": r}));
                        } else {
                            file_results.push(json!({"uri": u, "data": data}));
                        }
                    }
                }
                match transport_err {
                    Some(err) => {
                        states.push(error_state(&err).into());
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                    None => states.push("up".into()),
                }
            }
        }

        let state = if states.iter().any(|s| s == "down") {
            "down"
        } else if states.iter().any(|s| s == "degraded") {
            "degraded"
        } else if states.iter().all(|s| s == "unknown") {
            "unknown"
        } else {
            "up"
        };
        let ms = round_ms(started.elapsed().as_secs_f64() * 1000.0);
        let mut entry = Map::new();
        entry.insert("node".into(), Value::String(node.to_string()));
        entry.insert("state".into(), Value::String(state.to_string()));
        entry.insert("ms".into(), ms);
        if checks.len() == 1 && checks[0] == "file_metadata" {
            if !file_results.is_empty() || state == "unknown" {
                entry.insert("data".into(), Value::Array(file_results));
            }
        } else if multiple {
            if !file_results.is_empty() {
                data_map.insert("file_metadata".into(), Value::Array(file_results));
            }
            if !data_map.is_empty() {
                entry.insert("data".into(), Value::Object(data_map));
            }
        } else if let Some(d) = last_data {
            entry.insert("data".into(), d);
        }
        if let Some(e) = first_error {
            // Down state from the disk cache: never present it as live.
            if e.get("from_cache") == Some(&Value::Bool(true)) {
                entry.insert("from_cache".into(), Value::Bool(true));
                if let Some(a) = e.get("age_ms") {
                    entry.insert("age_ms".into(), a.clone());
                }
            }
            entry.insert("error".into(), e);
        }
        if let Some(r) = last_receipt {
            if !multiple {
                entry.insert("receipt_ref".into(), r);
            }
        }
        Value::Object(entry)
    }

    pub fn handle_request(
        self: &Arc<Self>,
        id_present: bool,
        method: &str,
        params: &Value,
    ) -> HandlerOutcome {
        if method == "initialize" {
            let requested = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Some(name) = params.get("clientInfo").and_then(|c| c.get("name")).and_then(|n| n.as_str()) {
                *self.client_name.lock().unwrap() = name.chars().take(64).collect();
            }
            let protocol = if KNOWN_PROTOCOLS.contains(&requested) {
                requested
            } else {
                "2025-11-25"
            };
            return HandlerOutcome::Json(json!({
                "protocolVersion": protocol,
                "capabilities": {"tools": {"listChanged": true}},
                "serverInfo": {"name": "n4-mcp-core", "version": crate::VERSION},
                "instructions": crate::catalog::server_instructions(self.opts.catalog_mode == CatalogMode::Compact)
            }));
        }
        if method == "ping" {
            return HandlerOutcome::Json(json!({}));
        }
        if method == "tools/list" {
            let data = self.catalog_for_list();
            let full = self.full_catalog(&data);
            let tools = match self.opts.catalog_mode {
                CatalogMode::Compact => compact_catalog(&full),
                CatalogMode::Full => full,
            };
            return HandlerOutcome::Json(json!({"tools": tools}));
        }
        if method == "tools/call" {
            return self.handle_tools_call(params);
        }
        if method == "server/discover" {
            return HandlerOutcome::Error {
                code: -32601,
                message: "method_not_found".into(),
            };
        }
        if !id_present {
            return HandlerOutcome::Notification;
        }
        HandlerOutcome::Error {
            code: -32601,
            message: "method_not_found".into(),
        }
    }

    pub fn encode_response(id: &Value, outcome: &HandlerOutcome) -> Option<String> {
        match outcome {
            HandlerOutcome::Notification => None,
            HandlerOutcome::Json(v) => {
                let mut s = String::from("{\"jsonrpc\":\"2.0\",\"id\":");
                s.push_str(&serde_json::to_string(id).unwrap_or_else(|_| "null".into()));
                s.push_str(",\"result\":");
                s.push_str(&v.to_string());
                s.push('}');
                Some(s)
            }
            HandlerOutcome::RawResult(raw) => {
                let mut s = String::from("{\"jsonrpc\":\"2.0\",\"id\":");
                s.push_str(&serde_json::to_string(id).unwrap_or_else(|_| "null".into()));
                s.push_str(",\"result\":");
                s.push_str(raw);
                s.push('}');
                Some(s)
            }
            HandlerOutcome::Error { code, message } => {
                let err = json!({"code": code, "message": message});
                let mut s = String::from("{\"jsonrpc\":\"2.0\",\"id\":");
                s.push_str(&serde_json::to_string(id).unwrap_or_else(|_| "null".into()));
                s.push_str(",\"error\":");
                s.push_str(&err.to_string());
                s.push('}');
                Some(s)
            }
        }
    }

    /// Methods answered on the reader thread, never counted against MAX_INFLIGHT.
    pub fn is_inline_method(method: &str) -> bool {
        method == "initialize" || method == "ping"
    }

    /// Reply when MAX_INFLIGHT is reached: a tool result for tools/call, a
    /// JSON-RPC error for any other method (a tool-shaped result would be an
    /// invalid ListToolsResult etc.).
    pub fn busy_outcome(method: &str) -> HandlerOutcome {
        if method == "tools/call" {
            HandlerOutcome::Json(Self::route_error_result("busy", "too_many_in_flight"))
        } else {
            HandlerOutcome::Error {
                code: -32000,
                message: "busy: too_many_in_flight".into(),
            }
        }
    }

    /// Upper bound for draining in-flight calls at stdin EOF: a call may wait for
    /// a cold peer (ready wait = call timeout) and then run (call timeout).
    pub fn shutdown_grace(&self) -> Duration {
        self.opts.call_timeout * 2 + self.opts.catalog_timeout + Duration::from_secs(1)
    }

    fn run_stdio(self: &Arc<Self>) {
        log(
            "router_start",
            json!({
                "version": crate::VERSION,
                "hub": self.cfg.hub,
                "peers": self.cfg.peers.keys().collect::<Vec<_>>(),
                "catalog": if self.opts.catalog_mode == CatalogMode::Compact { "compact" } else { "full" }
            }),
        );
        for node in &self.opts.warm {
            if !self.cfg.peers.contains_key(node) {
                log("warm_unknown_node", json!({"node": node}));
                continue;
            }
            let srv = self.clone();
            let n = node.clone();
            let _ = thread::Builder::new()
                .name(format!("n4-warm-{}", node))
                .spawn(move || {
                    let t0 = Instant::now();
                    let r = srv.peers.ping(&n, srv.opts.call_timeout);
                    log(
                        "warm",
                        json!({"node": n, "ok": r.is_ok(), "ms": round_ms(t0.elapsed().as_secs_f64() * 1000.0)}),
                    );
                });
        }

        let stdin = io::stdin();
        let mut reader = BufReader::new(stdin.lock());
        let stdout = Arc::new(Mutex::new(io::stdout()));
        {
            let out = stdout.clone();
            self.set_list_changed_notifier(Arc::new(move || {
                write_line(&out, LIST_CHANGED_NOTIFICATION);
            }));
        }
        let inflight = Arc::new(AtomicUsize::new(0));
        let pending: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let cancelled: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));

        loop {
            let mut buf: Vec<u8> = Vec::new();
            match read_line_limited(&mut reader, &mut buf, MAX_LINE) {
                Ok(ReadOutcome::Eof) => break,
                Ok(ReadOutcome::TooLong) => {
                    let line = "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32600,\"message\":\"line_too_long\"}}";
                    write_line(&stdout, line);
                    continue;
                }
                Ok(ReadOutcome::Line) => {}
                Err(_) => break,
            }
            let line = String::from_utf8_lossy(&buf);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                continue;
            }
            let q: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => {
                    write_line(
                        &stdout,
                        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"invalid_json\"}}",
                    );
                    continue;
                }
            };
            let obj = match q.as_object() {
                Some(o) => o,
                None => {
                    write_line(
                        &stdout,
                        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32600,\"message\":\"invalid_request\"}}",
                    );
                    continue;
                }
            };
            let id_present = obj.contains_key("id");
            let id = obj.get("id").cloned().unwrap_or(Value::Null);
            let method = obj
                .get("method")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            let params = obj.get("params").cloned().unwrap_or(Value::Null);

            if method == "notifications/cancelled" {
                let req_id = params
                    .get("requestId")
                    .cloned()
                    .unwrap_or(Value::Null);
                let key = id_key(&req_id);
                let is_pending = pending.lock().unwrap().contains(&key);
                if is_pending {
                    cancelled.lock().unwrap().insert(key);
                }
                continue;
            }
            if !id_present || method.starts_with("notifications/") {
                // Notifications produce no response. notifications/initialized is accepted.
                continue;
            }
            // initialize and ping are cheap and must stay valid under load (ping is
            // the host's liveness check): answer inline, outside the in-flight cap.
            if Self::is_inline_method(&method) {
                let outcome = self.handle_request(true, &method, &params);
                if let Some(line) = Self::encode_response(&id, &outcome) {
                    write_line(&stdout, &line);
                }
                continue;
            }
            let key = id_key(&id);
            let current = inflight.fetch_add(1, Ordering::SeqCst);
            if current >= MAX_INFLIGHT {
                inflight.fetch_sub(1, Ordering::SeqCst);
                if let Some(line) = Self::encode_response(&id, &Self::busy_outcome(&method)) {
                    write_line(&stdout, &line);
                }
                continue;
            }
            pending.lock().unwrap().insert(key.clone());
            let thread_key = key.clone();
            let srv = self.clone();
            let stdout2 = stdout.clone();
            let inflight2 = inflight.clone();
            let pending2 = pending.clone();
            let cancelled2 = cancelled.clone();
            let spawned = thread::Builder::new()
                .name("n4-request".into())
                .spawn(move || {
                    let outcome = srv.handle_request(true, &method, &params);
                    let was_cancelled = cancelled2.lock().unwrap().remove(&thread_key);
                    pending2.lock().unwrap().remove(&thread_key);
                    if !was_cancelled {
                        if let Some(line) = Self::encode_response(&id, &outcome) {
                            write_line(&stdout2, &line);
                        }
                    }
                    inflight2.fetch_sub(1, Ordering::SeqCst);
                });
            if spawned.is_err() {
                pending.lock().unwrap().remove(&key);
                inflight.fetch_sub(1, Ordering::SeqCst);
                let line = "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"thread_spawn_failed\"}}";
                write_line(&stdout, line);
            }
        }

        // Like the router (Promise.allSettled on close), let every in-flight call
        // finish and answer before closing children. Each call is bounded by its
        // own timeouts (peer ready wait + call timeout), so this ends.
        let deadline = Instant::now() + self.shutdown_grace();
        while inflight.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if inflight.load(Ordering::SeqCst) > 0 {
            log("shutdown_inflight_abandoned", json!({"inflight": inflight.load(Ordering::SeqCst)}));
        }
        if let Some(conn) = self.delegate.lock().unwrap().take() {
            conn.close();
        }
        self.peers.shutdown();
    }
}

/// Clears the refresh flag and wakes waiters even if the refresh panics.
struct RefreshGuard<'a>(&'a Arc<Server>);
impl Drop for RefreshGuard<'_> {
    fn drop(&mut self) {
        *self.0.refreshing.lock().unwrap() = false;
        self.0.refresh_cv.notify_all();
    }
}

fn catalog_fingerprint(data: &CatalogData, mode: CatalogMode) -> String {
    let full = build_core_catalog(&data.linux, &data.mini_node, data.mini_node_os.as_deref());
    let tools = match mode {
        CatalogMode::Compact => compact_catalog(&full),
        CatalogMode::Full => full,
    };
    Value::Array(tools).to_string()
}

/// Router config for the android/rag delegate: same hub/default node, no peers
/// (no ssh fan-out on initialize, no keepalive) and no catalog cache/seed, so the
/// delegate never reads or writes the production router's state.
pub fn delegate_config_value(cfg: &Config) -> Value {
    json!({
        "hub": cfg.hub,
        "default_node": cfg.default_node,
        "peers": {}
    })
}

fn write_delegate_config(path: &Path, cfg: &Config) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, delegate_config_value(cfg).to_string())?;
    fs::rename(&tmp, path)
}

/// Small marker used to pass raw gateway result bytes through `invoke_native`.
struct RawMarker;
impl RawMarker {
    fn into_value(raw: String) -> Value {
        let mut m = Map::new();
        m.insert("__n4_raw_result".into(), Value::String(raw));
        Value::Object(m)
    }
    fn take(v: &Value) -> Option<String> {
        v.as_object()
            .and_then(|o| o.get("__n4_raw_result"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
    }
}

/// Result carrier for core tools: compact = ONE copy (text block with compact
/// JSON); full = the same text plus structuredContent.
fn core_result(payload: Value, full: bool) -> Value {
    let mut out = Map::new();
    out.insert(
        "content".into(),
        json!([{"type": "text", "text": payload.to_string()}]),
    );
    if full {
        out.insert("structuredContent".into(), payload);
    }
    out.insert("isError".into(), Value::Bool(false));
    Value::Object(out)
}

fn extract_error(res: &Value) -> Value {
    if let Some(blocks) = res.get("content").and_then(|c| c.as_array()) {
        for b in blocks {
            if let Some(text) = b.get("text").and_then(|t| t.as_str()) {
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    match parsed.get("error") {
                        // Core error object ({class,...}).
                        Some(Value::Object(_)) => return parsed["error"].clone(),
                        // Gateway tool error {ok:false,error:<code>,message:<text>}:
                        // keep code and message, class gateway_error.
                        Some(Value::String(code)) => {
                            let mut m = Map::new();
                            m.insert("class".into(), Value::String("gateway_error".into()));
                            m.insert("code".into(), Value::String(code.clone()));
                            if let Some(msg) = parsed.get("message") {
                                m.insert("message".into(), msg.clone());
                            }
                            return Value::Object(m);
                        }
                        Some(other) => {
                            return json!({"class": "gateway_error", "message": other.clone()})
                        }
                        None => return parsed,
                    }
                }
            }
        }
    }
    json!({"class": "gateway_error", "message": "unknown_error"})
}

/// Node state implied by an error. Transport failures say the node is down or
/// degraded; an answer from the gateway (even an error) proves it is reachable.
fn error_state(err: &Value) -> &'static str {
    match err.get("class").and_then(|c| c.as_str()).unwrap_or("") {
        "timeout" => "degraded",
        "unreachable" | "unroutable" => "down",
        "invalid_arguments" => "up",
        _ => "degraded",
    }
}

/// Whether an error came from the gateway answering (request-level), as opposed
/// to a transport/peer failure.
fn is_gateway_answer(err: &Value) -> bool {
    matches!(
        err.get("class").and_then(|c| c.as_str()).unwrap_or(""),
        "gateway_error" | "not_found" | "invalid_arguments"
    )
}

/// Compact per-node status summary for new4_fleet (detail:"compact").
fn fleet_status_summary(data: &Value) -> Value {
    let obj = match data.as_object() {
        Some(o) => o,
        None => return data.clone(),
    };
    let mut out = Map::new();
    for k in ["connected", "hostname", "runtime", "platform", "observed_at"] {
        if let Some(v) = obj.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    if let Some(caps) = obj.get("capabilities").and_then(|c| c.as_array()) {
        out.insert("capability_count".into(), json!(caps.len()));
    }
    Value::Object(out)
}

fn uri_node(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("new4://owner/")?;
    let end = rest
        .bytes()
        .position(|b| !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
        .unwrap_or(rest.len());
    if end == 0 {
        None
    } else {
        Some(rest[..end].to_string())
    }
}

fn count_states(entries: &[Value]) -> [usize; 4] {
    let mut counts = [0usize; 4];
    for e in entries {
        match e.get("state").and_then(|s| s.as_str()).unwrap_or("unknown") {
            "up" => counts[0] += 1,
            "down" => counts[1] += 1,
            "degraded" => counts[2] += 1,
            _ => counts[3] += 1,
        }
    }
    counts
}

fn write_line(stdout: &Arc<Mutex<io::Stdout>>, line: &str) {
    let mut guard = stdout.lock().unwrap();
    let _ = guard.write_all(line.as_bytes());
    let _ = guard.write_all(b"\n");
    let _ = guard.flush();
}

enum ReadOutcome {
    Line,
    Eof,
    TooLong,
}

fn read_line_limited<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> io::Result<ReadOutcome> {
    let mut too_long = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() && !too_long {
                return Ok(ReadOutcome::Eof);
            }
            return Ok(if too_long {
                ReadOutcome::TooLong
            } else {
                ReadOutcome::Line
            });
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if !too_long {
                if buf.len() + pos > max {
                    too_long = true;
                } else {
                    buf.extend_from_slice(&available[..=pos]);
                }
            }
            reader.consume(pos + 1);
            return Ok(if too_long {
                ReadOutcome::TooLong
            } else {
                ReadOutcome::Line
            });
        }
        let n = available.len();
        if !too_long {
            if buf.len() + n > max {
                too_long = true;
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(n);
    }
}

/// Service-tool gateway path: one `new4_shell_exec` through the normal route,
/// breaker and peer connection; the compact payload's stdout goes to the reducer.
struct ServerGateway<'a> {
    srv: &'a Arc<Server>,
    catalog: Option<CatalogData>,
}

impl ServiceGateway for ServerGateway<'_> {
    fn shell(&self, node: &str, command: &str, operation_id: &str, timeout_ms: u64) -> Result<GwOut, Value> {
        let args = json!({"node_id": node, "command": command, "operation_id": operation_id, "timeout_ms": timeout_ms});
        // Template budget + slack, never more than the core's own call timeout.
        let timeout = Duration::from_millis(timeout_ms + 5_000).min(self.srv.opts.call_timeout);
        let res = match self.srv.invoke_native(
            "new4_shell_exec",
            &args,
            DetailMode::Compact,
            MAX_MAX_BYTES,
            self.catalog.as_ref(),
            timeout,
        ) {
            Ok(v) => v,
            Err(v) => return Err(extract_error(&v)),
        };
        if res.get("isError").and_then(|v| v.as_bool()) == Some(true) {
            return Err(extract_error(&res));
        }
        let payload = result_payload(&res).ok_or_else(|| json!({"class": "bad_response", "detail": "shell_exec result is not JSON"}))?;
        if payload.get("ok") == Some(&Value::Bool(false)) {
            return Err(json!({"class": "gateway_error", "detail": payload.get("error").cloned().unwrap_or(Value::Null).to_string()}));
        }
        let data = payload.get("data").cloned().unwrap_or(Value::Null);
        let text = |k: &str| data.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        Ok(GwOut {
            stdout: text("stdout"),
            stderr: text("stderr"),
            exit_code: data.get("exit_code").and_then(|x| x.as_i64()).unwrap_or(-1),
            timed_out: data.get("timed_out").and_then(|x| x.as_bool()).unwrap_or(false),
            output_limited: data.get("output_limited").and_then(|x| x.as_bool()).unwrap_or(false),
            receipt_ref: payload.get("receipt_ref").cloned(),
        })
    }
}

/// Build a Server from CLI-style options and run stdio MCP loop.
pub fn run_server(opts: ServerOptions) -> Result<(), String> {
    let server = Server::from_options(opts)?;
    server.run_stdio();
    Ok(())
}

pub fn parse_cli(args: &[String]) -> Result<CliAction, String> {
    if args.iter().any(|a| a == "help" || a == "--help" || a == "-h") {
        return Ok(CliAction::Help);
    }
    if args.first().map(|s| s.as_str()) == Some("selftest") {
        return Ok(CliAction::Selftest);
    }
    if args.iter().any(|a| a == "--protocol") {
        return Ok(CliAction::Protocol);
    }
    let mut opts = ServerOptions::default();
    // The real server keeps the on-disk peer-health cache unless told otherwise.
    opts.peer_health = Some(PathBuf::from(DEFAULT_PEER_HEALTH));
    // --state-dir D (or N4_MCP_CORE_STATE) moves catalog cache, delegate config, peer-health
    // and inference.json under D; explicit per-file flags still win.
    let mut state_dir: Option<PathBuf> = std::env::var_os("N4_MCP_CORE_STATE").map(PathBuf::from);
    let (mut set_health, mut set_inference, mut set_services) = (false, false, false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--config requires a path".to_string())?;
                opts.config_path = PathBuf::from(v);
            }
            "--catalog" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--catalog requires compact|full".to_string())?;
                opts.catalog_mode = match v.as_str() {
                    "compact" => CatalogMode::Compact,
                    "full" => CatalogMode::Full,
                    _ => return Err("--catalog must be compact or full".into()),
                };
            }
            "--warm" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--warm requires a node list".to_string())?;
                opts.warm = v
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "--router-js" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--router-js requires a path".to_string())?;
                opts.router_js = PathBuf::from(v);
            }
            "--health-cache" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--health-cache requires a path".to_string())?;
                opts.peer_health = Some(PathBuf::from(v));
                set_health = true;
            }
            "--no-health-cache" => {
                opts.peer_health = None;
                set_health = true;
            }
            "--state-dir" => {
                i += 1;
                let v = args.get(i).ok_or_else(|| "--state-dir requires a path".to_string())?;
                state_dir = Some(PathBuf::from(v));
            }
            "--inference-config" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--inference-config requires a path".to_string())?;
                opts.inference_config = PathBuf::from(v);
                set_inference = true;
            }
            "--services-config" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| "--services-config requires a path".to_string())?;
                opts.services_config = PathBuf::from(v);
                set_services = true;
            }
            other => return Err(format!("unknown argument: {}", other)),
        }
        i += 1;
    }
    if let Some(dir) = state_dir {
        opts.catalog_cache = dir.join("catalog.json");
        if !set_health {
            opts.peer_health = Some(dir.join("peer-health.json"));
        }
        if !set_inference {
            opts.inference_config = dir.join("inference.json");
        }
        if !set_services {
            opts.services_config = dir.join("services.json");
        }
        let _ = std::fs::create_dir_all(&dir);
    }
    Ok(CliAction::Run(opts))
}

pub enum CliAction {
    Run(ServerOptions),
    Selftest,
    Help,
    /// Print protocol notes and exit.
    Protocol,
}

/// `--protocol`: what the stdio server speaks.
pub fn protocol_notes() -> String {
    format!(
        "n4-mcp-core {} protocol notes\n\
- transport: stdio, newline-delimited JSON-RPC 2.0; concurrent requests, out-of-order replies, ids echoed exactly\n\
- protocolVersion: echoes the client's if known ({}), else 2025-11-25\n\
- methods: initialize, notifications/initialized, ping, tools/list, tools/call, notifications/cancelled (pending entry dropped; gateways have no cancel)\n\
- server/discover: answered with JSON-RPC error -32601 method_not_found (unchanged, same as fabric-router)\n\
- any other request method: -32601; unknown notifications are ignored\n\
- results: compact (default) = one text block with compact JSON, no structuredContent; detail:\"full\" = gateway bytes passed through (core tools add structuredContent)",
        crate::VERSION,
        KNOWN_PROTOCOLS.join(", ")
    )
}

/// Return the default peer spawn specification for tests/callers.
pub fn peer_spec_for(cfg: &Config, node: &str) -> Option<PeerSpec> {
    cfg.peers.get(node).cloned()
}

/// Path helper used by tests: load config from a temporary JSON file.
pub fn load_config_from(path: &Path) -> Result<Config, String> {
    Config::load(path)
}
