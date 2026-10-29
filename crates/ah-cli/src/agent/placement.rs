// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M7**: AH session **placement policy**.
//!
//! This module is the AH-specific half of the autoscaling story
//! (`specs/Durable-Execution-State-and-HA.md` §7, and the M7 section of
//! `milestones/Durable-Execution-State-and-HA.milestones.org`). It REPLACES
//! the retired custom CPU-threshold node autoscaler
//! (`nixos-modules/ah-autoscaler.nix`): node/VM **count** is delegated to the
//! cloud provider (the VM-per-session launcher *is* the scaler), Karpenter /
//! Cluster Autoscaler for Kubernetes, and the official Nomad Autoscaler. What
//! AH owns — and what a generic reactive autoscaler cannot do — is deciding
//! **where** a given session should land.
//!
//! # What the policy decides
//!
//! Given a [`SessionProfile`] (the resource needs of the session about to be
//! launched) and the set of [`SubstrateCandidate`]s the deployment is eligible
//! to use, [`PlacementPolicy::choose`] picks exactly one
//! ([`PlacementDecision`]) using, in priority order:
//!
//! 1. **Eligibility** — the candidate's `cloud_id` must be in the profile's
//!    `eligible_substrates` (multi-cloud eligibility), it must satisfy the
//!    profile's hard resource needs (cpus / memory / a matching instance
//!    type), and it must satisfy any region constraint.
//! 2. **Per-tenant budget** — the chosen candidate's hourly cost must fit the
//!    remaining [`TenantBudget`]; candidates that would blow the budget are
//!    filtered out (and if *every* candidate is over budget, placement fails
//!    with [`PlacementError::OverBudget`] rather than silently overspending).
//! 3. **Starting-point locality** — among the survivors, a candidate that
//!    already has the repo's starting-point snapshot cached
//!    ([`SubstrateCandidate::caches_starting_point`]) is STRONGLY preferred,
//!    because launching there avoids re-cloning/re-building the starting point
//!    (a large, repo-sized transfer). This is the signal a generic autoscaler
//!    lacks.
//! 4. **Cost, then region affinity, then stable id** — ties are broken by
//!    lower hourly cost, then by matching the preferred region, then by
//!    `cloud_id`/`instance_type` lexicographically so the decision is
//!    deterministic.
//!
//! # Where it is wired
//!
//! [`CloudVmSessionLauncher`](crate::agent::cloud_vm_session_launcher::CloudVmSessionLauncher)
//! runs [`PlacementPolicy::choose`] in its REAL launch path
//! (`launch_via_outbox`) before it commits the `creating` lease intent, and
//! records the [`PlacementDecision`] on the lease attributes so every session
//! durably carries the substrate + instance type it was placed on (and why).
//! Placement is therefore made in production, not just in tests.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The resource + policy needs of a single session about to be launched.
///
/// Built by the launch path from the session profile + the per-tenant budget
/// the deployment tracks. All fields are HARD constraints except
/// `preferred_region`, which only affects tie-breaking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionProfile {
    /// The repository URL whose starting-point snapshot the session needs.
    /// Used only for the locality preference + for recording on the lease.
    pub repo_url: String,
    /// The starting-point snapshot id (commit-pinned) the session will boot
    /// from. A substrate that already has THIS snapshot cached is preferred.
    pub starting_point_id: String,
    /// Minimum vCPUs the session needs. A candidate instance type with fewer
    /// vCPUs is ineligible.
    pub min_cpus: u32,
    /// Minimum memory (MiB) the session needs. A candidate instance type with
    /// less memory is ineligible.
    pub min_memory_mb: u32,
    /// The cloud ids the deployment is allowed to place this session on
    /// (multi-cloud eligibility). Empty means "no substrate is eligible" —
    /// placement fails; callers that mean "any" populate it with every
    /// configured cloud id.
    pub eligible_substrates: Vec<String>,
    /// Optional hard region constraint. `Some(r)` ⇒ only candidates in region
    /// `r` are eligible; `None` ⇒ any region (region then only tie-breaks via
    /// `preferred_region`).
    pub required_region: Option<String>,
    /// Optional soft region preference used only for tie-breaking.
    pub preferred_region: Option<String>,
}

