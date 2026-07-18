// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `data.read`: a plugin reads only rollup data within its granted scope and the
//! viewer's tenant; out-of-scope reads are denied (Plugin-Framework.md §"Host
//! Capabilities").

mod common;

use ah_analytics::store::{AnalyticsStore, Metric, SamplePoint, Scope};
use ah_plugin_protocol::capabilities::{CallContext, CapabilityBroker, CapabilityError, TenantId};
use ah_plugin_protocol::host_data::TenantAnalytics;
use ah_plugin_protocol::messages::{DataQueryParams, DataSubscribeParams};
use serde_json::json;

fn store_with_all_tiers() -> AnalyticsStore {
    let mut s = AnalyticsStore::new();
    // session tier
    s.add_counter(Scope::Session("s1".into()), Metric::Tokens, "input", 100);
    // project tier
    s.add_counter(Scope::Project("core".into()), Metric::Tokens, "input", 300);
    // global tier
    s.add_counter(Scope::Global, Metric::Tokens, "input", 300);
    // a global sample within/without a time window
    s.add_sample(SamplePoint {
        scope: Scope::Global,
        metric: Metric::TurnMs,
        bucket: String::new(),
        timestamp: 50,
        value: 1000.0,
    });
    s.add_sample(SamplePoint {
        scope: Scope::Global,
        metric: Metric::TurnMs,
        bucket: String::new(),
        timestamp: 500,
        value: 2000.0,
    });
    s
}

#[test]
fn test_data_read_scoped_to_viewer_tenant_and_scope() {
    let tenant = TenantId::new("t1");
    let mut broker = CapabilityBroker::new();
    // Granted data.read but ONLY for the project scope tab.
    broker.install_from_manifest(
        tenant.clone(),
        "repo-stats",
        &json!({ "data": ["read"], "scopes": ["project"] }),
    );
    let mut analytics = TenantAnalytics::new();
    analytics.insert(tenant.clone(), store_with_all_tiers());

    let ctx = CallContext::new(tenant.clone(), "repo-stats");

    // Project scope is granted → returns the project-tier counter only.
    let proj = analytics
        .query(
            &broker,
            &ctx,
            &DataQueryParams {
                scope: "project".into(),
                id: Some("core".into()),
                metrics: vec!["tokens".into()],
                from: None,
                to: None,
                extra: Default::default(),
            },
        )
        .expect("project read within grant");
    assert_eq!(proj.counters.len(), 1);
    assert_eq!(proj.counters[0].scope_tier, "project");
    assert_eq!(proj.counters[0].value, 300);

    // Global scope is NOT granted → denied even though the data exists.
    let global = analytics.query(
        &broker,
        &ctx,
        &DataQueryParams {
            scope: "global".into(),
            id: None,
            metrics: vec!["tokens".into()],
            from: None,
            to: None,
            extra: Default::default(),
        },
    );
    assert_eq!(
        global,
        Err(CapabilityError::ScopeNotGranted {
            plugin: "repo-stats".into(),
            scope: "global"
        })
    );

    // A plugin WITHOUT any data grant is denied outright.
    broker.install_from_manifest(tenant.clone(), "nodata", &json!({}));
    let nodata_ctx = CallContext::new(tenant.clone(), "nodata");
    let r = analytics.query(
        &broker,
        &nodata_ctx,
        &DataQueryParams {
            scope: "project".into(),
            id: Some("core".into()),
            metrics: vec!["tokens".into()],
            from: None,
            to: None,
            extra: Default::default(),
        },
    );
    assert!(matches!(r, Err(CapabilityError::NotGranted { .. })));

    // Time-range confinement on a streamed subscription: only the in-window
    // sample is returned. Grant global scope to a second plugin to exercise it.
    broker.install_from_manifest(tenant.clone(), "windowed", &json!({ "data": ["read"] }));
    let win_ctx = CallContext::new(tenant, "windowed");
    let stream = analytics
        .subscribe(
            &broker,
            &win_ctx,
            &DataSubscribeParams {
                contribution_id: "windowed:c".into(),
                scope: "global".into(),
                id: None,
                metrics: vec!["turn_ms".into()],
                from: Some(0),
                to: Some(100),
                extra: Default::default(),
            },
        )
        .expect("windowed read");
    assert_eq!(
        stream.samples.len(),
        1,
        "only the ts=50 sample is in [0,100]"
    );
    assert_eq!(stream.samples[0].timestamp, 50);
}
