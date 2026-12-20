# Applied AI: proof of work

Five pieces of my real agent infrastructure, rewritten as a public concept edition. Each folder holds source you can build and run, the measurements I took, and a list of what was not checked.

I build by directing models. I design the system, write the acceptance tests and budgets, have AI write most of the code, then check the result against live behaviour. These folders are where that checking left evidence.

## Contents

| # | Folder | What it is | Evidence in the folder |
|---|---|---|---|
| 01 | [`01-mcp-core`](01-mcp-core) | Rust stdio MCP server in front of a fleet of device gateways, replacing a Node router. Same authority model, fewer tokens. | A/B runs against the old router: −64 % tokens on a small shell call, a 6-call health check cut to 1 call (−65 %), cold first call 6.0 s → 0.75 s. 177 tests plus a 112-check self-test. |
| 02 | [`02-incident-mcp-init-race`](02-incident-mcp-init-race) | Root cause of intermittent `-32002 "MCP server is not initialized"` errors on a hosted-LLM connector. | Ten evidence rows (log forensics, binary strings, a local repro harness). Fix proven at 0/100 rejections vs 15/100 without it, then applied with a rollback path. |
| 03 | [`03-local-model-eval`](03-local-model-eval) | Small eval: 13 coding tasks checked by real compilers and tests (Java, Rust, JS), one repair turn. | pass@1 for three local models: 12/13, 11/13 (12 after repair), 8/13 (10 after repair). |
| 04 | [`04-route-bet`](04-route-bet) | Routing policy library: picks a model route by expected value, with hard budgets, and refuses anything unverified. | Unit tests; an example plan that rejects a route because its health was not verified. |
| 05 | [`05-sms-gateway-contract`](05-sms-gateway-contract) | Contract-first SMS gateway an agent can call: Android app + local daemon + JSON schemas + privacy classifier. | 47 mock-gateway tests and 26 Java classifier vectors pass. It has never sent a real SMS (the SIM was not registered); the report says so. |

Older public work is listed in [PUBLIC_REPOS.md](PUBLIC_REPOS.md).

## How to check it

```sh
(cd 01-mcp-core/core && cargo test --release && ./target/release/n4-mcp-core selftest)
(cd 04-route-bet && cargo test --release && cargo run --release -q -- < examples/plan.json)
(cd 05-sms-gateway-contract && sh run-tests.sh)      # needs python3 + jsonschema, JDK
python3 03-local-model-eval/eval.py MODEL            # needs an OpenAI-compatible local endpoint (N4_URL)
```

Last run of all of the above (2026-12-20, Linux x86_64, Rust stable): green, except `eval.py`, which needs a live model server. Its committed results come from the original runs.

## About the concept edition

- Host names, users, paths, IPs, IDs and keys were rewritten to placeholders: `workstation`, `mini_node`, `gpu_node`, `server_node`, `console_node`, `laptop_node`, `tv_box`, `android_phone`; tailnet `100.64.0.x`, LAN `192.0.2.x`; secrets `CHANGE_ME` / `EXAMPLEFAKE…`. [`tools/sanitize.py`](tools/sanitize.py) is a generic version of the rewrite script (the real mapping stays private), and [`tools/leak-check.sh`](tools/leak-check.sh) is the check that runs before every push.
- One code change came from the rewrite: node ids now contain `_`, so the URI parser in `01-mcp-core/core/src/route.rs` accepts `_` as well. Nothing else in the behaviour changed.
- Numbers in reports were measured on the original fleet before the rename. They can't be reproduced without that fleet. The tests can.
- History is a fresh single commit. The private history is not published.

## Limits, stated once

- Personal fleet, one operator. No production traffic, SLA or customer scale.
- Token counts use the OpenAI `o200k` tokenizer. The Anthropic tokenizer was not measured.
- The RustPython runtime can't run the SMS suite (no `jsonschema` module). CPython only.
- Code is AI-generated under my design, tests and review. I own the architecture, verification and the limits written here.

License: AGPL-3.0.
