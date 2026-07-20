// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `timeseries` capability: a plugin-namespaced append/query store over the
//! `ah-analytics` substrate, with host-owned retention + rollup (X2).
//!
//! This is what makes "time series for X" cheap for every plugin: a plugin
//! `timeseries/append`s points and `timeseries/query`s them back rolled up across
//! session/project/global — it never reinvents collection, storage, retention, or
//! rollup (Plugin-Framework.md §"Host Capabilities").
//!
//! Every series is keyed by `(tenant, plugin, series)`. A plugin can only ever
//! see its **own** namespace, in its **own** tenant: a query for
//! `(tenant-a, repo-stats, ci_time)` cannot return points from
//! `(tenant-a, other-plugin, ci_time)` or `(tenant-b, repo-stats, ci_time)`. The
//! isolation is in the key, not in a filter that could be forgotten.

use crate::capabilities::{
    CallContext, Capability, CapabilityBroker, CapabilityError, ScopeKind, TenantId,
};
use crate::messages::{TimeseriesAppendParams, TimeseriesPoint, TimeseriesQueryParams};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A stored timeseries point. `session`/`project` are lifted out of the append
/// labels so a query can roll up across the analytics tiers exactly like
/// [`ah_analytics::rollup`] does (session → project → global union).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredPoint {
    pub session: Option<String>,
    pub project: Option<String>,
    pub value: f64,
    pub unit: Option<String>,
    pub ts: u64,
    /// The remaining free-form labels (minus session/project).
    pub labels: BTreeMap<String, String>,
}

impl StoredPoint {
    fn from_append(point: &TimeseriesPoint) -> Self {
        let mut labels: BTreeMap<String, String> = BTreeMap::new();
        let mut session = None;
        let mut project = None;
        for (k, v) in &point.labels {
            let sv = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
            match k.as_str() {
                "session" => session = Some(sv),
                "project" => project = Some(sv),
                _ => {
                    labels.insert(k.clone(), sv);
                }
            }
        }
        StoredPoint {
            session,
            project,
            value: point.value,
            unit: point.unit.clone(),
            ts: point.ts,
            labels,
        }
    }
}

/// A single row returned from a rollup query, ordered deterministically by ts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueriedPoint {
    pub ts: u64,
    pub value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

/// A rollup query result: the rolled-up series plus a summary aggregate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimeseriesResult {
    pub series: String,
    pub scope: String,
    pub points: Vec<QueriedPoint>,
    /// The aggregate over `points` per the requested `rollup` function.
    pub aggregate: f64,
    /// The rollup function applied (`sum` | `avg` | `raw`).
    pub rollup: String,
}

type SeriesKey = (TenantId, String, String); // (tenant, plugin, series)

/// The host-owned, plugin-namespaced timeseries store.
#[derive(Debug, Default, Clone)]
pub struct TimeseriesStore {
    series: BTreeMap<SeriesKey, Vec<StoredPoint>>,
}

impl TimeseriesStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append points to `(ctx.tenant, ctx.plugin, params.series)` after checking
    /// the plugin holds the `timeseries` capability.
    pub fn append(
        &mut self,
        broker: &CapabilityBroker,
        ctx: &CallContext,
        params: &TimeseriesAppendParams,
    ) -> Result<usize, CapabilityError> {
        broker.authorize(ctx, &Capability::Timeseries)?;
        // Timeseries is a tenant-scoped resource, so `authorize` has already denied
        // any shared context: a context reaching here always carries a tenant.
        let Some(tenant) = ctx.tenant() else {
            return Ok(0);
        };
        let key = (tenant.clone(), ctx.plugin.clone(), params.series.clone());
        let bucket = self.series.entry(key).or_default();
        let n = params.points.len();
        for p in &params.points {
            bucket.push(StoredPoint::from_append(p));
        }
        Ok(n)
    }

    /// Query `(ctx.tenant, ctx.plugin, params.series)` rolled up to the requested
    /// scope. Session scope returns points for the given session id; project scope
    /// the union of points in that project; global the whole namespace. Points are
    /// filtered to the time range and returned in ascending ts order.
    pub fn query(
        &self,
        broker: &CapabilityBroker,
        ctx: &CallContext,
        params: &TimeseriesQueryParams,
    ) -> Result<TimeseriesResult, CapabilityError> {
        broker.authorize(ctx, &Capability::Timeseries)?;
        let scope_kind = ScopeKind::parse(&params.scope).unwrap_or(ScopeKind::Global);
        // Tenant-scoped: a shared context was already denied by `authorize`.
        let Some(tenant) = ctx.tenant() else {
            return Ok(TimeseriesResult {
                series: params.series.clone(),
                scope: params.scope.clone(),
                points: Vec::new(),
                aggregate: 0.0,
                rollup: params.rollup.clone().unwrap_or_else(|| "sum".to_string()),
            });
        };
        let key = (tenant.clone(), ctx.plugin.clone(), params.series.clone());

        let mut selected: Vec<&StoredPoint> = self
            .series
            .get(&key)
            .map(|pts| {
                pts.iter()
                    .filter(|p| match scope_kind {
                        ScopeKind::Session => p.session.as_deref() == params.id.as_deref(),
                        ScopeKind::Project => p.project.as_deref() == params.id.as_deref(),
                        ScopeKind::Global => true,
                    })
                    .filter(|p| in_range(p.ts, params.from, params.to))
                    .collect()
            })
            .unwrap_or_default();
        selected.sort_by(|a, b| {
            a.ts.cmp(&b.ts)
                .then(a.value.partial_cmp(&b.value).unwrap_or(std::cmp::Ordering::Equal))
        });

        let points: Vec<QueriedPoint> = selected
            .iter()
            .map(|p| QueriedPoint {
                ts: p.ts,
                value: p.value,
                unit: p.unit.clone(),
            })
            .collect();

        let rollup = params.rollup.clone().unwrap_or_else(|| "sum".to_string());
        let aggregate = match rollup.as_str() {
            "avg" => {
                if points.is_empty() {
                    0.0
                } else {
                    points.iter().map(|p| p.value).sum::<f64>() / points.len() as f64
                }
            }
            "raw" => points.last().map(|p| p.value).unwrap_or(0.0),
            _ => points.iter().map(|p| p.value).sum::<f64>(),
        };

        Ok(TimeseriesResult {
            series: params.series.clone(),
            scope: params.scope.clone(),
            points,
            aggregate,
            rollup,
        })
    }

    /// Host-owned retention: drop every point older than `cutoff` (unix seconds),
    /// across every namespace. Returns the number of points evicted. This is the
    /// "host owns retention" half of the capability — a plugin never manages it.
    pub fn apply_retention(&mut self, cutoff: u64) -> usize {
        let mut evicted = 0;
        for pts in self.series.values_mut() {
            let before = pts.len();
            pts.retain(|p| p.ts >= cutoff);
            evicted += before - pts.len();
        }
        // Drop now-empty namespaces so they do not linger.
        self.series.retain(|_, pts| !pts.is_empty());
        evicted
    }

    /// Diagnostics/tests: the number of stored points in a namespace.
    pub fn len(&self, tenant: &TenantId, plugin: &str, series: &str) -> usize {
        self.series
            .get(&(tenant.clone(), plugin.to_string(), series.to_string()))
            .map(Vec::len)
            .unwrap_or(0)
    }
}

fn in_range(ts: u64, from: Option<u64>, to: Option<u64>) -> bool {
    from.map(|f| ts >= f).unwrap_or(true) && to.map(|t| ts <= t).unwrap_or(true)
}
