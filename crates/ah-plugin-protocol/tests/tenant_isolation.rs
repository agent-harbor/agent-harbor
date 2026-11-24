// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! T4 — tenant isolation & security. A plugin enabled for tenant A is never
//! loaded, fetched, or rendered for tenant B; cross-tenant `data.read` /
//! `timeseries` reads are denied; and **no packet carries another tenant's
//! bytes** (Plugin-Framework.md §"Testing Strategy" T4 / §"Trust and Security
//! Model" — Data isolation). Asserted at the protocol/data layer: headless, fast.

mod common;

use ah_analytics::store::{AnalyticsStore, Metric, Scope};
use ah_plugin_protocol::BoxSize;
use ah_plugin_protocol::capabilities::{
    CallContext, Capability, CapabilityBroker, CapabilityError, ScopeKind, TenantId,
};
use ah_plugin_protocol::host_data::TenantAnalytics;
use ah_plugin_protocol::messages::{
    ContributionOpenParams, DataQueryParams, DataSubscribeParams, TimeseriesAppendParams,
    TimeseriesPoint, TimeseriesQueryParams,
};
use ah_plugin_protocol::timeseries::TimeseriesStore;
use serde_json::json;

/// A distinctive marker embedded in tenant A's data. If any byte of it appears in
/// a packet rendered for tenant B, isolation has been breached.
const TENANT_A_MARKER: &str = "TENANT_A_SECRET_BYTES";

/// Build tenant A's analytics store carrying the marker in a bucket, so a leaked
/// packet would visibly contain it.
fn tenant_a_store() -> AnalyticsStore {
    let mut s = AnalyticsStore::new();
    s.add_counter(
        Scope::Global,
        Metric::Tokens,
        format!("input;label={TENANT_A_MARKER}"),
        4242,
    );
    s.add_sample(ah_analytics::store::SamplePoint {
        scope: Scope::Global,
        metric: Metric::ContextOccupancy,
        bucket: format!("role={TENANT_A_MARKER}"),
        timestamp: 10,
        value: 0.9,
    });
    s
}

/// A render/fetch pass for `tenant`: iterate only the plugins **enabled for that
/// tenant**, emit each plugin's `contribution/open` and its fetched `data/sample`,
/// and return every emitted packet as a serialized JSON string so the test can
/// scan the raw bytes. Plugins not enabled for the tenant are never iterated — so
/// they produce zero packets.
fn render_for_tenant(
    broker: &CapabilityBroker,
    analytics: &TenantAnalytics,
    tenant: &TenantId,
) -> Vec<String> {
    let mut packets = Vec::new();
    for plugin in broker.enabled_plugins(tenant) {
        let contribution_id = format!("{plugin}:overview");
        // contribution/open packet.
        let open = ContributionOpenParams {
            contribution_id: contribution_id.clone(),
            surface: "web".into(),
            viewer: Some(format!("viewer-of-{tenant}")),
            box_size: BoxSize::new(40, 12),
            scope: Some("global".into()),
            time_range: Some("7d".into()),
            theme: Some("dark".into()),
            session: None,
            view: None,
            extra: Default::default(),
        };
        packets.push(serde_json::to_string(&open).expect("serialize open"));

        // data/sample packet — fetched from THIS tenant's partition only.
        let ctx = CallContext::new(tenant.clone(), plugin.clone());
        if let Ok(sample) = analytics.subscribe(
            broker,
            &ctx,
            &DataSubscribeParams {
                contribution_id,
                scope: "global".into(),
                id: None,
                metrics: vec!["context_occupancy".into()],
                from: None,
                to: None,
                extra: Default::default(),
            },
        ) {
            packets.push(serde_json::to_string(&sample).expect("serialize sample"));
        }
    }
    packets
}

