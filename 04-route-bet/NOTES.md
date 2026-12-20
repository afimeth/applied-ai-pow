# N4 RouteBet 0.1
Owner-intent policy library + JSON/stdin decision CLI. Not a parallel gateway. No inference,
network listener, paid call, service restart or automatic dispatch. Existing n4-modeld
remains execution plane; n4-rustctl is fleet observation. Assembly/cache are separate
interfaces; no unsafe Rust or assembly in v0.1.

ODDS = P(verified success) (Beta(1,1) prior); STAKE = loss if wrong; VALUE = utility if right;
COST = normalized route overhead in the same utility units. EV = p*value-(1-p)*stake-cost.
Latency and paid cost are hard separate budgets, not added as incompatible units.
Unknown price/health/latency fails closed. Evidence must be scoped to route+intent+model
revision+verifier revision by a future persistent receipt adapter. No claims of calibration
from synthetic fixtures. Review/unknown does not update evidence. A plan is not authority;
before each fallback re-evaluate remaining total budget/deadline and lease. Do not retry
unknown side-effect outcomes. No user content in decision receipts by default.

Owner policy: local first for cheap tasks; verified local coder with real compiler/tests;
premium first for creativity/spatial/architecture; Codex/AGY/OpenCode as reserve where
capability, quota, privacy and permission allow. Video route remains planned. Never treat
subscription as unlimited or unknown provider billing as zero. Exact cache reuse must bind
model/verifier/policy/context revision; semantic hit is a hypothesis, not verified output.

Run: cargo test --offline; cargo run --offline -- < examples/plan.json
Examples are synthetic only. Integration seam: Executor, Verifier, Cache traits.
