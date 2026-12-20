# n4-mcp-eff baseline — New4 fabric router baseline

- Run id: `mxsqx9x7fa228b`; started 2026-12-18T08:48:22.652Z; finished 2026-12-18T08:50:16.289Z
- Host: workstation; harness node v26.15.0; target: `/usr/bin/node /home/user/.local/share/new4/fabric/src/fabric-router.mjs`
- Server: new4-fabric-router 0.4.5-fabric+rag (protocol 2025-11-25); warm-up wait 10000 ms after initialize
- Peers in router.json: workstation, mini-node, console-node, server-node, gpu-node, laptop-node
- Execution: strictly sequential, one request in flight. p95/p99 are nearest-rank; with N≤10 they equal the max (or 2nd max) and are indicative only.
- Token figures are ESTIMATES (bytes/4), not tokenizer counts.

## Versions

- ~/.local/share/new4 git HEAD `06de75270ee48ab284aa21bef0ade6efde0ca3f4`, working tree DIRTY in: `fabric/bin/fabric-check.sh`, `fabric/src/fabric-router.mjs`, `fabric/tests/route.test.mjs`, `gateway/config/node.json`, `gateway/src/native-commander.mjs`, `gateway/src/realmdoor.mjs`, `gateway/work/chatgpt-plugin/new4-fabric/skills/new4-10x/SKILL.md`, `gateway/work/chatgpt-plugin/new4-fabric/skills/new4-executor/SKILL.md`, `gateway/work/chatgpt-plugin/new4-fabric/skills/new4-ingress/SKILL.md`, `gemini-bridge/worker/src/index.js`, `modeld/n4modeld.py`, `resource-mesh/collector-sources.py`

| file | sha256 |
|---|---|
| ~/.local/share/new4/fabric/src/fabric-router.mjs | `cc427ffb046cdd4773bf052a0a8311188f269036d42dd34e63a899d18946e19d` |
| ~/.local/share/new4/fabric/src/android-adapter.mjs | `cd0f0b6b87ab07de5a46897928a0cf73e362d70c0703a28d303f2aac3dc32de8` |
| ~/.local/share/new4/fabric/src/rag-proxy.mjs | `54589f4ef034bb0a424e96ffbcd2a9d62acbf0cabdb4aa32dd2c79e7c6c1a4ba` |
| ~/.local/share/new4/gateway/src/realmdoor.mjs | `7512ff8dc7f9b1c611f90870105593eda532b47690b01a87f1cd4aafe0609505` |
| ~/.local/share/new4/gateway/src/native-commander.mjs | `f409523de0598f7304798b5b4049f59976cf7945e0c5c1746ceceb443d1adb0b` |
| ~/.local/share/new4/gateway/src/signed-client.mjs | `bd1c90c74ff4eb16aa94d74955d0b9d2e83e8edce4963b788ac72bed93b1ce3d` |
| ~/.local/share/new4/fabric/config/router.json | `cf079de5a81ed66e9adf3035a90476a374c2bd80a16540e80ecf364aab9fa477` |

Gateway versions per node (new4_node probe):

| node | gateway version | via | wall ms | error |
|---|---|---|---|---|
| workstation | 0.3.2-native | direct | 3.7 |  |
| mini-node | 0.3.2-native | direct | 12.5 |  |
| console-node | 0.3.1-native | direct | 20.7 |  |
| server-node | 0.3.1-native | direct | 10.5 |  |
| gpu-node | 0.3.1-native | direct | 8.5 |  |

## Node states (first W1 new4_fabric_status)

| node | reachable | rtt ms | error | transport | process_starts |
|---|---|---|---|---|---|
| workstation | true | 3.5 |  | local | 1 |
| mini-node | true | 8.2 |  | ssh | 1 |
| console-node | true | 16.7 |  | ssh | 1 |
| server-node | true | 7.4 |  | ssh | 1 |
| gpu-node | true | 7.4 |  | ssh | 1 |
| laptop-node | false | – | peer_timeout | ssh | 2 |

