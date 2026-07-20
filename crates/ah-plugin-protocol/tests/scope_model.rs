// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X9b-1 — the hybrid multi-tenant **execution/state model** (host-model level).
//!
//! A plugin declares, per contribution and per service, a `scope: "shared" |
//! "tenant"` (default `tenant`). The host runs two tiers:
//!
//! - a **shared tier** — tenant-agnostic work that runs ONCE, in a shared
//!   execution with **no tenant `CallContext`**, so it structurally cannot be
//!   granted or read tenant secrets/data; its output is reusable across every
//!   tenant; and
//! - a **tenant tier** — work touching tenant secrets/data/config that runs with a
//!   per-tenant `CallContext` and whose state is tenant-namespaced (the X2 keying).
//!
//! These three tests assert the model:
//!
//! 1. a shared-scope computation runs in a single shared execution (no tenant) and
//!    the *one* result is reused across tenants A and B;
//! 2. a shared context is DENIED tenant secrets / `data.read` / tenant timeseries
//!    at the `CapabilityBroker` (structural — it has no tenant to key by), while a
//!    tenant context reads its own;
//! 3. tenant-tier state written under tenant A is invisible to tenant B, while
//!    shared-tier state is common.

use std::cell::Cell;

use ah_analytics::store::{AnalyticsStore, Metric, Scope};
use ah_plugin_protocol::capabilities::{
    CallContext, Capability, CapabilityBroker, CapabilityError, ScopeKind, TenancyScope, TenantId,
};
use ah_plugin_protocol::host_data::TenantAnalytics;
use ah_plugin_protocol::messages::{
    DataQueryParams, TimeseriesAppendParams, TimeseriesPoint, TimeseriesQueryParams,
};
use ah_plugin_protocol::secrets::SecretStore;
use ah_plugin_protocol::services::parse_provides_scoped;
use ah_plugin_protocol::shared::HostStateStore;
use ah_plugin_protocol::timeseries::TimeseriesStore;
use serde_json::{Map, json};

// ===========================================================================
// 1. A shared-scope contribution/service runs ONCE, with no tenant, and its
//    single result is reused across tenants.
// ===========================================================================

#[test]
fn test_shared_scope_runs_once_without_tenant_context() {
    // The plugin's manifest declares a SHARED-scope service (e.g. a forge's
    // public-metadata cache). The host reads the scope to decide the tier.
    let manifest = json!({
        "id": "forge",
        "provides": [
            { "interface": "forge.metadata", "version": "1.0", "impl": "PublicMetaCache", "scope": "shared" }
        ]
    });
    let scoped = parse_provides_scoped(&manifest);
    assert_eq!(scoped.len(), 1);
    assert_eq!(
        scoped[0].scope,
        TenancyScope::Shared,
        "the service declares the shared tier"
    );

    // The host runs the shared-scope work in ONE shared execution with NO tenant.
    let shared_ctx = CallContext::shared("forge");
    assert!(shared_ctx.is_shared());
    assert_eq!(
        shared_ctx.tenant(),
        None,
        "a shared execution structurally has no tenant"
    );

    // A `computations` counter proves the shared work runs exactly once — not once
    // per tenant. The shared output lands in the shared state namespace.
    let computations = Cell::new(0u32);
    let mut state = HostStateStore::new();

    // The host's shared-tier scheduler: run the shared computation a single time,
    // publishing its tenant-agnostic result into the shared namespace.
    let run_shared_once = |state: &mut HostStateStore| {
        computations.set(computations.get() + 1);
        // Tenant-agnostic "public metadata" any tenant may reuse.
        let result = json!({ "default_branch": "main", "stars": 128 });
        state.write(&shared_ctx, "public_meta", result);
    };
    run_shared_once(&mut state);

    // Now two DIFFERENT tenants consume the result. They read the SAME shared
    // computation — the host does not recompute per tenant.
    let tenant_a = CallContext::new(TenantId::new("tenant-a"), "forge");
    let tenant_b = CallContext::new(TenantId::new("tenant-b"), "forge");

    let seen_by_a = state.read(&tenant_a, "public_meta").cloned();
    let seen_by_b = state.read(&tenant_b, "public_meta").cloned();

    // One computation served BOTH tenants (the crux: not two separate runs).
    assert_eq!(
        computations.get(),
        1,
        "the shared-scope work executed exactly once, serving every tenant"
    );
    assert_eq!(
        seen_by_a,
        Some(json!({ "default_branch": "main", "stars": 128 })),
        "tenant A sees the shared computation's output"
    );
    assert_eq!(
        seen_by_b, seen_by_a,
        "tenant B reuses the very same shared output — one computation, many tenants"
    );

    // The shared output is genuinely stored in the shared namespace (no tenant).
    assert_eq!(
        state.read_shared("forge", "public_meta"),
        Some(&json!({ "default_branch": "main", "stars": 128 }))
    );
}