/// A per-tenant cost budget the placement policy must not exceed.
///
/// The launch path computes `remaining_hourly_budget_usd` as the tenant's
/// hourly cap minus the hourly cost already committed by the tenant's live
/// sessions, and hands it to the policy. A candidate whose hourly cost exceeds
/// the remaining budget is filtered out.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TenantBudget {
    /// USD/hour still available to this tenant. `None` ⇒ unbudgeted (no cost
    /// ceiling); every candidate passes the budget filter.
    pub remaining_hourly_budget_usd: Option<f64>,
}

impl TenantBudget {
    /// An unbudgeted tenant — no hourly ceiling.
    pub fn unlimited() -> Self {
        Self {
            remaining_hourly_budget_usd: None,
        }
    }

    /// A tenant with `usd` USD/hour of headroom remaining.
    pub fn with_remaining(usd: f64) -> Self {
        Self {
            remaining_hourly_budget_usd: Some(usd),
        }
    }

    /// `true` when a session costing `hourly_usd` fits the remaining budget.
    fn admits(&self, hourly_usd: f64) -> bool {
        match self.remaining_hourly_budget_usd {
            None => true,
            // Use a tiny epsilon so a candidate priced exactly at the budget
            // is admitted despite float rounding.
            Some(remaining) => hourly_usd <= remaining + f64::EPSILON,
        }
    }
}

/// One placement candidate: a (substrate, instance type, region) the
/// deployment could launch this session on, with the facts the policy ranks by.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubstrateCandidate {
    /// Cloud id (e.g. `"aws-ec2"`, `"gcp-compute"`). Matched against the
    /// profile's `eligible_substrates`.
    pub cloud_id: String,
    /// Provider instance type / shape (e.g. `"m6i.large"`, `"e2-standard-4"`).
    pub instance_type: String,
    /// Region this candidate would launch in.
    pub region: String,
    /// vCPUs this instance type provides.
    pub cpus: u32,
    /// Memory (MiB) this instance type provides.
    pub memory_mb: u32,
    /// Estimated USD/hour for this instance type (used for the budget filter
    /// and the cost tie-break). Lower is preferred among otherwise-equal
    /// candidates.
    pub hourly_cost_usd: f64,
    /// `true` when this substrate already has the session's starting-point
    /// snapshot cached, so launching here avoids re-transferring it. This is
    /// the strong preference signal (deliverable #1, the locality test).
    pub caches_starting_point: bool,
}

impl SubstrateCandidate {
    /// `true` when this candidate satisfies the profile's HARD constraints
    /// (eligibility, resources, region). Budget is checked separately so an
    /// over-budget-but-otherwise-eligible candidate can be reported distinctly.
    fn satisfies_hard_constraints(&self, profile: &SessionProfile) -> bool {
        profile.eligible_substrates.iter().any(|c| c == &self.cloud_id)
            && self.cpus >= profile.min_cpus
            && self.memory_mb >= profile.min_memory_mb
            && match &profile.required_region {
                Some(r) => &self.region == r,
                None => true,
            }
    }
}

/// The chosen placement: which substrate + instance type the session lands on,
/// plus the facts that drove the decision (recorded on the lease attributes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacementDecision {
    /// The selected cloud id (becomes `spec.vm_orchestrator` for the launch).
    pub cloud_id: String,
    /// The selected instance type / shape.
    pub instance_type: String,
    /// The region the session will launch in.
    pub region: String,
    /// Estimated USD/hour committed by this placement.
    pub hourly_cost_usd: f64,
    /// `true` when the chosen substrate already had the starting-point snapshot
    /// cached (the locality preference fired).
    pub starting_point_cached: bool,
    /// The starting-point snapshot id the decision was made for (echoed for
    /// the durable record).
    pub starting_point_id: String,
}

