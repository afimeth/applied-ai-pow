# n4-mcp-core PoC — spec (2026-12-18)

Goal: a single Rust stdio MCP server that can stand in for `fabric-router.mjs` for all three hosts
(Claude Code stdio, OpenCode local, ChatGPT via tunnel-client `mcp.commands[].command` on mini-node),
cutting model-facing tokens and tool calls without changing authority, auth or gateways.
Isolated: lives in ~/Projects/n4-mcp-eff/core, never installed/deployed by the PoC.

## Measured baseline facts it targets (results/baseline.md, inventory)
- shell_exec(uptime) result 1196 B, of which 771 B receipt, 69 B stdout. Receipt = 50-65 % of small results.
- fabric_status: pretty text + identical structuredContent (~1120 B dup); 870-5005 ms because offline
  laptop-node is re-spawned (ssh ConnectTimeout 6 s, ping timeout 5 s) on every status/initialize/call.
- all-node health = 6 sequential tool calls, ~6.2 s (6.04 s is laptop-node). On ChatGPT each call costs
  ~1.7 s fixed control-plane handshake, so calls/task is the dominant latency lever there.
- offline node returns JSON-RPC error -32001 peer_exit_255 after 6.03 s, not an isError result.
- initialize pings all peers (10 s timeout) → ChatGPT re-initializes per call → laptop-node ssh respawn per call.
- catalog 36 tools / 25.3 KB (~6.3k tok est.); 37 % repetition (node enum x13, URI_HINT x7, annotations).
  Claude Code defers MCP schemas (tool search), so per-tool load cost matters more than upfront there.
- unknown receipt: gateway answers error receipt_missing (logged as phase:error → office sign FAILED).
- screen_capture: lossless PNG only (~4.7 MB b64 gpu-node); new4_capture already has detail=preview.

## Architecture
host (stdio JSON-RPC, newline-delimited) → n4-mcp-core (Rust, std threads, serde/serde_json only)
→ one long-lived child per peer, spawned exactly like the router: argv from the SAME router.json
`peers` (local `node realmdoor.mjs --stdio`, remote `ssh -T -F ~/.ssh/new4-fabric.conf new4-fabric-<node>`
whose forced command is `new4-gate --stdio`). Gateways stay the execution + authorization authority;
leases, operation ids, receipts live there. The core is stateless apart from caches marked with age.

Non-native tools (new4_android_*, new4_rag_*) are delegated unchanged to a child `node fabric-router.mjs`
(lazy-started only when such a tool is called) so the PoC keeps full capability without porting them.

## Behaviour
1. Protocol: MCP 2025-11-25 over stdio (initialize, notifications/initialized, ping, tools/list,
   tools/call, notifications/cancelled accepted). server/discover → -32601 (same as today). Echo the
   client's protocolVersion if it is one we know, else 2025-11-25. Concurrent request handling;
   responses may be out of order; ids echoed exactly (string or number).
2. initialize does NOT fan out. Peers start lazily on first use. Optional `--warm node,node`.
3. Peer health / negative cache (circuit breaker): after a peer start/initialize fails or the child
   exits, mark it `down` with `since`, `error`, and back off (5 s, doubling to 60 s). While down and
   inside backoff, calls fail fast (<5 ms) with an isError result (not JSON-RPC error):
   `{"error":{"class":"unreachable","node":..,"since":..,"retry_after_ms":..,"detail":..}}`.
   Error classes: unreachable, timeout (outcome unknown — read receipt, do not retry blindly),
   invalid_arguments, not_found, gateway_error, unroutable. Timeouts on mutating calls must say
   `outcome:"unknown"` and name the operation_id.
4. Output modes, per call via optional arg `detail: "compact"|"full"` (default compact, stripped
   before forwarding unless the native tool itself declares `detail`, e.g. new4_capture):
   - compact: parse the gateway's text JSON `{ok,data,receipt}`; return structuredContent =
     `{ok, data, receipt_ref}` where receipt_ref = `{node, seq, op: operation_id?, h: first 12 hex of hash}`;
     text content = compact JSON of the same object (one copy, no pretty print). Fields in data that are
     duplicated in the receipt are kept in data. Large stdout/stderr: keep head+tail within `max_bytes`
     (default 16 KiB, arg `max_bytes` 512..1 MiB) and add `truncated:{stdout:{total,kept}}`; the full
     output stays on the node and is readable via new4_operation_receipt (say so in truncation note).
   - full: pass the gateway result through byte-for-byte.
   - Image content blocks pass through untouched (native image channel). Never base64 in text.
   - Unparseable gateway text → pass through unchanged (never lose evidence).