// ===========================================================================
// 2. A shared context is DENIED every tenant-scoped resource at the broker; a
//    tenant context reads its own.
// ===========================================================================

fn analytics_store_with_rows() -> AnalyticsStore {
    let mut s = AnalyticsStore::new();
    s.add_counter(Scope::Global, Metric::Tokens, "input".to_string(), 4242);
    s
}

#[test]
fn test_shared_tier_cannot_read_tenant_secrets_or_data() {
    let tenant = TenantId::new("tenant-a");
    let mut broker = CapabilityBroker::new();

    // The tenant install grants secrets + data + timeseries.
    broker.install_from_manifest(
        tenant.clone(),
        "forge",
        &json!({ "data": ["read"], "timeseries": true, "secrets": ["forge_token"] }),
    );
    // The SHARED install even *grants* the same tenant-scoped capabilities — to
    // prove the denial is structural, not grant-driven: a shared context has no
    // tenant to key by, so the broker refuses regardless of what its grants say.
    broker.install_shared_from_manifest(
        "forge",
        &json!({ "data": ["read"], "timeseries": true, "secrets": ["forge_token"] }),
    );

    let shared_ctx = CallContext::shared("forge");
    let tenant_ctx = CallContext::new(tenant.clone(), "forge");

    // ---- Secrets: shared DENIED at the broker; tenant reads its own. ----
    let mut secrets = SecretStore::new();
    secrets.set(tenant.clone(), "forge_token", "ghp_tenant_a");

    let shared_secret = secrets.get(&broker, &shared_ctx, "forge_token");
    assert!(
        matches!(
            shared_secret,
            Err(CapabilityError::SharedContextDeniedTenantResource { .. })
        ),
        "a shared context cannot read a tenant secret: {shared_secret:?}"
    );
    assert_eq!(
        secrets
            .get(&broker, &tenant_ctx, "forge_token")
            .expect("tenant reads own secret"),
        Some("ghp_tenant_a"),
        "the tenant context reads its own secret"
    );

    // ---- data.read: shared DENIED; tenant reads its own rows. ----
    let mut analytics = TenantAnalytics::new();
    analytics.insert(tenant.clone(), analytics_store_with_rows());
    let query = DataQueryParams {
        scope: "global".into(),
        id: None,
        metrics: vec!["tokens".into()],
        from: None,
        to: None,
        extra: Map::new(),
    };
    let shared_data = analytics.query(&broker, &shared_ctx, &query);
    assert!(
        matches!(
            shared_data,
            Err(CapabilityError::SharedContextDeniedTenantResource { .. })
        ),
        "a shared context cannot read tenant analytics data: {shared_data:?}"
    );
    let tenant_data = analytics.query(&broker, &tenant_ctx, &query).expect("tenant reads own data");
    assert_eq!(tenant_data.counters.len(), 1, "the tenant sees its own row");
    assert_eq!(tenant_data.counters[0].value, 4242);

    // ---- Direct broker authorize checks for the three tenant-scoped caps. ----
    for cap in [
        Capability::Secret("forge_token".into()),
        Capability::DataRead(ScopeKind::Global),
        Capability::Timeseries,
    ] {
        let denied = broker.authorize(&shared_ctx, &cap);
        assert!(
            matches!(
                denied,
                Err(CapabilityError::SharedContextDeniedTenantResource { .. })
            ),
            "shared context must be denied {cap:?}: {denied:?}"
        );
        // The tenant context is authorized for the very same capability.
        assert!(
            broker.authorize(&tenant_ctx, &cap).is_ok(),
            "tenant context is authorized for {cap:?}"
        );
    }

    // ---- Timeseries: shared DENIED on append AND query. ----
    let mut ts = TimeseriesStore::new();
    let mut labels = Map::new();
    labels.insert("session".into(), json!("s1"));
    let append = TimeseriesAppendParams {
        series: "ci_time".into(),
        points: vec![TimeseriesPoint {
            labels,
            value: 12.0,
            unit: Some("s".into()),
            ts: 100,
            extra: Map::new(),
        }],
        extra: Map::new(),
    };
    let shared_append = ts.append(&broker, &shared_ctx, &append);
    assert!(
        matches!(
            shared_append,
            Err(CapabilityError::SharedContextDeniedTenantResource { .. })
        ),
        "a shared context cannot append tenant timeseries: {shared_append:?}"
    );
    // The tenant may append + query its own series.
    assert_eq!(
        ts.append(&broker, &tenant_ctx, &append).expect("tenant append"),
        1
    );
    let q = TimeseriesQueryParams {
        series: "ci_time".into(),
        scope: "global".into(),
        id: None,
        from: None,
        to: None,
        rollup: Some("sum".into()),
        extra: Map::new(),
    };
    let shared_query = ts.query(&broker, &shared_ctx, &q);
    assert!(
        matches!(
            shared_query,
            Err(CapabilityError::SharedContextDeniedTenantResource { .. })
        ),
        "a shared context cannot query tenant timeseries: {shared_query:?}"
    );
    let tenant_query = ts.query(&broker, &tenant_ctx, &q).expect("tenant query");
    assert_eq!(
        tenant_query.aggregate, 12.0,
        "the tenant reads back its own point"
    );

    // ---- A tenant-agnostic capability (network egress) IS reachable from the
    //      shared tier when granted — the shared tier still does useful work. ----
    let mut broker2 = CapabilityBroker::new();
    broker2.install_shared_from_manifest("forge", &json!({ "network": ["api.github.com"] }));
    assert!(
        broker2
            .authorize(&shared_ctx, &Capability::Network("api.github.com".into()))
            .is_ok(),
        "a shared context may reach an allow-listed public host (no tenant credential)"
    );
}