impl PlacementDecision {
    /// Render the decision as a JSON object suitable for embedding in the
    /// lease's `attributes` column so the placement is durably observable.
    pub fn to_attributes_json(&self) -> serde_json::Value {
        serde_json::json!({
            "placement": {
                "cloud_id": self.cloud_id,
                "instance_type": self.instance_type,
                "region": self.region,
                "hourly_cost_usd": self.hourly_cost_usd,
                "starting_point_cached": self.starting_point_cached,
                "starting_point_id": self.starting_point_id,
            }
        })
    }
}

/// Why placement could not be satisfied.
#[derive(Debug, Error, PartialEq)]
pub enum PlacementError {
    /// No candidate satisfied the profile's hard constraints (eligibility /
    /// resources / region) at all.
    #[error(
        "no eligible substrate for session (eligible={eligible:?}, min_cpus={min_cpus}, \
         min_memory_mb={min_memory_mb}, required_region={required_region:?})"
    )]
    NoEligibleSubstrate {
        /// The eligible cloud ids the profile allowed.
        eligible: Vec<String>,
        /// The cpu floor.
        min_cpus: u32,
        /// The memory floor.
        min_memory_mb: u32,
        /// The region constraint, if any.
        required_region: Option<String>,
    },
    /// Candidates satisfied the hard constraints, but every one of them would
    /// exceed the tenant's remaining hourly budget.
    #[error(
        "all {candidate_count} eligible substrate(s) exceed the tenant budget \
         (cheapest={cheapest_usd} USD/hr, remaining={remaining_usd:?} USD/hr)"
    )]
    OverBudget {
        /// How many candidates were eligible-but-too-expensive.
        candidate_count: usize,
        /// The cheapest eligible candidate's hourly cost.
        cheapest_usd: f64,
        /// The remaining hourly budget.
        remaining_usd: Option<f64>,
    },
}

/// The placement policy. Stateless — all inputs are passed to
/// [`PlacementPolicy::choose`] — so the launch path can construct one cheaply
/// per launch (or hold a single shared instance).
#[derive(Debug, Clone, Copy, Default)]
pub struct PlacementPolicy;

impl PlacementPolicy {
    /// Construct the policy.
    pub fn new() -> Self {
        Self
    }

    /// Choose a substrate + instance type for `profile` from `candidates`,
    /// honouring `budget`.
    ///
    /// Selection (see the module docs for the rationale):
    /// 1. Keep only candidates that satisfy the hard constraints.
    /// 2. Of those, keep only candidates within budget. If the hard set is
    ///    non-empty but the budget set is empty, fail with [`PlacementError::OverBudget`]
    ///    (never silently overspend).
    /// 3. Rank the survivors: prefer `caches_starting_point` (locality), then
    ///    lower `hourly_cost_usd`, then a candidate matching `preferred_region`,
    ///    then `(cloud_id, instance_type)` ascending for determinism.
    pub fn choose(
        &self,
        profile: &SessionProfile,
        candidates: &[SubstrateCandidate],
        budget: TenantBudget,
    ) -> Result<PlacementDecision, PlacementError> {
        // (1) Hard-constraint filter.
        let hard: Vec<&SubstrateCandidate> =
            candidates.iter().filter(|c| c.satisfies_hard_constraints(profile)).collect();
        if hard.is_empty() {
            return Err(PlacementError::NoEligibleSubstrate {
                eligible: profile.eligible_substrates.clone(),
                min_cpus: profile.min_cpus,
                min_memory_mb: profile.min_memory_mb,
                required_region: profile.required_region.clone(),
            });
        }

        // (2) Budget filter. Distinguish "eligible but all over budget" from
        //     "nothing eligible" so the caller gets an actionable error.
        let affordable: Vec<&SubstrateCandidate> =
            hard.iter().copied().filter(|c| budget.admits(c.hourly_cost_usd)).collect();
        if affordable.is_empty() {
            let cheapest = hard.iter().map(|c| c.hourly_cost_usd).fold(f64::INFINITY, f64::min);
            return Err(PlacementError::OverBudget {
                candidate_count: hard.len(),
                cheapest_usd: cheapest,
                remaining_usd: budget.remaining_hourly_budget_usd,
            });
        }

        // (3) Rank. `min_by` with a total ordering over the preference tuple.
        let chosen = affordable
            .into_iter()
            .min_by(|a, b| Self::preference_key(a, profile).cmp(&Self::preference_key(b, profile)))
            .expect("affordable is non-empty");

        Ok(PlacementDecision {
            cloud_id: chosen.cloud_id.clone(),
            instance_type: chosen.instance_type.clone(),
            region: chosen.region.clone(),
            hourly_cost_usd: chosen.hourly_cost_usd,
            starting_point_cached: chosen.caches_starting_point,
            starting_point_id: profile.starting_point_id.clone(),
        })
    }

