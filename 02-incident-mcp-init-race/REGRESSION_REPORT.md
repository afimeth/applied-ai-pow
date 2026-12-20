# REGRESSION_REPORT — 2026-12-19 21:35 UTC (after R1–R6)

| Check | Before | After |
|---|---|---|
| n4-syscheck check (workstation) | 13/13 | 13/13 (409 ms) |
| n4ware nodes | 9/9 alive | 9/9 alive (mac-node 64 ms, gpu-node 1 ms) |
| failed user units mini-node/gpu-node/server-node/console-node | 0 (gpu-node: 1 unit stuck activating) | 0, none stuck |
| Prometheus targets (server-node) | up=18 | up=18, 0 active alerts |
| new4-fabric-tunnel (mini-node) | active, v0.0.20, shim off | active, readyz 200, shim on, 1 core child |
| tunnel guard rejections, harness conc 1/2/5 (seed 7) | 0/20, 4/40, 15/100 | 0/20, 0/40, 0/100 (YAML: 0/60 vs control 11/60) |
| harness latency conc 5 | p50 330 / p95 863 ms | p50 302–330 / p95 685–862 ms (serialization unchanged) |
| production rejections in the retained journal | 2 of 427 handshakes (both in the 20:41 batch) | to measure: no ChatGPT traffic since the restart |
| tv-box disk_pct | 100 (erofs /) | 53 (/data) |
| gpu-node n4-power-android-phone | activating/start-pre 6h31m | inactive, Result=exec-condition |
| n4store remounts on a single-probe blip | yes (8 on workstation's current boot) | no (sandbox-proven; live runs succeed) |

## Not executed / limits
- No live production 5-call ChatGPT batch after R6 (I can't drive the ChatGPT connector). Next step: from ChatGPT/assistant, send the original batch ×3, then on workstation run
  `ssh mini-node 'journalctl --user -u new4-fabric-tunnel --since "<time>" -o cat' | jq -R -c 'fromjson? | select(type=="object")' > /tmp/t.jsonl && python3 ~/Projects/n4-audit-20261219/harness/sess2.py /tmp/t.jsonl`
  Expect no `NO-CALL group` lines.
- laptop-node: offline, not audited beyond registry/presence. mac-node: only presence/registry checked (no gateway on macOS).
- R2 USB-plug path is not live-tested (the Android phone is on battery, not plugged in). The first real plug should start the worker; check `journalctl --user -u n4-android-phone-plug -u n4-power-android-phone` on gpu-node.
- Functional checks of modeld routes, sentinel routines, membus paths and RAG: liveness only (critic G7).
- Upstream report to OpenAI tunnel-client: drafted in INCIDENT_MCP.md, not sent.
