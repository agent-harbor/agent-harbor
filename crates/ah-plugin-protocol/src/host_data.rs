// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `data.read` capability: scoped, tenant-safe reads of the `ah-analytics`
//! rollup + event stream (X2).
//!
//! A plugin subscribes (`data/subscribe`) or one-shot-queries (`data/query`) the
//! analytics substrate. Every read is resolved against **the viewer's tenant** and
//! **the container's current scope + time range** (Plugin-Framework.md §"Host
//! Capabilities" / §"Data isolation"). The substrate is partitioned by tenant, so
//! a read for tenant A resolves tenant A's store and *only* tenant A's store —
//! another tenant's bytes are never in scope to begin with.
//!
//! The [`AnalyticsRollup`] snapshot is the deterministic, serializable form of a
//! rolled-up [`AnalyticsStore`] — the "golden `AnalyticsRollup`" of the T1 data-
//! processing golden. Its ordering is fully pinned (scope, metric, bucket,
//! timestamp) so a byte-exact golden is stable across runs.

use crate::capabilities::{
    CallContext, Capability, CapabilityBroker, CapabilityError, ScopeKind, TenantId,
};
use crate::messages::{DataQueryParams, DataSampleParams, DataSamplePoint, DataSubscribeParams};
use ah_analytics::store::{AnalyticsStore, Metric, Scope};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A deterministic, serializable counter row in an [`AnalyticsRollup`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RollupCounter {
    pub scope_tier: String,
    pub scope_id: String,
    pub metric: String,
    pub bucket: String,
    pub value: u64,
}

/// A deterministic, serializable sample row in an [`AnalyticsRollup`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RollupSample {
    pub scope_tier: String,
    pub scope_id: String,
    pub metric: String,
    pub bucket: String,
    pub timestamp: u64,
    pub value: f64,
}

/// A byte-exact, sorted snapshot of a rolled-up analytics store. This is the
/// golden packet the T1 data-processing test pins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalyticsRollup {
    pub counters: Vec<RollupCounter>,
    pub samples: Vec<RollupSample>,
}

fn scope_parts(scope: &Scope) -> (String, String) {
    (scope.tier().to_string(), scope.identifier().to_string())
}

impl AnalyticsRollup {
    /// Snapshot a store into a fully-ordered rollup. Counters are sorted by
    /// (tier, id, metric, bucket); samples by (tier, id, metric, timestamp,
    /// bucket) — a total order, so the serialization is deterministic.
    pub fn from_store(store: &AnalyticsStore) -> Self {
        let mut counters: Vec<RollupCounter> = store
            .counters()
            .map(|c| {
                let (scope_tier, scope_id) = scope_parts(&c.scope);
                RollupCounter {
                    scope_tier,
                    scope_id,
                    metric: c.metric.sql_key().to_string(),
                    bucket: c.bucket,
                    value: c.value,
                }
            })
            .collect();
        counters.sort_by(|a, b| {
            (&a.scope_tier, &a.scope_id, &a.metric, &a.bucket).cmp(&(
                &b.scope_tier,
                &b.scope_id,
                &b.metric,
                &b.bucket,
            ))
        });

        let mut samples: Vec<RollupSample> = store
            .samples()
            .map(|s| {
                let (scope_tier, scope_id) = scope_parts(&s.scope);
                RollupSample {
                    scope_tier,
                    scope_id,
                    metric: s.metric.sql_key().to_string(),
                    bucket: s.bucket.clone(),
                    timestamp: s.timestamp,
                    value: s.value,
                }
            })
            .collect();
        samples.sort_by(|a, b| {
            (
                &a.scope_tier,
                &a.scope_id,
                &a.metric,
                a.timestamp,
                &a.bucket,
            )
                .cmp(&(
                    &b.scope_tier,
                    &b.scope_id,
                    &b.metric,
                    b.timestamp,
                    &b.bucket,
                ))
        });

        AnalyticsRollup { counters, samples }
    }
}

/// Map a `sql_key` string back to a [`Metric`] for a scoped read. Unknown metric
/// keys select nothing (a plugin cannot invent a metric to read).
fn metric_from_key(key: &str) -> Option<Metric> {
    // Compare against every metric's stable sql_key.
    const ALL: &[Metric] = &[
        Metric::Tokens,
        Metric::ModelRequests,
        Metric::ContextOccupancy,
        Metric::AgentWaitMs,
        Metric::CpuTimeUs,
        Metric::IoBytes,
        Metric::IoWaitUs,
        Metric::NonIdleMs,
        Metric::TurnMs,
        Metric::IdleMs,
        Metric::HumanResponseMs,
        Metric::PreventedHalt,
    ];
    ALL.iter().find(|m| m.sql_key() == key).cloned()
}

/// The tenant-partitioned analytics substrate the host reads from on behalf of
/// plugins. Each tenant has its own rolled-up store; there is no shared store, so
/// a read can only ever touch one tenant's data.
#[derive(Debug, Default, Clone)]
pub struct TenantAnalytics {
    stores: BTreeMap<TenantId, AnalyticsStore>,
}