Catalog: {"source":"live","tools":36,"mini_node_os":"linux"}

## tools/list

- 36 tools, 25360 bytes serialized (≈6340 tokens ESTIMATE), 1.2 ms warm
- Largest definitions: new4_rag_search 2706 B, new4_ware_call 1834 B, new4_ydotool 1433 B, new4_xdotool 1265 B, new4_rag_open 1107 B, new4_input_mouse 1028 B, new4_input_keyboard 1015 B, new4_input 931 B

## Per-workload latency and payload

| workload | description | n | ok | wall p50 | p95 | p99 | min | max | router p50 | result B (mean) | text B | structured B | text dup struct | image b64 B | receipt B in text | ≈tok/call (EST) | errors |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| W1 | new4_fabric_status | 10 | 10 | 876 | 5025 | 5025 | 855 | 5025 | – | 2257 | 1120 | 860 | 10/10 | 0 | 0 | 564 |  |
| W2 | new4_shell_exec workstation uptime | 10 | 10 | 23.3 | 34 | 34 | 22.2 | 34 | 23 | 1196 | 1046 | 0 | n/a | 0 | 771 | 299 |  |
| W3m | new4_shell_exec gpu-node uptime | 10 | 10 | 40.4 | 67.1 | 67.1 | 35.9 | 67.1 | 40 | 1188 | 1038 | 0 | n/a | 0 | 770 | 297 |  |
| W3b | new4_shell_exec mini-node uptime | 10 | 10 | 32.4 | 38.5 | 38.5 | 29.1 | 38.5 | 32 | 1188 | 1038 | 0 | n/a | 0 | 770 | 297 |  |
| W4 | new4_node_status x6 sequential (workstation,mini-node,console-node,server-node,gpu-node,laptop-node) | 30 | 25 | 10.3 | 6036 | 6040 | 2.2 | 6040 | 10 | 926 | 781 | 0 | n/a | 0 | 268 | 232 | rpc:peer_exit_255×5 |
| W5a | new4_file_metadata workstation (71 B file) | 10 | 10 | 1.6 | 3.4 | 3.4 | 1.4 | 3.4 | 1 | 834 | 713 | 0 | n/a | 0 | 411 | 209 |  |
| W5b | new4_file_read workstation (71 B file) | 10 | 10 | 2 | 4.2 | 4.2 | 1.3 | 4.2 | 2 | 988 | 857 | 0 | n/a | 0 | 502 | 247 |  |
| W5c | new4_file_read workstation (SKILL.md, few KB) | 10 | 10 | 1.7 | 2.4 | 2.4 | 1.5 | 2.4 | 2 | 4391 | 4211 | 0 | n/a | 0 | 502 | 1098 |  |
| W6a | new4_android_capture tv-box (passive adb screencatch) | 3 | 3 | 3332 | 4167 | 4167 | 2767 | 4167 | – | 1202620 | 139 | 0 | n/a | 1202360 | 0 | 300655 |  |
| W6b | new4_screen_capture gpu-node desktop (passive) | 3 | 3 | 407 | 2666 | 2666 | 399 | 2666 | 397 | 4715530 | 901 | 0 | n/a | 4714436 | 379 | 1178882 |  |
| W7 | new4_node_status laptop-node (offline probe) | 3 | 0 | 6035 | 6035 | 6035 | 6033 | 6035 | – | 41 | 0 | 0 | n/a | 0 | 0 | 10 | rpc:peer_exit_255×3 |
| W8 | new4_operation_receipt workstation unknown id | 10 | 0 | 17.8 | 22.9 | 22.9 | 17.2 | 22.9 | 18 | 142 | 78 | 0 | n/a | 0 | 0 | 36 | tool:receipt_missing×10 |

All latencies in ms. "router p50" = ms from the router's own stderr `call` event (only logged for routed tools/call; not for new4_fabric_status or new4_android_*).

## W4 all-device health batch

- 5 batches × 6 sequential tool calls (= 6 LLM tool calls per fleet health check)
- Batch wall p50 6243 ms, max 6258 ms; mean 5557 result bytes per batch (≈1389 tokens EST)

