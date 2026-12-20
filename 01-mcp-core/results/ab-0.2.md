# n4-mcp-eff A/B — n4-mcp-core 0.2.0 single carrier (2026-12-18)

Owner decision 2026-12-18: compact mode carries ONE copy (text content only); structuredContent only with
`detail:"full"`. This run checks the token effect on W2 (shell_exec uptime), W4F (new4_fleet, one call) and
W5c (4 KB file read), against the router run just before it and the 0.1.2 core run from `ab.md`.

Runs on workstation, sequential harness (`bench/harness.mjs`), N=10 (W4F N=5), warm-up 3 s, no cold runs.
Node states: workstation, mini-node, console-node, server-node up; gpu-node and laptop-node down (gpu-node offline on LAN and
tailnet at 10:12 UTC, laptop-node offline 1 d). In the 0.1.2 run gpu-node was up, so W4F payloads are not
byte-comparable node-for-node (one more down entry now).

Commands:

```
node bench/harness.mjs --target router --label ab02-router --only W2,W4F,W5c --n 10 --warmup-ms 3000 --cold 0
node bench/harness.mjs --target core   --label ab02-core   --only W2,W4F,W5c --n 10 --warmup-ms 3000 --cold 0
node bench/harness.mjs --target core   --label ab02-core-fresh --only W4Fc --n 2 --warmup-ms 0 --cold 0
node bench/ab02.mjs W2,W4F,W5c results/ab02-router-raw.jsonl results/ab-core-raw.jsonl results/ab02-core-raw.jsonl
```

Token columns: o200k (OpenAI tokenizer, tiktoken 0.14.0 via bench/tok.py) over the whole serialized JSON-RPC
result ("o200k result") and over the text items only ("o200k text"). **Anthropic tokenizer not measured.**

- ab02-router: new4-fabric-router 0.4.5-fabric+rag, run mxsu6tsp520703 started 2026-12-18T10:19:47.163Z (results/ab02-router-raw.jsonl); tokenizer o200k_base (tiktoken 0.14.0)
- ab-core: n4-mcp-core 0.1.2, run mxstk0p7b5c176 started 2026-12-18T10:02:03.021Z (results/ab-core-raw.jsonl); tokenizer o200k_base (tiktoken 0.14.0)
- ab02-core: n4-mcp-core 0.2.0, run mxsu70cq130a52 started 2026-12-18T10:19:55.659Z (results/ab02-core-raw.jsonl); tokenizer o200k_base (tiktoken 0.14.0)

| workload | run | server | n | p50 ms | p95 ms | result B | text B | structured B | o200k result | o200k text |
|---|---|---|---|---|---|---|---|---|---|---|
| W2 | ab02-router | new4-fabric-router 0.4.5-fabric+rag | 10 | 22.7 | 41.1 | 1196 | 1046 | 0 | 486 | 464 |
| W2 | ab-core | n4-mcp-core 0.1.2 | 10 | 23.6 | 44.6 | 853 | 366 | 366 | 333 | 155 |
| W2 | ab02-core | n4-mcp-core 0.2.0 | 10 | 28.3 | 68.4 | 466 | 366 | 0 | 173 | 153 |
| W4F | ab02-router | new4-fabric-router 0.4.5-fabric+rag | 0 | N/A | | | | | | |
| W4F | ab-core | n4-mcp-core 0.1.2 | 10 | 19.9 | 39.9 | 3648 | 1652 | 1651 | 1206 | 582 |
| W4F | ab02-core | n4-mcp-core 0.2.0 | 5 | 18.7 | 983 | 1994 | 1671 | 0 | 634 | 595 |
| W5c | ab02-router | new4-fabric-router 0.4.5-fabric+rag | 10 | 1.9 | 3.4 | 4391 | 4211 | 0 | 1438 | 1383 |
| W5c | ab-core | n4-mcp-core 0.1.2 | 10 | 1.9 | 2.5 | 7691 | 3763 | 3763 | 2395 | 1170 |
| W5c | ab02-core | n4-mcp-core 0.2.0 | 10 | 1.7 | 2.7 | 3907 | 3763 | 0 | 1224 | 1171 |

## Result

| | router 0.4.5 | core 0.1.2 | core 0.2.0 | 0.2.0 vs router | 0.2.0 vs 0.1.2 |
|---|---|---|---|---|---|
| W2 o200k result | 486 | 333 | 173 | **−64 %** | −48 % |
| W2 result bytes | 1196 | 853 | 466 | −61 % | −45 % |
| W5c o200k result | 1438 | 2395 | 1224 | **−15 %** | −49 % |
| W5c result bytes | 4391 | 7691 | 3907 | −11 % | −49 % |
| Health batch o200k result | 1807 (W4, 6 calls, ab.md) | 1206 (W4F) | 634 (W4F) | **−65 %**, 6→1 calls | −47 % |
| Health batch result bytes | 6 calls (ab.md) | 3648 | 1994 | | −45 % |
| new4_fleet first call, fresh process (W4Fc) | N/A | 6049.8 ms | **749.9 ms** | | −88 % |

- The 0.1.2 regression is gone: W5c was +67 % vs the router (file content sent twice); now −15 %. The text item is
  unchanged (366 B / 3763 B / ~1670 B), only the duplicate structuredContent copy is dropped (structured B = 0).
- Whole-result tokens now track the text figure: W2 173 vs text 153, W5c 1224 vs 1171, W4F 634 vs 595.
- Fresh-process first `new4_fleet`: 6049.8 → 749.9 ms. laptop-node and gpu-node were answered from
  state/peer-health.json (`state:"down", from_cache:true, age_ms`) in about 1 ms while a background probe ran;
  the remaining ~750 ms are cold ssh starts of mini-node/console-node/server-node (gateway side, unchanged).
- W4F#0 in the warm run (983 ms) is the first touch of the three remote peers (W2/W5c only use workstation); calls
  #1–#4 are 16.9–20 ms.
- Latency of W2/W5c is unchanged within noise (same gateways; W2 p50 22.7 router vs 28.3 core, p95 41 vs 68 ms
  over 10 calls of a remote-free local shell; not claimed either way).

## Inference board (live, read-only, not in the harness)

`node bench/live-fleet.mjs` (fresh core process, then `new4_fleet {checks:["status","inference"]}` twice and
`new4_fabric_status`), 10:21 UTC, with state/inference.json (14 endpoints):

| call | wall | result B | structuredContent |
|---|---|---|---|
| fleet + inference, fresh process | 817 ms | 4660 | none |
| fleet + inference, warm | 28.7 ms | 4646 | none |
| fabric_status, warm | 24.2 ms | 1780 | none |

Board (warm): up 7 (n4-modeld workstation/server-node/mini-node/console-node with model ids, n4-orca, ollama, opencode), tcp_only 3
(n4-rpc-cpu server-node/mini-node/console-node), down 4 (server-node n4-rpc :50052 connection_refused; gpu-node n4-modeld,
n4-rpc, n4rag-serve connect_timeout). The first board costs one 800 ms timeout for the dead gpu-node endpoints;
afterwards they are answered from the in-process down cache (`from_cache:true, age_ms`, 10 s TTL), so the warm
call is 28.7 ms instead of ~815 ms (measured before the down cache was added: 815.1 ms).

Raw: `ab02-*-raw.jsonl`, `ab02-*-results.jsonl`, logs `ab02-*.log`.
