# 04 · RouteBet

A small Rust library plus CLI that decides *which* model route to propose for a task. It never calls a model itself.

- `EV = p·value − (1−p)·stake − cost`, with `p` from a Beta(1,1) prior over verified successes.
- Latency and paid cost are separate hard budgets, never added to EV.
- Unknown price, health or latency means the route is rejected. It fails closed.
- The output is a *proposal*. Before each fallback the caller must re-check budget, deadline and lease. An unknown side-effect outcome is never retried.

```sh
cargo test --release
cargo run --release -q -- < examples/plan.json
# → proposes the local route, rejects the premium one: "health not verified"
```

Design notes: [NOTES.md](NOTES.md). The fixtures are synthetic, so no calibration is claimed.
