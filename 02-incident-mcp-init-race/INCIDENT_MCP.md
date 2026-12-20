# INCIDENT_MCP — 409 / -32002 "MCP server is not initialized" on the ChatGPT New4 Fabric connector

Host of analysis: workstation (boot 97174cda…), 2026-12-19 21:11–21:35 UTC. Incident: 2026-12-19 20:41:54–20:42:00 UTC.

## Verdict

**ROOT CAUSE DETERMINED (layer: OpenAI `tunnel-client` v0.0.20, third-party; trigger: concurrent ChatGPT calls). n4-mcp-core is not at fault.**

`tunnel-client` keeps **one** stdio lifecycle state per shared child (channel `main`), not one per caller session.
Every forwarded `initialize`, from any logical session, sets that state to "awaiting initialized". The next
`notifications/initialized`, from any session, sets it back to "ready". A legacy `tools/call` that arrives while the
latest lifecycle event is an `initialize` is rejected locally with HTTP 409, JSON-RPC -32002,
`error_type=mcp_initialization_required`, `origin=tunnel-client`, and it is **never written to the child**.
The ChatGPT connector runs a full `initialize → notifications/initialized → tools/call` handshake for **every** call,
so a parallel batch of ≥2 calls can put one session's call inside another session's init→initialized gap (~0.45 s, one
ChatGPT round trip).

Safety: rejected calls never reached the core or the gateways, so retrying them cannot duplicate a mutation.

## Evidence

| # | Evidence | State |
|---|---|---|
| E1 | The error string, the `-32002` code and `mcp_initialization_required` are in the `tunnel-client` v0.0.20 binary (sha256 447e237f…a09e), in the section "Automatic stdio initialization guard" of its embedded docs. No match in `~/Projects/n4-mcp-eff/core/src`. | VERIFIED |
| E2 | Only one tunnel-client instance runs for tunnel_EXAMPLE… (mini-node pid 3767958, `new4-fabric-tunnel`). workstation and console-node have the unit `static inactive`; none on gpu-node or server-node. laptop-node has been offline since 12-18 23:38Z, so it could not have run one. This rules out the documented multi-instance cause. | VERIFIED (mac not checked) |
| E3 | Mini-node journal (retained 12-17 12:18 → now, 427 handshake groups). In the incident batch, sessions `w5yu` (ready 20:41:55.601) and `or7s` (ready 20:41:56.310) completed initialize + initialized but **no `tools/call` was forwarded**. The other 3 calls (`6q9z`, `2mjs`, `8c2z`) were forwarded after 59.7 s. During 56.323–56.807, `initialize` from 6q9z, 8c2z and 2mjs was the latest lifecycle event. | VERIFIED |
| E4 | Core stderr in the same window shows only `new4_monitor` (2200 ms), `new4_android_status`×2 (317/243 ms), i.e. the 3 fulfilled calls (telemetry + android-phone + tv-box). There is no core record of `new4_service` or `new4_monitor targets`, so the rejected calls never reached the core. | VERIFIED |
| E5 | Session-independent rule test over the whole retained journal: 418/422 forwarded calls had `notifications/initialized` as the latest global lifecycle event. The 4 exceptions are classifier artifacts: 3 calls right after the child started, and `kejy`, which uses initialize id −1. The only 2 handshakes with a missing call in the incident window are w5yu and or7s. Others: `1a1d` 12-18 14:33:14 = the same instant as "stdio MCP command failed; restarting child", a separate documented cause; `227d` 12-18 09:44, contended. | VERIFIED |
| E6 | Isolated harness (`tunnel-client dev proxy`, local in-memory control plane, stateful stub child; no OpenAI, no fleet). Sequential: `init → notif → call` = 200; `init(foreign) → call` = **409 with the byte-identical message**; call after the next notif = 200. | VERIFIED (reproduced) |
| E7 | Randomized ChatGPT-like timing, seed 7, shim OFF: conc 1 → 0/20 rejected; conc 2 → **4/40**; conc 5 → **15/100**. | VERIFIED (reproduced) |
| E8 | Same seed with `MCP_STDIO_SEND_INITIALIZED_NOTIFICATION=true`: conc 1/2/5 → **0/20, 0/40, 0/100**. The stub received exactly 160 initialize, 160 initialized and 160 tools/call: no duplicate notification, no duplicate execution. Latency unchanged (p50 302 ms, p95 862 ms at conc 5). | VERIFIED |
| E9 | Same-id concurrency: three sessions each sent `tools/call` id 1 to the one child. Core completion times (59.517 → 59.838 → 00.082, each starting when the previous ended) show tunnel-client serialized them. No id collision or misrouting was seen. The cost is head-of-line latency: the 2.2 s telemetry call delayed the two Android reads. Also reproduced in the harness (p95 rises with concurrency). | OBSERVED |
| E10 | n4-mcp-core answers `initialize` inline and statelessly (server.rs:1517, `is_inline_method`) and accepts `notifications/initialized` (server.rs:1724). That satisfies the shim's requirement ("stdio servers that implement the MCP lifecycle notification"). | VERIFIED (code read) |