| node | p50 ms | max ms | result B | outcome |
|---|---|---|---|---|
| workstation | 2.8 | 8.6 | 1124 | connected=true |
| mini-node | 9.9 | 11.5 | 1126 | connected=true |
| console-node | 13.8 | 15.3 | 1121 | connected=true |
| server-node | 10.9 | 42.3 | 1072 | connected=true |
| gpu-node | 8.6 | 13.4 | 1073 | connected=true |
| laptop-node | 6036 | 6040 | 41 | rpc:peer_exit_255 |

## W7 offline node (laptop-node)

- #0: 6033 ms, class `rpc:peer_exit_255`, isError=null, rpc_error={"code":-32001,"message":"peer_exit_255"}
- #1: 6035 ms, class `rpc:peer_exit_255`, isError=null, rpc_error={"code":-32001,"message":"peer_exit_255"}
- #2: 6035 ms, class `rpc:peer_exit_255`, isError=null, rpc_error={"code":-32001,"message":"peer_exit_255"}

## W8 unknown operation receipt

- Shape: isError=true, text keys ["ok","error","message"], class `tool:receipt_missing`, 142 B; message "Operation receipt not found"

## W9 cold start (fresh router process each)

| # | initialize ms | tools/list ms (from spawn) | tools | tools/list B | first remote call done ms (from spawn) | that call alone ms | error | exit |
|---|---|---|---|---|---|---|---|---|
| 0 | 49 | 49.9 | 36 | 25360 | 370 | 320 |  | {"code":0,"signal":null} |
| 1 | 49.3 | 50.1 | 36 | 25360 | 450 | 400 |  | {"code":0,"signal":null} |
| 2 | 51.3 | 52.2 | 36 | 25360 | 362 | 309 |  | {"code":0,"signal":null} |

First remote call = new4_node_status node_id=gpu-node, sent immediately after tools/list.

## Processes (router tree + workstation gateway service)

**warm**: router tree total RSS 178 MiB, 22 threads

| pid | comm | RSS MiB | threads | cmd |
|---|---|---|---|---|
| 2696595 | node-MainThread | 61.8 | 7 | `/usr/bin/node ~/.local/share/new4/fabric/src/fabric-router.mjs` |
| 2696609 | node-MainThread | 73.3 | 11 | `/usr/bin/node ~/.local/share/new4/gateway/src/realmdoor.mjs --stdio` |
| 2696610 | ssh | 11 | 1 | `/usr/bin/ssh -T -F ~/.ssh/new4-fabric.conf new4-fabric-mini-node` |
| 2696611 | ssh | 10.6 | 1 | `/usr/bin/ssh -T -F ~/.ssh/new4-fabric.conf new4-fabric-console-node` |
| 2696612 | ssh | 10.6 | 1 | `/usr/bin/ssh -T -F ~/.ssh/new4-fabric.conf new4-fabric-server-node` |
| 2696613 | ssh | 10.7 | 1 | `/usr/bin/ssh -T -F ~/.ssh/new4-fabric.conf new4-fabric-gpu-node` |
| 1148 | node-MainThread (unit new4-realmdoor) | 60.8 | 11 | `/usr/bin/node ~/.local/share/new4/gateway/src/realmdoor.mjs --serve` |

**end**: router tree total RSS 211 MiB, 22 threads

| pid | comm | RSS MiB | threads | cmd |
|---|---|---|---|---|
| 2696595 | node-MainThread | 90.2 | 7 | `/usr/bin/node ~/.local/share/new4/fabric/src/fabric-router.mjs` |
| 2696609 | node-MainThread | 77.6 | 11 | `/usr/bin/node ~/.local/share/new4/gateway/src/realmdoor.mjs --stdio` |
| 2696610 | ssh | 11 | 1 | `/usr/bin/ssh -T -F ~/.ssh/new4-fabric.conf new4-fabric-mini-node` |
| 2696611 | ssh | 10.6 | 1 | `/usr/bin/ssh -T -F ~/.ssh/new4-fabric.conf new4-fabric-console-node` |
| 2696612 | ssh | 10.6 | 1 | `/usr/bin/ssh -T -F ~/.ssh/new4-fabric.conf new4-fabric-server-node` |
| 2696613 | ssh | 11.2 | 1 | `/usr/bin/ssh -T -F ~/.ssh/new4-fabric.conf new4-fabric-gpu-node` |
| 1148 | node-MainThread (unit new4-realmdoor) | 60.8 | 11 | `/usr/bin/node ~/.local/share/new4/gateway/src/realmdoor.mjs --serve` |