5. Router-level tools (implemented in core):
   - `new4_fabric_status`: same fields as today minus duplication; nodes probed in parallel with a
     short timeout (default 1500 ms); down peers inside backoff are reported from cache as
     `{state:"down", since, age_ms}` without spawning ssh. States: up / down / degraded / unknown.
     Never report stale state as live: every node entry has `observed_at` or `age_ms`.
   - NEW `new4_fleet`: read-only batch. args `{nodes?: [..] (default all), checks?: ["status"] }`
     → calls new4_node_status on each node concurrently (bounded fan-out = 4), per-node
     `{node, state, ms, data?, error?, receipt_ref?}`, plus summary counts. One call replaces 6.
     Only read-only tools allowed (status, file_metadata with uri list). No shell in batch.
   - `new4_receipt` alias not added; new4_operation_receipt passes through but receipt_missing is
     mapped to `isError:false, structuredContent {found:false, operation_id, node}` (known-absent ≠ failure).
6. Catalog (`tools/list`): built from the live native catalog of a Linux peer (same rule as router:
   default node first) cached at ~/Projects/n4-mcp-eff/state/catalog.json (NOT the router's cache file).
   `--catalog full` = router-equivalent schemas. `--catalog compact` (default) =
   - node_id enum kept (validation semantics) but descriptions shortened; URI grammar stated once in
     server `instructions` (initialize result) and each uri property gets a short ref "see server
     instructions: uri".
   - drop new4_xdotool (cannot work on Wayland workstation; ydotool identical schema) only in compact mode,
     list dropped tools in instructions so nothing is hidden.
   - annotations kept (they drive Claude Code parallelism/confirmation).
   - add `detail`/`max_bytes` props to tools whose results are compacted.
   Every compact description must preserve: read-only vs mutating, operation_id requirement,
   lease requirement, fresh-capture requirement.
7. Routing rules = exactly fabric-router.mjs `route()` (node_id/uri agreement, mini-node rules,
   OPTIONAL_NODE_TOOLS, fail closed). Port its unit cases into Rust tests.
8. Timeouts: per-call 65 s like router; capture 65 s; status probe 1.5 s. notifications/cancelled:
   drop the pending entry, return nothing (gateway has no cancel; document).
9. Resource bounds: max 64 in-flight requests (else isError busy), fan-out 4, line max 16 MiB,
   no per-call process spawn for healthy peers.
10. Logs to stderr as JSON lines `{event,at,...}`; never log arguments' content of file_write/shell
    command bodies beyond 80 chars; never log tokens.

## CLI
`n4-mcp-core [--config router.json] [--catalog compact|full] [--warm a,b] [--router-js path] [--state-dir dir] [--inference-config path] [--services-config path]`
`n4-mcp-core selftest` runs routing + compaction unit tests offline.

## Acceptance (Phase 3)
Same harness (bench/harness.mjs) with --target core vs router; workloads W1-W9 + W4' (new4_fleet one call).
Report result bytes/tokens (bytes/4 est + o200k from .venv), calls/task, p50/p95/p99, RSS/threads,
fault cases: offline node, unknown receipt, malformed gateway text (unit test), timeout (unit test with
fake peer), partial batch. Targets: ≥30 % fewer result tokens on routine workflows, ≥25 % fewer calls on
the health batch, no capability/security regression (routing tests identical).

## 0.2.0 changes (owner decisions 2026-12-18)
- Single carrier: compact results (native tools, new4_fleet, new4_fabric_status, mapped receipt_missing) are ONE
  text block with compact JSON, no structuredContent. `detail:"full"` passes gateway bytes through unchanged;
  core tools with `detail:"full"` add structuredContent (same JSON as the text). Image blocks unchanged.
- new4_fleet `checks` accepts `"inference"` (default still `["status"]`): read-only probes of endpoints in
  state/inference.json (`--inference-config`), std TCP + minimal HTTP/1.1 GET, 800 ms per endpoint, fan-out <= 8,
  `{name,node,url,state up|down|tcp_only,ms,http_status,model?(<=5 ids),model_count?}` plus summary; any HTTP
  status = up (401 = alive, auth-gated). Down endpoints are remembered in-process for 10 s (`down_cache_ms`) and
  reported with `from_cache:true, age_ms`. `nodes` (explicit) filters the board; `["inference"]` alone skips node calls.
- Peer-health cache: state/peer-health.json (`--health-cache path`, `--no-health-cache`; off in tests) written
  atomically (tmp + rename, read-merge-write, one writer lock per process) on every up/down change. On start,
  peers recorded down within 6 h start as `down` with `from_cache:true, age_ms, observed_at` and are re-probed in
  the background; calls meanwhile fail fast (`sent:false`). After the probe, state is live (up, or live down
  with the normal breaker). A down peer keeps its first `since` across retries.
- `n4-mcp-core --protocol` prints protocol notes; server/discover still answers -32601.

## 0.3.0: read-only n4 service tools (docs/services/DESIGN.md + its Critic)
Seven core-owned tools, all `readOnlyHint:true` (`openWorldHint:false`), same text in compact and full catalogs,
no injected `detail`/`max_bytes` properties. Node ids are stated once in the server instructions
(workstation|mini-node|gpu-node|server-node|console-node|laptop-node); core validates every argument and rejects unknown keys.

| tool | actions (backend) |
|---|---|
| new4_service | list, status, logs (G per node: systemctl/journalctl, `LC_ALL=C`, logs filtered in core by a fixed string after fetching n*5 ≤ 1000 lines); station (H station /health only), tv_actions (H intent /actions), media (G loopback :18746/state on workstation/gpu-node/server-node/console-node), smart-tv (G workstation `n4tv status`) |
| new4_model | list (H :8795/status per modeld node, grouped by state), hib (G workstation `n4-hib status`), routes (G workstation `rustctl routes [task]`) |
| new4_pool | board, leases, speedcards, place, ledger, job (H econd), agents (G workstation `n4agent inv`), pool (G workstation `n4-pool status`) |
| new4_monitor | query, range (H Prometheus, `&timeout=5s`, step ≥ max(15, window/300)), alerts (H Alertmanager alerts + active silences), targets, syscheck (G workstation, `check` = enum of the 13 checks or all, filtered in core; no argument reaches the shell), telemetry, resources (H mesh), runtime (H rustctl), bootcheck, netconsole (bounded tail, core filter), membus (G workstation/gpu-node `/proc/swaps` + sources), xindex, ios_pool |
| new4_notify | alerts, sentinel (G server-node ntfy poll, fixed topics), sentinel_state (G gpu-node state.md + journal tail); untrusted |
| new4_store | status, ls, where (G n4store on workstation/mini-node/gpu-node/server-node), cold (G workstation `n4cold ls`, path `^[A-Za-z0-9._/-]{1,200}$` without `..`, leading `/` or `-`; ssh du on console-node, not the sshfs automount), frozen (n4-freeze.log tail only) |
| new4_memory | rag_status (H, per-db lists dropped), neighbors, history (H read-only POST), archive_list, archive_item (H; id `^[0-9a-f]{10}$`, surface info/summary/transcript/frames/ocr), digests, fetched (G workstation list or read; id `^[A-Za-z0-9_-][A-Za-z0-9._-]{0,119}$`, no `..`, no `/`) |

- H = native HTTP from the core (std TCP, GET or JSON POST, 1 MiB body cap, one deadline per call; 10 s
  in-process down-cache keyed host:port, reported as `from_cache:true, age_ms`). Endpoints come from
  `state/services.json` (`--services-config`, or `<state-dir>/services.json`): per-node hosts (tailnet IPs),
  default timeout 1.5 s, console-node 4 s, per-endpoint overrides (econd 3 s, prometheus 6 s, rag 3 s),
  `host_overrides` per hostname. A missing file means the same built-in defaults; a bad file falls back to defaults
  and is reported in `new4_fabric_status.services_config`. The file cannot add command templates.
- G = one gateway `new4_shell_exec` with a FIXED template compiled into the binary (`core/src/services/templates.rs`);
  typed arguments are validated, then single-quoted. Each read gets an auto operation_id
  `ro-<tool>-<action>-<unix_ms>-<rand6>`. **The gateway registers shell_exec as a write, so it keeps a receipt and
  the unredacted stdout of every G read on that node**; core redaction covers only what it returns.
- Result: ONE text block, `{ok:true,data,src,ms[,receipt_ref]}` or `{ok:false,error:{class,detail,...}}` with
  isError. Classes: invalid_arguments, timeout, unreachable, not_found, http_error, bad_response, too_large,
  command_failed, not_installed, not_configured, gateway_error. Text capped at 16 KiB (head+tail of data),
  `detail:"full"` returns the raw body (redacted, 64 KiB cap). Redaction runs on every string (Bearer,
  Authorization, token/secret/password/passwd/cookie/key/x-n4 values, sk- keys, secret-named JSON keys).
- Dropped per the Critic: station /rundown (can rebuild), intent /status (adb connect), n4wall /api/state
  (starts fleet screenshots), `n4-pool routes` (rewrites transport links), n4route (cloud call, slow), `ls ~/cold`
  (automount).

### 0.3.0 owner-approved writes (DESIGN.md "Owner decisions (2026-12-18)")
Annotations stay honest: the six pure read tools keep `readOnlyHint:true`; `new4_model` (reads + compute) and
`new4_act` are `readOnlyHint:false`; `new4_model` is `destructiveHint:false`, `new4_act` `destructiveHint:true`
(unit.restart kills the unit's in-progress work, alert.expire deletes a silence) (act `openWorldHint:true`: it reaches the owner's phone)
and their descriptions say which actions need an operation_id. Caller operation_id: `^[A-Za-z0-9][A-Za-z0-9._:-]{7,99}$`,
not `ro-…` (reserved for core reads); missing = `operation_id_required`; reuse within one core process =
`duplicate_operation_id`; direct-HTTP compute also claims the id as an O_EXCL file in `<state-dir>/act-ops/` (kept
7 days), so another core process or a restarted core refuses it too (gateway writes are deduped by the gateway's
receipt store). Nothing is sent before validation and preconditions pass (`precondition_failed`,
`rate_limited`, `denied` all carry `sent:false` or are argument errors).
- **new4_model chat | embed | rerank** on any live model of any modeld node (owner: all open, workstation brain eviction
  accepted). `node` + `model` required; the id must be in that node's live `/v1/models` (cached 60 s; n4-modeld
  silently falls back to its default model for unknown ids and for ids whose kind is not llama|remote, e.g. whisper;
  `auto` (kind route) is routed only on chat; so only kind llama|remote ids, plus `auto` for chat, pass; others get
  `unknown_model`). chat:
  `messages[{role system|user|assistant, content}]` (≤ 32) and/or `prompt`, `max_tokens` 1..2048 (default 512),
  `stream:false`; embed: `input[]`; rerank: `query` + `input[]` documents; ≤ 64 items, ≤ 24000 text chars per call.
  Direct HTTP POST to `<node>:8795` with a per-node deadline (`infer.timeout_ms` 60 s, console-node 120 s, config
  `infer.node_timeout_ms`). Only when the request provably never left (connect/resolve failure or down-cache,
  `sent:false`) it goes once via the node's gateway: ro- `curl /v1/models` check, then the POST as a fixed template
  (`printf %s '<b64>' | base64 -d | curl -fsS -m≤55 … http://127.0.0.1:8795/v1/…`) with the caller's operation_id
  (rendered command ≤ 15500 chars, else `too_large`). A direct timeout is `outcome:"unknown"` and is never replayed.
  Results: chat `{model,text≤12000,finish,usage,reasoning_chars?}`, embed `{n,dims,norms}` (vectors with
  `detail:"full"` when the raw body fits the 64 KiB full cap; otherwise `too_large` with `max_inputs`, never
  truncated vectors), rerank `{results:[{index,score}]}` sorted; every result has
  `provenance:"node=… model=… action=… via=http|gateway ms=… tokens=p+c op=…"` and core logs `event:infer` (no text).
