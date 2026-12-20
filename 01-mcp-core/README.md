# 01 · MCP core

A single Rust stdio MCP server that sits between agent hosts (Claude Code, a terminal coding agent, a hosted chat connector through a tunnel) and per-device gateways on a small fleet. It replaced a Node.js router. Authority, auth and gateways stayed the same. The goal was fewer model-facing tokens, fewer tool calls and no slow failures.

## Why
In the baseline ([results/baseline.md](results/baseline.md)) I measured where the waste was:
- receipts took 50–65 % of a small tool result;
- status output was sent twice (text plus an identical `structuredContent`);
- one offline node was re-dialled on every call, about 6 s each time;
- an all-node health check took 6 sequential calls;
- the tool catalogue was 25 KB with 37 % repetition.

## What it does
- **Compact results by default**: one text copy, receipts reduced, `detail:"full"` passes the raw result through.
- **Batched fleet reads**: `new4_fleet` replaces 6 calls with 1. Down peers answer fast and are cached as `unreachable`.
- **Stateless inline `initialize`**: no peer pings during the handshake.
- **Writes still need** a fresh capture id, an exclusive lease and a unique operation id. An unknown outcome is never retried.
- **Secret redaction** on the way out. Tests cover bearer tokens, `sk-` / `ghp_` keys, and token/password fields.
- `std` threads plus serde only. No async runtime.

## Results ([results/ab-0.2.md](results/ab-0.2.md), [results/opt-031.md](results/opt-031.md))
| | old router | core |
|---|---|---|
| small shell call, o200k tokens | 486 | 173 (−64 %) |
| health check | 6 calls | 1 call, −65 % tokens |
| 4 KB file read, tokens | 1438 | 1224 (−15 %) |
| first fleet call, fresh process | 6.0 s | 0.75 s |
| 49-call read mix, 0.3.0 → 0.3.1 | 146.6 KB, 92 s | 89.9 KB, 33 s |

I took these on the original fleet, N=10, run sequentially, no cold runs. Tokens are counted with the OpenAI o200k tokenizer, not Anthropic's.

Version 0.1.2 made file reads 67 % *worse* because the content was sent twice. The A/B caught it, and 0.2.0 fixed it. The regression is kept in the table on purpose.

## Run
```sh
cd core && cargo test --release          # 97 unit + 80 integration tests
./target/release/n4-mcp-core selftest    # 112 offline checks
```
`bench/` holds the harness (`harness.mjs`, `tok.py`). It needs the original gateways, so treat it as a reference.

## Not covered
Live behaviour beyond the original fleet. The hosted-connector path depends on a third-party tunnel client: see [02](../02-incident-mcp-init-race). There are 11 clippy warnings, unchanged from upstream.