## Router stderr

- 103 call events; non-call events: router_start, peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255), peer_exit(laptop-node:255); notifications received: none

## Notes and findings (hand-written; tagged observed / inferred / unverified)

### Run history
- This summary is **run 2** (`results/baseline-raw.jsonl`). Run 1 (`results/baseline-run1-raw.jsonl`, run id `mxsqsvfl95a297`) finished but is not used for stats: gpu-node's SSH peer exited with code 255 at 08:46:25.145Z and gpu-node stayed unreachable (no ping on 192.0.2.12; tailscale said "offline, last seen 1m ago" at 08:46:46Z) for about 1–2 minutes. Run 1's W6b (gpu-node capture ×3) and W9 cold #0/#1 failed with `peer_initialize_failed`/`peer_exit_255`. **Observed:** the last call to gpu-node before the drop was a read-only `new4_node_status` at 08:46:04.52Z that succeeded in 5.8 ms. W6b's first request reached the router about 100 ms *after* the child had already exited, so no capture request reached gpu-node before it dropped. Between those two points only workstation-local calls and three tv-box captures ran (adb over workstation→tv-box). **Cause: unverified.** When gpu-node came back it was on a different tailscale path (`direct 192.0.2.11` where it had been `relay "fra"`). Run 2 began once gpu-node answered ping again and finished clean, with gpu-node still up afterwards.
- A smoke run (2 calls each of W1/W2/W5a/W8) went to the scratchpad and is not part of results.

