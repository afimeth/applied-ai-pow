#![forbid(unsafe_code)]
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    Classify,
    Boilerplate,
    Refactor,
    Test,
    Ocr,
    Vision,
    Video,
    Embed,
    Rerank,
    Creative,
    Spatial,
    Architecture,
    Reason,
    Chat,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Local,
    Premium,
    Reserve,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Ready,
    Cold,
    Unknown,
    Down,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gate {
    Verified,
    Review,
    Denied,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub intent: Intent,
    pub local_only: bool,
    pub premium_allowed: bool,
    pub verifier_available: bool,
    pub max_latency_ms: u64,
    pub max_paid_microunits: u64,
    pub value: f64,
    pub stake: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub successes: u64,
    pub failures: u64,
    pub observed_latency_ms: u64,
}
impl Evidence {
    // Beta(1,1) prior. Unverified/unknown outcomes are not successes.
    pub fn odds(&self) -> f64 {
        (self.successes as f64 + 1.0) / (self.successes as f64 + self.failures as f64 + 2.0)
    }
    pub fn settle(&mut self, outcome: Gate, latency_ms: u64) -> bool {
        if outcome == Gate::Review {
            return false;
        }
        if outcome == Gate::Verified {
            self.successes = self.successes.saturating_add(1);
        } else {
            self.failures = self.failures.saturating_add(1);
        }
        self.observed_latency_ms = if self.observed_latency_ms == 0 {
            latency_ms
        } else {
            ((u128::from(self.observed_latency_ms) * 7 + u128::from(latency_ms)) / 8) as u64
        };
        true
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub id: String,
    pub target: String,
    pub tier: Tier,
    pub health: Health,
    pub intents: BTreeSet<Intent>,
    pub requires_verifier: bool,
    pub paid_microunits: Option<u64>,
    pub estimated_latency_ms: Option<u64>,
    pub cold_start_ms: u64,
    pub utility_cost: f64,
    pub evidence: Evidence,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bet {
    pub id: String,
    pub target: String,
    pub tier: Tier,
    pub odds: f64,
    pub value: f64,
    pub stake: f64,
    pub cost: f64,
    pub estimated_latency_ms: u64,
    pub paid_microunits: u64,
    pub expected_utility: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rejection {
    pub id: String,
    pub reason: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub candidates: Vec<Bet>,
    pub rejected: Vec<Rejection>,
    pub action: String,
}
fn premium_first(i: Intent) -> bool {
    matches!(i, Intent::Creative | Intent::Spatial | Intent::Architecture)
}
fn check(r: &Request, c: &Route) -> Result<Bet, &'static str> {
    if !c.intents.contains(&r.intent) {
        return Err("capability mismatch");
    }
    if c.health == Health::Unknown || c.health == Health::Down {
        return Err("health not verified");
    }
    if c.tier != Tier::Local && (r.local_only || !r.premium_allowed) {
        return Err("external route not authorized");
    }
    if premium_first(r.intent) && c.tier == Tier::Local {
        return Err("owner quality policy");
    }
    if c.requires_verifier && !r.verifier_available {
        return Err("required verifier unavailable");
    }
    let paid = c.paid_microunits.ok_or("unknown price")?;
    if paid > r.max_paid_microunits {
        return Err("paid budget exceeded");
    }
    let latency = if c.evidence.observed_latency_ms > 0 {
        c.evidence.observed_latency_ms
    } else {
        c.estimated_latency_ms.ok_or("unknown latency")?
    };
    let latency = latency.saturating_add(if c.health == Health::Cold {
        c.cold_start_ms
    } else {
        0
    });
    if latency > r.max_latency_ms {
        return Err("deadline exceeded");
    }
    if !c.utility_cost.is_finite() || c.utility_cost < 0.0 {
        return Err("invalid cost");
    }
    let p = c.evidence.odds();
    let u = p * r.value - (1.0 - p) * r.stake - c.utility_cost;
    if !u.is_finite() || u <= 0.0 {
        return Err("nonpositive expected utility");
    }
    Ok(Bet {
        id: c.id.clone(),
        target: c.target.clone(),
        tier: c.tier,
        odds: p,
        value: r.value,
        stake: r.stake,
        cost: c.utility_cost,
        estimated_latency_ms: latency,
        paid_microunits: paid,
        expected_utility: u,
    })
}
pub fn plan(r: &Request, routes: &[Route]) -> Result<Plan, &'static str> {
    if !r.value.is_finite() || !r.stake.is_finite() || r.value <= 0.0 || r.stake < 0.0 {
        return Err("invalid request utility");
    }
    let mut ids = BTreeSet::new();
    if routes
        .iter()
        .any(|c| c.id.is_empty() || c.target.is_empty() || !ids.insert(&c.id))
    {
        return Err("empty or duplicate route");
    }
    let mut candidates = Vec::new();
    let mut rejected = Vec::new();
    for c in routes {
        match check(r, c) {
            Ok(b) => candidates.push(b),
            Err(reason) => rejected.push(Rejection {
                id: c.id.clone(),
                reason: reason.into(),
            }),
        }
    }
    // Local first for routine tasks, premium first for quality tasks, then reserve.
    let rank = |t: Tier| match (premium_first(r.intent), t) {
        (true, Tier::Premium) | (false, Tier::Local) => 0,
        (true, Tier::Local) | (false, Tier::Premium) => 1,
        (_, Tier::Reserve) => 2,
    };
    candidates.sort_by(|a, b| {
        rank(a.tier)
            .cmp(&rank(b.tier))
            .then_with(|| b.expected_utility.total_cmp(&a.expected_utility))
            .then_with(|| a.estimated_latency_ms.cmp(&b.estimated_latency_ms))
            .then_with(|| a.id.cmp(&b.id))
    });
    let action = if candidates.is_empty() {
        "ask_owner"
    } else {
        "propose_route"
    };
    Ok(Plan {
        candidates,
        rejected,
        action: action.into(),
    })
}
// Adapters must be provided by the existing execution fabric; a plan is not a grant.
pub trait Executor {
    type Output;
    type Error;
    fn execute(&self, request: &Request, bet: &Bet) -> Result<Self::Output, Self::Error>;
}
pub trait Verifier<T> {
    fn verify(&self, output: &T) -> Gate;
}
pub trait Cache<K, V> {
    fn get_verified(&self, key: &K) -> Option<V>;
    fn put_verified(&mut self, key: K, value: V);
}
#[cfg(test)]
mod tests {
    use super::*;
    fn req(i: Intent) -> Request {
        Request {
            intent: i,
            local_only: false,
            premium_allowed: true,
            verifier_available: true,
            max_latency_ms: 30000,
            max_paid_microunits: 0,
            value: 100.,
            stake: 20.,
        }
    }
    fn route(id: &str, t: Tier, i: Intent) -> Route {
        Route {
            id: id.into(),
            target: id.into(),
            tier: t,
            health: Health::Ready,
            intents: [i].into_iter().collect(),
            requires_verifier: false,
            paid_microunits: Some(0),
            estimated_latency_ms: Some(100),
            cold_start_ms: 1000,
            utility_cost: 1.,
            evidence: Evidence {
                successes: 0,
                failures: 0,
                observed_latency_ms: 0,
            },
        }
    }
    #[test]
    fn local_first() {
        let i = Intent::Boilerplate;
        let mut p = route("premium", Tier::Premium, i);
        p.evidence.successes = 100;
        assert_eq!(
            plan(&req(i), &[p, route("local", Tier::Local, i)])
                .unwrap()
                .candidates[0]
                .id,
            "local"
        );
    }
    #[test]
    fn creative_premium() {
        let i = Intent::Spatial;
        let p = plan(
            &req(i),
            &[
                route("local", Tier::Local, i),
                route("claude", Tier::Premium, i),
            ],
        )
        .unwrap();
        assert_eq!(p.candidates[0].id, "claude");
        assert_eq!(p.rejected.len(), 1);
    }
    #[test]
    fn no_cloud_without_permission() {
        let i = Intent::Architecture;
        let mut r = req(i);
        r.local_only = true;
        assert_eq!(
            plan(&r, &[route("cloud", Tier::Premium, i)])
                .unwrap()
                .action,
            "ask_owner"
        );
    }
    #[test]
    fn unknown_health() {
        let i = Intent::Ocr;
        let mut c = route("ocr", Tier::Local, i);
        c.health = Health::Unknown;
        assert!(plan(&req(i), &[c]).unwrap().candidates.is_empty());
    }
    #[test]
    fn unknown_price() {
        let i = Intent::Chat;
        let mut c = route("x", Tier::Premium, i);
        c.paid_microunits = None;
        assert!(plan(&req(i), &[c]).unwrap().candidates.is_empty());
    }
    #[test]
    fn deadline_cold() {
        let i = Intent::Test;
        let mut c = route("cold", Tier::Local, i);
        c.health = Health::Cold;
        c.cold_start_ms = 40000;
        assert!(plan(&req(i), &[c]).unwrap().candidates.is_empty());
    }
    #[test]
    fn verifier_required() {
        let i = Intent::Refactor;
        let mut r = req(i);
        r.verifier_available = false;
        let mut c = route("coder", Tier::Local, i);
        c.requires_verifier = true;
        assert!(plan(&r, &[c]).unwrap().candidates.is_empty());
    }
    #[test]
    fn unknown_not_learning() {
        let mut e = route("x", Tier::Local, Intent::Chat).evidence;
        assert!(!e.settle(Gate::Review, 99));
        assert_eq!(e.odds(), 0.5);
        assert!(e.settle(Gate::Verified, 100));
        assert!(e.odds() > 0.5);
    }
    #[test]
    fn risk_abstains() {
        let mut r = req(Intent::Reason);
        r.stake = 1000.;
        assert!(
            plan(&r, &[route("x", Tier::Local, r.intent)])
                .unwrap()
                .candidates
                .is_empty()
        );
    }
    #[test]
    fn duplicate_rejected() {
        let c = route("x", Tier::Local, Intent::Chat);
        assert!(plan(&req(Intent::Chat), &[c.clone(), c]).is_err());
    }
    #[test]
    fn budget() {
        let mut c = route("x", Tier::Premium, Intent::Chat);
        c.paid_microunits = Some(1);
        assert!(
            plan(&req(Intent::Chat), &[c])
                .unwrap()
                .candidates
                .is_empty()
        );
    }
    #[test]
    fn fallback_order() {
        let i = Intent::Chat;
        let p = plan(
            &req(i),
            &[
                route("codex", Tier::Reserve, i),
                route("brain", Tier::Local, i),
                route("chatgpt", Tier::Premium, i),
            ],
        )
        .unwrap();
        assert_eq!(
            p.candidates
                .iter()
                .map(|x| x.id.as_str())
                .collect::<Vec<_>>(),
            ["brain", "chatgpt", "codex"]
        );
    }
}