impl TenantAnalytics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Install a tenant's already-rolled-up store (session + project + global
    /// tiers, e.g. from [`ah_analytics::rollup::roll_up`]).
    pub fn insert(&mut self, tenant: TenantId, store: AnalyticsStore) {
        self.stores.insert(tenant, store);
    }

    /// The store for a tenant, if any.
    fn store(&self, tenant: &TenantId) -> Option<&AnalyticsStore> {
        self.stores.get(tenant)
    }

    /// Resolve the concrete [`Scope`] for a scope string + optional id.
    fn resolve_scope(scope: &str, id: Option<&str>) -> Option<Scope> {
        match ScopeKind::parse(scope)? {
            ScopeKind::Session => Some(Scope::Session(id.unwrap_or_default().to_string())),
            ScopeKind::Project => Some(Scope::Project(id.unwrap_or_default().to_string())),
            ScopeKind::Global => Some(Scope::Global),
        }
    }

    /// One-shot scoped rollup read (`data/query`). Authorizes `data.read` at the
    /// requested scope tab against the plugin's grants, then returns only the rows
    /// in the viewer's tenant, at the requested scope, for the requested metrics,
    /// within the time range.
    pub fn query(
        &self,
        broker: &CapabilityBroker,
        ctx: &CallContext,
        params: &DataQueryParams,
    ) -> Result<AnalyticsRollup, CapabilityError> {
        let scope_kind =
            ScopeKind::parse(&params.scope).ok_or_else(|| CapabilityError::NotGranted {
                plugin: ctx.plugin.clone(),
                capability: "data.read".to_string(),
            })?;
        broker.authorize(ctx, &Capability::DataRead(scope_kind))?;

        // `data.read` is tenant-scoped, so `authorize` denied any shared context:
        // a context reaching here always carries a tenant, and it resolves only
        // that tenant's partition of the substrate.
        let Some(tenant) = ctx.tenant() else {
            return Ok(AnalyticsRollup {
                counters: Vec::new(),
                samples: Vec::new(),
            });
        };
        let Some(store) = self.store(tenant) else {
            return Ok(AnalyticsRollup {
                counters: Vec::new(),
                samples: Vec::new(),
            });
        };
        let Some(scope) = Self::resolve_scope(&params.scope, params.id.as_deref()) else {
            return Ok(AnalyticsRollup {
                counters: Vec::new(),
                samples: Vec::new(),
            });
        };

        let want: Vec<Metric> = params.metrics.iter().filter_map(|k| metric_from_key(k)).collect();
        let want_metric = |m: &Metric| want.is_empty() || want.contains(m);

        let counters: Vec<RollupCounter> = store
            .counters()
            .filter(|c| c.scope == scope && want_metric(&c.metric))
            .map(|c| RollupCounter {
                scope_tier: scope.tier().to_string(),
                scope_id: scope.identifier().to_string(),
                metric: c.metric.sql_key().to_string(),
                bucket: c.bucket,
                value: c.value,
            })
            .collect();

        let mut rollup = AnalyticsRollup {
            counters,
            samples: Vec::new(),
        };
        // Re-order counters deterministically.
        rollup
            .counters
            .sort_by(|a, b| (&a.metric, &a.bucket).cmp(&(&b.metric, &b.bucket)));

        let mut samples: Vec<RollupSample> = store
            .samples()
            .filter(|s| s.scope == scope && want_metric(&s.metric))
            .filter(|s| in_range(s.timestamp, params.from, params.to))
            .map(|s| RollupSample {
                scope_tier: scope.tier().to_string(),
                scope_id: scope.identifier().to_string(),
                metric: s.metric.sql_key().to_string(),
                bucket: s.bucket.clone(),
                timestamp: s.timestamp,
                value: s.value,
            })
            .collect();
        samples.sort_by(|a, b| {
            (&a.metric, a.timestamp, &a.bucket).cmp(&(&b.metric, b.timestamp, &b.bucket))
        });
        rollup.samples = samples;
        Ok(rollup)
    }

    /// Streamed sample read (`data/subscribe`). Returns the `data/sample` packet
    /// the core would stream to the host for this subscription, confined to the
    /// viewer's tenant + scope + range. Only time-series metrics stream as
    /// samples (counters are read via [`Self::query`]).
    pub fn subscribe(
        &self,
        broker: &CapabilityBroker,
        ctx: &CallContext,
        params: &DataSubscribeParams,
    ) -> Result<DataSampleParams, CapabilityError> {
        let scope_kind =
            ScopeKind::parse(&params.scope).ok_or_else(|| CapabilityError::NotGranted {
                plugin: ctx.plugin.clone(),
                capability: "data.read".to_string(),
            })?;
        broker.authorize(ctx, &Capability::DataRead(scope_kind))?;

        // Tenant-scoped: a shared context was already denied by `authorize`.
        let mut samples: Vec<DataSamplePoint> = Vec::new();
        if let (Some(store), Some(scope)) = (
            ctx.tenant().and_then(|t| self.store(t)),
            Self::resolve_scope(&params.scope, params.id.as_deref()),
        ) {
            let want: Vec<Metric> =
                params.metrics.iter().filter_map(|k| metric_from_key(k)).collect();
            let want_metric = |m: &Metric| want.is_empty() || want.contains(m);
            samples = store
                .samples()
                .filter(|s| s.scope == scope && want_metric(&s.metric))
                .filter(|s| in_range(s.timestamp, params.from, params.to))
                .map(|s| DataSamplePoint {
                    metric: s.metric.sql_key().to_string(),
                    bucket: s.bucket.clone(),
                    timestamp: s.timestamp,
                    value: s.value,
                })
                .collect();
            samples.sort_by(|a, b| {
                (&a.metric, a.timestamp, &a.bucket).cmp(&(&b.metric, b.timestamp, &b.bucket))
            });
        }

        Ok(DataSampleParams {
            contribution_id: params.contribution_id.clone(),
            scope: params.scope.clone(),
            samples,
            extra: Default::default(),
        })
    }
}

/// Whether `ts` falls within an optional inclusive `[from, to]` range.
fn in_range(ts: u64, from: Option<u64>, to: Option<u64>) -> bool {
    from.map(|f| ts >= f).unwrap_or(true) && to.map(|t| ts <= t).unwrap_or(true)
}