### Findings
1. **One offline node sets W1 latency (observed).** `new4_fabric_status` returns 855–876 ms and ~5005 ms on alternating calls. Healthy peers answer pings in 3–17 ms. Mechanism (inferred from code + data): `fabricStatus` pings every peer (fabric-router.mjs:263-264). For dead laptop-node, `rpc` spawns a fresh ssh (fabric-router.mjs:201), and `ping` gives up after 5000 ms (fabric-router.mjs:208, 203). That ssh is still within its 6 s `ConnectTimeout` (~/.ssh/new4-fabric.conf `new4-fabric-*`), so the *next* call awaits the same child and fails when it exits (`peer_exit_255`, ~0.9 s later). laptop-node `process_starts` goes up by one every two calls. There is no negative cache, so every status/ping on an offline node spawns a new ssh: 14 laptop-node `peer_exit` events in one run.
2. **Offline node = 6.03 s fail, JSON-RPC error rather than a tool error (observed).** W4/W7 laptop-node: 6033–6040 ms (= ssh ConnectTimeout 6 + spawn), returned as JSON-RPC `error {code:-32001, message:"peer_exit_255"}` (fabric-router.mjs:332). It is **not** a `result.isError` tool result, so the model gets a different error shape than for gateway errors (W8: `isError:true`, text `{ok,error,message}`). The router's own ssh to laptop-node handles the call. The gateway's `probe-only` TCP branch (native-commander.mjs:174-176) never runs on this path.
3. **A fleet health check costs 6 sequential tool calls and ~6.2 s (observed).** W4 batch p50 6243 ms. 6036 ms of that is laptop-node, and the 5 live nodes together take ~45 ms. ≈5.6 KB / ≈1.4k tokens EST per batch.
4. **The receipt envelope is most of every gateway result (observed).** For shell_exec `uptime` the receipt is 771 of 1196 result bytes and stdout is 69 bytes. file_metadata: receipt 411 of 834 B. file_read 71 B file: receipt 502 of 988 B. Gateway results carry no `structuredContent`; they send JSON-in-text only (realmdoor.mjs:229).
5. **fabric_status sends its payload twice (observed).** It returns pretty-printed text (indent 1, +260 B) **and** an identical `structuredContent`: 10/10 duplicates, 1120 B text + 860 B structured out of 2257 B (fabric-router.mjs:297).
6. **Images are large and lossless by default (observed).** A gpu-node desktop capture is a 1920×1080 PNG of ~3.53 MB = ~4.71 MB base64 per call (first call 2666 ms, then ~400 ms). A tv-box capture is ~1.2 MB base64 in 2.8–4.2 s (BMP→PNG conversion in the router, android-adapter.mjs:79-84). `new4_screen_capture` has no `detail=preview` option, unlike `new4_capture` (native-commander.mjs:27 vs realmdoor.mjs:152). The bytes/4 "token" figure for W6 is **not** a token cost: images are billed by pixel dimensions. It shows only wire/memory size.
7. **Router memory grows after images (observed).** Router RSS went from 61.8 MiB when warm to 90.2 MiB after the captures. The whole router tree is 178→211 MiB / 22 threads. The local workstation peer is a second Node process (`realmdoor.mjs --stdio`, 73–78 MiB, 11 threads) that only relays stdio to the HTTP gateway on 127.0.0.1 (realmdoor.mjs:276-277). The gateway service itself (unit new4-realmdoor) is 60.8 MiB / 11 threads.
8. **Looking up an unknown receipt scans the whole receipt log (observed timing, code-cited).** W8 p50 17.8 ms. `new4_operation_receipt` falls back to reading and JSON-parsing all of `state/realmdoor/receipts.jsonl` (native-commander.mjs:209). That file is 4.58 MB and grows with every call, including read receipts (realmdoor.mjs:165, 216). Gateway-service RSS rose from 27.6 to 60.4 MiB in the smoke run, where W8 was the only call that touched a large file (it ran alongside W1/W2/W5a). In run 1 it rose from 42.0 to 61.3 MiB. Both runs ended with RSS flat at ~61 MiB. This **suggests** but does not prove that the parse raises gateway RSS.
9. **tools/list is 25,360 B / 36 tools ≈ 6.3k tokens EST (observed).** new4_rag_search 2706 B and new4_ware_call 1834 B are the largest.
10. **Cold start is cheap locally and ssh-bound remotely (observed).** initialize ~49 ms, tools/list ~50 ms after spawn (served from the catalog cache, fabric-router.mjs:259), first remote call done at 362–450 ms after spawn (ssh handshake to gpu-node).

### Side effects of running this harness (observed)
- Every call appends a receipt on the target node's gateway (`receipts.jsonl`). workstation's file went from 4,514,227 to 4,582,759 bytes across smoke + run 1 + run 2.
- Each `new4_shell_exec` writes an intent+result receipt (fsync) and `state/realmdoor/native/bench-eff-<run>-<wl>-<i>.json` on the executing node. Totals: 22 such files on workstation (smoke 2 + 10 + 10), 20 each on gpu-node and mini-node (not listed remotely).
- The router rewrites `~/.local/share/new4/fabric/state/catalog.json` on its background catalog refresh (fabric-router.mjs:142-149, 245). That is normal router behaviour.
- Capture PNGs land in each gateway's volatile capture cache, swept after 10 min / beyond 12 files (realmdoor.mjs:138-140).
- No service was restarted or edited. No workstation desktop capture was taken. server-node got only node_status/new4_node reads.

### Not measured
- W6 was not run with `new4_screen_capture` on tv-box: tv-box is not a router node (`unknown_node`, fabric-router.mjs:23, 95). The router reaches it through `new4_android_capture`, which W6a uses.
- The ChatGPT (mini-node tunnel) and claude.ai (Cloudflare Worker) paths were not measured. This harness covers the local stdio path only.
- Token counts are bytes/4 estimates, not tokenizer output.