- **new4_act** `{what, node?, operation_id, args{}}`; `what=help` is a read (no operation_id) returning every action
  with its arg shape (Critic C7). All writes are ONE fixed template through the target node's gateway
  `new4_shell_exec` with the caller's operation_id (receipt on that node; timeout → `outcome:"unknown"`, read
  `new4_operation_receipt`). Unknown keys in `args` are refused per action.
  - `unit.restart` node + `{unit}`: any `^(n4|new4)…` **user** unit that systemd has loaded on that node (template
    checks `LoadState=loaded`, else `not_found`), then `systemctl --user restart` and reports Active/Sub/NRestarts.
    Never: template instances (`foo@bar`: `n4-hold@.service` has `Requires=%i.service`, so the instance could start
    any unit, e.g. `systemd-exit.service`), `new4-realmdoor*`, `*tunnel*`, `*cloudflared*`, `*watchdog*` (authority
    path: fabric, gemini and vnc tunnels), `n4-glide*` (owner input sharing), `n4ware*`, `n4-membus*`, `n4-power*`,
    `n4-netconsole*` (DESIGN §2 hard deny list; owner decision 2 "every n4/new4 unit" may override these four, to be
    confirmed), system units (no scope argument). The template also refuses on the node (exit 4
    `unsafe_dependency:<unit>` -> class `denied`) when a Requires/Requisite/BindsTo/Upholds dependency is not
    n4*/new4*/target/socket/slice/mount, is a shutdown/exit unit or denied, or when a ConsistsOf/BoundBy unit (restarted
    or stopped along) is not n4*/new4* or is denied. Guarded, idle check first:
    `n4-modeld` (all models `inflight==0` from `<node>:8795/status`; only a fresh connection refused = not listening = allowed;
    connect_failed/no route, resolve_failed, timeouts and down-cache answers refuse), `n4-sentinel` (ro- template on the node: no `wake=` line in runs.log within 120 s
    AND no engine `timeout` child in the unit's cgroup, i.e. no run in progress), `n4-econd` (`<node>:8797/board.json`
    `jobs.queued + jobs.leased + len(queued) == 0`).
  - `notify.publish` `{message, title?, priority?}` → ntfy `n4-alerts` via server-node; message prefixed
    `[agent:<client>@<host>] ` (client = MCP clientInfo.name, sanitized), total ≤ 1000 chars, body only as base64;
    title printable ASCII ≤ 80 (default the sender label), priority 1..5 (3).
  - `sentinel.message` `{message}` → ntfy `n4-sentinel-in`, prefixed `[agent:<client>@<host> op:<id>] `.
  - Rate limit **1 per minute per topic** enforced in core: last send per topic in memory and in
    `<state-dir>/act-rate.json` (dir of services.json; tmp + rename under an O_EXCL lock file shared by every core
    process on the host, stale after 10 s), so restarts and parallel CLIs keep it. Reserved before sending, released
    only when the gateway provably never ran the command. Fleet-wide: the publish template itself takes a flock on
    server-node and keeps the last send per topic in `~/.local/state/new4/act-rate-<topic>`; within 60 s it exits 75
    (`rate_limited`, `retry_after_ms`, nothing published), so cores on different hosts share one 1/min budget.
  - `alert.silence` `{matchers[{name,value}] 1..5 incl. alertname, minutes 1..1440 (60), comment ≤ 200}` → POST
    Alertmanager silences on server-node loopback (exact matchers, `createdBy` = sender, comment prefixed `[op:<id>]`).
  - `alert.expire` `{id uuid}`: core reads the silence first; only `createdBy` starting `agent:` and not expired.
  - `model.unload` node + `{model}`: only a `running` model with `inflight==0` per `/status`; body `{"model":id}`,
    never `all`, never `force`.
- **n4ware free reads** (owner decision 3): on `new4_ware_call`, actions `shot`, `thumb`, `tree`, `windows` without an
  operation_id get a core-generated `ro-ware-<action>-<ms>-<rand6>` before routing (only an explicit screen kind:
  display, phone, phone.ios, phone.android, android, dom; n4ware matches an empty kind or `*` against every kind and
  a name against attribute substrings, so `:video0@workstation`, `*:video0` or a name-only selector stay gated like
  `camera`: a room photo, not a screen). The gateway/n4ware still keep their receipt. **By owner choice, desktop, phone and tablet
  screens and the notification text on them are readable by every host that has the core, ChatGPT included.**
  Input/tap/launch/type and every other action keep the caller's operation_id + lease rules.
- Not implemented (Critic or owner-open): `pool.submit` (inline payload/64 KiB, owner did not decide), `cold.push/
  pull` (no source root), `store.put/get`, `media.action` (no lease, workstation volume), `tv.intent` (no tv-box lease
  object), `approval.request`, `archive.save`, `fetch.url` (owner open; >60 s), `n4-hib wake/sleep`, modeld
  `/prefetch`, `pool.reroute`.
