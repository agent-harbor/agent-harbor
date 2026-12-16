// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet balance's Prometheus metrics (`specs/Fleet-Balance/Balance-Model.md`,
//! Interfaces, Metrics, and its choices of 2026-12-13; milestone FBAL-M4),
//! in the hub's registry ([`ah_hub_metrics::hub`]), which the hub serves on
//! its `--metrics-listen`:
//!
//! - `ah_fleet_balance_sessions{pool,resource}`: each pool's supplies, the
//!   operator's included; an unknown supply has no series (absent =
//!   unknown, the choice of 2026-12-15), even when it was known before;
//! - `ah_fleet_balance_binding{pool,resource}`: 1 for each resource the
//!   pool's reported state names, else 0;
//! - `ah_fleet_balance_waiting_on_operator{pool}`: the pool's waiting work,
//!   all kinds together;
//! - `ah_fleet_quota_expired_session_hours_total{provider,plan}`: the
//!   `quota_expired` waste of the balance history, by the account's agent
//!   and plan tier (`unknown` without one).
//!
//! The gauges are reset before each snapshot is written, so a pool that
//! disappears reads 0 (the choice of 2026-12-13); a supply that becomes
//! unknown loses its series instead. Only a single-user server exports them: the series
//! carry no organization, so on a multi-tenant hub two organizations' pools
//! would share them. A per-user daemon has no metrics listener, so what it
//! sets is never served.

use std::collections::BTreeMap;

use ah_fleet_balance::state::{Resource, binding_resources};
use ah_hub_metrics::hub;
use ah_local_db::{AccountLimitStore, Database, FleetBalanceHistory};
use ah_rest_api_contract::fleet_balance::FleetBalanceSnapshot;

use super::history::QUOTA_EXPIRED;
use crate::config::DeploymentMode;

/// The `resource` label of `resource`.
fn resource_label(resource: Resource) -> &'static str {
    match resource {
        Resource::Backlog => "backlog",
        Resource::Compute => "compute",
        Resource::Inference => "inference",
        Resource::Operator => "operator",
    }
}

/// Whether a server in `mode` exports the fleet balance metrics.
pub fn exports(mode: DeploymentMode) -> bool {
    mode == DeploymentMode::SingleUser
}

/// Writes `snapshot` into the balance gauges, after resetting them, and
/// removes the series of each supply it does not know; `false` (and nothing
/// written) on a server that does not export them.
pub fn export_snapshot(mode: DeploymentMode, snapshot: &FleetBalanceSnapshot) -> bool {
    if !exports(mode) {
        return false;
    }
    let metrics = hub();
    metrics.fleet_balance_sessions.reset();
    metrics.fleet_balance_binding.reset();
    metrics.fleet_balance_waiting_on_operator.reset();
    for pool in &snapshot.pools {
        let name = pool.pool.as_str();
        for (resource, supply) in [
            (Resource::Backlog, pool.backlog),
            (Resource::Compute, Some(pool.compute)),
            (Resource::Inference, Some(pool.inference)),
            (Resource::Operator, pool.operator),
        ] {
            let labels = [name, resource_label(resource)];
            match supply {
                Some(supply) => metrics.fleet_balance_sessions.with(&labels).set(supply),
                // Absent = unknown (2026-12-15): the reset left a supply
                // known before at 0, which reads as no capacity.
                None => {
                    metrics.fleet_balance_sessions.remove(&labels);
                }
            }
        }
        let binding = binding_resources(pool.state);
        for resource in [
            Resource::Backlog,
            Resource::Compute,
            Resource::Inference,
            Resource::Operator,
        ] {
            let value = if binding.contains(&resource) {
                1.0
            } else {
                0.0
            };
            metrics.fleet_balance_binding.with(&[name, resource_label(resource)]).set(value);
        }
        let waiting = &pool.waiting_on_operator;
        let total =
            waiting.specs + waiting.plans + waiting.initiatives + waiting.inbox + waiting.issues;
        metrics.fleet_balance_waiting_on_operator.with(&[name]).set(f64::from(total));
    }
    true
}

/// Raises `ah_fleet_quota_expired_session_hours_total` to `org_id`'s stored
/// `quota_expired` totals by provider and plan; `false` (and nothing
/// written) on a server that does not export the metrics. A total that
/// shrinks as old events are pruned leaves the counter where it is: a
/// counter never decreases while the process runs.
pub async fn export_quota_expired(
    mode: DeploymentMode,
    db: &Database,
    org_id: &str,
) -> anyhow::Result<bool> {
    if !exports(mode) {
        return Ok(false);
    }
    let mut plans: BTreeMap<String, String> = BTreeMap::new();
    for facts in AccountLimitStore::new(db.pool()).credential_facts(org_id, None).await? {
        if let Some(plan) = facts.plan_tier.filter(|plan| !plan.is_empty()) {
            plans.entry(facts.account_id).or_insert(plan);
        }
    }
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let waste = FleetBalanceHistory::waste(tx.as_mut(), org_id, "", "~").await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    let mut totals: BTreeMap<(String, String), f64> = BTreeMap::new();
    for event in waste.iter().filter(|event| event.kind == QUOTA_EXPIRED) {
        let provider = event
            .subject
            .split_once(':')
            .map_or(event.subject.as_str(), |(agent, _)| agent)
            .to_string();
        let plan = plans.get(&event.subject).cloned().unwrap_or_else(|| "unknown".to_string());
        *totals.entry((provider, plan)).or_insert(0.0) += event.amount;
    }
    for ((provider, plan), total) in totals {
        hub()
            .fleet_quota_expired_session_hours_total
            .with(&[&provider, &plan])
            .raise_to(total);
    }
    Ok(true)
}