    /// Build the comparison key for a candidate. The natural `Ord` of the
    /// returned tuple encodes the preference (smaller = more preferred):
    ///
    /// * `0` if the starting-point is cached, `1` otherwise — cached wins.
    /// * `hourly_cost_usd` bit-encoded so floats sort by value — cheaper wins.
    /// * `0` if the candidate is in the preferred region, `1` otherwise.
    /// * `(cloud_id, instance_type)` for a deterministic final tie-break.
    fn preference_key<'a>(
        c: &'a SubstrateCandidate,
        profile: &SessionProfile,
    ) -> (u8, OrderedF64, u8, &'a str, &'a str) {
        let locality_rank = if c.caches_starting_point { 0 } else { 1 };
        let region_rank = match &profile.preferred_region {
            Some(r) if &c.region == r => 0,
            _ => 1,
        };
        (
            locality_rank,
            OrderedF64(c.hourly_cost_usd),
            region_rank,
            c.cloud_id.as_str(),
            c.instance_type.as_str(),
        )
    }
}

/// A total-ordering wrapper over `f64` for use in the preference tuple. NaN is
/// treated as the largest value (least preferred) so a malformed cost never
/// wins placement, and never panics in the comparator.
#[derive(Debug, Clone, Copy, PartialEq)]
struct OrderedF64(f64);

impl Eq for OrderedF64 {}

impl PartialOrd for OrderedF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // total_cmp gives a total order over all f64 including NaN; NaN sorts
        // after every real number, i.e. least preferred.
        self.0.total_cmp(&other.0)
    }
}