Handoff claims re-checked: "initial batch 5 calls, 2 rejected": confirmed by E3/E4. "Sequential retry OK; 2-call
concurrent retest OK": consistent, since conc 2 fails only ~10 % per call in the harness. "Root cause UNKNOWN / race not proven":
now superseded. The race is in tunnel-client's guard, not in any owner code.

## Remediation

**APPLIED 2026-12-19 21:33 UTC as R6 (owner: "full permission").** Clean restart, readyz 200. The YAML form was also proven in the harness (0/60 vs control 11/60). See REMEDIATION_LOG.md. The staged plan as written before approval follows:

- mini-node `~/.local/share/new4/fabric/config/tunnel-client.yaml.staged-shim` (0600) adds under `mcp:`:
  `stdio_send_initialized_notification: true`. tunnel-client then writes `notifications/initialized` itself
  right after the core's `initialize` response, before it admits the next command, and drops the caller's duplicate.
  The vulnerable gap shrinks from one ChatGPT round trip (~450 ms) to the core's inline initialize (≪1 ms).
- Validation: `tunnel-client doctor` on the staged file PASSes profile_load/mcp_target/mcp_command. The only FAIL is
  port 18080 being in use by the live daemon, and the live config fails identically. A typo'd key is rejected by the strict
  parser, so a silent no-op is impossible.
- Apply: `cd ~/.local/share/new4/fabric/config && cp -p tunnel-client.yaml tunnel-client.yaml.bak-20261219-preshim && mv tunnel-client.yaml.staged-shim tunnel-client.yaml && systemctl --user restart new4-fabric-tunnel`
- Verify: `journalctl --user -u new4-fabric-tunnel` shows a fresh start with no WARN. Then run a ChatGPT 5-call parallel read batch
  (the original: service list failed, monitor targets, monitor telemetry, android android-phone, android tv-box) ×3. Expect 15/15 fulfilled and
  `python3 harness/sess3.py` over the new journal to show no handshake group without its call.
- Rollback: `mv tunnel-client.yaml.bak-20261219-preshim tunnel-client.yaml && systemctl --user restart new4-fabric-tunnel`.
- Not done: a live production repro. The handoff forbids stress or reconnects on the owner session, and the harness reproduces it exactly.

**Applied (R1):** both tunnel-client YAMLs and their backups on workstation and mini-node held the tunnel API key inline at mode 0644. Now 0600, hashes
unchanged, tunnel active, health 200 (receipts/R1-chmod-tunnel-yaml.txt). Rollback: `chmod 644`.

**Upstream escalation (OpenAI tunnel-client), draft:** "In v0.0.20+c2144b09, the shared-stdio initialization guard is one
per-child state machine. A second logical session's `initialize` regresses an already-initialized child to
not-initialized, so concurrent ChatGPT connector calls (each re-handshakes) get 409/-32002 for 10–15 % of calls at
2–5-way concurrency (repro: `tunnel-client dev proxy` + stateful stub, harness attached). Expected: an already
initialized child stays admitted (or the guard is per caller session), or the connector uses the self-contained
2026-07-28 request form that bypasses the guard. Also: same-id concurrent calls are serialized (head-of-line
blocking)." Attach harness/ and the redacted window. Not sent: that is the owner's call.

**Optional, owner-owned, not needed after the shim:** none in n4-mcp-core.

## Files
- harness/stub_mcp.py, harness/harness.py (CPython + RustPython OK), harness/sess2.py, harness/sess3.py
- receipts/incident-window-tunnel-journal.redacted.jsonl (instance/tunnel ids removed), receipts/log-analysis-*.txt, receipts/S1-stage-shim.txt