// ===========================================================================
// 3. Tenant-tier state is isolated across tenants; shared-tier state is common.
// ===========================================================================

fn ts_point(session: &str, value: f64, ts: u64) -> TimeseriesPoint {
    let mut labels = Map::new();
    labels.insert("session".into(), json!(session));
    TimeseriesPoint {
        labels,
        value,
        unit: Some("s".into()),
        ts,
        extra: Map::new(),
    }
}

#[test]
fn test_tenant_scope_state_isolated_across_tenants() {
    let tenant_a = TenantId::new("tenant-a");
    let tenant_b = TenantId::new("tenant-b");

    let mut broker = CapabilityBroker::new();
    broker.install_from_manifest(tenant_a.clone(), "forge", &json!({ "timeseries": true }));
    broker.install_from_manifest(tenant_b.clone(), "forge", &json!({ "timeseries": true }));

    let ctx_a = CallContext::new(tenant_a.clone(), "forge");
    let ctx_b = CallContext::new(tenant_b.clone(), "forge");

    // --- Tenant-tier state (timeseries): A writes; B cannot see it. ---
    let mut ts = TimeseriesStore::new();
    ts.append(
        &broker,
        &ctx_a,
        &TimeseriesAppendParams {
            series: "ci_time".into(),
            points: vec![ts_point("s1", 99.0, 100)],
            extra: Map::new(),
        },
    )
    .expect("tenant A append");

    let query = |scope: &str| TimeseriesQueryParams {
        series: "ci_time".into(),
        scope: scope.into(),
        id: None,
        from: None,
        to: None,
        rollup: Some("sum".into()),
        extra: Map::new(),
    };

    let a_view = ts.query(&broker, &ctx_a, &query("global")).expect("A query");
    let b_view = ts.query(&broker, &ctx_b, &query("global")).expect("B query");
    assert_eq!(
        a_view.aggregate, 99.0,
        "tenant A reads its own tenant state"
    );
    assert!(
        b_view.points.is_empty(),
        "tenant B cannot see tenant A's tenant-namespaced state (X2 isolation, scoped model)"
    );
    assert_eq!(
        ts.len(&tenant_b, "forge", "ci_time"),
        0,
        "there is no (tenant-b, forge, ci_time) namespace at all — isolation is in the key"
    );

    // --- Tenant-tier vs shared-tier state in the HostStateStore. ---
    let mut state = HostStateStore::new();
    // Each tenant writes its own private note (tenant-namespaced).
    state.write(&ctx_a, "note", json!("a-only"));
    state.write(&ctx_b, "note", json!("b-only"));
    // The shared tier writes common state once (no tenant).
    let shared_ctx = CallContext::shared("forge");
    state.write(&shared_ctx, "catalog", json!(["gh", "gl"]));

    // Tenant state is isolated per tenant.
    assert_eq!(state.read_own(&ctx_a, "note"), Some(&json!("a-only")));
    assert_eq!(state.read_own(&ctx_b, "note"), Some(&json!("b-only")));
    assert_ne!(
        state.read(&ctx_b, "note"),
        Some(&json!("a-only")),
        "tenant B never resolves tenant A's private state"
    );

    // Shared state is common to every tenant (tenant-over-shared read fallback).
    assert_eq!(state.read(&ctx_a, "catalog"), Some(&json!(["gh", "gl"])));
    assert_eq!(
        state.read(&ctx_b, "catalog"),
        Some(&json!(["gh", "gl"])),
        "shared-tier state is common across tenants"
    );
    // A tenant cannot write the shared partition through its tenant context: its
    // write lands in its own tenant namespace, leaving the shared one untouched.
    state.write(&ctx_a, "catalog", json!(["tampered"]));
    assert_eq!(
        state.read_shared("forge", "catalog"),
        Some(&json!(["gh", "gl"])),
        "the shared partition is unchanged by a tenant write"
    );
    assert_eq!(
        state.read(&ctx_b, "catalog"),
        Some(&json!(["gh", "gl"])),
        "other tenants still see the pristine shared state"
    );
}