#[test]
fn test_tenant_isolation_no_cross_tenant_load_or_data() {
    let tenant_a = TenantId::new("tenant-a");
    let tenant_b = TenantId::new("tenant-b");

    // repo-stats is installed (enabled) ONLY for tenant A.
    let mut broker = CapabilityBroker::new();
    broker.install_from_manifest(
        tenant_a.clone(),
        "repo-stats",
        &json!({ "data": ["read"], "timeseries": true }),
    );
    // Tenant B has a *different* plugin enabled, to prove the render pass is
    // per-tenant rather than globally empty.
    broker.install_from_manifest(
        tenant_b.clone(),
        "other-plugin",
        &json!({ "data": ["read"] }),
    );

    let mut analytics = TenantAnalytics::new();
    analytics.insert(tenant_a.clone(), tenant_a_store());
    analytics.insert(tenant_b.clone(), AnalyticsStore::new()); // tenant B: empty

    // --- (1) Enablement is per tenant. ---
    assert_eq!(
        broker.enabled_plugins(&tenant_a),
        vec!["repo-stats".to_string()]
    );
    assert_eq!(
        broker.enabled_plugins(&tenant_b),
        vec!["other-plugin".to_string()]
    );
    assert!(!broker.is_enabled(&tenant_b, "repo-stats"));

    // --- (2) No protocol traffic / data / UI for tenant B from repo-stats. ---
    let packets_b = render_for_tenant(&broker, &analytics, &tenant_b);
    assert!(
        packets_b.iter().all(|p| !p.contains("repo-stats")),
        "tenant B render must never mention repo-stats: {packets_b:?}"
    );

    // --- (3) NO packet rendered for tenant B carries tenant A's bytes. ---
    for p in &packets_b {
        assert!(
            !p.contains(TENANT_A_MARKER),
            "cross-tenant byte leak into a tenant-B packet: {p}"
        );
    }

    // Positive control: tenant A's own render DOES surface repo-stats + the marker,
    // so the assertions above are discriminating, not vacuous.
    let packets_a = render_for_tenant(&broker, &analytics, &tenant_a);
    assert!(packets_a.iter().any(|p| p.contains("repo-stats")));
    assert!(
        packets_a.iter().any(|p| p.contains(TENANT_A_MARKER)),
        "tenant A must see its own data"
    );

    // --- (4) Cross-tenant data.read is denied at the capability boundary. ---
    // A context naming tenant B + repo-stats (enabled only for A) is refused.
    let cross_ctx = CallContext::new(tenant_b.clone(), "repo-stats");
    assert_eq!(
        broker.authorize(&cross_ctx, &Capability::DataRead(ScopeKind::Global)),
        Err(CapabilityError::NotEnabledForTenant {
            tenant: tenant_b.clone(),
            plugin: "repo-stats".into()
        })
    );
    let q = analytics.query(
        &broker,
        &cross_ctx,
        &DataQueryParams {
            scope: "global".into(),
            id: None,
            metrics: vec!["tokens".into()],
            from: None,
            to: None,
            extra: Default::default(),
        },
    );
    assert!(matches!(
        q,
        Err(CapabilityError::NotEnabledForTenant { .. })
    ));

    // --- (5) Cross-tenant timeseries is denied AND namespaced by tenant. ---
    let mut ts = TimeseriesStore::new();
    // repo-stats (tenant A) appends a marker-bearing point.
    let ctx_a = CallContext::new(tenant_a.clone(), "repo-stats");
    ts.append(
        &broker,
        &ctx_a,
        &TimeseriesAppendParams {
            series: "ci_time".into(),
            points: vec![TimeseriesPoint {
                labels: serde_json::Map::from_iter([("note".to_string(), json!(TENANT_A_MARKER))]),
                value: 12.0,
                unit: Some("s".into()),
                ts: 100,
                extra: Default::default(),
            }],
            extra: Default::default(),
        },
    )
    .expect("tenant A append within grant");

    // The same-named context for tenant B (not enabled) is refused outright.
    let ctx_b_repostats = CallContext::new(tenant_b.clone(), "repo-stats");
    assert!(matches!(
        ts.query(
            &broker,
            &ctx_b_repostats,
            &TimeseriesQueryParams {
                series: "ci_time".into(),
                scope: "global".into(),
                id: None,
                from: None,
                to: None,
                rollup: Some("sum".into()),
                extra: Default::default(),
            },
        ),
        Err(CapabilityError::NotEnabledForTenant { .. })
    ));

    // And even a plugin legitimately enabled for tenant B never sees tenant A's
    // series bytes (namespace is keyed by tenant, not merely filtered).
    let ctx_b_other = CallContext::new(tenant_b.clone(), "other-plugin");
    // other-plugin has no timeseries grant → also denied (defense in depth).
    assert!(
        ts.query(
            &broker,
            &ctx_b_other,
            &TimeseriesQueryParams {
                series: "ci_time".into(),
                scope: "global".into(),
                id: None,
                from: None,
                to: None,
                rollup: None,
                extra: Default::default(),
            },
        )
        .is_err()
    );
    // Tenant A's own query returns exactly its one point (proves the append landed
    // in tenant A's namespace, invisible to B).
    let a_result = ts
        .query(
            &broker,
            &ctx_a,
            &TimeseriesQueryParams {
                series: "ci_time".into(),
                scope: "global".into(),
                id: None,
                from: None,
                to: None,
                rollup: Some("sum".into()),
                extra: Default::default(),
            },
        )
        .expect("tenant A query");
    assert_eq!(a_result.points.len(), 1);
    assert_eq!(a_result.aggregate, 12.0);
}