/// Convenience builder used by the launch path to assemble the per-tenant
/// budget + a `BTreeMap` of the lease attributes the placement contributes.
/// Kept here so the wiring side stays small.
pub fn placement_lease_attributes(decision: &PlacementDecision) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("ah-placement-cloud".to_string(), decision.cloud_id.clone());
    m.insert(
        "ah-placement-instance-type".to_string(),
        decision.instance_type.clone(),
    );
    m.insert("ah-placement-region".to_string(), decision.region.clone());
    m.insert(
        "ah-placement-starting-point-cached".to_string(),
        decision.starting_point_cached.to_string(),
    );
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> SessionProfile {
        SessionProfile {
            repo_url: "https://example.com/acme/widgets.git".to_string(),
            starting_point_id: "sp-deadbeef".to_string(),
            min_cpus: 2,
            min_memory_mb: 4096,
            eligible_substrates: vec!["aws-ec2".to_string(), "gcp-compute".to_string()],
            required_region: None,
            preferred_region: None,
        }
    }

    fn candidate(cloud: &str, cached: bool, cost: f64) -> SubstrateCandidate {
        SubstrateCandidate {
            cloud_id: cloud.to_string(),
            instance_type: format!("{cloud}-std"),
            region: "us-east-1".to_string(),
            cpus: 4,
            memory_mb: 8192,
            hourly_cost_usd: cost,
            caches_starting_point: cached,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn prefers_cached_over_cheaper_uncached() {
        // The cached candidate is MORE expensive but must still win — locality
        // dominates cost.
        let cands = vec![
            candidate("gcp-compute", false, 0.10),
            candidate("aws-ec2", true, 0.50),
        ];
        let decision = PlacementPolicy::new()
            .choose(&profile(), &cands, TenantBudget::unlimited())
            .expect("placement should succeed");
        assert_eq!(decision.cloud_id, "aws-ec2");
        assert!(decision.starting_point_cached);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn falls_back_to_cheapest_when_none_cached() {
        let cands = vec![
            candidate("aws-ec2", false, 0.50),
            candidate("gcp-compute", false, 0.10),
        ];
        let decision = PlacementPolicy::new()
            .choose(&profile(), &cands, TenantBudget::unlimited())
            .expect("placement should succeed");
        assert_eq!(decision.cloud_id, "gcp-compute");
        assert!(!decision.starting_point_cached);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn budget_excludes_cached_candidate() {
        // The cached candidate is over budget; the policy must fall back to the
        // affordable (uncached) one rather than overspend.
        let cands = vec![
            candidate("aws-ec2", true, 1.00),
            candidate("gcp-compute", false, 0.10),
        ];
        let decision = PlacementPolicy::new()
            .choose(&profile(), &cands, TenantBudget::with_remaining(0.20))
            .expect("placement should succeed within budget");
        assert_eq!(decision.cloud_id, "gcp-compute");
        assert!(!decision.starting_point_cached);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn all_over_budget_is_an_error_not_an_overspend() {
        let cands = vec![
            candidate("aws-ec2", true, 1.00),
            candidate("gcp-compute", false, 0.90),
        ];
        let err = PlacementPolicy::new()
            .choose(&profile(), &cands, TenantBudget::with_remaining(0.20))
            .expect_err("should fail rather than overspend");
        match err {
            PlacementError::OverBudget {
                candidate_count,
                cheapest_usd,
                ..
            } => {
                assert_eq!(candidate_count, 2);
                assert!((cheapest_usd - 0.90).abs() < 1e-9);
            }
            other => panic!("expected OverBudget, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ineligible_cloud_is_filtered() {
        let cands = vec![candidate("azure-vm", true, 0.10)];
        let err = PlacementPolicy::new()
            .choose(&profile(), &cands, TenantBudget::unlimited())
            .expect_err("azure-vm not eligible");
        assert!(matches!(err, PlacementError::NoEligibleSubstrate { .. }));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn undersized_instance_is_filtered() {
        let mut small = candidate("aws-ec2", true, 0.10);
        small.cpus = 1; // below min_cpus = 2
        let err = PlacementPolicy::new()
            .choose(&profile(), &[small], TenantBudget::unlimited())
            .expect_err("undersized instance is ineligible");
        assert!(matches!(err, PlacementError::NoEligibleSubstrate { .. }));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn required_region_is_a_hard_filter() {
        let mut p = profile();
        p.required_region = Some("eu-west-1".to_string());
        let cands = vec![candidate("aws-ec2", true, 0.10)]; // region us-east-1
        let err = PlacementPolicy::new()
            .choose(&p, &cands, TenantBudget::unlimited())
            .expect_err("wrong region is ineligible");
        assert!(matches!(err, PlacementError::NoEligibleSubstrate { .. }));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn preferred_region_breaks_ties() {
        let mut p = profile();
        p.preferred_region = Some("eu-west-1".to_string());
        let mut here = candidate("aws-ec2", false, 0.10);
        here.region = "eu-west-1".to_string();
        let there = candidate("gcp-compute", false, 0.10); // us-east-1, same cost
        let decision = PlacementPolicy::new()
            .choose(&p, &[there, here], TenantBudget::unlimited())
            .expect("placement should succeed");
        assert_eq!(decision.region, "eu-west-1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decision_serializes_to_lease_attributes() {
        let cands = vec![candidate("aws-ec2", true, 0.50)];
        let decision = PlacementPolicy::new()
            .choose(&profile(), &cands, TenantBudget::unlimited())
            .unwrap();
        let json = decision.to_attributes_json();
        assert_eq!(json["placement"]["cloud_id"], "aws-ec2");
        assert_eq!(json["placement"]["starting_point_cached"], true);
        let attrs = placement_lease_attributes(&decision);
        assert_eq!(
            attrs.get("ah-placement-cloud").map(String::as_str),
            Some("aws-ec2")
        );
        assert_eq!(
            attrs.get("ah-placement-starting-point-cached").map(String::as_str),
            Some("true")
        );
    }
}
